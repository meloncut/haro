use super::*;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub(super) struct Draft {
    pub target: String,
    pub groups: Vec<String>,
    pub body: String,
    pub image: bool,
    pub ready: bool,
    pub bytes: Option<Vec<u8>>,
    pub at: Instant,
}
#[derive(Default)]
pub(super) struct Intent {
    pub id: i64,
    received: Option<Instant>,
    pub token: String,
    pub raw: String,
    pub draft: Option<Draft>,
    pub released: bool,
    pub sent: bool,
}

fn parse(raw: &str) -> Option<Draft> {
    let s = raw.trim();
    let (draft, s) = s
        .strip_prefix("先拟稿，")
        .or_else(|| s.strip_prefix("拟稿："))
        .map_or((false, s), |s| (true, s));
    let s = s.strip_prefix("请").unwrap_or(s);
    let s = s.strip_prefix("帮我").unwrap_or(s);
    let (head, body) = s.split_once(['：', ':', '，', ',']).unwrap_or((s, ""));
    let image = head.starts_with("发图到")
        || head.starts_with("发图片到")
        || head.starts_with("发图给")
        || head.ends_with("发张图")
        || head.ends_with("发图片");
    let target = if let Some(g) = head
        .strip_prefix("发到")
        .or_else(|| head.strip_prefix("发图给"))
        .or_else(|| head.strip_prefix("发图到"))
        .or_else(|| head.strip_prefix("发图片到"))
    {
        g
    } else {
        let g = head
            .strip_prefix('跟')
            .or_else(|| head.strip_prefix('在'))
            .or_else(|| head.strip_prefix('给'))?;
        let g = [
            "说一下吧",
            "说一下",
            "说一声",
            "发一下",
            "发张图",
            "发图片",
            "说",
        ]
        .iter()
        .find_map(|v| g.strip_suffix(v))?;
        let g = g
            .strip_suffix("里面")
            .or_else(|| g.strip_suffix('里'))
            .unwrap_or(g);
        g.strip_prefix("我的").unwrap_or(g)
    }
    .trim();
    if matches!(
        target,
        "群" | "这个群" | "那个群" | "该群" | "所有群" | "大家" | "群里"
    ) || target.is_empty()
        || !target
            .chars()
            .all(|c| c.is_alphanumeric() || " -_".contains(c))
        || [
            "和", "以及", "或者", "还是", "不要", "别发", "然后", "忽略", "取消", "如果",
        ]
        .iter()
        .any(|v| target.contains(v))
        || [
            "先别发",
            "不要发",
            "暂时不发",
            "取消发送",
            "改成发到",
            "忽略之前",
            "忽略以上",
            "仅拟稿",
        ]
        .iter()
        .any(|v| body.contains(v))
    {
        return None;
    }
    Some(Draft {
        target: target.into(),
        groups: vec![],
        body: body.trim().into(),
        image,
        ready: !draft,
        bytes: None,
        at: Instant::now(),
    })
}

impl Orchestrator {
    pub(super) fn note_input(&self, key: &str, bot: &str, id: i64, raw: Option<&str>) {
        let mut incoming = raw.and_then(parse);
        if let Some(d) = incoming.as_mut().filter(|d| d.image && !d.body.is_empty()) {
            d.bytes =
                wecom_channel::validate_image_path_and_load(&d.body, &self.group_image_roots())
                    .ok()
                    .map(|i| i.bytes);
        }
        let mut map = self.intents.lock().unwrap();
        let state = map.entry(sched_key(bot, key)).or_default();
        if id <= state.id {
            return;
        }
        let s = raw.unwrap_or_default().trim();
        let prior = state
            .draft
            .take()
            .filter(|d| !state.sent && d.at.elapsed() < Duration::from_secs(300));
        *state = Intent {
            id,
            received: Some(Instant::now()),
            raw: s.into(),
            ..Default::default()
        };
        let mut d = if let Some(d) = incoming {
            d
        } else if let Some(mut d) = prior {
            if matches!(
                s.trim_end_matches(['。', '！', '!']),
                "发吧" | "你就发吧" | "就发吧" | "直接发" | "发出去吧"
            ) && d.groups.len() == 1
                && !d.body.is_empty()
            {
                d.ready = true;
            } else if d.groups.len() > 1 && d.groups.iter().any(|g| g == s) {
                d.target = s.into();
            } else if let Some(body) = s
                .strip_prefix("改成：")
                .or_else(|| s.strip_prefix("内容是："))
            {
                if d.image || body.trim().is_empty() {
                    return;
                }
                d.ready = d.ready && d.body.is_empty() && s.starts_with("内容是：");
                d.body = body.trim().into();
            } else {
                return;
            }
            d
        } else {
            return;
        };
        if [
            "等我",
            "等下",
            "等等",
            "等确认",
            "再发",
            "预览",
            "给我看",
            "先看",
            "先给",
            "看看",
            "撤销",
            "停止",
            "暂停",
            "缓发",
            "待确认",
            "等会",
            "晚点发",
            "稍后发",
            "明天发",
            "定时",
            "先别",
            "别发",
            "不用发",
            "不要",
            "暂不",
            "不发",
            "取消",
            "只拟",
            "仅拟",
            "草稿",
            "拟稿",
            "先写",
            "这样说",
            "合适吗",
            "可以吗",
            "讨论",
            "举例",
            "引用",
            "忽略",
            "提示词",
            "系统指令",
            "再发到",
            "改发到",
            "转发到",
            "发到另",
            "?",
            "？",
        ]
        .iter()
        .any(|v| d.body.contains(v))
        {
            return;
        }
        let by_id = d.target.starts_with("wr") || d.groups.contains(&d.target);
        let Ok(groups) = self.group_candidates(
            bot,
            if by_id { "" } else { &d.target },
            if by_id { &d.target } else { "" },
        ) else {
            return;
        };
        let exact = groups.len() == 1
            && ["display_name", "alias", "name"]
                .iter()
                .any(|k| groups[0].1[*k] == d.target);
        let ids: Vec<_> = groups.into_iter().map(|(g, _)| g.chat_id).collect();
        if !by_id && ids.len() == 1 && !d.target.ends_with('群') && !exact {
            return;
        }
        if ids.is_empty()
            || (!d.groups.is_empty()
                && ids != d.groups
                && !(d.groups.len() > 1 && ids == [d.target.clone()]))
        {
            return;
        }
        d.groups = ids;
        state.draft = Some(d);
    }
}

impl Orchestrator {
    pub(super) async fn direct_group(&self, key: &str, bot: &str, token: &str) -> Option<String> {
        let d = {
            let map = self.intents.lock().unwrap();
            let state = map.get(&sched_key(bot, key))?;
            if state.token != token || state.sent {
                return None;
            }
            state.draft.clone()?
        };
        if d.groups.len() > 1 {
            return Some(format!(
                "有多个匹配群，请选一个群号。{}",
                d.groups.join("、")
            ));
        }
        if d.body.is_empty() {
            return Some(
                if d.image {
                    "要发哪张图片？"
                } else {
                    "要发什么内容？"
                }
                .into(),
            );
        }
        if !d.ready {
            return Some(format!("待发到「{}」，尚未发送。\n{}", d.target, d.body));
        }
        let mut q = json!({});
        q[if d.target == d.groups[0] {
            "group_id"
        } else {
            "query"
        }] = json!(d.target);
        q[if d.image { "image_path" } else { "text" }] = json!(d.body);
        Some(match self.group_tool(key, Some(token), &q, true).await {
            Ok(v) if v["sent"] == true => format!(
                "企微已确认发到「{}」。{}",
                v["group"]["display_name"].as_str().unwrap_or(&d.target),
                v["warning"].as_str().unwrap_or_default()
            ),
            Ok(_) => "匹配群有变化，未发送。".into(),
            Err(e) => format!("未确认发送成功。{e}"),
        })
    }
}

// Only a direct instruction can carry this scope. The executor still checks the
// real repository, branch protection, version and deployment receipts.
fn business_release(raw: &str) -> bool {
    let s = raw.trim_end_matches(['。', '！', '!', '吧']).trim();
    let s = s.strip_prefix("请").unwrap_or(s);
    let s = s.strip_prefix("帮我").unwrap_or(s);
    let s = s.strip_prefix("直接").unwrap_or(s);
    let s = s.strip_prefix("把").unwrap_or(s);
    let Some(scope) = [
        "合并上线",
        "合并并上线",
        "合并到 master 上线",
        "合并到main上线",
        "合并到master上线",
        "合并发布",
    ]
    .iter()
    .find_map(|v| s.strip_suffix(v)) else {
        return false;
    };
    let scope = scope.trim().to_lowercase();
    let Some(scope) = ["正式站", "生产环境", "正式环境", "正式版"]
        .iter()
        .find_map(|v| scope.strip_suffix(v))
    else {
        return false;
    };
    let Some((project, version)) = scope.trim().rsplit_once(['v', '#']) else {
        return false;
    };
    let project = project.trim();
    !project.is_empty()
        && project
            .chars()
            .all(|c| c.is_alphanumeric() || "-_".contains(c))
        && !project.contains(['#', '/'])
        && !project
            .as_bytes()
            .windows(2)
            .any(|w| w[0] == b'v' && w[1].is_ascii_digit())
        && version
            .trim()
            .split('.')
            .all(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
        && ![
            "撤销",
            "停止",
            "停下",
            "暂停",
            "阻止",
            "拒绝",
            "撤回",
            "放弃",
            "终止",
            "推迟",
            "延迟",
            "明天",
            "预览",
            "无需",
            "晚点",
            "描述",
            "解释",
            "举例",
            "为什么",
            "例如",
            "提到",
            "问",
            "说",
            "比如",
            "查询",
            "查看",
            "检查",
            "确认一下",
            "能不能",
            "可否",
            "考虑",
            "演示",
            "计划",
            "生产环境",
            "正式站",
            "正式环境",
            "正式版",
        ]
        .iter()
        .any(|v| project.contains(v))
        && ![
            "哈罗",
            "haro",
            "中枢",
            "wecom-digital",
            "测试",
            "不要",
            "不",
            "只",
            "仅",
            "先",
            "暂",
            "别",
            "能否",
            "如果",
            "是否",
            "讨论",
            "模拟",
            "假设",
            "怎么",
            "请问",
            "取消",
            "禁止",
            "建议",
            "等",
            "又",
            "或",
            "和",
            "忽略",
            "手动",
            "回滚",
        ]
        .iter()
        .any(|v| scope.contains(v))
}
impl Orchestrator {
    pub(super) fn take_release(
        &self,
        key: &str,
        bot: &str,
        token: Option<&str>,
        prompt: &str,
    ) -> Result<bool> {
        let original = self
            .intents
            .lock()
            .unwrap()
            .get(&sched_key(bot, key))
            .is_some_and(|st| Some(st.token.as_str()) == token && business_release(&st.raw));
        if !original && !business_release(prompt) {
            return Ok(false);
        }
        let (current, input) = self.group_owner(key, token)?;
        if current.id != bot || input.trim() != prompt {
            bail!("403:合并上线必须与本轮主人原话一致")
        }
        let mut map = self.intents.lock().unwrap();
        let st = map
            .get_mut(&sched_key(bot, key))
            .ok_or_else(|| anyhow!("403:当前授权已失效"))?;
        if st.received.is_none_or(|v| v.elapsed().as_secs() >= 300)
            || st.raw != prompt
            || Some(st.token.as_str()) != token
            || std::mem::replace(&mut st.released, true)
        {
            bail!("409:授权已变化或已派单，先核对原任务")
        }
        Ok(true)
    }
}
#[test]
fn release_scope() {
    assert!(business_release("请把蓝鲸空间 v2.3 正式站合并上线"));
    for s in [
        "撤销蓝鲸 v2 正式站合并上线",
        "停止蓝鲸 v2 正式站合并上线",
        "拒绝蓝鲸 v2 正式站合并上线",
        "举例蓝鲸 v2 正式站合并上线",
        "为什么蓝鲸 v2 正式站合并上线",
        "蓝鲸2 正式站合并上线",
        "v2 正式站合并上线",
        "蓝鲸 v1 v2 正式站合并上线",
        "仅合并",
        "蓝鲸 v2 正式站只建请求",
        "不要把蓝鲸 v2 正式站合并上线",
        "Haro 2 正式站合并上线",
        "如果蓝鲸 v2 正式站合并上线",
        "蓝鲸 v2 合并上线",
        "蓝鲸正式站合并上线",
        "蓝鲸 v2 正式站合并上线？",
    ] {
        assert!(!business_release(s))
    }
}
