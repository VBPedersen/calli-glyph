#[cfg(test)]
mod integration_app_tests {
    use calliglyph::app_config::AppLaunchConfig;
    use calliglyph::config::Config;
    use calliglyph::core::app::*;
    use calliglyph::core::command_line::command_binds::command_binds::*;
    use calliglyph::input::actions::InputAction;
    use calliglyph::ui::popups::popup::PopupResult;
    use std::fs;
    use std::path::{Path, PathBuf};
    use tempfile::NamedTempFile;

    //init functions
    fn create_app() -> App {
        let app = App::new(Config::default(), AppLaunchConfig::default());
        app
    }

    fn test_save_path(filename: &str) -> PathBuf {
        PathBuf::from(format!("test_saves/{}", filename))
    }

    #[test]
    fn test_no_pending_states_does_nothing() {
        let mut app = create_app();
        app.handle_confirmation_popup_response();
        assert!(app.pending_states.is_empty());
    }

    #[test]
    fn test_save_confirmation_saves_file_and_removes_state() {
        let mut app = create_app();
        let save_path = test_save_path("file1.txt");
        app.editor.editor_content = vec![String::from("test")];

        app.pending_states
            .push_back(PendingState::Saving(save_path.clone()));
        app.popup_result = PopupResult::Bool(true);

        app.handle_confirmation_popup_response();

        assert!(Path::new(&save_path).exists());
        assert!(app.pending_states.is_empty());
        assert_eq!(app.popup_result, PopupResult::None);
        assert!(app.popup.is_none());

        // Cleanup test file
        fs::remove_file(&save_path).ok();
    }

    #[test]
    fn test_save_rejection_closes_popup_but_does_not_save() {
        let mut app = create_app();
        let save_path = test_save_path("file2.txt");
        app.editor.editor_content = vec![String::from("test")];

        app.pending_states
            .push_back(PendingState::Saving(save_path.clone()));
        app.popup_result = PopupResult::Bool(false);

        app.handle_confirmation_popup_response();

        assert!(!Path::new(&save_path).exists());
        assert_eq!(app.popup_result, PopupResult::None);
        assert!(app.popup.is_none());
    }

    #[test]
    fn test_quit_state_calls_quit() {
        let mut app = create_app();
        app.pending_states.push_back(PendingState::QuittingAbsolute);

        app.handle_confirmation_popup_response();
        assert!(app.pending_states.is_empty()); // Ensuring quit state was processed
    }

    #[test]
    fn test_save_then_quit_calls_save_then_quit() {
        let mut app = create_app();
        let save_path = test_save_path("file3.txt");
        app.editor.editor_content = vec![String::from("test")];
        app.pending_states
            .push_back(PendingState::Saving(save_path.clone()));
        app.pending_states.push_back(PendingState::QuittingAbsolute);
        app.popup_result = PopupResult::Bool(true);

        app.handle_confirmation_popup_response();
        app.handle_confirmation_popup_response();

        assert!(app.pending_states.is_empty());
        assert!(Path::new(&save_path).exists());

        // Cleanup test file
        fs::remove_file(&save_path).ok();
    }

    fn create_app_with_editor_content(vec: Vec<String>) -> App {
        let mut app = App::new(Config::default(), AppLaunchConfig::default());
        app.editor.editor_content = vec;
        app
    }
    #[test]
    fn test_save_with_specified_file() {
        let temp_file = NamedTempFile::new().unwrap();
        let file_path = temp_file.path().to_str().unwrap().to_string();

        let mut app = create_app_with_editor_content(vec!["Test content".to_string()]);
        app.file_path = None;
        app.active_area = ActiveArea::CommandLine;
        app.command_line.input = ":".to_owned()
            + COMMAND_SAVE_DONT_EXIT.first().unwrap()
            + " "
            + temp_file.path().to_str().unwrap()
            + " --force";
        app.process_input_action(InputAction::ENTER);

        let saved_content = fs::read_to_string(file_path).unwrap();
        assert_eq!(saved_content, "Test content");
    }

    #[test]
    fn test_save_with_existing_file_path() {
        let temp_file = NamedTempFile::new().unwrap();
        let file_path = temp_file.path().to_path_buf();

        let mut app = create_app_with_editor_content(vec!["New content".to_string()]);
        app.file_path = Some(file_path.clone());
        app.active_area = ActiveArea::CommandLine;
        app.command_line.input =
            ":".to_owned() + COMMAND_SAVE_DONT_EXIT.first().unwrap() + " --force";
        app.process_input_action(InputAction::ENTER);

        let saved_content = fs::read_to_string(file_path).unwrap();
        assert_eq!(saved_content, "New content");
    }

    #[test]
    fn test_save_with_no_file_path_defaults_to_untitled() {
        let mut app = create_app_with_editor_content(vec!["Default content".to_string()]);

        app.active_area = ActiveArea::CommandLine;
        app.command_line.input =
            ":".to_owned() + COMMAND_SAVE_DONT_EXIT.first().unwrap() + " --force";
        app.process_input_action(InputAction::ENTER);

        let saved_content = fs::read_to_string("untitled").unwrap();
        assert_eq!(saved_content, "Default content");

        fs::remove_file("untitled").unwrap(); // Clean up after test
    }

    #[test]
    fn test_does_not_save_if_no_changes() {
        let temp_file = NamedTempFile::new().unwrap();
        let file_path = temp_file.path().to_path_buf();
        fs::write(&file_path, "Unchanged content").unwrap();
        let mut app = create_app_with_editor_content(vec!["Unchanged content".to_string()]);
        app.file_path = Some(file_path.clone());
        app.active_area = ActiveArea::CommandLine;
        app.command_line.input = ":".to_owned()
            + COMMAND_SAVE_DONT_EXIT.first().unwrap()
            + " "
            + temp_file.path().to_str().unwrap()
            + " --force";
        app.process_input_action(InputAction::ENTER);

        let saved_content = fs::read_to_string(file_path).unwrap();
        assert_eq!(saved_content, "Unchanged content"); // No overwrite happened
    }

    #[test]
    fn test_save_creates_new_file_if_missing() {
        let temp_file_path = "new_test_file.txt".to_string();
        let mut app = create_app_with_editor_content(vec!["Hello World!".to_string()]);
        app.file_path = None;
        app.active_area = ActiveArea::CommandLine;
        app.command_line.input = ":".to_owned()
            + COMMAND_SAVE_DONT_EXIT.first().unwrap()
            + " "
            + temp_file_path.as_str()
            + " --force";
        app.process_input_action(InputAction::ENTER);

        let saved_content = fs::read_to_string(&temp_file_path).unwrap();
        assert_eq!(saved_content, "Hello World!");

        fs::remove_file(temp_file_path).unwrap(); // Clean up
    }

    #[test]
    fn test_open_then_save_preserves_crlf_and_trailing_newline() {
        let tmp = NamedTempFile::new().unwrap();
        fs::write(tmp.path(), b"a\r\nb\r\n").unwrap();

        let mut app = create_app();
        app.open_file(tmp.path().to_path_buf(), None);
        assert_eq!(app.editor.editor_content, vec!["a", "b"]);

        app.save_to_path(tmp.path()).unwrap();
        assert_eq!(fs::read(tmp.path()).unwrap(), b"a\r\nb\r\n");
    }

    #[test]
    fn test_open_binary_offers_choice_and_keeps_buffer_untouched() {
        let tmp = NamedTempFile::new().unwrap();
        fs::write(tmp.path(), [0u8, 1, 2, 3]).unwrap();

        let mut app = create_app();
        app.open_file(tmp.path().to_path_buf(), None);

        assert!(app.popup.is_some());
        assert!(matches!(
            app.pending_states.front(),
            Some(PendingState::NonText { .. })
        ));
        assert!(app.file_path.is_none()); // never adopt a path we can't save to
    }

    #[test]
    fn test_choice_cancel_clears_state_without_viewer() {
        let mut app = create_app();
        app.pending_states.push_back(PendingState::NonText {
            path: PathBuf::from("x"),
            choices: vec![NonTextChoice::Hex, NonTextChoice::Cancel],
        });
        app.popup_result = PopupResult::Index(1);

        app.handle_choice_popup_response();

        assert!(app.pending_states.is_empty());
        assert!(app.viewer.is_none());
    }

    #[test]
    fn test_choice_hex_opens_viewer() {
        let tmp = NamedTempFile::new().unwrap();
        fs::write(tmp.path(), [0u8; 64]).unwrap();
        let mut app = create_app();
        app.pending_states.push_back(PendingState::NonText {
            path: tmp.path().to_path_buf(),
            choices: vec![NonTextChoice::Hex, NonTextChoice::Cancel],
        });
        app.popup_result = PopupResult::Index(0);

        app.handle_choice_popup_response();

        assert!(app.viewer.is_some());
        assert_eq!(app.active_area, ActiveArea::Viewer);
    }

    #[test]
    fn test_save_refused_for_read_only_buffer_at_same_path() {
        let tmp = NamedTempFile::new().unwrap();
        let mut app = create_app_with_editor_content(vec!["x".to_string()]);
        app.file_path = Some(tmp.path().to_path_buf());
        app.editor.read_only = true;

        assert!(app.save_to_path(tmp.path()).is_err());
        assert_eq!(fs::read(tmp.path()).unwrap(), b""); // untouched
    }

    #[test]
    fn test_save_unmappable_chars_is_refused_and_file_untouched() {
        let tmp = NamedTempFile::new().unwrap();
        fs::write(tmp.path(), b"caf\xE9\n").unwrap(); // Latin-1
        let mut app = create_app();
        app.open_file(tmp.path().to_path_buf(), None);
        app.editor.editor_content = vec!["😎".to_string()];

        assert!(app.save_to_path(tmp.path()).is_err());
        assert_eq!(fs::read(tmp.path()).unwrap(), b"caf\xE9\n");
    }
}
