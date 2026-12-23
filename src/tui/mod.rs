pub mod app;
mod cover;
mod events;
mod fx;
mod ime;
mod library;
mod logo;
mod motion;
mod playback;
mod resume;
mod search;
mod settings;
mod term;
pub mod theme;
mod ui;
#[cfg(windows)]
mod win_input;

pub use app::run_tui;
