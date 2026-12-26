use anyhow::Result;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const LOCK_FILE_NAME: &str = "haro.lock";
const SOCK_FILE_NAME: &str = "haro.sock";
const RESP_OK: &str = "OK";
const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(3);
const PROBE_TIMEOUT: Duration = Duration::from_millis(600);
const IPC_IO_TIMEOUT: Duration = Duration::from_millis(1500);
const POLL_STEP: Duration = Duration::from_millis(40);
const MAX_IPC_REQUEST_BYTES: usize = 128;

pub type ActivateCallback = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct ActivateState {
    callback: Option<ActivateCallback>,
    pending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateAction {
    /// 已有实例运行中时，发送唤起指令使其主窗口回到前台，然后自身干净退出。
    Activate,
    /// 已有实例运行中时，仅确认其存活并静默退出（供后台 sidecar 防重复拉起使用）。
    SilentExit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// 已有实例持锁且本地 IPC 通道响应正常。
    RunningResponsive,
    /// 未检测到运行中的实例。
    NotRunning,
    /// 锁文件被占用，但本地 IPC 通道暂未响应。
    LockedUnresponsive,
}

pub enum AcquireOutcome {
    Primary(SingleInstanceGuard),
    DelegatedToExisting,
}

pub use imp::SingleInstanceGuard;

pub fn lock_and_socket_paths(runtime_dir: &Path) -> (PathBuf, PathBuf) {
    #[cfg(unix)]
    {
        (
            runtime_dir.join(LOCK_FILE_NAME),
            wecom_core::effective_unix_socket_path(runtime_dir, SOCK_FILE_NAME),
        )
    }
    #[cfg(not(unix))]
    {
        (
            runtime_dir.join(LOCK_FILE_NAME),
            runtime_dir.join(SOCK_FILE_NAME),
        )
    }
}

/// 以默认数据目录检查并抢占主实例锁；若已有实例运行中，则按 `action` 通知或静默退出。
pub fn acquire_or_activate(data_dir: &Path, action: DuplicateAction) -> Result<AcquireOutcome> {
    let (lock_path, sock_path) = lock_and_socket_paths(data_dir);
    acquire_or_activate_paths(&lock_path, &sock_path, action, DEFAULT_ACQUIRE_TIMEOUT)
}

/// 只读探测是否已有健康运行的 Haro 实例（不创建目录或锁文件、不弹窗口、不抢占状态）。
pub fn probe_running(data_dir: &Path) -> ProbeOutcome {
    let (lock_path, sock_path) = lock_and_socket_paths(data_dir);
    probe_running_paths(&lock_path, &sock_path, PROBE_TIMEOUT)
}

pub fn probe_running_paths(lock_path: &Path, sock_path: &Path, timeout: Duration) -> ProbeOutcome {
    imp::probe_running_paths(lock_path, sock_path, timeout)
}

pub fn acquire_or_activate_paths(
    lock_path: &Path,
    sock_path: &Path,
    action: DuplicateAction,
    wait_timeout: Duration,
) -> Result<AcquireOutcome> {
    imp::acquire_or_activate_paths(lock_path, sock_path, action, wait_timeout)
}

#[cfg(unix)]
mod imp {
    use super::*;
    use anyhow::{bail, Context};
    use std::fs::{self, File, OpenOptions};
    use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use std::thread::{self, JoinHandle};
    use std::time::Instant;

    const CMD_ACTIVATE: &[u8] = b"ACTIVATE\n";
    const CMD_PING: &[u8] = b"PING\n";
    /// macOS `sockaddr_un.sun_path` 上限为 104 字节（含末尾 NUL，有效路径上限 103 字节）。
    const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;

    /// 主实例生命周期守卫：持有内核级 `flock` 独占锁、唤醒管道与本地 Unix Domain Socket 激活监听。
    pub struct SingleInstanceGuard {
        _lock_file: File,
        sock_path: PathBuf,
        shutdown: Arc<AtomicBool>,
        wake_write: Option<OwnedFd>,
        ipc_thread: Option<JoinHandle<()>>,
        activate_state: Arc<Mutex<ActivateState>>,
        cleaned: bool,
    }

    impl SingleInstanceGuard {
        /// 注册收到重复启动激活请求时执行的回调（例如把主窗口拉到前台）；若注册前已收到激活请求则在同一锁下补触发一次。
        pub fn set_activate_callback<F>(&self, cb: F)
        where
            F: Fn() + Send + Sync + 'static,
        {
            let cb_arc: ActivateCallback = Arc::new(cb);
            let should_replay = {
                let mut state = self.activate_state.lock().unwrap();
                state.callback = Some(cb_arc.clone());
                std::mem::take(&mut state.pending)
            };
            if should_replay {
                cb_arc();
            }
        }

        /// 主动停止本地 IPC 监听并移除 socket 文件（锁随 `Drop` 或进程退出自动释放）。
        pub fn cleanup(&mut self) {
            if self.cleaned {
                return;
            }
            self.cleaned = true;
            self.shutdown.store(true, Ordering::Release);
            if let Some(ref wake_fd) = self.wake_write {
                let byte = [1u8; 1];
                let _ = unsafe { libc::write(wake_fd.as_raw_fd(), byte.as_ptr().cast(), 1) };
            }
            if let Some(handle) = self.ipc_thread.take() {
                let _ = handle.join();
            }
            self.wake_write = None;
            remove_socket_if_exists(&self.sock_path);
        }
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            self.cleanup();
        }
    }

    pub fn probe_running_paths(
        lock_path: &Path,
        sock_path: &Path,
        timeout: Duration,
    ) -> ProbeOutcome {
        if !lock_path.exists() {
            return ProbeOutcome::NotRunning;
        }
        let Ok(file) = OpenOptions::new().read(true).open(lock_path) else {
            return ProbeOutcome::NotRunning;
        };
        match try_flock(&file, libc::LOCK_SH) {
            Ok(true) => {
                drop(file);
                ProbeOutcome::NotRunning
            }
            Ok(false) => {
                let deadline = Instant::now() + timeout;
                loop {
                    if matches!(send_ipc_command(sock_path, CMD_PING), Ok(true)) {
                        return ProbeOutcome::RunningResponsive;
                    }
                    if matches!(try_flock(&file, libc::LOCK_SH), Ok(true)) {
                        drop(file);
                        return ProbeOutcome::NotRunning;
                    }
                    if Instant::now() >= deadline {
                        return ProbeOutcome::LockedUnresponsive;
                    }
                    thread::sleep(POLL_STEP);
                }
            }
            Err(_) => ProbeOutcome::NotRunning,
        }
    }

    pub fn acquire_or_activate_paths(
        lock_path: &Path,
        sock_path: &Path,
        action: DuplicateAction,
        wait_timeout: Duration,
    ) -> Result<AcquireOutcome> {
        let sock_len = sock_path.as_os_str().as_bytes().len();
        if sock_len > MAX_UNIX_SOCKET_PATH_BYTES {
            bail!(
                "单实例 IPC socket 路径长度（{sock_len} 字节）超过系统上限 {MAX_UNIX_SOCKET_PATH_BYTES} 字节: {}",
                sock_path.display()
            );
        }

        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建锁目录失败: {}", parent.display()))?;
        }
        if let Some(parent) = sock_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建 IPC 目录失败: {}", parent.display()))?;
        }

        let deadline = Instant::now() + wait_timeout;
        loop {
            let mut lock_file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(lock_path)
                .with_context(|| format!("打开单实例锁文件失败: {}", lock_path.display()))?;

            if try_flock(&lock_file, libc::LOCK_EX)? {
                let _ = lock_file.set_len(0);
                let _ = lock_file.seek(SeekFrom::Start(0));
                let _ = writeln!(lock_file, "{}", std::process::id());
                let _ = lock_file.flush();

                remove_socket_if_exists(sock_path);
                let listener = UnixListener::bind(sock_path)
                    .with_context(|| format!("绑定单实例激活通道失败: {}", sock_path.display()))?;
                let _ = fs::set_permissions(sock_path, fs::Permissions::from_mode(0o600));
                listener
                    .set_nonblocking(true)
                    .context("设置单实例 IPC 监听套接字非阻塞模式失败")?;

                let (wake_read, wake_write) = create_wakeup_pipe()?;
                let shutdown = Arc::new(AtomicBool::new(false));
                let activate_state = Arc::new(Mutex::new(ActivateState::default()));

                let thread_shutdown = shutdown.clone();
                let thread_state = activate_state.clone();
                let ipc_thread = thread::Builder::new()
                    .name("haro-single-instance-ipc".into())
                    .spawn(move || {
                        serve_ipc_loop(listener, wake_read, thread_shutdown, thread_state);
                    })
                    .context("启动单实例激活监听线程失败")?;

                return Ok(AcquireOutcome::Primary(SingleInstanceGuard {
                    _lock_file: lock_file,
                    sock_path: sock_path.to_path_buf(),
                    shutdown,
                    wake_write: Some(wake_write),
                    ipc_thread: Some(ipc_thread),
                    activate_state,
                    cleaned: false,
                }));
            }

            drop(lock_file);

            let cmd = match action {
                DuplicateAction::Activate => CMD_ACTIVATE,
                DuplicateAction::SilentExit => CMD_PING,
            };
            if let Ok(true) = send_ipc_command(sock_path, cmd) {
                return Ok(AcquireOutcome::DelegatedToExisting);
            }

            if Instant::now() >= deadline {
                bail!(
                    "已有另一个 Haro 实例持锁（{}），但本地激活通道（{}）未在预期时间内响应，已中止重复启动",
                    lock_path.display(),
                    sock_path.display()
                );
            }
            thread::sleep(POLL_STEP);
        }
    }

    fn create_wakeup_pipe() -> Result<(OwnedFd, OwnedFd)> {
        let mut fds = [-1 as libc::c_int; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error()).context("创建单实例退出唤醒管道失败");
        }
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        for fd in [read_fd.as_raw_fd(), write_fd.as_raw_fd()] {
            unsafe {
                let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                let flags = libc::fcntl(fd, libc::F_GETFL);
                if flags >= 0 {
                    let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
            }
        }
        Ok((read_fd, write_fd))
    }

    fn serve_ipc_loop(
        listener: UnixListener,
        wake_read: OwnedFd,
        shutdown: Arc<AtomicBool>,
        activate_state: Arc<Mutex<ActivateState>>,
    ) {
        let listener_fd = listener.as_raw_fd();
        let wake_fd = wake_read.as_raw_fd();

        loop {
            if shutdown.load(Ordering::Acquire) {
                break;
            }

            let mut poll_fds = [
                libc::pollfd {
                    fd: listener_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wake_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];

            let rc =
                unsafe { libc::poll(poll_fds.as_mut_ptr(), poll_fds.len() as libc::nfds_t, -1) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if shutdown.load(Ordering::Acquire) || (poll_fds[1].revents & libc::POLLIN) != 0 {
                break;
            }

            loop {
                if shutdown.load(Ordering::Acquire) {
                    return;
                }
                match listener.accept() {
                    Ok((stream, _)) => {
                        handle_ipc_client(stream, &activate_state);
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => return,
                }
            }
        }
    }

    fn handle_ipc_client(mut stream: UnixStream, activate_state: &Arc<Mutex<ActivateState>>) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

        if !is_same_user_peer(&stream) {
            let _ = stream.write_all(b"ERR\n");
            let _ = stream.flush();
            return;
        }

        let Some(cmd) = read_ipc_line(&mut stream) else {
            return;
        };

        match cmd.as_str() {
            "ACTIVATE" => {
                let cb_opt = {
                    let mut state = activate_state.lock().unwrap();
                    if let Some(ref cb) = state.callback {
                        Some(cb.clone())
                    } else {
                        state.pending = true;
                        None
                    }
                };
                if let Some(cb) = cb_opt {
                    cb();
                }
                let _ = stream.write_all(b"OK\n");
            }
            "PING" => {
                let _ = stream.write_all(b"OK\n");
            }
            _ => {
                let _ = stream.write_all(b"ERR\n");
            }
        }
        let _ = stream.flush();
    }

    fn read_ipc_line(stream: &mut UnixStream) -> Option<String> {
        let mut buf = [0u8; MAX_IPC_REQUEST_BYTES];
        let mut len = 0usize;
        while len < buf.len() {
            match stream.read(&mut buf[len..]) {
                Ok(0) => break,
                Ok(n) => {
                    len += n;
                    if buf[..len].contains(&b'\n') {
                        break;
                    }
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
        if len == 0 {
            return None;
        }
        let text = String::from_utf8_lossy(&buf[..len]);
        Some(text.lines().next().unwrap_or("").trim().to_string())
    }

    fn is_same_user_peer(stream: &UnixStream) -> bool {
        let mut euid: libc::uid_t = 0;
        let mut egid: libc::gid_t = 0;
        let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) };
        if rc != 0 {
            return false;
        }
        euid == unsafe { libc::geteuid() }
    }

    fn send_ipc_command(sock_path: &Path, cmd: &[u8]) -> Result<bool> {
        let mut stream = UnixStream::connect(sock_path)?;
        stream.set_read_timeout(Some(IPC_IO_TIMEOUT))?;
        stream.set_write_timeout(Some(IPC_IO_TIMEOUT))?;
        stream.write_all(cmd)?;
        stream.flush()?;

        let mut resp = [0u8; 32];
        let mut len = 0usize;
        while len < resp.len() {
            match stream.read(&mut resp[len..]) {
                Ok(0) => break,
                Ok(n) => {
                    len += n;
                    if resp[..len].contains(&b'\n') {
                        break;
                    }
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            }
        }
        if len == 0 {
            return Ok(false);
        }
        Ok(String::from_utf8_lossy(&resp[..len]).trim() == RESP_OK)
    }

    fn remove_socket_if_exists(sock_path: &Path) {
        if fs::symlink_metadata(sock_path).is_ok() {
            let _ = fs::remove_file(sock_path);
        }
    }

    fn try_flock(file: &File, operation: libc::c_int) -> Result<bool> {
        let rc = unsafe { libc::flock(file.as_raw_fd(), operation | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        let raw = err.raw_os_error();
        if err.kind() == ErrorKind::WouldBlock
            || raw == Some(libc::EWOULDBLOCK)
            || raw == Some(libc::EAGAIN)
        {
            return Ok(false);
        }
        Err(err).context("调用 flock 获取单实例锁状态失败")
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use anyhow::{bail, Context};
    use std::fs::{self, File, OpenOptions};
    use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use std::thread::{self, JoinHandle};
    use std::time::Instant;

    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;

    /// Windows 主实例生命周期守卫：持有内核级独占写句柄（进程退出或崩溃自动释放）与本地随机端口激活监听。
    pub struct SingleInstanceGuard {
        _lock_file: File,
        sock_path: PathBuf,
        ipc_port: u16,
        shutdown: Arc<AtomicBool>,
        ipc_thread: Option<JoinHandle<()>>,
        activate_state: Arc<Mutex<ActivateState>>,
        cleaned: bool,
    }

    impl SingleInstanceGuard {
        pub fn set_activate_callback<F>(&self, cb: F)
        where
            F: Fn() + Send + Sync + 'static,
        {
            let cb_arc: ActivateCallback = Arc::new(cb);
            let should_replay = {
                let mut state = self.activate_state.lock().unwrap();
                state.callback = Some(cb_arc.clone());
                std::mem::take(&mut state.pending)
            };
            if should_replay {
                cb_arc();
            }
        }

        pub fn cleanup(&mut self) {
            if self.cleaned {
                return;
            }
            self.cleaned = true;
            self.shutdown.store(true, Ordering::Release);
            let addr = SocketAddr::from(([127, 0, 0, 1], self.ipc_port));
            let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(200));
            if let Some(handle) = self.ipc_thread.take() {
                let _ = handle.join();
            }
            remove_file_if_exists(&self.sock_path);
        }
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            self.cleanup();
        }
    }

    fn is_lock_busy_error(err: &std::io::Error) -> bool {
        matches!(
            err.raw_os_error(),
            Some(ERROR_SHARING_VIOLATION) | Some(ERROR_LOCK_VIOLATION)
        ) || err.kind() == ErrorKind::PermissionDenied
    }

    fn try_open_exclusive_lock(lock_path: &Path, create: bool) -> Result<Option<File>> {
        let mut opts = OpenOptions::new();
        opts.read(true)
            .write(true)
            .create(create)
            .truncate(false)
            .share_mode(FILE_SHARE_READ);
        match opts.open(lock_path) {
            Ok(file) => Ok(Some(file)),
            Err(err) if is_lock_busy_error(&err) => Ok(None),
            Err(err) if !create && err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err).with_context(|| format!("打开单实例锁文件失败: {}", lock_path.display())),
        }
    }

    pub fn probe_running_paths(
        lock_path: &Path,
        sock_path: &Path,
        timeout: Duration,
    ) -> ProbeOutcome {
        if !lock_path.exists() {
            return ProbeOutcome::NotRunning;
        }
        match try_open_exclusive_lock(lock_path, false) {
            Ok(Some(file)) => {
                drop(file);
                ProbeOutcome::NotRunning
            }
            Ok(None) => {
                if !lock_path.exists() {
                    return ProbeOutcome::NotRunning;
                }
                let deadline = Instant::now() + timeout;
                loop {
                    if matches!(send_ipc_command(sock_path, "PING"), Ok(true)) {
                        return ProbeOutcome::RunningResponsive;
                    }
                    if matches!(try_open_exclusive_lock(lock_path, false), Ok(Some(_)))
                        || !lock_path.exists()
                    {
                        return ProbeOutcome::NotRunning;
                    }
                    if Instant::now() >= deadline {
                        return ProbeOutcome::LockedUnresponsive;
                    }
                    thread::sleep(POLL_STEP);
                }
            }
            Err(_) => ProbeOutcome::NotRunning,
        }
    }

    pub fn acquire_or_activate_paths(
        lock_path: &Path,
        sock_path: &Path,
        action: DuplicateAction,
        wait_timeout: Duration,
    ) -> Result<AcquireOutcome> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建锁目录失败: {}", parent.display()))?;
        }
        if let Some(parent) = sock_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建 IPC 目录失败: {}", parent.display()))?;
        }

        let deadline = Instant::now() + wait_timeout;
        loop {
            if let Some(mut lock_file) = try_open_exclusive_lock(lock_path, true)? {
                let _ = lock_file.set_len(0);
                let _ = lock_file.seek(SeekFrom::Start(0));
                let _ = writeln!(lock_file, "{}", std::process::id());
                let _ = lock_file.flush();

                let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
                    .context("绑定 Windows 单实例本地激活端口失败")?;
                let ipc_port = listener.local_addr()?.port();
                let secret = uuid::Uuid::new_v4().simple().to_string();

                remove_file_if_exists(sock_path);
                let endpoint_body = format!("{ipc_port}\n{secret}\n");
                wecom_core::write_atomic_file(sock_path, endpoint_body.as_bytes(), true)
                    .with_context(|| format!("写入单实例激活端点失败: {}", sock_path.display()))?;

                let shutdown = Arc::new(AtomicBool::new(false));
                let activate_state = Arc::new(Mutex::new(ActivateState::default()));

                let thread_shutdown = shutdown.clone();
                let thread_state = activate_state.clone();
                let ipc_thread = thread::Builder::new()
                    .name("haro-single-instance-ipc".into())
                    .spawn(move || {
                        serve_ipc_loop(listener, secret, thread_shutdown, thread_state);
                    })
                    .context("启动单实例激活监听线程失败")?;

                return Ok(AcquireOutcome::Primary(SingleInstanceGuard {
                    _lock_file: lock_file,
                    sock_path: sock_path.to_path_buf(),
                    ipc_port,
                    shutdown,
                    ipc_thread: Some(ipc_thread),
                    activate_state,
                    cleaned: false,
                }));
            }

            let cmd = match action {
                DuplicateAction::Activate => "ACTIVATE",
                DuplicateAction::SilentExit => "PING",
            };
            if let Ok(true) = send_ipc_command(sock_path, cmd) {
                return Ok(AcquireOutcome::DelegatedToExisting);
            }

            if Instant::now() >= deadline {
                bail!(
                    "已有另一个 Haro 实例持锁（{}），但本地激活通道（{}）未在预期时间内响应，已中止重复启动",
                    lock_path.display(),
                    sock_path.display()
                );
            }
            thread::sleep(POLL_STEP);
        }
    }

    fn serve_ipc_loop(
        listener: TcpListener,
        expected_secret: String,
        shutdown: Arc<AtomicBool>,
        activate_state: Arc<Mutex<ActivateState>>,
    ) {
        for incoming in listener.incoming() {
            if shutdown.load(Ordering::Acquire) {
                break;
            }
            match incoming {
                Ok(stream) => {
                    if shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    handle_ipc_client(stream, &expected_secret, &activate_state);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }

    fn handle_ipc_client(
        mut stream: TcpStream,
        expected_secret: &str,
        activate_state: &Arc<Mutex<ActivateState>>,
    ) {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

        let Some(line) = read_ipc_line(&mut stream) else {
            return;
        };
        let mut parts = line.split_whitespace();
        let Some(token) = parts.next() else {
            return;
        };
        let Some(cmd) = parts.next() else {
            return;
        };
        if token != expected_secret {
            let _ = stream.write_all(b"ERR\n");
            let _ = stream.flush();
            return;
        }

        match cmd {
            "ACTIVATE" => {
                let cb_opt = {
                    let mut state = activate_state.lock().unwrap();
                    if let Some(ref cb) = state.callback {
                        Some(cb.clone())
                    } else {
                        state.pending = true;
                        None
                    }
                };
                if let Some(cb) = cb_opt {
                    cb();
                }
                let _ = stream.write_all(b"OK\n");
            }
            "PING" => {
                let _ = stream.write_all(b"OK\n");
            }
            _ => {
                let _ = stream.write_all(b"ERR\n");
            }
        }
        let _ = stream.flush();
    }

    fn read_ipc_line(stream: &mut TcpStream) -> Option<String> {
        let mut buf = [0u8; MAX_IPC_REQUEST_BYTES];
        let mut len = 0usize;
        while len < buf.len() {
            match stream.read(&mut buf[len..]) {
                Ok(0) => break,
                Ok(n) => {
                    len += n;
                    if buf[..len].contains(&b'\n') {
                        break;
                    }
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
        if len == 0 {
            return None;
        }
        let text = String::from_utf8_lossy(&buf[..len]);
        Some(text.lines().next().unwrap_or("").trim().to_string())
    }

    fn read_endpoint(sock_path: &Path) -> Option<(u16, String)> {
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(sock_path)
            .ok()?;
        let mut raw = String::new();
        file.read_to_string(&mut raw).ok()?;
        let mut lines = raw.lines();
        let port: u16 = lines.next()?.trim().parse().ok()?;
        let secret = lines.next()?.trim().to_string();
        if secret.is_empty() {
            return None;
        }
        Some((port, secret))
    }

    fn send_ipc_command(sock_path: &Path, cmd: &str) -> Result<bool> {
        let Some((port, secret)) = read_endpoint(sock_path) else {
            return Ok(false);
        };
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let mut stream = TcpStream::connect_timeout(&addr, IPC_IO_TIMEOUT)?;
        stream.set_read_timeout(Some(IPC_IO_TIMEOUT))?;
        stream.set_write_timeout(Some(IPC_IO_TIMEOUT))?;
        let payload = format!("{secret} {cmd}\n");
        stream.write_all(payload.as_bytes())?;
        stream.flush()?;

        let mut resp = [0u8; 32];
        let mut len = 0usize;
        while len < resp.len() {
            match stream.read(&mut resp[len..]) {
                Ok(0) => break,
                Ok(n) => {
                    len += n;
                    if resp[..len].contains(&b'\n') {
                        break;
                    }
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            }
        }
        if len == 0 {
            return Ok(false);
        }
        Ok(String::from_utf8_lossy(&resp[..len]).trim() == RESP_OK)
    }

    fn remove_file_if_exists(path: &Path) {
        if fs::symlink_metadata(path).is_ok() {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrd};
    use std::sync::Mutex;
    use std::thread;
    use std::time::Instant;

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn short_temp_dir(tag: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, AtomicOrd::Relaxed);
        #[cfg(unix)]
        let dir = PathBuf::from(format!("/tmp/hsi-{}-{tag}-{seq}", std::process::id()));
        #[cfg(not(unix))]
        let dir = std::env::temp_dir().join(format!("hsi-{}-{tag}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn duplicate_launch_activates_primary_and_silent_exit_does_not_pop_window() {
        let dir = short_temp_dir("dup");
        let (lock_path, sock_path) = lock_and_socket_paths(&dir);

        let AcquireOutcome::Primary(mut guard) = acquire_or_activate_paths(
            &lock_path,
            &sock_path,
            DuplicateAction::Activate,
            Duration::from_secs(2),
        )
        .unwrap() else {
            panic!("first acquire must become primary");
        };

        let activated = Arc::new(AtomicUsize::new(0));
        let activated_ref = activated.clone();
        guard.set_activate_callback(move || {
            activated_ref.fetch_add(1, AtomicOrd::SeqCst);
        });

        assert_eq!(
            probe_running_paths(&lock_path, &sock_path, Duration::from_millis(500)),
            ProbeOutcome::RunningResponsive
        );

        let second = acquire_or_activate_paths(
            &lock_path,
            &sock_path,
            DuplicateAction::Activate,
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(matches!(second, AcquireOutcome::DelegatedToExisting));
        assert_eq!(activated.load(AtomicOrd::SeqCst), 1);

        let third = acquire_or_activate_paths(
            &lock_path,
            &sock_path,
            DuplicateAction::SilentExit,
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(matches!(third, AcquireOutcome::DelegatedToExisting));
        assert_eq!(activated.load(AtomicOrd::SeqCst), 1);

        guard.cleanup();
        drop(guard);

        assert_eq!(
            probe_running_paths(&lock_path, &sock_path, Duration::from_millis(200)),
            ProbeOutcome::NotRunning
        );

        let next = acquire_or_activate_paths(
            &lock_path,
            &sock_path,
            DuplicateAction::Activate,
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(matches!(next, AcquireOutcome::Primary(_)));

        drop(next);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn early_activate_before_callback_registration_is_replayed_and_stale_socket_recovers() {
        let dir = short_temp_dir("stale");
        let (lock_path, sock_path) = lock_and_socket_paths(&dir);

        fs::write(&sock_path, b"stale").unwrap();
        fs::write(&lock_path, b"999999\n").unwrap();

        let AcquireOutcome::Primary(guard) = acquire_or_activate_paths(
            &lock_path,
            &sock_path,
            DuplicateAction::Activate,
            Duration::from_secs(2),
        )
        .unwrap() else {
            panic!("must recover stale lock and socket");
        };

        let early = acquire_or_activate_paths(
            &lock_path,
            &sock_path,
            DuplicateAction::Activate,
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(matches!(early, AcquireOutcome::DelegatedToExisting));

        let replayed = Arc::new(AtomicUsize::new(0));
        let replayed_ref = replayed.clone();
        guard.set_activate_callback(move || {
            replayed_ref.fetch_add(1, AtomicOrd::SeqCst);
        });
        assert_eq!(replayed.load(AtomicOrd::SeqCst), 1);

        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_completes_even_if_socket_file_was_deleted_externally() {
        let dir = short_temp_dir("nosock");
        let (lock_path, sock_path) = lock_and_socket_paths(&dir);

        let AcquireOutcome::Primary(mut guard) = acquire_or_activate_paths(
            &lock_path,
            &sock_path,
            DuplicateAction::Activate,
            Duration::from_secs(2),
        )
        .unwrap() else {
            panic!("first acquire must become primary");
        };

        fs::remove_file(&sock_path).unwrap();
        let start = Instant::now();
        guard.cleanup();
        assert!(start.elapsed() < Duration::from_secs(1));
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_start_race_allows_exactly_one_primary_instance() {
        let dir = short_temp_dir("race");
        let (lock_path, sock_path) = lock_and_socket_paths(&dir);

        let barrier = Arc::new(std::sync::Barrier::new(6));
        let primaries = Arc::new(AtomicUsize::new(0));
        let delegated = Arc::new(AtomicUsize::new(0));
        let hold_guard = Arc::new(Mutex::new(None::<SingleInstanceGuard>));

        let mut handles = Vec::new();
        for _ in 0..6 {
            let b = barrier.clone();
            let lp = lock_path.clone();
            let sp = sock_path.clone();
            let p_cnt = primaries.clone();
            let d_cnt = delegated.clone();
            let slot = hold_guard.clone();
            handles.push(thread::spawn(move || {
                b.wait();
                match acquire_or_activate_paths(
                    &lp,
                    &sp,
                    DuplicateAction::Activate,
                    Duration::from_secs(3),
                )
                .unwrap()
                {
                    AcquireOutcome::Primary(g) => {
                        p_cnt.fetch_add(1, AtomicOrd::SeqCst);
                        *slot.lock().unwrap() = Some(g);
                    }
                    AcquireOutcome::DelegatedToExisting => {
                        d_cnt.fetch_add(1, AtomicOrd::SeqCst);
                    }
                }
            }));
        }

        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(primaries.load(AtomicOrd::SeqCst), 1);
        assert_eq!(delegated.load(AtomicOrd::SeqCst), 5);

        drop(hold_guard.lock().unwrap().take());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn waits_for_exiting_primary_and_takes_over_lock() {
        let dir = short_temp_dir("handoff");
        let (lock_path, sock_path) = lock_and_socket_paths(&dir);

        let AcquireOutcome::Primary(mut guard) = acquire_or_activate_paths(
            &lock_path,
            &sock_path,
            DuplicateAction::Activate,
            Duration::from_secs(2),
        )
        .unwrap() else {
            panic!("initial acquire must succeed");
        };

        guard.cleanup();
        let stopper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            drop(guard);
        });

        let takeover = acquire_or_activate_paths(
            &lock_path,
            &sock_path,
            DuplicateAction::Activate,
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(matches!(takeover, AcquireOutcome::Primary(_)));

        stopper.join().unwrap();
        drop(takeover);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn probe_running_detects_primary_exit_during_probe_window() {
        let dir = short_temp_dir("probe_exit");
        let (lock_path, sock_path) = lock_and_socket_paths(&dir);

        let AcquireOutcome::Primary(mut guard) = acquire_or_activate_paths(
            &lock_path,
            &sock_path,
            DuplicateAction::Activate,
            Duration::from_secs(2),
        )
        .unwrap() else {
            panic!("initial acquire must succeed");
        };

        guard.cleanup();
        let stopper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            drop(guard);
        });

        let start = Instant::now();
        let outcome = probe_running_paths(&lock_path, &sock_path, Duration::from_secs(2));
        assert_eq!(outcome, ProbeOutcome::NotRunning);
        assert!(start.elapsed() < Duration::from_millis(800));

        stopper.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
