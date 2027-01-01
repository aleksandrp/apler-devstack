use std::{fs, path::{Path, PathBuf}};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::{paths::Paths, site::Site};

#[derive(Clone, Deserialize, Serialize)]
pub struct Login {
    pub username: String,
    pub password: String,
}

fn record(paths: &Paths, site: &Site, suffix: &str) -> PathBuf {
    paths.sites_dir().join(format!("{}.{}", site.name, suffix))
}

pub fn save_recipe(paths: &Paths, site: &Site, recipe: &str) -> Result<()> {
    site.validate()?;
    Ok(fs::write(record(paths, site, "recipe"), recipe)?)
}

pub(crate) fn remove_records(paths: &Paths, site_name: &str) {
    for suffix in ["recipe", "login"] {
        let _ = fs::remove_file(paths.sites_dir().join(format!("{site_name}.{suffix}")));
    }
}

pub fn save_login(paths: &Paths, site: &Site, login: &Login) -> Result<()> {
    site.validate()?;
    if login.username.trim().is_empty() || login.password.is_empty() {
        bail!("Enter the administrator username and password");
    }
    let mut accounts = logins(paths, site, "")?;
    accounts.retain(|account| account.username != login.username);
    accounts.insert(0, login.clone());
    let bytes = protected::transform(&serde_json::to_vec(&accounts)?, true)?;
    let dest = record(paths, site, "login");
    let tmp = dest.with_extension("login.tmp");
    fs::write(&tmp, bytes)?;
    if let Err(error) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(error.into());
    }
    Ok(())
}

pub fn legacy_opencart_login(site: &Site) -> Option<Login> {
    let contents = fs::read_to_string(site.path.join("opencart-admin.txt")).ok()?;
    Some(Login {
        username: contents.lines().find_map(|line| line.strip_prefix("Username: "))?.to_string(),
        password: contents.lines().find_map(|line| line.strip_prefix("Password: "))?.to_string(),
    })
}

pub fn logins(paths: &Paths, site: &Site, recipe: &str) -> Result<Vec<Login>> {
    site.validate()?;
    match fs::read(record(paths, site, "login")) {
        Ok(bytes) => {
            let data = protected::transform(&bytes, false)?;
            Ok(serde_json::from_slice::<Vec<Login>>(&data).or_else(|_| {
                serde_json::from_slice::<Login>(&data).map(|login| vec![login])
            })?)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok((recipe == "opencart").then(|| legacy_opencart_login(site)).flatten().into_iter().collect())
        }
        Err(error) => Err(error.into()),
    }
}

pub fn load_login(paths: &Paths, site: &Site, recipe: &str) -> Result<Option<Login>> {
    Ok(logins(paths, site, recipe)?.into_iter().next())
}

pub fn has_login(paths: &Paths, site: &Site, recipe: &str) -> bool {
    record(paths, site, "login").is_file()
        || recipe == "opencart" && site.path.join("opencart-admin.txt").is_file()
}

pub fn recipe(paths: &Paths, site: &Site) -> String {
    if let Ok(recipe) = fs::read_to_string(record(paths, site, "recipe")) {
        return recipe;
    }
    detect_recipe(&site.path, &site.document_root()).to_owned()
}

pub(crate) fn detect_recipe(root: &Path, docroot: &Path) -> &'static str {
    let markers = [
        ("wordpress", docroot.join("wp-includes/version.php")),
        ("prestashop", root.join("src/Core/Version.php")),
        ("opencart", docroot.join("admin/controller/common/login.php")),
        ("drupal", docroot.join("core/lib/Drupal.php")),
        ("grav", root.join("system/defines.php")),
        ("sylius", root.join("config/routes/sylius_admin.yaml")),
        ("wagtail", root.join("config/settings/dev.py")),
        ("django", root.join("manage.py")),
        ("payload", root.join("app/src/payload.config.ts")),
        ("laravel", root.join("artisan")),
        ("symfony", root.join("bin/console")),
        ("nextjs", root.join("next.config.ts")),
        ("nextjs", root.join("next.config.mjs")),
        ("nextjs", root.join("next.config.js")),
        ("astro", root.join("astro.config.mjs")),
        ("astro", root.join("astro.config.ts")),
        ("astro", root.join("astro.config.js")),
    ];
    markers.into_iter().find(|(_, path)| path.is_file())
        .map(|(recipe, _)| recipe)
        .unwrap_or_default()
}

pub fn local_database(paths: &Paths, site: &Site) -> Option<crate::site::ProjectDatabase> {
    let root = site.document_root();
    let recipe = detect_recipe(&site.path, &root);
    let (name, host, port, postgres) = match recipe {
        "wordpress" => {
            let config = fs::read_to_string(root.join("wp-config.php")).ok()?;
            let value = |key| config.lines().find_map(|line| {
                let line = line.trim_start();
                if !line.starts_with("define") { return None; }
                let mut fields = line.split(['\'', '"']).skip(1);
                (fields.next()? == key && fields.next()?.trim() == ",").then(|| fields.next()).flatten()
            });
            let address = value("DB_HOST")?;
            let (host, port) = address.split_once(':').map_or((address, "3306"), |pair| pair);
            (value("DB_NAME")?.to_owned(), host.to_owned(), port.parse::<u16>().ok()?, false)
        }
        "prestashop" => {
            let config = fs::read_to_string(site.path.join("app/config/parameters.php")).ok()?;
            let value = |key| config.lines().find_map(|line| {
                let mut fields = line.trim_start().split(['\'', '"']);
                (fields.next()?.is_empty() && fields.next()? == key && fields.next()?.trim() == "=>")
                    .then(|| fields.next()).flatten()
            });
            (value("database_name")?.to_owned(), value("database_host")?.to_owned(),
                value("database_port").filter(|port| !port.is_empty()).unwrap_or("3306").parse::<u16>().ok()?, false)
        }
        "laravel" => {
            let env = fs::read_to_string(site.path.join(".env")).ok()?;
            let value = |key| env.lines().filter_map(|line| {
                let (name, value) = line.trim().split_once('=')?;
                (name.trim() == key).then(|| value.trim().trim_matches(['\'', '"']))
            }).last();
            let postgres = match value("DB_CONNECTION")? {
                "mysql" | "mariadb" => false,
                "pgsql" => true,
                _ => return None,
            };
            (value("DB_DATABASE")?.to_owned(), value("DB_HOST")?.to_owned(), value("DB_PORT")?.parse::<u16>().ok()?, postgres)
        }
        _ => return None,
    };
    if name.is_empty() || !matches!(host.as_str(), "127.0.0.1" | "localhost") { return None; }
    let server = crate::databases::local_servers(paths).into_iter()
        .find(|server| server.port == port && (server.kind == crate::databases::Kind::Postgres) == postgres)?;
    Some(crate::site::ProjectDatabase { server: server.id, name })
}

pub(crate) fn cms_table_prefix(site: &Site, recipe: &str) -> Option<String> {
    let (path, field) = match recipe {
        "wordpress" => (site.document_root().join("wp-config.php"), "$table_prefix"),
        "prestashop" => (site.path.join("app/config/parameters.php"), "'database_prefix'"),
        _ => return None,
    };
    let config = fs::read_to_string(path).ok()?;
    config.lines().find_map(|line| {
        let value = line.trim_start().strip_prefix(field)?.trim_start();
        let value = value.strip_prefix(if recipe == "wordpress" { "=" } else { "=>" })?.trim_start();
        let quote = value.chars().next().filter(|ch| matches!(ch, '\'' | '"'))?;
        let prefix = value.get(1..)?.split_once(quote)?.0;
        prefix.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_').then(|| prefix.to_owned())
    })
}

pub fn wordpress_multisite(site: &Site) -> Option<bool> {
    let config = fs::read_to_string(site.document_root().join("wp-config.php")).ok()?;
    Some(config.lines().any(|line| {
        let line: String = line.chars().filter(|ch| !ch.is_whitespace()).collect();
        line.starts_with("define('MULTISITE',true)") || line.starts_with("define(\"MULTISITE\",true)")
    }))
}

pub fn admin_route(site: &Site, recipe: &str) -> Option<String> {
    let route = match recipe {
        "wordpress" => "/wp-admin/",
        "drupal" => "/admin",
        "django" | "wagtail" | "opencart" => "/admin/",
        "grav" | "payload" | "sylius" => "/admin",
        "prestashop" => {
            let root = site.document_root();
            let mut folders: Vec<String> = fs::read_dir(root).ok()?.flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().into_string().ok()?;
                    if !name.starts_with("admin") || name == "admin-api"
                        || !name.bytes().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
                    {
                        return None;
                    }
                    let index = fs::read_to_string(entry.path().join("index.php")).ok()?;
                    index.contains("PS_ADMIN_DIR").then_some(name)
                })
                .collect();
            folders.sort_by_key(|name| (name == "admin", name.clone()));
            return folders.first().map(|name| format!("/{name}/"));
        }
        _ => return None,
    };
    Some(route.into())
}

fn php_constant(path: &Path, key: &str) -> Option<String> {
    let source = fs::read_to_string(path).ok()?;
    source.lines().find_map(|line| {
        if !line.contains(key) {
            return None;
        }
        line.split(['\'', '"']).find(|part| {
            part.starts_with(|ch: char| ch.is_ascii_digit())
                && part.contains('.')
                && part.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+'))
        }).map(str::to_owned)
    })
}

fn json_file(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn composer_version(root: &Path, package: &str) -> Option<String> {
    let lock = json_file(&root.join("composer.lock"))?;
    lock["packages"].as_array()?.iter().find(|entry| entry["name"] == package)?
        ["version"].as_str().map(str::to_owned)
}

fn python_version(root: &Path, package: &str) -> Option<String> {
    let lib = root.join(".venv/Lib/site-packages");
    fs::read_dir(lib).ok()?.flatten().find_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        let (candidate, version) = name.strip_suffix(".dist-info")?.split_once('-')?;
        candidate.eq_ignore_ascii_case(package).then(|| version.to_string())
    })
}

pub fn version(site: &Site, recipe: &str) -> Option<String> {
    let root = &site.path;
    let docroot = site.document_root();
    match recipe {
        "wordpress" => php_constant(&docroot.join("wp-includes/version.php"), "$wp_version"),
        "prestashop" => php_constant(&root.join("src/Core/Version.php"), "const VERSION ="),
        "opencart" => php_constant(&docroot.join("index.php"), "VERSION"),
        "drupal" => composer_version(root, "drupal/core").or_else(|| php_constant(&docroot.join("core/lib/Drupal.php"), "const VERSION")),
        "grav" => php_constant(&root.join("system/defines.php"), "GRAV_VERSION"),
        "sylius" => composer_version(root, "sylius/sylius"),
        "laravel" => composer_version(root, "laravel/framework"),
        "symfony" | "symfony-web" => composer_version(root, "symfony/framework-bundle"),
        "django" | "wagtail" | "fastapi" => python_version(root, recipe),
        "payload" | "react" | "vue" | "nextjs" | "astro" | "node-red" | "mockoon" | "playwright" => {
            let (root, package) = match recipe {
                "payload" => (root.join("app"), "payload"),
                "nextjs" => (root.clone(), "next"),
                "mockoon" => (root.clone(), "@mockoon/cli"),
                "playwright" => (root.clone(), "@playwright/test"),
                name => (root.clone(), name),
            };
            json_file(&root.join("node_modules").join(package).join("package.json"))
                .and_then(|data| data["version"].as_str().map(str::to_owned))
                .or_else(|| {
                    let lock = json_file(&root.join("package-lock.json"))?;
                    lock["packages"][format!("node_modules/{package}")]["version"].as_str().map(str::to_owned)
                })
        }
        _ => None,
    }
}

#[cfg(windows)]
pub(crate) mod protected {
    use anyhow::{Context, Result};
    use std::{ffi::c_void, ptr};

    #[repr(C)]
    struct Blob {
        size: u32,
        data: *mut u8,
    }

    #[link(name = "Crypt32")]
    extern "system" {
        fn CryptProtectData(input: *const Blob, description: *const u16, entropy: *const Blob,
            reserved: *mut c_void, prompt: *mut c_void, flags: u32, output: *mut Blob) -> i32;
        fn CryptUnprotectData(input: *const Blob, description: *mut *mut u16, entropy: *const Blob,
            reserved: *mut c_void, prompt: *mut c_void, flags: u32, output: *mut Blob) -> i32;
    }

    #[link(name = "Kernel32")]
    extern "system" {
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    pub(crate) fn transform(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>> {
        const CRYPTPROTECT_UI_FORBIDDEN: u32 = 1;
        let input = Blob { size: bytes.len().try_into()?, data: bytes.as_ptr() as *mut u8 };
        let mut output = Blob { size: 0, data: ptr::null_mut() };
        // DPAPI allocates the output with LocalAlloc and binds it to the current Windows user.
        unsafe {
            let success = if encrypt {
                CryptProtectData(&input, ptr::null(), ptr::null(), ptr::null_mut(), ptr::null_mut(),
                    CRYPTPROTECT_UI_FORBIDDEN, &mut output)
            } else {
                CryptUnprotectData(&input, ptr::null_mut(), ptr::null(), ptr::null_mut(), ptr::null_mut(),
                    CRYPTPROTECT_UI_FORBIDDEN, &mut output)
            };
            if success == 0 {
                return Err(std::io::Error::last_os_error()).context("Windows DPAPI");
            }
            let result = std::slice::from_raw_parts(output.data, output.size as usize).to_vec();
            if !encrypt {
                for index in 0..output.size as usize {
                    ptr::write_volatile(output.data.add(index), 0);
                }
            }
            LocalFree(output.data.cast());
            Ok(result)
        }
    }
}

#[cfg(not(windows))]
pub(crate) mod protected {
    pub(crate) fn transform(_: &[u8], _: bool) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("The credential store is available on Windows")
    }
}
