//! Project-scoped memory and context. No engine tool interception or authorization recovery.
mod retrieval;
mod rules;
mod storage;
use anyhow::{Result, ensure};
use regex::Regex;
pub use retrieval::*;
pub use rules::*;
use rusqlite::{Connection, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;
pub use storage::*;

const MIGRATIONS: &[&str] = &[include_str!("migrations/001_memory_context.sql")];

pub(crate) fn check_schema_version(conn: &Connection) -> Result<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='context_schema_versions')",
        [],
        |r| r.get(0),
    )?;
    if exists {
        let version: i64 = conn.query_row(
            "SELECT COALESCE(MAX(version),0) FROM context_schema_versions",
            [],
            |r| r.get(0),
        )?;
        ensure!(
            version <= MIGRATIONS.len() as i64,
            "database context schema is newer than this Haro version"
        );
    }
    Ok(())
}

pub(crate) fn migrate(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS context_schema_versions(version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);")?;
    let versions = tx
        .prepare("SELECT version FROM context_schema_versions ORDER BY version")?
        .query_map([], |r| r.get::<_, usize>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        versions.iter().copied().eq(1..=versions.len()) && versions.len() <= MIGRATIONS.len(),
        "invalid context migration sequence"
    );
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(versions.len()) {
        tx.execute_batch(sql)?;
        tx.execute(
            "INSERT INTO context_schema_versions VALUES(?1,?2)",
            rusqlite::params![i + 1, now()],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn hash_text(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

static SECRET_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
    r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
    r"(?i)\b(?:sk-[a-z0-9_-]+|gh[pousr]_[a-z0-9_]+|github_pat_[a-z0-9_]+)\b",
    r"(?i)\bBearer\s+[a-z0-9._~+/=-]+",
    r#"(?i)["']?\b(?:api[_-]?key|access[_-]?token|token|secret|password)["']?\s*[:=]\s*(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s,;}]+)"#,
    r"\b(?:wtk|otk|stk)-[a-zA-Z0-9-]+\b",
].iter().map(|p| Regex::new(p).expect("constant redaction regex")).collect()
});

pub fn redact(text: &str) -> String {
    SECRET_PATTERNS.iter().fold(text.to_owned(), |s, re| {
        re.replace_all(&s, "[REDACTED]").into_owned()
    })
}

pub fn redact_json(value: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::String(s) => Value::String(redact(s)),
        Value::Array(a) => Value::Array(a.iter().map(redact_json).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| {
                    let normalized = k.to_lowercase().replace(['_', '-'], "");
                    let secret = [
                        "apikey",
                        "token",
                        "accesstoken",
                        "secret",
                        "password",
                        "privatekey",
                        "turntoken",
                        "ownerturntoken",
                    ]
                    .contains(&normalized.as_str());
                    (
                        redact(k),
                        if secret {
                            Value::String("[REDACTED]".into())
                        } else {
                            redact_json(v)
                        },
                    )
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

#[cfg(test)]
mod tests;
