//! Project-scoped memory and context. No engine tool interception or authorization recovery.
mod editing;
mod retrieval;
mod routing;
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

const MIGRATIONS: &[&str] = &[include_str!("migrations/001_memory_context.sql"), include_str!("migrations/002_memory_ux.sql")];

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
        r"(?i)\bAuthorization\s*:\s*Basic\s+[a-z0-9+/=]+",
        r"\bAKIA[A-Z0-9]{16}\b",
        r"\bxox[baprs]-[a-zA-Z0-9-]+\b",
        r"\beyJ[a-zA-Z0-9_-]+\.[a-zA-Z0-9_-]+\.[a-zA-Z0-9_-]+\b",
        r"(?i)\b[a-z][a-z0-9+.-]*://[^\s/@:]+:[^\s/@]+@",
        r"\b(?:wtk|otk|stk)-[a-zA-Z0-9-]+\b",
    ]
    .iter()
    .map(|p| Regex::new(p).expect("constant redaction regex"))
    .collect()
});

static SECRET_ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)["']?\b(?P<key>[a-z0-9_-]*(?:api[_-]?key|token|secret|password|private[_-]?key)[a-z0-9_-]*)["']?(?P<sep>\s*[:=]\s*)(?P<value>"[^"\r\n]*"|'[^'\r\n]*'|[^\s,;}]+)"#)
        .expect("constant assignment regex")
});

fn secret_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase().replace(['_', '-'], "");
    ["apikey", "token", "secret", "password", "privatekey"]
        .iter()
        .any(|part| normalized.contains(part))
}

pub fn redact(text: &str) -> String {
    // Bare English labels followed by a spaced colon and documentation terms
    // can be prose. Explicit keys, quoted values and assignments are
    // still redacted, including prefixed environment variables and camelCase.
    let assigned = SECRET_ASSIGNMENT.replace_all(text, |caps: &regex::Captures<'_>| {
        let key = &caps["key"];
        let value = &caps["value"];
        let sep = &caps["sep"];
        let tail = &text[caps.get(0).expect("full match").end()..];
        let next_word = tail
            .split(['\r', '\n'])
            .next()
            .unwrap_or("")
            .split_whitespace()
            .next();
        let prose = ["token", "secret", "password"].contains(&key.to_ascii_lowercase().as_str())
            && sep.contains(':')
            && sep.ends_with(char::is_whitespace)
            && [
                "usage",
                "setup",
                "reference",
                "documentation",
                "format",
                "description",
            ]
            .contains(&value.to_ascii_lowercase().as_str())
            && next_word.is_some_and(|word| {
                word.trim_end_matches(['.', ',', ';'])
                    .chars()
                    .all(|c| c.is_ascii_alphabetic())
            });
        if secret_key(key) && !prose {
            "[REDACTED]".to_owned()
        } else {
            caps[0].to_owned()
        }
    });
    SECRET_PATTERNS.iter().fold(assigned.into_owned(), |s, re| {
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
                    let secret = secret_key(k);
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
#[cfg(test)]
mod ux_tests;
