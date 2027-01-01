//! Work that the first start of a new app version has to do with the data of the previous one.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::{paths::Paths, util::write_atomic};

/// Settings that a new version may rewrite. Databases, packages and project files are not copied.
const SAVED: &[&str] = &["settings.toml", "gui-settings.json", "servers.toml", "php-profiles.toml", "default-php", "sites"];
const KEEP_BACKUPS: usize = 3;
/// Name for versions that did not record their number.
const UNKNOWN: &str = "before-0.2.0";

/// The first line is the version whose first start is complete. The second line, if present, is the version
/// that is still being applied and already has its backup.
fn marker(paths: &Paths) -> PathBuf {
    paths.root.join("app-version")
}

fn read_marker(paths: &Paths) -> (Option<String>, Option<String>) {
    let text = fs::read_to_string(marker(paths)).unwrap_or_default();
    let mut lines = text.lines().map(str::trim).map(|line| (!line.is_empty()).then(|| line.to_string()));
    (lines.next().flatten(), lines.next().flatten())
}

/// Version that used this data before, if the current version still has to finish its first start.
/// A new installation has no data to carry over and returns None.
pub fn pending(paths: &Paths, current: &str) -> Option<String> {
    let (done, _) = read_marker(paths);
    match done {
        Some(version) if version == current => None,
        Some(version) => Some(version),
        None => SAVED.iter().any(|name| paths.root.join(name).exists()).then(|| UNKNOWN.to_string()),
    }
}

/// Save the settings of the previous version. An interrupted first start keeps its original backup.
pub fn backup(paths: &Paths, previous: &str, current: &str) -> Result<()> {
    if read_marker(paths).1.as_deref() == Some(current) {
        return Ok(());
    }
    let dir = paths.root.join("backups");
    let safe: String = previous.chars().map(|c| if c.is_ascii_alphanumeric() || ".-+".contains(c) { c } else { '_' }).collect();
    let target = dir.join(safe.trim_matches('.'));
    let staging = dir.join(".new");
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;
    for name in SAVED {
        copy(&paths.root.join(name), &staging.join(name)).with_context(|| format!("Could not back up {name}"))?;
    }
    if target.exists() {
        fs::remove_dir_all(&target)?;
    }
    fs::rename(&staging, &target)?;
    prune(&dir);
    write_atomic(&marker(paths), format!("{previous}\n{current}\n"))
}

pub fn finish(paths: &Paths, current: &str) -> Result<()> {
    fs::create_dir_all(&paths.root)?;
    write_atomic(&marker(paths), format!("{current}\n"))
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    if from.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else if from.exists() {
        fs::copy(from, to)?;
    }
    Ok(())
}

fn prune(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut found: Vec<_> = entries.flatten()
        .filter(|entry| entry.path().is_dir() && entry.file_name() != ".new")
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    found.sort();
    let extra = found.len().saturating_sub(KEEP_BACKUPS);
    for (_, path) in found.into_iter().take(extra) {
        let _ = fs::remove_dir_all(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> Paths {
        let root = std::env::temp_dir().join(format!("ds-test-{}-upgrade-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Paths { root }
    }

    #[test]
    fn a_new_installation_has_nothing_to_carry_over() {
        let p = tmp("fresh");
        assert_eq!(pending(&p, "0.2.0"), None);
        finish(&p, "0.2.0").unwrap();
        assert_eq!(pending(&p, "0.2.0"), None);
        assert_eq!(pending(&p, "0.3.0").as_deref(), Some("0.2.0"));
    }

    #[test]
    fn data_without_a_recorded_version_is_backed_up() {
        let p = tmp("unmarked");
        fs::create_dir_all(p.sites_dir()).unwrap();
        fs::write(p.sites_dir().join("shop.toml"), "name = 'shop'").unwrap();
        fs::write(p.settings_file(), "lan = true").unwrap();
        fs::create_dir_all(p.root.join("data/mariadb")).unwrap();

        let previous = pending(&p, "0.2.0").unwrap();
        backup(&p, &previous, "0.2.0").unwrap();
        let saved = p.root.join("backups").join(UNKNOWN);
        assert_eq!(fs::read_to_string(saved.join("sites/shop.toml")).unwrap(), "name = 'shop'");
        assert_eq!(fs::read_to_string(saved.join("settings.toml")).unwrap(), "lan = true");
        assert!(!saved.join("data").exists());
        finish(&p, "0.2.0").unwrap();
        assert_eq!(pending(&p, "0.2.0"), None);
    }

    #[test]
    fn a_repeated_first_start_keeps_the_original_backup() {
        let p = tmp("repeat");
        finish(&p, "0.2.0").unwrap();
        fs::write(p.settings_file(), "old").unwrap();
        backup(&p, "0.2.0", "0.3.0").unwrap();
        fs::write(p.settings_file(), "new").unwrap();
        assert_eq!(pending(&p, "0.3.0").as_deref(), Some("0.2.0"));
        backup(&p, "0.2.0", "0.3.0").unwrap();
        assert_eq!(fs::read_to_string(p.root.join("backups/0.2.0/settings.toml")).unwrap(), "old");
    }

    #[test]
    fn only_recent_backups_are_kept() {
        let p = tmp("prune");
        for version in 1..=5 {
            backup(&p, &format!("0.{version}.0"), &format!("0.{}.0", version + 1)).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let mut names: Vec<_> = fs::read_dir(p.root.join("backups")).unwrap().flatten()
            .map(|entry| entry.file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["0.3.0", "0.4.0", "0.5.0"]);
    }

    #[test]
    fn a_damaged_marker_cannot_leave_the_backup_directory() {
        let p = tmp("damaged");
        fs::write(marker(&p), "../../x\n").unwrap();
        let previous = pending(&p, "0.2.0").unwrap();
        backup(&p, &previous, "0.2.0").unwrap();
        assert!(p.root.join("backups").join("_.._x").is_dir());
    }
}
