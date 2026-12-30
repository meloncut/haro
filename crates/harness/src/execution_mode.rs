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
pub fn validate_cli_help(engine: HarnessKind, mode: ExecutionMode, help: &str) -> Result<()> {
    validate_mode(engine, mode, false)?;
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
        (HarnessKind::ClaudeCode, ExecutionMode::ReadOnly) => &[
            "--permission-mode",
            "plan",
            "--tools",
            "--strict-mcp-config",
        ],
        (HarnessKind::ClaudeCode, ExecutionMode::Normal) => &["--permission-mode", "default"],
        (HarnessKind::ClaudeCode, ExecutionMode::Auto) => &["--permission-mode", "auto"],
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
