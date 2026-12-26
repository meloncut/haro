/// 隐私与敏感信息脱敏/门禁模块：防止密钥、密码、个人隐私和一次性垃圾任务污染记忆与全局技能库。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactResult {
    pub text: String,
    pub redacted_count: usize,
    pub has_hard_secret: bool,
    pub hits: Vec<&'static str>,
}

const SECRET_PREFIXES: &[&str] = &[
    "sk-", "ghp_", "gho_", "ghu_", "ghs_", "xoxb-", "xoxp-", "xoxa-", "AKIA",
];

const DSN_SCHEMES: &[&str] = &[
    "mysql://",
    "postgres://",
    "postgresql://",
    "mongodb://",
    "redis://",
    "amqp://",
];

const ASCII_SECRET_KEYS: &[&str] = &[
    "app_secret",
    "client_secret",
    "api_key",
    "apikey",
    "access_token",
    "auth_token",
    "private_key",
    "password",
    "passwd",
    "secret",
    "token",
    "pwd",
];

const CN_SECRET_KEYS: &[&str] = &["密码", "密钥", "秘钥", "口令"];

pub fn redact_sensitive_text(input: &str) -> RedactResult {
    let mut text = input.to_string();
    let mut hits: Vec<&'static str> = Vec::new();
    let mut redacted_count = 0usize;
    let mut has_hard_secret = false;

    // 1. PEM 私钥块脱敏
    let pem_res = redact_pem_blocks(&text);
    if pem_res.1 > 0 {
        text = pem_res.0;
        redacted_count += pem_res.1;
        has_hard_secret = true;
        hits.push("private_key");
    }

    // 2. 数据库 / 中间件 DSN 密码脱敏 (scheme://user:pass@host)
    let dsn_res = redact_dsn_passwords(&text);
    if dsn_res.1 > 0 {
        text = dsn_res.0;
        redacted_count += dsn_res.1;
        has_hard_secret = true;
        hits.push("dsn_password");
    }

    // 3. Bearer Token 与已知高危 Key 前缀脱敏
    let tok_res = redact_known_tokens(&text);
    if tok_res.1 > 0 {
        text = tok_res.0;
        redacted_count += tok_res.1;
        has_hard_secret = true;
        hits.push("api_token");
    }

    // 4. 显式 key=value / 密码：xxx 赋值脱敏
    let kv_res = redact_key_value_secrets(&text);
    if kv_res.1 > 0 {
        text = kv_res.0;
        redacted_count += kv_res.1;
        has_hard_secret = true;
        hits.push("secret_kv");
    }

    // 5. 18 位中国居民身份证号脱敏
    let id_res = redact_china_id_cards(&text);
    if id_res.1 > 0 {
        text = id_res.0;
        redacted_count += id_res.1;
        hits.push("id_card");
    }

    // 6. 11 位中国大陆手机号脱敏（保留前后位，打码中间4位）
    let phone_res = redact_china_phones(&text);
    if phone_res.1 > 0 {
        text = phone_res.0;
        redacted_count += phone_res.1;
        hits.push("phone");
    }

    RedactResult {
        text,
        redacted_count,
        has_hard_secret,
        hits,
    }
}

/// 判断脱敏后是否还剩下除凭证字眼外的有效业务规则（避免纯“记住密码是xxx”写入全局）。
pub fn has_meaningful_non_secret_content(redacted_text: &str) -> bool {
    let mut stripped = redacted_text.to_string();
    for marker in [
        "[REDACTED_PRIVATE_KEY]",
        "[REDACTED_TOKEN]",
        "[REDACTED]",
        "[REDACTED_ID]",
    ] {
        stripped = stripped.replace(marker, " ");
    }
    for word in [
        "记住", "以后", "密码", "密钥", "秘钥", "口令", "password", "passwd", "secret",
        "token", "api_key", "是", "为",
    ] {
        stripped = stripped.replace(word, " ");
    }
    let meaningful_chars = stripped
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, ':' | '：' | '=' | ',' | '，' | '.' | '。' | '"' | '\'' | '-'))
        .count();
    meaningful_chars >= 6
}

pub fn is_degraded_or_failed_summary(summary: &str) -> bool {
    let clean = summary.trim();
    if clean.is_empty() {
        return true;
    }
    let markers = [
        "后台任务执行遇到异常",
        "任务已被手动中止",
        "等待 Antigravity 会话",
        "总管引擎",
        "暂时不可用",
        "执行超过总超时上限",
        "无新进展，已中止",
    ];
    markers.iter().any(|m| clean.contains(m))
}

pub fn is_trivial_task_intent(title: &str, prompt: &str) -> bool {
    let clean_prompt = prompt.trim();
    let clean_title = title.trim();
    let lower_prompt = clean_prompt.to_lowercase();
    let trivial_exact = ["ping", "hi", "hello", "在吗", "你好", "测试", "测试一下", "现在几点"];
    if trivial_exact.contains(&lower_prompt.as_str()) {
        return true;
    }
    clean_prompt.chars().count() < 6 && clean_title.chars().count() < 6
}

pub fn is_one_off_trivial_task(title: &str, prompt: &str, summary: &str) -> bool {
    is_degraded_or_failed_summary(summary) || is_trivial_task_intent(title, prompt)
}

fn redact_pem_blocks(input: &str) -> (String, usize) {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    let mut count = 0usize;
    while let Some(start) = rest.find("-----BEGIN ") {
        out.push_str(&rest[..start]);
        let after_start = &rest[start..];
        if let Some(hdr_end) = after_start.find("-----") {
            let after_hdr = &after_start[hdr_end + 5..];
            if after_start[..hdr_end + 5].contains("PRIVATE KEY") {
                count += 1;
                out.push_str("[REDACTED_PRIVATE_KEY]");
                if let Some(end_pos) = after_hdr.find("-----END ") {
                    let tail = &after_hdr[end_pos + 9..];
                    if let Some(close) = tail.find("-----") {
                        rest = &tail[close + 5..];
                        continue;
                    }
                }
                rest = "";
                break;
            }
        }
        out.push_str("-----BEGIN ");
        rest = &rest[start + "-----BEGIN ".len()..];
    }
    out.push_str(rest);
    (out, count)
}

fn redact_dsn_passwords(input: &str) -> (String, usize) {
    let mut out = input.to_string();
    let mut count = 0usize;
    for scheme in DSN_SCHEMES {
        let mut rebuilt = String::with_capacity(out.len());
        let mut cursor = 0usize;
        let lower = out.to_ascii_lowercase();
        while let Some(rel) = lower[cursor..].find(scheme) {
            let abs = cursor + rel;
            rebuilt.push_str(&out[cursor..abs + scheme.len()]);
            let auth_start = abs + scheme.len();
            let slice = &out[auth_start..];
            let end_of_token = slice
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | '>'))
                .unwrap_or(slice.len());
            let token = &slice[..end_of_token];
            if let Some(at_pos) = token.find('@') {
                let creds = &token[..at_pos];
                if let Some(colon_pos) = creds.find(':') {
                    rebuilt.push_str(&creds[..=colon_pos]);
                    rebuilt.push_str("[REDACTED]");
                    rebuilt.push_str(&token[at_pos..]);
                    count += 1;
                    cursor = auth_start + end_of_token;
                    continue;
                }
            }
            cursor = auth_start;
        }
        rebuilt.push_str(&out[cursor..]);
        out = rebuilt;
    }
    (out, count)
}

fn redact_known_tokens(input: &str) -> (String, usize) {
    let mut out = String::with_capacity(input.len());
    let mut count = 0usize;
    let mut idx = 0usize;
    let bytes = input.as_bytes();

    while idx < input.len() {
        // Bearer <token>
        if bytes.len() > idx + 7 && bytes[idx..idx + 7].eq_ignore_ascii_case(b"bearer ") {
            let after = &input[idx + 7..];
            let tok_len = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
                .count();
            if tok_len >= 16 {
                out.push_str(&input[idx..idx + 7]);
                out.push_str("[REDACTED_TOKEN]");
                count += 1;
                idx += 7 + tok_len;
                continue;
            }
        }

        // Prefix tokens (only at non-alphanumeric boundary)
        let prev_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let mut matched_prefix = false;
        if prev_ok {
            for prefix in SECRET_PREFIXES {
                if input[idx..].starts_with(prefix) {
                    let after = &input[idx + prefix.len()..];
                    let body_len = after
                        .bytes()
                        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
                        .count();
                    let min_len = if *prefix == "AKIA" { 16 } else { 14 };
                    if body_len >= min_len {
                        out.push_str("[REDACTED_TOKEN]");
                        count += 1;
                        idx += prefix.len() + body_len;
                        matched_prefix = true;
                        break;
                    }
                }
            }
        }
        if matched_prefix {
            continue;
        }

        let ch = input[idx..].chars().next().unwrap();
        out.push(ch);
        idx += ch.len_utf8();
    }
    (out, count)
}

fn redact_key_value_secrets(input: &str) -> (String, usize) {
    let mut out_lines = Vec::new();
    let mut count = 0usize;
    for line in input.lines() {
        let (clean_line, line_hits) = redact_kv_in_line(line);
        count += line_hits;
        out_lines.push(clean_line);
    }
    let mut joined = out_lines.join("\n");
    if input.ends_with('\n') && !joined.ends_with('\n') {
        joined.push('\n');
    }
    (joined, count)
}

fn redact_kv_in_line(line: &str) -> (String, usize) {
    let mut out = String::with_capacity(line.len());
    let mut idx = 0usize;
    let mut count = 0usize;

    while idx < line.len() {
        let rest = &line[idx..];
        let mut matched_key_len = None;

        // Check Chinese secret keys
        for k in CN_SECRET_KEYS {
            if rest.starts_with(k) {
                matched_key_len = Some(k.len());
                break;
            }
        }

        // Check ASCII secret keys (word boundary)
        if matched_key_len.is_none() {
            let prev_ok = idx == 0 || {
                let prev_ch = line[..idx].chars().next_back().unwrap();
                !prev_ch.is_ascii_alphanumeric() && prev_ch != '_'
            };
            if prev_ok {
                let rest_bytes = rest.as_bytes();
                for k in ASCII_SECRET_KEYS {
                    if rest_bytes.len() >= k.len()
                        && rest_bytes[..k.len()].eq_ignore_ascii_case(k.as_bytes())
                    {
                        let after_k = &rest[k.len()..];
                        let next_ok = after_k
                            .chars()
                            .next()
                            .is_some_and(|c| !c.is_ascii_alphanumeric() && c != '_');
                        if next_ok {
                            matched_key_len = Some(k.len());
                            break;
                        }
                    }
                }
            }
        }

        if let Some(klen) = matched_key_len {
            let after_key = &rest[klen..];
            let trimmed_ws = after_key.trim_start_matches(' ');
            let ws_len = after_key.len() - trimmed_ws.len();
            let sep_len = if trimmed_ws.starts_with(':') || trimmed_ws.starts_with('=') {
                1
            } else if trimmed_ws.starts_with('：') {
                '：'.len_utf8()
            } else if trimmed_ws.starts_with("是") {
                "是".len()
            } else {
                0
            };

            if sep_len > 0 {
                let after_sep = &trimmed_ws[sep_len..];
                let val_ws = after_sep.len() - after_sep.trim_start_matches(' ').len();
                let val_slice = &after_sep[val_ws..];
                let (val_len, quote_char) = if let Some(q) = val_slice.chars().next().filter(|c| *c == '"' || *c == '\'') {
                    let inner = &val_slice[1..];
                    if let Some(end_q) = inner.find(q) {
                        (1 + end_q + 1, Some(q))
                    } else {
                        (0, None)
                    }
                } else {
                    let len = val_slice
                        .char_indices()
                        .take_while(|(_, c)| {
                            !c.is_whitespace() && !matches!(c, ',' | '，' | ';' | '；' | ')' | '）' | '。')
                        })
                        .map(|(i, c)| i + c.len_utf8())
                        .last()
                        .unwrap_or(0);
                    (len, None)
                };

                let raw_val = &val_slice[..val_len];
                let inner_val = if quote_char.is_some() && raw_val.len() >= 2 {
                    &raw_val[1..raw_val.len() - 1]
                } else {
                    raw_val
                };
                if inner_val.len() >= 4
                    && !inner_val.starts_with("[REDACTED")
                    && !inner_val.starts_with('<')
                    && !inner_val.chars().all(|c| c == '*')
                {
                    out.push_str(&rest[..klen + ws_len + sep_len + val_ws]);
                    out.push_str("[REDACTED]");
                    count += 1;
                    idx += klen + ws_len + sep_len + val_ws + val_len;
                    continue;
                }
            }
        }

        let ch = rest.chars().next().unwrap();
        out.push(ch);
        idx += ch.len_utf8();
    }
    (out, count)
}

fn redact_china_id_cards(input: &str) -> (String, usize) {
    let mut out = String::with_capacity(input.len());
    let mut count = 0usize;
    let bytes = input.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        let prev_non_digit = idx == 0 || !bytes[idx - 1].is_ascii_digit();
        if prev_non_digit && idx + 18 <= bytes.len() {
            let next_non_alnum = idx + 18 == bytes.len() || !bytes[idx + 18].is_ascii_alphanumeric();
            if next_non_alnum && is_valid_cn_id(&bytes[idx..idx + 18]) {
                out.push_str("[REDACTED_ID]");
                count += 1;
                idx += 18;
                continue;
            }
        }
        let ch = input[idx..].chars().next().unwrap();
        out.push(ch);
        idx += ch.len_utf8();
    }
    (out, count)
}

fn is_valid_cn_id(s: &[u8]) -> bool {
    if s.len() != 18 {
        return false;
    }
    if !(b'1'..=b'9').contains(&s[0]) {
        return false;
    }
    if !s[1..17].iter().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if !(s[17].is_ascii_digit() || s[17] == b'X' || s[17] == b'x') {
        return false;
    }
    let year_prefix = &s[6..8];
    if year_prefix != b"19" && year_prefix != b"20" {
        return false;
    }
    let month = (s[10] - b'0') * 10 + (s[11] - b'0');
    let day = (s[12] - b'0') * 10 + (s[13] - b'0');
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

fn redact_china_phones(input: &str) -> (String, usize) {
    let mut out = String::with_capacity(input.len());
    let mut count = 0usize;
    let bytes = input.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        let prev_non_digit = idx == 0 || !bytes[idx - 1].is_ascii_digit();
        if prev_non_digit && idx + 11 <= bytes.len() {
            let next_non_digit = idx + 11 == bytes.len() || !bytes[idx + 11].is_ascii_digit();
            let seg = &bytes[idx..idx + 11];
            if next_non_digit
                && seg[0] == b'1'
                && (b'3'..=b'9').contains(&seg[1])
                && seg[2..].iter().all(|b| b.is_ascii_digit())
            {
                out.push_str(std::str::from_utf8(&seg[..3]).unwrap());
                out.push_str("****");
                out.push_str(std::str::from_utf8(&seg[7..]).unwrap());
                count += 1;
                idx += 11;
                continue;
            }
        }
        let ch = input[idx..].chars().next().unwrap();
        out.push(ch);
        idx += ch.len_utf8();
    }
    (out, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secrets_dsn_phones_and_id_cards_safely() {
        let raw = "测试库 mysql://admin:SuperPass99@10.0.0.5:3306/app，\
                   密钥 api_key=sk-1234567890abcdef123456，\
                   主人手机 13812345678，身份证 11010119900101123X，\
                   密码：mySecretPwd!";
        let res = redact_sensitive_text(raw);
        assert!(res.has_hard_secret);
        assert!(!res.text.contains("SuperPass99"));
        assert!(!res.text.contains("sk-1234567890abcdef123456"));
        assert!(!res.text.contains("13812345678"));
        assert!(!res.text.contains("11010119900101123X"));
        assert!(!res.text.contains("mySecretPwd!"));
        assert!(res.text.contains("138****5678"));
        assert!(res.text.contains("[REDACTED_ID]"));
    }

    #[test]
    fn detects_credential_only_lesson_vs_real_workflow() {
        let only_cred = redact_sensitive_text("记住测试库密码是 SuperSecret123");
        assert!(only_cred.has_hard_secret);
        assert!(!has_meaningful_non_secret_content(&only_cred.text));

        let real_rule = redact_sensitive_text("记住以后排查线上超时要先看 nginx 错误日志再检查数据库连接池，不要用 root 密码=abcd1234");
        assert!(real_rule.has_hard_secret);
        assert!(has_meaningful_non_secret_content(&real_rule.text));
    }

    #[test]
    fn filters_trivial_and_failed_tasks() {
        assert!(is_one_off_trivial_task("测试", "在吗", "在的"));
        assert!(is_one_off_trivial_task(
            "查问题",
            "帮我查一下订单接口为什么超时",
            "后台任务执行遇到异常：超时"
        ));
        assert!(!is_one_off_trivial_task(
            "排查退款回调超时",
            "请排查订单退款回调超时的根本原因并整理排查步骤",
            "已完成排查，定位到回调超时是由于下游签名验签慢引起。"
        ));
    }
}
