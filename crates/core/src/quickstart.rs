//! First-run installation of the components that a PHP site needs.

use std::collections::BTreeSet;

use anyhow::{bail, Result};
use reqwest::blocking::Client;

use crate::{apache, manifest::{self, Manifest}, paths::Paths, php, tools, vcredist};

/// Components in installation order.
pub const COMPONENTS: &[&str] = &["apache", "php", "mariadb", "mailpit", "tools"];
/// A mature branch that the PHP templates support.
pub const PHP_BRANCH: &str = "8.4";

/// Install the selected components one by one. A failure does not stop the others.
/// `report` receives the component and its state: started, done, permission or failed.
pub fn install(paths: &Paths, client: &Client, names: &[String], report: impl Fn(&str, &str)) -> Result<()> {
    if let Some(unknown) = names.iter().find(|name| !COMPONENTS.contains(&name.as_str())) {
        bail!("Unknown component {unknown}. Choose from: {}", COMPONENTS.join(", "));
    }
    let wanted: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    let mut failed = Vec::new();
    for name in COMPONENTS.iter().filter(|name| wanted.is_empty() || wanted.contains(*name)) {
        report(name, "started");
        match install_one(paths, client, name) {
            Ok(()) => report(name, "done"),
            Err(error) => {
                eprintln!("{name}: {error:#}");
                report(name, if error.is::<vcredist::Declined>() { "permission" } else { "failed" });
                failed.push(*name);
            }
        }
    }
    if !failed.is_empty() {
        bail!("Not installed: {}. Retry to install only these", failed.join(", "));
    }
    Ok(())
}

fn install_one(paths: &Paths, client: &Client, name: &str) -> Result<()> {
    match name {
        "php" => {
            // Any installed version is enough to start.
            let branch = php::default_branch(paths).unwrap_or_else(|| PHP_BRANCH.to_string());
            if php::installed_version(paths, &branch).is_none() {
                println!("Downloading PHP {branch}...");
                let version = php::install(paths, client, &branch, None)?;
                println!("Installed PHP {version}");
            }
            vcredist::ensure_for(paths, client, &paths.php_dir(&branch).join("php.exe"))?;
        }
        "tools" => tools::install_all(paths, client)?,
        _ => {
            let installed = manifest::find_installed(paths, name).ok().filter(manifest::exe_ok);
            match installed {
                // Apache may still need mod_fcgid or the Microsoft runtime after an interrupted installation.
                Some(package) if name != "apache" || package.root.join("modules").join("mod_fcgid.so").is_file() => {
                    manifest::ensure_runtime(paths, client, &package.manifest, &package.root)?;
                }
                _ if name == "apache" => {
                    apache::install(paths, client, None, None)?;
                }
                _ => {
                    println!("Downloading {name}...");
                    let m = Manifest::parse(manifest::builtin(name).expect("built-in manifest"))?;
                    let root = manifest::install(paths, client, &m, None)?;
                    manifest::ensure_runtime(paths, client, &m, &root)?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_components_are_rejected_before_any_work() {
        let paths = Paths { root: std::env::temp_dir().join(format!("ds-test-{}-quickstart", std::process::id())) };
        let client = crate::download::http_client().unwrap();
        let result = install(&paths, &client, &["apache".into(), "nginx".into()], |_, _| panic!("Nothing must start"));
        assert!(result.unwrap_err().to_string().contains("nginx"));
        assert!(!paths.root.exists());
    }

    #[test]
    fn packages_have_built_in_manifests() {
        for name in COMPONENTS.iter().filter(|name| !matches!(**name, "php" | "tools")) {
            assert!(manifest::builtin(name).is_some(), "{name}");
        }
    }
}
