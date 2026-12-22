use crate::autostart;
use crate::config::{open_in_shell, AppConfig};
use crate::mqtt::{ConnectionState, MqttControl};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::platform::windows::WindowExtWindows;
use tao::window::{Fullscreen, Icon as WindowIcon, Window, WindowBuilder};
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon as TrayIcon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_3;
use webview2_com::TrySuspendCompletedHandler;
use windows::core::Interface;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
use wry::{MemoryUsageLevel, Theme, WebContext, WebView, WebViewBuilder, WebViewExtWindows};

#[derive(Debug)]
enum UserEvent {
    TrayClick(TrayIconEvent),
    MenuClick(MenuEvent),
    MqttStateChanged,
    IpcMessage(String),
    SuspendWebView(u64),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedBounds {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    maximized: bool,
}

const KEYBIND_INIT_SCRIPT: &str = r#"
window.addEventListener('keydown', (e) => {
  if (e.key === 'F11') {
    e.preventDefault();
    window.ipc.postMessage('toggle_fullscreen');
  } else if (e.key === 'F5' || ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'r')) {
    e.preventDefault();
    location.reload();
  } else if (e.key === 'Escape') {
    window.ipc.postMessage('exit_fullscreen');
  }
}, true);
"#;

pub fn run_app_loop(
    cfg: AppConfig,
    config_path: PathBuf,
    log_dir: PathBuf,
    ctrl_tx: mpsc::Sender<MqttControl>,
    mut status_rx: watch::Receiver<ConnectionState>,
    shutdown_flag: Arc<AtomicBool>,
) -> Result<()> {
    let device_name = cfg.device_name();
    let home_url = cfg.dashboard_home_url();
    let nav_links = cfg.effective_dashboard_links();

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();

    // Forward tray clicks, menu clicks, and MQTT status updates into the main event loop.
    let tray_proxy = event_loop.create_proxy();
    TrayIconEvent::set_event_handler(Some(move |ev| {
        let _ = tray_proxy.send_event(UserEvent::TrayClick(ev));
    }));

    let menu_proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |ev| {
        let _ = menu_proxy.send_event(UserEvent::MenuClick(ev));
    }));

    let status_proxy = event_loop.create_proxy();
    let mut watch_clone = status_rx.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("status watcher runtime");
        rt.block_on(async move {
            while watch_clone.changed().await.is_ok() {
                if status_proxy.send_event(UserEvent::MqttStateChanged).is_err() {
                    break;
                }
            }
        });
    });

    // Build tray menu
    let menu = Menu::new();
    let toggle_dash_item = MenuItem::new("Open / Hide Dashboard (Left-Click Tray)", true, None);

    let views_submenu = Submenu::new("Quick Views", true);
    let mut nav_menu_targets: Vec<(MenuId, String)> = Vec::new();
    for link in &nav_links {
        let item = MenuItem::new(&link.name, true, None);
        nav_menu_targets.push((item.id().clone(), link.url.clone()));
        views_submenu.append(&item)?;
    }

    let reload_dash_item = MenuItem::new("Reload Dashboard", true, None);
    let status_item = MenuItem::new("Status: Connecting...", false, None);
    let publish_item = MenuItem::new("Publish Now", true, None);
    let open_config_item = MenuItem::new("Open Config", true, None);
    let open_logs_item = MenuItem::new("Open Logs Folder", true, None);
    let autostart_item = CheckMenuItem::new(
        "Start with Windows",
        true,
        autostart::is_enabled(),
        None,
    );
    let quit_item = MenuItem::new("Quit", true, None);

    menu.append(&toggle_dash_item)?;
    menu.append(&views_submenu)?;
    menu.append(&reload_dash_item)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&status_item)?;
    menu.append(&publish_item)?;
    menu.append(&open_config_item)?;
    menu.append(&open_logs_item)?;
    menu.append(&autostart_item)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&quit_item)?;

    let icon_connected = build_tray_icon(true);
    let icon_disconnected = build_tray_icon(false);

    // Left-click toggles the dashboard window; right-click opens the context menu.
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip(format!("HA PC Companion ({device_name}) - Connecting"))
        .with_icon(icon_disconnected.clone())
        .build()?;

    // Build native WebView2 window (pre-warmed hidden unless open_on_startup = true)
    let bounds_path = log_dir.join("window_bounds.json");
    let saved_bounds = load_bounds(&bounds_path);

    let win_icon = build_window_icon();
    let mut wb = WindowBuilder::new()
        .with_title("Home Assistant")
        .with_window_icon(Some(win_icon))
        .with_visible(cfg.dashboard.open_on_startup);

    if let Some(ref b) = saved_bounds {
        wb = wb
            .with_inner_size(PhysicalSize::new(b.width.max(640), b.height.max(480)))
            .with_position(PhysicalPosition::new(b.x, b.y))
            .with_maximized(b.maximized);
    } else {
        wb = wb.with_inner_size(LogicalSize::new(
            cfg.dashboard.width as f64,
            cfg.dashboard.height as f64,
        ));
    }

    let window = wb
        .build(&event_loop)
        .map_err(|e| anyhow!("failed to create dashboard window: {e}"))?;

    let webview_data_dir = log_dir.join("webview");
    let _ = fs::create_dir_all(&webview_data_dir);
    let mut web_context = WebContext::new(Some(webview_data_dir));

    let ipc_proxy = event_loop.create_proxy();
    let webview = WebViewBuilder::with_web_context(&mut web_context)
        // Dark slate background (#0b0f17) matching dark-theme-test so there is no white flash.
        .with_background_color((11, 15, 23, 255))
        .with_initialization_script(KEYBIND_INIT_SCRIPT)
        .with_ipc_handler(move |req| {
            let _ = ipc_proxy.send_event(UserEvent::IpcMessage(req.body().to_string()));
        })
        .with_url(&home_url)
        .build(&window)
        .map_err(|e| anyhow!("failed to initialize WebView2: {e}"))?;

    let mut is_shown = cfg.dashboard.open_on_startup;
    let _ = webview.set_theme(Theme::Dark);
    let hide_gen = Arc::new(AtomicU64::new(0));
    let suspend_proxy = event_loop.create_proxy();
    let suspend_after_secs = cfg.dashboard.suspend_after_secs;

    if is_shown {
        bring_window_to_front(&window);
    } else if suspend_after_secs > 0 {
        // Give the hidden pre-warmed WebView 20s at boot to finish loading HA, then trim & suspend.
        let _ = webview.set_memory_usage_level(MemoryUsageLevel::Low);
        schedule_suspend(
            suspend_proxy.clone(),
            Arc::clone(&hide_gen),
            Duration::from_secs(20),
        );
    }

    info!("System tray and pre-warmed WebView2 dashboard initialized ({home_url})");

    let toggle_dash_id = toggle_dash_item.id().clone();
    let reload_dash_id = reload_dash_item.id().clone();
    let publish_id = publish_item.id().clone();
    let open_config_id = open_config_item.id().clone();
    let open_logs_id = open_logs_item.id().clone();
    let autostart_id = autostart_item.id().clone();
    let quit_id = quit_item.id().clone();

    // Keep `_tray` and `web_context` alive for the lifetime of the event loop.
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        let _keep_context = &web_context;

        match event {
            Event::NewEvents(StartCause::Init) => {}

            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                // Hide back to tray and schedule WebView2 suspend to reclaim RAM.
                hide_dashboard(
                    &window,
                    &webview,
                    &bounds_path,
                    &mut is_shown,
                    &hide_gen,
                    &suspend_proxy,
                    suspend_after_secs,
                );
            }

            Event::UserEvent(UserEvent::TrayClick(TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            })) => {
                if !is_shown || window.is_minimized() {
                    show_dashboard(&window, &webview, &mut is_shown, &hide_gen);
                } else {
                    hide_dashboard(
                        &window,
                        &webview,
                        &bounds_path,
                        &mut is_shown,
                        &hide_gen,
                        &suspend_proxy,
                        suspend_after_secs,
                    );
                }
            }

            Event::UserEvent(UserEvent::MenuClick(ev)) => {
                if ev.id == toggle_dash_id {
                    if !is_shown || window.is_minimized() {
                        show_dashboard(&window, &webview, &mut is_shown, &hide_gen);
                    } else {
                        hide_dashboard(
                            &window,
                            &webview,
                            &bounds_path,
                            &mut is_shown,
                            &hide_gen,
                            &suspend_proxy,
                            suspend_after_secs,
                        );
                    }
                } else if ev.id == reload_dash_id {
                    show_dashboard(&window, &webview, &mut is_shown, &hide_gen);
                    let _ = webview.evaluate_script("location.reload()");
                } else if let Some((_, url)) = nav_menu_targets.iter().find(|(id, _)| *id == ev.id)
                {
                    show_dashboard(&window, &webview, &mut is_shown, &hide_gen);
                    let _ = webview.load_url(url);
                } else if ev.id == publish_id {
                    let _ = ctrl_tx.try_send(MqttControl::PublishNow);
                } else if ev.id == open_config_id {
                    open_in_shell(&config_path);
                } else if ev.id == open_logs_id {
                    open_in_shell(&log_dir);
                } else if ev.id == autostart_id {
                    let target = autostart_item.is_checked();
                    if let Err(e) = autostart::set_enabled(target) {
                        warn!("Failed to update Windows startup registry key: {e}");
                        autostart_item.set_checked(!target);
                    } else {
                        info!("Start with Windows set to {target}");
                    }
                } else if ev.id == quit_id {
                    info!("Quit clicked in system tray");
                    if is_shown {
                        save_bounds(&window, &bounds_path);
                    }
                    shutdown_flag.store(true, Ordering::Relaxed);
                    let _ = ctrl_tx.try_send(MqttControl::Shutdown);
                    let _ = tray.set_visible(false);
                    std::thread::sleep(std::time::Duration::from_millis(350));
                    *control_flow = ControlFlow::Exit;
                }
            }

            Event::UserEvent(UserEvent::IpcMessage(cmd)) => match cmd.as_str() {
                "toggle_fullscreen" => {
                    if window.fullscreen().is_some() {
                        window.set_fullscreen(None);
                    } else {
                        window.set_fullscreen(Some(Fullscreen::Borderless(None)));
                    }
                }
                "exit_fullscreen" => {
                    if window.fullscreen().is_some() {
                        window.set_fullscreen(None);
                    }
                }
                _ => {}
            },

            Event::UserEvent(UserEvent::SuspendWebView(seq)) => {
                if !is_shown && hide_gen.load(Ordering::Relaxed) == seq {
                    suspend_webview(&webview);
                }
            }

            Event::UserEvent(UserEvent::MqttStateChanged) => {
                let state = status_rx.borrow_and_update().clone();
                match state {
                    ConnectionState::Connecting => {
                        status_item.set_text("Status: Connecting...");
                        let _ = tray.set_tooltip(Some(format!(
                            "HA PC Companion ({device_name}) - Connecting (Click to open HA)"
                        )));
                        let _ = tray.set_icon(Some(icon_disconnected.clone()));
                    }
                    ConnectionState::Connected => {
                        status_item.set_text("Status: Connected");
                        let _ = tray.set_tooltip(Some(format!(
                            "HA PC Companion ({device_name}) - Connected (Click to open HA)"
                        )));
                        let _ = tray.set_icon(Some(icon_connected.clone()));
                    }
                    ConnectionState::Disconnected(_) => {
                        status_item.set_text("Status: Disconnected (retrying...)");
                        let _ = tray.set_tooltip(Some(format!(
                            "HA PC Companion ({device_name}) - Disconnected (Click to open HA)"
                        )));
                        let _ = tray.set_icon(Some(icon_disconnected.clone()));
                    }
                }
            }

            _ => {}
        }
    });
}

fn show_dashboard(
    window: &Window,
    webview: &WebView,
    is_shown: &mut bool,
    hide_gen: &Arc<AtomicU64>,
) {
    // Invalidate any pending suspend timer and immediately resume WebView2.
    hide_gen.fetch_add(1, Ordering::Relaxed);
    resume_webview(webview);
    window.set_visible(true);
    window.set_minimized(false);
    bring_window_to_front(window);
    *is_shown = true;
}

fn hide_dashboard(
    window: &Window,
    webview: &WebView,
    bounds_path: &Path,
    is_shown: &mut bool,
    hide_gen: &Arc<AtomicU64>,
    proxy: &EventLoopProxy<UserEvent>,
    suspend_after_secs: u64,
) {
    save_bounds(window, bounds_path);
    window.set_visible(false);
    *is_shown = false;

    // Immediately drop WebView2 memory target to Low and mark controller invisible.
    let _ = webview.set_memory_usage_level(MemoryUsageLevel::Low);
    unsafe {
        let _ = webview.controller().SetIsVisible(false);
    }

    if suspend_after_secs > 0 {
        schedule_suspend(
            proxy.clone(),
            Arc::clone(hide_gen),
            Duration::from_secs(suspend_after_secs),
        );
    }
}

fn schedule_suspend(
    proxy: EventLoopProxy<UserEvent>,
    hide_gen: Arc<AtomicU64>,
    delay: Duration,
) {
    let seq = hide_gen.fetch_add(1, Ordering::Relaxed) + 1;
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        if hide_gen.load(Ordering::Relaxed) == seq {
            let _ = proxy.send_event(UserEvent::SuspendWebView(seq));
        }
    });
}

fn suspend_webview(webview: &WebView) {
    unsafe {
        let controller = webview.controller();
        // WebView2 requires IsVisible == FALSE before TrySuspend will succeed.
        let _ = controller.SetIsVisible(false);
        if let Ok(core) = controller.CoreWebView2() {
            if let Ok(wv3) = core.cast::<ICoreWebView2_3>() {
                let handler = TrySuspendCompletedHandler::create(Box::new(|hr, suspended| {
                    if let Err(e) = hr {
                        warn!("WebView2 TrySuspend callback error: {e}");
                    } else {
                        info!("WebView2 hidden memory trim complete (suspended={suspended})");
                    }
                    Ok(())
                }));
                if let Err(e) = wv3.TrySuspend(&handler) {
                    warn!("WebView2 TrySuspend call failed: {e}");
                }
            }
        }
    }
}

fn resume_webview(webview: &WebView) {
    let _ = webview.set_memory_usage_level(MemoryUsageLevel::Normal);
    unsafe {
        let controller = webview.controller();
        if let Ok(core) = controller.CoreWebView2() {
            if let Ok(wv3) = core.cast::<ICoreWebView2_3>() {
                let _ = wv3.Resume();
            }
        }
        let _ = controller.SetIsVisible(true);
    }
}

fn bring_window_to_front(window: &Window) {
    window.set_focus();
    unsafe {
        let hwnd = HWND(window.hwnd() as *mut std::ffi::c_void);
        let _ = SetForegroundWindow(hwnd);
    }
}

fn load_bounds(path: &Path) -> Option<SavedBounds> {
    let raw = fs::read_to_string(path).ok()?;
    let b: SavedBounds = serde_json::from_str(&raw).ok()?;
    // Guard against off-screen/minimized coordinates (-32000 on Windows).
    if b.x <= -10000 || b.y <= -10000 || b.width < 400 || b.height < 300 {
        return None;
    }
    Some(b)
}

fn save_bounds(window: &Window, path: &Path) {
    if window.is_minimized() || window.fullscreen().is_some() {
        return;
    }
    let maximized = window.is_maximized();
    let size = window.inner_size();
    let Ok(pos) = window.outer_position() else {
        return;
    };
    if pos.x <= -10000 || pos.y <= -10000 || size.width < 400 || size.height < 300 {
        return;
    }
    let bounds = SavedBounds {
        x: pos.x,
        y: pos.y,
        width: size.width,
        height: size.height,
        maximized,
    };
    if let Ok(json) = serde_json::to_string_pretty(&bounds) {
        let _ = fs::write(path, json);
    }
}

fn generate_house_rgba(status_dot: Option<bool>) -> (Vec<u8>, u32) {
    const SIZE: u32 = 32;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];

    let set_px = |buf: &mut [u8], x: u32, y: u32, r: u8, g: u8, b: u8, a: u8| {
        if x < SIZE && y < SIZE {
            let idx = ((y * SIZE + x) * 4) as usize;
            buf[idx] = r;
            buf[idx + 1] = g;
            buf[idx + 2] = b;
            buf[idx + 3] = a;
        }
    };

    // Rounded HA-blue background (#18BCF2)
    for y in 2..30 {
        for x in 2..30 {
            let dx = if x < 7 {
                7 - x
            } else if x > 24 {
                x - 24
            } else {
                0
            };
            let dy = if y < 7 {
                7 - y
            } else if y > 24 {
                y - 24
            } else {
                0
            };
            if dx * dx + dy * dy <= 25 {
                set_px(&mut rgba, x, y, 24, 188, 242, 255);
            }
        }
    }

    // White house silhouette in center
    for y in 7..16 {
        let half = y - 6;
        for x in (16 - half)..=(16 + half) {
            set_px(&mut rgba, x, y, 255, 255, 255, 255);
        }
    }
    for y in 16..24 {
        for x in 9..24 {
            set_px(&mut rgba, x, y, 255, 255, 255, 255);
        }
    }
    // Door cutout
    for y in 19..24 {
        for x in 14..19 {
            set_px(&mut rgba, x, y, 24, 188, 242, 255);
        }
    }

    if let Some(connected) = status_dot {
        let (dr, dg, db) = if connected {
            (46, 204, 113)
        } else {
            (243, 156, 18)
        };
        let cx: i32 = 25;
        let cy: i32 = 25;
        for y in 19..32 {
            for x in 19..32 {
                let dx = x as i32 - cx;
                let dy = y as i32 - cy;
                let d2 = dx * dx + dy * dy;
                if d2 <= 20 {
                    set_px(&mut rgba, x, y, dr, dg, db, 255);
                } else if d2 <= 30 {
                    set_px(&mut rgba, x, y, 255, 255, 255, 255);
                }
            }
        }
    }

    (rgba, SIZE)
}

fn build_tray_icon(connected: bool) -> TrayIcon {
    let (rgba, size) = generate_house_rgba(Some(connected));
    TrayIcon::from_rgba(rgba, size, size).expect("valid RGBA tray icon")
}

fn build_window_icon() -> WindowIcon {
    let (rgba, size) = generate_house_rgba(None);
    WindowIcon::from_rgba(rgba, size, size).expect("valid RGBA window icon")
}
