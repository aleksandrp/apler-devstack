use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

use crate::paths::Paths;

pub const DEFAULT_DEV_CMD: &str = "npm run dev -- --host 127.0.0.1 --port {port} --strictPort";

#[derive(Serialize)]
pub struct ProjectFolder {
    pub name: String,
    pub recipe: &'static str,
    pub docroot: String,
    pub mode: &'static str,
    pub dev_command: &'static str,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ProjectDatabase {
    pub server: String,
    pub name: String,
}

pub fn inspect_folder(path: &Path) -> Result<ProjectFolder> {
    ensure!(path.is_absolute() && path.is_dir(), "project_folder_missing");
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
    let name: String = name.chars().map(|c| if c.is_ascii_lowercase() || c.is_ascii_digit() { c } else { '-' }).collect();
    let docroot = ["", "public", "web", "wordpress", "upload"]
        .into_iter()
        .find(|dir| path.join(dir).join("wp-includes/version.php").is_file())
        .or_else(|| ["public", "web", "upload"].into_iter().find(|dir| path.join(dir).join("index.php").is_file()))
        .unwrap_or_default();
    let directory = path.join(docroot);
    let recipe = crate::project_info::detect_recipe(path, &directory);
    let package = std::fs::read(path.join("package.json")).ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let is_vite = package.as_ref().is_some_and(|p| p["devDependencies"]["vite"].is_string() || p["dependencies"]["vite"].is_string());
    let has_dev = package.as_ref().is_some_and(|p| p["scripts"]["dev"].is_string());
    let (mode, dev_command) = if directory.join("index.php").is_file() || matches!(recipe, "wordpress" | "prestashop" | "laravel" | "symfony" | "drupal" | "opencart" | "grav" | "sylius") {
        ("php", "")
    } else if matches!(recipe, "django" | "wagtail") {
        ("proxy", "./.venv/Scripts/python.exe manage.py runserver 127.0.0.1:{port} --noreload")
    } else if has_dev && recipe == "nextjs" {
        ("proxy", "npm run dev -- --hostname 127.0.0.1 --port {port}")
    } else if has_dev && recipe == "astro" {
        ("proxy", "npm run dev -- --host 127.0.0.1 --port {port}")
    } else if has_dev && is_vite {
        ("proxy", DEFAULT_DEV_CMD)
    } else if has_dev || path.join("pyproject.toml").is_file() {
        ("proxy", "")
    } else {
        ("static", "")
    };
    Ok(ProjectFolder { name: name.trim_matches('-').into(), recipe, docroot: docroot.into(), mode, dev_command })
}

/// Site settings stored in sites/<name>.toml.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Site {
    pub name: String,
    pub domain: String,
    pub path: PathBuf,
    /// Document root subdirectory: public for Laravel, web for Drupal, empty for WordPress and PrestaShop.
    #[serde(default)]
    pub docroot: String,
    /// PHP branch, such as 8.3. Empty for static sites and reverse proxies.
    #[serde(default)]
    pub php: String,
    /// If set, proxy the site to a dev server on this port.
    #[serde(default)]
    pub proxy: Option<u16>,
    /// Run the configured dev server as node-<site>. The {port} placeholder is the proxy port.
    #[serde(default)]
    pub dev_cmd: Option<String>,
    /// PHP extension and settings profile. Empty uses the default profile.
    #[serde(default)]
    pub profile: String,
    /// The Laravel frontend build was interrupted or failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontend_error: Option<String>,
    /// Extensions to enable in addition to the defaults.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// php.ini overrides.
    #[serde(default)]
    pub ini: BTreeMap<String, String>,
    /// Explicit project processes, started individually by the developer.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub jobs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub runtimes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<ProjectDatabase>,
}

fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-') {
        bail!("Site names allow only a-z, 0-9, and '-' (got {name:?})");
    }
    Ok(())
}

impl Site {
    /// Register an existing project. Roll back only DevStack-owned files if rendering fails.
    pub fn attach(&mut self, paths: &Paths, managed_proxy: bool) -> Result<()> {
        self.domain.make_ascii_lowercase();
        self.validate()?;
        validate_domain(&self.domain)?;
        let relative = Path::new(&self.docroot);
        ensure!(relative.components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir)),
            "The document root must be inside the project folder");
        self.path = std::path::absolute(&self.path)?;
        let project = self.path.canonicalize()?;
        let docroot = self.document_root().canonicalize()?;
        ensure!(project.is_dir() && docroot.is_dir() && docroot.starts_with(&project),
            "The document root must be a directory inside the project folder");
        paths.ensure()?;
        let _lock = crate::util::operation_lock(paths)?;
        self.require_php(paths)?;
        if managed_proxy {
            self.proxy = Some(crate::templates::automatic_proxy_port(paths)?);
        }
        ensure!(self.proxy != Some(0), "Proxy port must be greater than zero");
        ensure!(self.proxy.is_none() || self.php.is_empty(), "Choose either PHP or a proxy");
        ensure!(self.dev_cmd.as_deref().is_none_or(|cmd| cmd.contains("{port}") || !managed_proxy),
            "The development command must contain {{port}} when DevStack selects the port");
        for existing in Self::load_valid(paths).0 {
            ensure!(!existing.domain.eq_ignore_ascii_case(&self.domain), "Domain {} is already registered", self.domain);
            ensure!(existing.path.canonicalize().ok().as_ref() != Some(&project), "This folder is already registered as {}", existing.name);
            ensure!(self.proxy.is_none() || self.proxy != existing.proxy, "This proxy port is already assigned");
        }
        if self.database.is_none() {
            self.database = crate::project_info::local_database(paths, self);
        }
        let file = paths.sites_dir().join(format!("{}.toml", self.name));
        let data = toml::to_string_pretty(self)?;
        let mut output = std::fs::OpenOptions::new().write(true).create_new(true).open(&file)
            .with_context(|| format!("Could not register site {}", self.name))?;
        let written = output.write_all(data.as_bytes());
        drop(output);
        let result = written.map_err(anyhow::Error::from).and_then(|_| crate::render::render_all(paths));
        if let Err(error) = result {
            std::fs::remove_file(file).context("Could not roll back site registration")?;
            let _ = crate::render::render_all(paths);
            return Err(error);
        }
        Ok(())
    }

    /// Use the configured dev server command. For older proxy sites without one, use the Vite default
    /// if the project has a dev script in package.json.
    pub fn effective_dev_cmd(&self) -> Option<String> {
        if let Some(c) = &self.dev_cmd {
            return (!c.trim().is_empty()).then(|| c.clone());
        }
        self.proxy?;
        let pkg = std::fs::read_to_string(self.path.join("package.json")).ok()?;
        pkg.contains("\"dev\"").then(|| DEFAULT_DEV_CMD.to_string())
    }

    pub fn document_root(&self) -> PathBuf {
        if self.docroot.is_empty() { self.path.clone() } else { self.path.join(&self.docroot) }
    }

    pub fn validate(&self) -> Result<()> {
        validate_name(&self.name)?;
        for job in self.jobs.keys() {
            validate_name(job)?;
        }
        ensure!(self.runtimes.keys().all(|runtime| matches!(runtime.as_str(), "node" | "python")), "Invalid project runtime");
        if !self.domain.ends_with(".test") {
            bail!("The domain must end in .test (got {})", self.domain);
        }
        Ok(())
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        self.validate()?;
        paths.ensure()?;
        let file = paths.sites_dir().join(format!("{}.toml", self.name));
        crate::util::write_atomic(&file, toml::to_string_pretty(self)?)
    }

    /// Fail if the site's PHP version is not installed.
    fn require_php(&self, paths: &Paths) -> Result<()> {
        ensure!(self.php.is_empty() || self.proxy.is_some() || paths.php_dir(&self.php).join("php-cgi.exe").is_file(),
            "PHP {} is not installed (apler-ds php install {})", self.php, self.php);
        Ok(())
    }

    pub fn save_and_render(&self, paths: &Paths) -> Result<()> {
        let _lock = crate::util::operation_lock(paths)?;
        let previous = Self::load(paths, &self.name)?;
        if self.php != previous.php {
            self.require_php(paths)?;
        }
        self.save(paths)?;
        if let Err(error) = crate::render::render_all(paths) {
            previous.save(paths).context("Could not restore the previous site configuration")?;
            let _ = crate::render::render_all(paths);
            return Err(error);
        }
        Ok(())
    }

    /// Remove the site and its generated configuration, php.ini, and certificate. Keep the project files.
    pub fn remove(paths: &Paths, name: &str) -> Result<()> {
        validate_name(name)?;
        let _lock = crate::util::operation_lock(paths)?;
        let file = paths.sites_dir().join(format!("{name}.toml"));
        if !file.exists() {
            bail!("Site {name} was not found");
        }
        std::fs::remove_file(&file)?;
        crate::project_info::remove_records(paths, name);
        let _ = std::fs::remove_dir_all(paths.php_ini_dir(name));
        for ext in ["crt", "key", "domain"] {
            let _ = std::fs::remove_file(paths.ssl_dir().join(format!("{name}.{ext}")));
        }
        Ok(())
    }

    pub fn load(paths: &Paths, name: &str) -> Result<Site> {
        validate_name(name)?;
        let file = paths.sites_dir().join(format!("{name}.toml"));
        let text = std::fs::read_to_string(&file).with_context(|| format!("Site {name} was not found"))?;
        toml::from_str(&text).with_context(|| format!("Could not parse {}", file.display()))
    }

    /// All sites, or an error if any site file is damaged.
    pub fn load_all(paths: &Paths) -> Result<Vec<Site>> {
        let (sites, mut damaged) = Self::load_valid(paths);
        match damaged.pop() {
            Some((_, error)) => Err(error),
            None => Ok(sites),
        }
    }

    /// Readable sites, plus the name and error of each damaged site file, so one file cannot block the rest.
    pub fn load_valid(paths: &Paths) -> (Vec<Site>, Vec<(String, anyhow::Error)>) {
        let (mut sites, mut damaged) = (Vec::new(), Vec::new());
        for entry in std::fs::read_dir(paths.sites_dir()).into_iter().flatten().flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            let site = std::fs::read_to_string(&p).map_err(anyhow::Error::from).and_then(|text| Ok(toml::from_str(&text)?));
            match site.with_context(|| format!("Could not parse {}", p.display())) {
                Ok(site) => sites.push(site),
                Err(error) => damaged.push((p.file_stem().unwrap_or_default().to_string_lossy().into_owned(), error)),
            }
        }
        sites.sort_by(|a: &Site, b| a.name.cmp(&b.name));
        (sites, damaged)
    }
}

pub fn validate_domain(domain: &str) -> Result<()> {
    ensure!(domain.ends_with(".test") && domain.len() <= 253 && domain.split('.').all(|label|
        !label.is_empty() && label.len() <= 63 && !label.starts_with('-') && !label.ends_with('-')
            && label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')),
        "The domain must be a valid .test hostname");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_detected_project_keeps_files_and_rejects_duplicate_folder() {
        let root = std::env::temp_dir().join(format!("devstack-attach-{}", std::process::id()));
        let project = root.join("Example Shop");
        let paths = Paths { root: root.join("devstack") };
        std::fs::create_dir_all(&project).unwrap();
        let index = project.join("index.html");
        std::fs::write(&index, "existing content").unwrap();
        let detected = inspect_folder(&project).unwrap();
        assert_eq!((detected.name.as_str(), detected.mode), ("example-shop", "static"));
        let mut site = Site {
            name: detected.name,
            domain: "example-shop.test".into(),
            path: project,
            docroot: detected.docroot,
            php: String::new(),
            profile: String::new(),
            proxy: None,
            dev_cmd: None,
            frontend_error: None,
            extensions: Vec::new(),
            ini: BTreeMap::new(),
            jobs: BTreeMap::new(),
            runtimes: BTreeMap::new(),
            services: Vec::new(),
            database: None,
        };
        site.attach(&paths, false).unwrap();
        assert!(Site::load(&paths, "example-shop").is_ok());
        site.name = "duplicate".into();
        site.domain = "duplicate.test".into();
        assert!(site.attach(&paths, false).is_err());
        assert!(Site::load(&paths, "duplicate").is_err());
        assert_eq!(std::fs::read_to_string(index).unwrap(), "existing content");
        let _ = std::fs::remove_dir_all(root);
    }
}
