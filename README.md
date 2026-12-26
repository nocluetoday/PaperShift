# PaperShift

PaperShift is a small, native macOS app for converting documents and saving pasted text. Drop in a Word file, choose PDF, and click **Convert** at the top of the window. Or paste Markdown, make a quick edit, and save it as an editable Word document.

Conversions run locally. The app uses Rust and the macOS AppKit, WebKit, and PDFKit frameworks. You don't need Microsoft Office, LibreOffice, Pandoc, or an account.

## Build and install

Use a Mac with macOS 14 or later, the Xcode Command Line Tools, and a current stable [Rust toolchain](https://rustup.rs/). PaperShift has been tested on Apple silicon.

```sh
git clone https://github.com/nocluetoday/PaperShift.git
cd PaperShift
./build.sh
open dist/PaperShift.app
```

The first build downloads the Rust dependencies. To install, drag **PaperShift.app** from the `dist` folder into Applications. The build script signs the app locally for use on your Mac.

## Convert a file

1. Drag one file into the window or click **Choose File…**.
2. Select the output format at the top. The menu shows the available conversions for that file.
3. Click **Convert**, then **Show in Finder**.

PaperShift saves a new copy beside the original. If `Notes.pdf` already exists, the next copy becomes `Notes 2.pdf`. The source file stays untouched.

## Save pasted text

Click **Paste Text** to bring in your clipboard, or press **Command-N** to open the text pad. Make your edits, choose the output format, and click **Save As…** to pick a name and folder.

Turn on **Read as Markdown** to render syntax such as `# Heading`, `**bold**`, lists, and tables. Leave it off to keep formatting from rich text. If you switch to a file, **Resume Text** brings your draft back while the app is open.

## Formats

| Input | Output |
| --- | --- |
| Word (`.docx`, `.doc`), Markdown (`.md`, `.markdown`), RTF, ODT, HTML, or UTF-8 text | PDF, DOCX, Markdown, RTF, ODT, HTML, or TXT, excluding the input format |
| Pasted text | PDF, DOCX, Markdown, RTF, ODT, HTML, or TXT |
| PDF | DOCX, Markdown, RTF, ODT, HTML, or TXT |
| PowerPoint (`.pptx`) or Excel (`.xlsx`) | PDF |

### Choosing a Word export for a PDF

- **Word · Page images** keeps each PDF page as an image on a Word page. Use this for scans or when appearance matters most. The text inside the image cannot be edited.
- **Word · Editable** extracts selectable text. Images and page layout are lost. The other text-based PDF exports also require selectable text. PaperShift does not perform OCR.

### What can change

Fonts, margins, and page breaks can shift. Check documents with complex tables, headers, footers, or multiple columns before sharing. Slide and spreadsheet export is basic. Charts and slide themes may be missing, and formulas are not recalculated.

For Markdown and HTML, keep linked images in the document's folder or a subfolder. PaperShift skips remote images. Plain text drops formatting and images.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
./build.sh
```

The Rust app handles the window, conversion routing, Markdown, and Office document formats. A small Objective-C helper in [src/render.m](src/render.m) gives the macOS rendering frameworks their own main run loop. The tests use synthetic documents in temporary folders.

## License

[MIT](LICENSE)
