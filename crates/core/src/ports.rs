//! Validate port changes, stop affected services, save and regenerate configuration, then restart.
//! Includes known services and per-site development servers. Each dev server port is stored with its site.

use std::collections::BTreeMap;

use anyhow::{bail, Result};

use crate::{
    manifest, render, services,
    settings::{self, Settings, KNOWN},
    paths::Paths,
    site::Site,
};

#[derive(Debug, Clone)]
pub struct PortInfo {
    pub key: String,
    pub label: String,
    pub default: u16,
    pub current: u16,
    /// Site development server, such as Vite.
    pub node: bool,
}

pub fn list(paths: &Paths) -> Vec<PortInfo> {
    let mut v: Vec<PortInfo> = KNOWN
        .iter()
        .map(|(key, label, default)| PortInfo {
            key: key.to_string(),
            label: label.to_string(),
            default: *default,
            current: settings::port_for(paths, key, *default),
            node: false,
        })
        .collect();
    for s in Site::load_all(paths).unwrap_or_default() {
        if let (Some(port), Some(_)) = (s.proxy, s.effective_dev_cmd()) {
            v.push(PortInfo { key: format!("node-{}", s.name), label: format!("{} ({})", s.name, if s.dev_cmd.as_deref().is_some_and(|cmd| cmd.starts_with("./.venv/")) { "Python" } else { "node" }), default: port, current: port, node: true });
        }
    }
    v
}

/// Service associated with the port.
pub fn owner_service(key: &str) -> String {
    match key {
        "apache-ssl" => "apache".to_string(),
        other => other.to_string(),
    }
}

/// Services affected by the port changes.
fn affected_services(changed: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for k in changed {
        let svc = owner_service(k);
        if !v.contains(&svc) {
            v.push(svc);
        }
    }
    v
}

/// Check port keys, ranges, duplicates, and availability.
pub fn validate(paths: &Paths, changes: &BTreeMap<String, u16>) -> Result<()> {
    let current: BTreeMap<String, u16> = list(paths).into_iter().map(|p| (p.key, p.current)).collect();
    let mut result = current.clone();
    for (k, v) in changes {
        if !current.contains_key(k) {
            bail!("Unknown port setting: {k}");
        }
        if *v == 0 {
            bail!("Port must be between 1 and 65535");
        }
        result.insert(k.clone(), *v);
    }
    let mut seen: BTreeMap<u16, &str> = BTreeMap::new();
    for (k, v) in &result {
        if let Some(other) = seen.insert(*v, k) {
            bail!("Port {v} is specified twice ({other} and {k})");
        }
    }
    for (k, v) in changes {
        if current.get(k) != Some(v) && services::port_open(*v) {
            bail!("{}", services::describe_busy_port(*v));
        }
    }
    Ok(())
}

/// Stop running services affected by the changes using their old settings.
/// Save new settings, regenerate configuration, then restart those services.
pub fn apply(paths: &Paths, changes: BTreeMap<String, u16>) -> Result<String> {
    let _lock = crate::util::operation_lock(paths)?;
    let mut s = Settings::read(paths)?;
    let before: BTreeMap<String, u16> = list(paths).into_iter().map(|p| (p.key, p.current)).collect();
    let changed: Vec<&str> = changes.iter().filter(|(k, v)| before.get(*k) != Some(*v)).map(|(k, _)| k.as_str()).collect();
    if changed.is_empty() {
        return Ok("Ports are unchanged".into());
    }
    validate(paths, &changes)?;

    // Services that are running now.
    let sys = services::snapshot();
    let mut restart = Vec::new();
    for name in affected_services(&changed) {
        if let Ok(inst) = manifest::find_installed(paths, &name) {
            if services::status(paths, &inst, &sys).running {
                services::stop(paths, &inst)?;
                restart.push(name);
            }
        }
    }

    for (k, v) in &changes {
        if let Some(site_name) = k.strip_prefix("node-") {
            // Store the dev server port with the site so its virtual host uses the same value.
            let mut site = Site::load(paths, site_name)?;
            site.proxy = Some(*v);
            site.save(paths)?;
            continue;
        }
        let default = KNOWN.iter().find(|(key, _, _)| key == k).map(|(_, _, d)| *d).unwrap_or(0);
        if *v == default {
            s.ports.remove(k);
        } else {
            s.ports.insert(k.clone(), *v);
        }
    }
    s.save(paths)?;

    let mut report = Vec::new();
    for (k, v) in &changes {
        if changed.contains(&k.as_str()) {
            report.push(format!("{k}: port {} -> {v}", before.get(k).copied().unwrap_or(0)));
        }
    }
    match render::render_all(paths) {
        Ok(_) => {}
        Err(e) => report.push(format!("Warning: could not update site configuration ({e:#})")),
    }
    // Restart Apache to pick up the regenerated virtual hosts.
    if changed.iter().any(|k| k.starts_with("node-")) && !restart.contains(&"apache".to_string()) {
        if let Ok(ap) = manifest::find_installed(paths, "apache") {
            if services::status(paths, &ap, &services::snapshot()).running {
                let _ = services::stop(paths, &ap);
                restart.push("apache".into());
            }
        }
    }
    for name in restart {
        match manifest::find_installed(paths, &name).and_then(|i| services::start(paths, &i)) {
            Ok(_) => report.push(format!("{name}: restarted")),
            Err(e) => report.push(format!("{name}: could not start: {e:#}")),
        }
    }
    Ok(report.join("\n"))
}

/// Allow or block access to sites from the local network. Apache needs a full restart to change its address.
pub fn set_lan(paths: &Paths, enabled: bool) -> Result<()> {
    let _lock = crate::util::operation_lock(paths)?;
    let previous = Settings::read(paths)?;
    if previous.lan == enabled {
        return Ok(());
    }
    let mut next = previous.clone();
    next.lan = enabled;
    next.save(paths)?;
    let result = (|| {
        render::render_all(paths)?;
        let Ok(apache) = manifest::find_installed(paths, "apache") else { return Ok(()) };
        if services::status(paths, &apache, &services::snapshot()).running {
            services::check_apache(paths, &apache)?;
            services::stop(paths, &apache)?;
            services::start(paths, &apache)?;
        }
        Ok(())
    })();
    if result.is_err() {
        previous.save(paths)?;
        let _ = render::render_all(paths);
        if let Ok(apache) = manifest::find_installed(paths, "apache") {
            let _ = services::write_configs(paths, &apache);
        }
    }
    result
}

pub fn reset(paths: &Paths) -> Result<String> {
    apply(paths, KNOWN.iter().map(|(k, _, d)| (k.to_string(), *d)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> Paths {
        let root = std::env::temp_dir().join(format!("ds-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        Paths { root }
    }

    fn map(v: &[(&str, u16)]) -> BTreeMap<String, u16> {
        v.iter().map(|(k, p)| (k.to_string(), *p)).collect()
    }

    #[test]
    fn validation_rejects_bad_input() {
        let p = tmp("ports-validate");
        assert!(validate(&p, &map(&[("apache", 0)])).is_err());
        assert!(validate(&p, &map(&[("nginx", 8080)])).is_err());
        let dup = validate(&p, &map(&[("apache", 3306)])).unwrap_err().to_string();
        assert!(dup.contains("twice"), "{dup}");
        assert!(validate(&p, &map(&[("apache", 18080), ("apache-ssl", 18443), ("mariadb", 13307)])).is_ok());
    }

    #[test]
    fn apply_saves_overrides_and_reset_removes_them() {
        let p = tmp("ports-apply");
        p.ensure().unwrap();
        let r = apply(&p, map(&[("apache", 18081), ("mariadb", 13308)])).unwrap();
        assert!(r.contains("apache: port 80 -> 18081") && r.contains("mariadb: port 3306 -> 13308"), "{r}");
        assert_eq!((settings::http_port(&p), settings::db_port(&p)), (18081, 13308));
        assert_eq!(apply(&p, map(&[("apache", 18081)])).unwrap(), "Ports are unchanged");

        // Reset refuses default ports that another program uses, such as a running Apache.
        if services::port_open(80) || services::port_open(3306) {
            assert!(reset(&p).is_err());
            assert_eq!((settings::http_port(&p), settings::db_port(&p)), (18081, 13308));
            return;
        }
        reset(&p).unwrap();
        assert_eq!((settings::http_port(&p), settings::db_port(&p)), (80, 3306));
        assert!(Settings::load(&p).ports.is_empty(), "Defaults are not stored");
    }

    #[test]
    fn node_site_ports_are_listed_and_changed_in_the_site() {
        let p = tmp("ports-node");
        p.ensure().unwrap();
        Site {
            name: "app".into(),
            domain: "app.test".into(),
            path: p.root.join("www/app"),
            docroot: String::new(),
            php: String::new(),
            extensions: vec![],
            ini: Default::default(),
            proxy: Some(15173),
            dev_cmd: Some("npm run dev -- --port {port}".into()),
            profile: String::new(),
            frontend_error: None,
            jobs: Default::default(),
            runtimes: Default::default(),
            services: Vec::new(),
            database: None,
        }
        .save(&p)
        .unwrap();
        let node = list(&p).into_iter().find(|i| i.key == "node-app").expect("The dev server port must be listed");
        assert!(node.node && node.current == 15173);
        assert!(validate(&p, &map(&[("node-app", 3306)])).is_err(), "The database port is already assigned");

        let r = apply(&p, map(&[("node-app", 15174)])).unwrap();
        assert!(r.contains("node-app: port 15173 -> 15174"), "{r}");
        assert_eq!(Site::load(&p, "app").unwrap().proxy, Some(15174));
        assert!(std::fs::read_to_string(p.vhosts_dir().join("app.conf")).unwrap().contains("127.0.0.1:15174"));
    }
}
