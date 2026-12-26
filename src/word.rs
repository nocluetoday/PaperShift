//! Small, local HTML-to-DOCX writer.
//!
//! This is deliberately a constrained writer.  It keeps the structures that
//! matter for a short document (headings, emphasis, links, images, lists and
//! tables) and leaves the original HTML available for conversion to PDF.  It
//! does not try to be a complete browser or a complete Word layout engine.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use scraper::{ElementRef, Html, Node};
use std::{
    fs::File,
    io::{self, Write},
    path::Path,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const EMU_PER_INCH: u64 = 914_400;
const MAX_IMAGE_WIDTH: u64 = 6 * EMU_PER_INCH + EMU_PER_INCH / 4;
const MAX_IMAGE_HEIGHT: u64 = 8 * EMU_PER_INCH + EMU_PER_INCH / 2;

#[derive(Clone, Debug, PartialEq, Default)]
struct Style {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    code: bool,
    color: Option<String>,
    size_half_points: Option<u32>,
    font: Option<String>,
    href: Option<String>,
}

impl Style {
    fn for_element(&self, element: ElementRef<'_>) -> Self {
        let mut next = self.clone();
        let tag = element.value().name();
        match tag {
            "strong" | "b" => next.bold = true,
            "em" | "i" => next.italic = true,
            "u" | "ins" => next.underline = true,
            "s" | "strike" | "del" => next.strike = true,
            "code" | "kbd" | "samp" => {
                next.code = true;
                next.font = Some("Courier New".to_owned());
            }
            "a" => {
                if let Some(href) = element.value().attr("href")
                    && !href.trim().is_empty()
                {
                    next.href = Some(href.to_owned());
                }
            }
            _ => {}
        }

        if let Some(style) = element.value().attr("style") {
            for declaration in style.split(';') {
                let Some((key, value)) = declaration.split_once(':') else {
                    continue;
                };
                let key = key.trim().to_ascii_lowercase();
                let value = value.trim();
                match key.as_str() {
                    "font-weight"
                        if value.eq_ignore_ascii_case("bold")
                            || value.parse::<u16>().unwrap_or(400) >= 600 =>
                    {
                        next.bold = true
                    }
                    "font-style"
                        if value.eq_ignore_ascii_case("italic")
                            || value.eq_ignore_ascii_case("oblique") =>
                    {
                        next.italic = true
                    }
                    "text-decoration" if value.to_ascii_lowercase().contains("underline") => {
                        next.underline = true
                    }
                    "text-decoration" if value.to_ascii_lowercase().contains("line-through") => {
                        next.strike = true
                    }
                    "color" => next.color = parse_color(value).or_else(|| next.color.clone()),
                    "font-family" => next.font = value.split(',').next().map(clean_css_string),
                    "font-size" => {
                        next.size_half_points = parse_size(value).or(next.size_half_points)
                    }
                    _ => {}
                }
            }
        }
        next
    }
}

#[derive(Clone, Debug)]
enum Content {
    Text(String),
    Image(Image),
}

#[derive(Clone, Debug)]
struct Run {
    style: Style,
    content: Content,
}

#[derive(Clone, Debug)]
struct Paragraph {
    runs: Vec<Run>,
    heading: Option<u8>,
    alignment: Option<String>,
    page_break_before: bool,
    list: Option<ListItem>,
}

#[derive(Clone, Debug)]
struct ListItem {
    ordered: bool,
    level: u8,
}

#[derive(Clone, Debug)]
struct Table {
    rows: Vec<Vec<Vec<Run>>>,
    header_rows: usize,
}

#[derive(Clone, Debug)]
enum Block {
    Paragraph(Paragraph),
    Table(Table),
}

#[derive(Clone, Debug)]
struct Image {
    extension: String,
    mime: String,
    bytes: Vec<u8>,
    width: u32,
    height: u32,
}

#[derive(Default)]
struct Package {
    images: Vec<Image>,
    image_relationships: Vec<(String, String)>,
    hyperlinks: Vec<(String, String)>,
    next_doc_id: u32,
}

/// Write a small editable DOCX from an HTML fragment or document.
pub fn write(html: &str, output: &Path, skipped: &mut usize) -> Result<(), String> {
    let document = Html::parse_document(html);
    let mut blocks = Vec::new();
    let root = document.root_element();
    render_container(root, Style::default(), &mut blocks, skipped, None);
    if blocks.is_empty() {
        let fragment = Html::parse_fragment(html);
        render_container(
            fragment.root_element(),
            Style::default(),
            &mut blocks,
            skipped,
            None,
        );
    }
    if blocks.is_empty() {
        blocks.push(Block::Paragraph(Paragraph {
            runs: vec![Run {
                style: Style::default(),
                content: Content::Text(String::new()),
            }],
            heading: None,
            alignment: None,
            page_break_before: false,
            list: None,
        }));
    }

    let mut package = Package {
        next_doc_id: 1,
        ..Package::default()
    };
    let mut body = String::new();
    for block in blocks {
        match block {
            Block::Paragraph(paragraph) => render_paragraph(&paragraph, &mut package, &mut body),
            Block::Table(table) => render_table(&table, &mut package, &mut body),
        }
    }
    body.push_str(&section_properties());
    let document_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
<w:body>{body}</w:body></w:document>"#
    );

    let parent = output.parent().ok_or("Missing DOCX destination folder.")?;
    std::fs::create_dir_all(parent).map_err(|e| format!("Couldn’t create DOCX folder: {e}"))?;
    let file = File::create(output).map_err(|e| format!("Couldn’t create DOCX: {e}"))?;
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    add_part(&mut zip, "[Content_Types].xml", content_types(&package))?;
    add_part(&mut zip, "_rels/.rels", package_relationships())?;
    add_part(&mut zip, "word/document.xml", document_xml)?;
    add_part(&mut zip, "word/styles.xml", styles_xml())?;
    add_part(&mut zip, "word/numbering.xml", numbering_xml())?;
    add_part(
        &mut zip,
        "word/_rels/document.xml.rels",
        document_relationships(&package),
    )?;
    for (index, image) in package.images.iter().enumerate() {
        zip.start_file(
            format!("word/media/image{}.{}", index + 1, image.extension),
            options,
        )
        .map_err(zip_error)?;
        zip.write_all(&image.bytes).map_err(io_error)?;
    }
    zip.finish().map_err(zip_error)?;
    Ok(())
}

fn render_container(
    element: ElementRef<'_>,
    style: Style,
    blocks: &mut Vec<Block>,
    skipped: &mut usize,
    list: Option<(bool, u8)>,
) {
    let tag = element.value().name();
    if matches!(
        tag,
        "html" | "head" | "body" | "main" | "article" | "section" | "header" | "footer" | "figure"
    ) {
        let next = style.for_element(element);
        for child in element.children() {
            if let Some(child) = ElementRef::wrap(child) {
                render_container(child, next.clone(), blocks, skipped, list);
            } else if let Node::Text(text) = child.value() {
                let text = text.trim();
                if !text.is_empty() {
                    blocks.push(Block::Paragraph(Paragraph {
                        runs: vec![Run {
                            style: next.clone(),
                            content: Content::Text(text.to_owned()),
                        }],
                        heading: None,
                        alignment: None,
                        page_break_before: false,
                        list: None,
                    }));
                }
            }
        }
        return;
    }
    match tag {
        "table" => blocks.push(Block::Table(parse_table(element, style, skipped))),
        "ul" | "ol" => render_list(
            element,
            style,
            blocks,
            skipped,
            list.map(|(_, level)| level).unwrap_or(0),
        ),
        "li" => render_list_item(element, style, blocks, skipped, list.unwrap_or((false, 0))),
        "p" | "div" | "blockquote" | "pre" | "address" | "figurecaption" => {
            let current = style.for_element(element);
            if has_block_child(element) && tag == "div" {
                for child in element.children().filter_map(ElementRef::wrap) {
                    render_container(child, current.clone(), blocks, skipped, list);
                }
                return;
            }
            let mut runs = Vec::new();
            collect_inline(element, current.clone(), &mut runs, skipped);
            if !runs.is_empty() {
                blocks.push(Block::Paragraph(Paragraph {
                    runs,
                    heading: None,
                    alignment: alignment(element),
                    page_break_before: page_break_before(element),
                    list: list.map(|(ordered, level)| ListItem { ordered, level }),
                }));
            }
        }
        "hr" => blocks.push(Block::Paragraph(Paragraph {
            runs: Vec::new(),
            heading: None,
            alignment: None,
            page_break_before: false,
            list: None,
        })),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let current = style.for_element(element);
            let mut runs = Vec::new();
            collect_inline(element, current.clone(), &mut runs, skipped);
            if !runs.is_empty() {
                blocks.push(Block::Paragraph(Paragraph {
                    runs,
                    heading: tag[1..].parse().ok(),
                    alignment: alignment(element),
                    page_break_before: page_break_before(element),
                    list: None,
                }));
            }
        }
        "br" => blocks.push(Block::Paragraph(Paragraph {
            runs: Vec::new(),
            heading: None,
            alignment: None,
            page_break_before: false,
            list: None,
        })),
        _ if has_block_child(element) => {
            for child in element.children().filter_map(ElementRef::wrap) {
                render_container(child, style.clone(), blocks, skipped, list);
            }
        }
        _ => {
            let current = style.for_element(element);
            let mut runs = Vec::new();
            collect_inline(element, current.clone(), &mut runs, skipped);
            if !runs.is_empty() {
                blocks.push(Block::Paragraph(Paragraph {
                    runs,
                    heading: None,
                    alignment: alignment(element),
                    page_break_before: page_break_before(element),
                    list: None,
                }));
            }
        }
    }
}

fn render_list(
    element: ElementRef<'_>,
    style: Style,
    blocks: &mut Vec<Block>,
    skipped: &mut usize,
    level: u8,
) {
    let ordered = element.value().name() == "ol";
    for child in element.children().filter_map(ElementRef::wrap) {
        if child.value().name() == "li" {
            render_list_item(child, style.clone(), blocks, skipped, (ordered, level));
        }
    }
}

fn render_list_item(
    element: ElementRef<'_>,
    style: Style,
    blocks: &mut Vec<Block>,
    skipped: &mut usize,
    marker: (bool, u8),
) {
    let current = style.for_element(element);
    let mut runs = Vec::new();
    for child in element.children() {
        if let Some(child) = ElementRef::wrap(child) {
            if matches!(child.value().name(), "ul" | "ol") {
                continue;
            }
            collect_inline(child, current.for_element(child), &mut runs, skipped);
        } else if let Node::Text(text) = child.value() {
            append_text(&mut runs, current.clone(), text.as_ref());
        }
    }
    if !runs.is_empty() {
        blocks.push(Block::Paragraph(Paragraph {
            runs,
            heading: None,
            alignment: None,
            page_break_before: false,
            list: Some(ListItem {
                ordered: marker.0,
                level: marker.1,
            }),
        }));
    }
    for child in element.children().filter_map(ElementRef::wrap) {
        if matches!(child.value().name(), "ul" | "ol") {
            render_list(
                child,
                current.clone(),
                blocks,
                skipped,
                marker.1.saturating_add(1),
            );
        }
    }
}

fn collect_inline(element: ElementRef<'_>, style: Style, runs: &mut Vec<Run>, skipped: &mut usize) {
    if element.value().name() == "img" {
        if let Some(image) = parse_image(element) {
            runs.push(Run {
                style,
                content: Content::Image(image),
            });
        } else {
            *skipped += 1;
        }
        return;
    }
    for child in element.children() {
        match child.value() {
            Node::Text(text) => append_text(runs, style.clone(), text.as_ref()),
            Node::Element(_) => {
                let Some(child) = ElementRef::wrap(child) else {
                    continue;
                };
                let tag = child.value().name();
                if tag == "br" {
                    append_text(runs, style.clone(), "\n");
                } else {
                    collect_inline(child, style.for_element(child), runs, skipped);
                }
            }
            _ => {}
        }
    }
}

fn append_text(runs: &mut Vec<Run>, style: Style, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = runs.last_mut()
        && last.style == style
        && let Content::Text(value) = &mut last.content
    {
        value.push_str(text);
        return;
    }
    runs.push(Run {
        style,
        content: Content::Text(text.to_owned()),
    });
}

fn parse_table(element: ElementRef<'_>, style: Style, skipped: &mut usize) -> Table {
    let mut rows = Vec::new();
    let mut header_rows = 0;
    for row in element.select(&scraper::Selector::parse("tr").expect("valid selector")) {
        let mut cells = Vec::new();
        let mut header = false;
        for cell in row.children().filter_map(ElementRef::wrap) {
            if !matches!(cell.value().name(), "td" | "th") {
                continue;
            }
            if cell.value().name() == "th" {
                header = true;
            }
            let mut runs = Vec::new();
            let mut cell_style = style.for_element(cell);
            cell_style.bold |= cell.value().name() == "th";
            collect_inline(cell, cell_style, &mut runs, skipped);
            cells.push(runs);
        }
        if !cells.is_empty() {
            if header {
                header_rows += 1;
            }
            rows.push(cells);
        }
    }
    Table { rows, header_rows }
}

fn has_block_child(element: ElementRef<'_>) -> bool {
    element
        .children()
        .filter_map(ElementRef::wrap)
        .any(|child| {
            matches!(
                child.value().name(),
                "p" | "div"
                    | "table"
                    | "ul"
                    | "ol"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "blockquote"
                    | "section"
                    | "article"
            )
        })
}

fn alignment(element: ElementRef<'_>) -> Option<String> {
    element.value().attr("style").and_then(|value| {
        value.split(';').find_map(|declaration| {
            let (key, value) = declaration.split_once(':')?;
            (key.trim().eq_ignore_ascii_case("text-align")
                && matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "left" | "center" | "right" | "both" | "justify"
                ))
            .then(|| value.trim().to_ascii_lowercase())
        })
    })
}

fn page_break_before(element: ElementRef<'_>) -> bool {
    element.value().attr("class").is_some_and(|value| {
        value
            .split_whitespace()
            .any(|class| class.eq_ignore_ascii_case("page-break"))
    }) || element.value().attr("style").is_some_and(|value| {
        value
            .to_ascii_lowercase()
            .contains("page-break-before:always")
    })
}

fn parse_image(element: ElementRef<'_>) -> Option<Image> {
    let src = element.value().attr("src")?;
    let (metadata, data) = src.split_once(',')?;
    let mime = metadata
        .strip_prefix("data:")?
        .split(';')
        .next()?
        .to_ascii_lowercase();
    if !metadata.to_ascii_lowercase().contains(";base64") {
        return None;
    }
    let bytes = STANDARD.decode(data.trim()).ok()?;
    let (extension, mime) = match mime.as_str() {
        "image/png" => ("png", "image/png"),
        "image/jpeg" | "image/jpg" => ("jpg", "image/jpeg"),
        "image/gif" => ("gif", "image/gif"),
        "image/bmp" => ("bmp", "image/bmp"),
        "image/tiff" => ("tif", "image/tiff"),
        _ => return None,
    };
    let (width, height) = image_dimensions(extension, &bytes).unwrap_or((1200, 800));
    Some(Image {
        extension: extension.to_owned(),
        mime: mime.to_owned(),
        bytes,
        width,
        height,
    })
}

fn image_dimensions(extension: &str, bytes: &[u8]) -> Option<(u32, u32)> {
    match extension {
        "png" if bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" => Some((
            u32::from_be_bytes(bytes[16..20].try_into().ok()?),
            u32::from_be_bytes(bytes[20..24].try_into().ok()?),
        )),
        "gif"
            if bytes.len() >= 10 && &bytes[..6] == b"GIF89a"
                || bytes.len() >= 10 && &bytes[..6] == b"GIF87a" =>
        {
            Some((
                u16::from_le_bytes(bytes[6..8].try_into().ok()?) as u32,
                u16::from_le_bytes(bytes[8..10].try_into().ok()?) as u32,
            ))
        }
        "bmp" if bytes.len() >= 26 && &bytes[..2] == b"BM" => Some((
            u32::from_le_bytes(bytes[18..22].try_into().ok()?),
            u32::from_le_bytes(bytes[22..26].try_into().ok()?),
        )),
        "jpg" => jpeg_dimensions(bytes),
        _ => None,
    }
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[..2] != [0xff, 0xd8] {
        return None;
    }
    let mut index = 2;
    while index + 9 < bytes.len() {
        if bytes[index] != 0xff {
            index += 1;
            continue;
        }
        let marker = bytes[index + 1];
        index += 2;
        if marker == 0xd8 || marker == 0xd9 {
            continue;
        }
        let length = u16::from_be_bytes(bytes.get(index..index + 2)?.try_into().ok()?) as usize;
        if length < 2 || index + length > bytes.len() {
            return None;
        }
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let height =
                u16::from_be_bytes(bytes.get(index + 3..index + 5)?.try_into().ok()?) as u32;
            let width =
                u16::from_be_bytes(bytes.get(index + 5..index + 7)?.try_into().ok()?) as u32;
            return Some((width, height));
        }
        index += length;
    }
    None
}

fn render_paragraph(paragraph: &Paragraph, package: &mut Package, output: &mut String) {
    output.push_str("<w:p><w:pPr>");
    if let Some(heading) = paragraph.heading {
        output.push_str(&format!(r#"<w:pStyle w:val="Heading{heading}"/>"#));
    }
    if let Some(alignment) = &paragraph.alignment {
        output.push_str(&format!(r#"<w:jc w:val="{}"/>"#, xml_escape(alignment)));
    }
    if paragraph.page_break_before {
        output.push_str("<w:pageBreakBefore/>");
    }
    if let Some(list) = &paragraph.list {
        output.push_str(&format!(
            r#"<w:numPr><w:ilvl w:val="{}"/><w:numId w:val="{}"/></w:numPr>"#,
            list.level,
            if list.ordered { 2 } else { 1 }
        ));
    }
    output.push_str("</w:pPr>");
    for run in &paragraph.runs {
        render_run(run, package, output);
    }
    output.push_str("</w:p>");
}

fn render_table(table: &Table, package: &mut Package, output: &mut String) {
    if table.rows.is_empty() {
        return;
    }
    let columns = table.rows.iter().map(Vec::len).max().unwrap_or(1);
    output.push_str(r#"<w:tbl><w:tblPr><w:tblBorders><w:top w:val="single" w:sz="4"/><w:left w:val="single" w:sz="4"/><w:bottom w:val="single" w:sz="4"/><w:right w:val="single" w:sz="4"/><w:insideH w:val="single" w:sz="4"/><w:insideV w:val="single" w:sz="4"/></w:tblBorders></w:tblPr><w:tblGrid>"#);
    for _ in 0..columns {
        output.push_str(r#"<w:gridCol w:w="1800"/>"#);
    }
    output.push_str("</w:tblGrid>");
    for (row_index, row) in table.rows.iter().enumerate() {
        output.push_str("<w:tr>");
        if row_index < table.header_rows {
            output.push_str("<w:trPr><w:tblHeader/></w:trPr>");
        }
        for cell in row {
            output.push_str("<w:tc><w:tcPr>");
            if row_index < table.header_rows {
                output.push_str(r#"<w:shd w:fill="EAF2F8"/>"#);
            }
            output.push_str("</w:tcPr><w:p>");
            for run in cell {
                render_run(run, package, output);
            }
            output.push_str("</w:p></w:tc>");
        }
        output.push_str("</w:tr>");
    }
    output.push_str("</w:tbl>");
}

fn render_run(run: &Run, package: &mut Package, output: &mut String) {
    match &run.content {
        Content::Image(image) => {
            let image_index = package.images.len() + 1;
            let relationship_id = format!("rIdImage{image_index}");
            package.images.push(image.clone());
            package.image_relationships.push((
                relationship_id.clone(),
                format!("media/image{image_index}.{}", image.extension),
            ));
            let (cx, cy) = image_extent(image);
            output.push_str(&format!(r#"<w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0"><wp:extent cx="{cx}" cy="{cy}"/><wp:docPr id="{}" name="Picture {image_index}"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="{image_index}" name="image{image_index}"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="{relationship_id}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r>"#, package.next_doc_id));
            package.next_doc_id += 1;
        }
        Content::Text(text) => {
            let mut inner = String::new();
            render_run_properties(&run.style, &mut inner);
            for (index, part) in text.split('\n').enumerate() {
                if index > 0 {
                    inner.push_str("<w:br/>");
                }
                if !part.is_empty() {
                    inner.push_str(&format!(
                        r#"<w:t xml:space="preserve">{}</w:t>"#,
                        xml_escape(part)
                    ));
                }
            }
            let run_xml = format!("<w:r>{inner}</w:r>");
            if let Some(href) = &run.style.href {
                let relationship_id = format!("rIdHyperlink{}", package.hyperlinks.len() + 1);
                package
                    .hyperlinks
                    .push((relationship_id.clone(), href.clone()));
                output.push_str(&format!(
                    r#"<w:hyperlink r:id="{relationship_id}">{run_xml}</w:hyperlink>"#
                ));
            } else {
                output.push_str(&run_xml);
            }
        }
    }
}

fn render_run_properties(style: &Style, output: &mut String) {
    if !style.bold
        && !style.italic
        && !style.underline
        && !style.strike
        && style.color.is_none()
        && style.size_half_points.is_none()
        && style.font.is_none()
    {
        return;
    }
    output.push_str("<w:rPr>");
    if style.bold {
        output.push_str("<w:b/>");
    }
    if style.italic {
        output.push_str("<w:i/>");
    }
    if style.underline {
        output.push_str(r#"<w:u w:val="single"/>"#);
    }
    if style.strike {
        output.push_str("<w:strike/>");
    }
    if let Some(color) = &style.color {
        output.push_str(&format!(r#"<w:color w:val="{}"/>"#, xml_escape(color)));
    }
    if let Some(size) = style.size_half_points {
        output.push_str(&format!(
            r#"<w:sz w:val="{size}"/><w:szCs w:val="{size}"/>"#
        ));
    }
    if let Some(font) = &style.font {
        output.push_str(&format!(
            r#"<w:rFonts w:ascii="{}" w:hAnsi="{}"/>"#,
            xml_escape(font),
            xml_escape(font)
        ));
    }
    output.push_str("</w:rPr>");
}

fn image_extent(image: &Image) -> (u64, u64) {
    // DrawingML dimensions are in English Metric Units. CSS pixels use 96 dpi.
    let width = u64::from(image.width.max(1)) * (EMU_PER_INCH / 96);
    let height = u64::from(image.height.max(1)) * (EMU_PER_INCH / 96);
    let scale = (MAX_IMAGE_WIDTH as f64 / width as f64)
        .min(MAX_IMAGE_HEIGHT as f64 / height as f64)
        .min(1.0);
    (
        (width as f64 * scale) as u64,
        (height as f64 * scale) as u64,
    )
}

fn add_part(zip: &mut ZipWriter<File>, name: &str, content: String) -> Result<(), String> {
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file(name, options).map_err(zip_error)?;
    zip.write_all(content.as_bytes()).map_err(io_error)
}

fn content_types(package: &Package) -> String {
    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/><Override PartName="/word/numbering.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml"/>"#,
    );
    let mut extensions = std::collections::BTreeSet::new();
    for image in &package.images {
        extensions.insert((image.extension.clone(), image.mime.clone()));
    }
    for (extension, mime) in extensions {
        xml.push_str(&format!(
            r#"<Default Extension="{extension}" ContentType="{mime}"/>"#
        ));
    }
    xml.push_str("</Types>");
    xml
}

fn package_relationships() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdDocument" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#.to_owned()
}

fn document_relationships(package: &Package) -> String {
    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdStyles" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rIdNumbering" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/>"#,
    );
    for (id, target) in &package.image_relationships {
        xml.push_str(&format!(r#"<Relationship Id="{id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="{target}"/>"#));
    }
    for (id, target) in &package.hyperlinks {
        xml.push_str(&format!(r#"<Relationship Id="{id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="{}" TargetMode="External"/>"#, xml_escape(target)));
    }
    xml.push_str("</Relationships>");
    xml
}

fn styles_xml() -> String {
    let mut styles = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
<w:docDefaults><w:rPrDefault><w:rPr><w:sz w:val="22"/><w:szCs w:val="22"/></w:rPr></w:rPrDefault></w:docDefaults>
<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:pPr><w:spacing w:after="120"/></w:pPr></w:style>"#,
    );
    for (index, size) in [36, 30, 26, 24, 22, 22].iter().enumerate() {
        let level = index + 1;
        styles.push_str(&format!(r#"<w:style w:type="paragraph" w:styleId="Heading{level}"><w:name w:val="heading {level}"/><w:basedOn w:val="Normal"/><w:next w:val="Normal"/><w:pPr><w:keepNext/><w:spacing w:before="200" w:after="100"/><w:outlineLvl w:val="{index}"/></w:pPr><w:rPr><w:b/><w:sz w:val="{size}"/></w:rPr></w:style>"#));
    }
    styles.push_str("</w:styles>");
    styles
}

fn numbering_xml() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:abstractNum w:abstractNumId="0"><w:multiLevelType w:val="hybridMultilevel"/><w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/><w:lvlText w:val="•"/><w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr></w:lvl><w:lvl w:ilvl="1"><w:numFmt w:val="bullet"/><w:lvlText w:val="o"/><w:pPr><w:ind w:left="1440" w:hanging="360"/></w:pPr></w:lvl><w:lvl w:ilvl="2"><w:numFmt w:val="bullet"/><w:lvlText w:val="▪"/><w:pPr><w:ind w:left="2160" w:hanging="360"/></w:pPr></w:lvl></w:abstractNum><w:abstractNum w:abstractNumId="1"><w:multiLevelType w:val="hybridMultilevel"/><w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr></w:lvl><w:lvl w:ilvl="1"><w:numFmt w:val="lowerLetter"/><w:lvlText w:val="%2."/><w:pPr><w:ind w:left="1440" w:hanging="360"/></w:pPr></w:lvl></w:abstractNum><w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num><w:num w:numId="2"><w:abstractNumId w:val="1"/></w:num></w:numbering>"#.to_owned()
}

fn section_properties() -> String {
    r#"<w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1080" w:right="1080" w:bottom="1080" w:left="1080" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#.to_owned()
}

fn parse_color(value: &str) -> Option<String> {
    let value = value.trim().trim_start_matches('#');
    if value.len() == 3 && value.chars().all(|c| c.is_ascii_hexdigit()) {
        return Some(
            value
                .chars()
                .flat_map(|c| [c, c])
                .collect::<String>()
                .to_ascii_uppercase(),
        );
    }
    if value.len() == 6 && value.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(value.to_ascii_uppercase())
    } else {
        None
    }
}

fn parse_size(value: &str) -> Option<u32> {
    let value = value.trim();
    if let Some(px) = value.strip_suffix("px") {
        return px
            .trim()
            .parse::<f32>()
            .ok()
            .map(|points| (points * 1.5).round() as u32);
    }
    if let Some(pt) = value.strip_suffix("pt") {
        return pt
            .trim()
            .parse::<f32>()
            .ok()
            .map(|points| (points * 2.).round() as u32);
    }
    None
}

fn clean_css_string(value: &str) -> String {
    value.trim().trim_matches(['\'', '"']).to_owned()
}

fn xml_escape(value: &str) -> String {
    value
        .replace(|c: char| c < ' ' && !matches!(c, '\r' | '\n' | '\t'), "")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn io_error(error: io::Error) -> String {
    format!("File error: {error}")
}
fn zip_error<E: std::fmt::Display>(error: E) -> String {
    format!("DOCX package error: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use zip::ZipArchive;

    #[test]
    fn writes_editable_blocks_and_images() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("document.docx");
        let mut skipped = 0;
        write(r#"<h1>Title</h1><p><strong>Bold</strong> <em>italic</em> <a href="https://example.com">link</a></p><ul><li>One</li><li>Two</li></ul><table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table><img src="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="/><img src="bad"/>"#, &output, &mut skipped).unwrap();
        assert_eq!(skipped, 1);
        let mut archive = ZipArchive::new(File::open(output).unwrap()).unwrap();
        let mut document = String::new();
        archive
            .by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut document)
            .unwrap();
        assert!(
            document.contains("Heading1")
                && document.contains("<w:b/>")
                && document.contains("<w:tbl>")
                && document.contains("rIdImage1")
        );
        assert!(archive.by_name("word/media/image1.png").is_ok());
        assert!(document.contains(r#"<wp:extent cx="9525" cy="9525"/>"#));
        for part in [
            "word/document.xml",
            "word/styles.xml",
            "word/numbering.xml",
            "word/_rels/document.xml.rels",
            "[Content_Types].xml",
        ] {
            let mut xml = String::new();
            archive
                .by_name(part)
                .unwrap()
                .read_to_string(&mut xml)
                .unwrap();
            roxmltree::Document::parse(&xml).unwrap();
        }
    }

    #[test]
    fn parses_css_color_and_size() {
        assert_eq!(parse_color("#abc"), Some("AABBCC".to_owned()));
        assert_eq!(parse_size("12pt"), Some(24));
    }
}
