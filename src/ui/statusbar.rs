//! Status bar: a plain data model (`StatusModel`) built by the App, and a
//! renderer (`status_line`) that turns it into a styled `Line`.
//!
//! Layout:  [MODE] file.rs [+] ●1 ◆2 ········· 12 sel │ Ln 3, Col 7 │ UTF-8 │ LF │ 42%
//! Right-hand segments are dropped lowest-priority-first when the terminal is
//! too narrow, so the bar never overflows or wraps.
//!
//! The width/priority logic is theme-independent and unit-tested.

use crate::core::cursor::CursorPosition;
use crate::language::lsp::DiagnosticSeverity;
use crate::theme::UiTheme;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusMode {
    Edit,
    /// `flash` is true briefly after the user tried to edit a read-only buffer.
    ReadOnly {
        flash: bool,
    },
    /// A viewer is active; the string is its short label (HEX, PDF, ...).
    Viewer(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollPos {
    Top,
    Bottom,
    All,
    Percent(u8),
}

impl fmt::Display for ScrollPos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScrollPos::Top => write!(f, "Top"),
            ScrollPos::Bottom => write!(f, "Bot"),
            ScrollPos::All => write!(f, "All"),
            ScrollPos::Percent(p) => write!(f, "{p}%"),
        }
    }
}

/// Vim-style position indicator from the cursor line.
pub fn scroll_pos(cursor_y: usize, total_lines: usize) -> ScrollPos {
    if total_lines <= 1 {
        ScrollPos::All
    } else if cursor_y == 0 {
        ScrollPos::Top
    } else if cursor_y >= total_lines - 1 {
        ScrollPos::Bottom
    } else {
        ScrollPos::Percent((cursor_y * 100 / (total_lines - 1)) as u8)
    }
}

/// "12 sel" for a single-line selection, "3 lines sel" for multi-line,
/// `None` for an empty selection.
pub fn selection_label(start: CursorPosition, end: CursorPosition) -> Option<String> {
    if start.y == end.y {
        let n = end.x.abs_diff(start.x);
        (n > 0).then(|| format!("{n} sel"))
    } else {
        Some(format!("{} lines sel", end.y.abs_diff(start.y) + 1))
    }
}

/// Everything the status bar can show. Fields are `Option`/empty when not
/// applicable (e.g. a viewer has no cursor position).
#[derive(Debug, Clone, PartialEq)]
pub struct StatusModel {
    pub mode: StatusMode,
    pub file_name: String,
    pub modified: bool,
    pub errors: usize,
    pub warnings: usize,
    /// 1-based (line, column).
    pub position: Option<(usize, usize)>,
    pub selection: Option<String>,
    pub encoding: Option<String>,
    pub line_ending: Option<&'static str>,
    pub scroll: Option<ScrollPos>,
    /// Viewer hint ("Page 3/12") or debug info.
    pub extra: Option<String>,
}

const SEP: &str = " │ ";

fn text_width(s: &str) -> usize {
    Span::raw(s.to_string()).width()
}

/// Keeps as many right-hand segments as fit next to `left_width` columns
/// within `total_width`, dropping from the END (lowest priority) first.
pub fn fit_segments(left_width: usize, mut segs: Vec<String>, total_width: usize) -> Vec<String> {
    let joined_width = |s: &[String]| -> usize {
        if s.is_empty() {
            0
        } else {
            s.iter().map(|x| text_width(x)).sum::<usize>() + text_width(SEP) * (s.len() - 1) + 1
        }
    };
    while !segs.is_empty() && left_width + 1 + joined_width(&segs) > total_width {
        segs.pop();
    }
    segs
}

/// Renders the model into a single styled line exactly `width` columns wide
/// (padded with spaces; the caller applies the bar's background style).
pub fn status_line(m: &StatusModel, theme: &UiTheme, width: u16) -> Line<'static> {
    let (pill_text, pill_bg) = match &m.mode {
        StatusMode::Edit => (" EDIT ".to_string(), theme.accent_blue()),
        StatusMode::ReadOnly { flash } => (
            " READ-ONLY ".to_string(),
            theme.severity_color(if *flash {
                DiagnosticSeverity::Error
            } else {
                DiagnosticSeverity::Warning
            }),
        ),
        StatusMode::Viewer(label) => (
            format!(" {} ", label.to_uppercase()),
            theme.accent_magenta(),
        ),
    };
    let pill = Span::styled(
        pill_text,
        Style::default()
            .bg(pill_bg)
            .fg(theme.background())
            .add_modifier(Modifier::BOLD),
    );

    let mut left: Vec<Span<'static>> = vec![
        pill,
        Span::raw(" "),
        Span::styled(
            m.file_name.clone(),
            Style::default()
                .fg(theme.accent_cyan())
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if m.modified {
        left.push(Span::styled(
            " [+]",
            Style::default().fg(theme.severity_color(DiagnosticSeverity::Warning)),
        ));
    }
    if m.errors > 0 {
        left.push(Span::styled(
            format!(" ●{}", m.errors),
            Style::default().fg(theme.severity_color(DiagnosticSeverity::Error)),
        ));
    }
    if m.warnings > 0 {
        left.push(Span::styled(
            format!(" ◆{}", m.warnings),
            Style::default().fg(theme.severity_color(DiagnosticSeverity::Warning)),
        ));
    }

    // Right segments in priority order (first = most important).
    let mut segs: Vec<String> = Vec::new();
    segs.extend(m.selection.clone());
    if let Some((l, c)) = m.position {
        segs.push(format!("Ln {l}, Col {c}"));
    }
    segs.extend(m.extra.clone());
    segs.extend(m.encoding.clone());
    segs.extend(m.line_ending.map(String::from));
    segs.extend(m.scroll.map(|s| s.to_string()));

    let left_width: usize = left.iter().map(|s| s.width()).sum();
    let segs = fit_segments(left_width, segs, width as usize);

    let mut spans = left;
    if !segs.is_empty() {
        let right = format!("{} ", segs.join(SEP));
        let pad = (width as usize).saturating_sub(left_width + text_width(&right));
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled(right, Style::default().fg(theme.hint_text())));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: usize, y: usize) -> CursorPosition {
        CursorPosition { x, y }
    }

    #[test]
    fn scroll_pos_cases() {
        assert_eq!(scroll_pos(0, 1), ScrollPos::All);
        assert_eq!(scroll_pos(0, 10), ScrollPos::Top);
        assert_eq!(scroll_pos(9, 10), ScrollPos::Bottom);
        assert_eq!(scroll_pos(4, 9), ScrollPos::Percent(50));
        assert_eq!(ScrollPos::Percent(50).to_string(), "50%");
    }

    #[test]
    fn selection_labels() {
        assert_eq!(selection_label(p(2, 0), p(2, 0)), None);
        assert_eq!(selection_label(p(2, 0), p(7, 0)).as_deref(), Some("5 sel"));
        assert_eq!(
            selection_label(p(2, 1), p(1, 3)).as_deref(),
            Some("3 lines sel")
        );
    }

    #[test]
    fn segments_drop_from_the_end_when_narrow() {
        let segs = vec![
            "Ln 1, Col 1".to_string(),
            "UTF-8".to_string(),
            "LF".to_string(),
        ];
        // plenty of room: all kept
        assert_eq!(fit_segments(10, segs.clone(), 80).len(), 3);
        // tight: lowest priority (LF) goes first, position survives longest
        let tight = fit_segments(10, segs.clone(), 10 + 1 + 11 + 3 + 5 + 1);
        assert_eq!(tight, vec!["Ln 1, Col 1".to_string(), "UTF-8".to_string()]);
        let tighter = fit_segments(10, segs.clone(), 10 + 1 + 11 + 1);
        assert_eq!(tighter, vec!["Ln 1, Col 1".to_string()]);
        // no room at all: nothing shown, no panic
        assert!(fit_segments(50, segs, 40).is_empty());
    }
}
