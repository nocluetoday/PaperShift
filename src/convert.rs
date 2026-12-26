use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde_json::Value;
use std::{
    env, fs, io,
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
            Pdf => "Keeps page layout where possible. Fonts may vary.",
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

fn engine(name: &str) -> Conversion<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(exe) = env::current_exe()
        && let Some(contents) = exe.parent().and_then(Path::parent)
    {
        paths.push(contents.join("Resources").join(if name == "soffice" {
            "Office.app/Contents/MacOS/soffice"
        } else {
            "pandoc"
        }));
    }
    if name == "soffice" {
        paths.push("/Applications/LibreOffice.app/Contents/MacOS/soffice".into());
    }
    for bin in ["/opt/homebrew/bin", "/usr/local/bin"] {
        paths.push(Path::new(bin).join(name));
    }
    if cfg!(debug_assertions)
        && let Some(path) = env::var_os("PATH")
    {
        paths.extend(env::split_paths(&path).map(|dir| dir.join(name)));
    }
    paths.into_iter().find(|p| p.is_file()).ok_or_else(|| {
        format!(
            "Missing {name}. Install {} and try again.",
            if name == "soffice" {
                "LibreOffice"
            } else {
                "Pandoc"
            }
        )
    })
}

fn run(cmd: &mut Command, out: &Path, name: &str) -> Conversion<()> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Couldn’t start {name}: {e}"))?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(io_error)? {
            if status.success() && out.is_file() {
                return Ok(());
            }
            return Err(format!(
                "{name} couldn’t convert this file. Check the format and password protection."
            ));
        }
        if start.elapsed() > Duration::from_secs(180) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{name} timed out. Try a smaller file."));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn office(input: &Path, folder: &Path, format: Format) -> Conversion<PathBuf> {
    fs::create_dir(folder).map_err(io_error)?;
    let out = folder
        .join(input.file_name().ok_or("Missing filename")?)
        .with_extension(format.ext());
    let profile = folder.join("profile");
    let url = profile
        .to_string_lossy()
        .split('/')
        .map(|s| utf8_percent_encode(s, NON_ALPHANUMERIC).to_string())
        .collect::<Vec<_>>()
        .join("/");
    let mut cmd = Command::new(engine("soffice")?);
    cmd.arg(format!("-env:UserInstallation=file://{url}"))
        .args([
            "--headless",
            "--norestore",
            "--convert-to",
            format.ext(),
            "--outdir",
        ])
        .arg(folder)
        .arg(input);
    run(&mut cmd, &out, "LibreOffice")?;
    Ok(out)
}

fn pandoc(input: &Path, from: &str, out: &Path, to: &str) -> Conversion<()> {
    let mut cmd = Command::new(engine("pandoc")?);
    cmd.args(["--sandbox", "--wrap=none", "-f", from, "-t", to]);
    if to == "html5" {
        cmd.args([
            "--embed-resources",
            "--standalone",
            "--metadata",
            "pagetitle=Document",
        ]);
    }
    cmd.arg("-o").arg(out).arg(input);
    run(&mut cmd, out, "Pandoc")
}

// Only inline images beneath the selected document’s directory. Pandoc itself
// runs sandboxed, so a reference cannot silently pull in an arbitrary file.
fn inline_images(node: &mut Value, root: &Path, skipped: &mut usize) {
    match node {
        Value::Array(nodes) => {
            for n in nodes {
                inline_images(n, root, skipped)
            }
        }
        Value::Object(map) if map.get("t").and_then(Value::as_str) == Some("Image") => {
            let Some(src) = map.get_mut("c").and_then(|c| c.pointer_mut("/2/0")) else {
                return;
            };
            let Some(link) = src.as_str() else { return };
            if link.starts_with("data:image/") {
                return;
            }
            let path = root.join(percent_decode_str(link).decode_utf8_lossy().as_ref());
            if let Ok(path) = path.canonicalize()
                && path.starts_with(root)
                && path.is_file()
                && let Some(mime) = match ext(&path).as_str() {
                    "png" => Some("png"),
                    "jpg" | "jpeg" => Some("jpeg"),
                    "gif" => Some("gif"),
                    "webp" => Some("webp"),
                    _ => None,
                }
                && let Ok(data) = fs::read(path)
            {
                *src = Value::String(format!(
                    "data:image/{mime};base64,{}",
                    STANDARD.encode(data)
                ));
            } else {
                *skipped += 1;
                *src = Value::String(String::new());
            }
        }
        Value::Object(map) => {
            for n in map.values_mut() {
                inline_images(n, root, skipped)
            }
        }
        _ => {}
    }
}

fn render(input: &Path, format: Format, tmp: &Path, skipped: &mut usize) -> Conversion<PathBuf> {
    let out = tmp.join("result").with_extension(format.ext());
    let source = ext(input);
    if format == Pages {
        crate::pdf::to_docx(input, &out)?;
        return Ok(out);
    }
    if matches!(
        source.as_str(),
        "doc" | "docx" | "odt" | "rtf" | "pptx" | "xlsx"
    ) && matches!(format, Pdf | Word | Odt | Rtf)
    {
        return office(input, &tmp.join("export"), format);
    }
    let mut path = input.to_owned();
    let from = match source.as_str() {
        "doc" | "rtf" => {
            path = office(input, &tmp.join("import"), Word)?;
            "docx"
        }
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
            let escaped = text
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            let html = escaped.lines().collect::<Vec<_>>().join("<br>\n");
            path = tmp.join("text.html");
            fs::write(&path, format!("<p>{html}</p>")).map_err(io_error)?;
            "html"
        }
        "md" | "html" => {
            path = tmp.join("document.json");
            pandoc(
                input,
                if source == "md" {
                    "gfm-raw_html"
                } else {
                    "html"
                },
                &path,
                "json",
            )?;
            let mut doc: Value = serde_json::from_slice(&fs::read(&path).map_err(io_error)?)
                .map_err(|_| "Invalid document structure.")?;
            let root = input
                .parent()
                .ok_or("Missing source directory.")?
                .canonicalize()
                .map_err(io_error)?;
            inline_images(&mut doc, &root, skipped);
            fs::write(&path, doc.to_string()).map_err(io_error)?;
            "json"
        }
        _ => source.as_str(),
    };
    match format {
        Html => pandoc(&path, from, &out, "html5")?,
        Text => pandoc(&path, from, &out, "plain")?,
        Markdown => {
            // HTML carries embedded image data across the conversion. Plain
            // Markdown export from a Word document leaves broken media links.
            if matches!(from, "docx" | "odt") {
                let web = tmp.join("embedded.html");
                pandoc(&path, from, &web, "html5")?;
                pandoc(&web, "html", &out, "gfm-raw_html")?;
            } else {
                pandoc(&path, from, &out, "gfm-raw_html")?;
            }
        }
        _ => {
            let word = tmp.join("draft.docx");
            pandoc(&path, from, &word, "docx")?;
            if format == Word {
                return Ok(word);
            }
            return office(&word, &tmp.join("export"), format);
        }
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
        let mut doc = serde_json::json!([
            {"t":"Image","c":[[],[],["a%20b.png",""]]},
            {"t":"Image","c":[[],[],["outside.png",""]]},
            {"t":"Image","c":[[],[],["https://example.invalid/file.png",""]]}
        ]);
        let mut skipped = 0;
        inline_images(&mut doc, &root, &mut skipped);
        assert_eq!(skipped, 2);
        assert_eq!(doc[0]["c"][2][0], format!("data:image/png;base64,{IMAGE}"));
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
}
