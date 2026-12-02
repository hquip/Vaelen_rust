//! `vsm` CLI entry point (port of `main.go`).

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(vsm_cli::app::run(&args));
}
