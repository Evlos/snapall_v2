mod app;
mod capture;
mod image;
mod marks;
mod pipeline;
mod save;
mod ui;
mod win;

use anyhow::Result;

fn main() -> Result<()> {
    app::run()
}
