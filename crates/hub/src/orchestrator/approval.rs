//! Only the live adapter or the authenticated desktop can open a review.
//! A model turn never receives a decision capability.
use super::*;
use chrono::Utc;
use wecom_core::{Approval, ChannelKind, SUPER_ADMIN_GROUP_ID};

const REVIEW_MS: i64 = 300_000;
const MESSAGE_MS: i64 = 90_000;

#[derive(Clone)]
pub(super) struct Review {
    ap: Approval,
    task: Task,
    code: String,
    shown: i64,
    request: i64,
}

impl Review {
    fn label(&self) -> String {
        format!(
            "{} {} · {} · {}",
            self.task.short_ref(),
            self.task.title,
            approval_action_zh(&self.ap.action_type),
            self.ap.approval_id
        )
    }

    fn scope(&self) -> String {
        format!("{}\n本单范围：{}", self.label(), self.ap.summary)
    }

    fn detail(&self) -> String {
        let warning = self
            .check_scope()
            .err()
            .map(|e| format!("\n不可批准：{e}"))
            .unwrap_or_default();
        format!(
            "{}\n批准只排队执行本单动作，可能产生实际变更。驳回不执行，最后一单驳回后取消任务。其他动作须另批。{warning}",
            self.scope()
        )
    }

    fn check_scope(&self) -> Result<()> {
        let action = approval_action_zh(&self.ap.action_type);
        let summary = self.ap.summary.trim();
        let text = summary.to_lowercase();
        let field = |name: &str| -> Result<&str> {
            let mut values = summary
                .lines()
                .filter_map(|l| l.trim().split_once(['：', ':']))
                .filter(|(k, _)| k.trim().eq_ignore_ascii_case(name))
                .map(|(_, v)| v.trim());
            let value = values.next().unwrap_or_default();
            if value.is_empty()
                || values.next().is_some()
                || [
                    "...",
                    "同上",
                    "见上",
                    "待补",
                    "未知",
                    "略",
                    "无",
                    "看情况",
                    "x",
                    "待核实",
                    "这个版本",
                    "这个",
                    "全部",
                ]
                .contains(&value)
            {
                bail!("请逐行写明唯一的「{name}：具体内容」，核对后重新申请")
            }
            Ok(value)
        };
        let merge = action == "合并主干分支";
        if !matches!(
            action.as_str(),
            "合并主干分支"
                | "生产环境发布"
                | "推送远端分支"
                | "数据库写入变更"
                | "删除或清理操作"
                | "重启服务"
        ) || summary.chars().count() < 5
            || self.task.prompt.trim().is_empty()
            || [
                "待定",
                "待确认",
                "范围不明",
                "按之前",
                "全部批准",
                "所有操作",
                "顺便",
                "然后",
                "并且",
                "一并",
            ]
            .iter()
            .any(|s| text.contains(s))
            || (!merge
                && ["合并", "合入", "归并", "merge", "cherry-pick", "rebase"]
                    .iter()
                    .any(|s| text.split_whitespace().collect::<String>().contains(s)))
            || ["&&", "||", ";", "；", "`", "$("]
                .iter()
                .any(|s| text.contains(s))
        {
            bail!("请拆成单一操作并写明具体目标、范围和后果后重提");
        }
        if merge {
            let fields = [
                "仓库",
                "源分支",
                "目标分支",
                "合并请求",
                "合并方式",
                "领先",
                "落后",
                "提交列表",
                "文件列表",
                "差异统计",
                "测试",
                "ci",
                "触发部署",
                "回滚",
            ];
            if summary.lines().filter(|l| !l.trim().is_empty()).count() != fields.len() {
                bail!("仅接受逐行列明的完整合并清单，每项一行，其他动作另行申请")
            }
            for field_name in fields {
                let v = field(field_name)?;
                match field_name {
                    "领先" | "落后" => {
                        if v.parse::<usize>().is_err() {
                            bail!("领先和落后须写提交数")
                        }
                    }
                    "测试" | "ci" => {
                        if !["通过", "全部通过", "成功", "不适用"]
                            .iter()
                            .any(|p| v == *p || v.starts_with(&format!("{p}（")))
                            || v.contains("失败")
                        {
                            bail!("测试或 CI 结果未通过或不明确")
                        }
                    }
                    "提交列表" => {
                        let commits: HashSet<_> = v
                            .split([',', '，', '、', '|'])
                            .filter_map(|item| item.split_whitespace().next())
                            .filter(|sha| {
                                (7..=40).contains(&sha.len())
                                    && sha.bytes().all(|b| b.is_ascii_hexdigit())
                            })
                            .map(str::to_lowercase)
                            .collect();
                        if commits.is_empty() || Some(commits.len()) != field("领先")?.parse().ok()
                        {
                            bail!("请按领先数完整列出不同提交号，用逗号分隔")
                        }
                    }
                    "触发部署" => {
                        if !["是", "否", "会", "不会"].contains(&v) {
                            bail!("请明确是否触发部署")
                        }
                    }
                    _ => {}
                }
            }
            if field("源分支")? == field("目标分支")?
                || field("领先")? == "0"
                || [
                    "发布",
                    "上线",
                    "写库",
                    "推送",
                    "重启",
                    "部署到",
                    "执行部署",
                    "并部署",
                    "再部署",
                    "git push",
                    "本次要求：",
                    "额外操作",
                ]
                .iter()
                .any(|s| text.contains(s))
            {
                bail!("请仅申请本次合并并列清变更")
            }
        } else {
            if summary.lines().filter(|l| !l.trim().is_empty()).count() != 3 {
                bail!("需逐行列明目标、操作、后果，其他动作另行申请")
            }
            let target = field("目标")?;
            let operation = field("操作")?;
            let impact = field("后果")?;
            if target.chars().count() < 2
                || operation.chars().count() < 2
                || impact.chars().count() < 2
                || [
                    "该版本",
                    "这个",
                    "相关",
                    "上述",
                    "之前",
                    "所有",
                    "等项目",
                    "或",
                    "、",
                ]
                .iter()
                .any(|v| target.contains(v))
            {
                bail!("操作范围不清，请写明唯一目标与实际后果")
            }
            let actions = [
                ("生产环境发布", &["发布", "部署", "上线"][..]),
                ("推送远端分支", &["推送", "git push"]),
                (
                    "数据库写入变更",
                    &["写库", "写入", "改库", "update ", "insert ", "delete "],
                ),
                ("删除或清理操作", &["删除", "清理"]),
                ("重启服务", &["重启"]),
            ];
            for (kind, verbs) in actions {
                if (action == kind && !verbs.iter().any(|v| operation.to_lowercase().contains(v)))
                    || (action != kind && verbs.iter().any(|v| text.contains(v)))
                {
                    bail!("操作不明确或涉及多项变更，请写明单个动作及目标后重提");
                }
            }
        }
        Ok(())
    }
}

enum Command<'a> {
    List,
    View(&'a str),
    Decide(bool, &'a str),
    Unclear,
}

fn is_code(term: &str) -> bool {
    term.len() == 10 && term.bytes().all(|c| c.is_ascii_hexdigit())
}
fn natural_consent(s: &str) -> bool {
    matches!(
        s.trim().trim_end_matches(['。', '！', '!']),
        "直接做" | "你来处理" | "直接做吧" | "你来处理吧"
    )
}
pub(super) fn is_decision(s: &str) -> bool {
    natural_consent(s) || matches!(command(s), Some(Command::Decide(..) | Command::Unclear))
}
pub(super) fn history_text(s: &str) -> String {
    if let Some(Command::Decide(_, key)) = command(s)
        && is_code(key)
    {
        return s.replace(key, "[单次码已隐藏]");
    }
    s.to_owned()
}

fn command(raw: &str) -> Option<Command<'_>> {
    let t = raw.trim().trim_end_matches(['。', '！', '!']).trim();
    if matches!(
        t,
        "待审批"
            | "查看待审批"
            | "有哪些待审批"
            | "有哪些待审批？"
            | "查看审批单"
            | "审批列表"
            | "待审批列表"
            | "查看待办"
            | "审批"
    ) {
        return Some(Command::List);
    }
    if t.starts_with("审批#") || t.starts_with("审批＃") {
        return Some(Command::View(&t["审批".len()..]));
    }
    for prefix in [
        "查看审批单",
        "查看审批",
        "看看审批",
        "审批详情",
        "查看待审批",
        "查审批",
        "审批 ",
    ] {
        if let Some(r) = t.strip_prefix(prefix) {
            return Some(Command::View(r.trim()));
        }
    }
    if let Some(r) = t
        .strip_prefix("查看")
        .or_else(|| t.strip_prefix("看看"))
        .and_then(|s| {
            s.strip_suffix("的审批单")
                .or_else(|| s.strip_suffix("审批详情"))
                .or_else(|| s.strip_suffix("这张单"))
        })
    {
        return Some(Command::View(r.trim()));
    }
    let t = t.strip_prefix("请").unwrap_or(t).trim();
    let t = [
        "，让它继续跑",
        "，继续执行",
        "，继续跑",
        ",让它继续跑",
        "，让任务继续执行",
    ]
    .iter()
    .find_map(|s| t.strip_suffix(s))
    .unwrap_or(t);
    let t = t.strip_prefix("帮我").unwrap_or(t).trim();
    for (verb, yes) in [
        ("审批通过", true),
        ("同意执行", true),
        ("批准", true),
        ("通过", true),
        ("驳回", false),
        ("拒绝", false),
    ] {
        let target = if let Some(s) = t.strip_prefix(verb) {
            Some(s)
        } else {
            t.strip_suffix(verb)
                .map(|s| s.strip_prefix("把").unwrap_or(s))
        };
        if let Some(s) = target {
            if verb == "拒绝" && !s.contains("单") && !s.trim().starts_with('#') {
                continue;
            }
            if matches!(verb, "通过" | "批准") && s.trim_start().starts_with("审批") {
                return Some(Command::Unclear);
            }
            let key = s.trim();
            let key = [
                "这张审批单",
                "的审批单",
                "这张单",
                "这个审批",
                "这一单",
                "这单",
            ]
            .iter()
            .find_map(|v| key.strip_suffix(v))
            .unwrap_or(key)
            .trim();
            if key.is_empty() && !matches!(t, "批准" | "驳回" | "审批通过") && s.is_empty()
            {
                continue;
            }
            if key.contains([
                '？', '?', '“', '”', '"', '「', '」', '\n', '，', ',', '。', '！', '、', '：',
            ]) || [
                "不",
                "别",
                "没",
                "示例",
                "举例",
                "例如",
                "比如",
                "如果",
                "是否",
                "可以",
                "吗",
                "呢",
                "不要",
                "撤销",
                "假如",
                "引用",
                "转发",
                "说",
                "先",
                "怎么",
                "请问",
                "能否",
                "会",
                "例子",
                "假设",
                "假定",
                "举个",
                "测试一下",
                "假装",
                "转述",
                "要是",
                "能不能",
                "询问",
                "是否",
                "为何",
                "为什么",
                "演示",
                "历史",
                "原话",
                "如下",
                "还",
                "建议",
                "暂",
                "让",
                "都",
                "全部",
                "或者",
            ]
            .iter()
            .any(|v| key.contains(v))
            {
                return Some(Command::Unclear);
            }
            if verb == "通过" && !s.contains("单") && !key.starts_with('#') {
                continue;
            }
            return Some(Command::Decide(yes, key));
        }
    }
    if ["审批通过", "批准", "驳回", "待审批", "审批单"]
        .iter()
        .any(|s| t.contains(s))
    {
        Some(Command::Unclear)
    } else {
        None
    }
}

impl Orchestrator {
    fn review_for(&self, ap: Approval) -> Option<Review> {
        let task = self.store.get_task(&ap.task_id)?;
        Some(Review {
            task,
            ap,
            code: Uuid::new_v4().simple().to_string()[..10].to_owned(),
            request: 0,
            shown: Utc::now().timestamp_millis(),
        })
    }

    fn candidates(&self, bot: &BotProfile, term: &str) -> Vec<Review> {
        self.store
            .list_approvals(Some("pending"))
            .into_iter()
            .filter(|a| self.store.approval_bot(a).as_deref() == Some(&bot.id))
            .filter_map(|a| self.review_for(a))
            .filter(|r| {
                term.is_empty()
                    || term == r.ap.approval_id
                    || term.replace('＃', "#") == r.task.short_ref()
                    || (term.chars().count() >= 2
                        && !term.starts_with(['#', '＃'])
                        && !term.starts_with("AP-")
                        && r.task.title.contains(term))
            })
            .collect()
    }

    fn remember(&self, key: String, mut review: Review) {
        let now = Utc::now().timestamp_millis();
        let mut map = self.reviews.lock().unwrap();
        map.retain(|_, r| now - r.shown <= REVIEW_MS);
        review.shown = now;
        map.insert(key, review);
    }

    pub fn desktop_review(&self, id: &str) -> Result<Value> {
        let review = self
            .store
            .get_approval(id)
            .filter(|a| a.status == "pending")
            .and_then(|a| self.review_for(a))
            .ok_or_else(|| anyhow!("409:单据已处理或任务不存在"))?;
        let result = json!({"detail":review.detail(),"code":review.code});
        self.remember(format!("desktop:{id}"), review);
        Ok(result)
    }

    pub async fn desktop_decide(&self, id: &str, code: &str, approve: bool) -> Result<Value> {
        let review = self
            .reviews
            .lock()
            .unwrap()
            .remove(&format!("desktop:{id}"))
            .filter(|r| r.code == code)
            .ok_or_else(|| anyhow!("409:请重新打开审批详情核对"))?;
        self.settle(review, approve, "owner_app", None).await
    }

    async fn settle(
        &self,
        r: Review,
        approve: bool,
        actor: &str,
        source: Option<&str>,
    ) -> Result<Value> {
        let id = &r.task.task_id;
        {
            let _guard = self.workers.self_iter_guard();
            if !(0..=REVIEW_MS).contains(&(Utc::now().timestamp_millis() - r.shown)) {
                bail!("409:详情已过期，请重新查看")
            }
            if self.workers.active_task_ids().contains(id)
                || self.workers.queued_task_ids().contains(id)
            {
                bail!("409:原任务尚未退出，暂不能审批");
            }
            if approve {
                if self.store.is_kill_switch_enabled() {
                    bail!("403:全局急停中，未批准")
                }
                if self
                    .workers
                    .is_self_iteration_workspace(&r.task.workspace_path)
                    && let Some(conflict) = self.workers.find_active_self_iteration_task(Some(id))
                {
                    bail!(
                        "409:{}",
                        WorkerPool::format_self_iteration_conflict(&conflict, TrustTier::Owner)
                    )
                }
                r.check_scope().map_err(|e| anyhow!("409:{e}"))?;
            }
            self.store
                .settle_approval(&r.ap, &r.task, actor, approve, &r.scope())?;
        }
        if let Some(t) = self.store.get_task(id) {
            self.bus.publish("task_updated", &t)
        }
        if approve {
            self.workers.start_task(id.clone(), self.settings());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let ap = self
            .store
            .get_approval(&r.ap.approval_id)
            .ok_or_else(|| anyhow!("已提交，无法回读审批，请勿重复执行"))?;
        let task = self
            .store
            .get_task(id)
            .ok_or_else(|| anyhow!("已提交，无法回读任务，请勿重复执行"))?;
        self.bus.publish("approval_updated", &ap);
        let state = match task.status.as_str() {
            "queued" => "已排队，尚未运行",
            "running" if !self.store.approval_ready(&ap.approval_id) => "启动中，尚未确认运行",
            "running" => "运行中",
            "done" => "任务已结束，请核对执行结果",
            "failed" if !self.store.approval_ready(&ap.approval_id) => {
                "启动失败，未收到执行器就绪确认，请核实现场"
            }
            "failed" => "执行失败，请核实现场后重新申请",
            "cancelled" => "已取消",
            "waiting_approval" => "仍有待办",
            _ => "请查看任务状态",
        };
        let text = format!(
            "【审批{}】{} {} · {}。任务{}",
            if ap.status == "approved" {
                "已通过"
            } else {
                "已驳回"
            },
            task.short_ref(),
            task.title,
            approval_action_zh(&ap.action_type),
            state
        );
        let settings = self.settings();
        let bot_id = self.store.approval_bot(&ap);
        let failures = if let Some(bot) = settings
            .bots
            .iter()
            .find(|b| Some(&b.id) == bot_id.as_ref())
        {
            self.send_owners(bot, &text, source).await
        } else {
            0
        };
        let message = if failures > 0 {
            format!("{text}（另有渠道未送达，请在该端查询。）")
        } else {
            text
        };
        Ok(json!({"approval":ap,"task":task,"message":message}))
    }

    pub(super) async fn sync_approval_completion(&self, task: &Task, ap: &Approval) {
        let settings = self.settings();
        let origin = self.store.approval_bot(ap);
        if let Some(bot) = settings
            .bots
            .iter()
            .find(|b| Some(&b.id) == origin.as_ref())
        {
            let status = if task.status == "failed" {
                if self.store.approval_ready(&ap.approval_id) {
                    "执行失败，请先核对现场，不会自动重试"
                } else {
                    "启动失败，未收到就绪确认，请先核对现场，不会自动重试"
                }
            } else {
                "执行器已结束，请核对任务结果"
            };
            self.send_owners(
                bot,
                &format!(
                    "【审批后续】{} {} · {} · {status}",
                    task.short_ref(),
                    task.title,
                    ap.approval_id
                ),
                None,
            )
            .await;
        }
    }

    pub(super) async fn notify_approval(&self, bot: &BotProfile, text: &str) {
        self.send_owners(bot, text, None).await;
    }

    async fn send_owners(&self, bot: &BotProfile, text: &str, source: Option<&str>) -> usize {
        let mut failures = 0;
        for channel in &bot.channels {
            for window in &channel.window_configs {
                let Some(uid) = window.session_key.strip_prefix("dm:") else {
                    continue;
                };
                if (channel.channel == ChannelKind::Telegram) != uid.starts_with("tg_")
                    || (channel.channel == ChannelKind::Kook) != uid.starts_with("kook_")
                {
                    continue;
                }
                if window.permission_group_id.as_deref() != Some(SUPER_ADMIN_GROUP_ID)
                    || !bot.is_owner(uid)
                    || uid.starts_with("sim_")
                    || source == Some(channel.id.as_str())
                {
                    continue;
                }
                if let Ok(sess) = self.store.ensure_session(
                    &window.session_key,
                    ChatType::Dm,
                    uid,
                    "主人",
                    TrustTier::Owner,
                ) {
                    self.emit_proactive_reply_with_mode(bot, &sess, text, false)
                        .await;
                }
                if channel.enabled
                    && bot.enabled
                    && matches!(
                        channel.channel,
                        ChannelKind::WeCom | ChannelKind::Telegram | ChannelKind::Kook
                    )
                {
                    if let Some(ch) =
                        self.channels
                            .exact_adapter(&bot.id, &channel.id, channel.channel)
                    {
                        if ch.send_proactive_checked(uid, text).await.is_err() {
                            failures += 1
                        }
                    } else {
                        failures += 1
                    }
                }
            }
        }
        failures
    }

    pub(super) async fn handle_approval(
        &self,
        msg: &InboundMessage,
        session: &Session,
        incoming_id: i64,
    ) -> Option<Value> {
        let natural = natural_consent(&msg.content);
        let cmd = if natural {
            let key = format!(
                "{:?}",
                (
                    msg.bot_id.as_ref()?,
                    msg.channel_id.as_ref()?,
                    &session.session_key
                )
            );
            if !self.reviews.lock().unwrap().contains_key(&key) {
                return None;
            }
            Command::Decide(true, "")
        } else {
            command(&msg.content)?
        };
        let sk = &session.session_key;
        let denied = || Some(json!({"status":"approval_denied","session_key":sk}));
        if msg.chat_type != ChatType::Dm
            || msg.chat_id != msg.sender_id
            || msg.chat_id.starts_with("sim_")
            || (msg.channel == "telegram") != msg.chat_id.starts_with("tg_")
            || (msg.channel == "kook") != msg.chat_id.starts_with("kook_")
            || msg.explicit_trust_tier.is_some()
            || !matches!(msg.channel.as_str(), "wecom" | "telegram" | "kook")
        {
            return denied();
        }
        let settings = self.settings();
        let Some(bot) = settings.bots.iter().find(|b| {
            b.enabled && Some(&b.id) == msg.bot_id.as_ref() && b.is_owner(&msg.sender_id)
        }) else {
            return denied();
        };
        let Some(channel) = bot.channels.iter().find(|ch| {
            ch.enabled
                && Some(&ch.id) == msg.channel_id.as_ref()
                && ch.channel.as_str() == msg.channel
                && ch.window_configs.iter().any(|w| {
                    w.session_key == *sk
                        && w.permission_group_id.as_deref() == Some(SUPER_ADMIN_GROUP_ID)
                })
        }) else {
            return denied();
        };
        let Some(adapter) = self
            .channels
            .exact_adapter(&bot.id, &channel.id, channel.channel)
        else {
            return denied();
        };
        let key = format!("{:?}", (&bot.id, &channel.id, sk));
        let prev = self.reviews.lock().unwrap().remove(&key);
        let now = Utc::now().timestamp_millis();
        let Some(sent) = msg.direct_sent_ms.filter(|s| {
            (*s == 0 && channel.channel == ChannelKind::WeCom)
                || (0..=MESSAGE_MS).contains(&(now.saturating_sub(*s)))
        }) else {
            return denied();
        };
        let mut bind = None;
        let text = match cmd {
            Command::Unclear => "未操作。请发「待审批」或「审批 #任务号」核对具体单据。".into(),
            Command::List => list(&self.candidates(bot, "")),
            Command::View(term) => {
                let mut hits = self.candidates(bot, term);
                if hits.len() == 1 {
                    let mut review = hits.pop().unwrap();
                    review.request = incoming_id;
                    let detail = review.detail();
                    if detail.len() > 3200 {
                        "详情较长，请在桌面「任务与审批」查看完整范围，私聊未授权。".into()
                    } else {
                        let help = if review.check_scope().is_err() {
                            format!("\n5分钟内可回复：驳回 {}", review.code)
                        } else {
                            format!(
                                "\n核对后5分钟内可说“直接做”“你来处理”或按标题、任务号明确决定。若渠道无时间戳或同秒回复，请复制一行\n批准 {}\n驳回 {}",
                                review.code, review.code
                            )
                        };
                        bind = Some(review);
                        detail + &help
                    }
                } else if hits.is_empty() && term.starts_with('#') {
                    self.store
                        .resolve_task_ref(term)
                        .map(|t| {
                            let last = self.store.latest_approval(&t.task_id);
                            if !last.as_ref().is_some_and(|a| {
                                self.store.approval_bot(a).as_deref() == Some(&bot.id)
                            }) {
                                return list(&hits);
                            }
                            let state = match last.as_ref().map(|a| a.status.as_str()) {
                                Some("approved") => "已批准",
                                Some("rejected") => "已驳回",
                                _ => "没有待审批单",
                            };
                            format!(
                                "{} {} · {} · {}",
                                t.short_ref(),
                                t.title,
                                state,
                                task_status_zh(&t.status)
                            )
                        })
                        .unwrap_or_else(|| list(&hits))
                } else {
                    list(&hits)
                }
            }
            Command::Decide(yes, term) => {
                let hits = self.candidates(bot, term);
                let matches = prev.filter(|r| {
                    let history = self.store.recent_messages_for_bot(&bot.id, false, sk, 3);
                    if !matches!(history.as_slice(), [request,reply,current]
                        if request.id == r.request && reply.direction == "out"
                        && reply.content.starts_with("【主人审批】") && current.id == incoming_id)
                    {
                        return false;
                    }
                    let by_code = term == r.code;
                    let target = term.is_empty()
                        || (hits.len() == 1 && hits[0].ap.approval_id == r.ap.approval_id);
                    (0..=REVIEW_MS).contains(&(now - r.shown))
                        && (by_code || !is_code(term) && target && sent > r.shown)
                });
                if let Some(r) = matches {
                    let actor = format!(
                        "{}:{}:{}:{}:{}",
                        msg.channel, bot.id, channel.id, sk, msg.msg_uid
                    );
                    match self.settle(r, yes, &actor, Some(&channel.id)).await {
                        Ok(v) => v["message"].as_str().unwrap_or_default().to_string(),
                        Err(e) => format!("处理未确认：{e}。请重新查看审批状态。"),
                    }
                } else {
                    format!(
                        "未操作。请先查看唯一的最新详情，再回复单次确认码或明确决定。\n{}",
                        list(&hits)
                    )
                }
            }
        };
        let delivered = adapter
            .send_proactive_checked(&msg.chat_id, &text)
            .await
            .is_ok();
        let archived = bind
            .as_ref()
            .map(|r| text.replace(&r.code, "[单次码已隐藏]"))
            .unwrap_or(text);
        let visible = if delivered {
            format!("【主人审批】{archived}")
        } else {
            format!("【主人审批】私聊回复未送达：{archived}")
        };
        self.emit_proactive_reply_with_mode(bot, session, &visible, false)
            .await;
        if delivered && let Some(r) = bind {
            self.remember(key, r)
        }
        Some(json!({"status":"approval_handled","delivered":delivered,"session_key":sk}))
    }
}

fn list(hits: &[Review]) -> String {
    if hits.is_empty() {
        return "没有匹配的待审批单。发「待审批」查看列表。".into();
    }
    let mut text = format!(
        "共 {} 张待审批。发「审批 #任务号」看详情，同任务多单请用「审批 AP-单号」。",
        hits.len()
    );
    for r in hits.iter().take(20) {
        text.push_str(&format!("\n{}", r.label()))
    }
    text
}

#[cfg(test)]
mod tests;
