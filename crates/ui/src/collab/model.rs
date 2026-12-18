//! Field-level sharing of an editor's document, the same for every editor.
//!
//! An editor gives its document as JSON (what it saves) and takes it back:
//!
//! ```ignore
//! impl SharedModel for MaterialEditor {
//!     fn shared_file(&self, cx: &App) -> Option<PathBuf> { self.doc.path() }
//!     fn shared_snapshot(&self, cx: &App) -> Option<Json> { serde_json::to_value(self.doc.asset()).ok() }
//!     fn shared_apply(&mut self, model: Json, window: &mut Window, cx: &mut Context<Self>) { .. }
//! }
//! // In the constructor, naming the fields that replicate:
//! let share = share_model(&["nodes/**", "connections/**"], window, cx);
//! ```
//!
//! The document is cut into one value per leaf field. Lists of objects that
//! carry an `id` (or `uuid`) are cut per item, so two people editing two items,
//! or two fields of one item, both keep their change; the newest write of one
//! field wins. Only the paths the editor names replicate. Text inputs get
//! others' carets with [`ModelShare::caret`]; their content travels with the
//! model like any other field.
//!
//! An editor tells this about a change by notifying itself (`cx.notify()`).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use ::collab::document::{matches_path, FieldRef, CARET_PREFIX, MAX_FIELD_LEN, MODEL_PREFIX};
use ::collab::share::{Peer, ShareEvent};
use ::collab::{DocumentId, Value};
use gpui::*;
use serde_json::{Map, Value as Json};

use super::Shared;
use crate::input::InputState;

/// Changes are gathered this long before they are sent or applied.
const SETTLE: Duration = Duration::from_millis(40);
/// A field larger than this stays on this machine until the file is saved.
const MAX_LEAF: usize = 1 << 20;

/// An editor whose document is replicated field by field.
pub trait SharedModel: Sized + 'static {
    /// The file the document is saved to. `None` while there is none, or while
    /// it is still loading or unreadable.
    fn shared_file(&self, cx: &App) -> Option<PathBuf>;

    /// The document as it would be saved. Asked for only in a session. `None`
    /// until it is loaded: a placeholder would be sent over everyone's work.
    fn shared_snapshot(&self, cx: &App) -> Option<Json>;

    /// Take `model`, which holds others' changes. It is not an undo step, and
    /// the editor must show it (inputs and canvases included).
    fn shared_apply(&mut self, model: Json, window: &mut Window, cx: &mut Context<Self>);

    /// What the others are doing in the document changed: each one with what
    /// they last gave to [`ModelShare::set_activity`].
    fn shared_activity(&mut self, _peers: Vec<(Peer, String)>, _window: &mut Window, _cx: &mut Context<Self>) {}
}

/// The document cut into its leaf fields: path to JSON text.
type Flat = BTreeMap<String, String>;

#[derive(Default)]
struct State {
    fields: &'static [&'static str],
    session: u64,
    doc: Option<DocumentId>,
    /// The document as last seen; `None` before the first look.
    last: Option<Flat>,
    incoming: bool,
    pending: Option<Task<()>>,
    signal: Option<Subscription>,
    /// Alive while this editor shares `doc`.
    live: Option<Rc<()>>,
}

/// An editor's membership. Keep it in the editor.
pub struct ModelShare {
    state: Rc<RefCell<State>>,
    _subscriptions: [Subscription; 2],
}

impl ModelShare {
    /// The document being shared now.
    pub fn document(&self) -> Option<DocumentId> {
        self.state.borrow().doc.clone()
    }

    /// The editor is reading its file again (someone else saved it): what it
    /// reads is not this editor's change, and values not saved yet go back over
    /// it. Notify the editor afterwards.
    pub fn reloaded(&self) {
        self.state.borrow_mut().last = None;
    }

    /// Show the others what we are doing in the document (selection, a drag,
    /// the pointer). It is gone when we leave or stop saying it.
    pub fn set_activity(&self, what: String, cx: &mut App) {
        if let (Some(doc), Some(shared)) = (self.document(), Shared::get(cx)) {
            shared.set_activity(Some((doc, what)), cx);
        }
    }

    /// Show others' carets and selections in `input`, a text field of the
    /// document called `name`. Call whenever the input is built or starts
    /// showing something else; without a session it does nothing.
    pub fn caret<T: 'static>(&self, input: &Entity<InputState>, name: &str, window: &mut Window, cx: &mut Context<T>) {
        let Some(doc) = self.document() else {
            return input.update(cx, |input, cx| input.unbind_shared(cx));
        };
        let field = FieldRef::new(doc, format!("{CARET_PREFIX}{name}"));
        input.update(cx, |input, cx| input.bind_shared(field, window, cx));
    }
}

/// Share the editor being built. `fields` are the paths that replicate (`*` is
/// one segment, `**` the rest); a list item is the segment `@<its id>`.
pub fn share_model<M: SharedModel>(
    fields: &'static [&'static str],
    window: &mut Window,
    cx: &mut Context<M>,
) -> ModelShare {
    let state = Rc::new(RefCell::new(State { fields, ..State::default() }));
    let entity = cx.entity();
    let own = {
        let state = state.clone();
        cx.observe_in(&entity, window, move |_, _, window, cx| schedule(&state, window, cx))
    };
    let session = {
        let state = state.clone();
        cx.observe_global_in::<Shared>(window, move |_, window, cx| schedule(&state, window, cx))
    };
    schedule(&state, window, cx);
    ModelShare { state, _subscriptions: [own, session] }
}

fn schedule<M: SharedModel>(state: &Rc<RefCell<State>>, window: &mut Window, cx: &mut Context<M>) {
    if Shared::get(cx).is_none() || state.borrow().pending.is_some() {
        return;
    }
    let held = state.clone();
    let task = cx.spawn_in(window, async move |this, cx| {
        cx.background_executor().timer(SETTLE).await;
        let _ = this.update_in(cx, |this, window, cx| {
            held.borrow_mut().pending = None;
            sync(this, &held, window, cx);
        });
    });
    state.borrow_mut().pending = Some(task);
}

fn sync<M: SharedModel>(model: &mut M, state: &Rc<RefCell<State>>, window: &mut Window, cx: &mut Context<M>) {
    let Some(shared) = Shared::get(cx) else { return };
    let doc = model.shared_file(cx).and_then(|file| shared.document_for(&file));

    // Another session or another file: start over.
    let changed = {
        let state = state.borrow();
        state.session != shared.id() || state.doc != doc
    };
    if changed {
        let old = {
            let mut state = state.borrow_mut();
            let old = state.doc.take().filter(|_| state.session == shared.id());
            state.session = shared.id();
            state.doc = doc.clone();
            state.last = None;
            state.incoming = false;
            state.signal = None;
            state.live = None;
            old
        };
        if let Some(old) = old {
            shared.close_document(&old, cx);
        }
        if let Some(doc) = &doc {
            shared.open_document(doc.clone(), cx);
            state.borrow_mut().live = Some(shared.live_model(doc.clone()));
            // Those already there are doing something too.
            model.shared_activity(shared.activities(doc), window, cx);
            let held = state.clone();
            let watched = doc.clone();
            let signal = cx.subscribe_in(&shared.signal(), window, move |model: &mut M, _, event: &ShareEvent, window, cx| {
                let acted = match event {
                    ShareEvent::Activity { doc } => *doc == watched,
                    ShareEvent::Presence => true,
                    _ => false,
                };
                if acted {
                    if let Some(shared) = Shared::get(cx) {
                        let peers = shared.activities(&watched);
                        model.shared_activity(peers, window, cx);
                    }
                }
                let ShareEvent::Value { field } = event else { return };
                if field.doc == watched && field.path.starts_with(MODEL_PREFIX) {
                    held.borrow_mut().incoming = true;
                    schedule(&held, window, cx);
                }
            });
            state.borrow_mut().signal = Some(signal);
        }
        // Text boxes bind their carets when the editor draws.
        cx.notify();
    }
    let Some(doc) = doc else { return };
    let Some(snapshot) = model.shared_snapshot(cx) else { return };
    let now = flatten(&snapshot);
    let fields = state.borrow().fields;
    let opted = |path: &str| fields.iter().any(|pattern| matches_path(pattern, path));

    // Send what changed here. The first look only takes note.
    let first = {
        let last = state.borrow_mut().last.take();
        let first = last.is_none();
        if let Some(last) = last {
            let mut out = Vec::new();
            for (path, text) in &now {
                if last.get(path) != Some(text) && opted(path) && text.len() <= MAX_LEAF {
                    out.push((field(&doc, path), Value::Str(text.clone())));
                }
            }
            for path in last.keys().filter(|p| !now.contains_key(*p) && opted(p)) {
                out.push((field(&doc, path), Value::List(Vec::new())));
            }
            if !out.is_empty() {
                shared.set_values(out, cx);
            }
        }
        state.borrow_mut().last = Some(now.clone());
        first
    };

    // Take what others wrote.
    if !(first || std::mem::take(&mut state.borrow_mut().incoming)) {
        return;
    }
    let mut merged = now.clone();
    let theirs = shared.values_of(&doc, MODEL_PREFIX);
    for (path, value) in theirs {
        // A field that outgrew the wire here is newer than what was last sent.
        if !opted(&path) || now.get(&path).is_some_and(|text| text.len() > MAX_LEAF) {
            continue;
        }
        match value {
            Value::Str(text) => merged.insert(path, text),
            _ => merged.remove(&path),
        };
    }
    // Items added here that the newest order does not know yet keep their places.
    let repaired = keep_places(&now, &mut merged);
    if !repaired.is_empty() {
        let out = repaired
            .into_iter()
            .filter_map(|path| Some((field(&doc, &path), Value::Str(merged.get(&path)?.clone()))))
            .collect();
        shared.set_values(out, cx);
    }
    if merged == now {
        return;
    }
    model.shared_apply(unflatten(&merged), window, cx);
    // What the editor made of it is the new baseline, so nothing echoes.
    let after = model.shared_snapshot(cx).map(|s| flatten(&s));
    state.borrow_mut().last = after.or(Some(now));
}

fn field(doc: &DocumentId, path: &str) -> FieldRef {
    FieldRef::new(doc.clone(), format!("{MODEL_PREFIX}{path}"))
}

// ── Cutting a document into fields and back ─────────────────────────────────

fn escape(segment: &str) -> String {
    let escaped = segment.replace('~', "~0").replace('/', "~1");
    match escaped.strip_prefix('@') {
        Some(rest) => format!("~2{rest}"),
        None => escaped,
    }
}

fn unescape(segment: &str) -> String {
    segment.replace("~2", "@").replace("~1", "/").replace("~0", "~")
}

fn join(path: &str, segment: &str) -> String {
    if path.is_empty() {
        segment.to_string()
    } else {
        format!("{path}/{segment}")
    }
}

fn item_id(item: &Json) -> Option<String> {
    let object = item.as_object()?;
    match object.get("id").or_else(|| object.get("uuid"))? {
        Json::String(s) => Some(s.clone()),
        Json::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The ids of a list whose items each have their own, in order.
fn keyed(items: &[Json]) -> Option<Vec<String>> {
    if items.is_empty() {
        return None;
    }
    let ids: Vec<String> = items.iter().map(item_id).collect::<Option<_>>()?;
    let unique: std::collections::BTreeSet<&String> = ids.iter().collect();
    (unique.len() == ids.len()).then_some(ids)
}

/// Whether every child path still fits a field name.
fn fits<'a>(path: &str, mut segments: impl Iterator<Item = &'a str>) -> bool {
    let limit = MAX_FIELD_LEN - MODEL_PREFIX.len() - 32;
    segments.all(|s| path.len() + s.len() + 2 <= limit)
}

fn cut(value: &Json, path: String, out: &mut Flat) {
    match value {
        Json::Object(map) if !map.is_empty() && fits(&path, map.keys().map(String::as_str)) => {
            for (key, child) in map {
                cut(child, join(&path, &escape(key)), out);
            }
        }
        Json::Array(items) => match keyed(items).filter(|ids| fits(&path, ids.iter().map(String::as_str))) {
            Some(ids) => {
                for (id, item) in ids.iter().zip(items) {
                    cut(item, join(&path, &format!("@{}", escape(id))), out);
                }
                let order = Json::from(ids);
                out.insert(join(&path, "@"), order.to_string());
            }
            None => {
                out.insert(path, value.to_string());
            }
        },
        _ => {
            out.insert(path, value.to_string());
        }
    }
}

fn flatten(value: &Json) -> Flat {
    let mut out = Flat::new();
    cut(value, String::new(), &mut out);
    out
}

#[derive(Default)]
struct Tree {
    leaf: Option<Json>,
    children: BTreeMap<String, Tree>,
}

impl Tree {
    fn build(self) -> Json {
        if self.children.is_empty() {
            return self.leaf.unwrap_or(Json::Null);
        }
        if self.children.keys().any(|k| k.starts_with('@')) {
            return self.list();
        }
        let map: Map<String, Json> = self.children.into_iter().map(|(k, v)| (unescape(&k), v.build())).collect();
        Json::Object(map)
    }

    fn list(mut self) -> Json {
        let order = self.children.remove("@").and_then(|t| t.leaf);
        let order: Vec<String> = order
            .as_ref()
            .and_then(Json::as_array)
            .map(|ids| ids.iter().filter_map(|i| i.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        // An item without its id was removed while another field of it was
        // written: it stays removed.
        let mut take = |key: &str| {
            let item = self.children.remove(key)?;
            (item.children.contains_key("id") || item.children.contains_key("uuid")).then(|| item.build())
        };
        let mut items: Vec<Json> = order.iter().filter_map(|id| take(&format!("@{}", escape(id)))).collect();
        // Items added by someone whose order was overtaken.
        let rest: Vec<String> = self.children.keys().filter(|k| k.starts_with('@')).cloned().collect();
        for key in rest {
            let item = self.children.remove(&key);
            if let Some(item) = item.filter(|i| i.children.contains_key("id") || i.children.contains_key("uuid")) {
                items.push(item.build());
            }
        }
        Json::Array(items)
    }
}

fn unflatten(flat: &Flat) -> Json {
    let mut root = Tree::default();
    for (path, text) in flat {
        let Ok(value) = serde_json::from_str::<Json>(text) else { continue };
        let mut node = &mut root;
        for segment in path.split('/').filter(|s| !s.is_empty()) {
            node = node.children.entry(segment.to_string()).or_default();
        }
        node.leaf = Some(value);
    }
    root.build()
}

/// The ids a list's order field holds.
fn ids(text: &str) -> Vec<String> {
    serde_json::from_str(text).unwrap_or_default()
}

/// Whether the list at the order field `order` still has the item `id`.
fn has_item(flat: &Flat, order: &str, id: &str) -> bool {
    let base = &order[..order.len() - 1];
    let item = format!("{base}@{}", escape(id));
    flat.contains_key(&format!("{item}/id")) || flat.contains_key(&format!("{item}/uuid"))
}

/// Put `missing`, in its order within `from`, after its predecessor there.
fn place(order: &mut Vec<String>, from: &[String], missing: &str) {
    let at = from.iter().position(|id| id == missing).unwrap_or(from.len());
    let after = from[..at.min(from.len())]
        .iter()
        .rev()
        .find_map(|id| order.iter().position(|o| o == id));
    order.insert(after.map_or(0, |i| i + 1), missing.to_string());
}

/// Where `merged` has items of a list that `mine` ordered and `merged`'s order
/// lost (two additions at once), give them their places back. Returns the
/// order fields that changed.
fn keep_places(mine: &Flat, merged: &mut Flat) -> Vec<String> {
    let mut changed = Vec::new();
    for (path, text) in mine {
        if path != "@" && !path.ends_with("/@") {
            continue;
        }
        let Some(current) = merged.get(path).filter(|current| *current != text) else {
            continue;
        };
        let own = ids(text);
        let mut order = ids(current);
        let lost: Vec<&String> = own
            .iter()
            .filter(|id| !order.contains(id) && has_item(merged, path, id))
            .collect();
        if lost.is_empty() {
            continue;
        }
        for id in lost {
            place(&mut order, &own, id);
        }
        merged.insert(path.clone(), Json::from(order).to_string());
        changed.push(path.clone());
    }
    changed
}

/// What one edit changed in a document, field by field, so that undoing it
/// puts back only what nobody has changed since.
#[derive(Clone, Debug, Default)]
pub struct Change(BTreeMap<String, (Option<String>, Option<String>)>);

impl Change {
    /// The change from `before` to `after`, as saved.
    pub fn between(before: &Json, after: &Json) -> Self {
        let (before, after) = (flatten(before), flatten(after));
        let mut out = BTreeMap::new();
        for path in before.keys().chain(after.keys()) {
            let (old, new) = (before.get(path), after.get(path));
            if old != new {
                out.insert(path.clone(), (old.cloned(), new.cloned()));
            }
        }
        Self(out)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Fold the edit that followed into this one. Fields that only `later`
    /// touched, or that others changed in between, take `later`'s old value.
    pub fn merge(&mut self, later: &Change) {
        for (path, (old, new)) in &later.0 {
            match self.0.get_mut(path) {
                Some(mine) if mine.1 == *old => mine.1 = new.clone(),
                _ => {
                    self.0.insert(path.clone(), (old.clone(), new.clone()));
                }
            }
        }
        self.0.retain(|_, (old, new)| old != new);
    }

    /// `current` with this change undone.
    pub fn revert(&self, current: &Json) -> Json {
        self.apply(current, true)
    }

    /// `current` with this change done again.
    pub fn redo(&self, current: &Json) -> Json {
        self.apply(current, false)
    }

    fn apply(&self, current: &Json, back: bool) -> Json {
        let mut flat = flatten(current);
        let seen = flat.clone();
        for (path, (old, new)) in &self.0 {
            let (from, to) = if back { (new, old) } else { (old, new) };
            let is_order = path == "@" || path.ends_with("/@");
            if seen.get(path) == from.as_ref() {
                match to {
                    Some(to) => flat.insert(path.clone(), to.clone()),
                    None => flat.remove(path),
                };
            } else if is_order {
                // Others added or removed items too: restore only my part.
                let (Some(now), Some(to)) = (seen.get(path), to) else {
                    continue;
                };
                let from = from.as_deref().map(ids).unwrap_or_default();
                let to = ids(to);
                let mut order = ids(now);
                // Items I had moved take their old order in the places they hold.
                let common: Vec<String> = order.iter().filter(|id| from.contains(id) && to.contains(id)).cloned().collect();
                let in_from: Vec<String> = from.iter().filter(|id| common.contains(id)).cloned().collect();
                if common == in_from {
                    let mut back_order = to.iter().filter(|id| common.contains(id)).cloned();
                    let held: Vec<bool> = order.iter().map(|id| common.contains(&id)).collect();
                    for (slot, held) in order.iter_mut().zip(held) {
                        if let Some(id) = held.then(|| back_order.next()).flatten() {
                            *slot = id;
                        }
                    }
                }
                for id in to.iter().filter(|id| !from.contains(id)) {
                    if !order.contains(id) {
                        place(&mut order, &to, id);
                    }
                }
                flat.insert(path.clone(), Json::from(order).to_string());
            }
        }
        unflatten(&flat)
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports: `super::*` would bring `gpui::test` over `#[test]`.
    use super::{flatten, keep_places, unflatten, Change};
    use serde_json::json;

    #[test]
    fn undo_leaves_what_others_changed() {
        let before = json!({ "name": "a", "size": 1, "nodes": [{ "id": "x", "at": 1 }] });
        let mine = json!({ "name": "mine", "size": 2, "nodes": [{ "id": "x", "at": 1 }, { "id": "m", "at": 5 }] });
        let change = Change::between(&before, &mine);
        // Others then changed `size`, moved `x` and added `t`.
        let now = json!({ "name": "mine", "size": 9,
            "nodes": [{ "id": "x", "at": 7 }, { "id": "m", "at": 5 }, { "id": "t", "at": 3 }] });
        let undone = change.revert(&now);
        assert_eq!(
            undone,
            json!({ "name": "a", "size": 9, "nodes": [{ "id": "x", "at": 7 }, { "id": "t", "at": 3 }] })
        );
        assert_eq!(change.redo(&undone)["name"], "mine");
        assert_eq!(change.redo(&undone)["size"], 9);
        assert_eq!(change.redo(&undone)["nodes"].as_array().map(Vec::len), Some(3));
    }

    #[test]
    fn undo_of_a_removal_and_a_move_keeps_places() {
        let list = |ids: &[&str]| json!({ "l": ids.iter().map(|i| json!({ "id": i })).collect::<Vec<_>>() });
        let removed = Change::between(&list(&["a", "b", "c"]), &list(&["a", "c"]));
        assert_eq!(removed.revert(&list(&["a", "c", "t"])), list(&["a", "b", "c", "t"]));
        let moved = Change::between(&list(&["a", "b"]), &list(&["b", "a"]));
        assert_eq!(moved.revert(&list(&["b", "t", "a"])), list(&["a", "t", "b"]));
    }

    #[test]
    fn merged_edits_undo_as_one_and_alone_equals_before() {
        let (a, b, c) = (json!({ "v": 1, "w": 1 }), json!({ "v": 2, "w": 1 }), json!({ "v": 3, "w": 1 }));
        let mut change = Change::between(&a, &b);
        // Someone changed `w` between my two edits.
        let b2 = json!({ "v": 2, "w": 8 });
        let c2 = json!({ "v": 3, "w": 8 });
        change.merge(&Change::between(&b2, &c2));
        assert_eq!(change.revert(&c2), json!({ "v": 1, "w": 8 }));
        assert_eq!(Change::between(&a, &c).revert(&c), a);
    }

    #[test]
    fn two_additions_at_once_both_keep_their_places() {
        let mine = flatten(&json!({ "l": [{ "id": "a" }, { "id": "m" }, { "id": "b" }] }));
        let mut merged = mine.clone();
        for (path, text) in flatten(&json!({ "l": [{ "id": "a" }, { "id": "b" }, { "id": "t" }] })) {
            merged.insert(path, text);
        }
        assert_eq!(keep_places(&mine, &mut merged), vec!["l/@".to_string()]);
        assert_eq!(
            unflatten(&merged),
            json!({ "l": [{ "id": "a" }, { "id": "m" }, { "id": "b" }, { "id": "t" }] })
        );
    }

    #[test]
    fn a_document_comes_back_from_its_fields() {
        let doc = json!({
            "name": "rock",
            "empty": [],
            "none": null,
            "tags": ["a", "b"],
            "a/b": { "@x": 1, "~": {} },
            "nodes": [{ "id": "n2", "at": [1, 2] }, { "id": "n1", "at": [3, 4] }],
        });
        assert_eq!(unflatten(&flatten(&doc)), doc);
    }

    #[test]
    fn edits_of_two_items_and_a_removal_merge() {
        let base = flatten(&json!({ "nodes": [{ "id": "a", "x": 1 }, { "id": "b", "x": 1 }] }));
        let mine = flatten(&json!({ "nodes": [{ "id": "a", "x": 2 }, { "id": "b", "x": 1 }] }));
        // They removed `a` and changed `b`.
        let theirs = flatten(&json!({ "nodes": [{ "id": "b", "x": 3 }] }));
        let mut merged = mine.clone();
        for key in base.keys().filter(|k| !theirs.contains_key(*k)) {
            merged.remove(key);
        }
        for (key, value) in &theirs {
            if base.get(key) != Some(value) {
                merged.insert(key.clone(), value.clone());
            }
        }
        // My late write of the removed item's field does not bring it back.
        merged.insert("nodes/@a/x".into(), "2".into());
        assert_eq!(unflatten(&merged), json!({ "nodes": [{ "id": "b", "x": 3 }] }));
    }
}
