use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use devstack_core::paths::Paths;
use serde::{Deserialize, Serialize};

use crate::{blocking, fmt_err, paths, CmdResult};

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Terminal {
    #[default]
    Cmd,
    WindowsTerminal,
    Powershell,
    Warp,
    Custom,
}

#[derive(Deserialize, Serialize)]
#[serde(default)]
pub struct DesktopSettings {
    pub projects_dir: PathBuf,
    pub discovery_dirs: Vec<PathBuf>,
    terminal: Terminal,
    terminal_path: Option<PathBuf>,
    ide: String,
    ide_path: Option<PathBuf>,
    autostart: bool,
    pub start_in_tray: bool,
    /// Look for new versions of the app automatically.
    pub update_check: bool,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            projects_dir: dirs::home_dir().unwrap_or_default().join("Sites"),
            discovery_dirs: Vec::new(),
            terminal: Terminal::Cmd,
            terminal_path: None,
            ide: "vscode".into(),
            ide_path: None,
            autostart: false,
            start_in_tray: false,
            update_check: true,
        }
    }
}

fn settings_file(paths: &Paths) -> PathBuf {
    paths.root.join("gui-settings.json")
}

impl DesktopSettings {
    pub fn load(paths: &Paths) -> Self {
        fs::read(settings_file(paths))
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }
}

#[tauri::command]
pub fn settings_get() -> CmdResult<DesktopSettings> {
    Ok(DesktopSettings::load(&paths()?))
}

fn valid_terminal(path: &Path) -> bool {
    path.is_absolute()
        && path.is_file()
        && (!cfg!(windows)
            || path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")))
}

#[tauri::command]
pub fn settings_set(settings: DesktopSettings) -> CmdResult<()> {
    let paths = paths()?;
    let previous = DesktopSettings::load(&paths);
    if !settings.projects_dir.is_absolute()
        && settings.projects_dir != previous.projects_dir
    {
        return Err("projects_path_invalid".into());
    }
    if matches!(settings.terminal, Terminal::Custom)
        && !settings
            .terminal_path
            .as_deref()
            .is_some_and(valid_terminal)
    {
        return Err("terminal_path_invalid".into());
    }
    if settings.discovery_dirs.iter().any(|path| !path.is_absolute()) {
        return Err("projects_path_invalid".into());
    }
    if !matches!(settings.ide.as_str(), "vscode" | "phpstorm" | "rustrover" | "custom")
        || settings.ide == "custom" && !settings.ide_path.as_deref().is_some_and(valid_terminal)
    {
        return Err("ide_path_invalid".into());
    }
    paths.ensure().map_err(fmt_err)?;
    let target = settings_file(&paths);
    let temporary = target.with_extension("tmp");
    let data = serde_json::to_vec_pretty(&settings).map_err(fmt_err)?;
    fs::write(&temporary, data).map_err(fmt_err)?;
    if settings.autostart != previous.autostart {
        set_autostart(settings.autostart)?;
    }
    if let Err(error) = fs::rename(&temporary, target) {
        if settings.autostart != previous.autostart {
            let _ = set_autostart(previous.autostart);
        }
        return Err(fmt_err(error));
    }
    Ok(())
}

/// Autostart stores the full path of the program, which changes when the app moves.
pub fn refresh_autostart(paths: &Paths) -> CmdResult<()> {
    if DesktopSettings::load(paths).autostart { set_autostart(true) } else { Ok(()) }
}

#[cfg(windows)]
fn set_autostart(enabled: bool) -> CmdResult<()> {
    let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    let mut command = Command::new(system32().join("reg.exe"));
    if enabled {
        let exe = std::env::current_exe().map_err(fmt_err)?;
        command.args(["add", key, "/v", "Apler DevStack", "/t", "REG_SZ", "/d"])
            .arg(format!("\"{}\"", exe.display())).arg("/f");
    } else {
        command.args(["delete", key, "/v", "Apler DevStack", "/f"]);
    }
    crate::no_window(&mut command);
    let output = command.output().map_err(fmt_err)?;
    if output.status.success() { Ok(()) }
    else { Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()) }
}

#[cfg(not(windows))]
fn set_autostart(_: bool) -> CmdResult<()> {
    Err("Autostart is only available on Windows".into())
}

pub fn open_ide(paths: &Paths, directory: &Path) -> CmdResult<()> {
    let settings = DesktopSettings::load(paths);
    if !directory.is_dir() {
        return Err("project_folder_missing".into());
    }
    let executable = if settings.ide == "custom" {
        settings.ide_path.filter(|path| valid_terminal(path)).ok_or("ide_path_invalid")?
    } else {
        let (program, folder) = match settings.ide.as_str() {
            "phpstorm" => ("phpstorm64.exe", "JetBrains/PhpStorm/bin"),
            "rustrover" => ("rustrover64.exe", "JetBrains/RustRover/bin"),
            _ => ("Code.exe", "Microsoft VS Code"),
        };
        [
            dirs::data_local_dir().map(|dir| dir.join("Programs")),
            std::env::var_os("ProgramFiles").map(PathBuf::from),
        ].into_iter().flatten().map(|dir| dir.join(folder).join(program))
            .find(|path| path.is_file()).unwrap_or_else(|| PathBuf::from(program))
    };
    Command::new(executable).arg(std::path::absolute(directory).map_err(fmt_err)?)
        .current_dir(directory).spawn().map(|_| ()).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound { "ide_not_found".into() } else { fmt_err(error) }
        })
}

#[cfg(windows)]
fn system32() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
}

#[cfg(windows)]
fn powershell() -> Command {
    Command::new(system32().join(r"WindowsPowerShell\v1.0\powershell.exe"))
}

#[cfg(windows)]
fn select_path(
    window: &tauri::WebviewWindow,
    current: Option<String>,
    executable_filter: Option<&str>,
) -> CmdResult<Option<String>> {
    use windows::{
        core::{w, HRESULT, PCWSTR},
        Win32::{
            Foundation::HWND,
            System::Com::{
                CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
            },
            UI::Shell::{
                Common::COMDLG_FILTERSPEC, FileOpenDialog, IFileOpenDialog, IShellItem,
                SHCreateItemFromParsingName, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
                SIGDN_FILESYSPATH,
            },
        },
    };

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // Balances the successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    }

    let owner = HWND(window.hwnd().map_err(fmt_err)?.0);
    // The STA, dialog and shell items all live on the owning UI thread.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(fmt_err)?;
        let _apartment = Apartment;
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(fmt_err)?;
        let mode = if executable_filter.is_some() { FOS_FILEMUSTEXIST } else { FOS_PICKFOLDERS };
        dialog.SetOptions(dialog.GetOptions().map_err(fmt_err)? | mode | FOS_FORCEFILESYSTEM)
            .map_err(fmt_err)?;
        if let Some(filter) = executable_filter {
            let filter: Vec<u16> = filter.encode_utf16().chain([0]).collect();
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
                pszName: PCWSTR(filter.as_ptr()),
                pszSpec: w!("*.exe"),
            }]).map_err(fmt_err)?;
        }
        if let Some(folder) = current
            .as_deref()
            .and_then(|file| {
                let path = Path::new(file);
                if path.is_dir() { Some(path) } else { path.parent() }
            })
            .filter(|path| path.is_dir())
        {
            let path: Vec<u16> = folder.to_string_lossy().encode_utf16().chain([0]).collect();
            if let Ok(item) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(path.as_ptr()), None)
            {
                let _ = dialog.SetFolder(&item);
            }
        }
        match dialog.Show(Some(owner)) {
            Ok(()) => {}
            Err(error) if error.code() == HRESULT::from_win32(1223) => return Ok(None),
            Err(error) => return Err(fmt_err(error)),
        }
        let display = dialog
            .GetResult()
            .map_err(fmt_err)?
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(fmt_err)?;
        let result = display.to_string().map_err(fmt_err);
        CoTaskMemFree(Some(display.0.cast()));
        result.map(Some)
    }
}

#[tauri::command]
pub async fn terminal_pick(
    window: tauri::WebviewWindow,
    current: Option<String>,
    filter: String,
) -> CmdResult<Option<String>> {
    pick_path(window, current, Some(filter)).await
}

#[tauri::command]
pub async fn project_folder_pick(window: tauri::WebviewWindow, current: Option<String>) -> CmdResult<Option<String>> {
    pick_path(window, current, None).await
}

async fn pick_path(window: tauri::WebviewWindow, current: Option<String>, filter: Option<String>) -> CmdResult<Option<String>> {
    #[cfg(windows)]
    {
        let owner = window.clone();
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        window
            .run_on_main_thread(move || {
                let _ = send.send(select_path(&owner, current, filter.as_deref()));
            })
            .map_err(fmt_err)?;
        blocking(move || receive.recv().map_err(fmt_err)?).await?
    }
    #[cfg(not(windows))]
    {
        let _ = (window, current, filter);
        Ok(None)
    }
}

pub fn open_terminal(paths: &Paths, site: &devstack_core::site::Site) -> CmdResult<()> {
    let directory = &site.path;
    if !directory.is_dir() {
        return Err("project_folder_missing".into());
    }
    let directory = std::path::absolute(directory).map_err(fmt_err)?;
    let settings = DesktopSettings::load(paths);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        let mut command = match settings.terminal {
            Terminal::Cmd => Command::new(system32().join("cmd.exe")),
            Terminal::Powershell => {
                let mut command = powershell();
                command.arg("-NoLogo");
                command
            }
            Terminal::WindowsTerminal => {
                let alias =
                    dirs::data_local_dir().map(|path| path.join("Microsoft/WindowsApps/wt.exe"));
                let mut command = Command::new(
                    alias
                        .filter(|path| path.exists())
                        .unwrap_or_else(|| "wt.exe".into()),
                );
                command.args(["-w", "new", "new-tab", "--inheritEnvironment", "-d"]);
                command.arg(directory.to_string_lossy().replace(';', r"\;"));
                command
            }
            Terminal::Warp => {
                let mut uri = tauri::Url::parse("warp://action/new_window").map_err(fmt_err)?;
                uri.query_pairs_mut()
                    .append_pair("path", &directory.to_string_lossy());
                use windows::{
                    core::{w, HSTRING, PCWSTR},
                    Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
                };

                let uri = HSTRING::from(uri.as_str());
                // Open only the Warp protocol URL constructed from the project directory.
                let result = unsafe {
                    ShellExecuteW(
                        None,
                        w!("open"),
                        &uri,
                        PCWSTR::null(),
                        PCWSTR::null(),
                        SW_SHOWNORMAL,
                    )
                };
                return if result.0 as isize > 32 {
                    Ok(())
                } else {
                    Err("terminal_warp_missing".into())
                };
            }
            Terminal::Custom => {
                let path = settings
                    .terminal_path
                    .filter(|path| valid_terminal(path))
                    .ok_or("terminal_path_invalid")?;
                Command::new(path)
            }
        };
        devstack_core::shim::with_project_runtimes(&mut command, paths, site).map_err(fmt_err)?;
        command.current_dir(directory).creation_flags(0x0000_0010);
        command.spawn().map(|_| ()).map_err(|error| {
            if matches!(settings.terminal, Terminal::WindowsTerminal)
                && error.kind() == std::io::ErrorKind::NotFound
            {
                "terminal_windows_missing".into()
            } else {
                fmt_err(error)
            }
        })
    }
    #[cfg(not(windows))]
    {
        let terminal = settings
            .terminal_path
            .filter(|path| matches!(settings.terminal, Terminal::Custom) && valid_terminal(path))
            .unwrap_or_else(|| "x-terminal-emulator".into());
        let mut command = Command::new(terminal);
        devstack_core::shim::with_project_runtimes(&mut command, paths, site).map_err(fmt_err)?;
        command.current_dir(directory)
            .spawn()
            .map(|_| ())
            .map_err(fmt_err)
    }
}
