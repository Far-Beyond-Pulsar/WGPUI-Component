mod diagnostics;
mod highlighter;
mod languages;
mod registry;

pub use diagnostics::*;
pub use highlighter::*;
pub use languages::*;
pub use registry::*;

/// Colours `text` in `language` with `theme`, or `None` when it has no grammar
/// for that language.
pub type CodeHighlighter =
    fn(&str, &str, &HighlightTheme) -> Option<Vec<(std::ops::Range<usize>, gpui::HighlightStyle)>>;
