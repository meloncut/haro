use serde_json::{json, Value};
#[cfg(unix)]
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(unix)]
use std::time::SystemTime;
use haro_core::mcp_schema::endpoint_for;

fn hub_base_url() -> String {
    haro_core::hub_env::var("URL")
        .unwrap_or_else(|_| "http://127.0.0.1:8787".into())
        .trim_end_matches('/')
        .to_string()
}

fn resolve_mcp_socket_path_in(
    explicit_sock: Option<&str>,
    home: Option<&Path>,
    vault_env_override: Option<&str>,
) -> PathBuf {
    if let Some(trimmed) = explicit_sock.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(trimmed);
    }
    haro_core::resolve_runtime_paths_in(home, vault_env_override).mcp_socket_path()
}

fn default_mcp_socket_path() -> PathBuf {
    let explicit = haro_core::hub_env::var("MCP_SOCK").ok();
    let home = haro_core::host_home_dir();
    let vault_env = haro_core::VAULT_ENV_KEYS
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()));
    resolve_mcp_socket_path_in(explicit.as_deref(), home.as_deref(), vault_env.as_deref())
}

#[cfg(windows)]
fn default_mcp_windows_bridge_path() -> PathBuf {
    let home = haro_core::host_home_dir();
    let vault_env = haro_core::VAULT_ENV_KEYS
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()));
    haro_core::resolve_runtime_paths_in(home.as_deref(), vault_env.as_deref())
        .mcp_windows_bridge_path()
}

#[cfg(windows)]
fn read_windows_bridge_config(path: &Path) -> Option<(String, String)> {
    let raw = std::fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let url = val.get("url").and_then(Value::as_str)?.trim().trim_end_matches('/');
    let token = val.get("token").and_then(Value::as_str)?.trim();
    if url.is_empty() || token.is_empty() {
        return None;
    }
    Some((url.to_string(), token.to_string()))
}

fn write_msg(out: &mut impl Write, val: &Value) {
    let _ = writeln!(out, "{val}");
    let _ = out.flush();
}

enum HubTarget {
    #[cfg(unix)]
    UnixSocket { sock: PathBuf },
    #[cfg(windows)]
    WindowsBridge { base: String, bridge_token: String },
    Http { base: String, token: String },
}

fn select_hub_target(
    token_env: Option<&str>,
    url_env: Option<&str>,
    sock_env: Option<&str>,
    _default_sock: PathBuf,
) -> HubTarget {
    let tok = token_env.map(str::trim).unwrap_or("");
    let explicit_url = url_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_string());
    let explicit_sock = sock_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    if !tok.is_empty() || (explicit_url.is_some() && explicit_sock.is_none()) {
        return HubTarget::Http {
            base: explicit_url.unwrap_or_else(|| "http://127.0.0.1:8787".to_string()),
            token: tok.to_string(),
        };
    }
    #[cfg(unix)]
    {
        let sock = explicit_sock.unwrap_or(_default_sock);
        if sock.exists() {
            return HubTarget::UnixSocket { sock };
        }
    }
    #[cfg(windows)]
    {
        let bridge_path = default_mcp_windows_bridge_path();
        if let Some((base, bridge_token)) = read_windows_bridge_config(&bridge_path) {
            return HubTarget::WindowsBridge { base, bridge_token };
        }
    }
    HubTarget::Http {
        base: explicit_url.unwrap_or_else(hub_base_url),
        token: tok.to_string(),
    }
}

#[derive(Default)]
struct HubClients {
    http: reqwest::Client,
    #[cfg(unix)]
    uds: HashMap<PathBuf, (reqwest::Client, Option<SystemTime>)>,
}

impl HubClients {
    fn new() -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            #[cfg(unix)]
            uds: HashMap::new(),
        }
    }

    #[cfg(unix)]
    fn build_uds_client(sock: &Path) -> reqwest::Result<reqwest::Client> {
        // 本地 UDS 建连开销极低；禁用空闲连接复用以避免中枢平滑重启或服务端断连时池内半开连接报错。
        reqwest::Client::builder()
            .unix_socket(sock)
            .pool_max_idle_per_host(0)
            .timeout(Duration::from_secs(60))
            .build()
    }

    #[cfg(unix)]
    fn get_or_refresh_uds(&mut self, sock: &Path, force_rebuild: bool) -> Result<reqwest::Client, reqwest::Error> {
        let mtime = std::fs::metadata(sock).ok().and_then(|m| m.modified().ok());
        if !force_rebuild
            && let Some((client, cached_mtime)) = self.uds.get(sock)
            && *cached_mtime == mtime
        {
            return Ok(client.clone());
        }
        let client = Self::build_uds_client(sock)?;
        self.uds.insert(sock.to_path_buf(), (client.clone(), mtime));
        Ok(client)
    }
}

async fn send_hub_call(clients: &mut HubClients, path: &str, args: &Value, target: HubTarget) -> Value {
    let turn_token = args
        .get("turn_token")
        .or_else(|| args.get("owner_turn_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            haro_core::hub_env::var("TURN_TOKEN")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

    let mut payload = args.clone();
    if path == "/api/hub/review-memory-candidate" && payload.get("owner_turn_token").is_none() {
        if let Some(tok) = &turn_token { payload["owner_turn_token"] = json!(tok); }
    }
    let args = &payload;

    match target {
        #[cfg(unix)]
        HubTarget::UnixSocket { sock } => {
            for attempt in 0..2 {
                let uds_client = match clients.get_or_refresh_uds(&sock, attempt > 0) {
                    Ok(c) => c,
                    Err(e) => {
                        return json!({
                            "status_code": 500,
                            "status_msg": format!("初始化本地 Unix Socket 客户端失败: {e}"),
                            "data": {}
                        });
                    }
                };
                let mut req = uds_client.post(format!("http://localhost{path}"));
                if let Some(ref tok) = turn_token {
                    req = req.header("x-haro-turn-token", tok);
                }
                match req.json(args).send().await {
                    Ok(r) => {
                        return r.json::<Value>().await.unwrap_or_else(|e| {
                            json!({ "status_code": 500, "status_msg": e.to_string(), "data": {} })
                        });
                    }
                    Err(e) => {
                        clients.uds.remove(&sock);
                        if attempt == 0 && e.is_connect() {
                            continue;
                        }
                        return json!({
                            "status_code": 500,
                            "status_msg": format!("无法连接本地数字员工中枢: {e}"),
                            "data": {}
                        });
                    }
                }
            }
            json!({
                "status_code": 500,
                "status_msg": "无法连接本地数字员工中枢",
                "data": {}
            })
        }
        #[cfg(windows)]
        HubTarget::WindowsBridge { base, bridge_token } => {
            let mut req = clients
                .http
                .post(format!("{base}{path}"))
                .header("x-haro-mcp-bridge", bridge_token);
            if let Some(ref tok) = turn_token {
                req = req.header("x-haro-turn-token", tok);
            }
            match req.json(args).send().await {
                Ok(r) => r.json::<Value>().await.unwrap_or_else(|e| {
                    json!({ "status_code": 500, "status_msg": e.to_string(), "data": {} })
                }),
                Err(e) => json!({
                    "status_code": 500,
                    "status_msg": format!("无法连接本地数字员工中枢: {e}"),
                    "data": {}
                }),
            }
        }
        HubTarget::Http { base, token } => {
            let mut req = clients.http.post(format!("{base}{path}"));
            if !token.is_empty() {
                req = req.header("x-haro-token", token);
            }
            if let Some(ref tok) = turn_token {
                req = req.header("x-haro-turn-token", tok);
            }
            match req.json(args).send().await {
                Ok(r) => r.json::<Value>().await.unwrap_or_else(|e| {
                    json!({ "status_code": 500, "status_msg": e.to_string(), "data": {} })
                }),
                Err(e) => json!({
                    "status_code": 500,
                    "status_msg": format!("无法连接本地数字员工中枢: {e}"),
                    "data": {}
                }),
            }
        }
    }
}

#[tokio::main]
async fn main() {
    let mut clients = HubClients::new();
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        match method {
            "initialize" => write_msg(
                &mut stdout,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "haro-hub", "version": "0.1.0" }
                    }
                }),
            ),
            "notifications/initialized" => {}
            "tools/list" => write_msg(
                &mut stdout,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "tools": haro_core::mcp_schema::tools_schema_for_owner(haro_core::hub_env::var("OWNER_TOOLS").as_deref() == Ok("1")) }
                }),
            ),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let res = match endpoint_for(name) {
                    Some(path) => {
                        let target = select_hub_target(
                            haro_core::hub_env::var("TOKEN").ok().as_deref(),
                            haro_core::hub_env::var("URL").ok().as_deref(),
                            haro_core::hub_env::var("MCP_SOCK").ok().as_deref(),
                            default_mcp_socket_path(),
                        );
                        send_hub_call(&mut clients, path, &args, target).await
                    }
                    None => json!({ "status_code": 404, "status_msg": format!("未知工具: {name}"), "data": {} }),
                };
                let is_err = res.get("status_code").and_then(Value::as_i64).unwrap_or(0) != 0;
                write_msg(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "isError": is_err,
                            "content": [{ "type": "text", "text": res.to_string() }]
                        }
                    }),
                );
            }
            _ if id.is_some() => write_msg(
                &mut stdout,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": format!("Method not found: {method}") }
                }),
            ),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_schema_exposes_send_image_and_maps_all_endpoints() {
        let schema = haro_core::mcp_schema::tools_schema();
        let tools = schema.as_array().expect("tools schema must be an array");
        assert!(tools.len() >= 9);

        for tool in tools {
            let name = tool.get("name").and_then(Value::as_str).unwrap();
            assert!(
                endpoint_for(name).is_some(),
                "tool {name} missing endpoint mapping"
            );
        }

        let send_img = tools
            .iter()
            .find(|t| t.get("name").and_then(Value::as_str) == Some("haro_send_image"))
            .expect("haro_send_image must exist in MCP schema");

        assert_eq!(endpoint_for("haro_send_image"), Some("/api/hub/send-image"));
        let required: Vec<&str> = send_img
            .pointer("/inputSchema/required")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(required.contains(&"session_key"));
        assert!(required.contains(&"image_path"));
        assert!(send_img.pointer("/inputSchema/properties/caption").is_some());
    }

    #[test]
    fn resolves_mcp_socket_for_portable_vault_and_legacy_fallback() {
        let uniq = uuid::Uuid::new_v4().simple().to_string();
        let tmp = PathBuf::from(format!("/tmp/hmcpv-{}", &uniq[..8]));
        let home = tmp.join("h");
        std::fs::create_dir_all(&home).unwrap();

        let legacy = resolve_mcp_socket_path_in(None, Some(&home), None);
        assert_eq!(legacy, home.join(".wecom-digital-employee-rs/haro-mcp.sock"));

        let vault_root = home.join("haro");
        let vault = haro_core::VaultPaths::from_root(&vault_root);
        vault.ensure_layout().unwrap();
        let vault_sock = resolve_mcp_socket_path_in(None, Some(&home), None);
        assert_eq!(vault_sock, vault_root.join("cache/haro-mcp.sock"));
        assert_eq!(vault_sock, vault.unix_socket_path("haro-mcp.sock"));

        let explicit = resolve_mcp_socket_path_in(Some("/tmp/custom-mcp.sock"), Some(&home), None);
        assert_eq!(explicit, PathBuf::from("/tmp/custom-mcp.sock"));

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_socket_transport_forwards_turn_token_without_env_master_token() {
        use axum::{Router, extract::Json, http::HeaderMap, routing::post};
        let sock_dir = PathBuf::from(format!("/tmp/hmcp-{}", &uuid::Uuid::new_v4().to_string()[..8]));
        std::fs::create_dir_all(&sock_dir).unwrap();
        let sock = sock_dir.join("haro.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();

        let router = Router::new().route(
            "/api/hub/find-epics",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                let turn_tok = headers
                    .get("x-haro-turn-token")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let master_tok = headers.get("x-haro-token");
                assert!(master_tok.is_none());
                assert_eq!(turn_tok, "otk-live-test");
                Json(json!({
                    "status_code": 0,
                    "status_msg": "ok",
                    "data": { "query": body["query"] }
                }))
            }),
        );
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let target = select_hub_target(None, None, Some(sock.to_str().unwrap()), sock.clone());
        let mut clients = HubClients::new();
        let res = send_hub_call(
            &mut clients,
            "/api/hub/find-epics",
            &json!({"session_key": "dm:owner", "query": "三层看板", "owner_turn_token": "otk-live-test"}),
            target,
        )
        .await;
        assert_eq!(res["status_code"], 0);
        assert_eq!(res["data"]["query"], "三层看板");
        assert_eq!(clients.uds.len(), 1);

        // 连续调用复用同一 UDS 客户端；若中枢平滑替换 socket 文件，也能无缝重建并成功送达
        let target2 = select_hub_target(None, None, Some(sock.to_str().unwrap()), sock.clone());
        let res2 = send_hub_call(
            &mut clients,
            "/api/hub/find-epics",
            &json!({"session_key": "dm:owner", "query": "复用测试", "owner_turn_token": "otk-live-test"}),
            target2,
        )
        .await;
        assert_eq!(res2["data"]["query"], "复用测试");
        assert_eq!(clients.uds.len(), 1);

        srv.abort();
        let _ = std::fs::remove_file(&sock);
        let listener2 = tokio::net::UnixListener::bind(&sock).unwrap();
        let router2 = Router::new().route(
            "/api/hub/find-epics",
            post(|Json(body): Json<Value>| async move {
                Json(json!({
                    "status_code": 0,
                    "status_msg": "ok",
                    "data": { "query": body["query"], "restarted": true }
                }))
            }),
        );
        let srv2 = tokio::spawn(async move {
            let _ = axum::serve(listener2, router2).await;
        });
        let target3 = select_hub_target(None, None, Some(sock.to_str().unwrap()), sock.clone());
        let res3 = send_hub_call(
            &mut clients,
            "/api/hub/find-epics",
            &json!({"session_key": "dm:owner", "query": "重启恢复", "owner_turn_token": "otk-live-test"}),
            target3,
        )
        .await;
        assert_eq!(res3["status_code"], 0);
        assert_eq!(res3["data"]["restarted"], true);

        srv2.abort();
        let _ = std::fs::remove_dir_all(&sock_dir);
    }
}
