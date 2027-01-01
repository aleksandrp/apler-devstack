use std::sync::atomic::Ordering;

use crate::{
    all_services, blocking, fmt_err, open_path, paths, projects_dir, show_main, AppState,
    CmdResult, ServiceStatus,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

const LABEL: &str = "tray-menu";

#[derive(Serialize)]
pub struct TrayResult {
    failed: Vec<String>,
}

fn hide(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.hide();
    }
}

#[tauri::command]
pub fn tray_hide(app: AppHandle) {
    hide(&app);
}

#[tauri::command]
pub fn tray_take_tab(state: tauri::State<'_, AppState>) -> Option<&'static str> {
    state.tray_tab.lock().unwrap().take()
}

fn main_tab(app: &AppHandle, tab: &'static str) {
    *app.state::<AppState>().tray_tab.lock().unwrap() = Some(tab);
    show_main(app);
    let _ = app.emit_to("main", "tray:navigate", ());
}

fn run_action(app: &AppHandle, action: &str) -> CmdResult<TrayResult> {
    let mut failed = Vec::new();
    if let Some(name) = action.strip_prefix("recent:") {
        let p = paths()?;
        let site = devstack_core::site::Site::load(&p, name).map_err(fmt_err)?;
        devstack_core::site::validate_domain(&site.domain).map_err(fmt_err)?;
        crate::open_url(devstack_core::settings::site_url(&p, &site.domain))?;
        hide(app);
        return Ok(TrayResult { failed });
    }
    match action {
        "open" => {
            hide(app);
            show_main(app);
        }
        "sites" | "log" | "new-site" | "php" | "update" => {
            hide(app);
            let tab = match action { "log" => "log", "new-site" => "new-site", "php" => "php", "update" => "update", _ => "sites" };
            main_tab(app, tab);
        }
        "mailpit" => {
            let p = paths()?;
            let item = devstack_core::manifest::find_installed(&p, "mailpit").map_err(fmt_err)?;
            let status = devstack_core::services::status(&p, &item, &devstack_core::services::snapshot());
            let port = status.port.filter(|_| status.running).ok_or("start_mailpit_first")?;
            crate::open_url(format!("http://127.0.0.1:{port}"))?;
            hide(app);
        }
        "projects" => {
            let path = projects_dir(&paths()?);
            open_path(path.to_string_lossy().into_owned())?;
            hide(app);
        }
        "start" | "restart" | "stop" | "quit" | "stop_exit" => {
            let state = app.state::<AppState>();
            let _operation = state.service_operation.try_lock().map_err(|_| "busy")?;
            {
                let mut busy = state.busy.lock().map_err(fmt_err)?;
                if *busy {
                    return Err("busy".into());
                }
                *busy = true;
            }

            let exit = || {
                state.exiting.store(true, Ordering::Relaxed);
                hide(app);
                app.exit(0);
            };
            if action == "quit" {
                exit();
                return Ok(TrayResult { failed });
            }
            let service_action = if action == "stop_exit" {
                "stop"
            } else {
                action
            };
            let results = match all_services(Some(app), service_action) {
                Ok(results) => results,
                Err(error) => {
                    *state.busy.lock().map_err(fmt_err)? = false;
                    return Err(error);
                }
            };
            failed = results
                .into_iter()
                .filter(|service| matches!(service.status, ServiceStatus::Failed))
                .map(|service| service.name)
                .collect();
            if action == "stop_exit" && failed.is_empty() {
                exit();
            } else {
                *state.busy.lock().map_err(fmt_err)? = false;
                let _ = app.emit_to("main", "tray:services-changed", ());
            }
        }
        _ => return Err("Unknown tray menu action".into()),
    }
    Ok(TrayResult { failed })
}

#[tauri::command]
pub async fn tray_action(app: AppHandle, id: String) -> CmdResult<TrayResult> {
    blocking(move || run_action(&app, &id)).await?
}

#[cfg(windows)]
fn make_window(app: &AppHandle) -> tauri::Result<tauri::WebviewWindow> {
    use tauri::{WebviewUrl, WebviewWindowBuilder, WindowEvent};

    let state = app.state::<AppState>();
    let _guard = state.tray_window.lock().unwrap();
    if let Some(window) = app.get_webview_window(LABEL) {
        return Ok(window);
    }
    let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("tray.html".into()))
        .initialization_script(crate::system_language_script())
        .title("Apler Devstack")
        .inner_size(286.0, 376.0)
        .visible(false)
        .focused(false)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .devtools(false)
        .build()?;
    let popup = window.clone();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Focused(false)) {
            let _ = popup.hide();
        }
    });
    Ok(window)
}

#[cfg(windows)]
fn show_menu(app: &AppHandle, mouse: tauri::PhysicalPosition<f64>) -> tauri::Result<()> {
    use tauri::{PhysicalPosition, PhysicalSize};

    let window = make_window(app)?;
    if window.is_visible()? {
        window.hide()?;
        return Ok(());
    }
    let Some(monitor) = app
        .monitor_from_point(mouse.x, mouse.y)?
        .or(app.primary_monitor()?)
    else {
        return Ok(());
    };
    let area = monitor.work_area();
    let scale = monitor.scale_factor();
    let width = (286.0 * scale).round() as i32;
    let height = (504.0 * scale).round() as i32;
    let gap = (6.0 * scale).round().max(1.0) as i32;
    let min_x = area.position.x + gap;
    let min_y = area.position.y + gap;
    let max_x = (area.position.x + area.size.width as i32 - width - gap).max(min_x);
    let max_y = (area.position.y + area.size.height as i32 - height - gap).max(min_y);
    let x = (mouse.x.round() as i32 - width + gap).clamp(min_x, max_x);
    let y = (mouse.y.round() as i32 - height - gap).clamp(min_y, max_y);
    window.set_position(PhysicalPosition::new(x, y))?;
    window.set_size(PhysicalSize::new(width as u32, height as u32))?;
    window.show()?;
    window.set_focus()?;
    window.emit("tray:opened", ())?;
    Ok(())
}

pub fn build(app: &AppHandle) -> tauri::Result<()> {
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let mut icon = TrayIconBuilder::new()
        .tooltip("Apler Devstack")
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button,
                button_state: MouseButtonState::Up,
                position,
                ..
            } = event
            {
                let app = tray.app_handle().clone();
                match button {
                    MouseButton::Left => {
                        hide(&app);
                        std::thread::spawn(move || show_main(&app));
                    }
                    #[cfg(windows)]
                    MouseButton::Right => {
                        std::thread::spawn(move || {
                            if let Err(error) = show_menu(&app, position) {
                                crate::push_log(&app, format!("Tray menu: {error}"));
                            }
                        });
                    }
                    _ => (),
                }
            }
        });

    #[cfg(not(windows))]
    {
        use tauri::menu::{Menu, MenuItem};
        let open = MenuItem::with_id(app, "open", "Open Apler Devstack", true, None::<&str>)?;
        let start = MenuItem::with_id(app, "start", "Start services", true, None::<&str>)?;
        let stop = MenuItem::with_id(app, "stop", "Stop services", true, None::<&str>)?;
        let quit = MenuItem::with_id(app, "quit", "Exit", true, None::<&str>)?;
        let stop_exit = MenuItem::with_id(
            app,
            "stop_exit",
            "Stop services and exit",
            true,
            None::<&str>,
        )?;
        icon = icon
            .menu(&Menu::with_items(
                app,
                &[&open, &start, &stop, &quit, &stop_exit],
            )?)
            .on_menu_event(|app, event| {
                let app = app.clone();
                std::thread::spawn(move || {
                    if let Err(error) = run_action(&app, event.id.as_ref()) {
                        crate::push_log(&app, error);
                    }
                });
            });
    }
    if let Some(image) = app.default_window_icon() {
        icon = icon.icon(image.clone());
    }
    icon.build(app)?;

    #[cfg(windows)]
    {
        let app = app.clone();
        std::thread::spawn(move || {
            if let Err(error) = make_window(&app) {
                crate::push_log(&app, format!("Tray menu: {error}"));
            }
        });
    }
    Ok(())
}
