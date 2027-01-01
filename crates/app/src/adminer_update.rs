use std::{borrow::Cow, fs, io::Read, path::Path, sync::Mutex, time::Duration};

use devstack_core::{download, paths::Paths};
use serde::Deserialize;

use crate::{fmt_err, CmdResult};

const BUNDLED: &[u8] = include_bytes!("../adminer/adminer.php");
const MAX_BYTES: u64 = 4 * 1024 * 1024;
static UPDATE: Mutex<()> = Mutex::new(());

fn number(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.');
    let mut result = [0; 3];
    for part in &mut result {
        let text = parts.next()?;
        if !text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *part = text.parse().ok()?;
    }
    parts.next().is_none().then_some(result)
}

fn version(php: &[u8]) -> Option<String> {
    if !php.starts_with(b"<?php") {
        return None;
    }
    let header = String::from_utf8_lossy(&php[..php.len().min(2048)]);
    let value = header
        .lines()
        .take(24)
        .find_map(|line| line.trim().strip_prefix("* @version "))?
        .trim();
    number(value)?;
    Some(value.to_owned())
}

pub struct Release {
    pub version: String,
    php: Cow<'static, [u8]>,
}

impl Release {
    pub fn notice(&self) -> String {
        include_str!("../adminer/NOTICE").replace(&version(BUNDLED).unwrap(), &self.version)
    }

    pub fn deploy(&self, dir: &Path) -> CmdResult<()> {
        // Keep the server, session files and existing database URLs alive.
        fs::write(dir.join("NOTICE"), self.notice()).map_err(fmt_err)?;
        replace(dir, "adminer.php", &self.php)
    }
}

fn replace(dir: &Path, name: &str, bytes: &[u8]) -> CmdResult<()> {
    let temp = dir.join(format!("{name}.new"));
    fs::write(&temp, bytes).map_err(fmt_err)?;
    fs::rename(temp, dir.join(name)).map_err(fmt_err)
}

fn valid_digest(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

fn cached(dir: &Path) -> Option<Release> {
    let hash = fs::read_to_string(dir.join("current.sha256")).ok()?;
    if !valid_digest(&hash) {
        return None;
    }
    let path = dir.join(format!("{hash}.php"));
    if fs::metadata(&path).ok()?.len() > MAX_BYTES {
        return None;
    }
    let php = fs::read(path).ok()?;
    if download::sha256_bytes(&php) != hash {
        return None;
    }
    Some(Release {
        version: version(&php)?,
        php: Cow::Owned(php),
    })
}

pub fn current(paths: &Paths) -> Release {
    let bundled = version(BUNDLED).expect("Adminer version header");
    cached(&paths.tools_dir().join("adminer"))
        .filter(|r| number(&r.version) > number(&bundled))
        .unwrap_or(Release {
            version: bundled,
            php: Cow::Borrowed(BUNDLED),
        })
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    digest: Option<String>,
}

#[derive(Deserialize)]
struct Latest {
    tag_name: String,
    assets: Vec<Asset>,
}

impl Latest {
    fn version(&self) -> &str {
        self.tag_name.strip_prefix('v').unwrap_or(&self.tag_name)
    }

    fn install(&self, paths: &Paths) -> CmdResult<String> {
        let _guard = UPDATE.lock().map_err(fmt_err)?;
        let installed = current(paths).version;
        let target = number(self.version()).ok_or("Invalid Adminer version")?;
        if target <= number(&installed).unwrap() {
            return Ok(installed);
        }
        self.download(paths)?;
        Ok(self.version().to_owned())
    }

    fn download(&self, paths: &Paths) -> CmdResult<()> {
        let name = format!("adminer-{}.php", self.version());
        let hash = self
            .assets
            .iter()
            .find(|a| a.name == name)
            .and_then(|a| a.digest.as_deref())
            .and_then(|s| s.strip_prefix("sha256:"))
            .filter(|s| valid_digest(s))
            .ok_or("Adminer: missing SHA-256")?;
        let url = format!(
            "https://github.com/vrana/adminer/releases/download/{}/{name}",
            self.tag_name
        );
        let response = download::http_client()
            .map_err(fmt_err)?
            .get(url)
            .timeout(Duration::from_secs(30))
            .send()
            .and_then(|r| r.error_for_status())
            .map_err(fmt_err)?;
        let mut php = Vec::new();
        response
            .take(MAX_BYTES + 1)
            .read_to_end(&mut php)
            .map_err(fmt_err)?;
        activate(paths, self.version(), hash, &php)
    }
}

fn activate(paths: &Paths, expected: &str, hash: &str, php: &[u8]) -> CmdResult<()> {
    if php.len() as u64 > MAX_BYTES || download::sha256_bytes(php) != hash {
        return Err("Adminer: SHA-256 mismatch".into());
    }
    if version(php).as_deref() != Some(expected) {
        return Err("Adminer: unexpected PHP version header".into());
    }
    let dir = paths.tools_dir().join("adminer");
    fs::create_dir_all(&dir).map_err(fmt_err)?;
    replace(&dir, &format!("{hash}.php"), php)?;
    // Publish only after the verified file has been completely written.
    replace(&dir, "current.sha256", hash.as_bytes())
}

fn latest() -> Option<Latest> {
    let response = download::http_client()
        .ok()?
        .get("https://api.github.com/repos/vrana/adminer/releases/latest")
        .timeout(Duration::from_secs(6))
        .send()
        .ok()?
        .error_for_status()
        .ok()?;
    let release: Latest = serde_json::from_reader(response).ok()?;
    number(release.version())?;
    Some(release)
}

#[derive(serde::Serialize)]
pub struct Status {
    installed: String,
    catalog: Option<String>,
    updated: bool,
    error: Option<String>,
}

#[tauri::command]
pub async fn update_adminer() -> CmdResult<Status> {
    crate::blocking(|| {
        let paths = crate::paths()?;
        let installed = current(&paths).version;
        let mut status = Status {
            installed,
            catalog: None,
            updated: false,
            error: None,
        };
        if let Some(release) = latest() {
            status.catalog = Some(release.version().to_owned());
            match release.install(&paths) {
                Ok(version) => {
                    status.updated = status.installed != version;
                    status.installed = version;
                }
                Err(error) => status.error = Some(error),
            }
        }
        Ok(status)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "downloads the official Adminer release from GitHub"]
    fn github_adminer_download() {
        let paths = Paths {
            root: std::env::temp_dir().join(format!("adminer-live-{}", std::process::id())),
        };
        fs::create_dir(&paths.root).unwrap();
        let release = latest().expect("GitHub release metadata");
        release.download(&paths).unwrap();
        let fetched = cached(&paths.tools_dir().join("adminer")).unwrap();
        assert_eq!(fetched.version, release.version());
        println!("Verified Adminer {}", fetched.version);
        fs::remove_dir_all(paths.root).unwrap();
    }

    #[test]
    fn only_numeric_release_tags_and_matching_assets() {
        assert!(number("6.10.1") > number("6.9.9"));
        for invalid in ["6.3", "6.3.3-rc", "6.3.3.1", "6.3.+3", "../x"] {
            assert!(number(invalid).is_none());
        }
        let paths = Paths {
            root: std::env::temp_dir().join("devstack-adminer-missing"),
        };
        let release = Latest {
            tag_name: "v99.0.0".into(),
            assets: vec![Asset {
                name: "adminer-99.0.0-en.php".into(),
                digest: Some(format!("sha256:{}", "a".repeat(64))),
            }],
        };
        assert!(release.install(&paths).unwrap_err().contains("SHA-256"));
        let old = Latest {
            tag_name: "v1.0.0".into(),
            assets: vec![],
        };
        assert_eq!(old.install(&paths).unwrap(), version(BUNDLED).unwrap());
    }

    #[test]
    fn verified_update_survives_restart_and_bad_downloads() {
        let root = std::env::temp_dir().join(format!("devstack-adminer-{}", std::process::id()));
        let paths = Paths { root };
        fs::create_dir(&paths.root).unwrap();
        let bundled = current(&paths);
        assert!(bundled.notice().contains(&bundled.version));
        let php = b"<?php\n/** Adminer\n* @version 99.0.0\n*/";
        let hash = download::sha256_bytes(php);
        activate(&paths, "99.0.0", &hash, php).unwrap();
        assert!(activate(&paths, "99.0.1", &hash, php).is_err());
        assert!(activate(&paths, "99.0.0", &hash, b"invalid").is_err());
        let updated = current(&paths);
        assert_eq!(updated.version, "99.0.0");
        assert!(updated.notice().contains("v99.0.0"));
        updated.deploy(&paths.root).unwrap();
        assert_eq!(fs::read(paths.root.join("adminer.php")).unwrap(), php);
        fs::write(
            paths.tools_dir().join(format!("adminer/{hash}.php")),
            b"damaged",
        )
        .unwrap();
        assert_eq!(current(&paths).version, bundled.version);
        fs::remove_dir_all(paths.root).unwrap();
    }
}
