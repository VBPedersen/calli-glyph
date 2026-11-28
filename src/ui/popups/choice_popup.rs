//! A popup presenting N labelled options (vertical list), returning the
//! chosen index as `PopupResult::Index(i)`.
//!
//! Deliberately knows nothing about *what* the options mean: the caller keeps
//! a parallel `Vec<T>` (e.g. `Vec<NonTextChoice>`) and maps the index back.
//! That keeps the popup reusable for any "pick one of these" prompt.

use super::popup::{Popup, PopupResult, PopupType};
use crate::core::app::App;
use crate::input::actions::{Direction, InputAction, PopupAction};
use ratatui::layout::{Alignment, Rect};
use ratatui::prelude::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

#[derive(Debug)]
pub struct ChoicePopup {
    title: String,
    message: String,
    options: Vec<String>,
    selected: usize,
    /// Index returned when the user presses Esc (usually the Cancel option).
    cancel_index: Option<usize>,
}

impl ChoicePopup {
    /// `options` must not be empty (an empty list could never be answered).
    pub fn new(title: &str, message: &str, options: Vec<String>) -> Self {
        assert!(!options.is_empty(), "ChoicePopup needs at least one option");
        Self {
            title: title.into(),
            message: message.into(),
            options,
            selected: 0,
            cancel_index: None,
        }
    }

    /// Makes Esc resolve the popup with `index` (must be a valid option).
    pub fn with_cancel_index(mut self, index: usize) -> Self {
        assert!(index < self.options.len());
        self.cancel_index = Some(index);
        self
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Moves the highlight by `delta`, wrapping at both ends.
    fn move_selection(&mut self, delta: isize) {
        let n = self.options.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(n) as usize;
    }
}

impl Popup for ChoicePopup {
    fn render(&mut self, frame: &mut Frame, area: Rect, app: &App) {
        let ui = &app.theme_manager.active().ui;
        let base = Style::default().fg(ui.popup_fg()).bg(ui.popup_bg());
        let selected_style = Style::default().bg(ui.foreground()).fg(ui.background());

        let mut lines = vec![Line::from(Span::raw(self.message.clone())), Line::raw("")];
        for (i, label) in self.options.iter().enumerate() {
            let (marker, style) = if i == self.selected {
                ("▸ ", selected_style)
            } else {
                ("  ", base)
            };
            lines.push(Line::from(Span::styled(
                format!(" {marker}{label} "),
                style,
            )));
        }

        let block = Block::default()
            .title(self.title.clone())
            .borders(Borders::ALL)
            .border_style(Style::default().fg(ui.popup_border()))
            .style(base);

        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(Text::from(lines))
                .block(block)
                .style(base)
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: false }),
            area,
        );
    }

    fn handle_input_action(&mut self, action: InputAction) -> PopupResult {
        match action {
            InputAction::Popup(PopupAction::MoveCursor(dir)) => {
                match dir {
                    Direction::Up | Direction::Left => self.move_selection(-1),
                    Direction::Down | Direction::Right => self.move_selection(1),
                }
                PopupResult::None
            }
            InputAction::ENTER => PopupResult::Index(self.selected),
            InputAction::Popup(PopupAction::Close) => self
                .cancel_index
                .map(PopupResult::Index)
                .unwrap_or(PopupResult::None),
            _ => PopupResult::None,
        }
    }

    fn get_popup_type(&self) -> PopupType {
        PopupType::Choice
    }

    fn size(&self) -> (u16, u16) {
        (50, 45)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn popup() -> ChoicePopup {
        ChoicePopup::new("t", "m", vec!["a".into(), "b".into(), "c".into()])
    }

    #[test]
    fn selection_wraps_both_directions() {
        let mut p = popup();
        p.move_selection(-1);
        assert_eq!(p.selected(), 2);
        p.move_selection(1);
        assert_eq!(p.selected(), 0);
    }

    #[test]
    fn enter_returns_selected_index() {
        let mut p = popup();
        p.move_selection(1);
        assert_eq!(
            p.handle_input_action(InputAction::ENTER),
            PopupResult::Index(1)
        );
    }

    #[test]
    fn arrows_move_without_resolving() {
        let mut p = popup();
        let r = p.handle_input_action(InputAction::Popup(PopupAction::MoveCursor(Direction::Down)));
        assert_eq!(r, PopupResult::None);
        assert_eq!(p.selected(), 1);
    }

    #[test]
    fn esc_resolves_to_cancel_index_only_when_set() {
        let close = || InputAction::Popup(PopupAction::Close);
        assert_eq!(popup().handle_input_action(close()), PopupResult::None);
        let mut p = popup().with_cancel_index(2);
        assert_eq!(p.handle_input_action(close()), PopupResult::Index(2));
    }

    #[test]
    #[should_panic]
    fn empty_options_are_rejected() {
        ChoicePopup::new("t", "m", vec![]);
    }
}
