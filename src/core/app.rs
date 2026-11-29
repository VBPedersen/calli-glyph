use super::command_line::{command, command_executor, CommandLine};
use super::editor::Editor;
use crate::app_config::{AppLaunchConfig, LaunchTarget};
use crate::config::settings;
use crate::config::Config;
use crate::core::debug::DebugState;
use crate::core::file_loader::{
    self, FileKind, LineEnding, LoadOutcome, ViewableKind, DEFAULT_MAX_TEXT_BYTES,
};
use crate::core::help_registry::HelpRegistry;
use crate::core::viewers::{HexViewer, Viewer, ViewerEvent};
use crate::errors::error::AppError;
use crate::errors::error::AppError::EditorFailure;
use crate::errors::plugin_error::PluginError;
use crate::input::actions::InputAction;
use crate::input::input::handle_input;
use crate::language::install::InstallManager;
use crate::language::lsp::{DiagnosticSeverity, LspMessage};
use crate::language::manager::LanguageManager;
use crate::menu::MenuRegistry;
use crate::plugins::github_auth_plugin::GithubAuthPlugin;
use crate::plugins::menu_plugin::MenuPlugin;
use crate::plugins::plugin_registry::{Plugin, PluginManager};
use crate::plugins::project_explorer_plugin::ProjectExplorerPlugin;
use crate::plugins::search_replace_plugin::SearchReplacePlugin;
use crate::plugins::theme_picker_plugin::ThemePickerPlugin;
use crate::project::ProjectManager;
use crate::theme::ThemeManager;
use crate::ui::debug::DebugView;
use crate::ui::layout::UILayout;
use crate::ui::modal::controls::ControlsModal;
use crate::ui::modal::main_menu::MainMenuModal;
use crate::ui::modal::settings::SettingsModal;
use crate::ui::modal::theme_editor::ThemeEditorModal;
use crate::ui::modal::themes::ThemesModal;
use crate::ui::modal::Modal;
use crate::ui::popups::choice_popup::ChoicePopup;
use crate::ui::popups::confirmation_popup::ConfirmationPopup;
use crate::ui::popups::error_popup::ErrorPopup;
use crate::ui::popups::help_popup::HelpPopup;
use crate::ui::popups::popup::{Popup, PopupResult, PopupType};
use crate::ui::statusbar::{scroll_pos, selection_label, StatusMode, StatusModel};
use crate::ui::ui::ui;
use crate::ui::welcome::{WelcomeAction, WelcomeScreen};
use color_eyre::Result;
use crossterm::event;
use ratatui::layout::Rect;
use ratatui::{DefaultTerminal, Frame};
use ratatui_image::picker::Picker;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct App {
    /// Is the application running?
    running: bool,
    pub config: Config,
    pub active_area: ActiveArea,
    pub editor: Editor,
    pub command_line: CommandLine,
    pub(crate) cursor_visible: bool,
    pub(crate) terminal_height: i16,
    pub file_path: Option<PathBuf>,
    pub popup: Option<Box<dyn Popup>>,
    pub popup_result: PopupResult,
    pub pending_states: VecDeque<PendingState>,
    pub debug_state: DebugState,
    pub debug_view: DebugView,
    pub content_modified: bool,
    pub plugins: PluginManager,
    pub layout: UILayout,
    pub help_registry: Arc<HelpRegistry>,
    pub language: LanguageManager,
    pub install_manager: InstallManager,
    pub modal_stack: Vec<Box<dyn Modal>>,
    pub theme_manager: ThemeManager,
    pub project_manager: ProjectManager,
    pub welcome: Option<WelcomeScreen>,
    pub menu: MenuRegistry,
    /// Set true after resuming from a suspended terminal (external picker).
    /// ratatui's diff buffer doesn't know the physical screen changed while
    /// suspended, so the next draw needs a forced full redraw.
    pub force_full_redraw: bool,
    pub viewer: Option<Box<dyn Viewer>>,
    pub image_picker: Option<Picker>, // set from main after terminal init
}

pub type OpCallback = Box<dyn FnOnce(&mut App)>;

pub enum PendingState {
    None,
    Saving(PathBuf),
    Quitting,         //quitting non absolute, requires confirm
    QuittingAbsolute, // quitting absolute, forced no confirm needed
    ConfigEdit {
        on_confirm: OpCallback,
    },
    /// Open a file in the editor, optionally jumping to a specific line in file after opened.
    /// If the current buffer has unsaved changes (is dirty), user is asked to save first.
    /// after confirming if necessary, the file is loaded.
    OpenFile {
        path: PathBuf,
        jump_to_line: Option<usize>,
    },
    NonText {
        path: PathBuf,
        choices: Vec<NonTextChoice>,
    },
}

/// Pending state descriptions for use in debugger and logs
impl PendingState {
    pub fn describe(&self) -> String {
        match self {
            PendingState::None => "None".into(),
            PendingState::Saving(p) => format!("Save {}", p.display()),
            PendingState::Quitting => "Quit (needs confirm)".into(),
            PendingState::QuittingAbsolute => "Quit (forced)".into(),
            PendingState::ConfigEdit { .. } => "Config edit (callback on confirm)".into(),
            PendingState::OpenFile { path, jump_to_line } => match jump_to_line {
                Some(l) => format!("Open {} at line {}", path.display(), l + 1),
                None => format!("Open {}", path.display()),
            },
            PendingState::NonText { path, .. } => format!("Choose how to open {}", path.display()),
        }
    }
}

/// What the user can do with a file that isn't editable text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonTextChoice {
    Pdf,
    Hex,
    OpenAnyway,
    External,
    Cancel,
}

impl NonTextChoice {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pdf => "View as PDF",
            Self::Hex => "Open as hex (read-only)",
            Self::OpenAnyway => "Open as text anyway",
            Self::External => "Open with system default",
            Self::Cancel => "Cancel",
        }
    }

    /// Options offered for a kind of file. first entry is the default.
    pub fn for_kind(kind: FileKind) -> Vec<Self> {
        let mut v = match kind {
            FileKind::Viewable(ViewableKind::Pdf) if cfg!(feature = "pdf") => vec![Self::Pdf],
            FileKind::TooLarge { .. } => vec![Self::Hex, Self::OpenAnyway],
            _ => vec![],
        };
        for c in [Self::Hex, Self::External, Self::Cancel] {
            if !v.contains(&c) {
                v.push(c);
            }
        }
        v
    }
}

#[derive(PartialEq, Debug, Default, Copy, Clone)]
pub enum ActiveArea {
    #[default]
    Editor,
    CommandLine,
    Popup,
    DebugConsole,
    Welcome,
    Viewer,
}

impl Default for App {
    fn default() -> Self {
        let config = Config::default();
        let temp_config = Arc::new(config.editor.clone());
        let themes_dir = Config::get_config_base_dir()
            .map(|p| p.join("themes"))
            .unwrap_or_else(|_| PathBuf::from("themes"));
        let theme_manager = ThemeManager::new(themes_dir, &config.ui.theme);
        let app = App {
            running: Default::default(),
            config,
            active_area: Default::default(),
            editor: Editor::new(temp_config),
            command_line: CommandLine::new(),
            cursor_visible: true,
            terminal_height: 0,
            file_path: None,
            popup: None,
            popup_result: PopupResult::None,
            pending_states: VecDeque::new(),
            debug_state: DebugState::new(),
            debug_view: DebugView::new(),
            content_modified: false,
            plugins: PluginManager::new(),
            layout: UILayout::default(Rect::default()), // used to hold current UI areas of app, should be updated each render
            help_registry: Arc::new(
                HelpRegistry::load_from(HelpRegistry::default_docs_path()).unwrap_or_else(|e| {
                    log_warn!("Warning: {e}");
                    HelpRegistry::empty()
                }),
            ),
            language: LanguageManager::new(),
            install_manager: InstallManager::new(),
            modal_stack: vec![],
            theme_manager,
            project_manager: ProjectManager::new(),
            welcome: None,
            menu: MenuRegistry::new(),
            force_full_redraw: false,
            viewer: None,
            image_picker: None,
        };

        // Load default plugins
        //app.load_all_default_plugins();

        app
    }
}

impl App {
    /// Construct a new instance of [`App`].
    pub fn new(config: Config, launch_config: AppLaunchConfig) -> Self {
        let editor_config_arc = Arc::new(config.editor.clone());

        // A directory passed at launch (`cglyph some/folder`) is a
        // project root, not a file to open: File::open + read_to_string
        // on a directory fails, and the existing error path there is a
        // hard panic. Match on target to avoid
        let (file_path, welcome) = match &launch_config.target {
            LaunchTarget::Empty => (None, Some(WelcomeScreen::empty())),
            LaunchTarget::File(p) => (Some(p.clone()), None),
            LaunchTarget::Dir(d) => (None, Some(WelcomeScreen::for_folder(d.clone()))),
        };

        // Set active area
        let active_area = if welcome.is_some() {
            ActiveArea::Welcome
        } else {
            ActiveArea::Editor
        };

        let themes_dir = Config::get_config_base_dir()
            .map(|p| p.join("themes"))
            .unwrap_or_else(|_| PathBuf::from("themes"));
        let theme_manager = ThemeManager::new(themes_dir, &config.ui.theme);
        let mut app = App {
            running: Default::default(),
            config,
            active_area,
            editor: Editor::new(editor_config_arc),
            command_line: CommandLine::new(),
            cursor_visible: true,
            terminal_height: 0,
            file_path,
            popup: None,
            popup_result: PopupResult::None,
            pending_states: VecDeque::new(),
            debug_state: DebugState::new(),
            debug_view: DebugView::new(),
            content_modified: false,
            plugins: PluginManager::new(),
            layout: UILayout::default(Rect::default()),
            help_registry: Arc::new(
                HelpRegistry::load_from(HelpRegistry::default_docs_path()).unwrap_or_else(|e| {
                    log_warn!("Warning: {e}");
                    HelpRegistry::empty()
                }),
            ),
            install_manager: InstallManager::new(),
            language: LanguageManager::new(),
            modal_stack: vec![],
            theme_manager,
            project_manager: ProjectManager::new(),
            welcome,
            menu: MenuRegistry::new(),
            force_full_redraw: false,
            viewer: None,
            image_picker: None,
        };

        // Explicit directory launch: no walk-up.
        // Otherwise, auto-detect from whatever file
        // (if any) was opened, same algorithm LSP's workspace-root uses.
        match &launch_config.target {
            // Literal root: the user named this directory on purpose.
            LaunchTarget::Dir(d) => app.project_manager.set_root(d.clone()),
            // File: set_root_from_path.
            LaunchTarget::File(p) => app.project_manager.set_root_from_path(p),
            LaunchTarget::Empty => {}
        }

        crate::menu::register_builtin_entries(&mut app.menu);

        // Load default plugins
        app.load_plugins_from_config();
        app
    }

    /// Update layout from constraint-based calculation
    /// Called once per render
    pub fn update_layout(
        &mut self,
        status_bar_area: Option<Rect>,
        editor_area: Rect,
        line_number_area: Option<Rect>,
        content_area: Rect,
        command_line_area: Rect,
    ) {
        self.layout = UILayout {
            status_bar_area,
            editor_area,
            line_number_area,
            content_area,
            command_line_area,
        };
    }

    /// Manually loads all default plugins, e.g. those made by [GOD]
    fn load_plugins_from_config(&mut self) {
        // Map of all plugins to load: plugin name and constructor
        let plugins_to_load: Vec<(&str, Box<dyn Plugin>)> = vec![
            ("theme_picker_plugin", Box::new(ThemePickerPlugin::new())),
            (
                "search_replace_plugin",
                Box::new(SearchReplacePlugin::new()),
            ),
            ("github_auth_plugin", Box::new(GithubAuthPlugin::new())),
            (
                "project_explorer_plugin",
                Box::new(ProjectExplorerPlugin::new()),
            ),
            ("menu_plugin", Box::new(MenuPlugin::new())),
        ];

        // Only load enabled plugins
        for (name, plugin) in plugins_to_load {
            if self.config.plugins.is_enabled(name) {
                log_info!("Loading plugin: {}", name);

                if let Err(e) = self.load_single_plugin(plugin) {
                    log_error!("Failed to load plugin '{}': {}", name, e);
                }
            } else {
                log_info!("Plugin '{}' is disabled in config", name);
            }
        }

        // Apply keybinding overrides from config
        self.plugins.apply_config(&self.config.plugins);
    }

    /// Load a single plugin into the manager
    fn load_single_plugin(&mut self, mut plugin: Box<dyn Plugin>) -> Result<(), PluginError> {
        let name = plugin.name().to_string();
        let metadata = plugin.metadata();

        // Initialize plugin
        plugin.init(self)?;

        // Register all commands the plugin provides
        for cmd in metadata.commands {
            let handler = cmd.handler;
            self.plugins
                .command_registry_mut()
                .register_command(cmd.name.clone(), move |app, args| handler(app, args));

            // Also register aliases
            for alias in cmd.aliases {
                self.plugins
                    .command_registry_mut()
                    .register_command(alias, move |app, args| handler(app, args));
            }
        }

        // registers plugin entries in menu
        for entry in plugin.menu_entries() {
            self.menu.register(entry);
        }

        self.plugins.insert_plugin(name, plugin);
        Ok(())
    }

    /// Handle plugin commands from command line
    pub fn execute_plugin_command(
        &mut self,
        name: &str,
        args: Vec<String>,
    ) -> Result<(), AppError> {
        let handler = self
            .plugins
            .command_registry()
            .get_handler(name)
            .ok_or_else(|| PluginError::NotFound(name.to_string()))?;
        log_info!("Running plugin {}", name);
        handler(self, args).map_err(|e| PluginError::Internal(e.to_string()))?;
        Ok(())
    }

    /// Run the application's main loop.
    pub fn run(mut self, mut terminal: DefaultTerminal) -> Result<()> {
        //SETUP
        self.running = true;
        let mut last_auto_save = Instant::now();
        let mut needs_redraw = true;

        // Read file contents if a file path is provided
        self.read_file_to_editor_if_path_provided();

        let tick_rate = Duration::from_millis(self.config.performance.tick_rate_ms); // use tick rate from config
        let cursor_blink_rate = Duration::from_millis(self.config.performance.cursor_blink_rate_ms); // use blink rate from config

        let mut last_tick = Instant::now();
        let mut last_cursor_toggle = Instant::now();

        while self.running {
            // Check if app needs to force a full redraw (e.g. after use of other external terminal app)
            if self.force_full_redraw {
                terminal.clear()?;
                self.force_full_redraw = false;
            }

            // Only draw if needed (lazy redraw)
            if !self.config.performance.lazy_redraw || needs_redraw {
                terminal.draw(|frame| self.render_ui(frame))?;
                needs_redraw = false;
            }

            // Auto-save check
            if self.config.editor.auto_save
                && self.content_modified
                && last_auto_save.elapsed()
                    >= Duration::from_millis(self.config.editor.auto_save_delay_ms)
            {
                if let Some(path) = &self.file_path.clone() {
                    if let Err(e) = self.save_to_path(&*path.clone()) {
                        log_warn!("Auto-save failed: {e:?}");
                    } else {
                        self.content_modified = false;
                        log_info!("Auto-saved file: {:?}", path);
                    }
                }
                last_auto_save = Instant::now();
            }

            // Calculate timeout until next cursor blink or tick
            let time_until_cursor = cursor_blink_rate.saturating_sub(last_cursor_toggle.elapsed());
            let time_until_tick = tick_rate.saturating_sub(last_tick.elapsed());

            let timeout = time_until_cursor.min(time_until_tick);

            // Poll for input with calculated timeout
            if event::poll(timeout)? {
                handle_input(&mut self)?;
                needs_redraw = true; // Redraw after input
            }

            // Handle cursor blinking
            if last_cursor_toggle.elapsed() >= cursor_blink_rate {
                self.cursor_visible = !self.cursor_visible;
                last_cursor_toggle = Instant::now();
                needs_redraw = true; // Redraw on blink
            }

            // Poll LSP every loop iteration for responsiveness
            let lsp_events = self.language.poll_lsp();
            for event in lsp_events {
                if let LspMessage::Initialized = event {
                    // Since server is ready, send the initial buffer
                    let full_text = self.editor.editor_content.join("\n");
                    if let (Some(uri), Some(lang_id)) =
                        (&self.language.current_uri, &self.language.language_id)
                    {
                        if let Some(lsp) = &mut self.language.lsp {
                            let _ = lsp.notify_did_open(uri, lang_id, &full_text);
                        }
                    }
                }
            }

            // Poll install jobs (grammar builds / lsp installs)
            self.install_manager.poll(&mut self.config);

            // Handle periodic tick (for debug metrics, & lsp)
            if last_tick.elapsed() >= tick_rate {
                if self.debug_state.enabled {
                    self.debug_state.tick_frame();
                }

                last_tick = Instant::now();
            }
        }
        Ok(())
    }

    fn render_ui(&mut self, frame: &mut Frame) {
        // Render normal UI (editor, command line, debug view, etc)
        ui(frame, self);

        // If plugin is active, render it on top
        if self.plugins.active_plugin_name().is_some() {
            self.plugins.render(frame, self);
        }
    }

    /// Function to read a file to the editor if file path is some.
    /// Loads the launch file (if any). Never panics: non-text files open the
    /// choice dialog and unreadable files show an error popup.
    fn read_file_to_editor_if_path_provided(&mut self) {
        let Some(path) = self.file_path.clone() else {
            self.editor.editor_content = vec![String::new()];
            return;
        };
        log_info!("Attempting to load file : {}", path.display());

        if !self.load_path(&path, None, DEFAULT_MAX_TEXT_BYTES) {
            // Not loaded: forget the path so a later save can't overwrite a
            // binary file with an empty buffer.
            self.file_path = None;
            if self.editor.editor_content.is_empty() {
                self.editor.editor_content = vec![String::new()];
            }
        }
    }

    ///function to process input action, responsible for calling the related active area,
    /// with the gotten input action.
    pub fn process_input_action(&mut self, action: InputAction) {
        //if debug state is enabled, record input event and only if debug console is not active,
        // Makes no sense to debug actions on debugger console to log
        if self.debug_state.enabled && self.active_area != ActiveArea::DebugConsole {
            self.debug_state.metrics.record_event();
            log_info!("Action: {:?}", action);
        }
        self.check_for_app_related_input_actions(action.clone());
        match self.active_area {
            ActiveArea::Editor => {
                if let Err(e) = self.editor.handle_input_action(action) {
                    let popup = Box::new(ErrorPopup::new("Editor Error", EditorFailure(e)));
                    self.open_popup(popup);
                }

                // else is successful, so set content modified true
                self.content_modified = self.editor.undo_redo_manager.is_dirty();

                // Notify LSP of the change so diagnostics stay current
                // Only when the buffer actually changed (not just cursor moves)
                if self.content_modified {
                    let full_text = self.editor.editor_content.join("\n");
                    self.language.notify_change(&full_text);
                }
            }
            ActiveArea::CommandLine => {
                //check for ENTER on commandline, to execute commands,
                // since entering on a command needs app related function execution,
                // else handle input on commandline, like editing command line content.
                if action == InputAction::ENTER {
                    self.on_command_enter()
                } else {
                    self.command_line.handle_input_action(action)
                }
            }
            ActiveArea::Popup => {
                if let Some(popup) = self.popup.as_mut() {
                    let res = popup.handle_input_action(action);
                    self.popup_result = res;

                    match popup.get_popup_type() {
                        PopupType::Confirmation => self.handle_confirmation_popup_response(),
                        PopupType::Error => self.handle_error_popup_response(),
                        PopupType::Info => self.handle_info_popup_response(),
                        PopupType::Choice => self.handle_choice_popup_response(),
                        _ => {}
                    }
                }
            }
            ActiveArea::DebugConsole => {
                self.handle_debug_input_action(action);
            }
            ActiveArea::Welcome => {
                // Take the action out first so no &mut App borrow overlaps the screen's.
                let act = self.welcome.as_mut().and_then(|w| w.handle_input(action));
                if let Some(a) = act {
                    self.dispatch_welcome_action(a);
                }
            }
            ActiveArea::Viewer => {
                if let Some(v) = self.viewer.as_mut() {
                    if v.handle_input(&action) == ViewerEvent::Close {
                        self.close_viewer();
                    }
                }
            }
        }
    }

    /// Helper function to determine which active area should populate the current home area
    fn home_area(&self) -> ActiveArea {
        if self.viewer.is_some() {
            ActiveArea::Viewer
        } else if self.welcome.is_some() {
            ActiveArea::Welcome
        } else {
            ActiveArea::Editor
        }
    }

    /// Match a welcome action to a specific action to be taken
    fn dispatch_welcome_action(&mut self, a: WelcomeAction) {
        match a {
            WelcomeAction::NewFile => self.dismiss_welcome(),
            WelcomeAction::OpenFilePicker => {
                self.dismiss_welcome();
                crate::project::open_file_picker(self)
            }
            WelcomeAction::OpenPath(p) => self.open_file(p, None),
            WelcomeAction::EnterDir(d) => {
                self.project_manager.set_root(d.clone());
                self.welcome = Some(WelcomeScreen::for_folder(d));
            }
            WelcomeAction::Menu => self.open_main_menu(),
            WelcomeAction::CommandLine => self.toggle_active_area(),
            WelcomeAction::Settings => self.open_settings(),
            WelcomeAction::Help => {
                let registry = Arc::clone(&self.help_registry);
                let popup = HelpPopup::browse(registry);
                self.open_popup(Box::new(popup));
            }
            WelcomeAction::Quit => self.quit(),
            WelcomeAction::Dismiss => self.dismiss_welcome(),
        }
    }

    /// Dismisses the welcome screen and sets active area to editor
    fn dismiss_welcome(&mut self) {
        self.welcome = None;
        if self.active_area == ActiveArea::Welcome {
            self.active_area = ActiveArea::Editor;
        }
    }

    /// Opens the main menu modal
    pub fn open_main_menu(&mut self) {
        let modal = MainMenuModal::new(&self.menu, &self.plugins);
        self.modal_stack.push(Box::new(modal));
    }

    /// Opens the settings modal
    pub fn open_settings(&mut self) {
        self.modal_stack.push(Box::new(SettingsModal::new()));
    }

    /// Opens the controls modal
    pub fn open_controls(&mut self) {
        let modal = ControlsModal::new(self);
        self.modal_stack.push(Box::new(modal));
    }

    /// Re-reads config.toml. On failure the current config is kept.
    pub fn reload_config(&mut self) -> Result<(), String> {
        self.config.reload().map_err(|e| format!("{e:?}"))?;
        self.editor.editor_config = Arc::new(self.config.editor.clone());
        self.plugins.apply_config(&self.config.plugins);
        Ok(())
    }

    ///function to check for app related input actions,
    /// i.e. input action that should result in app related functionality,
    /// like quitting should call method quit in app.rs
    fn check_for_app_related_input_actions(&mut self, action: InputAction) {
        match action {
            //check for active area toggling,
            //because toggle active area should be handled by the app centrally.
            InputAction::ToggleActiveArea => self.toggle_active_area(),
            //check for quitting,
            //because quitting should be handled by the app centrally
            InputAction::QUIT => self.quit(),
            InputAction::NoOp => {}
            _ => {}
        }
    }

    //command line command execution
    ///handles checking command and executing said command with given args
    fn on_command_enter(&mut self) {
        //split commandline input to command and arguments
        //if successful parse to command and use the executor to execute commands
        //open popup for error if execution unsuccessful
        match self.command_line.split_command_bind_and_args() {
            Ok((bind, args)) => {
                let command = command::parse_command(bind, args);
                if let Err(e) = command_executor::execute_command(self, command) {
                    let popup = Box::new(ErrorPopup::new(
                        "Command Failed",
                        AppError::CommandFailure(e),
                    ));
                    self.open_popup(popup);
                }
            }
            Err(error) => {
                let popup = Box::new(ErrorPopup::new(
                    "Command Parse Failed",
                    AppError::InternalError(error.to_string()),
                ));
                self.open_popup(popup);
            }
        }
    }

    //PANEL HANDLING
    ///toggles the active area of the app, between editor and command line
    pub(crate) fn toggle_active_area(&mut self) {
        match self.active_area {
            ActiveArea::Editor | ActiveArea::Welcome | ActiveArea::Viewer => {
                self.active_area = ActiveArea::CommandLine
            }
            ActiveArea::CommandLine => {
                self.active_area = self.home_area();
            }

            _ => {}
        }
    }

    ///handles creating popup to confirm if file should be overridden
    pub fn handle_confirmation_popup_response(&mut self) {
        let Some(pending) = self.pending_states.front() else {
            return;
        };

        // check for absolutes, here quitting should quit regardless anything
        if matches!(pending, PendingState::QuittingAbsolute) {
            self.pending_states.clear();
            self.quit();
            return;
        }

        // since method is for confirmation popup responses, only bool is relevant
        let PopupResult::Bool(confirmed) = self.popup_result else {
            return;
        };

        // Consume, and since we already checked if front is some, we can safely unwrap
        let state = self.pending_states.pop_front().unwrap();

        log_info!(
            "[Pending] resolving '{}' (confirmed={})",
            state.describe(),
            confirmed
        );

        // Only check state if confirmed, since these functionalities should only execute when confirmed
        match state {
            PendingState::Saving(path) => {
                if confirmed {
                    //Should only execute if confirmed (clicked yes)
                    if let Err(e) = self.save_to_path(&*path.clone()) {
                        // On error, cancel subsequent pending states (like opening the next file)
                        self.pending_states.clear();
                        let popup = Box::new(ErrorPopup::new(
                            "Failed to save file",
                            AppError::InternalError(e.to_string()),
                        ));
                        self.open_popup(popup);
                        self.popup_result = PopupResult::None;
                        return;
                    }
                }

                // If saved successfully or user clicked No (don't save),
                // continue processing remaining pending states (e.g. OpenFile)
                self.close_popup();
                self.popup_result = PopupResult::None;

                if !self.pending_states.is_empty() {
                    // Directly execute next state now that saving choice is settled
                    if let Some(next_state) = self.pending_states.pop_front() {
                        self.execute_pending_state(next_state);
                    }
                }
            }
            PendingState::ConfigEdit { on_confirm } => {
                //Should only execute if confirmed (clicked yes)
                if confirmed {
                    on_confirm(self);
                }
                self.popup_result = PopupResult::None;
                self.close_popup();
            }
            PendingState::Quitting => {
                if confirmed {
                    self.quit();
                } else {
                    self.popup_result = PopupResult::None;
                    self.close_popup();
                }
            }
            PendingState::OpenFile { path, jump_to_line } => {
                log_info!("Opening file: {}", path.to_string_lossy());
                self.popup_result = PopupResult::None;
                self.close_popup(); // close before load, loading may open choice popup, closing after would kill it
                self.load_file_into_editor(&path, jump_to_line);
            }
            _ => {
                self.popup_result = PopupResult::None;
                self.close_popup();
            }
        }
    }

    /// Called from `process_input_action` for `PopupType::Choice`.
    pub fn handle_choice_popup_response(&mut self) {
        let PopupResult::Index(i) = self.popup_result else {
            return;
        };
        self.popup_result = PopupResult::None;
        self.close_popup(); // close first: the chosen action may open its own popup/viewer

        if !matches!(
            self.pending_states.front(),
            Some(PendingState::NonText { .. })
        ) {
            return;
        }
        let Some(PendingState::NonText { path, choices }) = self.pending_states.pop_front() else {
            return;
        };
        match choices.get(i).copied().unwrap_or(NonTextChoice::Cancel) {
            NonTextChoice::Hex => match HexViewer::open(&path) {
                Ok(v) => self.show_viewer(Box::new(v)),
                Err(e) => self.show_error("Cannot open hex view", e.to_string()),
            },
            NonTextChoice::Pdf => self.open_pdf_viewer(&path),
            NonTextChoice::OpenAnyway => {
                self.load_path(&path, None, u64::MAX);
            }
            NonTextChoice::External => {
                if let Err(e) = opener::open(&path) {
                    self.show_error("Cannot open externally", e.to_string());
                }
            }
            NonTextChoice::Cancel => {}
        }
    }
    /// Helper method to execute follow-up pending states directly without requiring popup_result
    fn execute_pending_state(&mut self, state: PendingState) {
        match state {
            PendingState::OpenFile { path, jump_to_line } => {
                log_info!("Opening file: {}", path.to_string_lossy());
                self.load_file_into_editor(&path, jump_to_line);
            }
            PendingState::Quitting => self.quit(),
            _ => {}
        }
    }

    ///handles response from error popup, should only close popup
    pub fn handle_error_popup_response(&mut self) {
        if self.popup_result == PopupResult::Affirmed {
            self.close_popup();
        }
    }

    ///handles response from info popup, should only close popup
    pub fn handle_info_popup_response(&mut self) {
        if self.popup_result == PopupResult::Affirmed {
            self.close_popup();
        }
    }

    ///handles setting popup with defined popup object
    pub fn open_popup(&mut self, popup: Box<dyn Popup>) {
        self.popup = Some(popup);
        self.active_area = ActiveArea::Popup;
    }

    pub fn close_popup(&mut self) {
        self.popup = None;
        self.active_area = self.home_area();
    }

    #[cfg(feature = "pdf")]
    fn open_pdf_viewer(&mut self, path: &Path) {
        use crate::core::viewers::paged::{pdf::PdfiumSource, PagedViewer};
        let picker = self.image_picker.clone().unwrap_or_else(Picker::halfblocks);
        match PdfiumSource::open(path) {
            Ok(src) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.show_viewer(Box::new(PagedViewer::new(src, name, picker)));
            }
            Err(e) => self.show_error("Cannot open PDF", e),
        }
    }
    #[cfg(not(feature = "pdf"))]
    fn open_pdf_viewer(&mut self, _path: &Path) {}

    fn show_error(&mut self, title: &str, msg: String) {
        self.open_popup(Box::new(ErrorPopup::new(
            title,
            AppError::InternalError(msg),
        )));
    }

    /// Makes `v` the active full-area viewer.
    fn show_viewer(&mut self, v: Box<dyn Viewer>) {
        self.viewer = Some(v);
        self.active_area = ActiveArea::Viewer;
    }

    /// Closes the viewer. Terminal image protocols leave pixels behind, so force
    /// a full repaint.
    fn close_viewer(&mut self) {
        self.viewer = None;
        self.force_full_redraw = true;
        self.active_area = self.home_area();
    }

    //Basic Commands

    /// Set running == false, to quit the application.
    pub(crate) fn quit(&mut self) {
        self.running = false;
    }

    /// Request quit goes through the confirmation flow to avoid silently dropping unsaved changes
    pub fn request_quit(&mut self) {
        if self.content_modified {
            self.pending_states.push_back(PendingState::Quitting);
            self.open_popup(Box::new(ConfirmationPopup::new("Quit without saving?")));
        } else {
            self.quit();
        }
    }

    /// Saves the buffer to `path` using the encoding, line ending and trailing
    /// newline it was loaded with. Refuses when that would corrupt data.
    pub fn save_to_path(&mut self, path: &Path) -> Result<(), AppError> {
        // Read-only only protects the file it was opened from; "save as" elsewhere is fine.
        if self.editor.read_only && self.file_path.as_deref() == Some(path) {
            return Err(AppError::InternalError("Buffer is read-only".into()));
        }

        // Encode first: if it fails nothing has touched the disk.
        let bytes = file_loader::encode_text(&self.editor.editor_content, &self.editor.meta)
            .map_err(|e| AppError::InternalError(e.to_string()))?;

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, bytes)?;

        self.file_path = Some(path.to_path_buf());
        self.editor.read_only = false; // the new file we just wrote is writable
        self.editor.undo_redo_manager.mark_saved();
        self.language.notify_save();
        Ok(())
    }

    /// Opens a file in the editor, jumping to specific jump_to_line after load if any.
    ///
    /// If the current buffer has unsaved changes, the user is shown a confirmation popup first.
    /// On confirmation the file is saved and new file opened.
    ///
    /// This is the single entry point for functionality to navigate to another file. TODO also implement in app file exploration that uses this
    pub fn open_file(&mut self, path: PathBuf, jump_to_line: Option<usize>) {
        if self.content_modified {
            // Push the OpenFile action as a follow-up so that after the save
            // completes the pending-state chain resumes with OpenFile.
            self.pending_states.push_back(PendingState::OpenFile {
                path: path.clone(),
                jump_to_line,
            });

            log_info!(
                "[Pending] queued: {:?}",
                self.pending_states
                    .iter()
                    .map(|s| s.describe())
                    .collect::<Vec<_>>()
            );

            // If there is a current file path, save it first.
            if let Some(current_path) = self.file_path.clone() {
                self.pending_states
                    .push_front(PendingState::Saving(current_path));
            }
            let popup = Box::new(ConfirmationPopup::new(
                "Save changes to current file before opening another?",
            ));
            self.open_popup(popup);
        } else {
            self.load_file_into_editor(&path, jump_to_line);
        }
    }

    /// Loads `path` into the editor (no unsaved-changes check, `open_file` does that).
    pub fn load_file_into_editor(&mut self, path: &PathBuf, jump_to_line: Option<usize>) {
        self.load_path(path, jump_to_line, DEFAULT_MAX_TEXT_BYTES);
    }

    /// Single load path for CLI launch and `open_file`. Returns true when `path`
    /// is now in the editor. On failure/non-text the current buffer is untouched.
    fn load_path(&mut self, path: &Path, jump_to_line: Option<usize>, max_bytes: u64) -> bool {
        match file_loader::load(path, max_bytes) {
            Ok(LoadOutcome::Text { loaded, read_only }) => {
                self.editor
                    .load_buffer(loaded.lines, loaded.meta, read_only);
                self.file_path = Some(path.to_path_buf());
                self.content_modified = false;
                self.viewer = None;
                if path.extension().is_some() {
                    let syntax_theme = self.theme_manager.active().syntax.clone();
                    self.language.activate_for_file(
                        path,
                        Some(syntax_theme),
                        &self.config.lsp,
                        &self.config.syntax,
                    );
                }
                if let Some(line) = jump_to_line {
                    self.editor.jump_to_line(line);
                }
                self.dismiss_welcome();
                log_info!("[App] Opened file: {}", path.display());
                true
            }
            Ok(LoadOutcome::NonText(kind)) => {
                self.offer_non_text_choices(path.to_path_buf(), kind);
                false
            }
            Err(e) => {
                log_warn!("[App] Cannot open '{}': {}", path.display(), e);
                self.open_popup(Box::new(ErrorPopup::new(
                    "Failed to open file",
                    AppError::InternalError(e.to_string()),
                )));
                false
            }
        }
    }

    /// Opens the "how do you want to open this?" dialog.
    fn offer_non_text_choices(&mut self, path: PathBuf, kind: FileKind) {
        let choices = NonTextChoice::for_kind(kind);
        let what = match kind {
            FileKind::Binary => "is a binary file".to_string(),
            FileKind::Viewable(ViewableKind::Pdf) => "is a PDF".to_string(),
            FileKind::Viewable(ViewableKind::Image) => "is an image".to_string(),
            FileKind::TooLarge { bytes } => format!("is large ({} MB)", bytes / 1_048_576),
            FileKind::Text(_) => "cannot be opened".to_string(),
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let popup = ChoicePopup::new(
            "Open file",
            &format!("{name} {what}."),
            choices.iter().map(|c| c.label().to_string()).collect(),
        );
        self.pending_states
            .push_back(PendingState::NonText { path, choices });
        self.open_popup(Box::new(popup));
    }

    /// Snapshot of everything the status bar displays.
    pub fn status_model(&self) -> StatusModel {
        if let Some(v) = &self.viewer {
            return StatusModel {
                mode: StatusMode::Viewer(v.kind_label().into()),
                file_name: v.title(),
                modified: false,
                errors: 0,
                warnings: 0,
                position: None,
                selection: None,
                encoding: None,
                line_ending: None,
                scroll: None,
                extra: v.status_hint(),
            };
        }
        let e = &self.editor;
        let diags = &self.language.diagnostics;
        let count = |s| diags.iter().filter(|d| d.severity == s).count();
        let flash = e
            .read_only_blocked_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(500));
        StatusModel {
            mode: if e.read_only {
                StatusMode::ReadOnly { flash }
            } else {
                StatusMode::Edit
            },
            file_name: self
                .file_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "untitled".into()),
            modified: self.content_modified,
            errors: count(DiagnosticSeverity::Error),
            warnings: count(DiagnosticSeverity::Warning),
            position: Some((e.cursor.y as usize + 1, e.cursor.x as usize + 1)),
            selection: match (e.text_selection_start, e.text_selection_end) {
                (Some(s), Some(en)) => selection_label(s, en),
                _ => None,
            },
            encoding: Some(e.meta.encoding.label().to_string()),
            line_ending: Some(match e.meta.line_ending {
                LineEnding::Lf => "LF",
                LineEnding::CrLf => "CRLF",
            }),
            scroll: Some(scroll_pos(e.cursor.y as usize, e.editor_content.len())),
            extra: self.debug_state.enabled.then(|| {
                format!(
                    "X{} Y{} vis{} off{}",
                    e.cursor.x, e.cursor.y, e.visual_cursor_x, e.scroll_offset
                )
            }),
        }
    }

    ///checks if file has changes and returns boolean
    pub(crate) fn file_has_changes(&self, file_path: &Path) -> Result<bool> {
        let ours = file_loader::encode_text(&self.editor.editor_content, &self.editor.meta)
            .map_err(|e| color_eyre::eyre::eyre!(e.to_string()))?;
        Ok(fs::read(file_path)? != ours)
    }

    // THEME

    /// Re-pushes the active theme's syntax colors into the language manager.
    /// UI colors need nothing: render reads the theme every frame.
    pub fn refresh_syntax_theme(&mut self) {
        if let Some(path) = self.file_path.clone() {
            let syntax_theme = self.theme_manager.active().syntax.clone();
            self.language.activate_for_file(
                &path,
                Some(syntax_theme),
                &self.config.lsp,
                &self.config.syntax,
            );
        }
    }

    /// Makes `name` the active theme and persists the choice (comments in config.toml preserved).
    pub fn apply_theme(&mut self, name: &str) -> Result<(), String> {
        self.theme_manager.set_active(name)?;
        self.config.ui.theme = name.to_string();
        match settings::write_config_setting("ui.theme", Some(name.into())) {
            Ok(()) => log_info!("[Theme] Active theme '{}' saved", name),
            Err(e) => log_warn!("[Theme] Could not save theme choice: {}", e),
        }
        self.refresh_syntax_theme();
        Ok(())
    }

    pub fn open_theme_browser(&mut self) {
        let modal = ThemesModal::new(self);
        self.modal_stack.push(Box::new(modal));
    }

    pub fn open_theme_browser_naming(&mut self) {
        let modal = ThemesModal::new(self).start_naming();
        self.modal_stack.push(Box::new(modal));
    }

    /// `previous_active` is restored if the editor is closed without `a` (use theme).
    pub fn open_theme_editor(&mut self, name: &str, previous_active: String) {
        match self.theme_manager.ensure_theme_file(name) {
            Ok(path) => {
                let _ = self.theme_manager.set_active(name); // live preview, not persisted
                self.modal_stack.push(Box::new(ThemeEditorModal::new(
                    name.to_string(),
                    path,
                    previous_active,
                )));
            }
            Err(e) => self.open_popup(Box::new(ErrorPopup::new(
                "Cannot edit theme",
                AppError::InternalError(e),
            ))),
        }
    }

    pub fn open_theme_editor_for_active(&mut self) {
        let name = self.theme_manager.active_name().to_string();
        self.open_theme_editor(&name, name.clone());
    }
}

//████████╗███████╗███████╗████████╗███████╗
//╚══██╔══╝██╔════╝██╔════╝╚══██╔══╝██╔════╝
//   ██║   █████╗  ███████╗   ██║   ███████╗
//   ██║   ██╔══╝  ╚════██║   ██║   ╚════██║
//   ██║   ███████╗███████║   ██║   ███████║
//   ╚═╝   ╚══════╝╚══════╝   ╚═╝   ╚══════╝

#[cfg(test)]
mod unit_app_tests {
    use super::super::app::*;

    fn create_app() -> App {
        let app = App::default();
        app
    }

    #[test]
    fn test_toggle_to_command_line() {
        let mut app = create_app();
        app.active_area = ActiveArea::Editor;
        app.editor.cursor.x = 5;
        app.editor.cursor.y = 3;

        app.toggle_active_area();
        assert_eq!(app.active_area, ActiveArea::CommandLine);
        assert_eq!(app.command_line.cursor.x, 0);
        assert_eq!(app.command_line.cursor.y, 0);
        assert_eq!(app.editor.cursor.x, 5);
        assert_eq!(app.editor.cursor.y, 3);
    }

    #[test]
    fn test_toggle_to_editor() {
        let mut app = create_app();
        app.active_area = ActiveArea::CommandLine;
        app.editor.cursor.x = 5;
        app.editor.cursor.y = 3;

        app.toggle_active_area();
        assert_eq!(app.active_area, ActiveArea::Editor);
        assert_eq!(app.editor.cursor.x, 5);
        assert_eq!(app.editor.cursor.y, 3);
    }
}
#[cfg(test)]
mod unit_app_command_tests {
    use super::super::app::*;

    fn create_app(s: String) -> App {
        let mut app = App::default();
        app.command_line.input = s;
        app
    }

    #[test]
    fn test_valid_command_with_args() {
        let mut app = create_app(":command arg1 arg2".to_string());

        let result = app.command_line.split_command_bind_and_args();
        assert!(result.is_ok());
        let (cmd, args) = result.unwrap();
        assert_eq!(cmd, "command");
        assert_eq!(args, vec!["arg1", "arg2"]);
    }

    #[test]
    fn test_valid_command_no_args() {
        let mut app = create_app(":hello".to_string());

        let result = app.command_line.split_command_bind_and_args();
        assert!(result.is_ok());
        let (cmd, args) = result.unwrap();
        assert_eq!(cmd, "hello");
        assert!(args.is_empty());
    }

    #[test]
    fn test_missing_command() {
        let mut app = create_app("not_a_command arg1".to_string());

        let result = app.command_line.split_command_bind_and_args();
        assert!(result.is_err());
        assert_eq!(result.err().unwrap(), "No valid command found");
    }

    #[test]
    fn test_empty_input() {
        let mut app = create_app("".to_string());

        let result = app.command_line.split_command_bind_and_args();
        assert!(result.is_err());
        assert_eq!(result.err().unwrap(), "No valid command found");
    }
}
