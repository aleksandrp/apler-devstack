// Hide the console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::{BTreeSet, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};

use devstack_core::{databases, debug, download, phpprofiles, https, manifest, paths::Paths, pecl, php, ports, render, services, settings, shim, site::Site, templates};
use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder,
};

mod adminer;
mod adminer_update;
mod desktop_settings;
mod environment;
mod site_actions;
mod tray_menu;
mod updater;

const LOG_LIMIT: usize = 3000;

#[derive(Default)]
struct AppState {
    busy: Mutex<bool>,
    service_operation: Mutex<()>,
    exiting: AtomicBool,
    tray_window: Mutex<()>,
    tray_tab: Mutex<Option<&'static str>>,
    site_progress: Mutex<Option<SiteProgress>>,
    log: Mutex<VecDeque<String>>,
    adminer: Mutex<Option<adminer::Adminer>>,
}

type CmdResult<T> = Result<T, String>;

fn fmt_err(e: impl std::fmt::Display) -> String {
    format!("{e:#}")
}

fn paths() -> CmdResult<Paths> {
    Paths::discover().map_err(fmt_err)
}

/// Run blocking work outside the Tokio runtime so reqwest::blocking can be used safely.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> CmdResult<T> {
    tauri::async_runtime::spawn_blocking(move || std::thread::spawn(f).join().map_err(|_| "Internal error (thread panicked)".to_string()))
        .await
        .map_err(fmt_err)?
}

fn no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

// ---------- GUI settings ----------

fn projects_dir(p: &Paths) -> PathBuf {
    desktop_settings::DesktopSettings::load(p).projects_dir
}

// ---------- overview ----------

#[derive(Serialize)]
struct ServiceInfo {
    site_service: bool,
    name: String,
    version: String,
    extra_port: Option<u16>,
    /// Display name (site dev servers use site (node)).
    label: String,
    /// False if the installation is missing its executable.
    exe_ok: bool,
    running: bool,
    pid: Option<u32>,
    port: Option<u16>,
    port_open: bool,
    mem_mb: u64,
    uptime: u64,
}

#[derive(Clone, Serialize)]
struct SiteProgress {
    name: String,
    phase: String,
}

#[derive(Serialize)]
struct SiteInfo {
    name: String,
    profile: String,
    domain: String,
    url: String,
    php: String,
    proxy: Option<u16>,
    stack: &'static str,
    template: Option<String>,
    local_tool: bool,
    dev_service: bool,
    path: String,
    frontend_error: Option<String>,
    sqlite: bool,
    has_admin: bool,
    jobs: std::collections::BTreeMap<String, String>,
    proxy_listening: bool,
    services: Vec<String>,
    database_server: Option<String>,
}

#[derive(Serialize)]
struct PhpInstalled {
    branch: String,
    version: String,
}

#[derive(Serialize)]
struct Overview {
    root: String,
    projects_dir: String,
    services: Vec<ServiceInfo>,
    apache_installed: bool,
    mariadb_installed: bool,
    sites: Vec<SiteInfo>,
    php_installed: Vec<PhpInstalled>,
    php_default: Option<String>,
    /// PHP branch that the quick start installs.
    php_quick_start: &'static str,
    /// Node.js that new projects use.
    managed_node: bool,
    composer: bool,
    wpcli: bool,
    cacert: bool,
    in_path: bool,
    https_ca: bool,
    busy: bool,
    site_progress: Option<SiteProgress>,
}

fn build_overview(busy: bool, site_progress: Option<SiteProgress>) -> CmdResult<Overview> {
    let p = paths()?;
    let installed = manifest::installed(&p);
    let all = manifest::all_services(&p);
    let sys = services::snapshot();
    let statuses = services::statuses(&p, &all, &sys);
    let sites = Site::load_all(&p).map_err(fmt_err)?;
    let listening = services::open_ports(sites.iter().filter_map(|s| s.proxy));
    let bin = p.bin_dir();
    let in_path = std::env::var_os("PATH")
        .map(|v| std::env::split_paths(&v).any(|d| shim::is_inside(&d.to_string_lossy(), &bin.to_string_lossy())))
        .unwrap_or(false);
    Ok(Overview {
        root: p.root.to_string_lossy().to_string(),
        projects_dir: projects_dir(&p).to_string_lossy().to_string(),
        services: all
            .iter()
            .zip(statuses)
            .map(|(i, s)| {
                ServiceInfo {
                    site_service: i.manifest.raw.is_empty(),
                    exe_ok: manifest::exe_ok(i),
                    label: i.manifest.title.clone().unwrap_or_else(|| i.manifest.name.clone()),
                    name: s.name,
                    version: i.manifest.version.clone(),
                    extra_port: if i.manifest.name == "apache" && https::ca_exists(&p) {
                        Some(settings::https_port(&p))
                    } else {
                        i.manifest.run.as_ref().and_then(|run| run.extra_ports.first().copied())
                    },
                    running: s.running,
                    pid: s.pid,
                    port: s.port,
                    port_open: s.port_open,
                    mem_mb: s.mem_bytes / 1_048_576,
                    uptime: s.uptime_secs,
                }
            })
            .collect(),
        apache_installed: installed.iter().any(|i| i.manifest.name == "apache"),
        mariadb_installed: installed.iter().any(|i| i.manifest.name == "mariadb"),
        sites: sites
            .into_iter()
            .map(|s| {
                let recipe = devstack_core::project_info::recipe(&p, &s);
                let dev = s.effective_dev_cmd();
                let database_server = s.database.as_ref().map(|db| db.server.clone())
                    .or_else(|| devstack_core::project_info::local_database(&p, &s).map(|db| db.server));
                let stack = if !s.php.is_empty() { "php" }
                    else if dev.as_deref().is_some_and(|cmd| cmd.starts_with("./.venv/")) { "python" }
                    else if dev.is_some() || recipe == "blank-js" { "js" }
                    else if s.proxy.is_some() { "proxy" }
                    else { "html" };
                SiteInfo {
                    sqlite: adminer::sqlite_file(&s).is_some(),
                    has_admin: devstack_core::project_info::admin_route(&s, &recipe).is_some(),
                    template: templates::load(&p, &recipe).ok().map(|template| template.label),
                    local_tool: templates::is_local_tool(&recipe),
                    dev_service: dev.is_some() && s.proxy.is_some(),
                    stack,
                    profile: s.profile.clone(),
                    // Playwright's trace viewer connects to a second, dynamic loopback port.
                    url: match (recipe.as_str(), s.proxy) {
                        ("playwright", Some(port)) => format!("http://127.0.0.1:{port}/"),
                        _ => settings::site_url(&p, &s.domain),
                    },
                    name: s.name,
                    domain: s.domain,
                    php: s.php,
                    proxy: s.proxy,
                    path: s.path.to_string_lossy().to_string(),
                    frontend_error: s.frontend_error,
                    proxy_listening: s.proxy.is_some_and(|port| listening.contains(&port)),
                    jobs: s.jobs,
                    services: s.services,
                    database_server,
                }
            })
            .collect(),
        php_installed: php::installed_branches(&p)
            .into_iter()
            .map(|b| PhpInstalled { version: php::installed_version(&p, &b).unwrap_or_default(), branch: b })
            .collect(),
        php_default: php::default_branch(&p),
        php_quick_start: devstack_core::quickstart::PHP_BRANCH,
        managed_node: devstack_core::tools::managed_node_home(&p).is_some(),
        composer: p.tools_dir().join("composer.phar").exists(),
        wpcli: p.tools_dir().join("wp-cli.phar").exists(),
        cacert: p.cacert().exists(),
        in_path,
        https_ca: https::ca_exists(&p),
        busy,
        site_progress,
    })
}

#[tauri::command]
async fn overview(state: State<'_, AppState>) -> CmdResult<Overview> {
    let busy = *state.busy.lock().unwrap();
    let site_progress = state.site_progress.lock().unwrap().clone();
    blocking(move || build_overview(busy, site_progress)).await?
}

// Resolve the same local server as the Laravel recipe, before creating the site.
#[tauri::command]
async fn prepare_site_database(app: AppHandle, id: String, install: bool) -> CmdResult<bool> {
    blocking(move || {
        if !matches!(id.as_str(), "mariadb" | "postgres" | "postgres18" | "postgres19") {
            return Err("Unsupported database".into());
        }
        let state = app.state::<AppState>();
        let _operation = state.service_operation.lock().map_err(fmt_err)?;
        let p = paths()?;
        let lookup = || {
            if id == "mariadb" {
                databases::default_mysql_server(&p)
            } else {
                databases::local_servers(&p).into_iter().find(|db| db.id == id)
            }
        };
        let server = match lookup() {
            Some(server) => server,
            None if !install => return Ok(false),
            None => {
                let package = manifest::builtin(&id).ok_or("Unknown package")?;
                let spec = manifest::Manifest::parse(package).map_err(fmt_err)?;
                let client = download::http_client().map_err(fmt_err)?;
                let root = manifest::install(&p, &client, &spec, None).map_err(fmt_err)?;
                manifest::ensure_runtime(&p, &client, &spec, &root).map_err(fmt_err)?;
                lookup().ok_or("Database installation incomplete")?
            }
        };
        let server = databases::ensure_running(&p, &server).map_err(fmt_err)?;
        if !services::port_open(server.port) {
            return Err(format!("{}: port {} is not ready", server.name, server.port));
        }
        Ok(true)
    }).await?
}

// ---------- services ----------

fn ordered_services(p: &Paths, reverse: bool) -> Vec<manifest::Installed> {
    let mut list: Vec<_> = manifest::all_services(p);
    if !reverse {
        list.retain(|item| !item.manifest.name.starts_with("job-"));
    }
    list.sort_by_key(|i| (i.manifest.name == "apache") != reverse); // Start the database before Apache and stop them in reverse order.
    list
}

fn project_services(p: &Paths, action: &str) -> CmdResult<(Vec<manifest::Installed>, BTreeSet<String>)> {
    let sites = Site::load_all(p).map_err(fmt_err)?;
    let mut required = BTreeSet::new();
    if sites.is_empty() {
        return Ok((Vec::new(), required));
    }
    required.insert("apache".to_owned());
    let mut list = manifest::all_services(p);
    for site in sites {
        let binding = site.database.clone().or_else(|| devstack_core::project_info::local_database(p, &site));
        if let Some(db) = binding {
            if list.iter().any(|item| item.manifest.name == db.server && item.manifest.db.is_some()) {
                required.insert(db.server);
            }
        }
        if list.iter().any(|item| item.manifest.name == "mailpit")
            && matches!(devstack_core::project_info::recipe(p, &site).as_str(), "wordpress" | "laravel") {
            required.insert("mailpit".to_owned());
        }
        required.extend(site.services);
    }
    let running_jobs = (action != "start").then(services::snapshot);
    list.retain(|item| {
        let name = &item.manifest.name;
        if item.manifest.raw.is_empty() {
            if name.starts_with("job-") {
                return running_jobs.as_ref().is_some_and(|sys| services::status(p, item, sys).running);
            }
            return true;
        }
        required.remove(name)
    });
    list.sort_by_key(|item| match item.manifest.name.as_str() {
        name if name.starts_with("job-") => 3,
        "apache" => 2,
        _ if item.manifest.raw.is_empty() => 1,
        _ => 0,
    });
    if action == "stop" {
        list.reverse();
    }
    Ok((list, required))
}

#[cfg(test)]
mod project_service_tests {
    use super::*;

    #[test]
    fn bulk_actions_select_and_order_only_project_services() {
        let p = Paths { root: std::env::temp_dir().join(format!("devstack-project-services-{}", std::process::id())) };
        std::fs::create_dir(&p.root).unwrap();
        for package in ["apache", "mailpit", "mariadb", "postgres", "redis"] {
            let dir = p.root.join("packages").join(package).join("fixture");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(manifest::INSTALLED_MANIFEST), manifest::builtin(package).unwrap()).unwrap();
        }
        assert!(project_services(&p, "start").unwrap().0.is_empty());

        let project_path = p.root.join("legacy");
        std::fs::create_dir(&project_path).unwrap();
        std::fs::write(project_path.join("artisan"), "").unwrap();
        std::fs::write(project_path.join(".env"), "DB_CONNECTION=pgsql\nDB_HOST=localhost\nDB_PORT=5432\nDB_DATABASE=legacy\n").unwrap();
        let mut site: Site = toml::from_str(&format!(
            "name = 'legacy'\ndomain = 'legacy.test'\npath = {:?}\nservices = ['redis', 'missing']\n",
            project_path.to_string_lossy()
        )).unwrap();
        site.save(&p).unwrap();
        site.name = "web".into();
        site.domain = "web.test".into();
        site.proxy = Some(4173);
        site.dev_cmd = Some("npm run dev -- --port {port}".into());
        site.database = Some(devstack_core::site::ProjectDatabase { server: "mariadb".into(), name: "web".into() });
        site.jobs.insert("queue".into(), "php artisan queue:work".into());
        site.save(&p).unwrap();

        let start = ["mailpit", "mariadb", "postgres", "redis", "node-web", "apache"];
        for action in ["start", "restart", "stop"] {
            let (services, missing) = project_services(&p, action).unwrap();
            let names: Vec<_> = services.iter().map(|item| item.manifest.name.as_str()).collect();
            let expected: Vec<_> = if action == "stop" { start.into_iter().rev().collect() } else { start.to_vec() };
            assert_eq!(names, expected);
            assert_eq!(missing, BTreeSet::from(["missing".into()]));
        }
        std::fs::remove_dir_all(&p.root).unwrap();
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ServiceStatus {
    Started,
    AlreadyRunning,
    Stopped,
    Restarted,
    Failed,
}

#[derive(Serialize)]
struct ServiceOutcome {
    name: String,
    status: ServiceStatus,
}

fn service_outcome(app: Option<&AppHandle>, name: String, result: CmdResult<ServiceStatus>) -> ServiceOutcome {
    let (status, message) = match result {
        Ok(ServiceStatus::Started) => (ServiceStatus::Started, "started".into()),
        Ok(ServiceStatus::AlreadyRunning) => (ServiceStatus::AlreadyRunning, "already running".into()),
        Ok(ServiceStatus::Restarted) => (ServiceStatus::Restarted, "restarted".into()),
        Ok(ServiceStatus::Stopped) => (ServiceStatus::Stopped, "stopped".into()),
        Ok(ServiceStatus::Failed) => (ServiceStatus::Failed, "operation failed".into()),
        Err(error) => (ServiceStatus::Failed, format!("error: {error}")),
    };
    if let Some(app) = app {
        push_log(app, format!("{name}: {message}"));
    }
    ServiceOutcome { name, status }
}

fn do_action(p: &Paths, i: &manifest::Installed, action: &str) -> CmdResult<ServiceStatus> {
    match action {
        "start" => services::start(p, i)
            .map(|started| if started { ServiceStatus::Started } else { ServiceStatus::AlreadyRunning })
            .map_err(fmt_err),
        "stop" => services::stop(p, i).map(|_| ServiceStatus::Stopped).map_err(fmt_err),
        "restart" => {
            services::stop(p, i).map_err(fmt_err)?;
            services::start(p, i).map(|_| ServiceStatus::Restarted).map_err(fmt_err)
        }
        other => Err(format!("Unknown action: {other}")),
    }
}

fn all_services(app: Option<&AppHandle>, action: &str) -> CmdResult<Vec<ServiceOutcome>> {
    let p = paths()?;
    let list = ordered_services(&p, action == "stop");
    Ok(apply_service_actions(&p, app, action, list))
}

fn apply_service_actions(p: &Paths, app: Option<&AppHandle>, action: &str, list: Vec<manifest::Installed>) -> Vec<ServiceOutcome> {
    let mut stop_errors = std::collections::HashMap::new();
    if action == "restart" {
        for i in list.iter().rev() {
            if let Err(error) = services::stop(p, i) {
                stop_errors.insert(i.manifest.name.clone(), fmt_err(error));
            }
        }
    }
    list.iter().map(|i| {
        let name = i.manifest.name.clone();
        let result = if action == "restart" {
            let started = services::start(p, i).map_err(fmt_err);
            match (stop_errors.remove(&name), started) {
                (None, Ok(_)) => Ok(ServiceStatus::Restarted),
                (Some(stop), Err(start)) => Err(format!("{stop}\n{start}")),
                (Some(error), _) | (_, Err(error)) => Err(error),
            }
        } else {
            do_action(p, i, action)
        };
        service_outcome(app, name, result)
    }).collect()
}

#[tauri::command]
async fn service_action(app: AppHandle, name: String, action: String) -> CmdResult<ServiceOutcome> {
    blocking(move || {
        let state = app.state::<AppState>();
        let _operation = state.service_operation.lock().map_err(fmt_err)?;
        if state.exiting.load(Ordering::Relaxed) {
            return Err("The application is shutting down".into());
        }
        let result = paths().and_then(|p| {
            let inst = manifest::find_installed(&p, &name).map_err(fmt_err)?;
            do_action(&p, &inst, &action)
        });
        Ok(service_outcome(Some(&app), name, result))
    }).await?
}

#[tauri::command]
async fn all_action(app: AppHandle, action: String) -> CmdResult<Vec<ServiceOutcome>> {
    blocking(move || {
        let state = app.state::<AppState>();
        let _operation = state.service_operation.try_lock().map_err(|_| "busy")?;
        if state.exiting.load(Ordering::Relaxed) {
            return Err("The application is shutting down".into());
        }
        if *state.busy.lock().map_err(fmt_err)? {
            return Err("busy".into());
        }
        if !matches!(action.as_str(), "start" | "stop" | "restart") {
            return Err(format!("Unknown action: {action}"));
        }
        let p = paths()?;
        let (list, missing) = project_services(&p, &action)?;
        let mut outcomes = apply_service_actions(&p, Some(&app), &action, list);
        if action != "stop" {
            outcomes.extend(missing.into_iter().map(|name| {
                let error = format!("Service {name} is not installed");
                service_outcome(Some(&app), name, Err(error))
            }));
        }
        Ok(outcomes)
    }).await?
}

fn reload_apache(p: &Paths) -> CmdResult<()> {
    services::reload_apache(p, false).map(|_| ()).map_err(fmt_err)
}

// ---------- sites ----------

#[tauri::command]
async fn site_detect(path: PathBuf) -> CmdResult<devstack_core::site::ProjectFolder> {
    blocking(move || devstack_core::site::inspect_folder(&path).map_err(fmt_err)).await?
}

#[tauri::command]
async fn site_discover() -> CmdResult<Vec<PathBuf>> {
    blocking(move || {
        let p = paths()?;
        let settings = desktop_settings::DesktopSettings::load(&p);
        let mut seen: std::collections::HashSet<_> = Site::load_all(&p).map_err(fmt_err)?
            .into_iter().filter_map(|site| site.path.canonicalize().ok()).collect();
        let mut matches = Vec::new();
        // ponytail: inspect each configured directory and its direct children, not entire drives.
        for root in std::iter::once(settings.projects_dir).chain(settings.discovery_dirs) {
            let children = std::fs::read_dir(&root).ok().into_iter().flatten().filter_map(|entry| {
                let entry = entry.ok()?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                (entry.file_type().ok()?.is_dir() && !name.starts_with('.') && !matches!(name.as_ref(), "node_modules" | "vendor"))
                    .then(|| entry.path())
            });
            for path in std::iter::once(root).chain(children) {
                let Ok(canonical) = path.canonicalize() else { continue };
                if seen.insert(canonical) && devstack_core::site::inspect_folder(&path).is_ok_and(|project|
                    project.mode != "static" || !project.recipe.is_empty() || path.join("index.html").is_file())
                {
                    matches.push(path);
                }
            }
        }
        matches.sort();
        Ok(matches)
    }).await?
}

#[tauri::command]
async fn site_open_ide(name: String) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        let site = Site::load(&p, &name).map_err(fmt_err)?;
        desktop_settings::open_ide(&p, &site.path)
    }).await?
}

#[tauri::command]
fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[tauri::command]
fn app_licenses() -> CmdResult<String> {
    Ok(adminer_update::current(&paths()?).notice())
}

#[derive(Deserialize)]
struct SiteAttachment {
    name: String,
    path: String,
    domain: String,
    docroot: String,
    php: String,
    proxy: Option<u16>,
    dev_command: Option<String>,
}

#[tauri::command]
fn site_attach(app: AppHandle, title: String, site: SiteAttachment) -> CmdResult<()> {
    let mut args = vec!["site".into(), "add".into(), site.name.clone()];
    for (flag, value) in [("--path", site.path), ("--domain", site.domain), ("--docroot", site.docroot), ("--php", site.php)] {
        args.extend([flag.into(), value]);
    }
    if let Some(port) = site.proxy {
        args.extend(["--proxy".into(), port.to_string()]);
    }
    if let Some(command) = site.dev_command {
        args.push(format!("--dev-command={command}"));
    }
    start_task(&app, title, args, Some(SiteProgress { name: site.name, phase: "register".into() }))
}

#[tauri::command]
async fn site_set_php(name: String, branch: String) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        let mut s = Site::load(&p, &name).map_err(fmt_err)?;
        s.php = branch;
        s.save_and_render(&p).map_err(fmt_err)?;
        reload_apache(&p)
    })
    .await?
}

#[tauri::command]
async fn site_check(name: String) -> CmdResult<String> {
    blocking(move || {
        let p = paths()?;
        let s = Site::load(&p, &name).map_err(fmt_err)?;
        Ok(debug::site_selftest(&p, &s))
    })
    .await?
}

#[tauri::command]
async fn site_remove(name: String) -> CmdResult<String> {
    blocking(move || {
        let p = paths()?;
        for item in manifest::site_services(&p).into_iter().filter(|item|
            item.manifest.name == format!("node-{name}") || item.manifest.name.starts_with(&format!("job-{name}."))
        ) {
            services::stop(&p, &item).map_err(fmt_err)?;
        }
        Site::remove(&p, &name).map_err(fmt_err)?;
        render::render_all(&p).map_err(fmt_err)?;
        let hosts_note = match devstack_core::hosts::sync(&p) {
            Ok(_) => String::new(),
            Err(e) => format!(" (hosts file was not updated: {})", fmt_err(e)),
        };
        reload_apache(&p)?;
        Ok(format!("Removed {name} from Apler Devstack. Project files were kept{hosts_note}."))
    })
    .await?
}

#[tauri::command]
async fn site_jobs_save(app: AppHandle, name: String, jobs: std::collections::BTreeMap<String, String>) -> CmdResult<()> {
    blocking(move || {
        let state = app.state::<AppState>();
        let _operation = state.service_operation.try_lock().map_err(|_| "busy")?;
        let p = paths()?;
        let mut site = Site::load(&p, &name).map_err(fmt_err)?;
        let previous = std::mem::replace(&mut site.jobs, jobs);
        site.validate().map_err(fmt_err)?;
        for (job, command) in previous {
            if site.jobs.get(&job) != Some(&command) {
                let item = manifest::find_installed(&p, &format!("job-{name}.{job}")).map_err(fmt_err)?;
                services::stop(&p, &item).map_err(fmt_err)?;
            }
        }
        site.save(&p).map_err(fmt_err)
    }).await?
}

#[derive(Serialize)]
struct TemplateInfo {
    name: String,
    profile: String,
    label: String,
    description: String,
    uses_php: bool,
    language: String,
}

#[tauri::command]
async fn templates_list() -> CmdResult<Vec<TemplateInfo>> {
    blocking(|| {
        let p = paths()?;
        Ok(templates::list(&p)
            .into_iter()
            .map(|r| TemplateInfo {
                profile: r.profile.clone().unwrap_or_default(),
                uses_php: r.proxy.is_none() && !r.static_site,
                language: r.language.unwrap_or_else(|| {
                    if r.proxy.is_some() { "javascript".into() } else { "php".into() }
                }),
                name: r.name,
                label: r.label,
                description: r.description,
            })
            .collect())
    })
    .await?
}

#[derive(Deserialize)]
struct DjangoAdmin {
    username: String,
    email: String,
    password: String,
}

#[tauri::command]
fn site_new(app: AppHandle, name: String, template: String, php: Option<String>, vars: Vec<String>, keep: bool, profile: Option<String>, admin: Option<DjangoAdmin>) -> CmdResult<()> {
    let p = paths()?;
    let path = projects_dir(&p).join(&name);
    let mut args = vec![
        "site".to_string(),
        "new".into(),
        name.clone(),
        "--template".into(),
        template.clone(),
        "--path".into(),
        path.to_string_lossy().to_string(),
    ];
    if let Some(php) = php.filter(|p| !p.is_empty()) {
        args.extend(["--php".into(), php]);
    }
    if let Some(pr) = profile.filter(|p| !p.is_empty()) {
        args.extend(["--profile".into(), pr]);
    }
    if keep {
        args.push("--keep".into());
    }
    for v in vars.into_iter().filter(|v| !v.trim().is_empty()) {
        args.extend(["--var".into(), v.trim().to_string()]);
    }
    let progress = (template == "laravel").then(|| SiteProgress { name: name.clone(), phase: "dependencies".into() });
    let admin = admin.filter(|_| matches!(template.as_str(), "django" | "wagtail"));
    start_task_with_admin(&app, format!("New site {name} ({template})"), args, progress, admin)
}

#[tauri::command]
fn site_build_frontend(app: AppHandle, name: String, title: String) -> CmdResult<()> {
    let progress = SiteProgress { name: name.clone(), phase: "frontend".into() };
    start_task(&app, title, vec!["site".into(), "build-frontend".into(), name], Some(progress))
}

// ---------- ports ----------

#[derive(Serialize)]
struct PortRow {
    key: String,
    label: String,
    default: u16,
    current: u16,
    /// Process using the port, if it is unmanaged.
    busy: Option<String>,
    managed: bool,
    /// The current dev server port is its default.
    node: bool,
}

#[tauri::command]
async fn ports_get() -> CmdResult<Vec<PortRow>> {
    blocking(|| {
        let p = paths()?;
        let sys = services::snapshot();
        let running: Vec<String> = services::statuses(&p, &manifest::all_services(&p), &sys)
            .into_iter().filter(|s| s.running).map(|s| s.name).collect();
        let ports = ports::list(&p);
        let listening = services::open_ports(ports.iter().map(|i| i.current));
        Ok(ports
            .into_iter()
            .map(|i| {
                let owner = ports::owner_service(&i.key);
                let open = listening.contains(&i.current);
                let managed = open && running.iter().any(|r| *r == owner);
                let busy = if open && !managed {
                    Some(
                        services::port_owner(i.current)
                            .map(|(pid, name)| format!("{name} (PID {pid})"))
                            .unwrap_or_else(|| "port_other_process".into()),
                    )
                } else {
                    None
                };
                PortRow { key: i.key, label: i.label, default: i.default, current: i.current, busy, managed, node: i.node }
            })
            .collect())
    })
    .await?
}

#[tauri::command]
async fn ports_set(app: AppHandle, changes: std::collections::BTreeMap<String, u16>) -> CmdResult<String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let _operation = state.service_operation.lock().map_err(fmt_err)?;
        ports::apply(&paths()?, changes).map_err(fmt_err)
    }).await?
}

#[tauri::command]
async fn lan_access_get() -> CmdResult<bool> {
    blocking(|| settings::Settings::read(&paths()?).map(|s| s.lan).map_err(fmt_err)).await?
}

#[tauri::command]
async fn lan_access_set(app: AppHandle, enabled: bool) -> CmdResult<()> {
    blocking(move || {
        let state = app.state::<AppState>();
        let _operation = state.service_operation.lock().map_err(fmt_err)?;
        ports::set_lan(&paths()?, enabled).map_err(fmt_err)
    }).await?
}

#[tauri::command]
async fn ports_reset(app: AppHandle) -> CmdResult<String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let _operation = state.service_operation.lock().map_err(fmt_err)?;
        ports::reset(&paths()?).map_err(fmt_err)
    }).await?
}

// ---------- databases ----------

#[derive(Serialize)]
struct DbServerView {
    id: String,
    name: String,
    kind: String,
    kind_label: String,
    host: String,
    port: u16,
    user: String,
    password: String,
    local: bool,
    tls: Option<databases::RemoteTls>,
    /// Whether the local service is running.
    running: Option<bool>,
    exe_ok: bool,
}

#[derive(Serialize)]
struct Installable {
    package: String,
    label: String,
}

#[derive(Serialize)]
struct DbOverview {
    servers: Vec<DbServerView>,
    installable: Vec<Installable>,
}

#[tauri::command]
async fn db_servers() -> CmdResult<DbOverview> {
    blocking(|| {
        let p = paths()?;
        let sys = services::snapshot();
        let installed = manifest::installed(&p);
        databases::protect_remote_passwords(&p).map_err(fmt_err)?;
        let servers: Vec<DbServerView> = databases::all(&p).map_err(fmt_err)?
            .into_iter()
            .map(|d| {
                let inst = if d.local { installed.iter().find(|i| i.manifest.name == d.id) } else { None };
                DbServerView {
                    running: inst.map(|i| services::status(&p, i, &sys).running),
                    exe_ok: inst.map_or(true, manifest::exe_ok),
                    kind: d.kind.as_str().into(),
                    kind_label: d.kind.label().into(),
                    id: d.id,
                    name: d.name,
                    host: d.host,
                    port: d.port,
                    user: d.user,
                    password: d.password,
                    local: d.local,
                    tls: d.tls,
                }
            })
            .collect();
        let installable = manifest::builtin_databases()
            .into_iter()
            .filter(|pk| !servers.iter().any(|s| s.local && s.id == *pk))
            .filter_map(|pk| {
                let m = manifest::Manifest::parse(manifest::builtin(pk)?).ok()?;
                let kind = databases::Kind::parse(&m.db.as_ref()?.kind)?;
                Some(Installable { package: pk.to_string(), label: format!("{} {}", kind.label(), m.version) })
            })
            .collect();
        Ok(DbOverview { servers, installable })
    })
    .await?
}

#[derive(Serialize)]
struct DbRow {
    name: String,
    size: u64,
    size_text: String,
    system: bool,
}

#[tauri::command]
async fn db_databases(id: String) -> CmdResult<Vec<DbRow>> {
    blocking(move || {
        let p = paths()?;
        let s = databases::find(&p, &id).map_err(fmt_err)?;
        Ok(databases::list_databases(&s)
            .map_err(fmt_err)?
            .into_iter()
            .map(|d| DbRow { size_text: databases::format_size(d.size), name: d.name, size: d.size, system: d.system })
            .collect())
    })
    .await?
}

fn prepare_adminer(app: &AppHandle, p: &Paths, theme: &str, language: &str, url: impl FnOnce(&mut adminer::Adminer) -> String) -> CmdResult<String> {
    let state = app.state::<AppState>();
    let mut instance = state.adminer.lock().map_err(fmt_err)?;
    if !instance.as_mut().is_some_and(adminer::Adminer::is_running) {
        *instance = Some(adminer::Adminer::start(p)?);
    } else if let Some(server) = instance.as_mut() {
        server.refresh_version(p)?;
    }
    let server = instance.as_mut().expect("Adminer has started");
    let url = url(server);
    server.configure(theme, language)?;
    Ok(url)
}

#[tauri::command]
async fn db_adminer(app: AppHandle, id: String, database: Option<String>, theme: String, language: Option<String>) -> CmdResult<String> {
    blocking(move || {
        let p = paths()?;
        let server = databases::find(&p, &id).map_err(fmt_err)?;
        if server.tls.is_some() {
            return Err("adminer_remote_tls".into());
        }
        prepare_adminer(&app, &p, &theme, language.as_deref().unwrap_or("en"), |adminer| adminer.database_url(&server, database.as_deref()))
    }).await?
}

#[tauri::command]
async fn site_adminer(app: AppHandle, name: String, theme: String, language: Option<String>) -> CmdResult<String> {
    blocking(move || {
        let p = paths()?;
        let site = Site::load_all(&p).map_err(fmt_err)?.into_iter().find(|site| site.name == name);
        let database = site.as_ref().and_then(adminer::sqlite_file).ok_or("adminer_sqlite_missing")?;
        prepare_adminer(&app, &p, &theme, language.as_deref().unwrap_or("en"), |adminer| adminer.sqlite_url(&database))
    }).await?
}

#[tauri::command]
async fn db_create(id: String, name: String) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        let s = databases::find(&p, &id).map_err(fmt_err)?;
        databases::create_database(&s, &name).map_err(fmt_err)
    })
    .await?
}

#[tauri::command]
async fn db_drop(id: String, name: String) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        let s = databases::find(&p, &id).map_err(fmt_err)?;
        databases::drop_database(&s, &name).map_err(fmt_err)
    })
    .await?
}

#[tauri::command]
async fn db_test(kind: String, host: String, port: u16, user: String, password: String, tls: Option<databases::RemoteTls>) -> CmdResult<String> {
    blocking(move || {
        let kind = databases::Kind::parse(&kind).ok_or("Unknown server type")?;
        let s = databases::Server { id: String::new(), name: host.clone(), kind, host, port, user, password, local: false, tls };
        databases::test_connection(&s).map(|v| format!("Connection succeeded. Server version: {v}")).map_err(fmt_err)
    })
    .await?
}

#[tauri::command]
async fn db_remote_save(id: String, name: String, kind: String, host: String, port: u16, user: String, password: String, tls: Option<databases::RemoteTls>) -> CmdResult<String> {
    blocking(move || {
        let kind = databases::Kind::parse(&kind).ok_or("Unknown server type")?;
        databases::save_remote(&paths()?, databases::Remote { id, name, kind, host, port, user, password, protected_password: None, tls }).map_err(fmt_err)
    })
    .await?
}

#[tauri::command]
async fn db_remote_remove(id: String) -> CmdResult<()> {
    blocking(move || databases::remove_remote(&paths()?, &id).map_err(fmt_err)).await?
}

#[tauri::command]
async fn db_set_password(id: String, password: String) -> CmdResult<()> {
    blocking(move || databases::set_password(&paths()?, &id, &password).map_err(fmt_err)).await?
}

// ---------- PHP profiles ----------

#[derive(Serialize)]
struct ProfileView {
    name: String,
    label: String,
    extensions: Vec<String>,
    ini_text: String,
    builtin: bool,
    sites: Vec<String>,
}

#[derive(Serialize)]
struct BranchExt {
    branch: String,
    version: String,
    available: Vec<String>,
}

#[derive(Serialize)]
struct ProfilesOverview {
    profiles: Vec<ProfileView>,
    branches: Vec<BranchExt>,
    /// Core extensions are always enabled.
    base_extensions: Vec<String>,
}

#[tauri::command]
async fn php_profiles() -> CmdResult<ProfilesOverview> {
    blocking(|| {
        let p = paths()?;
        Ok(ProfilesOverview {
            profiles: phpprofiles::list(&p)
                .into_iter()
                .map(|x| ProfileView {
                    ini_text: phpprofiles::ini_text(&x),
                    sites: phpprofiles::sites_using(&p, &x.name),
                    name: x.name,
                    label: x.label,
                    extensions: x.extensions,
                    builtin: x.builtin,
                })
                .collect(),
            branches: php::installed_branches(&p)
                .into_iter()
                .map(|b| BranchExt { version: php::installed_version(&p, &b).unwrap_or_default(), available: php::extension_dlls(&p, &b), branch: b })
                .collect(),
            base_extensions: php::DEFAULT_EXTENSIONS.iter().map(|s| s.to_string()).collect(),
        })
    })
    .await?
}

/// Regenerate each site's php.ini and restart Apache after changing a profile.
fn apply_php_changes(p: &Paths) -> CmdResult<()> {
    render::render_all(p).map_err(fmt_err)?;
    reload_apache(p)
}

#[tauri::command]
async fn php_profile_save(name: String, label: String, extensions: Vec<String>, ini_text: String) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        let ini = phpprofiles::parse_ini_text(&ini_text).map_err(fmt_err)?;
        let builtin = phpprofiles::builtin().iter().any(|b| b.name == name);
        phpprofiles::save(&p, phpprofiles::Profile { name, label, extensions, ini, builtin }).map_err(fmt_err)?;
        apply_php_changes(&p)
    })
    .await?
}

#[tauri::command]
async fn php_profile_duplicate(from: String, new_name: String, label: String) -> CmdResult<()> {
    blocking(move || phpprofiles::duplicate(&paths()?, &from, &new_name, &label).map_err(fmt_err)).await?
}

#[tauri::command]
async fn php_profile_delete(name: String) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        phpprofiles::delete(&p, &name).map_err(fmt_err)?;
        apply_php_changes(&p)
    })
    .await?
}

#[tauri::command]
async fn site_set_profile(name: String, profile: String) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        if !phpprofiles::exists(&p, &profile) {
            return Err(format!("PHP profile {profile} was not found"));
        }
        let mut s = Site::load(&p, &name).map_err(fmt_err)?;
        s.profile = profile;
        s.save_and_render(&p).map_err(fmt_err)?;
        reload_apache(&p)
    })
    .await?
}

// ---------- PHP ----------

#[derive(Serialize)]
struct PhpRemote {
    branch: String,
    version: String,
    installed: Option<String>,
    is_default: bool,
}

#[tauri::command]
async fn php_ext_builds(app: AppHandle, extension: String, branch: String) -> CmdResult<Vec<String>> {
    blocking(move || {
        let p = paths()?;
        let client = download::http_client().map_err(fmt_err)?;
        pecl::compatible_branches(&p, &client, &extension, &branch).map_err(|error| {
            let detail = fmt_err(error);
            push_log(&app, detail.clone());
            detail
        })
    }).await?
}

#[tauri::command]
async fn php_remote() -> CmdResult<Vec<PhpRemote>> {
    blocking(|| {
        let p = paths()?;
        let client = download::http_client().map_err(fmt_err)?;
        let default = php::default_branch(&p);
        let mut v: Vec<PhpRemote> = php::fetch_releases(&client)
            .map_err(fmt_err)?
            .into_iter()
            .filter(|r| php::branch_key(&r.branch) >= php::MIN_BRANCH)
            .map(|r| PhpRemote {
                installed: php::installed_version(&p, &r.branch),
                is_default: default.as_deref() == Some(r.branch.as_str()),
                branch: r.branch,
                version: r.version,
            })
            .collect();
        v.reverse();
        Ok(v)
    })
    .await?
}

#[tauri::command]
async fn php_use(branch: String) -> CmdResult<()> {
    blocking(move || php::set_default(&paths()?, &branch).map_err(fmt_err)).await?
}

#[tauri::command]
async fn https_status() -> CmdResult<serde_json::Value> {
    blocking(|| {
        let p = paths()?;
        Ok(serde_json::json!({ "ca": https::ca_exists(&p), "trusted": https::is_trusted() }))
    })
    .await?
}

// ---------- background tasks (via apler-ds.exe) ----------

fn ds_exe() -> CmdResult<PathBuf> {
    let name = if cfg!(windows) { "apler-ds.exe" } else { "apler-ds" };
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        if dir.join(name).exists() {
            return Ok(dir.join(name));
        }
    }
    if let Ok(p) = paths() {
        if p.bin_dir().join(name).exists() {
            return Ok(p.bin_dir().join(name));
        }
    }
    Err(format!("Place {name} in the same folder as Apler Devstack."))
}

fn push_log(app: &AppHandle, line: String) {
    {
        let st = app.state::<AppState>();
        let mut log = st.log.lock().unwrap();
        log.push_back(line.clone());
        while log.len() > LOG_LIMIT {
            log.pop_front();
        }
    }
    let _ = app.emit("task-log", line);
}

fn start_task(app: &AppHandle, title: String, args: Vec<String>, site_progress: Option<SiteProgress>) -> CmdResult<()> {
    start_task_with_admin(app, title, args, site_progress, None)
}

fn start_task_with_admin(app: &AppHandle, title: String, args: Vec<String>, mut site_progress: Option<SiteProgress>, admin: Option<DjangoAdmin>) -> CmdResult<()> {
    if args.is_empty() {
        return Err("Empty command".into());
    }
    let state = app.state::<AppState>();
    {
        let mut busy = state.busy.lock().unwrap();
        if *busy {
            return Err("A task is already running. Check its progress in the log.".into());
        }
        *busy = true;
    }
    let exe = match ds_exe() {
        Ok(e) => e,
        Err(e) => {
            *state.busy.lock().unwrap() = false;
            return Err(e);
        }
    };

    *state.site_progress.lock().unwrap() = site_progress.clone();
    let app = app.clone();
    std::thread::spawn(move || {
        let _ = app.emit("task-start", serde_json::json!({ "title": title, "site": site_progress }));
        let logged = args.iter().map(|arg| {
            if arg.starts_with("admin_pass=") { "admin_pass=********" } else { arg }
        }).collect::<Vec<_>>().join(" ");
        push_log(&app, format!("$ apler-ds {logged}"));
        let mut cmd = Command::new(&exe);
        cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for name in templates::DJANGO_ADMIN_ENV {
            cmd.env_remove(name);
        }
        if let Some(admin) = admin {
            cmd.envs(templates::DJANGO_ADMIN_ENV.into_iter().zip([admin.username, admin.email, admin.password]));
        }
        if site_progress.is_some() {
            cmd.env("DEVSTACK_SITE_PROGRESS", "1");
        }
        let quick_start = args.first().is_some_and(|arg| arg == "quick-start");
        if quick_start {
            cmd.env("DEVSTACK_SETUP_PROGRESS", "1");
        }
        no_window(&mut cmd);

        let task_state = app.state::<AppState>();
        let _operation = args.first().is_some_and(|arg| arg == "uninstall")
            .then(|| task_state.service_operation.lock().unwrap_or_else(|err| err.into_inner()));
        let ok = match cmd.spawn() {
            Err(e) => {
                push_log(&app, format!("Could not start {}: {e}", exe.display()));
                false
            }
            Ok(mut child) => {
                let (tx, rx) = mpsc::channel::<String>();
                let mut readers = Vec::new();
                if let Some(out) = child.stdout.take() {
                    readers.push(pipe_lines(out, tx.clone()));
                }
                if let Some(err) = child.stderr.take() {
                    readers.push(pipe_lines(err, tx.clone()));
                }
                drop(tx);
                for line in rx {
                    if let (Some(progress), Some(phase)) = (&mut site_progress, line.strip_prefix("@@devstack-site-phase:")) {
                        if matches!(phase, "dependencies" | "database" | "frontend") {
                            progress.phase = phase.into();
                            *app.state::<AppState>().site_progress.lock().unwrap() = Some(progress.clone());
                            let _ = app.emit("site-phase", &*progress);
                            continue;
                        }
                    }
                    if let Some((name, step)) = line.strip_prefix("@@devstack-setup:").filter(|_| quick_start).and_then(|rest| rest.split_once(':')) {
                        let _ = app.emit("setup-step", serde_json::json!({ "name": name, "step": step }));
                        continue;
                    }
                    push_log(&app, line);
                }
                for r in readers {
                    let _ = r.join();
                }
                match child.wait() {
                    Ok(st) => {
                        push_log(&app, format!("--- finished, exit code {} ---", st.code().map_or("?".into(), |c| c.to_string())));
                        st.success()
                    }
                    Err(e) => {
                        push_log(&app, format!("Failed while waiting for the process: {e}"));
                        false
                    }
                }
            }
        };
        *app.state::<AppState>().site_progress.lock().unwrap() = None;
        *app.state::<AppState>().busy.lock().unwrap() = false;
        let _ = app.emit("task-done", serde_json::json!({ "ok": ok, "title": title, "site": site_progress }));
    });
    Ok(())
}

fn pipe_lines<R: std::io::Read + Send + 'static>(r: R, tx: mpsc::Sender<String>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for chunk in BufReader::new(r).split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&chunk).trim_end_matches('\r').to_string();
            if tx.send(line).is_err() {
                break;
            }
        }
    })
}

#[tauri::command]
fn run_task(app: AppHandle, title: String, args: Vec<String>) -> CmdResult<()> {
    start_task(&app, title, args, None)
}

#[tauri::command]
fn get_log(state: State<'_, AppState>) -> Vec<String> {
    state.log.lock().unwrap().iter().cloned().collect()
}

#[tauri::command]
async fn log_tail(source: String, name: String) -> CmdResult<String> {
    blocking(move || {
        let p = paths()?;
        if source == "service" {
            let item = manifest::find_installed(&p, &name).map_err(fmt_err)?;
            return Ok(services::logs(&p, &item.manifest.name, 400));
        }
        let kind = match source.as_str() {
            "access" => "access",
            "error" => "error",
            _ => return Err("Invalid log source".into()),
        };
        let site = Site::load(&p, &name).map_err(fmt_err)?;
        Ok(services::tail_file(&p.logs_dir().join(format!("{}-{kind}.log", site.name)), 400))
    }).await?
}

#[tauri::command]
fn clear_log(state: State<'_, AppState>) {
    state.log.lock().unwrap().clear();
}

// ---------- open a URL or folder ----------

#[tauri::command]
fn open_url(url: String) -> CmdResult<()> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("Only HTTP and HTTPS URLs are supported".into());
    }
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", &url]);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(&url);
        c
    };
    no_window(&mut cmd);
    cmd.spawn().map(|_| ()).map_err(fmt_err)
}

#[tauri::command]
fn open_path(path: String) -> CmdResult<()> {
    let mut cmd = Command::new(if cfg!(windows) { "explorer" } else { "xdg-open" });
    cmd.arg(&path);
    cmd.spawn().map(|_| ()).map_err(fmt_err)
}

// ---------- diagnostics ----------

#[derive(Serialize)]
struct DebugOut {
    text: String,
    file: String,
    dir: String,
}

#[tauri::command]
async fn debug_report(state: State<'_, AppState>) -> CmdResult<DebugOut> {
    let tail: Vec<String> = {
        let log = state.log.lock().unwrap();
        log.iter().skip(log.len().saturating_sub(200)).cloned().collect()
    };
    blocking(move || {
        let p = paths()?;
        let mut text = debug::report(&p);
        text.push_str(&format!(
            "\n===== GUI =====\napler-ds.exe: {}\nprojects folder: {}\n\n===== recent GUI task log (up to 200 lines) =====\n{}\n",
            ds_exe().map(|e| e.display().to_string()).unwrap_or_else(|e| e),
            projects_dir(&p).display(),
            if tail.is_empty() { "(empty)".to_string() } else { tail.join("\n") }
        ));
        p.ensure().map_err(fmt_err)?;
        let file = p.logs_dir().join("debug-report.txt");
        std::fs::write(&file, &text).map_err(fmt_err)?;
        Ok(DebugOut { text, file: file.to_string_lossy().to_string(), dir: p.logs_dir().to_string_lossy().to_string() })
    })
    .await?
}

// ---------- window and tray ----------

fn system_language_script() -> String {
    #[cfg(windows)]
    let locale = {
        use windows::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};

        let mut name = [0u16; 85]; // LOCALE_NAME_MAX_LENGTH
        let len = unsafe { LCIDToLocaleName(u32::from(GetUserDefaultUILanguage()), Some(&mut name), 0) };
        if len > 1 {
            String::from_utf16_lossy(&name[..len as usize - 1])
        } else {
            String::new()
        }
    };
    #[cfg(not(windows))]
    let locale = String::new();

    format!("globalThis.devstackSystemLanguage = {};", serde_json::json!(locale))
}

/// Create the window on demand and destroy it on close.
/// The tray-only application does not keep the main WebView in memory.
fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        return;
    }
    let _ = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .initialization_script(system_language_script())
        .title("Apler DevStack")
        .inner_size(1040.0, 720.0)
        .min_inner_size(800.0, 540.0)
        .build();
}

fn main() {
    let commands: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![
            overview,
            service_action,
            all_action,
            site_set_php,
            site_remove,
            site_check,
            site_new,
            site_detect,
            site_attach,
            site_discover,
            site_open_ide,
            site_jobs_save,
            app_version,
            app_licenses,
            site_build_frontend,
            templates_list,
            php_remote,
            php_ext_builds,
            php_profiles,
            php_profile_save,
            php_profile_duplicate,
            php_profile_delete,
            site_set_profile,
            php_use,
            db_servers,
            db_databases,
            db_adminer,
            site_adminer,
            site_actions::site_details,
            site_actions::site_login_get,
            site_actions::site_login_save,
            site_actions::site_open_admin,
            site_actions::site_open_terminal,
            site_actions::site_runtimes_save,
            site_actions::site_php_options,
            site_actions::site_domain_save,
            site_actions::site_stack_save,
            site_actions::site_stack_apply,
            site_actions::site_start,
            site_actions::site_database_save,
            site_actions::site_database_env,
            site_actions::site_database_backup,
            site_actions::site_database_restore,
            site_actions::site_export,
            site_actions::site_import,
            db_create,
            db_drop,
            db_test,
            db_remote_save,
            db_remote_remove,
            db_set_password,
            ports_get,
            ports_set,
            ports_reset,
            lan_access_get,
            lan_access_set,
            https_status,
            run_task,
            get_log,
            log_tail,
            clear_log,
            open_url,
            open_path,
            desktop_settings::settings_get,
            desktop_settings::settings_set,
            desktop_settings::terminal_pick,
            desktop_settings::project_folder_pick,
            environment::runtime_status,
            environment::node_catalog,
            environment::package_updates,
            adminer_update::update_adminer,
            updater::update_status,
            updater::update_check,
            updater::update_install,
            updater::update_cancel,
            updater::update_notice,
            prepare_site_database,
            debug_report,
            tray_menu::tray_take_tab,
            tray_menu::tray_action,
            tray_menu::tray_hide,
        ];
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_main(app)))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(AppState::default())
        .manage(updater::Updates::default())
        .invoke_handler(move |invoke| {
            let allowed = match invoke.message.webview_ref().label() {
                "main" => !matches!(invoke.message.command(), "tray_action" | "tray_hide"),
                "tray-menu" => matches!(invoke.message.command(), "tray_action" | "tray_hide" | "overview" | "service_action" | "update_status"),
                _ => false,
            };
            if !allowed {
                invoke.resolver.reject("This command is unavailable in this window");
                return true;
            }
            commands(invoke)
        })
        .setup(|app| {
            tray_menu::build(app.handle())?;
            let updated = updater::start(app.handle());
            let start_in_tray = paths().ok().is_some_and(|p| desktop_settings::DesktopSettings::load(&p).start_in_tray);
            if updated || !start_in_tray && !std::env::args().any(|a| a == "--tray") {
                show_main(app.handle());
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Failed to start the application")
        .run(|app, event| {
            if matches!(event, RunEvent::Exit) {
                app.state::<AppState>().adminer.lock().unwrap().take();
            }
            // Keep running in the tray when the last window closes.
            if let RunEvent::ExitRequested { api, code, .. } = event {
                if code.is_none() {
                    api.prevent_exit();
                }
            }
        });
}
