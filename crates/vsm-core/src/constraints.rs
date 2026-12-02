//! Port of `internal/core/constraints.go` (piece 4).

use regex::Regex;
use std::sync::LazyLock;

use crate::resolver::version_has_prefix;
use crate::versions::{compare_release, compare_versions, split_version};

static CONSTRAINT_PART: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(>=|<=|>|<|=|\^|~)?[\t\n\x0C\r ]*(v?[0-9]+(?:\.(?:[0-9]+|[xX*]))*(?:[-+][0-9A-Za-z.-]+)?|\*)")
        .expect("valid version constraint pattern")
});

pub fn version_matches(spec: &str, candidate: &str) -> bool {
    let spec = spec.trim();
    for vendor in ["temurin-", "zulu-"] {
        if let Some(spec) = spec.strip_prefix(vendor) {
            return candidate
                .strip_prefix(vendor)
                .is_some_and(|candidate| version_matches(spec, candidate));
        }
    }
    let (release, prerelease) = split_version(candidate);
    if matches!(spec, "" | "latest" | "*") {
        return prerelease.is_empty();
    }
    if spec == candidate {
        return true;
    }
    spec.split("||").any(|alternative| {
        let mut rest = alternative.trim();
        let mut matched = true;
        let mut allow_prerelease = prerelease.is_empty();
        let mut count = 0;
        loop {
            rest = rest.trim_start_matches([' ', ',', '\t']);
            if rest.is_empty() {
                break;
            }
            let Some(parts) = CONSTRAINT_PART.captures(rest) else {
                return false;
            };
            let op = parts.get(1).map_or("", |m| m.as_str());
            let want = &parts[2];
            let want = want.strip_prefix('v').unwrap_or(want);
            let (want_release, want_prerelease) = split_version(want);
            if want.contains('-')
                && !want_prerelease.is_empty()
                && compare_release(&release, &want_release).is_eq()
            {
                allow_prerelease = true;
            }
            count += 1;
            matched &= match_constraint_part(op, want, candidate);
            rest = &rest[parts.get(0).expect("full match").end()..];
        }
        matched && count > 0 && allow_prerelease
    })
}

fn match_constraint_part(op: &str, want: &str, have: &str) -> bool {
    if want == "*" {
        return matches!(op, "" | "=");
    }
    if want.contains(['x', 'X', '*']) {
        return matches!(op, "" | "=")
            && version_has_prefix(
                have,
                &want
                    .split('.')
                    .take_while(|part| !matches!(*part, "x" | "X" | "*"))
                    .collect::<Vec<_>>()
                    .join("."),
            );
    }
    let cmp = compare_versions(have, want);
    match op {
        "" => version_has_prefix(have, want),
        "=" => cmp.is_eq(),
        ">=" => cmp.is_ge(),
        "<=" => cmp.is_le(),
        ">" => cmp.is_gt(),
        "<" => cmp.is_lt(),
        "^" | "~" if cmp.is_ge() => {
            let mut numbers = [0isize; 3];
            let parts: Vec<_> = want.split('.').collect();
            for (number, part) in numbers.iter_mut().zip(&parts) {
                for digit in part.bytes().take_while(u8::is_ascii_digit) {
                    *number = number
                        .wrapping_mul(10)
                        .wrapping_add(isize::from(digit - b'0'));
                }
            }
            let mut index = usize::from(op == "~" && parts.len() > 1);
            if op == "^" {
                while index < 2 && index < parts.len() - 1 && numbers[index] == 0 {
                    index += 1;
                }
            }
            numbers[index] = numbers[index].wrapping_add(1);
            numbers[index + 1..].fill(0);
            let [major, minor, patch] = numbers;
            compare_versions(have, &format!("{major}.{minor}.{patch}")).is_lt()
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolver::best_match;

    #[test]
    fn version_constraint_boundaries() {
        for (spec, version, want) in [
            ("<20", "20.11.1", false),
            ("<20", "19.9.0", true),
            (">=3.10,<3.12", "3.11.9", true),
            (">=3.10,<3.12", "3.12.0", false),
            ("^20.1.0", "20.9.0", true),
            ("^20.1.0", "21.0.0", false),
            ("~1.2.3", "1.3.0", false),
            ("20.x", "20.11.0", true),
            ("18 || >=20 <21", "20.3.0", true),
            ("18 || >=20 <21", "19.0.0", false),
            ("evil20", "20.0.0", false),
            ("^1.2.3", "1.2.3-rc.1", false),
            ("latest", "1.3.0-beta.1", false),
            ("1.2", "1.2.4-rc.1", false),
            ("*", "1.2.3-rc.1", false),
            ("1.x", "1.0.0-rc.1", false),
            (">=0 *", "0.0.0-alpha", false),
            (">=1.2.3-rc.1 <2", "1.2.3-rc.2", true),
            (">=1.2.3-rc.1 <2", "1.3.0-rc.1", false),
            ("^1.2.3-rc.1", "1.2.3", true),
            ("1.2.3-rc.1", "1.2.3-rc.1", true),
            ("1.2.3", "1.2.3+build.4", true),
        ] {
            assert_eq!(version_matches(spec, version), want, "{spec} vs. {version}");
        }
    }

    #[test]
    fn best_match_requires_explicit_prereleases() {
        for spec in ["latest", "", "*", "1", "^1.2.3"] {
            assert_eq!(best_match(spec, &["1.3.0-rc.1", "1.2.4", "1.2.3"]), "1.2.4");
            assert_eq!(best_match(spec, &["1.3.0-rc.1"]), "");
        }
        assert_eq!(
            best_match("1.3.0-rc.1", &["1.3.0-rc.1", "1.2.4"]),
            "1.3.0-rc.1"
        );
    }
}
