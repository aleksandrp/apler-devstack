use std::{
    fs,
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

use devstack_core::{
    databases::{urlencode, Server},
    paths::Paths,
    php,
    site::Site,
};

use crate::{adminer_update, fmt_err, no_window, CmdResult};

pub struct Adminer {
    version: String,
    child: Child,
    directory: PathBuf,
    url: String,
    sqlite: Vec<String>,
    local_without_password: Vec<(String, String, String)>,
}

impl Drop for Adminer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.directory);
    }
}

impl Adminer {
    pub fn start(paths: &Paths) -> CmdResult<Self> {
        let branch = php::default_branch(paths).ok_or("adminer_php_required")?;
        let php_dir = paths.php_dir(&branch);
        let executable = php_dir.join("php.exe");
        let mut random = Command::new(&executable);
        no_window(&mut random);
        let output = random
            .args(["-n", "-r", "echo bin2hex(random_bytes(24));"])
            .output()
            .map_err(fmt_err)?;
        let token = String::from_utf8(output.stdout).map_err(fmt_err)?;
        if !output.status.success()
            || token.len() != 48
            || !token.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(format!(
                "PHP {branch}: Adminer could not generate a session token."
            ));
        }

        let directory = paths.run_dir().join(format!("adminer-{token}"));
        fs::create_dir_all(&directory).map_err(fmt_err)?;
        match Self::launch(paths, &branch, &executable, &directory, &token) {
            Ok(server) => Ok(server),
            Err(error) => {
                let _ = fs::remove_dir_all(&directory);
                Err(error)
            }
        }
    }

    fn launch(
        paths: &Paths,
        branch: &str,
        executable: &Path,
        directory: &Path,
        token: &str,
    ) -> CmdResult<Self> {
        let release = adminer_update::current(paths);
        release.deploy(directory)?;
        for (name, bytes) in [
            ("router.php", &include_bytes!("../adminer/router.php")[..]),
            (
                "sqlite-readability.php",
                &include_bytes!("../adminer/sqlite-readability.php")[..],
            ),
            ("theme.css", &include_bytes!("../adminer/theme.css")[..]),
            ("LICENSE", &include_bytes!("../adminer/LICENSE")[..]),
            ("settings.json", &b"{}"[..]),
        ] {
            fs::write(directory.join(name), bytes).map_err(fmt_err)?;
        }

        let extensions = php::extension_dlls(paths, branch);
        let endpoint = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(fmt_err)?;
        let address = endpoint.local_addr().map_err(fmt_err)?;
        let mut cmd = Command::new(executable);
        cmd.arg("-n")
            .arg("-d")
            .arg(format!(
                "extension_dir={}",
                paths.php_dir(branch).join("ext").display()
            ))
            .arg("-d")
            .arg(format!("session.save_path={}", directory.display()))
            .args(["-d", "session.use_strict_mode=1", "-d", "display_errors=0"]);
        for name in [
            "mbstring",
            "openssl",
            "mysqli",
            "pdo_mysql",
            "pgsql",
            "pdo_pgsql",
            "pdo_sqlite",
            "sqlite3",
        ] {
            if extensions.iter().any(|ext| ext == name) {
                cmd.arg("-d").arg(format!("extension={name}"));
            }
        }
        cmd.arg("-S")
            .arg(address.to_string())
            .arg("router.php")
            .current_dir(directory)
            .env("DEVSTACK_ADMINER_ADDRESS", address.to_string())
            .env("DEVSTACK_ADMINER_TOKEN", token)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        no_window(&mut cmd);
        drop(endpoint);
        let child = cmd.spawn().map_err(fmt_err)?;
        let mut server = Self {
            version: release.version,
            child,
            directory: directory.to_owned(),
            url: format!("http://{address}/{token}/"),
            sqlite: Vec::new(),
            local_without_password: Vec::new(),
        };
        for _ in 0..35 {
            if !server.is_running() {
                break;
            }
            if let Ok(mut connection) =
                TcpStream::connect_timeout(&address, Duration::from_millis(100))
            {
                let _ = connection.set_read_timeout(Some(Duration::from_millis(350)));
                let _ = connection.set_write_timeout(Some(Duration::from_millis(350)));
                let request = format!(
                    "GET /{token}/ready HTTP/1.0\r\nHost: {address}\r\nConnection: close\r\n\r\n"
                );
                let mut response = String::new();
                if connection.write_all(request.as_bytes()).is_ok()
                    && connection.read_to_string(&mut response).is_ok()
                    && response.ends_with("\r\n\r\ndevstack-adminer-ready")
                {
                    return Ok(server);
                }
            }
            thread::sleep(Duration::from_millis(60));
        }
        Err(format!(
            "Adminer {}: PHP {branch} could not start the local server.", server.version
        ))
    }

    pub fn refresh_version(&mut self, paths: &Paths) -> CmdResult<()> {
        let release = adminer_update::current(paths);
        if self.version != release.version {
            release.deploy(&self.directory)?;
            self.version = release.version;
        }
        Ok(())
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn database_url(&mut self, server: &Server, database: Option<&str>) -> String {
        let driver = if server.kind.is_mysql_family() {
            "server"
        } else {
            "pgsql"
        };
        let host = if server.host.contains(':') && !server.host.starts_with('[') {
            format!("[{}]", server.host)
        } else {
            server.host.clone()
        };
        let address = format!("{host}:{}", server.port);
        if server.local {
            let connection = (driver.to_string(), address.clone(), server.user.clone());
            self.local_without_password
                .retain(|saved| saved != &connection);
            if server.password.is_empty() {
                self.local_without_password.push(connection);
            }
        }
        format!(
            "{}?{driver}={}&devstack_user={}&db={}",
            self.url,
            urlencode(&address),
            urlencode(&server.user),
            urlencode(database.unwrap_or(""))
        )
    }

    pub fn sqlite_url(&mut self, database: &Path) -> String {
        let path = database.to_string_lossy();
        let path = match path.strip_prefix(r"\\?\UNC\") {
            Some(unc) => format!("//{unc}"),
            None => path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned(),
        }
        .replace('\\', "/");
        if !self.sqlite.contains(&path) {
            self.sqlite.push(path.clone());
        }
        format!(
            "{}?sqlite=&username=devstack&db={}",
            self.url,
            urlencode(&path)
        )
    }

    pub fn configure(&self, theme: &str, language: &str) -> CmdResult<()> {
        let theme = match theme {
            "dark" | "light" => theme,
            _ => "system",
        };
        let file = self.directory.join("settings.new");
        let settings = serde_json::json!({
            "theme": theme,
            "language": language,
            "sqlite": self.sqlite,
            "local_without_password": self.local_without_password,
        });
        fs::write(&file, settings.to_string()).map_err(fmt_err)?;
        fs::rename(file, self.directory.join("settings.json")).map_err(fmt_err)
    }
}

pub fn sqlite_file(site: &Site) -> Option<PathBuf> {
    if site.proxy.is_some() || !site.path.join("artisan").is_file() {
        return None;
    }
    let env = fs::read_to_string(site.path.join(".env")).ok()?;
    let setting = |key| {
        env.trim_start_matches('\u{feff}')
            .lines()
            .filter_map(|line| {
                let (name, value) = line.trim().split_once('=')?;
                if name.trim() != key {
                    return None;
                }
                let value = value.trim();
                match value.as_bytes().first() {
                    Some(quote @ (b'\'' | b'"')) => value[1..].split(*quote as char).next(),
                    _ => Some(value.split(" #").next()?.trim_end()),
                }
            })
            .last()
    };
    if setting("DB_CONNECTION")? != "sqlite" {
        return None;
    }
    let file = setting("DB_DATABASE")
        .filter(|value| !value.is_empty())
        .unwrap_or("database/database.sqlite");
    if file == ":memory:" {
        return None;
    }
    let workspace = site.path.canonicalize().ok()?;
    let file = workspace.join(file).canonicalize().ok()?;
    if !file.starts_with(workspace) || !file.is_file() {
        return None;
    }
    let mut signature = [0; 16];
    let mut database = fs::File::open(&file).ok()?;
    if database.metadata().ok()?.len() > 0
        && (database.read_exact(&mut signature).is_err() || &signature != b"SQLite format 3\0")
    {
        return None;
    }
    Some(file)
}
