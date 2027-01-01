//! Updates of the app itself: check, download, install, and the first start of a new version.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use devstack_core::{render, services, setup, upgrade};
use serde::Serialize;
use tauri::{async_runtime::JoinHandle, AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Error, Update, UpdaterExt};

use crate::{desktop_settings, fmt_err, paths, push_log, AppState, CmdResult};

const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Copy, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    #[default]
    Idle,
    Checking,
    Current,
    Available,
    Downloading,
    Installing,
}

/// State shown by the window and the tray menu.
#[derive(Clone, Default, Serialize)]
pub struct View {
    current: &'static str,
    /// False for a copy that was not installed, such as a development build.
    installed: bool,
    phase: Phase,
    version: Option<String>,
    notes: Option<String>,
    /// Downloaded share in percent, if the server reported the size.
    progress: Option<u8>,
    /// Translation key.
    error: Option<&'static str>,
}

/// Result of the first start of a new version.
#[derive(Clone, Serialize)]
pub struct Notice {
    version: &'static str,
    error: Option<String>,
}

#[derive(Default)]
pub struct Updates {
    view: Mutex<View>,
    update: Mutex<Option<Update>>,
    /// Verified installer, kept if a running task postponed the installation.
    package: Mutex<Option<Vec<u8>>>,
    download: Mutex<Option<JoinHandle<()>>>,
    notice: Mutex<Option<Notice>>,
}

fn change(app: &AppHandle, edit: impl FnOnce(&mut View)) {
    let updates = app.state::<Updates>();
    edit(&mut updates.view.lock().unwrap());
    let _ = app.emit("update:changed", ());
}

/// Enter a phase unless another update operation is in progress.
fn enter(app: &AppHandle, phase: Phase) -> bool {
    let updates = app.state::<Updates>();
    {
        let mut view = updates.view.lock().unwrap();
        if matches!(view.phase, Phase::Checking | Phase::Downloading | Phase::Installing) {
            return false;
        }
        view.phase = phase;
        view.error = None;
        view.progress = None;
    }
    let _ = app.emit("update:changed", ());
    true
}

/// Leave the download phase. Returns false if the download was cancelled or finished in the meantime.
fn leave_download(app: &AppHandle, phase: Phase, error: Option<&'static str>) -> bool {
    let updates = app.state::<Updates>();
    {
        let mut view = updates.view.lock().unwrap();
        if view.phase != Phase::Downloading {
            return false;
        }
        view.phase = phase;
        view.progress = None;
        view.error = error;
    }
    let _ = app.emit("update:changed", ());
    true
}

/// The installer places its uninstaller next to the program.
fn installed() -> bool {
    cfg!(windows) && std::env::current_exe().is_ok_and(|exe| exe.with_file_name("uninstall.exe").is_file())
}

fn error_key(error: &Error) -> &'static str {
    match error {
        Error::Minisign(_) | Error::Base64(_) | Error::SignatureUtf8(_)
        | Error::SignedVersionMismatch { .. } | Error::MissingSignedVersion => "update_error_signature",
        Error::Reqwest(_) | Error::Network(_) | Error::ReleaseNotFound => "update_error_network",
        _ => "update_error_other",
    }
}

fn report(app: &AppHandle, error: &Error) -> &'static str {
    push_log(app, format!("Apler Devstack update: {error}"));
    error_key(error)
}

async fn check(app: &AppHandle, manual: bool) {
    if !enter(app, Phase::Checking) {
        return;
    }
    let result = async { app.updater_builder().timeout(CHECK_TIMEOUT).on_before_exit({
        let app = app.clone();
        move || before_exit(&app)
    }).build()?.check().await }.await;

    let updates = app.state::<Updates>();
    match result {
        Ok(found) => {
            let mut stored = updates.update.lock().unwrap();
            if stored.as_ref().map(|update| &update.signature) != found.as_ref().map(|update| &update.signature) {
                updates.package.lock().unwrap().take();
            }
            let (version, notes) = found.as_ref().map(|update| (update.version.clone(), update.body.clone())).unzip();
            *stored = found;
            drop(stored);
            change(app, |view| {
                view.phase = if version.is_some() { Phase::Available } else { Phase::Current };
                view.version = version;
                view.notes = notes.flatten();
            });
        }
        Err(error) => {
            // Being offline is normal. Report it only when the user asked for the check.
            let key = manual.then(|| report(app, &error));
            let known = updates.update.lock().unwrap().is_some();
            change(app, |view| {
                view.phase = if known { Phase::Available } else { Phase::Idle };
                view.error = key;
            });
        }
    }
}

/// The installer starts after this, and the process exits without the usual Tauri events.
fn before_exit(app: &AppHandle) {
    let state = app.state::<AppState>();
    state.exiting.store(true, Ordering::Relaxed);
    state.adminer.lock().unwrap_or_else(|error| error.into_inner()).take();
    app.cleanup_before_exit();
}

/// Start the installer. Returns only if the installation could not start.
fn install(app: &AppHandle, update: &Update, package: &[u8]) -> &'static str {
    let state = app.state::<AppState>();
    let Ok(_operation) = state.service_operation.try_lock() else { return "update_error_busy" };
    {
        let mut busy = state.busy.lock().unwrap();
        if *busy {
            return "update_error_busy";
        }
        *busy = true;
    }
    let key = match update.install(package) {
        Ok(()) => "update_error_other",
        Err(error) => report(app, &error),
    };
    state.exiting.store(false, Ordering::Relaxed);
    *state.busy.lock().unwrap() = false;
    key
}

async fn download_and_install(app: AppHandle, mut update: Update) {
    let updates = app.state::<Updates>();
    let ready = updates.package.lock().unwrap().clone();
    let package = match ready {
        Some(package) => package,
        None => {
            update.timeout = Some(DOWNLOAD_TIMEOUT);
            let mut received = 0;
            let mut shown = None;
            let result = update.download(|length, total| {
                received += length as u64;
                let progress = total.filter(|total| *total > 0).map(|total| (received * 100 / total).min(100) as u8);
                if progress != shown {
                    shown = progress;
                    change(&app, |view| view.progress = progress);
                }
            }, || ()).await;
            match result {
                Ok(package) => package,
                Err(error) => {
                    let key = report(&app, &error);
                    leave_download(&app, Phase::Available, Some(key));
                    return;
                }
            }
        }
    };
    *updates.package.lock().unwrap() = Some(package.clone());
    if !leave_download(&app, Phase::Installing, None) {
        return;
    }
    std::thread::spawn(move || {
        let key = install(&app, &update, &package);
        change(&app, |view| {
            view.phase = Phase::Available;
            view.error = Some(key);
        });
    });
}

#[tauri::command]
pub fn update_status(app: AppHandle) -> View {
    app.state::<Updates>().view.lock().unwrap().clone()
}

#[tauri::command]
pub async fn update_check(app: AppHandle) {
    if installed() {
        check(&app, true).await;
    }
}

#[tauri::command]
pub fn update_install(app: AppHandle) -> CmdResult<()> {
    let state = app.state::<AppState>();
    if *state.busy.lock().unwrap() {
        return Err("update_error_busy".into());
    }
    let updates = app.state::<Updates>();
    let Some(update) = updates.update.lock().unwrap().clone().filter(|_| installed()) else {
        return Err("update_error_other".into());
    };
    let mut download = updates.download.lock().unwrap();
    if enter(&app, Phase::Downloading) {
        *download = Some(tauri::async_runtime::spawn(download_and_install(app.clone(), update)));
    }
    Ok(())
}

#[tauri::command]
pub fn update_cancel(app: AppHandle) {
    let updates = app.state::<Updates>();
    let task = updates.download.lock().unwrap().take();
    if leave_download(&app, Phase::Available, None) {
        if let Some(task) = task {
            task.abort();
        }
    }
}

/// Result of the first start of this version, returned once.
#[tauri::command]
pub fn update_notice(app: AppHandle) -> Option<Notice> {
    app.state::<Updates>().notice.lock().unwrap().take()
}

/// Apply changes that come with a new version: launchers, autostart, and generated configuration.
fn apply_version(app: &AppHandle, previous: &str) -> CmdResult<()> {
    let p = paths()?;
    let current = crate::app_version();
    let state = app.state::<AppState>();
    let _operation = state.service_operation.lock().unwrap_or_else(|error| error.into_inner());
    upgrade::backup(&p, previous, current).map_err(fmt_err)?;

    let mut errors = Vec::new();
    let cli = crate::ds_exe()?;
    if p.bin_dir().is_dir() && !cli.starts_with(p.bin_dir()) {
        errors.extend(setup::link_shims(&p, &cli).err().map(fmt_err));
    }
    errors.extend(desktop_settings::refresh_autostart(&p).err());
    let configured = render::render_all(&p).and_then(|_| services::reload_apache(&p, false));
    errors.extend(configured.err().map(fmt_err));
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    upgrade::finish(&p, current).map_err(fmt_err)
}

/// Delete the folders with downloaded installers. The updater plugin leaves one in TEMP after every update.
fn remove_downloads(temp: &Path, app_name: &str) {
    for entry in std::fs::read_dir(temp).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let ours = name.strip_prefix(app_name).is_some_and(|rest| rest.starts_with('-') && rest.contains("-updater-"));
        if ours && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Prepare updates when the app starts. Returns true on the first start of a new version.
pub fn start(app: &AppHandle) -> bool {
    let installed = installed();
    *app.state::<Updates>().view.lock().unwrap() = View { current: crate::app_version(), installed, ..View::default() };
    let Ok(p) = paths() else { return false };
    // A development build must not take over the launchers and autostart of the installed app.
    if !installed {
        return false;
    }
    if let Some(dir) = std::env::current_exe().ok().as_deref().and_then(Path::parent) {
        setup::remove_replaced(dir);
    }
    setup::remove_replaced(&p.bin_dir());
    let previous = upgrade::pending(&p, crate::app_version());
    let updated = previous.is_some();
    let app = app.clone();
    std::thread::spawn(move || {
        if let Some(previous) = previous {
            let error = apply_version(&app, &previous).err();
            if let Some(error) = &error {
                push_log(&app, format!("First start of version {}: {error}", crate::app_version()));
            }
            *app.state::<Updates>().notice.lock().unwrap() = Some(Notice { version: crate::app_version(), error });
            let _ = app.emit("update:changed", ());
        } else {
            let _ = upgrade::finish(&p, crate::app_version());
        }

        std::thread::sleep(Duration::from_secs(30));
        // The installer that started the app has closed by now.
        remove_downloads(&std::env::temp_dir(), &app.package_info().name);
        let mut last: Option<Instant> = None;
        loop {
            if last.is_none_or(|time| time.elapsed() >= CHECK_EVERY) && desktop_settings::DesktopSettings::load(&p).update_check {
                last = Some(Instant::now());
                tauri::async_runtime::block_on(check(&app, false));
            }
            std::thread::sleep(Duration::from_secs(10 * 60));
        }
    });
    updated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_downloads_are_removed() {
        let temp = std::env::temp_dir().join(format!("devstack-downloads-{}", std::process::id()));
        let ours = temp.join("Apler DevStack-0.2.1-updater-Ab12");
        let others = [temp.join("Apler DevStack Test-0.2.1-updater-Ab12"), temp.join("Apler DevStack-notes")];
        for dir in others.iter().chain([&ours]) {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(ours.join("setup.exe"), "x").unwrap();
        remove_downloads(&temp, "Apler DevStack");
        assert!(!ours.exists());
        assert!(others.iter().all(|dir| dir.exists()));
        std::fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn errors_are_grouped_for_the_user() {
        assert_eq!(error_key(&Error::MissingSignedVersion), "update_error_signature");
        assert_eq!(error_key(&Error::SignedVersionMismatch { signed: "0.1.0".into(), announced: "9.0.0".into() }), "update_error_signature");
        assert_eq!(error_key(&Error::ReleaseNotFound), "update_error_network");
        assert_eq!(error_key(&Error::UnsupportedOs), "update_error_other");
    }

    #[test]
    fn a_test_binary_is_not_an_installed_app() {
        assert!(!installed());
    }
}
