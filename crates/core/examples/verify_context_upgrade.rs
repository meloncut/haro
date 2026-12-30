//! Offline verification only: pass a disposable COPY of state.db, never the running database.
use anyhow::{Result, ensure};
use std::path::PathBuf;
fn main() -> Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("pass a disposable database copy"))?;
    ensure!(
        path.file_name()
            .is_some_and(|n| n == "migration-test-copy.db"),
        "requires explicitly named migration-test-copy.db"
    );
    let store = haro_core::Store::open(&path)?;
    let count = store.context_projects()?.len();
    println!("migration completed; context projects={count}");
    drop(store);
    // Reopening verifies committed versions are idempotent.
    let _store = haro_core::Store::open(&path)?;
    println!("idempotent reopen passed");
    Ok(())
}
