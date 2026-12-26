//! One replicated text field: its own Loro document, so that undo, version and
//! size are per field.
//!
//! The text lives in a child container under one map key. Seeding the field from
//! a file uses a peer id derived from the content, so two participants who open
//! the same content produce identical operations (they merge into one copy), and
//! two who open different content get competing containers of which the map
//! picks one on every replica (never a concatenation of both).

use std::panic::{catch_unwind, AssertUnwindSafe};

use loro::cursor::{Cursor, PosType, Side};
use loro::{ExportMode, LoroDoc, LoroMap, LoroText, UndoManager, ValueOrContainer, VersionVector};

use crate::codec::fnv64;
use crate::text::fresh_peer_id;

use super::message::{MAX_ANCHOR, MAX_TEXT};

const MAP: &str = "f";
const KEY: &str = "t";

/// Typing within this many milliseconds is one undo step.
const UNDO_MERGE_MS: i64 = 600;

pub(super) struct TextCrdt {
    doc: LoroDoc,
    undo: UndoManager,
}

/// The operations that create a field holding `content`. `None` when the
/// content is too long to share.
pub(super) fn seed(salt: &str, content: &str) -> Option<Vec<u8>> {
    if content.len() > MAX_TEXT {
        return None;
    }
    let mut key = Vec::with_capacity(salt.len() + content.len() + 1);
    key.extend_from_slice(salt.as_bytes());
    key.push(0);
    key.extend_from_slice(content.as_bytes());
    let doc = LoroDoc::new();
    // Never u64::MAX (reserved by Loro).
    doc.set_peer_id(fnv64(&key) >> 1).ok()?;
    let map: LoroMap = doc.get_map(MAP);
    let text = map.insert_container(KEY, LoroText::new()).ok()?;
    if !content.is_empty() {
        text.insert_utf8(0, content).ok()?;
    }
    doc.commit();
    doc.export(ExportMode::all_updates()).ok()
}

impl TextCrdt {
    pub(super) fn new() -> Self {
        let doc = LoroDoc::new();
        let _ = doc.set_peer_id(fresh_peer_id());
        let mut undo = UndoManager::new(&doc);
        undo.set_merge_interval(UNDO_MERGE_MS);
        TextCrdt { doc, undo }
    }

    fn container(&self) -> Option<LoroText> {
        match self.doc.get_map(MAP).get(KEY)? {
            ValueOrContainer::Container(loro::Container::Text(t)) => Some(t),
            _ => None,
        }
    }

    /// Whether any participant's seed has arrived.
    pub(super) fn exists(&self) -> bool {
        self.container().is_some()
    }

    pub(super) fn text(&self) -> String {
        self.container().map(|t| t.to_string()).unwrap_or_default()
    }

    /// Merge someone's operations. Returns whether anything new arrived. An
    /// update that would take the text past the limit is dropped whole.
    pub(super) fn import(&mut self, update: &[u8]) -> Result<bool, ()> {
        let before = self.doc.oplog_vv();
        let doc = &self.doc;
        match catch_unwind(AssertUnwindSafe(|| doc.import(update))) {
            Ok(Ok(_)) => {}
            _ => return Err(()),
        }
        if self.container().is_some_and(|t| t.len_utf8() > MAX_TEXT) {
            self.rebuild_until(&before);
            return Err(());
        }
        Ok(self.doc.oplog_vv() != before)
    }

    fn rebuild_until(&mut self, vv: &VersionVector) {
        let keep = self.doc.export(ExportMode::updates_till(vv)).ok();
        let mut fresh = TextCrdt::new();
        if let Some(bytes) = keep {
            let _ = fresh.doc.import(&bytes);
        }
        fresh.undo = UndoManager::new(&fresh.doc);
        *self = fresh;
    }

    fn updates_since(&self, before: &VersionVector) -> Option<Vec<u8>> {
        self.doc.commit();
        if self.doc.oplog_vv() == *before {
            return None;
        }
        self.doc.export(ExportMode::updates(before)).ok()
    }

    /// Replace `del` bytes at `at` with `ins`; returns the update to send.
    pub(super) fn splice(&mut self, at: usize, del: usize, ins: &str) -> Option<Vec<u8>> {
        let text = self.container()?;
        let len = text.len_utf8();
        if at > len || del > len - at || len - del + ins.len() > MAX_TEXT || (del == 0 && ins.is_empty()) {
            return None;
        }
        let before = self.doc.oplog_vv();
        let done = catch_unwind(AssertUnwindSafe(|| {
            if del > 0 {
                text.delete_utf8(at, del).ok()?;
            }
            if !ins.is_empty() {
                text.insert_utf8(at, ins).ok()?;
            }
            Some(())
        }));
        match done {
            Ok(Some(())) => self.updates_since(&before),
            // Off a character boundary: nothing was changed by the failed call.
            _ => None,
        }
    }

    /// Take back this participant's last edit of this field (only theirs).
    pub(super) fn undo(&mut self, redo: bool) -> Option<Vec<u8>> {
        let before = self.doc.oplog_vv();
        let done = if redo { self.undo.redo() } else { self.undo.undo() };
        done.ok()?;
        self.updates_since(&before)
    }

    pub(super) fn version(&self) -> Vec<u8> {
        self.doc.oplog_vv().encode()
    }

    /// What a replica at `version` lacks; `None` when nothing.
    pub(super) fn missing_from(&self, version: &[u8]) -> Option<Vec<u8>> {
        if !self.exists() {
            return None;
        }
        let theirs = if version.is_empty() {
            VersionVector::default()
        } else {
            VersionVector::decode(version).ok()?
        };
        let mine = self.doc.oplog_vv();
        if matches!(mine.partial_cmp(&theirs), Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)) {
            return None;
        }
        self.doc.export(ExportMode::updates(&theirs)).ok()
    }

    /// An encoded position that follows the character before byte `at`.
    pub(super) fn anchor(&self, at: usize) -> Vec<u8> {
        self.cursor_after(at).map(|c| c.encode()).filter(|b| b.len() <= MAX_ANCHOR).unwrap_or_default()
    }

    fn cursor_after(&self, at: usize) -> Option<Cursor> {
        let text = self.container()?;
        let pos = text.convert_pos(at, PosType::Bytes, PosType::Unicode)?;
        text.get_cursor(pos.checked_sub(1)?, Side::Middle)
    }

    /// Where an encoded anchor is now, or `None` when it names something this
    /// replica has not received (the caller falls back to the offset).
    pub(super) fn resolve(&self, anchor: &[u8]) -> Option<usize> {
        if anchor.is_empty() {
            return None;
        }
        self.resolve_cursor(&Cursor::decode(anchor).ok()?)
    }

    fn resolve_cursor(&self, cursor: &Cursor) -> Option<usize> {
        let text = self.container()?;
        let found = catch_unwind(AssertUnwindSafe(|| self.doc.get_cursor_pos(cursor))).ok()?.ok()?;
        // The anchor is the character before the position: just after it while
        // it lives, at its old place once deleted.
        let pos = found.current.pos + usize::from(found.update.is_none());
        let pos = pos.min(text.len_unicode());
        text.convert_pos(pos, PosType::Unicode, PosType::Bytes)
    }

    /// Positions of this replica's own view, to be moved by an import.
    pub(super) fn track(&self, positions: &[usize]) -> Vec<(usize, Option<Cursor>)> {
        positions.iter().map(|&p| (p, self.cursor_after(p))).collect()
    }

    pub(super) fn moved(&self, tracked: &[(usize, Option<Cursor>)]) -> Vec<usize> {
        let len = self.container().map_or(0, |t| t.len_utf8());
        tracked
            .iter()
            .map(|(p, c)| match c {
                // The start of the text stays the start.
                None => (*p).min(len),
                Some(c) => self.resolve_cursor(c).unwrap_or((*p).min(len)),
            })
            .collect()
    }
}

/// The single replacement turning `old` into `new`, on character boundaries:
/// (byte offset, bytes removed, text inserted).
pub fn splice<'a>(old: &str, new: &'a str) -> (usize, usize, &'a str) {
    let (o, n) = (old.as_bytes(), new.as_bytes());
    let mut prefix = o.iter().zip(n).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
        prefix -= 1;
    }
    let max = o.len().min(n.len()) - prefix;
    let mut suffix = o.iter().rev().zip(n.iter().rev()).take(max).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(o.len() - suffix) || !new.is_char_boundary(n.len() - suffix) {
        suffix -= 1;
    }
    (prefix, o.len() - suffix - prefix, &new[prefix..n.len() - suffix])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeded(content: &str) -> TextCrdt {
        let mut t = TextCrdt::new();
        t.import(&seed("d#f", content).unwrap()).unwrap();
        t
    }

    #[test]
    fn splice_is_minimal_and_on_boundaries() {
        for (a, b) in [("", "x"), ("abc", "abXc"), ("héllo", "hèllo"), ("aaaa", "aaa"), ("日本", "日x本"), ("x", "")] {
            let (at, del, ins) = splice(a, b);
            let mut out = a.to_string();
            out.replace_range(at..at + del, ins);
            assert_eq!(out, b, "{a:?} -> {b:?}");
        }
    }

    #[test]
    fn same_content_seeds_once_and_different_content_never_concatenates() {
        let mut a = seeded("hello");
        let b = seeded("hello");
        a.import(&b.missing_from(&[]).unwrap()).unwrap();
        assert_eq!(a.text(), "hello");

        let mut c = seeded("one");
        let mut d = seeded("two");
        let (from_c, from_d) = (c.missing_from(&[]).unwrap(), d.missing_from(&[]).unwrap());
        c.import(&from_d).unwrap();
        d.import(&from_c).unwrap();
        assert_eq!(c.text(), d.text());
        assert!(c.text() == "one" || c.text() == "two", "{}", c.text());
    }

    #[test]
    fn an_anchor_follows_its_character() {
        let mut a = seeded("héllo world");
        let mut b = seeded("héllo world");
        let at = "héllo".len();
        let anchor = a.anchor(at);
        let up = b.splice(0, 0, "日本 ").unwrap();
        a.import(&up).unwrap();
        assert_eq!(a.resolve(&anchor), Some("日本 héllo".len()));
        // An insert at the caret lands after it.
        let up = b.splice("日本 héllo".len(), 0, "!!").unwrap();
        a.import(&up).unwrap();
        assert_eq!(a.resolve(&anchor), Some("日本 héllo".len()));
        // Deleting the character before it leaves it at the hole.
        let up = b.splice("日本 ".len(), "héllo".len(), "").unwrap();
        a.import(&up).unwrap();
        assert_eq!(a.resolve(&anchor), Some("日本 ".len()), "{}", a.text());
    }

    #[test]
    fn undo_takes_back_only_my_own_edit() {
        let mut a = seeded("base");
        let mut b = seeded("base");
        let mine = a.splice(4, 0, " mine").unwrap();
        b.import(&mine).unwrap();
        let theirs = b.splice(0, 0, "their ").unwrap();
        a.import(&theirs).unwrap();
        let undone = a.undo(false).unwrap();
        b.import(&undone).unwrap();
        assert_eq!(a.text(), "their base");
        assert_eq!(b.text(), "their base");
        b.import(&a.undo(true).unwrap()).unwrap();
        assert_eq!(b.text(), "their base mine");
    }

    #[test]
    fn hostile_updates_and_versions_are_refused() {
        let mut a = seeded("abc");
        for junk in [&b""[..], &[0u8; 3], &[0xffu8; 200]] {
            let _ = a.import(junk);
            let _ = a.missing_from(junk);
            let _ = a.resolve(junk);
        }
        assert_eq!(a.text(), "abc");
        assert!(a.splice(2, 9, "").is_none());
        assert!(seed("x", &"a".repeat(MAX_TEXT + 1)).is_none());
    }
}
