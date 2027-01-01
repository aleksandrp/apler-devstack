use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{bail, ensure, Context, Result};

use crate::{manifest, paths::Paths, php, render, services, shim, site::Site, tools};

/// Require an exact path below the managed root. Reject links and junctions in
/// the path so a redirected packages or tools directory cannot remove external files.
fn managed_path(paths: &Paths, target: &Path) -> Result<PathBuf> {
    let relative = target.strip_prefix(&paths.root)?;
    let root = paths.root.canonicalize()?;
    ensure!(
        relative
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
            && !relative.as_os_str().is_empty(),
        "Invalid component path"
    );
    let resolved = target
        .canonicalize()
        .with_context(|| format!("Cannot locate {}", target.display()))?;
    ensure!(
        resolved == root.join(relative),
        "Refusing to remove redirected path {}",
        target.display()
    );
    Ok(resolved)
}

fn remove_tree(paths: &Paths, target: &Path) -> Result<()> {
    let path = managed_path(paths, target)?;
    // Detach the installation first. Inventory must never see a partially removed package.
    let pending = paths.root.canonicalize()?.join(format!(
        ".uninstall-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    fs::rename(&path, &pending)
        .with_context(|| format!("Close programs using {} and retry", path.display()))?;
    fs::remove_dir_all(&pending).with_context(|| format!("Component detached. Close programs using {} and remove that directory to finish cleanup", pending.display()))
}

fn check_sites(sites: Vec<String>, name: &str) -> Result<()> {
    ensure!(
        sites.is_empty(),
        "{name} is used by these sites: {}. Change their runtime or unregister them first.",
        sites.join(", ")
    );
    Ok(())
}

pub fn uninstall(paths: &Paths, kind: &str, name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name != "."
            && name != ".."
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
        "Invalid component name"
    );
    let _lock = crate::util::operation_lock(paths)?;
    match kind {
        "package" => {
            ensure!(
                !name.eq_ignore_ascii_case("php"),
                "Select a PHP branch to uninstall"
            );
            let inst = manifest::installed(paths)
                .into_iter()
                .find(|i| i.manifest.name == name)
                .context("Package is not installed")?;
            check_sites(
                Site::load_all(paths)?.into_iter().filter(|site|
                    site.services.iter().any(|service| service == name) ||
                    site.database.as_ref().is_some_and(|db| db.server == name))
                    .map(|site| site.name).collect(),
                name,
            )?;
            let dir = paths.root.join("packages").join(name);
            ensure!(
                inst.root.parent() == Some(dir.as_path()),
                "Package directory does not match manifest"
            );
            managed_path(paths, &dir)?;
            if inst.manifest.run.is_some() {
                services::stop(paths, &inst)?;
            }
            remove_tree(paths, &dir)?;
        }
        "site-service" => {
            let inst = manifest::site_services(paths)
                .into_iter()
                .find(|i| i.manifest.name == name)
                .context("Site service is not registered")?;
            let mut site = Site::load(
                paths,
                name.strip_prefix("node-").context("Invalid site service")?,
            )?;
            services::stop(paths, &inst)?;
            // An explicit empty command suppresses legacy automatic Vite detection.
            site.dev_cmd = Some(String::new());
            site.save(paths)?;
        }
        "php" => {
            ensure!(
                php::installed_branches(paths)
                    .iter()
                    .any(|branch| branch == name),
                "PHP {name} is not installed"
            );
            check_sites(
                Site::load_all(paths)?
                    .into_iter()
                    .filter(|s| s.php == name && s.proxy.is_none())
                    .map(|s| s.name)
                    .collect(),
                &format!("PHP {name}"),
            )?;
            let selected = fs::read_to_string(paths.default_php_file()).ok();
            remove_tree(paths, &paths.php_dir(name))?;
            if selected.as_ref().is_some_and(|s| s.trim() == name) {
                fs::remove_file(paths.default_php_file())?;
            }
        }
        "node-version" | "python-version" => {
            let node = kind == "node-version";
            ensure!(tools::runtime_versions(paths, node).iter().any(|version| version == name), "Runtime version is not installed");
            let dir = tools::runtime_home(paths, node, name).context("Runtime directory was not found")?;
            let runtime = if node { "node" } else { "python" };
            check_sites(Site::load_all(paths)?.into_iter().filter(|site| {
                if site.runtimes.get(runtime).is_some_and(|version| version == name) { return true; }
                if node {
                    site.effective_dev_cmd().and_then(|cmd| crate::templates::split_args(&cmd).ok())
                        .and_then(|cmd| cmd.into_iter().next())
                        .is_some_and(|exe| shim::is_inside(&exe, &dir.to_string_lossy()))
                } else {
                    fs::read_to_string(site.path.join(".venv/pyvenv.cfg")).is_ok_and(|config| config.lines().any(|line|
                        line.split_once('=').is_some_and(|(key, value)| key.trim() == "home" && shim::is_inside(value.trim(), &dir.to_string_lossy()))))
                }
            }).map(|site| site.name).collect(), name)?;
            remove_tree(paths, &dir)?;
        }
        "tool" => match name {
            "composer" | "wp-cli" => {
                let file = paths.tools_dir().join(format!("{name}.phar"));
                fs::remove_file(managed_path(paths, &file)?)?;
            }
            "cacert" => {
                for file in [paths.ca_bundle(), paths.cacert()] {
                    if file.exists() {
                        fs::remove_file(managed_path(paths, &file)?)?;
                    }
                }
                for branch in php::installed_branches(paths) {
                    php::write_base_ini(paths, &branch)?;
                }
                render::render_all(paths)?;
            }
            "node" | "python" => {
                let dir = if name == "node" {
                    paths.tools_dir().join(tools::MANAGED_NODE_RELEASE)
                } else {
                    paths.tools_dir().join("python")
                };
                let sites = Site::load_all(paths)?
                    .into_iter()
                    .filter(|s| {
                        if let Some(version) = s.runtimes.get(name) {
                            if tools::runtime_home(paths, name == "node", version).is_some_and(|home|
                                shim::is_inside(&home.to_string_lossy(), &dir.to_string_lossy())) {
                                return true;
                            }
                        }
                        if name == "node" {
                            s.effective_dev_cmd()
                                .and_then(|cmd| crate::templates::split_args(&cmd).ok())
                                .and_then(|args| args.into_iter().next())
                                .is_some_and(|exe| shim::is_inside(&exe, &dir.to_string_lossy()))
                        } else {
                            fs::read_to_string(s.path.join(".venv/pyvenv.cfg")).is_ok_and(|cfg| {
                                cfg.lines().filter_map(|line| line.split_once('=')).any(
                                    |(key, value)| {
                                        key.trim() == "home"
                                            && shim::is_inside(value.trim(), &dir.to_string_lossy())
                                    },
                                )
                            })
                        }
                    })
                    .map(|s| s.name)
                    .collect();
                check_sites(sites, name)?;
                remove_tree(paths, &dir)?;
            }
            _ => bail!("Unknown managed tool: {name}"),
        },
        _ => bail!("Unknown component type: {kind}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Fixture(Paths);
    impl Fixture {
        fn new() -> Self {
            let suffix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let paths = Paths {
                root: std::env::temp_dir().join(format!(
                    "devstack-uninstall-{}-{suffix}",
                    std::process::id()
                )),
            };
            paths.ensure().unwrap();
            Self(paths)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0.root);
        }
    }

    #[test]
    fn database_uninstall_keeps_cluster_and_other_packages() {
        let fixture = Fixture::new();
        let p = &fixture.0;
        for id in ["postgres18", "postgres19"] {
            let m = manifest::Manifest::parse(manifest::builtin(id).unwrap()).unwrap();
            let dir = p.package_dir(id, &m.version);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(manifest::INSTALLED_MANIFEST), m.raw).unwrap();
        }
        let cluster = p.data_dir("postgres18");
        fs::create_dir_all(&cluster).unwrap();
        fs::write(cluster.join("PG_VERSION"), "18").unwrap();
        uninstall(p, "package", "postgres18").unwrap();
        assert_eq!(
            fs::read_to_string(cluster.join("PG_VERSION")).unwrap(),
            "18"
        );
        assert_eq!(manifest::installed(p).len(), 1);
        assert!(manifest::find_installed(p, "postgres19").is_ok());
        assert!(uninstall(p, "tool", "../packages").is_err());
    }

    #[test]
    fn php_respects_registered_sites_and_reselects_default() {
        let fixture = Fixture::new();
        let p = &fixture.0;
        for branch in ["8.3", "8.4"] {
            fs::create_dir_all(p.php_dir(branch)).unwrap();
            fs::write(p.php_dir(branch).join("VERSION"), branch).unwrap();
        }
        php::set_default(p, "8.4").unwrap();
        let mut site: Site =
            toml::from_str("name='shop'\ndomain='shop.test'\npath='shop'\nphp='8.4'").unwrap();
        site.save(p).unwrap();
        assert!(uninstall(p, "php", "8.4")
            .unwrap_err()
            .to_string()
            .contains("shop"));
        site.php = "8.3".into();
        site.save(p).unwrap();
        uninstall(p, "php", "8.4").unwrap();
        assert_eq!(php::default_branch(p).as_deref(), Some("8.3"));
        assert!(!p.php_dir("8.4").exists());
    }

    #[test]
    fn removing_legacy_site_service_preserves_project_and_proxy() {
        let fixture = Fixture::new();
        let p = &fixture.0;
        let mut site: Site =
            toml::from_str("name='demo'\ndomain='demo.test'\npath='demo'\nproxy=3001").unwrap();
        site.path = p.root.join("demo");
        fs::create_dir(&site.path).unwrap();
        fs::write(
            site.path.join("package.json"),
            r#"{"scripts":{"dev":"vite"}}"#,
        )
        .unwrap();
        site.save(p).unwrap();
        uninstall(p, "site-service", "node-demo").unwrap();
        assert!(site.path.join("package.json").is_file());
        assert_eq!(Site::load(p, "demo").unwrap().proxy, Some(3001));
        assert!(manifest::site_services(p).is_empty());
    }
}
