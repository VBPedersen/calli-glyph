pub use calliglyph::core::app::App;

use calliglyph::app_config::AppLaunchConfig;
use calliglyph::args::AppLaunchArgs;
use calliglyph::config::Config;
use clap::Parser;
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::terminal::LeaveAlternateScreen;
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen};
use ratatui_image::picker::Picker;
use std::{env, io};

fn main() -> color_eyre::Result<()> {
    env::set_var("RUST_BACKTRACE", "1"); //more verbose error codes

    let args = AppLaunchArgs::parse();
    let app_launch_config = AppLaunchConfig::from_args(args);

    enable_raw_mode().expect("Failed to enable raw mode");
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;

    color_eyre::install()?;
    let terminal = ratatui::init();
    let picker = Picker::from_query_stdio().ok(); // None -> halfblocks fallback in app
                                                  // Load config
    let config = Config::load();
    let mut app = App::new(config, app_launch_config?);
    app.image_picker = picker;

    let result = app.run(terminal);

    ratatui::restore();

    disable_raw_mode()?;
    execute!(stdout, LeaveAlternateScreen, DisableMouseCapture)?;

    result
}
