mod diagnostics;
mod highlighter;
mod languages;
mod registry;

pub use diagnostics::*;
pub use highlighter::*;
pub use languages::*;
pub use registry::*;

static HOST_HIGHLIGHTER: std::sync::OnceLock<CodeHighlighter> = std::sync::OnceLock::new();

/// Gives every code view of the process the host's grammars: inputs in code
/// editor mode, Markdown code blocks and [`highlight_text`] ask it first and
/// use the built-in highlighter for a language it answers nothing for. The
/// host calls this once at start; later calls do nothing.
pub fn set_host_highlighter(highlighter: CodeHighlighter) {
    let _ = HOST_HIGHLIGHTER.set(highlighter);
}

pub(crate) fn host_highlighter() -> Option<CodeHighlighter> {
    HOST_HIGHLIGHTER.get().copied()
}

/// Colours `text` in `language` with `theme`, or `None` when it has no grammar
/// for that language.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CodeHighlighter {
    highlight: fn(
        &str,
        &str,
        &HighlightTheme,
    ) -> Option<Vec<(std::ops::Range<usize>, gpui::HighlightStyle)>>,
    revision: fn() -> u64,
}

impl CodeHighlighter {
    /// `revision` changes whenever the answers of `highlight` can change, such
    /// as when a grammar is enabled or disabled.
    pub const fn new(
        highlight: fn(
            &str,
            &str,
            &HighlightTheme,
        ) -> Option<Vec<(std::ops::Range<usize>, gpui::HighlightStyle)>>,
        revision: fn() -> u64,
    ) -> Self {
        Self {
            highlight,
            revision,
        }
    }

    pub(crate) fn highlight(
        self,
        language: &str,
        text: &str,
        theme: &HighlightTheme,
    ) -> Option<Vec<(std::ops::Range<usize>, gpui::HighlightStyle)>> {
        (self.highlight)(language, text, theme)
    }

    pub(crate) fn cache_key(self) -> (usize, u64) {
        (self.highlight as usize, (self.revision)())
    }
}
