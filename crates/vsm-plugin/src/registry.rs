//! Port of `internal/plugin/registry.go` (piece 3).

use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock, RwLock},
};

use crate::{
    aptos::AptosPlugin,
    bun::BunPlugin,
    deno::DenoPlugin,
    dotnet::DotnetPlugin,
    golang::GolangPlugin,
    java::JavaPlugin,
    language_sources::{NimSdk, ReleaseLanguage},
    manifest::{load_external_tools, parse_manifest_data, BUILTIN_MANIFESTS},
    node::NodePlugin,
    official_sdks::OfficialSdk,
    python::PythonPlugin,
    util::vsm_home,
    zig::ZigPlugin,
    Plugin,
};

pub(crate) type PluginMap = BTreeMap<String, Arc<dyn Plugin>>;

pub(crate) struct Registry {
    builtins: PluginMap,
    external: RwLock<PluginMap>,
}

static REGISTRY: LazyLock<Registry> = LazyLock::new(|| Registry::new(vsm_home().as_deref()));

impl Registry {
    pub(crate) fn new(home: Option<&std::path::Path>) -> Self {
        let mut builtins = PluginMap::new();
        for (_, raw) in BUILTIN_MANIFESTS {
            match parse_manifest_data(raw.as_bytes()) {
                Ok(plugins) => {
                    for p in plugins {
                        builtins.insert(p.name().into(), Arc::new(p));
                    }
                }
                Err(err) => eprintln!("vsm: skipping invalid manifest: {err}"),
            }
        }
        let native: Vec<Arc<dyn Plugin>> = vec![
            Arc::new(AptosPlugin),
            Arc::new(BunPlugin),
            Arc::new(DenoPlugin),
            Arc::new(DotnetPlugin),
            Arc::new(GolangPlugin),
            Arc::new(JavaPlugin),
            Arc::new(NodePlugin),
            Arc::new(PythonPlugin::default()),
            Arc::new(ZigPlugin),
            Arc::new(NimSdk),
            Arc::new(ReleaseLanguage::Godot),
            Arc::new(ReleaseLanguage::Vyper),
            Arc::new(OfficialSdk::Dart),
            Arc::new(OfficialSdk::Julia),
            Arc::new(OfficialSdk::Flutter),
        ];
        for plugin in native {
            builtins.entry(plugin.name().into()).or_insert(plugin);
        }
        let external = load_external_tools(home).unwrap_or_else(|err| {
            eprintln!("vsm: external tools: {err:#}");
            PluginMap::new()
        });
        Registry {
            builtins,
            external: RwLock::new(external),
        }
    }

    pub(crate) fn reload(&self, home: Option<&std::path::Path>) -> anyhow::Result<()> {
        let next = load_external_tools(home)?;
        *self.external.write().unwrap() = next;
        Ok(())
    }

    pub(crate) fn get(&self, name: &str) -> Option<Arc<dyn Plugin>> {
        self.external
            .read()
            .unwrap()
            .get(name)
            .or_else(|| self.builtins.get(name))
            .cloned()
    }

    pub(crate) fn with_plugins<T>(
        &self,
        f: impl FnOnce(BTreeMap<&str, &Arc<dyn Plugin>>) -> T,
    ) -> T {
        let external = self.external.read().unwrap();
        let plugins = self
            .builtins
            .iter()
            .chain(external.iter())
            .map(|(name, p)| (name.as_str(), p))
            .collect();
        f(plugins)
    }
}

pub(crate) fn active_registry() -> &'static Registry {
    &REGISTRY
}

pub fn get(name: &str) -> Option<Arc<dyn Plugin>> {
    REGISTRY.get(name)
}

pub fn is_service_tool(name: &str) -> bool {
    get(name).is_some_and(|p| p.manifest().is_some_and(|m| m.service))
}

pub fn names() -> Vec<String> {
    REGISTRY.with_plugins(|plugins| plugins.into_keys().map(str::to_owned).collect())
}

pub(crate) fn command_names(name: &str, plugin: &dyn Plugin) -> Vec<String> {
    let aliases: &[&str] = match name {
        "python" => &["python", "python3"],
        "dotnet" => &["dotnet"],
        "flutter" => &["flutter"],
        "maven" => &["mvn"],
        "vlang" => &["v"],
        "kotlin" => &["kotlin", "kotlinc"],
        "ruby" => &["ruby"],
        "rust" => &["rustc"],
        "haskell" => &["ghc", "ghci"],
        "r" => &["R", "Rscript"],
        "vala" => &["valac"],
        #[cfg(target_os = "macos")]
        "godot" => &["godot", "Godot"],
        #[cfg(windows)]
        "godot" => &["godot", "godot_console"],
        #[cfg(not(any(windows, target_os = "macos")))]
        "godot" => &["godot"],
        _ => {
            return plugin
                .manifest()
                .filter(|m| !m.commands.is_empty())
                .map_or_else(|| vec![name.to_owned()], |m| m.commands.clone())
        }
    };
    aliases.iter().map(|alias| (*alias).to_owned()).collect()
}

pub fn detect_commands() -> BTreeMap<String, Vec<String>> {
    REGISTRY.with_plugins(|plugins| {
        plugins
            .into_iter()
            .map(|(name, p)| (name.to_owned(), command_names(name, p.as_ref())))
            .collect()
    })
}

pub fn probe_commands() -> BTreeMap<String, Vec<String>> {
    REGISTRY.with_plugins(|plugins| {
        plugins
            .into_iter()
            .filter_map(|(name, p)| {
                if let Some(m) = p.manifest() {
                    if m.version_manual {
                        return None;
                    }
                    if !m.detect_commands.is_empty() {
                        return Some((name.to_owned(), m.detect_commands.clone()));
                    }
                }
                Some((name.to_owned(), command_names(name, p.as_ref())))
            })
            .collect()
    })
}

pub fn shim_commands(tool: &str) -> Vec<String> {
    let mut commands = get(tool).map_or_else(Vec::new, |p| command_names(tool, p.as_ref()));
    if tool == "python" {
        commands.extend(["pip".into(), "pip3".into()]);
    }
    commands
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github_backend::{catalog_for, definition_id};
    use std::{fs, path::Path, thread};
    use tempfile::TempDir;

    fn registry_fixture() -> (Registry, TempDir) {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("plugins")).unwrap();
        (Registry::new(Some(home.path())), home)
    }
    fn write_manifest_fixture(dir: &Path, file: &str, name: &str, command: &str) {
        fs::write(
            dir.join(file),
            serde_json::json!({"name": name, "commands": [command]}).to_string(),
        )
        .unwrap();
    }
    #[test]
    fn reload_removes_deleted_tools_and_restores_builtin() {
        let (registry, home) = registry_fixture();
        let baseline = definition_id(registry.get("go").unwrap().as_ref());
        let file = home.path().join("plugins/tools.json");
        fs::write(&file, r#"[{"name":"audit_reload","commands":["audit"]},{"name":"go","commands":["customgo"]}]"#).unwrap();
        registry.reload(Some(home.path())).unwrap();
        assert!(registry.get("audit_reload").is_some());
        assert_ne!(
            definition_id(registry.get("go").unwrap().as_ref()),
            baseline
        );
        fs::remove_file(&file).unwrap();
        registry.reload(Some(home.path())).unwrap();
        assert!(registry.get("audit_reload").is_none());
        assert_eq!(
            definition_id(registry.get("go").unwrap().as_ref()),
            baseline
        );
    }
    #[test]
    fn reload_invalid_document_preserves_complete_previous_set() {
        let (registry, home) = registry_fixture();
        let dir = home.path().join("plugins");
        write_manifest_fixture(&dir, "a.json", "audit_a", "first");
        write_manifest_fixture(&dir, "b.json", "audit_b", "second");
        registry.reload(Some(home.path())).unwrap();
        write_manifest_fixture(&dir, "a.json", "audit_new", "third");
        fs::write(dir.join("b.json"), "{").unwrap();
        let err = registry.reload(Some(home.path())).unwrap_err();
        assert!(err.to_string().contains("b.json"));
        assert!(registry.get("audit_a").is_some());
        assert!(registry.get("audit_b").is_some());
        assert!(registry.get("audit_new").is_none());
        write_manifest_fixture(&dir, "b.json", "audit_new", "fourth");
        assert!(registry
            .reload(Some(home.path()))
            .unwrap_err()
            .to_string()
            .contains("duplicate external plugin audit_new"));
        assert!(registry.get("audit_a").is_some() && registry.get("audit_b").is_some());
    }
    #[test]
    fn reload_concurrent_readers_see_whole_name_sets() {
        let (registry, home) = registry_fixture();
        let file = home.path().join("plugins/tools.json");
        let pair = r#"[{"name":"audit_pair_a"},{"name":"audit_pair_b"}]"#;
        fs::write(&file, pair).unwrap();
        thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| {
                    for _ in 0..100 {
                        registry.with_plugins(|names| {
                            assert_eq!(
                                names.contains_key("audit_pair_a"),
                                names.contains_key("audit_pair_b")
                            );
                            for (name, p) in names {
                                let _ = command_names(name, p.as_ref());
                            }
                        });
                        assert_ne!(catalog_for(&registry, "audit_pair").len(), 1);
                        let _ = registry.get("audit_pair_a");
                    }
                });
            }
            for i in 0..20 {
                if i % 2 == 0 {
                    fs::remove_file(&file).unwrap();
                } else {
                    fs::write(&file, pair).unwrap();
                }
                registry.reload(Some(home.path())).unwrap();
            }
        });
    }
}
