use super::actions::*;
use crate::core::app::ActiveArea;
use crate::core::app::App;
use crate::input::actions::EditorAction;
use crate::ui::modal::{ModalInputMode, ModalResponse};
use color_eyre::eyre::Result;
use crossterm::event;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};

/// Reads the crossterm events and updates the state of [`App`].
pub(crate) fn handle_input(app: &mut App) -> Result<()> {
    match event::read()? {
        // it's important to check KeyEventKind::Press to avoid handling key release events
        Event::Key(key) if key.kind == KeyEventKind::Press => {
            // Check Modal stack for active modal that wants to consume input
            if !app.modal_stack.is_empty() {
                if let Some(mode) = app.modal_stack.last().map(|m| m.input_mode()) {
                    let action = match mode {
                        ModalInputMode::Normal => map_modal_key(key),
                        ModalInputMode::Text => map_text_key(key),
                        ModalInputMode::CaptureKey => map_capture_key(key),
                    };
                    if let Some(mut modal) = app.modal_stack.pop() {
                        match modal.handle_input(action, app) {
                            ModalResponse::Consumed => app.modal_stack.push(modal),
                            ModalResponse::Close => {} // since already popped, close does nothing
                        }
                    }
                    return Ok(());
                }

                return Ok(());
            }

            // Check if active plugin wants to handle this
            if let Some(plugin_name) = app.plugins.active_plugin_name() {
                // To handle borrow for now i remove and add back plugin from list
                // TODO find better solution if possible
                if let Some(mut plugin) = app.plugins.plugins.remove(&plugin_name) {
                    let consumed = plugin.handle_key_event(app, key);

                    if consumed {
                        // Plugin consumed input
                        if key.code == KeyCode::Esc {
                            app.plugins.deactivate_plugin();
                        }
                    }

                    // Put back plugin
                    app.plugins.plugins.insert(plugin_name, plugin);
                    return Ok(());
                }
            }

            // Try and see if keybind match plugin keybind
            if try_activate_plugin_with_key(app, key) {
                return Ok(());
            }

            // Otherwise, normal app input handling
            on_key_event(app, key)
        }
        Event::Resize(_, _) => {}
        Event::Mouse(mouse_event) => on_scroll_events(app, mouse_event),
        _ => {}
    }
    Ok(())
}

/// Check if any plugin keybinding matches this key
fn try_activate_plugin_with_key(app: &mut App, key: KeyEvent) -> bool {
    // Convert raw KeyEvent to keybinding string (e.g., "Ctrl+t")
    let key_str = key_event_to_keybinding_string(key);
    // Check each plugin's keybindings
    let Some(plugin_name) = app.plugins.find_plugin_by_keybinding(&key_str) else {
        return false;
    };

    log_info!(
        "Activating plugin '{}' with keybinding '{}'",
        plugin_name,
        key_str
    );

    // Check if plugin to active should take focus (i.e. consumes input)
    let takes_focus = app
        .plugins
        .plugins
        .get(&plugin_name)
        .map(|p| p.takes_focus())
        .unwrap_or(true);

    if takes_focus {
        app.plugins.activate_plugin(&plugin_name);

        // Execute the plugin's command
        if let Some(command_name) = app.plugins.get_keybinding_command(&plugin_name, &key_str) {
            let _ = app.execute_plugin_command(&command_name, vec![]);
        }
    } else if let Some(command) = app.plugins.command_for_keybinding(&plugin_name, &key_str) {
        // command-only plugin: just run the command, never activate
        if let Err(e) = app.execute_plugin_command(&command, vec![]) {
            log_warn!("Keybinding command '{}' failed: {}", command, e);
        }
    }

    true
}

/// Convert KeyEvent to keybinding string format
pub(crate) fn key_event_to_keybinding_string(key: KeyEvent) -> String {
    let mut result = String::new();

    if key.modifiers.contains(KeyModifiers::CONTROL) {
        result.push_str("Ctrl+");
    }
    if key.modifiers.contains(KeyModifiers::ALT) {
        result.push_str("Alt+");
    }
    if key.modifiers.contains(KeyModifiers::SHIFT) {
        result.push_str("Shift+");
    }

    let key_str = match key.code {
        KeyCode::Char(c) => c.to_uppercase().to_string(),
        KeyCode::F(n) => format!("F{}", n),
        KeyCode::Up => "Up".to_string(),
        KeyCode::Down => "Down".to_string(),
        KeyCode::Left => "Left".to_string(),
        KeyCode::Right => "Right".to_string(),
        KeyCode::Enter => "Enter".to_string(),
        KeyCode::Esc => "Esc".to_string(),
        KeyCode::Backspace => "Backspace".to_string(),
        KeyCode::Delete => "Delete".to_string(),
        KeyCode::Tab => "Tab".to_string(),
        _ => return result,
    };

    result.push_str(&key_str);
    result
}
/// Handles the key events
fn on_key_event(app: &mut App, key: KeyEvent) {
    let config = &app.config;
    let keymaps = config.runtime_keymaps();

    // Parse input to action based on active area
    let action = match app.active_area {
        ActiveArea::Editor => {
            match key.code {
                // If it's a character, check whether to write it
                KeyCode::Char(c) => {
                    // Ignore if only CONTROL is pressed (e.g., Ctrl+S),
                    // but ALLOW if AltGr (Ctrl+Alt) is pressed.
                    if key.modifiers.intersects(KeyModifiers::CONTROL)
                        && !key.modifiers.intersects(KeyModifiers::ALT)
                    {
                        keymaps.get_editor_action(key.modifiers, key.code).cloned()
                    } else {
                        // write char
                        Some(InputAction::Editor(EditorAction::WriteChar(c)))
                    }
                }
                // is not a character (like Enter, Backspace, Esc)
                _ => keymaps.get_editor_action(key.modifiers, key.code).cloned(),
            }
        }
        ActiveArea::CommandLine => {
            if key.modifiers == KeyModifiers::NONE || key.modifiers == KeyModifiers::SHIFT {
                if let KeyCode::Char(c) = key.code {
                    Some(InputAction::CommandLine(CommandLineAction::WriteChar(c)))
                } else {
                    keymaps
                        .get_command_line_action(key.modifiers, key.code)
                        .cloned()
                }
            } else {
                keymaps
                    .get_command_line_action(key.modifiers, key.code)
                    .cloned()
            }
        }
        ActiveArea::DebugConsole => keymaps.get_debug_action(key.modifiers, key.code).cloned(),
        ActiveArea::Popup => match (key.modifiers, key.code) {
            (KeyModifiers::NONE, KeyCode::Up) => {
                Some(InputAction::Popup(PopupAction::MoveCursor(Direction::Up)))
            }
            (KeyModifiers::NONE, KeyCode::Down) => {
                Some(InputAction::Popup(PopupAction::MoveCursor(Direction::Down)))
            }
            (KeyModifiers::NONE, KeyCode::Left) => {
                Some(InputAction::Popup(PopupAction::MoveCursor(Direction::Left)))
            }
            (KeyModifiers::NONE, KeyCode::Right) => Some(InputAction::Popup(
                PopupAction::MoveCursor(Direction::Right),
            )),
            (KeyModifiers::NONE, KeyCode::Enter) => Some(InputAction::ENTER),
            (KeyModifiers::SHIFT, KeyCode::Char('/')) => {
                Some(InputAction::Popup(PopupAction::ToggleSearch))
            }
            (KeyModifiers::NONE, KeyCode::Char(c)) => {
                Some(InputAction::Popup(PopupAction::WriteChar(c)))
            }
            (KeyModifiers::NONE, KeyCode::Backspace) => {
                Some(InputAction::Popup(PopupAction::Backspace))
            }
            (KeyModifiers::NONE, KeyCode::Esc) => Some(InputAction::Popup(PopupAction::Close)),
            (KeyModifiers::NONE, KeyCode::Tab) => {
                Some(InputAction::Popup(PopupAction::ToggleFocus))
            }
            _ => Some(InputAction::NoOp),
        },
        ActiveArea::Welcome => {
            // Let the globally-bound toggle/quit keys through first (keymap lookup),
            // otherwise treat keys like a modal.
            keymaps
                .get_editor_action(key.modifiers, key.code)
                .cloned()
                .filter(|a| matches!(a, InputAction::ToggleActiveArea | InputAction::QUIT))
                .or_else(|| Some(map_modal_key(key)))
        }
        ActiveArea::Viewer => keymaps
            .get_editor_action(key.modifiers, key.code)
            .cloned()
            .filter(|a| matches!(a, InputAction::ToggleActiveArea | InputAction::QUIT))
            .or_else(|| Some(map_viewer_key(key))),
    };
    /* app.debug_state
    .log(LogLevel::Trace, format!("Action: {:?}", action));*/
    if let Some(action) = action {
        app.process_input_action(action);
    }
}

/// Handles the scroll events
fn on_scroll_events(app: &mut App, mouse_event: MouseEvent) {
    if app.active_area == ActiveArea::Viewer {
        let dir = match mouse_event.kind {
            MouseEventKind::ScrollUp => Direction::Up,
            MouseEventKind::ScrollDown => Direction::Down,
            _ => return,
        };
        app.process_input_action(InputAction::Viewer(ViewerAction::Scroll(dir)));
        return;
    }
    // For now if not editor don't scroll
    if app.active_area != ActiveArea::Editor {
        return;
    }

    match mouse_event.kind {
        MouseEventKind::ScrollUp => app.editor.move_scroll_offset(-1),
        MouseEventKind::ScrollDown => app.editor.move_scroll_offset(1),
        _ => {}
    }
}

/// Maps a KeyEvent to a modal action, specifically for modals with ModalInputMode::Normal
///done centralized instead of in each modal,
/// to ensure similar base behavior across the app
fn map_modal_key(key: KeyEvent) -> InputAction {
    InputAction::Modal(match (key.modifiers, key.code) {
        (KeyModifiers::NONE, KeyCode::Char('j')) | (KeyModifiers::NONE, KeyCode::Down) => {
            ModalAction::ScrollDown
        }
        (KeyModifiers::NONE, KeyCode::Char('k')) | (KeyModifiers::NONE, KeyCode::Up) => {
            ModalAction::ScrollUp
        }
        (KeyModifiers::NONE, KeyCode::Tab) => ModalAction::NextTab,
        (KeyModifiers::SHIFT, KeyCode::BackTab) => ModalAction::PrevTab,
        (KeyModifiers::NONE, KeyCode::Enter) => ModalAction::Confirm,
        (KeyModifiers::NONE, KeyCode::Esc) => ModalAction::Close,
        (KeyModifiers::SHIFT, KeyCode::Char(c)) => ModalAction::Action(c),
        (KeyModifiers::NONE, KeyCode::Char(c)) => ModalAction::Action(c),
        (KeyModifiers::NONE, KeyCode::Left) => ModalAction::Action('h'),
        (KeyModifiers::NONE, KeyCode::Right) => ModalAction::Action('l'),
        _ => ModalAction::Action('\0'),
    })
}

/// Maps a KeyEvent to a viewer action (arrows/vim keys scroll, Esc/q close).
pub(crate) fn map_viewer_key(key: KeyEvent) -> InputAction {
    use ViewerAction::*;
    let action = match (key.modifiers, key.code) {
        (KeyModifiers::NONE, KeyCode::Esc | KeyCode::Char('q')) => Close,
        (KeyModifiers::NONE, KeyCode::Up | KeyCode::Char('k')) => Scroll(Direction::Up),
        (KeyModifiers::NONE, KeyCode::Down | KeyCode::Char('j')) => Scroll(Direction::Down),
        (KeyModifiers::NONE, KeyCode::Left | KeyCode::Char('h')) => Scroll(Direction::Left),
        (KeyModifiers::NONE, KeyCode::Right | KeyCode::Char('l')) => Scroll(Direction::Right),
        (KeyModifiers::NONE, KeyCode::PageUp) => PageUp,
        (KeyModifiers::NONE, KeyCode::PageDown) => PageDown,
        (KeyModifiers::NONE, KeyCode::Home | KeyCode::Char('g')) => Home,
        (KeyModifiers::NONE, KeyCode::End) | (KeyModifiers::SHIFT, KeyCode::Char('G')) => End,
        _ => return InputAction::NoOp,
    };
    InputAction::Viewer(action)
}

/// Maps a KeyEvent to a modal action, specifically for modals with ModalInputMode::Text
fn map_text_key(key: KeyEvent) -> InputAction {
    InputAction::Modal(match (key.modifiers, key.code) {
        (_, KeyCode::Enter) => ModalAction::Confirm,
        (_, KeyCode::Esc) => ModalAction::Close,
        (_, KeyCode::Backspace) => ModalAction::Backspace,
        (KeyModifiers::NONE, KeyCode::Tab) => ModalAction::NextTab,
        // SHIFT allowed: uppercase letters and symbols
        (m, KeyCode::Char(c)) if m == KeyModifiers::NONE || m == KeyModifiers::SHIFT => {
            ModalAction::Text(c)
        }
        _ => ModalAction::Action('\0'),
    })
}

/// Maps a KeyEvent to a modal action, specifically for modals with ModalInputMode::CaptureKey
fn map_capture_key(key: KeyEvent) -> InputAction {
    InputAction::Modal(match (key.modifiers, key.code) {
        (KeyModifiers::NONE, KeyCode::Esc) => ModalAction::Close, // Esc cancels
        (m, code) => ModalAction::Key(code, m),
    })
}

#[cfg(test)]
mod viewer_key_tests {
    use super::*;

    fn key(code: KeyCode, m: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, m)
    }

    #[test]
    fn esc_and_q_close() {
        for k in [KeyCode::Esc, KeyCode::Char('q')] {
            assert_eq!(
                map_viewer_key(key(k, KeyModifiers::NONE)),
                InputAction::Viewer(ViewerAction::Close)
            );
        }
    }

    #[test]
    fn arrows_and_vim_keys_scroll() {
        assert_eq!(
            map_viewer_key(key(KeyCode::Char('j'), KeyModifiers::NONE)),
            InputAction::Viewer(ViewerAction::Scroll(Direction::Down))
        );
        assert_eq!(
            map_viewer_key(key(KeyCode::Up, KeyModifiers::NONE)),
            InputAction::Viewer(ViewerAction::Scroll(Direction::Up))
        );
    }

    #[test]
    fn paging_and_jumps() {
        assert_eq!(
            map_viewer_key(key(KeyCode::PageDown, KeyModifiers::NONE)),
            InputAction::Viewer(ViewerAction::PageDown)
        );
        assert_eq!(
            map_viewer_key(key(KeyCode::Char('G'), KeyModifiers::SHIFT)),
            InputAction::Viewer(ViewerAction::End)
        );
    }

    #[test]
    fn unmapped_keys_are_noop_not_text_input() {
        assert_eq!(
            map_viewer_key(key(KeyCode::Char('x'), KeyModifiers::NONE)),
            InputAction::NoOp
        );
    }
}
