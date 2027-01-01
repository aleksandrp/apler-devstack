//! Start, stop, and monitor managed services.
//! Detach services from the console and store their state in run/<name>.pid.
//! Record PID and start time to distinguish services from processes that reuse an old PID.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use sysinfo::{Pid, ProcessesToUpdate, System};

use crate::{
    databases,
    manifest::{self, Installed, Run},
    paths::{fwd, Paths},
    render, settings,
};

pub fn snapshot() -> System {
    let mut s = System::new();
    s.refresh_processes(ProcessesToUpdate::All, true);
    s
}

fn redis_ping(port: u16) -> bool {
    use std::io::Write;
    let timeout = Duration::from_millis(450);
    let Ok(mut stream) = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), timeout) else {
        return false;
    };
    let mut reply = [0; 7];
    stream.set_read_timeout(Some(timeout)).is_ok()
        && stream.set_write_timeout(Some(timeout)).is_ok()
        && stream.write_all(b"*1\r\n$4\r\nPING\r\n").is_ok()
        && stream.read_exact(&mut reply).is_ok()
        && &reply == b"+PONG\r\n"
}

pub fn port_open(port: u16) -> bool {
    TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(300)).is_ok()
}

/// Ports with a listener, probed at the same time because each closed port takes up to 300 ms.
pub fn open_ports(ports: impl IntoIterator<Item = u16>) -> HashSet<u16> {
    let ports: HashSet<u16> = ports.into_iter().collect();
    std::thread::scope(|scope| {
        let probes: Vec<_> = ports.into_iter().map(|port| scope.spawn(move || port_open(port).then_some(port))).collect();
        probes.into_iter().filter_map(|probe| probe.join().ok().flatten()).collect()
    })
}

/// Extract the TCP listener PID from netstat -ano.
pub fn parse_netstat_listener(text: &str, port: u16) -> Option<u32> {
    let suffix = format!(":{port}");
    text.lines().find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        // TCP  0.0.0.0:80  0.0.0.0:0  LISTENING  4   (LISTENING is localized, so check for a foreign port of 0.)
        (f.len() >= 5 && f[0].eq_ignore_ascii_case("TCP") && f[1].ends_with(&suffix) && f[2].ends_with(":0"))
            .then(|| f[f.len() - 1].parse().ok())
            .flatten()
    })
}

/// Find the listener name and PID with netstat on Windows.
pub fn port_owner(port: u16) -> Option<(u32, String)> {
    if !cfg!(windows) {
        return None;
    }
    let mut cmd = Command::new("netstat");
    cmd.args(["-ano", "-p", "TCP"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    let pid = parse_netstat_listener(&String::from_utf8_lossy(&out.stdout), port)?;
    let sys = snapshot();
    let name = sys.process(Pid::from_u32(pid)).map(|p| p.name().to_string_lossy().to_string()).unwrap_or_else(|| "?".into());
    Some((pid, name))
}

/// Describe the process occupying a port and how to resolve the conflict.
pub fn describe_busy_port(port: u16) -> String {
    match port_owner(port) {
        Some((4, _)) => format!(
            "Port {port} is occupied by HTTP.sys (PID 4), typically IIS (World Wide Web Publishing Service) or another Windows service. \
             Free the port or choose a different port in Devstack"
        ),
        Some((pid, name)) => format!("Port {port} is in use by {name} (PID {pid}). Close it or choose another port"),
        None => format!("Port {port} is already in use"),
    }
}

/// Expand placeholders in commands and configuration.
pub struct Vars {
    map: Vec<(&'static str, String)>,
    root: std::path::PathBuf,
}

impl Vars {
    pub fn new(paths: &Paths, inst: &Installed) -> Self {
        let name = &inst.manifest.name;
        let port = settings::service_port(paths, inst).unwrap_or(0);
        let (db_user, db_password) = if inst.manifest.db.is_some() {
            databases::local_credentials(paths, inst)
        } else {
            (String::new(), String::new())
        };
        Self {
            root: inst.root.clone(),
            map: vec![
                ("root", fwd(&inst.root)),
                ("data", fwd(&paths.data_dir(name))),
                ("conf", fwd(&paths.service_conf_dir(name))),
                ("logs", fwd(&paths.logs_dir())),
                ("run", fwd(&paths.run_dir())),
                ("port", port.to_string()),
                ("ssl_port", settings::https_port(paths).to_string()),
                ("db_user", db_user),
                ("db_password", db_password),
                ("sites_conf", fwd(&paths.sites_conf())),
                ("listen", settings::listen_prefix(paths).to_string()),
            ],
        }
    }

    pub fn text(&self, s: &str) -> String {
        let mut out = s.to_string();
        for (k, v) in &self.map {
            out = out.replace(&format!("{{{k}}}"), v);
        }
        out
    }

    /// Split and expand command arguments. The first token is the executable.
    /// Resolve relative executable paths from the package directory.
    pub fn argv(&self, template: &str) -> Result<Vec<String>> {
        let mut args: Vec<String> = split_service_command(template)?
            .iter().map(|token| self.text(token)).collect();
        if args.is_empty() {
            bail!("Empty command in the manifest");
        }
        // Resolve paths such as bin/httpd.exe within the package and bare commands such as cmd on PATH.
        if args[0].contains(['/', '\\']) && !Path::new(&args[0]).is_absolute() {
            args[0] = fwd(&self.root.join(&args[0]));
        }
        Ok(args)
    }
}

struct PidInfo {
    pid: u32,
    start: u64,
}

fn read_pid(paths: &Paths, name: &str) -> Option<PidInfo> {
    parse_pid(&fs::read_to_string(paths.pid_file(name)).ok()?)
}

fn parse_pid(text: &str) -> Option<PidInfo> {
    let mut it = text.split_whitespace();
    Some(PidInfo { pid: it.next()?.parse().ok()?, start: it.next()?.parse().ok()? })
}

fn alive(sys: &System, info: &PidInfo) -> bool {
    sys.process(Pid::from_u32(info.pid)).map_or(false, |p| p.start_time() == info.start)
}

/// The process and all descendants, including Apache workers and php-cgi.
fn tree(sys: &System, root: Pid) -> Vec<Pid> {
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() {
        let cur = out[i];
        for (pid, p) in sys.processes() {
            if p.parent() == Some(cur) && !out.contains(pid) {
                out.push(*pid);
            }
        }
        i += 1;
    }
    out
}

fn tree_file(paths: &Paths, name: &str) -> PathBuf {
    paths.run_dir().join(format!("{name}.tree"))
}

/// Remember the whole process tree. If cmd or npm exits before its child, the child keeps the port
/// but no longer has a parent to find it by.
fn record_tree(paths: &Paths, name: &str, sys: &System, root: u32) {
    let mut pids = tree(sys, Pid::from_u32(root));
    pids.sort();
    let text: String = pids.iter()
        .filter_map(|pid| sys.process(*pid).map(|p| format!("{pid} {}\n", p.start_time()))).collect();
    let file = tree_file(paths, name);
    if fs::read_to_string(&file).ok().as_ref() != Some(&text) {
        let _ = fs::write(file, text);
    }
}

/// Stop processes left over from an earlier run. Databases have no such children and must shut down cleanly.
fn stop_leftovers(paths: &Paths, inst: &Installed) {
    let file = tree_file(paths, &inst.manifest.name);
    if inst.manifest.db.is_none() {
        let sys = snapshot();
        for line in fs::read_to_string(&file).unwrap_or_default().lines() {
            let Some(info) = parse_pid(line).filter(|info| alive(&sys, info)) else { continue };
            for pid in tree(&sys, Pid::from_u32(info.pid)) {
                if let Some(p) = sys.process(pid) {
                    p.kill();
                }
            }
        }
    }
    let _ = fs::remove_file(file);
}

#[derive(Debug, Clone)]
pub struct Status {
    pub name: String,
    pub running: bool,
    pub pid: Option<u32>,
    pub port: Option<u16>,
    pub port_open: bool,
    /// Resident memory for the whole service process tree.
    pub mem_bytes: u64,
    pub uptime_secs: u64,
}

pub fn status(paths: &Paths, inst: &Installed, sys: &System) -> Status {
    let name = inst.manifest.name.clone();
    let port = settings::service_port(paths, inst);
    let mut st = Status {
        name: name.clone(),
        running: false,
        pid: None,
        port,
        port_open: false,
        mem_bytes: 0,
        uptime_secs: 0,
    };
    if let Some(info) = read_pid(paths, &name) {
        if alive(sys, &info) {
            let root = Pid::from_u32(info.pid);
            st.running = true;
            st.pid = Some(info.pid);
            if inst.manifest.raw.is_empty() {
                // Development servers replace their children while they run.
                record_tree(paths, &name, sys, info.pid);
            }
            st.uptime_secs = sys.process(root).map_or(0, |p| p.run_time());
            st.mem_bytes = tree(sys, root).iter().filter_map(|p| sys.process(*p)).map(|p| p.memory()).sum();
        }
    }
    // Avoid probing running services because database logs record the connections as aborted.
    st.port_open = if st.running { healthy(inst, port) } else { port.is_some_and(port_open) };
    st
}

/// Status of several services. Ports are probed at the same time.
pub fn statuses(paths: &Paths, list: &[Installed], sys: &System) -> Vec<Status> {
    std::thread::scope(|scope| {
        let checks: Vec<_> = list.iter().map(|inst| scope.spawn(move || status(paths, inst, sys))).collect();
        checks.into_iter().map(|check| check.join().expect("status does not panic")).collect()
    })
}

/// Extra checks from the manifest. Services without them count as healthy while the process runs.
fn healthy(inst: &Installed, port: Option<u16>) -> bool {
    let Some(run) = &inst.manifest.run else { return true };
    if run.health.as_deref() == Some("redis") {
        return port.is_some_and(redis_ping);
    }
    run.extra_ports.is_empty() || port.into_iter().chain(run.extra_ports.iter().copied()).all(port_open)
}

/// Search the last 64 KiB of the log for a substring.
fn log_contains(path: &Path, needle: &str) -> bool {
    let Ok(mut f) = File::open(path) else { return false };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(64 * 1024)));
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).contains(needle)
}

pub fn tail_file(path: &Path, lines: usize) -> String {
    let Ok(mut f) = File::open(path) else { return String::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let from = len.saturating_sub(64 * 1024);
    let _ = f.seek(SeekFrom::Start(from));
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// Read recent stdout, stderr, and <name>-error.log entries.
pub fn logs(paths: &Paths, name: &str, lines: usize) -> String {
    let mut out = tail_file(&paths.service_log(name), lines);
    let err = paths.logs_dir().join(format!("{name}-error.log"));
    if err.exists() {
        out.push_str(&format!("\n--- {name}-error.log ---\n{}", tail_file(&err, lines)));
    }
    out
}

pub(crate) fn split_service_command(template: &str) -> Result<Vec<String>> {
    // Direct commands can quote an executable with spaces. cmd /C still receives
    // its original arguments with quoting for the Windows command interpreter.
    if template.trim_start().starts_with('"') {
        return crate::templates::split_args(template);
    }
    Ok(template.split_whitespace().map(str::to_string).collect())
}

#[cfg(windows)]
fn prevent_console_pipe_inheritance() {
    use std::{ffi::c_void, io, os::windows::io::AsRawHandle};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetHandleInformation(handle: *mut c_void, mask: u32, flags: u32) -> i32;
    }

    const HANDLE_FLAG_INHERIT: u32 = 1;
    for handle in [io::stdout().as_raw_handle(), io::stderr().as_raw_handle()] {
        if !handle.is_null() && handle as isize != -1 {
            // These process-owned handles remain valid for writing. Windows must not
            // copy them into a service that already has its own redirected streams.
            unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

fn spawn_detached(paths: &Paths, service: &str, argv: &[String], cwd: &Path, log: &Path) -> Result<std::process::Child> {
    // Overwrite the log at startup so diagnostics reflect the current run.
    let out = File::create(log).with_context(|| log.display().to_string())?;
    let err = out.try_clone()?;
    let mut cmd = Command::new(&argv[0]);
    let project = service.strip_prefix("node-").or_else(|| service.strip_prefix("job-").and_then(|job| job.split_once('.').map(|(site, _)| site)));
    if let Some(name) = project {
        if let Ok(site) = crate::site::Site::load(paths, name) {
            crate::shim::with_project_runtimes(&mut cmd, paths, &site)?;
        }
    }
    for name in crate::templates::DJANGO_ADMIN_ENV {
        cmd.env_remove(name);
    }
    cmd.args(&argv[1..]).current_dir(cwd).stdin(Stdio::null()).stdout(out).stderr(err);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A long-lived service must not keep the GUI's task-output pipes open.
        prevent_console_pipe_inheritance();
        // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP: run without a window and survive CLI exit
        cmd.creation_flags(0x0800_0000 | 0x0000_0200);
    }
    cmd.spawn().with_context(|| format!("Could not start {}", argv[0]))
}

fn run_blocking(argv: &[String], cwd: &Path, log: &Path) -> Result<bool> {
    let out = OpenOptions::new().create(true).append(true).open(log)?;
    let err = out.try_clone()?;
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]).current_dir(cwd).stdin(Stdio::null()).stdout(out).stderr(err);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    Ok(cmd.status().with_context(|| format!("Could not run {}", argv[0]))?.success())
}

fn dir_is_empty(p: &Path) -> bool {
    fs::read_dir(p).map_or(true, |mut d| d.next().is_none())
}

fn run_section(inst: &Installed) -> Result<&Run> {
    inst.manifest.run.as_ref().with_context(|| format!("Package {} has no [run] section", inst.manifest.name))
}

/// Return false if the service was already running.
/// Write the service configuration from its manifest and generate the shared Apache include.
pub fn write_configs(paths: &Paths, inst: &Installed) -> Result<()> {
    let name = &inst.manifest.name;
    render::write_main_conf(paths)?;
    let vars = Vars::new(paths, inst);
    fs::create_dir_all(paths.service_conf_dir(name))?;
    for c in &inst.manifest.config {
        let target = paths.service_conf_dir(name).join(&c.file);
        if c.init_only && !dir_is_empty(&paths.data_dir(name)) {
            // Use the temporary file only for initialization. It may contain credentials.
            let _ = fs::remove_file(&target);
            continue;
        }
        fs::write(&target, vars.text(&c.content)).with_context(|| format!("Could not write configuration {}", c.file))?;
    }
    Ok(())
}

pub fn start(paths: &Paths, inst: &Installed) -> Result<bool> {
    let run = run_section(inst)?;
    let name = &inst.manifest.name;
    let _lock = crate::util::operation_lock(paths)?;
    paths.ensure()?;
    settings::Settings::read(paths)?;

    let current = status(paths, inst, &snapshot());
    if current.running {
        if !current.port_open {
            bail!("{name} is running but does not respond on all of its ports. Check {name}.log and restart the service");
        }
        return Ok(false);
    }
    stop_leftovers(paths, inst);
    let port = settings::service_port(paths, inst);
    if let Some(port) = port {
        // Wait for child processes to release the socket after shutdown.
        let free_by = Instant::now() + Duration::from_secs(8);
        while port_open(port) && Instant::now() < free_by {
            std::thread::sleep(Duration::from_millis(200));
        }
        if port_open(port) {
            bail!("{name}: {}", describe_busy_port(port));
        }
    }

    for extra in &run.extra_ports {
        if port_open(*extra) {
            bail!("{name}: {}", describe_busy_port(*extra));
        }
    }
    write_configs(paths, inst)?;
    if name == "apache" {
        // Apply site configuration changes that come with a new Devstack version.
        if let Err(e) = render::render_all(paths) {
            eprintln!("Warning: could not update site configuration ({e:#})");
        }
    }
    cleanup_files(paths, inst);
    let vars = Vars::new(paths, inst);

    if let Some(init) = &run.init {
        if dir_is_empty(&paths.data_dir(name)) {
            eprintln!("{name}: initializing...");
            let argv = vars.argv(init)?;
            let ok = run_blocking(&argv, &inst.root, &paths.logs_dir().join(format!("{name}-init.log")))?;
            for c in inst.manifest.config.iter().filter(|c| c.init_only) {
                let _ = fs::remove_file(paths.service_conf_dir(name).join(&c.file));
            }
            if !ok {
                bail!("{name}: initialization failed. See {}-init.log", name);
            }
        }
    }

    if run.create_data_dir {
        let data = paths.data_dir(name);
        fs::create_dir_all(&data).with_context(|| format!("Could not create directory {}", data.display()))?;
    }
    let mut argv = vars.argv(&run.start)?;
    if cfg!(windows) && run.health.as_deref() == Some("redis") {
        // MSYS should not fork away from the process tracked by DevStack.
        argv.extend(["--daemonize".to_owned(), "no".to_owned()]);
    }
    let mut child = spawn_detached(paths, name, &argv, &inst.root, &paths.service_log(name))?;
    let pid = child.id();

    // Record the process start time in the PID file.
    let started_at = Instant::now();
    let deadline = started_at + Duration::from_secs(run.startup_timeout.unwrap_or(30));
    let mut recorded = false;
    loop {
        if let Some(code) = child.try_wait()? {
            let _ = fs::remove_file(paths.pid_file(name));
            bail!("{name}: the process exited immediately ({code}).\n{}", logs(paths, name, 20));
        }
        if !recorded {
            let sys = snapshot();
            if let Some(p) = sys.process(Pid::from_u32(pid)) {
                fs::write(paths.pid_file(name), format!("{pid} {}", p.start_time()))?;
                recorded = true;
            }
        }
        // Prefer the configured startup log marker to avoid aborted database connections.
        // Fall back to probing the port after 20 seconds.
        let log_hit = run.ready_log.as_ref().map(|pat| log_contains(&paths.service_log(name), pat));
        let ready = match log_hit {
            Some(true) => true,
            Some(false) if started_at.elapsed() <= Duration::from_secs(20) => false,
            _ => match port {
                Some(port) => port_open(port),
                None => recorded,
            },
        };
        if ready && recorded && healthy(inst, port) {
            record_tree(paths, name, &snapshot(), pid);
            if let Err(e) = databases::after_start(paths, inst) {
                eprintln!("{name}: could not configure the password: {e:#}");
            }
            return Ok(true);
        }
        if Instant::now() > deadline {
            bail!("{name}: service was not ready after {} seconds.\n{}", run.startup_timeout.unwrap_or(30), logs(paths, name, 20));
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn wait_exit(paths: &Paths, name: &str, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        match read_pid(paths, name) {
            Some(info) if alive(&snapshot(), &info) => std::thread::sleep(Duration::from_millis(200)),
            _ => return true,
        }
    }
    false
}

pub fn stop(paths: &Paths, inst: &Installed) -> Result<()> {
    let run = run_section(inst)?;
    let name = &inst.manifest.name;
    let _lock = crate::util::operation_lock(paths)?;
    let Some(info) = read_pid(paths, name) else {
        stop_leftovers(paths, inst);
        println!("{name}: not running");
        return Ok(());
    };
    let sys = snapshot();
    if !alive(&sys, &info) {
        stop_leftovers(paths, inst);
        let _ = fs::remove_file(paths.pid_file(name));
        println!("{name}: not running");
        return Ok(());
    }

    record_tree(paths, name, &sys, info.pid);
    if name == "apache" && signal_apache(info.pid, "shutdown") {
        wait_exit(paths, name, 15);
    }
    if let Some(stop_cmd) = &run.stop {
        let vars = Vars::new(paths, inst);
        if let Ok(argv) = vars.argv(stop_cmd) {
            let _ = run_blocking(&argv, &inst.root, &paths.logs_dir().join(format!("{name}-stop.log")));
        }
        // A large database may need time to write its data. Killing it would force recovery on the next start.
        wait_exit(paths, name, if inst.manifest.db.is_some() { 60 } else { 15 });
    }

    let sys = snapshot();
    if alive(&sys, &info) {
        // Terminate the parent first if graceful shutdown fails.
        // Otherwise Apache may respawn its children.
        for pid in tree(&sys, Pid::from_u32(info.pid)).iter() {
            if let Some(p) = sys.process(*pid) {
                p.kill();
            }
        }
        if !wait_exit(paths, name, 10) {
            bail!("{name}: could not stop process {}", info.pid);
        }
    }
    stop_leftovers(paths, inst);
    let _ = fs::remove_file(paths.pid_file(name));
    cleanup_files(paths, inst);
    if let Some(port) = settings::service_port(paths, inst) {
        let closed_by = Instant::now() + Duration::from_secs(10);
        while port_open(port) && Instant::now() < closed_by {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    Ok(())
}

/// Signal a running Apache through the named event that httpd -k uses, which works without a Windows service.
#[cfg(windows)]
fn signal_apache(pid: u32, event: &str) -> bool {
    use std::ffi::{c_char, c_void, CString};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenEventA(access: u32, inherit: i32, name: *const c_char) -> *mut c_void;
        fn SetEvent(event: *mut c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    const EVENT_MODIFY_STATE: u32 = 2;
    let Ok(name) = CString::new(format!("ap{pid}_{event}")) else { return false };
    unsafe {
        let handle = OpenEventA(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if handle.is_null() {
            return false;
        }
        let sent = SetEvent(handle) != 0;
        CloseHandle(handle);
        sent
    }
}

#[cfg(not(windows))]
fn signal_apache(_: u32, _: &str) -> bool {
    false
}

/// Check the generated configuration before a restart, so that an error leaves the running Apache alone.
pub fn check_apache(paths: &Paths, inst: &Installed) -> Result<()> {
    write_configs(paths, inst)?;
    let mut argv = Vars::new(paths, inst).argv(&run_section(inst)?.start)?;
    argv.push("-t".into());
    let mut cmd = Command::new(&argv[0]);
    crate::util::hide_window(&mut cmd);
    let output = cmd.args(&argv[1..]).current_dir(&inst.root).stdin(Stdio::null()).output()
        .with_context(|| format!("Could not run {}", argv[0]))?;
    if !output.status.success() {
        bail!("Apache configuration is invalid. The running Apache was left unchanged.\n{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

/// Ask Apache to load the new configuration. Requests in progress finish in the old worker process.
fn restart_gracefully(paths: &Paths, inst: &Installed) -> bool {
    let name = &inst.manifest.name;
    let Some(info) = read_pid(paths, name) else { return false };
    let workers = |sys: &System| -> HashSet<Pid> {
        sys.processes().iter().filter(|(_, p)| p.parent() == Some(Pid::from_u32(info.pid))).map(|(pid, _)| *pid).collect()
    };
    let before = workers(&snapshot());
    if !signal_apache(info.pid, "restart") {
        return false;
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        let sys = snapshot();
        if !alive(&sys, &info) {
            return false;
        }
        if workers(&sys).difference(&before).next().is_some() && settings::service_port(paths, inst).is_none_or(port_open) {
            return true;
        }
    }
    false
}

/// Restart a running Apache after site changes. Start it if start_if_stopped is set.
/// Return a status message when Apache is installed.
pub fn reload_apache(paths: &Paths, start_if_stopped: bool) -> Result<Option<String>> {
    let Ok(ap) = manifest::find_installed(paths, "apache") else { return Ok(None) };
    let _lock = crate::util::operation_lock(paths)?;
    let running = status(paths, &ap, &snapshot()).running;
    if !running && !start_if_stopped {
        return Ok(None);
    }
    if running {
        check_apache(paths, &ap)?;
        if restart_gracefully(paths, &ap) {
            return Ok(Some("Apache restarted".into()));
        }
        stop(paths, &ap)?;
    }
    start(paths, &ap)?;
    Ok(Some(if running { "Apache restarted".into() } else { "Apache started".into() }))
}

/// Remove files listed in run.cleanup, such as the Apache PID file, only while the service is stopped.
fn cleanup_files(paths: &Paths, inst: &Installed) {
    if let Some(run) = &inst.manifest.run {
        let vars = Vars::new(paths, inst);
        for c in &run.cleanup {
            let _ = fs::remove_file(vars.text(c));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{builtin, Manifest};

    #[test]
    fn redis_requires_a_real_pong() {
        use std::io::Write;
        for (reply, want) in [(b"+PONG\r\n", true), (b"-FAIL\r\n", false)] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                let mut request = [0; 14];
                socket.read_exact(&mut request).unwrap();
                assert_eq!(&request, b"*1\r\n$4\r\nPING\r\n");
                socket.write_all(reply).unwrap();
            });
            assert_eq!(redis_ping(port), want);
            server.join().unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_child_that_outlives_its_parent_is_stopped() {
        let root = std::env::temp_dir().join(format!("ds-test-{}-orphan", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths { root: root.clone() };
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("dev.sh"), "sleep 300 &\necho $! > child\nwait\n").unwrap();
        let manifest = Manifest::parse("name = \"node-demo\"\nversion = \"site\"\n[source]\n[run]\nstart = \"sh dev.sh\"\n").unwrap();
        let inst = Installed { manifest, root: root.clone() };
        assert!(start(&paths, &inst).unwrap());
        let parent = read_pid(&paths, "node-demo").unwrap();
        // The record is refreshed on stop, so take one now that the child certainly exists.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !root.join("child").exists() && Instant::now() < deadline { std::thread::sleep(Duration::from_millis(50)); }
        record_tree(&paths, "node-demo", &snapshot(), parent.pid);
        let child: u32 = std::fs::read_to_string(root.join("child")).unwrap().trim().parse().unwrap();
        let sys = snapshot();
        sys.process(Pid::from_u32(parent.pid)).unwrap().kill();
        std::thread::sleep(Duration::from_millis(300));
        let running = |pid: u32| snapshot().process(Pid::from_u32(pid)).is_some_and(|p| p.status() != sysinfo::ProcessStatus::Zombie);
        assert!(running(child));
        stop_leftovers(&paths, &inst);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!running(child));
    }

    #[test]
    fn netstat_listener_is_found_in_localized_output() {
        let out = "  Proto  Local Address  Foreign Address  State  PID\n\
                   TCP    0.0.0.0:135    0.0.0.0:0        LISTENING  1112\n\
                   TCP    0.0.0.0:80     0.0.0.0:0        ABHÖREN  4\n\
                   TCP    127.0.0.1:8080 10.0.0.1:50000   ESTABLISHED  777\n";
        assert_eq!(parse_netstat_listener(out, 80), Some(4));
        assert_eq!(parse_netstat_listener(out, 8080), None, "An established connection is not a listener");
        assert_eq!(parse_netstat_listener(out, 443), None);
    }

    fn installed(name: &str, root: &str) -> Installed {
        Installed { manifest: Manifest::parse(builtin(name).unwrap()).unwrap(), root: root.into() }
    }

    #[test]
    fn builtin_manifests_parse_and_expand_fully() {
        let paths = Paths { root: "/ds".into() };
        for name in ["apache", "mariadb", "mysql", "postgres", "postgres18", "postgres19"] {
            let inst = installed(name, "/ds/packages/x");
            let vars = Vars::new(&paths, &inst);
            assert!(!inst.manifest.config.is_empty(), "{name}: missing configuration");
            if name == "apache" {
                assert!(vars.text(&inst.manifest.config[0].content).contains("\nListen 127.0.0.1:80\n"));
            }
            for c in &inst.manifest.config {
                let text = vars.text(&c.content);
                assert!(!text.contains('{'), "{name}/{}: unresolved placeholder", c.file);
            }
            let run = inst.manifest.run.as_ref().unwrap();
            assert!(!vars.argv(&run.start).unwrap().iter().any(|a| a.contains('{')));
        }
    }

    #[test]
    fn argv_keeps_paths_with_spaces_in_one_argument() {
        let paths = Paths { root: "/Users/Éva Müller/ds".into() };
        let inst = installed("mariadb", "/Users/Éva Müller/ds/packages/mariadb/11");
        let argv = Vars::new(&paths, &inst).argv("bin/mariadbd.exe --defaults-file={conf}/my.ini").unwrap();
        assert_eq!(argv.len(), 2);
        assert!(argv[0].ends_with("/packages/mariadb/11/bin/mariadbd.exe"));
        assert!(argv[1].starts_with("--defaults-file=/Users/Éva Müller/ds/conf/services/mariadb/"));
        let argv = Vars::new(&paths, &inst).argv(r#""tools/Node.js 24/node.exe" app/server.js"#).unwrap();
        assert_eq!(argv.len(), 2);
        assert!(argv[0].ends_with("/tools/Node.js 24/node.exe"));
        assert_eq!(argv[1], "app/server.js");
    }

    #[test]
    fn init_only_config_is_written_for_empty_data_and_removed_afterwards() {
        let root = std::env::temp_dir().join(format!("ds-test-{}-initonly", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths { root };
        let inst = installed("postgres", &paths.root.join("packages/postgres/17").to_string_lossy());
        paths.ensure().unwrap();

        write_configs(&paths, &inst).unwrap();
        let pw = paths.service_conf_dir("postgres").join("pwfile");
        assert_eq!(std::fs::read_to_string(&pw).unwrap(), databases::DEFAULT_PASSWORD, "initdb uses the configured database credentials");

        // Delete the temporary password file and leave it absent after initialization.
        std::fs::create_dir_all(paths.data_dir("postgres")).unwrap();
        std::fs::write(paths.data_dir("postgres").join("PG_VERSION"), "17").unwrap();
        write_configs(&paths, &inst).unwrap();
        assert!(!pw.exists());
    }
}
