use crate::core::app::App;
use crate::input::actions::InputAction;
use ratatui::layout::Rect;
use ratatui::Frame;
use std::fmt::{Debug, Formatter};

pub trait Popup {
    /// Renders the popup.
    fn render(&mut self, frame: &mut Frame, area: Rect, app: &App);
    fn get_popup_type(&self) -> PopupType;
    ///function to handle input action on popup,
    /// responsible for dispatching action to correct internal method.
    fn handle_input_action(&mut self, action: InputAction) -> PopupResult;

    /// Override to control popup size. Returns (width%, height%).
    /// Defaults to 50%x50%
    fn size(&self) -> (u16, u16) {
        (50, 50)
    }
}

impl Debug for dyn Popup {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "Popup trait")
    }
}

#[derive(Debug, PartialEq, Clone)]
pub enum PopupResult {
    None,
    Bool(bool),
    String(String),
    Affirmed,
    Index(usize),
}

pub enum PopupType {
    None,
    Confirmation,
    Choice,
    Warning,
    Error,
    Info,
}
