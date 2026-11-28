//! Viewers: read-only, non-editor representations of a file.
//!
//! A viewer sits beside the text editor in the future buffer model:
//! `enum Buffer { Text(Editor), Viewer(Box<dyn Viewer>) }`.
//! Viewers own their data access (HexViewer streams from disk), so opening a
//! huge binary never loads it into memory.

use crate::input::actions::{InputAction, ViewerAction};
use crate::theme::UiTheme;
use ratatui::layout::Rect;
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Command;

pub mod paged;

/// What a viewer asks the app to do after handling input.
#[derive(Debug, PartialEq, Eq)]
pub enum ViewerEvent {
    None,
    Close,
}

/// A read-only view of some file content.
pub trait Viewer {
    /// Short title (usually the file name) for the status bar.
    fn title(&self) -> String;
    /// Short mode label shown in the status bar pill ("HEX", "PDF").
    fn kind_label(&self) -> &'static str {
        "VIEW"
    }
    /// Optional extra status info, e.g. "Page 3/12" or an offset.
    fn status_hint(&self) -> Option<String> {
        None
    }
    /// Draw into `area`. `&mut self` so viewers can cache layout / page data.
    fn render(&mut self, frame: &mut Frame, area: Rect, theme: &UiTheme);
    /// Handle one input action.
    fn handle_input(&mut self, action: &InputAction) -> ViewerEvent;
}

//  hex viewer

pub const HEX_BYTES_PER_ROW: usize = 16;

/// Formats one hexdump row: `00000010  48 65 ... |Hello...|`.
/// Short (final) rows are padded so the ASCII column stays aligned.
pub fn format_hex_row(offset: u64, bytes: &[u8]) -> String {
    let mut s = format!("{offset:08x}  ");
    for i in 0..HEX_BYTES_PER_ROW {
        match bytes.get(i) {
            Some(b) => s.push_str(&format!("{b:02x} ")),
            None => s.push_str("   "),
        }
        if i == 7 {
            s.push(' ');
        }
    }
    s.push('|');
    s.extend(bytes.iter().map(|&b| {
        if (0x20..0x7f).contains(&b) {
            b as char
        } else {
            '.'
        }
    }));
    s.push('|');
    s
}

/// Streaming, read-only hex viewer.
pub struct HexViewer {
    file: File,
    name: String,
    len: u64,
    top_row: u64,
    visible_rows: u16,
}

impl HexViewer {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Self {
            file,
            name,
            len,
            top_row: 0,
            visible_rows: 20,
        })
    }

    fn total_rows(&self) -> u64 {
        self.len.div_ceil(HEX_BYTES_PER_ROW as u64)
    }

    /// Scrolls by `delta` rows, clamped to the file.
    pub fn scroll(&mut self, delta: i64) {
        let max = self.total_rows().saturating_sub(1) as i64;
        self.top_row = (self.top_row as i64 + delta).clamp(0, max) as u64;
    }

    pub fn top_row(&self) -> u64 {
        self.top_row
    }

    /// Reads just the visible window from disk.
    fn read_window(&mut self) -> io::Result<Vec<u8>> {
        let start = self.top_row * HEX_BYTES_PER_ROW as u64;
        let want = self.visible_rows as usize * HEX_BYTES_PER_ROW;
        let mut buf = vec![0u8; want];
        self.file.seek(SeekFrom::Start(start))?;
        let mut filled = 0;
        while filled < want {
            let n = self.file.read(&mut buf[filled..])?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        buf.truncate(filled);
        Ok(buf)
    }
}

impl Viewer for HexViewer {
    fn title(&self) -> String {
        self.name.clone()
    }

    fn kind_label(&self) -> &'static str {
        "HEX"
    }

    fn status_hint(&self) -> Option<String> {
        Some(format!(
            "0x{:x} / 0x{:x}",
            self.top_row * HEX_BYTES_PER_ROW as u64,
            self.len
        ))
    }

    fn render(&mut self, frame: &mut Frame, area: Rect, _theme: &UiTheme) {
        self.visible_rows = area.height.saturating_sub(2).max(1);
        let text = match self.read_window() {
            Ok(buf) => buf
                .chunks(HEX_BYTES_PER_ROW)
                .enumerate()
                .map(|(i, c)| {
                    format_hex_row((self.top_row + i as u64) * HEX_BYTES_PER_ROW as u64, c)
                })
                .collect::<Vec<_>>()
                .join("\n"),
            Err(e) => format!("read error: {e}"),
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .title(format!("{} (hex, read-only)", self.name));
        frame.render_widget(Paragraph::new(text).block(block), area);
    }

    fn handle_input(&mut self, action: &InputAction) -> ViewerEvent {
        let InputAction::Viewer(a) = action else {
            return ViewerEvent::None;
        };
        let page = self.visible_rows as i64;
        match a {
            ViewerAction::Close => return ViewerEvent::Close,
            ViewerAction::Scroll(dir) => {
                let (_, y) = dir.clone().to_vector();
                self.scroll(y as i64);
            }
            ViewerAction::PageUp => self.scroll(-page),
            ViewerAction::PageDown => self.scroll(page),
            ViewerAction::Home => self.top_row = 0,
            ViewerAction::End => self.top_row = self.total_rows().saturating_sub(1),
        }
        ViewerEvent::None
    }
}

//  delegation

/// Expands a `[viewers]` command template such as `pdftotext -layout {file} -`
/// into argv. No shell is involved: the path is substituted *inside* a single
/// argument, so spaces or metacharacters in filenames cannot inject commands.
pub fn expand_command(template: &str, file: &Path) -> Option<Vec<String>> {
    let path = file.to_string_lossy();
    let argv: Vec<String> = template
        .split_whitespace()
        .map(|t| t.replace("{file}", &path))
        .collect();
    if argv.is_empty() {
        None
    } else {
        Some(argv)
    }
}

/// Runs a delegate command and returns its stdout as lines for a read-only
/// text view. Callers should treat `Err` (tool missing) as "fall back to
/// opener::open / hex".
pub fn run_delegate(template: &str, file: &Path) -> io::Result<Vec<String>> {
    let argv = expand_command(template, file)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty viewer command"))?;
    let out = Command::new(&argv[0]).args(&argv[1..]).output()?;
    if !out.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("{} exited with {}", argv[0], out.status),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(String::from)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn hex_row_full() {
        let row = format_hex_row(0x10, b"Hello, World!\x00\x01\x7f");
        assert!(row.starts_with("00000010  48 65 6c 6c 6f 2c 20 57  6f 72 6c 64 21 00 01 7f "));
        assert!(row.ends_with("|Hello, World!...|"));
    }

    #[test]
    fn hex_row_short_is_padded_to_same_width() {
        let full = format_hex_row(0, &[0u8; 16]);
        let short = format_hex_row(0, b"ab");
        let ascii_col = |s: &str| s.find('|').unwrap();
        assert_eq!(ascii_col(&full), ascii_col(&short));
        assert!(short.ends_with("|ab|"));
    }

    #[test]
    fn scroll_is_clamped() {
        let p = std::env::temp_dir().join("calliglyph_hex_test.bin");
        File::create(&p).unwrap().write_all(&[1u8; 100]).unwrap(); // 7 rows
        let mut v = HexViewer::open(&p).unwrap();
        v.scroll(-5);
        assert_eq!(v.top_row(), 0);
        v.scroll(1000);
        assert_eq!(v.top_row(), 6);
        assert_eq!(v.read_window().unwrap().len(), 4); // last partial row
    }

    #[test]
    fn expand_keeps_path_with_spaces_as_one_arg() {
        let argv = expand_command("pdftotext -layout {file} -", Path::new("/a b/c.pdf")).unwrap();
        assert_eq!(argv, vec!["pdftotext", "-layout", "/a b/c.pdf", "-"]);
        assert!(expand_command("   ", Path::new("x")).is_none());
    }

    #[test]
    fn missing_tool_is_an_error_not_a_panic() {
        assert!(run_delegate("definitely-not-a-tool-xyz {file}", Path::new("x")).is_err());
    }
}
