//! User settings in settings.toml, including service ports.
//! Defaults come from the package manifest. Settings store only overrides.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{https, manifest::Installed, paths::Paths};

/// Configurable port keys, labels, and defaults.
/// `apache-ssl` is a separate key for Apache's HTTPS port. A test checks the rest against the manifests.
pub const KNOWN: &[(&str, &str, u16)] =
    &[
        ("apache", "Apache HTTP", 80),
        ("apache-ssl", "Apache HTTPS", 443),
        ("mariadb", "MariaDB", 3306),
        ("mysql", "MySQL", 3307),
        ("postgres", "PostgreSQL", 5432),
        ("postgres19", "PostgreSQL 19", 5434),
        ("postgres18", "PostgreSQL 18", 5433),
        ("redis", "Redis", 6379),
        ("memcached", "Memcached", 11211),
        ("mailpit", "Mailpit HTTP", 8025),
    ];

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub ports: BTreeMap<String, u16>,
    /// Let other devices on the local network open sites. Apache listens on 127.0.0.1 otherwise.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lan: bool,
}

impl Settings {
    /// Read the settings for display. Operations that write files use read to avoid acting on defaults
    /// when settings.toml is damaged.
    pub fn load(paths: &Paths) -> Self {
        Self::read(paths).unwrap_or_default()
    }

    pub fn read(paths: &Paths) -> Result<Self> {
        let file = paths.settings_file();
        match std::fs::read_to_string(&file) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("Could not parse {}. Fix or delete this file", file.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("Could not read {}", file.display())),
        }
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        paths.ensure()?;
        crate::util::write_atomic(&paths.settings_file(), toml::to_string_pretty(self)?)
    }
}

pub fn port_for(paths: &Paths, key: &str, default: u16) -> u16 {
    Settings::load(paths).ports.get(key).copied().unwrap_or(default)
}

/// Service port after applying overrides by package name.
pub fn service_port(paths: &Paths, inst: &Installed) -> Option<u16> {
    inst.manifest.run.as_ref().and_then(|r| r.port).map(|d| port_for(paths, &inst.manifest.name, d))
}

/// Address prefix for Apache's Listen directives.
pub fn listen_prefix(paths: &Paths) -> &'static str {
    if Settings::load(paths).lan { "" } else { "127.0.0.1:" }
}

pub fn http_port(paths: &Paths) -> u16 {
    port_for(paths, "apache", 80)
}

pub fn https_port(paths: &Paths) -> u16 {
    port_for(paths, "apache-ssl", 443)
}

pub fn db_port(paths: &Paths) -> u16 {
    port_for(paths, "mariadb", 3306)
}

/// Site host, including the port when it differs from the scheme default.
pub fn site_host(paths: &Paths, domain: &str, https: bool) -> String {
    let (port, default) = if https { (https_port(paths), 443) } else { (http_port(paths), 80) };
    if port == default { domain.to_string() } else { format!("{domain}:{port}") }
}

/// Use HTTPS when a local CA exists and include any non-default port.
pub fn site_url(paths: &Paths, domain: &str) -> String {
    let https = https::ca_exists(paths);
    format!("{}://{}", if https { "https" } else { "http" }, site_host(paths, domain, https))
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
    fn known_ports_match_the_manifests() {
        for (name, text) in crate::manifest::BUILTIN {
            let port = crate::manifest::Manifest::parse(text).unwrap().run.and_then(|run| run.port);
            assert_eq!(KNOWN.iter().find(|(key, _, _)| key == name).map(|(_, _, port)| *port), port, "{name}");
        }
    }

    #[test]
    fn damaged_settings_are_reported_and_kept() {
        let p = tmp("settings-damaged");
        p.ensure().unwrap();
        std::fs::write(p.settings_file(), "[ports\napache = 8080").unwrap();
        assert!(Settings::read(&p).unwrap_err().to_string().contains("settings.toml"));
        assert!(crate::ports::apply(&p, [("redis".to_string(), 6400)].into()).is_err());
        assert!(crate::ports::set_lan(&p, true).is_err());
        assert!(crate::render::render_all(&p).is_err());
        assert!(std::fs::read_to_string(p.settings_file()).unwrap().contains("8080"));
    }

    #[test]
    fn defaults_overrides_and_urls() {
        let p = tmp("settings");
        assert_eq!((http_port(&p), https_port(&p), db_port(&p)), (80, 443, 3306));
        assert_eq!(site_url(&p, "shop.test"), "http://shop.test");

        let mut s = Settings::default();
        s.ports.insert("apache".into(), 8080);
        s.ports.insert("mariadb".into(), 3307);
        s.save(&p).unwrap();
        assert_eq!((http_port(&p), https_port(&p), db_port(&p)), (8080, 443, 3307));
        assert_eq!(site_url(&p, "shop.test"), "http://shop.test:8080");
        assert_eq!(site_host(&p, "shop.test", true), "shop.test", "HTTPS uses port 443 by default and omits it from the URL");
    }
}
