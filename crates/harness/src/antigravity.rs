use crate::{
    find_in_path, format_effort_label, DefaultProjectSpec, Harness, TurnHooks, TurnRequest,
    TurnResult, TurnRole,
};
use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::net::{SocketAddr, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::process::Command;
use tracing::warn;
use haro_core::{
    sanitize_model_or_effort_for_cli, EffortOption, HarnessInfo, HarnessKind, ModelOption,
};

pub const DEFAULT_ORCHESTRATOR_PROJECT_NAME: &str = "哈罗中枢聊天会话";
pub const DEFAULT_TASKS_PROJECT_NAME: &str = "哈罗中枢任务会话";
pub const LEGACY_ORCHESTRATOR_PROJECT_NAMES: &[&str] = &["企微总管会话"];
pub const LEGACY_TASKS_PROJECT_NAMES: &[&str] = &["企微任务会话"];
pub const ORCHESTRATOR_PROJECT_NAME_CANDIDATES: &[&str] = &[
    DEFAULT_ORCHESTRATOR_PROJECT_NAME,
    "企微总管会话",
];
pub const TASKS_PROJECT_NAME_CANDIDATES: &[&str] = &[
    DEFAULT_TASKS_PROJECT_NAME,
    "企微任务会话",
];

pub fn default_orchestrator_project_spec(root_dir: PathBuf) -> DefaultProjectSpec {
    DefaultProjectSpec {
        name: DEFAULT_ORCHESTRATOR_PROJECT_NAME.to_string(),
        legacy_names: LEGACY_ORCHESTRATOR_PROJECT_NAMES
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        root_dir,
    }
}

pub fn default_tasks_project_spec(root_dir: PathBuf) -> DefaultProjectSpec {
    DefaultProjectSpec {
        name: DEFAULT_TASKS_PROJECT_NAME.to_string(),
        legacy_names: LEGACY_TASKS_PROJECT_NAMES
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        root_dir,
    }
}

const SCRUBBED_ANTIGRAVITY_ENV_KEYS: &[&str] = &[
    "ANTIGRAVITY_AGENT",
    "ANTIGRAVITY_CONVERSATION_ID",
    "ANTIGRAVITY_TRAJECTORY_ID",
    "ANTIGRAVITY_PROJECT_ID",
];

pub fn default_projects_dir() -> Option<PathBuf> {
    let home = haro_core::host_home_dir()?;
    Some(home.join(".gemini/config/projects"))
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

fn expand_tilde_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if raw == "~" {
        if let Some(home) = haro_core::host_home_dir() {
            return home;
        }
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))
        && let Some(home) = haro_core::host_home_dir()
    {
        return home.join(rest);
    }
    path.to_path_buf()
}

fn normalize_path_for_prefix(path: &Path) -> PathBuf {
    let expanded = strip_windows_verbatim_prefix(&expand_tilde_path(path));
    if let Ok(canon) = std::fs::canonicalize(&expanded) {
        return strip_windows_verbatim_prefix(&canon);
    }
    let mut existing = expanded;
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name().map(|s| s.to_os_string()) else {
            break;
        };
        tail.push(name);
        if !existing.pop() {
            break;
        }
    }
    let mut base = if existing.as_os_str().is_empty() {
        PathBuf::new()
    } else {
        std::fs::canonicalize(&existing)
            .map(|p| strip_windows_verbatim_prefix(&p))
            .unwrap_or(existing)
    };
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    let mut out = PathBuf::new();
    for comp in base.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn path_starts_with_normalized(target: &Path, prefix: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut t_comps = target.components();
        for p_comp in prefix.components() {
            let Some(t_comp) = t_comps.next() else {
                return false;
            };
            if t_comp.as_os_str().to_string_lossy().to_ascii_lowercase()
                != p_comp.as_os_str().to_string_lossy().to_ascii_lowercase()
            {
                return false;
            }
        }
        true
    }
    #[cfg(not(windows))]
    {
        target.starts_with(prefix)
    }
}

fn percent_encode_uri_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for &b in seg.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 将本地路径格式化为 Antigravity 原生 `folderUri`（兼容 Windows `file:///c%3A/...` 与 Unix `file:///...`）。
pub fn format_folder_uri(path: &Path) -> String {
    let norm = normalize_path_for_prefix(path);
    let raw = norm.to_string_lossy().replace('\\', "/");
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = raw[2..].trim_start_matches('/').trim_end_matches('/');
        if rest.is_empty() {
            return format!("file:///{drive}%3A");
        }
        let encoded = rest
            .split('/')
            .filter(|s| !s.is_empty())
            .map(percent_encode_uri_segment)
            .collect::<Vec<_>>()
            .join("/");
        return format!("file:///{drive}%3A/{encoded}");
    }
    let trimmed = raw.trim_start_matches('/').trim_end_matches('/');
    if trimmed.is_empty() {
        return "file:///".to_string();
    }
    let encoded = trimmed
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_encode_uri_segment)
        .collect::<Vec<_>>()
        .join("/");
    format!("file:///{encoded}")
}

fn percent_decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = &raw[i + 1..i + 3];
            if let Ok(b) = u8::from_str_radix(hex, 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

fn strip_leading_slash_for_windows_drive(path: &str) -> &str {
    let trimmed = path.strip_prefix(r"\\?\").unwrap_or(path);
    let b = trimmed.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        &trimmed[1..]
    } else {
        trimmed
    }
}

fn parse_folder_uri(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path_str = if let Some(rest) = trimmed.strip_prefix("file://localhost/") {
        let decoded = format!("/{}", percent_decode_path(rest));
        strip_leading_slash_for_windows_drive(&decoded).to_string()
    } else if let Some(rest) = trimmed.strip_prefix("file://") {
        let decoded = percent_decode_path(rest);
        strip_leading_slash_for_windows_drive(&decoded).to_string()
    } else if trimmed.starts_with('/')
        || trimmed.starts_with('~')
        || trimmed.starts_with(r"\\?\")
        || (trimmed.len() >= 2 && trimmed.as_bytes()[0].is_ascii_alphabetic() && trimmed.as_bytes()[1] == b':')
    {
        strip_leading_slash_for_windows_drive(trimmed).to_string()
    } else {
        return None;
    };
    let clean = if path_str.len() > 1 {
        let t = path_str.trim_end_matches(['/', '\\']);
        if t.len() == 2 && t.as_bytes()[1] == b':' {
            format!("{t}\\")
        } else {
            t.to_string()
        }
    } else {
        path_str
    };
    let p = if clean.is_empty() { "/" } else { clean.as_str() };
    Some(normalize_path_for_prefix(Path::new(p)))
}

fn is_safe_project_id(id: &str) -> bool {
    let trimmed = id.trim();
    !trimmed.is_empty()
        && trimmed != "."
        && trimmed != ".."
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
        && !trimmed.contains("..")
        && !trimmed.contains('\0')
}

fn project_file_exists_in(projects_dir: &Path, project_id: &str) -> bool {
    is_safe_project_id(project_id)
        && projects_dir.join(format!("{}.json", project_id.trim())).is_file()
}

fn match_project_from_values(
    entries: &[(String, &Value)],
    workspace: Option<&Path>,
    project_names: &[&str],
    exclude_id: Option<&str>,
) -> Option<String> {
    let target_norm = workspace.map(normalize_path_for_prefix);
    let target_dir_name = target_norm
        .as_ref()
        .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_string()));
    let explicit_names: Vec<&str> = project_names
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();

    let mut best_prefix: Option<(usize, usize, String)> = None;
    let mut exact_name_buckets: Vec<Vec<String>> = vec![Vec::new(); explicit_names.len()];
    let mut dir_name_fallbacks: Vec<String> = Vec::new();

    for (pid, val) in entries {
        if exclude_id.is_some_and(|ex| ex == pid.as_str()) {
            continue;
        }
        if let Some(ref tnorm) = target_norm
            && let Some(resources) = val
                .pointer("/projectResources/resources")
                .and_then(Value::as_array)
        {
            for res in resources {
                let raw_uri = res
                    .get("folderUri")
                    .or_else(|| res.get("uri"))
                    .or_else(|| res.get("path"))
                    .and_then(Value::as_str);
                let Some(uri) = raw_uri else { continue };
                let Some(folder_norm) = parse_folder_uri(uri) else {
                    continue;
                };
                if path_starts_with_normalized(tnorm, &folder_norm) {
                    let comp_len = folder_norm.components().count();
                    let byte_len = folder_norm.as_os_str().len();
                    let replace = match &best_prefix {
                        None => true,
                        Some((best_c, best_b, best_id)) => {
                            (comp_len, byte_len) > (*best_c, *best_b)
                                || ((comp_len, byte_len) == (*best_c, *best_b) && *pid < *best_id)
                        }
                    };
                    if replace {
                        best_prefix = Some((comp_len, byte_len, pid.clone()));
                    }
                }
            }
        }

        let val_name = val.get("name").and_then(Value::as_str).map(str::trim);
        if let Some(vname) = val_name {
            for (idx, needle) in explicit_names.iter().enumerate() {
                if vname == *needle {
                    exact_name_buckets[idx].push(pid.clone());
                }
            }
        }
        if let Some(ref tname) = target_dir_name
            && val_name == Some(tname.as_str())
        {
            dir_name_fallbacks.push(pid.clone());
        }
    }

    if let Some((_, _, pid)) = best_prefix {
        return Some(pid);
    }
    for mut bucket in exact_name_buckets {
        if !bucket.is_empty() {
            bucket.sort();
            return bucket.into_iter().next();
        }
    }
    dir_name_fallbacks.sort();
    dir_name_fallbacks.into_iter().next()
}

fn read_project_json_id(path: &Path, val: &Value) -> Option<String> {
    val.get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| path.file_stem().map(|s| s.to_string_lossy().to_string()))
}

/// 扫描指定 projects 目录，按路径前缀（最长父目录优先）自动匹配 Antigravity 项目 ID。
pub fn resolve_project_id_for_path_in(projects_dir: &Path, workspace: &Path) -> Option<String> {
    let mut parsed_entries = Vec::new();
    for entry in std::fs::read_dir(projects_dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(pid) = read_project_json_id(&path, &val) else {
            continue;
        };
        parsed_entries.push((pid, val));
    }
    let refs: Vec<(String, &Value)> = parsed_entries
        .iter()
        .map(|(id, v)| (id.clone(), v))
        .collect();
    match_project_from_values(&refs, Some(workspace), &[], None)
}

/// 扫描指定 projects 目录，按候选项目名称优先级精确匹配 Antigravity 项目 ID（优先新名，平滑兼容旧名）。
pub fn resolve_project_id_by_names_in(
    projects_dir: &Path,
    project_names: &[&str],
) -> Option<String> {
    let needles: Vec<&str> = project_names
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if needles.is_empty() {
        return None;
    }
    let mut buckets: Vec<Vec<String>> = vec![Vec::new(); needles.len()];
    for entry in std::fs::read_dir(projects_dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(vname) = val.get("name").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        let Some(pid) = read_project_json_id(&path, &val) else {
            continue;
        };
        for (idx, needle) in needles.iter().enumerate() {
            if vname == *needle {
                buckets[idx].push(pid.clone());
            }
        }
    }
    for mut bucket in buckets {
        if !bucket.is_empty() {
            bucket.sort();
            return bucket.into_iter().next();
        }
    }
    None
}

/// 扫描指定 projects 目录，按项目名称精确匹配 Antigravity 项目 ID（作为路径未命中时的固定归属兜底）。
pub fn resolve_project_id_by_name_in(projects_dir: &Path, project_name: &str) -> Option<String> {
    resolve_project_id_by_names_in(projects_dir, &[project_name])
}

/// 若指定本机 Antigravity 项目文件当前显示名仍为历史旧名（如「企微总管会话」「企微任务会话」），
/// 则在保持原项目 UUID 与全部字段（folderUri、权限、设置等）不变的前提下，原子更新其 `name` 字段为新名称。
/// - 自定义项目名（不在 `legacy_names` 中）绝不被覆盖；
/// - 若本机已存在另一个同名（`new_name`）项目，则跳过改名避免出现重名冲突；
/// - 本机实测验证 Antigravity LS 无 UpdateProject RPC，但原子更新本地 JSON 后 LS `ReadProjects` 立即生效。
pub fn sync_legacy_project_name_in(
    projects_dir: &Path,
    project_id: &str,
    new_name: &str,
    legacy_names: &[&str],
) -> Result<bool> {
    let pid = project_id.trim();
    let target_name = new_name.trim();
    if pid.is_empty()
        || pid == "outside-of-project"
        || !is_safe_project_id(pid)
        || target_name.is_empty()
        || legacy_names.is_empty()
    {
        return Ok(false);
    }
    let path = projects_dir.join(format!("{pid}.json"));
    if !path.is_file() {
        return Ok(false);
    }
    let raw = std::fs::read_to_string(&path)?;
    let mut val: Value = serde_json::from_str(&raw)?;
    let Some(obj) = val.as_object_mut() else {
        return Ok(false);
    };
    let current_name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if current_name == target_name {
        return Ok(false);
    }
    let is_legacy = legacy_names
        .iter()
        .map(|s| s.trim())
        .any(|legacy| !legacy.is_empty() && legacy == current_name);
    if !is_legacy {
        return Ok(false);
    }
    if let Some(other_id) = resolve_project_id_by_name_in(projects_dir, target_name)
        && other_id != pid
    {
        warn!(
            project_id = %pid,
            existing_target_id = %other_id,
            old_name = %current_name,
            new_name = %target_name,
            "本机已存在同名目标 Antigravity 项目，跳过原地更名并继续平滑复用当前项目"
        );
        return Ok(false);
    }
    obj.insert("name".to_string(), Value::String(target_name.to_string()));
    AntigravityHarness::write_project_file_atomic(projects_dir, pid, &val)?;
    tracing::info!(
        project_id = %pid,
        old_name = %current_name,
        new_name = %target_name,
        "已将旧版 Antigravity 默认项目原地更名为新名称"
    );
    Ok(true)
}

/// 扫描 ~/.gemini/config/projects/*.json，按路径前缀匹配 Antigravity 项目 ID。
pub fn resolve_project_id_for_path(workspace: &Path) -> Option<String> {
    let dir = default_projects_dir()?;
    resolve_project_id_for_path_in(&dir, workspace)
}

/// 扫描 ~/.gemini/config/projects/*.json，按候选项目名称优先级匹配 Antigravity 项目 ID。
pub fn resolve_project_id_by_names(project_names: &[&str]) -> Option<String> {
    let dir = default_projects_dir()?;
    resolve_project_id_by_names_in(&dir, project_names)
}

/// 扫描 ~/.gemini/config/projects/*.json，按项目名称匹配 Antigravity 项目 ID。
pub fn resolve_project_id_by_name(project_name: &str) -> Option<String> {
    let dir = default_projects_dir()?;
    resolve_project_id_by_name_in(&dir, project_name)
}

pub fn is_valid_sidecar_source_metadata(raw: &str) -> bool {
    let Ok(val) = serde_json::from_str::<Value>(raw.trim()) else {
        return false;
    };
    let Some(obj) = val.as_object() else {
        return false;
    };
    if obj.contains_key("tool") || obj.contains_key("conversationId") {
        return false;
    }
    obj.get("sidecar").is_some_and(Value::is_object)
}

pub fn clean_agentapi_env_pairs<'a>(
    vars: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<(String, String)> {
    vars.into_iter()
        .filter(|(k, v)| {
            if SCRUBBED_ANTIGRAVITY_ENV_KEYS.contains(k) {
                return false;
            }
            if *k == "ANTIGRAVITY_SOURCE_METADATA" && !is_valid_sidecar_source_metadata(v) {
                return false;
            }
            true
        })
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[derive(Debug, Clone)]
struct RpcError {
    status: Option<u16>,
    code: Option<String>,
    message: String,
    is_transport: bool,
    is_timeout: bool,
}

#[derive(Debug)]
pub struct ReplyTimeout;

impl std::fmt::Display for ReplyTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("等待底层助手响应超时，请稍后再试")
    }
}

impl std::error::Error for ReplyTimeout {}

// Count each transcript step once, including tool results and compaction checkpoints.
fn observe_step(step: i64, previous: &mut i64, activity: &mut Instant, now: Instant) -> bool {
    if step <= *previous {
        return false;
    }
    *previous = step;
    *activity = now;
    true
}

fn expired(elapsed: Duration, seconds: Option<u64>) -> bool {
    seconds.is_some_and(|s| elapsed >= Duration::from_secs(s))
}

#[derive(Debug)]
enum FollowupError {
    Unrecoverable(String),
    TransientOrAuth(String),
}

enum SessionCheck {
    Exists,
    MissingOrArchived(String),
    Unavailable(String),
}

#[derive(Debug, Default, Clone)]
struct TranscriptProgress {
    latest_reply: Option<String>,
    tool_steps: usize,
    progress_label: String,
    max_step: i64,
    pending_background_tasks: usize,
    latest_record_signature: u64,
}

const TAIL_FINGERPRINT_LEN: usize = 256;
const MAX_PARTIAL_LINE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug)]
struct TranscriptTailTracker {
    after_step: i64,
    offset: u64,
    partial_buf: Vec<u8>,
    #[cfg(unix)]
    file_dev_ino: Option<(u64, u64)>,
    prefix_fingerprint: Vec<u8>,
    latest_reply: Option<String>,
    tool_steps: usize,
    progress_label: String,
    max_step: i64,
    active_bg_ids: HashSet<String>,
    latest_record_signature: u64,
}

impl TranscriptTailTracker {
    fn new(after_step: i64) -> Self {
        Self {
            after_step,
            offset: 0,
            partial_buf: Vec::new(),
            #[cfg(unix)]
            file_dev_ino: None,
            prefix_fingerprint: Vec::new(),
            latest_reply: None,
            tool_steps: 0,
            progress_label: String::new(),
            max_step: after_step,
            active_bg_ids: HashSet::new(),
            latest_record_signature: 0,
        }
    }

    fn reset(&mut self) {
        self.offset = 0;
        self.partial_buf.clear();
        #[cfg(unix)]
        {
            self.file_dev_ino = None;
        }
        self.prefix_fingerprint.clear();
        self.latest_reply = None;
        self.tool_steps = 0;
        self.progress_label.clear();
        self.max_step = self.after_step;
        self.active_bg_ids.clear();
        self.latest_record_signature = 0;
    }

    fn snapshot(&self) -> TranscriptProgress {
        TranscriptProgress {
            latest_reply: self.latest_reply.clone(),
            tool_steps: self.tool_steps,
            progress_label: self.progress_label.clone(),
            max_step: self.max_step,
            pending_background_tasks: self.active_bg_ids.len(),
            latest_record_signature: self.latest_record_signature,
        }
    }

    fn apply_line(&mut self, line: &str, conv_id: &str) {
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let si = obj.get("step_index").and_then(Value::as_i64).unwrap_or(-1);
        if si <= self.after_step {
            return;
        }
        if si >= self.max_step {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            line.hash(&mut hasher);
            self.latest_record_signature = hasher.finish();
        }
        self.max_step = self.max_step.max(si);
        let step_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let content = obj.get("content").and_then(Value::as_str).unwrap_or("");

        match step_type {
            "PLANNER_RESPONSE" => {
                if let Some(calls) = obj.get("tool_calls").and_then(Value::as_array)
                    && !calls.is_empty()
                {
                    self.tool_steps += calls.len();
                    self.progress_label = describe_tool(calls.last().unwrap());
                    self.latest_reply = None;
                    return;
                }
                if obj.get("status").and_then(Value::as_str) == Some("DONE") {
                    let trimmed = content.trim();
                    if !trimmed.is_empty() {
                        self.latest_reply = Some(trimmed.to_string());
                    }
                }
            }
            "GENERIC" => {
                update_background_tracking_from_generic(content, conv_id, &mut self.active_bg_ids);
            }
            "SYSTEM_MESSAGE" => {
                clear_resolved_background_ids_from_system_msg(content, &mut self.active_bg_ids);
            }
            _ => {}
        }
    }

    fn poll_path(&mut self, path: &Path, conv_id: &str, flush_eof: bool) -> TranscriptProgress {
        let Ok(mut file) = std::fs::File::open(path) else {
            if self.offset > 0 {
                self.reset();
            }
            return self.snapshot();
        };
        let Ok(meta) = file.metadata() else {
            return self.snapshot();
        };
        let file_len = meta.len();
        #[cfg(unix)]
        let dev_ino = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };

        let mut needs_reset = file_len < self.offset;
        #[cfg(unix)]
        if !needs_reset && self.file_dev_ino.is_some_and(|prev| prev != dev_ino) {
            needs_reset = true;
        }
        if !needs_reset && self.offset > 0 && !self.prefix_fingerprint.is_empty() {
            let check_len = self.prefix_fingerprint.len().min(file_len as usize);
            let mut head = vec![0u8; check_len];
            if file.seek(SeekFrom::Start(0)).is_err()
                || file.read_exact(&mut head).is_err()
                || head.as_slice() != &self.prefix_fingerprint[..check_len]
            {
                needs_reset = true;
            }
        }
        if needs_reset {
            self.reset();
        }

        if self.offset == 0 && file_len > 0 {
            let fp_len = (file_len as usize).min(TAIL_FINGERPRINT_LEN);
            let mut fp = vec![0u8; fp_len];
            if file.seek(SeekFrom::Start(0)).is_ok() && file.read_exact(&mut fp).is_ok() {
                self.prefix_fingerprint = fp;
            }
            #[cfg(unix)]
            {
                self.file_dev_ino = Some(dev_ino);
            }
        }

        if file_len > self.offset {
            if file.seek(SeekFrom::Start(self.offset)).is_err() {
                return self.snapshot();
            }
            let mut buf = [0u8; 64 * 1024];
            loop {
                match file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        self.offset += n as u64;
                        self.partial_buf.extend_from_slice(&buf[..n]);
                        let mut start = 0usize;
                        while let Some(rel_nl) = self.partial_buf[start..].iter().position(|&b| b == b'\n') {
                            let nl = start + rel_nl;
                            let line_owned = String::from_utf8_lossy(&self.partial_buf[start..nl]).into_owned();
                            if !line_owned.trim().is_empty() {
                                self.apply_line(&line_owned, conv_id);
                            }
                            start = nl + 1;
                        }
                        if start > 0 {
                            self.partial_buf.drain(0..start);
                        }
                        if self.partial_buf.len() > MAX_PARTIAL_LINE_BYTES {
                            self.partial_buf.clear();
                        }
                    }
                    Err(_) => break,
                }
            }
        }

        if flush_eof && !self.partial_buf.is_empty() {
            let tail_owned = String::from_utf8_lossy(&self.partial_buf).into_owned();
            if tail_owned.trim().is_empty() {
                self.partial_buf.clear();
            } else if serde_json::from_str::<Value>(&tail_owned).is_ok() {
                self.partial_buf.clear();
                self.apply_line(&tail_owned, conv_id);
            }
        }

        self.snapshot()
    }
}

fn read_latest_step_and_tail_blocking(path: &Path) -> (i64, TranscriptTailTracker) {
    let Ok(mut file) = std::fs::File::open(path) else {
        return (-1, TranscriptTailTracker::new(-1));
    };
    let Ok(meta) = file.metadata() else {
        return (-1, TranscriptTailTracker::new(-1));
    };
    let file_len = meta.len();
    #[cfg(unix)]
    let dev_ino = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    let mut prefix_fingerprint = Vec::new();
    if file_len > 0 {
        let fp_len = (file_len as usize).min(TAIL_FINGERPRINT_LEN);
        let mut fp = vec![0u8; fp_len];
        if file.read_exact(&mut fp).is_ok() {
            prefix_fingerprint = fp;
        }
        let _ = file.seek(SeekFrom::Start(0));
    }

    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut line_buf = Vec::new();
    let mut max_step = -1i64;
    let mut complete_offset = 0u64;
    loop {
        line_buf.clear();
        match reader.read_until(b'\n', &mut line_buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if !line_buf.ends_with(b"\n") {
                    // 半行尚未换行，保留在 tail_tracker 下次轮询补齐
                    break;
                }
                complete_offset += n as u64;
                if let Ok(val) = serde_json::from_slice::<Value>(&line_buf)
                    && let Some(si) = val.get("step_index").and_then(Value::as_i64)
                {
                    max_step = max_step.max(si);
                }
            }
        }
    }

    let mut tracker = TranscriptTailTracker::new(max_step);
    tracker.offset = complete_offset;
    tracker.prefix_fingerprint = prefix_fingerprint;
    #[cfg(unix)]
    {
        tracker.file_dev_ino = Some(dev_ino);
    }
    (max_step, tracker)
}

#[derive(Default)]
struct McpRefreshTracker {
    last_attempt: Option<Instant>,
    refreshed_sig: Option<String>,
}

#[derive(Debug, Clone)]
struct AntigravityModelCatalog {
    models: Vec<ModelOption>,
    default_model: Option<String>,
    grouped_bases: HashSet<String>,
    grouped_default_efforts: HashMap<String, String>,
    standalone_ids: HashSet<String>,
    model_source: String,
    models_live: bool,
}

fn antigravity_tier_options() -> Vec<ModelOption> {
    vec![
        ModelOption {
            id: "pro".into(),
            label: "Pro 档位（自动选优）".into(),
            family: "tier".into(),
            description: "由 Antigravity 自动匹配高质量主力模型与思考档位".into(),
            is_default: true,
            supported_efforts: vec![],
            default_effort: None,
        },
        ModelOption {
            id: "flash".into(),
            label: "Flash 档位（极速响应）".into(),
            family: "tier".into(),
            description: "总管推荐：极速响应与低配额消耗".into(),
            is_default: false,
            supported_efforts: vec![],
            default_effort: None,
        },
        ModelOption {
            id: "flash_lite".into(),
            label: "Flash Lite 档位（超轻省额）".into(),
            family: "tier".into(),
            description: "轻量快速处理".into(),
            is_default: false,
            supported_efforts: vec![],
            default_effort: None,
        },
    ]
}

fn builtin_antigravity_catalog() -> AntigravityModelCatalog {
    let make_efforts = |levels: &[&str]| -> Vec<EffortOption> {
        levels
            .iter()
            .map(|lv| EffortOption {
                id: (*lv).into(),
                label: format_effort_label(lv),
                description: String::new(),
            })
            .collect()
    };
    let mut models = antigravity_tier_options();
    let grouped_specs: Vec<(&str, &str, &[&str], &str)> = vec![
        ("gemini-4-neon", "Gemini 4 Neon", &["low", "medium", "high", "xhigh"], "high"),
        ("gemini-4-hydrogen", "Gemini 4 Hydrogen", &["low", "medium", "high", "xhigh"], "high"),
        ("gemini-4-carbon", "Gemini 4 Carbon", &["low", "medium", "high"], "high"),
        ("claude-opus-5-5", "Claude Opus 5.5", &["low", "medium", "high"], "high"),
        ("claude-sonnet-5-5", "Claude Sonnet 5.5", &["low", "medium", "high"], "high"),
    ];
    let mut grouped_bases = HashSet::new();
    let mut grouped_default_efforts = HashMap::new();
    for (id, label, levels, def_eff) in grouped_specs {
        grouped_bases.insert(id.to_string());
        grouped_default_efforts.insert(id.to_string(), def_eff.to_string());
        models.push(ModelOption {
            id: id.into(),
            label: label.into(),
            family: "grouped".into(),
            description: String::new(),
            is_default: false,
            supported_efforts: make_efforts(levels),
            default_effort: Some(def_eff.into()),
        });
    }
    let mut standalone_ids = HashSet::new();
    for (id, label) in [
        ("gemini-pro-orchestrator-neon", "Orchestrator (Neon)"),
        ("gemini-pro-orchestrator", "Orchestrator (Carbon)"),
        ("gemini-pro-orchestrator-argon", "Orchestrator (Argon)"),
    ] {
        standalone_ids.insert(id.to_string());
        models.push(ModelOption {
            id: id.into(),
            label: label.into(),
            family: "standalone".into(),
            description: "内置协调专用配置".into(),
            is_default: false,
            supported_efforts: vec![],
            default_effort: None,
        });
    }
    AntigravityModelCatalog {
        models,
        default_model: Some("pro".into()),
        grouped_bases,
        grouped_default_efforts,
        standalone_ids,
        model_source: "preset".into(),
        models_live: false,
    }
}

fn parse_antigravity_cascade_model_config(val: &Value) -> Option<AntigravityModelCatalog> {
    let grouped_obj = val.get("groupedModels").and_then(Value::as_object);
    let configs_arr = val.get("clientModelConfigs").and_then(Value::as_array);
    if grouped_obj.is_none() && configs_arr.is_none() {
        return None;
    }

    let mut models = antigravity_tier_options();
    let mut grouped_bases = HashSet::new();
    let mut grouped_default_efforts = HashMap::new();
    let mut variant_ids = HashSet::new();
    let mut placeholder_to_model_id = HashMap::new();

    if let Some(configs) = configs_arr {
        for c in configs {
            if let Some(ph) = c.pointer("/modelOrAlias/model").and_then(Value::as_str)
                && let Some(mid) = c.get("modelId").and_then(Value::as_str)
            {
                placeholder_to_model_id.insert(ph.to_string(), mid.to_string());
            }
        }
    }
    let default_override_model_id = val
        .pointer("/defaultOverrideModelConfig/modelOrAlias/model")
        .and_then(Value::as_str)
        .and_then(|ph| placeholder_to_model_id.get(ph))
        .cloned();

    let mut ordered_group_keys: Vec<String> = Vec::new();
    if let Some(grouped) = grouped_obj {
        if let Some(configs) = configs_arr {
            for c in configs {
                let Some(mid) = c.get("modelId").and_then(Value::as_str) else {
                    continue;
                };
                for gkey in grouped.keys() {
                    if let Some(rest) = mid.strip_prefix(&format!("{gkey}-"))
                        && !rest.is_empty()
                        && !ordered_group_keys.contains(gkey)
                    {
                        ordered_group_keys.push(gkey.clone());
                    }
                }
            }
        }
        let mut remaining: Vec<String> = grouped
            .keys()
            .filter(|k| !ordered_group_keys.contains(k))
            .cloned()
            .collect();
        remaining.sort();
        ordered_group_keys.extend(remaining);

        for gkey in ordered_group_keys {
            let Some(gval) = grouped.get(&gkey) else {
                continue;
            };
            let display_name = gval
                .get("displayName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&gkey)
                .to_string();
            let mut supported_efforts = Vec::new();
            if let Some(levels) = gval.get("supportedThinkingLevels").and_then(Value::as_array) {
                for lv in levels {
                    let Some(suffix) = lv
                        .get("thinkingSuffix")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    variant_ids.insert(format!("{gkey}-{suffix}"));
                    let raw_disp = lv
                        .get("thinkingDisplayName")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    supported_efforts.push(EffortOption {
                        id: suffix.to_string(),
                        label: format_effort_label(suffix),
                        description: raw_disp,
                    });
                }
            }
            let def_eff = default_override_model_id
                .as_deref()
                .and_then(|d| d.strip_prefix(&format!("{gkey}-")))
                .filter(|s| supported_efforts.iter().any(|e| e.id == *s))
                .map(str::to_string)
                .or_else(|| {
                    supported_efforts
                        .iter()
                        .find(|e| e.id == "high")
                        .or_else(|| supported_efforts.last())
                        .map(|e| e.id.clone())
                });
            grouped_bases.insert(gkey.clone());
            if let Some(ref de) = def_eff {
                grouped_default_efforts.insert(gkey.clone(), de.clone());
            }
            models.push(ModelOption {
                id: gkey,
                label: display_name,
                family: "grouped".into(),
                description: String::new(),
                is_default: false,
                supported_efforts,
                default_effort: def_eff,
            });
        }
    }

    let mut standalone_ids = HashSet::new();
    let mut seen_standalone = HashSet::new();
    if let Some(configs) = configs_arr {
        for c in configs {
            let Some(mid) = c
                .get("modelId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if variant_ids.contains(mid)
                || matches!(mid, "pro" | "flash" | "flash_lite")
                || grouped_bases.contains(mid)
                || !seen_standalone.insert(mid.to_string())
            {
                continue;
            }
            let label = c
                .get("label")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(mid)
                .to_string();
            let desc = c
                .get("tagDescription")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            standalone_ids.insert(mid.to_string());
            models.push(ModelOption {
                id: mid.to_string(),
                label,
                family: "standalone".into(),
                description: desc,
                is_default: false,
                supported_efforts: vec![],
                default_effort: None,
            });
        }
    }

    if grouped_bases.is_empty() && standalone_ids.is_empty() {
        return None;
    }

    Some(AntigravityModelCatalog {
        models,
        default_model: Some("pro".into()),
        grouped_bases,
        grouped_default_efforts,
        standalone_ids,
        model_source: "live_rpc".into(),
        models_live: true,
    })
}

fn parse_antigravity_available_models(val: &Value) -> Option<AntigravityModelCatalog> {
    let models_obj = val
        .pointer("/response/models")
        .or_else(|| val.get("models"))
        .and_then(Value::as_object)?;
    let mut models = antigravity_tier_options();
    let mut standalone_ids = HashSet::new();
    let mut keys: Vec<String> = models_obj.keys().cloned().collect();
    keys.sort();
    for mid in keys {
        let Some(entry) = models_obj.get(&mid) else {
            continue;
        };
        let label = entry
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&mid)
            .to_string();
        standalone_ids.insert(mid.clone());
        models.push(ModelOption {
            id: mid,
            label,
            family: "standalone".into(),
            description: String::new(),
            is_default: false,
            supported_efforts: vec![],
            default_effort: None,
        });
    }
    if standalone_ids.is_empty() {
        return None;
    }
    Some(AntigravityModelCatalog {
        models,
        default_model: Some("pro".into()),
        grouped_bases: HashSet::new(),
        grouped_default_efforts: HashMap::new(),
        standalone_ids,
        model_source: "live_rpc".into(),
        models_live: true,
    })
}

const GATEKEEPER_MODELS_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
struct AntigravityGatekeeperModels {
    model_enums: HashMap<String, String>,
    flash_lite_enum: Option<String>,
    flash_enum: Option<String>,
}

fn parse_antigravity_gatekeeper_models(val: &Value) -> Option<AntigravityGatekeeperModels> {
    let root = val.get("response").unwrap_or(val);
    let models_obj = root.get("models").and_then(Value::as_object)?;
    let mut model_enums = HashMap::new();
    for (id, entry) in models_obj {
        if let Some(enum_name) = entry
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            model_enums.insert(id.clone(), enum_name.to_string());
        }
    }
    if model_enums.is_empty() {
        return None;
    }
    let pick_tiered = |tier_key: &str, fallbacks: &[&str]| -> Option<String> {
        if let Some(ids) = root
            .pointer(&format!("/tieredModelIds/{tier_key}"))
            .and_then(Value::as_array)
        {
            for id in ids.iter().filter_map(Value::as_str) {
                if let Some(enum_name) = model_enums.get(id) {
                    return Some(enum_name.clone());
                }
            }
        }
        for id in fallbacks {
            if let Some(enum_name) = model_enums.get(*id) {
                return Some(enum_name.clone());
            }
        }
        None
    };
    let flash_lite_enum = pick_tiered(
        "flashLite",
        &[
            "gemini-3.5-flash-lite",
            "gemini-3.1-flash-lite",
            "gemini-2.5-flash-lite",
        ],
    );
    let flash_enum = pick_tiered("flash", &["gemini-3-flash", "gemini-2.5-flash"]);
    Some(AntigravityGatekeeperModels {
        model_enums,
        flash_lite_enum,
        flash_enum,
    })
}

fn resolve_gatekeeper_model_enum(
    requested: &str,
    catalog: &AntigravityGatekeeperModels,
) -> Result<String> {
    let clean = requested.trim();
    anyhow::ensure!(
        haro_core::is_valid_model_or_effort_token(clean),
        "门卫模型名无效"
    );
    if clean.starts_with("MODEL_") {
        return Ok(clean.to_string());
    }
    match clean {
        "flash_lite" | "flash-lite" => catalog
            .flash_lite_enum
            .clone()
            .ok_or_else(|| anyhow!("本机 Antigravity 模型目录缺少 flash_lite 轻量门卫模型")),
        "flash" => catalog
            .flash_enum
            .clone()
            .ok_or_else(|| anyhow!("本机 Antigravity 模型目录缺少 flash 门卫模型")),
        _ => catalog
            .model_enums
            .get(clean)
            .cloned()
            .ok_or_else(|| anyhow!("本机 Antigravity 模型目录中未找到门卫模型: {clean}")),
    }
}

fn is_already_suffixed_variant(model_id: &str) -> bool {
    ["-low", "-medium", "-high", "-xhigh", "-max"]
        .iter()
        .any(|sfx| model_id.ends_with(sfx))
}

fn resolve_antigravity_model(
    model: Option<&str>,
    effort: Option<&str>,
    role: TurnRole,
    catalog: Option<&AntigravityModelCatalog>,
) -> String {
    let clean_model = sanitize_model_or_effort_for_cli(model);
    let clean_effort = sanitize_model_or_effort_for_cli(effort);
    let Some(m) = clean_model else {
        return match role {
            TurnRole::Orchestrator => "flash".into(),
            TurnRole::Worker => "pro".into(),
        };
    };
    if matches!(m.as_str(), "pro" | "flash" | "flash_lite")
        || m.starts_with("MODEL_PLACEHOLDER_")
        || is_already_suffixed_variant(&m)
    {
        return m;
    }
    let builtin = builtin_antigravity_catalog();
    let is_standalone = catalog.is_some_and(|c| c.standalone_ids.contains(&m))
        || builtin.standalone_ids.contains(&m)
        || m.starts_with("gemini-pro-orchestrator");
    if is_standalone {
        return m;
    }
    let is_grouped = catalog.is_some_and(|c| c.grouped_bases.contains(&m))
        || builtin.grouped_bases.contains(&m);
    if is_grouped {
        let def_effort = catalog
            .and_then(|c| c.grouped_default_efforts.get(&m))
            .or_else(|| builtin.grouped_default_efforts.get(&m))
            .map(String::as_str)
            .unwrap_or("high");
        let chosen_effort = clean_effort.as_deref().unwrap_or(def_effort);
        return format!("{m}-{chosen_effort}");
    }
    if let Some(eff) = clean_effort {
        return format!("{m}-{eff}");
    }
    m
}

pub struct AntigravityHarness {
    app_data_dir: PathBuf,
    projects_dir_override: Option<PathBuf>,
    ls_credentials_override: Option<Option<(String, String)>>,
    agentapi_bin_override: Option<PathBuf>,
    env_override: Option<Vec<(String, String)>>,
    rpc_timeout_override: Option<Duration>,
    http: reqwest::Client,
    trajectories_cache: Arc<Mutex<Option<(Instant, Value)>>>,
    trajectories_fetch_lock: Arc<tokio::sync::Mutex<()>>,
    project_ensure_lock: Arc<tokio::sync::Mutex<()>>,
    mcp_refresh_state: Arc<Mutex<McpRefreshTracker>>,
    mcp_config_override: Option<PathBuf>,
    model_catalog_cache: Arc<Mutex<Option<AntigravityModelCatalog>>>,
    gatekeeper_models_cache: Arc<Mutex<Option<(Instant, String, AntigravityGatekeeperModels)>>>,
}

impl Default for AntigravityHarness {
    fn default() -> Self {
        Self::new()
    }
}

impl AntigravityHarness {
    pub fn new() -> Self {
        let home = haro_core::host_home_dir_string();
        let app_data = std::env::var("ANTIGRAVITY_APP_DATA_DIR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(home).join(".gemini/antigravity"));
        Self {
            app_data_dir: app_data,
            projects_dir_override: None,
            ls_credentials_override: None,
            agentapi_bin_override: None,
            env_override: None,
            rpc_timeout_override: None,
            http: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap(),
            trajectories_cache: Arc::new(Mutex::new(None)),
            trajectories_fetch_lock: Arc::new(tokio::sync::Mutex::new(())),
            project_ensure_lock: Arc::new(tokio::sync::Mutex::new(())),
            mcp_refresh_state: Arc::new(Mutex::new(McpRefreshTracker::default())),
            mcp_config_override: None,
            model_catalog_cache: Arc::new(Mutex::new(None)),
            gatekeeper_models_cache: Arc::new(Mutex::new(None)),
        }
    }

    #[cfg(test)]
    fn with_test_config(
        app_data_dir: PathBuf,
        projects_dir: Option<PathBuf>,
        ls_credentials: Option<(String, String)>,
        agentapi_bin: Option<PathBuf>,
        env_override: Option<Vec<(String, String)>>,
    ) -> Self {
        Self {
            app_data_dir,
            projects_dir_override: projects_dir,
            ls_credentials_override: Some(ls_credentials),
            agentapi_bin_override: agentapi_bin,
            env_override,
            rpc_timeout_override: None,
            http: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap(),
            trajectories_cache: Arc::new(Mutex::new(None)),
            trajectories_fetch_lock: Arc::new(tokio::sync::Mutex::new(())),
            project_ensure_lock: Arc::new(tokio::sync::Mutex::new(())),
            mcp_refresh_state: Arc::new(Mutex::new(McpRefreshTracker::default())),
            mcp_config_override: None,
            model_catalog_cache: Arc::new(Mutex::new(None)),
            gatekeeper_models_cache: Arc::new(Mutex::new(None)),
        }
    }

    #[cfg(test)]
    fn with_mcp_config_override(mut self, path: PathBuf) -> Self {
        self.mcp_config_override = Some(path);
        self
    }

    fn hub_mcp_config(&self) -> Option<Value> {
        let config_path = if let Some(ref p) = self.mcp_config_override {
            p.clone()
        } else {
            let home = haro_core::host_home_dir()?;
            let primary = home.join(".gemini/config/mcp_config.json");
            if primary.is_file() {
                primary
            } else {
                home.join(".gemini/antigravity/mcp_config.json")
            }
        };
        let raw = std::fs::read_to_string(&config_path).ok()?;
        serde_json::from_str(&raw).ok()
    }

    fn hub_mcp_service_name(&self) -> &'static str {
        match self.hub_mcp_config() {
            Some(config) if config.pointer("/mcpServers/haro-hub").is_none() && config.pointer("/mcpServers/wecom-hub").is_some() => "wecom-hub",
            _ => "haro-hub",
        }
    }

    fn expected_haro_hub_mcp_command(&self) -> Option<PathBuf> {
        let parsed = self.hub_mcp_config()?;
        let cmd = parsed
            .pointer("/mcpServers/haro-hub/command")
            .or_else(|| parsed.pointer("/mcpServers/wecom-hub/command"))
            .and_then(Value::as_str)?
            .trim();
        if cmd.is_empty() {
            return None;
        }
        let path = PathBuf::from(cmd);
        if self.mcp_config_override.is_some() || path.exists() {
            Some(path)
        } else {
            None
        }
    }

    async fn check_live_mcp_freshness(
        &self,
        expected_cmd: Option<&Path>,
        required_tools: &[&str],
    ) -> Result<bool> {
        let states = self
            .rpc_service(
                "exa.language_server_pb.LanguageServerService",
                "GetMcpServerStates",
                json!({}),
                Duration::from_secs(5),
            )
            .await
            .map_err(|e| anyhow!("GetMcpServerStates failed: {}", e.message))?;
        Ok(haro_core::mcp_schema::is_live_mcp_server_fresh(
            &states,
            self.hub_mcp_service_name(),
            expected_cmd,
            required_tools,
        ))
    }

    fn agentapi_bin(&self) -> Option<PathBuf> {
        if let Some(ref p) = self.agentapi_bin_override {
            return Some(p.clone());
        }
        let home = haro_core::host_home_dir_string();
        let default_bin = PathBuf::from(home)
            .join(".gemini")
            .join("antigravity")
            .join("bin")
            .join("agentapi");
        let default_str = default_bin.to_string_lossy().to_string();
        find_in_path(&[&default_str, "agentapi"])
    }

    fn detect_desktop_app_installed() -> bool {
        #[cfg(target_os = "macos")]
        {
            Path::new("/Applications/Antigravity.app").exists()
        }
        #[cfg(target_os = "windows")]
        {
            if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
                for rel in [
                    "Programs\\antigravity\\Antigravity.exe",
                    "Programs\\Antigravity\\Antigravity.exe",
                ] {
                    if Path::new(&local_app).join(rel).is_file() {
                        return true;
                    }
                }
            }
            Path::new("C:\\Program Files\\Antigravity\\Antigravity.exe").is_file()
                || find_in_path(&["Antigravity"]).is_some()
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            find_in_path(&["antigravity"]).is_some()
        }
    }

    fn discover_daemon_ls_credentials(&self) -> Option<(String, String)> {
        let daemon_dir = self.app_data_dir.join("daemon");
        let entries = std::fs::read_dir(&daemon_dir).ok()?;
        let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.starts_with("hub_") && name.ends_with(".json") {
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                candidates.push((mtime, path));
            }
        }
        candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, path) in candidates {
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let Some(port) = val.get("httpPort").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()) else {
                continue;
            };
            let Some(csrf) = val
                .get("csrfToken")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let sock_addr = SocketAddr::from(([127, 0, 0, 1], port));
            if TcpStream::connect_timeout(&sock_addr, Duration::from_millis(60)).is_ok() {
                return Some((format!("127.0.0.1:{port}"), csrf.to_string()));
            }
        }
        None
    }

    fn has_daemon_ls_hint_fast(&self) -> bool {
        if let Some(override_val) = &self.ls_credentials_override {
            return override_val.is_some();
        }
        if let (Ok(addr), Ok(csrf)) = (
            std::env::var("ANTIGRAVITY_LS_ADDRESS"),
            std::env::var("ANTIGRAVITY_CSRF_TOKEN"),
        ) && !addr.trim().is_empty()
            && !csrf.trim().is_empty()
        {
            return true;
        }
        let daemon_dir = self.app_data_dir.join("daemon");
        std::fs::read_dir(daemon_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("hub_") && n.ends_with(".json"))
            })
    }

    fn ls_credentials(&self) -> Option<(String, String)> {
        if let Some(override_val) = &self.ls_credentials_override {
            if let Some((addr, csrf)) = override_val
                && !addr.trim().is_empty()
                && !csrf.trim().is_empty()
            {
                return Some((addr.trim().into(), csrf.trim().into()));
            }
            return None;
        }
        if let (Ok(addr), Ok(csrf)) = (
            std::env::var("ANTIGRAVITY_LS_ADDRESS"),
            std::env::var("ANTIGRAVITY_CSRF_TOKEN"),
        ) && !addr.trim().is_empty()
            && !csrf.trim().is_empty()
        {
            return Some((addr.trim().into(), csrf.trim().into()));
        }
        self.discover_daemon_ls_credentials()
    }

    fn effective_projects_dir(&self) -> Option<PathBuf> {
        if let Some(ref dir) = self.projects_dir_override {
            return Some(dir.clone());
        }
        // 在带 LS override 的单测中不擅自读取宿主机真实 ~/.gemini/config/projects
        if self.ls_credentials_override.is_some() {
            return None;
        }
        default_projects_dir()
    }

    /// 扫描 ~/.gemini/config/projects/*.json，按工作目录（支持父目录最长前缀）自动匹配 Antigravity 项目 ID。
    pub fn resolve_project_id_for_path(&self, workspace: &Path) -> Option<String> {
        let dir = self.effective_projects_dir()?;
        resolve_project_id_for_path_in(&dir, workspace)
    }

    async fn list_live_project_ids(&self) -> Option<HashSet<String>> {
        let resp = self
            .rpc_service(
                "exa.language_server_pb.LanguageServerService",
                "ListProjects",
                json!({}),
                Duration::from_secs(3),
            )
            .await
            .ok()?;
        let arr = resp.get("projectIds").and_then(Value::as_array)?;
        let ids = arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        Some(ids)
    }

    async fn find_live_project_id(
        &self,
        spec: &DefaultProjectSpec,
        exclude_id: Option<&str>,
    ) -> Option<String> {
        let live_ids = self.list_live_project_ids().await?;
        let query_ids: Vec<String> = live_ids
            .into_iter()
            .filter(|id| id != "outside-of-project" && exclude_id != Some(id.as_str()))
            .collect();
        if query_ids.is_empty() {
            return None;
        }
        let resp = self
            .rpc_service(
                "exa.language_server_pb.LanguageServerService",
                "ReadProjects",
                json!({ "ids": query_ids }),
                Duration::from_secs(3),
            )
            .await
            .ok()?;
        let projects = resp.get("projects").and_then(Value::as_array)?;
        let entries: Vec<(String, &Value)> = projects
            .iter()
            .filter_map(|p| {
                let id = p
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())?;
                Some((id.to_string(), p))
            })
            .collect();
        let all_names = spec.all_names();
        match_project_from_values(&entries, Some(&spec.root_dir), &all_names, exclude_id)
    }

    fn sync_legacy_project_name_unlocked(
        projects_dir: &Path,
        project_id: &str,
        spec: &DefaultProjectSpec,
    ) {
        if spec.legacy_names.is_empty() {
            return;
        }
        let legacy_refs: Vec<&str> = spec.legacy_names.iter().map(String::as_str).collect();
        if let Err(e) =
            sync_legacy_project_name_in(projects_dir, project_id, &spec.name, &legacy_refs)
        {
            warn!(
                project_id = %project_id,
                target_name = %spec.name,
                error = %e,
                "平滑更新旧版 Antigravity 项目显示名失败，将继续复用原项目"
            );
        }
    }

    async fn sync_legacy_project_name(&self, project_id: &str, spec: &DefaultProjectSpec) {
        if spec.legacy_names.is_empty() {
            return;
        }
        let Some(dir) = self.effective_projects_dir() else {
            return;
        };
        if !dir.is_dir() {
            return;
        }
        let _guard = self.project_ensure_lock.lock().await;
        Self::sync_legacy_project_name_unlocked(&dir, project_id, spec);
    }

    async fn project_exists_locally(&self, project_id: &str) -> Option<bool> {
        let clean = project_id.trim();
        if clean.is_empty() {
            return Some(false);
        }
        if self.ls_credentials().is_some()
            && let Some(live_ids) = self.list_live_project_ids().await
        {
            return Some(live_ids.contains(clean));
        }
        if let Some(dir) = self.effective_projects_dir()
            && dir.is_dir()
        {
            return Some(project_file_exists_in(&dir, clean));
        }
        None
    }

    fn write_project_file_atomic(
        projects_dir: &Path,
        project_id: &str,
        body: &Value,
    ) -> Result<()> {
        if !is_safe_project_id(project_id) {
            bail!("非法 Antigravity 项目 ID: {project_id}");
        }
        std::fs::create_dir_all(projects_dir)?;
        let target = projects_dir.join(format!("{project_id}.json"));
        let tmp = projects_dir.join(format!("{project_id}.{}.tmp", uuid::Uuid::new_v4().simple()));
        let serialized = serde_json::to_string_pretty(body)?;
        std::fs::write(&tmp, serialized)?;
        if let Err(e) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }

    /// 确保目标默认项目在本机 Antigravity 中存在：先幂等查找本地与 LS，不存在时自动创建。
    async fn ensure_default_project(
        &self,
        spec: &DefaultProjectSpec,
        exclude_id: Option<&str>,
    ) -> Option<String> {
        let name = spec.name.trim();
        if name.is_empty() {
            return None;
        }
        let _guard = self.project_ensure_lock.lock().await;
        if !spec.root_dir.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(&spec.root_dir);
        }

        let live_ids = if self.ls_credentials().is_some() {
            self.list_live_project_ids().await
        } else {
            None
        };

        let all_names = spec.all_names();

        // 1. 先检查本地 projects/*.json（若 LS 在线且支持 ListProjects，则同时校验 LS 已收录）
        if let Some(dir) = self.effective_projects_dir()
            && dir.is_dir()
        {
            let disk_match = resolve_project_id_for_path_in(&dir, &spec.root_dir)
                .filter(|id| exclude_id != Some(id.as_str()))
                .or_else(|| {
                    resolve_project_id_by_names_in(&dir, &all_names)
                        .filter(|id| exclude_id != Some(id.as_str()))
                });
            if let Some(pid) = disk_match {
                let known_to_ls = live_ids
                    .as_ref()
                    .map(|ids| ids.contains(&pid))
                    .unwrap_or(true);
                if known_to_ls {
                    Self::sync_legacy_project_name_unlocked(&dir, &pid, spec);
                    return Some(pid);
                }
            }
        }

        // 2. 再检查运行中 Antigravity LS 的实时项目列表，防止重复创建同名或同目录项目
        if self.ls_credentials().is_some()
            && let Some(pid) = self.find_live_project_id(spec, exclude_id).await
        {
            if let Some(dir) = self.effective_projects_dir()
                && dir.is_dir()
            {
                Self::sync_legacy_project_name_unlocked(&dir, &pid, spec);
            }
            return Some(pid);
        }

        // 3. 本地与 LS 均不存在，自动默认创建项目
        let new_id = uuid::Uuid::new_v4().to_string();
        let folder_uri = format_folder_uri(&spec.root_dir);
        let project_obj = json!({
            "id": new_id,
            "name": name,
            "projectResources": {
                "resources": [{ "folderUri": folder_uri }]
            },
            "permissionGrants": { "v2Migrated": true },
            "settings": {},
            "isWorkspaceOnly": false,
        });

        if self.ls_credentials().is_some() {
            match self
                .rpc_service(
                    "exa.language_server_pb.LanguageServerService",
                    "CreateProject",
                    json!({
                        "project": project_obj,
                        "backend": "BACKEND_TYPE_LOCAL",
                    }),
                    Duration::from_secs(8),
                )
                .await
            {
                Ok(_) => {
                    tracing::info!(
                        project_id = %new_id,
                        project_name = %name,
                        folder_uri = %folder_uri,
                        "已自动在本地 Antigravity 创建默认项目"
                    );
                    return Some(new_id);
                }
                Err(err) => {
                    let unsupported = matches!(err.status, Some(404 | 405 | 501))
                        || err.code.as_deref() == Some("unimplemented");
                    if !unsupported {
                        warn!(
                            project_name = %name,
                            folder_uri = %folder_uri,
                            error = %err.message,
                            "通过 Antigravity LS CreateProject 自动创建默认项目失败"
                        );
                        return None;
                    }
                    warn!(
                        project_name = %name,
                        "当前 Antigravity LS 不支持 CreateProject RPC，将回退写入本地项目配置"
                    );
                }
            }
        }

        if let Some(dir) = self.effective_projects_dir() {
            match Self::write_project_file_atomic(&dir, &new_id, &project_obj) {
                Ok(()) => {
                    tracing::info!(
                        project_id = %new_id,
                        project_name = %name,
                        projects_dir = %dir.display(),
                        "已在本地 projects 目录自动写入默认 Antigravity 项目文件"
                    );
                    return Some(new_id);
                }
                Err(e) => {
                    warn!(
                        project_name = %name,
                        error = %e,
                        "写入本地 Antigravity 项目文件失败"
                    );
                }
            }
        }
        None
    }

    fn build_agentapi_command(
        &self,
        bin: &Path,
        args: &[String],
        explicit_project_id: Option<&str>,
    ) -> Command {
        let mut cmd = crate::build_native_command(bin);
        let cleaned = if let Some(ref custom) = self.env_override {
            clean_agentapi_env_pairs(custom.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        } else {
            let current: Vec<(String, String)> = std::env::vars().collect();
            clean_agentapi_env_pairs(current.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        };
        cmd.env_clear();
        cmd.envs(cleaned);
        for key in haro_core::hub_env::CREDENTIAL_KEYS { cmd.env_remove(key); }
        cmd.env_remove("HARO_HUB_TOKEN");
        let ssh_env = haro_core::resolve_active_ssh_env();
        haro_core::apply_ssh_env_to_tokio_command(&mut cmd, ssh_env.as_ref());
        if let Some(pid) = explicit_project_id.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.env("ANTIGRAVITY_PROJECT_ID", pid);
        }
        // 当从桌面端脱离终端启动时，将 daemon/hub_*.json 探测到的本机 LS 地址与 CSRF 令牌注入 agentapi 子进程
        if self.env_override.is_none()
            && let Some((ls_addr, ls_csrf)) = self.ls_credentials()
        {
            cmd.env("ANTIGRAVITY_LS_ADDRESS", ls_addr);
            cmd.env("ANTIGRAVITY_CSRF_TOKEN", ls_csrf);
        }
        cmd.args(args);
        cmd.kill_on_drop(true);
        cmd
    }

    fn is_archived(&self, conv_id: &str) -> bool {
        let path = self
            .app_data_dir
            .join("annotations")
            .join(format!("{conv_id}.pbtxt"));
        let Ok(raw) = std::fs::read_to_string(path) else {
            return false;
        };
        pbtxt_is_archived_true(&raw)
    }

    fn transcript_path(&self, conv_id: &str) -> PathBuf {
        self.app_data_dir
            .join("brain")
            .join(conv_id)
            .join(".system_generated/logs/transcript.jsonl")
    }

    async fn latest_step_index_and_tail(&self, conv_id: &str) -> (i64, TranscriptTailTracker) {
        let path = self.transcript_path(conv_id);
        tokio::task::spawn_blocking(move || read_latest_step_and_tail_blocking(&path))
            .await
            .unwrap_or_else(|_| (-1, TranscriptTailTracker::new(-1)))
    }

    async fn poll_transcript_progress(
        &self,
        tracker: &mut TranscriptTailTracker,
        conv_id: &str,
        flush_eof: bool,
    ) -> TranscriptProgress {
        let path = self.transcript_path(conv_id);
        let cid = conv_id.to_string();
        let mut moved = std::mem::replace(tracker, TranscriptTailTracker::new(tracker.after_step));
        match tokio::task::spawn_blocking(move || {
            let progress = moved.poll_path(&path, &cid, flush_eof);
            (moved, progress)
        })
        .await
        {
            Ok((updated, progress)) => {
                *tracker = updated;
                progress
            }
            Err(_) => tracker.snapshot(),
        }
    }

    #[cfg(test)]
    fn scan_progress(&self, conv_id: &str, after_step: i64) -> TranscriptProgress {
        let mut tracker = TranscriptTailTracker::new(after_step);
        tracker.poll_path(&self.transcript_path(conv_id), conv_id, true)
    }

    async fn rpc_service(
        &self,
        service: &str,
        method: &str,
        body: Value,
        timeout: Duration,
    ) -> std::result::Result<Value, RpcError> {
        let (addr, csrf) = self.ls_credentials().ok_or_else(|| RpcError {
            status: None,
            code: None,
            message: "缺少 Antigravity LS 连接凭证".into(),
            is_transport: true,
            is_timeout: false,
        })?;
        let effective_timeout = self.rpc_timeout_override.unwrap_or(timeout);
        let url = format!("http://{addr}/{service}/{method}");
        let resp = self
            .http
            .post(url)
            .timeout(effective_timeout)
            .header("Connect-Protocol-Version", "1")
            .header("x-antigravity-csrf-token", csrf)
            .json(&body)
            .send()
            .await
            .map_err(|e| RpcError {
                status: None,
                code: None,
                message: e.to_string(),
                is_transport: true,
                is_timeout: e.is_timeout(),
            })?;

        let status = resp.status();
        let text = resp.text().await.map_err(|e| RpcError {
            status: Some(status.as_u16()),
            code: None,
            message: e.to_string(),
            is_transport: true,
            is_timeout: e.is_timeout(),
        })?;

        let parsed = serde_json::from_str::<Value>(&text).ok();
        if !status.is_success() {
            let code = parsed
                .as_ref()
                .and_then(|v| v.get("code"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let msg = parsed
                .as_ref()
                .and_then(|v| v.get("message"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if text.trim().is_empty() {
                        format!("HTTP {status}")
                    } else {
                        text.clone()
                    }
                });
            let status_code = status.as_u16();
            return Err(RpcError {
                status: Some(status_code),
                code,
                message: msg,
                is_transport: false,
                is_timeout: matches!(status_code, 408 | 504),
            });
        }

        if text.trim().is_empty() {
            return Ok(json!({}));
        }
        Ok(parsed.unwrap_or_else(|| json!({ "raw": text })))
    }

    async fn rpc_raw(&self, method: &str, body: Value) -> std::result::Result<Value, RpcError> {
        self.rpc_service(
            "product.v1.ConversationService",
            method,
            body,
            Duration::from_secs(15),
        )
        .await
    }

    async fn check_existing_session(&self, conv_id: &str) -> SessionCheck {
        if self.is_archived(conv_id) {
            return SessionCheck::MissingOrArchived("本地标注文件显示会话已归档".into());
        }
        if self.ls_credentials().is_none() {
            return SessionCheck::Exists;
        }
        match self
            .rpc_service(
                "product.v1.ConversationService",
                "GetConversation",
                json!({ "conversationId": conv_id }),
                Duration::from_secs(8),
            )
            .await
        {
            Ok(val) => {
                let conv = val.get("conversation").unwrap_or(&val);
                if conv.pointer("/annotations/archived").and_then(Value::as_bool) == Some(true) {
                    SessionCheck::MissingOrArchived("Antigravity 会话已归档".into())
                } else {
                    SessionCheck::Exists
                }
            }
            Err(err) => {
                if is_unrecoverable_rpc_error(&err) {
                    SessionCheck::MissingOrArchived(err.message)
                } else {
                    SessionCheck::Unavailable(err.message)
                }
            }
        }
    }

    async fn create_conversation(&self, req: &TurnRequest, model: &str) -> Result<String> {
        let mut project_id = req
            .project_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.resolve_project_id_for_path(&req.workspace_path));

        if let Some(ref spec) = req.default_project {
            if let Some(ref pid) = project_id
                && self.project_exists_locally(pid).await == Some(false)
            {
                warn!(
                    stale_project_id = %pid,
                    target_project = %spec.name,
                    "配置的 Antigravity 项目在本机不存在，将自动匹配或默认创建本机项目"
                );
                project_id = None;
            }
            if project_id.is_none() {
                project_id = self.ensure_default_project(spec, None).await;
            } else if let Some(ref pid) = project_id {
                self.sync_legacy_project_name(pid, spec).await;
            }
        }

        let initial_prompt = req.effective_new_session_prompt();

        if self.ls_credentials().is_some() {
            let build_body = |pid: Option<&str>| {
                let mut body = json!({
                    "title": req.title.chars().take(80).collect::<String>(),
                    "model": model,
                    "tags": req.tags,
                    // CreateConversationRequest.prompt 在 protobuf 中是 repeated jetski.product.v1.Content
                    "prompt": [{ "text": initial_prompt }],
                });
                if let Some(p) = pid.map(str::trim).filter(|s| !s.is_empty()) {
                    body["projectId"] = json!(p);
                }
                body
            };

            match self
                .rpc_raw("CreateConversation", build_body(project_id.as_deref()))
                .await
            {
                Ok(resp) => {
                    let conv = resp.get("conversation").unwrap_or(&resp);
                    if let Some(cid) = conv.get("id").and_then(Value::as_str)
                        && !cid.is_empty()
                    {
                        return Ok(cid.to_string());
                    }
                    warn!("CreateConversation RPC 响应缺少 id，将回退 agentapi new-conversation");
                }
                Err(err) if err.is_timeout => {
                    warn!("CreateConversation RPC 超时（保留单次请求，不回退 CLI 防双建）: {}", err.message);
                    bail!("新建会话请求超时，为避免重复创建未自动重试，请稍后再试");
                }
                Err(err) if is_project_not_found_error(&err) && project_id.is_some() => {
                    let bad_id = project_id.clone();
                    let recovery_spec = req.default_project.clone().unwrap_or_else(|| {
                        match req.role {
                            TurnRole::Orchestrator => {
                                default_orchestrator_project_spec(req.workspace_path.clone())
                            }
                            TurnRole::Worker => {
                                default_tasks_project_spec(req.workspace_path.clone())
                            }
                        }
                    });
                    warn!(
                        bad_project_id = ?bad_id,
                        target_project = %recovery_spec.name,
                        error = %err.message,
                        "CreateConversation 报告项目不存在，自动创建/切换本机默认项目后重试"
                    );
                    project_id = self
                        .ensure_default_project(&recovery_spec, bad_id.as_deref())
                        .await;
                    match self
                        .rpc_raw("CreateConversation", build_body(project_id.as_deref()))
                        .await
                    {
                        Ok(resp) => {
                            let conv = resp.get("conversation").unwrap_or(&resp);
                            if let Some(cid) = conv.get("id").and_then(Value::as_str)
                                && !cid.is_empty()
                            {
                                return Ok(cid.to_string());
                            }
                            warn!("CreateConversation 重试响应缺少 id，将回退 agentapi new-conversation");
                        }
                        Err(retry_err) if retry_err.is_timeout => {
                            warn!(
                                "CreateConversation 重试超时（保留单次请求，不回退 CLI 防双建）: {}",
                                retry_err.message
                            );
                            bail!("新建会话请求超时，为避免重复创建未自动重试，请稍后再试");
                        }
                        Err(retry_err) => {
                            warn!(
                                "CreateConversation 重试仍失败，将回退 agentapi new-conversation: {}",
                                retry_err.message
                            );
                        }
                    }
                }
                Err(err) => {
                    warn!(
                        "CreateConversation RPC 失败，将回退 agentapi new-conversation: {}",
                        err.message
                    );
                }
            }
        }

        let bin = self
            .agentapi_bin()
            .ok_or_else(|| anyhow!("未找到 agentapi，无法创建 Antigravity 会话"))?;
        let args = vec![
            "new-conversation".into(),
            format!("--model={model}"),
            format!("--title={}", req.title.chars().take(80).collect::<String>()),
            "--".into(),
            initial_prompt.into(),
        ];
        let mut cmd = self.build_agentapi_command(&bin, &args, project_id.as_deref());
        let out = tokio::time::timeout(Duration::from_secs(20), cmd.output())
            .await
            .map_err(|_| anyhow!("agentapi new-conversation 执行超时（超过 20 秒）"))??;
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if !out.status.success() {
            bail!("agentapi new-conversation 失败: {combined}");
        }
        extract_uuid(&combined).ok_or_else(|| anyhow!("未从 agentapi 输出中解析到会话 ID"))
    }

    async fn send_followup(
        &self,
        conv_id: &str,
        prompt: &str,
        model: &str,
    ) -> std::result::Result<(), FollowupError> {
        // SendUserCascadeMessage 沿用既定会话当前模型；仅在 CLI 回退路径传入 --model={model}
        if self.ls_credentials().is_some() {
            return match self
                .rpc_service(
                    "exa.language_server_pb.LanguageServerService",
                    "SendUserCascadeMessage",
                    json!({
                        "cascadeId": conv_id,
                        "items": [{ "text": prompt }],
                    }),
                    Duration::from_secs(15),
                )
                .await
            {
                Ok(_) => Ok(()),
                Err(err) => Err(classify_rpc_followup_error(&err)),
            };
        }

        let bin = self.agentapi_bin().ok_or_else(|| {
            FollowupError::TransientOrAuth("未找到 agentapi 且缺少 LS 凭证，无法续发会话".into())
        })?;
        let args = vec![
            "send-message".into(),
            "--as-user".into(),
            format!("--model={model}"),
            conv_id.into(),
            prompt.into(),
        ];
        let mut cmd = self.build_agentapi_command(&bin, &args, None);
        let out = tokio::time::timeout(Duration::from_secs(20), cmd.output())
            .await
            .map_err(|_| {
                FollowupError::TransientOrAuth(
                    "执行 agentapi send-message 超时（超过 20 秒）".into(),
                )
            })?
            .map_err(|e| FollowupError::TransientOrAuth(format!("执行 agentapi 失败: {e}")))?;

        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let json_error = serde_json::from_str::<Value>(&stdout)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
            .filter(|s| !s.trim().is_empty());

        if out.status.success() && json_error.is_none() {
            return Ok(());
        }
        let combined = format!("{stdout}\n{stderr}");
        Err(classify_cli_followup_error(
            json_error.as_deref().unwrap_or(&combined),
        ))
    }

    async fn cancel_conversation(&self, conv_id: &str) -> Result<()> {
        let cid = conv_id.strip_prefix("agy:").unwrap_or(conv_id).trim();
        if cid.is_empty() || self.ls_credentials().is_none() {
            return Ok(());
        }
        let cancel_fut = self.rpc_service(
            "exa.language_server_pb.LanguageServerService",
            "CancelCascadeInvocation",
            json!({
                "cascadeId": cid,
                "killBackgroundTasks": true,
            }),
            Duration::from_secs(5),
        );
        let stop_fut = self.rpc_service(
            "exa.language_server_pb.LanguageServerService",
            "ForceStopCascadeTree",
            json!({ "conversationId": cid }),
            Duration::from_secs(5),
        );
        let (cancel_res, stop_res) = tokio::join!(cancel_fut, stop_fut);
        match (cancel_res, stop_res) {
            (Ok(_), _) | (_, Ok(_)) => Ok(()),
            (Err(e1), Err(e2)) => {
                bail!("取消底层 Antigravity 会话失败: {}; {}", e1.message, e2.message)
            }
        }
    }

    async fn rpc_service_cancellable(
        &self,
        service: &str,
        method: &str,
        body: Value,
        timeout: Duration,
        hooks: &TurnHooks,
    ) -> std::result::Result<Value, CancellableRpcError> {
        let mut fut = Box::pin(self.rpc_service(service, method, body, timeout));
        loop {
            if hooks.is_cancelled.as_ref().is_some_and(|f| f()) {
                return Err(CancellableRpcError::Cancelled);
            }
            tokio::select! {
                r = &mut fut => return r.map_err(CancellableRpcError::Rpc),
                _ = tokio::time::sleep(Duration::from_millis(150)) => {}
            }
        }
    }

    async fn get_all_trajectories_cached(
        &self,
        max_age: Duration,
        force_refresh: bool,
        hooks: &TurnHooks,
    ) -> std::result::Result<Value, CancellableRpcError> {
        if !force_refresh
            && max_age > Duration::ZERO
            && let Some((fetched_at, ref val)) = *self
                .trajectories_cache
                .lock()
                .expect("trajectories_cache poisoned")
            && fetched_at.elapsed() <= max_age
        {
            return Ok(val.clone());
        }

        let _guard = self.trajectories_fetch_lock.lock().await;
        if !force_refresh
            && max_age > Duration::ZERO
            && let Some((fetched_at, ref val)) = *self
                .trajectories_cache
                .lock()
                .expect("trajectories_cache poisoned")
            && fetched_at.elapsed() <= max_age
        {
            return Ok(val.clone());
        }

        let val = self
            .rpc_service_cancellable(
                "exa.language_server_pb.LanguageServerService",
                "GetAllCascadeTrajectories",
                json!({}),
                Duration::from_secs(5),
                hooks,
            )
            .await?;

        *self
            .trajectories_cache
            .lock()
            .expect("trajectories_cache poisoned") = Some((Instant::now(), val.clone()));

        Ok(val)
    }

    fn inspect_child_trajectories(
        all: &Value,
        conv_id: &str,
        last_child_sig: &mut String,
    ) -> (bool, bool) {
        let mut active_in_tree = false;
        let mut child_progressed = false;
        if let Some(summaries) = all.get("trajectorySummaries").and_then(Value::as_object) {
            let mut sig_parts = Vec::new();
            for (tid, item) in summaries {
                let is_self = tid == conv_id;
                let parent_match = item
                    .pointer("/trajectoryMetadata/parentConversationId")
                    .and_then(Value::as_str)
                    == Some(conv_id);
                let root_match = item
                    .pointer("/trajectoryMetadata/rootConversationId")
                    .and_then(Value::as_str)
                    == Some(conv_id);
                if !(is_self || parent_match || root_match) {
                    continue;
                }
                let status = item.get("status").and_then(Value::as_str).unwrap_or("");
                let not_fully_idle =
                    item.get("notFullyIdle").and_then(Value::as_bool) == Some(true);
                let has_active_children =
                    item.get("hasActiveChildren").and_then(Value::as_bool) == Some(true);
                if !is_terminal_cascade_status(status) || not_fully_idle || has_active_children {
                    active_in_tree = true;
                }
                {
                    let steps = item.get("stepCount").and_then(Value::as_i64).unwrap_or(0);
                    let mtime = item
                        .get("lastModifiedTime")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    sig_parts.push(format!("{tid}:{steps}:{mtime}:{status}"));
                }
            }
            sig_parts.sort();
            let new_sig = sig_parts.join("|");
            if !new_sig.is_empty() && new_sig != *last_child_sig {
                *last_child_sig = new_sig;
                child_progressed = true;
            }
        }
        (active_in_tree, child_progressed)
    }

    async fn check_ls_tree_idle(
        &self,
        conv_id: &str,
        after_step: i64,
        last_child_sig: &mut String,
        trajectories_max_age: Duration,
        force_refresh_trajectories: &mut bool,
        hooks: &TurnHooks,
    ) -> (bool, bool, bool, bool) {
        // 返回 (tree_idle, progress_or_confirmed_heartbeat, root_idle, cancelled).
        // An unknown state / failed request prevents completion but is NOT a heartbeat.
        // 先走按单会话 ID 的轻量查询；仅当主会话与步骤均显示空闲时才检查子会话树缓存，
        // 若提前返回则保留 *force_refresh_trajectories 直到真正拉取 GetAllCascadeTrajectories 才清零。
        let (root_idle, single_child_busy, root_active) = match self
            .rpc_service_cancellable(
                "product.v1.ConversationService",
                "GetConversation",
                json!({ "conversationId": conv_id }),
                Duration::from_secs(5),
                hooks,
            )
            .await
        {
            Ok(v) => {
                let c = v.get("conversation").unwrap_or(&v);
                let idle = c
                    .pointer("/state/runState")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s == "RUN_STATE_IDLE");
                let busy_hint = c.get("hasActiveChildren").and_then(Value::as_bool) == Some(true)
                    || c.pointer("/state/hasActiveChildren").and_then(Value::as_bool)
                        == Some(true)
                    || c.get("notFullyIdle").and_then(Value::as_bool) == Some(true)
                    || c.pointer("/state/notFullyIdle").and_then(Value::as_bool) == Some(true);
                let active = c.pointer("/state/runState").and_then(Value::as_str)
                    .is_some_and(|s| matches!(s, "RUN_STATE_RUNNING" | "RUN_STATE_WORKING"));
                // notFullyIdle also covers orphan shell commands; it alone is
                // not proof that the assistant or a child agent is still working.
                let active_child = c.get("hasActiveChildren").and_then(Value::as_bool) == Some(true)
                    || c.pointer("/state/hasActiveChildren").and_then(Value::as_bool) == Some(true);
                (idle, busy_hint, active || active_child)
            }
            Err(CancellableRpcError::Cancelled) => return (false, false, false, true),
            Err(CancellableRpcError::Rpc(_)) => (false, false, false),
        };

        if !root_idle || (single_child_busy && root_active) {
            return (false, root_active, root_idle, false);
        }

        let start_offset = after_step.max(0);
        match self
            .rpc_service_cancellable(
                "exa.language_server_pb.LanguageServerService",
                "GetCascadeTrajectorySteps",
                json!({
                    "cascadeId": conv_id,
                    "stepOffset": start_offset,
                }),
                Duration::from_secs(5),
                hooks,
            )
            .await
        {
            Ok(steps_resp) => {
                if let Some(steps) = steps_resp.get("steps").and_then(Value::as_array) {
                    let base = start_offset as usize;
                    let mut has_active_step = false;
                    let mut has_executing_step = false;
                    for (offset, step) in steps.iter().enumerate() {
                        let step_idx = (base + offset) as i64;
                        if step_idx <= after_step {
                            continue;
                        }
                        let st = step.get("status").and_then(Value::as_str).unwrap_or("");
                        if is_active_step_status(st) {
                            has_active_step = true;
                            if is_executing_step_status(st) {
                                has_executing_step = true;
                                break;
                            }
                        }
                    }
                    if has_active_step {
                        // WAITING/PENDING/QUEUED still block early completion,
                        // but only explicit RUNNING/GENERATING states renew heartbeats.
                        return (false, has_executing_step, true, false);
                    }
                }
            }
            Err(CancellableRpcError::Cancelled) => return (false, false, true, true),
            Err(CancellableRpcError::Rpc(_)) => return (false, false, true, false),
        }

        let force = *force_refresh_trajectories;
        match self
            .get_all_trajectories_cached(trajectories_max_age, force, hooks)
            .await
        {
            Ok(all) => {
                *force_refresh_trajectories = false;
                let (active_in_tree, child_progressed) =
                    Self::inspect_child_trajectories(&all, conv_id, last_child_sig);
                let active_heartbeat = all.get("trajectorySummaries").and_then(Value::as_object)
                    .is_some_and(|items| items.iter().any(|(id, item)| {
                        let in_tree = id == conv_id
                            || item.pointer("/trajectoryMetadata/parentConversationId").and_then(Value::as_str) == Some(conv_id)
                            || item.pointer("/trajectoryMetadata/rootConversationId").and_then(Value::as_str) == Some(conv_id);
                        in_tree && item.get("status").and_then(Value::as_str)
                            .is_some_and(|s| matches!(s, "CASCADE_RUN_STATUS_RUNNING" | "CASCADE_RUN_STATUS_WORKING"))
                    }));
                (!active_in_tree && !single_child_busy, child_progressed || active_heartbeat, true, false)
            }
            Err(CancellableRpcError::Cancelled) => (false, false, true, true),
            Err(CancellableRpcError::Rpc(_)) => (false, false, true, false),
        }
    }

    async fn confirm_fully_idle_via_ls(
        &self,
        conv_id: &str,
        stabilization_sec: u64,
        hooks: &TurnHooks,
    ) -> LsFullyIdleProbe {
        let res = self
            .rpc_service_cancellable(
                "exa.language_server_pb.LanguageServerService",
                "WaitForConversationFullyIdle",
                json!({
                    "conversationId": conv_id,
                    "inactivityTimeoutSeconds": 1,
                    "stabilizationDurationSeconds": stabilization_sec,
                }),
                Duration::from_secs(3),
                hooks,
            )
            .await;

        match res {
            Ok(val) => {
                if val.get("timedOut").and_then(Value::as_bool) == Some(true) {
                    LsFullyIdleProbe::StillBusy
                } else {
                    LsFullyIdleProbe::Idle
                }
            }
            Err(CancellableRpcError::Cancelled) => LsFullyIdleProbe::Cancelled,
            Err(CancellableRpcError::Rpc(err)) => {
                if err.status == Some(404)
                    || err.status == Some(405)
                    || err.status == Some(501)
                    || err.code.as_deref() == Some("unimplemented")
                {
                    LsFullyIdleProbe::Unsupported
                } else {
                    LsFullyIdleProbe::StillBusy
                }
            }
        }
    }

    /// A completed assistant can leave a silent shell command behind (for
    /// example a test process that never exits). At an *idle* timeout only,
    /// preserve its explicit final reply after verifying no agent is running
    /// and successfully stopping the orphan. Never applies to a live child,
    /// an unknown/offline LS, a waiting message, or a hard runtime limit.
    async fn recover_completed_worker(
        &self,
        conv_id: &str,
        tracker: &mut TranscriptTailTracker,
        hooks: &TurnHooks,
    ) -> OrphanRecovery {
        let before = tracker.snapshot();
        let Some(text) = before.latest_reply.as_ref().filter(|s| !looks_like_waiting_reply(s)) else {
            return OrphanRecovery::NotEligible { cancel_attempted: false };
        };
        let Ok(conversation) = self.rpc_service_cancellable(
            "product.v1.ConversationService", "GetConversation",
            json!({"conversationId":conv_id}), Duration::from_secs(5), hooks,
        ).await else {
            return OrphanRecovery::NotEligible { cancel_attempted: false };
        };
        let conversation = conversation.get("conversation").unwrap_or(&conversation);
        if conversation.pointer("/state/runState").and_then(Value::as_str) != Some("RUN_STATE_IDLE") {
            return OrphanRecovery::NotEligible { cancel_attempted: false };
        }
        let Ok(all) = self.get_all_trajectories_cached(Duration::ZERO, true, hooks).await else {
            return OrphanRecovery::NotEligible { cancel_attempted: false };
        };
        let Some(summaries) = all.get("trajectorySummaries").and_then(Value::as_object) else {
            return OrphanRecovery::NotEligible { cancel_attempted: false };
        };
        let Some(root) = summaries.get(conv_id) else {
            return OrphanRecovery::NotEligible { cancel_attempted: false };
        };
        if !matches!(root.get("status").and_then(Value::as_str), Some("CASCADE_RUN_STATUS_IDLE" | "CASCADE_RUN_STATUS_DONE"))
            || root.get("hasActiveChildren").and_then(Value::as_bool) == Some(true)
            || conversation.get("hasActiveChildren").and_then(Value::as_bool) == Some(true)
            || conversation.pointer("/state/hasActiveChildren").and_then(Value::as_bool) == Some(true)
        { return OrphanRecovery::NotEligible { cancel_attempted: false }; }
        for (id, child) in summaries {
            if id == conv_id { continue; }
            if child.pointer("/trajectoryMetadata/parentConversationId").and_then(Value::as_str) != Some(conv_id)
                && child.pointer("/trajectoryMetadata/rootConversationId").and_then(Value::as_str) != Some(conv_id)
            { continue; }
            if !child.get("status").and_then(Value::as_str).is_some_and(is_terminal_cascade_status)
                || child.get("notFullyIdle").and_then(Value::as_bool) == Some(true)
                || child.get("hasActiveChildren").and_then(Value::as_bool) == Some(true)
            { return OrphanRecovery::NotEligible { cancel_attempted: false }; }
        }
        if hooks.is_cancelled.as_ref().is_some_and(|f| f()) {
            return OrphanRecovery::NotEligible { cancel_attempted: false };
        }
        // Re-read immediately before cleanup: new work invalidates the candidate.
        let current = self.poll_transcript_progress(tracker, conv_id, true).await;
        if current.latest_record_signature != before.latest_record_signature {
            return OrphanRecovery::NotEligible { cancel_attempted: false };
        }
        if self.cancel_conversation(conv_id).await.is_err() {
            return OrphanRecovery::NotEligible { cancel_attempted: true };
        }
        let after = self.poll_transcript_progress(tracker, conv_id, true).await;
        if hooks.is_cancelled.as_ref().is_some_and(|f| f())
            || after.latest_record_signature != before.latest_record_signature
            || after.latest_reply.as_ref() != Some(text)
        { return OrphanRecovery::NotEligible { cancel_attempted: true }; }
        warn!(steps = after.tool_steps, last_max_step = after.max_step,
            "已核实助手结束并停止静默残留命令，回收最终回复");
        OrphanRecovery::Recovered(TurnResult {
            session_id: format!("agy:{conv_id}"),
            reply_text: text.clone(),
            steps: after.tool_steps.max(1),
        })
    }

    async fn fetch_gatekeeper_models(&self, addr: &str) -> Result<AntigravityGatekeeperModels> {
        if let Ok(guard) = self.gatekeeper_models_cache.lock()
            && let Some((ts, cached_addr, catalog)) = guard.as_ref()
            && cached_addr == addr
            && ts.elapsed() < GATEKEEPER_MODELS_TTL
        {
            return Ok(catalog.clone());
        }
        let avail = self
            .rpc_service(
                "exa.language_server_pb.LanguageServerService",
                "GetAvailableModels",
                json!({}),
                Duration::from_secs(5),
            )
            .await
            .map_err(|e| anyhow!("读取 Antigravity 模型列表失败: {}", e.message))?;
        let parsed = parse_antigravity_gatekeeper_models(&avail)
            .ok_or_else(|| anyhow!("Antigravity 模型列表格式无效"))?;
        if let Ok(mut guard) = self.gatekeeper_models_cache.lock() {
            *guard = Some((Instant::now(), addr.to_string(), parsed.clone()));
        }
        Ok(parsed)
    }

    async fn fetch_live_model_catalog(&self) -> Option<AntigravityModelCatalog> {
        self.ls_credentials()?;
        if let Ok(cfg) = self
            .rpc_service(
                "exa.language_server_pb.LanguageServerService",
                "GetCascadeModelConfigData",
                json!({}),
                Duration::from_secs(3),
            )
            .await
            && let Some(parsed) = parse_antigravity_cascade_model_config(&cfg)
        {
            return Some(parsed);
        }
        if let Ok(avail) = self
            .rpc_service(
                "exa.language_server_pb.LanguageServerService",
                "GetAvailableModels",
                json!({}),
                Duration::from_secs(3),
            )
            .await
            && let Some(parsed) = parse_antigravity_available_models(&avail)
        {
            return Some(parsed);
        }
        None
    }

    fn build_probe_info(
        &self,
        app_installed: bool,
        bin: Option<PathBuf>,
        has_ls: bool,
        catalog: AntigravityModelCatalog,
    ) -> HarnessInfo {
        let available = has_ls || bin.is_some();
        let note = match (has_ls, bin.is_some()) {
            (true, _) => "已通过 Antigravity 原生服务直连，支持桌面端实时可见与交互".into(),
            (false, true) => "已检测到 agentapi，可拉起桌面端 Antigravity 交互会话".into(),
            _ => "未检测到 Antigravity.app 或 agentapi".into(),
        };
        HarnessInfo {
            kind: HarnessKind::Antigravity,
            display_name: "Antigravity".into(),
            available,
            app_installed,
            binary_path: bin.map(|p| p.to_string_lossy().to_string()),
            version: if app_installed { Some("App 已安装".into()) } else { None },
            capabilities: vec![
                "交互式桌面会话".into(),
                "内置浏览器".into(),
                "MCP 生态".into(),
                "总管 / 干活双支持".into(),
            ],
            note,
            models: catalog.models,
            default_model: catalog.default_model,
            model_source: catalog.model_source,
            models_live: catalog.models_live,
        }
    }
}

enum CancellableRpcError {
    Rpc(RpcError),
    Cancelled,
}

enum LsFullyIdleProbe {
    Idle,
    StillBusy,
    Unsupported,
    Cancelled,
}

#[async_trait]
impl Harness for AntigravityHarness {
    fn capabilities(&self) -> crate::HarnessCapabilities {
        crate::HarnessCapabilities { readonly_sandbox: self.supports_readonly_sandbox(), archive_sync: true, stateless_gatekeeper: true }
    }
    fn available_locally(&self) -> bool { true }

    fn kind(&self) -> HarnessKind {
        HarnessKind::Antigravity
    }

    async fn run_gatekeeper(&self, model: &str, prompt: &str) -> Result<String> {
        anyhow::ensure!(prompt.chars().count() <= 4000, "门卫输入超限");
        let (addr, _) = self
            .ls_credentials()
            .ok_or_else(|| anyhow!("未检测到运行中的 Antigravity LanguageServer"))?;
        let catalog = self.fetch_gatekeeper_models(&addr).await?;
        let model_enum = resolve_gatekeeper_model_enum(model, &catalog)?;
        let resp = self
            .rpc_service(
                "exa.language_server_pb.LanguageServerService",
                "GetModelResponse",
                json!({
                    "prompt": prompt,
                    "systemPrompt": crate::gatekeeper::system_prompt(),
                    "model": model_enum,
                }),
                Duration::from_secs(12),
            )
            .await
            .map_err(|e| anyhow!("Antigravity 门卫调用失败: {}", e.message))?;
        if resp
            .get("toolCalls")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty())
        {
            bail!("门卫意外请求了工具");
        }
        resp.get("response")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("门卫缺少结果"))
    }

    async fn archive_state(&self, session_id: &str) -> Result<Option<bool>> {
        let id = crate::normalize_session_id_for_prefix(Some(session_id), "agy:")
            .ok_or_else(|| anyhow!("会话编号无效"))?;
        uuid::Uuid::parse_str(&id)?;
        let path = self.app_data_dir.join("annotations").join(format!("{id}.pbtxt"));
        tokio::task::spawn_blocking(move || {
            let raw = match std::fs::read_to_string(path) {
                Ok(s) => s,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            if raw.trim().is_empty() || raw.len() > 65536 {
                return Ok(None);
            }
            Ok(parse_archive_annotation(&raw))
        })
        .await?
    }
    async fn set_archived(&self, session_id: &str, archived: bool) -> Result<()> {
        let id = crate::normalize_session_id_for_prefix(Some(session_id), "agy:")
            .ok_or_else(|| anyhow!("会话编号无效"))?;
        uuid::Uuid::parse_str(&id)?;
        // Antigravity protojson expects an RFC 3339 timestamp string for google.protobuf.Timestamp.
        let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        self.rpc_service(
            "exa.language_server_pb.LanguageServerService",
            "UpdateConversationAnnotations",
            serde_json::json!({
                "cascadeId": id,
                "annotations": {
                    "archived": archived,
                    "archivalStatusTimestamp": ts,
                },
                "mergeAnnotations": true,
            }),
            Duration::from_secs(15),
        )
        .await
        .map_err(|e| anyhow!("Antigravity 归档失败：{}", e.message))?;
        for _ in 0..10 {
            if self.archive_state(&id).await? == Some(archived) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        bail!("归档请求已返回，但客户端标记未确认更新")
    }

    async fn verify_archive_capability(&self) -> Result<String> {
        if self.ls_credentials().is_none() {
            bail!("未检测到运行中的 Antigravity LanguageServer，暂无法核验归档接口");
        }
        self.rpc_service(
            "exa.language_server_pb.LanguageServerService",
            "GetAllCascadeTrajectories",
            json!({}),
            Duration::from_secs(10),
        )
        .await
        .map_err(|e| anyhow!("Antigravity LanguageServer 探测失败：{}", e.message))?;
        let annotations_dir = self.app_data_dir.join("annotations");
        if !annotations_dir.is_dir() {
            bail!(
                "Antigravity annotations 目录不存在（请先在 Antigravity 中至少打开一个对话）"
            );
        }
        Ok("已连通 Antigravity LanguageServer（RFC3339 归档协议 + annotations/*.pbtxt 回读就绪）".into())
    }

    async fn probe(&self) -> HarnessInfo {
        let app_installed = Self::detect_desktop_app_installed();
        let bin = self.agentapi_bin();
        let has_ls = self.ls_credentials().is_some();
        let live_catalog = if has_ls {
            self.fetch_live_model_catalog().await
        } else {
            None
        };
        let catalog = match live_catalog {
            Some(c) => {
                if let Ok(mut guard) = self.model_catalog_cache.lock() {
                    *guard = Some(c.clone());
                }
                c
            }
            None => builtin_antigravity_catalog(),
        };
        self.build_probe_info(app_installed, bin, has_ls, catalog)
    }

    async fn probe_fast(&self) -> HarnessInfo {
        let app_installed = Self::detect_desktop_app_installed();
        let bin = self.agentapi_bin();
        let has_ls = self.has_daemon_ls_hint_fast();
        let catalog = self
            .model_catalog_cache
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_else(builtin_antigravity_catalog);
        self.build_probe_info(app_installed, bin, has_ls, catalog)
    }

    async fn cancel_session(&self, session_id: &str) -> Result<()> {
        self.cancel_conversation(session_id).await
    }

    async fn ensure_mcp_tools_fresh(
        &self,
        expected_sig: &str,
        required_tools: &[&str],
        force_refresh: bool,
    ) -> bool {
        if self.ls_credentials().is_none() {
            return false;
        }
        let expected_cmd = self.expected_haro_hub_mcp_command();
        let need_force = force_refresh && {
            let guard = self.mcp_refresh_state.lock().unwrap();
            guard.refreshed_sig.as_deref() != Some(expected_sig)
        };
        if !need_force {
            match self
                .check_live_mcp_freshness(expected_cmd.as_deref(), required_tools)
                .await
            {
                Ok(true) => return true,
                Ok(false) => {}
                Err(err) => {
                    warn!(%err, expected_sig, "检查 Antigravity haro-hub MCP 状态失败");
                    return false;
                }
            }
        }
        {
            let mut guard = self.mcp_refresh_state.lock().unwrap();
            if let Some(last) = guard.last_attempt
                && last.elapsed() < Duration::from_secs(30)
            {
                return false;
            }
            guard.last_attempt = Some(Instant::now());
        }
        tracing::info!(
            expected_sig,
            force_refresh = need_force,
            "检测到 Antigravity haro-hub MCP 需要刷新或重载，正在触发热刷新"
        );
        if let Err(err) = self
            .rpc_service(
                "exa.language_server_pb.LanguageServerService",
                "RefreshMcpServers",
                json!({ "serverName": self.hub_mcp_service_name(), "shallow": false }),
                Duration::from_secs(10),
            )
            .await
        {
            warn!(err = %err.message, "触发 Antigravity RefreshMcpServers 失败");
            return false;
        }
        for attempt in 0..4 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            match self
                .check_live_mcp_freshness(expected_cmd.as_deref(), required_tools)
                .await
            {
                Ok(true) => {
                    self.mcp_refresh_state.lock().unwrap().refreshed_sig =
                        Some(expected_sig.to_string());
                    tracing::info!(expected_sig, "Antigravity haro-hub MCP 工具热刷新完成");
                    return true;
                }
                Ok(false) => continue,
                Err(err) => {
                    warn!(%err, "刷新后复核 Antigravity haro-hub MCP 状态失败");
                    return false;
                }
            }
        }
        warn!(expected_sig, "Antigravity haro-hub MCP 刷新后仍未包含期望工具或新路径");
        false
    }

    async fn run_turn(&self, req: TurnRequest, hooks: TurnHooks) -> Result<TurnResult> {
        let start = Instant::now();
        if let Some(mode) = req.execution_mode {
            crate::execution_mode::validate_mode(HarnessKind::Antigravity, mode, req.readonly_sandbox)?;
        }
        if req.role == TurnRole::Worker && req.readonly_sandbox {
            bail!("Antigravity 引擎不支持物理只读沙盒，已拒绝执行只读受限后台任务");
        }
        let cached_catalog = self.model_catalog_cache.lock().ok().and_then(|g| g.clone());
        let model = resolve_antigravity_model(
            req.model.as_deref(),
            req.reasoning_effort.as_deref(),
            req.role,
            cached_catalog.as_ref(),
        );

        let existing =
            crate::normalize_session_id_for_prefix(req.existing_session_id.as_deref(), "agy:");

        let (conv_id, after_step, initial_tracker) = if let Some(cid) = existing {
            match self.check_existing_session(&cid).await {
                SessionCheck::MissingOrArchived(reason) => {
                    warn!("Antigravity 原会话 {cid} 不可用（{reason}），将使用完整启动提示词新建会话");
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
                    (
                        self.create_conversation(&req, &model).await?,
                        -1,
                        TranscriptTailTracker::new(-1),
                    )
                }
                SessionCheck::Unavailable(reason) => {
                    warn!("检查 Antigravity 会话 {cid} 状态失败（保留原会话）: {reason}");
                    bail!("对话服务暂时异常，已为你保留原有上下文，请稍后再试");
                }
                SessionCheck::Exists => {
                    if let (Some(pid), Some(spec)) = (
                        req.project_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty()),
                        req.default_project.as_ref(),
                    ) {
                        self.sync_legacy_project_name(pid, spec).await;
                    }
                    let (step, tracker) = self.latest_step_index_and_tail(&cid).await;
                    match self.send_followup(&cid, &req.prompt, &model).await {
                        Ok(()) => (cid, step, tracker),
                        Err(FollowupError::Unrecoverable(reason)) => {
                            warn!(
                                "Antigravity 原会话 {cid} 已损坏或缺失（{reason}），将使用完整启动提示词新建会话"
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
                            (
                                self.create_conversation(&req, &model).await?,
                                -1,
                                TranscriptTailTracker::new(-1),
                            )
                        }
                        Err(FollowupError::TransientOrAuth(reason)) => {
                            warn!("续发 Antigravity 会话 {cid} 失败（保留原会话）: {reason}");
                            bail!("暂时无法继续当前对话，已为你保留原有上下文，请稍后再试");
                        }
                    }
                }
            }
        } else {
            if hooks.is_cancelled.as_ref().is_some_and(|f| f()) {
                return Ok(TurnResult {
                    session_id: String::new(),
                    reply_text: String::new(),
                    steps: 0,
                });
            }
            (
                self.create_conversation(&req, &model).await?,
                -1,
                TranscriptTailTracker::new(-1),
            )
        };

        let mut tail_tracker = initial_tracker;

        if let Some(cb) = &hooks.on_session_ready {
            cb(format!("agy:{conv_id}"));
        }

        if hooks.is_cancelled.as_ref().is_some_and(|f| f()) {
            let _ = self.cancel_conversation(&conv_id).await;
            return Ok(TurnResult {
                session_id: format!("agy:{conv_id}"),
                reply_text: String::new(),
                steps: 0,
            });
        }

        let mut last_activity = Instant::now();
        let mut deadline = crate::timeout::TurnDeadline::new(req.hard_timeout_sec, req.idle_timeout_sec, req.role);
        let mut last_record_signature = 0;
        let mut last_live_poll: Option<Instant> = None;
        let mut last_max_step = after_step;
        let mut last_steps = 0usize;
        let mut last_progress = String::new();
        let mut last_child_sig = String::new();
        let mut consecutive_no_ls_stable_polls = 0usize;
        let mut prev_pending_bg = 0usize;
        let mut prev_root_idle = false;
        let mut need_fresh_tree_check = false;
        let has_ls = self.ls_credentials().is_some();

        let limit = loop {
            if hooks.is_cancelled.as_ref().is_some_and(|f| f()) {
                let _ = self.cancel_conversation(&conv_id).await;
                return Ok(TurnResult {
                    session_id: format!("agy:{conv_id}"),
                    reply_text: String::new(),
                    steps: last_steps,
                });
            }

            let progress = self
                .poll_transcript_progress(&mut tail_tracker, &conv_id,
                    expired(start.elapsed(), req.hard_timeout_sec) || expired(last_activity.elapsed(), req.idle_timeout_sec))
                .await;
            let bg_cleared = prev_pending_bg > 0 && progress.pending_background_tasks == 0;
            prev_pending_bg = progress.pending_background_tasks;
            let step_advanced = observe_step(
                progress.max_step, &mut last_max_step, &mut last_activity, Instant::now(),
            );
            let record_changed = progress.latest_record_signature != 0
                && progress.latest_record_signature != last_record_signature;
            last_record_signature = progress.latest_record_signature;
            let advanced = step_advanced || record_changed;
            if advanced {
                last_activity = Instant::now();
                consecutive_no_ls_stable_polls = 0;
            }
            if advanced || bg_cleared {
                need_fresh_tree_check = true;
            }
            if progress.tool_steps > last_steps {
                last_steps = progress.tool_steps;
                if let Some(cb) = &hooks.on_step {
                    cb(progress.tool_steps);
                }
            }
            if !progress.progress_label.is_empty() && progress.progress_label != last_progress {
                last_progress = progress.progress_label.clone();
                if let Some(cb) = &hooks.on_progress {
                    cb(progress.progress_label);
                }
            }

            if let Some(ref text) = progress.latest_reply {
                let waiting_phrase = looks_like_waiting_reply(text);
                if has_ls {
                    let traj_max_age = if progress.pending_background_tasks > 0 {
                        Duration::from_secs(5)
                    } else {
                        Duration::from_millis(1500)
                    };
                    if !prev_root_idle {
                        need_fresh_tree_check = true;
                    }
                    let mut refreshed_live_this_tick = need_fresh_tree_check;
                    let (tree_idle, child_progressed, root_idle, cancelled) = self
                        .check_ls_tree_idle(
                            &conv_id,
                            after_step,
                            &mut last_child_sig,
                            traj_max_age,
                            &mut need_fresh_tree_check,
                            &hooks,
                        )
                        .await;
                    if !root_idle || !tree_idle {
                        refreshed_live_this_tick = false;
                    }
                    prev_root_idle = root_idle;
                    if cancelled {
                        let _ = self.cancel_conversation(&conv_id).await;
                        return Ok(TurnResult {
                            session_id: format!("agy:{conv_id}"),
                            reply_text: String::new(),
                            steps: last_steps,
                        });
                    }
                    if child_progressed {
                        last_activity = Instant::now();
                        consecutive_no_ls_stable_polls = 0;
                    }
                    if !tree_idle || !root_idle {
                        consecutive_no_ls_stable_polls = 0;
                    }
                    if tree_idle && root_idle {
                        match self.confirm_fully_idle_via_ls(&conv_id, 1, &hooks).await {
                            LsFullyIdleProbe::Cancelled => {
                                let _ = self.cancel_conversation(&conv_id).await;
                                return Ok(TurnResult {
                                    session_id: format!("agy:{conv_id}"),
                                    reply_text: String::new(),
                                    steps: last_steps,
                                });
                            }
                            LsFullyIdleProbe::StillBusy => {
                                consecutive_no_ls_stable_polls = 0;
                            }
                            LsFullyIdleProbe::Unsupported => {
                                if (progress.pending_background_tasks == 0
                                    || (req.role == TurnRole::Worker && !waiting_phrase
                                        && consecutive_no_ls_stable_polls >= 1))
                                    && (!waiting_phrase || consecutive_no_ls_stable_polls >= 3)
                                {
                                    // 若底层不支持 WaitForConversationFullyIdle 且本轮刚命中共享缓存，放行前强制直查一次最新子会话树
                                    let safe_to_finish = if refreshed_live_this_tick {
                                        true
                                    } else {
                                        let mut force_final = true;
                                        let (fresh_idle, fresh_progressed, fresh_root, fresh_cancel) =
                                            self.check_ls_tree_idle(
                                                &conv_id,
                                                after_step,
                                                &mut last_child_sig,
                                                Duration::ZERO,
                                                &mut force_final,
                                                &hooks,
                                            )
                                            .await;
                                        prev_root_idle = fresh_root;
                                        if fresh_cancel {
                                            let _ = self.cancel_conversation(&conv_id).await;
                                            return Ok(TurnResult {
                                                session_id: format!("agy:{conv_id}"),
                                                reply_text: String::new(),
                                                steps: last_steps,
                                            });
                                        }
                                        if fresh_progressed {
                                            last_activity = Instant::now();
                                        }
                                        fresh_idle && fresh_root
                                    };
                                    if safe_to_finish {
                                        return Ok(TurnResult {
                                            session_id: format!("agy:{conv_id}"),
                                            reply_text: text.clone(),
                                            steps: last_steps.max(1),
                                        });
                                    }
                                    consecutive_no_ls_stable_polls = 0;
                                }
                                consecutive_no_ls_stable_polls += 1;
                            }
                            LsFullyIdleProbe::Idle => {
                                let recheck = self
                                    .poll_transcript_progress(&mut tail_tracker, &conv_id, false)
                                    .await;
                                if recheck.max_step > last_max_step {
                                    last_max_step = recheck.max_step;
                                    last_activity = Instant::now();
                                    consecutive_no_ls_stable_polls = 0;
                                } else {
                                    let final_text =
                                        recheck.latest_reply.unwrap_or_else(|| text.clone());
                                    let final_steps = recheck.tool_steps.max(last_steps).max(1);
                                    return Ok(TurnResult {
                                        session_id: format!("agy:{conv_id}"),
                                        reply_text: final_text,
                                        steps: final_steps,
                                    });
                                }
                            }
                        }
                    }
                } else {
                    if !advanced && progress.pending_background_tasks == 0 {
                        consecutive_no_ls_stable_polls += 1;
                    } else {
                        consecutive_no_ls_stable_polls = 0;
                    }
                    let needed_polls = if waiting_phrase { 4 } else { 2 };
                    if progress.pending_background_tasks == 0
                        && consecutive_no_ls_stable_polls >= needed_polls
                    {
                        return Ok(TurnResult {
                            session_id: format!("agy:{conv_id}"),
                            reply_text: text.clone(),
                            steps: last_steps.max(1),
                        });
                    }
                }
            } else if has_ls && (last_live_poll.is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
                || expired(last_activity.elapsed(), req.idle_timeout_sec)
                || expired(start.elapsed(), req.hard_timeout_sec)) {
                // Check the root even before any text has been flushed. Repeated
                // successful RUNNING responses are explicit heartbeats; transport
                // errors and unknown states never renew the idle budget.
                let mut force_fresh = true;
                let (_, child_progressed, _, cancelled) = self
                    .check_ls_tree_idle(
                        &conv_id,
                        after_step,
                        &mut last_child_sig,
                        Duration::ZERO,
                        &mut force_fresh,
                        &hooks,
                    )
                    .await;
                last_live_poll = Some(Instant::now());
                if cancelled {
                    let _ = self.cancel_conversation(&conv_id).await;
                    return Ok(TurnResult {
                        session_id: format!("agy:{conv_id}"),
                        reply_text: String::new(),
                        steps: last_steps,
                    });
                }
                if child_progressed {
                    last_activity = Instant::now();
                }
            }

            if let Some(limit) = deadline.expired(start.elapsed(), last_activity.elapsed()) {
                break limit;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };

        // Only cancel after bounded grace polls exhausted the normal completion
        // checks. Never turn an intermediate reply from an active tree into success.
        let mut cancel_attempted = false;
        if req.role == TurnRole::Worker && limit == crate::timeout::TimeoutKind::Idle {
            match self.recover_completed_worker(&conv_id, &mut tail_tracker, &hooks).await {
                OrphanRecovery::Recovered(result) => return Ok(result),
                OrphanRecovery::NotEligible { cancel_attempted: attempted } => {
                    cancel_attempted = attempted;
                }
            }
        }
        if !cancel_attempted {
            let _ = self.cancel_conversation(&conv_id).await;
        }
        if hooks.is_cancelled.as_ref().is_some_and(|f| f()) {
            return Ok(TurnResult {
                session_id: format!("agy:{conv_id}"),
                reply_text: String::new(),
                steps: last_steps,
            });
        }
        let message = deadline.message(limit, "Antigravity", start.elapsed(), last_activity.elapsed(), last_steps);
        warn!(?limit, elapsed_sec = start.elapsed().as_secs(), idle_sec = last_activity.elapsed().as_secs(),
            last_max_step, steps = last_steps, "{message}");
        Err(anyhow::Error::new(ReplyTimeout).context(message))
    }
}

enum OrphanRecovery {
    Recovered(TurnResult),
    NotEligible { cancel_attempted: bool },
}

fn is_terminal_cascade_status(status: &str) -> bool {
    matches!(
        status.trim(),
        "CASCADE_RUN_STATUS_IDLE"
            | "CASCADE_RUN_STATUS_DONE"
            | "CASCADE_RUN_STATUS_CANCELED"
            | "CASCADE_RUN_STATUS_CANCELLED"
            | "CASCADE_RUN_STATUS_ERROR"
    )
}

fn is_active_step_status(status: &str) -> bool {
    matches!(
        status.trim(),
        "CORTEX_STEP_STATUS_RUNNING"
            | "CORTEX_STEP_STATUS_PENDING"
            | "CORTEX_STEP_STATUS_QUEUED"
            | "CORTEX_STEP_STATUS_GENERATING"
            | "CORTEX_STEP_STATUS_WAITING"
    )
}

fn is_executing_step_status(status: &str) -> bool {
    matches!(
        status.trim(),
        "CORTEX_STEP_STATUS_RUNNING" | "CORTEX_STEP_STATUS_GENERATING"
    )
}

fn looks_like_waiting_reply(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 160 {
        return false;
    }
    let lower = trimmed.to_lowercase();
    (lower.starts_with("waiting for ")
        || lower.contains("waiting for background task")
        || lower.contains("waiting for subagent")
        || lower.contains("waiting for readonly")
        || trimmed.contains("正在等待后台")
        || trimmed.contains("等待后台任务")
        || trimmed.contains("等待子任务")
        || trimmed.contains("等待子会话"))
        && !lower.contains("completed")
        && !trimmed.contains("已完成")
}

fn strip_generic_timestamps(content: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = content.lines().collect();
    let mut idx = 0usize;
    if lines
        .get(idx)
        .is_some_and(|l| l.trim_start().starts_with("Created At:"))
    {
        idx += 1;
    }
    if lines
        .get(idx)
        .is_some_and(|l| l.trim_start().starts_with("Completed At:"))
    {
        idx += 1;
    }
    lines.drain(0..idx);
    lines
}

fn is_background_task_entry_id(id: &str) -> bool {
    id.contains("/task-") || id.starts_with("task-")
}

fn belongs_to_conv_or_unprefixed(tid: &str, conv_id: &str) -> bool {
    if conv_id.is_empty() {
        return true;
    }
    if let Some((prefix, _)) = tid.split_once('/') {
        return conv_id.starts_with(prefix) || prefix == conv_id;
    }
    tid.starts_with("task-")
}

fn update_background_tracking_from_generic(
    content: &str,
    conv_id: &str,
    active_bg_ids: &mut HashSet<String>,
) {
    let body_lines = strip_generic_timestamps(content);
    let Some(first_line) = body_lines.first().map(|l| l.trim()) else {
        return;
    };

    if let Some(rest) =
        first_line.strip_prefix("Tool is running as a background task with task id:")
        && let Some(tid) = rest.split_whitespace().next()
    {
        let clean = tid.trim();
        if !clean.is_empty() && belongs_to_conv_or_unprefixed(clean, conv_id) {
            active_bg_ids.insert(clean.to_string());
        }
        return;
    }

    if first_line == "Created the following subagent:" {
        let json_body = body_lines[1..].join("\n");
        if let Some(sub_id) = extract_uuid(&json_body) {
            active_bg_ids.insert(sub_id);
        }
        return;
    }

    if first_line == "No background tasks are currently running." {
        active_bg_ids.retain(|id| !is_background_task_entry_id(id));
        return;
    }

    if first_line.starts_with("You have ")
        && first_line.contains("background task")
        && first_line.contains("currently running:")
    {
        let tail = body_lines[1..].join("\n");
        if let Ok(items) = serde_json::from_str::<Vec<Value>>(&tail) {
            let live_ids: HashSet<String> = items
                .iter()
                .filter_map(|v| v.get("taskId").and_then(Value::as_str).map(str::to_string))
                .collect();
            active_bg_ids.retain(|id| !is_background_task_entry_id(id) || live_ids.contains(id));
        }
        return;
    }

    if let Some(rest) = first_line.strip_prefix("Task:")
        && let Some(tid) = rest.split_whitespace().next()
    {
        let status_header: String = body_lines
            .iter()
            .take_while(|l| !l.trim_start().starts_with("Log output:"))
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        if status_header.contains("Status: DONE")
            || status_header.contains("Status: FAILED")
            || status_header.contains("Status: CANCELLED")
            || status_header.contains("Status: CANCELED")
            || status_header.contains("Status: KILLED")
        {
            active_bg_ids.remove(tid.trim());
        }
    }
}

fn clear_resolved_background_ids_from_system_msg(
    content: &str,
    active_bg_ids: &mut HashSet<String>,
) {
    if active_bg_ids.is_empty() {
        return;
    }
    let mut resolved = Vec::new();
    for id in active_bg_ids.iter() {
        if content.contains(&format!("sender={id}")) || content.contains(id) {
            resolved.push(id.clone());
        }
    }
    for id in resolved {
        active_bg_ids.remove(&id);
    }
}

fn contains_transient_or_auth_marker(lower: &str) -> bool {
    [
        "permission_denied",
        "permission denied",
        "unauthenticated",
        "unauthorized",
        "forbidden",
        "only be used by a sidecar",
        "does not match target project_id",
        "csrf",
        "timed out",
        "timeout",
        "connection refused",
        "deadline_exceeded",
        "resource_exhausted",
        "unavailable",
        "unimplemented",
        "page not found",
    ]
    .iter()
    .any(|m| lower.contains(m))
}

fn contains_unrecoverable_session_marker(lower: &str) -> bool {
    [
        "trajectory not found",
        "not found in any store",
        "does not exist",
        "is archived",
        "archived: true",
        "quarantining corrupt",
        "corrupt proto",
        "failed to unmarshal",
        "invalid wire",
    ]
    .iter()
    .any(|m| lower.contains(m))
        || (lower.contains("conversation") && lower.contains("not found"))
        || (lower.contains("not_found") && !contains_transient_or_auth_marker(lower))
}

fn is_project_not_found_error(err: &RpcError) -> bool {
    if err.is_transport {
        return false;
    }
    let lower = err.message.to_lowercase();
    (err.code.as_deref() == Some("not_found")
        || lower.contains("not_found")
        || lower.contains("not found"))
        && lower.contains("project")
}

fn is_unrecoverable_rpc_error(err: &RpcError) -> bool {
    if err.is_transport {
        return false;
    }
    if matches!(err.status, Some(401 | 403 | 408 | 429)) || err.status.is_some_and(|s| s >= 500) {
        return false;
    }
    let lower = err.message.to_lowercase();
    if contains_transient_or_auth_marker(&lower) {
        return false;
    }
    err.code.as_deref() == Some("not_found")
        || contains_unrecoverable_session_marker(&lower)
}

fn classify_rpc_followup_error(err: &RpcError) -> FollowupError {
    if is_unrecoverable_rpc_error(err) {
        FollowupError::Unrecoverable(err.message.clone())
    } else {
        FollowupError::TransientOrAuth(err.message.clone())
    }
}

fn classify_cli_followup_error(output: &str) -> FollowupError {
    let lower = output.to_lowercase();
    if contains_transient_or_auth_marker(&lower) {
        return FollowupError::TransientOrAuth(output.trim().to_string());
    }
    if contains_unrecoverable_session_marker(&lower) {
        return FollowupError::Unrecoverable(output.trim().to_string());
    }
    FollowupError::TransientOrAuth(output.trim().to_string())
}

fn describe_tool(tc: &Value) -> String {
    let name = tc
        .get("name")
        .or_else(|| tc.pointer("/function/name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    match name {
        n if n.contains("spawn_task") => "正在派发后台执行任务...".into(),
        n if n.contains("subscribe_task") => "正在关联已有共享任务...".into(),
        n if n.contains("steer_task") => "正在向后台任务同步新要求...".into(),
        n if n.contains("cancel_task") => "正在中止后台任务...".into(),
        n if n.contains("add_bulletin") => "正在同步跨群公共黑板报...".into(),
        n if n.contains("request_approval") => "正在提交高危操作审批单...".into(),
        n if n.contains("search_history") => "正在翻查历史消息记录...".into(),
        n if n.contains("record_lesson") => "正在记录长期规矩与经验...".into(),
        n if n.contains("send_image") => "正在向企微发送图片...".into(),
        _ => "正在调用工具处理中...".into(),
    }
}

fn extract_uuid(text: &str) -> Option<String> {
    for token in text.split(|c: char| !c.is_ascii_hexdigit() && c != '-') {
        if token.len() == 36
            && token.chars().nth(8) == Some('-')
            && token.chars().nth(13) == Some('-')
            && token.chars().nth(18) == Some('-')
            && token.chars().nth(23) == Some('-')
        {
            return Some(token.to_string());
        }
    }
    None
}

fn pbtxt_is_archived_true(raw: &str) -> bool {
    parse_archive_annotation(raw) == Some(true)
}

/// Only a complete protobuf text marker is a client fact. Strings and comments cannot set state.
fn parse_archive_annotation(raw: &str) -> Option<bool> {
    let mut top = String::new();
    let mut chars = raw.chars().peekable();
    let mut depth = 0usize;
    let mut found_content = false;
    while let Some(ch) = chars.next() {
        match ch {
            '#' => { for c in chars.by_ref() { if c == '\n' { break; } } }
            '/' if chars.peek() == Some(&'/') => { chars.next(); for c in chars.by_ref() { if c == '\n' { break; } } }
            '\'' | '"' => {
                let quote = ch; let mut closed = false;
                while let Some(c) = chars.next() {
                    if c == '\\' { chars.next()?; } else if c == quote { closed = true; break; }
                }
                if !closed { return None; }
                if depth == 0 { top.push_str(" value "); }
                found_content = true;
            }
            '{' | '<' => { if depth==0 {top.push_str(" value ");} depth += 1; found_content = true; }
            '}' | '>' => { if depth == 0 { return None; } depth -= 1; }
            ':' if depth == 0 => top.push_str(" : "),
            _ if depth == 0 => { top.push(ch); if !ch.is_whitespace() { found_content = true; } }
            _ => {}
        }
    }
    if depth != 0 || !found_content || top.trim_end().ends_with(':') { return None; }
    let tokens: Vec<_> = top.split_whitespace().collect();
    let mut archived = false;
    for (index, token) in tokens.iter().enumerate() {
        if *token == "archived" {
            if tokens.get(index + 1) != Some(&":") { return None; }
            archived = match tokens.get(index + 2).copied() { Some("true") => true, Some("false") => false, _ => return None };
        }
    }
    Some(archived)
}

#[cfg(test)]
mod tests {
    include!("antigravity_timeout_tests.rs");
    use super::*;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::{Json, Router};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[test]
    fn checkpoint_and_tool_advance_but_repeat_polls_do_not_extend_forever() {
        let mut tracker = TranscriptTailTracker::new(572);
        let mut last_step = 572;
        let start = Instant::now();
        let mut active = start;
        let mut poll = |seconds, step, kind: &str| {
            let now = start + Duration::from_secs(seconds);
            let line = serde_json::json!({"step_index":step,"type":kind});
            tracker.apply_line(&line.to_string(), "test");
            observe_step(tracker.max_step, &mut last_step, &mut active, now);
            expired(now.duration_since(active), Some(300))
        };
        assert!(!poll(46, 574, "GENERIC"));
        assert!(!poll(346, 575, "CHECKPOINT")); // Progress exactly on the idle boundary.
        assert!(!poll(645, 575, "CHECKPOINT"));
        assert!(poll(646, 575, "CHECKPOINT"));
        assert!(!expired(Duration::from_secs(599), Some(600)));
        assert!(expired(Duration::from_secs(600), Some(600)));
        assert!(!expired(Duration::from_secs(600), None));
    }

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn make_temp_dir(label: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "agy-resolve-test-{}-{label}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_project(projects_dir: &Path, id: &str, name: &str, folders: &[&str]) {
        let resources: Vec<Value> = folders
            .iter()
            .map(|f| json!({ "folderUri": format!("file://{f}") }))
            .collect();
        let body = json!({
            "id": id,
            "name": name,
            "projectResources": { "resources": resources },
        });
        std::fs::write(
            projects_dir.join(format!("{id}.json")),
            serde_json::to_string_pretty(&body).unwrap(),
        )
        .unwrap();
    }

    fn write_transcript_lines(app_data: &Path, conv_id: &str, lines: &[Value]) {
        let log_dir = app_data
            .join("brain")
            .join(conv_id)
            .join(".system_generated/logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        let body = lines
            .iter()
            .map(|v| serde_json::to_string(v).unwrap())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(log_dir.join("transcript.jsonl"), body).unwrap();
    }

    #[derive(Clone, Default)]
    struct MockLsState {
        calls: Arc<Mutex<Vec<(String, Value)>>>,
        get_conv_status: Arc<Mutex<(StatusCode, Value)>>,
        send_msg_status: Arc<Mutex<(StatusCode, Value)>>,
        create_conv_id: Arc<Mutex<String>>,
        create_delay_ms: Arc<Mutex<u64>>,
        trajectories: Arc<Mutex<Value>>,
        trajectory_steps: Arc<Mutex<Value>>,
        fully_idle_queue: Arc<Mutex<Vec<(StatusCode, Value)>>>,
        annotations_dir: Arc<Mutex<Option<PathBuf>>>,
        mcp_states: Arc<Mutex<Value>>,
        mcp_states_after_refresh: Arc<Mutex<Option<Value>>>,
        cancel_status: Arc<Mutex<Option<StatusCode>>>,
    }

    async fn spawn_mock_ls(state: MockLsState) -> (String, tokio::task::JoinHandle<()>) {
        let router = Router::new()
            .route(
                "/product.v1.ConversationService/GetConversation",
                post(
                    |State(st): State<MockLsState>, Json(body): Json<Value>| async move {
                        st.calls
                            .lock()
                            .unwrap()
                            .push(("GetConversation".into(), body));
                        let (code, payload) = st.get_conv_status.lock().unwrap().clone();
                        (code, Json(payload))
                    },
                ),
            )
            .route(
                "/product.v1.ConversationService/CreateConversation",
                post(
                    |State(st): State<MockLsState>, Json(body): Json<Value>| async move {
                        st.calls
                            .lock()
                            .unwrap()
                            .push(("CreateConversation".into(), body.clone()));
                        let delay_ms = *st.create_delay_ms.lock().unwrap();
                        if delay_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        }
                        if !body.get("prompt").is_some_and(Value::is_array) {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(json!({
                                    "code": "invalid_argument",
                                    "message": "proto: syntax error: CreateConversationRequest.prompt must be repeated Content array"
                                })),
                            );
                        }
                        let cid = st.create_conv_id.lock().unwrap().clone();
                        (
                            StatusCode::OK,
                            Json(json!({ "conversation": { "id": cid } })),
                        )
                    },
                ),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/SendUserCascadeMessage",
                post(
                    |State(st): State<MockLsState>, Json(body): Json<Value>| async move {
                        st.calls
                            .lock()
                            .unwrap()
                            .push(("SendUserCascadeMessage".into(), body));
                        let (code, payload) = st.send_msg_status.lock().unwrap().clone();
                        (code, Json(payload))
                    },
                ),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/GetAllCascadeTrajectories",
                post(
                    |State(st): State<MockLsState>, Json(body): Json<Value>| async move {
                        st.calls
                            .lock()
                            .unwrap()
                            .push(("GetAllCascadeTrajectories".into(), body));
                        let payload = st.trajectories.lock().unwrap().clone();
                        (StatusCode::OK, Json(payload))
                    },
                ),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
                post(
                    |State(st): State<MockLsState>, Json(body): Json<Value>| async move {
                        st.calls
                            .lock()
                            .unwrap()
                            .push(("GetCascadeTrajectorySteps".into(), body.clone()));
                        let step_offset =
                            body.get("stepOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
                        let payload = st.trajectory_steps.lock().unwrap().clone();
                        let sliced = payload
                            .get("steps")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                let start = step_offset.min(arr.len());
                                json!({ "steps": arr[start..] })
                            })
                            .unwrap_or(payload);
                        (StatusCode::OK, Json(sliced))
                    },
                ),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/WaitForConversationFullyIdle",
                post(
                    |State(st): State<MockLsState>, Json(body): Json<Value>| async move {
                        st.calls
                            .lock()
                            .unwrap()
                            .push(("WaitForConversationFullyIdle".into(), body));
                        let mut q = st.fully_idle_queue.lock().unwrap();
                        let (code, payload) = if q.is_empty() {
                            (StatusCode::OK, json!({}))
                        } else if q.len() == 1 {
                            q[0].clone()
                        } else {
                            q.remove(0)
                        };
                        (code, Json(payload))
                    },
                ),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/CancelCascadeInvocation",
                post(
                    |State(st): State<MockLsState>, Json(body): Json<Value>| async move {
                        st.calls
                            .lock()
                            .unwrap()
                            .push(("CancelCascadeInvocation".into(), body));
                        let code = st.cancel_status.lock().unwrap().unwrap_or(StatusCode::OK);
                        (code, Json(json!({})))
                    },
                ),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/ForceStopCascadeTree",
                post(
                    |State(st): State<MockLsState>, Json(body): Json<Value>| async move {
                        st.calls
                            .lock()
                            .unwrap()
                            .push(("ForceStopCascadeTree".into(), body));
                        if let Some(code) = *st.cancel_status.lock().unwrap() {
                            return (code, Json(json!({})));
                        }
                        (
                            StatusCode::OK,
                            Json(json!({ "stoppedConversationIds": ["c1"] })),
                        )
                    },
                ),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/UpdateConversationAnnotations",
                post(
                    |State(st): State<MockLsState>, Json(body): Json<Value>| async move {
                        st.calls
                            .lock()
                            .unwrap()
                            .push(("UpdateConversationAnnotations".into(), body.clone()));
                        let ts_ok = body
                            .pointer("/annotations/archivalStatusTimestamp")
                            .and_then(Value::as_str)
                            .is_some_and(|s| s.ends_with('Z') && s.contains('T'));
                        if !ts_ok {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(json!({
                                    "code": "invalid_argument",
                                    "message": "proto: syntax error: unexpected token {"
                                })),
                            );
                        }
                        if let (Some(cid), Some(archived), Some(dir)) = (
                            body.get("cascadeId").and_then(Value::as_str),
                            body.pointer("/annotations/archived").and_then(Value::as_bool),
                            st.annotations_dir.lock().unwrap().clone(),
                        ) {
                            let _ = std::fs::create_dir_all(&dir);
                            let _ = std::fs::write(
                                dir.join(format!("{cid}.pbtxt")),
                                format!("archived: {archived}\n"),
                            );
                        }
                        (StatusCode::OK, Json(json!({})))
                    },
                ),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/GetMcpServerStates",
                post(
                    |State(st): State<MockLsState>, Json(body): Json<Value>| async move {
                        st.calls
                            .lock()
                            .unwrap()
                            .push(("GetMcpServerStates".into(), body));
                        let payload = st.mcp_states.lock().unwrap().clone();
                        (StatusCode::OK, Json(payload))
                    },
                ),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/RefreshMcpServers",
                post(
                    |State(st): State<MockLsState>, Json(body): Json<Value>| async move {
                        st.calls
                            .lock()
                            .unwrap()
                            .push(("RefreshMcpServers".into(), body));
                        if let Some(next) = st.mcp_states_after_refresh.lock().unwrap().take() {
                            *st.mcp_states.lock().unwrap() = next;
                        }
                        (StatusCode::OK, Json(json!({})))
                    },
                ),
            )
            .with_state(state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (addr, handle)
    }

    #[test]
    fn resolve_project_id_matches_longest_parent_prefix_without_sibling_false_positive() {
        let tmp = make_temp_dir("prefix");
        let projects_dir = tmp.join("projects");
        let ws_root = tmp.join("workspace");
        let tasks_root = ws_root.join("wecom-tasks");
        let task_subdir = tasks_root.join("T-20261211-001-demo");
        let sibling_dir = ws_root.join("wecom-tasks-extra");
        let nonexistent_subdir = tasks_root.join("T-20261211-not-created-yet");

        std::fs::create_dir_all(&projects_dir).unwrap();
        std::fs::create_dir_all(&task_subdir).unwrap();
        std::fs::create_dir_all(&sibling_dir).unwrap();

        let ws_canon = ws_root.canonicalize().unwrap();
        let tasks_canon = tasks_root.canonicalize().unwrap();

        write_project(
            &projects_dir,
            "proj-workspace",
            "工作区总项目",
            &[ws_canon.to_str().unwrap()],
        );
        write_project(
            &projects_dir,
            "proj-tasks",
            DEFAULT_TASKS_PROJECT_NAME,
            &[tasks_canon.to_str().unwrap()],
        );
        write_project(&projects_dir, "proj-name-only", "my-named-ws", &[]);

        assert_eq!(
            resolve_project_id_for_path_in(&projects_dir, &tasks_root).as_deref(),
            Some("proj-tasks")
        );
        assert_eq!(
            resolve_project_id_for_path_in(&projects_dir, &task_subdir).as_deref(),
            Some("proj-tasks")
        );
        assert_eq!(
            resolve_project_id_for_path_in(&projects_dir, &nonexistent_subdir).as_deref(),
            Some("proj-tasks")
        );
        assert_eq!(
            resolve_project_id_for_path_in(&projects_dir, &sibling_dir).as_deref(),
            Some("proj-workspace")
        );
        assert_eq!(
            resolve_project_id_for_path_in(&projects_dir, &tmp.join("my-named-ws")).as_deref(),
            Some("proj-name-only")
        );
        assert_eq!(
            resolve_project_id_by_name_in(&projects_dir, DEFAULT_TASKS_PROJECT_NAME).as_deref(),
            Some("proj-tasks")
        );
        assert_eq!(
            resolve_project_id_by_names_in(&projects_dir, TASKS_PROJECT_NAME_CANDIDATES).as_deref(),
            Some("proj-tasks")
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn send_followup_scrubs_polluted_tool_env_vars_before_spawning_agentapi() {
        let tmp = make_temp_dir("scrub-env");
        let fake_bin = tmp.join("agentapi");
        let env_dump = tmp.join("dumped_env.txt");
        let script = format!(
            "#!/bin/sh\nenv > '{}'\necho '{{\"response\":{{\"ok\":true}}}}'\n",
            env_dump.display()
        );
        std::fs::write(&fake_bin, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let polluted_env = vec![
            ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
            ("ANTIGRAVITY_AGENT".into(), "1".into()),
            ("ANTIGRAVITY_CONVERSATION_ID".into(), "worker-conv".into()),
            ("ANTIGRAVITY_TRAJECTORY_ID".into(), "worker-traj".into()),
            ("ANTIGRAVITY_PROJECT_ID".into(), "aaa46518-wrong".into()),
            (
                "ANTIGRAVITY_SOURCE_METADATA".into(),
                r#"{"tool":{"conversationId":"worker-conv"}}"#.into(),
            ),
            ("KEEP_ME".into(), "preserved".into()),
        ];

        let harness = AntigravityHarness::with_test_config(
            tmp.clone(),
            None,
            None,
            Some(fake_bin),
            Some(polluted_env),
        );
        #[cfg(unix)]
        harness.send_followup("00000000-0000-4000-8000-000000000001", "你好", "flash").await.unwrap();
        #[cfg(windows)]
        {
            let shell=PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32/WindowsPowerShell/v1.0/powershell.exe");
            let script=format!("Get-ChildItem Env: | Where-Object {{ $_.Name -eq 'KEEP_ME' -or $_.Name -like 'ANTIGRAVITY_*' }} | ForEach-Object {{ $_.Name + '=' + $_.Value }} | Set-Content -Encoding utf8 -LiteralPath '{}'",env_dump.to_string_lossy().replace('\'',"''"));
            let mut cmd=harness.build_agentapi_command(&shell,&["-NoProfile".into(),"-Command".into(),script],None);
            cmd.env("SystemRoot",std::env::var("SystemRoot").unwrap());
            assert!(cmd.output().await.unwrap().status.success());
        }

        let dumped = std::fs::read_to_string(&env_dump).unwrap();
        assert!(!dumped.contains("ANTIGRAVITY_AGENT="));
        assert!(!dumped.contains("ANTIGRAVITY_CONVERSATION_ID="));
        assert!(!dumped.contains("ANTIGRAVITY_TRAJECTORY_ID="));
        assert!(!dumped.contains("ANTIGRAVITY_PROJECT_ID="));
        assert!(!dumped.contains("ANTIGRAVITY_SOURCE_METADATA="));
        assert!(dumped.contains("KEEP_ME=preserved"));

        // 合法 sidecar source metadata 在 CLI 回退路径下应被保留，避免误伤 --as-user
        assert!(is_valid_sidecar_source_metadata(
            r#"{"sidecar":{"sidecarId":"wecom-digital-employee"}}"#
        ));
        assert!(!is_valid_sidecar_source_metadata(
            r#"{"tool":{"conversationId":"675f05fc"}}"#
        ));

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn run_turn_forbids_silent_recreate_on_auth_or_transient_errors_and_recreates_with_full_prompt_when_missing() {
        let tmp = make_temp_dir("followup-guard");
        let existing_cid = "00000000-0000-4000-8000-000000000099";
        let recreated_cid = "new-conv-1111-2222-3333-444455556666";

        // 1. 权限/跨项目拒绝（403）或服务端错误（500）时，绝不能静默新建空白会话
        let ls_state = MockLsState::default();
        *ls_state.get_conv_status.lock().unwrap() = (
            StatusCode::OK,
            json!({
                "id": existing_cid,
                "annotations": { "archived": false },
                "state": { "runState": "RUN_STATE_IDLE" }
            }),
        );
        *ls_state.send_msg_status.lock().unwrap() = (
            StatusCode::FORBIDDEN,
            json!({
                "code": "permission_denied",
                "message": "source project_id \"aaa46518\" does not match target project_id \"7be9cacd\""
            }),
        );
        *ls_state.create_conv_id.lock().unwrap() = recreated_cid.into();

        let (addr, srv) = spawn_mock_ls(ls_state.clone()).await;
        let harness = AntigravityHarness::with_test_config(
            tmp.clone(),
            None,
            Some((addr, "csrf-1".into())),
            None,
            None,
        );

        let req = TurnRequest {
            execution_mode: None,
            existing_session_id: Some(format!("agy:{existing_cid}")),
            title: "[哈罗] 私聊 · 主人".into(),
            prompt: "【新消息】（session_key=dm:owner）\n测试防分裂".into(),
            new_session_prompt: Some("你是数字员工「哈罗」的窗口接待总管。\n【长期记忆】\n规则1\n\n【本轮新消息】\n测试防分裂".into()),
            role: TurnRole::Orchestrator,
            workspace_path: tmp.clone(),
            model: Some("flash".into()),
            reasoning_effort: None,
            project_id: Some("7be9cacd-3593-4029-9f9a-47fadc6fc148".into()),
            default_project: None,
            tags: vec!["haro-orchestrator".into()],
            readonly_sandbox: false,
            turn_token: None,
            hard_timeout_sec: Some(5),
            idle_timeout_sec: None,
        };

        let err = harness
            .run_turn(req.clone(), TurnHooks::default())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("已为你保留原有上下文"), "got: {err}");
        assert!(!err.contains(existing_cid), "must not leak raw UUID: {err}");
        assert!(
            !ls_state
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|(m, _)| m == "CreateConversation"),
            "must NOT call CreateConversation on 403 error"
        );

        // 1b. HTTP 404 page not found（网关/路由/旧端口，并非会话缺失）也绝不能重建会话
        ls_state.calls.lock().unwrap().clear();
        *ls_state.get_conv_status.lock().unwrap() = (
            StatusCode::NOT_FOUND,
            json!({ "message": "404 page not found" }),
        );
        let err_404_page = harness
            .run_turn(req.clone(), TurnHooks::default())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err_404_page.contains("已为你保留原有上下文"),
            "got: {err_404_page}"
        );
        assert!(
            !ls_state
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|(m, _)| m == "CreateConversation"),
            "must NOT recreate conversation on generic '404 page not found'"
        );

        // 2. 只有当 GetConversation 或 SendUserCascadeMessage 确认 404/已归档时，才允许新建会话，且第一句必须使用完整人设 prompt
        ls_state.calls.lock().unwrap().clear();
        *ls_state.get_conv_status.lock().unwrap() = (
            StatusCode::NOT_FOUND,
            json!({
                "code": "not_found",
                "message": "trajectory not found"
            }),
        );
        write_transcript_lines(
            &tmp,
            recreated_cid,
            &[json!({
                "step_index": 1,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "tool_calls": [],
                "content": "已按完整人设接管回复。"
            })],
        );
        // 新建后的 GetConversation 必须返回 IDLE
        let calls_ref = ls_state.calls.clone();
        let get_status_ref = ls_state.get_conv_status.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let has_created = calls_ref
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(m, _)| m == "CreateConversation");
                if has_created {
                    *get_status_ref.lock().unwrap() = (
                        StatusCode::OK,
                        json!({
                            "id": recreated_cid,
                            "annotations": { "archived": false },
                            "state": { "runState": "RUN_STATE_IDLE" }
                        }),
                    );
                    break;
                }
            }
        });

        let res = harness.run_turn(req, TurnHooks::default()).await.unwrap();
        assert_eq!(res.session_id, format!("agy:{recreated_cid}"));
        assert_eq!(res.reply_text, "已按完整人设接管回复。");

        let calls = ls_state.calls.lock().unwrap();
        let create_body = calls
            .iter()
            .find(|(m, _)| m == "CreateConversation")
            .map(|(_, b)| b.clone())
            .expect("expected CreateConversation on confirmed 404");
        let sent_first_prompt = create_body["prompt"][0]["text"]
            .as_str()
            .expect("CreateConversation.prompt must match repeated jetski.product.v1.Content");
        assert!(sent_first_prompt.contains("你是数字员工「哈罗」的窗口接待总管"));
        assert!(!sent_first_prompt.starts_with("【新消息】"));
        assert_eq!(
            create_body["projectId"].as_str(),
            Some("7be9cacd-3593-4029-9f9a-47fadc6fc148")
        );

        srv.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn run_turn_does_not_finish_prematurely_while_waiting_for_subagent_or_background_task() {
        let tmp = make_temp_dir("wait-idle");
        let conv_id = "e8a60541-d51f-414d-80be-2bc996573ef8";

        let ls_state = MockLsState::default();
        *ls_state.get_conv_status.lock().unwrap() = (
            StatusCode::OK,
            json!({
                "id": conv_id,
                "annotations": { "archived": false },
                "state": { "runState": "RUN_STATE_IDLE" }
            }),
        );
        *ls_state.send_msg_status.lock().unwrap() = (StatusCode::OK, json!({}));
        // 模拟子会话仍在运行，即使主会话当前处于 RUN_STATE_IDLE 且输出了 "Waiting for background tasks."
        *ls_state.trajectories.lock().unwrap() = json!({
            "trajectorySummaries": {
                conv_id: {
                    "status": "CASCADE_RUN_STATUS_IDLE",
                    "trajectoryMetadata": { "rootConversationId": conv_id }
                },
                "7cda8feb-subagent": {
                    "status": "CASCADE_RUN_STATUS_RUNNING",
                    "stepCount": 12,
                    "lastModifiedTime": "2026-12-11T07:47:13Z",
                    "trajectoryMetadata": {
                        "parentConversationId": conv_id,
                        "rootConversationId": conv_id
                    }
                }
            }
        });
        // 包含历史步骤 0..=2（其中 step 0 曾处于 RUNNING），校验 stepOffset=2 时不会被历史步骤卡死
        *ls_state.trajectory_steps.lock().unwrap() = json!({
            "steps": [
                { "status": "CORTEX_STEP_STATUS_RUNNING" },
                { "status": "CORTEX_STEP_STATUS_DONE" },
                { "status": "CORTEX_STEP_STATUS_DONE" },
                { "status": "CORTEX_STEP_STATUS_DONE" },
                { "status": "CORTEX_STEP_STATUS_DONE" }
            ]
        });
        *ls_state.fully_idle_queue.lock().unwrap() = vec![
            (StatusCode::OK, json!({ "timedOut": true })),
            (StatusCode::OK, json!({})),
        ];

        write_transcript_lines(
            &tmp,
            conv_id,
            &[
                json!({
                    "step_index": 1,
                    "type": "GENERIC",
                    "status": "RUNNING",
                    "content": "Tool is running as a background task with task id: e8a60541/task-1"
                }),
                json!({
                    "step_index": 2,
                    "type": "PLANNER_RESPONSE",
                    "status": "DONE",
                    "tool_calls": [],
                    "content": "Waiting for background tasks."
                }),
            ],
        );

        let (addr, srv) = spawn_mock_ls(ls_state.clone()).await;
        let harness = AntigravityHarness::with_test_config(
            tmp.clone(),
            None,
            Some((addr, "csrf-2".into())),
            None,
            None,
        );

        let tmp_updater = tmp.clone();
        let traj_ref = ls_state.trajectories.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(650)).await;
            // 子会话完结、唤醒主会话产出最终验收结论
            *traj_ref.lock().unwrap() = json!({
                "trajectorySummaries": {
                    conv_id: {
                        "status": "CASCADE_RUN_STATUS_IDLE",
                        "trajectoryMetadata": { "rootConversationId": conv_id }
                    },
                    "7cda8feb-subagent": {
                        "status": "CASCADE_RUN_STATUS_IDLE",
                        "stepCount": 86,
                        "lastModifiedTime": "2026-12-11T07:51:23Z",
                        "trajectoryMetadata": {
                            "parentConversationId": conv_id,
                            "rootConversationId": conv_id
                        }
                    }
                }
            });
            write_transcript_lines(
                &tmp_updater,
                conv_id,
                &[
                    json!({
                        "step_index": 1,
                        "type": "GENERIC",
                        "status": "RUNNING",
                        "content": "Tool is running as a background task with task id: e8a60541/task-1"
                    }),
                    json!({
                        "step_index": 2,
                        "type": "PLANNER_RESPONSE",
                        "status": "DONE",
                        "tool_calls": [],
                        "content": "Waiting for background tasks."
                    }),
                    json!({
                        "step_index": 3,
                        "type": "SYSTEM_MESSAGE",
                        "status": "DONE",
                        "content": "sender=e8a60541/task-1"
                    }),
                    json!({
                        "step_index": 4,
                        "type": "PLANNER_RESPONSE",
                        "status": "DONE",
                        "tool_calls": [],
                        "content": "已完成开发、审稿并打包通过。"
                    }),
                ],
            );
        });

        let req = TurnRequest {
            execution_mode: None,
            existing_session_id: Some(format!("agy:{conv_id}")),
            title: "后台任务测试".into(),
            prompt: "执行".into(),
            new_session_prompt: None,
            role: TurnRole::Worker,
            workspace_path: tmp.clone(),
            model: Some("pro".into()),
            reasoning_effort: None,
            project_id: None,
            default_project: None,
            tags: vec![],
            readonly_sandbox: false,
            turn_token: None,
            hard_timeout_sec: Some(15),
            idle_timeout_sec: None,
        };

        let res = harness.run_turn(req, TurnHooks::default()).await.unwrap();
        assert_eq!(res.reply_text, "已完成开发、审稿并打包通过。");
        assert_ne!(res.reply_text, "Waiting for background tasks.");
        assert!(
            ls_state.calls.lock().unwrap().iter().any(|(m, b)| {
                m == "GetCascadeTrajectorySteps"
                    && b.get("stepOffset").and_then(Value::as_i64) == Some(2)
                    && b.get("startIndex").is_none()
            }),
            "GetCascadeTrajectorySteps must send stepOffset matching latest_step_index"
        );

        srv.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn transcript_tail_tracker_handles_incremental_partial_lines_and_truncation_reset() {
        let tmp = make_temp_dir("tail-tracker");
        let conv_id = "11111111-2222-3333-4444-555555555555";
        let harness = AntigravityHarness::with_test_config(tmp.clone(), None, None, None, None);

        write_transcript_lines(
            &tmp,
            conv_id,
            &[json!({
                "step_index": 0,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "tool_calls": [],
                "content": "旧消息"
            })],
        );

        let (after_step, mut tracker) = harness.latest_step_index_and_tail(conv_id).await;
        assert_eq!(after_step, 0);

        let path = harness.transcript_path(conv_id);
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        use std::io::Write;
        // 写入完整工具步 + 后台任务开始 + 半行（包含多字节中文字符，无结尾换行）
        let line1 = serde_json::to_string(&json!({
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "tool_calls": [{"read_file": {"Path": "/tmp/a.rs"}}],
            "content": ""
        }))
        .unwrap();
        let line2 = serde_json::to_string(&json!({
            "step_index": 2,
            "type": "GENERIC",
            "status": "RUNNING",
            "content": "Tool is running as a background task with task id: 11111111/sub-1"
        }))
        .unwrap();
        let full_line3 = serde_json::to_string(&json!({
            "step_index": 3,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "tool_calls": [],
            "content": "增量读取中文进度正常"
        }))
        .unwrap();
        // 在 UTF-8 中文多字节正中间切一刀，验证跨读半行缓冲不乱码
        let split_at = full_line3.find("中文").unwrap() + 1;
        let line3_part1 = &full_line3.as_bytes()[..split_at];
        let line3_part2 = &full_line3.as_bytes()[split_at..];

        writeln!(f, "{line1}").unwrap();
        writeln!(f, "{line2}").unwrap();
        f.write_all(line3_part1).unwrap();
        f.flush().unwrap();

        let p1 = harness
            .poll_transcript_progress(&mut tracker, conv_id, false)
            .await;
        assert_eq!(p1.tool_steps, 1);
        assert_eq!(p1.pending_background_tasks, 1);
        assert_eq!(p1.max_step, 2);
        assert!(p1.latest_reply.is_none());

        // 补齐半行尾部及 SYSTEM_MESSAGE 清零后台任务
        f.write_all(line3_part2).unwrap();
        writeln!(f).unwrap();
        let line4 = serde_json::to_string(&json!({
            "step_index": 4,
            "type": "SYSTEM_MESSAGE",
            "status": "DONE",
            "content": "sender=11111111/sub-1"
        }))
        .unwrap();
        writeln!(f, "{line4}").unwrap();
        f.flush().unwrap();
        drop(f);

        let p2 = harness
            .poll_transcript_progress(&mut tracker, conv_id, false)
            .await;
        assert_eq!(p2.tool_steps, 1);
        assert_eq!(p2.pending_background_tasks, 0);
        assert_eq!(p2.max_step, 4);
        assert_eq!(p2.latest_reply.as_deref(), Some("增量读取中文进度正常"));

        // 模拟文件被截断并重写（更短的新内容）
        write_transcript_lines(
            &tmp,
            conv_id,
            &[json!({
                "step_index": 1,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "tool_calls": [],
                "content": "截断重写后新回复"
            })],
        );
        let p3 = harness
            .poll_transcript_progress(&mut tracker, conv_id, false)
            .await;
        assert_eq!(p3.max_step, 1);
        assert_eq!(p3.tool_steps, 0);
        assert_eq!(p3.latest_reply.as_deref(), Some("截断重写后新回复"));

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn check_ls_tree_idle_prioritizes_single_session_rpc_and_throttles_all_trajectories() {
        let tmp = make_temp_dir("ls-throttle");
        let conv_id = "22222222-3333-4444-5555-666666666666";
        let ls_state = MockLsState::default();
        // 1. 主会话仍在 RUNNING：仅调用 GetConversation，不触发全量 GetAllCascadeTrajectories
        *ls_state.get_conv_status.lock().unwrap() = (
            StatusCode::OK,
            json!({
                "id": conv_id,
                "annotations": { "archived": false },
                "state": { "runState": "RUN_STATE_RUNNING" }
            }),
        );
        *ls_state.trajectory_steps.lock().unwrap() = json!({
            "steps": [
                { "status": "CORTEX_STEP_STATUS_DONE" },
                { "status": "CORTEX_STEP_STATUS_RUNNING" }
            ]
        });
        *ls_state.trajectories.lock().unwrap() = json!({ "trajectorySummaries": {} });

        let (addr, srv) = spawn_mock_ls(ls_state.clone()).await;
        let harness = AntigravityHarness::with_test_config(
            tmp.clone(),
            None,
            Some((addr, "csrf-throttle".into())),
            None,
            None,
        );

        let mut sig = String::new();
        let hooks = TurnHooks::default();
        let mut sticky_force = true;
        let (idle, _, root_idle, _) = harness
            .check_ls_tree_idle(
                conv_id,
                0,
                &mut sig,
                Duration::from_secs(5),
                &mut sticky_force,
                &hooks,
            )
            .await;
        assert!(!idle);
        assert!(!root_idle);
        // 主会话未 IDLE 提前返回时，必须保留 sticky force_refresh 不丢失
        assert!(sticky_force);
        {
            let calls = ls_state.calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, "GetConversation");
        }

        // 2. 主会话 IDLE 但步骤仍 RUNNING：调 GetConversation + GetCascadeTrajectorySteps，仍不调全量，仍保留 sticky_force
        ls_state.calls.lock().unwrap().clear();
        *ls_state.get_conv_status.lock().unwrap() = (
            StatusCode::OK,
            json!({
                "id": conv_id,
                "annotations": { "archived": false },
                "state": { "runState": "RUN_STATE_IDLE" }
            }),
        );
        let (idle, _, root_idle, _) = harness
            .check_ls_tree_idle(
                conv_id,
                0,
                &mut sig,
                Duration::from_secs(5),
                &mut sticky_force,
                &hooks,
            )
            .await;
        assert!(!idle);
        assert!(root_idle);
        assert!(sticky_force);
        {
            let calls = ls_state.calls.lock().unwrap();
            let methods: Vec<_> = calls.iter().map(|(m, _)| m.as_str()).collect();
            assert_eq!(methods, vec!["GetConversation", "GetCascadeTrajectorySteps"]);
        }

        // 3. 主会话与步骤均 IDLE：sticky_force 生效触发刷新并在拉取成功后清零；TTL 内连续轮询命中缓存不重查
        ls_state.calls.lock().unwrap().clear();
        *ls_state.trajectory_steps.lock().unwrap() = json!({
            "steps": [
                { "status": "CORTEX_STEP_STATUS_DONE" },
                { "status": "CORTEX_STEP_STATUS_DONE" }
            ]
        });
        let (idle1, _, _, _) = harness
            .check_ls_tree_idle(
                conv_id,
                0,
                &mut sig,
                Duration::from_secs(5),
                &mut sticky_force,
                &hooks,
            )
            .await;
        assert!(idle1);
        assert!(!sticky_force);
        let (idle2, _, _, _) = harness
            .check_ls_tree_idle(
                conv_id,
                0,
                &mut sig,
                Duration::from_secs(5),
                &mut sticky_force,
                &hooks,
            )
            .await;
        assert!(idle2);
        let all_traj_count_before_force = ls_state
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == "GetAllCascadeTrajectories")
            .count();
        assert_eq!(all_traj_count_before_force, 1);

        // force_refresh=true 时立即绕过缓存刷新并消耗标记
        let mut force_again = true;
        let (idle3, _, _, _) = harness
            .check_ls_tree_idle(
                conv_id,
                0,
                &mut sig,
                Duration::from_secs(5),
                &mut force_again,
                &hooks,
            )
            .await;
        assert!(idle3);
        assert!(!force_again);
        let all_traj_count_after_force = ls_state
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == "GetAllCascadeTrajectories")
            .count();
        assert_eq!(all_traj_count_after_force, 2);

        srv.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn run_turn_with_unsupported_fully_idle_and_stale_cache_waits_for_running_child_tree() {
        let tmp = make_temp_dir("unsupported-stale-cache");
        let conv_id = "33333333-4444-5555-6666-777777777777";
        let ls_state = MockLsState::default();
        *ls_state.get_conv_status.lock().unwrap() = (
            StatusCode::OK,
            json!({
                "id": conv_id,
                "annotations": { "archived": false },
                "state": { "runState": "RUN_STATE_RUNNING" }
            }),
        );
        *ls_state.send_msg_status.lock().unwrap() = (StatusCode::OK, json!({}));
        *ls_state.trajectory_steps.lock().unwrap() = json!({
            "steps": [
                { "status": "CORTEX_STEP_STATUS_DONE" },
                { "status": "CORTEX_STEP_STATUS_DONE" },
                { "status": "CORTEX_STEP_STATUS_DONE" }
            ]
        });
        // 服务端子会话已处于 RUNNING，且 WaitForConversationFullyIdle 模拟不支持 (HTTP 404)
        *ls_state.trajectories.lock().unwrap() = json!({
            "trajectorySummaries": {
                conv_id: {
                    "status": "CASCADE_RUN_STATUS_IDLE",
                    "trajectoryMetadata": { "rootConversationId": conv_id }
                },
                "child-running-1": {
                    "status": "CASCADE_RUN_STATUS_RUNNING",
                    "stepCount": 3,
                    "lastModifiedTime": "2026-12-11T08:00:00Z",
                    "trajectoryMetadata": {
                        "parentConversationId": conv_id,
                        "rootConversationId": conv_id
                    }
                }
            }
        });
        *ls_state.fully_idle_queue.lock().unwrap() =
            vec![(StatusCode::NOT_FOUND, json!({ "code": "unimplemented" }))];

        write_transcript_lines(
            &tmp,
            conv_id,
            &[json!({
                "step_index": 0,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "tool_calls": [],
                "content": "旧消息"
            })],
        );

        let (addr, srv) = spawn_mock_ls(ls_state.clone()).await;
        let harness = AntigravityHarness::with_test_config(
            tmp.clone(),
            None,
            Some((addr, "csrf-stale".into())),
            None,
            None,
        );
        // 故意塞入一份“无子会话”的陈旧进程级缓存，验证切换空闲且 unsupported 时不会误用陈旧缓存提前结束
        *harness.trajectories_cache.lock().unwrap() =
            Some((Instant::now(), json!({ "trajectorySummaries": {} })));

        let tmp_bg = tmp.clone();
        let ls_bg = ls_state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            write_transcript_lines(
                &tmp_bg,
                conv_id,
                &[
                    json!({
                        "step_index": 0,
                        "type": "PLANNER_RESPONSE",
                        "status": "DONE",
                        "tool_calls": [],
                        "content": "旧消息"
                    }),
                    json!({
                        "step_index": 1,
                        "type": "PLANNER_RESPONSE",
                        "status": "DONE",
                        "tool_calls": [],
                        "content": "阶段性非等待措辞回复"
                    }),
                ],
            );
            // 期间主会话切为 IDLE（子会话仍在 RUNNING）
            tokio::time::sleep(Duration::from_millis(250)).await;
            *ls_bg.get_conv_status.lock().unwrap() = (
                StatusCode::OK,
                json!({
                    "id": conv_id,
                    "annotations": { "archived": false },
                    "state": { "runState": "RUN_STATE_IDLE" }
                }),
            );
            // 再过一段时间子会话完成，主会话追加最终汇总步骤
            tokio::time::sleep(Duration::from_millis(700)).await;
            *ls_bg.trajectories.lock().unwrap() = json!({
                "trajectorySummaries": {
                    conv_id: {
                        "status": "CASCADE_RUN_STATUS_IDLE",
                        "trajectoryMetadata": { "rootConversationId": conv_id }
                    },
                    "child-running-1": {
                        "status": "CASCADE_RUN_STATUS_IDLE",
                        "stepCount": 12,
                        "lastModifiedTime": "2026-12-11T08:01:00Z",
                        "trajectoryMetadata": {
                            "parentConversationId": conv_id,
                            "rootConversationId": conv_id
                        }
                    }
                }
            });
            write_transcript_lines(
                &tmp_bg,
                conv_id,
                &[
                    json!({
                        "step_index": 0,
                        "type": "PLANNER_RESPONSE",
                        "status": "DONE",
                        "tool_calls": [],
                        "content": "旧消息"
                    }),
                    json!({
                        "step_index": 1,
                        "type": "PLANNER_RESPONSE",
                        "status": "DONE",
                        "tool_calls": [],
                        "content": "阶段性非等待措辞回复"
                    }),
                    json!({
                        "step_index": 2,
                        "type": "PLANNER_RESPONSE",
                        "status": "DONE",
                        "tool_calls": [],
                        "content": "全部子任务已汇总完毕。"
                    }),
                ],
            );
        });

        let req = TurnRequest {
            execution_mode: None,
            existing_session_id: Some(format!("agy:{conv_id}")),
            title: "陈旧缓存防护测试".into(),
            prompt: "执行".into(),
            new_session_prompt: None,
            role: TurnRole::Worker,
            workspace_path: tmp.clone(),
            model: Some("pro".into()),
            reasoning_effort: None,
            project_id: None,
            default_project: None,
            tags: vec![],
            readonly_sandbox: false,
            turn_token: None,
            hard_timeout_sec: Some(15),
            idle_timeout_sec: None,
        };
        let res = harness.run_turn(req, TurnHooks::default()).await.unwrap();
        assert_eq!(res.reply_text, "全部子任务已汇总完毕。");

        srv.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn cancel_session_and_hook_cancellation_invoke_ls_cancel_and_force_stop() {
        let tmp = make_temp_dir("cancel-ls");
        let conv_id = "cancel-conv-1234";
        let ls_state = MockLsState::default();
        *ls_state.get_conv_status.lock().unwrap() = (
            StatusCode::OK,
            json!({
                "id": conv_id,
                "annotations": { "archived": false },
                "state": { "runState": "RUN_STATE_RUNNING" }
            }),
        );
        *ls_state.send_msg_status.lock().unwrap() = (StatusCode::OK, json!({}));

        let (addr, srv) = spawn_mock_ls(ls_state.clone()).await;
        let harness = AntigravityHarness::with_test_config(
            tmp.clone(),
            None,
            Some((addr, "csrf-3".into())),
            None,
            None,
        );

        // 1. 直接调用 cancel_session（供 cancel_task 同步调用）
        harness.cancel_session(&format!("agy:{conv_id}")).await.unwrap();
        {
            let calls = ls_state.calls.lock().unwrap();
            assert!(calls.iter().any(|(m, b)| {
                m == "CancelCascadeInvocation"
                    && b["cascadeId"] == conv_id
                    && b["killBackgroundTasks"] == true
            }));
            assert!(calls
                .iter()
                .any(|(m, b)| m == "ForceStopCascadeTree" && b["conversationId"] == conv_id));
        }

        // 2. run_turn 运行中被 hooks.is_cancelled 中止时同样向 LS 下发取消
        ls_state.calls.lock().unwrap().clear();
        let flag = Arc::new(AtomicBool::new(false));
        let flag_hook = flag.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            flag.store(true, Ordering::Relaxed);
        });

        let req = TurnRequest {
            execution_mode: None,
            existing_session_id: Some(format!("agy:{conv_id}")),
            title: "取消测试".into(),
            prompt: "继续".into(),
            new_session_prompt: None,
            role: TurnRole::Worker,
            workspace_path: tmp.clone(),
            model: None,
            reasoning_effort: None,
            project_id: None,
            default_project: None,
            tags: vec![],
            readonly_sandbox: false,
            turn_token: None,
            hard_timeout_sec: Some(5),
            idle_timeout_sec: None,
        };
        let hooks = TurnHooks {
            is_cancelled: Some(Arc::new(move || flag_hook.load(Ordering::Relaxed))),
            ..Default::default()
        };
        let res = harness.run_turn(req, hooks).await.unwrap();
        assert!(res.reply_text.is_empty());
        let calls = ls_state.calls.lock().unwrap();
        assert!(calls.iter().any(|(m, _)| m == "CancelCascadeInvocation"));
        assert!(calls.iter().any(|(m, _)| m == "ForceStopCascadeTree"));

        srv.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn pbtxt_archived_detection_handles_single_line_and_quoted_titles() {
        assert!(pbtxt_is_archived_true(
            r#"title:"[哈罗] 私聊 · 主人" archived:true archival_status_timestamp:{seconds:1796978093}"#
        ));
        assert!(pbtxt_is_archived_true("title:\"abc\"\narchived: true\n"));
        assert!(!pbtxt_is_archived_true(
            r#"title:"archived:true archived: true" last_user_view_time:{seconds:1796978097}"#
        ));
        assert!(!pbtxt_is_archived_true(
            r#"title:"正常会话" archived:false"#
        ));
    }

    #[test]
    fn scan_progress_ignores_tool_output_pollution_and_clears_cancelled_timers() {
        let tmp = make_temp_dir("scan-pollution");
        let conv_id = "675f05fc-44cf-4646-bb31-207094a91c25";
        let harness = AntigravityHarness::with_test_config(tmp.clone(), None, None, None, None);

        write_transcript_lines(
            &tmp,
            conv_id,
            &[
                json!({
                    "step_index": 1,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": "Created At: 2026-12-11T16:40:00+08:00\nCompleted At: 2026-12-11T16:40:01+08:00\nShowing lines 1-20 of 50\nTool is running as a background task with task id: otherconv/task-999\nCreated the following subagent:\n{\"conversationId\":\"11111111-2222-4333-8444-555555555555\"}"
                }),
                json!({
                    "step_index": 2,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": "Created At: 2026-12-11T16:40:02+08:00\nTool is running as a background task with task id: 675f05fc-44cf-4646-bb31-207094a91c25/task-309\nTask Description: Timer: 15s"
                }),
            ],
        );
        let p1 = harness.scan_progress(conv_id, 0);
        assert_eq!(p1.pending_background_tasks, 1);

        write_transcript_lines(
            &tmp,
            conv_id,
            &[
                json!({
                    "step_index": 1,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": "Created At: 2026-12-11T16:40:00+08:00\nCompleted At: 2026-12-11T16:40:01+08:00\nCommand exited with code 0.\n\nCommand output:\nTool is running as a background task with task id: fake/task-888"
                }),
                json!({
                    "step_index": 2,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": "Created At: 2026-12-11T16:40:02+08:00\nTool is running as a background task with task id: 675f05fc-44cf-4646-bb31-207094a91c25/task-309\nTask Description: Timer: 15s"
                }),
                json!({
                    "step_index": 3,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": "Created At: 2026-12-11T16:40:10+08:00\nCompleted At: 2026-12-11T16:40:10+08:00\nNo background tasks are currently running."
                }),
            ],
        );
        let p2 = harness.scan_progress(conv_id, 0);
        assert_eq!(p2.pending_background_tasks, 0);

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn create_conversation_timeout_does_not_fallback_to_agentapi_duplicate() {
        let tmp = make_temp_dir("create-timeout");
        let marker = tmp.join("cli_invoked.txt");
        let fake_bin = tmp.join("agentapi");
        let script = format!("#!/bin/sh\ntouch '{}'\necho '11111111-1111-4111-8111-111111111111'\n", marker.display());
        std::fs::write(&fake_bin, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let ls_state = MockLsState::default();
        *ls_state.create_delay_ms.lock().unwrap() = 300;
        let (addr, srv) = spawn_mock_ls(ls_state).await;

        let mut harness = AntigravityHarness::with_test_config(
            tmp.clone(),
            None,
            Some((addr, "csrf-timeout".into())),
            Some(fake_bin),
            None,
        );
        harness.rpc_timeout_override = Some(Duration::from_millis(80));

        let req = TurnRequest {
            execution_mode: None,
            existing_session_id: Some("claude:foreign-session-123".into()),
            title: "超时防双建测试".into(),
            prompt: "你好".into(),
            new_session_prompt: Some("完整人设提示词\n\n你好".into()),
            role: TurnRole::Orchestrator,
            workspace_path: tmp.clone(),
            model: Some("flash".into()),
            reasoning_effort: None,
            project_id: None,
            default_project: None,
            tags: vec![],
            readonly_sandbox: false,
            turn_token: None,
            hard_timeout_sec: Some(5),
            idle_timeout_sec: None,
        };
        let err = harness
            .run_turn(req, TurnHooks::default())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("新建会话请求超时"), "got: {err}");
        assert!(
            !marker.exists(),
            "CreateConversation HTTP timeout must NOT fall back to CLI agentapi and create duplicate session"
        );

        srv.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn set_archived_uses_rfc3339_timestamp_and_verifies_capability() {
        let tmp = make_temp_dir("archive-rfc3339");
        let annotations_dir = tmp.join("annotations");
        std::fs::create_dir_all(&annotations_dir).unwrap();

        let ls_state = MockLsState::default();
        *ls_state.annotations_dir.lock().unwrap() = Some(annotations_dir.clone());
        let (addr, srv) = spawn_mock_ls(ls_state.clone()).await;

        let harness = AntigravityHarness::with_test_config(
            tmp.clone(),
            None,
            Some((addr, "csrf-archive".into())),
            None,
            None,
        );

        let cap = harness.verify_archive_capability().await.unwrap();
        assert!(cap.contains("RFC3339"), "unexpected note: {cap}");

        let sid = "5508a3c8-c60f-4f54-b7bc-481ccb9aa99d";
        harness.set_archived(&format!("agy:{sid}"), true).await.unwrap();
        assert_eq!(harness.archive_state(sid).await.unwrap(), Some(true));

        harness.set_archived(sid, false).await.unwrap();
        assert_eq!(harness.archive_state(sid).await.unwrap(), Some(false));

        let calls = ls_state.calls.lock().unwrap();
        let update_calls: Vec<_> = calls
            .iter()
            .filter(|(name, _)| name == "UpdateConversationAnnotations")
            .collect();
        assert_eq!(update_calls.len(), 2);
        for (_, body) in update_calls {
            let ts = body
                .pointer("/annotations/archivalStatusTimestamp")
                .and_then(Value::as_str)
                .unwrap();
            assert!(chrono::DateTime::parse_from_rfc3339(ts).is_ok(), "bad ts: {ts}");
        }

        srv.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn ensure_mcp_tools_fresh_refreshes_stale_ls_and_respects_cooldown() {
        let tmp = std::env::temp_dir().join(format!("agy-mcp-refresh-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mcp_cfg = tmp.join("mcp_config.json");
        std::fs::write(
            &mcp_cfg,
            json!({
                "mcpServers": {
                    "haro-hub": {
                        "command": "/Applications/Haro.app/Contents/MacOS/wecom-hub-mcp",
                        "args": []
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let stale_states = json!({
            "states": [{
                "spec": {
                    "serverName": "haro-hub",
                    "command": "/old/target/release/wecom-hub-mcp"
                },
                "status": "MCP_SERVER_STATUS_READY",
                "tools": [
                    { "name": "haro_spawn_task" }
                ]
            }]
        });
        let fresh_tools: Vec<Value> = haro_core::mcp_schema::tools_schema()
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                json!({
                    "name": t["name"],
                    "jsonSchemaString": t["inputSchema"].to_string()
                })
            })
            .collect();
        let fresh_states = json!({
            "states": [{
                "spec": {
                    "serverName": "haro-hub",
                    "command": "/Applications/Haro.app/Contents/MacOS/wecom-hub-mcp"
                },
                "status": "MCP_SERVER_STATUS_READY",
                "tools": fresh_tools
            }]
        });

        let ls_state = MockLsState::default();
        *ls_state.mcp_states.lock().unwrap() = stale_states.clone();
        *ls_state.mcp_states_after_refresh.lock().unwrap() = Some(fresh_states);
        let (addr, srv) = spawn_mock_ls(ls_state.clone()).await;

        let harness = AntigravityHarness::with_test_config(
            tmp.clone(),
            None,
            Some((addr.clone(), "csrf-mcp".into())),
            None,
            None,
        )
        .with_mcp_config_override(mcp_cfg.clone());

        let sig = haro_core::mcp_schema::capability_signature();
        let required = haro_core::mcp_schema::required_tool_names();
        assert!(harness.ensure_mcp_tools_fresh(&sig, &required, false).await);
        {
            let calls = ls_state.calls.lock().unwrap();
            let refresh_count = calls
                .iter()
                .filter(|(name, _)| name == "RefreshMcpServers")
                .count();
            assert_eq!(refresh_count, 1);
            let refresh_body = &calls
                .iter()
                .find(|(name, _)| name == "RefreshMcpServers")
                .unwrap()
                .1;
            assert_eq!(refresh_body["serverName"], "haro-hub");
            assert_eq!(refresh_body["shallow"], false);
        }

        // 若 LS 随后又变旧，30s 冷却期内不会重复调用 RefreshMcpServers，且返回 false 阻止无意义轮换
        *ls_state.mcp_states.lock().unwrap() = stale_states;
        assert!(!harness.ensure_mcp_tools_fresh(&sig, &required, false).await);
        {
            let calls = ls_state.calls.lock().unwrap();
            let refresh_count = calls
                .iter()
                .filter(|(name, _)| name == "RefreshMcpServers")
                .count();
            assert_eq!(refresh_count, 1);
        }

        // 新构建或原路径覆盖升级时，force_refresh=true 且 sig 未在当前进程刷新过时，即使表层 tools/path 已一致也应强制刷新一次
        let harness2 = AntigravityHarness::with_test_config(
            tmp.clone(),
            None,
            Some((addr, "csrf-mcp2".into())),
            None,
            None,
        )
        .with_mcp_config_override(mcp_cfg.clone());
        let fresh_tools2: Vec<Value> = haro_core::mcp_schema::tools_schema()
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                json!({
                    "name": t["name"],
                    "jsonSchemaString": t["inputSchema"].to_string()
                })
            })
            .collect();
        *ls_state.mcp_states.lock().unwrap() = json!({
            "states": [{
                "spec": {
                    "serverName": "haro-hub",
                    "command": "/Applications/Haro.app/Contents/MacOS/wecom-hub-mcp"
                },
                "status": "MCP_SERVER_STATUS_READY",
                "tools": fresh_tools2
            }]
        });
        assert!(harness2.ensure_mcp_tools_fresh(&sig, &required, true).await);
        // 同一 sig 已在本进程成功刷新一次后，再次传入 force_refresh=true 不会重复调用 RefreshMcpServers
        assert!(harness2.ensure_mcp_tools_fresh(&sig, &required, true).await);
        {
            let calls = ls_state.calls.lock().unwrap();
            let refresh_count = calls
                .iter()
                .filter(|(name, _)| name == "RefreshMcpServers")
                .count();
            assert_eq!(refresh_count, 2);
        }

        srv.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn resolve_antigravity_model_handles_tiers_grouped_variants_and_standalone() {
        let cat = builtin_antigravity_catalog();
        assert_eq!(
            resolve_antigravity_model(None, None, TurnRole::Orchestrator, Some(&cat)),
            "flash"
        );
        assert_eq!(
            resolve_antigravity_model(None, None, TurnRole::Worker, Some(&cat)),
            "pro"
        );
        // 快捷档位忽略思考强度，直接透传
        assert_eq!(
            resolve_antigravity_model(Some("pro"), Some("xhigh"), TurnRole::Worker, Some(&cat)),
            "pro"
        );
        // 基底模型 + 思考强度 -> 拼接成完整 modelId
        assert_eq!(
            resolve_antigravity_model(
                Some("gemini-4-neon"),
                Some("xhigh"),
                TurnRole::Worker,
                Some(&cat)
            ),
            "gemini-4-neon-xhigh"
        );
        // 基底模型留空思考强度 -> 自动补该模型组推荐默认 high
        assert_eq!(
            resolve_antigravity_model(Some("gemini-4-neon"), None, TurnRole::Worker, Some(&cat)),
            "gemini-4-neon-high"
        );
        // 已经是完整变体 ID 或独立编排器配置 -> 不重复拼接
        assert_eq!(
            resolve_antigravity_model(
                Some("gemini-4-neon-medium"),
                Some("high"),
                TurnRole::Worker,
                Some(&cat)
            ),
            "gemini-4-neon-medium"
        );
        assert_eq!(
            resolve_antigravity_model(
                Some("gemini-pro-orchestrator-neon"),
                Some("high"),
                TurnRole::Orchestrator,
                Some(&cat)
            ),
            "gemini-pro-orchestrator-neon"
        );
    }

    #[tokio::test]
    async fn probe_fetches_live_cascade_models_and_discovers_daemon_hub_json() {
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("agy-model-probe-{}-{uniq}", std::process::id()));
        std::fs::create_dir_all(tmp.join("daemon")).unwrap();

        let app = Router::new().route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async {
                Json(json!({
                    "defaultOverrideModelConfig": {
                        "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M532" }
                    },
                    "groupedModels": {
                        "gemini-4-neon": {
                            "displayName": "Gemini 4 Neon",
                            "supportedThinkingLevels": [
                                { "thinkingSuffix": "low", "thinkingDisplayName": "Low" },
                                { "thinkingSuffix": "high", "thinkingDisplayName": "High" },
                                { "thinkingSuffix": "xhigh", "thinkingDisplayName": "Extra High" }
                            ]
                        }
                    },
                    "clientModelConfigs": [
                        {
                            "label": "Gemini 4 Neon (High)",
                            "modelId": "gemini-4-neon-high",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M532" }
                        },
                        {
                            "label": "Orchestrator (Neon)",
                            "modelId": "gemini-pro-orchestrator-neon",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M537" }
                        }
                    ]
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // 1. 仅写入 daemon/hub_*.json（且不设 ls_credentials_override）验证只读发现能力
        std::fs::write(
            tmp.join("daemon/hub_live.json"),
            json!({ "httpPort": addr.port(), "csrfToken": "csrf-daemon" }).to_string(),
        )
        .unwrap();
        let daemon_harness = AntigravityHarness {
            app_data_dir: tmp.clone(),
            projects_dir_override: None,
            ls_credentials_override: None,
            agentapi_bin_override: None,
            env_override: None,
            rpc_timeout_override: None,
            http: reqwest::Client::new(),
            trajectories_cache: Arc::new(Mutex::new(None)),
            trajectories_fetch_lock: Arc::new(tokio::sync::Mutex::new(())),
            project_ensure_lock: Arc::new(tokio::sync::Mutex::new(())),
            mcp_refresh_state: Arc::new(Mutex::new(McpRefreshTracker::default())),
            mcp_config_override: None,
            model_catalog_cache: Arc::new(Mutex::new(None)),
            gatekeeper_models_cache: Arc::new(Mutex::new(None)),
        };
        // 通过 daemon/hub_*.json 发现时（即便外层环境设过其它地址，先测试 discover_daemon_ls_credentials 直接命中）
        let discovered = daemon_harness.discover_daemon_ls_credentials();
        assert_eq!(
            discovered,
            Some((format!("127.0.0.1:{}", addr.port()), "csrf-daemon".into()))
        );

        // 2. 用 ls_credentials_override 连 Mock LS，验证 probe 拉取实时分组模型与独立模型并缓存到 probe_fast
        let harness = AntigravityHarness::with_test_config(
            tmp.clone(),
            None,
            Some((addr.to_string(), "csrf-mock".into())),
            None,
            None,
        );
        let live = harness.probe().await;
        assert!(live.models_live);
        assert_eq!(live.model_source, "live_rpc");
        let neon = live.models.iter().find(|m| m.id == "gemini-4-neon").unwrap();
        assert_eq!(neon.supported_efforts.len(), 3);
        assert_eq!(neon.default_effort.as_deref(), Some("high"));
        assert!(live
            .models
            .iter()
            .any(|m| m.id == "gemini-pro-orchestrator-neon" && m.supported_efforts.is_empty()));

        let fast = harness.probe_fast().await;
        assert!(fast.models_live);
        assert_eq!(fast.model_source, "live_rpc");

        // 3. 桌面未连上 LS 时，probe 与 probe_fast 均安全退回内置预设
        let offline = AntigravityHarness::with_test_config(tmp.clone(), None, None, None, None);
        let preset = offline.probe().await;
        assert!(!preset.models_live);
        assert_eq!(preset.model_source, "preset");
        assert!(preset.models.iter().any(|m| m.id == "pro"));
        assert!(preset.models.iter().any(|m| m.id == "gemini-4-neon"));

        srv.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn windows_folder_uri_roundtrip_and_case_insensitive_prefix_match() {
        let win_uri = format_folder_uri(Path::new(r"C:\Users\melon\haro\tasks"));
        assert_eq!(win_uri, "file:///c%3A/Users/melon/haro/tasks");

        let utf8_uri = format_folder_uri(Path::new(r"F:\课程学习\mia 课件"));
        assert!(utf8_uri.starts_with("file:///f%3A/"));
        assert!(utf8_uri.contains("%20"));

        let parsed = parse_folder_uri("file:///c%3A/Users/melon/haro/tasks").unwrap();
        let parsed_str = parsed.to_string_lossy();
        assert!(
            parsed_str.to_ascii_lowercase().ends_with("users\\melon\\haro\\tasks")
                || parsed_str.to_ascii_lowercase().ends_with("users/melon/haro/tasks"),
            "unexpected parsed path: {parsed_str}"
        );

        #[cfg(windows)]
        {
            assert!(path_starts_with_normalized(
                Path::new(r"c:\users\MELON\haro\tasks\T-20261227-001"),
                Path::new(r"C:\Users\melon\haro\tasks"),
            ));
            assert!(!path_starts_with_normalized(
                Path::new(r"C:\Users\melon\haro\tasks-extra"),
                Path::new(r"C:\Users\melon\haro\tasks"),
            ));
        }
    }

    #[tokio::test]
    async fn create_conversation_auto_creates_missing_project_and_recovers_stale_migrated_id() {
        let tmp = make_temp_dir("auto-create-proj");
        let projects_dir = tmp.join("projects");
        let orch_dir = tmp.join("conversations/orchestrator");
        let tasks_dir = tmp.join("tasks");
        std::fs::create_dir_all(&projects_dir).unwrap();
        std::fs::create_dir_all(&orch_dir).unwrap();
        std::fs::create_dir_all(&tasks_dir).unwrap();

        #[derive(Clone, Default)]
        struct ProjectMockState {
            projects: Arc<Mutex<Vec<Value>>>,
            create_conv_calls: Arc<Mutex<Vec<Value>>>,
            create_proj_calls: Arc<Mutex<Vec<Value>>>,
            force_first_not_found: Arc<AtomicBool>,
        }

        let st = ProjectMockState::default();
        let router = Router::new()
            .route(
                "/exa.language_server_pb.LanguageServerService/ListProjects",
                post(|State(s): State<ProjectMockState>, Json(_): Json<Value>| async move {
                    let mut ids: Vec<String> = s
                        .projects
                        .lock()
                        .unwrap()
                        .iter()
                        .filter_map(|p| p["id"].as_str().map(str::to_string))
                        .collect();
                    ids.push("outside-of-project".into());
                    (StatusCode::OK, Json(json!({ "projectIds": ids })))
                }),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/ReadProjects",
                post(|State(s): State<ProjectMockState>, Json(body): Json<Value>| async move {
                    let wanted: HashSet<String> = body["ids"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                    let found: Vec<Value> = s
                        .projects
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|p| p["id"].as_str().is_some_and(|id| wanted.contains(id)))
                        .cloned()
                        .collect();
                    (StatusCode::OK, Json(json!({ "projects": found })))
                }),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/CreateProject",
                post(|State(s): State<ProjectMockState>, Json(body): Json<Value>| async move {
                    s.create_proj_calls.lock().unwrap().push(body.clone());
                    assert_eq!(body["backend"].as_str(), Some("BACKEND_TYPE_LOCAL"));
                    let proj = body["project"].clone();
                    s.projects.lock().unwrap().push(proj);
                    (StatusCode::OK, Json(json!({})))
                }),
            )
            .route(
                "/product.v1.ConversationService/CreateConversation",
                post(|State(s): State<ProjectMockState>, Json(body): Json<Value>| async move {
                    s.create_conv_calls.lock().unwrap().push(body.clone());
                    if s.force_first_not_found.swap(false, Ordering::SeqCst) {
                        return (
                            StatusCode::NOT_FOUND,
                            Json(json!({
                                "code": "not_found",
                                "message": "not_found: project \"stale-mac-proj\" not found"
                            })),
                        );
                    }
                    let pid = body["projectId"].as_str().unwrap_or("");
                    let exists = s
                        .projects
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|p| p["id"].as_str() == Some(pid));
                    if !pid.is_empty() && !exists {
                        return (
                            StatusCode::NOT_FOUND,
                            Json(json!({
                                "code": "not_found",
                                "message": format!("not_found: project \"{pid}\" not found")
                            })),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(json!({ "conversation": { "id": uuid::Uuid::new_v4().to_string() } })),
                    )
                }),
            )
            .with_state(st.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let harness = AntigravityHarness::with_test_config(
            tmp.clone(),
            Some(projects_dir.clone()),
            Some((addr, "csrf-proj".into())),
            None,
            None,
        );

        // 场景 1：本地无项目 -> 私聊总管窗口自动创建「哈罗中枢聊天会话」并绑定
        let orch_req = TurnRequest {
            execution_mode: None,
            existing_session_id: None,
            title: "[哈罗] 私聊 · 主人".into(),
            prompt: "你好".into(),
            new_session_prompt: None,
            role: TurnRole::Orchestrator,
            workspace_path: orch_dir.clone(),
            model: Some("flash".into()),
            reasoning_effort: None,
            project_id: None,
            default_project: Some(default_orchestrator_project_spec(orch_dir.clone())),
            tags: vec![],
            readonly_sandbox: false,
            turn_token: None,
            hard_timeout_sec: Some(5),
            idle_timeout_sec: None,
        };
        let cid1 = harness.create_conversation(&orch_req, "flash").await.unwrap();
        assert!(!cid1.is_empty());
        assert_eq!(st.create_proj_calls.lock().unwrap().len(), 1);
        let orch_proj_id = st.projects.lock().unwrap()[0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            st.projects.lock().unwrap()[0]["name"].as_str(),
            Some("哈罗中枢聊天会话")
        );
        assert_eq!(
            st.create_conv_calls.lock().unwrap()[0]["projectId"].as_str(),
            Some(orch_proj_id.as_str())
        );

        // 场景 2：再次发起总管会话，幂等复用已建好的「哈罗中枢聊天会话」，不重复建项目
        let _cid2 = harness.create_conversation(&orch_req, "flash").await.unwrap();
        assert_eq!(st.create_proj_calls.lock().unwrap().len(), 1);
        assert_eq!(
            st.create_conv_calls.lock().unwrap()[1]["projectId"].as_str(),
            Some(orch_proj_id.as_str())
        );

        // 场景 3：迁移过来的失效 tasks_project_id -> 自动识别本机不存在，创建「哈罗中枢任务会话」且不报 not_found
        let task_req = TurnRequest {
            execution_mode: None,
            existing_session_id: None,
            title: "[企微任务 #273] 测试".into(),
            prompt: "开始干活".into(),
            new_session_prompt: None,
            role: TurnRole::Worker,
            workspace_path: tasks_dir.join("T-20261227-002-demo"),
            model: Some("pro".into()),
            reasoning_effort: None,
            project_id: Some("stale-mac-project-id-0000".into()),
            default_project: Some(default_tasks_project_spec(tasks_dir.clone())),
            tags: vec![],
            readonly_sandbox: false,
            turn_token: None,
            hard_timeout_sec: None,
            idle_timeout_sec: Some(60),
        };
        let cid3 = harness.create_conversation(&task_req, "pro").await.unwrap();
        assert!(!cid3.is_empty());
        assert_eq!(st.create_proj_calls.lock().unwrap().len(), 2);
        let tasks_proj_id = st.projects.lock().unwrap()[1]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            st.projects.lock().unwrap()[1]["name"].as_str(),
            Some("哈罗中枢任务会话")
        );
        assert_eq!(
            st.create_conv_calls.lock().unwrap()[2]["projectId"].as_str(),
            Some(tasks_proj_id.as_str())
        );

        // 场景 4：CreateConversation 运行时突然返回 project not_found -> 兜底重试并成功
        st.force_first_not_found.store(true, Ordering::SeqCst);
        let mut runtime_not_found_req = task_req.clone();
        runtime_not_found_req.project_id = Some(tasks_proj_id.clone());
        let cid4 = harness
            .create_conversation(&runtime_not_found_req, "pro")
            .await
            .unwrap();
        assert!(!cid4.is_empty());

        // 场景 5：离线（无 LS）模式下自动写入本地 projects_dir/*.json
        let offline_projects = tmp.join("offline-projects");
        let offline_harness = AntigravityHarness::with_test_config(
            tmp.clone(),
            Some(offline_projects.clone()),
            None,
            None,
            None,
        );
        let offline_id = offline_harness
            .ensure_default_project(&default_orchestrator_project_spec(orch_dir.clone()), None)
            .await
            .expect("offline fallback should write project json");
        assert!(project_file_exists_in(&offline_projects, &offline_id));
        assert_eq!(
            resolve_project_id_for_path_in(&offline_projects, &orch_dir).as_deref(),
            Some(offline_id.as_str())
        );

        srv.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn legacy_projects_are_reused_and_safely_renamed_without_duplicates() {
        let tmp = make_temp_dir("legacy-project-rename");
        let projects_dir = tmp.join("projects");
        let orch_dir = tmp.join("conversations/orchestrator");
        let tasks_dir = tmp.join("tasks");
        let custom_dir = tmp.join("custom-tasks");
        std::fs::create_dir_all(&projects_dir).unwrap();
        std::fs::create_dir_all(&orch_dir).unwrap();
        std::fs::create_dir_all(&tasks_dir).unwrap();
        std::fs::create_dir_all(&custom_dir).unwrap();

        let legacy_tasks_id = "8f32775d-cb6a-4237-a3b0-49e9b824a21b";
        let legacy_orch_id = "7be9cacd-3593-4029-9f9a-47fadc6fc148";
        let custom_proj_id = "11111111-2222-4333-8444-555555555555";

        // 1. 写入旧版「企微任务会话」（带扩展字段，验证原地改名不丢任何字段）
        std::fs::write(
            projects_dir.join(format!("{legacy_tasks_id}.json")),
            serde_json::to_string_pretty(&json!({
                "id": legacy_tasks_id,
                "name": "企微任务会话",
                "projectResources": {
                    "resources": [{ "folderUri": format_folder_uri(&tasks_dir) }]
                },
                "permissionGrants": { "v2Migrated": true },
                "settings": { "keepMe": 42 },
                "isWorkspaceOnly": false
            }))
            .unwrap(),
        )
        .unwrap();

        // 2. 写入旧版「企微总管会话」（绑定旧路径，验证即使工作区改路径也能按旧名平滑复用并原地更名）
        std::fs::write(
            projects_dir.join(format!("{legacy_orch_id}.json")),
            serde_json::to_string_pretty(&json!({
                "id": legacy_orch_id,
                "name": "企微总管会话",
                "projectResources": {
                    "resources": [{ "folderUri": format_folder_uri(&tmp.join("old-orch-path")) }]
                },
                "permissionGrants": { "v2Migrated": true },
                "settings": {},
                "isWorkspaceOnly": false
            }))
            .unwrap(),
        )
        .unwrap();

        // 3. 写入用户自定义项目名（绝不可被改名）
        std::fs::write(
            projects_dir.join(format!("{custom_proj_id}.json")),
            serde_json::to_string_pretty(&json!({
                "id": custom_proj_id,
                "name": "我的自建任务项目",
                "projectResources": {
                    "resources": [{ "folderUri": format_folder_uri(&custom_dir) }]
                },
                "permissionGrants": { "v2Migrated": true },
                "settings": {},
                "isWorkspaceOnly": false
            }))
            .unwrap(),
        )
        .unwrap();

        #[derive(Clone)]
        struct DiskBackedLs {
            projects_dir: PathBuf,
            create_proj_calls: Arc<Mutex<Vec<Value>>>,
            create_conv_calls: Arc<Mutex<Vec<Value>>>,
        }

        let st = DiskBackedLs {
            projects_dir: projects_dir.clone(),
            create_proj_calls: Arc::new(Mutex::new(Vec::new())),
            create_conv_calls: Arc::new(Mutex::new(Vec::new())),
        };

        let router = Router::new()
            .route(
                "/exa.language_server_pb.LanguageServerService/ListProjects",
                post(|State(s): State<DiskBackedLs>, Json(_): Json<Value>| async move {
                    let mut ids: Vec<String> = std::fs::read_dir(&s.projects_dir)
                        .unwrap()
                        .flatten()
                        .filter_map(|e| {
                            let p = e.path();
                            if p.extension().and_then(|x| x.to_str()) == Some("json") {
                                p.file_stem().map(|x| x.to_string_lossy().to_string())
                            } else {
                                None
                            }
                        })
                        .collect();
                    ids.push("outside-of-project".into());
                    (StatusCode::OK, Json(json!({ "projectIds": ids })))
                }),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/ReadProjects",
                post(|State(s): State<DiskBackedLs>, Json(body): Json<Value>| async move {
                    let wanted: HashSet<String> = body["ids"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                    let mut found = Vec::new();
                    for id in wanted {
                        let p = s.projects_dir.join(format!("{id}.json"));
                        if let Ok(raw) = std::fs::read_to_string(&p)
                            && let Ok(val) = serde_json::from_str::<Value>(&raw)
                        {
                            found.push(val);
                        }
                    }
                    (StatusCode::OK, Json(json!({ "projects": found })))
                }),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/CreateProject",
                post(|State(s): State<DiskBackedLs>, Json(body): Json<Value>| async move {
                    s.create_proj_calls.lock().unwrap().push(body);
                    (StatusCode::OK, Json(json!({})))
                }),
            )
            .route(
                "/product.v1.ConversationService/CreateConversation",
                post(|State(s): State<DiskBackedLs>, Json(body): Json<Value>| async move {
                    s.create_conv_calls.lock().unwrap().push(body);
                    (
                        StatusCode::OK,
                        Json(json!({ "conversation": { "id": uuid::Uuid::new_v4().to_string() } })),
                    )
                }),
            )
            .with_state(st.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let harness = AntigravityHarness::with_test_config(
            tmp.clone(),
            Some(projects_dir.clone()),
            Some((addr, "csrf-legacy".into())),
            None,
            None,
        );

        // 场景 A：已有旧版「企微任务会话」（按目录命中）-> 复用原 UUID、不新建项目、原地改名为「哈罗中枢任务会话」且保留原字段
        let task_req = TurnRequest {
            execution_mode: None,
            existing_session_id: None,
            title: "[企微任务 #278] 改名测试".into(),
            prompt: "执行".into(),
            new_session_prompt: None,
            role: TurnRole::Worker,
            workspace_path: tasks_dir.join("T-20261227-demo"),
            model: Some("pro".into()),
            reasoning_effort: None,
            project_id: Some(legacy_tasks_id.into()),
            default_project: Some(default_tasks_project_spec(tasks_dir.clone())),
            tags: vec![],
            readonly_sandbox: false,
            turn_token: None,
            hard_timeout_sec: None,
            idle_timeout_sec: Some(60),
        };
        let _ = harness.create_conversation(&task_req, "pro").await.unwrap();
        assert_eq!(st.create_proj_calls.lock().unwrap().len(), 0);
        assert_eq!(
            st.create_conv_calls.lock().unwrap()[0]["projectId"].as_str(),
            Some(legacy_tasks_id)
        );
        let updated_tasks_json: Value = serde_json::from_str(
            &std::fs::read_to_string(projects_dir.join(format!("{legacy_tasks_id}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(updated_tasks_json["name"].as_str(), Some("哈罗中枢任务会话"));
        assert_eq!(updated_tasks_json["settings"]["keepMe"].as_i64(), Some(42));
        assert_eq!(
            updated_tasks_json["projectResources"]["resources"][0]["folderUri"].as_str(),
            Some(format_folder_uri(&tasks_dir).as_str())
        );

        // 场景 B：已有旧版「企微总管会话」（路径未命中、project_id 留空）-> 按旧名兜底复用原 UUID、不新建项目、原地改名为「哈罗中枢聊天会话」
        let orch_req = TurnRequest {
            execution_mode: None,
            existing_session_id: None,
            title: "[哈罗] 私聊 · 主人".into(),
            prompt: "你好".into(),
            new_session_prompt: None,
            role: TurnRole::Orchestrator,
            workspace_path: orch_dir.clone(),
            model: Some("flash".into()),
            reasoning_effort: None,
            project_id: None,
            default_project: Some(default_orchestrator_project_spec(orch_dir.clone())),
            tags: vec![],
            readonly_sandbox: false,
            turn_token: None,
            hard_timeout_sec: Some(5),
            idle_timeout_sec: None,
        };
        let _ = harness.create_conversation(&orch_req, "flash").await.unwrap();
        assert_eq!(st.create_proj_calls.lock().unwrap().len(), 0);
        assert_eq!(
            st.create_conv_calls.lock().unwrap()[1]["projectId"].as_str(),
            Some(legacy_orch_id)
        );
        let updated_orch_json: Value = serde_json::from_str(
            &std::fs::read_to_string(projects_dir.join(format!("{legacy_orch_id}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(updated_orch_json["name"].as_str(), Some("哈罗中枢聊天会话"));

        // 场景 C：用户自定义项目名 -> 复用原 UUID 且绝不改写自定义名称
        let custom_req = TurnRequest {
            execution_mode: None,
            existing_session_id: None,
            title: "自定义项目任务".into(),
            prompt: "执行".into(),
            new_session_prompt: None,
            role: TurnRole::Worker,
            workspace_path: custom_dir.clone(),
            model: Some("pro".into()),
            reasoning_effort: None,
            project_id: Some(custom_proj_id.into()),
            default_project: Some(default_tasks_project_spec(custom_dir.clone())),
            tags: vec![],
            readonly_sandbox: false,
            turn_token: None,
            hard_timeout_sec: None,
            idle_timeout_sec: Some(60),
        };
        let _ = harness.create_conversation(&custom_req, "pro").await.unwrap();
        assert_eq!(st.create_proj_calls.lock().unwrap().len(), 0);
        let custom_json: Value = serde_json::from_str(
            &std::fs::read_to_string(projects_dir.join(format!("{custom_proj_id}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(custom_json["name"].as_str(), Some("我的自建任务项目"));

        // 场景 D：同时存在新名项目和旧名项目时，按名称查找优先命中新名，且不会把旧项目改名成重名冲突
        let dup_legacy_id = "99999999-aaaa-4bbb-8ccc-dddddddddddd";
        write_project(&projects_dir, dup_legacy_id, "企微任务会话", &[]);
        assert_eq!(
            resolve_project_id_by_names_in(&projects_dir, TASKS_PROJECT_NAME_CANDIDATES).as_deref(),
            Some(legacy_tasks_id)
        );
        let renamed = sync_legacy_project_name_in(
            &projects_dir,
            dup_legacy_id,
            DEFAULT_TASKS_PROJECT_NAME,
            LEGACY_TASKS_PROJECT_NAMES,
        )
        .unwrap();
        assert!(!renamed, "已有同名新项目时不得制造重名项目");
        let dup_json: Value = serde_json::from_str(
            &std::fs::read_to_string(projects_dir.join(format!("{dup_legacy_id}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(dup_json["name"].as_str(), Some("企微任务会话"));

        srv.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }
}
#[cfg(test)]
mod archive_parser_tests {
    use super::parse_archive_annotation;
    #[test] fn rejects_half_written_markers_and_ignores_comments_and_titles() {
        assert_eq!(parse_archive_annotation("title:\"半写"),None);
        assert_eq!(parse_archive_annotation("archival_status_timestamp: { seconds: 1"),None);
        assert_eq!(parse_archive_annotation("# archived: true\ntitle:\"x\""),Some(false));
        assert_eq!(parse_archive_annotation("title:'archived: true' archived:false"),Some(false));
        assert_eq!(parse_archive_annotation("title:\"x\" // archived: true\narchived: false"),Some(false));
        assert_eq!(parse_archive_annotation("title:\"x\" archived: true archival_status_timestamp: { seconds: 1 }"),Some(true));
    }
}

#[cfg(test)]
mod gatekeeper_rpc_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn gatekeeper_uses_stateless_get_model_response_with_cached_catalog_and_fails_closed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let avail_calls = Arc::new(AtomicUsize::new(0));
        let model_calls = Arc::new(AtomicUsize::new(0));
        let captured_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
        let return_tool_call = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let ac = avail_calls.clone();
        let mc = model_calls.clone();
        let cb = captured_bodies.clone();
        let rtc = return_tool_call.clone();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let ac = ac.clone();
                let mc = mc.clone();
                let cb = cb.clone();
                let rtc = rtc.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let body = if req.contains("GetAvailableModels") {
                        ac.fetch_add(1, Ordering::SeqCst);
                        json!({
                            "response": {
                                "tieredModelIds": {
                                    "flashLite": ["gemini-3.5-flash-lite"],
                                    "flash": ["gemini-3-flash"]
                                },
                                "models": {
                                    "gemini-3.5-flash-lite": { "model": "MODEL_PLACEHOLDER_M198" },
                                    "gemini-3-flash": { "model": "MODEL_PLACEHOLDER_M18" },
                                    "gemini-4-neon-high": { "model": "MODEL_PLACEHOLDER_M532" }
                                }
                            }
                        })
                        .to_string()
                    } else if req.contains("GetModelResponse") {
                        mc.fetch_add(1, Ordering::SeqCst);
                        if let Some((_, b)) = req.split_once("\r\n\r\n") {
                            cb.lock().unwrap().push(b.to_string());
                        }
                        if rtc.load(Ordering::SeqCst) {
                            json!({ "response": "REPLY", "toolCalls": [{ "name": "shell" }] }).to_string()
                        } else {
                            json!({ "response": "REPLY" }).to_string()
                        }
                    } else {
                        panic!("unexpected RPC path in gatekeeper test: {req}");
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let harness = AntigravityHarness::with_test_config(
            std::env::temp_dir(),
            None,
            Some((addr.to_string(), "test-csrf".into())),
            None,
            None,
        );
        let first = harness.run_gatekeeper("flash_lite", "测试求助").await.unwrap();
        assert_eq!(first, "REPLY");
        let second = harness
            .run_gatekeeper("gemini-3.5-flash-lite", "再次判断")
            .await
            .unwrap();
        assert_eq!(second, "REPLY");
        assert_eq!(avail_calls.load(Ordering::SeqCst), 1, "model list must be cached");
        assert_eq!(model_calls.load(Ordering::SeqCst), 2);
        let req_json: Value = serde_json::from_str(&captured_bodies.lock().unwrap()[0]).unwrap();
        assert_eq!(req_json["model"].as_str(), Some("MODEL_PLACEHOLDER_M198"));
        assert_eq!(
            req_json["systemPrompt"].as_str(),
            Some(crate::gatekeeper::system_prompt())
        );
        assert_eq!(req_json["prompt"].as_str(), Some("测试求助"));

        // 未知模型名必须报错，不得悄悄回退到昂贵模型
        assert!(harness.run_gatekeeper("nonexistent-model", "test").await.is_err());

        // 返回 toolCalls 时必须 fail-closed
        return_tool_call.store(true, Ordering::SeqCst);
        assert!(harness.run_gatekeeper("flash_lite", "test").await.is_err());

        srv.abort();
    }
}
