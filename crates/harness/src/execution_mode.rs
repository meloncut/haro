//! Native engine parameter mapping only; this is not a Haro execution gateway.
use anyhow::{Result, bail, ensure};
use haro_core::HarnessKind;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    ReadOnly,
    Normal,
    Auto,
}
impl std::str::FromStr for ExecutionMode {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "read_only" => Ok(Self::ReadOnly),
            "normal" => Ok(Self::Normal),
            "auto" => Ok(Self::Auto),
            _ => bail!("unsupported execution mode: {s}"),
        }
    }
}
pub fn validate_mode(engine: HarnessKind, mode: ExecutionMode, readonly: bool) -> Result<()> {
    ensure!(
        engine != HarnessKind::Antigravity,
        "Antigravity does not expose a verifiable native execution-mode mapping; requested {mode:?} is unsupported"
    );
    ensure!(
        !readonly || mode == ExecutionMode::ReadOnly,
        "requested mode conflicts with this turn's read-only requirement"
    );
    Ok(())
}

/// Read only the declaration and wrapped description of this exact option.
fn option_help(help: &str, option: &str) -> Option<String> {
    let mut lines = help.lines();
    let first = lines.find(|line| {
        let line = line.trim_start();
        line.starts_with('-')
            && line
                .split_whitespace()
                .map(|token| token.trim_end_matches(','))
                .take_while(|token| token.starts_with('-'))
                .any(|token| token == option)
    })?;
    let indent = first.len() - first.trim_start().len();
    let mut block = first.trim().to_owned();
    for line in lines {
        if line.trim().is_empty()
            || line.trim_start().starts_with('-')
            || line.len() - line.trim_start().len() <= indent
        {
            break;
        }
        block.push(' ');
        block.push_str(line.trim());
    }
    Some(block)
}

fn claude_advertises_mode(help: &str, mode: &str) -> bool {
    let Some(block) = option_help(help, "--permission-mode") else {
        return false;
    };
    let lower = block.to_ascii_lowercase();
    ["choices:", "possible values:", "supported modes:"]
        .iter()
        .any(|label| {
            let Some((_, choices)) = lower.split_once(label) else {
                return false;
            };
            let choices = choices.split([')', ']']).next().unwrap_or("");
            choices
                .split(',')
                .any(|choice| choice.trim().trim_matches(['\"', '\'', '[']) == mode)
        })
}

pub fn validate_cli_help(engine: HarnessKind, mode: ExecutionMode, help: &str) -> Result<()> {
    validate_mode(engine, mode, false)?;
    if engine == HarnessKind::ClaudeCode {
        let native = match mode {
            ExecutionMode::ReadOnly => "plan",
            ExecutionMode::Normal => "default",
            ExecutionMode::Auto => "auto",
        };
        ensure!(
            claude_advertises_mode(help, native)
                && (mode != ExecutionMode::ReadOnly
                    || ["--tools", "--strict-mcp-config"]
                        .iter()
                        .all(|flag| option_help(help, flag).is_some())),
            "installed {engine} CLI does not advertise requested {mode:?} mode; no fallback was attempted"
        );
        return Ok(());
    }
    let flags: &[&str] = match (engine, mode) {
        (HarnessKind::Codex, ExecutionMode::ReadOnly) => {
            &["--sandbox", "read-only", "--ask-for-approval"]
        }
        (HarnessKind::Codex, ExecutionMode::Normal) => {
            &["--sandbox", "workspace-write", "--ask-for-approval"]
        }
        (HarnessKind::Codex, ExecutionMode::Auto) => &[
            "--approvals-reviewer",
            "auto-review",
            "--sandbox",
            "workspace-write",
            "--ask-for-approval",
        ],
        _ => unreachable!(),
    };
    ensure!(
        flags.iter().all(|f| help.contains(f)),
        "installed {engine} CLI does not advertise requested {mode:?} mode; no fallback was attempted"
    );
    Ok(())
}
pub async fn verify_cli_mode(bin: &Path, engine: HarnessKind, mode: ExecutionMode) -> Result<()> {
    let mut cmd = crate::build_native_command(bin);
    for key in haro_core::hub_env::CREDENTIAL_KEYS {
        cmd.env_remove(key);
    }
    let out = tokio::time::timeout(
        Duration::from_secs(10),
        cmd.arg("--help").kill_on_drop(true).output(),
    )
    .await??;
    ensure!(
        out.status.success(),
        "cannot verify installed {engine} execution mode"
    );
    let mut help = String::from_utf8_lossy(&out.stdout).into_owned();
    if engine == HarnessKind::Codex && mode == ExecutionMode::Auto {
        for args in [vec!["exec", "--help"], vec!["exec", "resume", "--help"]] {
            let mut cmd = crate::build_native_command(bin);
            for key in haro_core::hub_env::CREDENTIAL_KEYS {
                cmd.env_remove(key);
            }
            let out = tokio::time::timeout(
                Duration::from_secs(10),
                cmd.args(args).kill_on_drop(true).output(),
            )
            .await??;
            ensure!(
                out.status.success(),
                "cannot verify Codex auto mode for new/resumed turns"
            );
            let text = String::from_utf8_lossy(&out.stdout);
            ensure!(
                text.contains("--approvals-reviewer") && text.contains("auto-review"),
                "installed Codex does not support auto review for new/resumed turns"
            );
            help.push_str(&text);
        }
    }
    validate_cli_help(engine, mode, &help)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn p1_claude_modes_must_be_advertised_in_the_permission_option() {
        let valid = "  --permission-mode <mode>  Permission mode (choices: \"acceptEdits\", \"default\",\n                            \"plan\", \"auto\")\n  --tools <tools> Tools\n  --strict-mcp-config Use only configured MCP servers";
        for mode in [
            ExecutionMode::Normal,
            ExecutionMode::Auto,
            ExecutionMode::ReadOnly,
        ] {
            assert!(validate_cli_help(HarnessKind::ClaudeCode, mode, valid).is_ok());
        }
        for invalid in [
            "--permission-mode <mode> Permission mode (choices: default, plan)\n--autoupdate Automatically update",
            "--permission-mode <mode> Permission mode (choices: default, plan)\n--other <x> choices: auto",
            "--permission-mode <mode> Permission mode (choices: default, plan, automatic)",
            "--permission-mode <mode> Set automatically (default: auto)",
            "--permission-mode-other <mode> choices: auto",
            "--other <mode> See --permission-mode (choices: auto)",
        ] {
            assert!(
                validate_cli_help(HarnessKind::ClaudeCode, ExecutionMode::Auto, invalid).is_err(),
                "{invalid}"
            );
        }
        assert!(
            validate_cli_help(
                HarnessKind::ClaudeCode,
                ExecutionMode::Normal,
                "--permission-mode <mode> choices: plan\n--other default"
            )
            .is_err()
        );
        assert!(
            validate_cli_help(
                HarnessKind::ClaudeCode,
                ExecutionMode::ReadOnly,
                "--permission-mode <mode> choices: plan\n--tools-other\n--strict-mcp-config-other"
            )
            .is_err()
        );
    }
    #[test]
    fn unsupported_modes_fail_explicitly() {
        for mode in [
            ExecutionMode::ReadOnly,
            ExecutionMode::Normal,
            ExecutionMode::Auto,
        ] {
            assert!(validate_mode(HarnessKind::Antigravity, mode, false).is_err());
            assert!(validate_cli_help(HarnessKind::Codex, mode, "old CLI").is_err());
            assert!(validate_cli_help(HarnessKind::ClaudeCode, mode, "old CLI").is_err());
        }
        assert!(validate_mode(HarnessKind::Codex, ExecutionMode::Auto, true).is_err());
        assert!("typo".parse::<ExecutionMode>().is_err());
        assert!(
            validate_cli_help(
                HarnessKind::Codex,
                ExecutionMode::Normal,
                "--sandbox workspace-write --ask-for-approval"
            )
            .is_ok()
        );
        assert!(
            validate_cli_help(
                HarnessKind::ClaudeCode,
                ExecutionMode::Auto,
                "--permission-mode default acceptEdits"
            )
            .is_err()
        );
    }
}
