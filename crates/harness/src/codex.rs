use crate::{
    find_in_path, format_effort_label, read_cmd_version, Harness, TurnHooks, TurnRequest,
    TurnResult, TurnRole,
};
use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use haro_core::{sanitize_model_or_effort_for_cli, EffortOption, HarnessInfo, HarnessKind, ModelOption};

pub fn codex_binary_path() -> Option<PathBuf> {
    find_in_path(&[
        "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex",
        "/opt/homebrew/bin/codex",
        "codex",
    ])
}

/// Locates `haro-mcp` (or legacy `wecom-hub-mcp`) alongside the current binary, in `HARO_HUB_MCP_BIN`, or in Haro.app / PATH.
pub fn haro_hub_mcp_binary_path() -> Option<PathBuf> {
    if let Ok(explicit) = haro_core::hub_env::var("MCP_BIN") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidates: &[&str] = if cfg!(windows) {
            &["haro-mcp.exe", "wecom-hub-mcp.exe"]
        } else {
            &["haro-mcp", "wecom-hub-mcp"]
        };
        for bin_name in candidates {
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    find_in_path(&[
        "/Applications/Haro.app/Contents/MacOS/haro-mcp",
        "/Applications/Haro.app/Contents/MacOS/wecom-hub-mcp",
        "haro-mcp",
        "wecom-hub-mcp",
    ])
}

#[derive(Debug, Clone)]
struct CodexModelCatalog {
    models: Vec<ModelOption>,
    default_model: Option<String>,
    model_source: String,
    models_live: bool,
}

fn build_codex_efforts_from_json(arr: Option<&Vec<Value>>, level_key: &str) -> Vec<EffortOption> {
    let mut efforts = Vec::new();
    if let Some(items) = arr {
        for item in items {
            let Some(id) = item
                .get(level_key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            efforts.push(EffortOption {
                id: id.to_string(),
                label: format_effort_label(id),
                description,
            });
        }
    }
    efforts
}

fn parse_codex_models_cache_file(path: &Path) -> Option<CodexModelCatalog> {
    let raw = std::fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let items = val.get("models").and_then(Value::as_array)?;
    let mut visible = Vec::new();
    let mut fallback_all = Vec::new();
    for item in items {
        let Some(id) = item
            .get("slug")
            .or_else(|| item.get("id"))
            .or_else(|| item.get("model"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let label = item
            .get("display_name")
            .or_else(|| item.get("displayName"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_string();
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let default_effort = item
            .get("default_reasoning_level")
            .or_else(|| item.get("defaultReasoningEffort"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let supported_efforts = build_codex_efforts_from_json(
            item.get("supported_reasoning_levels")
                .or_else(|| item.get("supportedReasoningEfforts"))
                .and_then(Value::as_array),
            "effort",
        );
        let opt = ModelOption {
            id: id.to_string(),
            label,
            family: "codex".into(),
            description,
            is_default: false,
            supported_efforts,
            default_effort,
        };
        let is_hidden = item.get("visibility").and_then(Value::as_str) == Some("hide")
            || item.get("hidden").and_then(Value::as_bool) == Some(true);
        if !is_hidden {
            visible.push(opt.clone());
        }
        fallback_all.push(opt);
    }
    let mut models = if visible.is_empty() {
        fallback_all
    } else {
        visible
    };
    if models.is_empty() {
        return None;
    }
    models[0].is_default = true;
    let default_model = Some(models[0].id.clone());
    Some(CodexModelCatalog {
        models,
        default_model,
        model_source: "local_cache".into(),
        models_live: true,
    })
}

fn parse_codex_app_server_model_list(resp: &Value) -> Option<CodexModelCatalog> {
    let items = resp.pointer("/result/data").and_then(Value::as_array)?;
    let mut models = Vec::new();
    let mut default_model: Option<String> = None;
    for item in items {
        if item.get("hidden").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(id) = item
            .get("model")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let label = item
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_string();
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let is_default = item.get("isDefault").and_then(Value::as_bool) == Some(true);
        if is_default && default_model.is_none() {
            default_model = Some(id.to_string());
        }
        let default_effort = item
            .get("defaultReasoningEffort")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let supported_efforts = build_codex_efforts_from_json(
            item.get("supportedReasoningEfforts").and_then(Value::as_array),
            "reasoningEffort",
        );
        models.push(ModelOption {
            id: id.to_string(),
            label,
            family: "codex".into(),
            description,
            is_default,
            supported_efforts,
            default_effort,
        });
    }
    if models.is_empty() {
        return None;
    }
    if default_model.is_none() {
        models[0].is_default = true;
        default_model = Some(models[0].id.clone());
    }
    Some(CodexModelCatalog {
        models,
        default_model,
        model_source: "live_rpc".into(),
        models_live: true,
    })
}

fn builtin_codex_presets() -> CodexModelCatalog {
    let std_efforts = ["low", "medium", "high", "xhigh", "max"]
        .into_iter()
        .map(|id| EffortOption {
            id: id.into(),
            label: format_effort_label(id),
            description: String::new(),
        })
        .collect::<Vec<_>>();
    let astra_efforts = ["low", "medium", "high", "xhigh", "max", "ultra", "persistent"]
        .into_iter()
        .map(|id| EffortOption {
            id: id.into(),
            label: format_effort_label(id),
            description: String::new(),
        })
        .collect::<Vec<_>>();
    CodexModelCatalog {
        models: vec![
            ModelOption {
                id: "gpt-6.3-astra".into(),
                label: "GPT-6.3-Astra".into(),
                family: "codex".into(),
                description: "主力综合编码模型".into(),
                is_default: true,
                supported_efforts: astra_efforts,
                default_effort: Some("medium".into()),
            },
            ModelOption {
                id: "gpt-6.2-sol".into(),
                label: "GPT-6.2-Sol".into(),
                family: "codex".into(),
                description: "快速日常研发模型".into(),
                is_default: false,
                supported_efforts: std_efforts.clone(),
                default_effort: Some("low".into()),
            },
            ModelOption {
                id: "gpt-6.1-terra".into(),
                label: "GPT-6.1 Terra".into(),
                family: "codex".into(),
                description: "擅长桌面视觉理解与操作".into(),
                is_default: false,
                supported_efforts: std_efforts,
                default_effort: Some("low".into()),
            },
        ],
        default_model: Some("gpt-6.3-astra".into()),
        model_source: "preset".into(),
        models_live: false,
    }
}

pub struct CodexHarness {
    token: Option<std::sync::Arc<String>>,
    hub_url: std::sync::Arc<std::sync::RwLock<Option<String>>>,
    cached_catalog: Arc<Mutex<Option<CodexModelCatalog>>>,
    #[cfg(test)]
    codex_home_override: Option<PathBuf>,
    #[cfg(test)]
    binary_override: Option<PathBuf>,
}

impl Default for CodexHarness {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexHarness {
    pub fn new() -> Self {
        Self {
            token: None,
            hub_url: std::sync::Arc::new(std::sync::RwLock::new(None)),
            cached_catalog: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            codex_home_override: None,
            #[cfg(test)]
            binary_override: None,
        }
    }

    pub fn with_access_token(token: std::sync::Arc<String>) -> Self {
        Self::with_access_token_and_url(token, None)
    }

    pub fn with_access_token_and_url(
        token: std::sync::Arc<String>,
        hub_url: Option<String>,
    ) -> Self {
        Self::with_access_token_and_shared_url(
            token,
            std::sync::Arc::new(std::sync::RwLock::new(hub_url)),
        )
    }

    pub fn with_access_token_and_shared_url(
        token: std::sync::Arc<String>,
        hub_url: std::sync::Arc<std::sync::RwLock<Option<String>>>,
    ) -> Self {
        Self {
            token: Some(token),
            hub_url,
            cached_catalog: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            codex_home_override: None,
            #[cfg(test)]
            binary_override: None,
        }
    }

    fn binary(&self) -> Option<PathBuf> {
        #[cfg(test)]
        if let Some(bin) = &self.binary_override {
            return Some(bin.clone());
        }
        codex_binary_path()
    }

    fn codex_home_dir(&self) -> PathBuf {
        #[cfg(test)]
        if let Some(dir) = &self.codex_home_override {
            return dir.clone();
        }
        std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| haro_core::host_home_dir().unwrap_or_default().join(".codex"))
    }

    async fn thread_flag(&self, id: String, sql: &'static str) -> Result<Option<bool>> {
        let db = self.codex_home_dir().join("state_5.sqlite");
        tokio::task::spawn_blocking(move || {
            if !db.is_file() {
                return Ok(None);
            }
            let conn = rusqlite::Connection::open_with_flags(
                db,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            conn.pragma_update(None, "query_only", true)?;
            use rusqlite::OptionalExtension;
            Ok(conn
                .query_row(
                    sql,
                    [id],
                    |r| r.get::<_, bool>(0),
                )
                .optional()?)
        })
        .await?
    }

    async fn exec_session(&self, raw: Option<&str>) -> Result<Option<String>> {
        let Some(id) = crate::normalize_session_id_for_prefix(raw, "codex:") else {
            return Ok(None);
        };
        // Desktop threads can retain a writer even while idle. Leave them untouched.
        match self.thread_flag(id.clone(), "SELECT source = 'exec' FROM threads WHERE id=?1").await? {
            Some(false) => Ok(None),
            _ => Ok(Some(id)),
        }
    }

    fn configure_command(
        &self,
        bin: &Path,
        req: &TurnRequest,
        existing_sid: Option<&str>,
        prompt_text: &str,
        mcp_bin: Option<&Path>,
    ) -> Command {
        let mut cmd = crate::build_native_command(bin);
        for key in haro_core::hub_env::CREDENTIAL_KEYS { cmd.env_remove(key); }
        cmd.env_remove("HARO_HUB_TOKEN");
        cmd.env_remove("HARO_HUB_URL");
        cmd.env_remove("HARO_HUB_MCP_SOCK");
        cmd.env_remove("HARO_HUB_TURN_TOKEN");
        let ssh_env = haro_core::resolve_active_ssh_env();
        haro_core::apply_ssh_env_to_tokio_command(&mut cmd, ssh_env.as_ref());
        let is_hub_orchestrator = req.role == TurnRole::Orchestrator
            && req
                .tags
                .iter()
                .any(|tag| tag == "haro-owner-access" || tag == "haro-hub-access");
        if is_hub_orchestrator && let Some(token) = &self.token {
            cmd.env("HARO_HUB_TOKEN", token.as_str());
            if req.tags.iter().any(|tag| tag == "haro-owner-access") { cmd.env("HARO_HUB_OWNER_TOOLS", "1"); }
            if let Some(url) = self.hub_url.read().unwrap().as_deref() {
                cmd.env("HARO_HUB_URL", url);
            }
            if let Some(turn_tok) = req
                .turn_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                cmd.env("HARO_HUB_TURN_TOKEN", turn_tok);
            }
            if let Some(mcp_path) = mcp_bin
                && let Ok(quoted) = serde_json::to_string(&mcp_path.to_string_lossy().to_string())
            {
                cmd.arg("-c")
                    // Replace the whole legacy table: an enabled-only table is
                    // invalid on a clean config, and an old URL must not coexist
                    // with the stdio command. Disabled entries are never mounted.
                    .arg(format!("mcp_servers.wecom-hub={{command={quoted},enabled=false}}"))
                    .arg("-c")
                    .arg(format!("mcp_servers.haro-hub.command={quoted}"))
                    .arg("-c")
                    .arg(r#"mcp_servers.haro-hub.env_vars=["HARO_HUB_TOKEN","HARO_HUB_URL","HARO_HUB_TURN_TOKEN","HARO_HUB_OWNER_TOOLS"]"#)
                    // exec 无人值守无法人工审批；仅对 haro-hub 这一个服务自动放行工具调用。
                    // 沙箱仍为 read-only，高危动作由中枢服务端租约与 haro_request_approval 把关。
                    .arg("-c")
                    .arg(r#"mcp_servers.haro-hub.default_tools_approval_mode="approve""#);
            }
        }
        let enforce_readonly = req.role == TurnRole::Orchestrator || req.readonly_sandbox || req.execution_mode == Some(crate::ExecutionMode::ReadOnly);
        if let Some(mode) = req.execution_mode {
            match mode {
                crate::ExecutionMode::ReadOnly => { cmd.args(["-a", "never"]); }
                crate::ExecutionMode::Normal => { cmd.args(["-a", "on-request", "-c", r#"sandbox_mode="workspace-write""#]); }
                crate::ExecutionMode::Auto => { cmd.args(["-a", "on-request", "-c", r#"sandbox_mode="workspace-write""#]); }
            }
        }
        if req.workspace_path.is_dir() {
            cmd.current_dir(&req.workspace_path);
        }
        if enforce_readonly {
            // 在 exec 之前注入 -c sandbox_mode="read-only"，确保新建与 exec resume 续跑均物理只读
            cmd.arg("-c").arg(r#"sandbox_mode="read-only""#);
        }
        cmd.arg("exec");
        if let Some(sid) = existing_sid {
            cmd.arg("resume").arg(sid).arg("--all");
        } else {
            cmd.arg("-C").arg(&req.workspace_path);
            if enforce_readonly {
                cmd.arg("-s").arg("read-only");
            }
        }
        if req.execution_mode == Some(crate::ExecutionMode::Auto) {
            cmd.args(["--approvals-reviewer", "auto-review"]);
        }
        if !enforce_readonly && req.execution_mode.is_none() {
            // exec 和 exec resume 都支持该选项，只影响本次子进程。
            cmd.arg("--dangerously-bypass-approvals-and-sandbox");
        }
        if let Some(model) = sanitize_model_or_effort_for_cli(req.model.as_deref()) {
            cmd.arg("-m").arg(model);
        }
        if let Some(effort) = sanitize_model_or_effort_for_cli(req.reasoning_effort.as_deref())
            && let Ok(quoted) = serde_json::to_string(&effort)
        {
            cmd.arg("-c")
                .arg(format!("model_reasoning_effort={quoted}"));
        }
        cmd.arg("--skip-git-repo-check")
            .arg("--json")
            .arg(prompt_text)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd
    }

    async fn probe_models_via_app_server(
        bin: &Path,
        codex_home: &Path,
    ) -> Option<CodexModelCatalog> {
        let mut cmd = crate::build_native_command(bin);
        for key in haro_core::hub_env::CREDENTIAL_KEYS { cmd.env_remove(key); }
        cmd.arg("app-server")
            .arg("--listen")
            .arg("stdio://")
            .env("CODEX_HOME", codex_home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd.spawn().ok()?;
        let mut stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;

        let rpc_fut = async {
            let init_msg = json!({
                "id": 1,
                "method": "initialize",
                "params": {
                    "clientInfo": { "name": "haro", "version": "0.1.0" }
                }
            });
            let notif_msg = json!({
                "method": "notifications/initialized",
                "params": {}
            });
            let list_msg = json!({
                "id": 2,
                "method": "model/list",
                "params": { "includeHidden": false }
            });
            let payload = format!("{init_msg}\n{notif_msg}\n{list_msg}\n");
            stdin.write_all(payload.as_bytes()).await.ok()?;
            stdin.flush().await.ok()?;

            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(val) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if val.get("id").and_then(Value::as_i64) == Some(2) {
                    return parse_codex_app_server_model_list(&val);
                }
            }
            None
        };

        let result = tokio::time::timeout(Duration::from_secs(3), rpc_fut)
            .await
            .ok()
            .flatten();
        let _ = child.kill().await;
        let _ = child.wait().await;
        result
    }

    fn resolve_fast_catalog(&self) -> CodexModelCatalog {
        if let Some(cached) = self
            .cached_catalog
            .lock()
            .ok()
            .and_then(|g| g.clone())
        {
            return cached;
        }
        let cache_path = self.codex_home_dir().join("models_cache.json");
        parse_codex_models_cache_file(&cache_path).unwrap_or_else(builtin_codex_presets)
    }

    fn build_probe_info(
        &self,
        app_installed: bool,
        bin: Option<PathBuf>,
        version: Option<String>,
        catalog: CodexModelCatalog,
    ) -> HarnessInfo {
        let available = bin.is_some();
        HarnessInfo {
            kind: HarnessKind::Codex,
            display_name: "Codex (ChatGPT)".into(),
            available,
            app_installed,
            binary_path: bin.map(|p| p.to_string_lossy().to_string()),
            version,
            capabilities: vec![
                "Computer Use".into(),
                "深度代码排查".into(),
                "沙箱脚本执行".into(),
                "总管 / 干活双支持".into(),
            ],
            note: if available {
                "已检测到 Codex CLI，可随时承接桌面操作与研发任务".into()
            } else {
                "未检测到 ChatGPT.app 内置 codex 或系统 PATH 中的 codex".into()
            },
            models: catalog.models,
            default_model: catalog.default_model,
            model_source: catalog.model_source,
            models_live: catalog.models_live,
        }
    }

    async fn run_turn_once(
        &self,
        bin: &Path,
        req: &TurnRequest,
        existing_sid: Option<&str>,
        prompt_text: &str,
        hooks: &TurnHooks,
        started: Instant,
    ) -> Result<CodexAttemptOutcome> {
        let mcp_bin = haro_hub_mcp_binary_path();
        let mut cmd = self.configure_command(
            bin,
            req,
            existing_sid,
            prompt_text,
            mcp_bin.as_deref(),
        );

        let private =
            req.role == TurnRole::Orchestrator && req.tags.iter().any(|t| t == "haro-private-turn");
        #[cfg(unix)]
        if private {
            cmd.process_group(0);
        }
        if private
            && req
                .hard_timeout_sec
                .is_some_and(|t| started.elapsed() >= Duration::from_secs(t))
        {
            bail!("Codex 私聊超过总超时上限");
        }
        let mut child = cmd.spawn()?;
        #[cfg(unix)]
        let _cleanup = if private {
            child.id().map(PrivateGroup)
        } else {
            None
        };

        let stdout = child.stdout.take().unwrap();
        let stderr_task = crate::spawn_stderr_drain_bounded(child.stderr.take(), 16 * 1024);
        let mut reader = BufReader::new(stdout).lines();

        let mut thread_id = existing_sid.unwrap_or_default().to_string();
        let mut last_message = String::new();
        let mut stream_error: Option<String> = None;
        let mut steps = 0usize;
        let start = started;
        let mut last_activity = Instant::now();
        let mut deadline = crate::timeout::TurnDeadline::new(req.hard_timeout_sec, req.idle_timeout_sec, req.role);

        let mut finished = None::<Instant>;
        let mut forced = false;
        let mut eof = false;
        let mut failed = false;

        loop {
            if hooks.is_cancelled.as_ref().is_some_and(|f| f()) {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stderr_task.abort();
                return Ok(CodexAttemptOutcome::Completed(TurnResult {
                    session_id: format!("codex:{thread_id}"),
                    reply_text: String::new(),
                    steps,
                }));
            }
            if finished.is_some_and(|t| t.elapsed() >= Duration::from_secs(3)) {
                if child.try_wait()?.is_none() {
                    let killed = child.kill().await.is_ok();
                    #[cfg(unix)]
                    {
                        use std::os::unix::process::ExitStatusExt;
                        let _ = killed;
                        forced = child.wait().await?.signal() == Some(libc::SIGKILL);
                    }
                    #[cfg(not(unix))]
                    {
                        forced = killed;
                    }
                }
                break;
            }
            if finished.is_none()
                && let Some(reason) = deadline.expired(start.elapsed(), last_activity.elapsed())
            {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stderr_task.abort();
                let message = deadline.message(reason, "Codex", start.elapsed(), last_activity.elapsed(), steps);
                tracing::warn!(?reason, steps, elapsed_sec = start.elapsed().as_secs(), "{message}");
                bail!("{message}");
            }

            if eof {
                if child.try_wait()?.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
            match tokio::time::timeout(Duration::from_millis(500), reader.next_line()).await {
                Ok(Ok(Some(line))) => {
                    if let Ok(ev) = serde_json::from_str::<Value>(&line) {
                        if crate::timeout::stream_activity(&ev, true) { last_activity = Instant::now(); }
                        if let Some(tid) = ev
                            .get("thread_id")
                            .or_else(|| ev.get("session_id"))
                            .and_then(Value::as_str)
                            && thread_id.is_empty()
                            && !tid.is_empty()
                        {
                            thread_id = tid.to_string();
                            if let Some(cb) = &hooks.on_session_ready {
                                cb(format!("codex:{thread_id}"));
                            }
                        }
                        let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
                        if private {
                            if ev_type == "turn.completed"
                                && (ev["status"]
                                    .as_str()
                                    .is_some_and(|s| !matches!(s, "completed" | "success"))
                                    || !ev["error"].is_null())
                            {
                                failed = true;
                            }
                            match ev_type {
                                "turn.failed" | "error" => failed = true,
                                "turn.completed"
                                    if finished.is_none()
                                        && !failed
                                        && !last_message.is_empty()
                                        && ev["error"].is_null() =>
                                {
                                    if req
                                        .hard_timeout_sec
                                        .is_some_and(|s| start.elapsed() >= Duration::from_secs(s))
                                    {
                                        continue;
                                    }
                                    finished = Some(Instant::now());
                                    tracing::info!(
                                        elapsed_ms = start.elapsed().as_millis(),
                                        "私聊已完成，等待退出"
                                    );
                                }
                                "turn.completed" => failed = true,
                                _ if finished.is_some() => {
                                    failed = true;
                                    continue;
                                }
                                "item.started" | "item.completed" | "turn.started" => {
                                    last_message.clear()
                                }
                                _ => {}
                            }
                        }
                        if !private {
                            match ev_type {
                                "turn.failed" => failed = true,
                                // Mid-stream `error` events can be transient retries; only fail
                                // `finished` runs if an error arrives after `turn.completed`.
                                "error" => {
                                    if finished.is_some() {
                                        failed = true;
                                    }
                                }
                                "turn.completed" if !failed && !last_message.is_empty()
                                    && ev["error"].is_null()
                                    && ev["status"].as_str().is_none_or(|s| matches!(s, "completed" | "success")) => {
                                    finished.get_or_insert_with(Instant::now);
                                }
                                "turn.completed" => failed = true,
                                "item.started" | "turn.started" => {
                                    if finished.is_some() { failed = true; }
                                    last_message.clear();
                                }
                                _ => {}
                            }
                        }
                        if ev_type == "error" {
                            if let Some(msg) = ev
                                .get("message")
                                .or_else(|| ev.pointer("/error/message"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                stream_error = Some(msg.to_string());
                            }
                        } else if ev_type == "turn.failed" {
                            if let Some(msg) = ev
                                .pointer("/error/message")
                                .or_else(|| ev.get("message"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                stream_error = Some(msg.to_string());
                            }
                        } else if ev_type == "item.completed"
                            && let Some(item) = ev.get("item")
                        {
                            let itype = item.get("type").and_then(Value::as_str).unwrap_or("");
                            if itype == "agent_message"
                                && (!private
                                    || item["phase"].is_null()
                                    || item["phase"] == "final_answer")
                            {
                                if let Some(text) = item.get("text").and_then(Value::as_str) {
                                    last_message = text.trim().to_string();
                                }
                            } else {
                                steps += 1;
                                if let Some(cb) = &hooks.on_step {
                                    cb(steps);
                                }
                            }
                        }
                    }
                }
                Ok(Ok(None)) => eof = true,
                Ok(Err(e)) => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    stderr_task.abort();
                    return Err(e.into());
                }
                Err(_) => continue,
            }
        }

        let wait_status = child.wait().await;
        let mut stderr_task = stderr_task;
        let stderr_tail = tokio::time::timeout(Duration::from_millis(300), &mut stderr_task)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default();
        stderr_task.abort();
        if private {
            tracing::info!(
                elapsed_ms = start.elapsed().as_millis(),
                forced,
                completed = finished.is_some(),
                "私聊进程退出"
            );
        }
        let exit_failed = wait_status.as_ref().is_ok_and(|s| !s.success());
        let exit_code = wait_status.as_ref().ok().and_then(|s| s.code());
        let combined_err = combine_error_detail(stream_error.as_deref(), &stderr_tail);

        if !private && failed {
            if finished.is_some() {
                bail!("Codex 完成信号后收到执行错误，结果未确认成功：{}", clip_error_detail(&combined_err, 300));
            }
            let detail = clip_error_detail(&combined_err, 300);
            if detail.is_empty() {
                bail!("Codex 执行失败（退出码 {exit_code:?}）");
            }
            bail!("Codex 执行失败（退出码 {exit_code:?}）：{detail}");
        }

        if (exit_failed && !forced) || (stream_error.is_some() && last_message.is_empty()) {
            if let Some(sid) = existing_sid
                && steps == 0
                && last_message.is_empty()
                && is_codex_missing_session_error(&combined_err, sid)
            {
                return Ok(CodexAttemptOutcome::MissingSession(combined_err));
            }
            if !combined_err.is_empty() {
                tracing::warn!(code = ?exit_code, "Codex 进程异常退出: {combined_err}");
            }
            if last_message.is_empty() {
                let summary = if combined_err.is_empty() {
                    format!("Codex 进程异常退出（退出码 {exit_code:?}）")
                } else {
                    format!(
                        "Codex 进程异常退出（退出码 {exit_code:?}）：{}",
                        clip_error_detail(&combined_err, 300)
                    )
                };
                bail!("{summary}");
            }
        }

        if private
            && (finished.is_none() || failed || wait_status.is_err() || (exit_failed && !forced))
        {
            bail!("Codex 私聊未正常完成，请核对已派任务，勿自动重试");
        }
        Ok(CodexAttemptOutcome::Completed(TurnResult {
            session_id: format!("codex:{thread_id}"),
            reply_text: last_message,
            steps: steps.max(1),
        }))
    }
}

#[cfg(unix)]
struct PrivateGroup(u32);
#[cfg(unix)]
impl Drop for PrivateGroup {
    fn drop(&mut self) {
        // Only private turns are spawned as leaders of new process groups.
        if let Ok(pid) = i32::try_from(self.0)
            && pid > 1
        {
            unsafe {
                libc::killpg(pid, libc::SIGKILL);
            }
        }
    }
}

fn select_codex_gatekeeper_model(model: &str, catalog: &[ModelOption]) -> Result<String> {
    if matches!(model, "mini" | "luna") {
        catalog
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case("gpt-6-luna"))
            .or_else(|| {
                catalog
                    .iter()
                    .find(|m| m.id.to_ascii_lowercase().contains("luna"))
            })
            .map(|m| m.id.clone())
            .ok_or_else(|| anyhow!("本机 Codex 模型目录没有可用 luna 轻量门卫模型；请配置门卫模型"))
    } else {
        Ok(model.to_string())
    }
}

#[async_trait]
impl Harness for CodexHarness {
    fn capabilities(&self) -> crate::HarnessCapabilities {
        crate::HarnessCapabilities { readonly_sandbox: self.supports_readonly_sandbox(), archive_sync: true, stateless_gatekeeper: true }
    }
    fn available_locally(&self) -> bool { codex_binary_path().is_some() }

    async fn run_gatekeeper(&self, model: &str, prompt: &str) -> Result<String> {
        let bin = self.binary().ok_or_else(|| anyhow!("未安装 Codex"))?;
        let selected = select_codex_gatekeeper_model(model, &self.resolve_fast_catalog().models)?;
        crate::gatekeeper::run_cli(HarnessKind::Codex, &bin, &selected, prompt).await
    }
    fn kind(&self) -> HarnessKind {
        HarnessKind::Codex
    }

    fn supports_readonly_sandbox(&self) -> bool {
        true
    }

    async fn probe(&self) -> HarnessInfo {
        let app_installed = Path::new("/Applications/ChatGPT.app").exists();
        let bin = self.binary();
        let codex_home = self.codex_home_dir();
        let (version, rpc_catalog) = match &bin {
            Some(p) => {
                tokio::join!(
                    read_cmd_version(p, "--version"),
                    Self::probe_models_via_app_server(p, &codex_home)
                )
            }
            None => (None, None),
        };
        let catalog = rpc_catalog
            .or_else(|| parse_codex_models_cache_file(&codex_home.join("models_cache.json")))
            .unwrap_or_else(builtin_codex_presets);
        if catalog.models_live
            && let Ok(mut guard) = self.cached_catalog.lock()
        {
            *guard = Some(catalog.clone());
        }
        self.build_probe_info(app_installed, bin, version, catalog)
    }

    async fn probe_fast(&self) -> HarnessInfo {
        let app_installed = Path::new("/Applications/ChatGPT.app").exists();
        let bin = self.binary();
        let catalog = self.resolve_fast_catalog();
        self.build_probe_info(app_installed, bin, None, catalog)
    }

    async fn archive_state(&self, session_id: &str) -> Result<Option<bool>> {
        let id = crate::normalize_session_id_for_prefix(Some(session_id), "codex:")
            .ok_or_else(|| anyhow!("会话编号无效"))?;
        uuid::Uuid::parse_str(&id)?;
        self.thread_flag(id, "SELECT archived FROM threads WHERE id=?1").await
    }

    async fn set_archived(&self, session_id: &str, archived: bool) -> Result<()> {
        let id = crate::normalize_session_id_for_prefix(Some(session_id), "codex:")
            .ok_or_else(|| anyhow!("会话编号无效"))?;
        uuid::Uuid::parse_str(&id)?;
        let bin = self.binary().ok_or_else(|| anyhow!("未找到 Codex"))?;
        let mut command = crate::build_native_command(&bin);
        command
            .arg(if archived { "archive" } else { "unarchive" })
            .arg(&id)
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(15), command.output()).await??;
        if !output.status.success() {
            bail!(
                "Codex 归档命令失败，退出码 {:?}",
                output.status.code()
            );
        }
        if self.archive_state(&id).await? != Some(archived) {
            bail!("Codex 命令已返回，但无法证实客户端状态");
        }
        Ok(())
    }

    async fn verify_archive_capability(&self) -> Result<String> {
        let bin = self
            .binary()
            .ok_or_else(|| anyhow!("本机未找到 Codex 可执行文件"))?;
        for subcmd in ["archive", "unarchive"] {
            let mut cmd = crate::build_native_command(&bin);
            cmd.arg(subcmd).arg("--help").kill_on_drop(true);
            let out = tokio::time::timeout(Duration::from_secs(10), cmd.output()).await??;
            if !out.status.success() {
                bail!("Codex 不支持 {subcmd} 子命令（退出码 {:?}）", out.status.code());
            }
        }
        let home = self.codex_home_dir();
        let db = home.join("state_5.sqlite");
        tokio::task::spawn_blocking(move || -> Result<()> {
            if db.is_file() {
                let conn = rusqlite::Connection::open_with_flags(
                    &db,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )?;
                conn.pragma_update(None, "query_only", true)?;
                let _: i64 = conn.query_row("SELECT COUNT(*) FROM threads", [], |r| r.get(0))?;
            }
            Ok(())
        })
        .await??;
        Ok("Codex CLI archive/unarchive 子命令与 state_5.sqlite 回读已就绪".into())
    }

    async fn run_turn(&self, req: TurnRequest, hooks: TurnHooks) -> Result<TurnResult> {
        let bin = self
            .binary()
            .ok_or_else(|| anyhow!("本机未找到 Codex 可执行文件"))?;
        if let Some(mode) = req.execution_mode {
            crate::execution_mode::validate_mode(HarnessKind::Codex, mode, req.readonly_sandbox || req.role == TurnRole::Orchestrator)?;
            crate::execution_mode::verify_cli_mode(&bin, HarnessKind::Codex, mode).await?;
        }

        let started=Instant::now();
        let existing_sid = self.exec_session(req.existing_session_id.as_deref()).await?;

        let prompt_text = if existing_sid.is_some() {
            req.prompt.as_str()
        } else {
            req.effective_new_session_prompt()
        };

        match self
            .run_turn_once(
                &bin,
                &req,
                existing_sid.as_deref(),
                prompt_text,
                &hooks,
                started,
            )
            .await?
        {
            CodexAttemptOutcome::Completed(res) => Ok(res),
            CodexAttemptOutcome::MissingSession(reason) => {
                tracing::warn!(
                    session_id = existing_sid.as_deref().unwrap_or(""),
                    "Codex 原会话不可恢复（{}），将回退到原工作目录新建会话续跑",
                    clip_error_detail(&reason, 200)
                );
                if let Some(cb) = &hooks.on_progress {
                    cb("原会话已失效或不存在，已自动在原工作目录新建会话继续执行...".into());
                }
                if hooks.is_cancelled.as_ref().is_some_and(|f| f()) {
                    return Ok(TurnResult {
                        session_id: String::new(),
                        reply_text: String::new(),
                        steps: 0,
                    });
                }
                match self
                    .run_turn_once(
                        &bin,
                        &req,
                        None,
                        req.effective_new_session_prompt(),
                        &hooks,
                        started,
                    )
                    .await?
                {
                    CodexAttemptOutcome::Completed(res) => Ok(res),
                    CodexAttemptOutcome::MissingSession(detail) => {
                        bail!(
                            "Codex 回退新建会话失败：{}",
                            clip_error_detail(&detail, 300)
                        )
                    }
                }
            }
        }
    }
}

enum CodexAttemptOutcome {
    Completed(TurnResult),
    MissingSession(String),
}

fn combine_error_detail(stream_error: Option<&str>, stderr_tail: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if let Some(s) = stream_error.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(s);
    }
    let err_tail = stderr_tail.trim();
    if !err_tail.is_empty() && !parts.contains(&err_tail) {
        parts.push(err_tail);
    }
    parts.join(" | ")
}

fn clip_error_detail(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        format!("{}...", trimmed.chars().take(max_chars).collect::<String>())
    }
}

fn is_codex_missing_session_error(detail: &str, existing_sid: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    let explicit_phrases = [
        "session not found",
        "thread not found",
        "conversation not found",
        "no rollout found",
        "rollout not found",
        "no session found",
        "no recorded session",
        "cannot find session",
        "could not find session",
        "could not find thread",
        "unknown session",
        "unknown thread",
        "invalid session",
        "invalid thread",
    ];
    if explicit_phrases.iter().any(|needle| lower.contains(needle)) {
        return true;
    }
    let sid_lower = existing_sid.trim().to_ascii_lowercase();
    let has_session_context = ["session", "thread", "conversation", "rollout"]
        .iter()
        .any(|ctx| lower.contains(ctx))
        || (!sid_lower.is_empty() && lower.contains(&sid_lower));
    let has_missing_indicator = ["not found", "does not exist", "no such", "missing"]
        .iter()
        .any(|miss| lower.contains(miss));
    has_session_context && has_missing_indicator
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[tokio::test]
    async fn timeout_stream_enforces_silence_noise_and_hard_deadlines() {
        async fn check(scenario: &str, expected: &str) {
            let mut harness = CodexHarness::new();
            harness.binary_override = Some(crate::timeout::test_support::fixture_binary().to_path_buf());
            let mut req = sample_req(TurnRole::Worker, vec![]);
            req.prompt = scenario.into();
            req.workspace_path = std::env::temp_dir();
            req.hard_timeout_sec = if scenario == "fixture-hard" { Some(1) } else { None };
            req.idle_timeout_sec = Some(1);
            let result = tokio::time::timeout(Duration::from_secs(16), harness.run_turn(req, TurnHooks::default())).await.unwrap();
            let error = result.unwrap_err().to_string();
            assert!(error.contains(expected), "{scenario}: {error}");
        }
        tokio::join!(check("fixture-silent", "静默超时"), check("fixture-noise", "静默超时"), check("fixture-hard", "最大运行上限"));
    }

    #[tokio::test]
    async fn timeout_stream_recovers_boundary_result_and_completed_lingering_process() {
        let mut harness = CodexHarness::new();
        harness.binary_override = Some(crate::timeout::test_support::fixture_binary().to_path_buf());
        for scenario in ["fixture-grace", "fixture-linger", "fixture-heartbeat", "fixture-transient-error"] {
            let mut req = sample_req(TurnRole::Worker, vec![]);
            req.prompt = scenario.into();
            req.workspace_path = std::env::temp_dir();
            req.hard_timeout_sec = Some(if scenario == "fixture-grace" { 1 } else { 15 });
            req.idle_timeout_sec = Some(1);
            let result = tokio::time::timeout(Duration::from_secs(8), harness.run_turn(req, TurnHooks::default())).await.unwrap();
            assert_eq!(result.unwrap().reply_text, "fixture complete", "{scenario}");
        }
    }

    #[tokio::test]
    async fn timeout_stream_rejects_terminal_errors_and_post_complete_events() {
        let mut harness = CodexHarness::new();
        harness.binary_override = Some(crate::timeout::test_support::fixture_binary().to_path_buf());
        for scenario in [
            "fixture-only-error",
            "fixture-turn-failed",
            "fixture-error-after-complete",
            "fixture-item-after-complete",
        ] {
            let mut req = sample_req(TurnRole::Worker, vec![]);
            req.prompt = scenario.into();
            req.workspace_path = std::env::temp_dir();
            req.hard_timeout_sec = Some(10);
            req.idle_timeout_sec = Some(2);
            let result = tokio::time::timeout(Duration::from_secs(8), harness.run_turn(req, TurnHooks::default())).await.unwrap();
            assert!(result.is_err(), "{scenario} should fail");
        }
    }

    fn sample_req(role: TurnRole, tags: Vec<String>) -> TurnRequest {
        TurnRequest {
            execution_mode: None,
            existing_session_id: None,
            title: "Codex MCP Auth Test".into(),
            prompt: "hi".into(),
            new_session_prompt: None,
            role,
            workspace_path: PathBuf::from("/tmp"),
            model: None,
            reasoning_effort: None,
            project_id: None,
            default_project: None,
            tags,
            readonly_sandbox: false,
            turn_token: None,
            hard_timeout_sec: None,
            idle_timeout_sec: None,
        }
    }

    #[test]
    fn writable_workers_default_to_full_access_on_start_and_resume() {
        let harness = CodexHarness::new();
        for sid in [None, Some("thread-123")] {
            for readonly in [false, true] {
                let mut req = sample_req(TurnRole::Worker, vec!["haro-worker".into()]);
                req.readonly_sandbox = readonly;
                let cmd = harness.configure_command(Path::new("codex"), &req, sid, "test", None);
                let args: Vec<_> = cmd.as_std().get_args().collect();
                assert_eq!(
                    args.contains(&OsStr::new("--dangerously-bypass-approvals-and-sandbox")),
                    !readonly
                );
                assert!(!args.contains(&OsStr::new("workspace-write")));
            }
        }
    }

    #[test]
    fn explicit_execution_modes_map_native_flags_for_new_and_resumed_turns() {
        let harness = CodexHarness::new();
        for sid in [None, Some("thread-123")] {
            for mode in [crate::ExecutionMode::ReadOnly, crate::ExecutionMode::Normal, crate::ExecutionMode::Auto] {
                let mut req = sample_req(TurnRole::Worker, vec![]);
                req.execution_mode = Some(mode);
                let cmd = harness.configure_command(Path::new("codex"), &req, sid, "test", None);
                let args: Vec<_> = cmd.as_std().get_args().map(|a|a.to_string_lossy().into_owned()).collect();
                assert!(!args.iter().any(|a|a.contains("dangerously")));
                if mode == crate::ExecutionMode::ReadOnly {
                    assert!(args.iter().any(|a|a==r#"sandbox_mode="read-only""#));
                    assert!(args.windows(2).any(|a|a==["-a","never"]));
                } else {
                    assert!(args.iter().any(|a|a==r#"sandbox_mode="workspace-write""#));
                    assert!(args.windows(2).any(|a|a==["-a","on-request"]));
                }
                assert_eq!(args.windows(2).any(|a|a==["--approvals-reviewer","auto-review"]), mode == crate::ExecutionMode::Auto);
            }
        }
    }

    #[test]
    fn worker_readonly_sandbox_forces_codex_read_only_mode() {
        let harness = CodexHarness::new();
        assert!(harness.supports_readonly_sandbox());
        let mut req = sample_req(TurnRole::Worker, vec![]);
        req.readonly_sandbox = true;
        let cmd = harness.configure_command(Path::new("/usr/local/bin/codex"), &req, None, "inspect", None);
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        let s_pos = args.iter().position(|a| a == "-s").expect("-s flag required");
        assert_eq!(args.get(s_pos + 1).map(String::as_str), Some("read-only"));
        assert!(args.iter().any(|a| a == r#"sandbox_mode="read-only""#));

        // 纠偏续跑（exec resume）同样必须携带 -c sandbox_mode="read-only"
        let resume_cmd = harness.configure_command(
            Path::new("/usr/local/bin/codex"),
            &req,
            Some("sid-ro-1"),
            "follow up",
            None,
        );
        let resume_args: Vec<String> = resume_cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(resume_args.iter().any(|a| a == "resume"));
        assert!(resume_args.iter().any(|a| a == r#"sandbox_mode="read-only""#));
    }

    #[test]
    fn hub_orchestrator_auto_approves_only_haro_hub_for_new_and_resume() {
        const APPROVE: &str = r#"mcp_servers.haro-hub.default_tools_approval_mode="approve""#;
        let harness = CodexHarness::with_access_token_and_url(
            std::sync::Arc::new("codex-secret".into()),
            Some("http://127.0.0.1:8787".into()),
        );
        let mcp_bin = Path::new("/Applications/Haro.app/Contents/MacOS/wecom-hub-mcp");
        let args_of = |req: &TurnRequest, sid: Option<&str>| -> Vec<String> {
            harness
                .configure_command(Path::new("/usr/local/bin/codex"), req, sid, "hi", Some(mcp_bin))
                .as_std()
                .get_args()
                .map(|a| a.to_string_lossy().to_string())
                .collect()
        };
        for tag in ["haro-owner-access", "haro-hub-access"] {
            let req = sample_req(TurnRole::Orchestrator, vec![tag.into()]);
            for sid in [None, Some("sid-1")] {
                let args = args_of(&req, sid);
                assert!(args.iter().any(|a| a == APPROVE), "tag={tag} sid={sid:?}");
                // 沙箱保持只读，且绝不出现跳过审批/危险全开开关
                assert!(args.iter().any(|a| a == r#"sandbox_mode="read-only""#));
                assert!(!args.iter().any(|a| a.contains("dangerously") || a.contains("bypass")));
                assert!(!args.iter().any(|a| a.contains("approval_policy")));
                assert!(!args.iter().any(|a| a.contains("default_tools_approval_mode") && a != APPROVE));
            }
        }
        // 非总管（含被误打标签的 worker）与无标签总管都不带
        let worker = sample_req(TurnRole::Worker, vec!["haro-owner-access".into()]);
        let plain_orch = sample_req(TurnRole::Orchestrator, vec![]);
        for req in [&worker, &plain_orch] {
            for sid in [None, Some("sid-1")] {
                assert!(!args_of(req, sid).iter().any(|a| a.contains("approval_mode")));
            }
        }
    }

    #[test]
    fn owner_orchestrator_gets_scoped_mcp_token_and_override_while_worker_is_stripped() {
        let harness = CodexHarness::with_access_token_and_url(
            std::sync::Arc::new("codex-secret".into()),
            Some("http://127.0.0.1:8787".into()),
        );
        let owner_req = sample_req(TurnRole::Orchestrator, vec!["haro-owner-access".into()]);
        let mcp_bin = Path::new("/Applications/Haro.app/Contents/MacOS/wecom-hub-mcp");
        let owner_cmd = harness.configure_command(
            Path::new("/usr/local/bin/codex"),
            &owner_req,
            None,
            "hi",
            Some(mcp_bin),
        );
        let owner_std = owner_cmd.as_std();
        let owner_envs: Vec<_> = owner_std.get_envs().collect();
        assert!(owner_envs.contains(&(OsStr::new("HARO_HUB_TOKEN"), Some(OsStr::new("codex-secret")))));
        assert!(owner_envs.contains(&(OsStr::new("HARO_HUB_URL"), Some(OsStr::new("http://127.0.0.1:8787")))));
        assert!(owner_envs.contains(&(OsStr::new("HARO_HUB_MCP_SOCK"), None)));
        let args: Vec<_> = owner_std
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.iter().any(|a| a.contains("mcp_servers.haro-hub.command=")));
        assert!(args.iter().any(|a| a.contains("HARO_HUB_TOKEN")));

        // Even if a worker somehow got tagged, worker role never receives owner credentials.
        let worker_req = sample_req(TurnRole::Worker, vec!["haro-owner-access".into()]);
        let worker_cmd = harness.configure_command(
            Path::new("/usr/local/bin/codex"),
            &worker_req,
            None,
            "hi",
            Some(mcp_bin),
        );
        let worker_envs: Vec<_> = worker_cmd.as_std().get_envs().collect();
        for key in haro_core::hub_env::CREDENTIAL_KEYS {
            assert!(worker_envs.contains(&(OsStr::new(key), None)), "worker inherited {key}");
        }
        assert!(worker_envs.contains(&(OsStr::new("HARO_HUB_TOKEN"), None)));
        assert!(worker_envs.contains(&(OsStr::new("HARO_HUB_URL"), None)));
        assert!(worker_envs.contains(&(OsStr::new("HARO_HUB_MCP_SOCK"), None)));
        let worker_args: Vec<_> = worker_cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(!worker_args.iter().any(|a| a.contains("HARO_HUB_TOKEN")));
    }

    #[tokio::test]
    async fn archive_state_reads_sqlite_from_codex_home() {
        let tmp = std::env::temp_dir().join(format!("codex-archive-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let sid = "01a264c2-26d8-7b10-b277-cb9efdc8d97e";
        let db = tmp.join("state_5.sqlite");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, archived INTEGER NOT NULL, source TEXT NOT NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, archived, source) VALUES (?1, 1, 'vscode'), ('cli-thread', 0, 'exec')",
            [sid],
        )
        .unwrap();
        drop(conn);

        let mut harness = CodexHarness::new();
        harness.codex_home_override = Some(tmp.clone());
        assert_eq!(harness.archive_state(&format!("codex:{sid}")).await.unwrap(), Some(true));
        assert_eq!(harness.exec_session(Some(&format!("codex:{sid}"))).await.unwrap(), None);
        assert_eq!(harness.exec_session(Some("codex:cli-thread")).await.unwrap().as_deref(), Some("cli-thread"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_turn_handles_over_64kb_stderr_without_deadlock() {
        use std::os::unix::fs::PermissionsExt;

        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("codex-stderr-test-{}-{uniq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let fake_codex = tmp.join("fake-codex.sh");
        let script = r#"#!/bin/sh
python3 - <<'PY'
import sys, json
sys.stderr.write("ERR_CHUNK_" * 20000)
sys.stderr.flush()
print(json.dumps({"type": "thread.started", "thread_id": "thread-stderr-ok"}))
print(json.dumps({"type": "item.completed", "item": {"type": "agent_message", "text": "stderr 排空正常完成"}}))
sys.stdout.flush()
PY
"#;
        std::fs::write(&fake_codex, script).unwrap();
        let mut perms = std::fs::metadata(&fake_codex).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_codex, perms).unwrap();

        let mut harness = CodexHarness::new();
        harness.binary_override = Some(fake_codex);

        let res = tokio::time::timeout(
            Duration::from_secs(5),
            harness.run_turn(sample_req(TurnRole::Worker, vec![]), TurnHooks::default()),
        )
        .await
        .expect("Codex run_turn must not deadlock on >64KB stderr")
        .unwrap();

        assert_eq!(res.session_id, "codex:thread-stderr-ok");
        assert_eq!(res.reply_text, "stderr 排空正常完成");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn private_deadlines() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("fake-private-{}", uuid::Uuid::new_v4()));
        for (delay, budget, tail, ok) in [
            (91, 180, "exit 0", true),
            (0, 1, "sleep 20 & wait", true),
            (0, 2, "exit 7", false),
            (3, 1, "exit 0", false),
            (0, 1, "no_completion", false),
            (0, 1, "progress", false),
        ] {
            let mut script = format!("#!/bin/sh\nsleep {delay}\n");
            script.push_str(
                r#"echo '{"type":"item.completed","item":{"type":"agent_message","text":"answer"}}'
"#,
            );
            if tail == "progress" {
                script.push_str("echo '{\"type\":\"item.started\"}'\n");
            }
            if tail != "no_completion" {
                script.push_str("echo '{\"type\":\"turn.completed\"}'\n");
            }
            script.push_str(if tail == "no_completion" {
                "exec 1>&-; exec sleep 20"
            } else if tail == "progress" {
                "exit 0"
            } else {
                tail
            });
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            let mut h = CodexHarness::new();
            h.binary_override = Some(path.clone());
            let mut req = sample_req(TurnRole::Orchestrator, vec!["haro-private-turn".into()]);
            req.hard_timeout_sec = Some(budget);
            let clock = Instant::now();
            let r = h.run_turn(req, TurnHooks::default()).await;
            if delay == 91 {
                assert!(clock.elapsed().as_secs() > 90);
            } else {
                assert!(clock.elapsed() < Duration::from_secs(8));
            }
            assert_eq!(r.is_ok(), ok, "{tail} {delay}");
            if ok {
                assert_eq!(r.unwrap().reply_text, "answer");
            }
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn configure_command_injects_model_and_reasoning_effort_for_new_and_resume() {
        let harness = CodexHarness::new();

        // 1. 新建任务带 model + reasoning_effort
        let mut req = sample_req(TurnRole::Worker, vec![]);
        req.model = Some("gpt-6.3-astra".into());
        req.reasoning_effort = Some("xhigh".into());
        let cmd = harness.configure_command(
            Path::new("/usr/local/bin/codex"),
            &req,
            None,
            "do work",
            None,
        );
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.windows(2).any(|w| w == ["-m", "gpt-6.3-astra"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["-c", r#"model_reasoning_effort="xhigh""#]));

        // 2. resume 续接同样保留 model + reasoning_effort
        let resume_cmd = harness.configure_command(
            Path::new("/usr/local/bin/codex"),
            &req,
            Some("thread-123"),
            "continue",
            None,
        );
        let resume_args: Vec<String> = resume_cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(resume_args.starts_with(&["exec".into(), "resume".into(), "thread-123".into()]));
        assert!(resume_args.windows(2).any(|w| w == ["-m", "gpt-6.3-astra"]));
        assert!(resume_args
            .windows(2)
            .any(|w| w == ["-c", r#"model_reasoning_effort="xhigh""#]));

        // 3. 未传模型或含非法注入字符时，不注入 -m / -c
        let mut bad_req = sample_req(TurnRole::Worker, vec![]);
        bad_req.model = Some("bad model\n".into());
        bad_req.reasoning_effort = Some("-bad".into());
        let bad_cmd = harness.configure_command(
            Path::new("/usr/local/bin/codex"),
            &bad_req,
            None,
            "hi",
            None,
        );
        let bad_args: Vec<String> = bad_cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(!bad_args.iter().any(|a| a == "-m"));
        assert!(!bad_args.iter().any(|a| a.contains("model_reasoning_effort")));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_reads_app_server_model_list_and_falls_back_to_models_cache() {
        use std::os::unix::fs::PermissionsExt;

        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("codex-probe-test-{}-{uniq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        std::fs::write(
            tmp.join("models_cache.json"),
            serde_json::json!({
                "models": [
                    {
                        "slug": "gpt-cache-visible",
                        "display_name": "GPT Cache Visible",
                        "visibility": "list",
                        "default_reasoning_level": "low",
                        "supported_reasoning_levels": [
                            {"effort": "low", "description": "fast"},
                            {"effort": "high", "description": "deep"}
                        ]
                    },
                    {
                        "slug": "gpt-cache-hidden",
                        "display_name": "Hidden",
                        "visibility": "hide"
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

        // fake codex script: prints version on --version, speaks app-server JSON-RPC with configWarning noise
        let fake_codex = tmp.join("fake-codex");
        std::fs::write(
            &fake_codex,
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "codex-cli 0.177.4"
  exit 0
fi
if [ "$1" = "app-server" ]; then
  exec python3 -c '
import sys, json
for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"id": mid, "result": {"userAgent": "test"}}), flush=True)
    elif m == "model/list":
        print(json.dumps({"method": "configWarning", "params": {"summary": "warn"}}), flush=True)
        print(json.dumps({
            "id": mid,
            "result": {
                "data": [
                    {
                        "id": "gpt-6.3-astra",
                        "model": "gpt-6.3-astra",
                        "displayName": "GPT-6.3-Astra",
                        "description": "Main",
                        "hidden": False,
                        "isDefault": True,
                        "defaultReasoningEffort": "medium",
                        "supportedReasoningEfforts": [
                            {"reasoningEffort": "low", "description": "fast"},
                            {"reasoningEffort": "persistent", "description": "long"}
                        ]
                    },
                    {
                        "id": "gpt-hidden",
                        "model": "gpt-hidden",
                        "hidden": True
                    }
                ]
            }
        }), flush=True)
        break
'
fi
"#,
        )
        .unwrap();
        let mut perms = std::fs::metadata(&fake_codex).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_codex, perms).unwrap();

        let mut harness = CodexHarness::new();
        harness.codex_home_override = Some(tmp.clone());
        harness.binary_override = Some(fake_codex);

        // Cold probe_fast reads local models_cache.json without spawning fake_codex
        let fast = harness.probe_fast().await;
        assert_eq!(fast.model_source, "local_cache");
        assert!(fast.models_live);
        assert_eq!(fast.models.len(), 1);
        assert_eq!(fast.models[0].id, "gpt-cache-visible");
        assert_eq!(fast.models[0].supported_efforts.len(), 2);

        // Full probe runs app-server RPC and updates live cache
        let live = harness.probe().await;
        assert_eq!(live.version.as_deref(), Some("codex-cli 0.177.4"));
        assert_eq!(live.model_source, "live_rpc");
        assert!(live.models_live);
        assert_eq!(live.models.len(), 1);
        assert_eq!(live.models[0].id, "gpt-6.3-astra");
        assert_eq!(live.default_model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(live.models[0].supported_efforts[1].id, "persistent");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_turn_falls_back_when_resume_thread_missing_and_fails_on_non_missing_error() {
        use std::os::unix::fs::PermissionsExt;

        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("codex-resume-fb-{}-{uniq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let fake_codex = tmp.join("fake-codex-resume.sh");
        let script = r#"#!/bin/sh
if [ "$1" = "exec" ] && [ "$2" = "resume" ] && [ "$3" = "missing-thread-1" ]; then
  echo "Error: thread not found: missing-thread-1" >&2
  exit 1
fi
if [ "$1" = "exec" ] && [ "$2" = "resume" ] && [ "$3" = "auth-fail-thread" ]; then
  echo "Error: 401 unauthorized token expired" >&2
  exit 1
fi
python3 - "$@" <<'PY'
import sys, json
prompt = sys.argv[-1]
print(json.dumps({"type": "thread.started", "thread_id": "fresh-thread-2"}))
print(json.dumps({"type": "item.completed", "item": {"type": "agent_message", "text": "FALLBACK_OK:" + prompt}}))
sys.stdout.flush()
PY
"#;
        std::fs::write(&fake_codex, script).unwrap();
        let mut perms = std::fs::metadata(&fake_codex).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_codex, perms).unwrap();

        let mut harness = CodexHarness::new();
        harness.binary_override = Some(fake_codex);

        let progress_notes = Arc::new(Mutex::new(Vec::<String>::new()));
        let progress_clone = progress_notes.clone();
        let mut req = sample_req(TurnRole::Worker, vec![]);
        req.workspace_path = tmp.clone();
        req.existing_session_id = Some("codex:missing-thread-1".into());
        req.prompt = "原会话续跑提示".into();
        req.new_session_prompt = Some("完整上下文回退提示".into());

        let res = harness
            .run_turn(
                req,
                TurnHooks {
                    on_progress: Some(Arc::new(move |msg| {
                        progress_clone.lock().unwrap().push(msg);
                    })),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(res.session_id, "codex:fresh-thread-2");
        assert!(res.reply_text.contains("FALLBACK_OK:完整上下文回退提示"));
        assert!(
            progress_notes
                .lock()
                .unwrap()
                .iter()
                .any(|m| m.contains("原会话已失效或不存在"))
        );

        // 非“会话缺失”的鉴权/网络错误绝不能静默新建会话，必须如实报错
        let mut auth_req = sample_req(TurnRole::Worker, vec![]);
        auth_req.workspace_path = tmp.clone();
        auth_req.existing_session_id = Some("codex:auth-fail-thread".into());
        auth_req.prompt = "继续".into();
        auth_req.new_session_prompt = Some("不应触发".into());
        let err = harness
            .run_turn(auth_req, TurnHooks::default())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("401 unauthorized"));

        // 误判防护：404 / 模型不存在 / command not found 等非会话缺失错误不得触发重建
        assert!(!is_codex_missing_session_error("HTTP 404 Not Found", "thread-1"));
        assert!(!is_codex_missing_session_error(
            "The model `gpt-999` does not exist",
            "thread-1"
        ));
        assert!(!is_codex_missing_session_error(
            "sh: foo: command not found",
            "thread-1"
        ));
        assert!(is_codex_missing_session_error(
            "Error: thread-1 does not exist",
            "thread-1"
        ));
        assert!(is_codex_missing_session_error(
            "No rollout found for session",
            "thread-1"
        ));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn gatekeeper_alias_prefers_gpt_6_luna_and_never_falls_back_to_expensive_model() {
        let mk = |id: &str| ModelOption {
            id: id.into(),
            label: id.into(),
            family: "codex".into(),
            description: String::new(),
            is_default: false,
            supported_efforts: vec![],
            default_effort: None,
        };
        let models = vec![mk("gpt-6.3-astra"), mk("gpt-5.6-luna"), mk("gpt-6-luna")];
        assert_eq!(
            select_codex_gatekeeper_model("mini", &models).unwrap(),
            "gpt-6-luna"
        );
        assert_eq!(
            select_codex_gatekeeper_model("luna", &models).unwrap(),
            "gpt-6-luna"
        );
        assert_eq!(
            select_codex_gatekeeper_model("gpt-6.2-sol", &models).unwrap(),
            "gpt-6.2-sol"
        );
        assert!(select_codex_gatekeeper_model("mini", &[mk("gpt-6.3-astra")]).is_err());
    }
}
