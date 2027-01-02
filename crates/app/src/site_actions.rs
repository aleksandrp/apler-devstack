use std::{
    sync::{atomic::{AtomicUsize, Ordering}, mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

use devstack_core::{browser_session, https, php, project_info::{self, Login}, settings, site::Site, templates};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tauri::{webview::{cookie::SameSite, Cookie, NewWindowResponse, PageLoadEvent}, AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::{blocking, fmt_err, open_url, paths, CmdResult};

#[derive(Serialize)]
pub struct Details {
    url: String,
    folder: String,
    document_root: String,
    template: Option<String>,
    version: Option<String>,
    php: Option<String>,
    proxy: Option<u16>,
    admin_url: Option<String>,
    has_login: bool,
    username: Option<String>,
    runtimes: BTreeMap<String, String>,
    node_versions: Vec<String>,
    python_versions: Vec<String>,
    node_requirement: Option<String>,
    python_requirement: Option<String>,
    python_venv: Option<String>,
    wordpress_multisite: Option<bool>,
    wordpress_accounts: Vec<String>,
    domain: String,
    https: bool,
    cms_domain_editable: bool,
    php_options: BTreeMap<String, String>,
    stacks: Vec<String>,
    services: Vec<String>,
    database: Option<devstack_core::site::ProjectDatabase>,
    database_servers: Vec<DatabaseChoice>,
    database_backups: Vec<String>,
}

#[derive(Serialize)]
struct DatabaseChoice {
    id: String,
    label: String,
    kind: &'static str,
    host: String,
    port: u16,
    local: bool,
}

#[derive(Deserialize, Serialize)]
struct StackProfile {
    php: String,
    php_profile: String,
    runtimes: BTreeMap<String, String>,
    services: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct PortableSite {
    format: u32,
    domain: String,
    docroot: String,
    php: String,
    php_profile: String,
    ini: BTreeMap<String, String>,
    extensions: Vec<String>,
    runtimes: BTreeMap<String, String>,
    services: Vec<String>,
}

#[tauri::command]
pub async fn site_export(name: String) -> CmdResult<String> {
    blocking(move || {
        let p = paths()?;
        let site = Site::load(&p, &name).map_err(fmt_err)?;
        serde_json::to_string_pretty(&PortableSite {
            format: 1, domain: site.domain, docroot: site.docroot, php: site.php, php_profile: site.profile,
            ini: site.ini.into_iter().filter(|(key, _)| PHP_OPTIONS.contains(&key.as_str())).collect(),
            extensions: site.extensions, runtimes: site.runtimes, services: site.services,
        }).map_err(fmt_err)
    }).await?
}

#[tauri::command]
pub async fn site_import(name: String, data: String) -> CmdResult<()> {
    blocking(move || {
        if data.len() > 256 * 1024 { return Err("site_import_invalid".into()); }
        let p = paths()?;
        let profile: PortableSite = serde_json::from_str(&data).map_err(fmt_err)?;
        if profile.format != 1 { return Err("site_import_invalid".into()); }
        let mut site = Site::load(&p, &name).map_err(fmt_err)?;
        if site.php.is_empty() != profile.php.is_empty() { return Err("site_stack_incompatible".into()); }
        if !profile.php.is_empty() && !php::installed_branches(&p).contains(&profile.php) {
            return Err("runtime_not_installed".into());
        }
        if !profile.php_profile.is_empty() && !devstack_core::phpprofiles::exists(&p, &profile.php_profile) {
            return Err("profiles_not_loaded".into());
        }
        validate_runtime_choices(&p, &site, &profile.runtimes)?;
        check_site_domain(&p, &name, &profile.domain)?;
        let root = site.path.canonicalize().map_err(fmt_err)?;
        let docroot = std::path::Path::new(&profile.docroot);
        if docroot.components().any(|component| !matches!(component, std::path::Component::Normal(_) | std::path::Component::CurDir))
            || !root.join(docroot).canonicalize().is_ok_and(|path| path.is_dir() && path.starts_with(&root)) {
            return Err("site_import_invalid".into());
        }
        for (key, value) in &profile.ini {
            if !valid_php_option(key, value) {
                return Err("site_import_invalid".into());
            }
        }
        validate_dependencies(&p, &profile.services)?;
        // Keep the locally selected folder, proxy command/port and database binding.
        site.domain = profile.domain;
        site.docroot = profile.docroot;
        site.php = profile.php;
        site.profile = profile.php_profile;
        site.ini.retain(|key, _| !PHP_OPTIONS.contains(&key.as_str()));
        site.ini.extend(profile.ini);
        site.extensions = profile.extensions;
        site.runtimes = profile.runtimes;
        site.services = profile.services;
        apply_site_network(&p, &site)
    }).await?
}

fn validate_dependencies(p: &devstack_core::paths::Paths, selected: &[String]) -> CmdResult<()> {
    let packages = devstack_core::manifest::installed(p);
    for service in selected {
        if !packages.iter().any(|item| item.manifest.name == *service && item.manifest.run.is_some()) {
            return Err(format!("Service {service} is not installed"));
        }
    }
    Ok(())
}

fn read_stacks(paths: &devstack_core::paths::Paths) -> CmdResult<BTreeMap<String, StackProfile>> {
    match std::fs::read(paths.root.join("stack-profiles.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(fmt_err),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(fmt_err(error)),
    }
}

#[tauri::command]
pub async fn site_details(name: String) -> CmdResult<Details> {
    blocking(move || {
        let p = paths()?;
        let site = Site::load(&p, &name).map_err(fmt_err)?;
        let recipe = project_info::recipe(&p, &site);
        let url = settings::site_url(&p, &site.domain);
        let admin_url = project_info::admin_route(&site, &recipe).map(|route| format!("{url}{route}"));
        let read = |file: &str| std::fs::read_to_string(site.path.join(file)).ok();
        let node_requirement = read(".nvmrc").or_else(|| read(".node-version")).map(|text| text.trim().to_owned())
            .or_else(|| {
                let package: serde_json::Value = serde_json::from_str(&read("package.json")?).ok()?;
                package["engines"]["node"].as_str().map(str::to_owned)
            });
        let python_requirement = read(".python-version").map(|text| text.trim().to_owned())
            .or_else(|| {
                let project: toml::Value = toml::from_str(&read("pyproject.toml")?).ok()?;
                project.get("project")?.get("requires-python")?.as_str().map(str::to_owned)
            });
        let wordpress_multisite = (recipe == "wordpress").then(|| project_info::wordpress_multisite(&site)).flatten();
        let wordpress_accounts = if recipe == "wordpress" {
            project_info::logins(&p, &site, &recipe).unwrap_or_default().into_iter()
                .map(|login| login.username).collect()
        } else { Vec::new() };
        let ini = std::fs::read_to_string(p.php_ini_dir(&name).join("php.ini")).unwrap_or_default();
        let php_options = ini.lines().filter_map(|line| line.split_once('=').map(|(key, value)| (key.trim(), value.trim())))
            .filter(|(key, _)| PHP_OPTIONS.contains(key))
            .map(|(key, value)| (key.to_owned(), value.to_owned())).collect();
        let mut database_backups: Vec<_> = std::fs::read_dir(p.root.join("backups").join("databases").join(&name))
            .ok().into_iter().flatten().flatten().filter_map(|entry| {
                let path = entry.path();
                (path.is_file() && path.extension().is_some_and(|ext| ext == "sql"))
                    .then(|| entry.file_name().to_string_lossy().into_owned())
            }).collect();
        database_backups.sort_unstable_by(|a, b| b.cmp(a));
        Ok(Details {
            url,
            folder: site.path.display().to_string(),
            document_root: site.document_root().display().to_string(),
            template: templates::load(&p, &recipe).ok().map(|r| r.label)
                .or_else(|| (!recipe.is_empty()).then_some(recipe.clone())),
            version: project_info::version(&site, &recipe),
            php: (!site.php.is_empty()).then(|| php::installed_version(&p, &site.php).unwrap_or_else(|| site.php.clone())),
            proxy: site.proxy,
            has_login: project_info::has_login(&p, &site, &recipe),
            username: project_info::load_login(&p, &site, &recipe).ok().flatten().map(|login| login.username),
            admin_url,
            runtimes: site.runtimes.clone(),
            node_versions: devstack_core::tools::runtime_versions(&p, true),
            python_versions: devstack_core::tools::runtime_versions(&p, false),
            node_requirement,
            python_requirement,
            python_venv: read(".venv/pyvenv.cfg").map(|_| site.path.join(".venv").display().to_string()),
            wordpress_multisite,
            wordpress_accounts,
            domain: site.domain.clone(),
            https: p.ssl_dir().join(format!("{name}.crt")).is_file() && devstack_core::https::ca_exists(&p),
            cms_domain_editable: matches!(recipe.as_str(), "wordpress" | "prestashop")
                && (recipe != "wordpress" || wordpress_multisite == Some(false))
                && devstack_core::project_info::local_database(&p, &site).is_some(),
            php_options,
            stacks: read_stacks(&p)?.into_keys().collect(),
            services: site.services,
            database: site.database,
            database_servers: devstack_core::databases::all(&p).unwrap_or_default().into_iter()
                .map(|server| DatabaseChoice {
                    id: server.id, label: server.name, kind: server.kind.as_str(), host: server.host, port: server.port, local: server.local,
                }).collect(),
            database_backups,
        })
    }).await?
}

#[tauri::command]
pub async fn site_database_backup(app: AppHandle, name: String) -> CmdResult<String> {
    blocking(move || {
        let state = app.state::<crate::AppState>();
        let _operation = state.service_operation.try_lock().map_err(|_| "busy")?;
        Ok(devstack_core::databases::backup_project(&paths()?, &name).map_err(fmt_err)?.display().to_string())
    }).await?
}

#[tauri::command]
pub async fn site_database_restore(app: AppHandle, name: String, backup: String, new_database: String) -> CmdResult<()> {
    blocking(move || {
        let state = app.state::<crate::AppState>();
        let _operation = state.service_operation.try_lock().map_err(|_| "busy")?;
        devstack_core::databases::restore_project_backup(&paths()?, &name, &backup, &new_database).map_err(fmt_err)
    }).await?
}

#[tauri::command]
pub async fn site_database_save(name: String, database: Option<devstack_core::site::ProjectDatabase>) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        let mut site = Site::load(&p, &name).map_err(fmt_err)?;
        if let Some(binding) = &database {
            devstack_core::databases::find(&p, &binding.server).map_err(fmt_err)?;
            if binding.name.is_empty() || binding.name.chars().count() > 128 || binding.name.chars().any(char::is_control) {
                return Err("Invalid database name".into());
            }
        }
        site.database = database;
        site.save(&p).map_err(fmt_err)
    }).await?
}

#[tauri::command]
pub async fn site_database_env(name: String, with_password: bool) -> CmdResult<String> {
    blocking(move || {
        let p = paths()?;
        let binding = Site::load(&p, &name).map_err(fmt_err)?.database.ok_or("site_database_unbound")?;
        let server = devstack_core::databases::find(&p, &binding.server).map_err(fmt_err)?;
        let driver = if server.kind.is_mysql_family() { "mysql" } else { "pgsql" };
        let value = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$"));
        let mut result = format!("DB_CONNECTION={driver}\nDB_HOST={}\nDB_PORT={}\nDB_DATABASE={}\nDB_USERNAME={}",
            value(&server.host), server.port, value(&binding.name), value(&server.user));
        if with_password { result.push_str(&format!("\nDB_PASSWORD={}", value(&server.password))); }
        Ok(result)
    }).await?
}

const PHP_OPTIONS: &[&str] = &["memory_limit", "upload_max_filesize", "post_max_size", "max_execution_time", "xdebug.mode"];

fn valid_php_option(key: &str, value: &str) -> bool {
    match key {
        "memory_limit" | "upload_max_filesize" | "post_max_size" => {
            let size = value.strip_suffix(['K', 'M', 'G', 'k', 'm', 'g']).unwrap_or(value);
            size.parse::<u64>().is_ok() || key == "memory_limit" && value == "-1"
        }
        "max_execution_time" => value.parse::<u32>().is_ok(),
        "xdebug.mode" => matches!(value, "debug" | "off"),
        _ => false,
    }
}

#[tauri::command]
pub async fn site_php_options(name: String, options: BTreeMap<String, String>) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        let mut site = Site::load(&p, &name).map_err(fmt_err)?;
        if site.php.is_empty() { return Err("PHP is not configured for this project".into()); }
        for (key, value) in options {
            let value = value.trim();
            if !PHP_OPTIONS.contains(&key.as_str()) { return Err("Invalid PHP option".into()); }
            if value.is_empty() { site.ini.remove(&key); }
            else if valid_php_option(&key, value) { site.ini.insert(key, value.to_owned()); }
            else { return Err(format!("Invalid PHP value for {key}")); }
        }
        if site.ini.get("xdebug.mode").is_some_and(|mode| mode == "debug") {
            if !php::extension_dlls(&p, &site.php).iter().any(|name| name == "xdebug") {
                return Err("runtime_install_xdebug".into());
            }
            if !site.extensions.iter().any(|name| name == "xdebug") {
                site.extensions.push("xdebug".into());
            }
        }
        site.save_and_render(&p).map_err(fmt_err)?;
        devstack_core::services::reload_apache(&p, false).map_err(fmt_err)?;
        Ok(())
    }).await?
}

#[tauri::command]
pub async fn site_domain_save(name: String, domain: String, update_cms: bool) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        let domain = domain.trim().to_ascii_lowercase();
        let mut site = Site::load(&p, &name).map_err(fmt_err)?;
        check_site_domain(&p, &name, &domain)?;
        if site.domain == domain { return Ok(()); }
        let previous = site.clone();
        site.domain = domain;
        apply_site_network(&p, &site)?;
        if update_cms {
            if let Err(error) = devstack_core::databases::rename_cms_domain(&p, &previous, &site.domain) {
                apply_site_network(&p, &previous)?;
                return Err(fmt_err(error));
            }
        }
        Ok(())
    }).await?
}

fn check_site_domain(p: &devstack_core::paths::Paths, name: &str, domain: &str) -> CmdResult<()> {
    devstack_core::site::validate_domain(domain).map_err(fmt_err)?;
    if Site::load_all(p).map_err(fmt_err)?.iter().any(|other| other.name != name && other.domain.eq_ignore_ascii_case(domain)) {
        return Err("site_domain_taken".into());
    }
    Ok(())
}

fn apply_site_network(p: &devstack_core::paths::Paths, site: &Site) -> CmdResult<()> {
    let previous = Site::load(p, &site.name).map_err(fmt_err)?;
    site.save_and_render(p).map_err(fmt_err)?;
    let outcome = devstack_core::hosts::sync(p).and_then(|_| devstack_core::services::reload_apache(p, false));
    if let Err(error) = outcome {
        previous.save_and_render(p).map_err(fmt_err)?;
        let _ = devstack_core::hosts::sync(p);
        let _ = devstack_core::services::reload_apache(p, false);
        return Err(fmt_err(error));
    }
    Ok(())
}

#[tauri::command]
pub async fn site_stack_save(name: String, profile: String, services: Vec<String>) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        let mut stacks = read_stacks(&p)?;
        let site = Site::load(&p, &name).map_err(fmt_err)?;
        let profile = profile.trim();
        if profile.is_empty() || profile.chars().count() > 80 { return Err("site_stack_name_invalid".into()); }
        validate_dependencies(&p, &services)?;
        stacks.insert(profile.to_owned(), StackProfile {
            php: site.php, php_profile: site.profile, runtimes: site.runtimes, services,
        });
        let target = p.root.join("stack-profiles.json");
        let temp = target.with_extension("tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(&stacks).map_err(fmt_err)?).map_err(fmt_err)?;
        std::fs::rename(temp, target).map_err(fmt_err)
    }).await?
}

#[tauri::command]
pub async fn site_stack_apply(name: String, profile: String) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        let mut site = Site::load(&p, &name).map_err(fmt_err)?;
        let stack = read_stacks(&p)?.remove(&profile).ok_or("site_stack_name_invalid")?;
        if site.php.is_empty() != stack.php.is_empty() { return Err("site_stack_incompatible".into()); }
        validate_runtime_choices(&p, &site, &stack.runtimes)?;
        validate_dependencies(&p, &stack.services)?;
        site.php = stack.php;
        site.profile = stack.php_profile;
        site.runtimes = stack.runtimes;
        site.services = stack.services;
        site.save_and_render(&p).map_err(fmt_err)?;
        devstack_core::services::reload_apache(&p, false).map_err(fmt_err)?;
        Ok(())
    }).await?
}

#[tauri::command]
pub async fn site_start(app: AppHandle, name: String) -> CmdResult<()> {
    blocking(move || {
        let state = app.state::<crate::AppState>();
        let _operation = state.service_operation.try_lock().map_err(|_| "busy")?;
        let p = paths()?;
        let site = Site::load(&p, &name).map_err(fmt_err)?;
        if let Some(database) = site.database.clone().or_else(|| project_info::local_database(&p, &site)) {
            if let Some(server) = devstack_core::databases::local_servers(&p).into_iter().find(|server| server.id == database.server) {
                devstack_core::databases::ensure_running(&p, &server).map_err(fmt_err)?;
            }
        }
        for dependency in site.services.iter().filter(|name| name.as_str() != "apache") {
            let item = devstack_core::manifest::find_installed(&p, dependency).map_err(fmt_err)?;
            devstack_core::services::start(&p, &item).map_err(fmt_err)?;
        }
        if site.proxy.is_some() && site.effective_dev_cmd().is_some() {
            let item = devstack_core::manifest::find_installed(&p, &format!("node-{name}")).map_err(fmt_err)?;
            devstack_core::services::start(&p, &item).map_err(fmt_err)?;
        }
        let apache = devstack_core::manifest::find_installed(&p, "apache").map_err(fmt_err)?;
        devstack_core::services::start(&p, &apache).map_err(fmt_err)?;
        Ok(())
    }).await?
}

#[tauri::command]
pub async fn site_runtimes_save(name: String, runtimes: BTreeMap<String, String>) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        let mut site = Site::load(&p, &name).map_err(fmt_err)?;
        validate_runtime_choices(&p, &site, &runtimes)?;
        site.runtimes = runtimes;
        site.save(&p).map_err(fmt_err)
    }).await?
}

fn validate_runtime_choices(p: &devstack_core::paths::Paths, site: &Site, runtimes: &BTreeMap<String, String>) -> CmdResult<()> {
        for (runtime, version) in runtimes {
            if !matches!(runtime.as_str(), "node" | "python") ||
                !devstack_core::tools::runtime_versions(p, runtime == "node").contains(version) {
                return Err("runtime_not_installed".into());
            }
        }
        if let Some(version) = runtimes.get("python") {
            let cfg = site.path.join(".venv/pyvenv.cfg");
            if cfg.is_file() {
                let text = std::fs::read_to_string(cfg).map_err(fmt_err)?;
                let old = text.lines().filter_map(|line| line.split_once('='))
                    .find(|(key, _)| matches!(key.trim(), "version" | "version_info"))
                    .map(|(_, value)| value.trim());
                if old != Some(version.as_str()) {
                    return Err("runtime_venv_mismatch".into());
                }
            }
        }
        Ok(())
}

#[tauri::command]
pub async fn site_login_get(name: String) -> CmdResult<Option<Login>> {
    blocking(move || {
        let p = paths()?;
        let site = Site::load(&p, &name).map_err(fmt_err)?;
        let recipe = project_info::recipe(&p, &site);
        project_info::load_login(&p, &site, &recipe).map_err(fmt_err)
    }).await?
}

#[tauri::command]
pub async fn site_login_save(name: String, login: Login) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        let site = Site::load(&p, &name).map_err(fmt_err)?;
        let recipe = project_info::recipe(&p, &site);
        project_info::admin_route(&site, &recipe).ok_or("No admin URL is saved for this site")?;
        project_info::save_login(&p, &site, &login).map_err(fmt_err)
    }).await?
}

fn login_paths(recipe: &str, admin_path: &str) -> Vec<String> {
    let admin = admin_path.trim_end_matches('/');
    let login_paths: &[&str] = match recipe {
        "wordpress" => &["/wp-login.php"],
        "drupal" => &["/user/login"],
        "django" | "wagtail" | "payload" | "sylius" => &["/admin/login"],
        "grav" => &["/admin", "/admin/login"],
        _ => return vec![
            admin.into(), format!("{admin}/index.php"), format!("{admin}/login"),
            format!("{admin}/index.php/login"),
        ],
    };
    login_paths.iter().map(|path| path.to_string()).collect()
}

#[tauri::command]
pub async fn site_open_admin(app: AppHandle, name: String, username: Option<String>) -> CmdResult<()> {
    blocking(move || {
        let p = paths()?;
        let site = Site::load(&p, &name).map_err(fmt_err)?;
        let recipe = project_info::recipe(&p, &site);
        let route = project_info::admin_route(&site, &recipe).ok_or("No admin URL is saved for this site")?;
        let url = Url::parse(&format!("{}{route}", settings::site_url(&p, &site.domain))).map_err(fmt_err)?;
        if url.host_str() != Some(site.domain.as_str()) || !matches!(url.scheme(), "http" | "https") {
            return Err("Invalid local admin URL".into());
        }
        let login = if let Some(username) = username {
            project_info::logins(&p, &site, &recipe).map_err(fmt_err)?.into_iter()
                .find(|login| login.username == username).ok_or("The saved account was not found").map(Some)?
        } else {
            project_info::load_login(&p, &site, &recipe).map_err(fmt_err)?
        };
        let Some(login) = login else {
            return open_url(url.to_string());
        };

        // Sign in out of sight, then open the browser with that session. If anything fails, the
        // browser still opens and shows the site's own login page.
        let address = sign_in(&app, &site, &recipe, &login, url.clone())
            .and_then(|(page, cookies)| {
                let tls = (page.scheme() == "https").then(|| https::site_cert_paths(&p, &site.name));
                browser_session::offer(&site.domain, tls, page.as_str(), &cookies).ok()
            })
            .unwrap_or_else(|| url.to_string());
        open_url(address)
    }).await?
}

const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(30);

/// Reports the state of the page in the hidden sign-in window.
const PAGE_STATE: &str = "({ href: location.href, ready: document.readyState !== 'loading', \
    login: [...document.querySelectorAll('input[type=\"password\"]')].some((input) => input.getClientRects().length > 0) })";

#[derive(Deserialize)]
struct PageState {
    href: String,
    ready: bool,
    login: bool,
}

struct HiddenWindow(WebviewWindow);

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        let _ = self.0.destroy();
    }
}

/// Submit the site's login form in a hidden private window. Return the page that follows and its cookies.
fn sign_in(app: &AppHandle, site: &Site, recipe: &str, login: &Login, mut url: Url) -> Option<(Url, Vec<String>)> {
    match recipe {
        // The dashboard redirects to login through Next.js client-side routing.
        "payload" => url.set_path("/admin/login"),
        // Drupal answers 403 at the admin address instead of redirecting to login.
        "drupal" => {
            let destination = url.path().to_owned();
            url.set_path("/user/login");
            url.query_pairs_mut().append_pair("destination", &destination);
        }
        _ => {}
    }
    let origin = url.origin();
    let allowed_navigation = origin.clone();
    let allowed_login = origin.clone();
    let paths = login_paths(recipe, url.path());
    let data = serde_json::json!({
        "origin": origin.ascii_serialization(),
        "paths": paths,
        "recipe": recipe,
        "login": login,
    });
    let script = Mutex::new(Some(format!("({})({data});", include_str!("site_login.js"))));
    let login_pages = Arc::new(AtomicUsize::new(0));
    let loaded = login_pages.clone();
    let window = WebviewWindowBuilder::new(app, format!("site-admin-{}", site.name), WebviewUrl::External(url))
        .inner_size(1100.0, 760.0)
        .visible(false)
        .focused(false)
        .skip_taskbar(true)
        .incognito(true)
        .devtools(false)
        .on_navigation(move |url| url.origin() == allowed_navigation)
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_page_load(move |window, page| {
            if page.event() == PageLoadEvent::Finished
                && page.url().origin() == allowed_login
                && paths.iter().any(|path| page.url().path().trim_end_matches('/') == path)
            {
                loaded.fetch_add(1, Ordering::SeqCst);
                if let Ok(mut pending) = script.lock() {
                    if let Some(code) = pending.take() {
                        // The script checks the same origin and path again in the live document.
                        let _ = window.eval(code);
                    }
                }
            }
        })
        .build().ok()?;
    let window = HiddenWindow(window);

    let deadline = Instant::now() + SIGN_IN_TIMEOUT;
    let mut previous = None;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        let (sender, receiver) = mpsc::channel();
        window.0.eval_with_callback(PAGE_STATE, move |state| { let _ = sender.send(state); }).ok()?;
        let state = receiver.recv_timeout(Duration::from_secs(5)).ok()
            .and_then(|state| serde_json::from_str::<PageState>(&state).ok());
        let Some(page) = state.filter(|state| state.ready) else {
            previous = None;
            continue;
        };
        if page.href.starts_with("chrome-error:") {
            return None;
        }
        if page.login && login_pages.load(Ordering::SeqCst) > 1 {
            return None; // The site showed the form again, so it rejected the account.
        }
        let current = Url::parse(&page.href).ok().filter(|url| {
            // Payload draws its form after the page has loaded.
            !page.login && url.origin() == origin && !(recipe == "payload" && url.path().starts_with("/admin/login"))
        });
        // Two equal answers in a row exclude a page that is being replaced.
        if current.is_some() && current == previous {
            let cookies = window.0.cookies().ok()?.iter()
                .filter_map(|cookie| set_cookie(cookie, &site.domain)).collect();
            return Some((current?, cookies));
        }
        previous = current;
    }
    None
}

/// Set-Cookie value for the site. Skip cookies of other hosts, which the private profile may share.
fn set_cookie(cookie: &Cookie, domain: &str) -> Option<String> {
    if cookie.domain() != Some(domain) {
        return None;
    }
    let mut cookie = cookie.clone();
    // Without Domain the cookie replaces the one that the site itself sets.
    cookie.unset_domain();
    if cookie.same_site() == Some(SameSite::None) && cookie.secure() != Some(true) {
        cookie.set_same_site(None); // Browsers reject SameSite=None without Secure.
    }
    Some(cookie.to_string())
}

#[tauri::command]
pub async fn site_open_terminal(name: String) -> CmdResult<()> {
    blocking(move || {
        let paths = paths()?;
        let site = Site::load(&paths, &name).map_err(fmt_err)?;
        crate::desktop_settings::open_terminal(&paths, &site)
    }).await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_cookies_keep_their_attributes() {
        let cookie = |text: &str| Cookie::parse(text.to_owned()).unwrap();
        assert_eq!(
            set_cookie(&cookie("wp=a%7Cb; Domain=shop.test; Path=/wp-admin; HttpOnly; Secure; SameSite=Lax"), "shop.test").unwrap(),
            "wp=a%7Cb; HttpOnly; SameSite=Lax; Secure; Path=/wp-admin",
        );
        assert_eq!(set_cookie(&cookie("s=1; Domain=shop.test; Path=/; SameSite=None"), "shop.test").unwrap(), "s=1; Path=/");
        assert!(set_cookie(&cookie("s=1; Domain=other.test; Path=/"), "shop.test").is_none());
    }
}
