//! PHP profiles are named sets of extensions and php.ini overrides.
//! Each site gets its own php.ini and shares php.exe and extension DLLs.

use std::collections::BTreeMap;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::{paths::Paths, site::Site};

pub const DEFAULT: &str = "default";
const RETIRED: &str = "shopware6";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    /// UI display label.
    #[serde(default)]
    pub label: String,
    /// Additional extensions.
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub ini: BTreeMap<String, String>,
    #[serde(skip)]
    pub builtin: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    profile: Vec<Profile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deleted_builtin: Vec<String>,
}

fn kv(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn exts(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

pub fn builtin() -> Vec<Profile> {
    vec![
        Profile { name: DEFAULT.into(), label: "Base profile".into(), extensions: vec![], ini: BTreeMap::new(), builtin: true },
        Profile {
            name: "prestashop".into(),
            label: "PrestaShop".into(),
            extensions: exts(&["soap", "sockets"]),
            ini: kv(&[("memory_limit", "512M"), ("max_execution_time", "300"), ("max_input_vars", "10000"), ("allow_url_fopen", "On")]),
            builtin: true,
        },
    ]
}

/// Read the profiles for display. Writers use read so a damaged file is never replaced by defaults.
fn load(paths: &Paths) -> Store {
    read(paths).unwrap_or_default()
}

fn read(paths: &Paths) -> Result<Store> {
    let file = paths.profiles_file();
    match std::fs::read_to_string(&file) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("Could not parse {}. Fix or delete this file", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Store::default()),
        Err(e) => Err(e).with_context(|| format!("Could not read {}", file.display())),
    }
}

/// Fail if the saved profiles cannot be read.
pub fn check(paths: &Paths) -> Result<()> {
    read(paths).map(|_| ())
}

fn save_store(paths: &Paths, s: &Store) -> Result<()> {
    paths.ensure()?;
    crate::util::write_atomic(&paths.profiles_file(), toml::to_string_pretty(s)?)
}

/// Built-in profiles with user overrides and custom profiles.
pub fn list(paths: &Paths) -> Vec<Profile> {
    let store = load(paths);
    let user = store.profile;
    let builtin_names: Vec<String> = builtin().into_iter().map(|p| p.name).collect();
    let mut out: Vec<Profile> = builtin()
        .into_iter()
        .filter(|b| b.name == DEFAULT || !store.deleted_builtin.contains(&b.name))
        .map(|b| user.iter().find(|u| u.name == b.name).cloned().map(|mut u| {
            u.builtin = true;
            u
        }).unwrap_or(b))
        .collect();
    out.extend(user.into_iter().filter(|u| u.name != RETIRED && !builtin_names.contains(&u.name)));
    out
}

/// Find the named profile, falling back to the default.
pub fn get(paths: &Paths, name: &str) -> Profile {
    let all = list(paths);
    let wanted = if name.is_empty() { DEFAULT } else { name };
    all.iter().find(|p| p.name == wanted).or_else(|| all.iter().find(|p| p.name == DEFAULT)).cloned().expect("the default profile always exists")
}

pub fn exists(paths: &Paths, name: &str) -> bool {
    name.is_empty() || list(paths).iter().any(|p| p.name == name)
}

/// Parse key = value lines, skipping empty lines and comments prefixed with ; or #.
pub fn parse_ini_text(text: &str) -> Result<BTreeMap<String, String>> {
    let mut m = BTreeMap::new();
    for (i, line) in text.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() || l.starts_with(';') || l.starts_with('#') {
            continue;
        }
        let Some((k, v)) = l.split_once('=') else { bail!("Line {}: expected key = value", i + 1) };
        let (k, v) = (k.trim(), v.trim());
        if k.is_empty() || k.chars().any(|c| c.is_whitespace() || c == '[' || c == ']' || c == ';') {
            bail!("Line {}: invalid setting name '{k}'", i + 1);
        }
        m.insert(k.to_string(), v.to_string());
    }
    Ok(m)
}

pub fn ini_text(p: &Profile) -> String {
    p.ini.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join("\n")
}

pub fn validate(p: &Profile) -> Result<()> {
    if p.name.is_empty() || !p.name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        bail!("Profile names allow only a-z, 0-9, and '-' (got {:?})", p.name);
    }
    if p.name == RETIRED {
        bail!("Profile {RETIRED} has been retired");
    }
    for e in &p.extensions {
        if e.is_empty() || !e.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
            bail!("Invalid extension name {e:?}");
        }
    }
    if p.ini.values().any(|v| v.contains('\n') || v.contains('\r')) {
        bail!("Setting values must fit on one line");
    }
    Ok(())
}

pub fn save(paths: &Paths, mut p: Profile) -> Result<()> {
    validate(&p)?;
    let _lock = crate::util::operation_lock(paths)?;
    p.extensions.sort();
    p.extensions.dedup();
    let mut store = read(paths)?;
    store.profile.retain(|x| x.name != p.name);
    store.deleted_builtin.retain(|name| name != &p.name);
    store.profile.push(p);
    save_store(paths, &store)
}

/// Copy a profile under a new name and label without duplicating PHP files.
pub fn duplicate(paths: &Paths, from: &str, new_name: &str, label: &str) -> Result<()> {
    check(paths)?;
    if list(paths).iter().any(|p| p.name == new_name) {
        bail!("Profile {new_name} already exists");
    }
    let mut p = get(paths, from);
    p.name = new_name.to_string();
    p.label = label.to_string();
    p.builtin = false;
    save(paths, p)
}

pub fn sites_using(paths: &Paths, name: &str) -> Vec<String> {
    Site::load_all(paths).unwrap_or_default().into_iter().filter(|s| (s.profile.is_empty() && name == DEFAULT) || s.profile == name).map(|s| s.name).collect()
}

/// Delete a profile unless it is the default or assigned to a site.
pub fn delete(paths: &Paths, name: &str) -> Result<()> {
    if name == DEFAULT {
        bail!("The default profile cannot be deleted");
    }
    if !exists(paths, name) || name.is_empty() {
        bail!("Profile {name} was not found");
    }
    let used: Vec<_> = Site::load_all(paths)?.into_iter().filter(|s| s.profile == name).map(|s| s.name).collect();
    if !used.is_empty() {
        bail!("Sites using profile {name}: {}. Assign another profile before deleting it", used.join(", "));
    }
    let _lock = crate::util::operation_lock(paths)?;
    let mut store = read(paths)?;
    store.profile.retain(|x| x.name != name);
    if builtin().iter().any(|p| p.name == name) {
        store.deleted_builtin.push(name.to_string());
    }
    save_store(paths, &store)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> Paths {
        let root = std::env::temp_dir().join(format!("ds-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        Paths { root }
    }

    #[test]
    fn builtin_profiles_duplicate_edit_and_delete() {
        let p = tmp("profiles");
        let names: Vec<String> = list(&p).into_iter().map(|x| x.name).collect();
        assert_eq!(names, ["default", "prestashop"]);

        duplicate(&p, "prestashop", "prestashop-dev", "PrestaShop (development)").unwrap();
        let d = get(&p, "prestashop-dev");
        assert_eq!(d.label, "PrestaShop (development)");
        assert_eq!(d.ini["max_input_vars"], "10000");
        assert!(duplicate(&p, "prestashop", "prestashop-dev", "x").is_err(), "The name is already in use");

        // Keep built-in overrides and ensure deleted profiles stay removed.
        let mut ps = get(&p, "prestashop");
        ps.ini.insert("memory_limit".into(), "256M".into());
        save(&p, ps).unwrap();
        assert_eq!(get(&p, "prestashop").ini["memory_limit"], "256M");
        assert!(get(&p, "prestashop").builtin);
        delete(&p, "prestashop").unwrap();
        assert!(!exists(&p, "prestashop"));
        assert!(delete(&p, "prestashop").is_err());
        assert_eq!(get(&p, RETIRED).name, DEFAULT);
        let mut legacy = get(&p, DEFAULT);
        legacy.name = RETIRED.into();
        let mut store = load(&p);
        store.profile.push(legacy);
        save_store(&p, &store).unwrap();
        assert!(!exists(&p, RETIRED));

        assert!(delete(&p, "default").is_err());
        delete(&p, "prestashop-dev").unwrap();
        assert!(!exists(&p, "prestashop-dev"));
        assert_eq!(get(&p, "no-such").name, "default", "Unknown profiles resolve to the default");
    }

    #[test]
    fn damaged_profiles_are_not_overwritten() {
        let p = tmp("profiles-damaged");
        duplicate(&p, "default", "mine", "Mine").unwrap();
        let damaged = std::fs::read_to_string(p.profiles_file()).unwrap() + "\nbroken = [";
        std::fs::write(p.profiles_file(), &damaged).unwrap();
        assert!(save(&p, builtin().remove(0)).is_err());
        assert!(duplicate(&p, "default", "other", "Other").is_err());
        assert!(crate::render::render_all(&p).is_err());
        assert_eq!(std::fs::read_to_string(p.profiles_file()).unwrap(), damaged);
    }

    #[test]
    fn ini_text_parsing_and_validation() {
        let m = parse_ini_text("; comment\nmemory_limit = 1G\n\nxdebug.mode=debug\n").unwrap();
        assert_eq!((m["memory_limit"].as_str(), m["xdebug.mode"].as_str()), ("1G", "debug"));
        assert!(parse_ini_text("invalid line").is_err());
        assert!(parse_ini_text("[section]=x").is_err());
        let bad = Profile { name: "Bad Name".into(), label: String::new(), extensions: vec![], ini: BTreeMap::new(), builtin: false };
        assert!(validate(&bad).is_err());
        let bad_ext = Profile { name: "ok".into(), label: String::new(), extensions: vec!["x;y".into()], ini: BTreeMap::new(), builtin: false };
        assert!(validate(&bad_ext).is_err());
    }
}
