use crate::WorkerPool;
#[cfg(target_os = "macos")]
use std::path::{Path, PathBuf};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc;
use haro_core::{EventBus, HarnessKind, Store};
use haro_harness::HarnessRegistry;

#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum WatchSignal {
    Full,
    Batch {
        active_recent: bool,
        session_ids: Vec<String>,
    },
}

#[derive(Debug, Default, Clone)]
struct ReconcileScope {
    full: bool,
    active_recent: bool,
    session_ids: HashSet<String>,
}

impl ReconcileScope {
    fn full() -> Self {
        Self {
            full: true,
            active_recent: false,
            session_ids: HashSet::new(),
        }
    }

    fn active_recent() -> Self {
        Self {
            full: false,
            active_recent: true,
            session_ids: HashSet::new(),
        }
    }

    fn merge(&mut self, signal: WatchSignal) {
        match signal {
            WatchSignal::Full => self.full = true,
            WatchSignal::Batch {
                active_recent,
                session_ids,
            } => {
                if active_recent {
                    self.active_recent = true;
                }
                for sid in session_ids {
                    self.session_ids.insert(sid);
                }
            }
        }
    }
}

#[cfg(any(test, target_os = "macos"))]
fn extract_known_session_id(path: &str, known: &HashSet<String>) -> Option<String> {
    let filename = path.rsplit('/').next().unwrap_or(path);
    if let Some(stem) = filename.strip_suffix(".pbtxt") {
        return known.get(stem).cloned();
    }
    let stem = filename
        .strip_suffix(".jsonl.zst")
        .or_else(|| filename.strip_suffix(".jsonl"))?;
    if let Some(id) = known.get(stem) {
        return Some(id.clone());
    }
    // Codex rollout 文件名形如 rollout-2026-12-11T00-00-00-<36字符UUID>.jsonl(.zst)，O(1) 截尾查 HashSet。
    // 使用 str::get 防御非 ASCII 文件名切片落在多字节字符中间导致跨 C FFI panic。
    if stem.len() > 36
        && let Some(suffix) = stem.get(stem.len() - 36..)
        && let Some(id) = known.get(suffix)
    {
        return Some(id.clone());
    }
    None
}

#[cfg(any(test, target_os = "macos"))]
fn classify_fsevent_paths<'a>(
    events: impl IntoIterator<Item = (&'a str, u32)>,
    known: &HashSet<String>,
) -> Option<WatchSignal> {
    let mut active_recent = false;
    let mut matched = HashSet::new();
    for (path, flag) in events {
        if flag & 0x27 != 0 {
            return Some(WatchSignal::Full);
        }
        if let Some(sid) = extract_known_session_id(path, known) {
            matched.insert(sid);
            continue;
        }
        if path.ends_with("/annotations")
            || path.ends_with("/archived_sessions")
            || path.ends_with("/sessions")
            || path.contains("state_5.sqlite")
        {
            active_recent = true;
        }
    }
    if !active_recent && matched.is_empty() {
        return None;
    }
    Some(WatchSignal::Batch {
        active_recent,
        session_ids: matched.into_iter().collect(),
    })
}

struct Inner {
    store: Arc<Store>,
    registry: HarnessRegistry,
    workers: WorkerPool,
    bus: EventBus,
    started: AtomicBool,
    last_front: AtomicI64,
    wake: tokio::sync::Notify,
    known: Arc<RwLock<HashSet<String>>>,
}
#[derive(Clone)]
pub struct ArchiveSyncService {
    inner: Arc<Inner>,
}
impl ArchiveSyncService {
    pub fn new(
        store: Arc<Store>,
        registry: HarnessRegistry,
        workers: WorkerPool,
        bus: EventBus,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                registry,
                workers,
                bus,
                started: AtomicBool::new(false),
                last_front: AtomicI64::new(0),
                wake: tokio::sync::Notify::new(),
                known: Arc::new(RwLock::new(HashSet::new())),
            }),
        }
    }
    pub fn wake(&self) {
        self.inner.wake.notify_one();
    }
    pub fn request_reconcile(&self) {
        let ts = chrono::Utc::now().timestamp_millis();
        let old = self.inner.last_front.load(Ordering::Relaxed);
        if ts - old >= 30_000
            && self
                .inner
                .last_front
                .compare_exchange(old, ts, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            self.wake();
        }
    }
    pub fn start(&self) {
        if self.inner.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let service = self.clone();
        tokio::spawn(async move {
            let (sender, receiver) = mpsc::channel(64);
            let watcher = native_watch::start(sender, service.inner.known.clone());
            if let Err(e) = &watcher {
                tracing::warn!("会话目录监听未就绪：{e}；启动和前台核对仍可用");
            }
            Self::run_loop(service, receiver).await;
        });
    }
    async fn run_loop(service: Self, mut receiver: mpsc::Receiver<WatchSignal>) {
        let mut watch_available = true;
        let mut events = service.inner.bus.subscribe();
        let mut retry_tick = tokio::time::interval(Duration::from_secs(1));
        retry_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        service.reconcile_full().await;
        loop {
            let has_pending = service.inner.store.has_pending_archives();
            let mut scope = ReconcileScope::default();
            tokio::select! {
                _=service.inner.wake.notified()=>{
                    scope.active_recent = true;
                },
                event=events.recv()=>{match event {
                    Ok(event) if event.event_type=="task_updated" && matches!(event.payload["status"].as_str(),Some("done"|"failed"|"cancelled"))=>{
                        scope.active_recent = true;
                    },
                    Ok(_)=>continue,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>{
                        scope.active_recent = true;
                    },
                    Err(_)=>break
                }},
                change=receiver.recv(),if watch_available=>{
                    let Some(first_sig) = change else {
                        watch_available=false;
                        continue;
                    };
                    scope.merge(first_sig);
                    let deadline=tokio::time::Instant::now()+Duration::from_secs(2);
                    loop{
                        tokio::select!{
                            _=tokio::time::sleep(Duration::from_millis(500))=>break,
                            _=tokio::time::sleep_until(deadline)=>break,
                            v=receiver.recv()=>{
                                match v {
                                    Some(sig) => scope.merge(sig),
                                    None => {
                                        watch_available = false;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                },
                _=retry_tick.tick(),if has_pending=>{
                    scope.active_recent = true;
                }
            }
            service.reconcile_with_scope(scope).await;
        }
    }

    pub async fn reconcile(&self) {
        self.reconcile_with_scope(ReconcileScope::active_recent())
            .await;
    }

    pub async fn reconcile_full(&self) {
        self.reconcile_with_scope(ReconcileScope::full()).await;
    }

    pub async fn reconcile_targeted(&self, session_ids: &[String]) {
        let scope = ReconcileScope {
            full: false,
            active_recent: false,
            session_ids: session_ids.iter().cloned().collect(),
        };
        self.reconcile_with_scope(scope).await;
    }

    async fn reconcile_with_scope(&self, scope: ReconcileScope) {
        if let Err(e) = self.inner.store.catalog_register_sessions() {
            tracing::warn!("会话登记失败：{e}");
            return;
        }
        match self.inner.store.known_engine_session_ids() {
            Ok(all_ids) => {
                *self.inner.known.write().unwrap() = all_ids.into_iter().collect();
            }
            Err(e) => {
                tracing::warn!("读取已知会话编号失败：{e}");
                return;
            }
        }
        let recent_cutoff_ms = if scope.active_recent {
            Some(chrono::Utc::now().timestamp_millis() - 24 * 60 * 60 * 1000)
        } else {
            None
        };
        let targeted_ids: Vec<String> = scope.session_ids.into_iter().collect();
        let sessions = match self.inner.store.engine_sessions_for_reconcile(
            scope.full,
            &targeted_ids,
            recent_cutoff_ms,
        ) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("按范围筛选已知会话失败：{e}");
                return;
            }
        };
        for s in &sessions {
            let Some(kind) = s["engine"].as_str().and_then(HarnessKind::from_str_opt) else {
                continue;
            };
            let Ok(engine) = self.inner.registry.get(kind) else {
                continue;
            };
            let uid = s["session_uid"].as_str().unwrap();
            let fact = match engine
                .archive_state(s["engine_session_id"].as_str().unwrap())
                .await
            {
                Ok(Some(true)) => "archived",
                Ok(Some(false)) => "active",
                Ok(None) => "unknown",
                Err(e) => {
                    tracing::debug!("会话状态待核对 {uid}: {e}");
                    "unknown"
                }
            };
            match self.inner.store.observe_session_archive(uid, fact) {
                Ok(true) => self.inner.bus.publish(
                    "engine_session_archive_updated",
                    &json!({"session_uid":uid,"changed_fields":["archive_state"]}),
                ),
                Ok(false) => {}
                Err(e) => tracing::warn!("记录会话状态失败：{e}"),
            }
        }
        let pending = match self.inner.store.pending_archive_operations() {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("读取归档同步任务失败：{e}");
                return;
            }
        };
        for op in pending {
            let Some(uid) = op["session_uid"].as_str() else {
                continue;
            };
            let Some(id) = op["event_id"].as_i64() else {
                continue;
            };
            let Some(expected) = op["expected_version"].as_i64() else {
                continue;
            };
            let Some(archived) = op["payload"]["archived"].as_bool() else {
                continue;
            };
            let target_state = if archived { "archived" } else { "active" };
            let result = async {
                let session = sessions
                    .iter()
                    .find(|s| s["session_uid"] == uid)
                    .cloned()
                    .or_else(|| self.inner.store.engine_session_by_uid(uid).ok().flatten())
                    .ok_or_else(|| anyhow::anyhow!("已知会话不存在"))?;
                let engine_name = session["engine"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("会话缺少引擎字段"))?;
                let engine = self.inner.registry.get(
                    HarnessKind::from_str_opt(engine_name)
                        .ok_or_else(|| anyhow::anyhow!("引擎不支持"))?,
                )?;
                let sid = session["engine_session_id"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("会话缺少客户端编号"))?;
                // Read first after restart: a successful command whose receipt was lost is not repeated.
                if engine.archive_state(sid).await? == Some(archived) {
                    let _ = self.inner.store.mark_hub_archive_applied(uid, target_state)?;
                    return Ok::<(), anyhow::Error>(());
                }
                anyhow::ensure!(
                    self.inner.store.archive_operation_allowed(uid, expected)?,
                    "任务或会话已变化，停止发送归档命令"
                );
                let active = self.inner.workers.active_task_ids();
                anyhow::ensure!(
                    !session["task_id"].as_str().is_some_and(|tid| {
                        active.iter().any(|a| a == tid)
                            || self.inner.store.get_task(tid).is_some_and(|t| {
                                matches!(
                                    t.status.as_str(),
                                    "queued" | "running" | "waiting_approval"
                                )
                            })
                    }),
                    "后台执行会话仍在使用"
                );
                anyhow::ensure!(
                    self.inner.store.archive_adapter_ready(engine_name),
                    "客户端双向归档尚未通过隔离实测，请先完成验证"
                );
                engine.set_archived(sid, archived).await?;
                anyhow::ensure!(
                    engine.archive_state(sid).await? == Some(archived),
                    "客户端未确认归档状态"
                );
                self.inner
                    .store
                    .mark_hub_archive_applied(uid, target_state)?;
                Ok(())
            }
            .await;
            let ok = result.is_ok();
            let err_msg = result.err().map(|e| e.to_string()).unwrap_or_default();
            if let Err(e) = self.inner.store.finish_archive_operation(id, ok, &err_msg) {
                tracing::warn!("写同步回执失败：{e}");
            } else if ok {
                self.inner.bus.publish(
                    "engine_session_archive_updated",
                    &json!({
                        "session_uid": uid,
                        "archive_state": target_state,
                        "status": "applied",
                        "changed_fields": ["archive_state"],
                    }),
                );
            } else {
                self.inner.bus.publish(
                    "engine_session_archive_updated",
                    &json!({
                        "session_uid": uid,
                        "status": "failed",
                        "error": err_msg,
                        "changed_fields": ["archive_sync"],
                    }),
                );
            }
        }
    }

    /// Probes client archive capabilities and optionally performs an isolated session round-trip test.
    pub async fn verify_adapter(
        &self,
        engine_name: &str,
        test_session_id: Option<&str>,
    ) -> anyhow::Result<Value> {
        let kind = HarnessKind::from_str_opt(engine_name).ok_or_else(|| anyhow::anyhow!("400:未注册的归档适配器"))?;
        let engine = self.inner.registry.get(kind)?;
        anyhow::ensure!(engine.capabilities().archive_sync, "400:该引擎尚不支持双向归档");
        let cap_note = match engine.verify_archive_capability().await {
            Ok(note) => note,
            Err(e) => {
                if self.inner.store.archive_adapter_status(engine_name).as_deref()
                    != Some("disabled")
                {
                    let _ = self.inner.store.set_archive_adapter_status(
                        engine_name,
                        "unverified",
                        &format!("探测未通过：{e}"),
                    );
                    self.inner.bus.publish(
                        "archive_adapter_status_updated",
                        &json!({"engine": engine_name, "status": "unverified"}),
                    );
                }
                return Err(e);
            }
        };

        let mut detail = cap_note;
        if let Some(raw_sid) = test_session_id.map(str::trim).filter(|s| !s.is_empty()) {
            let clean_sid = raw_sid
                .split_once(':')
                .map(|(_, rest)| rest)
                .unwrap_or(raw_sid);
            uuid::Uuid::parse_str(clean_sid)
                .map_err(|_| anyhow::anyhow!("400:测试会话编号必须是有效的 UUID"))?;
            let active_tasks = self.inner.workers.active_task_ids();
            if let Ok(known) = self.inner.store.known_engine_sessions() {
                for row in known {
                    if row["engine_session_id"].as_str() == Some(clean_sid) {
                        if row["role"].as_str() == Some("orchestrator") {
                            anyhow::bail!("409:禁止拿正在服务主人的总管会话做归档往返试验");
                        }
                        if row["task_id"].as_str().is_some_and(|tid| {
                            active_tasks.iter().any(|a| a == tid)
                                || self.inner.store.get_task(tid).is_some_and(|t| {
                                    matches!(
                                        t.status.as_str(),
                                        "queued" | "running" | "waiting_approval"
                                    )
                                })
                        }) {
                            anyhow::bail!("409:禁止拿活跃、排队或待审批的任务会话做归档往返试验");
                        }
                    }
                }
            }
            let orig = engine.archive_state(clean_sid).await?.unwrap_or(false);
            engine.set_archived(clean_sid, !orig).await?;
            anyhow::ensure!(
                engine.archive_state(clean_sid).await? == Some(!orig),
                "往返归档写入后客户端状态回读不一致"
            );
            engine.set_archived(clean_sid, orig).await?;
            anyhow::ensure!(
                engine.archive_state(clean_sid).await? == Some(orig),
                "往返恢复后客户端状态回读不一致"
            );
            detail = format!("{detail}（已完成隔离会话 {clean_sid} 双向写入、回读与还原核验）");
        }

        let meta = self
            .inner
            .store
            .set_archive_adapter_status(engine_name, "verified", &detail)?;
        self.inner.bus.publish(
            "archive_adapter_status_updated",
            &json!({"engine": engine_name, "status": "verified"}),
        );
        self.wake();
        Ok(meta)
    }

    /// Auto-verifies client adapters once at runtime startup if unset or still unverified (never overrides disabled).
    pub async fn auto_verify_adapters_if_unset(&self) {
        for engine_name in ["antigravity", "codex"] {
            let cur = self.inner.store.archive_adapter_status(engine_name);
            if matches!(cur.as_deref(), Some("verified") | Some("disabled")) {
                continue;
            }
            if let Err(first_err) = self.verify_adapter(engine_name, None).await {
                tracing::debug!("首次自动探测 {engine_name} 归档能力未通过: {first_err}");
                tokio::time::sleep(Duration::from_secs(3)).await;
                if let Err(retry_err) = self.verify_adapter(engine_name, None).await {
                    tracing::info!("客户端 {engine_name} 双向归档暂未就绪: {retry_err}");
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod native_watch {
    use super::*;
    use core_foundation_sys::{
        array::{CFArrayCreate, kCFTypeArrayCallBacks},
        base::{CFAllocatorRef, CFIndex, CFRelease, CFTypeRef},
        runloop::{CFRunLoopGetCurrent, CFRunLoopRunInMode, kCFRunLoopDefaultMode},
        string::{CFStringCreateWithCString, kCFStringEncodingUTF8},
    };
    use std::{
        ffi::{CStr, CString, c_void},
        ptr,
    };
    #[repr(C)]
    struct Context {
        version: CFIndex,
        info: *mut c_void,
        retain: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
        release: Option<unsafe extern "C" fn(*const c_void)>,
        description: Option<unsafe extern "C" fn(*const c_void) -> CFTypeRef>,
    }
    type Stream = *mut c_void;
    type Callback =
        unsafe extern "C" fn(Stream, *mut c_void, usize, *mut c_void, *const u32, *const u64);
    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn FSEventStreamCreate(
            allocator: CFAllocatorRef,
            callback: Callback,
            context: *mut Context,
            paths: core_foundation_sys::array::CFArrayRef,
            since: u64,
            latency: f64,
            flags: u32,
        ) -> Stream;
        fn FSEventStreamScheduleWithRunLoop(
            stream: Stream,
            runloop: core_foundation_sys::runloop::CFRunLoopRef,
            mode: core_foundation_sys::string::CFStringRef,
        );
        fn FSEventStreamStart(stream: Stream) -> u8;
        fn FSEventStreamStop(stream: Stream);
        fn FSEventStreamInvalidate(stream: Stream);
        fn FSEventStreamRelease(stream: Stream);
    }
    struct CallbackState {
        sender: mpsc::Sender<WatchSignal>,
        known: Arc<RwLock<HashSet<String>>>,
    }
    pub struct Guard(Arc<AtomicBool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    unsafe extern "C" fn callback(
        _: Stream,
        context: *mut c_void,
        count: usize,
        paths: *mut c_void,
        flags: *const u32,
        _: *const u64,
    ) {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: owned on the watcher thread, outlives the stream and its synchronous runloop callbacks.
            let state = unsafe { &*(context as *const CallbackState) };
            let names =
                unsafe { std::slice::from_raw_parts(paths as *const *const std::ffi::c_char, count) };
            let flags = unsafe { std::slice::from_raw_parts(flags, count) };
            let Ok(known) = state.known.read() else {
                return;
            };
            let events = names
                .iter()
                .zip(flags)
                .map(|(p, flag)| (unsafe { CStr::from_ptr(*p) }.to_string_lossy(), *flag))
                .collect::<Vec<_>>();
            if let Some(signal) = classify_fsevent_paths(
                events.iter().map(|(s, f)| (s.as_ref(), *f)),
                &known,
            ) {
                let _ = state.sender.try_send(signal);
            }
        }));
        if res.is_err() {
            tracing::error!("FSEvents 回调捕捉到意外 panic，已安全吞掉以保护进程不崩溃");
        }
    }
    pub fn start(
        sender: mpsc::Sender<WatchSignal>,
        known: Arc<RwLock<HashSet<String>>>,
    ) -> anyhow::Result<Guard> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("haro-archive-fsevents".into())
            .spawn(move || {
                let home = haro_core::host_home_dir().unwrap_or_default();
                let agy_dir = std::env::var_os("ANTIGRAVITY_APP_DATA_DIR")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".gemini/antigravity"));
                let codex_home = std::env::var_os("CODEX_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".codex"));
                let candidate_roots = vec![
                    agy_dir.join("annotations"),
                    codex_home.clone(),
                    codex_home.join("archived_sessions"),
                    codex_home.join("sessions"),
                ];
                let mut roots = Vec::new();
                for mut root in candidate_roots {
                    while !root.is_dir() {
                        if root == home || !root.pop() {
                            break;
                        }
                    }
                    if root.is_dir() && root != Path::new("/") && !roots.contains(&root) {
                        roots.push(root);
                    }
                }
                if roots.is_empty() {
                    let _ = ready_tx.send(Err("暂无可监听的客户端会话目录".to_string()));
                    return;
                }
                // SAFETY: CF objects are created/released on this thread; callbacks never access the database.
                unsafe {
                    let strings: Vec<_> = roots
                        .iter()
                        .filter_map(|p| CString::new(p.to_string_lossy().as_bytes()).ok())
                        .map(|s| {
                            CFStringCreateWithCString(
                                ptr::null(),
                                s.as_ptr(),
                                kCFStringEncodingUTF8,
                            )
                        })
                        .collect();
                    let values: Vec<*const c_void> =
                        strings.iter().map(|p| *p as *const c_void).collect();
                    let paths = CFArrayCreate(
                        ptr::null(),
                        values.as_ptr(),
                        values.len() as CFIndex,
                        &kCFTypeArrayCallBacks,
                    );
                    let mut data = Box::new(CallbackState { sender, known });
                    let mut context = Context {
                        version: 0,
                        info: (&mut *data as *mut CallbackState).cast(),
                        retain: None,
                        release: None,
                        description: None,
                    };
                    let stream = FSEventStreamCreate(
                        ptr::null(),
                        callback,
                        &mut context,
                        paths,
                        u64::MAX,
                        0.5,
                        0x10 | 0x04,
                    );
                    CFRelease(paths.cast());
                    for s in strings {
                        CFRelease(s.cast());
                    }
                    if stream.is_null() {
                        let _ = ready_tx.send(Err("无法创建系统目录监听".to_string()));
                        return;
                    }
                    FSEventStreamScheduleWithRunLoop(
                        stream,
                        CFRunLoopGetCurrent(),
                        kCFRunLoopDefaultMode,
                    );
                    if FSEventStreamStart(stream) == 0 {
                        FSEventStreamInvalidate(stream);
                        FSEventStreamRelease(stream);
                        let _ = ready_tx.send(Err("系统拒绝启动目录监听".to_string()));
                        return;
                    }
                    let _ = ready_tx.send(Ok(()));
                    while !thread_stop.load(Ordering::Relaxed) {
                        CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.5, 0);
                    }
                    FSEventStreamStop(stream);
                    FSEventStreamInvalidate(stream);
                    FSEventStreamRelease(stream);
                    drop(data);
                }
            })?;
        ready_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|e| anyhow::anyhow!(e))?
            .map_err(|e| anyhow::anyhow!(e))?;
        Ok(Guard(stop))
    }
}
#[cfg(not(target_os = "macos"))]
mod native_watch {
    use super::*;
    pub fn start(
        _: mpsc::Sender<WatchSignal>,
        _: Arc<RwLock<HashSet<String>>>,
    ) -> anyhow::Result<()> {
        anyhow::bail!("当前平台未启用 FSEvents；可在启动和打开看板时核对")
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use haro_harness::{Harness, TurnHooks, TurnRequest, TurnResult};
    struct Client {
        archived: Arc<AtomicBool>,
        seen: Arc<tokio::sync::Notify>,
    }
    #[async_trait]
    impl Harness for Client {
        fn capabilities(&self) -> haro_harness::HarnessCapabilities {
            haro_harness::HarnessCapabilities { archive_sync: true, ..Default::default() }
        }
        fn kind(&self) -> HarnessKind {
            HarnessKind::Codex
        }
        async fn probe(&self) -> haro_core::HarnessInfo {
            unreachable!()
        }
        async fn run_turn(&self, _: TurnRequest, _: TurnHooks) -> anyhow::Result<TurnResult> {
            unreachable!()
        }
        async fn archive_state(&self, _: &str) -> anyhow::Result<Option<bool>> {
            self.seen.notify_one();
            Ok(Some(self.archived.load(Ordering::Relaxed)))
        }
    }
    #[tokio::test]
    async fn failed_watcher_keeps_frontend_reconciliation_alive() {
        let root =
            std::env::temp_dir().join(format!("haro-watch-failure-{}", uuid::Uuid::new_v4()));
        let store = Arc::new(Store::open(&root.join("state.db")).unwrap());
        store
            .create_task(
                "one",
                "制作像素图标",
                "调查",
                "owner_only",
                HarnessKind::Codex,
                root.to_str().unwrap(),
                "dm:owner",
                "done",
                "",
            )
            .unwrap();
        store.update_task(
            "one",
            None,
            None,
            None,
            Some("codex:019af580-3324-7b6a-9da9-e48a0c319126"),
        );
        let memory = Arc::new(haro_core::MemoryStore::new(
            root.join("MEMORY.md"),
            root.join("skills"),
        ));
        let archived = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(tokio::sync::Notify::new());
        let mut registry = HarnessRegistry::with_defaults();
        registry.register(Arc::new(Client {
            archived: archived.clone(),
            seen: seen.clone(),
        }));
        let bus = EventBus::new(32);
        let workers = WorkerPool::new(store.clone(), memory, registry.clone(), bus.clone());
        let service = ArchiveSyncService::new(store.clone(), registry, workers, bus);
        let (sender, receiver) = mpsc::channel(1);
        drop(sender);
        let worker = tokio::spawn(SelfService::run_loop(service.clone(), receiver));
        seen.notified().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        archived.store(true, Ordering::Relaxed);
        service.wake();
        tokio::time::timeout(Duration::from_secs(1), async {
            while !store.get_task("one").unwrap().archived {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        worker.abort();
    }
    #[tokio::test]
    async fn verify_adapter_protects_active_sessions_and_unlocks_bidirectional_sync() {
        struct BidirectionalMockClient {
            archived: Arc<AtomicBool>,
        }
        #[async_trait]
        impl Harness for BidirectionalMockClient {
        fn capabilities(&self) -> haro_harness::HarnessCapabilities {
            haro_harness::HarnessCapabilities { archive_sync: true, ..Default::default() }
        }
            fn kind(&self) -> HarnessKind {
                HarnessKind::Antigravity
            }
            async fn probe(&self) -> haro_core::HarnessInfo {
                unreachable!()
            }
            async fn run_turn(&self, _: TurnRequest, _: TurnHooks) -> anyhow::Result<TurnResult> {
                unreachable!()
            }
            async fn archive_state(&self, _: &str) -> anyhow::Result<Option<bool>> {
                Ok(Some(self.archived.load(Ordering::Relaxed)))
            }
            async fn set_archived(&self, _: &str, value: bool) -> anyhow::Result<()> {
                self.archived.store(value, Ordering::Relaxed);
                Ok(())
            }
            async fn verify_archive_capability(&self) -> anyhow::Result<String> {
                Ok("mock antigravity capability ready".into())
            }
        }

        let root = std::env::temp_dir().join(format!("haro-verify-adapter-{}", uuid::Uuid::new_v4()));
        let store = Arc::new(Store::open(&root.join("state.db")).unwrap());
        let active_sid = "11111111-1111-4111-8111-111111111111";
        let test_sid = "22222222-2222-4222-8222-222222222222";
        store
            .create_task(
                "T-active",
                "活跃任务",
                "排查",
                "owner_only",
                HarnessKind::Antigravity,
                root.to_str().unwrap(),
                "dm:owner",
                "running",
                "",
            )
            .unwrap();
        store.update_task(
            "T-active",
            None,
            None,
            None,
            Some(&format!("agy:{active_sid}")),
        );
        store
            .ensure_session(
                "dm:owner",
                haro_core::ChatType::Dm,
                "owner",
                "主人",
                haro_core::TrustTier::Owner,
            )
            .unwrap();
        store.update_session(
            "dm:owner",
            None,
            None,
            Some(Some("agy:33333333-3333-4333-8333-333333333333")),
        );
        let queued_sid = "44444444-4444-4444-8444-444444444444";
        let approval_sid = "55555555-5555-4555-8555-555555555555";
        for (tid, status, sid) in [
            ("T-queued", "queued", queued_sid),
            ("T-approval", "waiting_approval", approval_sid),
        ] {
            store
                .create_task(
                    tid,
                    status,
                    "guard",
                    "owner_only",
                    HarnessKind::Antigravity,
                    root.to_str().unwrap(),
                    "dm:owner",
                    status,
                    "",
                )
                .unwrap();
            store.update_task(tid, None, None, None, Some(&format!("agy:{sid}")));
        }
        store.catalog_register_sessions().unwrap();

        let memory = Arc::new(haro_core::MemoryStore::new(
            root.join("MEMORY.md"),
            root.join("skills"),
        ));
        let archived = Arc::new(AtomicBool::new(false));
        let mut registry = HarnessRegistry::with_defaults();
        registry.register(Arc::new(BidirectionalMockClient {
            archived: archived.clone(),
        }));
        let bus = EventBus::new(32);
        let workers = WorkerPool::new(store.clone(), memory, registry.clone(), bus.clone());
        let service = ArchiveSyncService::new(store.clone(), registry, workers, bus);

        assert!(!store.archive_adapter_ready("antigravity"));
        let orch_err = service
            .verify_adapter("antigravity", Some("33333333-3333-4333-8333-333333333333"))
            .await
            .unwrap_err()
            .to_string();
        assert!(orch_err.contains("总管会话"), "got: {orch_err}");

        for guarded_sid in [queued_sid, approval_sid] {
            let err = service
                .verify_adapter("antigravity", Some(guarded_sid))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.starts_with("409:"), "must block {guarded_sid}, got: {err}");
        }

        let meta = service
            .verify_adapter("antigravity", Some(test_sid))
            .await
            .unwrap();
        assert_eq!(meta["status"], "verified");
        assert!(store.archive_adapter_ready("antigravity"));
        assert!(!archived.load(Ordering::Relaxed));

        // Respect manual pause on auto-verify.
        store
            .set_archive_adapter_status("antigravity", "disabled", "pause")
            .unwrap();
        service.auto_verify_adapters_if_unset().await;
        assert_eq!(
            store.archive_adapter_status("antigravity").as_deref(),
            Some("disabled")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn classify_fsevent_paths_extracts_targeted_ids_and_distinguishes_full_vs_active() {
        let known: HashSet<String> = [
            "11111111-1111-4111-8111-111111111111".to_string(),
            "22222222-2222-4222-8222-222222222222".to_string(),
        ]
        .into_iter()
        .collect();

        // 无关路径不触发对账
        assert_eq!(
            classify_fsevent_paths(
                [("/Users/x/.gemini/antigravity/annotations/other.pbtxt", 0)],
                &known
            ),
            None
        );

        // Antigravity 单文件 pbtxt 精准匹配 targeted ID
        assert_eq!(
            classify_fsevent_paths(
                [("/Users/x/.gemini/antigravity/annotations/11111111-1111-4111-8111-111111111111.pbtxt", 0)],
                &known
            ),
            Some(WatchSignal::Batch {
                active_recent: false,
                session_ids: vec!["11111111-1111-4111-8111-111111111111".to_string()],
            })
        );

        // Codex .jsonl.zst rollout 文件名 O(1) 提取末尾 UUID
        assert_eq!(
            classify_fsevent_paths(
                [("/Users/x/.codex/archived_sessions/rollout-2026-12-11T00-00-00-22222222-2222-4222-8222-222222222222.jsonl.zst", 0)],
                &known
            ),
            Some(WatchSignal::Batch {
                active_recent: false,
                session_ids: vec!["22222222-2222-4222-8222-222222222222".to_string()],
            })
        );

        // 非 ASCII 中文文件名总字节长度超过 36 且末尾倒推落在多字节汉字中间时，绝不 panic
        assert_eq!(
            classify_fsevent_paths(
                [
                    ("/Users/x/.codex/测试中文会话日志名称超出三十六字节界线边界切片.jsonl", 0),
                    ("/Users/x/.codex/另一条很长很长的中文压缩日志文件测试名称超过三十六字节.jsonl.zst", 0),
                ],
                &known
            ),
            None
        );
        // 中文前缀 + 末尾合法 ASCII UUID 仍能正常精准识别
        assert_eq!(
            classify_fsevent_paths(
                [("/Users/x/.codex/sessions/中文目录/前缀-11111111-1111-4111-8111-111111111111.jsonl", 0)],
                &known
            ),
            Some(WatchSignal::Batch {
                active_recent: false,
                session_ids: vec!["11111111-1111-4111-8111-111111111111".to_string()],
            })
        );

        // state_5.sqlite 变更只触发活跃/近期增量对账，不做全量重扫
        assert_eq!(
            classify_fsevent_paths([("/Users/x/.codex/state_5.sqlite-wal", 0)], &known),
            Some(WatchSignal::Batch {
                active_recent: true,
                session_ids: vec![],
            })
        );

        // 仅在内核事件溢出/丢弃标记时才退回全量扫描
        assert_eq!(
            classify_fsevent_paths([("/Users/x/.gemini/antigravity/annotations", 0x02)], &known),
            Some(WatchSignal::Full)
        );
    }

    #[tokio::test]
    async fn incremental_reconcile_skips_old_archived_sessions_unless_targeted_or_pending_op() {
        use std::sync::Mutex;

        struct TrackingClient {
            checked: Arc<Mutex<Vec<String>>>,
            states: Arc<Mutex<std::collections::HashMap<String, bool>>>,
        }
        #[async_trait]
        impl Harness for TrackingClient {
            fn kind(&self) -> HarnessKind {
                HarnessKind::Codex
            }
            async fn probe(&self) -> haro_core::HarnessInfo {
                unreachable!()
            }
            async fn run_turn(&self, _: TurnRequest, _: TurnHooks) -> anyhow::Result<TurnResult> {
                unreachable!()
            }
            async fn archive_state(&self, sid: &str) -> anyhow::Result<Option<bool>> {
                self.checked.lock().unwrap().push(sid.to_string());
                Ok(Some(*self.states.lock().unwrap().get(sid).unwrap_or(&false)))
            }
            async fn set_archived(&self, sid: &str, v: bool) -> anyhow::Result<()> {
                self.states.lock().unwrap().insert(sid.to_string(), v);
                Ok(())
            }
        }

        let root =
            std::env::temp_dir().join(format!("haro-inc-reconcile-{}", uuid::Uuid::new_v4()));
        let db_path = root.join("state.db");
        let store = Arc::new(Store::open(&db_path).unwrap());

        let active_sid = "11111111-1111-4111-8111-111111111111";
        let old_archived_sid = "22222222-2222-4222-8222-222222222222";
        for (tid, sid) in [("T-active", active_sid), ("T-old-arch", old_archived_sid)] {
            store
                .create_task(
                    tid,
                    tid,
                    "test",
                    "owner_only",
                    HarnessKind::Codex,
                    root.to_str().unwrap(),
                    "dm:owner",
                    "done",
                    "",
                )
                .unwrap();
            store.update_task(tid, None, None, None, Some(&format!("codex:{sid}")));
        }

        let checked = Arc::new(Mutex::new(Vec::new()));
        let states = Arc::new(Mutex::new(std::collections::HashMap::from([
            (active_sid.to_string(), false),
            (old_archived_sid.to_string(), true),
        ])));
        let memory = Arc::new(haro_core::MemoryStore::new(
            root.join("MEMORY.md"),
            root.join("skills"),
        ));
        let mut registry = HarnessRegistry::with_defaults();
        registry.register(Arc::new(TrackingClient {
            checked: checked.clone(),
            states: states.clone(),
        }));
        let bus = EventBus::new(32);
        let workers = WorkerPool::new(store.clone(), memory, registry.clone(), bus.clone());
        let service = ArchiveSyncService::new(store.clone(), registry, workers, bus);

        // 启动全量对账：两个会话都会被核对一次，old_archived 变为 archived 状态
        service.reconcile_full().await;
        assert_eq!(checked.lock().unwrap().len(), 2);

        // 将 old_archived 会话的 last_seen_at / updated_at 拨回 48 小时前，模拟陈年已归档历史会话
        let stale_ts = chrono::Utc::now().timestamp_millis() - 48 * 60 * 60 * 1000;
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute(
                "UPDATE engine_sessions SET last_seen_at=?1, updated_at=?1 WHERE engine_session_id=?2",
                rusqlite::params![stale_ts, old_archived_sid],
            )
            .unwrap();
        }

        // 日常增量对账：必须跳过陈年 archived 会话，只检查 active 会话
        checked.lock().unwrap().clear();
        service.reconcile().await;
        assert_eq!(checked.lock().unwrap().as_slice(), &[active_sid]);

        // 外部客户端把陈年会话取消归档后，精准 FSEvents targeted 对账能立刻抓回并刷新状态
        states.lock().unwrap().insert(old_archived_sid.to_string(), false);
        checked.lock().unwrap().clear();
        service
            .reconcile_targeted(&[old_archived_sid.to_string()])
            .await;
        assert_eq!(checked.lock().unwrap().as_slice(), &[old_archived_sid]);
        let old_uid = format!("codex:{old_archived_sid}");
        assert_eq!(
            store.engine_session_by_uid(&old_uid).unwrap().unwrap()["archive_state"],
            "active"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    type SelfService = ArchiveSyncService;
}
