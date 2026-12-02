//! Port of `internal/buildinfo/version.go` (piece 1).

/// Release version; release builds override it with `VSM_VERSION` at compile time.
pub const VERSION: &str = match option_env!("VSM_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

pub fn display_version() -> String {
    if VERSION.starts_with('v') {
        VERSION.to_owned()
    } else {
        format!("v{VERSION}")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn display_version_has_single_v_prefix() {
        let v = super::display_version();
        assert!(v.starts_with('v') && !v.starts_with("vv"));
    }
}
