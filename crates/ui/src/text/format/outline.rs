use crate::text::node::{InlineNode, Node, NodeContext, Paragraph};

/// A tree of nodes as text, one line per block, so that two can be compared.
/// A paragraph is written as it is drawn: text with the same marks is one run,
/// and a link reference is the link it resolves to.
pub(super) fn outline(node: &Node, cx: &NodeContext) -> String {
    let mut out = String::new();
    block(node, cx, 0, &mut out);
    out
}

fn paragraph(p: &Paragraph, cx: &NodeContext) -> String {
    let mut runs: Vec<(String, String)> = Vec::new();
    for InlineNode {
        text, image, marks, ..
    } in &p.children
    {
        if let Some(image) = image {
            let link = image.link.as_ref().map(|link| link.url.to_string());
            let found = if let Some(tex) = &image.math_tex {
                format!(
                    "math({:?}, display={})",
                    tex.as_ref(),
                    image.math_display_mode
                )
            } else if let Some(code) = &image.mermaid_code {
                format!("mermaid({:?})", code.as_ref())
            } else {
                format!(
                    "image({:?}, alt={:?}, title={:?}, link={link:?})",
                    image.url.to_string(),
                    image.alt.as_deref().unwrap_or(""),
                    image.title.as_deref().unwrap_or(""),
                )
            };
            runs.push(("image".into(), found));
        }
        for (at, c) in text.char_indices() {
            let mut style = [false; 4];
            let mut link = None;
            for (_, mark) in marks.iter().filter(|(range, _)| range.contains(&at)) {
                style[0] |= mark.bold;
                style[1] |= mark.italic;
                style[2] |= mark.strikethrough;
                style[3] |= mark.code;
                if let Some(found) = &mark.link {
                    let found = found
                        .identifier
                        .as_ref()
                        .and_then(|id| cx.link_refs.get(id))
                        .unwrap_or(found);
                    link = Some((found.url.to_string(), found.title.clone()));
                }
            }
            let mut marks: String = ["b", "i", "s", "c"]
                .iter()
                .zip(style)
                .filter_map(|(name, on)| on.then_some(*name))
                .collect();
            if let Some((url, title)) = link {
                marks.push_str(&format!("<{url}>"));
                if let Some(title) = title {
                    marks.push_str(&format!("{{{title}}}"));
                }
            }
            match runs.last_mut() {
                Some((last, run)) if *last == marks => run.push(c),
                _ => runs.push((marks, c.to_string())),
            }
        }
    }
    runs.iter()
        .map(|(marks, run)| match marks.as_str() {
            "image" => run.clone(),
            "" => format!("{run:?}"),
            _ => format!("{marks}:{run:?}"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn block(node: &Node, cx: &NodeContext, depth: usize, out: &mut String) {
    let (line, children): (String, &[Node]) = match node {
        Node::Root { children } => ("root".into(), children),
        Node::Paragraph(p) => (format!("p {}", paragraph(p, cx)), &[]),
        Node::Heading { level, children } => (format!("h{level} {}", paragraph(children, cx)), &[]),
        Node::Blockquote { children } => ("quote".into(), children),
        Node::Callout { kind, children } => (format!("callout {kind:?}"), children),
        Node::List {
            children,
            ordered,
            start,
        } => (
            if *ordered {
                format!("ol from {start}")
            } else {
                "ul".into()
            },
            children,
        ),
        Node::ListItem {
            children,
            spread,
            checked,
        } => {
            let mut line = "item".to_string();
            if let Some(checked) = checked {
                line.push_str(if *checked { " [x]" } else { " [ ]" });
            }
            if *spread {
                line.push_str(" spread");
            }
            (line, children)
        }
        Node::CodeBlock(code) => (format!("code {:?} {:?}", code.lang(), code.source()), &[]),
        Node::Table(table) => {
            let mut line = format!("table {:?}", table.column_aligns);
            for row in &table.children {
                line.push_str("\n  ");
                line.push_str(&"  ".repeat(depth));
                let cells: Vec<_> = row
                    .children
                    .iter()
                    .map(|cell| paragraph(&cell.children, cx))
                    .collect();
                line.push_str(&format!("row {}", cells.join(" | ")));
            }
            (line, &[])
        }
        Node::Break { .. } => ("break".into(), &[]),
        Node::Divider => ("divider".into(), &[]),
        Node::Definition {
            identifier,
            url,
            title,
        } => (
            format!("definition {identifier:?} {url:?} {:?}", title.as_deref()),
            &[],
        ),
        Node::Unknown => ("unknown".into(), &[]),
    };
    out.push_str(&"  ".repeat(depth));
    out.push_str(&line);
    out.push('\n');
    for child in children {
        block(child, cx, depth + 1, out);
    }
}
