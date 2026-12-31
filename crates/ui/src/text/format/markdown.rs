use gpui::SharedString;
#[cfg(not(target_family = "wasm"))]
use mermaid_rs_renderer::render as render_mermaid;
use once_cell::sync::Lazy;
use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag};
#[cfg(not(target_family = "wasm"))]
use ratex_layout::{layout, to_display_list, LayoutOptions};
#[cfg(not(target_family = "wasm"))]
use ratex_svg::{render_to_svg, SvgOptions};
#[cfg(not(target_family = "wasm"))]
use ratex_types::{color::Color, math_style::MathStyle};
use regex::Regex;
use std::{ops::Range, sync::Mutex};

use crate::{
    highlighter::HighlightTheme,
    text::{
        cache::Cache,
        node::{
            self, CodeBlock, ImageNode, InlineNode, LinkMark, NodeContext, Paragraph, Span, Table,
            TableRow, TextMark,
        },
        TextViewStyle,
    },
};

/// The formulas and diagrams kept. One that streams in adds an entry for each
/// unfinished version, so the oldest make room.
const SVGS: usize = 128;

static MATH_SVG_CACHE: Lazy<Mutex<Cache<String, SharedString>>> =
    Lazy::new(|| Mutex::new(Cache::new(SVGS)));
static MERMAID_SVG_CACHE: Lazy<Mutex<Cache<String, SharedString>>> =
    Lazy::new(|| Mutex::new(Cache::new(SVGS)));

/// Pixels per em of a rendered formula.
#[cfg(not(target_family = "wasm"))]
const MATH_FONT_SIZE: f64 = 18.0;

/// Stands for the text color until the theme's color is known. An unlikely
/// color, so a formula's own `\color{black}` is left alone.
#[cfg(not(target_family = "wasm"))]
const MATH_TEXT_COLOR: Color = Color {
    r: 1.0 / 255.0,
    g: 2.0 / 255.0,
    b: 3.0 / 255.0,
    a: 1.0,
};
#[cfg(not(target_family = "wasm"))]
const MATH_TEXT_COLOR_CSS: &str = "rgba(1,2,3,1)";

fn normalize_svg(svg: &str) -> String {
    static SVG_OPEN_TAG_RE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?s)^<svg\b([^>]*)>").expect("valid svg tag regex"));
    static STYLE_ATTR_RE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r#"\sstyle="[^"]*""#).expect("valid style attr regex"));
    static XLINK_HREF_RE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r#"\bxlink:href="#).expect("valid xlink href regex"));

    let Some(captures) = SVG_OPEN_TAG_RE.captures(svg) else {
        return svg.to_string();
    };

    let attributes = captures.get(1).map(|value| value.as_str()).unwrap_or("");

    // `vertical-align` is an HTML/CSS concern; remove inline style to avoid parser quirks.
    let normalized_attributes = STYLE_ATTR_RE.replace_all(attributes, "");
    let open_tag_end = captures.get(0).map(|value| value.end()).unwrap_or(0);

    let normalized = format!("<svg{}>{}", normalized_attributes, &svg[open_tag_end..]);

    // Some SVG renderers only honor `href` on <use>, not legacy `xlink:href`.
    XLINK_HREF_RE.replace_all(&normalized, "href=").into_owned()
}

#[cfg(not(target_family = "wasm"))]
fn render_math_svg(value: &str) -> Option<SharedString> {
    if let Some(cached) = MATH_SVG_CACHE.lock().ok()?.get(value) {
        return Some(cached);
    }

    let formula = ratex_parser::parse(value).ok()?;
    // The parser reports `$$x$$` on one line as inline math, so every formula
    // is drawn in display style.
    let options = LayoutOptions::default()
        .with_style(MathStyle::Display)
        .with_color(MATH_TEXT_COLOR);
    let svg = render_to_svg(
        &to_display_list(&layout(&formula, &options)),
        &SvgOptions {
            font_size: MATH_FONT_SIZE,
            padding: 1.0,
            stroke_width: 0.6,
            embed_glyphs: true,
            ..Default::default()
        },
    );

    // RaTeX sizes the image in `pt`, which would draw it a third too large.
    let svg: SharedString = svg
        .replacen("pt\"", "\"", 2)
        .replace(MATH_TEXT_COLOR_CSS, "currentColor")
        .into();

    if let Ok(mut cache) = MATH_SVG_CACHE.lock() {
        cache.insert(value.to_string(), svg.clone());
    }

    Some(svg)
}

#[cfg(not(target_family = "wasm"))]
fn render_mermaid_svg(value: &str) -> Option<SharedString> {
    if let Some(cached) = MERMAID_SVG_CACHE.lock().ok()?.get(value) {
        return Some(cached);
    }

    let svg: SharedString = normalize_svg(&render_mermaid(value).ok()?).into();

    if let Ok(mut cache) = MERMAID_SVG_CACHE.lock() {
        cache.insert(value.to_string(), svg.clone());
    }

    Some(svg)
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::{normalize_katex_default_delimiters, parse, render_math_svg};
    use crate::text::{node::Node, node::NodeContext, node::Paragraph};

    fn blocks(source: &str) -> Vec<Node> {
        let mut cx = NodeContext::default();
        let style = crate::text::TextViewStyle::default();
        let theme = crate::highlighter::HighlightTheme::default_dark();
        let node = parse(source, &style, &mut cx, &theme).expect("valid markdown");
        let Node::Root { children } = node else {
            panic!("expected markdown root");
        };
        children
    }

    fn parse_inline(source: &str) -> Paragraph {
        let Some(Node::Paragraph(paragraph)) = blocks(source).into_iter().next() else {
            panic!("expected markdown paragraph");
        };
        paragraph
    }

    fn links(source: &str) -> Vec<(String, String)> {
        parse_inline(source)
            .children
            .iter()
            .flat_map(|node| {
                node.marks.iter().filter_map(|(_, mark)| {
                    let link = mark.link.as_ref()?;
                    Some((node.text.to_string(), link.url.to_string()))
                })
            })
            .collect()
    }

    fn pair(text: &str, url: &str) -> (String, String) {
        (text.into(), url.into())
    }

    #[test]
    fn bare_urls_and_addresses_become_links() {
        assert_eq!(
            links("see https://a.dev/x_(y). Or www.b.dev, or me@c.dev!"),
            vec![
                pair("https://a.dev/x_(y)", "https://a.dev/x_(y)"),
                pair("www.b.dev", "http://www.b.dev"),
                pair("me@c.dev", "mailto:me@c.dev"),
            ]
        );
        assert!(links("`https://a.dev`").is_empty());
        assert_eq!(links("[https://a.dev](https://b.dev)").len(), 1);
    }

    #[test]
    fn reference_links_are_resolved() {
        assert_eq!(
            links("[text][ref]\n\n[ref]: https://a.dev"),
            vec![pair("text", "https://a.dev")]
        );
        assert!(matches!(
            blocks("[text][ref]\n\n[ref]: https://a.dev").last(),
            Some(Node::Definition { .. })
        ));
    }

    #[test]
    fn tight_task_lists_have_paragraphs_and_checkboxes() {
        let blocks = blocks("- [x] done\n- [ ] open\n  - nested");
        let [Node::List { children, .. }] = &blocks[..] else {
            panic!("expected one list");
        };
        let [Node::ListItem {
            checked: Some(true),
            spread: false,
            children: first,
        }, Node::ListItem {
            checked: Some(false),
            children: second,
            ..
        }] = &children[..]
        else {
            panic!("expected two task items: {children:?}");
        };
        assert!(matches!(&first[..], [Node::Paragraph(_)]));
        assert!(matches!(
            &second[..],
            [Node::Paragraph(_), Node::List { .. }]
        ));
    }

    #[test]
    fn tables_keep_their_header_and_alignment() {
        let blocks = blocks("| a | b |\n|:-:|--:|\n| 1 | 2 |");
        let [Node::Table(table)] = &blocks[..] else {
            panic!("expected a table");
        };
        assert_eq!(table.children.len(), 2);
        assert_eq!(table.column_aligns.len(), 2);
        assert_eq!(table.children[1].children.len(), 2);
    }

    #[test]
    fn display_math_on_its_own_lines_is_a_block() {
        let blocks = blocks("before\n$$\nx^2\n$$\nafter");
        let [Node::Paragraph(before), Node::Paragraph(math), Node::Paragraph(after)] = &blocks[..]
        else {
            panic!("expected three blocks: {blocks:?}");
        };
        assert_eq!(before.text_len(), "before".len());
        assert!(math.children[0]
            .image
            .as_ref()
            .is_some_and(|image| image.math_display_mode));
        assert_eq!(after.text_len(), "after".len());
    }

    #[test]
    fn callouts_are_recognized() {
        assert!(matches!(
            &blocks("> [!NOTE]\n> text")[..],
            [Node::Callout { .. }]
        ));
    }

    #[test]
    fn triple_asterisks_preserve_bold_and_italic() {
        let paragraph = parse_inline("***bold italic***");
        assert_eq!(paragraph.text_len(), "bold italic".len());
        assert!(paragraph
            .children
            .iter()
            .all(|node| { node.marks.iter().any(|(_, mark)| mark.bold && mark.italic) }));
    }

    #[test]
    fn nested_emphasis_preserves_outer_and_inner_marks() {
        let paragraph = parse_inline("**bold _and italic_**");
        let italic = paragraph
            .children
            .iter()
            .find(|node| node.text.as_ref() == "and italic")
            .expect("italic text run");
        assert!(italic
            .marks
            .iter()
            .any(|(_, mark)| mark.bold && mark.italic));

        let plain_bold = paragraph
            .children
            .iter()
            .find(|node| node.text.as_ref() == "bold ")
            .expect("bold text run");
        assert!(plain_bold.marks.iter().any(|(_, mark)| mark.bold));
        assert!(!plain_bold.marks.iter().any(|(_, mark)| mark.italic));
    }

    #[test]
    fn emphasis_keeps_inline_code_mark() {
        let paragraph = parse_inline("**bold `code`**");
        let code = paragraph
            .children
            .iter()
            .find(|node| node.text.as_ref() == "code")
            .expect("code text run");
        assert!(code.marks.iter().any(|(_, mark)| mark.bold && mark.code));
    }

    #[test]
    fn math_delimiter_normalization_skips_inline_code_spans() {
        assert_eq!(
            normalize_katex_default_delimiters("`\\(code\\)` and \\(math\\)"),
            "`\\(code\\)` and $math$"
        );
        assert_eq!(
            normalize_katex_default_delimiters("`` `\\(code\\)` ``"),
            "`` `\\(code\\)` ``"
        );
    }

    #[test]
    fn math_delimiter_normalization_skips_tilde_and_long_fences() {
        let source =
            "\\(outside\\)\n~~~math\n\\(tilde code\\)\n~~~\n````text\n\\(long fence\\)\n````\n";
        let expected =
            "$outside$\n~~~math\n\\(tilde code\\)\n~~~\n````text\n\\(long fence\\)\n````\n";
        assert_eq!(normalize_katex_default_delimiters(source), expected);
    }

    #[test]
    fn ordered_list_start_number_is_preserved() {
        let children = blocks("5. first\n6. second");
        let Node::List { start, .. } = &children[0] else {
            panic!("expected ordered list");
        };
        assert_eq!(*start, 5);
    }

    #[test]
    fn math_takes_the_text_color_and_keeps_its_own() {
        let svg = render_math_svg(r"\frac{a}{b} \color{red}{c}").expect("svg");
        assert!(svg.contains(r#"fill="currentColor""#));
        assert!(svg.contains("rgba(255,0,0,1)"));
        assert!(!svg.contains(super::MATH_TEXT_COLOR_CSS));
        assert!(!svg.contains("pt\""));
    }

    #[test]
    fn invalid_math_is_not_rendered() {
        assert!(render_math_svg(r"\frac{a}{").is_none());
    }
}

static BLOCK_DELIM_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\\\[(?s:(.*?))\\\]").expect("valid block math regex"));
static INLINE_DELIM_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\\\((.*?)\\\)").expect("valid inline math regex"));

fn normalize_katex_default_delimiters(raw: &str) -> String {
    fn normalize_text(segment: &str) -> String {
        // Convert KaTeX default delimiters to markdown-math delimiters.
        // \[...\] -> $$...$$, \(...\) -> $...$
        let with_blocks = BLOCK_DELIM_RE
            .replace_all(segment, |caps: &regex::Captures| {
                format!("$$\n{}\n$$", &caps[1])
            })
            .into_owned();

        INLINE_DELIM_RE
            .replace_all(&with_blocks, |caps: &regex::Captures| {
                format!("${}$", &caps[1])
            })
            .into_owned()
    }

    fn normalize_outside_code(segment: &str) -> String {
        let mut out = String::with_capacity(segment.len());
        let mut cursor = 0;

        while let Some(relative_start) = segment[cursor..].find('`') {
            let start = cursor + relative_start;
            out.push_str(&normalize_text(&segment[cursor..start]));

            let run_end = start
                + segment[start..]
                    .bytes()
                    .take_while(|byte| *byte == b'`')
                    .count();
            let run_len = run_end - start;

            // CommonMark code spans close with a backtick run of the same
            // length. Longer or shorter runs inside the span are content.
            let mut search = run_end;
            let mut closing = None;
            while let Some(relative_close) = segment[search..].find('`') {
                let close_start = search + relative_close;
                let close_end = close_start
                    + segment[close_start..]
                        .bytes()
                        .take_while(|byte| *byte == b'`')
                        .count();
                if close_end - close_start == run_len {
                    closing = Some(close_end);
                    break;
                }
                search = close_end;
            }

            out.push_str(&segment[start..closing.unwrap_or(run_end)]);
            cursor = closing.unwrap_or(run_end);
        }

        out.push_str(&normalize_text(&segment[cursor..]));
        out
    }

    fn fence_run(line: &str) -> Option<(u8, usize, usize)> {
        let indent = line.bytes().take_while(|byte| *byte == b' ').count();
        if indent > 3 {
            return None;
        }
        let rest = &line[indent..];
        let marker = *rest.as_bytes().first()?;
        if marker != b'`' && marker != b'~' {
            return None;
        }
        let count = rest.bytes().take_while(|byte| *byte == marker).count();
        (count >= 3).then_some((marker, count, indent + count))
    }

    fn closes_fence(line: &str, marker: u8, min_len: usize) -> bool {
        let Some((found_marker, count, end)) = fence_run(line) else {
            return false;
        };
        found_marker == marker && count >= min_len && line[end..].trim().is_empty()
    }

    // Keep fenced blocks untouched, including tilde fences and fences longer
    // than three backticks. Normalize inline code spans separately below.
    let mut out = String::with_capacity(raw.len());
    let mut outside_code = String::new();
    let mut fence: Option<(u8, usize)> = None;

    for line in raw.split_inclusive('\n') {
        if let Some((marker, min_len)) = fence {
            out.push_str(line);
            if closes_fence(
                line.trim_end_matches(|c| c == '\r' || c == '\n'),
                marker,
                min_len,
            ) {
                fence = None;
            }
        } else if let Some((marker, count, _)) =
            fence_run(line.trim_end_matches(|c| c == '\r' || c == '\n'))
        {
            out.push_str(&normalize_outside_code(&outside_code));
            outside_code.clear();
            out.push_str(line);
            fence = Some((marker, count));
        } else {
            outside_code.push_str(line);
        }
    }

    out.push_str(&normalize_outside_code(&outside_code));
    out
}

/// Parse Markdown into a tree of nodes.
pub(crate) fn parse(
    raw: &str,
    style: &TextViewStyle,
    cx: &mut NodeContext,
    highlight_theme: &HighlightTheme,
) -> Result<node::Node, SharedString> {
    let normalized = normalize_katex_default_delimiters(raw);
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH;
    let parser = Parser::new_ext(&normalized, options);

    let mut definitions: Vec<_> = parser
        .reference_definitions()
        .iter()
        .map(|(label, def)| {
            let link = LinkMark {
                url: def.dest.to_string().into(),
                identifier: Some(label.to_lowercase().into()),
                title: def.title.as_ref().map(|title| title.to_string().into()),
            };
            (def.span.start, link)
        })
        .collect();
    definitions.sort_by_key(|(start, _)| *start);

    let mut stack = vec![Md::new(Kind::Root, 0..normalized.len())];
    for (event, range) in parser.into_offset_iter() {
        let kind = match event {
            Event::Start(tag) => {
                stack.push(Md::new(Kind::Tag(tag), range));
                continue;
            }
            Event::End(_) => {
                if let Some(done) = stack.pop() {
                    push(&mut stack, done);
                }
                continue;
            }
            Event::Text(text) => Kind::Text(text.into_string()),
            Event::SoftBreak => Kind::Text("\n".into()),
            Event::HardBreak => Kind::HardBreak,
            Event::Code(code) => Kind::Code(code.into_string()),
            Event::InlineMath(math) => Kind::InlineMath(math.into_string()),
            Event::DisplayMath(math) => Kind::DisplayMath(math.trim().to_string()),
            Event::Html(html) | Event::InlineHtml(html) => Kind::Html(html.into_string()),
            Event::FootnoteReference(label) => Kind::Footnote(label.to_lowercase()),
            Event::TaskListMarker(checked) => Kind::Task(checked),
            Event::Rule => Kind::Rule,
        };
        push(&mut stack, Md::new(kind, range));
    }
    let Some(mut root) = stack.pop() else {
        return Err("unbalanced markdown events".into());
    };
    linkify(&mut root);

    let mut definitions = definitions.into_iter().peekable();
    let mut children = Vec::new();
    let mut blocks = Vec::new();
    for child in group_blocks(root.children) {
        while let Some((_, link)) = definitions.next_if(|(start, _)| *start < child.range.start) {
            blocks.push(Err(link));
        }
        blocks.push(Ok(child));
    }
    blocks.extend(definitions.map(|(_, link)| Err(link)));
    for block in blocks {
        match block {
            Ok(md) => {
                let node = to_node(md, &normalized, style, cx, highlight_theme);
                children.push(node);
            }
            Err(link) => children.push(definition(link, cx)),
        }
    }

    Ok(node::Node::Root { children })
}

fn definition(link: LinkMark, cx: &mut NodeContext) -> node::Node {
    let identifier = link.identifier.clone().unwrap_or_default();
    cx.add_ref(identifier.clone(), link.clone());
    node::Node::Definition {
        identifier,
        url: link.url,
        title: link.title,
    }
}

/// A parsed element and what it contains. `pulldown-cmark` gives a flat list
/// of events, so this is the tree built from them.
struct Md<'a> {
    kind: Kind<'a>,
    range: Range<usize>,
    children: Vec<Md<'a>>,
}

enum Kind<'a> {
    Root,
    Tag(Tag<'a>),
    Text(String),
    Code(String),
    InlineMath(String),
    DisplayMath(String),
    Html(String),
    Footnote(String),
    Task(bool),
    HardBreak,
    Rule,
}

impl<'a> Md<'a> {
    fn new(kind: Kind<'a>, range: Range<usize>) -> Self {
        Self {
            kind,
            range,
            children: Vec::new(),
        }
    }

    fn is_inline(&self) -> bool {
        match &self.kind {
            Kind::Tag(tag) => matches!(
                tag,
                Tag::Emphasis
                    | Tag::Strong
                    | Tag::Strikethrough
                    | Tag::Link { .. }
                    | Tag::Image { .. }
            ),
            Kind::Root | Kind::Rule => false,
            _ => true,
        }
    }

    /// The text of this element and what it contains, without formatting.
    fn plain_text(&self) -> String {
        match &self.kind {
            Kind::Text(text)
            | Kind::Code(text)
            | Kind::InlineMath(text)
            | Kind::DisplayMath(text)
            | Kind::Html(text) => text.clone(),
            Kind::HardBreak => "\n".into(),
            _ => self.children.iter().map(Md::plain_text).collect(),
        }
    }
}

/// Add `node` to the innermost open element. Text comes in pieces (around
/// brackets and line ends, say), which are joined here.
fn push<'a>(stack: &mut [Md<'a>], node: Md<'a>) {
    let Some(parent) = stack.last_mut() else {
        return;
    };
    if let Kind::Text(text) = &node.kind {
        if let Some(Md {
            kind: Kind::Text(last),
            range,
            ..
        }) = parent.children.last_mut()
        {
            last.push_str(text);
            range.end = node.range.end;
            return;
        }
    }
    parent.children.push(node);
}

/// Make links of the bare URLs and e-mail addresses in the text, as GitHub
/// does. `pulldown-cmark` leaves them as text.
fn linkify(node: &mut Md) {
    static AUTOLINK_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(
            r"(?:https?://|www\.)[^\s<]+|[A-Za-z0-9._+-]+@[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)+",
        )
        .expect("valid autolink regex")
    });

    if matches!(
        node.kind,
        Kind::Tag(Tag::Link { .. } | Tag::Image { .. } | Tag::CodeBlock(_) | Tag::HtmlBlock)
    ) {
        return;
    }

    let mut children = Vec::with_capacity(node.children.len());
    for mut child in std::mem::take(&mut node.children) {
        let Kind::Text(text) = &child.kind else {
            linkify(&mut child);
            children.push(child);
            continue;
        };

        let range = child.range.clone();
        let mut done = 0;
        for found in AUTOLINK_RE.find_iter(text) {
            let before = text[..found.start()].chars().next_back();
            if before.is_some_and(|c| !c.is_whitespace() && !"*_~(".contains(c)) {
                continue;
            }
            let link = trim_link(found.as_str());
            let url = if link.starts_with("http://") || link.starts_with("https://") {
                link.to_string()
            } else if link.starts_with("www.") {
                format!("http://{link}")
            } else {
                format!("mailto:{link}")
            };

            if found.start() > done {
                let plain = text[done..found.start()].to_string();
                children.push(Md::new(Kind::Text(plain), range.clone()));
            }
            let tag = Tag::Link {
                link_type: LinkType::Autolink,
                dest_url: url.into(),
                title: "".into(),
                id: "".into(),
            };
            let mut node = Md::new(Kind::Tag(tag), range.clone());
            node.children
                .push(Md::new(Kind::Text(link.to_string()), range.clone()));
            children.push(node);
            done = found.start() + link.len();
        }

        if done == 0 {
            children.push(child);
        } else if done < text.len() {
            children.push(Md::new(Kind::Text(text[done..].to_string()), range));
        }
    }
    node.children = children;
}

/// Punctuation at the end of a bare URL belongs to the sentence, and so does a
/// closing parenthesis that has no opening one in the URL.
fn trim_link(mut link: &str) -> &str {
    loop {
        let unopened = link.ends_with(')') && link.matches('(').count() < link.matches(')').count();
        if unopened || link.ends_with(|c| "?!.,:;*_~'\"".contains(c)) {
            link = &link[..link.len() - 1];
        } else {
            return link;
        }
    }
}

/// Put runs of inline elements (the content of a tight list item) into
/// paragraphs, and give a formula on lines of its own a block of its own.
fn group_blocks(children: Vec<Md>) -> Vec<Md> {
    fn flush<'a>(run: &mut Vec<Md<'a>>, blocks: &mut Vec<Md<'a>>) {
        // The line ends next to a block formula are not part of the text.
        if let Some(Md {
            kind: Kind::Text(text),
            ..
        }) = run.first_mut()
        {
            *text = text.trim_start_matches('\n').to_string();
        }
        if let Some(Md {
            kind: Kind::Text(text),
            ..
        }) = run.last_mut()
        {
            text.truncate(text.trim_end_matches('\n').len());
        }
        run.retain(|md| !matches!(&md.kind, Kind::Text(text) if text.is_empty()));

        let (Some(first), Some(last)) = (run.first(), run.last()) else {
            return;
        };
        let range = first.range.start..last.range.end;
        let mut paragraph = Md::new(Kind::Tag(Tag::Paragraph), range);
        paragraph.children = std::mem::take(run);
        blocks.push(paragraph);
    }

    /// Split the paragraph's children at the formulas that fill a line.
    fn add_inline<'a>(children: Vec<Md<'a>>, run: &mut Vec<Md<'a>>, blocks: &mut Vec<Md<'a>>) {
        let mut children = children.into_iter().peekable();
        while let Some(child) = children.next() {
            let own_line = matches!(child.kind, Kind::DisplayMath(_))
                && run
                    .last()
                    .is_none_or(|md| matches!(&md.kind, Kind::Text(t) if t.ends_with('\n')))
                && children
                    .peek()
                    .is_none_or(|md| matches!(&md.kind, Kind::Text(t) if t.starts_with('\n')));
            if own_line {
                flush(run, blocks);
                blocks.push(child);
            } else {
                run.push(child);
            }
        }
    }

    let mut blocks = Vec::new();
    let mut run = Vec::new();
    for child in children {
        if matches!(child.kind, Kind::Tag(Tag::Paragraph)) {
            flush(&mut run, &mut blocks);
            add_inline(child.children, &mut run, &mut blocks);
            flush(&mut run, &mut blocks);
        } else if child.is_inline() {
            run.push(child);
        } else {
            flush(&mut run, &mut blocks);
            blocks.push(child);
        }
    }
    flush(&mut run, &mut blocks);
    blocks
}

fn parse_table_row(children: &[Md], table: &mut Table, cx: &mut NodeContext) {
    let mut row = TableRow::default();
    for cell in children {
        let mut paragraph = Paragraph::default();
        for child in &cell.children {
            parse_paragraph(&mut paragraph, child, cx);
        }
        row.children.push(node::TableCell {
            children: paragraph,
            ..Default::default()
        });
    }
    table.children.push(row);
}

fn parse_paragraph(paragraph: &mut Paragraph, node: &Md, cx: &mut NodeContext) -> String {
    paragraph.set_span(Span {
        start: node.range.start,
        end: node.range.end,
    });

    let mut text = String::new();

    match &node.kind {
        Kind::Tag(Tag::Paragraph) => {
            for child in &node.children {
                text.push_str(&parse_paragraph(paragraph, child, cx));
            }
        }
        Kind::Text(value) => {
            text = value.clone();
            paragraph.push_str(value)
        }
        Kind::HardBreak => {
            text = "\n".to_owned();
            paragraph.push_str(&text)
        }
        Kind::Tag(Tag::Emphasis) => {
            let mark = TextMark::default().italic();
            text = parse_children_with_mark(paragraph, &node.children, mark, cx);
        }
        Kind::Tag(Tag::Strong) => {
            let mark = TextMark::default().bold();
            text = parse_children_with_mark(paragraph, &node.children, mark, cx);
        }
        Kind::Tag(Tag::Strikethrough) => {
            let mark = TextMark::default().strikethrough();
            text = parse_children_with_mark(paragraph, &node.children, mark, cx);
        }
        Kind::Code(value) => {
            text = value.clone();
            paragraph.push(
                InlineNode::new(&text).marks(vec![(0..text.len(), TextMark::default().code())]),
            );
        }
        Kind::Tag(Tag::Link {
            dest_url, title, ..
        }) => {
            let link_mark = Some(LinkMark {
                url: dest_url.to_string().into(),
                title: (!title.is_empty()).then(|| title.to_string().into()),
                ..Default::default()
            });

            let mut child_paragraph = Paragraph::default();
            for child in &node.children {
                text.push_str(&parse_paragraph(&mut child_paragraph, child, cx));
            }

            // FIXME: GPUI InteractiveText does not support inline images yet.
            // So here we push images to the paragraph directly.
            for child in child_paragraph.children.iter_mut() {
                if let Some(image) = child.image.as_mut() {
                    image.link = link_mark.clone();
                }

                child.marks.push((
                    0..child.text.len(),
                    TextMark {
                        link: link_mark.clone(),
                        ..Default::default()
                    },
                ));
            }

            paragraph.merge(child_paragraph);
        }
        Kind::Tag(Tag::Image {
            dest_url, title, ..
        }) => {
            text = node.plain_text();
            paragraph.push_image(ImageNode {
                url: dest_url.to_string().into(),
                title: (!title.is_empty()).then(|| title.to_string().into()),
                alt: Some(text.clone().into()),
                ..Default::default()
            });
        }
        Kind::InlineMath(value) | Kind::DisplayMath(value) => {
            text = value.clone();
            #[cfg(not(target_family = "wasm"))]
            if let Some(svg) = render_math_svg(value) {
                paragraph.push_image(ImageNode {
                    url: value.clone().into(),
                    alt: Some(value.clone().into()),
                    title: Some(value.clone().into()),
                    math_tex: Some(value.clone().into()),
                    math_svg: Some(svg),
                    math_display_mode: false,
                    ..Default::default()
                });
                return text;
            }
            paragraph.push(
                InlineNode::new(&text).marks(vec![(0..text.len(), TextMark::default().code())]),
            );
        }
        Kind::Html(value) => match super::html::parse(value, cx) {
            Ok(el) => match el {
                node::Node::Break { .. } => {
                    text = "\n".to_owned();
                    paragraph.push(InlineNode::new(&text));
                }
                node::Node::Paragraph(html_paragraph) => {
                    text = html_paragraph
                        .children
                        .iter()
                        .map(|child| child.text.as_ref())
                        .collect();
                    paragraph.merge(html_paragraph);
                }
                other => {
                    if cfg!(debug_assertions) {
                        tracing::warn!("unsupported inline html tag: {:#?}", other);
                    }
                    text = value.clone();
                    paragraph.push_str(&text);
                }
            },
            Err(err) => {
                if cfg!(debug_assertions) {
                    tracing::warn!("failed parsing html: {:#?}", err);
                }

                text = value.clone();
                paragraph.push_str(&text);
            }
        },
        Kind::Footnote(label) => {
            let prefix = format!("[{}]", label);
            text = prefix.clone();
            paragraph.push(InlineNode::new(&prefix).marks(vec![(
                0..prefix.len(),
                TextMark {
                    italic: true,
                    ..Default::default()
                },
            )]));
        }
        _ => {
            if cfg!(debug_assertions) {
                tracing::warn!("unsupported inline node at {:?}", node.range);
            }
        }
    }

    text
}

/// Parse a formatting node without flattening its children. Flattening loses
/// nested marks (`***bold italic***`) and inline objects such as code and links.
fn parse_children_with_mark(
    paragraph: &mut Paragraph,
    children: &[Md],
    mark: TextMark,
    cx: &mut NodeContext,
) -> String {
    let mut text = String::new();
    let mut parsed_children = Paragraph::default();
    for child in children {
        text.push_str(&parse_paragraph(&mut parsed_children, child, cx));
    }

    for mut child in parsed_children.children {
        let len = child.text.len();
        if len > 0 {
            let has_full_range_mark = child
                .marks
                .last()
                .is_some_and(|(range, _)| range.start == 0 && range.end == len);
            if has_full_range_mark {
                let (_, existing) = child.marks.last_mut().expect("checked above");
                existing.bold |= mark.bold;
                existing.italic |= mark.italic;
                existing.strikethrough |= mark.strikethrough;
                existing.code |= mark.code;
                if mark.link.is_some() {
                    existing.link = mark.link.clone();
                }
            } else {
                child.marks.push((0..len, mark.clone()));
            }
        }
        paragraph.push(child);
    }

    text
}

/// Detect whether a blockquote's first paragraph is a GitHub callout (e.g.
/// `> [!WARNING]`). Returns the callout kind and any text on that first line
/// that follows the `]` (usually empty).
fn callout_of(children: &[Md]) -> Option<(crate::text::node::CalloutKind, String)> {
    let first = children.first()?;
    if !matches!(first.kind, Kind::Tag(Tag::Paragraph)) {
        return None;
    }
    callout_kind_and_remainder(&first.plain_text())
}

fn callout_kind_and_remainder(text: &str) -> Option<(crate::text::node::CalloutKind, String)> {
    let trimmed = text.trim_start();
    let lower = trimmed.to_ascii_lowercase();

    let kinds = [
        ("note", crate::text::node::CalloutKind::Note),
        ("tip", crate::text::node::CalloutKind::Tip),
        ("important", crate::text::node::CalloutKind::Important),
        ("warning", crate::text::node::CalloutKind::Warning),
        ("caution", crate::text::node::CalloutKind::Caution),
    ];

    for (keyword, kind) in kinds {
        let token = format!("[!{}]", keyword);
        if lower.starts_with(&token) {
            let rest = trimmed[token.len()..].trim_start();
            return Some((kind, rest.to_string()));
        }
    }
    None
}

fn to_node(
    md: Md,
    source: &str,
    style: &TextViewStyle,
    cx: &mut NodeContext,
    highlight_theme: &HighlightTheme,
) -> node::Node {
    let range = md.range.clone();
    let mut blocks = |children: Vec<Md>, cx: &mut NodeContext| -> Vec<node::Node> {
        group_blocks(children)
            .into_iter()
            .map(|c| to_node(c, source, style, cx, highlight_theme))
            .collect()
    };
    let code_block = |code: String, lang: Option<SharedString>| {
        node::Node::CodeBlock(CodeBlock::new(code.into(), lang, style, highlight_theme))
    };

    match md.kind {
        Kind::Tag(Tag::Paragraph) => {
            let mut paragraph = Paragraph::default();
            for child in &md.children {
                parse_paragraph(&mut paragraph, child, cx);
            }
            node::Node::Paragraph(paragraph)
        }
        Kind::Tag(Tag::BlockQuote(_)) => {
            let mut children = group_blocks(md.children);
            // GitHub-flavored callout/alerts like `> [!NOTE]`.
            if let Some((kind, remainder)) = callout_of(&children) {
                children.remove(0);
                let mut nodes: Vec<node::Node> = Vec::new();
                if !remainder.is_empty() {
                    nodes.push(node::Node::Paragraph(node::Paragraph::new(remainder)));
                }
                nodes.extend(
                    blocks(children, cx)
                        .into_iter()
                        .filter(|n| !matches!(n, node::Node::Unknown)),
                );
                node::Node::Callout {
                    kind,
                    children: nodes,
                }
            } else {
                node::Node::Blockquote {
                    children: blocks(children, cx),
                }
            }
        }
        Kind::Tag(Tag::List(start)) => node::Node::List {
            ordered: start.is_some(),
            start: start.unwrap_or(1) as usize,
            children: md
                .children
                .into_iter()
                .map(|c| to_node(c, source, style, cx, highlight_theme))
                .collect(),
        },
        Kind::Tag(Tag::Item) => {
            let mut children = md.children;
            let mut checked = None;
            // A task's marker is the first element of the item, or of the
            // item's first paragraph when the list has blank lines.
            let marker_in = match children.first() {
                Some(Md {
                    kind: Kind::Tag(Tag::Paragraph),
                    ..
                }) => children.first_mut().map(|p| &mut p.children),
                _ => Some(&mut children),
            };
            if let Some(list) = marker_in {
                if let Some(Md {
                    kind: Kind::Task(value),
                    ..
                }) = list.first()
                {
                    checked = Some(*value);
                    list.remove(0);
                }
            }
            let children = group_blocks(children);
            // Spread out if a blank line separates two parts of the item.
            let spread = children.windows(2).any(|pair| {
                source[pair[0].range.start..pair[1].range.start]
                    .split('\n')
                    .rev()
                    .nth(1)
                    .is_some_and(|line| line.trim_matches([' ', '\t', '\r', '>']).is_empty())
            });
            node::Node::ListItem {
                children: blocks(children, cx),
                spread,
                checked,
            }
        }
        Kind::Tag(Tag::CodeBlock(kind)) => {
            let mut code: String = md.children.iter().map(Md::plain_text).collect();
            if code.ends_with('\n') {
                code.pop();
            }
            let lang: Option<SharedString> = match kind {
                CodeBlockKind::Fenced(info) => info
                    .split_whitespace()
                    .next()
                    .map(|lang| lang.to_string().into()),
                CodeBlockKind::Indented => None,
            };

            #[cfg(not(target_family = "wasm"))]
            if lang
                .as_ref()
                .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid"))
            {
                if let Some(svg) = render_mermaid_svg(&code) {
                    let mut paragraph = Paragraph::default();
                    paragraph.push_image(ImageNode {
                        url: code.clone().into(),
                        alt: Some(code.clone().into()),
                        title: Some(code.clone().into()),
                        mermaid_code: Some(code.into()),
                        mermaid_svg: Some(svg),
                        ..Default::default()
                    });
                    return node::Node::Paragraph(paragraph);
                }
            }
            code_block(code, lang)
        }
        Kind::Tag(Tag::Heading { level, .. }) => {
            let mut paragraph = Paragraph::default();
            for child in &md.children {
                parse_paragraph(&mut paragraph, child, cx);
            }
            node::Node::Heading {
                level: level as u8,
                children: paragraph,
            }
        }
        Kind::DisplayMath(value) => {
            #[cfg(not(target_family = "wasm"))]
            if let Some(svg) = render_math_svg(&value) {
                let mut paragraph = Paragraph::default();
                paragraph.push_image(ImageNode {
                    url: value.clone().into(),
                    alt: Some(value.clone().into()),
                    title: Some(value.clone().into()),
                    math_tex: Some(value.clone().into()),
                    math_svg: Some(svg),
                    math_display_mode: true,
                    ..Default::default()
                });
                return node::Node::Paragraph(paragraph);
            }
            code_block(value, None)
        }
        Kind::Tag(Tag::HtmlBlock) => {
            let html: String = md.children.iter().map(Md::plain_text).collect();
            let html = html.trim_end_matches('\n');
            match super::html::parse(html, cx) {
                Ok(el) => el,
                Err(err) => {
                    if cfg!(debug_assertions) {
                        tracing::warn!("error parsing html: {:#?}", err);
                    }

                    node::Node::Paragraph(Paragraph::new(html.to_string()))
                }
            }
        }
        Kind::Rule => node::Node::Divider,
        Kind::Tag(Tag::Table(aligns)) => {
            let mut table = Table::default();
            table.column_aligns = aligns.into_iter().map(Into::into).collect();
            // The head holds the header's cells, and each row after it one row.
            for row in &md.children {
                parse_table_row(&row.children, &mut table, cx);
            }
            node::Node::Table(table)
        }
        Kind::Tag(Tag::FootnoteDefinition(label)) => {
            let mut paragraph = Paragraph::default();
            let prefix = format!("[{}]: ", label.to_lowercase());
            paragraph.push(InlineNode::new(&prefix).marks(vec![(
                0..prefix.len(),
                TextMark {
                    italic: true,
                    ..Default::default()
                },
            )]));

            for child in &md.children {
                parse_paragraph(&mut paragraph, child, cx);
            }
            node::Node::Paragraph(paragraph)
        }
        _ => {
            if cfg!(debug_assertions) {
                tracing::warn!("unsupported node at {:?}", range);
            }
            node::Node::Unknown
        }
    }
}
