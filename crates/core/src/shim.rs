//! The PHP, Composer, and WP-CLI shims are apler-ds.exe invoked under different names.
//! The current directory determines which PHP version and php.ini to load.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::{paths::Paths, php, site::Site};

pub const TOOLS: &[&str] = &["php", "composer", "wp"];

#[derive(Debug, Clone)]
pub struct Resolved {
    pub branch: String,
    pub php_dir: PathBuf,
    /// PHPRC points to the site configuration inside a site, or to the branch configuration elsewhere.
    pub ini_dir: PathBuf,
    /// Selection reason shown by apler-ds php which.
    pub reason: String,
}

fn norm(p: &str) -> String {
    p.trim_start_matches(r"\\?\").replace('\\', "/").trim_end_matches('/').to_lowercase()
}

/// Check whether child is within parent or equal to it, ignoring case and slash style.
pub fn is_inside(child: &str, parent: &str) -> bool {
    let (c, p) = (norm(child), norm(parent));
    !p.is_empty() && (c == p || c.starts_with(&format!("{p}/")))
}

pub fn resolve(paths: &Paths, cwd: &Path) -> Result<Resolved> {
    let cwd_s = cwd.to_string_lossy().to_string();

    // Use the deepest matching site's PHP version and configuration.
    let sites = Site::load_all(paths).unwrap_or_default();
    let site = sites
        .iter()
        .filter(|s| s.proxy.is_none() && !s.php.is_empty() && is_inside(&cwd_s, &s.path.to_string_lossy()))
        .max_by_key(|s| s.path.to_string_lossy().len());
    let (branch, site_name, reason) = if let Some(s) = site {
        (s.php.clone(), Some(s.name.clone()), format!("site {}", s.name))
    } else if let Some((b, file)) = find_php_version_file(cwd) {
        (b, None, format!("file {}", file.display()))
    } else if let Some(b) = php::default_branch(paths) {
        (b, None, "default version".to_string())
    } else {
        bail!("No PHP versions are installed (apler-ds php install 8.3)");
    };

    let php_dir = paths.php_dir(&branch);
    if !php_dir.join("VERSION").exists() {
        bail!("PHP {branch} is not installed (apler-ds php install {branch}). Selected by: {reason}");
    }
    let site_ini = site_name.map(|n| paths.php_ini_dir(&n)).filter(|d| d.join("php.ini").exists());
    Ok(Resolved { ini_dir: site_ini.unwrap_or_else(|| php_dir.clone()), php_dir, branch, reason })
}

/// Search ancestor directories for .php-version containing a branch such as 8.3.
fn find_php_version_file(start: &Path) -> Option<(String, PathBuf)> {
    for dir in start.ancestors() {
        let f = dir.join(".php-version");
        if let Ok(text) = std::fs::read_to_string(&f) {
            let branch: String = text.trim().split('.').take(2).collect::<Vec<_>>().join(".");
            if !branch.is_empty() {
                return Some((branch, f));
            }
        }
    }
    None
}

/// Check whether PATH contains a directory, ignoring case and slash style.
pub fn dir_listed(path_var: &std::ffi::OsStr, dir: &str) -> bool {
    std::env::split_paths(path_var).any(|d| norm(&d.to_string_lossy()) == norm(dir))
}

/// Windows tools such as tar, unzip, and git resolve through PATH.
/// Add System32 if the launching process omitted it from PATH.
pub fn with_system_path(cmd: &mut Command) {
    #[cfg(windows)]
    {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let sys32 = format!(r"{root}\System32");
        let cur = std::env::var_os("PATH").unwrap_or_default();
        if !dir_listed(&cur, &sys32) {
            let mut dirs: Vec<std::path::PathBuf> = std::env::split_paths(&cur).collect();
            dirs.push(sys32.into());
            dirs.push(root.into());
            if let Ok(joined) = std::env::join_paths(dirs) {
                cmd.env("PATH", joined);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

pub fn with_project_runtimes(cmd: &mut Command, paths: &Paths, site: &Site) -> Result<()> {
    let mut prepend = Vec::new();
    for (name, version) in &site.runtimes {
        let home = crate::tools::runtime_home(paths, name == "node", version)
            .with_context(|| format!("{name} {version} is not installed"))?;
        if name == "python" {
            let venv = site.path.join(".venv").join(if cfg!(windows) { "Scripts" } else { "bin" });
            if venv.is_dir() {
                cmd.env("VIRTUAL_ENV", site.path.join(".venv"));
                prepend.push(venv);
            }
        }
        prepend.push(home);
    }
    if !prepend.is_empty() {
        with_system_path(cmd);
        let path = cmd.get_envs().find(|(key, _)| *key == "PATH").and_then(|(_, value)| value.map(OsString::from))
            .or_else(|| std::env::var_os("PATH")).unwrap_or_default();
        cmd.env("PATH", std::env::join_paths(prepend.into_iter().chain(std::env::split_paths(&path)))?);
    }
    Ok(())
}

/// Build the command for PHP, Composer, or WP-CLI.
pub fn build_command(paths: &Paths, tool: &str, args: Vec<OsString>, cwd: &Path) -> Result<Command> {
    let r = resolve(paths, cwd)?;
    let exe = r.php_dir.join(if cfg!(windows) { "php.exe" } else { "php" });
    let mut cmd = Command::new(exe);
    cmd.env("PHPRC", &r.ini_dir);
    with_system_path(&mut cmd);
    match tool {
        "php" => {}
        "composer" | "wp" => {
            let phar = paths.tools_dir().join(if tool == "composer" { "composer.phar" } else { "wp-cli.phar" });
            if !phar.exists() {
                bail!("{} was not found. Run apler-ds tools install", phar.display());
            }
            if tool == "wp" {
                // Suppress repeated WP-CLI dependency deprecation warnings on newer PHP.
                cmd.arg("-d").arg("error_reporting=8191"); // E_ALL & ~E_DEPRECATED & ~E_USER_DEPRECATED
                // Pass PHP arguments to WP-CLI subprocesses, including core install.
                cmd.env("WP_CLI_PHP_ARGS", "-d error_reporting=8191");
            }
            cmd.arg(phar);
        }
        other => bail!("Unknown tool: {other}"),
    }
    cmd.args(args);
    Ok(cmd)
}

/// Run the tool and return its exit code.
pub fn run(tool: &str, args: Vec<OsString>) -> Result<i32> {
    let paths = Paths::discover()?;
    let cwd = std::env::current_dir().context("Could not determine the current directory")?;
    let status = build_command(&paths, tool, args, &cwd)?.status().with_context(|| format!("Could not start {tool}"))?;
    Ok(status.code().unwrap_or(1))
}

/// Return the tool name if invoked as php, composer, or wp.
pub fn invoked_as() -> Option<&'static str> {
    let exe = std::env::current_exe().ok()?;
    let stem = exe.file_stem()?.to_string_lossy().to_lowercase();
    TOOLS.iter().copied().find(|t| *t == stem)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ds-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn fake_php(paths: &Paths, branch: &str) {
        let d = paths.php_dir(branch);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("VERSION"), format!("{branch}.0")).unwrap();
    }

    #[test]
    fn inside_check_ignores_case_and_slash_style() {
        assert!(is_inside(r"C:\WWW\Shop\sub", "c:/www/shop"));
        assert!(is_inside("C:/www/shop", r"C:\www\shop\"));
        assert!(!is_inside("C:/www/shop2", "C:/www/shop"));
        assert!(!is_inside("C:/www", ""));
    }

    #[test]
    fn path_membership_ignores_case_and_slashes() {
        // join_paths uses the platform's separator so the test is portable.
        let var = std::env::join_paths(["tools", "WINDOWS/System32/"]).unwrap();
        assert!(dir_listed(&var, r"windows\system32"));
        assert!(!dir_listed(&var, "windows"));
    }

    #[test]
    fn wp_runs_with_deprecations_hidden() {
        let root = tmp("wpcmd");
        let paths = Paths { root: root.join("ds") };
        paths.ensure().unwrap();
        fake_php(&paths, "8.3");
        std::fs::write(paths.tools_dir().join("wp-cli.phar"), "x").unwrap();
        let cmd = build_command(&paths, "wp", vec!["--info".into()], &root).unwrap();
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().to_string()).collect();
        assert_eq!(args[0], "-d");
        assert_eq!(args[1], "error_reporting=8191");
        assert!(args[2].ends_with("wp-cli.phar") && args[3] == "--info");
        assert!(cmd.get_envs().any(|(k, v)| k == "WP_CLI_PHP_ARGS" && v.map_or(false, |v| v.to_string_lossy().contains("error_reporting=8191"))));
    }

    #[test]
    fn site_wins_then_version_file_then_default() {
        let root = tmp("resolve");
        let paths = Paths { root: root.join("ds") };
        paths.ensure().unwrap();
        fake_php(&paths, "8.2");
        fake_php(&paths, "8.3");
        fake_php(&paths, "8.4");

        let www = root.join("www");
        std::fs::create_dir_all(www.join("shop/sub")).unwrap();
        std::fs::create_dir_all(www.join("lib")).unwrap();
        Site {
            name: "shop".into(),
            domain: "shop.test".into(),
            path: www.join("shop"),
            docroot: String::new(),
            php: "8.2".into(),
            proxy: None,
            dev_cmd: None,
            profile: String::new(),
            frontend_error: None,
            jobs: Default::default(),
            runtimes: Default::default(),
            services: Vec::new(),
            database: None,
            extensions: vec![],
            ini: Default::default(),
        }
        .save(&paths)
        .unwrap();

        // Inside a site, use its chosen version.
        let r = resolve(&paths, &www.join("shop/sub")).unwrap();
        assert_eq!(r.branch, "8.2");
        // Outside sites, use the latest version when there is no override.
        assert_eq!(resolve(&paths, &www.join("lib")).unwrap().branch, "8.4");
        // .php-version overrides the default.
        std::fs::write(www.join("lib/.php-version"), "8.3.5\n").unwrap();
        assert_eq!(resolve(&paths, &www.join("lib")).unwrap().branch, "8.3");
        // apler-ds php use changes the default.
        php::set_default(&paths, "8.2").unwrap();
        assert_eq!(resolve(&paths, &root).unwrap().branch, "8.2");
        // Use the site configuration when it exists.
        std::fs::create_dir_all(paths.php_ini_dir("shop")).unwrap();
        std::fs::write(paths.php_ini_dir("shop").join("php.ini"), "").unwrap();
        assert_eq!(resolve(&paths, &www.join("shop")).unwrap().ini_dir, paths.php_ini_dir("shop"));
    }

    #[test]
    fn composer_command_points_to_phar_and_sets_phprc() {
        let root = tmp("cmd");
        let paths = Paths { root: root.join("ds") };
        paths.ensure().unwrap();
        fake_php(&paths, "8.3");
        assert!(build_command(&paths, "composer", vec![], &root).is_err(), "Missing composer.phar must produce an error");
        std::fs::write(paths.tools_dir().join("composer.phar"), "x").unwrap();
        let cmd = build_command(&paths, "composer", vec!["install".into()], &root).unwrap();
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().to_string()).collect();
        assert!(args[0].ends_with("composer.phar"));
        assert_eq!(args[1], "install");
        assert!(cmd.get_envs().any(|(k, v)| k == "PHPRC" && v.is_some()));
    }
}
