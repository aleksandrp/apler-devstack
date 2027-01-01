//! Text diagnostics for the environment, services, sites, and configuration.
//! Do not include CA private keys or passwords.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::{hosts, https, manifest, paths::Paths, php, render, services, settings, shim, site::Site};

fn section(out: &mut String, title: &str, body: &str) {
    out.push_str(&format!("\n===== {title} =====\n{}\n", body.trim_end()));
}

/// Run a command with a timeout and return its combined output and exit code.
pub fn capture(mut cmd: Command, secs: u64) -> String {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // hide the console window
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return format!("[could not start: {e}]"),
    };
    let (mut o, mut e) = (child.stdout.take(), child.stderr.take());
    let t1 = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(o) = o.as_mut() {
            let _ = o.read_to_end(&mut b);
        }
        b
    });
    let t2 = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(e) = e.as_mut() {
            let _ = e.read_to_end(&mut b);
        }
        b
    });
    let deadline = Instant::now() + Duration::from_secs(secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break format!("exit code: {}", st.code().map_or("?".into(), |c| c.to_string())),
            Ok(None) if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break format!("[timeout after {secs}s, process stopped]");
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => break format!("[could not wait for the process: {e}]"),
        }
    };
    let mut text = String::from_utf8_lossy(&t1.join().unwrap_or_default()).to_string();
    text.push_str(&String::from_utf8_lossy(&t2.join().unwrap_or_default()));
    format!("{}\n{status}", text.trim_end())
}

fn read_limited(path: &Path, max_chars: usize) -> String {
    match std::fs::read_to_string(path) {
        Ok(t) if t.chars().count() > max_chars => {
            format!("{}\n[...truncated, {} characters total]", t.chars().take(max_chars).collect::<String>(), t.chars().count())
        }
        Ok(t) => t,
        Err(e) => format!("[could not read {}: {e}]", path.display()),
    }
}

/// Read the last n lines, up to 64 KiB from the end of the file.
fn tail_lines(path: &Path, n: usize) -> String {
    use std::io::{Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return "(file missing)".into() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(64 * 1024)));
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    let all: Vec<&str> = text.lines().collect();
    let t = all[all.len().saturating_sub(n)..].join("\n");
    if t.trim().is_empty() { "(empty)".into() } else { t }
}

/// Probe local Apache at 127.0.0.1 and record the response status, headers, and snippet.
/// Probe HTTP and HTTPS without checking certificate trust.
pub fn site_selftest(paths: &Paths, s: &Site) -> String {
    let mut out = Vec::new();
    let mut targets = vec![("http", settings::http_port(paths))];
    if https::ca_exists(paths) {
        targets.push(("https", settings::https_port(paths)));
    }
    for (scheme, port) in targets {
        if !services::port_open(port) {
            out.push(format!("{scheme}://{}:{port}/ — port is not responding (is Apache running?)", s.domain));
            continue;
        }
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .danger_accept_invalid_certs(true)
            .resolve(&s.domain, addr)
            .build();
        let url = format!("{scheme}://{}:{port}/", s.domain);
        // Retry once in case php-cgi was still starting.
        let attempt = |c: &reqwest::blocking::Client| c.get(&url).send().or_else(|_| c.get(&url).send());
        let line = match client.and_then(|c| attempt(&c)) {
            Err(e) => format!("{url} — request failed: {e}"),
            Ok(r) => {
                let status = r.status();
                let h = |n: &str| r.headers().get(n).and_then(|v| v.to_str().ok()).map(|v| format!("  {n}: {v}")).unwrap_or_default();
                let head = [h("location"), h("server"), h("content-type")].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("\n");
                let body = r.text().unwrap_or_default();
                let snippet: String = body.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(300).collect();
                format!("{url} — {status}\n{head}\n  response snippet: {snippet}")
            }
        };
        out.push(line);
    }
    out.join("\n")
}

fn site_section(paths: &Paths, s: &Site) -> String {
    let mut body = format!("--- sites/{}.toml ---\n{}\n", s.name, read_limited(&paths.sites_dir().join(format!("{}.toml", s.name)), 1500));

    // Check the document root for files.
    let root = s.document_root();
    let mut entries: Vec<String> = std::fs::read_dir(&root)
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    entries.sort();
    if s.proxy.is_none() {
        let has_index = ["index.php", "index.html"].iter().any(|i| root.join(i).exists());
        body.push_str(&format!(
            "--- document root {} ---\nexists: {}, index.php/index.html: {}, entries: {}\n{}\n",
            root.display(),
            root.exists(),
            has_index,
            entries.len(),
            entries.iter().take(15).cloned().collect::<Vec<_>>().join(", ")
        ));
    }

    body.push_str(&format!("--- self-test (Apache request) ---\n{}\n", site_selftest(paths, s)));
    body.push_str(&format!("--- {}-error.log (last 25 lines) ---\n{}\n", s.name, tail_lines(&paths.logs_dir().join(format!("{}-error.log", s.name)), 25)));
    body.push_str(&format!("--- {}-access.log (last 8 lines) ---\n{}\n", s.name, tail_lines(&paths.logs_dir().join(format!("{}-access.log", s.name)), 8)));
    body.push_str(&format!("--- vhost ---\n{}\n", read_limited(&paths.vhosts_dir().join(format!("{}.conf", s.name)), 5000)));
    body
}

pub fn report(paths: &Paths) -> String {
    let mut out = String::from("devstack: diagnostic report\n");

    // --- environment
    let os_ver = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", "ver"]);
        capture(c, 5)
    } else {
        let mut c = Command::new("uname");
        c.arg("-sr");
        capture(c, 5)
    };
    section(
        &mut out,
        "environment",
        &format!(
            "devstack-core {} | UTC time: {}\nOS: {} / {} | {}\ndata directory: {} | exe: {}",
            env!("CARGO_PKG_VERSION"),
            time::OffsetDateTime::now_utc(),
            std::env::consts::OS,
            std::env::consts::ARCH,
            os_ver.replace('\n', " "),
            paths.root.display(),
            std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default(),
        ),
    );

    // --- ports
    let port_list: Vec<(u16, String)> = crate::ports::list(paths)
        .into_iter()
        .map(|p| (p.current, format!("{} (default {}{})", p.label, p.default, if p.current != p.default { ", OVERRIDDEN" } else { "" })))
        .collect();
    let sys = services::snapshot();
    let installed = manifest::installed(paths);
    let running_ports: Vec<u16> = installed
        .iter()
        .filter(|i| services::status(paths, i, &sys).running)
        .flat_map(|i| {
            let name = i.manifest.name.clone();
            let mut v = vec![];
            if let Some(p) = settings::service_port(paths, i) {
                v.push(p);
            }
            if name == "apache" {
                v.push(settings::https_port(paths));
            }
            v
        })
        .collect();
    let ports: Vec<String> = port_list
        .iter()
        .map(|(p, n)| {
            // Avoid probing known listeners to prevent aborted connections in database logs.
            let state = if running_ports.contains(p) {
                "managed service is listening".to_string()
            } else if services::port_open(*p) {
                match services::port_owner(*p) {
                    Some((pid, name)) => format!("IN USE: {name} (PID {pid})"),
                    None => "IN USE (unknown listener)".to_string(),
                }
            } else {
                "available".to_string()
            };
            format!("{p:>5} {n:<40} {state}")
        })
        .collect();
    section(&mut out, "ports on 127.0.0.1", &ports.join("\n"));

    // --- packages
    let pk: Vec<String> =
        installed.iter().map(|i| format!("{} {} -> {} (executable: {})", i.manifest.name, i.manifest.version, i.root.display(), if manifest::exe_ok(i) { "present" } else { "MISSING" })).collect();
    section(&mut out, "installed packages", &if pk.is_empty() { "(none)".into() } else { pk.join("\n") });

    // --- database servers and credential status
    let dbs: Vec<String> = crate::databases::all(paths)
        .unwrap_or_default()
        .iter()
        .map(|d| format!("{} [{}] {}:{} username {} password {}", d.name, if d.local { "local" } else { "remote" }, d.host, d.port, d.user, if d.password.is_empty() { "EMPTY" } else { "set" }))
        .collect();
    section(&mut out, "database servers", &if dbs.is_empty() { "(none)".into() } else { dbs.join("\n") });

    // --- services
    for i in installed.iter().filter(|i| i.manifest.run.is_some()) {
        let st = services::status(paths, i, &sys);
        let mut body = format!(
            "running: {}  pid: {:?}  port: {:?}  memory: {} MB  uptime: {} s\n",
            st.running,
            st.pid,
            st.port,
            st.mem_bytes / 1_048_576,
            st.uptime_secs
        );
        body.push_str(&format!("--- log (last 25 lines) ---\n{}", services::logs(paths, &i.manifest.name, 25)));
        for extra in ["init", "stop"] {
            let f = paths.logs_dir().join(format!("{}-{extra}.log", i.manifest.name));
            if f.exists() {
                body.push_str(&format!("\n--- {}-{extra}.log (last 8 lines) ---\n{}", i.manifest.name, tail_lines(&f, 8)));
            }
        }
        section(&mut out, &format!("service {}", i.manifest.name), &body);
    }

    // --- sites and HTTP diagnostics
    match Site::load_all(paths) {
        Ok(sites) if sites.is_empty() => section(&mut out, "sites", "(none)"),
        Ok(sites) => {
            for s in sites {
                section(&mut out, &format!("site {} ({})", s.name, s.domain), &site_section(paths, &s));
            }
        }
        Err(e) => section(&mut out, "sites", &format!("could not read: {e:#}")),
    }

    // --- Apache configuration check
    if let Some(ap) = installed.iter().find(|i| i.manifest.name == "apache") {
        let _ = render::render_all(paths);
        let wr = services::write_configs(paths, ap);
        let exe = ap.root.join("bin").join(if cfg!(windows) { "httpd.exe" } else { "httpd" });
        let mut c = Command::new(&exe);
        c.args(["-t", "-f"]).arg(paths.service_conf_dir("apache").join("httpd.conf")).arg("-d").arg(&ap.root);
        section(
            &mut out,
            "Apache configuration check (httpd -t)",
            &format!("configuration generation: {}\n{}", wr.map_or_else(|e| format!("error: {e:#}"), |_| "ok".into()), capture(c, 15)),
        );
    }

    // --- PHP
    let branches = php::installed_branches(paths);
    let mut body = format!(
        "installed: {}\ndefault: {}\n",
        branches.iter().map(|b| format!("{b} ({})", php::installed_version(paths, b).unwrap_or_default())).collect::<Vec<_>>().join(", "),
        php::default_branch(paths).unwrap_or_else(|| "(none)".into())
    );
    if !branches.is_empty() {
        if let Ok(c) = shim::build_command(paths, "php", vec!["-v".into()], &paths.root) {
            body.push_str(&format!("$ php -v\n{}\n", capture(c, 10).lines().take(3).collect::<Vec<_>>().join("\n")));
        }
        if let Ok(c) = shim::build_command(paths, "php", vec!["-m".into()], &paths.root) {
            let m = capture(c, 10);
            let mods: Vec<&str> = m.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('[') && !l.starts_with("exit code")).collect();
            body.push_str(&format!("$ php -m ({} modules)\n{}\n", mods.len(), mods.join(", ")));
        }
    }
    section(&mut out, "PHP", &body);

    // --- tools and PATH
    let size = |p: std::path::PathBuf| match std::fs::metadata(&p) {
        Ok(m) => format!("present ({} KiB)", m.len() / 1024),
        Err(_) => "missing".into(),
    };
    let bin = paths.bin_dir();
    let in_path = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| shim::is_inside(&d.to_string_lossy(), &bin.to_string_lossy())))
        .unwrap_or(false);
    section(
        &mut out,
        "tools",
        &format!(
            "composer.phar: {} | wp-cli.phar: {} | cacert.pem: {} | cacert-bundle.pem: {}\nbin on this process's PATH: {}",
            size(paths.tools_dir().join("composer.phar")),
            size(paths.tools_dir().join("wp-cli.phar")),
            size(paths.cacert()),
            size(paths.ca_bundle()),
            in_path,
        ),
    );

    // --- hosts
    let hp = hosts::hosts_path();
    let block = std::fs::read_to_string(&hp).map(|t| {
        let mut on = false;
        let lines: Vec<&str> = t
            .lines()
            .filter(|l| {
                if l.contains("# >>> devstack") {
                    on = true;
                }
                let keep = on;
                if l.contains("# <<< devstack") {
                    on = false;
                }
                keep
            })
            .map(|line| if line.trim() == hosts::LEGACY_BEGIN { hosts::BEGIN } else { line })
            .collect();
        if lines.is_empty() { "(no managed Devstack block)".to_string() } else { lines.join("\n") }
    });
    section(&mut out, "hosts", &format!("{}\n{}", hp.display(), block.unwrap_or_else(|e| format!("[could not read: {e}]"))));

    // --- HTTPS
    let certs: Vec<String> = std::fs::read_dir(paths.ssl_dir())
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.ends_with(".crt")).collect())
        .unwrap_or_default();
    section(
        &mut out,
        "HTTPS",
        &format!(
            "CA exists: {} | trusted in Windows: {} | site certificates: {}",
            https::ca_exists(paths),
            https::is_trusted(),
            if certs.is_empty() { "(none)".into() } else { certs.join(", ") }
        ),
    );

    // --- generated Apache configuration
    if installed.iter().any(|i| i.manifest.name == "apache") {
        section(&mut out, "httpd.conf (generated, module list omitted)", &read_limited(&paths.service_conf_dir("apache").join("httpd.conf"), 4000).lines().filter(|l| !l.starts_with("LoadModule")).collect::<Vec<_>>().join("\n"));
        section(&mut out, "devstack-httpd.conf", &read_limited(&paths.sites_conf(), 2500));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_builds_on_an_empty_home() {
        let root = std::env::temp_dir().join(format!("ds-test-{}-debug", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let r = report(&Paths { root });
        for s in ["environment", "ports", "installed packages", "PHP", "tools", "sites", "hosts", "HTTPS"] {
            assert!(r.contains(s), "report is missing section {s}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn capture_returns_output_exit_code_and_enforces_timeout() {
        let mut c = Command::new("sh");
        c.args(["-c", "echo out; echo err 1>&2; exit 3"]);
        let t = capture(c, 5);
        assert!(t.contains("out") && t.contains("err") && t.contains("exit code: 3"), "{t}");
        let mut slow = Command::new("sleep");
        slow.arg("5");
        assert!(capture(slow, 1).contains("timeout"));
    }
}
