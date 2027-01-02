use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use reqwest::blocking::Client;
use serde::Deserialize;

use crate::{download, paths::Paths, util::version_key};

/// Manifest copy in the installed package directory.
pub const INSTALLED_MANIFEST: &str = ".devstack.toml";

/// Built-in manifests. Ports, updates and the database catalogue are derived from this list.
pub const BUILTIN: &[(&str, &str)] = &[
    ("apache", include_str!("../../../packages/apache.toml")),
    ("mariadb", include_str!("../../../packages/mariadb.toml")),
    ("mysql", include_str!("../../../packages/mysql.toml")),
    ("postgres", include_str!("../../../packages/postgres.toml")),
    ("postgres19", include_str!("../../../packages/postgres19.toml")),
    ("postgres18", include_str!("../../../packages/postgres18.toml")),
    ("mailpit", include_str!("../../../packages/mailpit.toml")),
    ("redis", include_str!("../../../packages/redis.toml")),
    ("memcached", include_str!("../../../packages/memcached.toml")),
];

/// Built-in manifest by name, for example for apler-ds pkg install apache.
pub fn builtin(name: &str) -> Option<&'static str> {
    BUILTIN.iter().find(|(id, _)| *id == name).map(|(_, text)| *text)
}

/// Names of the built-in database servers.
pub fn builtin_databases() -> Vec<&'static str> {
    BUILTIN.iter().filter(|(_, text)| Manifest::parse(text).is_ok_and(|m| m.db.is_some())).map(|(name, _)| *name).collect()
}

/// Shared install and service definition for packages such as Apache, MariaDB, MySQL, PostgreSQL, and Mailpit.
#[derive(Debug, Deserialize, Clone)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub source: Source,
    pub run: Option<Run>,
    #[serde(default)]
    pub config: Vec<ConfigFile>,
    /// Database type and administrator name when this package is a database server.
    pub db: Option<DbInfo>,
    /// Optional site service display label. Defaults to name.
    pub title: Option<String>,
    pub notes: Option<String>,
    #[serde(skip)]
    pub raw: String,
}

/// Database server: `kind` = mariadb | mysql | postgres.
#[derive(Debug, Deserialize, Clone)]
pub struct DbInfo {
    pub kind: String,
    pub user: String,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Source {
    pub url: Option<String>,
    /// Fallback download URLs, tried in order when the primary URL fails.
    #[serde(default)]
    pub fallback_urls: Vec<String>,
    pub sha256: Option<String>,
    /// Top-level archive directory to strip. Use auto to detect it.
    pub strip_prefix: Option<String>,
}

/// Service lifecycle commands support the following placeholders:
/// `{root}` package directory, `{data}` service data, `{conf}` service configuration, `{logs}`, `{run}`, `{port}`, `{sites_conf}`.
/// Split command arguments before expanding placeholders so paths with spaces remain intact.
#[derive(Debug, Deserialize, Clone)]
pub struct Run {
    /// Create {data} before startup if the service does not initialize it.
    #[serde(default)]
    pub create_data_dir: bool,
    /// Runs once when the data directory is empty, for example to initialize a database.
    pub init: Option<String>,
    pub start: String,
    /// Graceful shutdown command. Fall back to terminating the process tree.
    pub stop: Option<String>,
    pub port: Option<u16>,
    /// Seconds to wait for the service to become ready.
    pub startup_timeout: Option<u64>,
    /// Treat the service as ready when this log line appears. This avoids repeated connection probes
    /// that databases might log as aborted connections and count toward a host block.
    pub ready_log: Option<String>,
    /// Remove stale files such as Apache's PID file on stop and before startup.
    #[serde(default)]
    pub cleanup: Vec<String>,
    /// Fixed ports that the service opens besides port, such as Mailpit's SMTP port.
    #[serde(default)]
    pub extra_ports: Vec<u16>,
    /// Protocol check for a service that can accept connections before it works: redis.
    pub health: Option<String>,
}

/// Service configuration written to {conf} before startup.
#[derive(Debug, Deserialize, Clone)]
pub struct ConfigFile {
    pub file: String,
    pub content: String,
    /// Temporary initialization file, such as a password file. Remove it afterward.
    #[serde(default)]
    pub init_only: bool,
}

#[derive(Debug, Clone)]
pub struct Installed {
    pub manifest: Manifest,
    pub root: PathBuf,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self> {
        let mut m: Manifest = toml::from_str(text)?;
        m.raw = text.to_string();
        Ok(m)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("Could not read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("Could not parse {}", path.display()))
    }
}

/// Install the package. local_zip accepts an archive downloaded manually
/// from sites that require a browser.
pub fn install(paths: &Paths, client: &Client, m: &Manifest, local_zip: Option<&Path>) -> Result<PathBuf> {
    paths.ensure()?;
    let archive = match (local_zip, m.source.url.as_deref()) {
        (Some(p), _) => p.to_path_buf(),
        (None, Some(url)) => {
            let mut errors = Vec::new();
            let mut got = None;
            for u in std::iter::once(url).chain(m.source.fallback_urls.iter().map(String::as_str)) {
                match download::fetch(client, u, &paths.downloads(), m.source.sha256.as_deref()) {
                    Ok(p) => {
                        got = Some(p);
                        break;
                    }
                    Err(e) => errors.push(format!("{u}: {e:#}")),
                }
            }
            got.with_context(|| format!("Could not download {}:\n  {}\nDownload the archive manually and pass it with --from", m.name, errors.join("\n  ")))?
        }
        (None, None) => bail!("Manifest {} does not define source.url. Pass an archive with --from", m.name),
    };
    let dest = paths.package_dir(&m.name, &m.version);
    // Extract to a staging directory and validate the layout before replacing a working installation.
    let _lock = crate::util::operation_lock(paths)?;
    crate::util::recover_dir(&dest);
    let staging = dest.with_file_name(format!("{}.new", m.version));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    download::extract_zip(&archive, &staging, m.source.strip_prefix.as_deref())?;
    if let Err(e) = verify_layout(m, &staging, &archive) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    // Replace the package files. Database data and configuration live outside this directory.
    crate::util::replace_dir(&staging, &dest).with_context(|| format!("Stop the {} service and retry", m.name))?;
    std::fs::write(dest.join(INSTALLED_MANIFEST), &m.raw)?;
    if let Some(n) = &m.notes {
        println!("{n}");
    }
    Ok(dest)
}

/// Install the Microsoft runtime if the program of this package needs it.
pub fn ensure_runtime(paths: &Paths, client: &Client, m: &Manifest, root: &Path) -> Result<bool> {
    let program = m.run.as_ref().and_then(|run| crate::services::split_service_command(&run.start).ok()?.into_iter().next());
    match program.map(|program| root.join(program)).filter(|program| program.is_file()) {
        Some(program) => crate::vcredist::ensure_for(paths, client, &program),
        None => Ok(false),
    }
}

/// Check whether the installed service executable is present.
/// Bare commands such as cmd and npm resolve through PATH at runtime.
pub fn exe_ok(inst: &Installed) -> bool {
    let Some(run) = &inst.manifest.run else { return true };
    let Ok(command) = crate::services::split_service_command(&run.start) else { return false };
    let Some(first) = command.first() else { return true };
    !first.contains(['/', '\\']) || inst.root.join(first).is_file()
}

/// Expose per-site development servers as node-<site> services with status, port, memory usage, and logs.
pub fn site_services(paths: &Paths) -> Vec<Installed> {
    let sites = crate::site::Site::load_valid(paths).0;
    let mut result: Vec<_> = sites.iter()
        .filter_map(|s| {
            let cmd = s.effective_dev_cmd()?;
            let port = s.proxy?;
            // Run npm.cmd through the command interpreter on Windows.
            let python = cmd.starts_with("./.venv/");
            let direct_node = crate::templates::split_args(&cmd).ok().and_then(|args| args.into_iter().next())
                .is_some_and(|program| {
                    let path = Path::new(&program);
                    program == "node" || path.is_absolute() && path.file_name().is_some_and(|name| name == "node.exe")
                });
            let start = if cfg!(windows) && !python && !direct_node { format!("cmd /C {cmd}") } else { cmd };
            let manifest = Manifest {
                name: format!("node-{}", s.name),
                version: "site".into(),
                source: Source { url: None, fallback_urls: vec![], sha256: None, strip_prefix: None },
                run: Some(Run { create_data_dir: false, init: None, start, stop: None, port: Some(port), startup_timeout: Some(60), ready_log: None, cleanup: vec![], extra_ports: vec![], health: None }),
                config: vec![],
                db: None,
                title: Some(format!("{} ({})", s.name, if python { "Python" } else { "node" })),
                notes: None,
                raw: String::new(),
            };
            Some(Installed { manifest, root: s.path.clone() })
        })
        .collect();
    for site in sites {
        if site.validate().is_err() { continue; }
        for (job, command) in site.jobs {
            let start = if let Some(args) = command.strip_prefix("php ").filter(|_| !site.php.is_empty()) {
                let exe = paths.php_dir(&site.php).join("php.exe");
                let ini = paths.php_ini_dir(&site.name);
                format!("\"{}\" -c \"{}\" {args}", exe.display(), ini.display())
            } else if cfg!(windows) {
                format!("cmd /C {command}")
            } else {
                command
            };
            result.push(Installed {
                root: site.path.clone(),
                manifest: Manifest {
                    name: format!("job-{}.{job}", site.name),
                    version: "site".into(),
                    source: Source { url: None, fallback_urls: vec![], sha256: None, strip_prefix: None },
                    run: Some(Run { create_data_dir: false, init: None, start, stop: None, port: None, startup_timeout: Some(10), ready_log: None, cleanup: vec![], extra_ports: vec![], health: None }),
                    config: vec![],
                    db: None,
                    title: Some(format!("{} / {job}", site.name)),
                    notes: None,
                    raw: String::new(),
                },
            });
        }
    }
    result
}

/// Managed services include packages with a [run] section and per-site development servers.
pub fn all_services(paths: &Paths) -> Vec<Installed> {
    let mut v: Vec<Installed> = installed(paths).into_iter().filter(|i| i.manifest.run.is_some()).collect();
    v.extend(site_services(paths));
    v
}

/// Verify that the extracted archive contains the executable expected by the manifest.
fn verify_layout(m: &Manifest, dest: &Path, archive: &Path) -> Result<()> {
    let Some(first) = m.run.as_ref().and_then(|r| r.start.split_whitespace().next()) else {
        return Ok(());
    };
    if Path::new(first).is_absolute() || dest.join(first).exists() {
        return Ok(());
    }
    // List top-level entries to help identify the correct strip_prefix.
    let mut top: Vec<String> = std::fs::File::open(archive)
        .ok()
        .and_then(|f| zip::ZipArchive::new(f).ok())
        .map(|a| a.file_names().filter_map(|n| n.split('/').next()).map(str::to_string).collect())
        .unwrap_or_default();
    top.sort();
    top.dedup();
    top.truncate(12);
    bail!(
        "Missing {first} after extraction. The archive layout differs from the manifest.\nTop-level entries: {}\nCheck strip_prefix in manifest {}",
        top.join(", "),
        m.name
    )
}

/// List installed packages. Select the newest version of each.
pub fn installed(paths: &Paths) -> Vec<Installed> {
    let mut found: Vec<Installed> = Vec::new();
    let Ok(names) = std::fs::read_dir(paths.root.join("packages")) else {
        return found;
    };
    for name_dir in names.flatten() {
        let Ok(versions) = std::fs::read_dir(name_dir.path()) else { continue };
        let mut best: Option<Installed> = None;
        for v in versions.flatten() {
            // Leftovers of an interrupted update.
            if v.path().extension().is_some_and(|ext| ext == "old" || ext == "new") { continue; }
            let Ok(text) = std::fs::read_to_string(v.path().join(INSTALLED_MANIFEST)) else { continue };
            let Ok(mut m) = Manifest::parse(&text) else { continue };
            // Use current built-in service commands and templates so fixes apply without reinstalling packages.
            // Keep the installed version and download source.
            if let Some(b) = builtin(&m.name).and_then(|t| Manifest::parse(t).ok()) {
                if b.version == m.version {
                    m.run = b.run;
                    m.config = b.config;
                    m.db = b.db;
                } else if let (Some(run), Some(current)) = (&mut m.run, b.run) {
                    // Manifests saved by earlier releases do not describe these checks.
                    run.extra_ports = current.extra_ports;
                    run.health = current.health;
                }
            }
            if best.as_ref().map_or(true, |b| version_key(&m.version) > version_key(&b.manifest.version)) {
                best = Some(Installed { manifest: m, root: v.path() });
            }
        }
        found.extend(best);
    }
    found.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
    found
}

pub fn find_installed(paths: &Paths, name: &str) -> Result<Installed> {
    installed(paths)
        .into_iter()
        .chain(site_services(paths))
        .find(|i| i.manifest.name == name)
        .with_context(|| format!("Package {name} is not installed (apler-ds pkg install {name})"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_with(files: &[&str], path: &Path) {
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for f in files {
            z.start_file(*f, opts).unwrap();
            z.write_all(b"x").unwrap();
        }
        z.finish().unwrap();
    }

    fn manifest(strip: &str) -> Manifest {
        Manifest::parse(&format!(
            "name = \"apache\"\nversion = \"2.4\"\n[source]\nstrip_prefix = \"{strip}\"\n[run]\nstart = \"bin/httpd.exe -k start\"\n"
        ))
        .unwrap()
    }

    #[test]
    fn every_builtin_download_has_a_checksum() {
        for (name, text) in BUILTIN {
            let source = Manifest::parse(text).unwrap().source;
            let valid = source.sha256.as_deref().is_some_and(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()));
            assert!(source.url.is_none() || valid, "{name} has no SHA-256");
        }
    }

    #[test]
    fn apache_lounge_layout_with_extra_files_is_stripped_and_reinstall_is_clean() {
        let root = std::env::temp_dir().join(format!("ds-test-{}-manifest", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let paths = Paths { root: root.join("ds") };
        let client = download::http_client().unwrap();
        // Match the Apache Lounge archive layout with Apache24 and sibling text files.
        let zip = root.join("httpd.zip");
        zip_with(&["Apache24/bin/httpd.exe", "Apache24/conf/mime.types", "ReadMe.txt", "-- Win64 VS18 --.txt"], &zip);

        let dest = install(&paths, &client, &manifest("Apache24"), Some(&zip)).unwrap();
        assert!(dest.join("bin/httpd.exe").exists() && !dest.join("ReadMe.txt").exists());

        // Remove stale files from the prior package installation.
        std::fs::write(dest.join("stale.txt"), "x").unwrap();
        install(&paths, &client, &manifest("Apache24"), Some(&zip)).unwrap();
        assert!(!dest.join("stale.txt").exists());

        // Multiple top-level entries prevent auto from stripping a directory. Detect the layout mismatch before launch
        // and preserve the working installation.
        let err = install(&paths, &client, &manifest("auto"), Some(&zip)).unwrap_err().to_string();
        assert!(err.contains("bin/httpd.exe") && err.contains("Apache24"), "{err}");
        assert!(dest.join("bin/httpd.exe").exists(), "A failed reinstall must preserve the existing installation");
        assert!(!dest.with_file_name("2.4.new").exists(), "The staging directory must be removed");
    }

    #[test]
    fn newest_installed_version_is_selected_numerically() {
        let root = std::env::temp_dir().join(format!("ds-test-{}-newest", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths { root };
        for version in ["8.4.9", "8.4.11", "8.4.11.old", "8.4.12.new"] {
            let dir = paths.package_dir("mysql", version);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(INSTALLED_MANIFEST), format!("name = \"mysql\"\nversion = \"{version}\"\n[source]\n")).unwrap();
        }
        assert_eq!(find_installed(&paths, "mysql").unwrap().manifest.version, "8.4.11");
    }

    #[test]
    fn builtin_run_and_config_override_stale_installed_copy() {
        let root = std::env::temp_dir().join(format!("ds-test-{}-merge", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths { root };
        // An older Apache manifest may omit its shutdown command.
        let dir = paths.package_dir("apache", "2.4");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(INSTALLED_MANIFEST),
            "name = \"apache\"\nversion = \"2.4\"\n[source]\n[run]\nstart = \"bin/old.exe\"\nport = 80\n",
        )
        .unwrap();
        let apache = installed(&paths).into_iter().find(|i| i.manifest.name == "apache").unwrap();
        let run = apache.manifest.run.unwrap();
        assert!(run.start.contains("httpd.exe") && !run.cleanup.is_empty(), "Use the current startup and cleanup rules from the application");
        assert!(!apache.manifest.config.is_empty());

        // Leave a different installed version intact.
        std::fs::write(
            dir.join(INSTALLED_MANIFEST),
            "name = \"apache\"\nversion = \"2.4\"\n[source]\n[run]\nstart = \"bin/old.exe\"\n",
        )
        .unwrap();
        let other = paths.package_dir("custom", "1");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join(INSTALLED_MANIFEST), "name = \"custom\"\nversion = \"1\"\n[source]\n[run]\nstart = \"bin/mine.exe\"\n").unwrap();
        let custom = installed(&paths).into_iter().find(|i| i.manifest.name == "custom").unwrap();
        assert_eq!(custom.manifest.run.unwrap().start, "bin/mine.exe");
    }
}
