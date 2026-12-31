use crate::{
    find_in_path, format_effort_label, read_cmd_version, Harness, TurnHooks, TurnRequest,
    TurnResult, TurnRole,
};
use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use haro_core::{
    sanitize_model_or_effort_for_cli, EffortOption, HarnessInfo, HarnessKind, ModelOption,
};

pub fn claude_binary_path() -> Option<PathBuf> {
    let home = haro_core::host_home_dir_string();
    let local_bin = PathBuf::from(home)
        .join(".local")
        .join("bin")
        .join("claude")
        .to_string_lossy()
        .to_string();
    find_in_path(&[&local_bin, "/opt/homebrew/bin/claude", "claude"])
}

#[derive(Debug, Clone)]
struct ClaudeModelCatalog {
    models: Vec<ModelOption>,
    default_model: Option<String>,
    model_source: String,
    models_live: bool,
}

fn parse_claude_model_entry(item: &Value, default_id: Option<&str>) -> Option<ModelOption> {
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    let description = item
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let family = item
        .pointer("/runtime/family")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("claude")
        .to_string();

    let thinking_type = item
        .pointer("/thinking/type")
        .and_then(Value::as_str)
        .unwrap_or("effort");
    let mut supported_efforts = Vec::new();
    if thinking_type != "none" {
        if let Some(opts) = item
            .pointer("/thinking/effort_options")
            .and_then(Value::as_array)
        {
            for opt in opts {
                if let Some(eid) = opt
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let desc = opt
                        .pointer("/tooltip/content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    supported_efforts.push(EffortOption {
                        id: eid.to_string(),
                        label: format_effort_label(eid),
                        description: desc,
                    });
                }
            }
        } else if let Some(levels) = item
            .pointer("/runtime/effort_levels")
            .and_then(Value::as_array)
        {
            for lv in levels {
                if let Some(eid) = lv.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    supported_efforts.push(EffortOption {
                        id: eid.to_string(),
                        label: format_effort_label(eid),
                        description: String::new(),
                    });
                }
            }
        }
    }

    let default_effort = if supported_efforts.is_empty() {
        None
    } else {
        item.pointer("/runtime/default_effort")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };

    Some(ModelOption {
        id: id.to_string(),
        label: name.to_string(),
        family,
        description,
        is_default: default_id.is_some_and(|d| d == id),
        supported_efforts,
        default_effort,
    })
}

fn claude_alias_options() -> Vec<ModelOption> {
    let std_efforts: Vec<EffortOption> = ["low", "medium", "high", "xhigh", "max"]
        .into_iter()
        .map(|id| EffortOption {
            id: id.into(),
            label: format_effort_label(id),
            description: String::new(),
        })
        .collect();
    [
        ("opus", "Opus（别名 · 最新旗舰）", "opus"),
        ("sonnet", "Sonnet（别名 · 最新均衡）", "sonnet"),
        ("fable", "Fable（别名 · 复杂推理）", "fable"),
        ("haiku", "Haiku（别名 · 极速轻量）", "haiku"),
    ]
    .into_iter()
    .map(|(id, label, family)| ModelOption {
        id: id.into(),
        label: label.into(),
        family: family.into(),
        description: "Claude Code 官方快捷别名".into(),
        is_default: false,
        supported_efforts: std_efforts.clone(),
        default_effort: Some("medium".into()),
    })
    .collect()
}

fn merge_claude_aliases(models: &mut Vec<ModelOption>) {
    let existing: HashSet<String> = models.iter().map(|m| m.id.clone()).collect();
    for alias in claude_alias_options() {
        if !existing.contains(&alias.id) {
            models.push(alias);
        }
    }
}

fn read_claude_catalog_from_dir(claude_home: &Path) -> Option<ClaudeModelCatalog> {
    let cat_dir = claude_home.join("cache/model-catalog");
    let entries = std::fs::read_dir(&cat_dir).ok()?;
    let mut published_files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let mut ccd_files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !name.ends_with(".json") || name.ends_with(".headless-failed.json") || name == "published-floor.json" {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if name.starts_with("published-") {
            published_files.push((mtime, path));
        } else if name.ends_with("-ccd.json") {
            ccd_files.push((mtime, path));
        }
    }
    published_files.sort_by_key(|a| std::cmp::Reverse(a.0));
    ccd_files.sort_by_key(|a| std::cmp::Reverse(a.0));

    for (_, path) in published_files {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(cc) = val.pointer("/document/surfaces/cc") else {
            continue;
        };
        let default_id = cc
            .pointer("/model_selector_state/0/model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let configs = cc
            .get("model_selector_config")
            .and_then(Value::as_array);
        let model_arr = configs.and_then(|arr| {
            arr.iter()
                .find(|c| c.get("id").and_then(Value::as_str) == Some("cc"))
                .or_else(|| arr.first())
                .and_then(|c| c.get("models"))
                .and_then(Value::as_array)
        });
        if let Some(items) = model_arr {
            let mut models: Vec<ModelOption> = items
                .iter()
                .filter_map(|m| parse_claude_model_entry(m, default_id))
                .collect();
            if !models.is_empty() {
                if !models.iter().any(|m| m.is_default) {
                    models[0].is_default = true;
                }
                let def = models
                    .iter()
                    .find(|m| m.is_default)
                    .map(|m| m.id.clone());
                merge_claude_aliases(&mut models);
                return Some(ClaudeModelCatalog {
                    models,
                    default_model: def,
                    model_source: "local_cache".into(),
                    models_live: true,
                });
            }
        }
    }

    for (_, path) in ccd_files {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let default_id = val
            .pointer("/catalog/state/model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(items) = val.pointer("/catalog/config/models").and_then(Value::as_array) {
            let mut models: Vec<ModelOption> = items
                .iter()
                .filter_map(|m| parse_claude_model_entry(m, default_id))
                .collect();
            if !models.is_empty() {
                if !models.iter().any(|m| m.is_default) {
                    models[0].is_default = true;
                }
                let def = models
                    .iter()
                    .find(|m| m.is_default)
                    .map(|m| m.id.clone());
                merge_claude_aliases(&mut models);
                return Some(ClaudeModelCatalog {
                    models,
                    default_model: def,
                    model_source: "local_cache".into(),
                    models_live: true,
                });
            }
        }
    }

    None
}

fn builtin_claude_presets() -> ClaudeModelCatalog {
    let std_efforts: Vec<EffortOption> = ["low", "medium", "high", "xhigh", "max"]
        .into_iter()
        .map(|id| EffortOption {
            id: id.into(),
            label: format_effort_label(id),
            description: String::new(),
        })
        .collect();
    let mut models = vec![
        ModelOption {
            id: "claude-opus-5-5".into(),
            label: "Opus 5.5".into(),
            family: "opus".into(),
            description: "主力旗舰推理与开发".into(),
            is_default: true,
            supported_efforts: std_efforts.clone(),
            default_effort: Some("medium".into()),
        },
        ModelOption {
            id: "claude-sonnet-5-5".into(),
            label: "Sonnet 5.5".into(),
            family: "sonnet".into(),
            description: "高速高性价比开发".into(),
            is_default: false,
            supported_efforts: std_efforts.clone(),
            default_effort: Some("medium".into()),
        },
        ModelOption {
            id: "claude-fable-5-2".into(),
            label: "Fable 5.2".into(),
            family: "fable".into(),
            description: "超深复杂度问题攻坚".into(),
            is_default: false,
            supported_efforts: std_efforts.clone(),
            default_effort: Some("medium".into()),
        },
        ModelOption {
            id: "claude-haiku-5-5".into(),
            label: "Haiku 5.5".into(),
            family: "haiku".into(),
            description: "极速轻量问答".into(),
            is_default: false,
            supported_efforts: std_efforts,
            default_effort: Some("medium".into()),
        },
    ];
    merge_claude_aliases(&mut models);
    ClaudeModelCatalog {
        models,
        default_model: Some("claude-opus-5-5".into()),
        model_source: "preset".into(),
        models_live: false,
    }
}

pub struct ClaudeCodeHarness {
    #[cfg(test)]
    claude_home_override: Option<PathBuf>,
    #[cfg(test)]
    binary_override: Option<PathBuf>,
}

impl Default for ClaudeCodeHarness {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeCodeHarness {
    pub fn new() -> Self {
        Self {
            #[cfg(test)]
            claude_home_override: None,
            #[cfg(test)]
            binary_override: None,
        }
    }

    fn binary(&self) -> Option<PathBuf> {
        #[cfg(test)]
        if let Some(bin) = &self.binary_override {
            return Some(bin.clone());
        }
        claude_binary_path()
    }

    fn claude_home_dir(&self) -> PathBuf {
        #[cfg(test)]
        if let Some(dir) = &self.claude_home_override {
            return dir.clone();
        }
        std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| haro_core::host_home_dir().unwrap_or_default().join(".claude"))
    }

    fn read_catalog(&self) -> ClaudeModelCatalog {
        read_claude_catalog_from_dir(&self.claude_home_dir())
            .unwrap_or_else(builtin_claude_presets)
    }

    fn configure_command(
        &self,
        bin: &Path,
        req: &TurnRequest,
        existing_sid: Option<&str>,
        prompt_text: &str,
    ) -> Command {
        let mut cmd = crate::build_native_command(bin);
        for key in haro_core::hub_env::CREDENTIAL_KEYS { cmd.env_remove(key); }
        cmd.env_remove("HARO_HUB_TOKEN")
            .env_remove("HARO_HUB_URL")
            .env_remove("HARO_HUB_MCP_SOCK")
            .env_remove("HARO_HUB_TURN_TOKEN")
            .current_dir(&req.workspace_path);
        if req.role == TurnRole::Orchestrator && req.tags.iter().any(|tag| tag == "haro-owner-access") { cmd.env("HARO_HUB_OWNER_TOOLS", "1"); }
        let ssh_env = haro_core::resolve_active_ssh_env();
        haro_core::apply_ssh_env_to_tokio_command(&mut cmd, ssh_env.as_ref());
        cmd.arg("-p")
            .arg(prompt_text)
            .arg("--output-format")
            .arg("stream-json")
            .arg("--verbose");
        if let Some(mode) = req.execution_mode {
            match mode {
                crate::ExecutionMode::ReadOnly => { cmd.args(["--permission-mode", "plan", "--tools", "Read,Glob,Grep", "--strict-mcp-config"]); }
                crate::ExecutionMode::Normal => { cmd.args(["--permission-mode", "default"]); }
                crate::ExecutionMode::Auto => { cmd.args(["--permission-mode", "auto"]); }
            }
        } else if req.role == TurnRole::Worker {
            if req.readonly_sandbox {
                // 白名单物理只读工具 + 严格 MCP 隔离，阻断写入/命令执行/子代理及本机外部写能力 MCP
                cmd.arg("--permission-mode")
                    .arg("plan")
                    .arg("--tools")
                    .arg("Read,Glob,Grep")
                    .arg("--strict-mcp-config");
            } else {
                cmd.arg("--permission-mode").arg("acceptEdits");
            }
        }
        if let Some(model) = sanitize_model_or_effort_for_cli(req.model.as_deref()) {
            cmd.arg("--model").arg(model);
        }
        if let Some(effort) = sanitize_model_or_effort_for_cli(req.reasoning_effort.as_deref()) {
            cmd.arg("--effort").arg(effort);
        }
        if let Some(sid) = existing_sid {
            cmd.arg("--resume").arg(sid);
        }
        cmd.stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd
    }

    fn build_probe_info(
        &self,
        app_installed: bool,
        bin: Option<PathBuf>,
        version: Option<String>,
        catalog: ClaudeModelCatalog,
    ) -> HarnessInfo {
        let available = bin.is_some();
        HarnessInfo {
            kind: HarnessKind::ClaudeCode,
            display_name: "Claude Code".into(),
            available,
            app_installed,
            binary_path: bin.map(|p| p.to_string_lossy().to_string()),
            version,
            capabilities: vec![
                "长上下文重构".into(),
                "代码评审".into(),
                "原生会话续接".into(),
                "总管 / 干活双支持".into(),
            ],
            note: if available {
                "已检测到 Claude Code CLI，支持流式进度与多轮会话续接".into()
            } else {
                "未检测到 claude CLI（通常位于 ~/.local/bin/claude）".into()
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
    ) -> Result<ClaudeAttemptOutcome> {
        let mut cmd = self.configure_command(bin, req, existing_sid, prompt_text);

        let mut child = cmd.spawn()?;
        let stdout = child.stdout.take().unwrap();
        let stderr_task = crate::spawn_stderr_drain_bounded(child.stderr.take(), 16 * 1024);
        let mut reader = BufReader::new(stdout).lines();

        let mut session_id = existing_sid.unwrap_or_default().to_string();
        let mut final_text = String::new();
        let mut stream_error: Option<String> = None;
        let mut result_is_error = false;
        let mut steps = 0usize;
        let start = started;
        let mut last_activity = Instant::now();
        let mut deadline = crate::timeout::TurnDeadline::new(req.hard_timeout_sec, req.idle_timeout_sec, req.role);
        let mut finished: Option<Instant> = None;
        let mut forced = false;
        let mut eof = false;

        loop {
            if hooks.is_cancelled.as_ref().is_some_and(|f| f()) {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stderr_task.abort();
                return Ok(ClaudeAttemptOutcome::Completed(TurnResult {
                    session_id: format!("claude:{session_id}"),
                    reply_text: String::new(),
                    steps,
                }));
            }
            if finished.is_some_and(|t| t.elapsed() >= Duration::from_secs(3)) {
                if child.try_wait()?.is_none() {
                    let killed = child.kill().await.is_ok();
                    let _ = child.wait().await;
                    forced = killed;
                }
                break;
            }
            if finished.is_none()
                && let Some(reason) = deadline.expired(start.elapsed(), last_activity.elapsed())
            {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stderr_task.abort();
                let message = deadline.message(reason, "Claude Code", start.elapsed(), last_activity.elapsed(), steps);
                tracing::warn!(?reason, steps, elapsed_sec = start.elapsed().as_secs(), "{message}");
                bail!("{message}");
            }

            if eof {
                if child.try_wait()?.is_some() { break; }
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
            match tokio::time::timeout(Duration::from_millis(500), reader.next_line()).await {
                Ok(Ok(Some(line))) => {
                    if let Ok(ev) = serde_json::from_str::<Value>(&line) {
                        if crate::timeout::stream_activity(&ev, false) { last_activity = Instant::now(); }
                        if let Some(sid) = ev.get("session_id").and_then(Value::as_str)
                            && session_id.is_empty()
                            && !sid.is_empty()
                        {
                            session_id = sid.to_string();
                            if let Some(cb) = &hooks.on_session_ready {
                                cb(format!("claude:{session_id}"));
                            }
                        }
                        match ev.get("type").and_then(Value::as_str).unwrap_or("") {
                            "assistant" => {
                                steps += 1;
                                if let Some(cb) = &hooks.on_step {
                                    cb(steps);
                                }
                            }
                            "error" => {
                                // Only lock in failure if an error arrives after `result`.
                                // Transient mid-stream errors can recover when a later `result` succeeds.
                                if finished.is_some() {
                                    result_is_error = true;
                                }
                                if let Some(msg) = ev
                                    .pointer("/error/message")
                                    .or_else(|| ev.get("message"))
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    stream_error = Some(msg.to_string());
                                }
                            }
                            "result" => {
                                finished.get_or_insert_with(Instant::now);
                                let is_err = ev
                                    .get("is_error")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false);
                                if is_err {
                                    result_is_error = true;
                                    let joined_errs = ev
                                        .get("errors")
                                        .and_then(Value::as_array)
                                        .map(|arr| {
                                            arr.iter()
                                                .filter_map(Value::as_str)
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                                .collect::<Vec<_>>()
                                                .join("; ")
                                        })
                                        .filter(|s| !s.is_empty());
                                    if let Some(msg) = joined_errs.or_else(|| {
                                        ev.get("result")
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(str::to_string)
                                    }) {
                                        stream_error = Some(msg);
                                    }
                                } else if let Some(text) = ev.get("result").and_then(Value::as_str)
                                {
                                    final_text = text.trim().to_string();
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Ok(Ok(None)) => eof = true,
                Ok(Err(err)) => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    stderr_task.abort();
                    return Err(err.into());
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
        let exit_failed = wait_status.as_ref().is_ok_and(|s| !s.success());
        let exit_code = wait_status.as_ref().ok().and_then(|s| s.code());
        let combined_err = combine_claude_error(stream_error.as_deref(), &stderr_tail);

        if (exit_failed && !forced) || result_is_error || (stream_error.is_some() && final_text.is_empty()) {
            if let Some(sid) = existing_sid
                && steps == 0
                && (final_text.is_empty() || result_is_error)
                && is_claude_missing_session_error(&combined_err, sid)
            {
                return Ok(ClaudeAttemptOutcome::MissingSession(combined_err));
            }
            if !combined_err.is_empty() {
                tracing::warn!(code = ?exit_code, "Claude Code 进程异常退出: {combined_err}");
            }
            if final_text.is_empty() || result_is_error {
                let summary = if combined_err.is_empty() {
                    format!("Claude Code 进程异常退出（退出码 {exit_code:?}）")
                } else {
                    format!(
                        "Claude Code 进程异常退出（退出码 {exit_code:?}）：{}",
                        clip_claude_error(&combined_err, 300)
                    )
                };
                bail!("{summary}");
            }
        }

        Ok(ClaudeAttemptOutcome::Completed(TurnResult {
            session_id: format!("claude:{session_id}"),
            reply_text: final_text,
            steps: steps.max(1),
        }))
    }
}

#[async_trait]
impl Harness for ClaudeCodeHarness {
    fn capabilities(&self) -> crate::HarnessCapabilities {
        crate::HarnessCapabilities { readonly_sandbox: self.supports_readonly_sandbox(), archive_sync: false, stateless_gatekeeper: true }
    }
    fn available_locally(&self) -> bool { claude_binary_path().is_some() }

    async fn run_gatekeeper(&self, model: &str, prompt: &str) -> Result<String> {
        let bin=self.binary().ok_or_else(||anyhow!("未安装 Claude Code"))?;
        crate::gatekeeper::run_cli(HarnessKind::ClaudeCode,&bin,model,prompt).await
    }
    fn kind(&self) -> HarnessKind {
        HarnessKind::ClaudeCode
    }

    fn supports_readonly_sandbox(&self) -> bool {
        true
    }

    async fn probe(&self) -> HarnessInfo {
        let app_installed = Path::new("/Applications/Claude.app").exists();
        let bin = self.binary();
        let version = match &bin {
            Some(p) => read_cmd_version(p, "--version").await,
            None => None,
        };
        let catalog = self.read_catalog();
        self.build_probe_info(app_installed, bin, version, catalog)
    }

    async fn probe_fast(&self) -> HarnessInfo {
        let app_installed = Path::new("/Applications/Claude.app").exists();
        let bin = self.binary();
        let catalog = self.read_catalog();
        self.build_probe_info(app_installed, bin, None, catalog)
    }

    async fn run_turn(&self, req: TurnRequest, hooks: TurnHooks) -> Result<TurnResult> {
        let started = Instant::now();
        let bin = self
            .binary()
            .ok_or_else(|| anyhow!("本机未找到 Claude Code 可执行文件"))?;
        if let Some(mode) = req.execution_mode {
            crate::execution_mode::validate_mode(HarnessKind::ClaudeCode, mode, req.readonly_sandbox)?;
            crate::execution_mode::verify_cli_mode(&bin, HarnessKind::ClaudeCode, mode).await?;
        }

        let existing_sid = crate::normalize_session_id_for_prefix(
            req.existing_session_id.as_deref(),
            "claude:",
        );

        let prompt_text = if existing_sid.is_some() {
            req.prompt.as_str()
        } else {
            req.effective_new_session_prompt()
        };

        match self
            .run_turn_once(&bin, &req, existing_sid.as_deref(), prompt_text, &hooks, started)
            .await?
        {
            ClaudeAttemptOutcome::Completed(res) => Ok(res),
            ClaudeAttemptOutcome::MissingSession(reason) => {
                tracing::warn!(
                    session_id = existing_sid.as_deref().unwrap_or(""),
                    "Claude Code 原会话不可恢复（{}），将回退到原工作目录新建会话续跑",
                    clip_claude_error(&reason, 200)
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
                    ClaudeAttemptOutcome::Completed(res) => Ok(res),
                    ClaudeAttemptOutcome::MissingSession(detail) => {
                        bail!(
                            "Claude Code 回退新建会话失败：{}",
                            clip_claude_error(&detail, 300)
                        )
                    }
                }
            }
        }
    }
}

enum ClaudeAttemptOutcome {
    Completed(TurnResult),
    MissingSession(String),
}

fn combine_claude_error(stream_error: Option<&str>, stderr_tail: &str) -> String {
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

fn clip_claude_error(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        format!("{}...", trimmed.chars().take(max_chars).collect::<String>())
    }
}

fn is_claude_missing_session_error(detail: &str, existing_sid: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    let explicit_phrases = [
        "no conversation found",
        "session not found",
        "conversation not found",
        "session id not found",
        "could not find session",
        "cannot find session",
        "unknown session",
        "invalid session",
    ];
    if explicit_phrases.iter().any(|needle| lower.contains(needle)) {
        return true;
    }
    let sid_lower = existing_sid.trim().to_ascii_lowercase();
    let has_session_context = ["session", "conversation"]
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

    #[tokio::test]
    async fn timeout_stream_enforces_silence_noise_and_hard_deadlines() {
        async fn check(scenario: &str, expected: &str) {
            let mut harness = ClaudeCodeHarness::new();
            harness.binary_override = Some(crate::timeout::test_support::fixture_binary().to_path_buf());
            let mut req = sample_req(TurnRole::Worker);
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
        let mut harness = ClaudeCodeHarness::new();
        harness.binary_override = Some(crate::timeout::test_support::fixture_binary().to_path_buf());
        for scenario in ["fixture-grace", "fixture-linger", "fixture-heartbeat", "fixture-transient-error"] {
            let mut req = sample_req(TurnRole::Worker);
            req.prompt = scenario.into();
            req.workspace_path = std::env::temp_dir();
            req.hard_timeout_sec = Some(if scenario == "fixture-grace" { 1 } else { 15 });
            req.idle_timeout_sec = Some(1);
            let result = tokio::time::timeout(Duration::from_secs(8), harness.run_turn(req, TurnHooks::default())).await.unwrap();
            assert_eq!(result.unwrap().reply_text, "fixture complete", "{scenario}");
        }
    }

    #[tokio::test]
    async fn timeout_stream_rejects_only_error_and_error_after_result() {
        let mut harness = ClaudeCodeHarness::new();
        harness.binary_override = Some(crate::timeout::test_support::fixture_binary().to_path_buf());
        for scenario in ["fixture-only-error", "fixture-error-after-complete"] {
            let mut req = sample_req(TurnRole::Worker);
            req.prompt = scenario.into();
            req.workspace_path = std::env::temp_dir();
            req.hard_timeout_sec = Some(10);
            req.idle_timeout_sec = Some(2);
            let result = tokio::time::timeout(Duration::from_secs(8), harness.run_turn(req, TurnHooks::default())).await.unwrap();
            assert!(result.is_err(), "{scenario} should fail");
        }
    }

    fn sample_req(role: TurnRole) -> TurnRequest {
        TurnRequest {
            execution_mode: None,
            existing_session_id: None,
            title: "Claude Test".into(),
            prompt: "hello".into(),
            new_session_prompt: None,
            role,
            workspace_path: PathBuf::from("/tmp"),
            model: None,
            reasoning_effort: None,
            project_id: None,
            default_project: None,
            tags: vec![],
            readonly_sandbox: false,
            turn_token: None,
            hard_timeout_sec: None,
            idle_timeout_sec: None,
        }
    }

    #[test]
    fn worker_readonly_sandbox_disallows_write_and_shell_tools() {
        let harness = ClaudeCodeHarness::new();
        assert!(harness.supports_readonly_sandbox());
        let mut req = sample_req(TurnRole::Worker);
        req.readonly_sandbox = true;
        let cmd = harness.configure_command(Path::new("/usr/local/bin/claude"), &req, None, "audit");
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(!args.iter().any(|a| a == "acceptEdits"));
        let pm = args.iter().position(|a| a == "--permission-mode").unwrap();
        assert_eq!(args.get(pm + 1).map(String::as_str), Some("plan"));
        let tools_pos = args.iter().position(|a| a == "--tools").unwrap();
        assert_eq!(args.get(tools_pos + 1).map(String::as_str), Some("Read,Glob,Grep"));
        assert!(args.iter().any(|a| a == "--strict-mcp-config"));
    }

    #[test]
    fn explicit_execution_modes_are_applied_on_new_and_resumed_turns() {
        let harness = ClaudeCodeHarness::new();
        for sid in [None, Some("session")] {
            for (mode, native) in [(crate::ExecutionMode::ReadOnly,"plan"),(crate::ExecutionMode::Normal,"default"),(crate::ExecutionMode::Auto,"auto")] {
                let mut req = sample_req(TurnRole::Worker); req.execution_mode=Some(mode);
                let cmd=harness.configure_command(Path::new("claude"),&req,sid,"test");
                let args:Vec<_>=cmd.as_std().get_args().map(|a|a.to_string_lossy().into_owned()).collect();
                assert!(args.windows(2).any(|a|a==["--permission-mode",native]));
                assert!(!args.iter().any(|a|a.contains("bypass") || a=="acceptEdits"));
                if mode==crate::ExecutionMode::ReadOnly {assert!(args.windows(2).any(|a|a==["--tools","Read,Glob,Grep"]));}
            }
        }
    }

    #[test]
    fn configure_command_injects_model_and_effort_for_new_and_resume() {
        let harness = ClaudeCodeHarness::new();
        let mut req = sample_req(TurnRole::Worker);
        req.model = Some("claude-sonnet-5-5".into());
        req.reasoning_effort = Some("high".into());

        let cmd = harness.configure_command(
            Path::new("/usr/local/bin/claude"),
            &req,
            None,
            "refactor",
        );
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.windows(2).any(|w| w == ["--model", "claude-sonnet-5-5"]));
        assert!(args.windows(2).any(|w| w == ["--effort", "high"]));
        assert!(args.windows(2).any(|w| w == ["--permission-mode", "acceptEdits"]));

        let resume_cmd = harness.configure_command(
            Path::new("/usr/local/bin/claude"),
            &req,
            Some("sess-abc"),
            "follow up",
        );
        let resume_args: Vec<String> = resume_cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(resume_args.windows(2).any(|w| w == ["--resume", "sess-abc"]));
        assert!(resume_args.windows(2).any(|w| w == ["--model", "claude-sonnet-5-5"]));
        assert!(resume_args.windows(2).any(|w| w == ["--effort", "high"]));

        // 留空或含非法字符时不注入
        let mut unsafe_req = sample_req(TurnRole::Orchestrator);
        unsafe_req.model = Some("bad model;rm".into());
        unsafe_req.reasoning_effort = Some("-bad".into());
        let unsafe_cmd = harness.configure_command(
            Path::new("/usr/local/bin/claude"),
            &unsafe_req,
            None,
            "hi",
        );
        let unsafe_args: Vec<String> = unsafe_cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(!unsafe_args.iter().any(|a| a == "--model"));
        assert!(!unsafe_args.iter().any(|a| a == "--effort"));
    }

    #[tokio::test]
    async fn probe_reads_published_catalog_and_falls_back_to_presets() {
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("claude-cat-test-{}-{uniq}", std::process::id()));
        let cat_dir = tmp.join("cache/model-catalog");
        std::fs::create_dir_all(&cat_dir).unwrap();

        std::fs::write(
            cat_dir.join("published-test.json"),
            serde_json::json!({
                "document": {
                    "surfaces": {
                        "cc": {
                            "model_selector_state": [{ "id": "cc", "model": "claude-opus-5-5" }],
                            "model_selector_config": [{
                                "id": "cc",
                                "models": [
                                    {
                                        "id": "claude-opus-5-5",
                                        "name": "Opus 5.5",
                                        "thinking": {
                                            "type": "effort",
                                            "effort_options": [
                                                { "id": "low", "name": "Low" },
                                                { "id": "max", "name": "Max" }
                                            ]
                                        },
                                        "runtime": { "family": "opus", "default_effort": "medium" }
                                    },
                                    {
                                        "id": "claude-haiku-4-5-20251001",
                                        "name": "Haiku 4.5",
                                        "thinking": { "type": "none" },
                                        "runtime": { "family": "haiku" }
                                    }
                                ]
                            }]
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let mut harness = ClaudeCodeHarness::new();
        harness.claude_home_override = Some(tmp.clone());

        let fast = harness.probe_fast().await;
        assert_eq!(fast.model_source, "local_cache");
        assert!(fast.models_live);
        assert_eq!(fast.default_model.as_deref(), Some("claude-opus-5-5"));
        let opus = fast.models.iter().find(|m| m.id == "claude-opus-5-5").unwrap();
        assert!(opus.is_default);
        assert_eq!(opus.supported_efforts.len(), 2);
        let haiku_legacy = fast
            .models
            .iter()
            .find(|m| m.id == "claude-haiku-4-5-20251001")
            .unwrap();
        assert!(haiku_legacy.supported_efforts.is_empty());
        assert!(fast.models.iter().any(|m| m.id == "sonnet"));

        // 空目录回退内置预设
        let empty_dir = tmp.join("empty");
        std::fs::create_dir_all(&empty_dir).unwrap();
        harness.claude_home_override = Some(empty_dir);
        let preset = harness.probe_fast().await;
        assert_eq!(preset.model_source, "preset");
        assert!(!preset.models_live);
        assert!(preset.models.iter().any(|m| m.id == "claude-opus-5-5"));
        assert!(preset.models.iter().any(|m| m.id == "opus"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_turn_falls_back_when_resume_session_missing_and_fails_on_non_missing_error() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::{Arc, Mutex};

        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("claude-resume-fb-{}-{uniq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let fake_claude = tmp.join("fake-claude-resume.sh");
        let script = r#"#!/bin/sh
python3 - "$@" <<'PY'
import sys, json
args = sys.argv[1:]
prompt = ""
resume_id = None
for i, a in enumerate(args):
    if a == "-p" and i + 1 < len(args):
        prompt = args[i + 1]
    elif a == "--resume" and i + 1 < len(args):
        resume_id = args[i + 1]
if resume_id == "missing-sess-1":
    print(json.dumps({"type": "result", "is_error": True, "errors": ["No conversation found with session ID: missing-sess-1"]}))
    sys.exit(1)
if resume_id == "network-err-sess":
    sys.stderr.write("API connection timeout\n")
    sys.exit(1)
print(json.dumps({"type": "system", "session_id": "fresh-claude-2"}))
print(json.dumps({"type": "result", "is_error": False, "result": "CLAUDE_FALLBACK_OK:" + prompt}))
PY
"#;
        std::fs::write(&fake_claude, script).unwrap();
        let mut perms = std::fs::metadata(&fake_claude).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_claude, perms).unwrap();

        let mut harness = ClaudeCodeHarness::new();
        harness.binary_override = Some(fake_claude);

        let progress_notes = Arc::new(Mutex::new(Vec::<String>::new()));
        let progress_clone = progress_notes.clone();
        let mut req = sample_req(TurnRole::Worker);
        req.workspace_path = tmp.clone();
        req.existing_session_id = Some("claude:missing-sess-1".into());
        req.prompt = "原会话继续".into();
        req.new_session_prompt = Some("Claude完整上下文回退".into());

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
        assert_eq!(res.session_id, "claude:fresh-claude-2");
        assert!(res.reply_text.contains("CLAUDE_FALLBACK_OK:Claude完整上下文回退"));
        assert!(
            progress_notes
                .lock()
                .unwrap()
                .iter()
                .any(|m| m.contains("原会话已失效或不存在"))
        );

        let mut net_req = sample_req(TurnRole::Worker);
        net_req.workspace_path = tmp.clone();
        net_req.existing_session_id = Some("claude:network-err-sess".into());
        net_req.prompt = "继续".into();
        net_req.new_session_prompt = Some("不应触发".into());
        let err = harness
            .run_turn(net_req, TurnHooks::default())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("API connection timeout"));

        // 误判防护：404 / 模型不存在 / 命令不存在等非会话缺失错误不得触发静默重建
        assert!(!is_claude_missing_session_error("404 Not Found", "sess-1"));
        assert!(!is_claude_missing_session_error(
            "model claude-unknown does not exist",
            "sess-1"
        ));
        assert!(!is_claude_missing_session_error(
            "bash: rg: command not found",
            "sess-1"
        ));
        assert!(is_claude_missing_session_error(
            "No conversation found with session ID: sess-1",
            "sess-1"
        ));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
