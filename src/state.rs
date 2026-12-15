//! Data updated by GG rather than users. Store in $XDG_STATE_HOME or %LOCALAPPDATA%.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use etcetera::BaseStrategy;
use jj_lib::file_util;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tempfile::NamedTempFile;

use crate::config::{GGSettings, read_config};

const RECENT_WORKSPACES_FILE: &str = "recent-workspaces.json";
const MAX_RECENT_WORKSPACES: usize = 10;
const PRESETS_FILE: &str = "presets.json";

pub fn state_dir() -> Option<PathBuf> {
    let strategy = etcetera::choose_base_strategy().ok()?;
    let base = strategy.state_dir().unwrap_or_else(|| strategy.cache_dir());
    Some(base.join("gg"))
}

/// `Ok(None)` if the file doesn't exist yet.
fn load_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("invalid {}", path.display())),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("failed to read {}", path.display())),
    }
}

fn save_json<T: Serialize + ?Sized>(dir: &Path, file_name: &str, value: &T) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;

    // written via a temp file so that a concurrent reader never sees a partial file
    let mut temp_file = NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut temp_file, value)?;
    let path = dir.join(file_name);
    file_util::persist_temp_file(temp_file, &path)
        .with_context(|| format!("failed to write {}", path.display()))?;
    Ok(())
}

/************************************
 * recent workspaces                *
 ************************************/

pub fn read_recent_workspaces() -> Vec<String> {
    match state_dir() {
        Some(dir) => read_recent_workspaces_from(&dir, legacy_recent_workspaces),
        None => legacy_recent_workspaces(),
    }
}

pub fn write_recent_workspaces(recent: &[String]) -> Result<()> {
    let dir = state_dir().ok_or_else(|| anyhow!("no state directory available"))?;
    write_recent_workspaces_to(&dir, recent)
}

// gg used to keep this list in user config - it's carried over until the first save
fn legacy_recent_workspaces() -> Vec<String> {
    read_config(None)
        .map(|(settings, _, _)| settings.ui_recent_workspaces())
        .unwrap_or_default()
}

/// Moves `workspace_path` to the front; keeps the list bounded.
pub fn push_recent_workspace(recent: &mut Vec<String>, workspace_path: &str) {
    recent.retain(|x| x != workspace_path);
    recent.insert(0, workspace_path.to_owned());
    recent.truncate(MAX_RECENT_WORKSPACES);
}

fn read_recent_workspaces_from(dir: &Path, legacy: impl FnOnce() -> Vec<String>) -> Vec<String> {
    let mut recent = match load_json(&dir.join(RECENT_WORKSPACES_FILE)) {
        Ok(Some(recent)) => recent,
        Ok(None) => legacy(),
        Err(err) => {
            log::warn!("Ignoring {err:#}");
            vec![]
        }
    };
    recent.truncate(MAX_RECENT_WORKSPACES);
    recent
}

fn write_recent_workspaces_to(dir: &Path, recent: &[String]) -> Result<()> {
    save_json(dir, RECENT_WORKSPACES_FILE, recent)
}

/************************************
 * log pane presets                 *
 ************************************/

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PresetScope {
    User,
    Repo,
}

/// A `None` value hides a preset inherited from a lower layer.
type PresetLayer = BTreeMap<String, Option<String>>;

/// Presets saved from the log pane, layered over `[gg.presets]` from config: first the user
/// layer, then the current repo's.
#[derive(Default, Serialize, Deserialize)]
struct PresetsFile {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    user: PresetLayer,
    /// keyed by the repo's canonical `.jj/repo` path
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    repos: BTreeMap<String, PresetLayer>,
}

fn apply_layer(presets: &mut HashMap<String, String>, layer: &PresetLayer) {
    for (name, value) in layer {
        match value {
            Some(value) => presets.insert(name.clone(), value.clone()),
            None => presets.remove(name),
        };
    }
}

// workspaces share their repo's directory, so they share its presets too
fn repo_key(repo_path: &Path) -> String {
    dunce::canonicalize(repo_path)
        .unwrap_or_else(|_| repo_path.to_owned())
        .to_string_lossy()
        .into_owned()
}

/// Layers saved presets over `base`, the presets from config.
pub fn read_presets(
    dir: Option<&Path>,
    repo_path: &Path,
    mut base: HashMap<String, String>,
) -> HashMap<String, String> {
    let Some(dir) = dir else {
        return base;
    };
    let file: PresetsFile = match load_json(&dir.join(PRESETS_FILE)) {
        Ok(file) => file.unwrap_or_default(),
        Err(err) => {
            log::warn!("Ignoring {err:#}");
            return base;
        }
    };

    apply_layer(&mut base, &file.user);
    if let Some(layer) = file.repos.get(&repo_key(repo_path)) {
        apply_layer(&mut base, layer);
    }
    base
}

/// Saves the preset `name`, or deletes it if `value` is `None`. Only that key of the `scope`
/// layer changes, so nothing inherited from other layers gets copied into it.
pub fn write_preset(
    dir: &Path,
    repo_path: &Path,
    base: HashMap<String, String>,
    scope: PresetScope,
    name: &str,
    value: Option<String>,
) -> Result<()> {
    // an unreadable file is an error rather than empty, because overwriting it would lose presets
    let mut file: PresetsFile = load_json(&dir.join(PRESETS_FILE))?.unwrap_or_default();

    let mut inherited = base;
    let layer = match scope {
        PresetScope::User => &mut file.user,
        PresetScope::Repo => {
            apply_layer(&mut inherited, &file.user);
            file.repos.entry(repo_key(repo_path)).or_default()
        }
    };

    match value {
        Some(value) => {
            layer.insert(name.to_owned(), Some(value));
        }
        // a tombstone is only needed if something below would still provide the name
        None if inherited.contains_key(name) => {
            layer.insert(name.to_owned(), None);
        }
        None => {
            layer.remove(name);
        }
    }

    file.repos.retain(|_, layer| !layer.is_empty());
    save_json(dir, PRESETS_FILE, &file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::{TempDir, tempdir};

    fn no_legacy() -> Vec<String> {
        vec![]
    }

    #[test]
    fn missing_file_falls_back_to_legacy() {
        let dir = tempdir().unwrap();
        let recent = read_recent_workspaces_from(dir.path(), || vec!["/legacy".to_owned()]);
        assert_eq!(recent, vec!["/legacy"]);
    }

    #[test]
    fn saved_file_takes_precedence_over_legacy() {
        let dir = tempdir().unwrap();
        write_recent_workspaces_to(dir.path(), &[]).unwrap();
        let recent = read_recent_workspaces_from(dir.path(), || vec!["/legacy".to_owned()]);
        assert!(recent.is_empty());
    }

    #[test]
    fn round_trip_creates_directory() {
        let dir = tempdir().unwrap();
        let state = dir.path().join("nested").join("gg");
        let paths = vec!["/one".to_owned(), "/two".to_owned()];
        write_recent_workspaces_to(&state, &paths).unwrap();
        assert_eq!(read_recent_workspaces_from(&state, no_legacy), paths);
    }

    #[test]
    fn invalid_file_reads_as_empty() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join(RECENT_WORKSPACES_FILE), "not json").unwrap();
        assert!(read_recent_workspaces_from(dir.path(), || vec!["/legacy".to_owned()]).is_empty());
    }

    #[test]
    fn push_moves_to_front_and_truncates() {
        let mut recent: Vec<String> = (0..MAX_RECENT_WORKSPACES)
            .map(|i| format!("/{i}"))
            .collect();
        push_recent_workspace(&mut recent, "/5");
        assert_eq!(recent[0], "/5");
        assert_eq!(recent.len(), MAX_RECENT_WORKSPACES);
        assert_eq!(recent.iter().filter(|p| *p == "/5").count(), 1);

        push_recent_workspace(&mut recent, "/new");
        assert_eq!(recent[0], "/new");
        assert_eq!(recent.len(), MAX_RECENT_WORKSPACES);
    }

    struct PresetFixture {
        root: TempDir,
    }

    impl PresetFixture {
        fn new() -> Self {
            let root = tempdir().unwrap();
            fs::create_dir_all(root.path().join("one")).unwrap();
            fs::create_dir_all(root.path().join("two")).unwrap();
            PresetFixture { root }
        }

        fn state(&self) -> PathBuf {
            self.root.path().join("state")
        }

        fn repo(&self, name: &str) -> PathBuf {
            self.root.path().join(name)
        }

        fn write(&self, repo: &str, scope: PresetScope, name: &str, value: Option<&str>) {
            write_preset(
                &self.state(),
                &self.repo(repo),
                base(),
                scope,
                name,
                value.map(str::to_owned),
            )
            .unwrap();
        }

        fn read(&self, repo: &str) -> HashMap<String, String> {
            read_presets(Some(&self.state()), &self.repo(repo), base())
        }

        fn file(&self) -> serde_json::Value {
            serde_json::from_slice(&fs::read(self.state().join(PRESETS_FILE)).unwrap()).unwrap()
        }
    }

    fn base() -> HashMap<String, String> {
        HashMap::from([("from-config".to_owned(), "trunk()".to_owned())])
    }

    #[test]
    fn missing_presets_file_reads_as_base() {
        let fixture = PresetFixture::new();
        assert_eq!(fixture.read("one"), base());
        assert_eq!(read_presets(None, &fixture.repo("one"), base()), base());
    }

    #[test]
    fn save_writes_only_the_new_key() {
        let fixture = PresetFixture::new();
        fixture.write("one", PresetScope::Repo, "mine", Some("@"));

        let presets = fixture.read("one");
        assert_eq!(presets.get("mine").map(String::as_str), Some("@"));
        assert_eq!(
            presets.get("from-config").map(String::as_str),
            Some("trunk()")
        );

        let file = fixture.file();
        let layers = file["repos"].as_object().unwrap();
        assert_eq!(layers.len(), 1);
        let layer = layers.values().next().unwrap().as_object().unwrap();
        assert_eq!(layer.keys().collect::<Vec<_>>(), vec!["mine"]);
        assert!(file.get("user").is_none());
    }

    #[test]
    fn repo_layer_is_per_repo() {
        let fixture = PresetFixture::new();
        fixture.write("one", PresetScope::Repo, "mine", Some("@"));
        assert!(!fixture.read("two").contains_key("mine"));
    }

    #[test]
    fn repo_key_is_canonical() {
        let fixture = PresetFixture::new();
        fixture.write("one", PresetScope::Repo, "mine", Some("@"));
        let indirect = fixture.repo("two").join("..").join("one");
        let presets = read_presets(Some(&fixture.state()), &indirect, base());
        assert!(presets.contains_key("mine"));
    }

    #[test]
    fn user_layer_applies_to_all_repos_and_repo_overrides_it() {
        let fixture = PresetFixture::new();
        fixture.write("one", PresetScope::User, "shared", Some("user"));
        fixture.write("one", PresetScope::Repo, "shared", Some("repo"));

        assert_eq!(fixture.read("one")["shared"], "repo");
        assert_eq!(fixture.read("two")["shared"], "user");
    }

    #[test]
    fn deleting_inherited_preset_leaves_tombstone() {
        let fixture = PresetFixture::new();
        fixture.write("one", PresetScope::Repo, "from-config", None);

        assert!(!fixture.read("one").contains_key("from-config"));
        assert!(fixture.read("two").contains_key("from-config"));
    }

    #[test]
    fn deleting_saved_preset_removes_entry() {
        let fixture = PresetFixture::new();
        fixture.write("one", PresetScope::Repo, "mine", Some("@"));
        fixture.write("one", PresetScope::Repo, "mine", None);

        assert!(!fixture.read("one").contains_key("mine"));
        // no tombstone, and the empty repo layer is dropped
        assert!(fixture.file().get("repos").is_none());
    }

    #[test]
    fn deleting_repo_override_hides_user_preset() {
        let fixture = PresetFixture::new();
        fixture.write("one", PresetScope::User, "shared", Some("user"));
        fixture.write("one", PresetScope::Repo, "shared", Some("repo"));
        fixture.write("one", PresetScope::Repo, "shared", None);

        assert!(!fixture.read("one").contains_key("shared"));
        assert_eq!(fixture.read("two")["shared"], "user");
    }

    #[test]
    fn saving_over_tombstone_restores_preset() {
        let fixture = PresetFixture::new();
        fixture.write("one", PresetScope::User, "from-config", None);
        fixture.write("one", PresetScope::User, "from-config", Some("@"));
        assert_eq!(fixture.read("two")["from-config"], "@");
    }

    #[test]
    fn invalid_presets_file_is_not_overwritten() {
        let fixture = PresetFixture::new();
        fs::create_dir_all(fixture.state()).unwrap();
        let path = fixture.state().join(PRESETS_FILE);
        fs::write(&path, "not json").unwrap();

        assert_eq!(fixture.read("one"), base());
        let result = write_preset(
            &fixture.state(),
            &fixture.repo("one"),
            base(),
            PresetScope::Repo,
            "mine",
            Some("@".to_owned()),
        );
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "not json");
    }
}
