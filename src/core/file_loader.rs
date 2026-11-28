//! File classification, decoding and encoding.
//!
//! Pure logic with no UI/App dependencies so it is fully unit-testable.
//! Pipeline: `load()` -> sniff first bytes -> `classify_sample()` -> either
//! decode into lines + [`DocumentMeta`], or report a non-text kind so the
//! caller can offer a choice (hex / external / cancel) or pick a viewer.
//!
//! Invariant: for any text file, `decode_text` followed by `encode_text`
//! with the returned meta reproduces the original bytes (for unmodified,
//! single-line-ending files).

use chardetng::{Iso2022JpDetection, Utf8Detection};
use encoding_rs::{Encoding, UTF_16BE, UTF_16LE};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

/// How many leading bytes are inspected to classify a file.
pub const SNIFF_BYTES: usize = 8192;
/// Default ceiling for opening a file as editable text (the render path
/// clones the buffer, so very large files are refused until that changes).
pub const DEFAULT_MAX_TEXT_BYTES: u64 = 50 * 1024 * 1024;

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
const UTF16LE_BOM: &[u8] = &[0xFF, 0xFE];
const UTF16BE_BOM: &[u8] = &[0xFE, 0xFF];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,
}

impl LineEnding {
    pub fn as_str(self) -> &'static str {
        match self {
            LineEnding::Lf => "\n",
            LineEnding::CrLf => "\r\n",
        }
    }
}

/// Encoding a text file was read in, so it can be written back unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEncoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    /// Any other single/multi-byte legacy encoding (Windows-1252, Shift_JIS...).
    Legacy(&'static Encoding),
}

impl TextEncoding {
    /// Human readable label for the status bar.
    pub fn label(&self) -> &'static str {
        match self {
            TextEncoding::Utf8 => "UTF-8",
            TextEncoding::Utf8Bom => "UTF-8 BOM",
            TextEncoding::Utf16Le => "UTF-16 LE",
            TextEncoding::Utf16Be => "UTF-16 BE",
            TextEncoding::Legacy(e) => e.name(),
        }
    }
}

/// Per-buffer facts needed to save a file exactly as it was loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentMeta {
    pub encoding: TextEncoding,
    pub line_ending: LineEnding,
    pub trailing_newline: bool,
}

impl DocumentMeta {
    /// Defaults for a buffer with no file on disk yet (also what tests and
    /// untitled buffers use). `trailing_newline` is false so that saving
    /// writes exactly what the user typed; a future `ensure_final_newline`
    /// config option can flip it for new files without touching loading.
    pub fn new_file() -> Self {
        Self {
            encoding: TextEncoding::Utf8,
            line_ending: LineEnding::Lf,
            trailing_newline: false,
        }
    }
}

impl Default for DocumentMeta {
    fn default() -> Self {
        Self::new_file()
    }
}

/// Types we recognise by magic bytes and can hand to a viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewableKind {
    Image,
    Pdf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Text(TextEncoding),
    Binary,
    Viewable(ViewableKind),
    TooLarge { bytes: u64 },
}

#[derive(Debug)]
pub struct LoadedText {
    pub lines: Vec<String>,
    pub meta: DocumentMeta,
}

#[derive(Debug)]
pub enum LoadOutcome {
    /// Editable text. `read_only` is set when the file lacks write permission.
    Text { loaded: LoadedText, read_only: bool },
    /// Not editable as text; caller decides (choice dialog / viewer).
    NonText(FileKind),
}

#[derive(Debug)]
pub enum LoadError {
    Io(io::Error),
    /// Bytes could not be decoded with the detected encoding.
    Decode(&'static str),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Io(e) => write!(f, "{e}"),
            LoadError::Decode(enc) => write!(f, "could not decode file as {enc}"),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<io::Error> for LoadError {
    fn from(e: io::Error) -> Self {
        LoadError::Io(e)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum EncodeError {
    /// The text contains characters the file's encoding cannot represent.
    /// Saving would silently corrupt data, so it is refused.
    Unmappable(&'static str),
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EncodeError::Unmappable(enc) => {
                write!(f, "text contains characters not representable in {enc}")
            }
        }
    }
}

impl std::error::Error for EncodeError {}

// ---------------------------------------------------------------- classify

/// Classifies a byte sample (first `SNIFF_BYTES` of a file). Pure.
pub fn classify_sample(sample: &[u8]) -> FileKind {
    if let Some(v) = sniff_viewable(sample) {
        return FileKind::Viewable(v);
    }
    if let Some(enc) = detect_bom(sample) {
        return FileKind::Text(enc);
    }
    if sample.contains(&0) {
        return FileKind::Binary;
    }
    if is_utf8_prefix(sample) {
        return FileKind::Text(TextEncoding::Utf8);
    }
    FileKind::Text(TextEncoding::Legacy(guess_legacy(sample)))
}

fn sniff_viewable(s: &[u8]) -> Option<ViewableKind> {
    let is_webp = s.len() >= 12 && &s[0..4] == b"RIFF" && &s[8..12] == b"WEBP";
    if s.starts_with(&[0x89, b'P', b'N', b'G'])
        || s.starts_with(&[0xFF, 0xD8, 0xFF])
        || s.starts_with(b"GIF8")
        || is_webp
    {
        Some(ViewableKind::Image)
    } else if s.starts_with(b"%PDF") {
        Some(ViewableKind::Pdf)
    } else {
        None
    }
}

fn detect_bom(s: &[u8]) -> Option<TextEncoding> {
    if s.starts_with(UTF8_BOM) {
        Some(TextEncoding::Utf8Bom)
    } else if s.starts_with(UTF16LE_BOM) {
        Some(TextEncoding::Utf16Le)
    } else if s.starts_with(UTF16BE_BOM) {
        Some(TextEncoding::Utf16Be)
    } else {
        None
    }
}

/// True if `s` is valid UTF-8, tolerating a multi-byte char cut off at the
/// very end (the sample is a prefix of the file, not the whole file).
fn is_utf8_prefix(s: &[u8]) -> bool {
    match std::str::from_utf8(s) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    }
}

fn guess_legacy(bytes: &[u8]) -> &'static Encoding {
    let mut det = chardetng::EncodingDetector::new(Iso2022JpDetection::Deny);
    det.feed(bytes, true);
    det.guess(None, Utf8Detection::Deny)
}

/// Reads the head of `path` and classifies it, honouring the size limit.
pub fn classify(path: &Path, max_text_bytes: u64) -> io::Result<FileKind> {
    let size = fs::metadata(path)?.len();
    let mut sample = Vec::with_capacity(SNIFF_BYTES);
    File::open(path)?
        .take(SNIFF_BYTES as u64)
        .read_to_end(&mut sample)?;
    let kind = classify_sample(&sample);
    // Only text is limited by size: viewers/hex stream, they don't load all.
    if matches!(kind, FileKind::Text(_)) && size > max_text_bytes {
        return Ok(FileKind::TooLarge { bytes: size });
    }
    Ok(kind)
}

// ------------------------------------------------------------ decode/encode

/// Splits decoded text into lines, remembering dominant line ending and
/// whether the file ended with a newline. Never returns zero lines.
fn split_lines(text: &str) -> (Vec<String>, LineEnding, bool) {
    let eol = match text.find('\n') {
        Some(i) if i > 0 && text.as_bytes()[i - 1] == b'\r' => LineEnding::CrLf,
        _ => LineEnding::Lf,
    };
    let trailing = text.ends_with('\n');
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect();
    if trailing {
        lines.pop();
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    (lines, eol, trailing)
}

/// Decodes `bytes` according to `hint`. A `Utf8` hint that turns out invalid
/// (the sniff only saw a prefix) falls back to legacy detection.
pub fn decode_text(bytes: &[u8], hint: TextEncoding) -> Result<LoadedText, LoadError> {
    let (text, encoding): (String, TextEncoding) = match hint {
        TextEncoding::Utf8 => match String::from_utf8(bytes.to_vec()) {
            Ok(s) => (s, TextEncoding::Utf8),
            Err(_) => decode_legacy(bytes, guess_legacy(bytes))?,
        },
        TextEncoding::Utf8Bom => {
            let body = bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes);
            let s = String::from_utf8(body.to_vec()).map_err(|_| LoadError::Decode("UTF-8"))?;
            (s, TextEncoding::Utf8Bom)
        }
        TextEncoding::Utf16Le => {
            let (s, e) = decode_legacy(bytes.strip_prefix(UTF16LE_BOM).unwrap_or(bytes), UTF_16LE)?;
            let _ = e;
            (s, TextEncoding::Utf16Le)
        }
        TextEncoding::Utf16Be => {
            let (s, e) = decode_legacy(bytes.strip_prefix(UTF16BE_BOM).unwrap_or(bytes), UTF_16BE)?;
            let _ = e;
            (s, TextEncoding::Utf16Be)
        }
        TextEncoding::Legacy(enc) => decode_legacy(bytes, enc)?,
    };
    let (lines, line_ending, trailing_newline) = split_lines(&text);
    Ok(LoadedText {
        lines,
        meta: DocumentMeta {
            encoding,
            line_ending,
            trailing_newline,
        },
    })
}

fn decode_legacy(
    bytes: &[u8],
    enc: &'static Encoding,
) -> Result<(String, TextEncoding), LoadError> {
    enc.decode_without_bom_handling_and_without_replacement(bytes)
        .map(|s| (s.into_owned(), TextEncoding::Legacy(enc)))
        .ok_or(LoadError::Decode(enc.name()))
}

/// Encodes buffer lines back to bytes using the loaded metadata.
pub fn encode_text(lines: &[String], meta: &DocumentMeta) -> Result<Vec<u8>, EncodeError> {
    let eol = meta.line_ending.as_str();
    let mut text = lines.join(eol);
    if meta.trailing_newline {
        text.push_str(eol);
    }
    match meta.encoding {
        TextEncoding::Utf8 => Ok(text.into_bytes()),
        TextEncoding::Utf8Bom => {
            let mut out = UTF8_BOM.to_vec();
            out.extend_from_slice(text.as_bytes());
            Ok(out)
        }
        TextEncoding::Utf16Le => {
            let mut out = UTF16LE_BOM.to_vec();
            out.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
            Ok(out)
        }
        TextEncoding::Utf16Be => {
            let mut out = UTF16BE_BOM.to_vec();
            out.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
            Ok(out)
        }
        TextEncoding::Legacy(enc) => {
            let (bytes, _, had_errors) = enc.encode(&text);
            if had_errors {
                Err(EncodeError::Unmappable(enc.name()))
            } else {
                Ok(bytes.into_owned())
            }
        }
    }
}

// -------------------------------------------------------------------- load

/// Single entry point used by both CLI launch and `open_file`.
/// A nonexistent path yields an empty new-file buffer (create-on-open).
pub fn load(path: &Path, max_text_bytes: u64) -> Result<LoadOutcome, LoadError> {
    if !path.exists() {
        return Ok(LoadOutcome::Text {
            loaded: LoadedText {
                lines: vec![String::new()],
                meta: DocumentMeta::new_file(),
            },
            read_only: false,
        });
    }
    match classify(path, max_text_bytes)? {
        FileKind::Text(hint) => {
            let bytes = fs::read(path)?;
            let loaded = decode_text(&bytes, hint)?;
            let read_only = fs::metadata(path)?.permissions().readonly();
            Ok(LoadOutcome::Text { loaded, read_only })
        }
        other => Ok(LoadOutcome::NonText(other)),
    }
}

// ------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(bytes: &[u8]) -> Vec<u8> {
        let FileKind::Text(hint) = classify_sample(bytes) else {
            panic!("not text")
        };
        let l = decode_text(bytes, hint).unwrap();
        encode_text(&l.lines, &l.meta).unwrap()
    }

    #[test]
    fn crlf_is_preserved() {
        let src = b"a\r\nb\r\n";
        let l = decode_text(src, TextEncoding::Utf8).unwrap();
        assert_eq!(l.lines, vec!["a", "b"]);
        assert_eq!(l.meta.line_ending, LineEnding::CrLf);
        assert_eq!(roundtrip(src), src);
    }

    #[test]
    fn trailing_newline_is_preserved_or_absent() {
        assert_eq!(roundtrip(b"a\nb\n"), b"a\nb\n");
        assert_eq!(roundtrip(b"a\nb"), b"a\nb");
    }

    #[test]
    fn new_buffers_save_exactly_what_was_typed() {
        let lines = vec!["Test content".to_string()];
        let bytes = encode_text(&lines, &DocumentMeta::new_file()).unwrap();
        assert_eq!(bytes, b"Test content");
    }

    #[test]
    fn empty_and_newline_only_files() {
        assert_eq!(
            decode_text(b"", TextEncoding::Utf8).unwrap().lines,
            vec![""]
        );
        assert_eq!(roundtrip(b""), b"");
        assert_eq!(roundtrip(b"\n"), b"\n");
    }

    #[test]
    fn utf16_le_and_be_roundtrip() {
        let mut le = vec![0xFF, 0xFE];
        le.extend("hi\n😎".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(classify_sample(&le), FileKind::Text(TextEncoding::Utf16Le));
        assert_eq!(roundtrip(&le), le);

        let mut be = vec![0xFE, 0xFF];
        be.extend("hi\n".encode_utf16().flat_map(u16::to_be_bytes));
        assert_eq!(roundtrip(&be), be);
    }

    #[test]
    fn utf8_bom_roundtrip() {
        let src = b"\xEF\xBB\xBFhello\n";
        assert_eq!(roundtrip(src), src);
    }

    #[test]
    fn latin1_bytes_roundtrip_unchanged() {
        let src = b"caf\xE9 cr\xE8me\n";
        assert!(matches!(
            classify_sample(src),
            FileKind::Text(TextEncoding::Legacy(_))
        ));
        assert_eq!(roundtrip(src), src);
    }

    #[test]
    fn unmappable_chars_refuse_to_save() {
        let meta = DocumentMeta {
            encoding: TextEncoding::Legacy(encoding_rs::WINDOWS_1252),
            ..DocumentMeta::new_file()
        };
        let err = encode_text(&["😎".to_string()], &meta).unwrap_err();
        assert_eq!(err, EncodeError::Unmappable("windows-1252"));
    }

    #[test]
    fn nul_bytes_are_binary() {
        assert_eq!(classify_sample(b"MZ\x00\x01\x02"), FileKind::Binary);
    }

    #[test]
    fn magic_bytes_detect_viewables() {
        assert_eq!(
            classify_sample(b"\x89PNG\r\n\x1a\n"),
            FileKind::Viewable(ViewableKind::Image)
        );
        assert_eq!(
            classify_sample(b"%PDF-1.7"),
            FileKind::Viewable(ViewableKind::Pdf)
        );
        assert_eq!(
            classify_sample(b"RIFF\x00\x00\x00\x00WEBPVP8 "),
            FileKind::Viewable(ViewableKind::Image)
        );
    }

    #[test]
    fn truncated_multibyte_at_sample_end_is_still_utf8() {
        let mut s = "aé".as_bytes().to_vec();
        s.pop(); // cut the 2-byte char in half
        assert_eq!(classify_sample(&s), FileKind::Text(TextEncoding::Utf8));
    }

    #[test]
    fn nonexistent_path_is_new_empty_file() {
        let out = load(
            Path::new("/definitely/not/here.txt"),
            DEFAULT_MAX_TEXT_BYTES,
        )
        .unwrap();
        match out {
            LoadOutcome::Text { loaded, read_only } => {
                assert_eq!(loaded.lines, vec![""]);
                assert!(!read_only);
            }
            _ => panic!("expected text"),
        }
    }

    #[test]
    fn size_limit_applies_to_text_only() {
        let dir = std::env::temp_dir().join("calliglyph_loader_test");
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("big.txt");
        fs::write(&p, vec![b'a'; 100]).unwrap();
        assert!(matches!(
            classify(&p, 10).unwrap(),
            FileKind::TooLarge { bytes: 100 }
        ));
        assert!(matches!(classify(&p, 1000).unwrap(), FileKind::Text(_)));
    }
}
