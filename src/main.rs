mod app;
mod capture;
mod image;
mod marks;
mod pick;
mod pipeline;
mod save;
#[cfg(test)]
mod tests;
mod ui;
mod win;

use anyhow::Result;

fn main() -> Result<()> {
    app::run()
}
