//! Isolated local preview server for manual or Playwright verification against a snapshot database.

use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use wecom_server::{AppState, build_router};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let data_dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("usage: ui_preview <snapshot_data_dir>"))?;
    let state = AppState::bootstrap(data_dir)?;
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
    let addr = listener.local_addr()?;
    *state.hub_url.write().unwrap() = Some(format!("http://{addr}"));

    let ready = serde_json::json!({
        "url": format!("http://{addr}"),
        "token": state.local_access_token.as_str(),
    });
    println!("{ready}");
    io::stdout().flush()?;

    let ui_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../ui");
    axum::serve(listener, build_router(state, Some(ui_dir))).await?;
    Ok(())
}
