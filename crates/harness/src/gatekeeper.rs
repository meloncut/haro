//! A gate must never reuse an agent session, hub credentials, MCP, memory or a project.
use anyhow::{Result, anyhow, bail};
use haro_core::HarnessKind;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

pub fn default_model(kind: HarnessKind) -> &'static str {
    match kind {
        HarnessKind::Antigravity => "flash_lite",
        HarnessKind::Codex => "gpt-6-luna",
        HarnessKind::ClaudeCode => "haiku",
    }
}

pub fn system_prompt() -> &'static str {
    include_str!("../../../ui/gatekeeper-instructions.txt").trim()
}

fn command(kind: HarnessKind, bin: &Path, model: &str) -> Result<Command> {
    anyhow::ensure!(
        haro_core::is_valid_model_or_effort_token(model),
        "门卫模型名无效"
    );
    let mut cmd = crate::build_native_command(bin);
        for key in haro_core::hub_env::CREDENTIAL_KEYS { cmd.env_remove(key); }
    cmd.current_dir(std::env::temp_dir());
    for key in [
        "HARO_HUB_TOKEN",
        "HARO_HUB_URL",
        "HARO_HUB_MCP_SOCK",
        "HARO_HUB_TURN_TOKEN",
        "ANTIGRAVITY_CONVERSATION_ID",
        "ANTIGRAVITY_PROJECT_ID",
        "CLAUDECODE",
    ] {
        cmd.env_remove(key);
    }
    match kind {
        HarnessKind::Codex => {
            cmd.args([
                "exec",
                "--strict-config",
                "--ephemeral",
                "--ignore-user-config",
                "--ignore-rules",
                "--no-read-memories",
                "--no-subagents",
                "--skip-git-repo-check",
                "--web-search",
                "disabled",
                "-s",
                "read-only",
                "--effort",
                "low",
                "--model",
                model,
                "--json",
                "--color",
                "never",
            ]);
            for flag in [
                "apps",
                "shell_tool",
                "unified_exec",
                "multi_agent",
                "multi_agent_v2",
                "hooks",
                "external_agent_memory_import",
                "memories",
                "plugins",
                "remote_plugin",
                "recommended_plugins",
                "view_image",
                "image_generation",
                "browser_use",
                "browser_use_external",
                "computer_use",
                "in_app_browser",
                "code_mode",
                "code_mode_host",
            ] {
                cmd.args(["--disable", flag]);
            }
            for entry in [
                "mcp_servers={}",
                "project_doc_max_bytes=0",
                "developer_instructions=\"\"",
                "notify=[]",
                "skills.include_instructions=false",
                "skills.bundled.enabled=false",
                "skills.max_context_tokens=1",
            ] {
                cmd.args(["-c", entry]);
            }
            let installed = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|p| p.join("ui/gatekeeper-instructions.txt")));
            let instructions = installed.filter(|p| p.is_file()).unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/gatekeeper-instructions.txt")
            });
            anyhow::ensure!(instructions.is_file(), "缺少门卫静态规则文件");
            cmd.arg("-c").arg(format!(
                "model_instructions_file={}",
                serde_json::to_string(&instructions.to_string_lossy())?
            ));
            cmd.arg("-");
        }
        HarnessKind::ClaudeCode => {
            cmd.env("CLAUDE_CODE_DISABLE_ARTIFACT", "1");
            cmd.args([
                "--bare",
                "-p",
                "--model",
                model,
                "--no-session-persistence",
                "--strict-mcp-config",
                "--mcp-config",
                "{\"mcpServers\":{}}",
                "--tools",
                "",
                "--disallowedTools",
                "*",
                "--setting-sources",
                "",
                "--disable-slash-commands",
                "--output-format",
                "json",
                "--max-turns",
                "1",
                "--system-prompt",
                "Only classify the supplied text. Output exactly REPLY or SKIP. No tools.",
            ]);
        }
        HarnessKind::Antigravity => bail!("Antigravity 门卫走原生 GetModelResponse RPC，不支持 CLI 模式"),
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    Ok(cmd)
}

pub async fn run_cli(kind: HarnessKind, bin: &Path, model: &str, prompt: &str) -> Result<String> {
    anyhow::ensure!(prompt.chars().count() <= 4000, "门卫输入超限");
    let mut child = command(kind, bin, model)?.spawn()?;
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("门卫输入不可用"))?;
    let output = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("门卫输出不可用"))?;
    let result = tokio::time::timeout(Duration::from_secs(15), async {
        input.write_all(prompt.as_bytes()).await?;
        input.shutdown().await?;
        drop(input);
        let mut bytes = Vec::new();
        output.take(65_537).read_to_end(&mut bytes).await?;
        anyhow::ensure!(bytes.len() <= 65_536, "门卫输出超限");
        anyhow::ensure!(child.wait().await?.success(), "门卫调用失败");
        let raw = String::from_utf8(bytes)?;
        parse_cli_output(kind, &raw)
    })
    .await;
    // A timed out process is always reaped. No stdout/stderr logs can leak input or secrets.
    let _ = child.kill().await;
    let _ = child.wait().await;
    result.map_err(|_| anyhow!("门卫超时"))?
}

fn parse_cli_output(kind: HarnessKind, raw: &str) -> Result<String> {
    if kind == HarnessKind::ClaudeCode {
        let v: serde_json::Value = serde_json::from_str(raw)?;
        anyhow::ensure!(
            !v.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false),
            "门卫调用失败"
        );
        return v
            .get("result")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("门卫缺少结果"));
    }
    let mut result = None;
    let mut completed = false;
    for line in raw.lines() {
        let v: serde_json::Value = serde_json::from_str(line)?;
        match v.get("type").and_then(|v| v.as_str()).unwrap_or("") {
            "turn.completed" => completed = true,
            "error" | "turn.failed" => bail!("门卫调用失败"),
            "item.completed" => {
                let item = &v["item"];
                let kind = item["type"].as_str().unwrap_or("");
                if kind == "agent_message" {
                    result = item["text"].as_str().map(str::to_owned);
                } else if kind == "error" && item["severity"].as_str() == Some("warning") {
                    // Codex 0.180 emits a non-fatal warning item when optional hosts like code_mode_host are disabled.
                } else if kind != "reasoning" {
                    bail!("门卫意外请求了工具");
                }
            }
            _ => {}
        }
    }
    anyhow::ensure!(completed, "门卫回合未完成");
    result.ok_or_else(|| anyhow!("门卫缺少结果"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_are_ephemeral_isolated_and_without_mcp() {
        for kind in [HarnessKind::Codex, HarnessKind::ClaudeCode] {
            let cmd = command(kind, Path::new("gate-test"), default_model(kind)).unwrap();
            let args: Vec<_> = cmd
                .as_std()
                .get_args()
                .map(|x| x.to_string_lossy().to_string())
                .collect();
            assert!(
                args.iter()
                    .any(|a| a == "--ephemeral" || a == "--no-session-persistence")
            );
            assert!(
                args.iter()
                    .any(|a| a == "--ignore-user-config" || a == "--strict-mcp-config")
            );
            assert!(!args.iter().any(|a| a == "resume"));
            if kind == HarnessKind::Codex {
                for feature in [
                    "plugins",
                    "remote_plugin",
                    "view_image",
                    "browser_use",
                    "computer_use",
                ] {
                    assert!(
                        args.windows(2)
                            .any(|p| p[0] == "--disable" && p[1] == feature)
                    );
                }
                assert!(args.iter().any(|a| a == "--strict-config"));
            }
        }
        assert!(command(HarnessKind::Codex, Path::new("x"), "bad;arg").is_err());
        assert!(command(HarnessKind::Antigravity, Path::new("x"), "flash_lite").is_err());
    }
    #[test]
    fn malformed_incomplete_and_tool_outputs_fail_closed() {
        let good = "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"REPLY\"}}\n{\"type\":\"turn.completed\"}";
        assert_eq!(parse_cli_output(HarnessKind::Codex, good).unwrap(), "REPLY");
        let with_warning = "{\"type\":\"item.completed\",\"item\":{\"type\":\"error\",\"severity\":\"warning\",\"message\":\"Code Mode is unavailable\"}}\n{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"SKIP\"}}\n{\"type\":\"turn.completed\"}";
        assert_eq!(
            parse_cli_output(HarnessKind::Codex, with_warning).unwrap(),
            "SKIP"
        );
        for raw in [
            "REPLY",
            "{}",
            "{\"type\":\"turn.failed\"}",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"mcp_tool_call\"}}",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"error\",\"severity\":\"error\",\"message\":\"boom\"}}",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"error\",\"message\":\"missing severity\"}}",
        ] {
            assert!(parse_cli_output(HarnessKind::Codex, raw).is_err(), "{raw}");
        }
        assert_eq!(
            parse_cli_output(HarnessKind::ClaudeCode, "{\"result\":\"SKIP\"}").unwrap(),
            "SKIP"
        );
        assert!(
            parse_cli_output(
                HarnessKind::ClaudeCode,
                "{\"is_error\":true,\"result\":\"REPLY\"}"
            )
            .is_err()
        );
        assert!(!system_prompt().is_empty());
        assert_eq!(default_model(HarnessKind::Codex), "gpt-6-luna");
    }
}
