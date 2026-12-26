use base64::{Engine, engine::general_purpose::STANDARD};
use ego_tree::NodeRef;
use percent_encoding::percent_decode_str;
use pulldown_cmark::{Options, Parser, html};
use scraper::{ElementRef, Html, Node, Selector};
use std::{fmt::Write, fs, path::Path};

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn markdown(source: &str) -> String {
    let mut out = String::new();
    html::push_html(
        &mut out,
        Parser::new_ext(
            source,
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
        ),
    );
    out
}

fn inline_image(root: &Path, src: &str) -> Option<String> {
    if ["png", "jpeg", "gif", "webp"]
        .iter()
        .any(|kind| src.starts_with(&format!("data:image/{kind};base64,")))
    {
        return Some(src.to_owned());
    }
    let decoded = percent_decode_str(src).decode_utf8().ok()?;
    let path = root.join(decoded.as_ref()).canonicalize().ok()?;
    if !path.starts_with(root) || !path.is_file() || path.metadata().ok()?.len() > 32 * 1024 * 1024
    {
        return None;
    }
    let mime = match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => "png",
        "jpeg" | "jpg" => "jpeg",
        "gif" => "gif",
        "webp" => "webp",
        _ => return None,
    };
    Some(format!(
        "data:image/{mime};base64,{}",
        STANDARD.encode(fs::read(path).ok()?)
    ))
}

// Rebuild untrusted markup from supported elements. Never pass scripts,
// remote resources, file URLs or external stylesheets to Cocoa or WebKit.
pub fn clean(source: &str, root: &Path, skipped: &mut usize) -> Result<String, String> {
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let doc = Html::parse_document(source);
    let mut out = String::new();
    let body = doc
        .select(&Selector::parse("body").unwrap())
        .next()
        .ok_or("Missing document body.")?;
    for e in body.traverse() {
        use ego_tree::iter::Edge;
        let n = match e {
            Edge::Open(n) | Edge::Close(n) => n,
        };
        if n.ancestors().any(|p| {
            p.value().as_element().is_some_and(|el| {
                matches!(
                    el.name(),
                    "style" | "script" | "iframe" | "svg" | "template" | "noscript" | "object"
                )
            })
        }) {
            continue;
        }
        let Some(el) = ElementRef::wrap(n) else {
            if let Edge::Open(n) = e
                && let Node::Text(t) = n.value()
            {
                out.push_str(&escape(t))
            }
            continue;
        };
        let tag = el.value().name();
        match tag {
            "input" if matches!(e, Edge::Open(_)) => {
                if el.attr("type") == Some("checkbox") {
                    out.push_str(if el.attr("checked").is_some() {
                        "☑ "
                    } else {
                        "☐ "
                    })
                }
                continue;
            }
            "p" | "br" | "img" | "a" | "table" | "thead" | "tbody" | "tfoot" | "caption" | "tr"
            | "th" | "td" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "strong" | "b" | "i"
            | "em" | "s" | "del" | "u" | "sup" | "sub" | "code" | "pre" | "div" | "section"
            | "blockquote" | "span" | "ul" | "ol" | "li" | "hr" | "figure" | "figcaption"
            | "mark" | "dl" | "dt" | "dd" => {}
            _ => continue,
        }
        if matches!(e, Edge::Close(_)) {
            if !matches!(tag, "br" | "hr" | "img") {
                let _ = write!(out, "</{tag}>");
            }
            continue;
        }
        if tag == "img" {
            match el.attr("src").and_then(|s| inline_image(&root, s)) {
                Some(data) => {
                    let _ = write!(out, "<img src=\"{}\"", escape(&data));
                }
                None => {
                    *skipped += 1;
                    out.push_str(&escape(el.attr("alt").unwrap_or("")));
                    continue;
                }
            }
        } else {
            let _ = write!(out, "<{tag}");
        }
        for (key, value) in el.value().attrs() {
            let keep = match key {
                "alt" | "title" | "align" | "width" | "height" | "colspan" | "rowspan"
                | "start" => true,
                "href" => {
                    tag == "a"
                        && ["https://", "http://", "mailto:", "#"]
                            .iter()
                            .any(|p| value.starts_with(p))
                }
                "style" => !value.contains(['\\', '@', '(', '{', '}']),
                _ => false,
            };
            if keep {
                let _ = write!(out, " {key}=\"{}\"", escape(value));
            }
        }
        out.push('>');
    }
    Ok(out)
}

pub fn document(fragment: &str, extra_css: &str) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline'">
<style>
html,body{{padding:0;margin:0}}body{{font:11pt/1.4 'Helvetica Neue',sans-serif;color:#202328;overflow-wrap:anywhere}}
h1,h2,h3,h4,h5,h6{{line-height:1.18;margin:1em 0 .45em;break-after:avoid}}
body>:first-child{{margin-top:0}}p{{margin:0 0 .65em}}p:empty{{min-height:1em}}
img{{max-width:100%;height:auto;object-fit:contain}}table{{border-collapse:collapse;width:100%;margin-bottom:1em}}
tr,figure,pre{{break-inside:avoid}}th,td{{text-align:left;padding:5px 8px;border:1px solid #adb6bf;vertical-align:top}}th{{background:#edf1f6}}
td p,th p{{margin:0}}a{{color:#1256a4}}ul,ol{{padding-left:1.7em}}code,pre{{font-family:Menlo,monospace;font-size:.92em}}pre{{white-space:pre-wrap;background:#f4f5f6;padding:10px}}
blockquote{{border-left:3px solid #a9b7c6;margin:1em 0;padding-left:1em}}
.page-break{{display:block;break-after:column}}.page-break-before,.page-image+.page-image,.papershift-slide+.papershift-slide,.papershift-sheet+.papershift-sheet{{break-before:column}}
{extra_css}</style></head><body>{fragment}</body></html>"#
    )
}

pub fn text(html: &str, md: bool) -> String {
    let doc = Html::parse_document(html);
    let body = doc
        .select(&Selector::parse("body").unwrap())
        .next()
        .unwrap();
    let mut out = String::new();
    for n in body.children() {
        render(n, md, 0, &mut out)
    }
    format!("{}\n", out.trim())
}

fn render(node: NodeRef<'_, Node>, md: bool, depth: usize, out: &mut String) {
    if depth > 100 {
        return;
    }
    if let Node::Text(t) = node.value() {
        if t.trim().is_empty() && t.contains('\n') {
            return;
        }
        out.push_str(t);
        return;
    }
    let Some(el) = ElementRef::wrap(node) else {
        return;
    };
    let tag = el.value().name();
    if matches!(tag, "script" | "style") {
        return;
    }
    let mut inner = String::new();
    for n in el.children() {
        render(n, md, depth + 1, &mut inner)
    }
    let trimmed = inner.trim();
    match tag {
        "br" => out.push('\n'),
        "hr" => out.push_str("\n---\n\n"),
        "p" | "div" | "section" | "ul" | "ol" | "table" | "figure" => {
            if !trimmed.is_empty() {
                let _ = write!(out, "{trimmed}\n\n");
            }
        }
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            if md {
                out.push_str(&"#".repeat((tag.as_bytes()[1] - b'0') as usize));
                out.push(' ')
            }
            out.push_str(trimmed.trim_matches('*'));
            out.push_str("\n\n")
        }
        "li" => {
            let marker = if el
                .parent()
                .and_then(ElementRef::wrap)
                .is_some_and(|e| e.value().name() == "ol")
            {
                "1."
            } else {
                "-"
            };
            let _ = writeln!(out, "{marker} {trimmed}");
        }
        "th" | "td" => {
            out.push_str(&trimmed.replace('|', "\\|").replace('\n', " "));
            out.push_str(if md { " | " } else { "\t" });
        }
        "tr" => {
            if md {
                out.push_str("| ")
            }
            let _ = writeln!(out, "{trimmed}");
            if md
                && el.prev_siblings().all(|n| !n.value().is_element())
                && (el.parent().and_then(ElementRef::wrap).is_none_or(|e| {
                    e.value().name() != "tbody"
                        || !e
                            .prev_siblings()
                            .any(|n| n.value().as_element().is_some_and(|e| e.name() == "thead"))
                }))
            {
                let _ = writeln!(out, "|{}", " --- |".repeat(el.child_elements().count()));
            }
        }
        "img" if md => {
            let _ = write!(
                out,
                "![{}]({})",
                el.attr("alt").unwrap_or(""),
                el.attr("src").unwrap_or("")
            );
        }
        "a" if md && el.attr("href").is_some() => {
            let _ = write!(out, "[{inner}]({})", el.attr("href").unwrap());
        }
        "blockquote" if md => {
            let _ = write!(out, "> {}\n\n", trimmed.replace('\n', "\n> "));
        }
        "pre" if md => {
            let _ = write!(
                out,
                "\n```\n{}\n```\n\n",
                el.text().collect::<String>().trim_end()
            );
        }
        "b" | "strong" | "em" | "i" | "del" | "s" | "code" if md && !trimmed.is_empty() => {
            let mark = match tag {
                "b" | "strong" => "**",
                "i" | "em" => "*",
                "code" => "`",
                _ => "~~",
            };
            if inner.starts_with(' ') {
                out.push(' ')
            }
            let _ = write!(out, "{mark}{trimmed}{mark}");
            if inner.ends_with(' ') {
                out.push(' ')
            }
        }
        _ => out.push_str(&inner),
    }
}
