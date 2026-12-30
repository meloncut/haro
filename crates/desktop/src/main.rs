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
use haro_server::{serve_local_with_listener, AppState};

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

/// 严格校验允许交由系统默认浏览器打开的外部超链接：
/// 仅放行 `http://` 与 `https://`，拒绝内嵌账号密码、控制字符与非法协议（如 `file://` / `javascript:` / `data:`）。
fn validate_external_http_url(raw: &str) -> Result<tauri::Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("外部链接不能为空".into());
    }
    if trimmed.len() > 8192 {
        return Err("外部链接长度超出安全上限".into());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '<' | '>' | '\\'))
    {
        return Err("外部链接包含非法字符".into());
    }
    let parsed = tauri::Url::parse(trimmed).map_err(|_| "外部链接格式无效".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("出于安全策略，仅允许使用系统浏览器打开 http:// 或 https:// 链接".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("出于安全策略，拒绝打开包含内嵌账号密码的链接".into());
    }
    if parsed.host_str().is_none_or(|h| h.trim().is_empty()) {
        return Err("外部链接缺少有效主机名".into());
    }
    Ok(parsed)
}

/// 判断 WebView 导航 URL 是否应被拦截并转交系统默认浏览器（保留 Haro 自身窗口与当前本地端口路由）。
fn should_open_navigation_externally(url: &tauri::Url, active_port: u16) -> bool {
    if validate_external_http_url(url.as_str()).is_err() {
        return false;
    }
    if matches!(url.host_str(), Some("tauri.localhost")) {
        return false;
    }
    let is_loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if is_loopback && url.scheme() == "http" && url.port_or_known_default() == Some(active_port) {
        return false;
    }
    true
}

#[cfg(target_os = "windows")]
fn launch_browser_url(url: &str) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut core::ffi::c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }
    let op: Vec<u16> = std::ffi::OsStr::new("open")
        .encode_wide()
        .chain(Some(0))
        .collect();
    let target: Vec<u16> = std::ffi::OsStr::new(url)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    if rc > 32 {
        Ok(())
    } else {
        Err(format!("调用 Windows 系统默认浏览器失败（code={rc}）"))
    }
}

#[cfg(target_os = "macos")]
fn launch_browser_url(url: &str) -> Result<(), String> {
    std::process::Command::new("/usr/bin/open")
        .arg("--")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("调用 macOS 系统默认浏览器失败：{e}"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn launch_browser_url(url: &str) -> Result<(), String> {
    std::process::Command::new("xdg-open")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("调用系统默认浏览器失败：{e}"))
}

fn open_url_in_system_browser(raw: &str) -> Result<(), String> {
    let parsed = validate_external_http_url(raw)?;
    launch_browser_url(parsed.as_str())
}

#[tauri::command]
fn open_external_url(window: tauri::Window, url: String) -> Result<(), String> {
    let win_url = window
        .get_webview_window("main")
        .ok_or("窗口不可用")?
        .url()
        .map_err(|e| e.to_string())?;
    if !is_trusted_desktop_window_url(&win_url) {
        return Err("仅限主人桌面窗口调用外部浏览器".into());
    }
    open_url_in_system_browser(&url)
}

#[tauri::command]
async fn choose_project_folder(window: tauri::Window) -> Result<Option<String>, String> {
    let url = window.get_webview_window("main").ok_or("窗口不可用")?.url().map_err(|e|e.to_string())?;
    if !is_trusted_desktop_window_url(&url) { return Err("仅限主人桌面窗口".into()); }
    Ok(rfd::AsyncFileDialog::new().set_title("添加项目文件夹").pick_folder().await.map(|f| f.path().to_string_lossy().into_owned()))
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
    haro_core::resolve_runtime_paths().cache_dir()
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

#[cfg(target_os = "windows")]
mod windows_job {
    use core::ffi::c_void;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Default)]
    pub(super) struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    pub(super) struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    pub(super) struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn GetLastError() -> u32;
    }

    pub(super) struct JobHandle(*mut c_void);

    impl Drop for JobHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    /// 创建带有 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的 Windows Job Object，
    /// 当主进程正常退出或异常闪退时由内核自动级联回收全部子进程，彻底杜绝僵尸终端窗口。
    pub(super) fn create_kill_on_close_job() -> Result<JobHandle, u32> {
        unsafe {
            let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            if job.is_null() {
                return Err(GetLastError());
            }
            let handle = JobHandle(job);
            let mut info = JobObjectExtendedLimitInformation::default();
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                handle.0,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&info as *const JobObjectExtendedLimitInformation).cast::<c_void>(),
                std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
            );
            if ok == 0 {
                return Err(GetLastError());
            }
            Ok(handle)
        }
    }

    pub(super) fn attach_current_process() -> Result<(), u32> {
        let handle = create_kill_on_close_job()?;
        unsafe {
            let ok = AssignProcessToJobObject(handle.0, GetCurrentProcess());
            if ok == 0 {
                return Err(GetLastError());
            }
        }
        // 句柄故意驻留至进程结束，由 Windows 内核在进程退出/闪退时自动关闭句柄并终止作业内全部子进程。
        std::mem::forget(handle);
        Ok(())
    }
}

fn append_crash_log_entry(log_path: &std::path::Path, entry: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = log_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)?;
    file.write_all(entry.as_bytes())?;
    file.flush()
}

fn install_crash_log_hook(data_dir: &std::path::Path) {
    let log_path = data_dir.join("logs").join("crash.log");
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let ts_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".into());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        let bt = std::backtrace::Backtrace::force_capture();
        let entry = format!(
            "=== HARO PANIC [unix={ts_secs}] pid={} thread={thread_name} at {location} ===\n{payload}\n{bt}\n\n",
            std::process::id()
        );
        let _ = append_crash_log_entry(&log_path, &entry);
        prev_hook(info);
    }));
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

    let runtime = haro_core::resolve_runtime_paths();
    if let Err(err) = runtime.ensure_ready() {
        tracing::error!("初始化哈罗运行目录失败: {err:#}");
        std::process::exit(1);
    }
    let data_dir = runtime.data_dir();
    let cache_dir = runtime.cache_dir();

    install_crash_log_hook(&data_dir);
    #[cfg(target_os = "windows")]
    if let Err(code) = windows_job::attach_current_process() {
        tracing::warn!(error_code = code, "绑定 Windows Job Object 级联退出失败（继续启动）");
    }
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
        .plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("external-link-guard")
                .on_navigation(|_webview, url| {
                    let active_port = ACTIVE_PORT.load(Ordering::Relaxed);
                    if should_open_navigation_externally(url, active_port) {
                        if let Err(err) = open_url_in_system_browser(url.as_str()) {
                            tracing::warn!(url = %url, error = %err, "拦截外部跳转并唤起系统默认浏览器失败");
                        }
                        return false;
                    }
                    is_trusted_desktop_window_url(url)
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            api_base_url,
            api_access_token,
            open_external_url,
            choose_project_folder
        ])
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

            // 托盘常驻入口（Windows 左键/双击直接唤出窗口、右键弹出菜单；macOS 顶部菜单栏托盘）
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
                .on_tray_icon_event(|tray, event| match event {
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                    | TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    } => {
                        show_main_window(tray.app_handle());
                    }
                    _ => {}
                });

            #[cfg(not(target_os = "macos"))]
            {
                tray_builder = tray_builder.show_menu_on_left_click(false);
            }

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
        // 按用户配置决定关闭窗口时的行为：默认最小化到系统托盘保持后台运行，不杀掉渠道长连接；关闭该选项则直接退出应用
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let close_to_tray = window
                    .app_handle()
                    .state::<AppState>()
                    .store
                    .load_settings()
                    .close_to_tray;
                if close_to_tray {
                    let _ = window.hide();
                    api.prevent_close();
                } else {
                    window.app_handle().exit(0);
                }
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

    #[test]
    fn external_url_validator_enforces_http_https_whitelist_and_navigation_boundary() {
        // 合法 http/https 外链放行
        for ok in [
            "https://github.com/example/repo?tab=readme&x=1#top",
            "http://example.com/docs",
            "http://127.0.0.1:18766/dashboard",
        ] {
            assert!(
                validate_external_http_url(ok).is_ok(),
                "valid external URL should pass: {ok}"
            );
        }

        // 危险协议、内嵌凭证与控制字符一律拦截
        for bad in [
            "",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "ftp://example.com/a.zip",
            "tauri://localhost/index.html",
            "https://user:pass@example.com/secret",
            "https://example.com/a\ncmd",
            "https://example.com/a\\b",
        ] {
            assert!(
                validate_external_http_url(bad).is_err(),
                "unsafe URL must be rejected: {bad}"
            );
        }

        // 导航边界：Haro 自身窗口/端口不拦截，外部链接和其他本地端口交由系统浏览器打开
        for internal in [
            "tauri://localhost/index.html",
            "http://tauri.localhost/index.html",
            "http://127.0.0.1:8787/",
            "http://localhost:8787/api/messages/image?msg_uid=1",
        ] {
            let parsed = tauri::Url::parse(internal).unwrap();
            assert!(
                !should_open_navigation_externally(&parsed, 8787),
                "internal route must stay in app: {internal}"
            );
        }
        for external in [
            "https://www.kookapp.cn/",
            "https://github.com/",
            "http://127.0.0.1:18766/",
            "http://localhost:3000/preview",
        ] {
            let parsed = tauri::Url::parse(external).unwrap();
            assert!(
                should_open_navigation_externally(&parsed, 8787),
                "external route must open in system browser: {external}"
            );
        }
    }

    #[test]
    fn crash_log_helper_creates_parent_and_appends_entries() {
        let dir = std::env::temp_dir().join(format!(
            "haro-crash-log-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        let log_file = dir.join("logs").join("crash.log");
        append_crash_log_entry(&log_file, "line-1\n").unwrap();
        append_crash_log_entry(&log_file, "line-2\n").unwrap();
        let content = std::fs::read_to_string(&log_file).unwrap();
        assert_eq!(content, "line-1\nline-2\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_job_object_struct_and_creation_succeed() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            std::mem::size_of::<windows_job::JobObjectExtendedLimitInformation>(),
            144
        );
        let job = windows_job::create_kill_on_close_job()
            .expect("SetInformationJobObject(KILL_ON_JOB_CLOSE) must succeed");
        drop(job);
    }
}
