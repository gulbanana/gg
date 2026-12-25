//! GG-specific configuration, loaded on top of jj's standard config layers.
//!
//! All GG settings live under the `[gg]` table in jj config. Keys that don't
//! match a known GG setting are treated as jj overrides — for example,
//! `gg.user.name = "bar"` overrides `user.name` only within GG.
//!
//! Use [`read_config`] to load the merged configuration, and [`GGSettings`]
//! to access individual values with their defaults.

#[cfg(all(test, not(feature = "ts-rs")))]
pub mod tests;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, anyhow};
use jj_cli::config::{ConfigEnv, config_from_environment, default_config_layers};
use jj_cli::ui::Ui;
use jj_lib::{
    config::{ConfigGetError, ConfigLayer, ConfigNamePathBuf, ConfigSource, StackedConfig},
    dsl_util::{AliasDeclarationParser, AliasesMap},
    fileset::FilesetAliasesMap,
    revset::RevsetAliasesMap,
    settings::UserSettings,
    workspace::{DefaultWorkspaceLoaderFactory, WorkspaceLoaderFactory},
};

/// Typed accessors for GG's `[gg.*]` config keys.
///
/// Implemented on [`UserSettings`] so callers can read GG settings from the
/// same object used for jj settings. Each method falls back to a sensible
/// default when the key is absent. See `config/gg.toml` for the full list of
/// keys and their defaults.
pub trait GGSettings {
    fn query_log_page_size(&self) -> usize;
    fn query_large_repo_heuristic(&self) -> i64;
    fn query_auto_snapshot(&self) -> Option<bool>;
    fn ui_theme_override(&self) -> Option<String>;
    fn ui_mark_unpushed_bookmarks(&self) -> bool;
    fn ui_track_recent_workspaces(&self) -> bool;
    /// legacy: the list now lives in [`crate::state`], and this is only read to migrate it
    fn ui_recent_workspaces(&self) -> Vec<String>;
    fn web_default_port(&self) -> u16;
    fn web_client_timeout(&self) -> Duration;
    fn web_launch_browser(&self) -> bool;
    fn web_allowed_hosts(&self) -> Vec<String>;
    fn web_content_security_policy(&self) -> String;
}

impl GGSettings for UserSettings {
    fn query_log_page_size(&self) -> usize {
        self.get_int("gg.queries.log-page-size").unwrap_or(1000) as usize
    }

    fn query_large_repo_heuristic(&self) -> i64 {
        self.get_int("gg.queries.large-repo-heuristic")
            .unwrap_or(100000)
    }

    fn query_auto_snapshot(&self) -> Option<bool> {
        self.get_bool("gg.queries.auto-snapshot").ok()
    }

    fn ui_theme_override(&self) -> Option<String> {
        self.get_string("gg.ui.theme-override")
            .ok()
            .filter(|s| !s.is_empty())
    }

    fn ui_mark_unpushed_bookmarks(&self) -> bool {
        self.get_bool("gg.ui.mark-unpushed-bookmarks").unwrap_or(
            self.get_bool("gg.ui.mark-unpushed-branches")
                .unwrap_or(true),
        )
    }

    fn ui_track_recent_workspaces(&self) -> bool {
        self.get_bool("gg.ui.track-recent-workspaces")
            .unwrap_or(true)
    }

    fn ui_recent_workspaces(&self) -> Vec<String> {
        self.get_value("gg.ui.recent-workspaces")
            .ok()
            .and_then(|v| v.as_array().cloned())
            .map(|values| {
                values
                    .into_iter()
                    .filter_map(|value| value.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn web_default_port(&self) -> u16 {
        self.get_int("gg.web.default-port").unwrap_or(0) as u16
    }

    fn web_client_timeout(&self) -> Duration {
        self.get_string("gg.web.client-timeout")
            .ok()
            .and_then(|s| humantime::parse_duration(&s).ok())
            .unwrap_or(Duration::from_secs(600))
    }

    fn web_launch_browser(&self) -> bool {
        self.get_bool("gg.web.launch-browser").unwrap_or(true)
    }

    fn web_allowed_hosts(&self) -> Vec<String> {
        self.get("gg.web.allowed-hosts").unwrap_or_default()
    }

    fn web_content_security_policy(&self) -> String {
        self.get_string("gg.web.content-security-policy")
            .unwrap_or_else(|_| "frame-ancestors 'none'".to_owned())
    }
}

/// Native GG keys that have dynamic defaults and can't appear in gg.toml.
const EXTRA_NATIVE_KEYS: &[&str] = &[
    "queries.auto-snapshot",
    "ui.mark-unpushed-branches",
    "ui.recent-workspaces",
];

/// Collect all leaf key paths from gg.toml under `[gg]` to identify native GG settings.
fn native_keys() -> HashSet<String> {
    fn collect_leaves(table: &toml_edit::Table, prefix: &str, keys: &mut HashSet<String>) {
        for (key, item) in table.iter() {
            let path = if prefix.is_empty() {
                key.to_string()
            } else {
                format!("{prefix}.{key}")
            };
            if let Some(sub) = item.as_table() {
                collect_leaves(sub, &path, keys);
            } else {
                keys.insert(path);
            }
        }
    }

    let doc: toml_edit::DocumentMut = include_str!("../config/gg.toml")
        .parse()
        .expect("bundled gg.toml is valid TOML");
    let mut keys = HashSet::new();
    if let Some(gg) = doc.get("gg").and_then(|v| v.as_table()) {
        collect_leaves(gg, "", &mut keys);
    }
    for extra in EXTRA_NATIVE_KEYS {
        keys.insert(extra.to_string());
    }
    keys
}

/// Find the repo inside a workspace (for callers that need config before a workspace has been loaded).
pub fn resolve_repo_path(dir: Option<&Path>) -> Option<PathBuf> {
    let cwd = match dir {
        Some(dir) => dir.to_owned(),
        None => std::env::var_os("OWD") // set by AppImage
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())?,
    };

    let workspace_root = cwd.ancestors().find(|path| path.join(".jj").is_dir())?;

    DefaultWorkspaceLoaderFactory
        .create(workspace_root)
        .ok()
        .map(|loader| loader.repo_path().to_owned())
}

/// Load the merged jj + GG configuration.
///
/// Layers (low → high priority): jj defaults, bundled `gg.toml` defaults,
/// user config, and (when `repo_path` is `Some`) repo-level config. Any
/// non-native `gg.*` keys are extracted as jj overrides (see module docs).
///
/// Returns `(settings, revset_aliases, fileset_aliases)`.
pub fn read_config(
    repo_path: Option<&Path>,
) -> Result<(UserSettings, RevsetAliasesMap, FilesetAliasesMap)> {
    let mut layers = vec![];
    let mut config_env = ConfigEnv::from_environment();

    let default_layers = default_config_layers();
    let gg_layer = ConfigLayer::parse(ConfigSource::Default, include_str!("../config/gg.toml"))?;
    layers.extend(default_layers);
    layers.push(gg_layer);

    let mut raw_config = config_from_environment(layers);
    config_env.reload_user_config(&mut raw_config)?;
    if let Some(repo_path) = repo_path {
        config_env.reset_repo_path(repo_path);
        config_env
            .reload_repo_config(&Ui::null(), &mut raw_config)
            .map_err(|e| anyhow!("{e:?}"))?;
    }

    let mut config = config_env.resolve_config(&raw_config)?;
    let aliases_map = build_aliases_map(&config)?;
    let fileset_aliases_map = build_fileset_aliases_map(&config)?;

    if let Some(overrides) = extract_overrides(&config) {
        config.add_layer(overrides);
    }

    let workspace_settings = UserSettings::from_config_and_home_dir(
        config,
        config_env.home_dir().map(ToOwned::to_owned),
    )?;

    Ok((workspace_settings, aliases_map, fileset_aliases_map))
}

/// Scans all config layers for `gg.*` keys that aren't GG's own settings and
/// collects them into a high-priority layer with the `gg.` prefix stripped.
/// This lets users write `gg.user.name = "bar"` to override `user.name` only
/// within GG, without affecting the jj CLI.
fn extract_overrides(config: &StackedConfig) -> Option<ConfigLayer> {
    let gg_table_name = ConfigNamePathBuf::from_iter(["gg"]);
    let native_keys = native_keys();
    let mut doc = toml_edit::DocumentMut::new();
    let mut has_overrides = false;

    // iterate low→high priority so later layers naturally overwrite earlier ones
    for layer in config.layers() {
        let table = match layer.look_up_table(&gg_table_name) {
            Ok(Some(table)) => table,
            _ => continue,
        };
        collect_override_entries(
            table,
            &mut String::new(),
            &native_keys,
            &mut doc,
            &mut has_overrides,
        );
    }

    has_overrides.then(|| ConfigLayer::with_data(ConfigSource::CommandArg, doc))
}

/// Recursively walk a table under `gg`, classifying each leaf as native or override.
fn collect_override_entries(
    table: &dyn toml_edit::TableLike,
    prefix: &mut String,
    native_keys: &HashSet<String>,
    doc: &mut toml_edit::DocumentMut,
    has_overrides: &mut bool,
) {
    for (key, item) in table.iter() {
        let path_start = prefix.len();
        if !prefix.is_empty() {
            prefix.push('.');
        }
        prefix.push_str(key);

        if let Some(sub) = item.as_table() {
            collect_override_entries(sub, prefix, native_keys, doc, has_overrides);
        } else if !is_native_key(prefix, native_keys) {
            set_in_doc(doc, prefix, item);
            *has_overrides = true;
        }

        prefix.truncate(path_start);
    }
}

/// Returns true if a key path (relative to `gg.`) is a native GG setting.
fn is_native_key(path: &str, native_keys: &HashSet<String>) -> bool {
    path.starts_with("presets.") || native_keys.contains(path)
}

/// Ensure parent tables exist in the override doc and set the leaf value.
fn set_in_doc(doc: &mut toml_edit::DocumentMut, path: &str, item: &toml_edit::Item) {
    let parts: Vec<&str> = path.split('.').collect();
    let (parents, leaf) = parts.split_at(parts.len() - 1);
    let mut table = doc.as_table_mut();
    for &part in parents {
        if !table.contains_key(part) {
            table.insert(part, toml_edit::Item::Table(toml_edit::Table::new()));
        }
        table = table[part]
            .as_table_mut()
            .expect("parent path should be a table");
    }
    table.insert(leaf[0], item.clone());
}

pub fn read_log_revset(settings: &UserSettings, aliases_map: &RevsetAliasesMap) -> String {
    let log_revset = settings.get_string("revsets.log").unwrap_or_default();
    if log_revset.trim() == "builtin_log()"
        && let Some((_, _, definition, _)) = aliases_map.get_function("builtin_log", 0)
    {
        return definition.clone();
    }
    log_revset
}

/// The presets from `[gg.presets]`, or built-in ones if none are configured. Presets saved from
/// the UI are layered over these by [`crate::state::read_presets`].
pub fn read_preset_choices(stacked_config: &StackedConfig) -> HashMap<String, String> {
    let choices = read_configured_presets(stacked_config);
    if !choices.is_empty() {
        return choices;
    }

    HashMap::from([
        (
            "tracked-bookmarks".to_string(),
            "@ | ancestors(bookmarks(), 5)".to_string(),
        ),
        (
            "remote-bookmarks".to_string(),
            "@ | ancestors(remote_bookmarks(), 5)".to_string(),
        ),
        ("all-revisions".to_string(), "all()".to_string()),
    ])
}

fn read_configured_presets(stacked_config: &StackedConfig) -> HashMap<String, String> {
    let table_name = ConfigNamePathBuf::from_iter(["gg", "presets"]);
    let mut choices = HashMap::new();

    for layer in stacked_config.layers() {
        let table = match layer.look_up_table(&table_name) {
            Ok(Some(table)) => table,
            Ok(None) => continue,
            Err(_) => continue,
        };
        for (key, item) in table.iter() {
            if let Some(value) = item.as_str() {
                choices.insert(key.to_string(), value.to_string());
            }
        }
    }
    choices
}

fn build_aliases_map(stacked_config: &StackedConfig) -> Result<RevsetAliasesMap> {
    let table_name = ConfigNamePathBuf::from_iter(["revset-aliases"]);
    build_generic_aliases_map(stacked_config, &table_name)
}

pub fn build_fileset_aliases_map(stacked_config: &StackedConfig) -> Result<FilesetAliasesMap> {
    let table_name = ConfigNamePathBuf::from_iter(["fileset-aliases"]);
    build_generic_aliases_map(stacked_config, &table_name)
}

/// Like jj-cli's `load_aliases_map`, but with errors instead of warnings as we have no console.
fn build_generic_aliases_map<P>(
    stacked_config: &StackedConfig,
    table_name: &ConfigNamePathBuf,
) -> Result<AliasesMap<P, String>>
where
    P: AliasDeclarationParser + Default,
    P::Error: std::fmt::Display,
{
    let mut aliases_map = AliasesMap::new();
    // Load from all config layers in order. 'f(x)' in default layer should be overridden by 'f(a)' in user.
    for layer in stacked_config.layers() {
        let table = match layer.look_up_table(table_name) {
            Ok(Some(table)) => table,
            Ok(None) => continue,
            Err(item) => {
                return Err(ConfigGetError::Type {
                    name: table_name.to_string(),
                    error: format!("Expected a table, but is {}", item.type_name()).into(),
                    source_path: layer.path.clone(),
                }
                .into());
            }
        };
        for (decl, item) in table.iter() {
            // an alias is either a bare definition string or a table carrying a `definition` plus optional `doc`
            let (definition, doc) = match item.as_table_like() {
                Some(t) => (
                    t.get("definition").and_then(|i| i.as_str()),
                    t.get("doc").and_then(|i| i.as_str()).map(str::to_owned),
                ),
                None => (item.as_str(), None),
            };
            let r = definition
                .ok_or_else(|| {
                    format!(
                        "Expected a string or a table with a `definition` string key, but is {}",
                        item.type_name()
                    )
                })
                .and_then(|v| {
                    aliases_map
                        .insert(decl, v, doc)
                        .map_err(|e: P::Error| e.to_string())
                });
            if let Err(s) = r {
                return Err(anyhow!("Failed to load `{table_name}.{decl}`: {s}"));
            }
        }
    }
    Ok(aliases_map)
}
