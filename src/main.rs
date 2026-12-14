//! The entry point of the application.
//!
//! The program is a **GUI subsystem** program: it lives in the tray and has
//! no window of its own, so a console window would only be in the way.
//! Without this attribute every start would flash a black console window
//! that then stays open for the whole lifetime of the app (and a second one
//! for the elevated copy, which the app starts on purpose).

// The self tests print to the console and are read by people in a terminal,
// so the test binary stays a console program.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod app;
mod capture;
mod image;
mod marks;
mod pick;
mod pipeline;
mod save;
mod selftest;
mod selftest_window;
#[cfg(test)]
mod tests;
mod ui;
mod win;

use anyhow::Result;

fn main() -> Result<()> {
    // A GUI program has no console of its own. When it is started from the
    // explorer the standard handles are not valid, and the diagnostics of
    // the program would be lost (or, on older Rust versions, panic).
    win::console::redirect_to_null();

    // The self tests run before anything else is initialised, so that they
    // can be used without a window and without the tray.
    if let Some(mode) = selftest::mode_from_args(std::env::args().skip(1)) {
        std::process::exit(selftest::run(mode));
    }

    app::run()
}
