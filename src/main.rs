#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod grid;
mod input;
mod pty;
mod session;
mod view;

fn main() {
    pulse_ui::run("Terminal", app::App::new);
}
