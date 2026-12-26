//! `CollabDocument` registration: how an editor declares the file it edits and
//! which of its fields replicate.
//!
//! Nothing here knows an editor or a kind. An editor registers one
//! [`CollabDocument`] per file type:
//!
//! ```
//! use collab::document::{CollabDocument, DocumentRegistry};
//! use collab::{Merge, Policy};
//!
//! let mut docs = DocumentRegistry::default();
//! // A script file: one shared text, merged character by character.
//! docs.register(CollabDocument::text("script", &["rs", "lua"]));
//! // A structured asset: the fields it shares, by path. `*` is one segment,
//! // `**` the rest. Anything not listed stays on this machine.
//! docs.register(
//!     CollabDocument::fields("material", &["mat"])
//!         .field("name", Policy::SHARED.merge(Merge::Text))
//!         .field("layers/*/roughness", Policy::SHARED),
//! );
//!
//! let doc = docs.document_id("assets/rock.mat").unwrap();
//! assert_eq!(doc.kind(), "material");
//! assert_eq!(docs.policy(&doc, "layers/0/roughness"), Policy::SHARED);
//! assert_eq!(docs.policy(&doc, "scroll_offset"), Policy::LOCAL);
//! ```
//!
//! A file with no registration is still a document (kind `file`): participants
//! see who has it open, and it syncs when it is saved.

use std::sync::Arc;

use crate::codec::{DecodeError, Reader, Wire, Writer};
use crate::ids::DocumentId;
use crate::schema::{Merge, Mode, Policy};

/// Fields under this are an editor's document, shared field by field whatever
/// the file's kind (the editor chooses which paths it sends).
pub const MODEL_PREFIX: &str = "model/";

/// Fields under this carry carets only: a text box whose content travels as a
/// [`MODEL_PREFIX`] field.
pub const CARET_PREFIX: &str = "ui/";

/// Longest field path, bytes.
pub const MAX_FIELD_LEN: usize = 256;

/// The one field of a text document.
pub const TEXT_FIELD: &str = "text";

/// Kind of a document nobody registered.
pub const PLAIN_KIND: &str = "file";

/// One field of one document.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FieldRef {
    pub doc: DocumentId,
    pub path: Arc<str>,
}

impl FieldRef {
    pub fn new(doc: DocumentId, path: impl Into<Arc<str>>) -> Self {
        FieldRef { doc, path: path.into() }
    }

    /// The body of a text document.
    pub fn text(doc: DocumentId) -> Self {
        Self::new(doc, TEXT_FIELD)
    }
}

impl Wire for FieldRef {
    fn encode(&self, w: &mut Writer) {
        self.doc.encode(w);
        w.str(&self.path);
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let doc = DocumentId::decode(r)?;
        let path = r.string(MAX_FIELD_LEN, "field path")?;
        Ok(FieldRef { doc, path: path.into() })
    }
}

type RuleFn = Arc<dyn Fn(&str) -> Option<Policy> + Send + Sync>;

/// How one kind of file is replicated.
#[derive(Clone)]
pub struct CollabDocument {
    kind: &'static str,
    extensions: Vec<&'static str>,
    text: bool,
    rules: Vec<(&'static str, Policy)>,
    resolver: Option<RuleFn>,
}

impl CollabDocument {
    /// A text file: the whole body is one shared text.
    pub fn text(kind: &'static str, extensions: &[&'static str]) -> Self {
        CollabDocument { kind, extensions: extensions.to_vec(), text: true, rules: Vec::new(), resolver: None }
    }

    /// A structured file: only the fields declared replicate.
    pub fn fields(kind: &'static str, extensions: &[&'static str]) -> Self {
        CollabDocument { kind, extensions: extensions.to_vec(), text: false, rules: Vec::new(), resolver: None }
    }

    /// Declare a field. The first matching declaration wins.
    pub fn field(mut self, pattern: &'static str, policy: Policy) -> Self {
        self.rules.push((pattern, policy));
        self
    }

    /// Decide the fields no pattern matches (an inspector whose rows come
    /// from reflection). `None` means local.
    pub fn resolve_with(mut self, f: impl Fn(&str) -> Option<Policy> + Send + Sync + 'static) -> Self {
        self.resolver = Some(Arc::new(f));
        self
    }

    pub fn kind(&self) -> &'static str {
        self.kind
    }

    pub fn is_text(&self) -> bool {
        self.text
    }

    /// The policy of `field`; undeclared fields are [`Policy::LOCAL`].
    pub fn policy(&self, field: &str) -> Policy {
        if field.len() > MAX_FIELD_LEN {
            return Policy::LOCAL;
        }
        if self.text && field == TEXT_FIELD {
            return Policy::SHARED.merge(Merge::Text);
        }
        self.rules
            .iter()
            .find(|(p, _)| matches_path(p, field))
            .map(|(_, p)| *p)
            .or_else(|| self.resolver.as_ref().and_then(|f| f(field)))
            .unwrap_or(Policy::LOCAL)
    }
}

/// Whether `path` is covered by `pattern` (`*` one segment, `**` the rest).
pub fn matches_path(pattern: &str, path: &str) -> bool {
    let mut p = pattern.split('/');
    let mut s = path.split('/');
    loop {
        match (p.next(), s.next()) {
            (Some("**"), _) => return true,
            (Some("*"), Some(_)) => {}
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// What a replicated field does, decided by its policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sharing {
    /// Nothing leaves this machine.
    Local,
    /// Carets and focus rings only; the value travels some other way.
    Presence,
    /// The newest whole value wins.
    Value,
    /// A text merged character by character.
    Text,
}

impl Sharing {
    pub fn of(policy: Policy) -> Sharing {
        match (policy.mode, policy.merge) {
            (Mode::Local, _) => Sharing::Local,
            (Mode::PresenceOnly, _) => Sharing::Presence,
            (_, Merge::Text) => Sharing::Text,
            _ => Sharing::Value,
        }
    }
}

/// The registered document types of a session.
#[derive(Clone, Default)]
pub struct DocumentRegistry {
    types: Vec<CollabDocument>,
}

impl DocumentRegistry {
    /// Add a type. A later registration of the same kind replaces the earlier.
    pub fn register(&mut self, doc: CollabDocument) {
        self.types.retain(|t| t.kind != doc.kind);
        self.types.push(doc);
    }

    pub fn get(&self, kind: &str) -> Option<&CollabDocument> {
        self.types.iter().find(|t| t.kind == kind)
    }

    /// The type that edits files of this path's extension.
    pub fn for_path(&self, path: &str) -> Option<&CollabDocument> {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let ext = name.rsplit_once('.')?.1;
        self.types.iter().find(|t| t.extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)))
    }

    /// The document id of a project-relative path. `None` for a path outside
    /// the project and for what never leaves a machine (version control,
    /// editor state, environment files).
    pub fn document_id(&self, path: &str) -> Option<DocumentId> {
        let kind = self.for_path(path).map_or(PLAIN_KIND, |t| t.kind);
        let id = DocumentId::new(kind, path).ok()?;
        let relative = id.as_str().split_once(':')?.1;
        (!is_private(relative)).then_some(id)
    }

    /// The policy of a field of `doc`.
    pub fn policy(&self, doc: &DocumentId, field: &str) -> Policy {
        if field.len() <= MAX_FIELD_LEN && field.starts_with(MODEL_PREFIX) {
            return Policy::SHARED;
        }
        if field.starts_with(CARET_PREFIX) {
            return Policy::LOCAL.mode(Mode::PresenceOnly);
        }
        self.get(doc.kind()).map_or(Policy::LOCAL, |t| t.policy(field))
    }

    pub fn sharing(&self, field: &FieldRef) -> Sharing {
        Sharing::of(self.policy(&field.doc, &field.path))
    }
}

fn is_private(relative: &str) -> bool {
    relative.split('/').any(|seg| {
        let s = seg.to_ascii_lowercase();
        s == ".git" || s == ".pulsar" || s == ".env" || s.starts_with(".env.")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_match_whole_segments() {
        assert!(matches_path("a/*/c", "a/b/c"));
        assert!(!matches_path("a/*/c", "a/b/b/c"));
        assert!(!matches_path("a/*", "a"));
        assert!(matches_path("a/**", "a/b/c/d"));
        assert!(!matches_path("name", "names"));
    }

    #[test]
    fn private_paths_are_never_documents_and_unknown_files_are_plain() {
        let docs = DocumentRegistry::default();
        for p in [".env", "a/.env.local", ".git/config", ".pulsar/layout.json", "../x", "C:/x"] {
            assert_eq!(docs.document_id(p), None, "{p}");
        }
        let id = docs.document_id("maps\\a.level").unwrap();
        assert_eq!(id.as_str(), "file:maps/a.level");
        assert_eq!(docs.policy(&id, "text"), Policy::LOCAL);
    }
}
