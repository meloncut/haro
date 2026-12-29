use super::*;
use haro_core::group_chat::*;

#[derive(Default)]
pub(super) struct GroupState {
    generation: u64,
    skipped: u32,
    retry_after: Option<Instant>,
    touched: Option<Instant>,
    timer: Option<JoinHandle<()>>,
}

impl GroupState {
    fn skipping(&self, now: Instant) -> bool {
        self.retry_after.is_some_and(|t| now < t)
    }
    fn skipped(&mut self, now: Instant) {
        self.skipped = self.skipped.saturating_add(1).min(6);
        self.retry_after =
            Some(now + Duration::from_secs((5u64 << self.skipped.saturating_sub(1)).min(120)));
    }
    fn reset(&mut self) {
        self.skipped = 0;
        self.retry_after = None;
    }
}

impl Orchestrator {
    pub(super) async fn schedule_group_message(
        &self,
        bot: &BotProfile,
        session: &Session,
        message: Message,
        flush_immediately: bool,
    ) -> Value {
        let sk = &session.session_key;
        let explicit = message.is_mentioned;
        if !explicit && session.reply_mode == ReplyMode::MentionOnly {
            return json!({"status":"buffered_group_context","session_key":sk});
        }
        if !explicit && is_group_noise(&message.content) {
            return json!({"status":"buffered_noise_filtered","session_key":sk});
        }
        let Ok(cfg) = self.store.group_chat_config(&bot.id, sk) else {
            return json!({"status":"buffered_invalid_group_config"});
        };
        let key = sched_key(&bot.id, sk);
        if !explicit
            && !self
                .store
                .group_budget_available(&bot.id, sk, &cfg, chrono::Utc::now().timestamp_millis())
                .unwrap_or(false)
        {
            return json!({"status":"buffered_group_budget","session_key":sk});
        }
        let generation = self.group_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let delay = {
            let mut states = self.group_states.lock().unwrap();
            states.retain(|_, s| {
                s.touched
                    .is_none_or(|t| t.elapsed() < Duration::from_secs(7200))
                    || s.timer.as_ref().is_some_and(|h| !h.is_finished())
            });
            // Bound scheduler memory. A full map skips new unsolicited groups, but never explicit mentions.
            if !states.contains_key(&key) && states.len() >= 1024 && !explicit {
                return json!({"status":"buffered_group_capacity"});
            }
            let state = states.entry(key.clone()).or_default();
            if !explicit && state.skipping(Instant::now()) {
                return json!({"status":"buffered_group_backoff"});
            }
            state.generation = generation;
            state.touched = Some(Instant::now());
            if let Some(timer) = state.timer.take() {
                timer.abort();
            }
            let mut batches = self.pending_batches.lock().unwrap();
            let batch = batches.entry(key.clone()).or_default();
            batch.push(message);
            // All messages are archived; the in-memory work queue is bounded too.
            if batch.len() > 20 {
                let removed = batch.remove(0);
                if removed.is_mentioned {
                    batch.last_mut().unwrap().is_mentioned = true;
                }
            }
            if explicit || batch.len() >= 5 {
                0
            } else {
                cfg.debounce_sec
            }
        };
        let orch = self.clone();
        let bid = bot.id.clone();
        let sk = sk.to_string();
        if flush_immediately {
            orch.process_group_batch(&bid, &sk, generation).await;
            return json!({"status":"processed","session_key":session.session_key});
        }
        let timer_key = key.clone();
        let handle = tokio::spawn(async move {
            if delay > 0 {
                tokio::time::sleep(Duration::from_secs(delay)).await;
            }
            let current = {
                let mut states = orch.group_states.lock().unwrap();
                if let Some(state) = states.get_mut(&timer_key) {
                    if state.generation == generation {
                        state.timer.take();
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if current {
                // Detach processing from the cancellable sleep handle: a new message must not
                // abort an in-flight model or leak a durable quota reservation.
                tokio::spawn(async move {
                    orch.process_group_batch(&bid, &sk, generation).await;
                });
            }
        });
        let mut states = self.group_states.lock().unwrap();
        if let Some(state) = states.get_mut(&key) {
            if state.generation == generation {
                state.timer = Some(handle);
            } else {
                handle.abort();
            }
        } else {
            handle.abort();
        }
        json!({"status":"scheduled","session_key":session.session_key})
    }

    async fn process_group_batch(&self, bid: &str, sk: &str, generation: u64) {
        let lock = self.session_lock_for(bid, sk);
        let _guard = lock.lock().await;
        let key = sched_key(bid, sk);
        let batch = {
            let states = self.group_states.lock().unwrap();
            if states.get(&key).is_none_or(|s| s.generation != generation) {
                return;
            }
            self.pending_batches
                .lock()
                .unwrap()
                .remove(&key)
                .unwrap_or_default()
        };
        if batch.is_empty() || self.store.is_kill_switch_enabled() {
            return;
        }
        let settings = self.settings();
        let Some(bot) = settings.bots.iter().find(|b| b.id == bid).cloned() else {
            return;
        };
        let Some(mut session) = self.store.get_session(sk) else {
            return;
        };
        if let Some(mode) = self
            .resolve_session_permission(&bot, &session, None)
            .reply_mode_override
        {
            session.reply_mode = mode;
        }
        let explicit = batch.iter().any(|m| m.is_mentioned);
        if session.reply_mode == ReplyMode::Silent
            || (!explicit && session.reply_mode != ReplyMode::Auto)
        {
            return;
        }
        if !self.group_reply_still_allowed(&bot, sk, explicit) {
            return;
        }
        let Ok(cfg) = self.store.group_chat_config(bid, sk) else {
            return;
        };
        let mut reservation = None;
        if !explicit {
            if !self
                .store
                .group_budget_available(bid, sk, &cfg, chrono::Utc::now().timestamp_millis())
                .unwrap_or(false)
            {
                return;
            }
            if self
                .group_states
                .lock()
                .unwrap()
                .get(&key)
                .is_some_and(|s| s.skipping(Instant::now()))
            {
                return;
            }
            let context = self
                .store
                .group_context(bid, settings.is_primary_bot_id(bid), sk, 8);
            let prompt = gatekeeper_prompt(&cfg.role, &bounded_group_context(&context, 8, 1800));
            let kind = cfg.gatekeeper_engine.unwrap_or(bot.orchestrator_harness);
            let model = cfg
                .gatekeeper_model
                .as_deref()
                .unwrap_or(haro_harness::gatekeeper::default_model(kind));
            let allowed = if let Ok(engine) = self.registry.get(kind) {
                matches!(tokio::time::timeout(Duration::from_secs(16),engine.run_gatekeeper(model,&prompt)).await,Ok(Ok(ref result)) if parse_gatekeeper_reply(result))
            } else {
                false
            };
            if !allowed {
                if let Some(s) = self.group_states.lock().unwrap().get_mut(&key) {
                    s.skipped(Instant::now());
                }
                self.bus.publish(
                    "group_gate_result",
                    &json!({"bot_id":bid,"session_key":sk,"decision":"SKIP"}),
                );
                return;
            }
            // Recheck mode, kill switch and quota after the asynchronous gate.
            if !self.group_reply_still_allowed(&bot, sk, false) {
                return;
            }
            if self
                .group_states
                .lock()
                .unwrap()
                .get(&key)
                .is_none_or(|s| s.generation != generation)
            {
                return;
            }
            reservation = self
                .store
                .reserve_group_reply(bid, sk, &cfg, chrono::Utc::now().timestamp_millis())
                .ok()
                .flatten();
            if reservation.is_none() {
                return;
            }
        }
        // A fresh L2 turn prevents a resumed engine from silently exceeding the context window.
        session.harness_session_id = None;
        session.last_memory_hash = None;
        let reply = self
            .ask_orchestrator_harness_inner(
                &settings, &bot, &session, None, None, None, None, &batch, false, false, false,
            )
            .await;
        let text = match reply {
            Ok((s, _)) => s.trim().to_string(),
            Err(_) => String::new(), // An unsolicited error must never be sent into a group.
        };
        let mut should_send = !text.is_empty()
            && !text.eq_ignore_ascii_case("NO_REPLY")
            && self.group_reply_still_allowed(&bot, sk, explicit);
        if should_send {
            let external = batch
                .iter()
                .any(|m| m.channel != "simulator" && m.channel != "desktop")
                && !session.chat_id.starts_with("sim_");
            let uid = format!("out-{}", Uuid::new_v4().simple());
            should_send = self.record_completion(&uid, &bot, &session, &text, external);
            if should_send && external && !self.send_completion(&bot, &session, &text).await {
                warn!(
                    session_key = sk,
                    "群回复未即时送达，保留频率预算以避免重复发送"
                );
            }
        }
        if let Some(id) = reservation {
            let _ = self.store.finish_group_reply(
                id,
                should_send,
                chrono::Utc::now().timestamp_millis(),
            );
        }
        if let Some(state) = self.group_states.lock().unwrap().get_mut(&key) {
            if should_send {
                state.reset();
            } else if !explicit {
                state.skipped(Instant::now());
            }
        }
    }

    fn group_reply_still_allowed(&self, bot: &BotProfile, sk: &str, explicit: bool) -> bool {
        if self.store.is_kill_switch_enabled() {
            return false;
        }
        let current = self.settings();
        let Some(bot) = current.bots.iter().find(|b| b.id == bot.id) else {
            return false;
        };
        let Some(session) = self.store.get_session(sk) else {
            return false;
        };
        if !session.chat_id.starts_with("sim_") {
            let kind = haro_core::infer_channel_kind_from_session_key(sk)
                .unwrap_or(haro_core::ChannelKind::WeCom);
            let cid = self.channel_id_for_session(sk);
            let Some(channel) = bot.find_channel_for_session(cid.as_deref(), sk) else {
                return false;
            };
            if !channel.enabled
                || channel.channel != kind
                || cid.as_ref().is_some_and(|id| id != &channel.id)
                || self
                    .channels
                    .exact_adapter(&bot.id, &channel.id, kind)
                    .is_none()
            {
                return false;
            }
        }
        let mode = self
            .resolve_session_permission(bot, &session, None)
            .reply_mode_override
            .unwrap_or(session.reply_mode);
        mode != ReplyMode::Silent && (explicit || mode == ReplyMode::Auto)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use haro_harness::{Harness, TurnResult};
    use std::sync::atomic::AtomicUsize;

    struct GateHarness {
        gates: AtomicUsize,
        turns: AtomicUsize,
        delay_ms: AtomicUsize,
        decision: Mutex<String>,
        prompts: Mutex<Vec<String>>,
    }
    #[async_trait]
    impl Harness for GateHarness {
        fn kind(&self) -> HarnessKind {
            HarnessKind::Antigravity
        }
        async fn probe(&self) -> haro_core::HarnessInfo {
            unreachable!("group gate must not probe full agent")
        }
        async fn run_gatekeeper(&self, _model: &str, prompt: &str) -> Result<String> {
            self.gates.fetch_add(1, Ordering::SeqCst);
            assert!(prompt.chars().count() < 2300);
            assert!(!prompt.contains("MEMORY.md"));
            tokio::time::sleep(Duration::from_millis(
                self.delay_ms.load(Ordering::SeqCst) as u64
            ))
            .await;
            Ok(self.decision.lock().unwrap().clone())
        }
        async fn run_turn(&self, req: TurnRequest, _hooks: TurnHooks) -> Result<TurnResult> {
            assert!(req.existing_session_id.is_none());
            self.turns.fetch_add(1, Ordering::SeqCst);
            self.prompts.lock().unwrap().push(req.prompt);
            Ok(TurnResult {
                session_id: "fake:group".into(),
                reply_text: "可以先检查服务日志。".into(),
                steps: 1,
            })
        }
    }
    fn fixture() -> (Orchestrator, Arc<Store>, Arc<GateHarness>, String) {
        let engine = Arc::new(GateHarness {
            gates: AtomicUsize::new(0),
            turns: AtomicUsize::new(0),
            delay_ms: AtomicUsize::new(0),
            decision: Mutex::new("REPLY".into()),
            prompts: Mutex::new(vec![]),
        });
        let (orch, store, _, _, tmp) = crate::tests::test_orchestrator_with_harnesses(
            Arc::new(crate::HeuristicOnlyDistiller),
            vec![engine.clone()],
        );
        let mut settings = store.load_settings();
        settings.ensure_bots();
        settings.orchestrator_workspace = tmp.join("chat").to_string_lossy().into();
        settings.bots[0].orchestrator_workspace = settings.orchestrator_workspace.clone();
        let bid = settings.bots[0].id.clone();
        store.save_settings(&settings).unwrap();
        store
            .ensure_session(
                "group:sim_funnel",
                ChatType::Group,
                "sim_funnel",
                "测试群",
                TrustTier::External,
            )
            .unwrap();
        (orch, store, engine, bid)
    }
    fn message(n: usize, text: &str, mentioned: bool) -> InboundMessage {
        InboundMessage {
            images: vec![],
            attachments: vec![],
            quote: None,
            direct_sent_ms: None,
            msg_uid: format!("group-{n}"),
            channel: "simulator".into(),
            bot_id: None,
            channel_id: None,
            chat_type: ChatType::Group,
            chat_id: "sim_funnel".into(),
            sender_id: "guest".into(),
            sender_name: "成员".into(),
            content: text.into(),
            is_mentioned: mentioned,
            explicit_trust_tier: None,
            chat_display_name: None,
        }
    }
    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn mentions_only_never_wakes_for_urgent_words_or_plain_at_text() {
        let (o, s, h, _) = fixture();
        for (n, t) in ["线上故障，紧急排查", "@数字员工 请帮我", "😀", "收到"]
            .iter()
            .enumerate()
        {
            o.ingest(message(n, t, false), true).await;
        }
        assert_eq!(h.gates.load(Ordering::SeqCst), 0);
        assert_eq!(h.turns.load(Ordering::SeqCst), 0);
        assert_eq!(s.recent_messages(Some("group:sim_funnel"), 20).len(), 4);
        o.ingest(message(5, "嗯", true), true).await;
        assert_eq!(h.turns.load(Ordering::SeqCst), 1);
        assert_eq!(h.gates.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn debounce_five_message_batch_budget_and_explicit_bypass() {
        let (o, s, h, b) = fixture();
        s.update_session("group:sim_funnel", None, Some(ReplyMode::Auto), None);
        s.save_group_chat_config(
            &b,
            "group:sim_funnel",
            &GroupChatConfig {
                hourly_limit: 1,
                ..Default::default()
            },
        )
        .unwrap();
        for n in 0..4 {
            o.ingest(message(n, "这个接口为什么失败？", false), false)
                .await;
            settle().await;
        }
        assert_eq!(h.gates.load(Ordering::SeqCst), 0);
        tokio::time::advance(Duration::from_secs(9)).await;
        settle().await;
        assert_eq!(h.gates.load(Ordering::SeqCst), 0);
        o.ingest(message(4, "请分析超时原因", false), false).await;
        settle().await;
        assert_eq!(h.gates.load(Ordering::SeqCst), 1);
        assert_eq!(h.turns.load(Ordering::SeqCst), 1);
        o.ingest(message(5, "另外一个问题如何定位？", false), true)
            .await;
        assert_eq!(h.gates.load(Ordering::SeqCst), 1);
        o.ingest(message(6, "请继续", true), true).await;
        assert_eq!(h.turns.load(Ordering::SeqCst), 2);
        tokio::time::advance(Duration::from_secs(20)).await;
        settle().await;
        assert_eq!(h.gates.load(Ordering::SeqCst), 1); // stale timers cannot double-run
        assert_eq!(
            s.get_session("group:sim_funnel")
                .unwrap()
                .harness_session_id
                .as_deref(),
            Some("fake:group")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn debounce_resets_and_malformed_gate_backoffs_without_main() {
        let (o, s, h, _) = fixture();
        s.update_session("group:sim_funnel", None, Some(ReplyMode::Auto), None);
        *h.decision.lock().unwrap() = "REPLY because helpful".into();
        o.ingest(message(0, "能帮我分析故障吗？", false), false)
            .await;
        settle().await;
        tokio::time::advance(Duration::from_secs(8)).await;
        settle().await;
        o.ingest(message(1, "补充错误日志如下", false), false).await;
        settle().await;
        tokio::time::advance(Duration::from_secs(8)).await;
        settle().await;
        assert_eq!(h.gates.load(Ordering::SeqCst), 0);
        tokio::time::advance(Duration::from_secs(2)).await;
        settle().await;
        assert_eq!(h.gates.load(Ordering::SeqCst), 1);
        o.ingest(message(2, "还有一个故障", false), true).await;
        assert_eq!(h.gates.load(Ordering::SeqCst), 1);
        assert_eq!(h.turns.load(Ordering::SeqCst), 0);
        s.update_session("group:sim_funnel", None, Some(ReplyMode::Silent), None);
        o.ingest(message(3, "@请回答", true), true).await;
        assert_eq!(h.turns.load(Ordering::SeqCst), 0);
    }
    #[test]
    fn skips_back_off_and_reset() {
        let now = Instant::now();
        let mut state = GroupState::default();
        assert!(!state.skipping(now));
        for _ in 0..10 {
            state.skipped(now);
        }
        assert!(state.skipping(now + Duration::from_secs(119)));
        assert!(!state.skipping(now + Duration::from_secs(121)));
        state.reset();
        assert!(!state.skipping(now));
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_and_muting_during_gate_never_wake_main() {
        for mute in [false, true] {
            let (o, s, h, _) = fixture();
            s.update_session("group:sim_funnel", None, Some(ReplyMode::Auto), None);
            h.delay_ms
                .store(if mute { 1_000 } else { 60_000 }, Ordering::SeqCst);
            let worker = tokio::spawn(async move {
                o.ingest(message(0, "请分析这个故障", false), true).await
            });
            settle().await;
            assert_eq!(h.gates.load(Ordering::SeqCst), 1);
            if mute {
                s.update_session("group:sim_funnel", None, Some(ReplyMode::Silent), None);
            }
            tokio::time::advance(Duration::from_secs(17)).await;
            worker.await.unwrap();
            assert_eq!(h.turns.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn explicit_message_supersedes_an_inflight_unsolicited_gate() {
        let (o, s, h, _) = fixture();
        s.update_session("group:sim_funnel", None, Some(ReplyMode::Auto), None);
        h.delay_ms.store(1_000, Ordering::SeqCst);
        let first = o.clone();
        let a = tokio::spawn(async move {
            first
                .ingest(message(0, "有个接口超时了", false), true)
                .await
        });
        settle().await;
        let b = tokio::spawn(async move { o.ingest(message(1, "请帮我分析", true), true).await });
        settle().await;
        tokio::time::advance(Duration::from_secs(1)).await;
        a.await.unwrap();
        b.await.unwrap();
        assert_eq!(h.gates.load(Ordering::SeqCst), 1);
        assert_eq!(h.turns.load(Ordering::SeqCst), 1);
    }
}
