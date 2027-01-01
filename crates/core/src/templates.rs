//! Site templates: `apler-ds site new myshop --template wordpress`.
//! Templates are TOML files with installation steps. Built-ins are in templates/. Store custom templates in
//! `%LOCALAPPDATA%\devstack\templates\<name>.toml` or pass a path to the file.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use reqwest::blocking::Client;
use serde::Deserialize;

use crate::{databases, download, https, paths::Paths, php, settings, shim, site::Site};

const BUILTIN: &[(&str, &str)] = &[
    ("blank", include_str!("../../../templates/blank.toml")),
    ("blank-html", include_str!("../../../templates/blank-html.toml")),
    ("blank-js", include_str!("../../../templates/blank-js.toml")),
    ("blank-python", include_str!("../../../templates/blank-python.toml")),
    ("wordpress", include_str!("../../../templates/wordpress.toml")),
    ("prestashop", include_str!("../../../templates/prestashop.toml")),
    ("drupal", include_str!("../../../templates/drupal.toml")),
    ("laravel", include_str!("../../../templates/laravel.toml")),
    ("react", include_str!("../../../templates/react.toml")),
    ("vue", include_str!("../../../templates/vue.toml")),
    ("nextjs", include_str!("../../../templates/nextjs.toml")),
    ("astro", include_str!("../../../templates/astro.toml")),
    ("node-red", include_str!("../../../templates/node-red.toml")),
    ("webhook-inspector", include_str!("../../../templates/webhook-inspector.toml")),
    ("mockoon", include_str!("../../../templates/mockoon.toml")),
    ("playwright", include_str!("../../../templates/playwright.toml")),
    ("sylius", include_str!("../../../templates/sylius.toml")),
    ("symfony", include_str!("../../../templates/symfony.toml")),
    ("symfony-web", include_str!("../../../templates/symfony-web.toml")),
    ("grav", include_str!("../../../templates/grav.toml")),
    ("django", include_str!("../../../templates/django.toml")),
    ("wagtail", include_str!("../../../templates/wagtail.toml")),
    ("fastapi", include_str!("../../../templates/fastapi.toml")),
    ("payload", include_str!("../../../templates/payload.toml")),
    ("opencart", include_str!("../../../templates/opencart.toml")),
];

#[derive(Debug, Clone, Deserialize)]
pub struct Recipe {
    pub name: String,
    pub label: String,
    pub description: String,
    /// Document root subdirectory, such as public or web.
    #[serde(default)]
    pub docroot: String,
    /// Serve the document root with Apache without PHP or a development server.
    #[serde(default)]
    pub static_site: bool,
    /// Language for catalog filters. Defaults to PHP for non-proxy recipes.
    pub language: Option<String>,
    /// Create a database using an installed local database server.
    #[serde(default)]
    pub database: bool,
    /// Create a Laravel project with stack, database, and build_frontend options.
    #[serde(default)]
    pub laravel: bool,
    /// If set, proxy the site to the dev server on this port without PHP.
    pub proxy: Option<String>,
    /// Dev server command for proxy sites. Starts as node-<site> after setup.
    pub dev: Option<String>,
    /// Default PHP profile for this template.
    pub profile: Option<String>,
    /// Default variables. Override with --var name=value.
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    #[serde(default)]
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Step {
    /// Run php, composer, and wp using the site's PHP version. Run other tools directly.
    /// `ok_marker` treats the command as successful when the output contains this string
    /// even if the process exits nonzero, as some PrestaShop installers do.
    Run { cmd: String, ok_marker: Option<String> },
    /// The installer must print an explicit success marker, even if it exits with code 0.
    RunChecked { cmd: String, success_marker: String },
    /// Download an archive from the latest stable GitHub release matching tag_prefix.
    FetchGithub { repo: String, asset: String, tag_prefix: Option<String> },
    PrestaShopArchive,
    DjangoAdmin { settings: String },
    /// Verify the archive with a pinned sha256 or with the vendor's published SHA-1 file.
    FetchUrl { url: String, sha256: Option<String>, sha1_url: Option<String> },
    /// Extract into the project. file defaults to the last download and inner names a nested ZIP.
    Unzip { file: Option<String>, inner: Option<String>, strip: Option<String> },
    Remove { path: String },
    Write { file: String, content: String },
    /// Set .env values, replacing commented entries.
    EnvSet { file: String, set: BTreeMap<String, String> },
    RequireFile { file: String },
    Note { text: String },
}

pub fn load(paths: &Paths, what: &str) -> Result<Recipe> {
    if let Some((_, text)) = BUILTIN.iter().find(|(n, _)| *n == what) {
        return toml::from_str(text).with_context(|| format!("Built-in template {what}"));
    }
    let user = paths.root.join("templates").join(format!("{what}.toml"));
    for p in [user, PathBuf::from(what)] {
        if p.is_file() {
            let text = std::fs::read_to_string(&p)?;
            return toml::from_str(&text).with_context(|| format!("Could not parse {}", p.display()));
        }
    }
    bail!("Template {what} was not found (apler-ds template list)")
}

pub fn list(paths: &Paths) -> Vec<Recipe> {
    let mut out: Vec<Recipe> = BUILTIN.iter().filter_map(|(_, t)| toml::from_str(t).ok()).collect();
    if let Ok(dir) = std::fs::read_dir(paths.root.join("templates")) {
        for f in dir.flatten() {
            if let Ok(text) = std::fs::read_to_string(f.path()) {
                if let Ok(r) = toml::from_str::<Recipe>(&text) {
                    out.push(r);
                }
            }
        }
    }
    out
}

// ---------- substitution and command parsing ----------

/// Replace {name} placeholders in one pass. Braces inside a value, such as a password, stay as they are.
pub fn subst(text: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        match rest.find('}').and_then(|end| Some((end, vars.get(&rest[1..end])?))) {
            Some((end, value)) => {
                out.push_str(value);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

/// Expand variables that refer to other variables. Credentials of the database server are literal text.
fn resolve_vars(vars: &mut BTreeMap<String, String>) {
    for _ in 0..2 {
        let snapshot = vars.clone();
        for (name, value) in vars.iter_mut() {
            if !matches!(name.as_str(), "db_user" | "db_pass" | "db_pass_url") {
                *value = subst(value, &snapshot);
            }
        }
    }
}

/// Split a command first and substitute afterwards, so a value with spaces or quotes stays one argument.
fn command_args(cmd: &str, vars: &BTreeMap<String, String>) -> Result<Vec<String>> {
    split_args(cmd)?.iter().map(|arg| {
        let known = vars.keys().map(|name| (name.clone(), String::new())).collect();
        if let Some(name) = unresolved(&subst(arg, &known)) {
            bail!("Unknown variable {{{name}}} in command: {cmd}");
        }
        Ok(subst(arg, vars))
    }).collect()
}

/// Return the name of the first unresolved {name} placeholder.
pub fn unresolved(text: &str) -> Option<String> {
    let b: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < b.len() {
        if b[i] == '{' {
            let name: String = b[i + 1..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == '_').collect();
            if !name.is_empty() && b.get(i + 1 + name.chars().count()) == Some(&'}') {
                return Some(name);
            }
        }
        i += 1;
    }
    None
}

/// Split a command into arguments, supporting single and double quotes and empty quoted values.
pub fn split_args(s: &str) -> Result<Vec<String>> {
    let (mut args, mut cur) = (Vec::new(), String::new());
    let (mut quote, mut started) = (None, false);
    for c in s.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"') | (None, '\'') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started || !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if quote.is_some() {
        bail!("Unclosed quote in command: {s}");
    }
    if started || !cur.is_empty() {
        args.push(cur);
    }
    Ok(args)
}

// ---------- execution ----------

pub struct Ctx<'a> {
    pub paths: &'a Paths,
    pub client: &'a Client,
    pub project: PathBuf,
    pub vars: BTreeMap<String, String>,
    laravel: bool,
    node_home: Option<PathBuf>,
}

fn safe_rel(project: &Path, rel: &str) -> Result<PathBuf> {
    use std::path::Component;
    let p = Path::new(rel);
    // On Windows "/x" and "C:x" are not absolute, but joining them still leaves the project directory.
    if !p.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)) {
        bail!("Path {rel} escapes the project directory");
    }
    Ok(project.join(p))
}

fn plain_command(tool: &str, args: &[String]) -> Command {
    if cfg!(windows) {
        // npm, npx, and other .cmd scripts need a command interpreter.
        let mut c = Command::new("cmd");
        c.arg("/C").arg(tool).args(args);
        c
    } else {
        let mut c = Command::new(tool);
        c.args(args);
        c
    }
}

pub const DJANGO_ADMIN_ENV: [&str; 3] = [
    "DJANGO_SUPERUSER_USERNAME", "DJANGO_SUPERUSER_EMAIL", "DJANGO_SUPERUSER_PASSWORD",
];

fn run_cmd(ctx: &Ctx, cmd: &str, ok_marker: Option<&str>) -> Result<()> {
    run_cmd_with_admin(ctx, cmd, ok_marker.map(|marker| (marker, false)), false)
}

fn run_cmd_with_admin(ctx: &Ctx, cmd: &str, ok_marker: Option<(&str, bool)>, django_admin: bool) -> Result<()> {
    let args = command_args(cmd, &ctx.vars)?;
    let (tool, rest) = args.split_first().context("Empty command")?;
    let secrets: Vec<&str> = ["db_pass", "db_pass_url"].iter().filter_map(|k| ctx.vars.get(*k).map(String::as_str)).collect();
    let logged = args.iter().map(|arg| {
        if let Some((key, _)) = arg.split_once('=') {
            if matches!(key, "--admin_password" | "--account-pass" | "--password") {
                return format!("{key}=********");
            }
        }
        mask_secrets(arg, &secrets)
    }).collect::<Vec<_>>().join(" ");
    println!("$ {logged}");
    let mut command = match tool.as_str() {
        "uv" => {
            let mut command = crate::tools::uv_command(ctx.paths, ctx.client)?;
            command.args(rest);
            command
        }
        executable if executable.starts_with("./.venv/") => {
            let mut command = Command::new(ctx.project.join(executable));
            command.args(rest);
            crate::util::hide_window(&mut command);
            command
        }
        "node" | "npm" | "npx" if ctx.node_home.is_some() => {
            let home = ctx.node_home.as_ref().unwrap();
            let mut command = Command::new(home.join("node.exe"));
            if tool != "node" {
                command.arg(home.join("node_modules/npm/bin").join(format!("{tool}-cli.js")));
            }
            crate::util::hide_window(&mut command);
            shim::with_system_path(&mut command);
            let path = command.get_envs().find(|(name, _)| *name == "PATH")
                .and_then(|(_, value)| value.map(OsString::from))
                .or_else(|| std::env::var_os("PATH")).unwrap_or_default();
            command.env("PATH", std::env::join_paths(
                std::iter::once(home.clone()).chain(std::env::split_paths(&path))
            )?);
            command.args(rest);
            command
        }
        "php" | "composer" | "wp" => {
            shim::build_command(ctx.paths, tool, rest.iter().map(OsString::from).collect(), &ctx.project)?
        }
        other => {
            let mut c = plain_command(other, rest);
            shim::with_system_path(&mut c);
            c
        }
    };
    if cfg!(windows) && tool == "npx" && rest.iter().any(|arg| arg == "create-next-app@latest") {
        let config = ctx.paths.root.join("cache").join("create-next-app");
        std::fs::create_dir_all(&config)?;
        command.env("APPDATA", config);
    }
    if ctx.laravel && matches!(tool.as_str(), "composer" | "npm") {
        // Run Starter Kit and Vite scripts with the site's PHP and Devstack's Composer.
        let php = shim::resolve(ctx.paths, &ctx.project)?;
        let search_path = command.get_envs()
            .find(|(key, _)| *key == "PATH")
            .and_then(|(_, value)| value.map(OsString::from))
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default();
        command.env("PATH", std::env::join_paths(
            [php.php_dir, ctx.paths.bin_dir()].into_iter().chain(std::env::split_paths(&search_path)),
        )?);
        command.env("PHPRC", php.ini_dir);
        command.env("DEVSTACK_HOME", &ctx.paths.root);
        if tool == "composer" {
            // Chisel can run npm itself. build_frontend controls the build.
            command.env("LARAVEL_INSTALLER_NO_NODE", "1");
        }
    }
    if !django_admin {
        for name in DJANGO_ADMIN_ENV {
            command.env_remove(name);
        }
    }
    command.current_dir(&ctx.project);
    if ctx.laravel && tool == "npm" {
        use std::io::{BufRead, BufReader};
        use std::process::Stdio;

        let mut child = command.stderr(Stdio::piped()).spawn().context("Could not start npm")?;
        let mut diagnostics = std::collections::VecDeque::new();
        for line in BufReader::new(child.stderr.take().unwrap()).split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&line);
            let line = line.trim();
            eprintln!("{line}");
            let lower = line.to_lowercase();
            if lower.contains("error") || lower.contains("failed") || lower.contains("not found") {
                if diagnostics.len() == 5 {
                    diagnostics.pop_front();
                }
                diagnostics.push_back(line.chars().take(360).collect::<String>());
            }
        }
        let status = child.wait()?;
        if !status.success() {
            let detail = diagnostics.into_iter().collect::<Vec<_>>().join("\n");
            bail!("{logged} ({status})\n{detail}");
        }
        return Ok(());
    }
    let Some((marker, required)) = ok_marker else {
        let status = command.status().with_context(|| format!("Could not start {tool}"))?;
        if !status.success() {
            bail!("Command failed ({status}): {}", logged);
        }
        return Ok(());
    };

    // Stream the output and look for the success marker.
    use std::io::{BufRead, BufReader};
    use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
    command.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = command.spawn().with_context(|| format!("Could not start {tool}"))?;
    let seen = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();
    let streams: [Box<dyn std::io::Read + Send>; 2] = [Box::new(child.stdout.take().unwrap()), Box::new(child.stderr.take().unwrap())];
    for (i, stream) in streams.into_iter().enumerate() {
        let (seen, marker) = (seen.clone(), marker.to_string());
        readers.push(std::thread::spawn(move || {
            for chunk in BufReader::new(stream).split(b'\n').map_while(|r| r.ok()) {
                let text = String::from_utf8_lossy(&chunk).trim_end_matches('\r').to_string();
                if text.contains(&marker) {
                    seen.store(true, Ordering::SeqCst);
                }
                if i == 0 { println!("{text}") } else { eprintln!("{text}") }
            }
        }));
    }
    let status = child.wait()?;
    for r in readers {
        let _ = r.join();
    }
    let reported_success = seen.load(Ordering::SeqCst);
    if status.success() && (!required || reported_success) {
        return Ok(());
    }
    if reported_success {
        eprintln!("(exit status {status}, but the command reported success)");
        return Ok(());
    }
    let command = logged;
    if status.success() {
        bail!("Command exited without the expected confirmation '{marker}': {command}");
    }
    bail!("Command failed ({status}): {command}")

}

/// Redact passwords from log lines. Leave values shorter than six characters intact
/// to avoid changing unrelated text such as --dbuser=root.
pub fn mask_secrets(line: &str, secrets: &[&str]) -> String {
    let mut out = line.to_string();
    for s in secrets.iter().filter(|s| s.chars().count() >= 6) {
        out = out.replace(s, "********");
    }
    out
}

/// `asset` can use a wildcard for the version, such as prestashop_*.zip.
fn asset_matches(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        Some((a, b)) => name.len() >= a.len() + b.len() && name.starts_with(a) && name.ends_with(b),
        None => pattern == name,
    }
}

fn is_full_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// Checksum that GitHub publishes for a release asset. Older releases have none, and the API limits
/// anonymous requests, so the download continues with a warning when it is unavailable.
fn release_digest(client: &Client, repo: &str, tag: &str, asset: &str) -> Option<String> {
    let text = client.get(format!("https://api.github.com/repos/{repo}/releases/tags/{tag}"))
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send().ok()?.error_for_status().ok()?.text().ok()?;
    let release: serde_json::Value = serde_json::from_str(&text).ok()?;
    release["assets"].as_array()?.iter().find(|a| a["name"] == asset)?["digest"]
        .as_str()?.strip_prefix("sha256:").map(str::to_string)
}

fn fetch_github(ctx: &mut Ctx, repo: &str, asset: &str, prefix: &str) -> Result<()> {
    let dl = ctx.paths.downloads();
    // Exact versions can use direct download URLs to avoid unauthenticated API rate limits.
    if is_full_version(prefix) && asset.contains('*') {
        let name = asset.replace('*', prefix);
        let url = format!("https://github.com/{repo}/releases/download/{prefix}/{name}");
        let sha = release_digest(&ctx.client, repo, prefix, &name);
        let file = download::fetch(&ctx.client, &url, &dl, sha.as_deref())?;
        ctx.vars.insert("download".into(), file.to_string_lossy().to_string());
        return Ok(());
    }

    let resp = ctx
        .client
        .get(format!("https://api.github.com/repos/{repo}/releases?per_page=50"))
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()?;
    let json: serde_json::Value = serde_json::from_str(&resp.text()?).context("GitHub API response is not JSON")?;
    if let Some(msg) = json.get("message").and_then(|m| m.as_str()) {
        bail!("GitHub API: {msg}\nSpecify an exact version, such as --var version=8.2.1, to skip the API lookup");
    }
    let releases = json.as_array().context("Unexpected GitHub API response")?;
    for r in releases {
        if r["draft"].as_bool() == Some(true) || r["prerelease"].as_bool() == Some(true) {
            continue;
        }
        let tag = r["tag_name"].as_str().unwrap_or_default().trim_start_matches('v');
        if !(tag == prefix || tag.starts_with(&format!("{prefix}."))) {
            continue;
        }
        let Some(a) = r["assets"].as_array().and_then(|v| v.iter().find(|a| asset_matches(asset, a["name"].as_str().unwrap_or("")))) else {
            continue;
        };
        let url = a["browser_download_url"].as_str().context("Release asset has no download URL")?;
        // GitHub returns the checksum as "sha256:<hex>"
        let sha = a["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(str::to_string);
        println!("{repo} {tag}");
        let file = download::fetch(&ctx.client, url, &dl, sha.as_deref())?;
        ctx.vars.insert("download".into(), file.to_string_lossy().to_string());
        ctx.vars.insert("release".into(), tag.to_string());
        return Ok(());
    }
    bail!("No stable release in {repo} matches version {prefix}* and asset {asset}")
}

const PRESTASHOP_RELEASES: &str = "https://assets.prestashop3.com/dst/edition/corporate/";

fn prestashop_archive(client: &Client, requested: &str) -> Result<String> {
    let script = client.get(format!("{PRESTASHOP_RELEASES}edition_versions.js"))
        .send()?.error_for_status()?.text()?;
    let (_, array) = script.split_once('=').context("PrestaShop release list is missing")?;
    let releases: Vec<serde_json::Value> = serde_json::from_str(array.trim().trim_end_matches(';'))?;
    releases.iter().filter_map(|release| {
        let version = release["version"].as_str()?;
        let (core, edition) = version.split_once('-').unwrap_or((version, ""));
        if !(core == requested || core.starts_with(&format!("{requested}."))) {
            return None;
        }
        let core = core.split('.').map(str::parse::<u32>).collect::<Result<Vec<_>, _>>().ok()?;
        let edition = if edition.is_empty() {
            Vec::new()
        } else {
            edition.split('.').map(str::parse::<u32>).collect::<Result<Vec<_>, _>>().ok()?
        };
        let url = release["zip_url"].as_str()?;
        if !url.starts_with(PRESTASHOP_RELEASES) && !url.starts_with("https://github.com/PrestaShop/PrestaShop/releases/download/") {
            return None;
        }
        let url = if version.starts_with("8.") && edition.is_empty() {
            format!("https://github.com/PrestaShop/PrestaShop/releases/download/{version}/prestashop_{version}.zip")
        } else {
            url.to_owned()
        };
        Some(((core, edition), url))
    }).max_by(|(left, _), (right, _)| left.cmp(right))
        .map(|(_, url)| {
            if url.starts_with(PRESTASHOP_RELEASES) { format!("{url}?source=apler-devstack") } else { url }
        })
        .with_context(|| format!("No stable PrestaShop {requested} archive was found"))
}

fn env_set(path: &Path, set: &BTreeMap<String, String>) -> Result<()> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    for (k, v) in set {
        let new = format!("{k}={v}");
        let found = lines.iter().position(|l| l.trim_start_matches('#').trim_start().starts_with(&format!("{k}=")));
        match found {
            Some(i) => lines[i] = new,
            None => lines.push(new),
        }
    }
    std::fs::write(path, lines.join(nl) + nl)?;
    Ok(())
}

fn run_step(ctx: &mut Ctx, step: &Step) -> Result<()> {
    match step {
        Step::Run { cmd, ok_marker } => run_cmd(ctx, cmd, ok_marker.as_deref()),
        Step::RunChecked { cmd, success_marker } => {
            run_cmd_with_admin(ctx, cmd, Some((success_marker, true)), false)
        }
        Step::FetchGithub { repo, asset, tag_prefix } => {
            let prefix = subst(tag_prefix.as_deref().unwrap_or(""), &ctx.vars);
            fetch_github(ctx, repo, asset, &prefix)
        }
        Step::PrestaShopArchive => {
            let version = ctx.vars.get("version").context("PrestaShop version is required")?.clone();
            let url = match prestashop_archive(ctx.client, &version) {
                Ok(url) => url,
                Err(error) if version.split('.').next() != Some("9") => {
                    eprintln!("PrestaShop release catalogue: {error:#}");
                    let version = if version == "8.2" { "8.2.9" } else { &version };
                    return fetch_github(ctx, "PrestaShop/PrestaShop", "prestashop_*.zip", version);
                }
                Err(error) => return Err(error),
            };
            let sha = url.strip_prefix("https://github.com/PrestaShop/PrestaShop/releases/download/")
                .and_then(|rest| rest.split_once('/'))
                .and_then(|(tag, name)| release_digest(ctx.client, "PrestaShop/PrestaShop", tag, name));
            let file = download::fetch(ctx.client, &url, &ctx.paths.downloads(), sha.as_deref())?;
            ctx.vars.insert("download".into(), file.to_string_lossy().to_string());
            Ok(())
        }
        Step::DjangoAdmin { settings } => {
            if DJANGO_ADMIN_ENV.iter().all(|key| std::env::var_os(key).is_none()) {
                println!("To create an administrator, run {} manage.py createsuperuser --settings={settings}", ctx.vars["venv_python"]);
                return Ok(());
            }
            if DJANGO_ADMIN_ENV.iter().any(|key| std::env::var_os(key).is_none_or(|value| value.is_empty())) {
                bail!("Provide the administrator username, email address, and password");
            }
            run_cmd_with_admin(ctx, &format!("{{venv_python}} manage.py createsuperuser --noinput --settings={settings}"), None, true)
        }
        Step::FetchUrl { url, sha256, sha1_url } => {
            let url = subst(url, &ctx.vars);
            let sha1 = sha1_url.as_ref().map(|url| download::fetch_checksum(ctx.client, url, 40)).transpose()?;
            let file = download::fetch_opts(ctx.client, &url, &ctx.paths.downloads(), sha256.as_deref(), sha1.is_none())?;
            if let Some(sha1) = sha1 {
                download::verify_sha1(&file, &sha1)?;
            }
            ctx.vars.insert("download".into(), file.to_string_lossy().to_string());
            Ok(())
        }
        Step::Unzip { file, inner, strip } => {
            let file = subst(file.as_deref().unwrap_or("{download}"), &ctx.vars);
            let strip = strip.as_deref();
            match inner {
                Some(inner) => {
                    let tmp = ctx.project.join(".ds-tmp");
                    download::extract_zip(Path::new(&file), &tmp, None)?;
                    let r = download::extract_zip(&tmp.join(inner), &ctx.project, strip);
                    let _ = std::fs::remove_dir_all(&tmp);
                    r
                }
                None => download::extract_zip(Path::new(&file), &ctx.project, strip),
            }
        }
        Step::Remove { path } => {
            let p = safe_rel(&ctx.project, path)?;
            if p.is_dir() {
                std::fs::remove_dir_all(p)?;
            } else if p.exists() {
                std::fs::remove_file(p)?;
            }
            Ok(())
        }
        Step::Write { file, content } => {
            let p = safe_rel(&ctx.project, file)?;
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(p, subst(content, &ctx.vars))?;
            Ok(())
        }
        Step::EnvSet { file, set } => {
            let set: BTreeMap<String, String> = set.iter().map(|(k, v)| (k.clone(), subst(v, &ctx.vars))).collect();
            env_set(&safe_rel(&ctx.project, file)?, &set)
        }
        Step::RequireFile { file } => {
            let file = subst(file, &ctx.vars);
            let path = safe_rel(&ctx.project, &file)?;
            if !path.metadata().is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0) {
                bail!("The installer did not create {file}. Check the previous step's output");
            }
            Ok(())
        }
        Step::Note { text } => {
            println!("\n{}", subst(text, &ctx.vars));
            Ok(())
        }
    }
}

// ---------- Laravel ----------

#[derive(Clone, Copy, PartialEq, Eq)]
enum LaravelDatabase {
    Sqlite,
    Mysql,
    Postgres(&'static str),
}

struct LaravelOptions {
    package: &'static str,
    database: LaravelDatabase,
    build_frontend: bool,
}

impl LaravelOptions {
    fn parse(vars: &BTreeMap<String, String>) -> Result<Self> {
        let package = match vars.get("stack").map(String::as_str).unwrap_or("blade") {
            "blade" => "laravel/laravel",
            "livewire" => "laravel/livewire-starter-kit",
            "react" => "laravel/react-starter-kit",
            "vue" => "laravel/vue-starter-kit",
            "svelte" => "laravel/svelte-starter-kit",
            other => bail!("Unknown Laravel stack: {other} (blade, livewire, react, vue, svelte)"),
        };
        let database = match vars.get("database").map(String::as_str).unwrap_or("mariadb") {
            "sqlite" => LaravelDatabase::Sqlite,
            "mariadb" => LaravelDatabase::Mysql,
            "postgres" => LaravelDatabase::Postgres("postgres"),
            "postgres18" => LaravelDatabase::Postgres("postgres18"),
            "postgres19" => LaravelDatabase::Postgres("postgres19"),
            other => bail!("Unknown Laravel database: {other} (sqlite, mariadb, postgres, postgres18, postgres19)"),
        };
        let build_frontend = match vars.get("build_frontend").map(String::as_str) {
            Some("true") => true,
            Some("false") => false,
            Some(other) => bail!("build_frontend expects true or false, got {other}"),
            None => package != "laravel/laravel",
        };
        Ok(Self { package, database, build_frontend })
    }

    fn steps(&self) -> Vec<Step> {
        let run = |cmd: &str| Step::Run { cmd: cmd.into(), ok_marker: None };
        let stability = if self.package == "laravel/laravel" { "" } else { " --stability=dev" };
        let mut steps = vec![run(&format!(
            "composer create-project {} . --no-interaction --prefer-dist{stability}",
            self.package
        ))];
        let mut env = BTreeMap::from([("APP_URL".into(), "{url}".into())]);
        if self.database == LaravelDatabase::Sqlite {
            env.insert("DB_CONNECTION".into(), "sqlite".into());
            env.insert("DB_DATABASE".into(), "database/database.sqlite".into());
            // SQLite paths may be relative to the application root.
            steps.push(run(r#"php -r "is_file('database/database.sqlite') || touch('database/database.sqlite');""#));
        } else {
            env.extend([
                ("DB_CONNECTION".into(), if matches!(self.database, LaravelDatabase::Postgres(_)) { "pgsql" } else { "mysql" }.into()),
                ("DB_HOST".into(), "{db_host}".into()),
                ("DB_PORT".into(), "{db_port}".into()),
                ("DB_DATABASE".into(), "{db}".into()),
                ("DB_USERNAME".into(), "{db_user}".into()),
                ("DB_PASSWORD".into(), "{laravel_db_password}".into()),
            ]);
        }
        steps.extend([
            Step::EnvSet { file: ".env".into(), set: env },
            run("php artisan migrate --force --no-interaction"),
        ]);

        steps
    }
}

const LARAVEL_FRONTEND_COMMANDS: [&str; 2] = [
    "npm install --include=dev --no-audit --no-fund",
    "npm run build",
];

fn report_site_phase(phase: &str) {
    if std::env::var_os("DEVSTACK_SITE_PROGRESS").is_some() {
        println!("@@devstack-site-phase:{phase}");
    }
}

fn build_laravel_frontend(ctx: &Ctx, site: &mut Site) -> Result<()> {
    site.frontend_error = Some("npm run build".into());
    site.save(ctx.paths)?;
    report_site_phase("frontend");
    let result = (|| {
        for cmd in LARAVEL_FRONTEND_COMMANDS {
            run_cmd(ctx, cmd, None)?;
        }
        let manifest = ctx.project.join("public/build/manifest.json");
        if !std::fs::metadata(&manifest).is_ok_and(|m| m.is_file() && m.len() > 0) {
            bail!("Vite manifest not found: public/build/manifest.json");
        }
        Ok(())
    })();
    let mut updated = Site::load(ctx.paths, &site.name)?;
    updated.frontend_error = result.as_ref().err().map(|e| format!("{e:#}"));
    updated.save(ctx.paths)?;
    *site = updated;
    result
}

pub fn retry_laravel_frontend(paths: &Paths, client: &Client, name: &str) -> Result<()> {
    let mut site = Site::load(paths, name)?;
    if site.frontend_error.is_none() || !site.path.join("artisan").is_file() || !site.path.join("package.json").is_file() {
        bail!("Site {name} has no pending Laravel build");
    }
    let node_home = site.runtimes.get("node").map(|version| crate::tools::runtime_home(paths, true, version)
        .with_context(|| format!("Node.js {version} is not installed"))).transpose()?;
    let ctx = Ctx { paths, client, project: site.path.clone(), vars: BTreeMap::new(), laravel: true, node_home };
    build_laravel_frontend(&ctx, &mut site)
}

// ---------- site creation ----------

pub struct NewSite {
    pub name: String,
    pub template: String,
    pub path: PathBuf,
    pub domain: Option<String>,
    pub php: Option<String>,
    pub vars: BTreeMap<String, String>,
    /// PHP profile. Use the template default when empty.
    pub profile: Option<String>,
    /// Keep a partially created site after a failed step for debugging.
    pub keep: bool,
}

fn title_of(name: &str) -> String {
    let s = name.replace('-', " ");
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Site creation error. registered indicates whether the site still needs cleanup.
pub struct CreateError {
    pub error: anyhow::Error,
    pub registered: bool,
}

pub fn create_site(paths: &Paths, client: &Client, opts: NewSite) -> std::result::Result<Site, CreateError> {
    let mut registered = false;
    create_site_inner(paths, client, opts, &mut registered).map_err(|error| CreateError { error, registered })
}

fn version_pair(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.trim().trim_start_matches('v').split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

fn node_version() -> Option<(u32, u32, u32)> {
    let mut cmd = Command::new("node");
    shim::with_system_path(&mut cmd);
    let output = cmd.arg("--version").output().ok()?;
    output.status.success().then_some(())?;
    let version = String::from_utf8(output.stdout).ok()?;
    let (major, minor) = version_pair(&version)?;
    let patch = version.trim().split('.').nth(2)?.parse().ok()?;
    Some((major, minor, patch))
}

pub fn is_local_tool(recipe: &str) -> bool {
    matches!(recipe, "node-red" | "webhook-inspector" | "mockoon" | "playwright")
}

fn npm_available(tool: &str) -> bool {
    let mut command = plain_command(tool, &["--version".into()]);
    shim::with_system_path(&mut command);
    crate::util::hide_window(&mut command);
    command.output().is_ok_and(|output| output.status.success())
}

pub(crate) fn automatic_proxy_port(paths: &Paths) -> Result<u16> {
    use std::net::{Ipv4Addr, TcpListener};
    let sites = Site::load_all(paths)?;
    for _ in 0..20 {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = socket.local_addr()?.port();
        if !sites.iter().any(|site| site.proxy == Some(port)) {
            return Ok(port);
        }
    }
    bail!("Could not find a free port for the site")
}

fn create_site_inner(paths: &Paths, client: &Client, opts: NewSite, registered: &mut bool) -> Result<Site> {
    if Site::load(paths, &opts.name).is_ok() {
        bail!("Site {} already exists. Run apler-ds site remove {} before recreating it", opts.name, opts.name);
    }
    let mut recipe = load(paths, &opts.template)?;
    let laravel = recipe.laravel.then(|| LaravelOptions::parse(&opts.vars)).transpose()?;
    let mailpit = if laravel.is_some() || opts.template == "wordpress" {
        crate::manifest::find_installed(paths, "mailpit").ok()
    } else { None };
    if let Some(options) = &laravel {
        recipe.database = options.database != LaravelDatabase::Sqlite;
        recipe.steps = options.steps();
        if mailpit.is_some() {
            for step in &mut recipe.steps {
                if let Step::EnvSet { set, .. } = step {
                    for (key, value) in [("MAIL_MAILER", "smtp"), ("MAIL_HOST", "127.0.0.1"),
                        ("MAIL_PORT", "2525"), ("MAIL_SCHEME", "null"), ("MAIL_ENCRYPTION", "null"),
                        ("MAIL_USERNAME", "null"), ("MAIL_PASSWORD", "null"), ("MAIL_URL", "null")] {
                        set.insert(key.to_owned(), value.to_owned());
                    }
                }
            }
        }
    }
    let domain = opts.domain.clone().unwrap_or_else(|| format!("{}.test", opts.name));
    if matches!(opts.template.as_str(), "nextjs" | "astro" | "django" | "wagtail" | "fastapi" | "payload" | "opencart" | "prestashop")
        && !domain.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    {
        bail!("The domain must use ASCII letters, digits, dots, and hyphens");
    }
    let uses_php = recipe.proxy.is_none() && !recipe.static_site;

    if opts.path.exists() && std::fs::read_dir(&opts.path).map_or(false, |mut d| d.next().is_some()) {
        bail!("Directory {} is not empty. Templates require an empty project directory", opts.path.display());
    }
    let php_branch = match (&opts.php, uses_php) {
        (_, false) => String::new(),
        (Some(p), _) => p.clone(),
        (None, _) => php::default_branch(paths).context("No PHP versions are installed (apler-ds php install 8.3)")?,
    };
    if uses_php && php::installed_version(paths, &php_branch).is_none() {
        bail!("PHP {php_branch} is not installed (apler-ds php install {php_branch})");
    }

    let mut extensions = Vec::new();
    if matches!(opts.template.as_str(), "symfony" | "symfony-web") {
        if version_pair(&php_branch).is_none_or(|version| version < (8, 2)) {
            bail!("Symfony 7.4 requires PHP 8.2 or later");
        }
        if !paths.tools_dir().join("composer.phar").is_file() {
            bail!("Install Composer under Environment > Tools to set up Symfony");
        }
    }
    if opts.template == "grav" {
        let version = php::installed_version(paths, &php_branch).unwrap_or_default();
        let patch = version.split('.').nth(2).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
        if version_pair(&version).is_none_or(|v| v < (8, 3) || v == (8, 3) && patch < 11) {
            bail!("Grav requires PHP 8.3.11 or later");
        }
        extensions.extend(php::available_extensions(paths, &php_branch, &["gd".into(), "zip".into(), "pdo_sqlite".into()]));
    }
    if opts.template == "nextjs" && node_version().is_none_or(|version| version < (20, 9, 0)) {
        bail!("Next.js requires Node.js 20.9 or later and npm on PATH");
    }
    let mut node_home = None;
    if opts.template == "astro" || is_local_tool(&opts.template) {
        node_home = crate::tools::managed_node_home(paths);
        if node_home.is_none() {
            let minimum = if opts.template == "astro" { (22, 23, 4) } else { (22, 9, 0) };
            let compatible = node_version().is_some_and(|v| v >= minimum && v.0 % 2 == 0);
            if !compatible || !npm_available("npm") || !npm_available("npx") {
                if !cfg!(all(windows, target_arch = "x86_64")) {
                    bail!("{} requires Node.js {}.{}.{} or later from an even-numbered release line and npm on PATH", recipe.label, minimum.0, minimum.1, minimum.2);
                }
                node_home = Some(crate::tools::install_managed_node(paths, client)
                    .with_context(|| format!("Preparing Node.js for {}", recipe.label))?);
            }
        }
        if node_home.is_some() {
            println!("{}: Using Devstack's Node.js", recipe.label);
        }
    }
    if opts.template == "payload" {
        let compatible = node_version().is_some_and(|v| matches!(v, (22, _, _) if v >= (22, 23, 5))
            || matches!(v, (24, _, _) if v >= (24, 22, 3)) || v >= (26, 13, 1));
        if !compatible || !npm_available("npm") || !npm_available("npx") {
            if !cfg!(all(windows, target_arch = "x86_64")) {
                bail!("Payload requires Node.js 22.23.5+ (22.x), 24.22.3+ (24.x), or 26.13.1+ and npm on PATH");
            }
            println!("Payload: Using Devstack's Node.js 24.22.3");
            node_home = Some(crate::tools::install_managed_node(paths, client)
                .context("Preparing Node.js for Payload")?);
        }
    }
    if opts.template == "prestashop" {
        let version = opts.vars.get("version").unwrap_or(&recipe.vars["version"]);
        let php_version = version_pair(&php_branch);
        if version.split('.').next() == Some("9") {
            let max = if version.starts_with("9.0.") || version == "9.0" { (8, 4) } else { (8, 5) };
            if php_version.is_none_or(|php| php < (8, 1) || php > max) {
                bail!("PrestaShop {version} requires PHP 8.1 through {}.{}", max.0, max.1);
            }
        } else if version.split('.').next() == Some("8")
            && php_version.is_none_or(|php| !((7, 2)..=(8, 1)).contains(&php))
        {
            bail!("PrestaShop 8.2 requires PHP 7.2.5 through 8.1. PHP 8.1 is recommended");
        }
    }
    if opts.template == "opencart" {
        if version_pair(&php_branch).is_none_or(|version| version < (8, 1)) {
            bail!("OpenCart 4 requires PHP 8.1 or later");
        }
        extensions.extend(php::available_extensions(paths, &php_branch, &["mysqli".into(), "gd".into(), "curl".into(), "zip".into()]));
    }
    if opts.template == "sylius" {
        if version_pair(&php_branch).is_none_or(|version| version < (8, 3)) {
            bail!("Sylius 2.3 requires PHP 8.3 or later");
        }
        if !paths.tools_dir().join("composer.phar").is_file() {
            bail!("Install Composer under Environment > Tools to set up Sylius");
        }
        if node_version().is_none_or(|version| !(version.0 >= 24 || version.0 == 22 && version.1 >= 13)) {
            bail!("Sylius requires Node.js 22.13+ (22.x) or 24+ and npm on PATH");
        }
        let required = ["sodium", "exif", "fileinfo", "gd", "intl", "pdo_mysql"];
        let available = php::extension_dlls(paths, &php_branch);
        let missing: Vec<_> = required.iter().filter(|ext| !available.iter().any(|name| name == **ext)).copied().collect();
        if !missing.is_empty() {
            bail!("PHP {php_branch}: Sylius requires these extensions: {}", missing.join(", "));
        }
        extensions.push("sodium".into());
    }
    if let Some(options) = &laravel {
        let version = php_branch.split_once('.').and_then(|(major, minor)| {
            Some((major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?))
        });
        if options.package != "laravel/laravel" && version.is_none_or(|version| version < (8, 3)) {
            bail!("The current Laravel starter kit requires PHP 8.3 or later");
        }
        if !paths.tools_dir().join("composer.phar").is_file() {
            bail!("Laravel requires Composer. Install it under Environment > Tools or run apler-ds tools install");
        }
        let sqlite_extensions = php::available_extensions(paths, &php_branch, &["pdo_sqlite".into()]);
        if options.database == LaravelDatabase::Sqlite && sqlite_extensions.is_empty() {
            bail!("PHP {php_branch}: SQLite requires the pdo_sqlite extension");
        }
        extensions = sqlite_extensions;
        if matches!(options.database, LaravelDatabase::Postgres(_)) {
            let driver = php::available_extensions(paths, &php_branch, &["pdo_pgsql".into()]);
            if driver.is_empty() {
                bail!("PHP {php_branch}: PostgreSQL requires the pdo_pgsql extension");
            }
            extensions.extend(driver);
        }
        if options.build_frontend {
            let mut npm = plain_command("npm", &["--version".into()]);
            shim::with_system_path(&mut npm);
            if !npm.output().is_ok_and(|output| output.status.success()) {
                bail!("Building the frontend requires Node.js and npm on PATH");
            }
        }
    }

    // Start the selected server and read its credentials after initialization.
    let db_server = if recipe.database {
        let cand = match laravel.as_ref().map(|options| options.database) {
            Some(LaravelDatabase::Postgres(id)) => databases::local_servers(paths).into_iter()
                .find(|server| server.id == id && server.kind == databases::Kind::Postgres)
                .with_context(|| format!("Install PostgreSQL in Databases or run apler-ds pkg install {id}"))?,
            _ => databases::default_mysql_server(paths)
                .context("This template needs a database. Install MariaDB or MySQL, for example with apler-ds pkg install mariadb")?,
        };
        Some(databases::ensure_running(paths, &cand)?)
    } else {
        None
    };

    if let Some(service) = &mailpit {
        if let Err(error) = crate::services::start(paths, service) {
            eprintln!("Mailpit SMTP unavailable: {error:#}");
        }
    }

    // Apply built-in variables, template defaults, and user overrides in that order. Values can reference other variables.
    let scheme = if https::ca_exists(paths) { "https" } else { "http" };
    let mut vars: BTreeMap<String, String> = [
        ("name", opts.name.clone()),
        ("domain", domain.clone()),
        ("title", title_of(&opts.name)),
        ("venv_python", if cfg!(windows) { "./.venv/Scripts/python.exe" } else { "./.venv/bin/python" }.into()),
        ("path", opts.path.to_string_lossy().to_string()),
        ("db", opts.name.replace('-', "_")),
        ("db_host", db_server.as_ref().map_or("127.0.0.1".to_string(), |s| s.host.clone())),
        ("db_port", db_server.as_ref().map_or(settings::db_port(paths), |s| s.port).to_string()),
        ("db_user", db_server.as_ref().map_or("root".to_string(), |s| s.user.clone())),
        ("db_pass", db_server.as_ref().map_or(String::new(), |s| s.password.clone())),
        ("db_pass_url", db_server.as_ref().map_or(String::new(), |s| databases::urlencode(&s.password))),
        ("scheme", scheme.into()),
        ("ssl", (scheme == "https").then_some("1").unwrap_or("0").into()),
        ("host", settings::site_host(paths, &domain, scheme == "https")),
        ("url", settings::site_url(paths, &domain)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    vars.extend(recipe.vars.clone());
    vars.extend(opts.vars.clone());
    resolve_vars(&mut vars);

    if opts.template == "wagtail" {
        let requirement = match vars["version"].as_str() {
            "7.4" => "wagtail>=7.4,<7.5",
            "8" => "wagtail>=8,<9",
            _ => bail!("Wagtail: version must be 7.4 or 8"),
        };
        vars.insert("wagtail_requirement".into(), requirement.into());
    }

    if opts.template == "nextjs" {
        for (key, allowed) in [("language", ["ts", "js"]), ("tailwind", ["tailwind", "no-tailwind"]), ("router", ["app", "no-app"])] {
            if !allowed.contains(&vars[key].as_str()) {
                bail!("Next.js: {key} must be {}", allowed.join(" or "));
            }
        }
    }
    if recipe.proxy.as_deref() == Some("{port}") && vars.get("port").is_some_and(|port| port == "auto") {
        vars.insert("port".into(), automatic_proxy_port(paths)?.to_string());
    }
    if opts.template == "sylius" {
        if let Some(server) = &db_server {
            vars.insert("db_user_url".into(), databases::urlencode(&server.user));
            vars.insert("db_version_url".into(), databases::urlencode(&databases::test_connection(server)?));
        }
        let mailer = if crate::manifest::find_installed(paths, "mailpit").is_ok() { "smtp://127.0.0.1:2525" } else { "null://null" };
        vars.insert("local_mailer_dsn".into(), mailer.into());
    }

    if laravel.is_some() && recipe.database {
        let password = vars["db_pass"].replace('\\', r"\\").replace('"', r#"\""#).replace('$', r"\$");
        vars.insert("laravel_db_password".into(), format!(r#""{password}""#));
    }

    let profile = opts.profile.clone().filter(|p| !p.is_empty()).or_else(|| recipe.profile.clone().filter(|name| crate::phpprofiles::exists(paths, name))).unwrap_or_default();
    if !crate::phpprofiles::exists(paths, &profile) {
        bail!("PHP profile {profile} was not found (apler-ds php profiles)");
    }
    let docroot = subst(&recipe.docroot, &vars);
    // Resolve {port} in the dev server command at launch so later port changes take effect.
    let dev_cmd = recipe.dev.as_ref().map(|d| {
        let mut v = vars.clone();
        if let Some(home) = &node_home {
            v.insert("payload_node".into(), crate::paths::fwd(&home.join("node.exe")));
        }
        if opts.template == "astro" || is_local_tool(&opts.template) {
            let executable = node_home.as_ref().map_or_else(|| "node".into(), |home| crate::paths::fwd(&home.join("node.exe")));
            v.insert("project_node".into(), executable);
        }
        v.remove("port");
        subst(d, &v)
    });
    let proxy = match &recipe.proxy {
        Some(p) => Some(subst(p, &vars).parse::<u16>().context("Proxy port must be a number")?),
        None => None,
    };

    std::fs::create_dir_all(&opts.path)?;
    if let Some(srv) = &db_server {
        if matches!(opts.template.as_str(), "sylius" | "opencart") {
            databases::create_new_database(srv, &vars["db"])
                .with_context(|| format!("{} needs a new database named {}", recipe.label, vars["db"]))?;
        } else {
            databases::create_database(srv, &vars["db"])?;
        }
    }

    let mut ini = BTreeMap::new();
    if cfg!(windows) && matches!(opts.template.as_str(), "sylius" | "symfony" | "symfony-web" | "grav") {
        let temp = paths.php_ini_dir(&opts.name).join("tmp");
        std::fs::create_dir_all(&temp).context("Could not create the PHP temporary directory")?;
        if opts.template == "grav" {
            ini.insert("session.save_path".into(), format!("\"{}\"", temp.to_string_lossy().replace('\\', "/")));
        }
        ini.insert("sys_temp_dir".into(), format!("\"{}\"", temp.to_string_lossy().replace('\\', "/")));
    }

    let mut site = Site {
        name: opts.name.clone(),
        domain,
        path: opts.path.clone(),
        docroot,
        php: php_branch,
        extensions,
        ini,
        proxy,
        dev_cmd,
        profile,
        frontend_error: None,
        jobs: Default::default(),
        runtimes: Default::default(),
        services: if mailpit.is_some() {
            vec!["mailpit".to_owned()]
        } else { Vec::new() },
        database: db_server.as_ref().and_then(|server| vars.get("db").map(|name| crate::site::ProjectDatabase {
            server: server.id.clone(), name: name.clone(),
        })),
    };
    site.save(paths)?;
    *registered = true;
    if is_local_tool(&recipe.name) {
        crate::project_info::save_recipe(paths, &site, &recipe.name)?;
    }
    crate::render::render_all(paths)?; // Generate the site's php.ini before invoking PHP, Composer, or WP-CLI.

    let project = opts.path.clone();
    let keep = opts.keep;
    let mut ctx = Ctx { paths, client, project: opts.path, vars, laravel: laravel.is_some(), node_home };
    for (i, step) in recipe.steps.iter().enumerate() {
        if laravel.is_some() {
            match i {
                0 => report_site_phase("dependencies"),
                1 => report_site_phase("database"),
                _ => (),
            }
        }
        if let Err(e) = run_step(&mut ctx, step) {
            if keep {
                return Err(e.context(format!(
                    "Step {} of {} ({}) failed. Site and files were kept for debugging (apler-ds site remove {})",
                    i + 1,
                    recipe.steps.len(),
                    recipe.name,
                    site.name
                )));
            }
            // Roll back the incomplete site and project files so no broken site remains registered.
            // Keep cached archives and the database created during setup.
            let _ = Site::remove(paths, &site.name);
            let _ = crate::render::render_all(paths);
            let _ = std::fs::remove_dir_all(&project);
            *registered = false;
            return Err(e.context(format!(
                "Step {} of {} ({}) failed. Rolled back the site and removed the project directory",
                i + 1,
                recipe.steps.len(),
                recipe.name
            )));
        }
    }
    if let Some(options) = laravel {
        if options.build_frontend {
            build_laravel_frontend(&ctx, &mut site)?;
        }
        println!("Laravel: {}", ctx.vars["url"]);
        if !options.build_frontend {
            println!("To set up the frontend, run npm install, then npm run build or npm run dev.");
        }
    }
    if let Err(error) = crate::project_info::save_recipe(paths, &site, &recipe.name) {
        eprintln!("Could not save template details: {error:#}");
    }
    if let Some(login) = installed_login(&site, &recipe.name, &ctx.vars) {
        match crate::project_info::save_login(paths, &site, &login) {
            Ok(()) if recipe.name == "opencart" => {
                let _ = std::fs::remove_file(site.path.join("opencart-admin.txt"));
            }
            Err(error) => eprintln!("Could not save administrator credentials: {error:#}"),
            _ => {}
        }
    }
    Ok(site)
}

fn installed_login(site: &Site, recipe: &str, vars: &BTreeMap<String, String>) -> Option<crate::project_info::Login> {
    use crate::project_info::Login;

    let (username, password) = match recipe {
        "wordpress" | "drupal" => (vars.get("admin_user")?.clone(), vars.get("admin_pass")?.clone()),
        "prestashop" => (vars.get("admin_email")?.clone(), vars.get("admin_pass")?.clone()),
        "opencart" => return crate::project_info::legacy_opencart_login(site),
        "django" | "wagtail" => (
            std::env::var(DJANGO_ADMIN_ENV[0]).ok()?,
            std::env::var(DJANGO_ADMIN_ENV[2]).ok()?,
        ),
        "sylius" => ("sylius@example.com".into(), "sylius".into()),
        _ => return None,
    };
    Some(Login { username, password })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ds-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn values_with_spaces_and_braces_stay_in_one_argument() {
        let wp = load(&Paths { root: "/ds".into() }, "wordpress").unwrap();
        let mut v = vars(&[("title", &title_of("my-shop")), ("url", "http://my-shop.test"), ("db_pass", "a b{db}\"c'"), ("db", "my_shop"),
            ("db_user", "root"), ("db_host", "127.0.0.1"), ("db_port", "3306")]);
        v.extend(wp.vars.clone());
        let commands: Vec<_> = wp.steps.iter().filter_map(|step| match step {
            Step::Run { cmd, .. } => Some(command_args(cmd, &v).unwrap()),
            _ => None,
        }).collect();
        let all = commands.concat();
        assert!(all.contains(&"--title=My shop".to_string()), "{all:?}");
        assert!(all.contains(&"--dbpass=a b{db}\"c'".to_string()), "{all:?}");
        let drupal = command_args("php drush --site-name={title} --yes", &v).unwrap();
        assert_eq!(drupal, ["php", "drush", "--site-name=My shop", "--yes"]);
        assert!(command_args("wp {missing}", &v).unwrap_err().to_string().contains("{missing}"));
    }

    #[test]
    fn laravel_stack_options_use_official_packages_and_preserve_plain_default() {
        let defaults = LaravelOptions::parse(&BTreeMap::new()).unwrap();
        assert_eq!(defaults.package, "laravel/laravel");
        assert!(defaults.database == LaravelDatabase::Mysql && !defaults.build_frontend);
        for stack in ["livewire", "react", "vue", "svelte"] {
            let options = LaravelOptions::parse(&vars(&[
                ("stack", stack), ("database", "sqlite"),
            ])).unwrap();
            assert_eq!(options.package, format!("laravel/{stack}-starter-kit"));
            assert!(options.database == LaravelDatabase::Sqlite && options.build_frontend);
            let steps = options.steps();
            assert!(matches!(&steps[0], Step::Run { cmd, .. } if cmd.contains(options.package)));
            assert!(steps.iter().any(|step| matches!(step, Step::EnvSet { set, .. } if set["DB_CONNECTION"] == "sqlite")));
        }
        let manual = LaravelOptions::parse(&vars(&[("stack", "react"), ("build_frontend", "false")])).unwrap();
        assert!(!manual.build_frontend);
            assert!(LaravelOptions::parse(&vars(&[("stack", "laravel/unrelated")])).is_err());
        assert!(LaravelOptions::parse(&vars(&[("database", "other")])).is_err());
        assert!(LaravelOptions::parse(&vars(&[("build_frontend", "yes")])).is_err());
    }

    #[test]
    fn laravel_postgres_uses_selected_service_and_pgsql_before_migrations() {
        for stack in ["blade", "livewire", "react", "vue", "svelte"] {
            for id in ["postgres", "postgres18", "postgres19"] {
                let options = LaravelOptions::parse(&vars(&[("stack", stack), ("database", id)])).unwrap();
                assert!(options.database == LaravelDatabase::Postgres(id));
                let steps = options.steps();
                assert!(matches!(&steps[1], Step::EnvSet { set, .. }
                    if set["DB_CONNECTION"] == "pgsql" && set["DB_PORT"] == "{db_port}"));
                assert!(matches!(&steps[2], Step::Run { cmd, .. } if cmd.contains("artisan migrate")));
            }
        }
    }

    #[test]
    fn args_split_with_quotes_and_empty_values() {
        assert_eq!(split_args(r#"wp core install --title="My Shop" --dbpass= x"#).unwrap(), ["wp", "core", "install", "--title=My Shop", "--dbpass=", "x"]);
        assert_eq!(split_args(r#"a "" b"#).unwrap(), ["a", "", "b"]);
        assert!(split_args(r#"a "b"#).is_err());
    }

    #[test]
    fn unresolved_detects_only_placeholders() {
        assert_eq!(unresolved("x {db} y").as_deref(), Some("db"));
        assert_eq!(unresolved("json {\"a\": 1} and ${x}").as_deref(), Some("x"));
        assert_eq!(unresolved("plain {} text"), None);
    }

    #[test]
    fn playwright_runs_locally_with_the_selected_node_and_port() {
        let recipe = load(&Paths { root: tmp("playwright") }, "playwright").unwrap();
        assert!(is_local_tool(&recipe.name));
        assert_eq!(recipe.vars["port"], "auto");
        assert_eq!(recipe.proxy.as_deref(), Some("{port}"));
        let values = vars(&[("project_node", "C:/Node JS/node.exe"), ("port", "48123")]);
        let args = split_args(&subst(&recipe.dev.unwrap(), &values)).unwrap();
        assert_eq!(args, ["C:/Node JS/node.exe", "node_modules/@playwright/test/cli.js", "test",
            "--ui", "--ui-host", "127.0.0.1", "--ui-port", "48123"]);
    }

    #[test]
    fn all_builtin_recipes_are_complete() {
        // After resolving built-in and template variables, each command must have no unresolved placeholders.
        let builtins = ["name", "venv_python", "domain", "title", "path", "db", "db_host", "db_port", "db_user", "db_pass", "db_pass_url", "db_user_url", "db_version_url", "local_mailer_dsn", "scheme", "ssl", "host", "url"];
        let paths = Paths { root: tmp("recipes") };
        let all = list(&paths);
        assert_eq!(all.len(), BUILTIN.len(), "All built-in templates must parse");
        for r in all {
            let mut v: BTreeMap<String, String> = builtins.iter().map(|k| (k.to_string(), "x".into())).collect();
            v.extend(r.vars.clone());
            v.insert("download".into(), "x".into());
            v.insert("release".into(), "x".into());
            resolve_vars(&mut v);
            let check = |what: &str, text: &str| {
                let s = subst(text, &v);
                assert_eq!(unresolved(&s), None, "{}: {what}: {text}", r.name);
            };
            if let Some(p) = &r.proxy {
                check("proxy", p);
            }
            check("docroot", &r.docroot);
            for s in &r.steps {
                match s {
                    Step::Run { cmd, .. } | Step::RunChecked { cmd, .. } => {
                        check("cmd", cmd);
                        split_args(&subst(cmd, &v)).unwrap();
                    }
                    Step::Note { text } => check("note", text),
                    Step::RequireFile { file } => check("file", file),
                    Step::EnvSet { set, .. } => set.values().for_each(|x| check("env", x)),
                    Step::FetchGithub { tag_prefix: Some(t), .. } => check("tag", t),
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn passwords_are_masked_in_logged_commands() {
        let line = "wp config create --dbuser=root --dbpass=dbUYSPguVQ5R2yYq --dbhost=h";
        assert_eq!(mask_secrets(line, &["dbUYSPguVQ5R2yYq"]), "wp config create --dbuser=root --dbpass=******** --dbhost=h");
        assert_eq!(mask_secrets(line, &["root"]), line, "The short default password is left intact");
        assert_eq!(mask_secrets(line, &[""]), line);
    }

    #[test]
    fn asset_patterns_and_versions() {
        assert!(asset_matches("prestashop_*.zip", "prestashop_8.2.1.zip"));
        assert!(!asset_matches("prestashop_*.zip", "prestashop_8.2.1.tar"));
        assert!(is_full_version("8.2.1") && !is_full_version("8.2") && !is_full_version("8.2.x"));
    }

    #[test]
    fn env_set_replaces_commented_and_appends() {
        let d = tmp("env");
        let f = d.join(".env");
        std::fs::write(&f, "APP_NAME=Laravel\n# DB_HOST=127.0.0.1\nDB_DATABASE=laravel\n").unwrap();
        env_set(&f, &vars(&[("DB_HOST", "10.0.0.1"), ("DB_DATABASE", "shop"), ("DB_PASSWORD", "")])).unwrap();
        let t = std::fs::read_to_string(&f).unwrap();
        assert_eq!(t, "APP_NAME=Laravel\nDB_HOST=10.0.0.1\nDB_DATABASE=shop\nDB_PASSWORD=\n");
    }

    #[test]
    fn steps_write_unzip_inner_remove_and_guard_paths() {
        let d = tmp("steps");
        let paths = Paths { root: d.join("ds") };
        let client = download::http_client().unwrap();
        // Nested ZIPs match the PrestaShop release layout.
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let mut inner = Vec::new();
        {
            let mut z = zip::ZipWriter::new(std::io::Cursor::new(&mut inner));
            z.start_file("index.php", opts).unwrap();
            z.write_all(b"<?php").unwrap();
            z.start_file("install/x.txt", opts).unwrap();
            z.write_all(b"x").unwrap();
            z.finish().unwrap();
        }
        let outer = d.join("outer.zip");
        {
            let mut z = zip::ZipWriter::new(std::fs::File::create(&outer).unwrap());
            z.start_file("prestashop.zip", opts).unwrap();
            z.write_all(&inner).unwrap();
            z.start_file("Install.html", opts).unwrap();
            z.write_all(b"x").unwrap();
            z.finish().unwrap();
        }
        let project = d.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let mut ctx = Ctx { paths: &paths, client: &client, project: project.clone(), vars: vars(&[("download", outer.to_str().unwrap()), ("domain", "a.test")]), laravel: false, node_home: None };

        run_step(&mut ctx, &Step::Unzip { file: None, inner: Some("prestashop.zip".into()), strip: None }).unwrap();
        assert!(project.join("index.php").exists() && project.join("install/x.txt").exists());
        assert!(!project.join(".ds-tmp").exists() && !project.join("Install.html").exists());

        run_step(&mut ctx, &Step::Remove { path: "install".into() }).unwrap();
        assert!(!project.join("install").exists());
        run_step(&mut ctx, &Step::Write { file: "a/b.txt".into(), content: "{domain}".into() }).unwrap();
        assert_eq!(std::fs::read_to_string(project.join("a/b.txt")).unwrap(), "a.test");
        assert!(run_step(&mut ctx, &Step::Remove { path: "../x".into() }).is_err());
        assert!(run_step(&mut ctx, &Step::Write { file: "/etc/x".into(), content: String::new() }).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn run_step_reports_failures_and_unknown_variables() {
        let d = tmp("run");
        let paths = Paths { root: d.join("ds") };
        let client = download::http_client().unwrap();
        let mut ctx = Ctx { paths: &paths, client: &client, project: d.clone(), vars: vars(&[("a", "1")]), laravel: false, node_home: None };
        assert!(run_step(&mut ctx, &Step::Run { cmd: "true".into(), ok_marker: None }).is_ok());
        assert!(run_step(&mut ctx, &Step::Run { cmd: "false".into(), ok_marker: None }).is_err());
        let e = run_step(&mut ctx, &Step::Run { cmd: "echo {nope}".into(), ok_marker: None }).unwrap_err().to_string();
        assert!(e.contains("nope"));

        // The marker permits a successful installer message despite a nonzero exit code.
        let cmd = "sh -c \"echo 'All good!'; exit 255\"".to_string();
        assert!(run_step(&mut ctx, &Step::Run { cmd: cmd.clone(), ok_marker: Some("All good".into()) }).is_ok());
        assert!(run_step(&mut ctx, &Step::Run { cmd: cmd.clone(), ok_marker: Some("Never printed".into()) }).is_err());
        assert!(run_step(&mut ctx, &Step::Run { cmd, ok_marker: None }).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn failed_template_is_rolled_back() {
        let d = tmp("rollback");
        let paths = Paths { root: d.join("ds") };
        paths.ensure().unwrap();
        let php_dir = paths.php_dir("8.3");
        std::fs::create_dir_all(&php_dir).unwrap();
        std::fs::write(php_dir.join("VERSION"), "8.3.1").unwrap();
        std::fs::write(php_dir.join("php-cgi.exe"), "").unwrap();
        let recipe = d.join("fail.toml");
        std::fs::write(
            &recipe,
            "name = \"fail\"\nlabel = \"x\"\ndescription = \"x\"\n\
             [[steps]]\ndo = \"write\"\nfile = \"index.php\"\ncontent = \"x\"\n\
             [[steps]]\ndo = \"run\"\ncmd = \"false\"\n",
        )
        .unwrap();
        let project = d.join("www").join("broken");
        let client = download::http_client().unwrap();
        let err = match create_site(
            &paths,
            &client,
            NewSite { name: "broken".into(), template: recipe.to_string_lossy().to_string(), path: project.clone(), domain: None, php: Some("8.3".into()), vars: Default::default(), profile: None, keep: false },
        ) {
            Ok(_) => panic!("The false command should fail"),
            Err(e) => e,
        };
        assert!(!err.registered, "The site must be unregistered after rollback");
        assert!(format!("{:#}", err.error).contains("Rolled back"));
        assert!(!project.exists(), "Project directory must be removed");
        assert!(Site::load(&paths, "broken").is_err() && !paths.vhosts_dir().join("broken.conf").exists());
    }

    #[cfg(unix)]
    #[test]
    fn keep_flag_leaves_failed_site_for_debugging() {
        let d = tmp("keep");
        let paths = Paths { root: d.join("ds") };
        paths.ensure().unwrap();
        let php_dir = paths.php_dir("8.3");
        std::fs::create_dir_all(&php_dir).unwrap();
        std::fs::write(php_dir.join("VERSION"), "8.3.1").unwrap();
        std::fs::write(php_dir.join("php-cgi.exe"), "").unwrap();
        let recipe = d.join("fail.toml");
        std::fs::write(&recipe, "name = \"fail\"\nlabel = \"x\"\ndescription = \"x\"\n[[steps]]\ndo = \"write\"\nfile = \"a.txt\"\ncontent = \"x\"\n[[steps]]\ndo = \"run\"\ncmd = \"false\"\n").unwrap();
        let project = d.join("www").join("kept");
        let client = download::http_client().unwrap();
        let err = match create_site(&paths, &client, NewSite { name: "kept".into(), template: recipe.to_string_lossy().to_string(), path: project.clone(), domain: None, php: Some("8.3".into()), vars: Default::default(), profile: None, keep: true }) {
            Ok(_) => panic!("The step should fail"),
            Err(e) => e,
        };
        assert!(err.registered && project.join("a.txt").exists() && Site::load(&paths, "kept").is_ok());
        assert!(format!("{:#}", err.error).contains("kept for debugging"));
    }
}
