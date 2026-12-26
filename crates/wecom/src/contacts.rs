use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use wecom_core::is_opaque_id;

const DEFAULT_WECOM_API_BASE: &str = "https://qyapi.weixin.qq.com";

#[derive(Clone)]
struct CachedToken {
    corp_key: String,
    token: String,
    expires_at: Instant,
}

/// 可选的企业微信自建应用通讯录查询客户端：填了 CorpID/CorpSecret 时自动反查用户真实姓名与群名并缓存。
#[derive(Clone)]
pub struct WeComDirectoryClient {
    api_base: String,
    http: reqwest::Client,
    token_cache: Arc<Mutex<Option<CachedToken>>>,
}

impl Default for WeComDirectoryClient {
    fn default() -> Self {
        Self::new()
    }
}

impl WeComDirectoryClient {
    pub fn new() -> Self {
        Self::with_base_url(DEFAULT_WECOM_API_BASE)
    }

    pub fn with_base_url(api_base: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(6))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            api_base: api_base.into().trim_end_matches('/').to_string(),
            http,
            token_cache: Arc::new(Mutex::new(None)),
        }
    }

    pub async fn invalidate_token_cache(&self) {
        *self.token_cache.lock().await = None;
    }

    pub async fn get_access_token(&self, corp_id: &str, corp_secret: &str) -> Result<String> {
        let cid = corp_id.trim();
        let sec = corp_secret.trim();
        if cid.is_empty() || sec.is_empty() {
            bail!("未配置企业微信 CorpID 或 CorpSecret");
        }
        // 使用 corp_id + secret SHA-256 摘要作为缓存键，避免等长不同密钥串台且不在内存中保留明文密钥索引
        let cache_key = format!("{cid}:{}", sha256_hex(sec.as_bytes()));
        {
            let guard = self.token_cache.lock().await;
            if let Some(cached) = guard.as_ref()
                && cached.corp_key == cache_key
                && Instant::now() < cached.expires_at
            {
                return Ok(cached.token.clone());
            }
        }

        let resp: Value = self
            .http
            .get(format!("{}/cgi-bin/gettoken", self.api_base))
            .query(&[("corpid", cid), ("corpsecret", sec)])
            .send()
            .await
            .map_err(|e| {
                let safe_msg = redact_secret_text(&e.without_url().to_string(), sec);
                anyhow!("请求企微 gettoken 网络失败: {safe_msg}")
            })?
            .json()
            .await
            .map_err(|e| {
                let safe_msg = redact_secret_text(&e.without_url().to_string(), sec);
                anyhow!("解析企微 gettoken 响应失败: {safe_msg}")
            })?;

        let errcode = resp.get("errcode").and_then(Value::as_i64).unwrap_or(-1);
        if errcode != 0 {
            let errmsg = resp.get("errmsg").and_then(Value::as_str).unwrap_or("unknown");
            bail!("企微 gettoken 返回错误 errcode={errcode}, errmsg={errmsg}");
        }
        let token = resp
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("企微 gettoken 缺少 access_token"))?
            .to_string();
        let expires_in = resp.get("expires_in").and_then(Value::as_u64).unwrap_or(7200);
        let ttl = Duration::from_secs(expires_in.saturating_sub(120).max(60));

        *self.token_cache.lock().await = Some(CachedToken {
            corp_key: cache_key,
            token: token.clone(),
            expires_at: Instant::now() + ttl,
        });
        Ok(token)
    }

    /// 按优先级尝试反查用户真实姓名（外部联系人 `externalcontact/get` 与内部成员 `user/get` 互为兜底）。
    pub async fn lookup_user_name(
        &self,
        corp_id: &str,
        corp_secret: &str,
        user_id: &str,
    ) -> Result<Option<String>> {
        let uid = user_id.trim();
        if uid.is_empty() {
            return Ok(None);
        }
        let token = self.get_access_token(corp_id, corp_secret).await?;
        let prefer_external = uid.starts_with("wo") || uid.starts_with("wm");

        if prefer_external {
            if let Some(name) = self.fetch_external_contact_name(&token, uid).await {
                return Ok(Some(name));
            }
            if let Some(name) = self.fetch_internal_user_name(&token, uid).await {
                return Ok(Some(name));
            }
        } else {
            if let Some(name) = self.fetch_internal_user_name(&token, uid).await {
                return Ok(Some(name));
            }
            if let Some(name) = self.fetch_external_contact_name(&token, uid).await {
                return Ok(Some(name));
            }
        }
        Ok(None)
    }

    /// 反查群聊真实名称（外部客户群 `externalcontact/groupchat/get` 与内部群 `appchat/get` 互为兜底）。
    pub async fn lookup_group_name(
        &self,
        corp_id: &str,
        corp_secret: &str,
        chat_id: &str,
    ) -> Result<Option<String>> {
        let cid = chat_id.trim();
        if cid.is_empty() {
            return Ok(None);
        }
        let token = self.get_access_token(corp_id, corp_secret).await?;
        if let Some(name) = self.fetch_external_group_name(&token, cid).await {
            return Ok(Some(name));
        }
        if let Some(name) = self.fetch_appchat_name(&token, cid).await {
            return Ok(Some(name));
        }
        Ok(None)
    }

    async fn fetch_internal_user_name(&self, token: &str, userid: &str) -> Option<String> {
        let resp: Value = self
            .http
            .get(format!("{}/cgi-bin/user/get", self.api_base))
            .query(&[("access_token", token), ("userid", userid)])
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        if resp.get("errcode").and_then(Value::as_i64) != Some(0) {
            return None;
        }
        pick_non_opaque_name(
            &[resp.get("name"), resp.get("alias")],
            userid,
        )
    }

    async fn fetch_external_contact_name(&self, token: &str, external_userid: &str) -> Option<String> {
        let resp: Value = self
            .http
            .get(format!("{}/cgi-bin/externalcontact/get", self.api_base))
            .query(&[("access_token", token), ("external_userid", external_userid)])
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        if resp.get("errcode").and_then(Value::as_i64) != Some(0) {
            return None;
        }
        pick_non_opaque_name(
            &[
                resp.pointer("/external_contact/name"),
                resp.pointer("/follow_user/0/remark"),
            ],
            external_userid,
        )
    }

    async fn fetch_external_group_name(&self, token: &str, chat_id: &str) -> Option<String> {
        let resp: Value = self
            .http
            .post(format!("{}/cgi-bin/externalcontact/groupchat/get", self.api_base))
            .query(&[("access_token", token)])
            .json(&json!({ "chat_id": chat_id, "need_name": 1 }))
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        if resp.get("errcode").and_then(Value::as_i64) != Some(0) {
            return None;
        }
        pick_non_opaque_name(&[resp.pointer("/group_chat/name")], chat_id)
    }

    async fn fetch_appchat_name(&self, token: &str, chat_id: &str) -> Option<String> {
        let resp: Value = self
            .http
            .get(format!("{}/cgi-bin/appchat/get", self.api_base))
            .query(&[("access_token", token), ("chatid", chat_id)])
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        if resp.get("errcode").and_then(Value::as_i64) != Some(0) {
            return None;
        }
        pick_non_opaque_name(&[resp.pointer("/chat_info/name")], chat_id)
    }
}

fn pick_non_opaque_name(candidates: &[Option<&Value>], raw_id: &str) -> Option<String> {
    for cand in candidates.iter().flatten() {
        if let Some(s) = cand.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() && !is_opaque_id(trimmed, raw_id) {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// 清理错误文本中可能残留的密钥明文或敏感 query 参数。
fn redact_secret_text(raw: &str, secret: &str) -> String {
    let mut cleaned = if secret.is_empty() {
        raw.to_string()
    } else {
        raw.replace(secret, "***")
    };
    if let Some(idx) = cleaned.find("corpsecret=") {
        cleaned.replace_range(idx.., "corpsecret=***");
    }
    cleaned
}

fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut data = input.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while (data.len() % 64) != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in data.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, slot) in w[..16].iter_mut().enumerate() {
            *slot = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let next = [a, b, c, d, e, f, g, hh];
        for (idx, val) in next.into_iter().enumerate() {
            h[idx] = h[idx].wrapping_add(val);
        }
    }
    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

/// 解析 query string 参数的小工具（保留在模块内复用或测试）。
#[allow(dead_code)]
fn parse_query_map(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            Some((k.to_string(), v.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_wecom_http() -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let path_query = first_line.split_whitespace().nth(1).unwrap_or("/");
                    let (path, query) = path_query.split_once('?').unwrap_or((path_query, ""));
                    let q = parse_query_map(query);

                    let body = match path {
                        "/cgi-bin/gettoken" => {
                            if q.get("corpid").map(String::as_str) == Some("ww_test_corp") {
                                match q.get("corpsecret").map(String::as_str) {
                                    Some("sec_ok") => json!({ "errcode": 0, "errmsg": "ok", "access_token": "tok_mock_123", "expires_in": 7200 }),
                                    Some("sec_v2") => json!({ "errcode": 0, "errmsg": "ok", "access_token": "tok_mock_456", "expires_in": 7200 }),
                                    _ => json!({ "errcode": 40013, "errmsg": "invalid corpsecret" }),
                                }
                            } else {
                                json!({ "errcode": 40013, "errmsg": "invalid corpid" })
                            }
                        }
                        "/cgi-bin/externalcontact/get" => {
                            if q.get("external_userid").map(String::as_str) == Some("wo_ext_123456") {
                                json!({ "errcode": 0, "external_contact": { "name": "李客户" } })
                            } else {
                                json!({ "errcode": 84061, "errmsg": "not external" })
                            }
                        }
                        "/cgi-bin/user/get" => {
                            if q.get("userid").map(String::as_str) == Some("wo_internal_9999") {
                                json!({ "errcode": 0, "name": "李丛嘉" })
                            } else {
                                json!({ "errcode": 60111, "errmsg": "userid not found" })
                            }
                        }
                        "/cgi-bin/externalcontact/groupchat/get" => {
                            if req.contains("wr_ext_group_01") {
                                json!({ "errcode": 0, "group_chat": { "name": "VIP客户交付群" } })
                            } else {
                                json!({ "errcode": 49008, "errmsg": "not found" })
                            }
                        }
                        "/cgi-bin/appchat/get" => {
                            if q.get("chatid").map(String::as_str) == Some("wr_int_group_02") {
                                json!({ "errcode": 0, "chat_info": { "name": "研发中枢核心群" } })
                            } else {
                                json!({ "errcode": 86003, "errmsg": "not found" })
                            }
                        }
                        _ => json!({ "errcode": 404, "errmsg": "unknown" }),
                    };
                    let body_str = body.to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body_str.len(),
                        body_str
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn directory_client_resolves_internal_external_and_group_names() {
        let (base, srv) = spawn_mock_wecom_http().await;
        let client = WeComDirectoryClient::with_base_url(base);

        assert_eq!(
            client
                .lookup_user_name("ww_test_corp", "sec_ok", "wo_ext_123456")
                .await
                .unwrap()
                .as_deref(),
            Some("李客户")
        );
        // wo_ 前缀但实际是企业内部加密 ID 时自动降级 user/get
        assert_eq!(
            client
                .lookup_user_name("ww_test_corp", "sec_ok", "wo_internal_9999")
                .await
                .unwrap()
                .as_deref(),
            Some("李丛嘉")
        );
        // 外部客户群与内部应用群均支持查真名
        assert_eq!(
            client
                .lookup_group_name("ww_test_corp", "sec_ok", "wr_ext_group_01")
                .await
                .unwrap()
                .as_deref(),
            Some("VIP客户交付群")
        );
        assert_eq!(
            client
                .lookup_group_name("ww_test_corp", "sec_ok", "wr_int_group_02")
                .await
                .unwrap()
                .as_deref(),
            Some("研发中枢核心群")
        );
        // 凭证错误时优雅返回 Err，不泄漏 secret
        let err = client
            .lookup_user_name("bad_corp", "secret_must_not_leak", "wo_ext_123456")
            .await
            .unwrap_err();
        assert!(!err.to_string().contains("secret_must_not_leak"));

        // 等长不同密钥轮换时不能命中旧 Token 缓存
        let tok1 = client.get_access_token("ww_test_corp", "sec_ok").await.unwrap();
        let tok2 = client.get_access_token("ww_test_corp", "sec_v2").await.unwrap();
        assert_eq!(tok1, "tok_mock_123");
        assert_eq!(tok2, "tok_mock_456");

        srv.abort();
    }

    #[tokio::test]
    async fn network_failure_redacts_corp_secret_from_error() {
        let unused_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = unused_listener.local_addr().unwrap().port();
        drop(unused_listener);

        let client = WeComDirectoryClient::with_base_url(format!("http://127.0.0.1:{dead_port}"));
        let secret = "super_secret_should_never_leak_999";
        let err = client
            .get_access_token("ww_test_corp", secret)
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains(secret), "secret leaked in error: {msg}");
        assert!(!msg.contains("corpsecret"), "query param leaked in error: {msg}");
    }
}
