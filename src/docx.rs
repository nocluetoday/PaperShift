//! Small, local DOCX reader used by PaperShift's native conversion path.
//!
//! A DOCX is an OPC zip containing XML parts.  This reader deliberately emits
//! a conservative HTML fragment instead of trying to recreate every Word
//! feature.  The fragment is suitable for WebKit and keeps the useful parts of
//! everyday documents, including images, headings, lists and tables.

use crate::archive::Archive;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use roxmltree::{Document, Node};
use std::collections::HashMap;
use std::path::Path;

#[derive(Clone, Debug)]
struct Relationship {
    target: String,
    external: bool,
}

#[derive(Default)]
struct Styles {
    names: HashMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ListInfo {
    num_id: String,
    level: usize,
    ordered: bool,
}

#[derive(Default)]
struct Numbering {
    nums: HashMap<String, String>,
    levels: HashMap<(String, usize), bool>,
}

struct Context<'a> {
    archive: &'a mut Archive,
    relationships: HashMap<String, Relationship>,
    styles: Styles,
    numbering: Numbering,
    skipped: &'a mut usize,
}

#[derive(Debug)]
struct Paragraph {
    content: String,
    style: String,
    tag: &'static str,
    list: Option<ListInfo>,
    page_before: bool,
}

fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn attr<'a, 'd>(node: Node<'a, 'd>, wanted: &str) -> Option<&'a str> {
    node.attribute(wanted).or_else(|| {
        node.attributes()
            .find(|attribute| local_name(attribute.name()) == wanted)
            .map(|attribute| attribute.value())
    })
}

fn child<'a, 'd>(node: Node<'a, 'd>, wanted: &str) -> Option<Node<'a, 'd>> {
    node.children().find(|candidate| {
        candidate.is_element() && local_name(candidate.tag_name().name()) == wanted
    })
}

fn children<'a, 'd>(node: Node<'a, 'd>, wanted: &str) -> impl Iterator<Item = Node<'a, 'd>> {
    node.children().filter(move |candidate| {
        candidate.is_element() && local_name(candidate.tag_name().name()) == wanted
    })
}

fn html_escape(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&#39;"),
            _ => output.push(character),
        }
    }
    output
}

fn css_escape(value: &str) -> String {
    value
        .chars()
        .filter(|character| {
            character.is_ascii_alphanumeric()
                || *character == ' '
                || *character == '-'
                || *character == '_'
        })
        .collect()
}

fn twips(value: Option<&str>) -> Option<f32> {
    value
        .and_then(|value| value.parse::<f32>().ok())
        .map(|value| value / 20.0)
}

fn parse_relationships(xml: &str) -> Result<HashMap<String, Relationship>, String> {
    if xml.is_empty() {
        return Ok(HashMap::new());
    }
    let document =
        Document::parse(xml).map_err(|error| format!("Invalid DOCX relationships: {error}"))?;
    let mut relationships = HashMap::new();
    for node in document
        .descendants()
        .filter(|node| local_name(node.tag_name().name()) == "Relationship")
    {
        let Some(id) = attr(node, "Id") else { continue };
        let Some(target) = attr(node, "Target") else {
            continue;
        };
        relationships.insert(
            id.to_owned(),
            Relationship {
                target: target.to_owned(),
                external: attr(node, "TargetMode") == Some("External"),
            },
        );
    }
    Ok(relationships)
}

fn parse_styles(xml: Option<&str>) -> Styles {
    let Some(xml) = xml else {
        return Styles::default();
    };
    let Ok(document) = Document::parse(xml) else {
        return Styles::default();
    };
    let mut styles = Styles::default();
    for node in document
        .descendants()
        .filter(|node| local_name(node.tag_name().name()) == "style")
    {
        if attr(node, "type") != Some("paragraph") {
            continue;
        }
        let Some(id) = attr(node, "styleId") else {
            continue;
        };
        let Some(name) = child(node, "name").and_then(|name| attr(name, "val")) else {
            continue;
        };
        styles.names.insert(id.to_owned(), name.to_owned());
    }
    styles
}

fn parse_numbering(xml: Option<&str>) -> Numbering {
    let Some(xml) = xml else {
        return Numbering::default();
    };
    let Ok(document) = Document::parse(xml) else {
        return Numbering::default();
    };
    let mut numbering = Numbering::default();
    for node in document
        .descendants()
        .filter(|node| local_name(node.tag_name().name()) == "num")
    {
        if let (Some(id), Some(abstract_id)) = (
            attr(node, "numId"),
            child(node, "abstractNumId").and_then(|child| attr(child, "val")),
        ) {
            numbering.nums.insert(id.to_owned(), abstract_id.to_owned());
        }
    }
    for abstract_num in document
        .descendants()
        .filter(|node| local_name(node.tag_name().name()) == "abstractNum")
    {
        let Some(abstract_id) = attr(abstract_num, "abstractNumId") else {
            continue;
        };
        for level in children(abstract_num, "lvl") {
            let Some(level_number) =
                attr(level, "ilvl").and_then(|value| value.parse::<usize>().ok())
            else {
                continue;
            };
            let format = child(level, "numFmt")
                .and_then(|child| attr(child, "val"))
                .unwrap_or("bullet");
            numbering.levels.insert(
                (abstract_id.to_owned(), level_number),
                !matches!(format, "bullet" | "none" | "picture"),
            );
        }
    }
    numbering
}

fn normalize_target(target: &str) -> String {
    let mut parts = vec!["word".to_owned()];
    for part in target.trim_start_matches('/').split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            value => parts.push(value.to_owned()),
        }
    }
    parts.join("/")
}

fn mime_type(path: &str, bytes: &[u8]) -> Option<&'static str> {
    let extension = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "svg" => Some("image/svg+xml"),
        _ if bytes.starts_with(b"\x89PNG") => Some("image/png"),
        _ if bytes.starts_with(b"\xFF\xD8\xFF") => Some("image/jpeg"),
        _ if bytes.starts_with(b"GIF8") => Some("image/gif"),
        _ => None,
    }
}

fn relationship_target(ctx: &Context<'_>, id: &str) -> Option<String> {
    let relation = ctx.relationships.get(id)?;
    if relation.external {
        return None;
    }
    Some(normalize_target(&relation.target))
}

fn image_html(ctx: &mut Context<'_>, id: &str, width: Option<f32>, height: Option<f32>) -> String {
    let Some(path) = relationship_target(ctx, id) else {
        *ctx.skipped += 1;
        return String::new();
    };
    let Ok(bytes) = ctx.archive.bytes(&path) else {
        *ctx.skipped += 1;
        return String::new();
    };
    let Some(mime) = mime_type(&path, &bytes) else {
        *ctx.skipped += 1;
        return String::new();
    };
    let mut style = String::from("max-width:100%;height:auto;");
    if let Some(width) = width {
        style.push_str(&format!("width:{width:.2}pt;"));
    }
    if let Some(height) = height {
        style.push_str(&format!("height:{height:.2}pt;"));
    }
    let page_marker =
        width.is_some_and(|width| width >= 500.0) && height.is_some_and(|height| height >= 500.0);
    let marker = if page_marker {
        " data-page-image=\"true\""
    } else {
        ""
    };
    format!(
        "<img src=\"data:{mime};base64,{}\" style=\"{style}\" alt=\"Embedded image\"{marker}>",
        STANDARD.encode(bytes)
    )
}

fn run_style(run_properties: Option<Node<'_, '_>>) -> String {
    let Some(properties) = run_properties else {
        return String::new();
    };
    let mut style = String::new();
    if let Some(font) = child(properties, "rFonts")
        .and_then(|node| attr(node, "ascii").or_else(|| attr(node, "hAnsi")))
    {
        style.push_str(&format!("font-family:'{}';", css_escape(font)));
    }
    if let Some(size) = child(properties, "sz")
        .and_then(|node| attr(node, "val"))
        .and_then(|value| value.parse::<f32>().ok())
    {
        style.push_str(&format!("font-size:{:.1}pt;", size / 2.0));
    }
    if let Some(color) = child(properties, "color").and_then(|node| attr(node, "val"))
        && color.len() == 6
        && color.bytes().all(|b| b.is_ascii_hexdigit())
    {
        style.push_str(&format!("color:#{color};"));
    }
    if let Some(highlight) = child(properties, "highlight").and_then(|node| attr(node, "val")) {
        let color = match highlight {
            "yellow" => "#ffff00",
            "green" => "#00ff00",
            "cyan" => "#00ffff",
            "magenta" => "#ff00ff",
            "blue" => "#0000ff",
            "red" => "#ff0000",
            "darkYellow" => "#808000",
            _ => "",
        };
        if !color.is_empty() {
            style.push_str(&format!("background-color:{color};"));
        }
    }
    style
}

fn bool_property(properties: Option<Node<'_, '_>>, name: &str) -> bool {
    properties
        .and_then(|properties| child(properties, name))
        .is_some_and(|node| attr(node, "val") != Some("0") && attr(node, "val") != Some("false"))
}

fn render_run(ctx: &mut Context<'_>, run: Node<'_, '_>) -> String {
    let properties = child(run, "rPr");
    let mut output = String::new();
    for child_node in run.children().filter(|node| node.is_element()) {
        match local_name(child_node.tag_name().name()) {
            "t" => output.push_str(&html_escape(child_node.text().unwrap_or(""))),
            "tab" => output.push_str("&#9;"),
            "br" | "cr" => {
                if attr(child_node, "type").is_some_and(|value| matches!(value, "page" | "column"))
                {
                    output.push_str("<span class=\"page-break\"></span>");
                } else {
                    output.push_str("<br>");
                }
            }
            "noBreakHyphen" => output.push('‑'),
            "drawing" => {
                let embed = child_node
                    .descendants()
                    .find_map(|node| attr(node, "embed"));
                let extent = child_node
                    .descendants()
                    .find(|node| local_name(node.tag_name().name()) == "extent");
                let width = extent
                    .and_then(|node| attr(node, "cx"))
                    .and_then(|value| value.parse::<f32>().ok())
                    .map(|value| value / 12_700.0);
                let height = extent
                    .and_then(|node| attr(node, "cy"))
                    .and_then(|value| value.parse::<f32>().ok())
                    .map(|value| value / 12_700.0);
                if let Some(embed) = embed {
                    output.push_str(&image_html(ctx, embed, width, height));
                }
            }
            "pict" => {
                if let Some(id) = child_node.descendants().find_map(|node| attr(node, "id")) {
                    output.push_str(&image_html(ctx, id, None, None));
                }
            }
            "fldChar" | "instrText" | "rPr" => {}
            _ => {}
        }
    }
    if output.is_empty() {
        return output;
    }
    let mut style = run_style(properties);
    if bool_property(properties, "vertAlign")
        && let Some(value) = properties
            .and_then(|p| child(p, "vertAlign"))
            .and_then(|node| attr(node, "val"))
    {
        if value == "superscript" {
            style.push_str("vertical-align:super;font-size:smaller;");
        } else if value == "subscript" {
            style.push_str("vertical-align:sub;font-size:smaller;");
        }
    }
    let mut wrapped = output;
    if bool_property(properties, "strike") {
        wrapped = format!("<s>{wrapped}</s>");
    }
    if bool_property(properties, "u") {
        wrapped = format!("<u>{wrapped}</u>");
    }
    if bool_property(properties, "i") {
        wrapped = format!("<em>{wrapped}</em>");
    }
    if bool_property(properties, "b") {
        wrapped = format!("<strong>{wrapped}</strong>");
    }
    if !style.is_empty() {
        wrapped = format!("<span style=\"{style}\">{wrapped}</span>");
    }
    wrapped
}

fn render_inline(ctx: &mut Context<'_>, node: Node<'_, '_>) -> String {
    match local_name(node.tag_name().name()) {
        "r" => render_run(ctx, node),
        "hyperlink" => {
            let content = node
                .children()
                .filter(|child| child.is_element())
                .map(|child| render_inline(ctx, child))
                .collect::<String>();
            let href = attr(node, "id")
                .and_then(|id| ctx.relationships.get(id))
                .filter(|relation| relation.external)
                .map(|relation| relation.target.clone())
                .or_else(|| attr(node, "anchor").map(|anchor| format!("#{anchor}")));
            href.filter(|s| {
                ["https://", "http://", "mailto:", "#"]
                    .iter()
                    .any(|p| s.starts_with(p))
            })
            .map(|href| format!("<a href=\"{}\">{content}</a>", html_escape(&href)))
            .unwrap_or(content)
        }
        "fldSimple" | "sdt" | "sdtContent" | "ins" | "smartTag" | "customXml" => node
            .children()
            .filter(|child| child.is_element())
            .map(|child| render_inline(ctx, child))
            .collect(),
        _ => String::new(),
    }
}

fn paragraph_style(node: Node<'_, '_>) -> String {
    let Some(properties) = child(node, "pPr") else {
        return String::new();
    };
    let mut style = String::new();
    if let Some(value) = child(properties, "jc").and_then(|node| attr(node, "val")) {
        let value = match value {
            "both" | "distribute" => "justify",
            "start" => "left",
            "end" => "right",
            "center" => "center",
            "right" => "right",
            _ => "left",
        };
        style.push_str(&format!("text-align:{value};"));
    }
    if let Some(value) = child(properties, "spacing") {
        if let Some(points) = twips(attr(value, "before")) {
            style.push_str(&format!("margin-top:{points:.2}pt;"));
        }
        if let Some(points) = twips(attr(value, "after")) {
            style.push_str(&format!("margin-bottom:{points:.2}pt;"));
        }
        if let Some(line) = attr(value, "line").and_then(|line| line.parse::<f32>().ok()) {
            style.push_str(&format!("line-height:{:.3};", line / 240.0));
        }
    }
    if let Some(value) = child(properties, "ind") {
        if let Some(points) = twips(attr(value, "left").or_else(|| attr(value, "start"))) {
            style.push_str(&format!("margin-left:{points:.2}pt;"));
        }
        if let Some(points) = twips(attr(value, "right").or_else(|| attr(value, "end"))) {
            style.push_str(&format!("margin-right:{points:.2}pt;"));
        }
        if let Some(points) = twips(attr(value, "firstLine")) {
            style.push_str(&format!("text-indent:{points:.2}pt;"));
        }
        if let Some(points) = twips(attr(value, "hanging")) {
            style.push_str(&format!("text-indent:-{points:.2}pt;"));
        }
    }
    style
}

fn paragraph_info(ctx: &mut Context<'_>, node: Node<'_, '_>) -> Paragraph {
    let properties = child(node, "pPr");
    let style_id = properties
        .and_then(|properties| child(properties, "pStyle"))
        .and_then(|node| attr(node, "val"))
        .unwrap_or("")
        .to_owned();
    let style_name = ctx.styles.names.get(&style_id).cloned().unwrap_or_default();
    let heading = style_id
        .strip_prefix("Heading")
        .or_else(|| style_name.strip_prefix("Heading "))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|level| (1..=6).contains(level));
    let tag = match heading {
        Some(1) => "h1",
        Some(2) => "h2",
        Some(3) => "h3",
        Some(4) => "h4",
        Some(5) => "h5",
        Some(_) => "h6",
        None => "p",
    };
    let list = properties
        .and_then(|properties| child(properties, "numPr"))
        .and_then(|numbering| {
            let num_id = child(numbering, "numId")
                .and_then(|node| attr(node, "val"))?
                .to_owned();
            let level = child(numbering, "ilvl")
                .and_then(|node| attr(node, "val"))
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(0);
            let abstract_id = ctx.numbering.nums.get(&num_id)?;
            Some(ListInfo {
                num_id,
                level,
                ordered: *ctx
                    .numbering
                    .levels
                    .get(&(abstract_id.clone(), level))
                    .unwrap_or(&false),
            })
        });
    let page_before =
        properties.is_some_and(|properties| child(properties, "pageBreakBefore").is_some());
    let content = node
        .children()
        .filter(|child| child.is_element() && local_name(child.tag_name().name()) != "pPr")
        .map(|child| render_inline(ctx, child))
        .collect::<String>();
    Paragraph {
        content,
        style: paragraph_style(node),
        tag,
        list,
        page_before,
    }
}

fn table(ctx: &mut Context<'_>, node: Node<'_, '_>) -> String {
    let table_style = child(node, "tblPr")
        .and_then(|properties| child(properties, "tblBorders"))
        .and_then(|borders| child(borders, "insideH"))
        .and_then(|border| attr(border, "color"))
        .filter(|color| color.len() == 6 && color.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|color| format!("border:1px solid #{color};border-collapse:collapse;"))
        .unwrap_or_else(|| "border-collapse:collapse;".to_owned());
    let mut output = format!("<table style=\"{table_style}\">");
    for row in children(node, "tr") {
        let header =
            child(row, "trPr").is_some_and(|properties| child(properties, "tblHeader").is_some());
        output.push_str("<tr>");
        for cell in children(row, "tc") {
            let properties = child(cell, "tcPr");
            let tag = if header { "th" } else { "td" };
            let colspan = child(properties.unwrap_or(cell), "gridSpan")
                .and_then(|node| attr(node, "val"))
                .and_then(|value| value.parse::<usize>().ok());
            let mut style =
                String::from("border:1px solid #d0d0d0;padding:3pt 5pt;vertical-align:top;");
            if let Some(width) = properties
                .and_then(|properties| child(properties, "tcW"))
                .and_then(|node| twips(attr(node, "w")))
            {
                style.push_str(&format!("width:{width:.2}pt;"));
            }
            if let Some(fill) = properties
                .and_then(|properties| child(properties, "shd"))
                .and_then(|node| attr(node, "fill"))
                .filter(|fill| fill.len() == 6 && fill.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                style.push_str(&format!("background-color:#{fill};"));
            }
            output.push('<');
            output.push_str(tag);
            output.push_str(" style=\"");
            output.push_str(&style);
            output.push('"');
            if let Some(colspan) = colspan {
                output.push_str(&format!(" colspan=\"{colspan}\""));
            }
            output.push('>');
            for content in blocks(cell) {
                if local_name(content.tag_name().name()) == "p" {
                    output.push_str(&render_paragraph(paragraph_info(ctx, content), true));
                } else if local_name(content.tag_name().name()) == "tbl" {
                    output.push_str(&table(ctx, content));
                }
            }
            output.push_str("</");
            output.push_str(tag);
            output.push('>');
        }
        output.push_str("</tr>");
    }
    output.push_str("</table>");
    output
}

fn render_paragraph(paragraph: Paragraph, in_cell: bool) -> String {
    let mut style = paragraph.style;
    if in_cell && style.is_empty() {
        style.push_str("margin:0;");
    }
    let attributes = if style.is_empty() {
        String::new()
    } else {
        format!(" style=\"{style}\"")
    };
    let image_only = paragraph.content.trim_start().starts_with("<img ")
        && paragraph.content.matches("<img ").count() == 1
        && paragraph.content.contains("data-page-image=\"true\"");
    if image_only {
        return format!("<div class=\"page-image\">{}</div>", paragraph.content);
    }
    let class = if paragraph.page_before {
        " class=\"page-break-before\""
    } else {
        ""
    };
    format!(
        "<{tag}{class}{attributes}>{content}</{tag}>",
        tag = paragraph.tag,
        content = paragraph.content
    )
}

// Expose the block children of a body or cell, flattening nested Word
// content controls in document order. Tables own their cell paragraphs.
fn blocks<'a, 'd>(root: Node<'a, 'd>) -> impl Iterator<Item = Node<'a, 'd>> {
    root.descendants().skip(1).filter(move |node| {
        matches!(node.tag_name().name(), "p" | "tbl")
            && node
                .ancestors()
                .skip(1)
                .take_while(|ancestor| *ancestor != root)
                .all(|ancestor| {
                    matches!(
                        ancestor.tag_name().name(),
                        "sdt" | "sdtContent" | "customXml" | "ins"
                    )
                })
    })
}

fn body_html(ctx: &mut Context<'_>, body: Node<'_, '_>) -> String {
    let mut output = String::new();
    let mut open_list: Option<ListInfo> = None;
    for node in blocks(body) {
        let name = local_name(node.tag_name().name());
        if name == "p" {
            let paragraph = paragraph_info(ctx, node);
            if let Some(list) = paragraph.list {
                if open_list.as_ref() != Some(&list) {
                    if let Some(previous) = open_list.take() {
                        output.push_str(if previous.ordered { "</ol>" } else { "</ul>" });
                    }
                    output.push_str(if list.ordered { "<ol>" } else { "<ul>" });
                    open_list = Some(list);
                }
                let class = if paragraph.page_before {
                    " class=\"page-break-before\""
                } else {
                    ""
                };
                output.push_str(&format!("<li{class}>{}</li>", paragraph.content));
            } else {
                if let Some(previous) = open_list.take() {
                    output.push_str(if previous.ordered { "</ol>" } else { "</ul>" });
                }
                output.push_str(&render_paragraph(paragraph, false));
            }
        } else {
            if let Some(previous) = open_list.take() {
                output.push_str(if previous.ordered { "</ol>" } else { "</ul>" });
            }
            if name == "tbl" {
                output.push_str(&table(ctx, node));
            }
        }
    }
    if let Some(previous) = open_list {
        output.push_str(if previous.ordered { "</ol>" } else { "</ul>" });
    }
    output
}

/// Read a DOCX into an HTML fragment.  `skipped` receives the number of
/// missing or unsupported embedded images so the UI can report partial output.
pub fn html(input: &Path, skipped: &mut usize) -> Result<String, String> {
    let mut archive = Archive::open(input)?;
    let document_xml = archive.text("word/document.xml")?;
    let relationship_xml = archive
        .text("word/_rels/document.xml.rels")
        .unwrap_or_default();
    let style_xml = archive.text("word/styles.xml").ok();
    let numbering_xml = archive.text("word/numbering.xml").ok();
    let document = Document::parse(&document_xml)
        .map_err(|error| format!("Invalid DOCX document: {error}"))?;
    let body = document
        .descendants()
        .find(|node| local_name(node.tag_name().name()) == "body")
        .ok_or("DOCX has no document body")?;
    let mut context = Context {
        archive: &mut archive,
        relationships: parse_relationships(&relationship_xml)?,
        styles: parse_styles(style_xml.as_deref()),
        numbering: parse_numbering(numbering_xml.as_deref()),
        skipped,
    };
    Ok(body_html(&mut context, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_controls_keep_text_and_tables_once() {
        let tmp = tempfile::tempdir().unwrap();
        let content = tmp.path().join("contents");
        std::fs::create_dir_all(content.join("word")).unwrap();
        std::fs::write(content.join("word/document.xml"),r#"<w:document xmlns:w="urn:word"><w:body>
          <w:p><w:r><w:t>Before</w:t></w:r></w:p>
          <w:sdt><w:sdtContent><w:sdt><w:sdtContent>
          <w:p><w:r><w:t>Middle</w:t></w:r></w:p>
          <w:tbl><w:tr><w:tc><w:sdt><w:sdtContent><w:p><w:r><w:t>Inside</w:t></w:r></w:p></w:sdtContent></w:sdt></w:tc></w:tr></w:tbl>
          </w:sdtContent></w:sdt></w:sdtContent></w:sdt>
          <w:p><w:r><w:t>After</w:t></w:r></w:p></w:body></w:document>"#).unwrap();
        let file = tmp.path().join("wrapped.docx");
        crate::archive::package(&content, &file).unwrap();
        let output = html(&file, &mut 0).unwrap();
        assert!(output.contains("<table"));
        assert_eq!(
            crate::markup::text(&output, false)
                .split_whitespace()
                .collect::<Vec<_>>(),
            ["Before", "Middle", "Inside", "After"]
        );
    }

    #[test]
    fn escapes_html() {
        assert_eq!(html_escape("<a>&\""), "&lt;a&gt;&amp;&quot;");
    }

    #[test]
    fn normalizes_relationship_targets() {
        assert_eq!(
            normalize_target("media/image1.png"),
            "word/media/image1.png"
        );
        assert_eq!(normalize_target("../media/image1.png"), "media/image1.png");
    }

    #[test]
    fn recognizes_image_mime() {
        assert_eq!(mime_type("word/media/a.png", b""), Some("image/png"));
        assert_eq!(
            mime_type("word/media/a.bin", b"\x89PNG\r\n"),
            Some("image/png")
        );
    }
}
