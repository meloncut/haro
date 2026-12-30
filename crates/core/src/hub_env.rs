//! Explicit legacy environment compatibility; never pass inherited hub credentials to workers.
pub fn var(suffix: &str) -> Result<String, std::env::VarError> {
    resolve(suffix, |key| std::env::var(key))
}

fn resolve(suffix: &str, read: impl Fn(&str) -> Result<String, std::env::VarError>) -> Result<String, std::env::VarError> {
    let keys = if suffix == "MCP_SOCK" || suffix == "SOCKET" {
        vec!["HARO_HUB_SOCKET".into(), "HARO_HUB_MCP_SOCK".into(), "WECOM_HUB_SOCKET".into(), "WECOM_HUB_MCP_SOCK".into()]
    } else { vec![format!("HARO_HUB_{suffix}"), format!("WECOM_HUB_{suffix}")] };
    for key in keys {
        if let Ok(value) = read(&key) { if !value.trim().is_empty() { return Ok(value); } }
    }
    Err(std::env::VarError::NotPresent)
}

pub const CREDENTIAL_KEYS: &[&str] = &[
    "HARO_HUB_OWNER_TOOLS", "WECOM_HUB_OWNER_TOOLS",
    "HARO_HUB_TOKEN", "HARO_HUB_URL", "HARO_HUB_SOCKET", "HARO_HUB_MCP_SOCK", "HARO_HUB_TURN_TOKEN",
    "WECOM_HUB_TOKEN", "WECOM_HUB_URL", "WECOM_HUB_SOCKET", "WECOM_HUB_MCP_SOCK", "WECOM_HUB_TURN_TOKEN",
];

#[cfg(test)] mod tests {
    use super::*;
    #[test] fn primary_wins_and_legacy_falls_back() {
        let read = |k: &str| match k { "HARO_HUB_TOKEN" => Ok("new".into()), "WECOM_HUB_TOKEN" => Ok("old".into()), _ => Err(std::env::VarError::NotPresent) };
        assert_eq!(resolve("TOKEN", read).unwrap(), "new");
        assert_eq!(resolve("TOKEN", |k| if k == "HARO_HUB_TOKEN" {Ok(" ".into())} else {read(k)}).unwrap(), "old");
        assert_eq!(resolve("SOCKET", |k| if k == "WECOM_HUB_MCP_SOCK" {Ok("legacy.sock".into())} else {Err(std::env::VarError::NotPresent)}).unwrap(), "legacy.sock");
    }
}
