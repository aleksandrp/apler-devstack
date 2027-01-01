//! Local and remote database servers, including MariaDB, MySQL, and PostgreSQL.
//! Local development databases bind to 127.0.0.1. Remote passwords are protected with Windows DPAPI.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use mysql::prelude::Queryable;
use serde::{Deserialize, Serialize};

use crate::{
    manifest::{self, Installed},
    paths::Paths,
    services, settings,
};

/// Default password for new local servers. Some CMS installers and clients require a nonempty password.
pub const DEFAULT_PASSWORD: &str = "root";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Mariadb,
    Mysql,
    Postgres,
}

impl Kind {
    pub fn parse(s: &str) -> Option<Kind> {
        match s.to_lowercase().as_str() {
            "mariadb" => Some(Kind::Mariadb),
            "mysql" => Some(Kind::Mysql),
            "postgres" | "postgresql" => Some(Kind::Postgres),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Mariadb => "mariadb",
            Kind::Mysql => "mysql",
            Kind::Postgres => "postgres",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Kind::Mariadb => "MariaDB",
            Kind::Mysql => "MySQL",
            Kind::Postgres => "PostgreSQL",
        }
    }
    pub fn is_mysql_family(self) -> bool {
        self != Kind::Postgres
    }
    pub fn default_port(self) -> u16 {
        if self == Kind::Postgres { 5432 } else { 3306 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteTls {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Remote {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<RemoteTls>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalCred {
    pub password: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub local: BTreeMap<String, LocalCred>,
    #[serde(default)]
    pub remote: Vec<Remote>,
}

impl Store {
    pub fn load(paths: &Paths) -> Self {
        Self::read(paths).unwrap_or_default()
    }

    fn read(paths: &Paths) -> Result<Self> {
        match std::fs::read_to_string(paths.servers_file()) {
            Ok(text) => toml::from_str(&text).context("Could not read the database settings"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        let mut stored = self.clone();
        for remote in &mut stored.remote {
            if !remote.password.is_empty() {
                let encrypted = crate::project_info::protected::transform(remote.password.as_bytes(), true)?;
                remote.protected_password = Some(hex::encode(encrypted));
                remote.password.clear();
            }
        }
        paths.ensure()?;
        let target = paths.servers_file();
        let temporary = target.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&temporary, toml::to_string_pretty(&stored)?)?;
        if let Err(error) = std::fs::rename(&temporary, &target) {
            let _ = std::fs::remove_file(temporary);
            return Err(error.into());
        }
        Ok(())
    }
}

pub fn protect_remote_passwords(paths: &Paths) -> Result<usize> {
    let store = Store::read(paths)?;
    let count = store.remote.iter().filter(|remote| !remote.password.is_empty()).count();
    if count > 0 {
        store.save(paths)?;
    }
    Ok(count)
}

/// Shared database server definition for the GUI and CLI.
#[derive(Debug, Clone, Serialize)]
pub struct Server {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub local: bool,
    pub tls: Option<RemoteTls>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DbEntry {
    pub name: String,
    pub size: u64,
    pub system: bool,
}

// ---------- credentials and server inventory ----------

/// Credentials for a local server, defaulting to root when no password has been recorded.
pub fn local_credentials(paths: &Paths, inst: &Installed) -> (String, String) {
    let user = inst.manifest.db.as_ref().map(|d| d.user.clone()).unwrap_or_else(|| "root".into());
    let pw = Store::load(paths).local.get(&inst.manifest.name).map(|c| c.password.clone()).unwrap_or_else(|| DEFAULT_PASSWORD.to_string());
    (user, pw)
}

pub fn local_servers(paths: &Paths) -> Vec<Server> {
    manifest::installed(paths)
        .into_iter()
        .filter_map(|i| {
            let kind = Kind::parse(&i.manifest.db.as_ref()?.kind)?;
            let (user, password) = local_credentials(paths, &i);
            Some(Server {
                id: i.manifest.name.clone(),
                name: format!("{} {}", kind.label(), i.manifest.version),
                kind,
                host: "127.0.0.1".into(),
                port: settings::service_port(paths, &i).unwrap_or(kind.default_port()),
                user,
                password,
                local: true,
                tls: None,
            })
        })
        .collect()
}

fn remote_server(r: Remote) -> Result<Server> {
    let password = match &r.protected_password {
        Some(value) => {
            let bytes = hex::decode(value).context("Invalid protected database password")?;
            String::from_utf8(crate::project_info::protected::transform(&bytes, false)?)
                .context("Could not decode the database password")?
        }
        None => r.password,
    };
    Ok(Server {
        id: r.id,
        name: r.name,
        kind: r.kind,
        host: r.host,
        port: r.port,
        user: r.user,
        password,
        local: false,
        tls: r.tls,
    })
}

pub fn all(paths: &Paths) -> Result<Vec<Server>> {
    let mut servers = local_servers(paths);
    for mut remote in Store::read(paths)?.remote {
        let name = remote.name.clone();
        // Display the entry for editing even when it was copied from another account.
        // find() still reports a DPAPI error for connection attempts.
        let server = remote_server(remote.clone()).or_else(|_| {
            remote.protected_password = None;
            remote.password.clear();
            remote_server(remote)
        }).with_context(|| format!("Remote database {name}"))?;
        servers.push(server);
    }
    Ok(servers)
}

pub fn find(paths: &Paths, id: &str) -> Result<Server> {
    if let Some(server) = local_servers(paths).into_iter().find(|server| server.id == id) {
        return Ok(server);
    }
    let remote = Store::read(paths)?.remote.into_iter().find(|remote| remote.id == id)
        .with_context(|| format!("Database server {id} was not found (apler-ds db servers)"))?;
    remote_server(remote).with_context(|| format!("Could not open credentials for {id}; save this connection again"))
}

/// Templates prefer local MariaDB and fall back to local MySQL.
pub fn default_mysql_server(paths: &Paths) -> Option<Server> {
    let locals = local_servers(paths);
    ["mariadb", "mysql"].iter().find_map(|k| locals.iter().find(|s| s.kind.as_str() == *k).cloned())
}

/// Start the local server if needed, then read credentials again in case startup changed the password.
pub fn ensure_running(paths: &Paths, s: &Server) -> Result<Server> {
    if s.local {
        let inst = manifest::find_installed(paths, &s.id)?;
        if !services::status(paths, &inst, &services::snapshot()).running {
            eprintln!("Starting {}...", s.name);
            services::start(paths, &inst)?;
        }
        return find(paths, &s.id);
    }
    Ok(s.clone())
}

// ---------- escaping ----------

fn sql_str(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}
fn pg_str(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}
fn pg_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}
fn my_ident(s: &str) -> String {
    format!("`{}`", s.replace('`', "``"))
}

/// Percent-encode passwords for connection URLs such as mysql://user:password@host/database.
pub fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

pub fn validate_db_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 63 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        bail!("Database names allow up to 63 ASCII letters, digits, and underscores (got {name:?})");
    }
    Ok(())
}

fn validate_password(pw: &str) -> Result<()> {
    if pw.is_empty() {
        bail!("Password must not be empty");
    }
    if pw.chars().any(|c| c.is_control()) {
        bail!("Password must not contain control characters");
    }
    Ok(())
}

// ---------- connections ----------

fn connect_mysql(s: &Server) -> Result<mysql::Conn> {
    let mut opts = mysql::OptsBuilder::new()
        .ip_or_hostname(Some(s.host.clone()))
        .tcp_port(s.port)
        .user(Some(s.user.clone()))
        .pass(if s.password.is_empty() { None } else { Some(s.password.clone()) })
        .tcp_connect_timeout(Some(Duration::from_secs(5)))
        .read_timeout(Some(Duration::from_secs(20)))
        .write_timeout(Some(Duration::from_secs(20)));
    if let Some(tls) = &s.tls {
        let ssl = mysql::SslOpts::default().with_root_cert_path(tls.ca_file.clone());
        opts = opts.ssl_opts(ssl).prefer_socket(false);
    }
    mysql::Conn::new(opts).map_err(|e| anyhow!("Could not connect to {}:{} as {}: {e}", s.host, s.port, s.user))
}

/// Extract the server message because the default tokio-postgres display only says db error.
fn pg_err(e: &postgres::Error) -> String {
    match e.as_db_error() {
        Some(d) => d.message().to_string(),
        None => e.to_string(),
    }
}

fn connect_pg(s: &Server) -> Result<postgres::Client> {
    let mut cfg = postgres::Config::new();
    cfg.host(&s.host).port(s.port).user(&s.user).dbname("postgres").connect_timeout(Duration::from_secs(5));
    if !s.password.is_empty() {
        cfg.password(&s.password);
    }
    let result = if let Some(tls) = &s.tls {
        cfg.ssl_mode(postgres::config::SslMode::Require);
        cfg.connect(crate::postgres_tls::PostgresTls::new(tls.ca_file.as_deref())?)
    } else {
        cfg.connect(postgres::NoTls)
    };
    result.map_err(|e| anyhow!("Could not connect to {}:{} as {}: {}", s.host, s.port, s.user,
        if s.tls.is_some() && e.as_db_error().is_none() {
            format!("{}: {}", e, std::error::Error::source(&e).map(|cause| cause.to_string()).unwrap_or_default())
        } else { pg_err(&e) }))
}

/// Test the connection and return the server version.
pub fn test_connection(s: &Server) -> Result<String> {
    if s.kind.is_mysql_family() {
        let mut c = connect_mysql(s)?;
        Ok(c.query_first::<String, _>("SELECT VERSION()")?.unwrap_or_default())
    } else {
        let mut c = connect_pg(s)?;
        Ok(c.query_one("SHOW server_version", &[])?.get::<_, String>(0))
    }
}

const MYSQL_SYSTEM: &[&str] = &["information_schema", "mysql", "performance_schema", "sys"];

/// List databases and their data and index sizes in bytes.
pub fn list_databases(s: &Server) -> Result<Vec<DbEntry>> {
    if s.kind.is_mysql_family() {
        let mut c = connect_mysql(s)?;
        // Disable MySQL 8's statistics cache for accurate sizes. Ignore the error on MariaDB, which lacks this variable.
        let _ = c.query_drop("SET SESSION information_schema_stats_expiry = 0");
        let rows: Vec<(String, u64)> = c.query(
            "SELECT s.SCHEMA_NAME, CAST(COALESCE(SUM(t.DATA_LENGTH + t.INDEX_LENGTH), 0) AS UNSIGNED) \
             FROM information_schema.SCHEMATA s LEFT JOIN information_schema.TABLES t ON t.TABLE_SCHEMA = s.SCHEMA_NAME \
             GROUP BY s.SCHEMA_NAME ORDER BY s.SCHEMA_NAME",
        )?;
        Ok(sort_entries(rows.into_iter().map(|(name, size)| DbEntry { system: MYSQL_SYSTEM.contains(&name.as_str()), name, size }).collect()))
    } else {
        let mut c = connect_pg(s)?;
        let rows = c.query("SELECT datname, pg_database_size(datname) FROM pg_database WHERE NOT datistemplate ORDER BY datname", &[])?;
        Ok(sort_entries(
            rows.iter()
                .map(|r| {
                    let name: String = r.get(0);
                    DbEntry { system: name == "postgres", name, size: r.get::<_, i64>(1).max(0) as u64 }
                })
                .collect(),
        ))
    }
}

/// Sort user databases before system databases, alphabetically within each group.
pub fn sort_entries(mut v: Vec<DbEntry>) -> Vec<DbEntry> {
    v.sort_by(|a, b| a.system.cmp(&b.system).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v
}

/// Delete an existing user database. Protect system databases such as information_schema, mysql, performance_schema, sys, and postgres.
/// Verify that the requested name exists.
pub fn drop_database(s: &Server, name: &str) -> Result<()> {
    let list = list_databases(s)?;
    let Some(entry) = list.iter().find(|d| d.name == name) else {
        bail!("Database {name} does not exist on {}", s.name);
    };
    if entry.system {
        bail!("System database {name} cannot be deleted");
    }
    if s.kind.is_mysql_family() {
        connect_mysql(s)?.query_drop(format!("DROP DATABASE {}", my_ident(name)))?;
    } else {
        let mut c = connect_pg(s)?;
        // Close other connections before dropping a PostgreSQL database.
        c.execute("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid()", &[&name])
            .map_err(|e| anyhow!("{}", pg_err(&e)))?;
        c.batch_execute(&format!("DROP DATABASE {}", pg_ident(name))).map_err(|e| anyhow!("{}", pg_err(&e)))?;
    }
    Ok(())
}

pub fn create_database(s: &Server, name: &str) -> Result<()> {
    create_database_inner(s, name, false)
}

pub fn create_new_database(s: &Server, name: &str) -> Result<()> {
    create_database_inner(s, name, true)
}

fn create_database_inner(s: &Server, name: &str, exclusive: bool) -> Result<()> {
    validate_db_name(name)?;
    if s.kind.is_mysql_family() {
        let if_missing = if exclusive { "" } else { "IF NOT EXISTS " };
        connect_mysql(s)?.query_drop(format!("CREATE DATABASE {if_missing}{} CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci", my_ident(name)))?;
    } else {
        let mut c = connect_pg(s)?;
        if exclusive || c.query_opt("SELECT 1 FROM pg_database WHERE datname = $1", &[&name])?.is_none() {
            c.batch_execute(&format!("CREATE DATABASE {} ENCODING 'UTF8' TEMPLATE template0", pg_ident(name)))?;
        }
    }
    Ok(())
}

// ---------- passwords ----------

fn set_password_mysql(c: &mut mysql::Conn, user: &str, pw: &str) -> Result<()> {
    let hosts: Vec<String> = c.query(format!("SELECT Host FROM mysql.user WHERE User = {}", sql_str(user)))?;
    if hosts.is_empty() {
        bail!("User {user} does not exist on this server");
    }
    // Try each administrator account, including localhost, address, and hostname entries.
    // Some installer-managed accounts reject ALTER USER. Require at least one successful change.
    let mut errors = Vec::new();
    let mut changed = 0;
    for h in hosts {
        match c.query_drop(format!("ALTER USER {}@{} IDENTIFIED BY {}", sql_str(user), sql_str(&h), sql_str(pw))) {
            Ok(()) => changed += 1,
            Err(e) => errors.push(format!("{user}@{h}: {e}")),
        }
    }
    if changed == 0 {
        bail!("Could not change the password: {}", errors.join("; "));
    }
    Ok(())
}

/// Change the local server password and update servers.toml. For remote servers,
/// update only the saved credentials.
pub fn set_password(paths: &Paths, id: &str, new_password: &str) -> Result<()> {
    validate_password(new_password)?;
    let s = find(paths, id)?;
    let mut store = Store::read(paths)?;
    if s.local {
        if s.kind.is_mysql_family() {
            let mut c = connect_mysql(&s)?;
            set_password_mysql(&mut c, &s.user, new_password)?;
        } else {
            connect_pg(&s)?.batch_execute(&format!("ALTER ROLE {} WITH PASSWORD {}", pg_ident(&s.user), pg_str(new_password)))?;
        }
        store.local.insert(s.id.clone(), LocalCred { password: new_password.to_string() });
    } else if let Some(r) = store.remote.iter_mut().find(|r| r.id == id) {
        r.password = new_password.to_string();
        r.protected_password = None;
    }
    store.save(paths)
}

/// Handle local credentials after the first successful startup:
/// - New servers without user databases get the default password.
/// - Preserve existing credentials so older sites keep working.
/// - Record the PostgreSQL password supplied during initialization.
pub fn after_start(paths: &Paths, inst: &Installed) -> Result<()> {
    let Some(db) = inst.manifest.db.as_ref() else { return Ok(()) };
    let Some(kind) = Kind::parse(&db.kind) else { return Ok(()) };
    let name = inst.manifest.name.clone();
    let mut store = Store::read(paths)?;
    if store.local.contains_key(&name) {
        return Ok(());
    }
    if kind == Kind::Postgres {
        store.local.insert(name, LocalCred { password: DEFAULT_PASSWORD.into() });
        return store.save(paths);
    }

    let (user, _) = local_credentials(paths, inst);
    let port = settings::service_port(paths, inst).unwrap_or(kind.default_port());
    let probe = |pw: &str| Server { id: name.clone(), name: name.clone(), kind, host: "127.0.0.1".into(), port, user: user.clone(), password: pw.into(), local: true, tls: None };

    if let Ok(mut c) = connect_mysql(&probe("")) {
        let user_dbs: u64 = c
            .query_first(format!(
                // mariadb-install-db creates an empty "test" database, which is not user data.
                "SELECT COUNT(*) FROM information_schema.SCHEMATA s WHERE s.SCHEMA_NAME NOT IN ({}) AND NOT (s.SCHEMA_NAME = 'test' \
                 AND NOT EXISTS (SELECT 1 FROM information_schema.TABLES t WHERE t.TABLE_SCHEMA = 'test'))",
                MYSQL_SYSTEM.iter().map(|n| sql_str(n)).collect::<Vec<_>>().join(",")
            ))?
            .unwrap_or(0);
        if user_dbs == 0 {
            set_password_mysql(&mut c, &user, DEFAULT_PASSWORD)?;
            store.local.insert(name, LocalCred { password: DEFAULT_PASSWORD.into() });
        } else {
            eprintln!("Warning: {name} has existing databases and an empty password. Set a password in Databases when ready");
            store.local.insert(name, LocalCred { password: String::new() });
        }
        return store.save(paths);
    }
    if connect_mysql(&probe(DEFAULT_PASSWORD)).is_ok() {
        store.local.insert(name, LocalCred { password: DEFAULT_PASSWORD.into() });
        return store.save(paths);
    }
    eprintln!("Warning: could not sign in to {name} with an empty or default password. Configure the password manually");
    Ok(())
}

// ---------- remote servers ----------

fn validate_remote(r: &Remote) -> Result<()> {
    if r.name.trim().is_empty() {
        bail!("Enter a server name");
    }
    if r.host.trim().is_empty() || r.host.chars().any(|c| c.is_whitespace()) {
        bail!("Enter a server address without spaces");
    }
    if r.port == 0 {
        bail!("Port must be between 1 and 65535");
    }
    if r.user.trim().is_empty() {
        bail!("Enter a username");
    }
    if let Some(file) = r.tls.as_ref().and_then(|tls| tls.ca_file.as_ref()) {
        anyhow::ensure!(file.is_absolute() && file.is_file(), "Choose a readable PEM CA file");
    }
    Ok(())
}

/// Add or update a remote server and return its ID. An empty ID adds a new entry.
pub fn save_remote(paths: &Paths, mut r: Remote) -> Result<String> {
    validate_remote(&r)?;
    let mut store = Store::read(paths)?;
    if r.id.is_empty() {
        let mut n = 1;
        while store.remote.iter().any(|x| x.id == format!("remote-{n}")) {
            n += 1;
        }
        r.id = format!("remote-{n}");
        store.remote.push(r.clone());
    } else if let Some(x) = store.remote.iter_mut().find(|x| x.id == r.id) {
        *x = r.clone();
    } else {
        bail!("Remote server {} was not found", r.id);
    }
    store.save(paths)?;
    Ok(r.id)
}

pub fn remove_remote(paths: &Paths, id: &str) -> Result<()> {
    let mut store = Store::read(paths)?;
    let before = store.remote.len();
    store.remote.retain(|r| r.id != id);
    if store.remote.len() == before {
        bail!("Remote server {id} was not found");
    }
    store.save(paths)
}

pub fn format_size(bytes: u64) -> String {
    const U: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let (mut v, mut i) = (bytes as f64, 0);
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{bytes} B") } else { format!("{v:.1} {}", U[i]) }
}

fn database_client(paths: &Paths, server: &Server, dump: bool) -> Result<std::process::Command> {
    let installed = manifest::find_installed(paths, &server.id)?;
    let names = match (server.kind, dump) {
        (Kind::Postgres, true) => &["pg_dump.exe"][..],
        (Kind::Postgres, false) => &["psql.exe"][..],
        (Kind::Mariadb, true) => &["mariadb-dump.exe", "mysqldump.exe"][..],
        (Kind::Mariadb, false) => &["mariadb.exe", "mysql.exe"][..],
        (Kind::Mysql, true) => &["mysqldump.exe"][..],
        (Kind::Mysql, false) => &["mysql.exe"][..],
    };
    let executable = names.iter().map(|name| installed.root.join("bin").join(name))
        .find(|path| path.is_file()).with_context(|| format!("Database client not found for {}", server.name))?;
    let mut command = std::process::Command::new(executable);
    if server.kind.is_mysql_family() {
        command.arg("--no-defaults").arg("--protocol=TCP").env("MYSQL_PWD", &server.password);
    } else {
        command.arg("--no-password").env("PGPASSWORD", &server.password);
    }
    command.arg("--host").arg(&server.host).arg("--port").arg(server.port.to_string())
        .arg(if server.kind.is_mysql_family() { "--user" } else { "--username" }).arg(&server.user);
    crate::util::hide_window(&mut command);
    Ok(command)
}

fn project_database(paths: &Paths, project: &str) -> Result<(Server, String, std::path::PathBuf)> {
    let site = crate::site::Site::load(paths, project)?;
    let binding = site.database.context("Select a database for this project first")?;
    let server = find(paths, &binding.server)?;
    anyhow::ensure!(server.local, "Managed backups are only available for local database servers");
    let folder = paths.root.join("backups").join("databases").join(site.name);
    Ok((ensure_running(paths, &server)?, binding.name, folder))
}

pub fn backup_project(paths: &Paths, project: &str) -> Result<std::path::PathBuf> {
    let (server, name, folder) = project_database(paths, project)?;
    let mut command = database_client(paths, &server, true)?;
    if server.kind.is_mysql_family() {
        command.args(["--single-transaction", "--", &name]);
    } else {
        command.args(["--format=plain", "--no-owner", "--no-privileges", "--dbname", &name]);
    }
    std::fs::create_dir_all(&folder)?;
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis();
    let file = folder.join(format!("{}-{time}.sql", server.kind.as_str()));
    let partial = file.with_extension("tmp");
    let output = std::fs::OpenOptions::new().write(true).create_new(true).open(&partial)?;
    let output = command.stdout(output).stderr(std::process::Stdio::piped()).output();
    let result = output.map_err(anyhow::Error::from).and_then(|output| {
        anyhow::ensure!(output.status.success(), "Database backup failed: {}", String::from_utf8_lossy(&output.stderr).trim());
        std::fs::rename(&partial, &file)?;
        Ok(file)
    });
    if result.is_err() { let _ = std::fs::remove_file(partial); }
    result
}

pub fn restore_project_backup(paths: &Paths, project: &str, filename: &str, new_database: &str) -> Result<()> {
    validate_db_name(new_database)?;
    let (server, _, folder) = project_database(paths, project)?;
    let prefix = format!("{}-", server.kind.as_str());
    anyhow::ensure!(filename.strip_prefix(&prefix).and_then(|file| file.strip_suffix(".sql"))
        .is_some_and(|date| !date.is_empty() && date.bytes().all(|byte| byte.is_ascii_digit())), "Select a backup created for this database engine");
    let backup = folder.join(filename).canonicalize()?;
    anyhow::ensure!(backup.starts_with(folder.canonicalize()?), "Backup is outside the project backup folder");
    let input = std::fs::File::open(backup)?;
    let mut command = database_client(paths, &server, false)?;
    if server.kind.is_mysql_family() {
        command.args(["--binary-mode", "--database", new_database]);
    } else {
        command.args(["-X", "--set", "ON_ERROR_STOP=1", "--dbname", new_database]);
    }
    create_new_database(&server, new_database)?;
    let output = command.stdin(input).output()?;
    anyhow::ensure!(output.status.success(), "Import into {new_database} failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    Ok(())
}

pub fn rename_cms_domain(paths: &Paths, site: &crate::site::Site, new_domain: &str) -> Result<()> {
    let recipe = crate::project_info::recipe(paths, site);
    anyhow::ensure!(recipe != "wordpress" || crate::project_info::wordpress_multisite(site) == Some(false),
        "WordPress Multisite requires a manual database domain change");
    let prefix = crate::project_info::cms_table_prefix(site, &recipe).context("Could not read the CMS database table prefix")?;
    let binding = crate::project_info::local_database(paths, site).context("Could not identify a local database in the CMS configuration")?;
    let server = find(paths, &binding.server)?;
    anyhow::ensure!(server.local && server.kind.is_mysql_family(), "CMS domain changes require a local MySQL or MariaDB database");
    let mut connection = connect_mysql(&ensure_running(paths, &server)?)?;
    connection.query_drop(format!("USE {}", my_ident(&binding.name)))?;
    let mut transaction = connection.start_transaction(mysql::TxOpts::default())?;
    if recipe == "wordpress" {
        let table = my_ident(&format!("{prefix}options"));
        let options: Vec<(String, String)> = transaction.query(format!(
            "SELECT option_name, option_value FROM {table} WHERE option_name IN ('home','siteurl')"
        ))?;
        for (key, address) in options {
            let Ok(mut url) = reqwest::Url::parse(&address) else { continue };
            if url.host_str() == Some(&site.domain) && matches!(url.scheme(), "http" | "https") {
                url.set_host(Some(new_domain)).map_err(|error| anyhow!("Invalid site URL: {error}"))?;
                transaction.exec_drop(format!("UPDATE {table} SET option_value=? WHERE option_name=? AND option_value=?"),
                    (url.as_str(), key, address))?;
            }
        }
    } else {
        let urls = my_ident(&format!("{prefix}shop_url"));
        let config = my_ident(&format!("{prefix}configuration"));
        let old_http = settings::site_host(paths, &site.domain, false);
        let old_https = settings::site_host(paths, &site.domain, true);
        let new_http = settings::site_host(paths, new_domain, false);
        let new_https = settings::site_host(paths, new_domain, true);
        transaction.exec_drop(format!("UPDATE {urls} SET domain=? WHERE domain IN (?,?)"),
            (&new_http, &site.domain, &old_http))?;
        transaction.exec_drop(format!("UPDATE {urls} SET domain_ssl=? WHERE domain_ssl IN (?,?)"),
            (&new_https, &site.domain, &old_https))?;
        transaction.exec_drop(format!("UPDATE {config} SET value=? WHERE name='PS_SHOP_DOMAIN' AND value IN (?,?)"),
            (&new_http, &site.domain, &old_http))?;
        transaction.exec_drop(format!("UPDATE {config} SET value=? WHERE name='PS_SHOP_DOMAIN_SSL' AND value IN (?,?)"),
            (&new_https, &site.domain, &old_https))?;
    }
    transaction.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> Paths {
        let root = std::env::temp_dir().join(format!("ds-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        Paths { root }
    }

    #[test]
    fn escaping_is_safe_for_quotes_and_backslashes() {
        assert_eq!(sql_str(r"a'b\c"), r"'a''b\\c'");
        assert_eq!(pg_str("it's"), "'it''s'");
        assert_eq!(pg_ident("my\"db"), "\"my\"\"db\"");
        assert_eq!(my_ident("a`b"), "`a``b`");
        assert_eq!(urlencode("p@ss:w/rd"), "p%40ss%3Aw%2Frd");
        assert_eq!(urlencode("root"), "root");
    }

    #[test]
    fn names_and_passwords_are_validated() {
        assert!(validate_db_name("shop_1").is_ok());
        for bad in ["", "a-b", "a b", "x;drop", "båse"] {
            assert!(validate_db_name(bad).is_err(), "{bad}");
        }
        assert!(validate_password("").is_err() && validate_password("a\nb").is_err() && validate_password("Pa$$ w0rd").is_ok());
    }

    #[test]
    fn remote_servers_roundtrip_and_validate() {
        let p = tmp("dbremote");
        let mk = |id: &str| Remote { id: id.into(), name: "Prod".into(), kind: Kind::Postgres, host: "db.example.com".into(), port: 5432, user: "app".into(), password: "pw".into(), protected_password: None, tls: Some(RemoteTls { ca_file: None }) };
        let id = save_remote(&p, mk("")).unwrap();
        assert_eq!(id, "remote-1");
        assert!(std::fs::read_to_string(p.servers_file()).unwrap().contains("protected_password"));
        assert!(!std::fs::read_to_string(p.servers_file()).unwrap().contains("password = \"pw\""));
        assert_eq!(save_remote(&p, mk("")).unwrap(), "remote-2");
        let mut upd = mk("remote-1");
        upd.name = "Staging".into();
        save_remote(&p, upd).unwrap();
        let s = find(&p, "remote-1").unwrap();
        assert_eq!((s.name.as_str(), s.local, s.kind), ("Staging", false, Kind::Postgres));
        assert!(s.tls.is_some());
        assert!(save_remote(&p, Remote { host: "a b".into(), ..mk("") }).is_err());
        assert!(save_remote(&p, Remote { port: 0, ..mk("") }).is_err());
        remove_remote(&p, "remote-1").unwrap();
        assert!(find(&p, "remote-1").is_err());
        assert!(remove_remote(&p, "nope").is_err());
    }

    #[test]
    fn user_databases_come_before_system_ones() {
        let e = |n: &str, system: bool| DbEntry { name: n.into(), size: 0, system };
        let sorted = sort_entries(vec![e("sys", true), e("zeta", false), e("Alpha", false), e("mysql", true)]);
        let names: Vec<_> = sorted.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "zeta", "mysql", "sys"]);
    }

    #[test]
    fn sizes_are_human_readable() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KiB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MiB");
    }
}
