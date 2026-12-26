use std::path::PathBuf;
use tracing_subscriber::EnvFilter;
use wecom_core::AppSettings;
use wecom_server::{serve_local, AppState};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let state = AppState::bootstrap(AppSettings::data_dir())?;
    let port = state.store.load_settings().port;
    state.start_channels().await;

    let ui_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../ui");
    serve_local(state, port, Some(ui_dir)).await
}
