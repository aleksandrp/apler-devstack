//! Composer, WP-CLI, and cacert.pem (the CA bundle enables HTTPS requests from PHP on Windows).

use anyhow::{bail, Result};
use reqwest::blocking::Client;

use crate::{download, paths::Paths, php};

pub const COMPOSER_URL: &str = "https://getcomposer.org/download/latest-stable/composer.phar";
const COMPOSER_SHA256_URL: &str = "https://getcomposer.org/download/latest-stable/composer.phar.sha256";
pub const WPCLI_URL: &str = "https://raw.githubusercontent.com/wp-cli/builds/gh-pages/phar/wp-cli.phar";
const WPCLI_SHA256_URL: &str = "https://raw.githubusercontent.com/wp-cli/builds/gh-pages/phar/wp-cli.phar.sha256";
pub const CACERT_URL: &str = "https://curl.se/ca/cacert.pem";

fn parse_checksum(text: &str) -> Option<String> {
    download::parse_checksum(text, 64)
}

fn fetch_phar(paths: &Paths, client: &Client, url: &str, checksum_url: &str) -> Result<()> {
    // Download next to the working copy, so a failed check does not remove it.
    let checksum = download::fetch_checksum(client, checksum_url, 64)?;
    let file = download::fetch(client, url, &paths.downloads(), Some(&checksum))?;
    let target = paths.tools_dir().join(file.file_name().unwrap_or_default());
    crate::util::write_atomic(&target, std::fs::read(file)?)
}

/// Download or update Composer, WP-CLI, and cacert.pem, then update installed php.ini files.
pub fn install_all(paths: &Paths, client: &Client) -> Result<()> {
    paths.ensure()?;

    println!("composer.phar...");
    fetch_phar(paths, client, COMPOSER_URL, COMPOSER_SHA256_URL)?;
    println!("wp-cli.phar...");
    fetch_phar(paths, client, WPCLI_URL, WPCLI_SHA256_URL)?;

    println!("cacert.pem...");
    let expected = download::fetch_checksum(client, &format!("{CACERT_URL}.sha256"), 64)?;
    let cacert = download::fetch(client, CACERT_URL, &paths.downloads(), Some(&expected))?;
    std::fs::copy(cacert, paths.cacert())?;
    crate::https::rebuild_bundle(paths)?;

    // Update branch and site php.ini files to use the installed CA bundle.
    for b in php::installed_branches(paths) {
        php::write_base_ini(paths, &b)?;
    }
    let _ = crate::render::render_all(paths);
    Ok(())
}

/// Installs the pinned Windows x64 uv release into Devstack's tools directory.
pub fn uv_command(paths: &Paths, client: &Client) -> Result<std::process::Command> {
    if !cfg!(all(windows, target_arch = "x86_64")) {
        bail!("Devstack's Python installer supports Windows x64");
    }
    let uv = paths.tools_dir().join("uv.exe");
    if !uv.is_file() {
        paths.ensure()?;
        std::fs::create_dir_all(paths.tools_dir())?;
        let archive = download::fetch(client,
            "https://releases.astral.sh/github/uv/releases/download/0.13.9/uv-x86_64-pc-windows-msvc.zip",
            &paths.downloads(),
            Some("edd61f7f5728a56cc62455386661860bdfc7bab65872f39b0c25bdcc1d8e1beb"),
        )?;
        let staged = uv.with_file_name(format!("uv-{}.tmp", std::process::id()));
        download::extract_file_named(&archive, "uv.exe", &staged)?;
        if let Err(error) = std::fs::rename(&staged, &uv) {
            let _ = std::fs::remove_file(staged);
            if !uv.is_file() {
                return Err(error.into());
            }
        }
    }
    let mut command = std::process::Command::new(uv);
    crate::util::hide_window(&mut command);
    command
        .env("UV_CACHE_DIR", paths.root.join("cache").join("uv"))
        .env("UV_PYTHON_INSTALL_DIR", paths.tools_dir().join("python"));
    crate::shim::with_system_path(&mut command);
    Ok(command)
}

pub fn install_python(paths: &Paths, client: &Client) -> Result<()> {
    install_python_version(paths, client, "3.13")
}

pub fn install_python_version(paths: &Paths, client: &Client, version: &str) -> Result<()> {
    if !matches!(version.split('.').count(), 2 | 3) || !version.starts_with("3.") || !numeric_version(version) {
        bail!("Enter a Python version such as 3.13 or 3.13.5");
    }
    let find = || -> Result<Option<String>> {
        let output = uv_command(paths, client)?
            .args(["python", "find", "--managed-python", "--no-python-downloads", version])
            .output()?;
        Ok(output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_string()))
    };
    if let Some(python) = find()? {
        println!("Python {version}: {python}");
        return Ok(());
    }
    let output = uv_command(paths, client)?
        .args(["python", "install", version, "--no-bin", "--no-registry"])
        .output()?;
    // The optional Windows minor-version link can fail even after extraction.
    if let Some(python) = find()? {
        println!("Python {version}: {python}");
        return Ok(());
    }
    bail!("Could not install Python {version}: {}", String::from_utf8_lossy(&output.stderr).trim())
}

fn numeric_version(version: &str) -> bool {
    version.split('.').all(|part| part.parse::<u32>().is_ok() && part.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) const MANAGED_NODE_RELEASE: &str = "node-v24.22.3-win-x64";

fn node_runtime_complete(dir: &std::path::Path) -> bool {
    ["node.exe", "node_modules/npm/bin/npm-cli.js", "node_modules/npm/bin/npx-cli.js"]
        .iter().all(|file| dir.join(file).is_file())
}

pub fn managed_node_home(paths: &Paths) -> Option<std::path::PathBuf> {
    let home = paths.tools_dir().join(MANAGED_NODE_RELEASE);
    node_runtime_complete(&home).then_some(home)
}

pub fn runtime_versions(paths: &Paths, node: bool) -> Vec<String> {
    let dir = if node { paths.tools_dir() } else { paths.tools_dir().join("python") };
    let mut result: Vec<_> = std::fs::read_dir(dir).ok().into_iter().flatten().flatten().filter_map(|entry| {
        let name = entry.file_name();
        let name = name.to_str()?;
        let version = if node {
            if !node_runtime_complete(&entry.path()) { return None; }
            name.strip_prefix("node-v")?.strip_suffix("-win-x64")?
        } else {
            if !entry.path().join("python.exe").is_file() { return None; }
            name.strip_prefix("cpython-")?.split('-').next()?
        };
        numeric_version(version).then(|| version.to_owned())
    }).collect();
    result.sort_by_cached_key(|version| version.split('.').filter_map(|p| p.parse::<u32>().ok()).collect::<Vec<_>>());
    result.dedup();
    result
}

pub fn runtime_home(paths: &Paths, node: bool, version: &str) -> Option<std::path::PathBuf> {
    let version = version.trim().trim_start_matches('v');
    let installed = runtime_versions(paths, node).into_iter().rev()
        .find(|installed| installed == version || installed.strip_prefix(version).is_some_and(|suffix| suffix.starts_with('.')))?;
    if node {
        Some(paths.tools_dir().join(format!("node-v{installed}-win-x64")))
    } else {
        let prefix = format!("cpython-{installed}-");
        std::fs::read_dir(paths.tools_dir().join("python")).ok()?.flatten().map(|entry| entry.path())
            .find(|path| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with(&prefix))
                && path.join("python.exe").is_file())
    }
}

pub fn node_lts(client: &Client) -> Result<Vec<String>> {
    #[derive(serde::Deserialize)]
    struct Release { version: String, lts: serde_json::Value, files: Vec<String> }

    let release_index = client.get("https://nodejs.org/dist/index.json").send()?.error_for_status()?.text()?;
    let releases: Vec<Release> = serde_json::from_str(&release_index)?;
    let mut seen = std::collections::HashSet::new();
    Ok(releases.into_iter().filter_map(|row| {
        let version = row.version.strip_prefix('v')?;
        let major = version.split('.').next()?.parse::<u32>().ok()?;
        (major >= 20 && row.lts.is_string() && row.files.iter().any(|file| file == "win-x64-zip") &&
            numeric_version(version) && seen.insert(major)).then(|| version.to_owned())
    }).collect())
}

/// Bundled Node.js and npm for Windows project templates.
pub fn install_managed_node(paths: &Paths, client: &Client) -> Result<std::path::PathBuf> {
    const SHA256: &str = "e612af99f626ab415ea225af6bce5c971feb448cb5cae250bb1c3fa50c5f7d9f";
    install_node_archive(paths, client, "24.22.3", SHA256)
}

pub fn install_node_version(paths: &Paths, client: &Client, version: &str) -> Result<std::path::PathBuf> {
    if version.split('.').count() != 3 || !numeric_version(version) {
        bail!("Enter an exact Node.js version such as 24.22.3");
    }
    let manifest = client.get(format!("https://nodejs.org/dist/v{version}/SHASUMS256.txt"))
        .send()?.error_for_status()?.text()?;
    let name = format!("node-v{version}-win-x64.zip");
    let checksum = manifest.lines().find(|line| line.split_whitespace().nth(1) == Some(name.as_str()))
        .and_then(parse_checksum).ok_or_else(|| anyhow::anyhow!("No official checksum found for {name}"))?;
    install_node_archive(paths, client, version, &checksum)
}

fn install_node_archive(paths: &Paths, client: &Client, version: &str, checksum: &str) -> Result<std::path::PathBuf> {
    use std::fs;

    let release = format!("node-v{version}-win-x64");
    let tools = paths.tools_dir();
    let runtime = tools.join(&release);
    if node_runtime_complete(&runtime) {
        return Ok(runtime);
    }
    fs::create_dir_all(&tools)?;
    let staging = tools.join(format!(".{release}-{}", std::process::id()));
    fs::create_dir(&staging)?;
    let result = (|| -> Result<()> {
        let url = format!("https://nodejs.org/dist/v{version}/{release}.zip");
        let archive = download::fetch(client, &url, &staging, Some(checksum))?;
        let unpacked = staging.join("runtime");
        download::extract_zip(&archive, &unpacked, Some(&release))?;
        if !node_runtime_complete(&unpacked) {
            bail!("The Node.js archive must contain Node, npm, and npx");
        }
        if let Err(error) = fs::rename(unpacked, &runtime) {
            if !node_runtime_complete(&runtime) {
                return Err(error.into());
            }
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(staging);
    result?;
    Ok(runtime)
}
