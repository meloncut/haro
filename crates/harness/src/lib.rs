pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod gatekeeper;
pub mod execution_mode;
pub use execution_mode::ExecutionMode;

pub use claude::claude_binary_path;
pub use codex::codex_binary_path;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::ChildStderr;
use haro_core::{HarnessInfo, HarnessKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnRole {
    Orchestrator,
    Worker,
}

/// 当目标会话未匹配到已有 Antigravity 项目（或显式配置的项目 ID 在本机不存在）时，
/// 自动查找、平滑兼容旧名或默认创建的项目规格（项目显示名 + 兼容旧名 + 绑定根目录）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultProjectSpec {
    pub name: String,
    pub legacy_names: Vec<String>,
    pub root_dir: PathBuf,
}

impl DefaultProjectSpec {
    pub fn all_names(&self) -> Vec<&str> {
        let mut names = Vec::with_capacity(1 + self.legacy_names.len());
        let primary = self.name.trim();
        if !primary.is_empty() {
            names.push(primary);
        }
        for legacy in &self.legacy_names {
            let trimmed = legacy.trim();
            if !trimmed.is_empty() && !names.contains(&trimmed) {
                names.push(trimmed);
            }
        }
        names
    }
}

#[derive(Debug, Clone)]
pub struct TurnRequest {
    /// None preserves the existing caller's engine behavior. Explicit requests never downgrade.
    pub execution_mode: Option<ExecutionMode>,
    pub existing_session_id: Option<String>,
    pub title: String,
    pub prompt: String,
    /// 当续发既有会话不可恢复而需新建会话时使用的完整启动提示词（含人设、长期记忆与历史上下文）。
    pub new_session_prompt: Option<String>,
    pub role: TurnRole,
    pub workspace_path: PathBuf,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub project_id: Option<String>,
    /// 可选：本地未命中或显式项目 ID 失效时用于自动查找/默认创建的项目目标。
    pub default_project: Option<DefaultProjectSpec>,
    pub tags: Vec<String>,
    /// 是否强制物理只读隔离（为 true 时禁止修改文件与执行写命令；不支持物理只读的底座必须硬拒绝）。
    pub readonly_sandbox: bool,
    /// 可选：当前回合绑定到该窗口的临时会话核验凭证（供 Codex 等进程隔离环境变量透传，不暴露于命令行参数）。
    pub turn_token: Option<String>,
    /// 硬总超时（总管按引擎和配置设置，后台干活子会话填 None，完全交给 Harness 自身管理生命周期）。
    pub hard_timeout_sec: Option<u64>,
    /// 无进展防卡死超时（只要还在产出新步骤就会自动清零重算）。
    pub idle_timeout_sec: Option<u64>,
}

impl TurnRequest {
    pub fn effective_new_session_prompt(&self) -> &str {
        self.new_session_prompt
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.prompt)
    }
}

#[derive(Default, Clone)]
pub struct TurnHooks {
    pub on_session_ready: Option<Arc<dyn Fn(String) + Send + Sync>>,
    pub on_step: Option<Arc<dyn Fn(usize) + Send + Sync>>,
    pub on_progress: Option<Arc<dyn Fn(String) + Send + Sync>>,
    pub is_cancelled: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

#[derive(Debug, Clone)]
pub struct TurnResult {
    pub session_id: String,
    pub reply_text: String,
    pub steps: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HarnessCapabilities {
    pub readonly_sandbox: bool,
    pub archive_sync: bool,
    pub stateless_gatekeeper: bool,
}

/// 统一 AI 执行引擎抽象：新增任何本地 Harness 只需实现此 Trait。
#[async_trait]
pub trait Harness: Send + Sync {
    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities { readonly_sandbox: self.supports_readonly_sandbox(), archive_sync: false, stateless_gatekeeper: false }
    }
    /// Synchronous discovery for dispatch paths that cannot await a probe.
    fn available_locally(&self) -> bool { false }

    fn kind(&self) -> HarnessKind;
    /// 该引擎的后台干活子会话是否具备物理只读隔离沙盒（禁止改文件与执行写命令）。
    fn supports_readonly_sandbox(&self) -> bool {
        false
    }
    async fn probe(&self) -> HarnessInfo;
    /// 轻量探测（默认回退到 `probe`，CLI 类引擎应覆写为不拉起子进程的快速检查）。
    async fn probe_fast(&self) -> HarnessInfo {
        self.probe().await
    }
    async fn run_turn(&self, req: TurnRequest, hooks: TurnHooks) -> Result<TurnResult>;
    /// Stateless, tool-free gate. Unsupported engines fail closed; never fall back to run_turn.
    async fn run_gatekeeper(&self, _model: &str, _prompt: &str) -> Result<String> {
        Err(anyhow!("该引擎未提供可验证的无会话门卫接口"))
    }
    async fn archive_state(&self, _session_id: &str) -> Result<Option<bool>> { Ok(None) }
    async fn set_archived(&self, _session_id: &str, _archived: bool) -> Result<()> { Err(anyhow!("该引擎尚不支持双向归档")) }
    async fn verify_archive_capability(&self) -> Result<String> {
        Err(anyhow!("该引擎尚不支持双向归档核验"))
    }
    async fn cancel_session(&self, _session_id: &str) -> Result<()> {
        Ok(())
    }
    /// 确认引擎所持有的 `haro-hub` MCP 工具定义已处于当前代次；默认返回 false（仅长期驻留会话引擎覆写为向运行态核验并刷新）。
    async fn ensure_mcp_tools_fresh(
        &self,
        _expected_sig: &str,
        _required_tools: &[&str],
        _force_refresh: bool,
    ) -> bool {
        false
    }
}

/// 本机 Harness 注册表与健康探测器（类似 QuotaBar 的本地引擎发现中心）。
#[derive(Clone)]
pub struct HarnessRegistry {
    engines: HashMap<HarnessKind, Arc<dyn Harness>>,
    cached_probes: Arc<tokio::sync::RwLock<Option<Vec<HarnessInfo>>>>,
    probe_refresh_lock: Arc<tokio::sync::Mutex<()>>,
}

impl HarnessRegistry {
    pub fn with_defaults() -> Self {
        let mut engines: HashMap<HarnessKind, Arc<dyn Harness>> = HashMap::new();
        engines.insert(
            HarnessKind::Antigravity,
            Arc::new(antigravity::AntigravityHarness::new()),
        );
        engines.insert(HarnessKind::Codex, Arc::new(codex::CodexHarness::new()));
        engines.insert(
            HarnessKind::ClaudeCode,
            Arc::new(claude::ClaudeCodeHarness::new()),
        );
        Self {
            engines,
            cached_probes: Arc::new(tokio::sync::RwLock::new(None)),
            probe_refresh_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn with_access_token(token: Arc<String>) -> Self {
        Self::with_access_token_and_url(token, None)
    }

    /// Creates a registry where Codex owner turns receive a dedicated hub access token and URL,
    /// while Antigravity connects via its local socket + per-turn lease without global credential injection.
    pub fn with_access_token_and_url(token: Arc<String>, hub_url: Option<String>) -> Self {
        Self::with_access_token_and_shared_url(
            token,
            Arc::new(std::sync::RwLock::new(hub_url)),
        )
    }

    /// Creates a registry sharing a live-updated hub URL slot so dynamically bound test ports work too.
    pub fn with_access_token_and_shared_url(
        token: Arc<String>,
        hub_url: Arc<std::sync::RwLock<Option<String>>>,
    ) -> Self {
        let mut registry = Self::with_defaults();
        registry.register(Arc::new(
            codex::CodexHarness::with_access_token_and_shared_url(token, hub_url),
        ));
        // Antigravity owns an already-running MCP host; do not expose desktop credentials in its global environment.
        registry
    }

    pub fn registered_kinds(&self) -> Vec<HarnessKind> {
        let mut kinds: Vec<_> = self.engines.keys().copied().collect();
        kinds.sort_by_key(|kind| HarnessKind::ALL.iter().position(|k| k == kind).unwrap_or(usize::MAX));
        kinds
    }

    pub fn register(&mut self, engine: Arc<dyn Harness>) {
        self.engines.insert(engine.kind(), engine);
        self.cached_probes = Arc::new(tokio::sync::RwLock::new(None));
    }

    pub fn get(&self, kind: HarnessKind) -> Result<Arc<dyn Harness>> {
        self.engines
            .get(&kind)
            .cloned()
            .ok_or_else(|| anyhow!("未注册的执行引擎: {kind}"))
    }

    /// 并发探测本机所有已适配 Harness 的安装状态、版本和能力标签，并刷新后台缓存。
    pub async fn probe_all(&self) -> Vec<HarnessInfo> {
        let _guard = self.probe_refresh_lock.lock().await;
        let engines: Vec<Arc<dyn Harness>> = self.registered_kinds().iter().filter_map(|k| self.engines.get(k).cloned()).collect();
        let mut handles = Vec::with_capacity(engines.len());
        for engine in engines {
            handles.push(tokio::spawn(async move { engine.probe().await }));
        }
        let mut out = Vec::with_capacity(handles.len());
        for handle in handles {
            if let Ok(info) = handle.await {
                out.push(info);
            }
        }
        *self.cached_probes.write().await = Some(out.clone());
        out
    }

    /// 读取最近一次后台探测缓存；冷启动尚未完成探测时仅返回无子进程开销的快速快照。
    pub async fn cached_probes(&self) -> Vec<HarnessInfo> {
        if let Some(cached) = self.cached_probes.read().await.as_ref() {
            return cached.clone();
        }
        self.probe_fast_all().await
    }

    /// 无子进程开销的快速探测快照（绝不在 `/api/state` 路径触发外部 `--version` 子进程）。
    pub async fn probe_fast_all(&self) -> Vec<HarnessInfo> {
        let mut out = Vec::with_capacity(HarnessKind::ALL.len());
        for kind in self.registered_kinds() {
            if let Some(engine) = self.engines.get(&kind) {
                out.push(engine.probe_fast().await);
            }
        }
        out
    }
}

pub(crate) fn format_effort_label(effort_id: &str) -> String {
    match effort_id.trim().to_ascii_lowercase().as_str() {
        "low" => "低 (Low)".into(),
        "medium" => "中 (Medium)".into(),
        "high" => "高 (High)".into(),
        "xhigh" => "极高 (XHigh)".into(),
        "max" => "最高 (Max)".into(),
        "ultra" => "超强 (Ultra)".into(),
        "persistent" => "长程持久 (Persistent)".into(),
        other => other.to_string(),
    }
}

pub(crate) fn normalize_session_id_for_prefix(raw: Option<&str>, own_prefix: &str) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(stripped) = trimmed.strip_prefix(own_prefix) {
        let s = stripped.trim();
        return (!s.is_empty()).then(|| s.to_string());
    }
    if trimmed.starts_with("agy:")
        || trimmed.starts_with("claude:")
        || trimmed.starts_with("codex:")
    {
        return None;
    }
    Some(trimmed.to_string())
}

#[cfg(windows)]
fn resolve_executable_candidate(path: &PathBuf) -> Option<PathBuf> {
    let ext_lower = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if matches!(ext_lower.as_deref(), Some("exe" | "cmd" | "bat" | "com")) {
        return path.is_file().then(|| path.clone());
    }
    let raw = path.as_os_str().to_string_lossy();
    for ext in [".exe", ".cmd", ".bat"] {
        let with_ext = PathBuf::from(format!("{raw}{ext}"));
        if with_ext.is_file() {
            return Some(with_ext);
        }
    }
    path.is_file().then(|| path.clone())
}

#[cfg(not(windows))]
fn resolve_executable_candidate(path: &PathBuf) -> Option<PathBuf> {
    path.is_file().then(|| path.clone())
}

pub(crate) fn find_in_path(candidates: &[&str]) -> Option<PathBuf> {
    for raw in candidates {
        let p = PathBuf::from(raw);
        if let Some(found) = resolve_executable_candidate(&p) {
            return Some(found);
        }
    }
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            for name in candidates {
                if !name.contains('/') && !name.contains('\\') {
                    let candidate = dir.join(name);
                    if let Some(found) = resolve_executable_candidate(&candidate) {
                        return Some(found);
                    }
                }
            }
        }
    }
    None
}

#[cfg(windows)]
fn unwrap_windows_batch_shim(bin: &std::path::Path) -> Option<(PathBuf, Vec<String>)> {
    let ext = bin.extension()?.to_str()?.to_ascii_lowercase();
    if ext != "bat" && ext != "cmd" {
        return None;
    }
    let raw = std::fs::read_to_string(bin).ok()?;
    let parent = bin.parent().unwrap_or_else(|| std::path::Path::new("."));

    // 1. npm-style .cmd shim: "%_prog%"  "%dp0%\node_modules\...\cli.js" %*
    if raw.contains("%dp0%") && raw.contains("%*") {
        for line in raw.lines() {
            let trimmed = line.trim();
            if let Some(pos) = trimmed.find("%dp0%") {
                let after = &trimmed[pos + 5..];
                let end = after.find('"').unwrap_or(after.len());
                let rel = after[..end].trim_start_matches(['\\', '/']);
                if !rel.is_empty() {
                    let script = parent.join(rel);
                    if script.is_file() {
                        let local_node = parent.join("node.exe");
                        let node_bin = if local_node.is_file() {
                            Some(local_node)
                        } else {
                            find_in_path(&["node"])
                        };
                        if let Some(node) = node_bin {
                            return Some((node, vec![script.to_string_lossy().to_string()]));
                        }
                    }
                }
            }
        }
    }

    // 2. Direct wrapper .bat: "C:\...\language_server.exe" agentapi %*
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('@') || trimmed.to_ascii_lowercase().starts_with("rem ") {
            continue;
        }
        if !trimmed.ends_with("%*") {
            continue;
        }
        let without_wildcard = trimmed.trim_end_matches("%*").trim();
        let (exe_str, rest) = if let Some(after_quote) = without_wildcard.strip_prefix('"') {
            let Some(close) = after_quote.find('"') else {
                continue;
            };
            (&after_quote[..close], after_quote[close + 1..].trim())
        } else {
            let mut parts = without_wildcard.splitn(2, char::is_whitespace);
            let first = parts.next().unwrap_or("");
            let tail = parts.next().unwrap_or("").trim();
            (first, tail)
        };
        let exe_path = PathBuf::from(exe_str);
        if exe_path.is_file()
            && exe_path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        {
            let prefix_args: Vec<String> = rest
                .split_whitespace()
                .map(|s| s.trim_matches('"').to_string())
                .filter(|s| !s.is_empty())
                .collect();
            return Some((exe_path, prefix_args));
        }
    }
    None
}

/// 跨平台构造异步子进程命令：在 Windows 上自动解包 `.bat`/`.cmd` 封装脚本直调底层原生 `.exe`
/// （避免 Rust CVE-2024-24576 限制对带换行符参数报 `batch file arguments are invalid`），并隐藏控制台黑框。
pub fn build_native_command(bin: &std::path::Path) -> tokio::process::Command {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut cmd = if let Some((exe, prefix_args)) = unwrap_windows_batch_shim(bin) {
            let mut c = tokio::process::Command::new(exe);
            c.args(prefix_args);
            c
        } else {
            tokio::process::Command::new(bin)
        };
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(not(windows))]
    {
        tokio::process::Command::new(bin)
    }
}

pub(crate) async fn read_cmd_version(bin: &PathBuf, arg: &str) -> Option<String> {
    let mut cmd = build_native_command(bin);
    cmd.arg(arg).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(3), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().next().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// 异步并发排空子进程 `stderr` 管道（仅保留尾部有界文本），避免写满 64KB 管道缓冲区引发死锁。
pub fn spawn_stderr_drain_bounded(
    stderr: Option<ChildStderr>,
    max_bytes: usize,
) -> tokio::task::JoinHandle<String> {
    tokio::spawn(async move {
        let Some(mut pipe) = stderr else {
            return String::new();
        };
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match pipe.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if max_bytes > 0 {
                        buf.extend_from_slice(&chunk[..n]);
                        let cap = max_bytes.saturating_mul(2);
                        if buf.len() > cap {
                            let drop_len = buf.len() - max_bytes;
                            buf.drain(0..drop_len);
                        }
                    }
                }
            }
        }
        if max_bytes == 0 || buf.is_empty() {
            return String::new();
        }
        let start = buf.len().saturating_sub(max_bytes);
        String::from_utf8_lossy(&buf[start..]).into_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::normalize_session_id_for_prefix;

    #[test]
    fn normalize_session_id_rejects_foreign_engine_prefixes() {
        assert_eq!(
            normalize_session_id_for_prefix(Some("agy:96023b2b"), "claude:"),
            None
        );
        assert_eq!(
            normalize_session_id_for_prefix(Some("claude:sess-1"), "agy:"),
            None
        );
        assert_eq!(
            normalize_session_id_for_prefix(Some("claude:sess-1"), "codex:"),
            None
        );
        assert_eq!(
            normalize_session_id_for_prefix(Some("codex:thread-1"), "claude:"),
            None
        );
        assert_eq!(
            normalize_session_id_for_prefix(Some("claude:sess-1"), "claude:"),
            Some("sess-1".into())
        );
        assert_eq!(
            normalize_session_id_for_prefix(Some("raw-uuid-2"), "codex:"),
            Some("raw-uuid-2".into())
        );
    }

    #[tokio::test]
    async fn cached_probes_uses_fast_path_without_spawning_heavy_probe() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use haro_core::{HarnessInfo, HarnessKind};

        struct CountingHarness {
            heavy: Arc<AtomicUsize>,
            fast: Arc<AtomicUsize>,
        }

        #[async_trait::async_trait]
        impl super::Harness for CountingHarness {
            fn kind(&self) -> HarnessKind {
                HarnessKind::Codex
            }

            async fn probe(&self) -> HarnessInfo {
                let n = self.heavy.fetch_add(1, Ordering::SeqCst) + 1;
                HarnessInfo {
                    kind: HarnessKind::Codex,
                    display_name: "Codex".into(),
                    available: true,
                    app_installed: false,
                    binary_path: Some("/usr/local/bin/codex".into()),
                    version: Some(format!("1.0.{n}")),
                    capabilities: vec![],
                    note: "heavy".into(),
                    models: vec![],
                    default_model: None,
                    model_source: String::new(),
                    models_live: false,
                }
            }

            async fn probe_fast(&self) -> HarnessInfo {
                self.fast.fetch_add(1, Ordering::SeqCst);
                HarnessInfo {
                    kind: HarnessKind::Codex,
                    display_name: "Codex".into(),
                    available: true,
                    app_installed: false,
                    binary_path: Some("/usr/local/bin/codex".into()),
                    version: None,
                    capabilities: vec![],
                    note: "fast".into(),
                    models: vec![],
                    default_model: None,
                    model_source: String::new(),
                    models_live: false,
                }
            }

            async fn run_turn(
                &self,
                _req: super::TurnRequest,
                _hooks: super::TurnHooks,
            ) -> anyhow::Result<super::TurnResult> {
                unreachable!()
            }
        }

        let heavy = Arc::new(AtomicUsize::new(0));
        let fast = Arc::new(AtomicUsize::new(0));
        let mut reg = super::HarnessRegistry::with_defaults();
        reg.register(Arc::new(CountingHarness {
            heavy: heavy.clone(),
            fast: fast.clone(),
        }));

        // 冷启动读取 cached_probes 必须走 probe_fast，不触发重探测
        let initial = reg.cached_probes().await;
        let codex_initial = initial
            .iter()
            .find(|h| h.kind == HarnessKind::Codex)
            .expect("codex probe");
        assert_eq!(codex_initial.version, None);
        assert_eq!(heavy.load(Ordering::SeqCst), 0);
        assert_eq!(fast.load(Ordering::SeqCst), 1);

        // 显式后台 probe_all 后，cached_probes 命中缓存且不重复探测
        let refreshed = reg.probe_all().await;
        let codex_refreshed = refreshed
            .iter()
            .find(|h| h.kind == HarnessKind::Codex)
            .expect("codex probe refreshed");
        assert_eq!(codex_refreshed.version.as_deref(), Some("1.0.1"));
        assert_eq!(heavy.load(Ordering::SeqCst), 1);

        let cached = reg.cached_probes().await;
        let codex_cached = cached
            .iter()
            .find(|h| h.kind == HarnessKind::Codex)
            .expect("codex probe cached");
        assert_eq!(codex_cached.version.as_deref(), Some("1.0.1"));
        assert_eq!(heavy.load(Ordering::SeqCst), 1);
        assert_eq!(fast.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn spawn_stderr_drain_bounded_handles_large_stderr_without_deadlock() {
        #[cfg(unix)]
        let mut cmd = tokio::process::Command::new("/bin/sh");
        #[cfg(unix)]
        cmd.arg("-c")
            .arg("python3 -c 'import sys; sys.stderr.write(\"E\" * 262144); sys.stderr.flush(); sys.stdout.write(\"OK\\n\"); sys.stdout.flush()'");
        #[cfg(windows)]
        let mut cmd = {
            let mut c=tokio::process::Command::new("powershell.exe");
            c.args(["-NoProfile","-Command","[Console]::Error.Write(('E' * 262144)); [Console]::Out.WriteLine('OK')"]);
            c.creation_flags(0x0800_0000); c
        };
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().expect("spawn stderr producer");
        let stderr_task = super::spawn_stderr_drain_bounded(child.stderr.take(), 8 * 1024);
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            child.wait_with_output(),
        )
        .await
        .expect("must not deadlock on >64KB stderr")
        .expect("wait_with_output");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "OK");
        let tail = stderr_task.await.unwrap();
        assert!(tail.len() <= 8 * 1024);
        assert!(!tail.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn unwraps_windows_agentapi_bat_and_npm_cmd_shims() {
        let tmp = std::env::temp_dir().join(format!("haro-shim-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("node_modules/@openai/codex/bin")).unwrap();

        // 1. agentapi.bat -> language_server.exe agentapi
        let fake_ls = tmp.join("language_server.exe");
        std::fs::write(&fake_ls, b"MZ").unwrap();
        let bat = tmp.join("agentapi.bat");
        std::fs::write(
            &bat,
            format!("@echo off\r\n\"{}\" agentapi %*\r\n", fake_ls.display()),
        )
        .unwrap();
        let (exe, prefix) = super::unwrap_windows_batch_shim(&bat).expect("must unwrap agentapi.bat");
        assert_eq!(exe, fake_ls);
        assert_eq!(prefix, vec!["agentapi"]);

        // 2. codex.cmd -> node.exe codex.js
        let fake_node = tmp.join("node.exe");
        std::fs::write(&fake_node, b"MZ").unwrap();
        let fake_js = tmp.join("node_modules/@openai/codex/bin/codex.js");
        std::fs::write(&fake_js, b"// codex").unwrap();
        let cmd = tmp.join("codex.cmd");
        std::fs::write(
            &cmd,
            "@ECHO off\r\n\"%_prog%\"  \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n",
        )
        .unwrap();
        let (node_exe, js_args) = super::unwrap_windows_batch_shim(&cmd).expect("must unwrap codex.cmd");
        assert_eq!(node_exe, fake_node);
        assert_eq!(js_args.len(), 1);
        assert!(js_args[0].ends_with("codex.js"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
