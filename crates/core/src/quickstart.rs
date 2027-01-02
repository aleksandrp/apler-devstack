//! First-run installation of the components that a PHP site needs.

use anyhow::{bail, Result};
use reqwest::blocking::Client;

use crate::{apache, manifest::{self, Manifest}, paths::Paths, php, tools, vcredist};

/// The recommended set, installed if no components are named. Node.js is optional.
pub const DEFAULT: &[&str] = &["apache", "php", "mariadb", "mailpit", "tools"];
/// A mature branch that the PHP templates support.
pub const PHP_BRANCH: &str = "8.4";

/// Put the components in installation order and reject unknown ones before any work.
fn plan(names: &[String]) -> Result<Vec<&str>> {
    let databases = manifest::builtin_databases();
    let order = |name: &str| match name {
        "apache" => Some(0),
        "php" => Some(1),
        "node" => Some(3),
        "mailpit" => Some(4),
        "tools" => Some(5),
        _ if databases.contains(&name) => Some(2),
        _ => name.strip_prefix("php@").filter(|branch| {
            branch.split('.').count() == 2 && branch.split('.').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
                && php::branch_key(branch) >= php::MIN_BRANCH
        }).map(|_| 1),
    };
    let mut wanted: Vec<&str> = if names.is_empty() { DEFAULT.to_vec() } else { names.iter().map(String::as_str).collect() };
    if let Some(unknown) = wanted.iter().find(|name| order(name).is_none()) {
        bail!("Unknown component {unknown}. Choose from: apache, php or php@{PHP_BRANCH}, {}, node, mailpit, tools", databases.join(", "));
    }
    wanted.sort_by_key(|name| order(name));
    wanted.dedup();
    Ok(wanted)
}

/// Install the selected components one by one. A failure does not stop the others.
/// `report` receives the component without its version and its state: started, done, permission or failed.
pub fn install(paths: &Paths, client: &Client, names: &[String], report: impl Fn(&str, &str)) -> Result<()> {
    let wanted = plan(names)?;
    let mut failed = Vec::new();
    for component in wanted {
        let (name, version) = component.split_once('@').map_or((component, None), |(name, version)| (name, Some(version)));
        report(name, "started");
        match install_one(paths, client, name, version) {
            Ok(()) => report(name, "done"),
            Err(error) => {
                eprintln!("{name}: {error:#}");
                report(name, if error.is::<vcredist::Declined>() { "permission" } else { "failed" });
                failed.push(name);
            }
        }
    }
    if !failed.is_empty() {
        bail!("Not installed: {}. Retry to install only these", failed.join(", "));
    }
    Ok(())
}

fn install_one(paths: &Paths, client: &Client, name: &str, version: Option<&str>) -> Result<()> {
    match name {
        "php" => {
            // Any installed version is enough unless a certain one was chosen.
            let branch = version.map(str::to_string).or_else(|| php::default_branch(paths)).unwrap_or_else(|| PHP_BRANCH.to_string());
            if php::installed_version(paths, &branch).is_none() {
                println!("Downloading PHP {branch}...");
                let version = php::install(paths, client, &branch, None)?;
                println!("Installed PHP {version}");
            }
            vcredist::ensure_for(paths, client, &paths.php_dir(&branch).join("php.exe"))?;
        }
        // The version that new projects use. Others are available in Environment.
        "node" => {
            println!("Downloading Node.js...");
            tools::install_managed_node(paths, client)?;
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
    fn components_are_ordered_and_checked() {
        let plan = |names: &[&str]| plan(&names.iter().map(|name| name.to_string()).collect::<Vec<_>>()).map(|plan| plan.join(" "));
        assert_eq!(plan(&["tools", "mysql", "php@8.2", "apache"]).unwrap(), "apache php@8.2 mysql tools");
        assert_eq!(plan(&[]).unwrap(), DEFAULT.join(" "));
        for bad in ["php@7.4", "php@../x", "php@8", "php@8.", "node@22", "redis"] {
            assert!(plan(&[bad]).is_err(), "{bad}");
        }
    }
}
