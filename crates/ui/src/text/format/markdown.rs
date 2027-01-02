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
use std::{borrow::Cow, ops::Range, sync::Mutex};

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
    use crate::text::format::outline::outline;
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

    /// Every feature of `testdata/features.md` is parsed into the same tree as
    /// with the parser used before, but for hard line breaks, which are now
    /// kept, soft ones, which are now spaces, and dollar amounts, which are no
    /// longer a formula.
    #[test]
    fn every_feature_keeps_its_structure() {
        let mut cx = NodeContext::default();
        let style = crate::text::TextViewStyle::default();
        let theme = crate::highlighter::HighlightTheme::default_dark();
        let source = include_str!("testdata/features.md").replace("\r\n", "\n");
        let node = parse(&source, &style, &mut cx, &theme).expect("valid markdown");
        let expected = include_str!("testdata/features.txt").replace("\r\n", "\n");
        assert_eq!(outline(&node, &cx), expected);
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

    /// The text of each block that is a paragraph.
    fn texts(blocks: &[Node]) -> Vec<String> {
        blocks
            .iter()
            .filter_map(|block| match block {
                Node::Paragraph(p) => Some(p.children.iter().map(|c| c.text.as_ref()).collect()),
                _ => None,
            })
            .collect()
    }

    /// The formula of a block that is one.
    fn formula(block: &Node) -> &str {
        let Node::Paragraph(paragraph) = block else {
            panic!("expected a formula: {block:?}");
        };
        let image = paragraph.children[0].image.as_ref().expect("an image");
        assert!(image.math_svg.is_some());
        image.math_tex.as_deref().expect("the formula's source")
    }

    #[test]
    fn a_math_block_holds_any_line() {
        let found = blocks("$$\na\n\n=\nb\n$$\n\nafter");
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(formula(&found[0]), "a\n\n=\nb");

        let found = blocks("\\[\nx = 1\n\\]");
        assert_eq!(formula(&found[0]), "\nx = 1\n");
    }

    #[test]
    fn an_unfinished_math_block_is_a_formula() {
        assert_eq!(formula(&blocks("$$\nx^2")[0]), "x^2");

        // It ends with the quote or the list item that holds it.
        let found = blocks("> $$\n> q\nafter");
        assert_eq!(texts(&found), ["after"]);
        let found = blocks("- $$\n  open\nout");
        assert_eq!(texts(&found), ["out"]);
    }

    #[test]
    fn dollars_in_code_and_prose_are_text() {
        for source in ["```\n$$\n```", "~~~\n$$\n~~~", "    $$\n    x"] {
            assert!(
                matches!(&blocks(source)[..], [Node::CodeBlock(_)]),
                "{source:?}"
            );
        }
        assert_eq!(parse_inline("Costs $5 and $10").children.len(), 1);
    }

    #[test]
    fn a_formula_in_a_line_stays_in_its_paragraph() {
        assert_eq!(blocks("text\n$$x$$\nmore").len(), 1);
    }

    #[test]
    fn a_code_span_keeps_its_line_ends() {
        for (source, code) in [
            ("a `one\ntwo` b", "one\ntwo"),
            ("> c `three\n> four` d", "three\nfour"),
            ("- e `five\n  six\n  seven` f", "five\nsix\nseven"),
        ] {
            let mut found = blocks(source);
            while let Some(
                Node::List { children, .. }
                | Node::ListItem { children, .. }
                | Node::Blockquote { children },
            ) = found.pop()
            {
                found = children;
                if matches!(found.last(), Some(Node::Paragraph(_))) {
                    break;
                }
            }
            let text = match found.pop() {
                Some(Node::Paragraph(paragraph)) => paragraph,
                _ => parse_inline(source),
            };
            assert_eq!(text.children[1].text.as_ref(), code, "{source:?}");
        }
    }

    #[test]
    fn hard_breaks_are_kept() {
        assert_eq!(texts(&blocks("a  \nb\\\nc")), ["a\nb\nc"]);
        assert_eq!(texts(&blocks("a<br>\nb")), ["a\nb"]);
    }

    /// The text of every paragraph, including those in lists and quotes.
    fn nested_texts(blocks: &[Node]) -> Vec<String> {
        blocks
            .iter()
            .flat_map(|block| match block {
                Node::List { children, .. }
                | Node::ListItem { children, .. }
                | Node::Blockquote { children } => nested_texts(children),
                _ => texts(std::slice::from_ref(block)),
            })
            .collect()
    }

    #[test]
    fn a_soft_break_is_a_space() {
        for source in [
            "one\ntwo three",
            "one\r\ntwo three",
            "- one\n  two three",
            "- one\ntwo three",
            "> one\n> two three",
            "> one\ntwo three",
            "**one**\n[two](https://a.dev) three",
            "[one](https://a.dev)\n**two** three",
            "**one\ntwo** three",
            "`one`\n*two* three",
        ] {
            assert_eq!(
                nested_texts(&blocks(source)),
                ["one two three"],
                "{source:?}"
            );
        }
    }

    #[test]
    fn a_soft_break_in_chinese_or_japanese_is_nothing() {
        for (source, text) in [
            ("中文\n汉字", "中文汉字"),
            ("ひら\nカナ", "ひらカナ"),
            ("**中文**\n[汉字](https://a.dev)", "中文汉字"),
            ("中文\nword", "中文 word"),
            ("word\n中文", "word 中文"),
            ("한국\n어", "한국 어"),
        ] {
            assert_eq!(nested_texts(&blocks(source)), [text], "{source:?}");
        }
    }

    #[test]
    fn links_are_found_where_github_finds_them() {
        assert_eq!(links("<a@b.dev>"), [pair("a@b.dev", "mailto:a@b.dev")]);
        assert_eq!(
            links("\"https://a.dev\" x.https://b.dev HTTP://c.dev"),
            [
                pair("https://a.dev", "https://a.dev"),
                pair("https://b.dev", "https://b.dev"),
                pair("HTTP://c.dev", "HTTP://c.dev"),
            ]
        );
        assert!(links("ahttps://a.dev x.www.b.dev /c@d.dev").is_empty());
    }

    #[test]
    fn a_short_table_row_is_not_padded() {
        let found = blocks("| a | b | c |\n|---|---|---|\n| | x | |\n|| y\n| z |");
        let [Node::Table(table)] = &found[..] else {
            panic!("expected a table: {found:?}");
        };
        let cells: Vec<_> = table.children.iter().map(|r| r.children.len()).collect();
        assert_eq!(cells, [3, 3, 2, 1]);
    }

    #[test]
    fn a_task_box_needs_text_after_it() {
        for source in ["- [ ]", "- [x]\n  - nested"] {
            let found = blocks(source);
            let [Node::List { children, .. }] = &found[..] else {
                panic!("expected a list");
            };
            let [Node::ListItem {
                checked: None,
                children,
                ..
            }] = &children[..]
            else {
                panic!("expected an item without a box: {children:?}");
            };
            assert_eq!(texts(children), [&source[2..5]]);
        }
    }

    #[test]
    fn footnotes_show_their_labels() {
        assert_eq!(
            texts(&blocks("a[^One]\n\n[^One]: first\n\n    second")),
            ["a[one]", "[one]: firstsecond"]
        );
    }

    #[test]
    fn nested_and_loose_lists_keep_their_shape() {
        let found = blocks("- a\n  1. b\n\n- c\n\n  d");
        let [Node::List {
            ordered: false,
            children,
            ..
        }] = &found[..]
        else {
            panic!("expected one list: {found:?}");
        };
        let [Node::ListItem {
            children: first, ..
        }, Node::ListItem {
            children: second,
            spread: true,
            ..
        }] = &children[..]
        else {
            panic!("expected two items: {children:?}");
        };
        assert!(matches!(
            &first[..],
            [Node::Paragraph(_), Node::List { ordered: true, .. }]
        ));
        assert_eq!(texts(second), ["c", "d"]);
    }

    #[test]
    fn code_blocks_are_fenced_or_indented() {
        for source in ["```rust title\nx\n```", "~~~\nx\n~~~", "    x"] {
            assert!(
                matches!(&blocks(source)[..], [Node::CodeBlock(_)]),
                "{source:?}"
            );
        }
    }

    #[test]
    fn inline_html_is_read() {
        let paragraph = parse_inline("a <b>b</b><br>c");
        let text: String = paragraph.children.iter().map(|c| c.text.as_ref()).collect();
        assert!(text.contains('\n') && !text.contains("<br>"), "{text:?}");
    }

    #[test]
    fn images_and_reference_images_are_shown() {
        for source in ["![alt](i.png \"T\")", "![alt][i]\n\n[i]: i.png \"T\""] {
            let paragraph = parse_inline(source);
            let image = paragraph.children[0].image.as_ref().expect("an image");
            assert_eq!(image.url.to_string(), "i.png");
            assert_eq!(image.alt.as_deref(), Some("alt"));
            assert_eq!(image.title.as_deref(), Some("T"));
        }
    }

    #[test]
    fn a_mermaid_fence_is_a_diagram() {
        let paragraph = parse_inline("```mermaid\ngraph TD\n  A-->B\n```");
        let image = paragraph.children[0].image.as_ref().expect("a diagram");
        assert!(image.mermaid_svg.is_some());
    }

    #[test]
    fn every_unfinished_answer_parses() {
        let answer = "# T\n\n1. [x] `a\nb` [l](https://a.dev) é\n\n\\[\ny\n\\]\n\n\
                      | a |\n|---|\n| 1 |\n\n> [!NOTE]\n> n[^1]\n\n```rust\nlet a;\n```";
        for (end, _) in answer.char_indices() {
            blocks(&answer[..end]);
        }
    }

    #[test]
    fn bare_links_need_a_domain() {
        for source in [
            "the http://, https:// schemes",
            "http://] http://_ www. www.) (www.)",
            "a@b.dev_ a@b.c1 http://a.b_c",
            "<b>www.a.dev",
        ] {
            assert_eq!(links(source), [], "{source:?}");
        }
        assert_eq!(
            links("[see http://a.dev]; or http://b.dev;"),
            [
                pair("http://a.dev", "http://a.dev"),
                pair("http://b.dev", "http://b.dev"),
            ]
        );
        assert_eq!(
            links("http://localhost:8080/a_b"),
            [pair(
                "http://localhost:8080/a_b",
                "http://localhost:8080/a_b"
            )]
        );
    }

    #[test]
    fn a_formula_in_parentheses_may_have_spaces_inside() {
        let paragraph = parse_inline("\\( a + b \\)");
        let image = paragraph.children[0].image.as_ref().expect("a formula");
        assert_eq!(image.math_tex.as_deref(), Some("a + b"));
    }

    #[test]
    fn dollars_in_other_blocks_stay_dollars() {
        // After a tab, they are indented code.
        let found = blocks("\t$$");
        let [Node::CodeBlock(code)] = &found[..] else {
            panic!("expected code: {found:?}");
        };
        assert_eq!(code.source(), "$$");

        let shown = format!("{:?}", blocks("<div>\n$$\nx\n$$\n</div>"));
        assert!(shown.contains("$$") && !shown.contains("~~~"), "{shown}");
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
                // `$ x $` is not a formula, unlike `\( x \)`.
                match caps[1].trim() {
                    "" => caps[0].to_string(),
                    math => format!("${math}$"),
                }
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

/// The fence that `fence_math` writes.
const MATH_TILDES: &str = "~~~~~~~~~~~~";

/// The info string of the fences that `fence_math` writes. Nothing typed has it.
const MATH_FENCE: &str = "\u{1}math";

/// Write each `$$` block as a code fence. `pulldown-cmark` reads `$$` only
/// inside a paragraph, so a blank line or a line such as `=` in a formula would
/// break it apart, and one that is still streaming would not be a formula. As a
/// fence it holds any line and, unclosed, runs to the end of its container.
fn fence_math(source: &str) -> Cow<'_, str> {
    if !source.contains("$$") {
        return source.into();
    }

    static CONTAINER_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"^(?:[ \t]*>)*[ \t]*(?:(?:[-*+]|[0-9]{1,9}[.)])[ \t]+)*")
            .expect("valid container regex")
    });

    let mut out = String::with_capacity(source.len());
    // The open code fence, and the open formula: its `$` count, quote depth and column.
    let mut code: Option<(char, usize)> = None;
    let mut math: Option<(usize, usize, usize)> = None;
    // The column that the text of the innermost list item starts at.
    let mut item_column = 0;

    for line in source.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let prefix = &body[..CONTAINER_RE.find(body).map_or(0, |found| found.end())];
        let rest = &body[prefix.len()..];
        let quotes = prefix.matches('>').count();
        // A tab reaches the next multiple of four columns.
        let column = prefix.chars().fold(0, |at, c| match c {
            '\t' => at + 4 - at % 4,
            _ => at + 1,
        });
        let marker = rest.chars().next().unwrap_or(' ');
        let run = rest.len() - rest.trim_start_matches(marker).len();

        if let Some((dollars, depth, start)) = math {
            if quotes >= depth && (rest.is_empty() || column >= start) {
                if marker == '$' && run >= dollars && rest[run..].trim().is_empty() {
                    math = None;
                    out.push_str(prefix);
                    out.push_str(MATH_TILDES);
                    out.push_str(&line[body.len()..]);
                } else {
                    out.push_str(line);
                }
                continue;
            }
            // Its quote or list item ended, and the fence ends with it.
            math = None;
        }

        if let Some((fence, length)) = code {
            if marker == fence && run >= length && rest[run..].trim().is_empty() {
                code = None;
            }
        } else if !rest.is_empty() {
            let indent = prefix.rsplit('>').next().unwrap_or(prefix);
            if indent.contains(|c: char| !c.is_whitespace()) {
                item_column = column;
            } else if column < item_column {
                item_column = 0;
            }
            // Four spaces past the container make indented code.
            if column.saturating_sub(item_column) <= 3 {
                if (marker == '`' || marker == '~') && run >= 3 {
                    code = Some((marker, run));
                } else if marker == '$' && run >= 2 && !rest[run..].contains('$') {
                    math = Some((run, quotes, column));
                    out.push_str(prefix);
                    out.push_str(MATH_TILDES);
                    out.push_str(MATH_FENCE);
                    out.push_str(&line[body.len()..]);
                    continue;
                }
            }
        }
        out.push_str(line);
    }

    out.into()
}

/// The text of a code span with its line ends, which `pulldown-cmark` turns
/// into spaces. `span` is the source of the span.
fn keep_line_ends(span: &str, code: &str) -> String {
    let mut code = code.to_string();
    let mut from = 0;
    let mut lines = span.trim_matches('`').split('\n').peekable();
    while let Some(line) = lines.next() {
        if lines.peek().is_none() {
            break;
        }
        // Without what a quote or a list item puts at the start of a line.
        let line = line
            .trim_end_matches('\r')
            .trim_start_matches([' ', '\t', '>']);
        let Some(found) = code[from..].find(line) else {
            break;
        };
        from += found + line.len();
        if !line.is_empty() && code[from..].starts_with(' ') {
            code.replace_range(from..from + 1, "\n");
            from += 1;
        }
    }
    code
}

/// What the single line end between `before` and `after` is drawn as: a space,
/// or nothing after a `<br>` and between two Chinese or Japanese characters.
fn soft_break(
    before: &[(Event, Range<usize>)],
    after: &[(Event, Range<usize>)],
) -> Option<&'static str> {
    fn text<'a>((event, _): &'a (Event, Range<usize>)) -> Option<&'a str> {
        match event {
            Event::Text(text) | Event::Code(text) => Some(text),
            _ => None,
        }
    }

    if let Some((Event::InlineHtml(html), _)) = before.last() {
        if html.to_ascii_lowercase().starts_with("<br") {
            return None;
        }
    }
    let last = before
        .iter()
        .rev()
        .find_map(|event| text(event)?.chars().next_back());
    let first = after.iter().find_map(|event| text(event)?.chars().next());
    let unspaced = last.is_some_and(is_unspaced) && first.is_some_and(is_unspaced);
    (!unspaced).then_some(" ")
}

/// Whether `c` is of Chinese or Japanese writing, which puts no spaces between
/// words. Korean does, so it is not.
fn is_unspaced(c: char) -> bool {
    matches!(c,
        '\u{3000}'..='\u{30ff}'
        | '\u{31f0}'..='\u{31ff}'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}'
        | '\u{ff00}'..='\u{ff9f}'
        | '\u{20000}'..='\u{3ffff}'
    )
}

/// Parse Markdown into a tree of nodes.
pub(crate) fn parse(
    raw: &str,
    style: &TextViewStyle,
    cx: &mut NodeContext,
    highlight_theme: &HighlightTheme,
) -> Result<node::Node, SharedString> {
    let normalized = normalize_katex_default_delimiters(raw);
    let normalized = fence_math(&normalized);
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

    let events: Vec<_> = parser.into_offset_iter().collect();
    let mut stack = vec![Md::new(Kind::Root, 0..normalized.len())];
    for (index, (event, range)) in events.iter().enumerate() {
        let range = range.clone();
        let kind = match event.clone() {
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
            Event::SoftBreak => match soft_break(&events[..index], &events[index + 1..]) {
                Some(space) => Kind::Text(space.into()),
                None => continue,
            },
            Event::HardBreak => Kind::HardBreak,
            Event::Code(code) => Kind::Code(keep_line_ends(&normalized[range.clone()], &code)),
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
    linkify(&mut root, &normalized);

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
fn linkify(node: &mut Md, source: &str) {
    static AUTOLINK_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(
            r"(?i:https?://|www\.)[^\s<]+|[A-Za-z0-9._+-]+@[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)+",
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
            linkify(&mut child, source);
            children.push(child);
            continue;
        };

        let range = child.range.clone();
        let mut done = 0;
        for found in AUTOLINK_RE.find_iter(text) {
            let lower = found.as_str().to_ascii_lowercase();
            let web = lower.starts_with("http://") || lower.starts_with("https://");
            let www = lower.starts_with("www.");
            let link = if web || www {
                trim_link(found.as_str())
            } else {
                found.as_str()
            };
            // What may come before each kind of link, as in GitHub's rules. At
            // the start of a piece of text, that is what the source has there,
            // such as the end of an HTML tag.
            let before = match found.start() {
                0 => source[..range.start].chars().next_back(),
                start => text[..start].chars().next_back(),
            };
            let joined = before.is_some_and(|c| {
                if web {
                    c.is_ascii_alphabetic()
                } else if www {
                    !c.is_whitespace() && !"*_~([]".contains(c)
                } else {
                    c == '/'
                }
            });
            let valid = if web {
                link.split_once("://")
                    .is_some_and(|(_, rest)| is_domain(rest))
            } else if www {
                // Trimming can leave no more than `www`.
                link.len() > "www.".len() && is_domain(link)
            } else {
                link.ends_with(|c: char| c.is_ascii_alphabetic())
            };
            if joined || !valid {
                continue;
            }
            let url = if web {
                link.to_string()
            } else if www {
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

/// Whether `url`, after any scheme, starts with a domain as GitHub reads one:
/// not with punctuation, and with no `_` in its last two parts.
fn is_domain(url: &str) -> bool {
    if url.is_empty() || url.starts_with(|c: char| c.is_ascii_punctuation() || c.is_whitespace()) {
        return false;
    }
    let end = url
        .find(|c: char| c.is_ascii_punctuation() && !"-._".contains(c))
        .unwrap_or(url.len());
    !url[..end]
        .rsplit('.')
        .take(2)
        .any(|part| part.contains('_'))
}

/// Punctuation at the end of a bare URL belongs to the sentence, and so does a
/// closing parenthesis that has no opening one in the URL.
fn trim_link(mut link: &str) -> &str {
    loop {
        let unopened = link.ends_with(')') && link.matches('(').count() < link.matches(')').count();
        if unopened || link.ends_with(|c| "?!.,:;*_~'\"]".contains(c)) {
            link = &link[..link.len() - 1];
        } else {
            return link;
        }
    }
}

/// Put runs of inline elements (the content of a tight list item) into
/// paragraphs.
fn group_blocks(children: Vec<Md>) -> Vec<Md> {
    fn flush<'a>(run: &mut Vec<Md<'a>>, blocks: &mut Vec<Md<'a>>) {
        let (Some(first), Some(last)) = (run.first(), run.last()) else {
            return;
        };
        let range = first.range.start..last.range.end;
        let mut paragraph = Md::new(Kind::Tag(Tag::Paragraph), range);
        paragraph.children = std::mem::take(run);
        blocks.push(paragraph);
    }

    let mut blocks = Vec::new();
    let mut run = Vec::new();
    for child in children {
        if child.is_inline() {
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
            link_type,
            dest_url,
            title,
            ..
        }) => {
            // `<a@b.dev>` comes without its scheme.
            let url = match link_type {
                LinkType::Email => format!("mailto:{dest_url}"),
                _ => dest_url.to_string(),
            };
            let link_mark = Some(LinkMark {
                url: url.into(),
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
    let code_highlighter = cx.code_highlighter;
    let code_block = |code: String, lang: Option<SharedString>| {
        node::Node::CodeBlock(CodeBlock::new(
            code.into(),
            lang,
            style,
            highlight_theme,
            code_highlighter,
        ))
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
                    range,
                    ..
                }) = list.first()
                {
                    // A box with no text after it is only its brackets.
                    if list.get(1).is_some_and(Md::is_inline) {
                        checked = Some(*value);
                        list.remove(0);
                    } else {
                        let brackets = source[range.clone()].to_string();
                        list[0] = Md::new(Kind::Text(brackets), range.clone());
                    }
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
            if matches!(&kind, CodeBlockKind::Fenced(info) if info.as_ref() == MATH_FENCE) {
                #[cfg(not(target_family = "wasm"))]
                if let Some(svg) = render_math_svg(&code) {
                    let mut paragraph = Paragraph::default();
                    paragraph.push_image(ImageNode {
                        url: code.clone().into(),
                        alt: Some(code.clone().into()),
                        title: Some(code.clone().into()),
                        math_tex: Some(code.into()),
                        math_svg: Some(svg),
                        math_display_mode: true,
                        ..Default::default()
                    });
                    return node::Node::Paragraph(paragraph);
                }
                return code_block(code, None);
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
        Kind::Tag(Tag::HtmlBlock) => {
            let html: String = md.children.iter().map(Md::plain_text).collect();
            // `fence_math` does not know where HTML blocks are.
            let html = html
                .replace(&format!("{MATH_TILDES}{MATH_FENCE}"), "$$")
                .replace(MATH_TILDES, "$$");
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
                // A short row is padded with cells at its end, which are left out.
                let cells = row.children.len()
                    - row
                        .children
                        .iter()
                        .rev()
                        .take_while(|c| c.range.is_empty() && c.range.start == row.range.end)
                        .count();
                parse_table_row(&row.children[..cells], &mut table, cx);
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
