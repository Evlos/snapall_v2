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
    // The self tests run before anything else is initialised, so that they
    // can be used without a window and without the tray.
    if let Some(mode) = selftest::mode_from_args(std::env::args().skip(1)) {
        std::process::exit(selftest::run(mode));
    }

    app::run()
}
