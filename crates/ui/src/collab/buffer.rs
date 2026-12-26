//! Shared text for an editor that keeps its own buffer instead of an
//! `InputState`: a [`TextBuffer`] remembers what buffer and session last agreed
//! on, and [`TextBuffer::sync`] carries either side's changes to the other.

use ::collab::share::splice;
use ::collab::{FieldRef, Sharing};
use gpui::App;

use super::Shared;

/// One editor buffer joined to a shared text field.
pub struct TextBuffer {
    field: FieldRef,
    session: u64,
    /// The text the buffer and the session last agreed on.
    known: String,
}

impl TextBuffer {
    /// Join `field` with a buffer holding `local`. `None` when the session does
    /// not share it as a text (or it is too long). Pair with [`close`](Self::close).
    pub fn open(shared: &Shared, field: FieldRef, local: &str, cx: &mut App) -> Option<Self> {
        if shared.sharing(&field) != Sharing::Text || local.len() > ::collab::share::MAX_TEXT {
            return None;
        }
        shared.bind_text(&field, local, cx);
        Some(Self { field, session: shared.id(), known: local.to_string() })
    }

    pub fn field(&self) -> &FieldRef {
        &self.field
    }

    /// Joined, with the session's content known.
    pub fn is_live(&self, shared: &Shared) -> bool {
        self.session == shared.id() && shared.text(&self.field).is_some()
    }

    /// Call after the buffer or the session's text changed, with what the
    /// buffer holds. Local changes are sent; the text the buffer must show
    /// instead is returned, if it differs. Never echoes a remote change.
    pub fn sync(&mut self, shared: &Shared, current: &str, cx: &mut App) -> Option<String> {
        if self.session != shared.id() {
            return None;
        }
        let theirs = shared.text(&self.field)?;
        let target = if current == self.known {
            theirs.clone()
        } else if theirs == self.known {
            current.to_string()
        } else {
            rebase(&self.known, current, &theirs)
        };
        if target != theirs {
            shared.replace_text(&self.field, &target, cx);
        }
        // A refused (too long) change shows what the others have.
        self.known = shared.text(&self.field).unwrap_or(target);
        (self.known != current).then(|| self.known.clone())
    }

    pub fn close(self, shared: &Shared, cx: &mut App) {
        if self.session == shared.id() {
            shared.unbind_text(&self.field, cx);
        }
    }
}

/// Apply the change `base` -> `mine` on top of `theirs`.
fn rebase(base: &str, mine: &str, theirs: &str) -> String {
    let (at, del, ins) = splice(base, mine);
    let (other_at, other_del, other_ins) = splice(base, theirs);
    let other_end = other_at + other_del;
    let (start, end) = if at + del <= other_at {
        (at, at + del)
    } else if at >= other_end {
        let shift = |p: usize| p - other_del + other_ins.len();
        (shift(at), shift(at + del))
    } else {
        // Both changed the same place: keep theirs, remove what of ours they
        // did not, and add ours after it.
        let start = other_at + other_ins.len();
        (start, start + (at + del).saturating_sub(other_end))
    };
    let floor = |mut p: usize| {
        p = p.min(theirs.len());
        while !theirs.is_char_boundary(p) {
            p -= 1;
        }
        p
    };
    let start = floor(start);
    let end = floor(end).max(start);
    let mut out = theirs.to_string();
    out.replace_range(start..end, ins);
    out
}

/// `path` relative to the project `root`, with forward slashes, so that two
/// machines name a file alike. A relative path is taken as project-relative;
/// `None` for a path outside the project.
pub fn project_relative(root: &str, path: &str) -> Option<String> {
    let clean = |p: &str| {
        let p = p.replace('\\', "/");
        p.strip_prefix("//?/").unwrap_or(&p).trim_end_matches('/').to_string()
    };
    let (root, path) = (clean(root), clean(path));
    if let (Some(head), Some(tail)) = (path.get(..root.len()), path.get(root.len()..)) {
        let same = if cfg!(windows) { head.eq_ignore_ascii_case(&root) } else { head == root };
        if same && tail.starts_with('/') && !root.is_empty() {
            return Some(tail.trim_start_matches('/').to_string());
        }
    }
    (!path.starts_with('/') && !path.contains(':')).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebase_keeps_both_changes() {
        assert_eq!(rebase("abc", "abcd", "xabc"), "xabcd");
        assert_eq!(rebase("abc", "xabc", "abcd"), "xabcd");
        assert_eq!(rebase("hello world", "hello there world", "hello world!"), "hello there world!");
        assert_eq!(rebase("abc", "aXc", "aYc"), "aYXc");
        assert_eq!(rebase("日本", "日本!", "x日本"), "x日本!");
    }

    #[test]
    fn project_paths_are_relative_with_forward_slashes() {
        assert_eq!(project_relative("C:\\p\\game", "C:\\p\\game\\src\\a.rs").as_deref(), Some("src/a.rs"));
        assert_eq!(project_relative("/p/game/", "/p/game/a.rs").as_deref(), Some("a.rs"));
        assert_eq!(project_relative("/p/game", "src/a.rs").as_deref(), Some("src/a.rs"));
        assert_eq!(project_relative("/p/game", "/p/gamex/a.rs"), None);
        assert_eq!(project_relative("C:/p/game", "D:/a.rs"), None);
    }
}
