//! Port of `internal/cli/app.go` (piece 11). Entry point `run` is a cross-crate contract.

/// Runs one CLI invocation and returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("version" | "-v" | "--version") => {
            println!("vsm {}", vsm_buildinfo::display_version());
            0
        }
        _ => {
            eprintln!(
                "vsm {}: Rust port in progress; see https://github.com/hquip/Vaelen_rust",
                vsm_buildinfo::display_version()
            );
            2
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_exits_zero() {
        assert_eq!(super::run(&["--version".to_string()]), 0);
    }
}
