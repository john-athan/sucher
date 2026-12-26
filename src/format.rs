// The single file-classification registry (ADR 0001).
//
// One `Format` enum answers both questions the app used to answer with two
// diverging tables: *which viewer opens a file* and *how the browser presents
// it* (colour / glyph / label). Adding a file type touches exactly one place.
//
// Classification is a PURE function `classify(key, is_dir, head)`, key first,
// with a byte `head` disambiguating only unknown / empty-key files, unit-tested
// without the filesystem. The key is `highlight::lang_key(file_name)`: usually
// the lowercased extension, but a canonical pseudo-extension for the file
// families whose NAME is their type (`Dockerfile`, `Makefile`, `.gitignore`).
// The thin `classify_path` wrapper does the only IO (reading the head when the
// key can't decide).

use crate::highlight;
use crate::theme;
use crate::ui::style::Color;
use std::fs;
use std::io::Read;
use std::path::Path;

/// How many bytes of a file's head disambiguate an unknown extension.
const HEAD_BYTES: usize = 8 * 1024;

/// A classified file. Each variant answers "which viewer opens me" (`opens`)
/// and "how does the browser show me" (`color` / `glyph` / `label`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Directory,
    Markdown,
    Html,
    Text,
    Sheet,
    // Only ever constructed with the `data` feature (ADR 0016); the variant is
    // unconditional so the grid's dispatch arms compile in the lean build too.
    #[cfg_attr(not(feature = "data"), allow(dead_code))]
    Data,
    Image,
    Svg,
    Pdf,
    Video,
    Docx,
    Pptx,
    Epub,
    Ipynb,
    Email,
    Keynote,
    Doc,
    Audio,
    Archive,
    Binary,
}

/// Classify a file from its [`highlight::lang_key`], its directory-ness, and an
/// optional byte `head`. PURE, no IO.
///
/// A known key wins outright and ignores `head`. For an unknown or empty key we
/// consult `head`: textual gives [`Format::Text`], otherwise [`Format::Binary`].
/// `head == None` (the directory list, which classifies by key only) also
/// yields `Binary` for an unknown key.
pub fn classify(key: &str, is_dir: bool, head: Option<&[u8]>) -> Format {
    if is_dir {
        return Format::Directory;
    }
    match key {
        "md" | "markdown" | "mdx" => Format::Markdown,
        // HTML is reduced to markdown (ADR 0008), not shown as source.
        "html" | "htm" | "xhtml" => Format::Html,
        // Tabular data, including csv/tsv, belongs in the grid viewer.
        "xlsx" | "xls" | "xlsm" | "xlsb" | "ods" | "csv" | "tsv" => Format::Sheet,
        // Data files (ADR 0016): the DuckDB-backed grid, Parquet, JSONL, SQLite,
        // DuckDB. Feature-gated: without `data` these fall through to their prior
        // handling (parquet → Binary hexdump, jsonl → Text), so the classifier is
        // honest about what this build can actually open.
        #[cfg(feature = "data")]
        "parquet" | "pq" | "jsonl" | "ndjson" | "sqlite" | "sqlite3" | "db" | "db3" | "duckdb"
        | "ddb" => Format::Data,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tiff" | "tif" | "ico" => Format::Image,
        "pdf" => Format::Pdf,
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v" => Format::Video,
        "docx" => Format::Docx,
        "pptx" => Format::Pptx,
        // EPUB is a zip of XHTML reduced to markdown, like docx/pptx (ADR 0009).
        "epub" => Format::Epub,
        // A Jupyter notebook is a JSON document of cells reduced to markdown.
        "ipynb" => Format::Ipynb,
        // A saved message, RFC 5322 (.eml) or Outlook's property store (.msg),
        // reduced to markdown like the other document containers (ADR 0021).
        "eml" | "msg" => Format::Email,
        "key" => Format::Keynote,
        "doc" | "rtf" | "odt" | "ppt" => Format::Doc,
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" => Format::Audio,
        "zip" | "gz" | "tar" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "zst" => Format::Archive,
        // SVG is XML markup we can now both rasterise and show as source.
        "svg" => Format::Svg,
        // Any other known source / plain-text key.
        e if highlight::is_text_ext(e) => Format::Text,
        // Unknown or empty key: the head decides text vs binary.
        _ => match head {
            Some(h) if looks_textual(h) => Format::Text,
            _ => Format::Binary,
        },
    }
}

/// True when `head` looks like text: no NUL byte AND valid UTF-8, tolerating an
/// incomplete final multi-byte sequence split by the read boundary (its
/// `valid_up_to()` falls within the last 3 bytes of the head). Empty head → false.
fn looks_textual(head: &[u8]) -> bool {
    if head.is_empty() || head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        // Accept only a truncated trailing char (a UTF-8 sequence is at most 4
        // bytes, so a boundary split leaves ≤ 3 valid-but-incomplete bytes).
        Err(e) => e.valid_up_to() >= head.len().saturating_sub(3),
    }
}

/// IO wrapper around [`classify`]: computes `is_dir` and the file's
/// [`highlight::lang_key`], and, only when the key can't decide, reads up to
/// [`HEAD_BYTES`] of the file to distinguish text from binary.
pub fn classify_path(path: &Path) -> Format {
    let is_dir = path.is_dir();
    let key = path
        .file_name()
        .map(|n| highlight::lang_key(&n.to_string_lossy()))
        .unwrap_or_default();
    // `classify` with no head returns `Binary` exactly for an unknown/empty
    // key; that's the only case worth a file read.
    match classify(&key, is_dir, None) {
        Format::Binary => classify(&key, is_dir, read_head(path).as_deref()),
        other => other,
    }
}

/// Read up to [`HEAD_BYTES`] of a file's head; None on any IO error.
fn read_head(path: &Path) -> Option<Vec<u8>> {
    // Opening a named pipe blocks until somebody writes to it.
    if !fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let mut f = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; HEAD_BYTES];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    Some(buf)
}

impl Format {
    /// Human-readable category name (browser label + "no viewer for …" text).
    pub fn label(&self) -> &'static str {
        match self {
            Format::Directory => "Directory",
            Format::Markdown => "Markdown",
            Format::Html => "HTML",
            Format::Text => "Text",
            Format::Sheet => "Spreadsheet",
            Format::Data => "Data",
            Format::Image => "Image",
            Format::Svg => "SVG",
            Format::Pdf => "PDF",
            Format::Video => "Video",
            Format::Docx => "Word Document",
            Format::Pptx => "Presentation",
            Format::Epub => "E-book",
            Format::Ipynb => "Notebook",
            Format::Email => "Email",
            Format::Keynote => "Keynote",
            Format::Doc => "Document",
            Format::Audio => "Audio",
            Format::Archive => "Archive",
            Format::Binary => "File",
        }
    }

    /// Single-column glyph for the browser list; ASCII-safe Unicode.
    pub fn glyph(&self) -> &'static str {
        match self {
            Format::Directory => "▸",
            Format::Image | Format::Svg => "▦",
            Format::Video => "▶",
            Format::Audio => "♪",
            Format::Pdf => "▤",
            Format::Sheet => "▤",
            // A distinct glyph from Sheet's, same grid viewer, different family
            // (queryable data files vs spreadsheets).
            Format::Data => "▨",
            Format::Keynote => "▦",
            Format::Markdown
            | Format::Html
            | Format::Docx
            | Format::Pptx
            | Format::Epub
            | Format::Ipynb
            | Format::Email
            | Format::Doc => "▢",
            Format::Text => "◇",
            Format::Archive => "▣",
            Format::Binary => "·",
        }
    }

    /// Palette colour for the browser (see `crate::theme`).
    pub fn color(&self) -> Color {
        match self {
            Format::Directory => theme::palette().dir,
            Format::Image | Format::Svg | Format::Keynote => theme::palette().image,
            Format::Video | Format::Audio => theme::palette().video,
            Format::Pdf => theme::palette().pdf,
            // Data files share the tabular colour, they open in the same grid.
            Format::Sheet | Format::Data => theme::palette().sheet,
            Format::Markdown
            | Format::Html
            | Format::Docx
            | Format::Pptx
            | Format::Epub
            | Format::Ipynb
            | Format::Email
            | Format::Doc => theme::palette().doc,
            Format::Text => theme::palette().code,
            Format::Archive => theme::palette().archive,
            Format::Binary => theme::palette().other,
        }
    }

    /// Does Sucher have a viewer that opens this format?
    pub fn opens(&self) -> bool {
        matches!(
            self,
            Format::Markdown
                | Format::Html
                | Format::Text
                | Format::Sheet
                | Format::Data
                | Format::Image
                | Format::Svg
                | Format::Pdf
                | Format::Video
                | Format::Docx
                | Format::Pptx
                | Format::Epub
                | Format::Ipynb
                | Format::Email
                | Format::Keynote
                | Format::Archive
                | Format::Binary
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_named_pipe_is_classified_without_being_opened() {
        let dir = crate::testtmp::TempDir::new().unwrap();
        let pipe = dir.path().join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        // Would block here for good if the head were read.
        assert_eq!(classify_path(&pipe), Format::Binary);
    }

    /// Classify a file by key only (as the directory list does).
    fn by_ext(key: &str) -> Format {
        classify(key, false, None)
    }

    #[test]
    fn directories_win_over_any_extension() {
        assert_eq!(classify("rs", true, None), Format::Directory);
        assert_eq!(classify("", true, None), Format::Directory);
    }

    #[test]
    fn tabular_text_is_a_sheet() {
        // ADR-0001 divergence: browser said "Spreadsheet", Enter opened Markdown.
        assert_eq!(by_ext("csv"), Format::Sheet);
        assert_eq!(by_ext("tsv"), Format::Sheet);
        assert_eq!(by_ext("xlsx"), Format::Sheet);
    }

    #[test]
    fn svg_is_its_own_format() {
        // Now rasterisable (resvg) *and* shown as source, its own viewer.
        assert_eq!(by_ext("svg"), Format::Svg);
        assert!(by_ext("svg").opens());
    }

    #[test]
    fn office_binaries_are_doc_not_markdown() {
        // ADR-0001 divergence: read_to_string on binary → Markdown garbage.
        assert_eq!(by_ext("doc"), Format::Doc);
        assert_eq!(by_ext("rtf"), Format::Doc);
        assert_eq!(by_ext("ppt"), Format::Doc);
    }

    #[test]
    fn pptx_and_keynote_have_their_own_viewers() {
        // pptx → markdown conversion; key → embedded-preview image.
        assert_eq!(by_ext("pptx"), Format::Pptx);
        assert_eq!(by_ext("key"), Format::Keynote);
        assert!(by_ext("pptx").opens());
        assert!(by_ext("key").opens());
    }

    #[test]
    fn epub_is_its_own_format() {
        // ADR 0009: .epub is a zip of XHTML reduced to markdown, like docx/pptx.
        assert_eq!(by_ext("epub"), Format::Epub);
        assert!(by_ext("epub").opens());
    }

    #[test]
    fn ipynb_is_its_own_format() {
        // A Jupyter notebook is a JSON document of cells reduced to markdown.
        assert_eq!(by_ext("ipynb"), Format::Ipynb);
        assert!(by_ext("ipynb").opens());
    }

    #[cfg(feature = "data")]
    #[test]
    fn data_files_are_their_own_format() {
        // ADR 0016: DuckDB-backed grid, Parquet, JSONL, SQLite, DuckDB.
        for e in [
            "parquet", "pq", "jsonl", "ndjson", "sqlite", "sqlite3", "db", "db3", "duckdb", "ddb",
        ] {
            assert_eq!(by_ext(e), Format::Data, "{e} should be Data");
        }
        assert!(by_ext("parquet").opens());
        // A `.json` file is usually one document, not a table, it stays Text.
        assert_eq!(by_ext("json"), Format::Text);
    }

    #[test]
    fn saved_messages_are_their_own_format() {
        // ADR 0021: both mail containers reduce to markdown, one viewer.
        assert_eq!(by_ext("eml"), Format::Email);
        assert_eq!(by_ext("msg"), Format::Email);
        assert!(by_ext("eml").opens());
    }

    #[test]
    fn source_code_is_text_not_markdown() {
        // ADR-0001 divergence: any code fell through to Markdown, mangled.
        assert_eq!(by_ext("rs"), Format::Text);
        assert_eq!(by_ext("py"), Format::Text);
        assert_eq!(by_ext("json"), Format::Text);
    }

    #[test]
    fn html_is_its_own_format() {
        // ADR 0008: .html reduces to markdown, it no longer opens as Text source.
        assert_eq!(by_ext("html"), Format::Html);
        assert_eq!(by_ext("htm"), Format::Html);
        assert_eq!(by_ext("xhtml"), Format::Html);
        assert!(by_ext("html").opens());
    }

    #[test]
    fn known_media_and_doc_extensions() {
        assert_eq!(by_ext("md"), Format::Markdown);
        assert_eq!(by_ext("docx"), Format::Docx);
        assert_eq!(by_ext("png"), Format::Image);
        assert_eq!(by_ext("pdf"), Format::Pdf);
        assert_eq!(by_ext("mp4"), Format::Video);
        assert_eq!(by_ext("mp3"), Format::Audio);
        assert_eq!(by_ext("zip"), Format::Archive);
    }

    #[test]
    fn dockerfile_key_is_text_and_opens() {
        // ADR 0018: a Dockerfile has no extension, but its lang_key is
        // "dockerfile" and it must classify as Text, not Binary.
        assert_eq!(classify("dockerfile", false, None), Format::Text);
        assert!(classify("dockerfile", false, None).opens());
    }

    #[test]
    fn gitignore_key_is_text() {
        assert_eq!(classify("gitignore", false, None), Format::Text);
    }

    #[test]
    fn unknown_extension_without_head_is_binary() {
        // The directory list passes no head: unknown ext → Binary (by extension).
        assert_eq!(by_ext("wat"), Format::Binary);
        assert_eq!(by_ext(""), Format::Binary);
    }

    #[test]
    fn unknown_extension_with_textual_head_is_text() {
        let head = b"hello, this is plain text\n";
        assert_eq!(classify("", false, Some(head)), Format::Text);
        assert_eq!(classify("wat", false, Some(head)), Format::Text);
    }

    #[test]
    fn unknown_extension_with_nul_head_is_binary() {
        let head = b"\x89PNG\x00\x01\x02binary";
        assert_eq!(classify("", false, Some(head)), Format::Binary);
        assert_eq!(classify("wat", false, Some(head)), Format::Binary);
    }

    #[test]
    fn known_extension_ignores_head() {
        // A `.rs` stays Text even with binary bytes; extension wins.
        assert_eq!(classify("rs", false, Some(b"\x00\x01")), Format::Text);
    }

    #[test]
    fn looks_textual_boundary_split_char() {
        // "é" is 0xC3 0xA9; drop the trailing byte to simulate a read that split
        // a multi-byte char at the head boundary. Still textual.
        let mut head = "text ends with é".as_bytes().to_vec();
        head.pop(); // remove 0xA9, leaving a lone 0xC3 lead byte
        assert!(looks_textual(&head));
    }

    #[test]
    fn looks_textual_rejects_nul_and_empty() {
        assert!(!looks_textual(b"has a \x00 nul"));
        assert!(!looks_textual(b""));
        assert!(looks_textual(b"plain ascii"));
    }

    #[test]
    fn opens_matches_the_viewable_set() {
        for f in [
            Format::Markdown,
            Format::Html,
            Format::Text,
            Format::Sheet,
            Format::Image,
            Format::Svg,
            Format::Pdf,
            Format::Video,
            Format::Docx,
            Format::Pptx,
            Format::Epub,
            Format::Ipynb,
            Format::Email,
            Format::Keynote,
            Format::Archive,
            Format::Binary,
        ] {
            assert!(f.opens(), "{f:?} should open");
        }
        for f in [Format::Directory, Format::Doc, Format::Audio] {
            assert!(!f.opens(), "{f:?} should not open");
        }
    }
}
