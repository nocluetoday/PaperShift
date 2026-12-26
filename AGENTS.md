# PaperShift

Native macOS document converter in Rust. Keep conversion local, preserve originals,
and test with synthetic documents in temporary directories only.

Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and
`cargo test`. Use `./build.sh` for the local app bundle. Builds and tests
require macOS and the Xcode command line tools. The private renderer uses AppKit, WebKit and PDFKit.
