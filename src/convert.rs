use crate::markup;
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
pub const TYPES: &[&str] = &[
    "docx", "pdf", "md", "markdown", "doc", "rtf", "odt", "html", "htm", "txt", "pptx", "xlsx",
];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    Pdf,
    Pages,
    Word,
    Markdown,
    Rtf,
    Odt,
    Html,
    Text,
}
use Format::*;

impl Format {
    pub fn title(self) -> &'static str {
        match self {
            Pdf => "PDF",
            Pages => "Word · Page images",
            Word => "Word · Editable",
            Markdown => "Markdown (.md)",
            Rtf => "Rich text (.rtf)",
            Odt => "OpenDocument (.odt)",
            Html => "Web page (.html)",
            Text => "Plain text (.txt)",
        }
    }
    pub fn ext(self) -> &'static str {
        match self {
            Pdf => "pdf",
            Pages | Word => "docx",
            Markdown => "md",
            Rtf => "rtf",
            Odt => "odt",
            Html => "html",
            Text => "txt",
        }
    }
    pub fn hint(self, input: &Path) -> &'static str {
        match self {
            Pages => "Keeps the page layout as images. Text won’t be editable.",
            _ if ext(input) == "pdf" => {
                "Extracts selectable text only. Images and layout will be lost."
            }
            Text => "Keeps the text only. Formatting and images will be lost.",
            Markdown => "Keeps headings, lists and tables where possible.",
            Pdf if matches!(ext(input).as_str(), "pptx" | "xlsx") => {
                "Basic export. Charts, formulas and complex layouts may change."
            }
            Pdf => "Keeps page layout where possible. Fonts and page breaks may vary.",
            _ => "Keeps text editable. Some formatting may change.",
        }
    }
}

fn ext(path: &Path) -> String {
    match path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "markdown" => "md".into(),
        "htm" => "html".into(),
        s => s.into(),
    }
}

pub fn targets(path: &Path) -> Vec<Format> {
    let source = ext(path);
    match source.as_str() {
        "pdf" => vec![Pages, Word, Markdown, Text, Rtf, Odt, Html],
        "pptx" | "xlsx" => vec![Pdf],
        s if TYPES.contains(&s) => [Pdf, Word, Markdown, Rtf, Odt, Html, Text]
            .into_iter()
            .filter(|f| f.ext() != s)
            .collect(),
        _ => vec![],
    }
}

type Conversion<T> = Result<T, String>;
fn io_error(e: io::Error) -> String {
    format!("File error: {e}")
}

// The native helper has its own main thread and no dependency on PATH.
fn native(
    input: &Path,
    output: &Path,
    from: &str,
    to: &str,
    geometry: Option<[f64; 3]>,
) -> Conversion<()> {
    let exe = std::env::current_exe().map_err(io_error)?;
    let bundled = exe
        .parent()
        .and_then(Path::parent)
        .ok_or("Missing app bundle.")?
        .join("Helpers/PaperShiftRender");
    let helper = if cfg!(test) || cfg!(debug_assertions) {
        PathBuf::from(env!("OUT_DIR")).join("PaperShiftRender")
    } else {
        bundled
    };
    let mut cmd = Command::new(helper);
    cmd.arg(input).arg(output).arg(from).arg(to);
    if let Some(page) = geometry {
        cmd.args(page.map(|v| v.to_string()));
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Couldn’t start the built-in renderer.")?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(io_error)? {
            if status.success() && output.is_file() {
                return Ok(());
            }
            return Err(format!(
                "macOS couldn’t convert this {from} document to {to}."
            ));
        }
        if start.elapsed() > Duration::from_secs(45) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Document rendering timed out.".into());
        }
        thread::sleep(Duration::from_millis(15));
    }
}

const LETTER: [f64; 3] = [612., 792., 54.];

fn paper(input: &Path) -> Option<[f64; 3]> {
    let xml = crate::archive::Archive::open(input)
        .ok()?
        .text("word/document.xml")
        .ok()?;
    let doc = roxmltree::Document::parse(&xml).ok()?;
    let section = doc.descendants().find(|n| n.has_tag_name("sectPr"))?;
    let read = |tag: &str, key: &str| -> Option<f64> {
        let element = section.children().find(|n| n.has_tag_name(tag))?;
        let twips = element
            .attributes()
            .find(|a| a.name() == key)?
            .value()
            .parse::<u32>()
            .ok()?;
        Some(twips as f64 / 20.)
    };
    let w = read("pgSz", "w")?;
    let h = read("pgSz", "h")?;
    if !(72.0..=2000.).contains(&w) || !(72.0..=2000.).contains(&h) {
        return None;
    }
    let margin = read("pgMar", "left").unwrap_or(54.).min(w.min(h) / 4.);
    Some([w, h, margin])
}

fn render(input: &Path, format: Format, tmp: &Path, skipped: &mut usize) -> Conversion<PathBuf> {
    let out = tmp.join("result").with_extension(format.ext());
    let source = ext(input);
    if format == Pages {
        crate::pdf::to_docx(input, &out)?;
        return Ok(out);
    }
    if matches!(source.as_str(), "rtf" | "doc" | "odt") && matches!(format, Rtf | Odt) {
        native(input, &out, &source, format.ext(), None)?;
        return Ok(out);
    }
    let mut page = LETTER;
    let mut css = String::new();
    let fragment = match source.as_str() {
        "pdf" | "txt" => {
            let text = if source == "pdf" {
                crate::pdf::extract(input)?
            } else {
                fs::read_to_string(input).map_err(|_| "Choose a UTF-8 text file.")?
            };
            if format == Text {
                fs::write(&out, text).map_err(io_error)?;
                return Ok(out);
            }
            format!(
                "<div style=\"white-space:pre-wrap\">{}</div>",
                markup::escape(&text)
                    .replace("\r\n", "\n")
                    .replace('\n', "<br>")
            )
        }
        "docx" => {
            let fragment = crate::docx::html(input, skipped)?;
            if format == Pdf {
                page = paper(input).unwrap_or(LETTER);
                if fragment.starts_with("<div class=\"page-image\">") {
                    page[2] = 0.;
                    css = format!(
                        ".page-image{{width:{}pt;height:{}pt;line-height:0;break-inside:avoid}}.page-image img{{height:100%!important;width:100%!important;display:block}}",
                        page[0], page[1]
                    );
                }
            }
            fragment
        }
        "pptx" | "xlsx" => {
            page = [720., 540., 0.];
            crate::office::html(input, source == "pptx", skipped)?
        }
        "rtf" | "doc" | "odt" => {
            let html = tmp.join("import.html");
            native(input, &html, &source, "html", None)?;
            let text = fs::read_to_string(html).map_err(io_error)?;
            if let Some((_, tail)) = text.split_once("<style type=\"text/css\">")
                && let Some((style, _)) = tail.split_once("</style>")
            {
                css = style.to_string();
            }
            let fragment = text
                .split_once("<body>")
                .and_then(|(_, rest)| rest.split_once("</body>"))
                .ok_or("No readable document body.")?
                .0;
            if matches!(format, Word | Markdown) {
                markup::normalized(fragment, tmp, skipped, &css)?
            } else {
                fragment.to_string()
            }
        }
        "html" | "md" => {
            let text = fs::read_to_string(input).map_err(|_| "Choose a UTF-8 file.")?;
            let raw = if source == "md" {
                markup::markdown(&text)
            } else {
                text
            };
            markup::clean(&raw, input.parent().ok_or("Missing folder.")?, skipped)?
        }
        _ => return Err("Unsupported file.".into()),
    };
    if fragment.trim().is_empty() {
        return Err("No convertible content.".into());
    }
    match format {
        Word => crate::word::write(&fragment, &out, skipped)?,
        Markdown | Text => {
            let value = markup::text(&fragment, format == Markdown);
            if value.trim().is_empty() {
                return Err("No text to export.".into());
            }
            fs::write(&out, value).map_err(io_error)?;
        }
        Html => fs::write(&out, markup::document(&fragment, &css)).map_err(io_error)?,
        Pdf | Rtf | Odt => {
            let path = tmp.join("styled.html");
            css.push_str(&format!(
                "body img{{max-height:{}pt}}",
                page[1] - 2. * page[2]
            ));
            fs::write(&path, markup::document(&fragment, &css)).map_err(io_error)?;
            native(
                &path,
                &out,
                "html",
                format.ext(),
                (format == Pdf).then_some(page),
            )?;
        }
        Pages => unreachable!(),
    }
    Ok(out)
}

pub struct Saved {
    pub path: PathBuf,
    pub skipped: usize,
}

pub const TEXT_TARGETS: &[Format] = &[Pdf, Word, Markdown, Rtf, Odt, Html, Text];

/// The system save panel has already asked before replacing an existing file.
pub fn save_text(
    bytes: Vec<u8>,
    source: Format,
    target: Format,
    destination: PathBuf,
) -> Conversion<Saved> {
    if !TEXT_TARGETS.contains(&target)
        || !matches!(source, Markdown | Text | Rtf)
        || ext(&destination) != target.ext()
    {
        return Err("Choose a filename with the selected extension.".into());
    }
    let tmp = tempfile::tempdir().map_err(io_error)?;
    let input = tmp.path().join("paste").with_extension(source.ext());
    fs::write(&input, bytes).map_err(io_error)?;
    let mut skipped = 0;
    let output = if source == target {
        input
    } else {
        render(&input, target, tmp.path(), &mut skipped)?
    };
    let mut staged = stage(&output, &destination)?;
    staged.as_file_mut().sync_all().map_err(io_error)?;
    staged
        .persist(&destination)
        .map_err(|e| io_error(e.error))?;
    Ok(Saved {
        path: destination,
        skipped,
    })
}

fn stage(result: &Path, destination: &Path) -> Conversion<tempfile::NamedTempFile> {
    let mut src = fs::File::open(result).map_err(io_error)?;
    if src.metadata().map_err(io_error)?.len() == 0 {
        return Err("No content could be converted.".into());
    }
    let parent = destination.parent().ok_or("Missing destination folder.")?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)
        .map_err(|_| "Cannot save here. Choose a writable folder.")?;
    io::copy(&mut src, &mut staged).map_err(io_error)?;
    Ok(staged)
}

pub fn convert(input: &Path, format: Format) -> Conversion<Saved> {
    if !input.is_file() || !targets(input).contains(&format) {
        return Err("Choose a supported document.".into());
    }
    let tmp = tempfile::tempdir().map_err(io_error)?;
    let mut skipped = 0;
    let result = render(input, format, tmp.path(), &mut skipped)?;
    let mut staged = stage(&result, input)?;
    let parent = input.parent().ok_or("Missing destination folder.")?;
    let stem = input.file_stem().ok_or("Missing document name.")?;
    for n in 1..=10000 {
        let mut name = stem.to_owned();
        if n > 1 {
            name.push(format!(" {n}"))
        }
        name.push(format!(".{}", format.ext()));
        let path = parent.join(name);
        match staged.persist_noclobber(&path) {
            Ok(_) => return Ok(Saved { path, skipped }),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => staged = e.file,
            Err(e) => return Err(io_error(e.error)),
        }
    }
    Err("Too many copies. Rename the source file.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    const IMAGE: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

    #[test]
    fn pasted_text_and_markdown() {
        let tmp = tempfile::tempdir().unwrap();
        let paste = b"# Test\n\nSome **bold** text\n";
        for f in TEXT_TARGETS {
            let destination = tmp.path().join("Draft").with_extension(f.ext());
            let saved = save_text(paste.to_vec(), Markdown, *f, destination.clone()).unwrap();
            assert_eq!(saved.path, destination);
            if *f == Markdown {
                assert_eq!(fs::read(destination).unwrap(), paste)
            } else if *f == Html {
                assert!(
                    fs::read_to_string(destination)
                        .unwrap()
                        .contains("<strong>bold</strong>")
                )
            } else if *f == Pdf {
                assert!(
                    crate::pdf::extract(&destination)
                        .unwrap()
                        .contains("Some bold text")
                )
            }
        }
        let raw = br"{\rtf1\ansi New \b note\b0\par}";
        let path = tmp.path().join("note.docx");
        save_text(raw.to_vec(), Rtf, Word, path.clone()).unwrap();
        let md = convert(&path, Markdown).unwrap();
        assert!(fs::read_to_string(md.path).unwrap().contains("**note**"));
        let plain = tmp.path().join("plain.txt");
        save_text(paste.to_vec(), Text, Text, plain.clone()).unwrap();
        assert_eq!(fs::read(plain).unwrap(), paste);
    }

    #[test]
    fn formats_match_input() {
        assert_eq!(targets(Path::new("a.PDF"))[0], Pages);
        assert_eq!(targets(Path::new("a.xlsx")), vec![Pdf]);
        assert!(!targets(Path::new("a.markdown")).contains(&Markdown));
        assert!(!targets(Path::new("a.doCX")).contains(&Word));
        assert!(targets(Path::new("a.zip")).is_empty());
    }

    #[test]
    fn local_images_stay_in_source_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::write(root.join("a b.png"), STANDARD.decode(IMAGE).unwrap()).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", root.join("outside.png")).unwrap();
        let mut skipped = 0;
        let html=markup::clean(r#"<img src="a%20b.png"><img src="outside.png"><img src="https://example.invalid/file.png"><script>alert(1)</script>"#,&root,&mut skipped).unwrap();
        assert_eq!(skipped, 2);
        assert!(html.contains(IMAGE));
        assert!(!html.contains("alert") && !html.contains("https"));
    }

    #[test]
    fn round_trip_preserves_content_and_originals() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("Demo #1 · résumé.md");
        let contents = "# A sample\n\nText with **bold**.\n\n| Item | Qty |\n| --- | --- |\n| Oranges | 12 |\n\n![dot](dot.png)\n";
        fs::write(&path, contents).unwrap();
        fs::write(tmp.path().join("dot.png"), STANDARD.decode(IMAGE).unwrap()).unwrap();
        let existing = path.with_extension("docx");
        fs::write(&existing, b"original").unwrap();
        let word = convert(&path, Word).unwrap();
        assert_eq!(word.skipped, 0);
        assert_eq!(word.path.file_name().unwrap(), "Demo #1 · résumé 2.docx");
        assert_eq!(fs::read(&existing).unwrap(), b"original");
        let md = fs::read_to_string(convert(&word.path, Markdown).unwrap().path).unwrap();
        assert!(
            md.contains("# A sample")
                && md.contains("**bold**")
                && md.contains("Oranges")
                && md.contains("data:image/png"),
            "{md}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), contents);
        let pdf = convert(&word.path, Pdf).unwrap().path;
        let text = fs::read_to_string(convert(&pdf, Text).unwrap().path).unwrap();
        assert!(text.contains("Oranges") && text.contains("bold"), "{text}");
        let editable = convert(&pdf, Word).unwrap().path;
        assert!(
            fs::read_to_string(convert(&editable, Text).unwrap().path)
                .unwrap()
                .contains("Oranges")
        );
        let fixed = convert(&pdf, Pages).unwrap().path;
        let preview = convert(&fixed, Pdf).unwrap().path;
        assert!(fs::metadata(preview).unwrap().len() > 1000);
    }

    #[test]
    fn additional_formats_keep_text() {
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("one.txt");
        fs::write(&input, "# Literal <angle> & café\nLine 2").unwrap();
        for f in [Rtf, Odt, Html, Markdown] {
            let file = convert(&input, f).unwrap().path;
            let back = convert(&file, Text).unwrap().path;
            let text = fs::read_to_string(back).unwrap();
            assert!(
                text.contains("Literal") && text.contains("café") && text.contains("Line 2"),
                "{f:?}: {text}"
            );
        }
    }

    #[test]
    fn multi_page_pdf_and_layout_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("long.md");
        let contents = (1..=120)
            .map(|n| format!("Paragraph {n:03} ends here.\n\n"))
            .collect::<String>();
        fs::write(&input, contents).unwrap();
        let file = convert(&input, Pdf).unwrap().path;
        let text = crate::pdf::extract(&file).unwrap();
        for n in 1..=120 {
            assert_eq!(
                text.matches(&format!("Paragraph {n:03}")).count(),
                1,
                "Lost or duplicated paragraph {n}"
            );
        }
        let count = crate::pdf::page_count(&file);
        assert!(count >= 3);
        let fixed = convert(&file, Pages).unwrap().path;
        let preview = convert(&fixed, Pdf).unwrap().path;
        assert_eq!(crate::pdf::page_count(&preview), count);
    }

    #[test]
    fn slides_and_sheets_stay_on_separate_pages() {
        let tmp = tempfile::tempdir().unwrap();
        for (extension, dirname) in [("pptx", "ppt/slides"), ("xlsx", "xl/worksheets")] {
            let root = tmp.path().join(extension);
            let dir = root.join(dirname);
            fs::create_dir_all(&dir).unwrap();
            for (n, title) in [(1, "Morning"), (2, "Evening")] {
                if extension == "pptx" {
                    fs::write(dir.join(format!("slide{n}.xml")),format!("<sld><spTree><sp><txBody><p><r><t>{title}</t></r></p></txBody></sp></spTree></sld>")).unwrap();
                } else {
                    fs::write(dir.join(format!("sheet{n}.xml")),format!(r#"<worksheet><sheetData><row><c r="B1" t="inlineStr"><is><t>{title}</t></is></c></row></sheetData></worksheet>"#)).unwrap();
                }
            }
            if extension == "pptx" {
                fs::create_dir_all(root.join("ppt/_rels")).unwrap();
                fs::write(root.join("ppt/presentation.xml"),r#"<presentation xmlns:r="urn:relationships"><sldIdLst><sldId id="257" r:id="second"/><sldId id="256" r:id="first"/></sldIdLst></presentation>"#).unwrap();
                fs::write(root.join("ppt/_rels/presentation.xml.rels"),r#"<Relationships><Relationship Id="first" Type="urn:office/slide" Target="slides/slide1.xml"/><Relationship Id="second" Type="urn:office/slide" Target="/ppt/slides/slide2.xml"/></Relationships>"#).unwrap();
            }
            let input = tmp.path().join(format!("test.{extension}"));
            crate::archive::package(&root, &input).unwrap();
            let output = convert(&input, Pdf).unwrap().path;
            assert_eq!(crate::pdf::page_count(&output), 2, "{extension}");
            let text = crate::pdf::extract(&output).unwrap();
            assert!(
                text.contains("Morning") && text.contains("Evening"),
                "{extension}: {text}"
            );
            if extension == "pptx" {
                assert!(text.find("Evening") < text.find("Morning"), "{text}");
            }
        }
    }
}
