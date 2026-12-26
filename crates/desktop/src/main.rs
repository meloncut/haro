#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod single_instance;

use anyhow::{Context, Result};
use single_instance::{
    acquire_or_activate, probe_running, AcquireOutcome, DuplicateAction, ProbeOutcome,
    SingleInstanceGuard,
};
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, WindowEvent};
use tracing_subscriber::EnvFilter;
use wecom_server::{serve_local_with_listener, AppState};

static ACTIVE_PORT: AtomicU16 = AtomicU16::new(8787);

#[tauri::command]
fn api_base_url() -> String {
    format!("http://127.0.0.1:{}", ACTIVE_PORT.load(Ordering::Relaxed))
}

fn is_trusted_desktop_window_url(url: &tauri::Url) -> bool {
    matches!(
        (url.scheme(), url.host_str()),
        ("tauri", Some("localhost"))
            | ("http" | "https", Some("tauri.localhost"))
            | ("http", Some("localhost" | "127.0.0.1" | "[::1]"))
    )
}

#[tauri::command]
fn api_access_token(
    state: tauri::State<'_, AppState>,
    window: tauri::Window,
) -> Result<String, String> {
    let url = window
        .get_webview_window("main")
        .ok_or("窗口不可用")?
        .url()
        .map_err(|e| e.to_string())?;
    if !is_trusted_desktop_window_url(&url) {
        return Err("仅限主人桌面窗口".into());
    }
    Ok(state.local_access_token.as_str().to_string())
}

fn runtime_probe_dir_no_create() -> PathBuf {
    wecom_core::resolve_runtime_paths().cache_dir()
}

fn show_main_window(app: &tauri::AppHandle) {
    #[cfg(target_os = "macos")]
    let _ = app.show();
    if let Some(win) = app.get_webview_window("main") {
        // 先取消最小化并显式展示，确保 tao 的 set_focus() 不会被 isMiniaturized / !isVisible 跳过
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

/// 绑定本地服务端口；若刚发生重启交接、旧进程尚未完全回收 TCP 套接字，短暂重试后再失败退出。
fn bind_local_listener_with_retry(port: u16, retry_window: Duration) -> Result<TcpListener> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = Instant::now() + retry_window;
    loop {
        match TcpListener::bind(addr) {
            Ok(listener) => {
                listener
                    .set_nonblocking(true)
                    .context("设置本地监听套接字非阻塞模式失败")?;
                return Ok(listener);
            }
            Err(err) if err.kind() == ErrorKind::AddrInUse && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(80));
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("绑定本地中枢端口 http://{addr} 失败，请确认无其他服务占用该端口")
                });
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchMode {
    Normal,
    NoActivate,
    ProbeRunning,
}

fn parse_launch_mode<I, S>(args: I) -> LaunchMode
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut mode = LaunchMode::Normal;
    for arg in args {
        match arg.as_ref() {
            "--probe-running" => return LaunchMode::ProbeRunning,
            "--no-activate" => mode = LaunchMode::NoActivate,
            _ => {}
        }
    }
    mode
}

fn main() {
    let launch_mode = parse_launch_mode(std::env::args().skip(1));

    if launch_mode == LaunchMode::ProbeRunning {
        let probe_dir = runtime_probe_dir_no_create();
        let code = if !probe_dir.is_dir() {
            1
        } else {
            match probe_running(&probe_dir) {
                ProbeOutcome::RunningResponsive => 0,
                ProbeOutcome::NotRunning => 1,
                ProbeOutcome::LockedUnresponsive => 2,
            }
        };
        std::process::exit(code);
    }

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let runtime = wecom_core::resolve_runtime_paths();
    if let Err(err) = runtime.ensure_ready() {
        tracing::error!("初始化哈罗运行目录失败: {err:#}");
        std::process::exit(1);
    }
    let data_dir = runtime.data_dir();
    let cache_dir = runtime.cache_dir();
    let dup_action = match launch_mode {
        LaunchMode::NoActivate => DuplicateAction::SilentExit,
        LaunchMode::Normal | LaunchMode::ProbeRunning => DuplicateAction::Activate,
    };

    // 在初始化 SQLite、企微长连接或 Tauri/AppKit 之前完成单实例排他校验，彻底避免二次 Dock 图标与端口冲突
    let guard = match acquire_or_activate(&cache_dir, dup_action) {
        Ok(AcquireOutcome::Primary(g)) => g,
        Ok(AcquireOutcome::DelegatedToExisting) => {
            tracing::info!("检测到已有 Haro 实例正在运行，已移交处理并退出当前重复进程");
            return;
        }
        Err(err) => {
            tracing::error!("单实例启动校验失败: {err:#}");
            std::process::exit(1);
        }
    };
    let guard_slot: Arc<Mutex<Option<SingleInstanceGuard>>> = Arc::new(Mutex::new(Some(guard)));

    let state = match AppState::bootstrap(data_dir) {
        Ok(s) => s,
        Err(err) => {
            tracing::error!("初始化哈罗中枢（Haro）失败: {err:#}");
            if let Some(mut g) = guard_slot.lock().unwrap().take() {
                g.cleanup();
            }
            std::process::exit(1);
        }
    };
    let port = state.store.load_settings().port;
    ACTIVE_PORT.store(port, Ordering::Relaxed);

    // 先抢占绑定本地端口，确认无外部占用后再进入桌面构建，避免出现无后端的半死窗口
    let std_listener = match bind_local_listener_with_retry(port, Duration::from_secs(2)) {
        Ok(l) => l,
        Err(err) => {
            tracing::error!("{err:#}");
            if let Some(mut g) = guard_slot.lock().unwrap().take() {
                g.cleanup();
            }
            std::process::exit(1);
        }
    };

    let ui_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("ui")))
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../ui"));
    let setup_guard_slot = guard_slot.clone();
    let listener_slot = Arc::new(Mutex::new(Some(std_listener)));
    let setup_listener_slot = listener_slot.clone();

    let app = tauri::Builder::default()
        .manage(state.clone())
        .invoke_handler(tauri::generate_handler![api_base_url, api_access_token])
        .setup(move |app| {
            // 在取得有效的 AppHandle 之后再拉起后台服务线程，确保异常退出时必能关闭桌面外壳
            let app_handle_for_bg = app.handle().clone();
            let bg_state = state.clone();
            let bg_ui_dir = ui_dir.clone();
            let std_listener = setup_listener_slot
                .lock()
                .unwrap()
                .take()
                .expect("local TCP listener must exist on setup");

            std::thread::spawn(move || {
                let rt = tokio::runtime::Runtime::new().expect("创建 Tokio 运行时失败");
                rt.block_on(async move {
                    let listener = match tokio::net::TcpListener::from_std(std_listener) {
                        Ok(l) => l,
                        Err(err) => {
                            tracing::error!("转换本地服务监听器失败: {err}");
                            app_handle_for_bg.exit(1);
                            return;
                        }
                    };
                    bg_state.start_channels().await;
                    if let Err(err) =
                        serve_local_with_listener(bg_state, listener, Some(bg_ui_dir)).await
                    {
                        tracing::error!("本地服务异常退出: {err}");
                        app_handle_for_bg.exit(1);
                    }
                });
            });

            if let Some(ref guard) = *setup_guard_slot.lock().unwrap() {
                let handle = app.handle().clone();
                guard.set_activate_callback(move || {
                    let h = handle.clone();
                    let _ = handle.run_on_main_thread(move || {
                        show_main_window(&h);
                    });
                });
            }

            // macOS 顶部菜单栏托盘（单击托盘随时唤出控制台）
            let open_item =
                MenuItem::with_id(app, "open", "打开哈罗中枢（Haro）", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "退出 Haro", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open_item, &quit_item])?;

            let mut tray_builder = TrayIconBuilder::new()
                .menu(&menu)
                .tooltip("哈罗中枢 · Haro（点击打开控制台）")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => show_main_window(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });

            #[cfg(target_os = "macos")]
            {
                if let Ok(template_icon) =
                    tauri::image::Image::from_bytes(include_bytes!("../icons/trayTemplate.png"))
                {
                    tray_builder = tray_builder.icon_templated(template_icon);
                } else if let Some(icon) = app.default_window_icon().cloned() {
                    tray_builder = tray_builder.icon(icon);
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                if let Ok(color_icon) =
                    tauri::image::Image::from_bytes(include_bytes!("../icons/32x32.png"))
                {
                    tray_builder = tray_builder.icon(color_icon);
                } else if let Some(icon) = app.default_window_icon().cloned() {
                    tray_builder = tray_builder.icon(icon);
                }
            }
            tray_builder.build(app)?;
            Ok(())
        })
        // 点关闭按钮时缩到顶部菜单栏常驻后台，不杀掉企微长连接
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .build(tauri::generate_context!())
        .expect("构建哈罗中枢（Haro）桌面应用失败");

    let run_guard_slot = guard_slot.clone();
    app.run(move |app_handle, event| match event {
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen { .. } => {
            show_main_window(app_handle);
        }
        tauri::RunEvent::Exit => {
            if let Some(mut g) = run_guard_slot.lock().unwrap().take() {
                g.cleanup();
            }
        }
        _ => {
            let _ = app_handle;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_launch_mode_handles_macos_psn_and_flags() {
        assert_eq!(
            parse_launch_mode(["-psn_0_123456"]),
            LaunchMode::Normal
        );
        assert_eq!(
            parse_launch_mode(["--no-activate", "-psn_0_123"]),
            LaunchMode::NoActivate
        );
        assert_eq!(
            parse_launch_mode(["--no-activate", "--probe-running"]),
            LaunchMode::ProbeRunning
        );
    }

    #[test]
    fn bind_local_listener_retries_briefly_when_port_is_releasing() {
        let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = occupied.local_addr().unwrap().port();

        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(180));
            drop(occupied);
        });

        let bound = bind_local_listener_with_retry(port, Duration::from_secs(2))
            .expect("should bind after previous listener drops");
        assert_eq!(bound.local_addr().unwrap().port(), port);
        releaser.join().unwrap();
    }

    #[test]
    fn trusted_desktop_window_url_checks_tauri_and_loopback() {
        for ok in [
            "tauri://localhost/index.html",
            "http://tauri.localhost/index.html",
            "https://tauri.localhost/",
            "http://127.0.0.1:8787/",
            "http://localhost:8787/",
            "http://[::1]:8787/",
        ] {
            let parsed = tauri::Url::parse(ok).unwrap();
            assert!(is_trusted_desktop_window_url(&parsed), "should trust {ok}");
        }
        for bad in [
            "https://evil.example/",
            "http://192.168.1.5:8787/",
            "https://127.0.0.1:8787/",
            "https://localhost:8787/",
            "tauri://127.0.0.1/",
            "file:///tmp/index.html",
        ] {
            let parsed = tauri::Url::parse(bad).unwrap();
            assert!(!is_trusted_desktop_window_url(&parsed), "should reject {bad}");
        }
    }
}
