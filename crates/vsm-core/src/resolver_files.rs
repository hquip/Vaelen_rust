//! Port of `internal/core/resolver_files.go` (piece 4).

use anyhow::{bail, Context, Result};
use regex::Regex;
use std::{
    borrow::Cow,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::LazyLock,
};

use crate::safety::open_root;

type VersionFile = (&'static str, fn(&str) -> &str);

pub fn project_version_checked(tool: &str, dir: &Path) -> Result<Option<(String, PathBuf)>> {
    let sources: &[VersionFile] = match tool {
        "node" => &[
            (".nvmrc", plain_ver),
            (".node-version", plain_ver),
            ("package.json", pkg_json_node),
        ],
        "python" => &[
            (".python-version", plain_ver),
            ("pyproject.toml", py_requires),
            ("runtime.txt", runtime_txt),
        ],
        "ruby" => &[(".ruby-version", plain_ver), ("Gemfile", gemfile_ruby)],
        "java" => &[(".java-version", plain_ver), (".sdkmanrc", sdkman_java)],
        "go" => &[(".go-version", plain_ver), ("go.mod", go_mod_ver)],
        "dotnet" => &[("global.json", |_| "")],
        _ => return Ok(None),
    };
    let root = match open_root(dir) {
        Ok(root) => root,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    for &(name, parse) in sources {
        let path = dir.join(name);
        let file = match root.open(name) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        const LIMIT: usize = 1 << 20;
        let mut data = Vec::new();
        file.take((LIMIT + 1) as u64).read_to_end(&mut data)?;
        if data.len() > LIMIT {
            bail!("project version file exceeds limit: {}", path.display());
        }
        let text = String::from_utf8_lossy(&data);
        let spec = if name == "global.json" {
            Cow::Owned(dotnet_sdk_version(&text).context("invalid global.json")?)
        } else {
            Cow::Borrowed(parse(&text))
        };
        if !spec.is_empty() {
            return Ok(Some((spec.into_owned(), path)));
        }
        if (name.ends_with("-version") || name == ".nvmrc") && !text.trim().is_empty() {
            bail!("unsupported version declaration in {}", path.display());
        }
    }
    Ok(None)
}

pub fn project_version(tool: &str, dir: &Path) -> Option<(String, PathBuf)> {
    project_version_checked(tool, dir).ok().flatten()
}

fn dotnet_sdk_version(text: &str) -> Result<String> {
    let document: Option<serde_json::Map<String, serde_json::Value>> = serde_json::from_str(text)?;
    Ok(document
        .as_ref()
        .and_then(|data| data.get("sdk"))
        .and_then(|sdk| sdk.get("version"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .into())
}

fn plain_ver(text: &str) -> &str {
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix('v').unwrap_or(line);
        let token = line.split([' ', '\t']).next().unwrap_or_default();
        return if token.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            token
        } else {
            ""
        };
    }
    ""
}

fn capture<'a>(regex: &Regex, text: &'a str) -> &'a str {
    regex
        .captures(text)
        .and_then(|m| m.get(1))
        .map_or("", |m| m.as_str())
}

fn go_mod_ver(text: &str) -> &str {
    static PATTERN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m-u)^\s*go\s+(\d+\.\d+(?:\.\d+)?)").unwrap());
    capture(&PATTERN, text)
}

fn pkg_json_node(text: &str) -> &str {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""engines"(?-u:\s)*:(?-u:\s)*\{[^}]*?"node"(?-u:\s)*:(?-u:\s)*"([^"]+)""#)
            .unwrap()
    });
    capture(&PATTERN, text).trim()
}

fn py_requires(text: &str) -> &str {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?m)^(?-u:\s)*requires-python(?-u:\s)*=(?-u:\s)*["']([^"']+)["']"#).unwrap()
    });
    capture(&PATTERN, text).trim()
}

fn runtime_txt(text: &str) -> &str {
    static PATTERN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i-u)python-?(\d+\.\d+(?:\.\d+)?)").unwrap());
    capture(&PATTERN, text)
}

fn gemfile_ruby(text: &str) -> &str {
    static PATTERN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?m)^(?-u:\s)*ruby(?-u:\s)+["']([^"']+)["']"#).unwrap());
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u)\d+(\.\d+){0,2}").unwrap());
    NUMBER
        .find(capture(&PATTERN, text))
        .map_or("", |m| m.as_str())
}

fn sdkman_java(text: &str) -> &str {
    static PATTERN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m-u)^\s*java\s*=\s*(\d+(?:\.\d+){0,2})").unwrap());
    capture(&PATTERN, text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn plain_ver() {
        for (input, want) in [
            ("v18.17.0\n", "18.17.0"),
            ("20\n", "20"),
            ("# comment\n3.12.1\n", "3.12.1"),
            ("lts/*\n", ""),
            ("  v16  \n", "16"),
        ] {
            assert_eq!(super::plain_ver(input), want);
        }
    }

    #[test]
    fn go_mod_ver() {
        assert_eq!(
            super::go_mod_ver("module x\n\ngo 1.22\n\nrequire ()\n"),
            "1.22"
        );
        assert_eq!(super::go_mod_ver("module x\ngo 1.26.1\n"), "1.26.1");
    }

    #[test]
    fn pkg_json_node() {
        assert_eq!(
            super::pkg_json_node(r#"{"name":"x","engines":{"node":">=18.0.0","npm":">=9"}}"#),
            ">=18.0.0"
        );
        assert_eq!(
            super::pkg_json_node(r#"{"dependencies":{"node":"^1.0"}}"#),
            ""
        );
    }

    #[test]
    fn py_requires() {
        assert_eq!(
            super::py_requires("[project]\nrequires-python = \">=3.10\"\n"),
            ">=3.10"
        );
    }

    #[test]
    fn gemfile_ruby() {
        assert_eq!(super::gemfile_ruby("source 'x'\nruby \"3.2.3\"\n"), "3.2.3");
    }

    #[test]
    fn project_version_integration() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::write(dir.join("go.mod"), "module x\ngo 1.21\n").unwrap();
        fs::write(dir.join(".nvmrc"), "18.17.0\n").unwrap();
        assert_eq!(
            project_version("go", dir),
            Some(("1.21".into(), dir.join("go.mod")))
        );
        assert_eq!(
            project_version("node", dir),
            Some(("18.17.0".into(), dir.join(".nvmrc")))
        );
        assert!(project_version("python", dir).is_none());
    }
}
