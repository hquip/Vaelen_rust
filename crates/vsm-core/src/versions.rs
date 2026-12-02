//! Port of `internal/core/versions.go` (piece 4).

use std::cmp::Ordering;

pub(crate) fn version_base(version: &str) -> &str {
    let version = version.strip_prefix('v').unwrap_or(version);
    version.split_once('+').map_or(version, |(base, _)| base)
}

pub(crate) fn split_version(version: &str) -> (Vec<&str>, Vec<&str>) {
    let version = version_base(version);
    if let Some((base, prerelease)) = version.split_once('-') {
        return (base.split('.').collect(), prerelease.split('.').collect());
    }
    let mut release: Vec<_> = version.split('.').collect();
    let last = release
        .last_mut()
        .expect("split has at least one component");
    let index = last.bytes().take_while(u8::is_ascii_digit).count();
    let (number, suffix) = last.split_at(index);
    *last = number;
    if suffix.is_empty() {
        return (release, Vec::new());
    }
    for label in ["alpha", "beta", "rc", "a", "b"] {
        if let Some(counter) = suffix.strip_prefix(label).filter(|s| is_decimal(s)) {
            return (release, vec![label, counter]);
        }
    }
    (release, vec![suffix])
}

fn is_decimal(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|c| c.is_ascii_digit())
}

fn compare_decimal(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

pub(crate) fn compare_release(a: &[&str], b: &[&str]) -> Ordering {
    (0..a.len().max(b.len()))
        .map(|i| {
            compare_decimal(
                a.get(i).copied().unwrap_or(""),
                b.get(i).copied().unwrap_or(""),
            )
        })
        .find(|order| !order.is_eq())
        .unwrap_or(Ordering::Equal)
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let (ar, ap) = split_version(a);
    let (br, bp) = split_version(b);
    compare_release(&ar, &br)
        .then_with(|| ap.is_empty().cmp(&bp.is_empty()))
        .then_with(|| {
            ap.iter()
                .zip(&bp)
                .map(|(a, b)| match (is_decimal(a), is_decimal(b)) {
                    (true, true) => compare_decimal(a, b),
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (false, false) => a.cmp(b),
                })
                .find(|order| !order.is_eq())
                .unwrap_or_else(|| ap.len().cmp(&bp.len()))
        })
}

#[cfg(test)]
mod tests {
    #[test]
    fn compare_versions() {
        for (a, b, want) in [
            ("1.22.0", "1.21.5", 1),
            ("1.21.5", "1.22.0", -1),
            ("1.22.0", "1.22.0", 0),
            ("1.22", "1.22.0", 0),
            ("20.11.1", "20.9.0", 1),
            ("1.8.0", "11.0.2", -1),
            ("0-rc1", "0", -1),
            ("1.2.3-rc.1", "1.2.3", -1),
            ("1.2.3", "1.2.3-rc.1", 1),
            ("1.2.3-rc.2", "1.2.3-rc.10", -1),
            ("1.2.3-1", "1.2.3-alpha", -1),
            ("1.2.3-alpha", "1.2.3-alpha.1", -1),
            ("1.2.3+build.1", "1.2.3+build.99", 0),
            ("1.26rc2", "1.26rc10", -1),
            ("1.26beta2", "1.26rc1", -1),
            ("1.26rc10", "1.26.0", -1),
            ("v1.2.3", "1.2.3", 0),
            (
                "1.2.99999999999999999999999",
                "1.2.100000000000000000000000",
                -1,
            ),
        ] {
            assert_eq!(super::compare_versions(a, b) as i32, want, "{a} vs. {b}");
        }
    }
}
