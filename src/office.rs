//! Small, native readers for the parts of PPTX and XLSX that are useful for a
//! printable conversion. Both formats are ZIP packages containing XML. The
//! renderer deliberately stays local and has no office-suite dependency.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use roxmltree::{Document, Node};
use std::{cmp::max, path::Path};

use crate::archive::Archive;

const SLIDE_WIDTH: f64 = 960.0;
const SLIDE_HEIGHT: f64 = 720.0;

type Result<T> = std::result::Result<T, String>;

/// Render a PPTX or XLSX package as a printable HTML fragment.
///
/// `slides` selects the package reader. The caller owns the surrounding HTML
/// document and WebKit print settings. `skipped` counts images that could not
/// be embedded, allowing the UI to disclose a partial result.
pub fn html(input: &Path, slides: bool, skipped: &mut usize) -> Result<String> {
    if !input.is_file() {
        return Err(format!(
            "Input document does not exist: {}",
            input.display()
        ));
    }
    let mut archive = Archive::open(input)?;
    if slides {
        render_pptx(&mut archive, skipped)
    } else {
        render_xlsx(&mut archive)
    }
}

fn render_pptx(archive: &mut Archive, skipped: &mut usize) -> Result<String> {
    let xml = archive.text("ppt/presentation.xml")?;
    let doc = Document::parse(&xml).map_err(|e| format!("Invalid presentation XML: {e}"))?;
    let slides = slide_order(archive, &doc)?;
    let (native_width, native_height) = presentation_size(&doc);
    let mut output = String::new();
    for (index, slide_name) in slides.iter().enumerate() {
        let xml = archive.text(slide_name)?;
        let doc = Document::parse(&xml).map_err(|e| format!("Invalid slide XML: {e}"))?;
        let rels = slide_relationships(archive, slide_name)?;
        output.push_str(&format!(
            "<section class=\"papershift-slide\" style=\"position:relative;width:{SLIDE_WIDTH}px;height:{SLIDE_HEIGHT}px;overflow:hidden;background:white;{}\">",
            if index > 0 { "page-break-before:always;" } else { "" }
        ));

        let root = doc.root_element();
        let tree = root.descendants().find(|node| node.has_tag_name("spTree"));
        if let Some(tree) = tree {
            let mut fallback_y = 38.;
            for shape in tree.children().filter(|node| node.has_tag_name("sp")) {
                let (x, y, width, height) = shape_box(shape, native_width, native_height)
                    .unwrap_or_else(|| {
                        // Placeholder shapes often inherit all coordinates from a slide master.
                        let y = fallback_y;
                        fallback_y += 110.;
                        (44., y, SLIDE_WIDTH - 88., 96.)
                    });
                let text = shape_text(shape);
                if text.is_empty() {
                    continue;
                }
                output.push_str(&format!(
                    "<div style=\"position:absolute;left:{x:.2}px;top:{y:.2}px;width:{width:.2}px;min-height:{height:.2}px;overflow:hidden;white-space:pre-wrap;\">{text}</div>"
                ));
            }
            for picture in tree.children().filter(|node| node.has_tag_name("pic")) {
                let Some((x, y, width, height)) = shape_box(picture, native_width, native_height)
                else {
                    continue;
                };
                let Some(embed) = picture
                    .descendants()
                    .find(|node| node.has_tag_name("blip"))
                    .and_then(|node| attr_any(node, "embed"))
                else {
                    continue;
                };
                let Some(target) = rels.get(embed.as_str()) else {
                    *skipped += 1;
                    continue;
                };
                let bytes = match archive.bytes(target) {
                    Ok(bytes) => bytes,
                    Err(_) => {
                        *skipped += 1;
                        continue;
                    }
                };
                let mime = mime_for(target);
                output.push_str(&format!(
                    "<img src=\"data:{mime};base64,{}\" style=\"position:absolute;left:{x:.2}px;top:{y:.2}px;width:{width:.2}px;height:{height:.2}px;object-fit:contain;\"/>",
                    STANDARD.encode(bytes)
                ));
            }
        }
        output.push_str("</section>");
    }
    Ok(output)
}

fn slide_order(archive: &mut Archive, doc: &Document<'_>) -> Result<Vec<String>> {
    let list = doc
        .descendants()
        .find(|node| node.has_tag_name("sldIdLst"))
        .ok_or("This presentation has no slide list.")?;
    let xml = archive.text("ppt/_rels/presentation.xml.rels")?;
    let rels =
        Document::parse(&xml).map_err(|e| format!("Invalid presentation relationships: {e}"))?;
    let targets = rels
        .descendants()
        .filter(|n| {
            n.has_tag_name("Relationship")
                && n.attribute("Type").is_some_and(|t| t.ends_with("/slide"))
                && n.attribute("TargetMode") != Some("External")
        })
        .filter_map(|n| Some((n.attribute("Id")?, n.attribute("Target")?)))
        .collect::<std::collections::HashMap<_, _>>();
    let mut slides = Vec::new();
    for slide in list.children().filter(|n| n.has_tag_name("sldId")) {
        // The unqualified id is a number. The namespaced r:id points to a part.
        let target = slide
            .attributes()
            .find(|a| a.name() == "id" && a.namespace().is_some())
            .and_then(|a| targets.get(a.value()))
            .ok_or("Missing slide relationship.")?;
        slides.push(resolve_entry("ppt", target));
    }
    if slides.is_empty() {
        return Err("This presentation has no readable slides.".into());
    }
    Ok(slides)
}

fn presentation_size(doc: &Document<'_>) -> (f64, f64) {
    let Some(size) = doc.descendants().find(|node| node.has_tag_name("sldSz")) else {
        return (13_716_000.0, 10_287_000.0);
    };
    let width: f64 = size
        .attribute("cx")
        .and_then(|value| value.parse().ok())
        .unwrap_or(13_716_000.0);
    let height: f64 = size
        .attribute("cy")
        .and_then(|value| value.parse().ok())
        .unwrap_or(10_287_000.0);
    (width.max(1.0), height.max(1.0))
}

fn shape_box(
    shape: Node<'_, '_>,
    native_width: f64,
    native_height: f64,
) -> Option<(f64, f64, f64, f64)> {
    let xfrm = shape.descendants().find(|node| node.has_tag_name("xfrm"))?;
    let off = xfrm.children().find(|node| node.has_tag_name("off"))?;
    let ext = xfrm.children().find(|node| node.has_tag_name("ext"))?;
    let x: f64 = off.attribute("x")?.parse().ok()?;
    let y: f64 = off.attribute("y")?.parse().ok()?;
    let cx: f64 = ext.attribute("cx")?.parse().ok()?;
    let cy: f64 = ext.attribute("cy")?.parse().ok()?;
    Some((
        x / native_width * SLIDE_WIDTH,
        y / native_height * SLIDE_HEIGHT,
        cx / native_width * SLIDE_WIDTH,
        cy / native_height * SLIDE_HEIGHT,
    ))
}

fn shape_text(shape: Node<'_, '_>) -> String {
    let mut paragraphs = Vec::new();
    for paragraph in shape
        .children()
        .filter(|node| node.has_tag_name("txBody"))
        .flat_map(|body| body.children().filter(|node| node.has_tag_name("p")))
    {
        let mut line = String::new();
        for child in paragraph.children() {
            if child.has_tag_name("br") {
                line.push('\n');
                continue;
            }
            if !child.has_tag_name("r") && !child.has_tag_name("fld") {
                continue;
            }
            let value = child
                .descendants()
                .find(|node| node.has_tag_name("t"))
                .map(|node| escape_html(node.text().unwrap_or_default()))
                .unwrap_or_default();
            let properties = child.children().find(|node| node.has_tag_name("rPr"));
            let mut value = value;
            if let Some(properties) = properties {
                if properties.attribute("b") == Some("1") {
                    value = format!("<strong>{value}</strong>");
                }
                if properties.attribute("i") == Some("1") {
                    value = format!("<em>{value}</em>");
                }
            }
            line.push_str(&value);
        }
        if !line.is_empty() {
            paragraphs.push(line);
        }
    }
    paragraphs.join("\n")
}

fn slide_relationships(
    archive: &mut Archive,
    slide_name: &str,
) -> Result<std::collections::HashMap<String, String>> {
    let Some((parent, file_name)) = slide_name.rsplit_once('/') else {
        return Ok(std::collections::HashMap::new());
    };
    let rel_name = format!("{parent}/_rels/{file_name}.rels");
    let xml = match archive.text(&rel_name) {
        Ok(xml) => xml,
        Err(_) => return Ok(std::collections::HashMap::new()),
    };
    let doc = Document::parse(&xml).map_err(|e| format!("Invalid slide relationships: {e}"))?;
    let mut relationships = std::collections::HashMap::new();
    for relationship in doc
        .descendants()
        .filter(|node| node.has_tag_name("Relationship"))
    {
        let Some(id) = relationship.attribute("Id") else {
            continue;
        };
        let Some(target) = relationship.attribute("Target") else {
            continue;
        };
        if !relationship
            .attribute("Type")
            .unwrap_or_default()
            .ends_with("/image")
        {
            continue;
        }
        relationships.insert(id.to_string(), resolve_entry(parent, target));
    }
    Ok(relationships)
}

fn render_xlsx(archive: &mut Archive) -> Result<String> {
    let names = archive.names();
    let mut worksheets = names
        .iter()
        .filter(|name| {
            name.strip_prefix("xl/worksheets/sheet")
                .and_then(|rest| rest.strip_suffix(".xml"))
                .is_some_and(|number| {
                    !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
                })
        })
        .cloned()
        .collect::<Vec<_>>();
    worksheets.sort_by_key(|name| sheet_number(name));
    if worksheets.is_empty() {
        return Err("This workbook has no readable sheets.".into());
    }
    let workbook_sheets = workbook_sheets(archive)?;
    let names_by_index = workbook_sheets
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    if !workbook_sheets.is_empty() {
        let ordered = workbook_sheets
            .iter()
            .map(|(_, path)| path.clone())
            .filter(|path| names.iter().any(|name| name == path))
            .collect::<Vec<_>>();
        if !ordered.is_empty() {
            worksheets = ordered;
        }
    }
    let shared = shared_strings(archive)?;
    let mut output = String::new();
    for (index, sheet_name) in worksheets.iter().enumerate() {
        let xml = archive.text(sheet_name)?;
        let doc = Document::parse(&xml).map_err(|e| format!("Invalid worksheet XML: {e}"))?;
        let title = names_by_index
            .get(index)
            .cloned()
            .unwrap_or_else(|| format!("Sheet {}", index + 1));
        output.push_str(&format!(
            "<section class=\"papershift-sheet\" style=\"width:{SLIDE_WIDTH}px;min-height:{SLIDE_HEIGHT}px;box-sizing:border-box;padding:28px;background:white;{}\"><h1 style=\"margin:0 0 18px;font:600 26px -apple-system,sans-serif;\">{}</h1>",
            if index > 0 {
                "page-break-before:always;"
            } else {
                ""
            },
            escape_html(&title)
        ));
        let mut rows = Vec::<(usize, Vec<(usize, String)>)>::new();
        let mut max_column = 0usize;
        for row in doc.descendants().filter(|node| node.has_tag_name("row")) {
            let row_number = row
                .attribute("r")
                .and_then(|value| value.parse().ok())
                .unwrap_or(rows.len() + 1);
            let mut cells = Vec::new();
            for cell in row.children().filter(|node| node.has_tag_name("c")) {
                let column = cell
                    .attribute("r")
                    .map(column_number)
                    .unwrap_or(cells.len());
                if column >= 16384 {
                    return Err("Invalid spreadsheet column.".into());
                }
                let value = cell_value(cell, &shared);
                max_column = max(max_column, column + 1);
                cells.push((column, value));
            }
            if !cells.is_empty() {
                rows.push((row_number, cells));
            }
        }
        if rows.is_empty() {
            output.push_str("<p class=\"papershift-empty\">This sheet is empty.</p></section>");
            continue;
        }
        if max_column.saturating_mul(rows.len()) > 500_000 || max_column > 100 {
            return Err("This worksheet is too wide or large for PDF export.".into());
        }
        output.push_str("<table style=\"width:100%;border-collapse:collapse;font:14px -apple-system,sans-serif;\"><tbody>");
        for (_, cells) in rows {
            output.push_str("<tr>");
            let mut cursor = 0usize;
            for (column, value) in cells {
                while cursor < column {
                    output
                        .push_str("<td style=\"border:1px solid #c7cbd1;padding:6px 8px;\"></td>");
                    cursor += 1;
                }
                output.push_str(&format!("<td style=\"border:1px solid #c7cbd1;padding:6px 8px;vertical-align:top;\">{}</td>", escape_html(&value)));
                cursor = column + 1;
            }
            while cursor < max_column {
                output.push_str("<td style=\"border:1px solid #c7cbd1;padding:6px 8px;\"></td>");
                cursor += 1;
            }
            output.push_str("</tr>");
        }
        output.push_str("</tbody></table></section>");
    }
    Ok(output)
}

fn workbook_sheets(archive: &mut Archive) -> Result<Vec<(String, String)>> {
    let xml = match archive.text("xl/workbook.xml") {
        Ok(xml) => xml,
        Err(_) => return Ok(Vec::new()),
    };
    let doc = Document::parse(&xml).map_err(|e| format!("Invalid workbook XML: {e}"))?;
    let relationships = match archive.text("xl/_rels/workbook.xml.rels") {
        Ok(xml) => {
            let rel_doc = Document::parse(&xml)
                .map_err(|e| format!("Invalid workbook relationships: {e}"))?;
            rel_doc
                .descendants()
                .filter(|node| node.has_tag_name("Relationship"))
                .filter_map(|node| {
                    Some((
                        node.attribute("Id")?.to_owned(),
                        resolve_entry("xl", node.attribute("Target")?),
                    ))
                })
                .collect::<std::collections::HashMap<_, _>>()
        }
        Err(_) => std::collections::HashMap::new(),
    };
    Ok(doc
        .descendants()
        .filter(|node| node.has_tag_name("sheet"))
        .filter_map(|node| {
            let name = node.attribute("name")?.to_owned();
            let path = attr_any(node, "id").and_then(|id| relationships.get(&id).cloned())?;
            Some((name, path))
        })
        .collect())
}

fn shared_strings(archive: &mut Archive) -> Result<Vec<String>> {
    let xml = match archive.text("xl/sharedStrings.xml") {
        Ok(xml) => xml,
        Err(_) => return Ok(Vec::new()),
    };
    let doc = Document::parse(&xml).map_err(|e| format!("Invalid shared strings XML: {e}"))?;
    Ok(doc
        .descendants()
        .filter(|node| node.has_tag_name("si"))
        .map(|node| {
            node.descendants()
                .filter(|child| child.has_tag_name("t"))
                .filter_map(|child| child.text())
                .collect::<String>()
        })
        .collect())
}

fn cell_value(cell: Node<'_, '_>, shared: &[String]) -> String {
    let kind = cell.attribute("t").unwrap_or_default();
    let raw = cell
        .children()
        .find(|node| node.has_tag_name("v"))
        .and_then(|node| node.text())
        .unwrap_or_default();
    if kind == "s" {
        return raw
            .parse::<usize>()
            .ok()
            .and_then(|index| shared.get(index).cloned())
            .unwrap_or_default();
    }
    if kind == "inlineStr" {
        return cell
            .descendants()
            .filter(|node| node.has_tag_name("t"))
            .filter_map(|node| node.text())
            .collect();
    }
    if raw.is_empty()
        && let Some(formula) = cell
            .children()
            .find(|n| n.has_tag_name("f"))
            .and_then(|n| n.text())
    {
        return format!("={formula}");
    }
    match kind {
        "b" => {
            if raw == "1" {
                "TRUE".into()
            } else {
                "FALSE".into()
            }
        }
        _ => raw.to_owned(),
    }
}

fn column_number(reference: &str) -> usize {
    let mut column = 0usize;
    for byte in reference.bytes() {
        if !byte.is_ascii_uppercase() {
            break;
        }
        column = column
            .saturating_mul(26)
            .saturating_add((byte - b'A' + 1) as usize);
    }
    column.saturating_sub(1)
}

fn attr_any(node: Node<'_, '_>, local_name: &str) -> Option<String> {
    node.attributes()
        .find(|attribute| attribute.name().rsplit(':').next() == Some(local_name))
        .map(|attribute| attribute.value().to_owned())
}

fn resolve_entry(base: &str, target: &str) -> String {
    if target.starts_with('/') {
        return target.trim_start_matches('/').to_string();
    }
    let mut components = base.split('/').map(str::to_owned).collect::<Vec<_>>();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                components.pop();
            }
            value => components.push(value.to_owned()),
        }
    }
    components.join("/")
}

fn mime_for(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        _ => "image/png",
    }
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn sheet_number(name: &str) -> usize {
    name.strip_prefix("xl/worksheets/sheet")
        .and_then(|value| value.strip_suffix(".xml"))
        .and_then(|value| value.parse().ok())
        .unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relationship_targets() {
        assert_eq!(
            resolve_entry("ppt/slides", "../media/image2.png"),
            "ppt/media/image2.png"
        );
        assert_eq!(
            resolve_entry("ppt/slides", "./media/image1.png"),
            "ppt/slides/media/image1.png"
        );
    }

    #[test]
    fn escapes_markup() {
        assert_eq!(
            escape_html("A&B <C> \"D\""),
            "A&amp;B &lt;C&gt; &quot;D&quot;"
        );
    }

    #[test]
    fn reads_cell_values() {
        let doc = Document::parse(r#"<c t="s"><v>1</v></c>"#).unwrap();
        assert_eq!(
            cell_value(doc.root_element(), &["zero".into(), "one".into()]),
            "one"
        );
    }
}
