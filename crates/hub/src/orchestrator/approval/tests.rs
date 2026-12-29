use super::*;
use haro_channels::{ChannelAdapter, InboundCallback, channel_runtime_key};
use haro_core::HarnessInfo;
use haro_harness::{Harness, TurnResult};

const MERGE: &str = "仓库：test/sample
源分支：feature/mock
目标分支：main
合并请求：!7
合并方式：快进
领先：1
落后：0
提交列表：abc1234 模拟变更
文件列表：docs/demo.md
差异统计：+1 -0
测试：通过
CI：通过
触发部署：否
回滚：还原 abc1234";
const RELEASE: &str = "目标：模拟站 v1\n操作：发布模拟站 v1\n后果：替换旧版本";

struct Endpoint(ChannelKind, Mutex<Vec<String>>, AtomicBool);
#[async_trait::async_trait]
impl ChannelAdapter for Endpoint {
    fn kind(&self) -> ChannelKind {
        self.0
    }
    fn is_online(&self) -> bool {
        true
    }
    async fn start_bot(&self, _: BotProfile, _: InboundCallback) -> Result<()> {
        unreachable!()
    }
    async fn stop(&self) {}
    async fn send_reply(&self, _: &str, _: ChatType, _: &str, _: &str) -> bool {
        false
    }
    async fn send_proactive_checked(&self, _: &str, text: &str) -> Result<()> {
        if self.2.load(Ordering::SeqCst) {
            bail!("模拟未送达")
        }
        self.1.lock().unwrap().push(text.into());
        Ok(())
    }
}
impl Endpoint {
    fn last(&self) -> String {
        self.1.lock().unwrap().last().cloned().unwrap_or_default()
    }
}

#[derive(Default)]
struct Engine(Mutex<Vec<TurnRequest>>, AtomicBool, AtomicBool, AtomicBool, tokio::sync::Notify);
#[async_trait::async_trait]
impl Harness for Engine {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Antigravity
    }
    async fn probe(&self) -> HarnessInfo {
        unreachable!()
    }
    async fn run_turn(&self, req: TurnRequest, hooks: TurnHooks) -> Result<TurnResult> {
        let sid = req
            .existing_session_id
            .clone()
            .unwrap_or_else(|| "mock:ready".into());
        if matches!(req.role, TurnRole::Orchestrator) {
            assert!(
                self.2.load(Ordering::SeqCst)
                    || req.prompt.contains("本轮仅负责汇总播报本次结单结果")
            );
            return Ok(TurnResult {
                session_id: sid,
                reply_text: "模拟结单".into(),
                steps: 1,
            });
        }
        self.0.lock().unwrap().push(req);
        if self.1.load(Ordering::SeqCst) {
            bail!("模拟启动失败")
        }
        if let Some(ready) = hooks.on_session_ready {
            ready(sid.clone())
        }
        if self.3.load(Ordering::SeqCst) {
            self.4.notified().await;
        } else {
            tokio::time::sleep(Duration::from_millis(450)).await;
        }
        Ok(TurnResult {
            session_id: sid,
            reply_text: "模拟完成".into(),
            steps: 1,
        })
    }
}

struct Lab {
    o: Orchestrator,
    bot: BotProfile,
    wx: Arc<Endpoint>,
    tg: Arc<Endpoint>,
    engine: Arc<Engine>,
    tmp: PathBuf,
}
impl Lab {
    fn new() -> Self {
        let engine = Arc::new(Engine::default());
        let (o, store, _, _, tmp) = crate::tests::test_orchestrator_with_harnesses(
            Arc::new(crate::HeuristicOnlyDistiller),
            vec![engine.clone()],
        );
        let mut cfg = o.settings();
        let b = &mut cfg.bots[0];
        b.enabled = true;
        b.channels[0].enabled = true;
        let mut tg = b.channels[0].clone();
        tg.id = "test-tg".into();
        tg.channel = ChannelKind::Telegram;
        tg.window_configs[0].session_key = "dm:tg_42".into();
        b.channels.push(tg);
        b.sync_legacy_fields_from_channels();
        let bot = b.clone();
        store.save_settings(&cfg).unwrap();
        let mock = |i: usize| {
            let ch = &bot.channels[i];
            let e = Arc::new(Endpoint(ch.channel, Default::default(), Default::default()));
            o.channels.register_channel_adapter(
                &channel_runtime_key(&bot.id, &ch.id),
                None,
                e.clone(),
            );
            e
        };
        Self {
            wx: mock(0),
            tg: mock(1),
            bot,
            engine,
            o,
            tmp,
        }
    }

    fn msg(&self, i: usize, text: &str) -> InboundMessage {
        let ch = &self.bot.channels[i];
        let uid = if i == 0 { "mafty" } else { "tg_42" };
        InboundMessage {
            msg_uid: Uuid::new_v4().to_string(),
            channel: ch.channel.as_str().into(),
            bot_id: Some(self.bot.id.clone()),
            channel_id: Some(ch.id.clone()),
            chat_type: ChatType::Dm,
            chat_id: uid.into(),
            sender_id: uid.into(),
            sender_name: "主人".into(),
            content: text.into(),
            is_mentioned: true,
            explicit_trust_tier: None,
            chat_display_name: None,
            images: vec![],
            attachments: vec![],
            quote: None,
            direct_sent_ms: Some(Utc::now().timestamp_millis()),
        }
    }
    async fn say(&self, i: usize, text: &str) {
        tokio::time::sleep(Duration::from_millis(3)).await;
        let res = self.o.ingest(self.msg(i, text), true).await;
        assert_eq!(res["status"], "approval_handled", "{text} {res}");
    }
    fn seed(&self, id: &str, title: &str, action: &str, scope: &str) {
        let s = &self.o.store;
        s.create_task(
            id,
            title,
            "原上下文，不得直接重跑",
            "owner_only",
            HarnessKind::Antigravity,
            self.tmp.to_str().unwrap(),
            "dm:mafty",
            "waiting_approval",
            "待审批",
        )
        .unwrap();
        s.update_task(id, None, None, None, Some("mock:original"));
        s.create_bot_approval(
            &format!("AP-{id}"),
            id,
            "dm:mafty",
            action,
            scope,
            Some(&self.bot.id),
        )
        .unwrap();
    }
    fn status(&self, id: &str) -> String {
        self.o
            .store
            .get_approval(&format!("AP-{id}"))
            .unwrap()
            .status
    }
    fn desktop(&self, id: &str) -> String {
        self.o.desktop_review(id).unwrap()["code"]
            .as_str()
            .unwrap()
            .into()
    }
}

#[tokio::test]
async fn wecom_natural_language_reuses_session_and_runs_once() {
    let l = Lab::new();
    l.seed("one", "模拟蓝鲸合版", "merge", MERGE);
    l.say(0, "待审批").await;
    assert!(l.wx.last().contains("#1 模拟蓝鲸合版"));
    l.say(0, "查看蓝鲸合版的审批单").await;
    assert!(l.wx.last().contains(MERGE));
    tokio::time::sleep(Duration::from_millis(4)).await;
    let msg = l.msg(0, "把蓝鲸合版这张单审批通过，让它继续跑");
    l.o.ingest(msg.clone(), true).await;
    assert_eq!(l.status("one"), "approved", "{}", l.wx.last());
    assert!(l.wx.last().contains("运行中"), "{}", l.wx.last());
    assert!(l.tg.last().contains("审批已通过"));
    assert_eq!(l.o.ingest(msg, true).await["status"], "duplicate_ignored");
    l.say(0, "批准 #1").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(l.o.store.get_task("one").unwrap().status, "done");
    let calls = l.engine.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].existing_session_id.as_deref(),
        Some("mock:original")
    );
    assert!(calls[0].prompt.contains(MERGE));
    assert!(!calls[0].prompt.contains("原上下文"));
    assert!(
        l.o.store
            .get_approval("AP-one")
            .unwrap()
            .decided_by
            .unwrap()
            .starts_with("wecom:")
    );
}

#[tokio::test]
async fn rejects_ambiguity_non_owner_replay_quotes_expiry_and_undelivered_details() {
    let l = Lab::new();
    l.seed("one", "蓝鲸合版 A", "merge", MERGE);
    l.seed("two", "蓝鲸合版 B", "merge", MERGE);
    l.say(0, "审批 #1").await;
    l.say(0, "把蓝鲸合版这张单审批通过，让它继续跑").await;
    assert!(l.wx.last().contains("共 2"));
    for bad in [
        "不要批准 #1",
        "例如把蓝鲸合版 A这张单审批通过",
        "批准 #1？",
        "「批准 #1」",
        "我没有批准",
        "你能批准 #1 吗",
        "如果批准 #1",
        "驳回 #1 吗",
        "已批准 #1",
    ] {
        l.say(0, "审批 #1").await;
        l.say(0, bad).await;
        assert_eq!(l.status("one"), "pending", "{bad}");
    }
    for i in 0..7 {
        l.say(0, "审批 #1").await;
        let mut m = l.msg(0, "批准 #1");
        match i {
            0 => m.chat_type = ChatType::Group,
            1 => m.direct_sent_ms = None,
            2 => m.direct_sent_ms = Some(Utc::now().timestamp_millis() - 100_000),
            3 => m.sender_id = "someone".into(),
            4 => m.channel = "simulator".into(),
            5 => m.channel_id = Some("test-tg".into()),
            _ => m.bot_id = Some("unknown".into()),
        }
        assert_eq!(l.o.ingest(m, true).await["status"], "approval_denied");
    }
    l.say(0, "审批 #1").await;
    let old =
        l.wx.last()
            .lines()
            .find(|s| s.starts_with("批准 "))
            .unwrap()
            .to_owned();
    l.say(0, "审批 #2").await;
    l.say(0, &old).await;
    l.wx.2.store(true, Ordering::SeqCst);
    l.say(0, "审批 #1").await;
    l.wx.2.store(false, Ordering::SeqCst);
    l.say(0, "批准").await;
    l.say(0, "审批 #1").await;
    for r in l.o.reviews.lock().unwrap().values_mut() {
        r.shown -= REVIEW_MS + 1
    }
    l.say(0, "批准").await;
    assert_eq!(l.status("one"), "pending");
    assert_eq!(l.status("two"), "pending");
    l.say(1, "查看审批 #1").await;
    l.say(1, "驳回这张单").await;
    assert_eq!(l.status("one"), "rejected", "{}", l.tg.last());
    assert!(l.wx.last().contains("已驳回"));
    assert_eq!(l.o.store.get_task("one").unwrap().status, "cancelled");
    assert!(l.engine.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn race_queue_and_start_failure_are_distinct() {
    let l = Lab::new();
    // Hold the first worker until the queue assertion, independent of CI load.
    l.engine.3.store(true, Ordering::SeqCst);
    l.o.workers.set_max_concurrent_workers(Some(1));
    l.seed("one", "发布模拟站 A", "deploy", RELEASE);
    l.seed("two", "发布模拟站 B", "deploy", RELEASE);
    let code = l.desktop("AP-one");
    l.say(1, "审批 #1").await;
    let (desktop, _) = tokio::join!(
        l.o.desktop_decide("AP-one", &code, true),
        l.say(1, "批准 #1")
    );
    assert!(desktop.is_ok());
    l.say(0, "审批 #2").await;
    let copy =
        l.wx.last()
            .lines()
            .find(|s| s.starts_with("批准 "))
            .unwrap()
            .to_owned();
    let mut m = l.msg(0, &copy);
    m.direct_sent_ms = Some(0);
    l.o.ingest(m, true).await;
    assert!(l.wx.last().contains("已排队"), "{}", l.wx.last());
    l.engine.1.store(true, Ordering::SeqCst);
    l.engine.4.notify_one();
    tokio::time::timeout(Duration::from_secs(5), async {
        while l.o.store.get_task("two").unwrap().status != "failed" || !l.wx.last().contains("启动失败") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("queued worker must fail and notify");
    assert_eq!(l.engine.0.lock().unwrap().len(), 2);
    assert_eq!(l.o.store.get_task("two").unwrap().status, "failed");
    assert_eq!(l.status("two"), "approved");
    assert!(l.wx.last().contains("启动失败"), "{}", l.wx.last());
    assert!(l.o.retry_task("two").is_err());
    assert!(l.o.resume_task_from_board("two", None).is_err());
}

#[tokio::test]
async fn scope_changes_incomplete_lists_and_multiple_forms_fail_closed() {
    let l = Lab::new();
    for (id, kind, text) in [
        ("a", "merge", "合并主干"),
        ("b", "deploy", "发布这个版本"),
        ("c", "merge", &MERGE.replace("CI：通过", "CI：失败")),
        ("d", "deploy", &format!("{RELEASE}并重启")),
        ("f", "merge", &MERGE.replace("领先：1", "领先：2")),
        (
            "g",
            "deploy",
            &RELEASE.replace("操作：发布模拟站 v1", "操作：发布模拟站 v1并合并到main"),
        ),
    ] {
        l.seed(id, "变更", kind, text);
        let ap = format!("AP-{id}");
        assert!(
            l.o.desktop_decide(&ap, &l.desktop(&ap), true)
                .await
                .is_err()
        );
        assert_eq!(l.status(id), "pending");
    }
    l.seed("e", "变更", "deploy", RELEASE);
    let old = l.desktop("AP-e");
    l.o.store
        .create_approval("AP-extra", "e", "dm:mafty", "deploy", RELEASE)
        .unwrap();
    assert!(l.o.desktop_decide("AP-e", &old, true).await.is_err());
    assert!(
        l.o.desktop_decide("AP-e", &l.desktop("AP-e"), true)
            .await
            .is_err()
    );
    l.o.desktop_decide("AP-extra", &l.desktop("AP-extra"), false)
        .await
        .unwrap();
    assert_eq!(l.o.store.get_task("e").unwrap().status, "waiting_approval");
    assert!(l.engine.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn crash_before_and_after_claim_and_old_pending_are_safe() {
    let l = Lab::new();
    for id in ["queued", "started", "pending"] {
        l.seed(id, id, "deploy", RELEASE)
    }
    for id in ["queued", "started"] {
        let ap = l.o.store.get_approval(&format!("AP-{id}")).unwrap();
        let t = l.o.store.get_task(id).unwrap();
        l.o.store
            .settle_approval(&ap, &t, "owner_app", true, RELEASE)
            .unwrap();
    }
    l.o.store.claim_approval("started").unwrap().unwrap();
    let report =
        l.o.workers
            .recover_interrupted_tasks_on_boot(l.o.settings(), 2);
    assert_eq!(report.auto_resumed.len(), 1);
    assert_eq!(l.o.store.get_task("started").unwrap().status, "failed");
    assert_eq!(
        l.o.store.get_task("pending").unwrap().status,
        "waiting_approval"
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while l.o.store.get_task("queued").unwrap().status != "done" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("recovered worker must complete");
    assert_eq!(l.o.store.get_task("queued").unwrap().status, "done");
    assert_eq!(l.engine.0.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn completed_task_cannot_be_reassigned_by_recent_chat_and_legacy_pending_survives() {
    let l = Lab::new();
    let s = &l.o.store;
    s.create_task(
        "foreign",
        "另一台机器人",
        "原会话",
        "owner_only",
        HarnessKind::Antigravity,
        l.tmp.to_str().unwrap(),
        "dm:mafty",
        "done",
        "完成",
    )
    .unwrap();
    s.record_task_bot("foreign", "other-bot").unwrap();
    l.say(0, "待审批").await;
    let result =
        l.o.tool_request_approval(
            "dm:mafty",
            "deploy",
            RELEASE,
            "发布模拟站 v1",
            Some("#1"),
            None,
        )
        .await;
    assert!(result.unwrap_err().to_string().contains("其他机器人"));
    assert_eq!(s.get_task("foreign").unwrap().status, "done");
    s.create_task(
        "legacy",
        "模拟旧单",
        "旧操作",
        "owner_only",
        HarnessKind::Antigravity,
        l.tmp.to_str().unwrap(),
        "dm:mafty",
        "waiting_approval",
        "等待",
    )
    .unwrap();
    s.create_approval("AP-old", "legacy", "dm:mafty", "deploy", RELEASE)
        .unwrap();
    let reopened = Store::open(&l.tmp.join("state.db")).unwrap();
    assert_eq!(reopened.get_approval("AP-old").unwrap().status, "pending");
    l.say(0, "审批 #2").await;
    assert!(l.wx.last().contains("模拟旧单"));
    l.say(0, "驳回 #2").await;
    assert_eq!(reopened.get_approval("AP-old").unwrap().status, "rejected");
}

#[tokio::test]
async fn wrong_context_old_code_and_concurrent_rejection_never_start_a_worker() {
    let l = Lab::new();
    l.seed("first", "蓝鲸合版", "merge", MERGE);
    l.say(0, "审批 #1").await;
    let previous =
        l.wx.last()
            .lines()
            .find_map(|s| s.strip_prefix("批准 "))
            .unwrap()
            .to_string();
    l.seed("other", &format!("另一个任务 {previous}"), "merge", MERGE);
    l.say(0, "审批 #2").await;
    l.say(0, &format!("批准 {previous}")).await;
    assert_eq!(l.status("other"), "pending");
    l.say(0, "审批 #1").await;
    l.o.store
        .insert_message_for_bot(
            "normal",
            "wecom",
            &l.bot.id,
            ChatType::Dm,
            "mafty",
            "dm:mafty",
            "mafty",
            "主人",
            "in",
            "换个话题",
            true,
        )
        .unwrap();
    l.say(0, "批准").await;
    assert_eq!(l.status("first"), "pending");
    let code = l.desktop("AP-first");
    l.say(1, "审批 #1").await;
    tokio::time::sleep(Duration::from_millis(4)).await;
    let (_, result) = tokio::join!(biased; l.o.ingest(l.msg(1,"驳回 #1"),true),l.o.desktop_decide("AP-first",&code,true));
    assert!(result.is_err());
    assert_eq!(l.status("first"), "rejected");
    assert!(l.engine.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn informed_consent_only_for_current_review() {
    for answer in ["直接做", "你来处理"] {
        let l = Lab::new();
        l.seed("one", "模拟蓝鲸合版", "merge", MERGE);
        l.seed("two", "其他项目", "merge", MERGE);
        l.say(0, "查看蓝鲸合版的审批单").await;
        l.say(0, answer).await;
        assert_eq!(l.status("one"), "approved");
        assert_eq!(l.status("two"), "pending");
    }
}

#[tokio::test]
async fn live_input_to_fake_group() {
    let l = Lab::new();
    let store = &l.o.store;
    store
        .ensure_session(
            "group:wrA",
            ChatType::Group,
            "wrA",
            "研发工位群",
            TrustTier::External,
        )
        .unwrap();
    store
        .insert_message_for_bot(
            "wrA",
            "wecom",
            &l.bot.id,
            ChatType::Group,
            "wrA",
            "group:wrA",
            "user",
            "同事",
            "in",
            "消息",
            false,
        )
        .unwrap();
    let body = "正在标记原因，有一个 Codex 会话在跑";
    let msg = l.msg(0, &format!("跟我的工位群说一下，{body}"));
    l.o.ingest(msg.clone(), true).await;
    assert_eq!(l.wx.last(), body, "{:?}", l.wx.1.lock().unwrap());
    assert_eq!(
        l.o.ingest(msg.clone(), true).await["status"],
        "duplicate_ignored"
    );
    l.engine.2.store(true, Ordering::SeqCst);
    l.o.ingest(l.msg(0, "你就发吧"), true).await;
    let mut quote = l.msg(0, &msg.content);
    quote.direct_sent_ms = None;
    l.o.ingest(quote, true).await;
    assert_eq!(
        l.wx.1
            .lock()
            .unwrap()
            .iter()
            .filter(|v| v.as_str() == body)
            .count(),
        1
    );
}

#[test]
fn private_timeout_upgrade() {
    let mut cfg = AppSettings::default();
    assert_eq!(cfg.dm_codex_budget(), 180);
    cfg.orchestrator_timeout_sec = 120;
    assert_eq!(cfg.dm_codex_budget(), 120);
    cfg.codex_dm_timeout_sec = Some(90);
    assert_eq!(cfg.dm_codex_budget(), 90);
}

#[tokio::test]
async fn demo_dispatch_one_scope() {
    let l = Lab::new();
    let key = "dm:mafty";
    let raw = "请把蓝鲸空间 v2.3 正式站合并上线";
    let b = &l.bot.id;
    l.o.store
        .ensure_session(key, ChatType::Dm, "mafty", "主人", TrustTier::Owner)
        .unwrap();
    let guard =
        l.o.issue_session_turn_lease(key, true, true, false, Some(b), false);
    l.o.note_input(key, b, 1, Some(raw));
    l.o.intents
        .lock()
        .unwrap()
        .get_mut(&sched_key(b, key))
        .unwrap()
        .token = guard.token.clone();
    l.o.session_turn_leases
        .lock()
        .unwrap()
        .get_mut(key)
        .unwrap()[0]
        .wecom_owner_input = Some(raw.into());
    let dispatch = |prompt| {
        l.o.tool_spawn_task_with_model_and_token_async(
            key,
            "模拟蓝鲸上线",
            prompt,
            Some("antigravity"),
            None,
            None,
            l.tmp.to_str(),
            None,
            None,
            Some(&guard.token),
        )
    };
    assert!(dispatch("请把蓝鲸空间 v2.4 正式站合并上线").await.is_err());
    dispatch(raw).await.unwrap();
    assert!(dispatch(raw).await.is_err());
    for _ in 0..100 {
        if !l.engine.0.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let calls = l.engine.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let prompt = &calls[0].prompt;
    for v in [
        "本轮核验过的合并上线原话",
        raw,
        "已验证随版本自动执行的升级随发布核验",
        "手动改线上库提前暂停",
        "版本漂移",
        "冲突",
        "结果未知不得重试",
        "回读验收",
        "上线操作与验收清单",
    ] {
        assert!(prompt.contains(v), "missing {v}");
    }
}
