//! Desktop GUI (port of `gui/main.go`, piece 12).

mod activation_cli;
mod app;
mod command_setup;
mod database;
#[cfg(target_os = "macos")]
mod link_darwin;
mod logs;
mod workbench;

fn main() {
    eprintln!(
        "vsm-gui {}: GUI port in progress",
        vsm_buildinfo::display_version()
    );
    std::process::exit(2);
}
