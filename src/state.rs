//! Data updated by GG rather than users. Store in $XDG_STATE_HOME or %LOCALAPPDATA%.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use etcetera::BaseStrategy;
use jj_lib::file_util;
use tempfile::NamedTempFile;

use crate::config::{GGSettings, read_config};

const RECENT_WORKSPACES_FILE: &str = "recent-workspaces.json";
const MAX_RECENT_WORKSPACES: usize = 10;

pub fn state_dir() -> Option<PathBuf> {
    let strategy = etcetera::choose_base_strategy().ok()?;
    let base = strategy.state_dir().unwrap_or_else(|| strategy.cache_dir());
    Some(base.join("gg"))
}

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
    let path = dir.join(RECENT_WORKSPACES_FILE);
    let mut recent = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            log::warn!("Ignoring invalid {}: {err}", path.display());
            vec![]
        }),
        Err(err) if err.kind() == ErrorKind::NotFound => legacy(),
        Err(err) => {
            log::warn!("Failed to read {}: {err}", path.display());
            vec![]
        }
    };
    recent.truncate(MAX_RECENT_WORKSPACES);
    recent
}

fn write_recent_workspaces_to(dir: &Path, recent: &[String]) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;

    // written via a temp file so that a concurrent reader never sees a partial list
    let mut temp_file = NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut temp_file, recent)?;
    let path = dir.join(RECENT_WORKSPACES_FILE);
    file_util::persist_temp_file(temp_file, &path)
        .with_context(|| format!("failed to write {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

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
}
