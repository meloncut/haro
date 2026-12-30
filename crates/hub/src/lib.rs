pub mod archive_sync;
pub use archive_sync::ArchiveSyncService;
pub mod catalog_classifier;
pub mod evolution;
pub mod maintenance;
pub use maintenance::SpaceGovernanceService;
pub mod orchestrator;
pub mod privacy;
pub mod worker_pool;

pub use catalog_classifier::{
    CatalogClassifier, CatalogClassifyRequest, HeuristicOnlyCatalogClassifier,
    LocalCliCatalogClassifier,
};
pub use evolution::{
    DistillOutput, DistillRequest, EvolutionEngine, HeuristicOnlyDistiller, LocalCliDistiller,
    RecordLessonOutcome, SkillDistiller,
};
pub use orchestrator::{
    collect_task_image_paths, derive_friendly_title, verify_owner_turn_lease,
    verify_session_turn_lease, Orchestrator, OwnerTurnLeases, SessionTurnLease, SessionTurnLeases,
};
pub use worker_pool::{
    BootRecoveryReport, ManualResumeOutcome, TaskCompletionInfo, WorkerPool,
};

pub(crate) fn resolve_antigravity_project_id(
    explicit_id: &str,
    candidate_workspaces: &[String],
    fallback_project_names: &[&str],
    projects_dir_override: Option<&std::path::Path>,
) -> Option<String> {
    let explicit = explicit_id.trim();
    if !explicit.is_empty() {
        return Some(explicit.to_string());
    }
    for raw_ws in candidate_workspaces {
        let trimmed = raw_ws.trim();
        if trimmed.is_empty() {
            continue;
        }
        let ws_path = std::path::Path::new(trimmed);
        let by_path = match projects_dir_override {
            Some(dir) => haro_harness::antigravity::resolve_project_id_for_path_in(dir, ws_path),
            None => haro_harness::antigravity::resolve_project_id_for_path(ws_path),
        };
        if by_path.is_some() {
            return by_path;
        }
    }
    match projects_dir_override {
        Some(dir) => haro_harness::antigravity::resolve_project_id_by_names_in(
            dir,
            fallback_project_names,
        ),
        None => haro_harness::antigravity::resolve_project_id_by_names(fallback_project_names),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::sync::Notify;
    use haro_channels::ChannelManager;
    use serde_json::{json, Value};
    use haro_core::{
        AppSettings, ChatType, EventBus, HarnessInfo, HarnessKind, InboundMessage, MemorySection,
        MemoryStore, Message, Store, Task, TrustTier,
    };
    use haro_harness::{Harness, HarnessRegistry, TurnHooks, TurnRequest, TurnResult};

    type MockTurnHandler = Arc<
        dyn Fn(TurnRequest) -> Pin<Box<dyn Future<Output = anyhow::Result<TurnResult>> + Send>>
            + Send
            + Sync,
    >;

    struct MockHarness {
        kind: HarnessKind,
        handler: MockTurnHandler,
    }

    impl MockHarness {
        fn new(kind: HarnessKind, handler: MockTurnHandler) -> Self {
            Self { kind, handler }
        }

        fn static_reply(kind: HarnessKind, reply: &'static str) -> Arc<Self> {
            Arc::new(Self::new(
                kind,
                Arc::new(move |req| {
                    Box::pin(async move {
                        Ok(TurnResult {
                            session_id: req
                                .existing_session_id
                                .unwrap_or_else(|| "mock:conv-1".into()),
                            reply_text: reply.to_string(),
                            steps: 1,
                        })
                    })
                }),
            ))
        }
    }

    #[async_trait]
    impl Harness for MockHarness {
        fn kind(&self) -> HarnessKind {
            self.kind
        }

        async fn probe(&self) -> HarnessInfo {
            HarnessInfo {
                kind: self.kind,
                display_name: self.kind.display_name().into(),
                available: true,
                app_installed: true,
                binary_path: None,
                version: Some("mock".into()),
                capabilities: vec![],
                models: vec![],
                default_model: None,
                model_source: "mock".into(),
                models_live: false,
                note: "mock".into(),
            }
        }

        async fn run_turn(&self, req: TurnRequest, _hooks: TurnHooks) -> anyhow::Result<TurnResult> {
            (self.handler)(req).await
        }
    }

    pub(super) fn test_orchestrator_with(
        distiller: Arc<dyn SkillDistiller>,
    ) -> (Orchestrator, Arc<Store>, Arc<MemoryStore>, WorkerPool, std::path::PathBuf) {
        test_orchestrator_with_harnesses(
            distiller,
            vec![MockHarness::static_reply(
                HarnessKind::Antigravity,
                "已收到并整理完成。",
            )],
        )
    }

    pub(super) fn test_orchestrator_with_harnesses(
        distiller: Arc<dyn SkillDistiller>,
        custom_harnesses: Vec<Arc<dyn Harness>>,
    ) -> (Orchestrator, Arc<Store>, Arc<MemoryStore>, WorkerPool, std::path::PathBuf) {
        let tmp = std::env::temp_dir().join(format!(
            "wecom-rs-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let store = Arc::new(Store::open(&tmp.join("state.db")).unwrap());
        let settings = AppSettings {
            owner_user_ids: vec!["mafty".into()],
            tasks_workspace_root: tmp.join("tasks").to_string_lossy().to_string(),
            skills_install_root: tmp.join("skills").to_string_lossy().to_string(),
            ..Default::default()
        };
        store.save_settings(&settings).unwrap();

        let memory = Arc::new(MemoryStore::new(tmp.join("MEMORY.md"), tmp.join("skills")));
        let bus = EventBus::new(32);
        let mut registry = HarnessRegistry::with_defaults();
        for h in custom_harnesses {
            registry.register(h);
        }
        let channels = ChannelManager::new();
        let workers = WorkerPool::new(store.clone(), memory.clone(), registry.clone(), bus.clone());
        let evolution = EvolutionEngine::with_distiller(
            store.clone(),
            memory.clone(),
            bus.clone(),
            distiller,
        );
        let orch = Orchestrator::new(
            store.clone(),
            memory.clone(),
            registry,
            channels,
            workers.clone(),
            evolution,
            bus,
        )
        .with_catalog_classifier(Arc::new(HeuristicOnlyCatalogClassifier));
        (orch, store, memory, workers, tmp)
    }

    #[test]
    fn routing_rules_pick_right_harness() {
        let settings = AppSettings::default();
        assert_eq!(
            settings.pick_worker_harness(None, "请用 computer use 帮我点一下屏幕"),
            HarnessKind::Codex
        );
        assert_eq!(
            settings.pick_worker_harness(None, "帮我用 claude 做一次代码评审"),
            HarnessKind::ClaudeCode
        );
        assert_eq!(
            settings.pick_worker_harness(None, "打开网页查一下云效迭代"),
            HarnessKind::Antigravity
        );
        assert_eq!(
            settings.pick_worker_harness(Some(HarnessKind::Codex), "打开网页"),
            HarnessKind::Codex
        );
    }

    #[tokio::test]
    async fn security_boundaries_block_unauthorized_mcp_tools() {
        let (orch, store, _memory, _workers, tmp) =
            test_orchestrator_with(Arc::new(HeuristicOnlyDistiller));
        let mut sec_settings = store.load_settings();
        sec_settings.ensure_bots();
        sec_settings.bots[0].channels[0]
            .window_configs
            .push(haro_core::ChannelWindowConfig {
                session_key: "group:rd".into(),
                reply_mode: None,
                permission_group_id: Some(haro_core::READONLY_GROUP_ID.into()),
            });
        store.save_settings(&sec_settings).unwrap();
        store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        store
            .ensure_session(
                "dm:ext_wang",
                ChatType::Dm,
                "ext_wang",
                "王总",
                TrustTier::External,
            )
            .unwrap();
        store
            .ensure_session(
                "group:rd",
                ChatType::Group,
                "rd",
                "研发群",
                TrustTier::Internal,
            )
            .unwrap();

        // 外部客户禁派单
        assert!(orch
            .tool_spawn_task("dm:ext_wang", "试探", "查看代码", None, None)
            .is_err());

        // 私聊禁发黑板报，内部群允许
        assert!(orch.tool_add_bulletin("dm:mafty", "私聊禁上墙").is_err());
        assert!(orch.tool_add_bulletin("group:rd", "18:00 测试库维护").is_ok());

        // 仅主人可搜历史、仅主人私聊可记规矩
        assert!(orch.tool_search_history("group:rd", "维护").is_err());
        assert!(orch.tool_search_history("dm:mafty", "维护").is_ok());
        assert!(orch.tool_record_lesson("group:rd", "随便记").await.is_err());

        let res = orch
            .tool_record_lesson("dm:mafty", "以后排查接口规范先核对错误日志和入参")
            .await
            .unwrap();
        assert_eq!(res["recorded"], true);
        assert_eq!(res["memory_updated"], true);
        assert_eq!(res["candidate_created"], true);
        assert!(res["candidate_id"].as_str().is_some());

        // 验证主动提醒已写入主人私聊消息流水
        let dm_msgs = store.recent_messages(Some("dm:mafty"), 10);
        assert!(dm_msgs
            .iter()
            .any(|m| m.content.contains("新自进化技能待审核")));

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn first_turn_prompt_and_live_memory_sync_work_for_orchestrator_and_workers() {
        let (orch, store, memory, workers, tmp) =
            test_orchestrator_with(Arc::new(HeuristicOnlyDistiller));
        let mut settings = store.load_settings();
        settings.ensure_bots();
        let bot = settings.bots[0].clone();

        let owner_sess = store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        let sample_msg = vec![Message {
            id: 1,
            msg_uid: "u1".into(),
            channel: "wecom".into(),
            bot_id: "bot-wecom-main".into(),
            chat_type: ChatType::Dm,
            chat_id: "mafty".into(),
            session_key: "dm:mafty".into(),
            sender_id: "mafty".into(),
            sender_name: "主人".into(),
            direction: "in".into(),
            content: "测试".into(),
            is_mentioned: true,
            created_at: 1,
            msg_type: "text".into(),
            media_meta: None,
        }];

        // 首轮提示词必须包含 MCP 工具（含 wecom_record_lesson 与 wecom_send_image）
        let (first_prompt, first_hash) = orch.build_prompt(&bot, &owner_sess, &sample_msg);
        assert!(first_prompt.contains("wecom_record_lesson"));
        assert!(first_prompt.contains("wecom_spawn_task"));
        assert!(first_prompt.contains("wecom_request_approval"));
        assert!(first_prompt.contains("wecom_send_image"));

        // 外部客户窗口提示词不应宣传 wecom_send_image
        let ext_sess = store
            .ensure_session(
                "dm:ext_prompt_check",
                ChatType::Dm,
                "ext_prompt_check",
                "客户",
                TrustTier::External,
            )
            .unwrap();
        let (ext_prompt, _) = orch.build_prompt(&bot, &ext_sess, &sample_msg);
        assert!(!ext_prompt.contains("wecom_send_image"));

        // 模拟老会话已有 harness_session_id 与已同步的 hash
        store.update_session("dm:mafty", None, None, Some(Some("agy:old-conv")));
        store.update_session_memory_hash("dm:mafty", &first_hash);
        let synced_sess = store.get_session("dm:mafty").unwrap();
        let (no_change_prompt, _) = orch.build_prompt(&bot, &synced_sess, &sample_msg);
        assert!(!no_change_prompt.contains("最新长期记忆同步"));

        let path = tmp.canonicalize().unwrap().join("incoming.png");
        std::fs::write(&path, b"readable").unwrap();
        let mut with_images = sample_msg.clone();
        with_images[0].msg_type = "mixed".into();
        with_images[0].media_meta = Some(serde_json::json!({"images":[
            {"path":path}, {"quoted":true,"error":"图片解密失败"}
        ]}));
        let (initial, _) = orch.build_prompt(&bot, &owner_sess, &with_images);
        let (resume, fallback, _) = orch.build_prompt_pair(&bot, &synced_sess, &with_images);
        for prompt in [initial, resume, fallback.unwrap()] {
            assert!(prompt.contains(path.to_str().unwrap()));
            assert!(prompt.contains("引用图片 2：图片解密失败"));
            assert!(prompt.contains("读图工具"));
        }
        std::fs::remove_file(path).unwrap();
        assert!(orch.build_prompt(&bot, &owner_sess, &with_images).0.contains("已不可读"));

        // 修改记忆后，老总管会话下一轮立即注入最新记忆
        memory
            .append_lesson(MemorySection::OwnerOnly, "回答必须先说影响范围")
            .unwrap();
        let (updated_prompt, new_hash) = orch.build_prompt(&bot, &synced_sess, &sample_msg);
        assert_ne!(new_hash, first_hash);
        assert!(updated_prompt.contains("最新长期记忆同步"));
        assert!(updated_prompt.contains("回答必须先说影响范围"));

        // Worker 注入遵守权限隔离：internal 任务绝不带入主人偏好，owner_only 任务带入全部记忆
        let internal_task = Task {
            task_id: "T-1".into(),
            short_id: 1,
            title: "内部排查".into(),
            prompt: "排查接口".into(),
            visibility: "internal".into(),
            worker_engine: HarnessKind::Antigravity,
            worker_model: None,
            worker_reasoning_effort: None,
            worker_session_id: None,
            readonly_sandbox: false,
            workspace_path: tmp.to_string_lossy().to_string(),
            status: "running".into(),
            progress_note: String::new(),
            result_summary: String::new(),
            created_by_session: "group:rd".into(),
            subscribers: vec![],
            steps: 0,
            elapsed_ms: 0,
            board_order: 0.0,
            archived: false,
            auto_resume_count: 0,
            created_at: 1,
            updated_at: 1,
        };
        let internal_prompt = workers.build_worker_prompt(&internal_task, "排查接口", false);
        assert!(internal_prompt.contains("排查问题时优先确认复现步骤"));
        assert!(!internal_prompt.contains("回答必须先说影响范围"));
        assert!(internal_prompt.contains("wecom_send_image"));
        assert!(internal_prompt.contains("group:rd"));

        let owner_task = Task {
            task_id: "T-2".into(),
            short_id: 2,
            visibility: "owner_only".into(),
            ..internal_task
        };
        let owner_prompt = workers.build_worker_prompt(&owner_task, "排查接口", false);
        assert!(owner_prompt.contains("回答必须先说影响范围"));

        // Worker 运行中途如果又更新了记忆，resume 时应自动补注更新
        memory
            .append_lesson(MemorySection::OwnerOnly, "修改前先跑 cargo test")
            .unwrap();
        let resume_prompt = workers.build_worker_prompt(&owner_task, "继续补充检查", true);
        assert!(resume_prompt.contains("最新更新的长期记忆"));
        assert!(resume_prompt.contains("修改前先跑 cargo test"));

        let _ = std::fs::remove_dir_all(tmp);
    }

    struct FixedSkillDistiller;

    #[async_trait]
    impl SkillDistiller for FixedSkillDistiller {
        async fn distill(&self, _req: DistillRequest) -> anyhow::Result<Option<DistillOutput>> {
            Ok(Some(DistillOutput {
                is_reusable: true,
                should_update_memory: false,
                memory_section: "PUBLIC".into(),
                memory_bullet: String::new(),
                should_propose_skill: true,
                skill_name: "check-k8s-pod-logs".into(),
                skill_reason: "以后排查线上 Pod 重启问题可直接复用此步骤".into(),
                skill_markdown: "---\nname: check-k8s-pod-logs\ndescription: 排查 Pod 异常重启标准步骤\n---\n\n# check-k8s-pod-logs\n\n1. 先看上次退出原因\n".into(),
            }))
        }
    }

    #[tokio::test]
    async fn completed_task_triggers_auto_reflection_and_owner_dm_notice() {
        let (orch, store, _memory, _workers, tmp) =
            test_orchestrator_with(Arc::new(FixedSkillDistiller));
        store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        store
            .create_task(
                "T-20261211-099-abcd",
                "排查测试环境服务重启",
                "请检查容器日志、OOM 状态和最近配置变更，给出排查结论",
                "owner_only",
                HarnessKind::Antigravity,
                &tmp.to_string_lossy(),
                "dm:mafty",
                "running",
                "执行中",
            )
            .unwrap();
        store.update_task(
            "T-20261211-099-abcd",
            Some("done"),
            Some("完成"),
            Some("定位到容器内存限制过低导致 OOM，已整理核查步骤。"),
            Some("agy:conv-99"),
        );

        orch.on_task_completed(TaskCompletionInfo {
            task_id: "T-20261211-099-abcd".into(),
            steps: 5,
            elapsed_sec: 52.0,
        })
        .await;

        let cands = store.list_skill_candidates();
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].skill_name, "check-k8s-pod-logs");
        assert_eq!(
            cands[0].source_task_id.as_deref(),
            Some("T-20261211-099-abcd")
        );

        let msgs = store.recent_messages(Some("dm:mafty"), 10);
        assert!(msgs.iter().any(|m| m.content.contains("新自进化技能待审核")));
        assert!(msgs.iter().any(|m| m.content.contains("check-k8s-pod-logs")));

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn send_image_enforces_session_isolation_and_path_safety() {
        let (orch, store, _memory, _workers, tmp) =
            test_orchestrator_with(Arc::new(HeuristicOnlyDistiller));

        store
            .ensure_session("dm:sim_owner", ChatType::Dm, "sim_owner", "主人模拟", TrustTier::Owner)
            .unwrap();
        store
            .ensure_session("dm:sim_ext", ChatType::Dm, "sim_ext", "外部客户", TrustTier::External)
            .unwrap();
        store
            .ensure_session("group:sim_rd", ChatType::Group, "sim_rd", "研发群", TrustTier::Internal)
            .unwrap();
        store
            .ensure_session("dm:sim_silent", ChatType::Dm, "sim_silent", "静默窗口", TrustTier::Internal)
            .unwrap();
        store.update_session(
            "dm:sim_silent",
            None,
            Some(haro_core::ReplyMode::Silent),
            None,
        );

        let owner_ws = tmp.join("tasks/T-owner-only");
        let internal_ws = tmp.join("tasks/T-internal");
        std::fs::create_dir_all(&owner_ws).unwrap();
        std::fs::create_dir_all(&internal_ws).unwrap();

        let mut valid_png = b"\x89PNG\r\n\x1a\n".to_vec();
        valid_png.extend_from_slice(&13u32.to_be_bytes());
        valid_png.extend_from_slice(b"IHDR");
        valid_png.extend_from_slice(&[0u8; 17]);

        let owner_img = owner_ws.join("owner_secret.png");
        let internal_img = internal_ws.join("arch.png");
        let fake_img = internal_ws.join("fake.png");
        std::fs::write(&owner_img, &valid_png).unwrap();
        std::fs::write(&internal_img, &valid_png).unwrap();
        std::fs::write(&fake_img, b"not really a png file").unwrap();

        store
            .create_task(
                "T-owner-only",
                "主人私密图",
                "画图",
                "owner_only",
                HarnessKind::Antigravity,
                owner_ws.to_str().unwrap(),
                "dm:sim_owner",
                "done",
                "完成",
            )
            .unwrap();

        // 1. 未知会话 / 外部客户 / 静默窗口全部拦截
        assert!(orch
            .tool_send_image("dm:unknown", internal_img.to_str().unwrap(), None)
            .await
            .is_err());
        assert!(orch
            .tool_send_image("dm:sim_ext", internal_img.to_str().unwrap(), None)
            .await
            .is_err());
        assert!(orch
            .tool_send_image("dm:sim_silent", internal_img.to_str().unwrap(), None)
            .await
            .is_err());

        // 2. 内部群禁止读取 owner_only 任务目录中的图片（跨信任等级隔离）
        let cross_tier = orch
            .tool_send_image("group:sim_rd", owner_img.to_str().unwrap(), None)
            .await
            .unwrap_err();
        assert!(cross_tier.to_string().contains("403:"));

        // 3. 主人自己可以读取 owner_only 目录中的图片并落库记录
        let owner_res = orch
            .tool_send_image(
                "dm:sim_owner",
                owner_img.to_str().unwrap(),
                Some("像素 Haro 预览图"),
            )
            .await
            .unwrap();
        assert_eq!(owner_res["sent"], true);
        assert_eq!(owner_res["simulated"], true);
        assert_eq!(owner_res["format"], "png");

        let owner_msgs = store.recent_messages(Some("dm:sim_owner"), 5);
        assert_eq!(owner_msgs.len(), 1);
        assert_eq!(owner_msgs[0].msg_type, "image");
        assert!(owner_msgs[0].content.contains("owner_secret.png"));
        assert!(owner_msgs[0].content.contains("像素 Haro 预览图"));

        // 4. 内部群可以发送内部任务目录中的图片，且伪造魔数文件会被拦截
        assert!(orch
            .tool_send_image("group:sim_rd", internal_img.to_str().unwrap(), None)
            .await
            .is_ok());
        assert!(orch
            .tool_send_image("group:sim_rd", fake_img.to_str().unwrap(), None)
            .await
            .is_err());

        // 5. 开启全局急停后禁止发图
        store.set_kill_switch(true).unwrap();
        assert!(orch
            .tool_send_image("dm:sim_owner", owner_img.to_str().unwrap(), None)
            .await
            .is_err());

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn steered_completion_notifies_once_per_round() {
        for kind in [HarnessKind::Antigravity, HarnessKind::Codex] {
            let (orch, store, _, workers, tmp) = test_orchestrator_with_harnesses(
                Arc::new(HeuristicOnlyDistiller),
                vec![MockHarness::static_reply(kind, "追加调研完成")],
            );
            let mut settings = store.load_settings();
            settings.relay_task_result_via_orchestrator = false;
            store.save_settings(&settings).unwrap();
            let sk = "dm:sim_owner";
            store.ensure_session(sk, ChatType::Dm, "sim_owner", "主人", TrustTier::Owner).unwrap();
            let id = "T-steer";
            store.create_task(id, "调研", "p", "owner_only", kind, &tmp.to_string_lossy(),
                              sk, "running", "进行中").unwrap();
            store.finish_task(id, "done", "完成", Some("第一轮完成"), None, None, None).unwrap();
            let info = TaskCompletionInfo { task_id: id.into(), steps: 1, elapsed_sec: 1.0 };
            orch.on_task_completed(info.clone()).await;
            assert_eq!(store.recent_messages(Some(sk), 10).len(), 1);
            assert!(workers.steer_task(id, "继续调研", TrustTier::Owner, settings));
            tokio::time::timeout(Duration::from_secs(5), async {
                while store.recent_messages(Some(sk), 10).len() < 2 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap();
            assert_eq!(store.get_task(id).unwrap().result_summary, "追加调研完成");
            orch.on_task_completed(info.clone()).await;
            orch.on_task_completed(info).await;
            let msgs = store.recent_messages(Some(sk), 10);
            assert_eq!(msgs.len(), 2, "{kind}");
            assert_eq!(msgs.iter().filter(|m| m.content.contains("追加调研完成")).count(), 1);
            let _ = std::fs::remove_dir_all(tmp);
        }
    }

    #[tokio::test]
    async fn late_first_receipt_cannot_swallow_resumed_completion_after_restart() {
        let (orch, store, _, _, tmp) = test_orchestrator_with(Arc::new(HeuristicOnlyDistiller));
        let mut settings = store.load_settings();
        settings.relay_task_result_via_orchestrator = false;
        store.save_settings(&settings).unwrap();
        let sk = "dm:sim_owner";
        store.ensure_session(sk, ChatType::Dm, "sim_owner", "主人", TrustTier::Owner).unwrap();
        let id = "T-restart";
        for (tid, state) in [(id, "running"), ("legacy", "done")] {
            store.create_task(tid, "调研", "p", "owner_only", HarnessKind::Codex,
                              &tmp.to_string_lossy(), sk, state, "测试").unwrap();
        }
        store.restrict_task_to_desktop(id).unwrap();
        let first = store.finish_task(id, "failed", "失败", Some("中断"), None, None, None).unwrap();
        store.prepare_task_for_manual_resume(id, "重试").unwrap();
        assert_eq!(store.pending_completion_tasks().unwrap().len(), 1);
        store.finish_task(id, "done", "完成", Some("续跑完成"), None, Some(2), Some(300)).unwrap();
        assert!(store.finish_task(id, "done", "重复结单", None, None, None, None).is_none());
        store.mark_subscription_notified(id, sk, first.subscribers[0].completion_round);
        let reopened = Store::open(&tmp.join("state.db")).unwrap();
        let pending = reopened.pending_completion_tasks().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].subscribers[0].completion_round, 2);
        assert!(pending[0].subscribers[0].desktop_only);
        orch.recover_completion_notifications();
        orch.recover_completion_notifications();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !reopened.pending_completion_tasks().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        orch.recover_completion_notifications();
        let msgs = store.recent_messages(Some(sk), 10);
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].content.contains("续跑完成"));
        assert_eq!(msgs[0].channel, "desktop");
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn overlapping_completion_relays_keep_both_rounds_and_ignore_duplicates() {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let (start, gate) = (entered.clone(), release.clone());
        let mock = MockHarness::new(HarnessKind::Antigravity, Arc::new(move |req| {
            let (start, gate) = (start.clone(), gate.clone());
            Box::pin(async move {
                let reply = if req.prompt.contains("追加调研结束") {
                    "第二份汇报"
                } else {
                    start.notify_one();
                    gate.notified().await;
                    "第一份汇报"
                };
                Ok(TurnResult { session_id: "agy:relay".into(), reply_text: reply.into(), steps: 1 })
            })
        }));
        let (orch, store, _, _, tmp) = test_orchestrator_with_harnesses(
            Arc::new(HeuristicOnlyDistiller), vec![Arc::new(mock)],
        );
        let sk = "dm:sim_owner";
        store.ensure_session(sk, ChatType::Dm, "sim_owner", "主人", TrustTier::Owner).unwrap();
        let id = "T-overlap";
        store.create_task(id, "调研", "p", "owner_only", HarnessKind::Codex,
                          &tmp.to_string_lossy(), sk, "running", "测试").unwrap();
        store.finish_task(id, "done", "完成", Some("第一轮结束"), None, None, None).unwrap();
        let callback = || {
            let o = orch.clone();
            tokio::spawn(async move {
                o.on_task_completed(TaskCompletionInfo { task_id: id.into(), steps: 1, elapsed_sec: 1.0 }).await;
            })
        };
        let first = callback();
        tokio::time::timeout(Duration::from_secs(3), entered.notified()).await.unwrap();
        store.update_task_if_status_in(id, &["done"], Some("queued"), None).unwrap();
        store.finish_task(id, "done", "完成", Some("追加调研结束"), None, None, None).unwrap();
        let second = callback();
        let duplicate = callback();
        tokio::task::yield_now().await;
        release.notify_one();
        for call in [first, second, duplicate] {
            tokio::time::timeout(Duration::from_secs(5), call).await.unwrap().unwrap();
        }
        let msgs = store.recent_messages(Some(sk), 10);
        assert_eq!(msgs.len(), 2);
        for text in ["第一份汇报", "第二份汇报"] {
            assert_eq!(msgs.iter().filter(|m| m.content.contains(text)).count(), 1);
        }
        assert!(store.pending_completion_tasks().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn completion_late_desktop_subscriber_keeps_both_unsent_rounds() {
        let (orch, store, _, _, tmp) = test_orchestrator_with(Arc::new(HeuristicOnlyDistiller));
        let mut settings = store.load_settings();
        settings.relay_task_result_via_orchestrator = false;
        store.save_settings(&settings).unwrap();
        let id = "T-desktop";
        let sk = "dm:later";
        store.ensure_session(sk, ChatType::Dm, "later", "主人", TrustTier::Owner).unwrap();
        store.create_task(id, "调研", "p", "owner_only", HarnessKind::Codex,
                          &tmp.to_string_lossy(), "dm:creator", "running", "测试").unwrap();
        store.restrict_task_to_desktop(id).unwrap();
        assert!(store.subscribe_task(id, sk, TrustTier::Owner));
        for (round, summary) in [(1, "最初结论"), (2, "最新结论")] {
            if round == 2 {
                store.update_task_if_status_in(id, &["done"], Some("queued"), None).unwrap();
            }
            store.finish_task(id, "done", "完成", Some(summary), None, None, None).unwrap();
            store.mark_subscription_notified(id, "dm:creator", round);
        }
        let reopened = Store::open(&tmp.join("state.db")).unwrap();
        let pending = reopened.pending_completion_tasks().unwrap();
        assert_eq!(pending.len(), 2);
        assert!(pending.iter().all(|t| t.subscribers[0].desktop_only));
        orch.recover_completion_notifications();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !reopened.pending_completion_tasks().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let msgs = store.recent_messages(Some(sk), 10);
        assert_eq!(msgs.len(), 2);
        assert!(msgs.iter().all(|m| m.channel == "desktop"));
        for summary in ["最初结论", "最新结论"] {
            assert_eq!(msgs.iter().filter(|m| m.content.contains(summary)).count(), 1);
        }
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn offline_completion_reuses_original_relay_on_retry() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = calls.clone();
        let mock = MockHarness::new(HarnessKind::Antigravity, Arc::new(move |_| {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Box::pin(async { Ok(TurnResult { session_id: "agy:test".into(), reply_text: "最终汇报".into(), steps: 1 }) })
        }));
        let (orch, store, _, _, tmp) = test_orchestrator_with_harnesses(
            Arc::new(HeuristicOnlyDistiller), vec![Arc::new(mock)],
        );
        let sk = "dm:offline";
        let id = "T-offline";
        store.ensure_session(sk, ChatType::Dm, "offline", "主人", TrustTier::Owner).unwrap();
        store.create_task(id, "调研", "p", "owner_only", HarnessKind::Codex,
                          &tmp.to_string_lossy(), sk, "running", "测试").unwrap();
        store.finish_task(id, "done", "完成", Some("结论"), None, None, None).unwrap();
        let info = TaskCompletionInfo { task_id: id.into(), steps: 1, elapsed_sec: 1.0 };
        orch.on_task_completed(info.clone()).await;
        orch.on_task_completed(info).await;
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(store.recent_messages(Some(sk), 10).len(), 1);
        assert!(store.completion_pending(id, sk, 1));
        assert!(!store.get_task(id).unwrap().subscribers[0].notified);
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn task_completion_relays_via_orchestrator_prevents_loops_and_duplicates() {
        let captured_prompts = Arc::new(Mutex::new(Vec::<TurnRequest>::new()));
        let orch_slot: Arc<Mutex<Option<Orchestrator>>> = Arc::new(Mutex::new(None));
        let loop_checks = Arc::new(Mutex::new(Vec::<(bool, bool)>::new()));

        let cap_for_handler = captured_prompts.clone();
        let orch_for_handler = orch_slot.clone();
        let loop_for_handler = loop_checks.clone();

        let mock_orch: Arc<dyn Harness> = Arc::new(MockHarness::new(
            HarnessKind::Antigravity,
            Arc::new(move |req| {
                let cap = cap_for_handler.clone();
                let os = orch_for_handler.clone();
                let lc = loop_for_handler.clone();
                Box::pin(async move {
                    cap.lock().unwrap().push(req.clone());
                    let orch_opt = os.lock().unwrap().clone();
                    if let Some(orch) = orch_opt {
                        // 在总管代汇报轮次内尝试派单或沉淀规矩，必须被防死循环护栏拦截
                        let spawn_blocked = orch
                            .tool_spawn_task("dm:sim_owner", "递归派单", "不应该允许", None, None)
                            .is_err();
                        let lesson_blocked = orch
                            .tool_record_lesson("dm:sim_owner", "以后代汇报都复盘")
                            .await
                            .is_err();
                        lc.lock().unwrap().push((spawn_blocked, lesson_blocked));

                        if req.prompt.contains("haro-pixel-send-only.png") {
                            let img_path = req
                                .prompt
                                .lines()
                                .filter_map(|l| l.trim().strip_prefix("- "))
                                .find(|l| l.contains("haro-pixel-send-only.png"))
                                .and_then(|l| l.split('（').next())
                                .unwrap()
                                .trim()
                                .to_string();
                            orch.tool_send_image("dm:sim_owner", &img_path, Some("直接推原图给你"))
                                .await
                                .unwrap();
                            return Ok(TurnResult {
                                session_id: "agy:relay-conv-1".into(),
                                reply_text: "NO_REPLY".into(),
                                steps: 1,
                            });
                        }
                    }
                    Ok(TurnResult {
                        session_id: "agy:relay-conv-1".into(),
                        reply_text: "像素风 Haro 图标已经画好啦，我已把多余的反问过滤掉。".into(),
                        steps: 1,
                    })
                })
            }),
        ));

        let (orch, store, _memory, _workers, tmp) = test_orchestrator_with_harnesses(
            Arc::new(HeuristicOnlyDistiller),
            vec![mock_orch],
        );
        *orch_slot.lock().unwrap() = Some(orch.clone());

        store
            .ensure_session("dm:sim_owner", ChatType::Dm, "sim_owner", "主人", TrustTier::Owner)
            .unwrap();
        store
            .insert_message(
                "in-ctx-1",
                "simulator",
                ChatType::Dm,
                "sim_owner",
                "dm:sim_owner",
                "sim_owner",
                "主人",
                "in",
                "我刚才已经让你补齐发图能力了",
                true,
            )
            .unwrap();

        // 并发活跃任务，用于让总管结合上下文过滤过时反问
        store
            .create_task(
                "T-concurrent-1",
                "接通发图能力",
                "接入 wecom_send_image",
                "owner_only",
                HarnessKind::Antigravity,
                &tmp.to_string_lossy(),
                "dm:sim_owner",
                "running",
                "编译中",
            )
            .unwrap();

        let task_dir = tmp.join("tasks/T-relay-1-pixel");
        std::fs::create_dir_all(&task_dir).unwrap();
        let mut png_bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        png_bytes.extend_from_slice(&13u32.to_be_bytes());
        png_bytes.extend_from_slice(b"IHDR");
        png_bytes.extend_from_slice(&[0u8; 17]);
        let img1 = task_dir.join("haro-pixel-icon.png");
        std::fs::write(&img1, &png_bytes).unwrap();

        store
            .create_task(
                "T-relay-1",
                "生成像素风 Haro 图标",
                "画粗颗粒像素图",
                "owner_only",
                HarnessKind::Antigravity,
                task_dir.to_str().unwrap(),
                "dm:sim_owner",
                "running",
                "出图中",
            )
            .unwrap();
        store.update_task(
            "T-relay-1",
            Some("done"),
            Some("完成"),
            Some(&format!("图已生成在 {}，要不要我以后再补直接发图能力？", img1.display())),
            Some("agy:worker-1"),
        );

        orch.on_task_completed(TaskCompletionInfo {
            task_id: "T-relay-1".into(),
            steps: 6,
            elapsed_sec: 14.5,
        })
        .await;

        // 再次重复回调，绝不重复推送或二次唤醒总管
        orch.on_task_completed(TaskCompletionInfo {
            task_id: "T-relay-1".into(),
            steps: 6,
            elapsed_sec: 14.5,
        })
        .await;

        {
            let prompts = captured_prompts.lock().unwrap();
            assert_eq!(prompts.len(), 1);
            assert!(prompts[0].prompt.contains("T-relay-1"));
            assert!(prompts[0].prompt.contains("14.5 秒"));
            assert!(prompts[0].prompt.contains("6 步"));
            assert!(prompts[0].prompt.contains("haro-pixel-icon.png"));
            assert!(prompts[0].prompt.contains("T-concurrent-1"));
            assert!(prompts[0].prompt.contains("我刚才已经让你补齐发图能力了"));
        }

        assert_eq!(*loop_checks.lock().unwrap(), vec![(true, true)]);
        assert_eq!(
            store
                .get_session("dm:sim_owner")
                .unwrap()
                .harness_session_id
                .as_deref(),
            Some("agy:relay-conv-1")
        );

        let msgs = store.recent_messages(Some("dm:sim_owner"), 10);
        let relayed: Vec<&Message> = msgs
            .iter()
            .filter(|m| m.direction == "out" && m.content.contains("过滤掉"))
            .collect();
        assert_eq!(relayed.len(), 1);
        assert!(!relayed[0].content.contains("后台任务兜底播报"));

        // 场景二：总管在代汇报轮次直接调用 wecom_send_image 并输出 NO_REPLY，应仅发图而不触发文字兜底
        let task_dir2 = tmp.join("tasks/T-relay-2-img");
        std::fs::create_dir_all(&task_dir2).unwrap();
        let img2 = task_dir2.join("haro-pixel-send-only.png");
        std::fs::write(&img2, &png_bytes).unwrap();
        store
            .create_task(
                "T-relay-2",
                "只发图任务",
                "画图并直接发",
                "owner_only",
                HarnessKind::Antigravity,
                task_dir2.to_str().unwrap(),
                "dm:sim_owner",
                "done",
                "完成",
            )
            .unwrap();
        store.update_task(
            "T-relay-2",
            Some("done"),
            Some("完成"),
            Some(&format!("图片位于 {}", img2.display())),
            None,
        );
        orch.on_task_completed(TaskCompletionInfo {
            task_id: "T-relay-2".into(),
            steps: 2,
            elapsed_sec: 3.0,
        })
        .await;

        let msgs2 = store.recent_messages(Some("dm:sim_owner"), 15);
        assert!(msgs2.iter().any(|m| m.msg_type == "image" && m.content.contains("haro-pixel-send-only.png")));
        assert!(!msgs2.iter().any(|m| m.content.contains("只发图任务") && m.content.contains("后台任务兜底播报")));

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn task_completion_falls_back_on_timeout_lock_error_empty_or_disabled() {
        let mode = Arc::new(Mutex::new("timeout"));
        let orch_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mode_ref = mode.clone();
        let calls_ref = orch_calls.clone();

        let mock_orch: Arc<dyn Harness> = Arc::new(MockHarness::new(
            HarnessKind::Antigravity,
            Arc::new(move |_| {
                let m = *mode_ref.lock().unwrap();
                calls_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Box::pin(async move {
                    match m {
                        "timeout" => {
                            tokio::time::sleep(Duration::from_secs(3)).await;
                            Ok(TurnResult {
                                session_id: "agy:slow".into(),
                                reply_text: "迟到回复".into(),
                                steps: 1,
                            })
                        }
                        "error" => Err(anyhow::anyhow!("总管模型连接断开")),
                        "empty_no_reply" => Ok(TurnResult {
                            session_id: "agy:empty".into(),
                            reply_text: "NO_REPLY".into(),
                            steps: 1,
                        }),
                        _ => Ok(TurnResult {
                            session_id: "agy:ok".into(),
                            reply_text: "正常汇报".into(),
                            steps: 1,
                        }),
                    }
                })
            }),
        ));

        let (orch, store, _memory, _workers, tmp) = test_orchestrator_with_harnesses(
            Arc::new(HeuristicOnlyDistiller),
            vec![mock_orch],
        );
        let mut settings = store.load_settings();
        settings.orchestrator_relay_timeout_sec = 1;
        settings.auto_reflect_tasks = false;
        store.save_settings(&settings).unwrap();

        store
            .ensure_session("dm:sim_owner", ChatType::Dm, "sim_owner", "主人", TrustTier::Owner)
            .unwrap();

        // 1. 总管超时 -> 兜底播报
        store
            .create_task("T-fb-timeout", "超时测试任务", "p", "owner_only", HarnessKind::Codex, &tmp.to_string_lossy(), "dm:sim_owner", "done", "ok")
            .unwrap();
        store.update_task("T-fb-timeout", Some("done"), Some("ok"), Some("已定位超时分支结论"), None);
        orch.on_task_completed(TaskCompletionInfo { task_id: "T-fb-timeout".into(), steps: 4, elapsed_sec: 8.2 }).await;

        // 2. 总管异常 -> 兜底播报
        *mode.lock().unwrap() = "error";
        store
            .create_task("T-fb-err", "异常测试任务", "p", "owner_only", HarnessKind::Codex, &tmp.to_string_lossy(), "dm:sim_owner", "done", "ok")
            .unwrap();
        store.update_task("T-fb-err", Some("done"), Some("ok"), Some("总管报错时的兜底结论"), None);
        orch.on_task_completed(TaskCompletionInfo { task_id: "T-fb-err".into(), steps: 2, elapsed_sec: 2.0 }).await;

        // 3. 总管未发图却返回 NO_REPLY -> 不吞结果，自动兜底播报
        *mode.lock().unwrap() = "empty_no_reply";
        store
            .create_task("T-fb-empty", "防吞结果任务", "p", "owner_only", HarnessKind::Codex, &tmp.to_string_lossy(), "dm:sim_owner", "done", "ok")
            .unwrap();
        store.update_task("T-fb-empty", Some("done"), Some("ok"), Some("不可吞掉的关键结果"), None);
        orch.on_task_completed(TaskCompletionInfo { task_id: "T-fb-empty".into(), steps: 3, elapsed_sec: 4.0 }).await;

        // 4. 并发 session_lock 被长时间占用 -> 等待超时后降级兜底播报
        *mode.lock().unwrap() = "ok";
        store
            .create_task("T-fb-lock", "锁阻塞测试任务", "p", "owner_only", HarnessKind::Codex, &tmp.to_string_lossy(), "dm:sim_owner", "done", "ok")
            .unwrap();
        store.update_task("T-fb-lock", Some("done"), Some("ok"), Some("锁占用下的兜底结论"), None);
        let lock = orch.session_lock("dm:sim_owner");
        let guard = lock.lock().await;
        orch.on_task_completed(TaskCompletionInfo { task_id: "T-fb-lock".into(), steps: 1, elapsed_sec: 1.5 }).await;
        drop(guard);

        let msgs = store.recent_messages(Some("dm:sim_owner"), 20);
        for (short_ref, tid, needle) in [
            ("#1", "T-fb-timeout", "已定位超时分支结论"),
            ("#2", "T-fb-err", "总管报错时的兜底结论"),
            ("#3", "T-fb-empty", "不可吞掉的关键结果"),
            ("#4", "T-fb-lock", "锁占用下的兜底结论"),
        ] {
            assert!(
                msgs.iter().any(|m| {
                    m.content.contains("【后台任务兜底播报】")
                        && m.content.contains(short_ref)
                        && !m.content.contains(tid)
                        && m.content.contains(needle)
                }),
                "missing clean fallback message for {tid} ({short_ref})"
            );
        }

        // 5. 关闭开关 relay_task_result_via_orchestrator = false -> 不唤醒总管，直接按标准模板直推
        let calls_before = orch_calls.load(std::sync::atomic::Ordering::Relaxed);
        settings.relay_task_result_via_orchestrator = false;
        store.save_settings(&settings).unwrap();
        store
            .create_task("T-direct-off", "关闭中转开关任务", "p", "owner_only", HarnessKind::Codex, &tmp.to_string_lossy(), "dm:sim_owner", "done", "ok")
            .unwrap();
        store.update_task("T-direct-off", Some("done"), Some("ok"), Some("直接直推结论"), None);
        orch.on_task_completed(TaskCompletionInfo { task_id: "T-direct-off".into(), steps: 1, elapsed_sec: 1.0 }).await;

        assert_eq!(
            orch_calls.load(std::sync::atomic::Ordering::Relaxed),
            calls_before
        );
        let msgs_after = store.recent_messages(Some("dm:sim_owner"), 25);
        assert!(msgs_after
            .iter()
            .any(|m| m.content.contains("【任务 #5 已完成】") && !m.content.contains("T-direct-off") && m.content.contains("直接直推结论")));

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn self_iteration_serial_lock_blocks_concurrent_hub_tasks_only() {
        let release_worker = Arc::new(Notify::new());
        let worker_started = Arc::new(Notify::new());
        let rel_ref = release_worker.clone();
        let started_ref = worker_started.clone();

        let mock_worker: Arc<dyn Harness> = Arc::new(MockHarness::new(
            HarnessKind::Codex,
            Arc::new(move |req| {
                let rel = rel_ref.clone();
                let started = started_ref.clone();
                Box::pin(async move {
                    if req.title.contains("中枢迭代一号") {
                        started.notify_waiters();
                        rel.notified().await;
                    }
                    Ok(TurnResult {
                        session_id: "codex:w-1".into(),
                        reply_text: "完成工作".into(),
                        steps: 1,
                    })
                })
            }),
        ));

        let (orch, store, _memory, workers, tmp) = test_orchestrator_with_harnesses(
            Arc::new(HeuristicOnlyDistiller),
            vec![
                MockHarness::static_reply(HarnessKind::Antigravity, "收到"),
                mock_worker,
            ],
        );

        let hub_repo = tmp.join("wecom-digital-employee-rs");
        let hub_subdir = hub_repo.join("crates/hub");
        let other_repo = tmp.join("other-business-repo");
        std::fs::create_dir_all(&hub_subdir).unwrap();
        std::fs::create_dir_all(&other_repo).unwrap();
        workers.set_hub_repo_root(&hub_repo);

        store
            .ensure_session("dm:sim_owner", ChatType::Dm, "sim_owner", "主人", TrustTier::Owner)
            .unwrap();
        store
            .ensure_session("group:sim_rd", ChatType::Group, "sim_rd", "研发群", TrustTier::Internal)
            .unwrap();

        // 1. 派发第一个中枢自迭代任务（显式使用 codex mock worker 阻塞在 Notify 上）
        let first = orch
            .tool_spawn_task(
                "dm:sim_owner",
                "中枢迭代一号",
                "改造中枢代码",
                Some("codex"),
                Some(hub_repo.to_str().unwrap()),
            )
            .unwrap();
        let first_id = first["task_id"].as_str().unwrap().to_string();
        worker_started.notified().await;

        // 2. 运行中时再派第二个中枢自迭代任务（仓库根目录或子目录）必须被 409 拦截并给出当前任务号与标题
        let err_same = orch
            .tool_spawn_task(
                "dm:sim_owner",
                "中枢迭代二号",
                "再改一次中枢",
                Some("codex"),
                Some(hub_repo.to_str().unwrap()),
            )
            .unwrap_err()
            .to_string();
        assert!(err_same.starts_with("409:"), "got: {err_same}");
        assert!(err_same.contains(&first_id));
        assert!(err_same.contains("中枢迭代一号"));

        let err_sub = orch
            .tool_spawn_task(
                "dm:sim_owner",
                "中枢迭代子目录",
                "改子模块",
                Some("codex"),
                Some(hub_subdir.to_str().unwrap()),
            )
            .unwrap_err()
            .to_string();
        assert!(err_sub.starts_with("409:"));

        // 3. 跨层保密墙：内部群若并发派中枢任务，同样被拦截且不泄露主人任务标题
        let err_group = orch
            .tool_spawn_task(
                "group:sim_rd",
                "研发群试派中枢",
                "改中枢",
                Some("codex"),
                Some(hub_repo.to_str().unwrap()),
            )
            .unwrap_err()
            .to_string();
        assert!(err_group.starts_with("409:"));
        assert!(err_group.contains(&first_id));
        assert!(!err_group.contains("中枢迭代一号"));

        // 4. 挂起审批的高危中枢任务在已有运行中自迭代任务时也禁止通过审批启动
        store
            .create_task(
                "T-wait-ap",
                "待批中枢改版",
                "改中枢",
                "owner_only",
                HarnessKind::Codex,
                hub_repo.to_str().unwrap(),
                "dm:sim_owner",
                "waiting_approval",
                "等待审批",
            )
            .unwrap();
        store
            .create_approval("AP-self1", "T-wait-ap", "dm:sim_owner", "merge", "审批中枢改版")
            .unwrap();
        let ap_err = orch
            .desktop_decide(
                "AP-self1",
                orch.desktop_review("AP-self1").unwrap()["code"]
                    .as_str()
                    .unwrap(),
                true,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(ap_err.starts_with("409:"));

        // 5. 普通任务（独立目录或其它业务仓库）不受中枢串行锁影响，可正常并发
        assert!(orch
            .tool_spawn_task("dm:sim_owner", "画像素图", "出图", Some("codex"), None)
            .is_ok());
        assert!(orch
            .tool_spawn_task(
                "dm:sim_owner",
                "修改业务项目",
                "修 bug",
                Some("codex"),
                Some(other_repo.to_str().unwrap()),
            )
            .is_ok());

        // 6. 放行并等待一号任务结单后，再次派发中枢迭代二号任务必须放行成功
        release_worker.notify_waiters();
        for _ in 0..40 {
            if store.get_task(&first_id).is_some_and(|t| t.status == "done") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(store.get_task(&first_id).unwrap().status, "done");

        let second = orch
            .tool_spawn_task(
                "dm:sim_owner",
                "中枢迭代二号",
                "上一单已完成，继续下一项",
                Some("codex"),
                Some(hub_repo.to_str().unwrap()),
            )
            .unwrap();
        assert_eq!(second["status"], "queued");

        for _ in 0..20 {
            if workers.active_task_ids().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn worker_project_id_is_decoupled_from_task_workspace_path() {
        let captured = Arc::new(Mutex::new(Vec::<TurnRequest>::new()));
        let cap_ref = captured.clone();

        let mock_agy: Arc<dyn Harness> = Arc::new(MockHarness::new(
            HarnessKind::Antigravity,
            Arc::new(move |req| {
                let cap = cap_ref.clone();
                Box::pin(async move {
                    cap.lock().unwrap().push(req);
                    Ok(TurnResult {
                        session_id: "agy:worker-proj-check".into(),
                        reply_text: "完成".into(),
                        steps: 1,
                    })
                })
            }),
        ));

        let (orch, store, _memory, workers, tmp) = test_orchestrator_with_harnesses(
            Arc::new(HeuristicOnlyDistiller),
            vec![mock_agy],
        );

        let projects_dir = tmp.join("projects");
        let tasks_root = tmp.join("wecom-tasks");
        let orch_ws = tmp.join("wecom-orchestrator-hub");
        let biz_repo = tmp.join("code-repos/crmapi");
        let hub_repo = tmp.join("wecom-digital-employee-rs");
        std::fs::create_dir_all(&projects_dir).unwrap();
        std::fs::create_dir_all(&tasks_root).unwrap();
        std::fs::create_dir_all(&orch_ws).unwrap();
        std::fs::create_dir_all(&biz_repo).unwrap();
        std::fs::create_dir_all(&hub_repo).unwrap();

        let tasks_canon = tasks_root.canonicalize().unwrap();
        let orch_canon = orch_ws.canonicalize().unwrap();
        std::fs::write(
            projects_dir.join("aaa46518-d49b-4180-8525-1277b5aa7f1f.json"),
            serde_json::json!({
                "id": "aaa46518-d49b-4180-8525-1277b5aa7f1f",
                "name": "哈罗中枢任务会话",
                "projectResources": {
                    "resources": [{ "folderUri": format!("file://{}", tasks_canon.display()) }]
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            projects_dir.join("7be9cacd-3593-4029-9f9a-47fadc6fc148.json"),
            serde_json::json!({
                "id": "7be9cacd-3593-4029-9f9a-47fadc6fc148",
                "name": "哈罗中枢聊天会话",
                "projectResources": {
                    "resources": [{ "folderUri": format!("file://{}", orch_canon.display()) }]
                }
            })
            .to_string(),
        )
        .unwrap();

        workers.set_antigravity_projects_dir(&projects_dir);
        workers.set_hub_repo_root(&hub_repo);

        let mut settings = store.load_settings();
        settings.orchestrator_workspace = orch_ws.to_string_lossy().to_string();
        settings.tasks_workspace_root = tasks_root.to_string_lossy().to_string();
        settings.antigravity_project_id.clear();
        settings.tasks_project_id.clear();
        settings.bots[0].orchestrator_workspace = settings.orchestrator_workspace.clone();
        settings.bots[0].tasks_workspace_root = settings.tasks_workspace_root.clone();
        settings.relay_task_result_via_orchestrator = false;
        settings.auto_reflect_tasks = false;
        store.save_settings(&settings).unwrap();

        store
            .ensure_session("dm:sim_owner", ChatType::Dm, "sim_owner", "主人", TrustTier::Owner)
            .unwrap();

        // 1. 普通独立子目录任务：workspace_path 在子目录，project_id 仍稳定命中「哈罗中枢任务会话」
        let res1 = orch
            .tool_spawn_task("dm:sim_owner", "独立任务", "查资料", Some("antigravity"), None)
            .unwrap();
        let tid1 = res1["task_id"].as_str().unwrap().to_string();

        // 2. 指定外部业务仓：workspace_path 指向 crmapi，project_id 依然归入「哈罗中枢任务会话」
        let res2 = orch
            .tool_spawn_task(
                "dm:sim_owner",
                "修业务仓",
                "排查订单",
                Some("antigravity"),
                Some(biz_repo.to_str().unwrap()),
            )
            .unwrap();
        let tid2 = res2["task_id"].as_str().unwrap().to_string();

        for _ in 0..40 {
            if store.get_task(&tid1).is_some_and(|t| t.status == "done")
                && store.get_task(&tid2).is_some_and(|t| t.status == "done")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        // 3. 指定显式 tasks_project_id 时优先使用配置值，且保留自迭代仓库作为 workspace_path
        settings.tasks_project_id = "explicit-tasks-proj-id".into();
        store.save_settings(&settings).unwrap();
        let res3 = orch
            .tool_spawn_task(
                "dm:sim_owner",
                "中枢自迭代",
                "修改中枢",
                Some("antigravity"),
                Some(hub_repo.to_str().unwrap()),
            )
            .unwrap();
        let tid3 = res3["task_id"].as_str().unwrap().to_string();
        assert!(workers.is_self_iteration_workspace(res3["workspace_path"].as_str().unwrap()));

        for _ in 0..40 {
            if store.get_task(&tid3).is_some_and(|t| t.status == "done") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        let by_title = |needle: &str| {
            reqs.iter()
                .find(|r| r.title.contains(needle))
                .expect("missing captured request")
                .clone()
        };

        let r1 = by_title("独立任务");
        assert!(r1.workspace_path.starts_with(&tasks_root));
        assert_ne!(r1.workspace_path, tasks_root);
        assert_eq!(
            r1.project_id.as_deref(),
            Some("aaa46518-d49b-4180-8525-1277b5aa7f1f")
        );
        assert_eq!(
            r1.default_project.as_ref().map(|p| (p.name.as_str(), p.root_dir.as_path())),
            Some(("哈罗中枢任务会话", tasks_root.as_path()))
        );
        assert_eq!(
            r1.default_project
                .as_ref()
                .map(|p| p.legacy_names.clone()),
            Some(vec!["企微任务会话".to_string()])
        );

        let r2 = by_title("修业务仓");
        assert_eq!(r2.workspace_path, biz_repo);
        assert_eq!(
            r2.project_id.as_deref(),
            Some("aaa46518-d49b-4180-8525-1277b5aa7f1f")
        );
        assert_eq!(
            r2.default_project.as_ref().map(|p| (p.name.as_str(), p.root_dir.as_path())),
            Some(("哈罗中枢任务会话", tasks_root.as_path()))
        );

        let r3 = by_title("中枢自迭代");
        assert_eq!(r3.workspace_path, hub_repo);
        assert_eq!(r3.project_id.as_deref(), Some("explicit-tasks-proj-id"));

        // 4. 确认总管留空 antigravity_project_id 时也自动锁定「哈罗中枢聊天会话」，不漂移到 outside-of-project
        orch.set_antigravity_projects_dir(&projects_dir);
        assert_eq!(
            orch.resolve_orchestrator_project_id(&settings.bots[0], &settings)
                .as_deref(),
            Some("7be9cacd-3593-4029-9f9a-47fadc6fc148")
        );
        // 即使总管工作区被临时改到未建档目录，仍按项目名称「哈罗中枢聊天会话」兜底归属
        let mut moved_bot = settings.bots[0].clone();
        moved_bot.orchestrator_workspace = tmp.join("unmapped-orch-dir").to_string_lossy().to_string();
        settings.orchestrator_workspace = moved_bot.orchestrator_workspace.clone();
        assert_eq!(
            orch.resolve_orchestrator_project_id(&moved_bot, &settings)
                .as_deref(),
            Some("7be9cacd-3593-4029-9f9a-47fadc6fc148")
        );

        // 5. 兼容旧名项目：当本机仅存在旧名「企微总管会话 / 企微任务会话」时仍能按旧名平滑兜底命中
        let legacy_only_dir = tmp.join("legacy-only-projects");
        std::fs::create_dir_all(&legacy_only_dir).unwrap();
        std::fs::write(
            legacy_only_dir.join("legacy-orch-id.json"),
            serde_json::json!({
                "id": "legacy-orch-id",
                "name": "企微总管会话",
                "projectResources": { "resources": [] }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            legacy_only_dir.join("legacy-tasks-id.json"),
            serde_json::json!({
                "id": "legacy-tasks-id",
                "name": "企微任务会话",
                "projectResources": { "resources": [] }
            })
            .to_string(),
        )
        .unwrap();
        orch.set_antigravity_projects_dir(&legacy_only_dir);
        assert_eq!(
            orch.resolve_orchestrator_project_id(&moved_bot, &settings)
                .as_deref(),
            Some("legacy-orch-id")
        );
        workers.set_antigravity_projects_dir(&legacy_only_dir);
        settings.tasks_project_id.clear();
        let sample_task = store.get_task(&tid1).unwrap();
        assert_eq!(
            workers.resolve_worker_project_id(&sample_task, &settings).as_deref(),
            Some("legacy-tasks-id")
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn short_id_tools_friendly_title_and_board_transitions_work() {
        assert_eq!(
            derive_friendly_title("", "请帮我检查 /Users/mafty/code/dms 昨天接口报错日志。详情见附件"),
            "检查 昨天接口报错日志"
        );
        assert_eq!(
            derive_friendly_title("未命名排查任务", "麻烦对比一下订单状态差异"),
            "对比一下订单状态差异"
        );
        assert_eq!(derive_friendly_title("修好支付回调", "随便"), "修好支付回调");

        let (orch, store, _memory, _workers, tmp) =
            test_orchestrator_with(Arc::new(HeuristicOnlyDistiller));
        let mut sec_settings = store.load_settings();
        sec_settings.ensure_bots();
        sec_settings.bots[0].channels[0]
            .window_configs
            .push(haro_core::ChannelWindowConfig {
                session_key: "group:rd".into(),
                reply_mode: None,
                permission_group_id: Some(haro_core::READONLY_GROUP_ID.into()),
            });
        store.save_settings(&sec_settings).unwrap();
        store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        store
            .ensure_session("group:dev", ChatType::Group, "dev", "研发群", TrustTier::Internal)
            .unwrap();

        let t1 = store
            .create_task(
                "T-short-1",
                "排查订单回调",
                "检查回调日志",
                "internal",
                HarnessKind::Antigravity,
                tmp.to_str().unwrap(),
                "group:dev",
                "queued",
                "排队中",
            )
            .unwrap();
        assert_eq!(t1.short_id, 1);

        // 1. 支持 #1 短号订阅与取消
        let sub_res = orch.tool_subscribe_task("dm:mafty", "#1").unwrap();
        assert_eq!(sub_res["task_id"], "T-short-1");
        assert_eq!(sub_res["short_id"], 1);

        let cancel_res = orch.tool_cancel_task("dm:mafty", "#1").await.unwrap();
        assert_eq!(cancel_res["task_id"], "T-short-1");
        assert_eq!(cancel_res["cancelled"], true);
        assert_eq!(store.get_task("T-short-1").unwrap().status, "cancelled");

        // 已结束任务禁止再中止
        assert!(orch.tool_cancel_task("dm:mafty", "#1").await.is_err());

        // 2. 主人查询历史支持 #1 短号，且 build_prompt 自动带入消息提到的短号任务
        let hist = orch.tool_search_history("dm:mafty", "#1").unwrap();
        assert_eq!(hist["task_count"], 1);
        assert_eq!(hist["tasks"][0]["short_id"], 1);

        let mut settings = store.load_settings();
        settings.ensure_bots();
        let bot = settings.bots[0].clone();
        let sess = store.get_session("dm:mafty").unwrap();
        let msg = vec![Message {
            id: 1,
            msg_uid: "m-ref".into(),
            channel: "wecom".into(),
            bot_id: "bot-wecom-main".into(),
            chat_type: ChatType::Dm,
            chat_id: "mafty".into(),
            session_key: "dm:mafty".into(),
            sender_id: "mafty".into(),
            sender_name: "主人".into(),
            direction: "in".into(),
            content: "看看 #1 为啥被中止了".into(),
            is_mentioned: true,
            created_at: 1,
            msg_type: "text".into(),
            media_meta: None,
        }];
        let (prompt, _) = orch.build_prompt(&bot, &sess, &msg);
        assert!(prompt.contains("#1 (T-short-1)"));

        // 3. 重试 #1 会创建 #2 并保留 #1 原记录不动
        let retried = orch.retry_task("#1").unwrap();
        assert_eq!(retried.short_id, 2);
        assert_eq!(store.get_task("T-short-1").unwrap().status, "cancelled");

        // 等待 mock 执行完成并记录 steps & elapsed_ms
        for _ in 0..40 {
            if store
                .get_task(&retried.task_id)
                .is_some_and(|t| t.status == "done")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let done_retried = store.get_task(&retried.task_id).unwrap();
        assert_eq!(done_retried.status, "done");
        assert!(done_retried.steps >= 1);

        // 4. 已完成任务禁止重试、禁止取消、禁止审批
        assert!(orch.retry_task("#2").is_err());
        assert!(orch.cancel_task_from_board("#2").await.is_err());
        assert!(orch.desktop_review("#2").is_err());

        // 5. 待拍板任务批准后推进执行
        let ap_res = orch
            .tool_request_approval(
                "dm:mafty",
                "deploy",
                "目标：模拟站 v1\n操作：发布模拟站 v1\n后果：替换旧版本",
                "发布模拟站 v1",
                None,
                None,
            )
            .await
            .unwrap();
        let wait_tid = ap_res["task_id"].as_str().unwrap().to_string();
        let wait_ref = ap_res["short_ref"].as_str().unwrap().to_string();
        assert_eq!(store.get_task(&wait_tid).unwrap().status, "waiting_approval");
        let id=ap_res["approval_id"].as_str().unwrap();
        let view=orch.desktop_review(id).unwrap();
        assert!(view["detail"].as_str().unwrap().contains(&wait_ref));
        orch.desktop_decide(id, view["code"].as_str().unwrap(), true)
            .await
            .unwrap();
        for _ in 0..40 {
            if store.get_task(&wait_tid).is_some_and(|t| t.status == "done") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(store.get_task(&wait_tid).unwrap().status, "done");

        // 6. 工具不能代主人驳回。桌面核对后关停。
        let ap2 = orch
            .tool_request_approval("dm:mafty", "deploy", "上线配置", "发布配置", None, None)
            .await
            .unwrap();
        let ap2_id = ap2["approval_id"].as_str().unwrap().to_string();
        let ap2_ref = ap2["short_ref"].as_str().unwrap().to_string();
        let ap2_tid = ap2["task_id"].as_str().unwrap().to_string();
        assert!(orch.tool_cancel_task("dm:mafty", &ap2_ref).await.is_err());
        let view = orch.desktop_review(&ap2_id).unwrap();
        orch.desktop_decide(&ap2_id, view["code"].as_str().unwrap(), false)
            .await
            .unwrap();
        assert_eq!(store.get_task(&ap2_tid).unwrap().status, "cancelled");
        assert_eq!(store.get_approval(&ap2_id).unwrap().status, "rejected");
        assert!(store.list_approvals(Some("pending")).is_empty());

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn friendly_names_eliminate_wecom_ids_across_ingest_prompt_history_and_notices() {
        let (orch, store, _memory, _workers, tmp) =
            test_orchestrator_with(Arc::new(FixedSkillDistiller));
        let mut settings = store.load_settings();
        settings.bot_name = "哈罗".into();
        settings.owner_display_name = "老板".into();
        settings.owner_user_ids = vec!["wo7Vv_OWNER_9988".into()];
        settings.bots[0].channels.clear();
        settings.bots[0].owner_user_ids = vec!["wo7Vv_OWNER_9988".into()];
        settings.ensure_bots();
        settings.bots[0].channels[0]
            .window_configs
            .push(haro_core::ChannelWindowConfig {
                session_key: "group:wr888_TECH_4321".into(),
                reply_mode: None,
                permission_group_id: Some(haro_core::READONLY_GROUP_ID.into()),
            });
        store.save_settings(&settings).unwrap();

        // 1. 模拟企微收信：协议未带名字（sender_name 为空）
        let owner_res = orch
            .ingest(
                haro_core::InboundMessage {
                    images: vec![],
                    attachments: vec![],
                    quote: None,
                    direct_sent_ms: None,
                    msg_uid: "in-owner-1".into(),
                    channel: "wecom".into(),
                    bot_id: Some(settings.bots[0].id.clone()),
                channel_id: None,
                    chat_type: ChatType::Dm,
                    chat_id: "wo7Vv_OWNER_9988".into(),
                    sender_id: "wo7Vv_OWNER_9988".into(),
                    sender_name: String::new(),
                    content: "帮我看看今天进度".into(),
                    is_mentioned: true,
                    explicit_trust_tier: None,
                    chat_display_name: None,
                },
                false,
            )
            .await;
        assert_eq!(owner_res["status"], "scheduled");

        let group_res = orch
            .ingest(
                haro_core::InboundMessage {
                    images: vec![],
                    attachments: vec![],
                    quote: None,
                    direct_sent_ms: None,
                    msg_uid: "in-group-1".into(),
                    channel: "wecom".into(),
                    bot_id: Some(settings.bots[0].id.clone()),
                channel_id: None,
                    chat_type: ChatType::Group,
                    chat_id: "wr888_TECH_4321".into(),
                    sender_id: "wo999_USER_7766".into(),
                    sender_name: String::new(),
                    content: "@哈罗 今天发版窗口是什么时候".into(),
                    is_mentioned: true,
                    explicit_trust_tier: Some(TrustTier::Internal),
                    chat_display_name: None,
                },
                false,
            )
            .await;
        assert_eq!(group_res["status"], "scheduled");

        let owner_sess = store.get_session("dm:wo7Vv_OWNER_9988").unwrap();
        let group_sess = store.get_session("group:wr888_TECH_4321").unwrap();
        assert_eq!(owner_sess.display_name, "老板");
        assert_eq!(group_sess.display_name, "内部群 · 尾号4321");

        let owner_msgs = store.recent_messages(Some("dm:wo7Vv_OWNER_9988"), 10);
        assert_eq!(owner_msgs[0].sender_name, "老板");
        let group_msgs = store.recent_messages(Some("group:wr888_TECH_4321"), 10);
        assert_eq!(group_msgs[0].sender_name, "私聊用户 · 尾号7766");

        // 2. 群内贴黑板报 + 主人私聊 build_prompt 不露出 group:wr... 或 wo7Vv_...
        orch.tool_add_bulletin("group:wr888_TECH_4321", "今晚 20:00 发布").unwrap();
        let (prompt, _) = orch.build_prompt(&settings.bots[0], &owner_sess, &owner_msgs);
        assert!(prompt.contains("[内部群 · 尾号4321] 今晚 20:00 发布"));
        assert!(!prompt.contains("[group:wr888_TECH_4321]"));
        assert!(!prompt.contains("[wo7Vv_OWNER_9988]:"));
        assert!(prompt.contains("[老板]: 帮我看看今天进度"));

        // 3. 检索历史返回友好字段，无裸 ID
        let hist = orch.tool_search_history("dm:wo7Vv_OWNER_9988", "发版").unwrap();
        assert_eq!(hist["count"], 1);
        assert_eq!(hist["items"][0]["sender_display_name"], "私聊用户 · 尾号7766");
        assert_eq!(hist["items"][0]["session_display_name"], "内部群 · 尾号4321");

        // 4. 主人通过工具起备注，历史搜索与群名立即同步更新
        assert!(orch
            .tool_set_contact_alias("group:wr888_TECH_4321", "group:wr888_TECH_4321", "禁止跨权", None)
            .is_err());
        orch.tool_set_contact_alias("dm:wo7Vv_OWNER_9988", "group:wr888_TECH_4321", "研发交付群", None)
            .unwrap();
        orch.tool_set_contact_alias("dm:wo7Vv_OWNER_9988", "wo999_USER_7766", "研发老张", None)
            .unwrap();

        let hist_after = orch.tool_search_history("dm:wo7Vv_OWNER_9988", "发版").unwrap();
        assert_eq!(hist_after["items"][0]["sender_display_name"], "研发老张");
        assert_eq!(hist_after["items"][0]["session_display_name"], "研发交付群");

        // 5. 高危审批与自进化通知不露 AP- / SK- / T-2026... / 英文动作名
        let ap_res = orch
            .tool_request_approval(
                "dm:wo7Vv_OWNER_9988",
                "deploy",
                "发布新版本",
                "发布 prod",
                None,
                None,
            )
            .await
            .unwrap();
        let ap_id = ap_res["approval_id"].as_str().unwrap().to_string();
        orch.desktop_decide(
            &ap_id,
            orch.desktop_review(&ap_id).unwrap()["code"]
                .as_str()
                .unwrap(),
            false,
        )
        .await
        .unwrap();

        let dm_after_ap = store.recent_messages(Some("dm:wo7Vv_OWNER_9988"), 10);
        let ap_notice = dm_after_ap
            .iter()
            .find(|m| m.content.contains("【待你拍板"))
            .unwrap();
        assert!(!ap_notice.content.contains(&ap_id));
        assert!(ap_notice.content.contains("生产环境发布"));
        assert!(ap_notice.content.contains("#1"));

        let rej_notice = dm_after_ap
            .iter()
            .find(|m| m.content.contains("【审批已驳回】"))
            .unwrap();
        assert!(!rej_notice.content.contains(&ap_id));
        assert!(rej_notice.content.contains("生产环境发布"));

        // 6. 本地联调发送固定名称("本地测试")时，绝不能污染真实联系人 contacts 或篡改主人称呼
        let sim_res = orch
            .ingest(
                haro_core::InboundMessage {
                    images: vec![],
                    attachments: vec![],
                    quote: None,
                    direct_sent_ms: None,
                    msg_uid: "sim-pollute-guard-1".into(),
                    channel: "simulator".into(),
                    bot_id: Some(settings.bots[0].id.clone()),
                channel_id: None,
                    chat_type: ChatType::Group,
                    chat_id: "sim_local_test".into(),
                    sender_id: "wo7Vv_OWNER_9988".into(),
                    sender_name: "本地测试".into(),
                    content: "本地测试消息".into(),
                    is_mentioned: true,
                    explicit_trust_tier: Some(TrustTier::Owner),
                    chat_display_name: Some("本地测试窗口".into()),
                },
                false,
            )
            .await;
        assert_eq!(sim_res["status"], "scheduled");
        assert!(
            store.get_contact("wo7Vv_OWNER_9988").is_none(),
            "simulator must not pollute real owner contact"
        );
        assert!(
            store.get_contact("sim_local_test").is_none(),
            "simulator group must not pollute real contacts"
        );
        assert_eq!(
            store.get_session("dm:wo7Vv_OWNER_9988").unwrap().display_name,
            "老板"
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn orchestrator_provides_full_bootstrap_prompt_and_cancel_task_cancels_underlying_session() {
        struct CancelAwareHarness {
            captured_reqs: Arc<Mutex<Vec<TurnRequest>>>,
            cancelled_sessions: Arc<Mutex<Vec<String>>>,
            gate: Arc<Notify>,
        }

        #[async_trait]
        impl Harness for CancelAwareHarness {
            fn kind(&self) -> HarnessKind {
                HarnessKind::Antigravity
            }

            async fn probe(&self) -> HarnessInfo {
                HarnessInfo {
                    kind: HarnessKind::Antigravity,
                    display_name: "Antigravity".into(),
                    available: true,
                    app_installed: true,
                    binary_path: None,
                    version: Some("mock".into()),
                    capabilities: vec![],
                    models: vec![],
                    default_model: None,
                    model_source: "mock".into(),
                    models_live: false,
                    note: "mock".into(),
                }
            }

            async fn run_turn(&self, req: TurnRequest, hooks: TurnHooks) -> anyhow::Result<TurnResult> {
                self.captured_reqs.lock().unwrap().push(req.clone());
                if req.role == haro_harness::TurnRole::Worker {
                    if let Some(cb) = &hooks.on_session_ready {
                        cb("agy:worker-live-99".into());
                    }
                    self.gate.notified().await;
                    return Ok(TurnResult {
                        session_id: "agy:worker-live-99".into(),
                        reply_text: String::new(),
                        steps: 1,
                    });
                }
                Ok(TurnResult {
                    session_id: req
                        .existing_session_id
                        .unwrap_or_else(|| "agy:orch-1".into()),
                    reply_text: "收到，已处理".into(),
                    steps: 1,
                })
            }

            async fn cancel_session(&self, session_id: &str) -> anyhow::Result<()> {
                self.cancelled_sessions
                    .lock()
                    .unwrap()
                    .push(session_id.to_string());
                self.gate.notify_waiters();
                Ok(())
            }
        }

        let captured_reqs = Arc::new(Mutex::new(Vec::new()));
        let cancelled_sessions = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(Notify::new());
        let harness: Arc<dyn Harness> = Arc::new(CancelAwareHarness {
            captured_reqs: captured_reqs.clone(),
            cancelled_sessions: cancelled_sessions.clone(),
            gate: gate.clone(),
        });

        let (orch, store, _memory, workers, tmp) = test_orchestrator_with_harnesses(
            Arc::new(HeuristicOnlyDistiller),
            vec![harness],
        );

        let projects_dir = tmp.join("projects");
        let orch_ws = tmp.join("wecom-orchestrator-hub");
        let tasks_root = tmp.join("wecom-tasks");
        std::fs::create_dir_all(&projects_dir).unwrap();
        std::fs::create_dir_all(&orch_ws).unwrap();
        std::fs::create_dir_all(&tasks_root).unwrap();
        let orch_canon = orch_ws.canonicalize().unwrap();
        let tasks_canon = tasks_root.canonicalize().unwrap();

        std::fs::write(
            projects_dir.join("7be9cacd-3593-4029-9f9a-47fadc6fc148.json"),
            serde_json::json!({
                "id": "7be9cacd-3593-4029-9f9a-47fadc6fc148",
                "name": "哈罗中枢聊天会话",
                "projectResources": { "resources": [{ "folderUri": format!("file://{}", orch_canon.display()) }] }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            projects_dir.join("aaa46518-d49b-4180-8525-1277b5aa7f1f.json"),
            serde_json::json!({
                "id": "aaa46518-d49b-4180-8525-1277b5aa7f1f",
                "name": "哈罗中枢任务会话",
                "projectResources": { "resources": [{ "folderUri": format!("file://{}", tasks_canon.display()) }] }
            })
            .to_string(),
        )
        .unwrap();

        orch.set_antigravity_projects_dir(&projects_dir);
        workers.set_antigravity_projects_dir(&projects_dir);

        let mut settings = store.load_settings();
        settings.orchestrator_workspace = orch_ws.to_string_lossy().to_string();
        settings.tasks_workspace_root = tasks_root.to_string_lossy().to_string();
        settings.antigravity_project_id.clear();
        settings.tasks_project_id.clear();
        settings.bots[0].orchestrator_workspace = settings.orchestrator_workspace.clone();
        settings.bots[0].tasks_workspace_root = settings.tasks_workspace_root.clone();
        store.save_settings(&settings).unwrap();

        store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        store.update_session("dm:mafty", None, None, Some(Some("agy:existing-orch")));

        // 1. 续聊总管时必须同时携带增量 prompt 与完整人设兜底 new_session_prompt，且 project_id 锁定哈罗中枢聊天会话
        orch.ingest(
            haro_core::InboundMessage {
                images: vec![],
                attachments: vec![],
                quote: None,
                direct_sent_ms: None,
                msg_uid: "u-bootstrap-1".into(),
                channel: "simulator".into(),
                bot_id: Some(settings.bots[0].id.clone()),
                channel_id: None,
                chat_type: ChatType::Dm,
                chat_id: "mafty".into(),
                sender_id: "mafty".into(),
                sender_name: "主人".into(),
                content: "汇报一下进度".into(),
                is_mentioned: true,
                explicit_trust_tier: Some(TrustTier::Owner),
                chat_display_name: Some("主人".into()),
            },
            true,
        )
        .await;

        {
            let reqs = captured_reqs.lock().unwrap();
            assert_eq!(reqs.len(), 1);
            assert!(reqs[0].prompt.starts_with("【新消息】"));
            let full = reqs[0]
                .new_session_prompt
                .as_deref()
                .expect("followup orchestrator turn must include full bootstrap prompt");
            assert!(full.contains("窗口接待总管"));
            assert!(full.contains("【长期记忆】"));
            assert!(full.contains("汇报一下进度"));
            assert_eq!(
                reqs[0].project_id.as_deref(),
                Some("7be9cacd-3593-4029-9f9a-47fadc6fc148")
            );
            assert_eq!(
                reqs[0].default_project.as_ref().map(|p| p.name.as_str()),
                Some("哈罗中枢聊天会话")
            );
            assert_eq!(
                reqs[0]
                    .default_project
                    .as_ref()
                    .map(|p| p.legacy_names.clone()),
                Some(vec!["企微总管会话".to_string()])
            );
        }

        // 2. 派发后台任务并等待其记录 worker_session_id，随后调用 wecom_cancel_task 必须同步向底层发送 cancel_session
        let spawned = orch
            .tool_spawn_task("dm:mafty", "长时间排查任务", "执行检查", Some("antigravity"), None)
            .unwrap();
        let tid = spawned["task_id"].as_str().unwrap().to_string();
        for _ in 0..40 {
            if store
                .get_task(&tid)
                .and_then(|t| t.worker_session_id)
                .as_deref()
                == Some("agy:worker-live-99")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            store.get_task(&tid).unwrap().worker_session_id.as_deref(),
            Some("agy:worker-live-99")
        );

        orch.tool_cancel_task("dm:mafty", &tid).await.unwrap();
        assert_eq!(store.get_task(&tid).unwrap().status, "cancelled");
        assert_eq!(
            *cancelled_sessions.lock().unwrap(),
            vec!["agy:worker-live-99".to_string()]
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn orchestrator_persists_new_session_on_timeout_and_worker_steer_before_sid_preserves_full_prompt() {
        struct EarlyHookHarness {
            reqs: Arc<Mutex<Vec<TurnRequest>>>,
            worker_calls: Arc<Mutex<usize>>,
        }

        #[async_trait]
        impl Harness for EarlyHookHarness {
            fn kind(&self) -> HarnessKind {
                HarnessKind::Antigravity
            }

            async fn probe(&self) -> HarnessInfo {
                HarnessInfo {
                    kind: HarnessKind::Antigravity,
                    display_name: "Antigravity".into(),
                    available: true,
                    app_installed: true,
                    binary_path: None,
                    version: Some("mock".into()),
                    capabilities: vec![],
                    models: vec![],
                    default_model: None,
                    model_source: "mock".into(),
                    models_live: false,
                    note: "mock".into(),
                }
            }

            async fn run_turn(&self, req: TurnRequest, hooks: TurnHooks) -> anyhow::Result<TurnResult> {
                self.reqs.lock().unwrap().push(req.clone());
                if req.role == haro_harness::TurnRole::Orchestrator {
                    if let Some(cb) = &hooks.on_session_ready {
                        cb("agy:orch-persisted-early".into());
                    }
                    assert_eq!((req.hard_timeout_sec, req.idle_timeout_sec), (Some(600), Some(300)));
                    return Err(haro_harness::antigravity::ReplyTimeout.into());
                }
                let call_idx = {
                    let mut n = self.worker_calls.lock().unwrap();
                    *n += 1;
                    *n
                };
                if call_idx == 1 {
                    // 第一次被 steer 打断，且尚未产生 session_id（模拟建会话刚完成前即被打断）
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    return Ok(TurnResult {
                        session_id: String::new(),
                        reply_text: String::new(),
                        steps: 0,
                    });
                }
                Ok(TurnResult {
                    session_id: "agy:worker-after-early-steer".into(),
                    reply_text: "完成纠偏任务".into(),
                    steps: 1,
                })
            }
        }

        let reqs = Arc::new(Mutex::new(Vec::new()));
        let worker_calls = Arc::new(Mutex::new(0));
        let harness: Arc<dyn Harness> = Arc::new(EarlyHookHarness {
            reqs: reqs.clone(),
            worker_calls,
        });
        let (orch, store, _memory, _workers, tmp) = test_orchestrator_with_harnesses(
            Arc::new(HeuristicOnlyDistiller),
            vec![harness],
        );

        store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        store.update_session("dm:mafty", None, None, Some(Some("agy:orch-dead-old")));

        // 1. 即使总管本轮最终报错/超时，on_session_ready 也必须先持久化重建后的新 session_id
        orch.ingest(
            haro_core::InboundMessage {
                images: vec![],
                attachments: vec![],
                quote: None,
                direct_sent_ms: None,
                msg_uid: "u-early-1".into(),
                channel: "simulator".into(),
                bot_id: None,
                channel_id: None,
                chat_type: ChatType::Dm,
                chat_id: "mafty".into(),
                sender_id: "mafty".into(),
                sender_name: "主人".into(),
                content: "触发一次超时".into(),
                is_mentioned: true,
                explicit_trust_tier: Some(TrustTier::Owner),
                chat_display_name: Some("主人".into()),
            },
            true,
        )
        .await;
        assert_eq!(
            store.get_session("dm:mafty").unwrap().harness_session_id.as_deref(),
            Some("agy:orch-persisted-early")
        );

        let messages = store.recent_messages(Some("dm:mafty"), 10);
        assert!(messages.iter().any(|m| m.direction == "out"
            && m.content.contains("等待回复超时") && !m.content.contains("不可用")));

        // 2. Worker 在尚未产生 session_id 前被 steer 打断，下一轮仍应以完整提示词而非增量续发启动
        let spawned = orch
            .tool_spawn_task("dm:mafty", "早期纠偏任务", "原始步骤一", Some("antigravity"), None)
            .unwrap();
        let tid = spawned["task_id"].as_str().unwrap().to_string();
        tokio::time::sleep(Duration::from_millis(20)).await;
        orch.tool_steer_task("dm:mafty", &tid, "改用步骤二")
            .unwrap();

        for _ in 0..50 {
            if store.get_task(&tid).unwrap().status == "done" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(store.get_task(&tid).unwrap().status, "done");

        {
            let captured = reqs.lock().unwrap();
            let worker_reqs: Vec<&TurnRequest> = captured
                .iter()
                .filter(|r| r.role == haro_harness::TurnRole::Worker)
                .collect();
            assert_eq!(worker_reqs.len(), 2);
            assert!(worker_reqs[1].existing_session_id.is_none());
            assert!(worker_reqs[1].prompt.contains("你是数字员工派出的独立执行子会话"));
            assert!(worker_reqs[1].prompt.contains("原始步骤一"));
            assert!(worker_reqs[1].prompt.contains("改用步骤二"));
        }

        // 3. 若在 create_conversation 返回并触发 on_session_ready 前任务已被中止，不得覆写 "已被中止" 文案
        struct LateSidAfterCancelHarness;
        #[async_trait]
        impl Harness for LateSidAfterCancelHarness {
            fn kind(&self) -> HarnessKind {
                HarnessKind::Antigravity
            }
            async fn probe(&self) -> HarnessInfo {
                HarnessInfo {
                    kind: HarnessKind::Antigravity,
                    display_name: "Antigravity".into(),
                    available: true,
                    app_installed: true,
                    binary_path: None,
                    version: None,
                    capabilities: vec![],
                    models: vec![],
                    default_model: None,
                    model_source: "mock".into(),
                    models_live: false,
                    note: "mock".into(),
                }
            }
            async fn run_turn(&self, _req: TurnRequest, hooks: TurnHooks) -> anyhow::Result<TurnResult> {
                tokio::time::sleep(Duration::from_millis(60)).await;
                if let Some(cb) = &hooks.on_session_ready {
                    cb("agy:late-after-cancel".into());
                }
                Ok(TurnResult {
                    session_id: "agy:late-after-cancel".into(),
                    reply_text: String::new(),
                    steps: 0,
                })
            }
        }
        let (orch2, store2, _m2, _w2, tmp2) = test_orchestrator_with_harnesses(
            Arc::new(HeuristicOnlyDistiller),
            vec![Arc::new(LateSidAfterCancelHarness)],
        );
        store2
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        let sp2 = orch2
            .tool_spawn_task("dm:mafty", "竞态取消测试", "执行", Some("antigravity"), None)
            .unwrap();
        let tid2 = sp2["task_id"].as_str().unwrap().to_string();
        tokio::time::sleep(Duration::from_millis(20)).await;
        orch2.tool_cancel_task("dm:mafty", &tid2).await.unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        let final_t2 = store2.get_task(&tid2).unwrap();
        assert_eq!(final_t2.status, "cancelled");
        assert_eq!(final_t2.progress_note, "已被中止");
        assert_eq!(final_t2.worker_session_id.as_deref(), Some("agy:late-after-cancel"));

        let _ = std::fs::remove_dir_all(tmp2);
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn owner_turn_lease_is_scoped_to_non_relay_owner_dm_and_dropped_on_completion() {
        let leases_seen_mid_turn = Arc::new(Mutex::new(Vec::<(String, bool, bool)>::new()));
        let leases_seen_clone = leases_seen_mid_turn.clone();
        let leases_holder: Arc<Mutex<Option<OwnerTurnLeases>>> = Arc::new(Mutex::new(None));
        let holder_clone = leases_holder.clone();
        let handler: MockTurnHandler = Arc::new(move |req| {
            let holder = holder_clone.clone();
            let seen = leases_seen_clone.clone();
            Box::pin(async move {
                let has_tag = req.tags.iter().any(|t| t == "haro-owner-access");
                let token = req
                    .prompt
                    .lines()
                    .find_map(|line| line.strip_prefix("owner_turn_token="))
                    .map(str::to_string);
                let sk = req.tags.get(2).cloned().unwrap_or_default();
                let lease_valid = if let Some(leases) = holder.lock().unwrap().as_ref() {
                    verify_owner_turn_lease(leases, &sk, token.as_deref())
                } else {
                    false
                };
                seen.lock().unwrap().push((sk, has_tag, lease_valid));
                Ok(TurnResult {
                    session_id: "agy:lease-check".into(),
                    reply_text: "ok".into(),
                    steps: 1,
                })
            })
        });
        let (orch, store, _mem, _workers, tmp) = test_orchestrator_with_harnesses(
            Arc::new(HeuristicOnlyDistiller),
            vec![Arc::new(MockHarness::new(HarnessKind::Antigravity, handler))],
        );
        let leases = orch.owner_turn_leases();
        *leases_holder.lock().unwrap() = Some(leases);

        let mut settings = store.load_settings();
        settings.owner_user_ids = vec!["owner".into()];
        settings.bots.clear();
        settings.ensure_bots();
        let bot = &settings.bots[0];
        let owner_dm = store
            .ensure_session("dm:owner", ChatType::Dm, "owner", "主人", TrustTier::Owner)
            .unwrap();
        let ext_dm = store
            .ensure_session("dm:ext", ChatType::Dm, "ext", "客户", TrustTier::External)
            .unwrap();
        let owner_group = store
            .ensure_session("group:rd", ChatType::Group, "rd", "研发群", TrustTier::Owner)
            .unwrap();
        let sample = vec![Message {
            id: 1,
            msg_uid: "u1".into(),
            channel: "wecom_bot".into(),
            bot_id: "bot-wecom-main".into(),
            chat_type: ChatType::Dm,
            chat_id: "owner".into(),
            session_key: "dm:owner".into(),
            sender_id: "owner".into(),
            sender_name: "主人".into(),
            direction: "in".into(),
            content: "查下故事".into(),
            is_mentioned: true,
            created_at: 1,
            msg_type: "text".into(),
            media_meta: None,
        }];

        orch.ask_orchestrator_harness(&settings, bot, &owner_dm, &sample, false)
            .await
            .unwrap();
        assert!(!orch.has_active_owner_lease("dm:owner"));

        orch.ask_orchestrator_harness(&settings, bot, &ext_dm, &sample, false)
            .await
            .unwrap();
        orch.ask_orchestrator_harness(&settings, bot, &owner_group, &sample, false)
            .await
            .unwrap();

        {
            let _relay = orch.enter_relay_turn("dm:owner", "T-relay");
            orch.ask_orchestrator_harness(&settings, bot, &owner_dm, &sample, false)
                .await
                .unwrap();
        }

        let obs = leases_seen_mid_turn.lock().unwrap().clone();
        assert_eq!(
            obs,
            vec![
                ("dm:owner".into(), true, true),
                ("dm:ext".into(), false, false),
                ("group:rd".into(), false, false),
                ("dm:owner".into(), false, false),
            ]
        );
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn owner_dm_prompts_enforce_five_granularity_rules_and_isolate_non_owner_turns() {
        let seen = Arc::new(Mutex::new(Vec::<TurnRequest>::new()));
        let seen_cap = seen.clone();
        let handler: MockTurnHandler = Arc::new(move |req| {
            let seen_cap = seen_cap.clone();
            Box::pin(async move {
                seen_cap.lock().unwrap().push(req);
                Ok(TurnResult {
                    session_id: "agy-session-rules".into(),
                    reply_text: "ok".into(),
                    steps: 1,
                })
            })
        });
        let (orch, store, _mem, _workers, tmp) = test_orchestrator_with_harnesses(
            Arc::new(HeuristicOnlyDistiller),
            vec![Arc::new(MockHarness::new(HarnessKind::Antigravity, handler))],
        );
        let mut settings = store.load_settings();
        settings.owner_user_ids = vec!["owner".into()];
        settings.bots.clear();
        settings.ensure_bots();
        let bot = &settings.bots[0];

        store
            .ensure_session("dm:owner", ChatType::Dm, "owner", "主人", TrustTier::Owner)
            .unwrap();
        store
            .ensure_session("group:rd", ChatType::Group, "rd", "研发群", TrustTier::Internal)
            .unwrap();
        store
            .ensure_session("dm:ext", ChatType::Dm, "ext", "客户", TrustTier::External)
            .unwrap();

        let owner_sess = store.get_session("dm:owner").unwrap();
        let internal_sess = store.get_session("group:rd").unwrap();
        let ext_sess = store.get_session("dm:ext").unwrap();
        let sample = vec![Message {
            id: 1,
            msg_uid: "u1".into(),
            channel: "wecom_bot".into(),
            bot_id: "bot-wecom-main".into(),
            chat_type: ChatType::Dm,
            chat_id: "owner".into(),
            session_key: "dm:owner".into(),
            sender_id: "u1".into(),
            sender_name: "主人".into(),
            direction: "in".into(),
            content: "帮我看看看板怎么拆更清楚".into(),
            is_mentioned: true,
            created_at: 1,
            msg_type: "text".into(),
            media_meta: None,
        }];

        // 1. Bootstrap turn on Owner DM includes all 5 granularity rules + catalog context
        orch.ask_orchestrator_harness(&settings, bot, &owner_sess, &sample, false)
            .await
            .unwrap();
        // 2. Follow-up turn on Owner DM (with existing session id) keeps rules in both followup & catalog block
        let owner_followup = store.get_session("dm:owner").unwrap();
        assert!(owner_followup.harness_session_id.is_some());
        orch.ask_orchestrator_harness(&settings, bot, &owner_followup, &sample, false)
            .await
            .unwrap();
        // 3. Internal & External turns must NOT leak owner catalog prompts or owner-only granularity rules
        orch.ask_orchestrator_harness(&settings, bot, &internal_sess, &sample, false)
            .await
            .unwrap();
        orch.ask_orchestrator_harness(&settings, bot, &ext_sess, &sample, false)
            .await
            .unwrap();

        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 4);

        let owner_boot = &reqs[0].prompt;
        assert!(owner_boot.contains("主题（Theme）极简原则"));
        assert!(owner_boot.contains("持续演进的大能力线（通常承载 5～15 个任务）"));
        assert!(owner_boot.contains("无中转档直建有意义新史诗"));
        assert!(!owner_boot.contains("或通用协作史诗"));
        assert!(owner_boot.contains("「先搜后建」强自检"));
        assert!(owner_boot.contains("classification.reason"));
        assert!(owner_boot.contains("theme-haro"));

        let owner_cont = &reqs[1].prompt;
        assert!(owner_cont.contains("严守主题极简绝不凑数"));
        assert!(owner_cont.contains("直接按真实事项新建有意义的新史诗"));
        assert!(!owner_cont.contains("单次零碎事不单开空史诗"));
        assert!(owner_cont.contains("5~15 个任务"));
        assert!(owner_cont.contains("先搜后建"));

        for leaked_check in [&reqs[2].prompt, &reqs[3].prompt] {
            assert!(!leaked_check.contains("派单分类五项颗粒度标尺"));
            assert!(!leaked_check.contains("wecom_find_epics"));
            assert!(!leaked_check.contains("theme-haro"));
        }

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn relay_lock_wait_does_not_starve_model_budget_and_timeout_cancels_only_own_session() {
        struct RelayMockHarness {
            seen_hard_timeouts: Arc<Mutex<Vec<Option<u64>>>>,
            cancelled_sids: Arc<Mutex<Vec<String>>>,
            delay_ms: u64,
        }
        #[async_trait]
        impl Harness for RelayMockHarness {
            fn kind(&self) -> HarnessKind {
                HarnessKind::Antigravity
            }
            async fn probe(&self) -> HarnessInfo {
                HarnessInfo {
                    kind: HarnessKind::Antigravity,
                    display_name: "Antigravity".into(),
                    available: true,
                    app_installed: true,
                    binary_path: None,
                    version: None,
                    capabilities: vec![],
                    models: vec![],
                    default_model: None,
                    model_source: "mock".into(),
                    models_live: false,
                    note: "mock".into(),
                }
            }
            async fn run_turn(&self, req: TurnRequest, _hooks: TurnHooks) -> anyhow::Result<TurnResult> {
                self.seen_hard_timeouts
                    .lock()
                    .unwrap()
                    .push(req.hard_timeout_sec);
                tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
                Ok(TurnResult {
                    session_id: req
                        .existing_session_id
                        .unwrap_or_else(|| "agy:orch-relay-1".into()),
                    reply_text: "汇报完成".into(),
                    steps: 1,
                })
            }
            async fn cancel_session(&self, session_id: &str) -> anyhow::Result<()> {
                self.cancelled_sids
                    .lock()
                    .unwrap()
                    .push(session_id.to_string());
                Ok(())
            }
        }

        // 场景 A：session_lock 排队 1.2s（超过 1s 的总管汇报预算）后，释放锁仍应保留完整 1s 模型执行预算，且不误取消锁持有者
        let seen_timeouts = Arc::new(Mutex::new(Vec::new()));
        let cancelled = Arc::new(Mutex::new(Vec::new()));
        let (orch, store, _mem, _workers, tmp1) = test_orchestrator_with_harnesses(
            Arc::new(HeuristicOnlyDistiller),
            vec![Arc::new(RelayMockHarness {
                seen_hard_timeouts: seen_timeouts.clone(),
                cancelled_sids: cancelled.clone(),
                delay_ms: 150,
            })],
        );
        let mut settings = store.load_settings();
        settings.orchestrator_relay_timeout_sec = 1;
        settings.ensure_bots();
        store.save_settings(&settings).unwrap();
        let bot = settings.bots[0].clone();

        store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        store.update_session("dm:mafty", None, None, Some(Some("agy:orch-holder")));
        let sess = store.get_session("dm:mafty").unwrap();

        let task = store
            .create_task(
                "T-relay-wait",
                "锁排队不挤压预算测试",
                "任务内容",
                "owner_only",
                HarnessKind::Codex,
                tmp1.to_str().unwrap(),
                "dm:mafty",
                "done",
                "",
            )
            .unwrap();
        let info = TaskCompletionInfo {
            task_id: task.task_id.clone(),
            steps: 2,
            elapsed_sec: 1.0,
        };

        let lock = orch.session_lock("dm:mafty");
        let guard = lock.lock().await;
        let orch_clone = orch.clone();
        let settings_c = settings.clone();
        let bot_c = bot.clone();
        let sess_c = sess.clone();
        let task_c = task.clone();
        let info_c = info.clone();
        let relay_handle = tokio::spawn(async move {
            orch_clone
                .relay_task_completion_to_orchestrator(
                    &settings_c,
                    &bot_c,
                    &sess_c,
                    &task_c,
                    "已完成",
                    &info_c,
                    &[],
                    false,
                )
                .await
        });

        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(
            cancelled.lock().unwrap().is_empty(),
            "waiting for session_lock must NOT trigger cancel_session on holder"
        );
        drop(guard);

        let relay_res = relay_handle.await.unwrap();
        assert!(
            matches!(relay_res, Ok(crate::orchestrator::RelayDelivery::Text(ref t)) if t == "汇报完成"),
            "expected successful relay after lock release, got {:?}",
            relay_res.err()
        );
        assert_eq!(seen_timeouts.lock().unwrap().as_slice(), &[Some(1)]);
        assert!(cancelled.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(tmp1);

        // 场景 B：模型执行真正超过 1s 时，仅补发对本轮总管会话的取消请求，不波及无关会话
        let cancelled2 = Arc::new(Mutex::new(Vec::new()));
        let (orch2, store2, _mem2, _w2, tmp2) = test_orchestrator_with_harnesses(
            Arc::new(HeuristicOnlyDistiller),
            vec![Arc::new(RelayMockHarness {
                seen_hard_timeouts: Arc::new(Mutex::new(Vec::new())),
                cancelled_sids: cancelled2.clone(),
                delay_ms: 3000,
            })],
        );
        let mut settings2 = store2.load_settings();
        settings2.orchestrator_relay_timeout_sec = 1;
        settings2.ensure_bots();
        store2.save_settings(&settings2).unwrap();
        let bot2 = settings2.bots[0].clone();

        store2
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        store2.update_session("dm:mafty", None, None, Some(Some("agy:orch-timed-out")));
        let sess2 = store2.get_session("dm:mafty").unwrap();
        let task2 = store2
            .create_task(
                "T-relay-timeout",
                "超时取消测试",
                "内容",
                "owner_only",
                HarnessKind::Codex,
                tmp2.to_str().unwrap(),
                "dm:mafty",
                "done",
                "",
            )
            .unwrap();
        let info2 = TaskCompletionInfo {
            task_id: task2.task_id.clone(),
            steps: 1,
            elapsed_sec: 0.5,
        };

        let res2 = orch2
            .relay_task_completion_to_orchestrator(
                &settings2,
                &bot2,
                &sess2,
                &task2,
                "已完成",
                &info2,
                &[],
                false,
            )
            .await;
        let err = match res2 {
            Err(e) => e,
            Ok(_) => panic!("expected relay execution timeout"),
        };
        assert!(err.contains("超过 1 秒超时"), "got: {err}");
        assert_eq!(
            cancelled2.lock().unwrap().as_slice(),
            &["agy:orch-timed-out".to_string()]
        );
        let _ = std::fs::remove_dir_all(tmp2);
    }

    #[tokio::test]
    async fn multi_bot_messages_persist_bot_id_on_inbound_and_replies_across_restart() {
        let dir = std::env::temp_dir().join(format!("hub-botid-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Store::open(&dir.join("state.db")).unwrap());
        let settings = AppSettings {
            bots: vec![
                haro_core::BotProfile {
                    id: "bot-alpha".into(),
                    name: "阿尔法".into(),
                    channel: haro_core::ChannelKind::WeCom,
                    enabled: true,
                    app_id: "a1".into(),
                    secret: "s1".into(),
                    owner_user_ids: vec!["mafty".into()],
                    orchestrator_harness: HarnessKind::Antigravity,
                    orchestrator_model: None,
                    orchestrator_reasoning_effort: None,
                    workspace_root: String::new(),
                    orchestrator_workspace: dir.to_string_lossy().into(),
                    default_worker_harness: HarnessKind::Antigravity,
                    default_worker_model: None,
                    default_worker_reasoning_effort: None,
                    tasks_workspace_root: dir.to_string_lossy().into(),
                    repositories_root: String::new(),
                    routing_rules: vec![],
                channels: vec![],
                channels_initialized: false,
                permission_groups: vec![],
                },
                haro_core::BotProfile {
                    id: "bot-beta".into(),
                    name: "贝塔".into(),
                    channel: haro_core::ChannelKind::WeCom,
                    enabled: true,
                    app_id: "a2".into(),
                    secret: "s2".into(),
                    owner_user_ids: vec!["mafty".into()],
                    orchestrator_harness: HarnessKind::Antigravity,
                    orchestrator_model: None,
                    orchestrator_reasoning_effort: None,
                    workspace_root: String::new(),
                    orchestrator_workspace: dir.to_string_lossy().into(),
                    default_worker_harness: HarnessKind::Antigravity,
                    default_worker_model: None,
                    default_worker_reasoning_effort: None,
                    tasks_workspace_root: dir.to_string_lossy().into(),
                    repositories_root: String::new(),
                    routing_rules: vec![],
                channels: vec![],
                channels_initialized: false,
                permission_groups: vec![],
                },
            ],
            ..Default::default()
        };
        store.save_settings(&settings).unwrap();

        let mem = Arc::new(MemoryStore::new(dir.join("MEMORY.md"), dir.join("skills")));
        let bus = EventBus::new(64);

        {
            let mut reg = HarnessRegistry::with_defaults();
            reg.register(MockHarness::static_reply(
                HarnessKind::Antigravity,
                "收到，我是贝塔",
            ));
            let channels = ChannelManager::new();
            let workers = WorkerPool::new(store.clone(), mem.clone(), reg.clone(), bus.clone());
            let evo = EvolutionEngine::new(store.clone(), mem.clone(), bus.clone());
            let orch = Orchestrator::new(store.clone(), mem.clone(), reg, channels, workers, evo, bus.clone());

            let res = orch
                .ingest(
                    haro_core::InboundMessage {
                        images: vec![],
                        attachments: vec![],
                        quote: None,
                        direct_sent_ms: None,
                        msg_uid: "in-beta-1".into(),
                        channel: "wecom".into(),
                        bot_id: Some("bot-beta".into()),
                channel_id: None,
                        chat_type: ChatType::Dm,
                        chat_id: "mafty".into(),
                        sender_id: "mafty".into(),
                        sender_name: "主人".into(),
                        content: "你好贝塔".into(),
                        is_mentioned: true,
                        explicit_trust_tier: Some(TrustTier::Owner),
                        chat_display_name: None,
                    },
                    true,
                )
                .await;
            assert_eq!(res["status"], "processed");
        }

        // 模拟服务重启：新建 Orchestrator（内存 session_bots 为空），再次给该会话发送图片/回复，应从 DB 恢复 bot-beta
        let img_path = dir.join("bot_beta.png");
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&[0u8; 17]);
        std::fs::write(&img_path, png).unwrap();

        let reg2 = HarnessRegistry::with_defaults();
        let channels2 = ChannelManager::new();
        let workers2 = WorkerPool::new(store.clone(), mem.clone(), reg2.clone(), bus.clone());
        let evo2 = EvolutionEngine::new(store.clone(), mem.clone(), bus.clone());
        let orch2 = Orchestrator::new(store.clone(), mem.clone(), reg2, channels2.clone(), workers2, evo2, bus.clone());

        store
            .ensure_session("dm:sim_beta", ChatType::Dm, "sim_beta", "模拟贝塔", TrustTier::Owner)
            .unwrap();
        store
            .insert_message_for_bot(
                "in-sim-beta",
                "simulator",
                "bot-beta",
                ChatType::Dm,
                "sim_beta",
                "dm:sim_beta",
                "sim_beta",
                "模拟主人",
                "in",
                "发一张预览图",
                true,
            )
            .unwrap();
        let img_res = orch2
            .tool_send_image("dm:sim_beta", img_path.to_str().unwrap(), Some("贝塔出图"))
            .await
            .unwrap();
        let img_uid = img_res["msg_uid"].as_str().unwrap();
        assert_eq!(store.get_message_by_uid(img_uid).unwrap().bot_id, "bot-beta");

        // 重启后真实企微会话（非 sim_）未再入站前调用 tool_send_image，必须在调通道前就完成 bot-beta 路由绑定
        store
            .ensure_session("dm:real_beta", ChatType::Dm, "real_beta", "真贝塔好友", TrustTier::Owner)
            .unwrap();
        store
            .insert_message_for_bot(
                "in-real-beta",
                "wecom",
                "bot-beta",
                ChatType::Dm,
                "real_beta",
                "dm:real_beta",
                "real_beta",
                "真贝塔好友",
                "in",
                "历史归属贝塔",
                true,
            )
            .unwrap();
        let _ = orch2
            .tool_send_image("dm:real_beta", img_path.to_str().unwrap(), None)
            .await;
        assert_eq!(
            channels2.session_bot_id("dm:real_beta").as_deref(),
            Some("bot-beta")
        );

        // 全新会话 notify_owner_dm 必须先绑定主机器人 bot-alpha 进通道映射，再发消息并落库 bot-alpha
        let fresh_dir = dir.join("fresh");
        std::fs::create_dir_all(&fresh_dir).unwrap();
        let fresh_store = Arc::new(Store::open(&fresh_dir.join("state.db")).unwrap());
        fresh_store.save_settings(&settings).unwrap();
        let fresh_mem = Arc::new(MemoryStore::new(fresh_dir.join("MEMORY.md"), fresh_dir.join("skills")));
        let fresh_bus = EventBus::new(16);
        let fresh_reg = HarnessRegistry::with_defaults();
        let fresh_channels = ChannelManager::new();
        let fresh_workers = WorkerPool::new(fresh_store.clone(), fresh_mem.clone(), fresh_reg.clone(), fresh_bus.clone());
        let fresh_evo = EvolutionEngine::new(fresh_store.clone(), fresh_mem.clone(), fresh_bus.clone());
        let fresh_orch = Orchestrator::new(
            fresh_store.clone(),
            fresh_mem,
            fresh_reg,
            fresh_channels.clone(),
            fresh_workers,
            fresh_evo,
            fresh_bus,
        );
        fresh_orch.notify_owner_dm("主机器人巡检通知").await;
        assert_eq!(
            fresh_channels.session_bot_id("dm:mafty").as_deref(),
            Some("bot-alpha")
        );
        let alpha_msgs = fresh_store
            .query_messages_window(Some("dm:mafty"), Some("bot-alpha"), None, None, None, None, None, None, None, 480, 10)
            .unwrap();
        assert_eq!(alpha_msgs.items.len(), 1);
        assert_eq!(alpha_msgs.items[0].bot_id, "bot-alpha");

        let beta_msgs = store
            .query_messages_window(None, Some("bot-beta"), None, None, None, None, None, None, None, 480, 50)
            .unwrap();
        assert!(beta_msgs.items.len() >= 3);
        assert!(beta_msgs.items.iter().all(|m| m.bot_id == "bot-beta"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn mcp_upgrade_triggers_one_shot_smooth_handover_with_continuity_and_cooldown() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        struct McpUpgradeMockHarness {
            reqs: Arc<Mutex<Vec<TurnRequest>>>,
            archived_sids: Arc<Mutex<Vec<String>>>,
            mcp_fresh: Arc<AtomicBool>,
            fresh_checks: Arc<AtomicUsize>,
            fail_next_turn: Arc<AtomicBool>,
            next_new_sid: Arc<Mutex<String>>,
        }

        #[async_trait]
        impl Harness for McpUpgradeMockHarness {
            fn kind(&self) -> HarnessKind {
                HarnessKind::Antigravity
            }

            async fn probe(&self) -> HarnessInfo {
                HarnessInfo {
                    kind: HarnessKind::Antigravity,
                    display_name: "Antigravity".into(),
                    available: true,
                    app_installed: true,
                    binary_path: None,
                    version: Some("mock".into()),
                    capabilities: vec![],
                    models: vec![],
                    default_model: None,
                    model_source: "mock".into(),
                    models_live: false,
                    note: "mock".into(),
                }
            }

            async fn set_archived(&self, session_id: &str, archived: bool) -> anyhow::Result<()> {
                if archived {
                    self.archived_sids.lock().unwrap().push(session_id.to_string());
                }
                Ok(())
            }

            async fn ensure_mcp_tools_fresh(
                &self,
                _expected_sig: &str,
                _required_tools: &[&str],
                _force_refresh: bool,
            ) -> bool {
                self.fresh_checks.fetch_add(1, Ordering::SeqCst);
                self.mcp_fresh.load(Ordering::SeqCst)
            }

            async fn run_turn(&self, req: TurnRequest, hooks: TurnHooks) -> anyhow::Result<TurnResult> {
                self.reqs.lock().unwrap().push(req.clone());
                if self.fail_next_turn.swap(false, Ordering::SeqCst) {
                    anyhow::bail!("模拟新会话首轮失败");
                }
                let sid = req
                    .existing_session_id
                    .unwrap_or_else(|| self.next_new_sid.lock().unwrap().clone());
                if let Some(cb) = &hooks.on_session_ready {
                    cb(sid.clone());
                }
                Ok(TurnResult {
                    session_id: sid,
                    reply_text: "收到，已处理完成。".into(),
                    steps: 1,
                })
            }
        }

        let reqs = Arc::new(Mutex::new(Vec::new()));
        let archived_sids = Arc::new(Mutex::new(Vec::new()));
        let mcp_fresh = Arc::new(AtomicBool::new(false));
        let fresh_checks = Arc::new(AtomicUsize::new(0));
        let fail_next_turn = Arc::new(AtomicBool::new(false));
        let next_new_sid = Arc::new(Mutex::new("agy:upgraded-2".to_string()));

        let mock = Arc::new(McpUpgradeMockHarness {
            reqs: reqs.clone(),
            archived_sids: archived_sids.clone(),
            mcp_fresh: mcp_fresh.clone(),
            fresh_checks: fresh_checks.clone(),
            fail_next_turn: fail_next_turn.clone(),
            next_new_sid: next_new_sid.clone(),
        });

        let (orch, store, memory, _workers, tmp) =
            test_orchestrator_with_harnesses(Arc::new(HeuristicOnlyDistiller), vec![mock]);
        memory
            .append_lesson(MemorySection::OwnerOnly, "测试环境优先走隧道检查")
            .unwrap();
        store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        store.update_session("dm:mafty", None, None, Some(Some("agy:old-legacy-1")));
        store
            .insert_message(
                "hist-1",
                "wecom",
                ChatType::Dm,
                "mafty",
                "dm:mafty",
                "mafty",
                "主人",
                "in",
                "昨天聊过的时间轴排序方案",
                true,
            )
            .unwrap();
        store
            .create_task(
                "T-20261212-001-aaaa",
                "优化时间轴排序",
                "倒序排列时间轴",
                "owner_only",
                HarnessKind::Codex,
                tmp.to_str().unwrap(),
                "dm:mafty",
                "done",
                "完成",
            )
            .unwrap();
        store.update_task(
            "T-20261212-001-aaaa",
            Some("done"),
            Some("完成"),
            Some("已完成倒序排序优化"),
            None,
        );

        let inbound = |uid: &str, text: &str| InboundMessage {
            images: vec![],
            attachments: vec![],
            quote: None,
            direct_sent_ms: None,
            msg_uid: uid.into(),
            channel: "wecom".into(),
            bot_id: None,
                channel_id: None,
            chat_type: ChatType::Dm,
            chat_id: "mafty".into(),
            sender_id: "mafty".into(),
            sender_name: "主人".into(),
            content: text.into(),
            is_mentioned: true,
            explicit_trust_tier: Some(TrustTier::Owner),
            chat_display_name: None,
        };

        // 1. 宿主 MCP 尚未刷新就绪时，不轮换旧会话，避免无效重开
        orch.ingest(inbound("m-1", "先查下状态"), true).await;
        assert_eq!(reqs.lock().unwrap()[0].existing_session_id.as_deref(), Some("agy:old-legacy-1"));
        assert!(archived_sids.lock().unwrap().is_empty());
        assert!(store.get_session("dm:mafty").unwrap().mcp_schema_sig.is_none());

        // 2. MCP 刷新就绪，但新会话首次启动失败：回退保留旧会话且写入冷却期时间戳，短时间内不再重复轮换
        mcp_fresh.store(true, Ordering::SeqCst);
        fail_next_turn.store(true, Ordering::SeqCst);
        orch.ingest(inbound("m-2", "触发一次失败接力"), true).await;
        assert_eq!(reqs.lock().unwrap()[1].existing_session_id, None);
        let sess_after_fail = store.get_session("dm:mafty").unwrap();
        assert_eq!(sess_after_fail.harness_session_id.as_deref(), Some("agy:old-legacy-1"));
        assert!(sess_after_fail.mcp_relay_at.is_some());

        orch.ingest(inbound("m-3", "冷却期内再发一条"), true).await;
        assert_eq!(
            reqs.lock().unwrap()[2].existing_session_id.as_deref(),
            Some("agy:old-legacy-1")
        );

        // 3. 冷却期过后再次来消息：成功平滑接力到新会话，完整继承记忆/近况/近5任务，并归档旧会话
        let expired_ts = sess_after_fail.mcp_relay_at.unwrap() - 700_000;
        store.touch_session_mcp_relay_at("dm:mafty", expired_ts).unwrap();
        orch.ingest(inbound("m-4", "现在接替新工具继续干活"), true).await;

        let handover_req = reqs.lock().unwrap()[3].clone();
        assert_eq!(handover_req.existing_session_id, None);
        assert!(handover_req.prompt.contains("测试环境优先走隧道检查"));
        assert!(handover_req.prompt.contains("已完成倒序排序优化"));
        assert!(handover_req.prompt.contains("昨天聊过的时间轴排序方案"));
        assert!(handover_req.prompt.contains("总管会话平滑接力说明"));
        assert!(!handover_req.prompt.contains("agy:old-legacy-1"));

        let sess_after_handover = store.get_session("dm:mafty").unwrap();
        assert_eq!(
            sess_after_handover.harness_session_id.as_deref(),
            Some("agy:upgraded-2")
        );
        assert_eq!(
            sess_after_handover.mcp_schema_sig.as_deref(),
            Some(haro_core::mcp_schema::capability_signature().as_str())
        );
        assert_eq!(*archived_sids.lock().unwrap(), vec!["agy:old-legacy-1".to_string()]);

        // 4. 接力完成后后续消息不再重复校验或轮换
        let checks_before_followup = fresh_checks.load(Ordering::SeqCst);
        orch.ingest(inbound("m-5", "后续普通消息"), true).await;
        assert_eq!(
            reqs.lock().unwrap()[4].existing_session_id.as_deref(),
            Some("agy:upgraded-2")
        );
        assert_eq!(fresh_checks.load(Ordering::SeqCst), checks_before_followup);

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn spawn_task_async_uses_ai_classifier_fallback_and_never_creates_staging_epics() {
        struct StubClassifier {
            calls: Arc<Mutex<Vec<CatalogClassifyRequest>>>,
            reply: Arc<Mutex<anyhow::Result<Option<Value>>>>,
        }

        #[async_trait]
        impl CatalogClassifier for StubClassifier {
            async fn classify(&self, req: CatalogClassifyRequest) -> anyhow::Result<Option<Value>> {
                self.calls.lock().unwrap().push(req);
                let guard = self.reply.lock().unwrap();
                match &*guard {
                    Ok(val) => Ok(val.clone()),
                    Err(err) => Err(anyhow::anyhow!("{err}")),
                }
            }
        }

        let calls = Arc::new(Mutex::new(Vec::new()));
        let reply = Arc::new(Mutex::new(Ok(Some(json!({
            "action": "new_epic",
            "theme_id": "theme-haro",
            "title": "食堂菜单与餐饮偏好管理",
            "goal": "维护团队日常订餐偏好与周边餐饮清单",
            "reason": "现有技术演进史诗均不匹配团建餐饮事项，直接新建对应新史诗"
        })))));

        let (orch, store, _mem, _workers, tmp) = test_orchestrator_with(Arc::new(HeuristicOnlyDistiller));
        let orch = orch.with_catalog_classifier(Arc::new(StubClassifier {
            calls: calls.clone(),
            reply: reply.clone(),
        }));
        store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();

        // 1. 规则未命中且未传 classification -> 调用 AI 语义分类并直建真实新史诗（无中转史诗）
        let spawned = orch
            .tool_spawn_task_classified_async(
                "dm:mafty",
                "明天安排团建餐厅订座",
                "帮我挑选明天晚上部门聚餐的餐厅并预留 10 人包厢",
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(calls.lock().unwrap().len(), 1);
        let eid1 = spawned["assignment"]["epic_id"].as_str().unwrap();
        let ctx1 = store.epic_context(TrustTier::Owner, eid1, 2048).unwrap();
        assert_eq!(ctx1["epic"]["title"], "食堂菜单与餐饮偏好管理");
        assert!(!eid1.starts_with("epic-general-"));
        assert!(!eid1.starts_with("epic-inbox-"));

        // 2. 若 AI 分类器超时或报错 -> 平滑降级确定性直建新史诗（仍不创建日常协作与杂项）
        *reply.lock().unwrap() = Err(anyhow::anyhow!("CLI 超时"));
        let fallback_spawned = orch
            .tool_spawn_task_classified_async(
                "dm:mafty",
                "整理公司年会抽奖礼品",
                "梳理下个月年会抽奖礼品采购清单与预算报价",
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(calls.lock().unwrap().len(), 2);
        let eid2 = fallback_spawned["assignment"]["epic_id"].as_str().unwrap();
        let ctx2 = store.epic_context(TrustTier::Owner, eid2, 2048).unwrap();
        let title2 = ctx2["epic"]["title"].as_str().unwrap();
        assert!(eid2.starts_with("epic-auto-"), "unexpected epic id: {eid2}");
        assert_ne!(title2, "日常协作与杂项");
        assert!(title2.contains("整理公司年会抽奖礼品"));

        // 3. 内部协作群发消息（配置为内部协作权限组 -> visibility=internal）：
        //    (a) 传给 AI 的目录快照必须严格为 internal，严禁泄露 owner_only 主题/史诗；
        //    (b) AI 分类器返回 new_theme_and_epic 后不能触发 403，且新建主题/史诗的 visibility 必须为 internal
        let mut rd_settings = store.load_settings();
        rd_settings.ensure_bots();
        rd_settings.bots[0].channels[0]
            .window_configs
            .push(haro_core::ChannelWindowConfig {
                session_key: "group:rd".into(),
                reply_mode: None,
                permission_group_id: Some(haro_core::READONLY_GROUP_ID.into()),
            });
        store.save_settings(&rd_settings).unwrap();
        store
            .ensure_session("group:rd", ChatType::Group, "rd", "研发群", TrustTier::Owner)
            .unwrap();
        *reply.lock().unwrap() = Ok(Some(json!({
            "action": "new_theme_and_epic",
            "name": "团队内建协作",
            "title": "组织技术分享会",
            "goal": "每周技术分享排期与资料收集",
            "reason": "内部群团队活动，与 owner_only 研发线无关"
        })));
        let internal_spawned = orch
            .tool_spawn_task_classified_async(
                "group:rd",
                "安排周五技术分享会",
                "帮研发群同事安排本周五技术分享会日程并准备会议室",
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let snap3 = calls.lock().unwrap()[2].catalog_snapshot.clone();
        assert!(
            snap3["epics"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["epic_id"] != "epic-visual-board" && e["epic_id"] != "epic-foundation"),
            "owner speaking in internal group must NOT leak owner_only epics into snapshot: {snap3}"
        );
        let eid3 = internal_spawned["assignment"]["epic_id"].as_str().unwrap();
        let tid3 = internal_spawned["assignment"]["theme_id"].as_str().unwrap();
        let board3 = store
            .catalog_board(TrustTier::Internal, &haro_core::catalog::CatalogQuery::default())
            .unwrap();
        assert!(
            board3["epics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["epic_id"] == eid3 && e["title"] == "组织技术分享会"),
            "internal group AI epic must be visible under internal tier: {board3}"
        );
        assert!(
            board3["themes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["theme_id"] == tid3 && t["name"] == "团队内建协作")
        );

        // 4. 若 AI 分类器返回指向不存在史诗的异常数据，后端保存点必须安全回滚并平滑降级到确定性直建
        *reply.lock().unwrap() = Ok(Some(json!({
            "action": "existing_epic",
            "epic_id": "epic-fake-not-in-db",
            "reason": "坏响应"
        })));
        let corrupted_fallback = orch
            .tool_spawn_task_classified_async(
                "group:rd",
                "统计办公采购需求",
                "收集大家下月显示器支架采购意向",
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let eid4 = corrupted_fallback["assignment"]["epic_id"].as_str().unwrap();
        assert!(eid4.starts_with("epic-auto-"), "unexpected fallback epic: {eid4}");

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn on_task_completed_distills_epic_summary_nonblocking_and_deep_cancel_reflects() {
        use crate::evolution::EpicSummaryDistillRequest;

        struct EpicAndFailAwareDistiller {
            fail_epic: Arc<std::sync::atomic::AtomicBool>,
            reflect_calls: Arc<std::sync::atomic::AtomicUsize>,
        }

        #[async_trait]
        impl SkillDistiller for EpicAndFailAwareDistiller {
            async fn distill(&self, req: DistillRequest) -> anyhow::Result<Option<DistillOutput>> {
                self.reflect_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(Some(DistillOutput {
                    is_reusable: true,
                    should_update_memory: false,
                    memory_section: "OWNER_ONLY".into(),
                    memory_bullet: String::new(),
                    should_propose_skill: true,
                    skill_name: if req.context_title.contains("叫停") {
                        "deep-cancel-pitfall".into()
                    } else {
                        "steered-fix-playbook".into()
                    },
                    skill_reason: "避坑沉淀".into(),
                    skill_markdown: "---\nname: deep-cancel-pitfall\ndescription: 避坑复盘\n---\n\n# deep-cancel-pitfall\n\n1. 先核对基线".into(),
                }))
            }

            async fn distill_epic_summary(
                &self,
                req: EpicSummaryDistillRequest,
            ) -> anyhow::Result<Option<String>> {
                if self.fail_epic.load(std::sync::atomic::Ordering::SeqCst) {
                    anyhow::bail!("模拟外部 CLI 超时故障");
                }
                Ok(Some(format!(
                    "【已敲定决议】完成{}：{}\n【涉及仓库/关键文件】wecom-digital-employee-rs\n【踩坑与避雷】无\n【待推进/未决项】无",
                    req.task_ref, req.task_title
                )))
            }
        }

        let fail_epic = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let reflect_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let distiller = Arc::new(EpicAndFailAwareDistiller {
            fail_epic: fail_epic.clone(),
            reflect_calls: reflect_calls.clone(),
        });

        let (orch, store, _mem, _workers, tmp) = test_orchestrator_with(distiller);
        let mut settings = store.load_settings();
        settings.relay_task_result_via_orchestrator = false;
        store.save_settings(&settings).unwrap();
        store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();

        // 1. 凝练失败绝不阻塞企微汇报
        let t_fail_distill = store
            .create_task_classified(
                "T-nb-1",
                "排查接口延迟问题",
                "定位测试接口慢查询并给出修复方案",
                "owner_only",
                HarnessKind::Codex,
                &tmp.to_string_lossy(),
                "dm:mafty",
                "done",
                "已完成",
                Some(&json!({
                    "action": "existing_epic",
                    "epic_id": "epic-foundation",
                    "reason": "底座稳定性"
                })),
                None,
                None,
            )
            .unwrap();
        let t_fail_distill = store
            .update_task(
                &t_fail_distill.task_id,
                Some("done"),
                Some("完成"),
                Some("已定位索引缺失并给出优化建议"),
                None,
            )
            .unwrap();
        orch.on_task_completed(TaskCompletionInfo {
            task_id: t_fail_distill.task_id.clone(),
            steps: 2,
            elapsed_sec: 5.0,
        })
        .await;
        let msgs = store.recent_messages(Some("dm:mafty"), 10);
        assert!(msgs.iter().any(|m| m.content.contains("已定位索引缺失并给出优化建议")));

        // 2. 凝练成功时更新 epic.summary 并写入 epic_context
        fail_epic.store(false, std::sync::atomic::Ordering::SeqCst);
        let t_ok_distill = store
            .create_task_classified(
                "T-nb-2",
                "落地史诗自动凝练",
                "实现结单后史诗总结自动合并重写",
                "owner_only",
                HarnessKind::Codex,
                &tmp.to_string_lossy(),
                "dm:mafty",
                "done",
                "已完成",
                Some(&json!({
                    "action": "existing_epic",
                    "epic_id": "epic-workflow-evolution",
                    "reason": "工作流演进"
                })),
                None,
                None,
            )
            .unwrap();
        let t_ok_distill = store
            .update_task(
                &t_ok_distill.task_id,
                Some("done"),
                Some("完成"),
                Some("史诗自动凝练已落地通过"),
                None,
            )
            .unwrap();
        orch.on_task_completed(TaskCompletionInfo {
            task_id: t_ok_distill.task_id.clone(),
            steps: 2,
            elapsed_sec: 5.0,
        })
        .await;
        let ctx = store
            .epic_context(TrustTier::Owner, "epic-workflow-evolution", 6500)
            .unwrap();
        assert!(
            ctx["epic"]["summary"]
                .as_str()
                .unwrap()
                .contains("完成#2：落地史诗自动凝练")
        );

        // 3. 深挖被 cancel_task_from_board 叫停的任务（steps >= 4）异步触发避坑草稿沉淀
        let t_deep_cancel = store
            .create_task_classified(
                "T-deep-cancel-1",
                "重构跨库同步脚本",
                "修改同步脚本并核查表结构变更脚本",
                "owner_only",
                HarnessKind::Codex,
                &tmp.to_string_lossy(),
                "dm:mafty",
                "running",
                "执行中",
                Some(&json!({
                    "action": "existing_epic",
                    "epic_id": "epic-workflow-evolution",
                    "reason": "工作流演进"
                })),
                None,
                None,
            )
            .unwrap();
        store
            .update_task_metrics(&t_deep_cancel.task_id, Some(5), Some(30_000), Some("第5步"))
            .unwrap();
        orch.cancel_task_from_board(&t_deep_cancel.task_id).await.unwrap();
        for _ in 0..40 {
            if store.has_skill_candidate_for_task(&t_deep_cancel.task_id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(store.has_skill_candidate_for_task(&t_deep_cancel.task_id));

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn orchestrator_and_worker_resolve_per_harness_model_and_effort_without_cross_leaks() {
        #[derive(Clone)]
        struct CaptureHarness {
            kind: HarnessKind,
            reqs: Arc<Mutex<Vec<TurnRequest>>>,
        }

        #[async_trait::async_trait]
        impl haro_harness::Harness for CaptureHarness {
            fn kind(&self) -> HarnessKind {
                self.kind
            }
            async fn probe(&self) -> HarnessInfo {
                HarnessInfo {
                    kind: self.kind,
                    display_name: self.kind.display_name().into(),
                    available: true,
                    app_installed: true,
                    binary_path: None,
                    version: Some("mock".into()),
                    capabilities: vec![],
                    models: vec![],
                    default_model: None,
                    model_source: "mock".into(),
                    models_live: false,
                    note: "mock".into(),
                }
            }
            async fn run_turn(&self, req: TurnRequest, _hooks: TurnHooks) -> anyhow::Result<TurnResult> {
                let is_orch = req.role == haro_harness::TurnRole::Orchestrator;
                self.reqs.lock().unwrap().push(req);
                Ok(TurnResult {
                    session_id: format!("sess:{:?}", self.kind),
                    reply_text: if is_orch { "收到，正在安排".into() } else { "执行完成".into() },
                    steps: 1,
                })
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "haro_hub_model_route_{}",
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let store = Arc::new(Store::open(&dir.join("state.db")).unwrap());
        let mut settings = store.load_settings();
        settings.antigravity_orchestrator_model = "flash".into();
        settings.antigravity_worker_model = "pro".into();
        let bot = haro_core::BotProfile {
            id: "bot-codex".into(),
            name: "研发助手".into(),
            channel: haro_core::ChannelKind::WeCom,
            enabled: true,
            app_id: "app-c".into(),
            secret: "sec-c".into(),
            owner_user_ids: vec!["mafty".into()],
            orchestrator_harness: HarnessKind::Codex,
            orchestrator_model: None, // 未设模型：不能把 antigravity 的 "flash" 传给 Codex！
            orchestrator_reasoning_effort: Some("high".into()),
            workspace_root: String::new(),
            orchestrator_workspace: dir.to_string_lossy().into(),
            default_worker_harness: HarnessKind::ClaudeCode,
            default_worker_model: Some("sonnet".into()),
            default_worker_reasoning_effort: Some("medium".into()),
            tasks_workspace_root: dir.to_string_lossy().into(),
            repositories_root: String::new(),
            routing_rules: vec![haro_core::RoutingRule {
                id: "rule-debug".into(),
                name: "深度排错".into(),
                keywords: vec!["崩溃".into(), "panic".into()],
                target_harness: HarnessKind::Codex,
                target_model: Some("gpt-5.4".into()),
                target_reasoning_effort: Some("xhigh".into()),
                enabled: true,
            }],
            channels: vec![],
            channels_initialized: false,
            permission_groups: vec![],
        };
        settings.bots = vec![bot];
        settings.sync_runtime_from_primary_bot();
        store.save_settings(&settings).unwrap();

        let mem = Arc::new(MemoryStore::new(dir.join("MEMORY.md"), dir.join("skills")));
        let bus = EventBus::new(64);
        let codex_mock = Arc::new(CaptureHarness {
            kind: HarnessKind::Codex,
            reqs: Arc::new(Mutex::new(Vec::new())),
        });
        let claude_mock = Arc::new(CaptureHarness {
            kind: HarnessKind::ClaudeCode,
            reqs: Arc::new(Mutex::new(Vec::new())),
        });
        let mut reg = HarnessRegistry::with_defaults();
        reg.register(codex_mock.clone());
        reg.register(claude_mock.clone());
        let channels = ChannelManager::new();
        let workers = WorkerPool::new(store.clone(), mem.clone(), reg.clone(), bus.clone());
        let evo = EvolutionEngine::with_distiller(
            store.clone(),
            mem.clone(),
            bus.clone(),
            Arc::new(HeuristicOnlyDistiller),
        );
        let orch = Orchestrator::new(store.clone(), mem, reg, channels, workers, evo, bus)
            .with_catalog_classifier(Arc::new(HeuristicOnlyCatalogClassifier));

        // 1. 触发总管：routing_hint 应展示规则模型/档位，且 Codex 总管 TurnRequest 不能收到 "flash"
        let orch_out = orch
            .ingest(
                InboundMessage {
                    images: vec![],
                    attachments: vec![],
                    quote: None,
                    direct_sent_ms: None,
                    msg_uid: "m1".into(),
                    channel: "wecom".into(),
                    bot_id: Some("bot-codex".into()),
                channel_id: None,
                    chat_type: ChatType::Dm,
                    chat_id: "mafty".into(),
                    sender_id: "mafty".into(),
                    sender_name: "Mafty".into(),
                    content: "服务突然 panic 崩溃了，快看看".into(),
                    is_mentioned: true,
                    explicit_trust_tier: Some(TrustTier::Owner),
                    chat_display_name: None,
                },
                true,
            )
            .await;
        assert_eq!(orch_out["status"], "processed", "{orch_out}");
        let codex_reqs = codex_mock.reqs.lock().unwrap().clone();
        assert_eq!(codex_reqs.len(), 1);
        assert_eq!(codex_reqs[0].model, None);
        assert_eq!(codex_reqs[0].reasoning_effort.as_deref(), Some("high"));
        assert!(codex_reqs[0].prompt.contains("gpt-5.4"));
        assert!(codex_reqs[0].prompt.contains("xhigh"));

        // 2. 手动传同引擎 Codex 但不传 model/effort：应继承命中规则的 gpt-5.4 + xhigh 并落库且 WorkerPool 转发
        let spawned = orch
            .tool_spawn_task_with_model_async(
                "dm:mafty",
                "排查崩溃",
                "服务突然 panic 崩溃了，快看看",
                Some("codex"),
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let tid = spawned["task_id"].as_str().unwrap().to_string();
        assert_eq!(spawned["worker_engine"].as_str(), Some("codex"));
        assert_eq!(spawned["worker_model"].as_str(), Some("gpt-5.4"));
        assert_eq!(spawned["worker_reasoning_effort"].as_str(), Some("xhigh"));
        let stored = store.get_task(&tid).unwrap();
        assert_eq!(stored.worker_model.as_deref(), Some("gpt-5.4"));
        assert_eq!(stored.worker_reasoning_effort.as_deref(), Some("xhigh"));

        for _ in 0..50 {
            if codex_mock
                .reqs
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.role == haro_harness::TurnRole::Worker)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let codex_reqs = codex_mock.reqs.lock().unwrap().clone();
        let codex_workers: Vec<&TurnRequest> = codex_reqs
            .iter()
            .filter(|r| r.role == haro_harness::TurnRole::Worker)
            .collect();
        assert_eq!(codex_workers.len(), 1);
        assert_eq!(codex_workers[0].model.as_deref(), Some("gpt-5.4"));
        assert_eq!(codex_workers[0].reasoning_effort.as_deref(), Some("xhigh"));
        for orch_req in codex_reqs
            .iter()
            .filter(|r| r.role == haro_harness::TurnRole::Orchestrator)
        {
            assert_eq!(orch_req.model, None);
            assert_eq!(orch_req.reasoning_effort.as_deref(), Some("high"));
        }

        // 3. 不命中规则且使用默认 Claude Worker：应使用 bot 的 sonnet + medium，绝不泄露 "pro"
        let spawned_claude = orch
            .tool_spawn_task_with_model_async(
                "dm:mafty",
                "整理周报",
                "帮我归纳本周会议纪要",
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(spawned_claude["worker_engine"].as_str(), Some("claude_code"));
        assert_eq!(spawned_claude["worker_model"].as_str(), Some("sonnet"));
        assert_eq!(
            spawned_claude["worker_reasoning_effort"].as_str(),
            Some("medium")
        );

        for _ in 0..50 {
            if !claude_mock.reqs.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let claude_reqs = claude_mock.reqs.lock().unwrap().clone();
        assert_eq!(claude_reqs.len(), 1);
        assert_eq!(claude_reqs[0].model.as_deref(), Some("sonnet"));
        assert_eq!(claude_reqs[0].reasoning_effort.as_deref(), Some("medium"));

        // 4. 显式传入无效 model/effort 应返回错误而非吞掉或落库
        let err = orch
            .tool_spawn_task_with_model_async(
                "dm:mafty",
                "非法参数",
                "测试",
                Some("codex"),
                Some("bad model with spaces!"),
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("模型"));

        // 5. retry_task 重试失败任务时必须完整保留原 worker_model 与 worker_reasoning_effort
        store
            .create_task_with_route_and_classification(
                "T-retry-failed-1",
                "失败待重试任务",
                "重试测试指令",
                "owner_only",
                HarnessKind::Codex,
                Some("gpt-5.4"),
                Some("xhigh"),
                &dir.to_string_lossy(),
                "dm:mafty",
                "failed",
                "上次执行失败",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        let retried = orch.retry_task("T-retry-failed-1").unwrap();
        assert_eq!(retried.worker_engine, HarnessKind::Codex);
        assert_eq!(retried.worker_model.as_deref(), Some("gpt-5.4"));
        assert_eq!(retried.worker_reasoning_effort.as_deref(), Some("xhigh"));
        let retry_md = std::fs::read_to_string(
            std::path::Path::new(&retried.workspace_path).join("TASK.md"),
        )
        .unwrap();
        assert!(retry_md.contains("gpt-5.4"));
        assert!(retry_md.contains("xhigh"));

        for _ in 0..50 {
            let worker_count = codex_mock
                .reqs
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.role == haro_harness::TurnRole::Worker)
                .count();
            if worker_count >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let codex_reqs_after = codex_mock.reqs.lock().unwrap().clone();
        let retried_worker = codex_reqs_after
            .iter()
            .rfind(|r| r.role == haro_harness::TurnRole::Worker)
            .unwrap();
        assert_eq!(retried_worker.model.as_deref(), Some("gpt-5.4"));
        assert_eq!(retried_worker.reasoning_effort.as_deref(), Some("xhigh"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn simulator_works_without_placeholder_owners_and_notify_skips_sim_ids() {
        let dir = std::env::temp_dir().join(format!(
            "wecom-hub-sim-clean-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Store::open(&dir.join("state.db")).unwrap());
        let mut settings = AppSettings::default();
        assert!(settings.owner_user_ids.is_empty());
        settings.tasks_workspace_root = dir.join("tasks").to_string_lossy().to_string();
        settings.skills_install_root = dir.join("skills").to_string_lossy().to_string();
        store.save_settings(&settings).unwrap();

        let mem = Arc::new(MemoryStore::new(dir.join("MEMORY.md"), dir.join("skills")));
        let bus = EventBus::new(32);
        let reg = HarnessRegistry::with_defaults();
        let channels = ChannelManager::new();
        let workers = WorkerPool::new(store.clone(), mem.clone(), reg.clone(), bus.clone());
        let evo = EvolutionEngine::new(store.clone(), mem.clone(), bus.clone());
        let orch = Orchestrator::new(store.clone(), mem, reg, channels, workers, evo, bus);

        // 1. 主人白名单为空时，本地联调私聊用独立 sim_owner 仍可按所选「主人」等级正常联调
        let sim_owner_res = orch
            .ingest(
                haro_core::InboundMessage {
                    images: vec![],
                    attachments: vec![],
                    quote: None,
                    direct_sent_ms: None,
                    msg_uid: "sim-owner-dm-1".into(),
                    channel: "simulator".into(),
                    bot_id: None,
                channel_id: None,
                    chat_type: ChatType::Dm,
                    chat_id: "sim_local_test".into(),
                    sender_id: "sim_owner".into(),
                    sender_name: "本地测试".into(),
                    content: "联调测试".into(),
                    is_mentioned: true,
                    explicit_trust_tier: Some(TrustTier::Owner),
                    chat_display_name: Some("本地测试窗口".into()),
                },
                false,
            )
            .await;
        assert_eq!(sim_owner_res["status"], "scheduled");
        assert_eq!(
            store.get_session("dm:sim_local_test").unwrap().trust_tier,
            TrustTier::Owner
        );

        // 2. 同一默认联调窗口切换信任等级时立即生效（Owner -> External -> Owner）
        let _ = orch
            .ingest(
                haro_core::InboundMessage {
                    images: vec![],
                    attachments: vec![],
                    quote: None,
                    direct_sent_ms: None,
                    msg_uid: "sim-owner-dm-2".into(),
                    channel: "simulator".into(),
                    bot_id: None,
                channel_id: None,
                    chat_type: ChatType::Dm,
                    chat_id: "sim_local_test".into(),
                    sender_id: "sim_owner".into(),
                    sender_name: "本地测试".into(),
                    content: "切到外部客户测试".into(),
                    is_mentioned: true,
                    explicit_trust_tier: Some(TrustTier::External),
                    chat_display_name: Some("本地测试窗口".into()),
                },
                false,
            )
            .await;
        assert_eq!(
            store.get_session("dm:sim_local_test").unwrap().trust_tier,
            TrustTier::External
        );

        // 3. 严守安全边界：模拟器指定非 sim_ 的外部 chat_id 时绝不得提权为 Owner
        let _ = orch
            .ingest(
                haro_core::InboundMessage {
                    images: vec![],
                    attachments: vec![],
                    quote: None,
                    direct_sent_ms: None,
                    msg_uid: "sim-spoof-chat-1".into(),
                    channel: "simulator".into(),
                    bot_id: None,
                channel_id: None,
                    chat_type: ChatType::Dm,
                    chat_id: "wo7Vv_EXTERNAL_999".into(),
                    sender_id: "sim_owner".into(),
                    sender_name: "本地测试".into(),
                    content: "越权试探".into(),
                    is_mentioned: true,
                    explicit_trust_tier: Some(TrustTier::Owner),
                    chat_display_name: Some("外部客户".into()),
                },
                false,
            )
            .await;
        assert_eq!(
            store.get_session("dm:wo7Vv_EXTERNAL_999").unwrap().trust_tier,
            TrustTier::Internal
        );

        // 4. 本地联调群聊即便选了 owner 也必须降级为 internal
        let _ = orch
            .ingest(
                haro_core::InboundMessage {
                    images: vec![],
                    attachments: vec![],
                    quote: None,
                    direct_sent_ms: None,
                    msg_uid: "sim-group-1".into(),
                    channel: "simulator".into(),
                    bot_id: None,
                channel_id: None,
                    chat_type: ChatType::Group,
                    chat_id: "sim_group_test".into(),
                    sender_id: "sim_owner".into(),
                    sender_name: "本地测试".into(),
                    content: "群聊测试".into(),
                    is_mentioned: true,
                    explicit_trust_tier: Some(TrustTier::Owner),
                    chat_display_name: Some("本地测试群".into()),
                },
                false,
            )
            .await;
        assert_eq!(
            store.get_session("group:sim_group_test").unwrap().trust_tier,
            TrustTier::Internal
        );

        // 5. 真实企微通道的占位词（如 owner_me）绝不会被当成主人提权
        let _ = orch
            .ingest(
                haro_core::InboundMessage {
                    images: vec![],
                    attachments: vec![],
                    quote: None,
                    direct_sent_ms: None,
                    msg_uid: "wecom-fake-owner-1".into(),
                    channel: "wecom".into(),
                    bot_id: None,
                channel_id: None,
                    chat_type: ChatType::Dm,
                    chat_id: "owner_me".into(),
                    sender_id: "owner_me".into(),
                    sender_name: "owner_me".into(),
                    content: "试探".into(),
                    is_mentioned: true,
                    explicit_trust_tier: Some(TrustTier::Owner),
                    chat_display_name: None,
                },
                false,
            )
            .await;
        assert_eq!(
            store.get_session("dm:owner_me").unwrap().trust_tier,
            TrustTier::External
        );

        // 6. 多机器人隔离：副机器人独立 owner_user_ids 不被主机器人主人穿透
        let mut updated = store.load_settings();
        updated.owner_user_ids = vec!["sim_owner".into(), "wo7Vv_REAL_OWNER_1234".into()];
        updated.ensure_bots();
        updated.bots[0].owner_user_ids = updated.owner_user_ids.clone();
        let mut secondary = updated.bots[0].clone();
        secondary.id = "bot-ops".into();
        secondary.name = "运维机器人".into();
        secondary.channels.clear();
        secondary.owner_user_ids = vec!["wo7Vv_OPS_OWNER_5678".into()];
        updated.bots.push(secondary);
        store.save_settings(&updated).unwrap();

        let _ = orch
            .ingest(
                haro_core::InboundMessage {
                    images: vec![],
                    attachments: vec![],
                    quote: None,
                    direct_sent_ms: None,
                    msg_uid: "wecom-cross-bot-1".into(),
                    channel: "wecom".into(),
                    bot_id: Some("bot-ops".into()),
                channel_id: None,
                    chat_type: ChatType::Dm,
                    chat_id: "wo7Vv_REAL_OWNER_1234".into(),
                    sender_id: "wo7Vv_REAL_OWNER_1234".into(),
                    sender_name: "主机器人主人".into(),
                    content: "跨机器人试探".into(),
                    is_mentioned: true,
                    explicit_trust_tier: None,
                    chat_display_name: None,
                },
                false,
            )
            .await;
        assert_eq!(
            store
                .get_session("dm:wo7Vv_REAL_OWNER_1234")
                .unwrap()
                .trust_tier,
            TrustTier::External
        );

        // 7. notify_owner_dm 自动跳过 sim_ 标识，精准投递给真实主人账号
        orch.notify_owner_dm("真实主人主动提醒").await;
        assert!(store.recent_messages(Some("dm:sim_owner"), 10).is_empty());
        let real_msgs = store.recent_messages(Some("dm:wo7Vv_REAL_OWNER_1234"), 10);
        assert!(real_msgs.iter().any(|m| m.content.contains("真实主人主动提醒")));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn permission_group_rules_readonly_sandbox_and_session_leases_are_enforced() {
        let dir = std::env::temp_dir().join(format!(
            "haro-perm-group-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Store::open(&dir.join("state.db")).unwrap());
        let memory = Arc::new(MemoryStore::new(dir.join("MEMORY.md"), dir.join("skills")));
        let bus = EventBus::new(32);

        let captured_reqs: Arc<Mutex<Vec<TurnRequest>>> = Arc::new(Mutex::new(Vec::new()));
        struct ReadonlyMockHarness {
            kind: HarnessKind,
            supports_ro: bool,
            captured: Arc<Mutex<Vec<TurnRequest>>>,
        }
        #[async_trait]
        impl Harness for ReadonlyMockHarness {
            fn kind(&self) -> HarnessKind {
                self.kind
            }
            fn supports_readonly_sandbox(&self) -> bool {
                self.supports_ro
            }
            async fn probe(&self) -> HarnessInfo {
                HarnessInfo {
                    kind: self.kind,
                    display_name: self.kind.display_name().into(),
                    available: true,
                    app_installed: true,
                    binary_path: Some("/usr/local/bin/mock".into()),
                    version: Some("1.0".into()),
                    capabilities: vec![],
                    note: String::new(),
                    models: vec![],
                    default_model: None,
                    model_source: "mock".into(),
                    models_live: false,
                }
            }
            async fn run_turn(&self, req: TurnRequest, _hooks: TurnHooks) -> anyhow::Result<TurnResult> {
                self.captured.lock().unwrap().push(req);
                Ok(TurnResult {
                    session_id: "mock:ro-1".into(),
                    reply_text: "只读排查完成".into(),
                    steps: 1,
                })
            }
        }

        let mut registry = HarnessRegistry::with_defaults();
        registry.register(Arc::new(ReadonlyMockHarness {
            kind: HarnessKind::Antigravity,
            supports_ro: false,
            captured: captured_reqs.clone(),
        }));
        registry.register(Arc::new(ReadonlyMockHarness {
            kind: HarnessKind::Codex,
            supports_ro: true,
            captured: captured_reqs.clone(),
        }));
        registry.register(Arc::new(ReadonlyMockHarness {
            kind: HarnessKind::ClaudeCode,
            supports_ro: true,
            captured: captured_reqs.clone(),
        }));

        let mut settings = AppSettings {
            tasks_workspace_root: dir.join("tasks").to_string_lossy().to_string(),
            ..Default::default()
        };
        settings.ensure_bots();
        settings.bots[0].default_worker_harness = HarnessKind::Antigravity;
        settings.bots[0].routing_rules.clear();
        // 配置 3 个真实窗口：主人（超级管理员）、同事（只读权限组 + 自定义规则）、客户（默认访客）
        settings.bots[0].permission_groups.push(haro_core::BotPermissionGroup {
            id: "pg_custom_ro".into(),
            name: "外部审计只读组".into(),
            is_super_admin: false,
            allow_spawn_task: true,
            readonly_only: true,
            custom_rules: vec!["禁止对外报价".into(), "只能查飞书文档和业务代码".into()],
            description: "审计只读".into(),
        });
        settings.bots[0].channels[0].window_configs = vec![
            haro_core::ChannelWindowConfig {
                session_key: "dm:wo_boss".into(),
                reply_mode: Some(haro_core::ReplyMode::Auto),
                permission_group_id: Some(haro_core::SUPER_ADMIN_GROUP_ID.into()),
            },
            haro_core::ChannelWindowConfig {
                session_key: "dm:wo_auditor".into(),
                reply_mode: Some(haro_core::ReplyMode::Auto),
                permission_group_id: Some("pg_custom_ro".into()),
            },
            haro_core::ChannelWindowConfig {
                session_key: "dm:wo_guest".into(),
                reply_mode: Some(haro_core::ReplyMode::Auto),
                permission_group_id: Some(haro_core::GUEST_GROUP_ID.into()),
            },
        ];
        settings.bots[0]
            .validate_and_normalize_channels_and_permissions()
            .unwrap();
        store.save_settings(&settings).unwrap();

        let channels = ChannelManager::new();
        let workers = WorkerPool::new(store.clone(), memory.clone(), registry.clone(), bus.clone());
        let evolution = EvolutionEngine::with_distiller(
            store.clone(),
            memory.clone(),
            bus.clone(),
            Arc::new(HeuristicOnlyDistiller),
        );
        let orch = Orchestrator::new(
            store.clone(),
            memory.clone(),
            registry,
            channels,
            workers.clone(),
            evolution,
            bus,
        );

        // 创建 3 个会话窗口
        store
            .ensure_session("dm:wo_boss", ChatType::Dm, "wo_boss", "主人", TrustTier::Owner)
            .unwrap();
        store
            .ensure_session("dm:wo_auditor", ChatType::Dm, "wo_auditor", "审计同事", TrustTier::Internal)
            .unwrap();
        store
            .ensure_session("dm:wo_guest", ChatType::Dm, "wo_guest", "访客", TrustTier::External)
            .unwrap();

        // 1. 访客组派单应被硬拒 403
        let guest_err = orch
            .tool_spawn_task_with_model_async(
                "dm:wo_guest",
                "查一下数据库",
                "帮我查订单表",
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(guest_err.starts_with("403:"), "expected 403, got {guest_err}");

        // 2. 只读组显式指定不支持物理只读的 Antigravity 应硬拒 403，不静默降级
        let ro_explicit_err = orch
            .tool_spawn_task_with_model_async(
                "dm:wo_auditor",
                "只读查代码",
                "排查日志",
                Some("antigravity"),
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            ro_explicit_err.starts_with("403:") && ro_explicit_err.contains("物理只读沙盒"),
            "expected readonly sandbox rejection, got {ro_explicit_err}"
        );

        // 3. 只读组不显式指定引擎时自动切到支持只读沙盒的可用引擎（Codex）并落库 readonly_sandbox=true
        let ro_ok = orch
            .tool_spawn_task_with_model_async(
                "dm:wo_auditor",
                "只读排查接口",
                "查看订单逻辑",
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(ro_ok["worker_engine"], "codex");
        assert_eq!(ro_ok["readonly_sandbox"], true);
        let tid = ro_ok["task_id"].as_str().unwrap().to_string();
        tokio::time::sleep(Duration::from_millis(80)).await;
        {
            let reqs = captured_reqs.lock().unwrap();
            let worker_req = reqs
                .iter()
                .find(|r| r.tags.contains(&tid))
                .expect("worker turn request should be recorded");
            assert!(worker_req.readonly_sandbox);
            assert!(worker_req.prompt.contains("禁止对外报价"));
            assert!(worker_req.prompt.contains("只能查飞书文档和业务代码"));
            assert!(worker_req.prompt.contains("物理只读隔离约束"));
        }

        // 4. 总管提示词同样注入自定义权限规则
        let auditor_sess = store.get_session("dm:wo_auditor").unwrap();
        let (orch_prompt, _) = orch.build_prompt(&settings.bots[0], &auditor_sess, &[]);
        assert!(orch_prompt.contains("外部审计只读组"));
        assert!(orch_prompt.contains("禁止对外报价"));
        assert!(orch_prompt.contains("只能查飞书文档和业务代码"));

        // 4.5 只读权限组禁止操控非只读 internal 任务，也禁止发起需要写入的高危审批（防沙盒逃逸）
        let rw_task = store
            .create_task_with_route_and_sandbox(
                "T-RW-INTERNAL-1",
                "可写内部任务",
                "修改代码",
                "internal",
                HarnessKind::Codex,
                None,
                None,
                false,
                &dir.join("tasks/rw").to_string_lossy(),
                "dm:wo_boss",
                "running",
                "running",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        let steer_denied = orch.tool_steer_task("dm:wo_auditor", &rw_task.task_id, "顺便改下文件");
        assert!(steer_denied.is_err());
        assert!(steer_denied.unwrap_err().to_string().contains("403"));
        let cancel_denied = orch.tool_cancel_task("dm:wo_auditor", &rw_task.task_id).await;
        assert!(cancel_denied.is_err());
        assert!(cancel_denied.unwrap_err().to_string().contains("403"));
        let approval_denied = orch
            .tool_request_approval(
                "dm:wo_auditor",
                "merge",
                "合并分支",
                "git merge",
                None,
                None,
            )
            .await;
        assert!(approval_denied.is_err());
        assert!(approval_denied.unwrap_err().to_string().contains("403"));

        // 5. 统一会话租约严格隔离跨窗口冒用
        let leases = orch.session_turn_leases();
        {
            let _g = crate::orchestrator::SessionTurnLeaseGuard::issue(
                &leases,
                None,
                "dm:wo_auditor",
                "ttk",
                false,
                true,
                false,
            );
            assert!(verify_session_turn_lease(
                &leases,
                "dm:wo_auditor",
                Some(&_g.token),
                false,
                false
            ));
            // 跨窗口冒用 dm:wo_boss 必须失败
            assert!(!verify_session_turn_lease(
                &leases,
                "dm:wo_boss",
                Some(&_g.token),
                false,
                false
            ));
            // 非超管租约调用主人专属工具必须失败
            assert!(!verify_session_turn_lease(
                &leases,
                "dm:wo_auditor",
                Some(&_g.token),
                true,
                false
            ));
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn desktop_direct_chat_isolates_bots_does_not_steal_wecom_receipt_and_supports_local_bot() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use haro_channels::{ChannelAdapter, InboundCallback};

        struct SpyExternalChannel {
            stream_starts: Arc<AtomicUsize>,
            replies_sent: Arc<AtomicUsize>,
            proactives_sent: Arc<AtomicUsize>,
        }

        #[async_trait]
        impl ChannelAdapter for SpyExternalChannel {
            fn kind(&self) -> haro_core::ChannelKind {
                haro_core::ChannelKind::WeCom
            }
            fn is_online(&self) -> bool {
                true
            }
            async fn start_bot(
                &self,
                _bot: haro_core::BotProfile,
                _on_inbound: InboundCallback,
            ) -> anyhow::Result<()> {
                Ok(())
            }
            async fn stop(&self) {}
            async fn start_stream(&self, _session_key: &str, _initial_text: &str) -> bool {
                self.stream_starts.fetch_add(1, Ordering::SeqCst);
                true
            }
            async fn send_reply(
                &self,
                _session_key: &str,
                _chat_type: ChatType,
                _chat_id: &str,
                _text: &str,
            ) -> bool {
                self.replies_sent.fetch_add(1, Ordering::SeqCst);
                true
            }
            async fn send_proactive_async(&self, _chat_id: &str, _text: &str) -> bool {
                self.proactives_sent.fetch_add(1, Ordering::SeqCst);
                true
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "hub-desktop-chat-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Store::open(&dir.join("state.db")).unwrap());
        let mut settings = store.load_settings();
        settings.debounce_window_ms = 0;

        let mut bot_wecom = settings.primary_bot_profile();
        bot_wecom.id = "bot-wecom".into();
        bot_wecom.name = "企微总管".into();
        bot_wecom.owner_user_ids = vec!["wo_owner".into()];
        bot_wecom.orchestrator_workspace = dir.join("orch-wecom").to_string_lossy().into();
        bot_wecom.tasks_workspace_root = dir.join("tasks-wecom").to_string_lossy().into();
        bot_wecom.channels.clear();
        bot_wecom.channels_initialized = false;
        bot_wecom.ensure_channels_and_permissions();

        let mut bot_local = bot_wecom.clone();
        bot_local.id = "bot-local".into();
        bot_local.name = "本地助手".into();
        bot_local.owner_user_ids.clear();
        bot_local.app_id.clear();
        bot_local.secret.clear();
        bot_local.channels.clear();
        bot_local.channels_initialized = true;
        bot_local.orchestrator_workspace = dir.join("orch-local").to_string_lossy().into();
        bot_local.tasks_workspace_root = dir.join("tasks-local").to_string_lossy().into();
        bot_local.validate_and_normalize_channels_and_permissions().unwrap();

        settings.bots = vec![bot_wecom.clone(), bot_local.clone()];
        settings.sync_runtime_from_primary_bot();
        store.save_settings(&settings).unwrap();

        let memory = Arc::new(MemoryStore::new(dir.join("MEMORY.md"), dir.join("skills")));
        let bus = EventBus::new(128);
        let mut sse_rx = bus.subscribe();
        let channels = ChannelManager::new();
        let stream_starts = Arc::new(AtomicUsize::new(0));
        let replies_sent = Arc::new(AtomicUsize::new(0));
        let proactives_sent = Arc::new(AtomicUsize::new(0));
        channels.register_channel_adapter(
            "bot-wecom:ch_primary",
            Some("dm:wo_owner"),
            Arc::new(SpyExternalChannel {
                stream_starts: stream_starts.clone(),
                replies_sent: replies_sent.clone(),
                proactives_sent: proactives_sent.clone(),
            }),
        );

        let turn_counter = Arc::new(AtomicUsize::new(0));
        let turn_counter_ref = turn_counter.clone();
        let harness = Arc::new(MockHarness::new(
            HarnessKind::Antigravity,
            Arc::new(move |req| {
                let c = turn_counter_ref.clone();
                Box::pin(async move {
                    let n = c.fetch_add(1, Ordering::SeqCst) + 1;
                    let bot_tag = req.tags.get(1).cloned().unwrap_or_default();
                    let sid = req
                        .existing_session_id
                        .unwrap_or_else(|| format!("agy:{bot_tag}-conv-{n}"));
                    Ok(TurnResult {
                        session_id: sid,
                        reply_text: format!("收到来自 {bot_tag} 的第 {n} 条消息"),
                        steps: 1,
                    })
                })
            }),
        ));
        let mut reg = HarnessRegistry::with_defaults();
        reg.register(harness);

        let workers = WorkerPool::new(store.clone(), memory.clone(), reg.clone(), bus.clone());
        let evolution = EvolutionEngine::new(store.clone(), memory.clone(), bus.clone());
        let orch = Orchestrator::new(store.clone(), memory, reg, channels.clone(), workers, evolution, bus);

        // 1. 桌面直聊发往企微主人的共享会话 dm:wo_owner：绝不抢企微流、绝不刷屏企微
        let (st1, _, _, m1) = orch
            .ingest_desktop_message("bot-wecom", "dm:wo_owner", "桌面端问候", Some("desk-1"))
            .await
            .unwrap();
        assert_eq!(st1, "scheduled");
        assert_eq!(m1.channel, "desktop");

        // 2. 桌面直聊发往纯本地无渠道机器人（留空 session_key 自动落入 desktop_dm:bot-local）
        let (st2, _, s2, m2) = orch
            .ingest_desktop_message("bot-local", "", "本地直聊测试", Some("desk-2"))
            .await
            .unwrap();
        assert_eq!(st2, "scheduled");
        assert_eq!(s2.session_key, "desktop_dm:bot-local");
        assert_eq!(m2.bot_id, "bot-local");

        // 3. 拦截外部群聊与跨机器人会话
        assert!(orch
            .ingest_desktop_message("bot-wecom", "group:wr_ext", "代发群聊", None)
            .await
            .is_err());
        assert!(orch
            .ingest_desktop_message("bot-local", "desktop_dm:bot-wecom", "跨机器人", None)
            .await
            .is_err());

        // 等待异步轮次完成并检查 SSE 事件与外部通道零调用
        for _ in 0..40 {
            if turn_counter.load(Ordering::SeqCst) >= 2
                && store.recent_messages_for_bot("bot-wecom", true, "dm:wo_owner", 10).len() >= 2
                && store
                    .recent_messages_for_bot("bot-local", false, "desktop_dm:bot-local", 10)
                    .len()
                    >= 2
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }

        assert_eq!(stream_starts.load(Ordering::SeqCst), 0, "纯桌面直聊严禁调用企微 start_stream");
        assert_eq!(replies_sent.load(Ordering::SeqCst), 0, "纯桌面直聊严禁调用企微 send_reply");
        assert_eq!(proactives_sent.load(Ordering::SeqCst), 0, "纯桌面直聊默认严禁向企微刷屏");

        let mut saw_thinking = false;
        let mut saw_idle = false;
        while let Ok(ev) = sse_rx.try_recv() {
            if ev.event_type == "chat_progress" {
                if ev.payload["status"] == "thinking" {
                    saw_thinking = true;
                }
                if ev.payload["status"] == "idle" {
                    saw_idle = true;
                }
            }
        }
        assert!(saw_thinking && saw_idle, "桌面直聊必须通过 SSE 广播思考中与结束状态");

        // 4. 两个机器人各自保留独立的 bot_session_bindings，绝不互覆 harness_session_id
        let b_wecom = store.get_bot_session_binding("bot-wecom", true, "dm:wo_owner");
        let b_local = store.get_bot_session_binding("bot-local", false, "desktop_dm:bot-local");
        assert!(b_wecom
            .harness_session_id
            .as_deref()
            .is_some_and(|s| s.contains("bot-wecom")));
        assert!(b_local
            .harness_session_id
            .as_deref()
            .is_some_and(|s| s.contains("bot-local")));

        // 5. 纯本地无渠道机器人发送本地图片时不因无企微连接报错，直接落库与广播 SSE
        let png_path = dir.join("preview.png");
        let tiny_png: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, b'I', b'D', b'A', b'T', 0x78,
            0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82,
        ];
        std::fs::write(&png_path, tiny_png).unwrap();
        let img_res = orch
            .tool_send_image("desktop_dm:bot-local", &png_path.to_string_lossy(), Some("本地截图"))
            .await
            .unwrap();
        assert_eq!(img_res["sent"], true);

        // 6. 租约级 bot_id + is_desktop_only 防串台：即使共享 dm:wo_owner 的外渠轮次覆写了 session_bots，
        //    携带桌面直聊租约凭证调用 tool_send_image_with_turn_token 仍严格本地投递且归属原机器人，不外发企微
        let lease_guard = crate::orchestrator::SessionTurnLeaseGuard::issue_with_context(
            &orch.session_turn_leases(),
            None,
            "dm:wo_owner",
            "rtk",
            false,
            false,
            true,
            Some("bot-wecom".into()),
            true,
        );
        let shared_img_res = orch
            .tool_send_image_with_turn_token(
                "dm:wo_owner",
                &png_path.to_string_lossy(),
                Some("桌面轮次内发图绝不外发企微"),
                Some(&lease_guard.token),
            )
            .await
            .unwrap();
        assert_eq!(shared_img_res["sent"], true);
        drop(lease_guard);

        // 原机器人离线时，不能把结单交给共享会话中另一台在线的机器人。
        let mut original = bot_wecom.clone();
        original.id = "origin".into();
        original.enabled = true;
        original.channels[0].enabled = true;
        settings.bots.push(original.clone());
        settings.relay_task_result_via_orchestrator = false;
        store.save_settings(&settings).unwrap();
        let id = "T-route";
        store.create_task(id, "调研", "p", "owner_only", HarnessKind::Codex,
                          &dir.to_string_lossy(), "dm:wo_owner", "running", "测试").unwrap();
        store.record_task_bot(id, &original.id).unwrap();
        store.finish_task(id, "done", "完成", Some("调研结果"), None, None, None).unwrap();
        let info = TaskCompletionInfo { task_id: id.into(), steps: 1, elapsed_sec: 1.0 };
        orch.on_task_completed(info.clone()).await;
        assert_eq!(proactives_sent.load(Ordering::SeqCst), 0);
        assert!(store.completion_pending(id, "dm:wo_owner", 1));
        let sent = Arc::new(AtomicUsize::new(0));
        channels.register_channel_adapter(
            &haro_channels::channel_runtime_key(&original.id, &original.channels[0].id),
            None,
            Arc::new(SpyExternalChannel {
                stream_starts, replies_sent, proactives_sent: sent.clone(),
            }),
        );
        orch.on_task_completed(info.clone()).await;
        orch.on_task_completed(info).await;
        assert_eq!(sent.load(Ordering::SeqCst), 1);
        assert_eq!(proactives_sent.load(Ordering::SeqCst), 0);
        assert!(!store.completion_pending(id, "dm:wo_owner", 1));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn completion_round_is_sent_once_on_each_supported_channel_adapter() {
        use haro_channels::{ChannelAdapter, InboundCallback};
        use haro_core::{BotProfile, ChannelKind};
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counter(ChannelKind, Arc<AtomicUsize>, String);
        #[async_trait]
        impl ChannelAdapter for Counter {
            fn kind(&self) -> ChannelKind { self.0 }
            fn is_online(&self) -> bool { true }
            async fn start_bot(&self, _: BotProfile, _: InboundCallback) -> anyhow::Result<()> { Ok(()) }
            async fn stop(&self) {}
            async fn send_reply(&self, _: &str, _: ChatType, _: &str, _: &str) -> bool { panic!("completion must use the original proactive route") }
            async fn send_proactive_async(&self, target: &str, _: &str) -> bool {
                assert_eq!(target, self.2);
                self.1.fetch_add(1, Ordering::SeqCst);
                true
            }
        }
        for kind in [ChannelKind::WeCom, ChannelKind::Kook, ChannelKind::Telegram, ChannelKind::Discord, ChannelKind::Slack] {
            let (_unused, store, memory, workers, tmp) = test_orchestrator_with(Arc::new(HeuristicOnlyDistiller));
            let mut settings = store.load_settings();
            settings.ensure_bots();
            settings.relay_task_result_via_orchestrator = false;
            let bot = &mut settings.bots[0];
            bot.enabled = true;
            bot.channels[0].channel = kind;
            bot.channels[0].enabled = true;
            let bid = bot.id.clone();
            let cid = bot.channels[0].id.clone();
            store.save_settings(&settings).unwrap();
            let chat = match kind { ChannelKind::Telegram => "tg_123".into(), ChannelKind::Slack => "slack_D123~10.001".into(), _ => format!("{}_123", kind.as_str()) };
            let sk = format!("dm:{chat}");
            store.ensure_session(&sk, ChatType::Dm, &chat, "test", TrustTier::Owner).unwrap();
            store.create_task("T-completion", "completion", "p", "owner_only", HarnessKind::Codex, &tmp.to_string_lossy(), &sk, "running", "test").unwrap();
            store.record_task_bot("T-completion", &bid).unwrap();
            store.finish_task("T-completion", "done", "done", Some("validated"), None, None, None).unwrap();
            let count = Arc::new(AtomicUsize::new(0));
            let channels = ChannelManager::new();
            channels.register_channel_adapter(&haro_channels::channel_runtime_key(&bid, &cid), None, Arc::new(Counter(kind, count.clone(), if kind == ChannelKind::Kook { sk.clone() } else { chat })));
            let bus = EventBus::new(32);
            let evolution = EvolutionEngine::with_distiller(store.clone(), memory.clone(), bus.clone(), Arc::new(HeuristicOnlyDistiller));
            let orch = Orchestrator::new(store.clone(), memory, HarnessRegistry::with_defaults(), channels, workers, evolution, bus)
                .with_catalog_classifier(Arc::new(HeuristicOnlyCatalogClassifier));
            let info = TaskCompletionInfo { task_id: "T-completion".into(), steps: 1, elapsed_sec: 0.1 };
            orch.on_task_completed(info.clone()).await;
            orch.on_task_completed(info).await;
            orch.recover_completion_notifications();
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert_eq!(count.load(Ordering::SeqCst), 1, "{kind:?}");
            assert!(store.is_completion_delivered("T-completion", &sk, 1));
            assert_eq!(store.recent_messages(Some(&sk), 10).len(), 1);
            drop(orch);
            drop(_unused);
            drop(store);
            let _ = std::fs::remove_dir_all(tmp);
        }
    }

    #[tokio::test]
    async fn completion_delivery_is_idempotent_across_restarts_and_deduplicates_identical_text() {
        let (orch, store, _, _, tmp) = test_orchestrator_with(Arc::new(HeuristicOnlyDistiller));
        let mut settings = store.load_settings();
        settings.relay_task_result_via_orchestrator = false;
        store.save_settings(&settings).unwrap();

        let sk = "dm:sim_owner";
        store
            .ensure_session(sk, ChatType::Dm, "sim_owner", "主人", TrustTier::Owner)
            .unwrap();
        let id = "T-dedup-restart";
        store
            .create_task(
                id,
                "结单幂等测试",
                "p",
                "owner_only",
                HarnessKind::Codex,
                &tmp.to_string_lossy(),
                sk,
                "running",
                "进行中",
            )
            .unwrap();

        // 1. 第 1 轮结单并完成通知
        store
            .finish_task(id, "done", "完成", Some("本次核验全部通过"), None, Some(2), Some(500))
            .unwrap();
        let info = TaskCompletionInfo {
            task_id: id.into(),
            steps: 2,
            elapsed_sec: 0.5,
        };
        orch.on_task_completed(info.clone()).await;
        assert!(store.is_completion_delivered(id, sk, 1));
        assert!(store.pending_completion_tasks().unwrap().is_empty());
        assert_eq!(store.recent_messages(Some(sk), 10).len(), 1);

        // 2. 即使重启或回调抖动反复触发 on_task_completed / recover_completion_notifications，也不得重复发送
        orch.on_task_completed(info.clone()).await;
        orch.recover_completion_notifications();
        orch.recover_completion_notifications();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(store.recent_messages(Some(sk), 10).len(), 1);

        // 3. 若因重启续跑在同一任务上开启第 2 轮且产生完全相同的结单正文，5 分钟去重窗口拦截二次推送
        store
            .update_task(id, Some("failed"), Some("模拟重启中断"), None, None)
            .unwrap();
        store.prepare_task_for_manual_resume(id, "重启续跑").unwrap();
        store
            .finish_task(id, "done", "完成", Some("本次核验全部通过"), None, Some(2), Some(500))
            .unwrap();
        orch.on_task_completed(info.clone()).await;
        assert!(store.is_completion_delivered(id, sk, 2));
        assert!(store.pending_completion_tasks().unwrap().is_empty());
        assert_eq!(
            store.recent_messages(Some(sk), 10).len(),
            1,
            "identical completion text within dedup window must not emit a duplicate message"
        );

        // 4. 若产生新的实质性不同结论，仍正常送达
        store
            .update_task(id, Some("failed"), Some("准备二次补充"), None, None)
            .unwrap();
        store.prepare_task_for_manual_resume(id, "补充新结论").unwrap();
        store
            .finish_task(id, "done", "完成", Some("补充实机冒烟通过"), None, Some(3), Some(800))
            .unwrap();
        orch.on_task_completed(info).await;
        let msgs = store.recent_messages(Some(sk), 10);
        assert_eq!(msgs.len(), 2);
        assert!(msgs.iter().any(|m| m.content.contains("补充实机冒烟通过")));

        let _ = std::fs::remove_dir_all(tmp);
    }
}
