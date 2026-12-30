//! Desktop HTTP handlers. API paths are registered in the composition root.
use anyhow::{Result};
use axum::{Json};
use serde::{Deserialize};
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};
use super::{ok, err};

#[derive(Deserialize)]
pub(super) struct PickDirectoryReq {
    #[serde(default)]
    initial_path: Option<String>,
    #[serde(default)]
    target: Option<String>,
}

pub(super) fn picker_prompt_for_target(target: Option<&str>) -> &'static str {
    match target.unwrap_or("").trim() {
        "orchestrator_workspace" => "选择总管会话目录",
        "tasks_workspace_root" => "选择后台任务目录",
        "repositories_root" => "选择业务仓库根目录",
        _ => "选择工作空间总目录",
    }
}

pub(super) fn resolve_picker_initial_dir(raw: Option<&str>, fallback_home: Option<&str>) -> Option<PathBuf> {
    if let Some(r) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        let expanded = haro_hub::worker_pool::expand_tilde(r);
        let p = Path::new(&expanded);
        if p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir)) {
            let mut cur: Option<&Path> = Some(p);
            while let Some(dir) = cur {
                if dir.is_dir()
                    && let Ok(canon) = std::fs::canonicalize(dir)
                    && canon.is_dir()
                {
                    return Some(canon);
                }
                cur = dir.parent();
            }
        }
    }
    fallback_home
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .and_then(|p| std::fs::canonicalize(p).ok())
        .filter(|p| p.is_dir())
}

#[cfg(any(test, target_os = "macos"))]
pub(super) fn parse_osascript_folder_result(
    success: bool,
    stdout: &str,
    stderr: &str,
) -> Result<Option<String>> {
    if !success {
        let err_text = stderr.trim();
        if err_text.contains("(-128)")
            || err_text.contains("User canceled")
            || err_text.contains("用户已取消")
        {
            return Ok(None);
        }
        anyhow::bail!(
            "{}",
            if err_text.is_empty() {
                "调起系统文件夹选择器失败".to_string()
            } else {
                format!("调起系统文件夹选择器失败: {err_text}")
            }
        );
    }
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let clean = if trimmed.len() > 1 {
        trimmed.trim_end_matches('/').to_string()
    } else {
        trimmed.to_string()
    };
    Ok(Some(clean))
}

#[cfg(any(target_os = "macos", test))]
pub(super) const MACOS_PICK_DIR_APPLESCRIPT: &str = r#"on run argv
  set promptText to item 1 of argv
  set hasInit to false
  if (count of argv) > 1 then
    set rawPath to item 2 of argv
    if rawPath is not "" then
      try
        set initAlias to POSIX file rawPath as alias
        set hasInit to true
      end try
    end if
  end if
  activate
  if hasInit then
    return POSIX path of (choose folder with prompt promptText default location initAlias)
  else
    return POSIX path of (choose folder with prompt promptText)
  end if
end run"#;

static DIRECTORY_PICKER_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> =
    std::sync::OnceLock::new();

pub(super) fn try_lock_directory_picker() -> Option<tokio::sync::MutexGuard<'static, ()>> {
    DIRECTORY_PICKER_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .try_lock()
        .ok()
}

#[cfg(target_os = "macos")]
pub(super) async fn pick_directory_macos(prompt_text: &str, initial_dir: Option<&Path>) -> Result<Option<String>> {
    let mut cmd = tokio::process::Command::new("osascript");
    cmd.arg("-e")
        .arg(MACOS_PICK_DIR_APPLESCRIPT)
        .arg(prompt_text)
        .kill_on_drop(true);
    if let Some(dir) = initial_dir {
        cmd.arg(dir);
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("等待文件夹选择超时，请重试"))?
        .map_err(|e| anyhow::anyhow!("调起系统文件夹选择器失败: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    parse_osascript_folder_result(output.status.success(), &stdout, &stderr)
}

#[cfg(target_os = "windows")]
pub(super) async fn pick_directory_windows(prompt_text: &str, initial_dir: Option<&Path>) -> Result<Option<String>> {
    let escaped_prompt = prompt_text.replace('\'', "''");
    let init_line = initial_dir
        .map(|p| {
            let raw = p.to_string_lossy();
            let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw).replace('\'', "''");
            format!("$dlg.SelectedPath = '{clean}';")
        })
        .unwrap_or_default();
    let script = format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
         Add-Type -AssemblyName System.Windows.Forms; \
         $dlg = New-Object System.Windows.Forms.FolderBrowserDialog; \
         $dlg.Description = '{escaped_prompt}'; \
         $dlg.ShowNewFolderButton = $true; \
         {init_line} \
         $owner = New-Object System.Windows.Forms.Form; \
         $owner.TopMost = $true; \
         if ($dlg.ShowDialog($owner) -eq [System.Windows.Forms.DialogResult]::OK) {{ \
           [Console]::Out.Write($dlg.SelectedPath) \
         }}"
    );
    let mut cmd = tokio::process::Command::new("powershell.exe");
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.args(["-NoProfile", "-NonInteractive", "-STA", "-Command", &script])
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("等待文件夹选择超时，请重试"))?
        .map_err(|e| anyhow::anyhow!("调起系统文件夹选择器失败: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("调起系统文件夹选择器失败: {}", stderr.trim());
    }
    let selected = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if selected.is_empty() {
        Ok(None)
    } else {
        Ok(Some(selected))
    }
}

pub(super) async fn pick_directory(Json(req): Json<PickDirectoryReq>) -> Json<Value> {
    let Some(_picker_guard) = try_lock_directory_picker() else {
        return err(409, "已有系统文件夹选择框正在打开，请先完成或取消当前选择");
    };
    #[cfg(target_os = "macos")]
    {
        let prompt_text = picker_prompt_for_target(req.target.as_deref());
        let home_env = haro_core::host_home_dir().map(|p| p.to_string_lossy().to_string());
        let initial_dir =
            resolve_picker_initial_dir(req.initial_path.as_deref(), home_env.as_deref());
        match pick_directory_macos(prompt_text, initial_dir.as_deref()).await {
            Ok(Some(path)) => ok(json!({ "cancelled": false, "path": path })),
            Ok(None) => ok(json!({ "cancelled": true, "path": Value::Null })),
            Err(e) => err(500, e.to_string()),
        }
    }
    #[cfg(target_os = "windows")]
    {
        let prompt_text = picker_prompt_for_target(req.target.as_deref());
        let home_env = haro_core::host_home_dir().map(|p| p.to_string_lossy().to_string());
        let initial_dir =
            resolve_picker_initial_dir(req.initial_path.as_deref(), home_env.as_deref());
        match pick_directory_windows(prompt_text, initial_dir.as_deref()).await {
            Ok(Some(path)) => ok(json!({ "cancelled": false, "path": path })),
            Ok(None) => ok(json!({ "cancelled": true, "path": Value::Null })),
            Err(e) => err(500, e.to_string()),
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = req;
        err(400, "当前运行环境暂不支持系统文件夹弹窗，请直接输入目录路径")
    }
}
