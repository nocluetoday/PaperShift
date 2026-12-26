//! Local PDFKit import. Keep the layout as page images or extract text.
use objc2::{
    class, msg_send,
    rc::{Allocated, Retained, autoreleasepool},
    runtime::AnyObject,
};
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage};
use objc2_foundation::{NSDictionary, NSRect, NSSize, NSString, NSURL};
use std::{fs, path::Path, process::Command};

#[link(name = "PDFKit", kind = "framework")]
unsafe extern "C" {}

// PDFKit objects remain on the calling worker thread. Drain each page’s
// autoreleased images before moving on to limit memory for long documents.
fn for_pages(
    input: &Path,
    mut visit: impl FnMut(usize, &AnyObject) -> Result<(), String>,
) -> Result<(), String> {
    autoreleasepool(|_| {
        let url = NSURL::from_file_path(input).ok_or("Invalid PDF path.")?;
        // SAFETY: PDFDocument initWithURL: takes a file URL and may return nil.
        let document: Option<Retained<AnyObject>> = unsafe {
            let allocated: Allocated<AnyObject> = msg_send![class!(PDFDocument), alloc];
            msg_send![allocated,initWithURL:&*url]
        };
        let document = document.ok_or("Couldn’t open this PDF.")?;
        let locked: bool = unsafe { msg_send![&*document, isLocked] };
        if locked {
            return Err("Unlock the PDF before converting it.".into());
        }
        let count: usize = unsafe { msg_send![&*document, pageCount] };
        if count == 0 {
            return Err("This PDF has no pages.".into());
        }
        for index in 0..count {
            autoreleasepool(|_| {
                let page: Option<Retained<AnyObject>> =
                    unsafe { msg_send![&*document,pageAtIndex:index] };
                visit(index, &*page.ok_or("Couldn’t read a PDF page.")?)
            })?;
        }
        Ok(())
    })
}

pub fn extract(input: &Path) -> Result<String, String> {
    let mut text = String::new();
    for_pages(input, |_, page| {
        let value: Option<Retained<NSString>> = unsafe { msg_send![page, string] };
        if let Some(value) = value {
            if !text.is_empty() {
                text.push_str("\n\n")
            }
            text.push_str(value.to_string().trim());
        }
        Ok(())
    })?;
    if text.trim().is_empty() {
        return Err("No selectable text. Choose Word · Page images for a scan.".into());
    }
    Ok(text)
}

pub fn to_docx(input: &Path, output: &Path) -> Result<(), String> {
    let workspace = tempfile::tempdir().map_err(|e| e.to_string())?;
    let media = workspace.path().join("word/media");
    fs::create_dir_all(&media).map_err(|e| e.to_string())?;
    let mut pages = Vec::new();
    for_pages(input, |index, page| {
        // PDFPage reports the crop box before rotation. Use the visible size.
        const CROP_BOX: isize = 1;
        let bounds: NSRect = unsafe { msg_send![page,boundsForBox:CROP_BOX] };
        let rotation: isize = unsafe { msg_send![page, rotation] };
        let NSSize {
            mut width,
            mut height,
        } = bounds.size;
        if !width.is_finite() || !height.is_finite() || width <= 0. || height <= 0. {
            return Err("Invalid PDF page size.".into());
        }
        if rotation.rem_euclid(180) == 90 {
            std::mem::swap(&mut width, &mut height)
        }
        let scale = (2400. / width.max(height)).min(4.166667);
        let size = NSSize::new(
            (width * scale).round().max(1.),
            (height * scale).round().max(1.),
        );
        let image: Option<Retained<NSImage>> =
            unsafe { msg_send![page,thumbnailOfSize:size, forBox:CROP_BOX] };
        let bitmap = image
            .and_then(|img| img.TIFFRepresentation())
            .and_then(|data| NSBitmapImageRep::imageRepWithData(&data))
            .ok_or("Couldn’t render a PDF page.")?;
        // An empty dictionary requests lossless PNG with the system defaults.
        let png = unsafe {
            bitmap.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        }
        .ok_or("Couldn’t encode a PDF page.")?;
        let filename = format!("page{}.png", index + 1);
        fs::write(media.join(&filename), png.to_vec()).map_err(|e| e.to_string())?;
        pages.push((filename, width, height));
        Ok(())
    })?;
    write_docx_package(workspace.path(), &pages)?;
    let status = Command::new("/usr/bin/zip")
        .args(["-q", "-r", "-0"])
        .arg(output)
        .arg(".")
        .current_dir(workspace.path())
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("Couldn’t create the Word document.".into());
    }
    Ok(())
}

fn write_docx_package(root: &Path, pages: &[(String, f64, f64)]) -> Result<(), String> {
    if pages.is_empty() {
        return Err("Cannot create a DOCX without pages".to_owned());
    }
    let word = root.join("word");
    fs::create_dir_all(&word)
        .map_err(|e| format!("Could not create DOCX metadata directory: {e}"))?;
    let mut relationships = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdStyles" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
"#,
    );
    let mut document = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
<w:body>
"#,
    );
    let mut content_types = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
"#,
    );

    for (index, (filename, width, height)) in pages.iter().enumerate() {
        let relationship_id = format!("rIdImage{}", index + 1);
        relationships.push_str(&format!(
            "  <Relationship Id=\"{relationship_id}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/image\" Target=\"media/{filename}\"/>\n"
        ));
        content_types.push_str(&format!(
            "  <Override PartName=\"/word/media/{filename}\" ContentType=\"image/png\"/>\n"
        ));
        let page_width = points_to_twips(*width);
        let page_height = points_to_twips(*height);
        let cx = points_to_emu(*width);
        let cy = points_to_emu(*height);
        let section = if index + 1 < pages.len() {
            format!(
                "<w:sectPr><w:pgSz w:w=\"{page_width}\" w:h=\"{page_height}\"/><w:pgMar w:top=\"0\" w:right=\"0\" w:bottom=\"0\" w:left=\"0\" w:header=\"0\" w:footer=\"0\" w:gutter=\"0\"/></w:sectPr>"
            )
        } else {
            String::new()
        };
        document.push_str(&format!(
            r#"<w:p>
  <w:pPr><w:spacing w:before="0" w:after="0"/>{section}</w:pPr>
  <w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0"><wp:extent cx="{cx}" cy="{cy}"/><wp:docPr id="{}" name="Page {}"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="{}" name="{}"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="{relationship_id}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r>
</w:p>
"#,
            index + 1,
            index + 1,
            index + 1,
            filename,
            section = section
        ));
    }
    let (_, final_width, final_height) = pages.last().expect("checked above");
    document.push_str(&format!(
        "<w:sectPr><w:pgSz w:w=\"{}\" w:h=\"{}\"/><w:pgMar w:top=\"0\" w:right=\"0\" w:bottom=\"0\" w:left=\"0\" w:header=\"0\" w:footer=\"0\" w:gutter=\"0\"/></w:sectPr></w:body></w:document>\n",
        points_to_twips(*final_width),
        points_to_twips(*final_height)
    ));
    relationships.push_str("</Relationships>\n");
    content_types.push_str("</Types>\n");
    fs::create_dir_all(root.join("_rels"))
        .map_err(|e| format!("Could not create DOCX relationships directory: {e}"))?;
    fs::write(root.join("[Content_Types].xml"), content_types)
        .map_err(|e| format!("Could not write DOCX content types: {e}"))?;
    fs::write(root.join("_rels/.rels"), package_relationships())
        .map_err(|e| format!("Could not write DOCX package relationships: {e}"))?;
    fs::create_dir_all(word.join("_rels"))
        .map_err(|e| format!("Could not create DOCX document relationships: {e}"))?;
    fs::write(word.join("_rels/document.xml.rels"), relationships)
        .map_err(|e| format!("Could not write DOCX document relationships: {e}"))?;
    fs::write(word.join("document.xml"), document)
        .map_err(|e| format!("Could not write DOCX document: {e}"))?;
    fs::write(word.join("styles.xml"), styles_xml())
        .map_err(|e| format!("Could not write DOCX styles: {e}"))?;
    Ok(())
}

fn package_relationships() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdDocument" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>
"#
}

fn styles_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults><w:rPrDefault><w:rPr/></w:rPrDefault><w:pPrDefault><w:pPr/></w:pPrDefault></w:docDefaults>
</w:styles>
"#
}

fn points_to_twips(points: f64) -> i64 {
    (points.max(1.0) * 20.0).round() as i64
}

fn points_to_emu(points: f64) -> i64 {
    (points.max(1.0) * 12_700.0).round() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_dimensions_convert_to_word_units() {
        assert_eq!(points_to_twips(612.0), 12_240);
        assert_eq!(points_to_emu(612.0), 7_772_400);
    }

    #[test]
    fn invalid_pdf_is_rejected() {
        let bad = tempfile::NamedTempFile::new().unwrap();
        assert!(extract(bad.path()).is_err());
    }

    #[test]
    fn package_writer_creates_expected_parts() {
        let workspace = tempfile::tempdir().expect("workspace");
        fs::create_dir_all(workspace.path().join("word/media")).expect("media");
        fs::write(workspace.path().join("word/media/image1.png"), b"PNG").expect("fixture");
        write_docx_package(workspace.path(), &[("image1.png".to_owned(), 612.0, 792.0)])
            .expect("package");
        assert!(workspace.path().join("word/document.xml").is_file());
        assert!(
            workspace
                .path()
                .join("word/_rels/document.xml.rels")
                .is_file()
        );
        let xml = fs::read_to_string(workspace.path().join("word/document.xml")).expect("xml");
        assert!(xml.contains("rIdImage1"));
        assert!(xml.contains("w:w=\"12240\""));
    }
}
