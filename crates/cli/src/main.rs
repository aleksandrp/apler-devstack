use std::net::TcpListener;
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use devstack_core::{apache, databases, debug, pecl, phpprofiles, download, quickstart, hosts, https, manifest, paths::Paths, php, ports, render, services, settings, setup, shim, site::Site, templates, tools, vcredist};

#[derive(Parser)]
#[command(name = "apler-ds", version, about = "Apler Devstack - a local development environment for Windows")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Install the components of a local server, for example `apler-ds quick-start apache php@8.3 mysql node mailpit tools`.
    /// Without names, the recommended set: Apache, PHP, MariaDB, Mailpit, Composer and WP-CLI
    QuickStart { components: Vec<String> },
    /// Check environment directories, ports, and installed PHP versions
    Doctor,
    /// Uninstall a managed component, keeping project files and database data
    Uninstall { kind: String, name: String },
    /// PHP versions
    Php {
        #[command(subcommand)]
        cmd: PhpCmd,
    },
    /// Install Python 3.13 in the Devstack directory
    #[command(name = "python-install")]
    PythonInstall,
    /// Install a specific Node.js or Python version for project use.
    RuntimeInstall { runtime: String, version: String },
    /// Install packages from manifests (Apache, MariaDB, and others)
    Pkg {
        #[command(subcommand)]
        cmd: PkgCmd,
    },
    /// Sites
    Site {
        #[command(subcommand)]
        cmd: SiteCmd,
    },
    /// Start services (all installed services if no names are given)
    Start { names: Vec<String> },
    /// Stop services (all if no names are given)
    Stop { names: Vec<String> },
    /// Restart services (all if no names are given)
    Restart { names: Vec<String> },
    /// Show service status, PID, port, memory usage, and uptime
    Status,
    /// Show recent service log lines
    Logs {
        name: String,
        #[arg(short, default_value_t = 40)]
        n: usize,
    },
    /// Database servers: `apler-ds db` (list), `apler-ds db list <id>`, `apler-ds db add-remote ...`, `apler-ds db password <id> <new-password>`
    Db {
        #[command(subcommand)]
        cmd: Option<DbCmd>,
    },
    /// Service ports (Apache, MariaDB): `apler-ds ports`, `apler-ds ports set apache=8080 apache-ssl=8443`, `apler-ds ports reset`
    Ports {
        #[command(subcommand)]
        cmd: Option<PortsCmd>,
    },
    /// Access to sites from the local network: `apler-ds lan`, `apler-ds lan on`, `apler-ds lan off`
    Lan {
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// Site templates
    Template {
        #[command(subcommand)]
        cmd: TemplateCmd,
    },
    /// Collect a diagnostic report. Use `--save` to write it to logs/
    Debug {
        #[arg(long)]
        save: bool,
    },
    /// Manage site domains in the hosts file
    Hosts {
        #[command(subcommand)]
        cmd: HostsCmd,
    },
    /// Set up HTTPS for local domains using a local certificate authority
    Https {
        #[command(subcommand)]
        cmd: HttpsCmd,
    },
    /// Internal command to write the hosts file with administrator privileges
    #[command(name = "elevated-hosts-apply", hide = true)]
    ElevatedHostsApply {
        #[arg(long)]
        root: PathBuf,
    },
    /// Composer, WP-CLI, and cacert.pem
    Tools {
        #[command(subcommand)]
        cmd: ToolsCmd,
    },
    /// Add `apler-ds`, `php`, `composer`, and `wp` to PATH with per-directory PHP selection
    Setup,
    /// Install Apache and mod_fcgid
    Apache {
        #[command(subcommand)]
        cmd: ApacheCmd,
    },
}

#[derive(Subcommand)]
enum DbCmd {
    /// Test the connection and show the server version
    Test { id: String },
    /// List databases and their sizes
    List { id: String },
    /// Create a database
    Create { id: String, name: String },
    /// Delete a database. Requires --yes. System databases are protected
    Drop {
        id: String,
        name: String,
        #[arg(long)]
        yes: bool,
    },
    /// Add a remote server
    AddRemote {
        #[arg(long)]
        name: String,
        /// mysql, mariadb, or postgres
        #[arg(long)]
        kind: String,
        #[arg(long)]
        host: String,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        user: String,
        #[arg(long, default_value = "")]
        password: String,
        /// Explicitly allow an unencrypted connection.
        #[arg(long)]
        no_tls: bool,
        /// Additional trusted PEM CA certificate.
        #[arg(long, conflicts_with = "no_tls")]
        ca_file: Option<PathBuf>,
    },
    RemoveRemote { id: String },
    /// Change the administrator password or update the saved password for a remote server
    Password { id: String, new_password: String },
}

#[derive(Subcommand)]
enum PortsCmd {
    /// Change ports (keys: apache, apache-ssl, mariadb) and restart running services
    Set {
        #[arg(value_name = "KEY=PORT", required = true)]
        values: Vec<String>,
    },
    /// Restore default ports (80, 443, 3306)
    Reset,
}

#[derive(Subcommand)]
enum TemplateCmd {
    /// List built-in templates and custom templates from the templates directory
    List,
}

#[derive(Subcommand)]
enum HostsCmd {
    /// Synchronize the hosts file with registered sites. Request elevation only when changes are needed
    Sync,
}

#[derive(Subcommand)]
enum HttpsCmd {
    /// Create and trust a local CA, then issue site certificates
    Setup,
    /// Show the status of the CA and site certificates
    Status,
    /// Remove trust for the CA and delete all site certificates
    Uninstall,
}

#[derive(Subcommand)]
enum ToolsCmd {
    /// Download or update composer.phar, wp-cli.phar, and cacert.pem
    Install,
}

#[derive(Subcommand)]
enum ApacheCmd {
    /// Download httpd and mod_fcgid from Apache Lounge, or use the given archives
    Install {
        #[arg(long)]
        from: Option<PathBuf>,
        #[arg(long)]
        fcgid: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum PhpCmd {
    /// List available and installed versions
    List,
    /// Install a PHP branch, for example `apler-ds php install 8.3`. Use `--from` for a local ZIP
    Install {
        branch: String,
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Default PHP version for php, Composer, and WP-CLI outside site directories
    Use { branch: String },
    /// Show which PHP version applies to the current directory and why
    Which,
    /// Manage PHP extension and settings profiles. Assign one with apler-ds site set <name> --profile prestashop
    Profiles,
    /// PHP extensions
    Ext {
        #[command(subcommand)]
        cmd: ExtCmd,
    },
}

#[derive(Subcommand)]
enum ExtCmd {
    /// List extensions available in an installed PHP version
    List { branch: String },
    /// Install a PECL extension (imagick, redis, xdebug, apcu, and others): apler-ds php ext install imagick --php 8.2
    Install {
        name: String,
        #[arg(long)]
        php: String,
    },
}

#[derive(Subcommand)]
enum PkgCmd {
    /// Install a built-in package or a package from a manifest. Use `--from` for a local archive
    Install {
        manifest: String,
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// List installed packages
    List,
}

#[derive(Subcommand)]
enum SiteCmd {
    /// Register a site and generate its configuration
    Add {
        name: String,
        #[arg(long)]
        path: PathBuf,
        #[arg(long, default_value = "8.3")]
        php: String,
        /// Defaults to <name>.test
        #[arg(long)]
        domain: Option<String>,
        /// Document root subdirectory, such as public or web
        #[arg(long, default_value = "")]
        docroot: String,
        /// Proxy to a server on this local port.
        #[arg(long)]
        proxy: Option<u16>,
        /// Development command. Use {port} to substitute the proxy port.
        #[arg(long)]
        dev_command: Option<String>,
    },
    /// Create a site from a template: apler-ds site new myshop --template wordpress
    New {
        name: String,
        #[arg(short, long)]
        template: String,
        /// Project directory (defaults to ./<name>)
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long)]
        php: Option<String>,
        /// Defaults to <name>.test
        #[arg(long)]
        domain: Option<String>,
        /// Template variables such as --var version=8.2.1. Repeat for additional variables
        #[arg(long = "var", value_name = "NAME=VALUE")]
        vars: Vec<String>,
        /// PHP profile (defaults to the template's profile)
        #[arg(long)]
        profile: Option<String>,
        /// Keep the site after a failed step for debugging
        #[arg(long)]
        keep: bool,
    },
    /// Retry the Laravel frontend build.
    BuildFrontend { name: String },
    /// Change site settings and regenerate its configuration
    Set {
        name: String,
        #[arg(long)]
        php: Option<String>,
        /// PHP profile: apler-ds php profiles
        #[arg(long)]
        profile: Option<String>,
    },
    /// Remove a site and keep its project files
    Remove { name: String },
    /// List sites
    List,
    /// Regenerate php.ini and virtual hosts for all sites
    Render,
}

/// Select services by name, or select all installed packages with a [run] section.
fn select(paths: &Paths, names: &[String], include_jobs: bool) -> Result<Vec<manifest::Installed>> {
    if names.is_empty() {
        let all: Vec<_> = manifest::all_services(paths).into_iter()
            .filter(|item| include_jobs || !item.manifest.name.starts_with("job-")).collect();
        if all.is_empty() {
            anyhow::bail!("No installed services (apler-ds pkg install mariadb, apler-ds apache install)");
        }
        return Ok(all);
    }
    names.iter().map(|n| manifest::find_installed(paths, n)).collect()
}

/// Apply site changes to hosts, Apache, and the site's Node.js development server.
/// `start_apache` starts Apache for new sites even if it was stopped.
fn apply_site_changes(paths: &Paths, start_apache: bool, node_site: Option<&str>) {
    sync_hosts(paths);
    if let Some(name) = node_site {
        match manifest::find_installed(paths, &format!("node-{name}")).and_then(|i| services::start(paths, &i)) {
            Ok(_) => println!("Started development server node-{name}"),
            Err(e) => eprintln!("Could not start node-{name}: {e:#}"),
        }
    }
    match services::reload_apache(paths, start_apache) {
        Ok(Some(m)) => println!("{m}"),
        Ok(None) => {}
        Err(e) => eprintln!("Could not apply the Apache configuration: {e:#}"),
    }
}

/// Synchronize hosts after saving site changes. A hosts error does not undo the changes.
fn sync_hosts(paths: &Paths) {
    match hosts::sync(paths) {
        Ok(hosts::Outcome::Unchanged) => {}
        Ok(hosts::Outcome::Written) => println!("Updated the hosts file"),
        Ok(hosts::Outcome::Elevated) => println!("Updated the hosts file with administrator privileges"),
        Err(e) => {
            eprintln!("Could not update the hosts file: {e:#}");
            eprintln!("Update it manually or retry with apler-ds hosts sync");
            for d in hosts::site_domains(paths) {
                eprintln!("  127.0.0.1 {d}");
            }
        }
    }
}

fn main() -> Result<()> {
    // When invoked as php.exe, composer.exe, or wp.exe, forward the arguments to the corresponding tool.
    if let Some(tool) = shim::invoked_as() {
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        match shim::run(tool, args) {
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("{tool}: {e:#}");
                std::process::exit(127);
            }
        }
    }

    let cli = Cli::parse();
    let paths = Paths::discover()?;
    let client = download::http_client()?;

    match cli.cmd {
        Cmd::Uninstall { kind, name } => {
            devstack_core::uninstall::uninstall(&paths, &kind, &name)?;
            println!("Removed {name} from Devstack.");
        }
        Cmd::Doctor => {
            println!("Data directory: {}", paths.root.display());
            let check: Vec<(u16, String)> = ports::list(&paths).into_iter().map(|p| (p.current, p.label.to_string())).collect();
            for (port, what) in check {
                let state = if TcpListener::bind(("127.0.0.1", port)).is_ok() { "available".to_string() } else { services::describe_busy_port(port) };
                println!("port {port:>5} ({what}): {state}");
            }
            println!("HTTPS: {}", if https::ca_exists(&paths) { "enabled (local CA exists)" } else { "disabled (apler-ds https setup)" });
            for r in php::fetch_releases(&client).unwrap_or_default() {
                if let Some(v) = php::installed_version(&paths, &r.branch) {
                    println!("PHP {} installed: {v}", r.branch);
                }
            }
        }
        Cmd::Php { cmd: PhpCmd::List } => {
            let default = php::default_branch(&paths);
            for r in php::fetch_releases(&client)? {
                if php::branch_key(&r.branch) < php::MIN_BRANCH {
                    continue;
                }
                let mut mark = match php::installed_version(&paths, &r.branch) {
                    Some(v) => format!("[installed {v}]"),
                    None => String::new(),
                };
                if default.as_deref() == Some(r.branch.as_str()) {
                    mark.push_str(" (default)");
                }
                println!("{:<5} {:<10} {mark}", r.branch, r.version);
            }
        }
        Cmd::Php { cmd: PhpCmd::Install { branch, from } } => {
            let v = php::install(&paths, &client, &branch, from.as_deref())?;
            println!("PHP {v} installed in {}", paths.php_dir(&branch).display());
            vcredist::ensure_for(&paths, &client, &paths.php_dir(&branch).join("php.exe"))?;
        }
        Cmd::Php { cmd: PhpCmd::Use { branch } } => {
            php::set_default(&paths, &branch)?;
            println!("Default: PHP {branch}");
        }
        Cmd::Php { cmd: PhpCmd::Profiles } => {
            for p in phpprofiles::list(&paths) {
                let used = phpprofiles::sites_using(&paths, &p.name);
                println!("{:<14} {:<22} extensions +{}, settings {}{}", p.name, p.label, p.extensions.len(), p.ini.len(), if used.is_empty() { String::new() } else { format!("  sites: {}", used.join(", ")) });
            }
        }
        Cmd::Php { cmd: PhpCmd::Ext { cmd: ExtCmd::List { branch } } } => {
            println!("{}", php::extension_dlls(&paths, &branch).join(", "));
        }
        Cmd::Php { cmd: PhpCmd::Ext { cmd: ExtCmd::Install { name, php } } } => {
            println!("{}", pecl::install(&paths, &client, &name, &php)?);
        }
        Cmd::Php { cmd: PhpCmd::Which } => {
            let r = shim::resolve(&paths, &std::env::current_dir()?)?;
            println!("PHP {} ({})\nphp.ini: {}", r.branch, r.reason, r.ini_dir.join("php.ini").display());
        }
        Cmd::Debug { save } => {
            let text = debug::report(&paths);
            if save {
                paths.ensure()?;
                let file = paths.logs_dir().join("debug-report.txt");
                std::fs::write(&file, &text)?;
                println!("Report saved: {}", file.display());
            } else {
                println!("{text}");
            }
        }
        Cmd::Db { cmd } => match cmd {
            None => {
                databases::protect_remote_passwords(&paths)?;
                for d in databases::all(&paths)? {
                    println!(
                        "{:<10} {:<22} {}:{}  username {}  password {}",
                        d.id,
                        d.name,
                        d.host,
                        d.port,
                        d.user,
                        if d.password.is_empty() { "(empty)".to_string() } else { d.password.clone() }
                    );
                }
            }
            Some(DbCmd::Test { id }) => {
                let s = databases::find(&paths, &id)?;
                println!("{} {}:{} — {}", s.name, s.host, s.port, databases::test_connection(&s)?);
            }
            Some(DbCmd::List { id }) => {
                let s = databases::find(&paths, &id)?;
                for d in databases::list_databases(&s)? {
                    println!("{:<28} {:>10}{}", d.name, databases::format_size(d.size), if d.system { "  (system)" } else { "" });
                }
            }
            Some(DbCmd::Create { id, name }) => {
                let s = databases::find(&paths, &id)?;
                databases::create_database(&s, &name)?;
                println!("Created database {name} on {}", s.name);
            }
            Some(DbCmd::Drop { id, name, yes }) => {
                if !yes {
                    anyhow::bail!("Deletion is permanent. Pass --yes to confirm");
                }
                let s = databases::find(&paths, &id)?;
                databases::drop_database(&s, &name)?;
                println!("Deleted database {name} from {}", s.name);
            }
            Some(DbCmd::AddRemote { name, kind, host, port, user, password, no_tls, ca_file }) => {
                let kind = databases::Kind::parse(&kind).ok_or_else(|| anyhow::anyhow!("Server type: mysql, mariadb, or postgres"))?;
                let id = databases::save_remote(
                    &paths,
                    databases::Remote { id: String::new(), name, kind, host, port: port.unwrap_or(kind.default_port()), user, password,
                        protected_password: None, tls: (!no_tls).then_some(databases::RemoteTls { ca_file }) },
                )?;
                println!("Added server: {id}");
            }
            Some(DbCmd::RemoveRemote { id }) => {
                databases::remove_remote(&paths, &id)?;
                println!("Removed");
            }
            Some(DbCmd::Password { id, new_password }) => {
                databases::set_password(&paths, &id, &new_password)?;
                println!("Changed the password for {id}");
            }
        },
        Cmd::Ports { cmd } => match cmd {
            None => {
                for p in ports::list(&paths) {
                    let note = if p.current != p.default { format!(" (default {})", p.default) } else { String::new() };
                    println!("{:<12} {:<14} {}{note}", p.key, p.label, p.current);
                }
            }
            Some(PortsCmd::Set { values }) => {
                let mut map = std::collections::BTreeMap::new();
                for v in values {
                    let (k, p) = v.split_once('=').ok_or_else(|| anyhow::anyhow!("Expected KEY=PORT, got {v}"))?;
                    let port: u16 = p.parse().map_err(|_| anyhow::anyhow!("Port {p} must be an integer from 1 to 65535"))?;
                    map.insert(k.to_string(), port);
                }
                println!("{}", ports::apply(&paths, map)?);
                sync_hosts(&paths);
            }
            Some(PortsCmd::Reset) => println!("{}", ports::reset(&paths)?),
        },
        Cmd::Lan { state } => {
            if let Some(state) = state {
                ports::set_lan(&paths, state == "on")?;
            }
            println!("Sites are {}", if settings::Settings::read(&paths)?.lan { "available on the local network" } else { "available on this computer only" });
        }
        Cmd::Template { cmd: TemplateCmd::List } => {
            for r in templates::list(&paths) {
                println!("{:<12} {}", r.name, r.description);
                if !r.vars.is_empty() {
                    let v: Vec<String> = r.vars.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    println!("{:<12} variables: {}", "", v.join("  "));
                }
            }
        }
        Cmd::Hosts { cmd: HostsCmd::Sync } => {
            sync_hosts(&paths);
            println!("Domains: {}", hosts::site_domains(&paths).join(", "));
        }
        Cmd::ElevatedHostsApply { root } => hosts::apply_elevated(root)?,
        Cmd::Https { cmd: HttpsCmd::Setup } => {
            if https::ca_exists(&paths) && https::is_unconstrained(&paths) {
                println!("Replacing the local CA from an earlier release. The new one is limited to .test domains. Confirm its removal if Windows prompts...");
                https::untrust_ca()?;
                https::remove_all(&paths)?;
            }
            if https::create_ca(&paths)? {
                println!("Created local certificate authority ({})", https::CA_NAME);
            }
            println!("Trusting the local CA. Select Yes if Windows prompts for confirmation...");
            https::trust_ca(&paths)?;
            if !https::rebuild_bundle(&paths)? {
                println!("Run apler-ds tools install to make PHP trust public sites and the local CA");
            }
            for f in render::render_all(&paths)? {
                println!("Wrote {f}");
            }
            sync_hosts(&paths);
            match services::reload_apache(&paths, false) {
                Ok(Some(m)) => println!("\nDone. {m}."),
                _ => println!("\nDone."),
            }
            println!("Chrome and Edge use the Windows trust store. Firefox: about:config -> security.enterprise_roots.enabled = true");
        }
        Cmd::Https { cmd: HttpsCmd::Status } => {
            if https::is_unconstrained(&paths) {
                println!("The local CA can sign any domain. Run apler-ds https setup to replace it with one limited to .test");
            }
            println!("CA: {}", if https::ca_exists(&paths) { "created" } else { "missing (apler-ds https setup)" });
            println!("Windows trust: {}", if https::is_trusted() { "yes" } else { "no or unverified" });
            for s in Site::load_all(&paths)? {
                let (crt, _) = https::site_cert_paths(&paths, &s.name);
                println!("{:<16} {:<24} certificate: {}", s.name, s.domain, if crt.exists() { "present" } else { "missing" });
            }
        }
        Cmd::Https { cmd: HttpsCmd::Uninstall } => {
            https::untrust_ca()?;
            https::remove_all(&paths)?;
            render::render_all(&paths)?;
            let _ = services::reload_apache(&paths, false);
            println!("Removed CA trust and site certificates. Sites now use HTTP.");
        }
        Cmd::Tools { cmd: ToolsCmd::Install } => {
            tools::install_all(&paths, &client)?;
            println!("Installed Composer, WP-CLI, and cacert.pem in {}", paths.tools_dir().display());
        }
        Cmd::PythonInstall => tools::install_python(&paths, &client)?,
        Cmd::RuntimeInstall { runtime, version } => match runtime.as_str() {
            "node" => println!("Installed Node.js in {}", tools::install_node_version(&paths, &client, &version)?.display()),
            "python" => tools::install_python_version(&paths, &client, &version)?,
            _ => anyhow::bail!("Choose node or python"),
        },
        Cmd::Setup => {
            let exe = std::env::current_exe()?;
            for f in setup::link_shims(&paths, &exe)? {
                println!("  {}", f.display());
            }
            if setup::add_to_user_path(&paths.bin_dir())? {
                println!("\nAdded {} to PATH. Open a new terminal window.", paths.bin_dir().display());
            } else {
                println!("\n{} is already on PATH or needs to be added manually.", paths.bin_dir().display());
            }
            println!("Another PHP installation on the system PATH may take precedence, including XAMPP or Laragon.");
        }
        // Apache also needs mod_fcgid.
        Cmd::Pkg { cmd: PkgCmd::Install { manifest: what, from } } if what == "apache" => {
            let dest = apache::install(&paths, &client, from.as_deref(), None)?;
            println!("Installed Apache and mod_fcgid in {}", dest.display());
        }
        Cmd::Pkg { cmd: PkgCmd::Install { manifest: what, from } } => {
            let m = match manifest::builtin(&what) {
                Some(text) => manifest::Manifest::parse(text)?,
                None => manifest::Manifest::load(std::path::Path::new(&what))?,
            };
            let dest = manifest::install(&paths, &client, &m, from.as_deref())?;
            println!("Installed {} {} in {}", m.name, m.version, dest.display());
            manifest::ensure_runtime(&paths, &client, &m, &dest)?;
        }
        Cmd::Pkg { cmd: PkgCmd::List } => {
            for i in manifest::installed(&paths) {
                println!("{:<12} {:<10} {}", i.manifest.name, i.manifest.version, i.root.display());
            }
        }
        Cmd::QuickStart { components } => {
            // The window follows the progress by these lines.
            let window = std::env::var_os("DEVSTACK_SETUP_PROGRESS").is_some();
            quickstart::install(&paths, &client, &components, |name, step| {
                if window {
                    println!("@@devstack-setup:{name}:{step}");
                }
            })?;
            println!("\nDone. Create the first site in Devstack or with apler-ds site new.");
        }
        Cmd::Apache { cmd: ApacheCmd::Install { from, fcgid } } => {
            let dest = apache::install(&paths, &client, from.as_deref(), fcgid.as_deref())?;
            println!("Installed Apache and mod_fcgid in {}", dest.display());
        }
        Cmd::Start { names } => {
            let mut list = select(&paths, &names, false)?;
            list.sort_by_key(|i| i.manifest.name == "apache"); // Start databases before the web server.
            for i in list {
                if services::start(&paths, &i)? {
                    println!("{}: started", i.manifest.name);
                } else {
                    println!("{}: already running", i.manifest.name);
                }
            }
        }
        Cmd::Stop { names } => {
            let mut list = select(&paths, &names, true)?;
            list.sort_by_key(|i| i.manifest.name != "apache"); // Stop the web server first.
            for i in list {
                services::stop(&paths, &i)?;
                println!("{}: stopped", i.manifest.name);
            }
        }
        Cmd::Restart { names } => {
            let mut list = select(&paths, &names, false)?;
            list.sort_by_key(|i| i.manifest.name == "apache");
            for i in &list {
                services::stop(&paths, i)?;
            }
            for i in &list {
                services::start(&paths, i)?;
                println!("{}: restarted", i.manifest.name);
            }
        }
        Cmd::Status => {
            let sys = services::snapshot();
            println!("{:<10} {:<10} {:>7} {:>6} {:>9} {:>9}", "service", "status", "pid", "port", "memory", "uptime");
            let mut total = 0;
            for s in services::statuses(&paths, &manifest::all_services(&paths), &sys) {
                total += s.mem_bytes;
                let state = if !s.running {
                    if s.port_open { "port in use" } else { "stopped" }
                } else if s.port.is_some() && !s.port_open {
                    "unresponsive"
                } else {
                    "running"
                };
                println!(
                    "{:<10} {:<10} {:>7} {:>6} {:>7} MB {:>7} s",
                    s.name,
                    state,
                    s.pid.map_or("-".to_string(), |p| p.to_string()),
                    s.port.map_or("-".to_string(), |p| p.to_string()),
                    s.mem_bytes / 1_048_576,
                    s.uptime_secs
                );
            }
            println!("Total service memory: {} MB", total / 1_048_576);
        }
        Cmd::Logs { name, n } => println!("{}", services::logs(&paths, &name, n)),
        Cmd::Site { cmd } => match cmd {
            SiteCmd::Add { name, path, php, domain, docroot, proxy, dev_command } => {
                let managed_proxy = proxy.is_none() && dev_command.is_some();
                let mut site = Site {
                    domain: domain.unwrap_or_else(|| format!("{name}.test")),
                    name,
                    path,
                    docroot,
                    php: if proxy.is_some() || managed_proxy { String::new() } else { php },
                    extensions: vec![],
                    ini: Default::default(),
                    proxy,
                    dev_cmd: dev_command.or_else(|| proxy.map(|_| String::new())),
                    profile: String::new(),
                    frontend_error: None,
                    jobs: Default::default(),
                    runtimes: Default::default(),
                    services: Vec::new(),
                    database: None,
                };
                site.attach(&paths, managed_proxy)?;
                apply_site_changes(&paths, true, site.effective_dev_cmd().as_ref().map(|_| site.name.as_str()));
                println!("\nDone: {}", settings::site_url(&paths, &site.domain));
            }
            SiteCmd::New { name, template, path, php, domain, vars, profile, keep } => {
                let mut map = std::collections::BTreeMap::new();
                for v in vars {
                    let (k, val) = v.split_once('=').ok_or_else(|| anyhow::anyhow!("--var expects NAME=VALUE, got {v}"))?;
                    map.insert(k.to_string(), val.to_string());
                }
                let path = match path {
                    Some(p) if p.is_absolute() => p,
                    Some(p) => std::env::current_dir()?.join(p),
                    None => std::env::current_dir()?.join(&name),
                };
                if map.get("stack").is_some_and(|stack| stack != "blade")
                    && templates::load(&paths, &template)?.laravel
                {
                    let composer = if cfg!(windows) { "composer.exe" } else { "composer" };
                    if !paths.bin_dir().join(composer).is_file() {
                        setup::link_shims(&paths, &std::env::current_exe()?)?;
                    }
                }
                let created = templates::create_site(
                    &paths,
                    &client,
                    templates::NewSite { name: name.clone(), template, path, domain, php, vars: map, profile, keep },
                );
                match created {
                    Ok(site) => {
                        apply_site_changes(&paths, true, if site.dev_cmd.is_some() { Some(site.name.as_str()) } else { None });
                        println!("\nCreated site {} in {}.\nOpen: {}", site.domain, site.path.display(), settings::site_url(&paths, &site.domain));
                    }
                    Err(e) => {
                        eprintln!("Error: {:#}", e.error);
                        if e.registered {
                            // Apply hosts and Apache changes so the site remains accessible for debugging.
                            apply_site_changes(&paths, true, None);
                            let frontend_pending = Site::load(&paths, &name).is_ok_and(|site| site.frontend_error.is_some());
                            if frontend_pending {
                                eprintln!("Retry the build: apler-ds site build-frontend {name}");
                            } else {
                                eprintln!("\nSite {name} is registered and its files may be incomplete.");
                                eprintln!("To start over, delete the project directory, run `apler-ds site remove {name}`, and retry.");
                            }
                        }
                        std::process::exit(1);
                    }
                }
            }
            SiteCmd::BuildFrontend { name } => {
                templates::retry_laravel_frontend(&paths, &client, &name)?;
                apply_site_changes(&paths, true, None);
            }
            SiteCmd::Set { name, php, profile } => {
                let mut site = Site::load(&paths, &name)?;
                if let Some(p) = php {
                    site.php = p;
                }
                if let Some(p) = profile {
                    if !phpprofiles::exists(&paths, &p) {
                        anyhow::bail!("PHP profile {p} was not found (apler-ds php profiles)");
                    }
                    site.profile = p;
                }
                site.save_and_render(&paths)?;
                apply_site_changes(&paths, false, None);
            }
            SiteCmd::Remove { name } => {
                for item in manifest::site_services(&paths).into_iter().filter(|item|
                    item.manifest.name == format!("node-{name}") || item.manifest.name.starts_with(&format!("job-{name}."))
                ) {
                    services::stop(&paths, &item)?;
                }
                Site::remove(&paths, &name)?;
                render::render_all(&paths)?;
                // Stop the dev server process after removing the site definition.
                apply_site_changes(&paths, false, None);
                println!("Removed site {name} from Apler Devstack. Project files were kept.");
            }
            SiteCmd::List => {
                for s in Site::load_all(&paths)? {
                    let kind = match s.proxy {
                        Some(p) => format!("proxy :{p}"),
                        None if s.php.is_empty() => "HTML".into(),
                        None => format!("PHP {}", s.php),
                    };
                    println!("{:<16} {:<24} {:<12} {}", s.name, s.domain, kind, s.document_root().display());
                }
            }
            SiteCmd::Render => {
                for f in render::render_all(&paths)? {
                    println!("Wrote {f}");
                }
                apply_site_changes(&paths, false, None);
            }
        },
    }
    Ok(())
}
