    use super::*;
    use haro_core::{BotProfile, InboundMessage, Message, ReplyMode, TrustTier};
    use haro_hub::HeuristicOnlyDistiller;

    pub(super) fn test_app_state() -> (AppState, PathBuf) {
        let tmp = std::env::temp_dir().join(format!(
            "haro-server-test-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let store = Arc::new(Store::open(&tmp.join("state.db")).unwrap());
        let settings = AppSettings {
            skills_install_root: tmp.join("skills").to_string_lossy().to_string(),
            tasks_workspace_root: tmp.join("tasks").to_string_lossy().to_string(),
            ..Default::default()
        };
        store.save_settings(&settings).unwrap();

        let memory = Arc::new(MemoryStore::new(tmp.join("MEMORY.md"), tmp.join("skills")));
        let bus = EventBus::new(32);
        let registry = HarnessRegistry::with_defaults();
        let channels = ChannelManager::new();
        let workers = WorkerPool::new(store.clone(), memory.clone(), registry.clone(), bus.clone());
        let evolution = EvolutionEngine::with_distiller(
            store.clone(),
            memory.clone(),
            bus.clone(),
            Arc::new(HeuristicOnlyDistiller),
        );
        let orchestrator = Orchestrator::new(
            store.clone(),
            memory.clone(),
            registry.clone(),
            channels.clone(),
            workers.clone(),
            evolution.clone(),
            bus.clone(),
        );
        let archive_sync = haro_hub::ArchiveSyncService::new(store.clone(),registry.clone(),workers.clone(),bus.clone());
        let maintenance = haro_hub::SpaceGovernanceService::new(
            store.clone(),
            workers.clone(),
            archive_sync.clone(),
            bus.clone(),
            tmp.clone(),
        );
        let state = AppState {
            inbound_order: Default::default(),
            local_access_token: Arc::new("test-local-token".into()),
            codex_owner_token: Arc::new("test-codex-token".into()),
            mcp_bridge_token: Arc::new("test-mcp-token".into()),
            data_dir: tmp.clone(),
            cache_dir: tmp.clone(),
            vault_root: None,
            hub_url: Arc::new(std::sync::RwLock::new(None)),
            archive_sync,
            maintenance,
            store,
            memory,
            registry,
            channels,
            workers,
            evolution,
            orchestrator,
            bus,
        };
        (state, tmp)
    }

    #[tokio::test]
    async fn inbound_images_preserve_order_and_report_errors_without_secrets() {
        let (state, tmp) = test_app_state();
        state.store.set_kill_switch(true).unwrap();
        let key = (None, "dm:demo".to_owned());
        let (gate, wait) = tokio::sync::oneshot::channel();
        state.inbound_order.lock().unwrap().insert(key, (Uuid::new_v4(), wait));
        let mut msg = InboundMessage {
            attachments:vec![], quote:None,
            images: vec![haro_core::IncomingImage {
                url: "http://127.0.0.1/private".into(), key: Some("secret".into()), quoted: false,
            }],
            direct_sent_ms: None, msg_uid: "first".into(), channel: "wecom".into(),
            bot_id: None, channel_id: None, chat_type: ChatType::Dm, chat_id: "demo".into(),
            sender_id: "demo".into(), sender_name: "demo".into(), content: "看图".into(),
            is_mentioned: true, explicit_trust_tier: None, chat_display_name: None,
        };
        state.inbound_callback()(msg.clone());
        msg.images.clear();
        msg.msg_uid = "second".into();
        state.inbound_callback()(msg.clone());
        msg.chat_id = "other".into();
        msg.msg_uid = "other".into();
        state.inbound_callback()(msg);
        let until_saved = |id: &'static str| async {
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                loop {
                    if let Some(m) = state.store.get_message_by_uid(id) { return m; }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap()
        };
        until_saved("other").await;
        assert!(state.store.get_message_by_uid("second").is_none());
        gate.send(()).unwrap();
        let second = until_saved("second").await;
        let first = until_saved("first").await;
        assert!(first.id < second.id);
        assert_eq!(first.msg_type, "mixed");
        assert_eq!(second.msg_type, "text");
        assert!(haro_channels::incoming::hint(&first).contains("信任范围"));
        assert!(!format!("{first:?}").contains("secret"));
        assert!(!format!("{first:?}").contains("127.0.0.1"));
        drop(state);
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn inbound_kook_image_and_mixed_messages_preview_safely_via_api() {
        let (state, tmp) = test_app_state();
        let kook_dir = tmp.join("kook-images");
        std::fs::create_dir_all(&kook_dir).unwrap();
        let img1_path = kook_dir.join("card-1.png");
        let img2_path = kook_dir.join("card-2.png");
        let png1: Vec<u8> = [
            b"\x89PNG\r\n\x1a\n".as_slice(),
            &13u32.to_be_bytes(),
            b"IHDR",
            &[0u8; 17],
        ]
        .concat();
        let png2: Vec<u8> = [
            b"\x89PNG\r\n\x1a\n".as_slice(),
            &13u32.to_be_bytes(),
            b"IHDR",
            &[1u8; 17],
        ]
        .concat();
        std::fs::write(&img1_path, &png1).unwrap();
        std::fs::write(&img2_path, &png2).unwrap();

        let secret_fake_png = tmp.join("secret.png");
        std::fs::write(&secret_fake_png, &png1).unwrap();

        let meta_mixed = json!({
            "images": [
                { "path": img1_path.to_string_lossy(), "bytes": png1.len(), "mime": "image/png", "quoted": false },
                { "path": img2_path.to_string_lossy(), "bytes": png2.len(), "mime": "image/png", "quoted": false }
            ]
        });
        state
            .store
            .insert_message_with_media(
                "kook-mixed-1",
                "kook",
                ChatType::Dm,
                "kook_3597329697",
                "dm:kook_3597329697",
                "kook_3597329697",
                "Mafty",
                "in",
                "两张截图请看",
                true,
                "mixed",
                Some(&meta_mixed),
            )
            .unwrap();

        let meta_tampered = json!({
            "images": [
                { "path": secret_fake_png.to_string_lossy(), "bytes": png1.len(), "mime": "image/png", "quoted": false }
            ]
        });
        state
            .store
            .insert_message_with_media(
                "kook-tampered-1",
                "kook",
                ChatType::Dm,
                "kook_3597329697",
                "dm:kook_3597329697",
                "kook_3597329697",
                "Mafty",
                "in",
                "【图片】",
                true,
                "image",
                Some(&meta_tampered),
            )
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{addr}");

        let r0 = client
            .get(format!("{base}/api/messages/image?msg_uid=kook-mixed-1&index=0"))
            .send()
            .await
            .unwrap();
        assert_eq!(r0.status(), reqwest::StatusCode::OK);
        assert_eq!(r0.bytes().await.unwrap().as_ref(), png1.as_slice());

        let r1 = client
            .get(format!("{base}/api/messages/image?msg_uid=kook-mixed-1&index=1"))
            .send()
            .await
            .unwrap();
        assert_eq!(r1.status(), reqwest::StatusCode::OK);
        assert_eq!(r1.bytes().await.unwrap().as_ref(), png2.as_slice());

        // 非托管目录文件即使在 data_dir 根目录且是合法 PNG 也必须拒绝
        let r_bad = client
            .get(format!("{base}/api/messages/image?msg_uid=kook-tampered-1&index=0"))
            .send()
            .await
            .unwrap();
        assert_eq!(r_bad.status(), reqwest::StatusCode::FORBIDDEN);

        srv.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn skill_update_decide_and_memory_warnings_api_work_end_to_end() {
        let (state, tmp) = test_app_state();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 创建两份待审核草稿
        let c1 = state
            .store
            .create_skill_candidate(
                "SK-api1",
                "owner-rule-1",
                Some("T-1"),
                "测试提炼原因",
                "---\nname: owner-rule-1\ndescription: 初版说明\n---\n\n# owner-rule-1\n\n1. 步骤一\n",
            )
            .unwrap();
        let c2 = state
            .store
            .create_skill_candidate(
                "SK-api2",
                "owner-rule-2",
                None,
                "待驳回草稿",
                "---\nname: owner-rule-2\ndescription: 测试驳回\n---\n\n# owner-rule-2\n\n1. 步骤\n",
            )
            .unwrap();

        // 非法改名应被 400 拒绝
        let bad_res: Value = client
            .post(format!("{base}/api/skills/update"))
            .json(&json!({
                "candidate_id": c1.candidate_id,
                "skill_name": "Bad_Name",
                "markdown_content": "---\nname: Bad_Name\ndescription: ok\n---\n\nbody"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_res["status_code"], 400);

        // 在线改名 + 批准安装（带校验与 installed_path 回写）
        let good_md = "---\nname: check-db-migration\ndescription: 校验迁移脚本规范\n---\n\n# check-db-migration\n\n1. 核对表字段\n";
        let approve_res: Value = client
            .post(format!("{base}/api/skills/decide"))
            .json(&json!({
                "candidate_id": c1.candidate_id,
                "approve": true,
                "skill_name": "check-db-migration",
                "markdown_content": good_md
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(approve_res["status_code"], 0);
        assert_eq!(approve_res["data"]["skill_candidate"]["status"], "installed");
        assert_eq!(
            approve_res["data"]["skill_candidate"]["skill_name"],
            "check-db-migration"
        );
        let installed_path = approve_res["data"]["skill_candidate"]["installed_path"]
            .as_str()
            .unwrap();
        assert!(PathBuf::from(installed_path).exists());

        // 驳回另一条草稿
        let reject_res: Value = client
            .post(format!("{base}/api/skills/decide"))
            .json(&json!({
                "candidate_id": c2.candidate_id,
                "approve": false
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(reject_res["status_code"], 0);
        assert_eq!(reject_res["data"]["skill_candidate"]["status"], "rejected");

        // 保存含未知章节标题的 MEMORY.md，应返回 warnings
        let mem_res: Value = client
            .post(format!("{base}/api/memory/save"))
            .json(&json!({
                "content": "# 长期记忆\n\n## 对外公开口径\n- 礼貌\n\n## 未标识章节\n- 规则\n"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(mem_res["status_code"], 0);
        assert_eq!(mem_res["data"]["warnings"].as_array().unwrap().len(), 1);

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn local_secret_alone_cannot_send_or_list_groups(){
        let (state,_) = test_app_state();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("x-haro-token",state.local_access_token.parse().unwrap());
        let q=json!({"session_key":"dm:owner","query":"群","text":"消息"});
        let list=hub_list_groups(State(state.clone()),headers.clone(),None,Json(q.clone())).await;
        let send=hub_send_group_message(State(state),headers,None,Json(q)).await;
        assert_eq!(list.0["status_code"],403);
        assert_eq!(send.0["status_code"],403);
    }

    #[tokio::test]
    async fn hub_send_image_and_preview_endpoint_work_end_to_end() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message as WsMsg;
        use haro_channels::{wecom::WeComChannel, ChannelAdapter, InboundCallback};
        use haro_core::{BotProfile, ChannelKind, HarnessKind};

        let (state, tmp) = test_app_state();
        state
            .store
            .ensure_session("dm:mafty_real", ChatType::Dm, "mafty_real", "主人", TrustTier::Owner)
            .unwrap();
        state
            .store
            .ensure_session("dm:ext_client", ChatType::Dm, "ext_client", "客户", TrustTier::External)
            .unwrap();

        // 1. 启动本地模拟企微 WebSocket 网关并挂载到 ChannelManager
        let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_frames = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let ws_frames_srv = ws_frames.clone();

        let ws_srv = tokio::spawn(async move {
            let (stream, _) = ws_listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut write, mut read) = ws.split();
            while let Some(Ok(msg)) = futures_util::StreamExt::next(&mut read).await {
                let WsMsg::Text(txt) = msg else { continue };
                let frame: Value = serde_json::from_str(&txt).unwrap();
                ws_frames_srv.lock().unwrap().push(frame.clone());
                let cmd = frame.get("cmd").and_then(Value::as_str).unwrap_or("");
                let req_id = frame.pointer("/headers/req_id").and_then(Value::as_str).unwrap_or("");
                let reply = match cmd {
                    "aibot_upload_media_init" => json!({
                        "headers": { "req_id": req_id },
                        "errcode": 0,
                        "body": { "upload_id": "up_e2e_1" }
                    }),
                    "aibot_upload_media_finish" => json!({
                        "headers": { "req_id": req_id },
                        "errcode": 0,
                        "body": { "media_id": "MEDIA_E2E_001" }
                    }),
                    _ => json!({
                        "headers": { "req_id": req_id },
                        "errcode": 0,
                        "errmsg": "ok"
                    }),
                };
                if write.send(WsMsg::Text(reply.to_string().into())).await.is_err() {
                    break;
                }
            }
        });

        let ch = Arc::new(WeComChannel::new_with_url(format!("ws://{ws_addr}")));
        let cb: InboundCallback = Arc::new(|_| {});
        ch.start_bot(
            BotProfile {
                id: "bot-e2e".into(),
                name: "哈罗".into(),
                channel: ChannelKind::WeCom,
                enabled: true,
                app_id: "bot_id".into(),
                secret: "sec".into(),
                owner_user_ids: vec!["mafty_real".into()],
                orchestrator_harness: HarnessKind::Antigravity,
                orchestrator_model: None,
                orchestrator_reasoning_effort: None,
                workspace_root: String::new(),
                orchestrator_workspace: "/tmp".into(),
                default_worker_harness: HarnessKind::Antigravity,
                default_worker_model: None,
                default_worker_reasoning_effort: None,
                tasks_workspace_root: "/tmp".into(),
                repositories_root: String::new(),
                routing_rules: vec![],
                channels: vec![],
                channels_initialized: false,
                permission_groups: vec![],
            },
            cb,
        )
        .await
        .unwrap();
        for _ in 0..40 {
            if ch.is_online() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(ch.is_online());
        let mut img_cfg = state.store.load_settings();
        img_cfg.owner_user_ids = vec!["mafty_real".into()];
        img_cfg.bots.clear();
        img_cfg.ensure_bots();
        state.store.save_settings(&img_cfg).unwrap();
        state
            .channels
            .register_haro_channels("bot-e2e", Some("dm:mafty_real"), ch.clone());

        // 2. 启动本地 Axum Hub 服务
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        let img_path = tmp.join("haro_preview.png");
        let mut png_bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        png_bytes.extend_from_slice(&13u32.to_be_bytes());
        png_bytes.extend_from_slice(b"IHDR");
        png_bytes.extend_from_slice(&[0u8; 17]);
        std::fs::write(&img_path, &png_bytes).unwrap();

        // 外部会话调用 /api/hub/send-image 必须返回 403
        let denied: Value = client
            .post(format!("{base}/api/hub/send-image"))
            .json(&json!({
                "session_key": "dm:ext_client",
                "image_path": img_path.to_string_lossy(),
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(denied["status_code"], 403);

        // 主人私聊调用 /api/hub/send-image 成功上传并发送，且记录到 DB
        let ok_res: Value = client
            .post(format!("{base}/api/hub/send-image"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "session_key": "dm:mafty_real",
                "image_path": img_path.to_string_lossy(),
                "caption": "像素哈罗出图预览"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ok_res["status_code"], 0);
        assert_eq!(ok_res["data"]["sent"], true);
        assert_eq!(ok_res["data"]["media_id"], "MEDIA_E2E_001");
        let msg_uid = ok_res["data"]["msg_uid"].as_str().unwrap();

        // /api/messages/image 预览接口可安全回传图片字节
        let preview_resp = client
            .get(format!("{base}/api/messages/image?msg_uid={msg_uid}"))
            .send()
            .await
            .unwrap();
        assert_eq!(preview_resp.status(), 200);
        assert_eq!(
            preview_resp.headers().get("content-type").and_then(|v| v.to_str().ok()),
            Some("image/png")
        );
        assert_eq!(preview_resp.bytes().await.unwrap().as_ref(), png_bytes.as_slice());

        // 确认 WS 确实发出了 image 帧与说明 markdown 帧
        let sent_cmds: Vec<String> = ws_frames
            .lock()
            .unwrap()
            .iter()
            .filter_map(|f| f.get("cmd").and_then(Value::as_str).map(str::to_string))
            .collect();
        assert!(sent_cmds.contains(&"aibot_upload_media_init".to_string()));
        assert!(sent_cmds.contains(&"aibot_upload_media_chunk".to_string()));
        assert!(sent_cmds.contains(&"aibot_upload_media_finish".to_string()));
        assert_eq!(
            sent_cmds.iter().filter(|c| c.as_str() == "aibot_send_msg").count(),
            2
        );

        ch.stop().await;
        ws_srv.abort();
        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn hub_spawn_task_returns_409_on_concurrent_self_iteration() {
        let (state, tmp) = test_app_state();
        let mut cfg = state.store.load_settings();
        cfg.owner_user_ids = vec!["mafty".into()];
        cfg.bots.clear();
        cfg.ensure_bots();
        state.store.save_settings(&cfg).unwrap();
        let hub_repo = tmp.join("hub-repo");
        std::fs::create_dir_all(&hub_repo).unwrap();
        state.workers.set_hub_repo_root(&hub_repo);
        state
            .store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        state
            .store
            .create_task(
                "T-running-self",
                "进行中的中枢改造",
                "修改代码",
                "owner_only",
                haro_core::HarnessKind::Codex,
                hub_repo.to_str().unwrap(),
                "dm:mafty",
                "running",
                "执行中",
            )
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let res: Value = client
            .post(format!("http://{addr}/api/hub/spawn-task"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "session_key": "dm:mafty",
                "title": "第二个中枢迭代任务",
                "prompt": "再改一次",
                "workspace_path": hub_repo.to_string_lossy(),
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        assert_eq!(res["status_code"], 409);
        let msg = res["status_msg"].as_str().unwrap();
        assert!(msg.contains("T-running-self"));
        assert!(msg.contains("进行中的中枢改造"));

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn kanban_board_move_rename_retry_images_and_workspace_guard_work() {
        let (state, tmp) = test_app_state();
        state
            .store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();

        let task_ws = tmp.join("tasks").join("T-img-task");
        std::fs::create_dir_all(&task_ws).unwrap();
        let img_file = task_ws.join("kanban_preview.png");
        let mut png_bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        png_bytes.extend_from_slice(&13u32.to_be_bytes());
        png_bytes.extend_from_slice(b"IHDR");
        png_bytes.extend_from_slice(&[0u8; 17]);
        std::fs::write(&img_file, &png_bytes).unwrap();

        let t_run = state
            .store
            .create_task(
                "T-20261211-001-aaaa",
                "进行中任务",
                "执行检查",
                "owner_only",
                haro_core::HarnessKind::Antigravity,
                task_ws.to_str().unwrap(),
                "dm:mafty",
                "running",
                "推进中",
            )
            .unwrap();
        let t_done = state
            .store
            .create_task(
                "T-20261211-002-bbbb",
                "已完成带图任务",
                "画草图",
                "owner_only",
                haro_core::HarnessKind::Antigravity,
                task_ws.to_str().unwrap(),
                "dm:mafty",
                "done",
                "完成",
            )
            .unwrap();
        state.store.update_task(
            &t_done.task_id,
            Some("done"),
            Some("完成"),
            Some(&format!("已产出预览图 `{}`", img_file.display())),
            None,
        );
        let t_fail = state
            .store
            .create_task(
                "T-20261211-003-cccc",
                "异常可重试任务",
                "重新核对一下",
                "owner_only",
                haro_core::HarnessKind::Codex,
                task_ws.to_str().unwrap(),
                "dm:mafty",
                "failed",
                "超时失败",
            )
            .unwrap();
        let t_wait = state
            .store
            .create_task(
                "T-20261211-004-dddd",
                "待拍板高危操作",
                "准备发布",
                "owner_only",
                haro_core::HarnessKind::Codex,
                task_ws.to_str().unwrap(),
                "dm:mafty",
                "waiting_approval",
                "待审批",
            )
            .unwrap();
        state
            .store
            .create_approval("AP-1", &t_wait.task_id, "dm:mafty", "deploy", "发布")
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. 禁止非法状态篡改：进行中禁止强拖成 done，进行中禁止归档，已完成禁止重试或中止
        let bad_reorder: Value = client
            .post(format!("{base}/api/tasks/board-move"))
            .json(&json!({ "task_id": t_run.task_id, "action": "reorder", "target_column": "done", "target_order": 1.0 }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_reorder["status_code"], 409);

        let bad_archive_run: Value = client
            .post(format!("{base}/api/tasks/board-move"))
            .json(&json!({ "task_id": "#1", "action": "archive" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_archive_run["status_code"], 409);

        let bad_retry_done: Value = client
            .post(format!("{base}/api/tasks/board-move"))
            .json(&json!({ "task_id": "#2", "action": "retry" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_retry_done["status_code"], 409);

        let bad_cancel_done: Value = client
            .post(format!("{base}/api/tasks/cancel"))
            .json(&json!({ "task_id": "#2" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_cancel_done["status_code"], 409);

        // 2. 支持用短号改标题、同栏排序、归档/还原
        let renamed: Value = client
            .post(format!("{base}/api/tasks/rename"))
            .json(&json!({ "task_id": "#2", "title": "精修草图并验收" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(renamed["status_code"], 0);
        assert_eq!(renamed["data"]["task"]["title"], "精修草图并验收");

        let archived: Value = client
            .post(format!("{base}/api/tasks/board-move"))
            .json(&json!({ "task_id": "#2", "action": "archive" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(archived["status_code"], 0);
        assert_eq!(archived["data"]["task"]["archived"], true);
        assert_eq!(archived["data"]["task"]["status"], "done");

        let unarchived: Value = client
            .post(format!("{base}/api/tasks/board-move"))
            .json(&json!({ "task_id": "#2", "action": "unarchive" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(unarchived["status_code"], 0);
        assert_eq!(unarchived["data"]["task"]["archived"], false);

        // 3. 待拍板批准推进 / 驳回，以及失败任务重试新开一条（原失败记录不变）
        let retried: Value = client
            .post(format!("{base}/api/tasks/board-move"))
            .json(&json!({ "task_id": t_fail.task_id, "action": "retry" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(retried["status_code"], 0);
        assert_eq!(retried["data"]["retried_task"]["short_id"], 5);
        assert_eq!(state.store.get_task(&t_fail.task_id).unwrap().status, "failed");

        let rejected: Value = client
            .post(format!("{base}/api/tasks/board-move"))
            .json(&json!({ "task_id": "#4", "action": "reject" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(rejected["status_code"], 409);
        for path in [
            "approvals/review",
            "approvals/decide",
            "bots/save",
            "settings",
        ] {
            let denied = client
                .post(format!("{base}/api/{path}"))
                .json(&json!({}))
                .send()
                .await
                .unwrap();
            assert_eq!(denied.status(), 401);
        }
        let review: Value = client
            .post(format!("{base}/api/approvals/review"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({"approval_id":"AP-1"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        for expected in [0, 409] {
            let result: Value = client
                .post(format!("{base}/api/approvals/decide"))
                .header("x-haro-token", state.local_access_token.as_str())
                .json(&json!({"approval_id":"AP-1","code":review["data"]["code"],"approve":false}))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(result["status_code"], expected);
        }
        assert_eq!(
            state.store.get_task(&t_wait.task_id).unwrap().status,
            "cancelled"
        );

        // 4. 任务产出图列表与按索引安全回传
        let imgs: Value = client
            .get(format!("{base}/api/tasks/images?task_id=%232"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(imgs["status_code"], 0);
        assert_eq!(imgs["data"]["items"].as_array().unwrap().len(), 1);
        let img_url = imgs["data"]["items"][0]["url"].as_str().unwrap();
        let img_resp = client.get(format!("{base}{img_url}")).send().await.unwrap();
        assert_eq!(img_resp.status(), 200);
        assert_eq!(img_resp.bytes().await.unwrap().as_ref(), png_bytes.as_slice());

        // 5. 工作目录打开校验拒绝敏感路径
        assert!(validate_open_workspace_dir(task_ws.to_str().unwrap(), &[AppSettings::data_dir()]).is_ok());
        assert!(validate_open_workspace_dir("/etc", &[AppSettings::data_dir()]).is_err());
        assert!(validate_open_workspace_dir(&AppSettings::data_dir().to_string_lossy(), &[AppSettings::data_dir()]).is_err());

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn contacts_preferences_and_state_enrichment_mask_secrets_and_ids() {
        let (state, tmp) = test_app_state();
        let mut settings = state.store.load_settings();
        settings.owner_user_ids = vec!["wo7Vv_OWNER_5566".into()];
        settings.ensure_bots();
        settings.bots[0].owner_user_ids = vec!["wo7Vv_OWNER_5566".into()];
        state.store.save_settings(&settings).unwrap();

        state
            .store
            .ensure_session(
                "dm:wo7Vv_OWNER_5566",
                ChatType::Dm,
                "wo7Vv_OWNER_5566",
                "wo7Vv_OWNER_5566",
                TrustTier::Owner,
            )
            .unwrap();
        state
            .store
            .insert_message(
                "msg-raw-owner",
                "wecom",
                ChatType::Dm,
                "wo7Vv_OWNER_5566",
                "dm:wo7Vv_OWNER_5566",
                "wo7Vv_OWNER_5566",
                "wo7Vv_OWNER_5566",
                "in",
                "检查状态",
                true,
            )
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. 保存主人称呼、深色主题与可选企微自建应用凭证，返回必须脱敏 corp_secret
        let pref_res: Value = client
            .post(format!("{base}/api/preferences"))
            .json(&json!({
                "owner_display_name": "掌柜",
                "wecom_corp_id": "ww_corp_abc",
                "wecom_corp_secret": "super_secret_corp_token",
                "ui_theme": "dark"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pref_res["status_code"], 0);
        assert_eq!(pref_res["data"]["settings"]["owner_display_name"], "掌柜");
        assert_eq!(pref_res["data"]["settings"]["ui_theme"], "dark");
        assert_eq!(pref_res["data"]["settings"]["channels"]["wecom"]["corp_id"], "ww_corp_abc");
        assert_eq!(pref_res["data"]["settings"]["channels"]["wecom"]["corp_secret"], "");
        assert_eq!(pref_res["data"]["settings"]["secret_flags"]["wecom_corp"], true);

        // 2. 点击改备注接口写入手动备注并同步 state 展示
        let alias_res: Value = client
            .post(format!("{base}/api/contacts/update"))
            .json(&json!({
                "contact_id": "wo7Vv_OWNER_5566",
                "kind": "user",
                "display_name": "李老板"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(alias_res["status_code"], 0);
        assert_eq!(alias_res["data"]["resolved_display_name"], "李老板");

        let state_res: Value = client
            .get(format!("{base}/api/state"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(state_res["status_code"], 0);
        assert_eq!(
            state_res["data"]["sessions"][0]["resolved_display_name"],
            "李老板"
        );
        assert_eq!(state_res["data"]["sessions"][0]["trust_tier_label"], "主人");
        assert_eq!(
            state_res["data"]["recent_messages"][0]["sender_display_name"],
            "李老板"
        );
        assert_eq!(
            state_res["data"]["recent_messages"][0]["session_display_name"],
            "李老板"
        );

        // 3. 通过 /api/bots/save 新增主人 ID 时自动刷新其历史私聊窗口称呼
        state
            .store
            .ensure_session(
                "dm:wo7Vv_NEW_OWNER_8899",
                ChatType::Dm,
                "wo7Vv_NEW_OWNER_8899",
                "私聊用户 · 尾号8899",
                TrustTier::Owner,
            )
            .unwrap();
        let mut primary_bot = state_res["data"]["settings"]["bots"][0].clone();
        primary_bot["owner_user_ids"] = json!(["wo7Vv_OWNER_5566", "wo7Vv_NEW_OWNER_8899"]);
        let bot_res: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&primary_bot)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bot_res["status_code"], 0);
        assert_eq!(
            state
                .store
                .get_session("dm:wo7Vv_NEW_OWNER_8899")
                .unwrap()
                .display_name,
            "掌柜"
        );

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn api_state_uses_cached_probes_without_spawning_heavy_probe_and_batches_enrichment() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use haro_core::{HarnessInfo, HarnessKind};
        use haro_harness::{Harness, TurnHooks, TurnRequest, TurnResult};

        struct ProbeCountingHarness {
            heavy: Arc<AtomicUsize>,
            fast: Arc<AtomicUsize>,
        }
        #[async_trait::async_trait]
        impl Harness for ProbeCountingHarness {
            fn kind(&self) -> HarnessKind {
                HarnessKind::Codex
            }
            async fn probe(&self) -> HarnessInfo {
                let n = self.heavy.fetch_add(1, Ordering::SeqCst) + 1;
                HarnessInfo {
                    kind: HarnessKind::Codex,
                    display_name: "Codex".into(),
                    available: true,
                    app_installed: false,
                    binary_path: Some("/usr/local/bin/codex".into()),
                    version: Some(format!("2.0.{n}")),
                    capabilities: vec![],
                    models: vec![],
                    default_model: None,
                    model_source: "mock".into(),
                    models_live: false,
                    note: "heavy".into(),
                }
            }
            async fn probe_fast(&self) -> HarnessInfo {
                self.fast.fetch_add(1, Ordering::SeqCst);
                HarnessInfo {
                    kind: HarnessKind::Codex,
                    display_name: "Codex".into(),
                    available: true,
                    app_installed: false,
                    binary_path: Some("/usr/local/bin/codex".into()),
                    version: None,
                    capabilities: vec![],
                    models: vec![],
                    default_model: None,
                    model_source: "mock".into(),
                    models_live: false,
                    note: "fast".into(),
                }
            }
            async fn run_turn(&self, _: TurnRequest, _: TurnHooks) -> anyhow::Result<TurnResult> {
                unreachable!()
            }
        }

        let (mut state, tmp) = test_app_state();
        let heavy = Arc::new(AtomicUsize::new(0));
        let fast = Arc::new(AtomicUsize::new(0));
        state.registry.register(Arc::new(ProbeCountingHarness {
            heavy: heavy.clone(),
            fast: fast.clone(),
        }));

        state
            .store
            .ensure_session("dm:owner", ChatType::Dm, "owner", "主人", TrustTier::Owner)
            .unwrap();
        let cls = json!({"action":"existing_epic","epic_id":"epic-visual-board","reason":"批量富化测试"});
        state
            .store
            .create_task_classified(
                "T-state-batch",
                "状态批量富化任务",
                "验证",
                "owner_only",
                HarnessKind::Codex,
                tmp.to_str().unwrap(),
                "dm:owner",
                "done",
                "ok",
                Some(&cls),
                None,
                None,
            )
            .unwrap();
        state.store.update_task(
            "T-state-batch",
            Some("done"),
            Some("ok"),
            None,
            Some("codex:44444444-5555-4666-8777-888888888888"),
        );
        state.store.catalog_register_sessions().unwrap();
        state
            .store
            .create_approval(
                "APR-state-batch",
                "T-state-batch",
                "dm:owner",
                "skill_promote",
                "批准沉淀",
            )
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. 请求 /api/state 不得触发重探测，且任务 epic_id/theme_id/archive_sync 与审批关联标题完整富化
        let state_res: Value = client
            .get(format!("{base}/api/state"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(state_res["status_code"], 0);
        assert_eq!(heavy.load(Ordering::SeqCst), 0);
        assert_eq!(fast.load(Ordering::SeqCst), 1);

        let tasks = state_res["data"]["tasks"].as_array().unwrap();
        let t = tasks
            .iter()
            .find(|x| x["task_id"] == "T-state-batch")
            .expect("task present");
        assert_eq!(t["epic_id"], "epic-visual-board");
        assert!(t["theme_id"].as_str().is_some());
        assert!(t["archive_sync"]["sessions"].is_array());
        let approvals = state_res["data"]["approvals"].as_array().unwrap();
        assert_eq!(approvals[0]["task_title"], "状态批量富化任务");

        // 2. 显式调用 /api/harnesses 执行全量探测并更新缓存
        let harnesses_res: Value = client
            .get(format!("{base}/api/harnesses"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(harnesses_res["status_code"], 0);
        assert_eq!(heavy.load(Ordering::SeqCst), 1);

        // 3. 再次请求 /api/state 命中缓存版本号且不再重探测
        let state_res2: Value = client
            .get(format!("{base}/api/state"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let codex2 = state_res2["data"]["harnesses"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["kind"] == "codex")
            .unwrap();
        assert_eq!(codex2["version"], "2.0.1");
        assert_eq!(heavy.load(Ordering::SeqCst), 1);

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn api_state_caps_lists_paginates_history_with_fts_and_sse_emits_sync_resync_on_lag() {
        let (mut state, tmp) = test_app_state();
        // 使用较小缓冲验证 SSE Lagged 时会补发 sync_resync 事件，同时正常连接使用 1024 容量
        state.bus = EventBus::new(2);

        for i in 1..=120 {
            let cid = format!("u-{i:03}");
            let sk = format!("dm:{cid}");
            state
                .store
                .ensure_session(&sk, ChatType::Dm, &cid, &format!("用户{i:03}"), TrustTier::Owner)
                .unwrap();
            state
                .store
                .upsert_contact_manual(&cid, "user", &format!("通讯录{i:03}"), None)
                .unwrap();
            let content = if i == 1 {
                "最早第一条：请排查高用量锁卡顿与历史召回".to_string()
            } else {
                format!("常规分页消息 {i:03}")
            };
            state
                .store
                .insert_message(
                    &format!("msg-srv-{i:03}"),
                    "wecom",
                    ChatType::Dm,
                    &cid,
                    &sk,
                    &cid,
                    &format!("通讯录{i:03}"),
                    "in",
                    &content,
                    true,
                )
                .unwrap();
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. /api/state 返回受控分页首屏切片与精确总数/游标
        let st_res: Value = client
            .get(format!("{base}/api/state"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st_res["status_code"], 0);
        assert_eq!(st_res["data"]["sessions"].as_array().unwrap().len(), 50);
        assert_eq!(st_res["data"]["sessions_total"], 120);
        assert_eq!(st_res["data"]["sessions_has_more"], true);
        assert_eq!(st_res["data"]["contacts"].as_array().unwrap().len(), 100);
        assert_eq!(st_res["data"]["contacts_total"], 120);
        assert_eq!(st_res["data"]["contacts_has_more"], true);
        assert_eq!(st_res["data"]["recent_messages"].as_array().unwrap().len(), 60);
        assert_eq!(st_res["data"]["messages_total"], 120);
        assert_eq!(st_res["data"]["messages_has_more"], true);
        let before_id = st_res["data"]["messages_next_before_id"].as_i64().unwrap();

        // 2. 向前翻页 & FTS 全文检索第 1 条古老消息均精确命中
        let page2: Value = client
            .get(format!("{base}/api/sessions/messages?limit=60&before_id={before_id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(page2["data"]["items"].as_array().unwrap().len(), 60);
        assert_eq!(page2["data"]["has_more"], false);
        assert_eq!(page2["data"]["items"][0]["msg_uid"], "msg-srv-001");

        let fts_hit: Value = client
            .get(format!("{base}/api/sessions/messages"))
            .query(&[("q", "高用量 锁")])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(fts_hit["data"]["total"], 1);
        assert_eq!(fts_hit["data"]["items"][0]["msg_uid"], "msg-srv-001");

        let sess_p2: Value = client
            .get(format!("{base}/api/sessions?limit=50&offset=100"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sess_p2["data"]["items"].as_array().unwrap().len(), 20);
        assert_eq!(sess_p2["data"]["has_more"], false);

        // /api/contacts?contact_id=... 精确查回超过第 100 位的老联系人详情及备注，绝不遗漏
        let _ = state.store.upsert_contact_manual("u-001", "user", "第一位老同学", Some("老长备注内容"));
        let contact_exact: Value = client
            .get(format!("{base}/api/contacts?contact_id=u-001"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(contact_exact["data"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(contact_exact["data"]["items"][0]["note"], "老长备注内容");

        // 3. SSE 客户端慢消费引发 Broadcast Lagged 时，主动下发 sync_resync 补偿事件
        let mut resp = client.get(format!("{base}/api/events")).send().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        for n in 0..8 {
            state.bus.publish("message_created", &json!({ "seq": n }));
        }
        let body_text = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let mut acc = String::new();
            while let Ok(Some(chunk)) = resp.chunk().await {
                acc.push_str(&String::from_utf8_lossy(&chunk));
                if acc.contains("sync_resync") {
                    break;
                }
            }
            acc
        })
        .await
        .unwrap();
        assert!(body_text.contains("sync_resync"), "expected sync_resync SSE event, got: {body_text}");

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn messages_calendar_day_pagination_search_context_jump_and_bot_filter_work_end_to_end() {
        let (state, tmp) = test_app_state();
        let mut settings = state.store.load_settings();
        settings.bots = vec![
            BotProfile {
                id: "bot-haro".into(),
                name: "哈罗".into(),
                channel: haro_core::ChannelKind::WeCom,
                enabled: true,
                app_id: "id1".into(),
                secret: "sec1".into(),
                owner_user_ids: vec!["mafty".into()],
                orchestrator_harness: haro_core::HarnessKind::Antigravity,
                orchestrator_model: None,
                orchestrator_reasoning_effort: None,
                workspace_root: String::new(),
                orchestrator_workspace: "/tmp".into(),
                default_worker_harness: haro_core::HarnessKind::Antigravity,
                default_worker_model: None,
                default_worker_reasoning_effort: None,
                tasks_workspace_root: "/tmp".into(),
                repositories_root: String::new(),
                routing_rules: vec![],
                channels: vec![],
                channels_initialized: false,
                permission_groups: vec![],
            },
            BotProfile {
                id: "bot-ops".into(),
                name: "运维助手".into(),
                channel: haro_core::ChannelKind::WeCom,
                enabled: true,
                app_id: "id2".into(),
                secret: "sec2".into(),
                owner_user_ids: vec!["mafty".into()],
                orchestrator_harness: haro_core::HarnessKind::Codex,
                orchestrator_model: None,
                orchestrator_reasoning_effort: None,
                workspace_root: String::new(),
                orchestrator_workspace: "/tmp".into(),
                default_worker_harness: haro_core::HarnessKind::Codex,
                default_worker_model: None,
                default_worker_reasoning_effort: None,
                tasks_workspace_root: "/tmp".into(),
                repositories_root: String::new(),
                routing_rules: vec![],
                channels: vec![],
                channels_initialized: false,
                permission_groups: vec![],
            },
        ];
        state.store.save_settings(&settings).unwrap();
        state
            .store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        state
            .store
            .ensure_session("group:ops", ChatType::Group, "ops", "运维群", TrustTier::Internal)
            .unwrap();

        // 插入跨月数据：2026-11-28 (bot-haro)、2026-12-10 x 5 (bot-haro & bot-ops)
        let nov_ts = 1_795_833_600_000i64; // 2026-11-28 02:40 UTC -> 10:40 +08:00
        let dec_ts = 1_796_870_400_000i64; // 2026-12-10 02:40 UTC -> 10:40 +08:00
        let nov_msg = state
            .store
            .insert_message_full(
                "srv-nov-1",
                "wecom",
                "bot-haro",
                ChatType::Dm,
                "mafty",
                "dm:mafty",
                "mafty",
                "主人",
                "in",
                "上个月的核心归档检索锚点",
                true,
                "text",
                None,
                Some(nov_ts),
            )
            .unwrap();
        let mut mid_dec_id = 0i64;
        for i in 1..=9 {
            let bot = if i % 2 == 0 { "bot-ops" } else { "bot-haro" };
            let dir = if i % 2 == 0 { "out" } else { "in" };
            let m = state
                .store
                .insert_message_full(
                    &format!("srv-dec-{i}"),
                    "wecom",
                    bot,
                    ChatType::Group,
                    "ops",
                    "group:ops",
                    if dir == "out" { "digital_employee" } else { "u_ops" },
                    if dir == "out" { "运维助手" } else { "老王" },
                    dir,
                    &format!("十二月十日运维消息第 {i} 条 关键指标核查"),
                    false,
                    "text",
                    None,
                    Some(dec_ts + i * 1000),
                )
                .unwrap();
            if i == 5 {
                mid_dec_id = m.id;
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. /api/messages/calendar 返回按月天数、latest_date 与跨月上一有消息日
        let cal: Value = client
            .get(format!("{base}/api/messages/calendar?month=2026-12&tz_offset_minutes=480"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cal["status_code"], 0);
        assert_eq!(cal["data"]["latest_date"], "2026-12-10");
        assert_eq!(cal["data"]["prev_month_last_date"], "2026-11-28");
        assert_eq!(cal["data"]["days"][0]["date"], "2026-12-10");
        assert_eq!(cal["data"]["days"][0]["count"], 9);

        // 非法月份返回 400
        let bad_cal: Value = client
            .get(format!("{base}/api/messages/calendar?month=2026-99"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_cal["status_code"], 400);

        // 2. 按机器人筛选 bot-ops，仅命中 4 条偶数条且 bot_display_name 正确
        let cal_ops: Value = client
            .get(format!("{base}/api/messages/calendar?month=2026-12&tz_offset_minutes=480&bot_id=bot-ops"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cal_ops["data"]["days"][0]["count"], 4);
        assert_eq!(cal_ops["data"]["prev_month_last_date"], Value::Null);

        let ops_msgs: Value = client
            .get(format!("{base}/api/messages?date=2026-12-10&tz_offset_minutes=480&bot_id=bot-ops"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ops_msgs["data"]["total"], 4);
        assert_eq!(ops_msgs["data"]["items"][0]["bot_display_name"], "运维助手");

        // 3. 跨天 FTS5 全局搜索命中两条（11-28 与 12-10），并能 around_id 跳转上下文
        let search_res: Value = client
            .get(format!("{base}/api/messages?tz_offset_minutes=480"))
            .query(&[("q", "核心归档检索锚点")])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(search_res["data"]["total"], 1);
        assert_eq!(search_res["data"]["items"][0]["id"], nov_msg.id);
        assert_eq!(search_res["data"]["items"][0]["local_date"], "2026-11-28");

        let jump_res: Value = client
            .get(format!("{base}/api/messages?date=2026-12-10&tz_offset_minutes=480&around_id={mid_dec_id}&limit=4"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(jump_res["data"]["anchor_id"], mid_dec_id);
        assert_eq!(jump_res["data"]["has_more_older"], true);
        assert_eq!(jump_res["data"]["has_more_newer"], true);
        let jumped_ids: Vec<i64> = jump_res["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["id"].as_i64())
            .collect();
        assert!(jumped_ids.contains(&mid_dec_id));

        // 4. 开启急停免调外部 LLM CLI，测试模拟器可指定 bot_id 落库并持久化归属
        state.store.set_kill_switch(true).unwrap();
        let sim_res: Value = client
            .post(format!("{base}/api/simulator/send"))
            .json(&json!({
                "chat_type": "dm",
                "chat_id": "sim_ops_user",
                "chat_display_name": "测试运维",
                "sender_id": "sim_ops_user",
                "sender_name": "测试运维",
                "trust_tier": "internal",
                "content": "只查一下状态",
                "is_mentioned": true,
                "bot_id": "bot-ops"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sim_res["status_code"], 0);
        let latest_sim = state.store.latest_session_bot_id("dm:sim_ops_user");
        assert_eq!(latest_sim.as_deref(), Some("bot-ops"));

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn save_bot_persists_repositories_root_and_exposes_effective_root() {
        let tmp = std::env::temp_dir().join(format!(
            "haro-srv-reporoot-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let state = AppState::bootstrap(tmp.clone()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        let saved: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "id": "bot-wecom-main",
                "name": "哈罗",
                "channel": "wecom",
                "enabled": true,
                "app_id": "b1",
                "secret": "",
                "owner_user_ids": ["mafty"],
                "orchestrator_harness": "antigravity",
                "orchestrator_workspace": "/tmp",
                "default_worker_harness": "antigravity",
                "tasks_workspace_root": "/tmp",
                "repositories_root": "/tmp/custom-company-repos",
                "routing_rules": []
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved["status_code"], 0);
        assert_eq!(
            saved["data"]["settings"]["effective_repositories_root"],
            "/tmp/custom-company-repos"
        );
        assert_eq!(
            saved["data"]["settings"]["bots"][0]["repositories_root"],
            "/tmp/custom-company-repos"
        );

        let fetched: Value = client
            .get(format!("{base}/api/state"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            fetched["data"]["settings"]["repositories_root"],
            "/tmp/custom-company-repos"
        );
        assert_eq!(
            fetched["data"]["settings"]["effective_repositories_root"],
            "/tmp/custom-company-repos"
        );
        assert!(fetched["data"]["settings"]["default_repositories_root"].is_string());

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn save_bot_with_workspace_root_exposes_derived_effective_paths() {
        let tmp = std::env::temp_dir().join(format!(
            "haro-srv-wsroot-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let state = AppState::bootstrap(tmp.clone()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        let ws_root = tmp.join("haro-workspace");
        let saved: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "id": "bot-wecom-main",
                "name": "哈罗",
                "channel": "wecom",
                "enabled": true,
                "app_id": "b1",
                "secret": "",
                "owner_user_ids": ["mafty"],
                "orchestrator_harness": "antigravity",
                "workspace_root": ws_root.to_string_lossy(),
                "orchestrator_workspace": "",
                "default_worker_harness": "antigravity",
                "tasks_workspace_root": "",
                "repositories_root": "",
                "routing_rules": []
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved["status_code"], 0);
        assert_eq!(
            saved["data"]["settings"]["effective_workspace_root"],
            ws_root.to_string_lossy().as_ref()
        );
        assert_eq!(
            saved["data"]["settings"]["effective_orchestrator_workspace"],
            ws_root.join("conversations/orchestrator").to_string_lossy().as_ref()
        );
        assert_eq!(
            saved["data"]["settings"]["effective_tasks_workspace_root"],
            ws_root.join("tasks").to_string_lossy().as_ref()
        );
        assert_eq!(
            saved["data"]["settings"]["effective_repositories_root"],
            ws_root.join("code-repos").to_string_lossy().as_ref()
        );
        assert_eq!(
            saved["data"]["settings"]["effective_personas_dir"],
            ws_root.join("conversations/personas").to_string_lossy().as_ref()
        );

        // /api/system/pick-directory 必须受本地访问令牌鉴权保护
        let unauth = client
            .post(format!("{base}/api/system/pick-directory"))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn picker_helpers_sanitize_initial_dir_and_parse_osascript_output() {
        let tmp = std::env::temp_dir().join(format!(
            "haro-picker-helper-{}",
            Uuid::new_v4().simple()
        ));
        let existing = tmp.join("existing");
        std::fs::create_dir_all(&existing).unwrap();
        let nested_missing = existing.join("child-not-created-yet");

        let resolved = resolve_picker_initial_dir(
            Some(&nested_missing.to_string_lossy()),
            Some(&tmp.to_string_lossy()),
        )
        .unwrap();
        assert_eq!(resolved, std::fs::canonicalize(&existing).unwrap());

        let traversal = resolve_picker_initial_dir(
            Some("/tmp/../etc"),
            Some(&tmp.to_string_lossy()),
        )
        .unwrap();
        assert_eq!(traversal, std::fs::canonicalize(&tmp).unwrap());

        assert_eq!(
            parse_osascript_folder_result(true, "/Users/mafty/workspace/\n", "").unwrap(),
            Some("/Users/mafty/workspace".to_string())
        );
        assert_eq!(
            parse_osascript_folder_result(false, "", "execution error: User canceled. (-128)")
                .unwrap(),
            None
        );
        assert!(parse_osascript_folder_result(false, "", "permission denied").is_err());
        assert_eq!(picker_prompt_for_target(Some("tasks_workspace_root")), "选择后台任务目录");
        assert_eq!(picker_prompt_for_target(None), "选择工作空间总目录");

        // 确认 choose folder 位于 try 块之外（避免点取消时被 try 吞掉 -128 进而再弹一次选框）
        let end_try_pos = MACOS_PICK_DIR_APPLESCRIPT.find("end try").unwrap();
        let choose_pos = MACOS_PICK_DIR_APPLESCRIPT.find("choose folder").unwrap();
        assert!(
            choose_pos > end_try_pos,
            "choose folder must run after try block so Cancel (-128) is not swallowed"
        );
        #[cfg(target_os = "macos")]
        {
            let scpt = tmp.join("picker_syntax_check.scpt");
            let status = std::process::Command::new("osacompile")
                .arg("-o")
                .arg(&scpt)
                .arg("-e")
                .arg(MACOS_PICK_DIR_APPLESCRIPT)
                .status()
                .unwrap();
            assert!(status.success(), "osacompile failed for picker AppleScript");
        }

        // 并发弹窗非阻塞互斥锁：持锁期间拒绝二次拉起，释放后可立即恢复
        let guard = try_lock_directory_picker().expect("first picker lock should succeed");
        assert!(try_lock_directory_picker().is_none());
        drop(guard);
        assert!(try_lock_directory_picker().is_some());

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn bootstrap_vault_isolates_cache_syncs_config_and_blocks_sensitive_dirs() {
        let uniq = Uuid::new_v4().simple().to_string();
        let tmp = std::env::temp_dir().join(format!("haro-vault-srv-{uniq}"));
        let vault_root = tmp.join("haro");
        let vault = haro_core::VaultPaths::from_root(&vault_root);
        vault.ensure_layout().unwrap();

        let state = AppState::bootstrap(vault.data_dir()).unwrap();
        assert_eq!(state.vault_root.as_deref(), Some(vault.root()));
        assert_eq!(state.cache_dir, vault.cache_dir());
        assert_eq!(state.data_dir, vault.data_dir());
        assert!(vault.config_json_path().is_file());

        // 验证敏感子目录被拦（data / credentials / cache / .haro-vault.json），业务工作目录（tasks / conversations）放行
        let blocked = task_image_blocked_roots(&state);
        assert!(validate_open_workspace_dir(&vault.tasks_dir().to_string_lossy(), &blocked).is_ok());
        assert!(
            validate_open_workspace_dir(&vault.orchestrator_dir().to_string_lossy(), &blocked)
                .is_ok()
        );
        assert!(validate_open_workspace_dir(&vault.data_dir().to_string_lossy(), &blocked).is_err());
        assert!(
            validate_open_workspace_dir(&vault.credentials_dir().to_string_lossy(), &blocked)
                .is_err()
        );
        assert!(validate_open_workspace_dir(&vault.ssh_dir().to_string_lossy(), &blocked).is_err());
        assert!(validate_open_workspace_dir(&vault.cache_dir().to_string_lossy(), &blocked).is_err());

        // MCP Unix Socket 绑定在 cache/ 下且配置写入同步到 data/config.json 且无秘钥泄漏
        #[cfg(unix)]
        {
            let guard = spawn_mcp_unix_socket(&state).expect("vault mcp socket should bind");
            assert_eq!(guard.path, vault.unix_socket_path("haro-mcp.sock"));
            assert!(guard.path.exists());
            drop(guard);
        }

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn harnesses_bot_save_and_hub_spawn_support_model_and_effort_end_to_end() {
        use haro_core::{EffortOption, HarnessInfo, HarnessKind, ModelOption};
        use haro_harness::{Harness, TurnHooks, TurnRequest, TurnResult};

        struct MockCatalogHarness;

        #[async_trait::async_trait]
        impl Harness for MockCatalogHarness {
            fn kind(&self) -> HarnessKind {
                HarnessKind::Codex
            }
            async fn probe(&self) -> HarnessInfo {
                HarnessInfo {
                    kind: HarnessKind::Codex,
                    display_name: "Codex".into(),
                    available: true,
                    app_installed: true,
                    binary_path: Some("/usr/local/bin/codex".into()),
                    version: Some("0.177.4".into()),
                    capabilities: vec![],
                    models: vec![ModelOption {
                        id: "gpt-6.3-astra".into(),
                        label: "GPT-6.3 Astra".into(),
                        family: "gpt".into(),
                        description: "默认旗舰".into(),
                        is_default: true,
                        supported_efforts: vec![
                            EffortOption {
                                id: "medium".into(),
                                label: "中 (Medium)".into(),
                                description: String::new(),
                            },
                            EffortOption {
                                id: "xhigh".into(),
                                label: "超高 (xHigh)".into(),
                                description: String::new(),
                            },
                        ],
                        default_effort: Some("medium".into()),
                    }],
                    default_model: Some("gpt-6.3-astra".into()),
                    model_source: "live".into(),
                    models_live: true,
                    note: "live".into(),
                }
            }
            async fn run_turn(&self, req: TurnRequest, _hooks: TurnHooks) -> anyhow::Result<TurnResult> {
                Ok(TurnResult {
                    session_id: format!("codex:{}", uuid::Uuid::new_v4()),
                    reply_text: format!("ok model={:?} effort={:?}", req.model, req.reasoning_effort),
                    steps: 1,
                })
            }
        }

        let (mut state, tmp) = test_app_state();
        state.registry.register(Arc::new(MockCatalogHarness));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. /api/harnesses 返回完整模型目录与来源标记
        let harnesses_resp: Value = client
            .get(format!("{base}/api/harnesses"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(harnesses_resp["status_code"], 0, "{harnesses_resp}");
        let codex_info = harnesses_resp["data"]["harnesses"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["kind"] == "codex")
            .unwrap();
        assert_eq!(codex_info["models_live"].as_bool(), Some(true));
        assert_eq!(codex_info["default_model"].as_str(), Some("gpt-6.3-astra"));
        assert_eq!(
            codex_info["models"][0]["supported_efforts"].as_array().unwrap().len(),
            2
        );

        // 2. /api/bots/save 拦截非法自定义模型名，合法配置按机器人独立持久化
        let bad_bot = json!({
            "id": "bot-model-1",
            "name": "测试一",
            "channel": "wecom",
            "enabled": true,
            "app_id": "a1",
            "secret": "",
            "owner_user_ids": ["u1"],
            "orchestrator_harness": "codex",
            "orchestrator_model": "bad token!",
            "orchestrator_workspace": tmp.to_string_lossy(),
            "default_worker_harness": "claude_code",
            "tasks_workspace_root": tmp.to_string_lossy(),
            "routing_rules": []
        });
        let bad_resp: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&bad_bot)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_resp["status_code"], 400, "{bad_resp}");

        let good_bot_1 = json!({
            "id": "bot-model-1",
            "name": "研发机",
            "channel": "wecom",
            "enabled": true,
            "app_id": "a1",
            "secret": "",
            "owner_user_ids": ["u1"],
            "orchestrator_harness": "codex",
            "orchestrator_model": "gpt-6.3-astra",
            "orchestrator_reasoning_effort": "xhigh",
            "default_worker_harness": "claude_code",
            "default_worker_model": "sonnet",
            "default_worker_reasoning_effort": "high",
            "orchestrator_workspace": tmp.to_string_lossy(),
            "tasks_workspace_root": tmp.to_string_lossy(),
            "routing_rules": [{
                "id": "r-codex",
                "name": "重构规则",
                "keywords": ["重构", "架构"],
                "target_harness": "codex",
                "target_model": "gpt-5.4",
                "target_reasoning_effort": "high",
                "enabled": true
            }]
        });
        let good_bot_2 = json!({
            "id": "bot-model-2",
            "name": "运营机",
            "channel": "wecom",
            "enabled": true,
            "app_id": "a2",
            "secret": "",
            "owner_user_ids": ["u1"],
            "orchestrator_harness": "antigravity",
            "orchestrator_model": "flash",
            "orchestrator_reasoning_effort": "",
            "default_worker_harness": "antigravity",
            "default_worker_model": "pro",
            "orchestrator_workspace": tmp.to_string_lossy(),
            "tasks_workspace_root": tmp.to_string_lossy(),
            "routing_rules": []
        });
        for payload in [&good_bot_1, &good_bot_2] {
            let r: Value = client
                .post(format!("{base}/api/bots/save"))
                .header("x-haro-token", state.local_access_token.as_str())
                .json(payload)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(r["status_code"], 0, "{r}");
        }
        let saved_settings = state.store.load_settings();
        let b1 = saved_settings.bots.iter().find(|b| b.id == "bot-model-1").unwrap();
        let b2 = saved_settings.bots.iter().find(|b| b.id == "bot-model-2").unwrap();
        assert_eq!(b1.orchestrator_model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(b1.routing_rules[0].target_model.as_deref(), Some("gpt-5.4"));
        assert_eq!(b2.orchestrator_model.as_deref(), Some("flash"));
        assert_eq!(b2.orchestrator_reasoning_effort, None);

        // 3. /api/hub/spawn-task 显式传参优先，同时同引擎省略参数时继承规则模型与思考档位
        state
            .store
            .ensure_session("dm:u1", ChatType::Dm, "u1", "主人", TrustTier::Owner)
            .unwrap();
        state.store.insert_message_for_bot(
            "m-u1",
            "wecom",
            "bot-model-1",
            ChatType::Dm,
            "u1",
            "dm:u1",
            "u1",
            "主人",
            "inbound",
            "准备派单",
            true,
        );

        let spawn_inherited: Value = client
            .post(format!("{base}/api/hub/spawn-task"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "session_key": "dm:u1",
                "title": "重构模块",
                "prompt": "请帮我重构登录模块架构",
                "worker_engine": "codex",
                "classification": {
                    "action": "new_epic",
                    "theme_id": "theme-haro",
                    "title": "架构重构",
                    "goal": "重构测试",
                    "reason": "test"
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(spawn_inherited["status_code"], 0, "{spawn_inherited}");
        assert_eq!(spawn_inherited["data"]["worker_model"].as_str(), Some("gpt-5.4"));
        assert_eq!(
            spawn_inherited["data"]["worker_reasoning_effort"].as_str(),
            Some("high")
        );

        let spawn_override: Value = client
            .post(format!("{base}/api/hub/spawn-task"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "session_key": "dm:u1",
                "title": "极速核查",
                "prompt": "请帮我重构登录模块架构",
                "worker_engine": "codex",
                "model": "gpt-6.3-astra",
                "reasoning_effort": "medium",
                "classification": {
                    "action": "new_epic",
                    "theme_id": "theme-haro",
                    "title": "极速核查",
                    "goal": "核查测试",
                    "reason": "test"
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(spawn_override["status_code"], 0, "{spawn_override}");
        assert_eq!(
            spawn_override["data"]["worker_model"].as_str(),
            Some("gpt-6.3-astra")
        );
        assert_eq!(
            spawn_override["data"]["worker_reasoning_effort"].as_str(),
            Some("medium")
        );

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn simulator_api_enforces_sim_prefix_and_save_bot_normalizes_empty_owners() {
        let tmp = std::env::temp_dir().join(format!(
            "haro-srv-clean-owners-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let state = AppState::bootstrap(tmp.clone()).unwrap();
        state.store.set_kill_switch(true).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. /api/simulator/send 必须拒绝非 sim_ 窗口 ID，防止污染真实企微会话
        let blocked: Value = client
            .post(format!("{base}/api/simulator/send"))
            .json(&json!({
                "chat_type": "dm",
                "chat_id": "wo7Vv_EXTERNAL_SPOOF",
                "chat_display_name": "外部客户",
                "sender_id": "sim_owner",
                "sender_name": "本地测试",
                "trust_tier": "owner",
                "content": "试探",
                "is_mentioned": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(blocked["status_code"], 400);
        assert!(state.store.get_session("dm:wo7Vv_EXTERNAL_SPOOF").is_none());

        // 2. 空 owner_user_ids 下，sim_ 联调私聊仍可按 owner 等级工作
        let allowed: Value = client
            .post(format!("{base}/api/simulator/send"))
            .json(&json!({
                "chat_type": "dm",
                "chat_id": "sim_local_test",
                "chat_display_name": "本地测试窗口",
                "sender_id": "",
                "sender_name": "本地测试",
                "trust_tier": "owner",
                "content": "联调消息",
                "is_mentioned": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(allowed["status_code"], 0);
        assert_eq!(
            state
                .store
                .get_session("dm:sim_local_test")
                .unwrap()
                .trust_tier,
            TrustTier::Owner
        );

        // 3. /api/bots/save 规范化并去重 owner_user_ids，清空后不再自动塞入占位假账号
        let saved: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "id": "bot-wecom-main",
                "name": "哈罗",
                "channel": "wecom",
                "enabled": false,
                "app_id": "",
                "secret": "",
                "owner_user_ids": ["  wo7Vv_REAL_1  ", "", "wo7Vv_REAL_1"],
                "orchestrator_harness": "antigravity",
                "workspace_root": "",
                "orchestrator_workspace": "",
                "default_worker_harness": "codex",
                "tasks_workspace_root": "",
                "repositories_root": "",
                "routing_rules": []
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved["status_code"], 0);
        assert_eq!(
            saved["data"]["settings"]["owner_user_ids"],
            json!(["wo7Vv_REAL_1"])
        );

        let cleared: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "id": "bot-wecom-main",
                "name": "哈罗",
                "channel": "wecom",
                "enabled": false,
                "app_id": "",
                "secret": "",
                "owner_user_ids": [" ", ""],
                "orchestrator_harness": "antigravity",
                "workspace_root": "",
                "orchestrator_workspace": "",
                "default_worker_harness": "codex",
                "tasks_workspace_root": "",
                "repositories_root": "",
                "routing_rules": []
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cleared["status_code"], 0);
        assert_eq!(cleared["data"]["settings"]["owner_user_ids"], json!([]));

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn channels_permission_groups_api_and_all_mcp_tools_lease_guards_work_end_to_end() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;

        let (state, tmp) = test_app_state();
        let mut settings = state.store.load_settings();
        settings.ensure_bots();
        settings.bots[0].owner_user_ids = vec!["wo_boss_1".into()];
        settings.bots[0].channels.clear();
        settings.ensure_bots();
        state.store.save_settings(&settings).unwrap();

        // 创建真实私聊、真实群聊和本地联调假窗口（应被 channel-windows 自动过滤）
        state
            .store
            .ensure_session("dm:wo_boss_1", ChatType::Dm, "wo_boss_1", "老板", TrustTier::Owner)
            .unwrap();
        state
            .store
            .ensure_session("group:wr_ops_1", ChatType::Group, "wr_ops_1", "运维排查群", TrustTier::External)
            .unwrap();
        state
            .store
            .ensure_session("dm:sim_tester", ChatType::Dm, "sim_tester", "本地测试", TrustTier::Owner)
            .unwrap();
        state.store.insert_message_for_bot(
            "m-real-1",
            "wecom",
            "bot-wecom-main",
            ChatType::Dm,
            "wo_boss_1",
            "dm:wo_boss_1",
            "wo_boss_1",
            "老板",
            "in",
            "你好",
            true,
        );
        state.store.insert_message_for_bot(
            "m-real-2",
            "wecom",
            "bot-wecom-main",
            ChatType::Group,
            "wr_ops_1",
            "group:wr_ops_1",
            "wo_dev_2",
            "研发老张",
            "in",
            "@哈罗 查日志",
            true,
        );
        state.store.insert_message_for_bot(
            "m-sim-1",
            "simulator",
            "bot-wecom-main",
            ChatType::Dm,
            "sim_tester",
            "dm:sim_tester",
            "sim_tester",
            "本地测试",
            "in",
            "联调",
            true,
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. /api/bots/channel-windows 返回真实窗口并排除 sim_* 假窗口
        let win_res: Value = client
            .get(format!("{base}/api/bots/channel-windows?bot_id=bot-wecom-main&channel_id=ch_primary"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(win_res["status_code"], 0);
        let wins = win_res["data"]["windows"].as_array().unwrap();
        assert!(wins.iter().any(|w| w["session_key"] == "dm:wo_boss_1" && w["is_super_admin"] == true));
        assert!(wins.iter().any(|w| w["session_key"] == "group:wr_ops_1" && w["is_default_group"] == true));
        assert!(!wins.iter().any(|w| w["session_key"] == "dm:sim_tester"));

        // 2. /api/bots/save 拦截群聊绑定超级管理员（400）
        let mut bad_bot = state.store.load_settings().bots[0].clone();
        bad_bot.channels[0].window_configs.push(haro_core::ChannelWindowConfig {
            session_key: "group:wr_ops_1".into(),
            reply_mode: Some(ReplyMode::MentionOnly),
            permission_group_id: Some(haro_core::SUPER_ADMIN_GROUP_ID.into()),
        });
        let bad_save: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&bad_bot)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_save["status_code"], 400);

        // 3. 正常保存自定义权限组与群聊只读绑定，验证同步到 chat_sessions
        let mut good_bot = state.store.load_settings().bots[0].clone();
        good_bot.permission_groups.push(haro_core::BotPermissionGroup {
            id: "pg_ops_ro".into(),
            name: "运维只读组".into(),
            is_super_admin: false,
            allow_spawn_task: true,
            readonly_only: true,
            custom_rules: vec!["只能查日志，禁止改任何代码".into()],
            description: "只读查日志".into(),
        });
        good_bot.channels[0].window_configs.push(haro_core::ChannelWindowConfig {
            session_key: "group:wr_ops_1".into(),
            reply_mode: Some(ReplyMode::Silent),
            permission_group_id: Some("pg_ops_ro".into()),
        });
        let ok_save: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&good_bot)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ok_save["status_code"], 0);
        let synced_group = state.store.get_session("group:wr_ops_1").unwrap();
        assert_eq!(synced_group.reply_mode, ReplyMode::Silent);
        assert_eq!(synced_group.trust_tier, TrustTier::Internal);

        // 4. 所有特权/写操作 MCP 路由在无租约或跨窗口冒用租约时一律 403 拦截
        let mcp_router = build_mcp_router(state.clone());
        let leases = state.orchestrator.session_turn_leases();
        leases
            .lock()
            .unwrap()
            .entry("group:wr_ops_1".into())
            .or_default()
            .push(haro_hub::SessionTurnLease {
                memory_task_id: None,
                spawned_tasks: Vec::new(),
                group_send_attempted: false,
                wecom_owner_input: None,
                owner_turn_text: None,
                token: "ttk-ops-only".into(),
                allow_owner_tools: false,
                allow_hub_tools: true,
                image_only: false,
                bot_id: None,
                is_desktop_only: false,
            });
        leases
            .lock()
            .unwrap()
            .entry("dm:wo_boss_1".into())
            .or_default()
            .push(haro_hub::SessionTurnLease {
                memory_task_id: None,
                spawned_tasks: Vec::new(),
                group_send_attempted: false,
                wecom_owner_input: None,
                owner_turn_text: None,
                token: "otk-boss-only".into(),
                allow_owner_tools: true,
                allow_hub_tools: true,
                image_only: false,
                bot_id: None,
                is_desktop_only: false,
            });

        let cross_window_checks = [
            ("/api/hub/search-history", json!({"session_key": "dm:wo_boss_1", "query": "你好", "turn_token": "ttk-ops-only"})),
            ("/api/hub/record-lesson", json!({"session_key": "dm:wo_boss_1", "lesson": "以后统一大白话", "turn_token": "ttk-ops-only"})),
            ("/api/hub/set-contact-alias", json!({"session_key": "dm:wo_boss_1", "target": "wo_dev_2", "display_name": "老张", "turn_token": "ttk-ops-only"})),
            ("/api/hub/spawn-task", json!({"session_key": "dm:wo_boss_1", "title": "冒用派单", "prompt": "测试", "turn_token": "ttk-ops-only"})),
            ("/api/hub/subscribe-task", json!({"session_key": "dm:wo_boss_1", "task_id": "#1", "turn_token": "ttk-ops-only"})),
            ("/api/hub/steer-task", json!({"session_key": "dm:wo_boss_1", "task_id": "#1", "instruction": "改方向", "turn_token": "ttk-ops-only"})),
            ("/api/hub/cancel-task", json!({"session_key": "dm:wo_boss_1", "task_id": "#1", "turn_token": "ttk-ops-only"})),
            ("/api/hub/add-bulletin", json!({"session_key": "group:wr_ops_1", "summary": "无凭证黑板报"})),
            ("/api/hub/request-approval", json!({"session_key": "dm:wo_boss_1", "action_type": "deploy", "summary": "上线", "prompt": "上线", "turn_token": "ttk-ops-only"})),
            ("/api/hub/send-image", json!({"session_key": "dm:wo_boss_1", "image_path": "/tmp/a.png", "turn_token": "ttk-ops-only"})),
        ];
        for (path, payload) in cross_window_checks {
            let resp = mcp_router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(path)
                        .header("content-type", "application/json")
                        .body(Body::from(payload.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.unwrap();
            let val: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(val["status_code"], 403, "expected 403 for {path}, got {val}");
        }

        // 5. 持合法主人租约调用 /api/hub/search-history 正常放行（200 / status_code=0）
        let valid_resp = mcp_router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/hub/search-history")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"session_key": "dm:wo_boss_1", "query": "你好", "turn_token": "otk-boss-only"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let valid_bytes = axum::body::to_bytes(valid_resp.into_body(), 65536).await.unwrap();
        let valid_val: Value = serde_json::from_slice(&valid_bytes).unwrap();
        assert_eq!(valid_val["status_code"], 0, "expected 0 for valid owner lease, got {valid_val}");

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn chat_sessions_by_bot_continuous_stream_and_skill_delete_api() {
        let tmp = std::env::temp_dir().join(format!("haro_chat_reorg_test_{}", uuid::Uuid::new_v4()));
        let state = AppState::bootstrap(tmp.clone()).unwrap();

        let mut settings = state.store.load_settings();
        settings.ensure_bots();
        settings.owner_user_ids = vec!["wo_owner_1".into()];
        let mut bot_main = settings.bots[0].clone();
        bot_main.id = "bot-main".into();
        bot_main.name = "办公助手".into();
        bot_main.owner_user_ids = vec!["wo_owner_1".into()];
        bot_main.channels.clear();
        bot_main.permission_groups.clear();
        bot_main.ensure_channels_and_permissions();

        let mut bot_lab = settings.bots[0].clone();
        bot_lab.id = "bot-lab".into();
        bot_lab.name = "研发值班".into();
        bot_lab.owner_user_ids = vec!["wo_owner_1".into()];
        bot_lab.channels.clear();
        bot_lab.permission_groups.clear();
        bot_lab.ensure_channels_and_permissions();

        settings.bots = vec![bot_main, bot_lab];
        state.store.save_settings(&settings).unwrap();

        state
            .store
            .ensure_session("dm:wo_owner_1", ChatType::Dm, "wo_owner_1", "主人", TrustTier::Owner)
            .unwrap();
        state
            .store
            .ensure_session("group:wr_team", ChatType::Group, "wr_team", "产品交付群", TrustTier::Internal)
            .unwrap();
        state
            .store
            .ensure_session("dm:sim_fake", ChatType::Dm, "sim_fake", "本地模拟", TrustTier::Owner)
            .unwrap();

        let day1 = 1_797_120_000_000i64; // 2026-12-13
        let day2 = 1_797_206_400_000i64; // 2026-12-14
        // 群聊时间更新，但主人私聊仍应置顶
        state
            .store
            .insert_message_full(
                "m-owner-1",
                "wecom",
                "bot-main",
                ChatType::Dm,
                "wo_owner_1",
                "dm:wo_owner_1",
                "wo_owner_1",
                "主人",
                "in",
                "前一天交代的任务进度如何",
                true,
                "text",
                None,
                Some(day1),
            )
            .unwrap();
        state
            .store
            .insert_message_full(
                "m-owner-2",
                "wecom",
                "bot-main",
                ChatType::Dm,
                "wo_owner_1",
                "dm:wo_owner_1",
                "digital_employee",
                "办公助手",
                "out",
                "已经全部收尾并验证通过",
                false,
                "text",
                None,
                Some(day2),
            )
            .unwrap();
        state
            .store
            .insert_message_full(
                "m-group-1",
                "wecom",
                "bot-main",
                ChatType::Group,
                "wr_team",
                "group:wr_team",
                "u_lin",
                "林工",
                "in",
                "本周发布清单已更新",
                false,
                "text",
                None,
                Some(day2 + 5_000),
            )
            .unwrap();
        state
            .store
            .insert_message_full(
                "m-sim-1",
                "simulator",
                "bot-main",
                ChatType::Dm,
                "sim_fake",
                "dm:sim_fake",
                "sim_fake",
                "本地测试",
                "in",
                "这是一条模拟器消息",
                true,
                "text",
                None,
                Some(day2 + 9_000),
            )
            .unwrap();

        let cand = state
            .store
            .create_skill_candidate(
                "cand-reorg-1",
                "demo-reorg-skill",
                None,
                "用于测试技能删除接口",
                "---\nname: demo-reorg-skill\ndescription: demo\n---\n\n## 步骤\n1. 测试\n",
            )
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. 按主机器人查询真实会话：排除 sim_fake，主人私聊排第一，群聊带摘要与发信人
        let main_sess: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id=bot-main&exclude_simulator=true&include_virtual_owner=true"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(main_sess["status_code"], 0);
        let items = main_sess["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["session_key"], "dm:wo_owner_1");
        assert_eq!(items[0]["is_owner_dm"], true);
        assert_eq!(items[0]["can_desktop_chat"], true);
        assert_eq!(items[0]["last_message_preview"], "已经全部收尾并验证通过");
        assert_eq!(items[1]["session_key"], "group:wr_team");
        assert_eq!(items[1]["can_desktop_chat"], false);
        assert_eq!(items[1]["last_message_preview"], "本周发布清单已更新");

        // 2. 新建但尚无消息的机器人 bot-lab：自动合成置顶的虚拟主人私聊入口，绝不串入 bot-main 群聊
        let lab_sess: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id=bot-lab&exclude_simulator=true&include_virtual_owner=true"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(lab_sess["status_code"], 0);
        let lab_items = lab_sess["data"]["items"].as_array().unwrap();
        assert_eq!(lab_items.len(), 1);
        assert_eq!(lab_items[0]["session_key"], "dm:wo_owner_1");
        assert_eq!(lab_items[0]["is_virtual"], true);
        assert_eq!(lab_items[0]["is_owner_dm"], true);

        // 3. 不传 date 拉取连续最新消息流：同时包含两天跨天对话，并验证正向 after 游标与排除 simulator 假消息
        let stream: Value = client
            .get(format!(
                "{base}/api/messages?bot_id=bot-main&session_key=dm:wo_owner_1&tz_offset_minutes=480"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(stream["status_code"], 0);
        let stream_items = stream["data"]["items"].as_array().unwrap();
        assert_eq!(stream_items.len(), 2);
        assert_eq!(stream["data"]["date"], Value::Null);

        // 连续流正向翻页（after_id + after_created_at）应精准返回后续消息而非丢失中间断层
        let first_id = stream_items[0]["id"].as_i64().unwrap();
        let first_ts = stream_items[0]["created_at"].as_i64().unwrap();
        let newer_stream: Value = client
            .get(format!(
                "{base}/api/messages?bot_id=bot-main&session_key=dm:wo_owner_1&after_id={first_id}&after_created_at={first_ts}&limit=1&tz_offset_minutes=480"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(newer_stream["status_code"], 0);
        let newer_items = newer_stream["data"]["items"].as_array().unwrap();
        assert_eq!(newer_items.len(), 1);
        assert_eq!(newer_items[0]["id"], stream_items[1]["id"]);
        assert_eq!(newer_stream["data"]["has_more_older"], true);
        assert_eq!(newer_stream["data"]["has_more_newer"], false);

        // 3b. POST /api/sessions/update 携带 bot_id 修改 reply_mode 时，应同步更新该机器人渠道 window_configs 且重载不回弹
        let upd_mode: Value = client
            .post(format!("{base}/api/sessions/update"))
            .json(&json!({
                "session_key": "group:wr_team",
                "bot_id": "bot-main",
                "reply_mode": "silent"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(upd_mode["status_code"], 0);
        let main_sess_after_mode: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id=bot-main&exclude_simulator=true&include_virtual_owner=true"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let grp_after = main_sess_after_mode["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|it| it["session_key"] == "group:wr_team")
            .unwrap();
        assert_eq!(grp_after["reply_mode"], "silent");

        // 3c. 主机器人兼容历史空 bot_id 消息，且绝不串入子机器人 bot-lab 的消息（消息流 + 日历双校验）
        state
            .store
            .insert_message_full(
                "m-legacy-empty-bot",
                "wecom",
                "",
                ChatType::Dm,
                "wo_owner_1",
                "dm:wo_owner_1",
                "wo_owner_1",
                "主人",
                "in",
                "历史空bot_id消息兼容回归",
                true,
                "text",
                None,
                Some(day1 - 86_400_000), // 2026-12-12
            )
            .unwrap();
        let main_with_legacy: Value = client
            .get(format!(
                "{base}/api/messages?bot_id=bot-main&session_key=dm:wo_owner_1&tz_offset_minutes=480"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(main_with_legacy["data"]["total"], 3);
        let main_cal: Value = client
            .get(format!(
                "{base}/api/messages/calendar?bot_id=bot-main&session_key=dm:wo_owner_1&month=2026-12&tz_offset_minutes=480"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let main_cal_days = main_cal["data"]["days"].as_array().unwrap();
        assert!(main_cal_days.iter().any(|d| d["date"] == "2026-12-12"));

        // 3d. 虚拟主人私聊降权校验：若 bot-lab 尚未有消息，但 window_configs 已把 dm:wo_owner_1 降权为非超管，绝不合成虚拟主人入口
        let mut settings_demoted = state.store.load_settings();
        if let Some(lab) = settings_demoted.bots.iter_mut().find(|b| b.id == "bot-lab") {
            let non_admin_gid = lab
                .permission_groups
                .iter()
                .find(|g| !g.is_super_admin)
                .map(|g| g.id.clone())
                .unwrap();
            if let Some(ch) = lab.channels.first_mut() {
                ch.window_configs.retain(|w| w.session_key != "dm:wo_owner_1");
                ch.window_configs.push(haro_core::ChannelWindowConfig {
                    session_key: "dm:wo_owner_1".into(),
                    permission_group_id: Some(non_admin_gid),
                    reply_mode: Some(ReplyMode::Silent),
                });
            }
        }
        state.store.save_settings(&settings_demoted).unwrap();
        let lab_demoted: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id=bot-lab&exclude_simulator=true&include_virtual_owner=true"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let lab_demoted_items = lab_demoted["data"]["items"].as_array().unwrap();
        // #94/#92 不变量：已降权的外部 dm:wo_owner_1 绝不合成为虚拟主人入口；
        // #111 新能力：每个机器人始终置顶专属本地桌面直聊会话 desktop_dm:bot-lab（与外部账号隔离）
        assert_eq!(lab_demoted_items.len(), 1);
        assert_eq!(lab_demoted_items[0]["session_key"], "desktop_dm:bot-lab");
        assert_eq!(lab_demoted_items[0]["channel"], "desktop");
        assert_eq!(lab_demoted_items[0]["can_desktop_chat"], true);
        assert!(lab_demoted_items
            .iter()
            .all(|it| it["session_key"] != "dm:wo_owner_1"));

        // 严格遵守 #92 撤权不变量：即使 chat_sessions.trust_tier 仍为 owner，在未授超管的机器人下绝不返回 is_owner_dm=true
        let mut settings_revoked = state.store.load_settings();
        if let Some(lab) = settings_revoked.bots.iter_mut().find(|b| b.id == "bot-lab") {
            lab.owner_user_ids.clear();
            for ch in &mut lab.channels {
                ch.window_configs.clear();
            }
        }
        state.store.save_settings(&settings_revoked).unwrap();
        state
            .store
            .insert_message_full(
                "m-lab-owner-revoked",
                "wecom",
                "bot-lab",
                ChatType::Dm,
                "wo_owner_1",
                "dm:wo_owner_1",
                "wo_owner_1",
                "主人",
                "in",
                "跨机器人非主人私聊测试",
                true,
                "text",
                None,
                Some(day2 + 12_000),
            )
            .unwrap();
        let lab_revoked: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id=bot-lab&exclude_simulator=true&include_virtual_owner=true"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let lab_revoked_items = lab_revoked["data"]["items"].as_array().unwrap();
        assert_eq!(lab_revoked_items.len(), 2);
        assert_eq!(lab_revoked_items[0]["session_key"], "desktop_dm:bot-lab");
        assert_eq!(lab_revoked_items[0]["can_desktop_chat"], true);
        let revoked_ext = lab_revoked_items
            .iter()
            .find(|it| it["session_key"] == "dm:wo_owner_1")
            .expect("should keep external dm:wo_owner_1 as read-only non-owner");
        assert_eq!(revoked_ext["is_owner_dm"], false);
        assert_eq!(revoked_ext["can_desktop_chat"], false);

        let all_real: Value = client
            .get(format!(
                "{base}/api/messages?bot_id=bot-main&exclude_simulator=true&tz_offset_minutes=480"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        // 包含 2 条主人私聊 + 1 条群聊 + 1 条主机器人兼容的历史空 bot_id 消息，绝不含 simulator 或 bot-lab 消息
        assert_eq!(all_real["data"]["total"], 4);
        let all_real_items = all_real["data"]["items"].as_array().unwrap();
        assert!(all_real_items
            .iter()
            .all(|m| m["content"] != "跨机器人非主人私聊测试"));

        // 4. POST /api/skills/delete 删除技能记录成功，再次删除返回 404
        let del_ok: Value = client
            .post(format!("{base}/api/skills/delete"))
            .json(&json!({ "candidate_id": cand.candidate_id }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(del_ok["status_code"], 0);
        assert_eq!(del_ok["data"]["deleted"], true);

        let del_404: Value = client
            .post(format!("{base}/api/skills/delete"))
            .json(&json!({ "candidate_id": cand.candidate_id }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(del_404["status_code"], 404);

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn telegram_channel_api_masks_token_isolates_windows_and_validates_inputs() {
        let tmp = std::env::temp_dir().join(format!("haro_tg_api_test_{}", uuid::Uuid::new_v4()));
        let state = AppState::bootstrap(tmp.clone()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. 给主机器人添加 Telegram 渠道（关闭 enabled 避免单测访问公网 Telegram API），验证保存、脱敏与代理字段
        let mut settings = state.store.load_settings();
        settings.ensure_bots();
        let mut bot = settings.bots[0].clone();
        let raw_token = "7123456789:AAHVerySecretTestToken_9876";
        bot.channels.push(haro_core::BotChannelConfig {
            id: "ch_tg_1".into(),
            name: "Telegram · 随身助手".into(),
            channel: haro_core::ChannelKind::Telegram,
            enabled: false,
            app_id: String::new(),
            secret: raw_token.into(),
            proxy_url: "socks5://127.0.0.1:1080".into(),
            bot_username: "@haro_tg_bot".into(),
            default_permission_group_id: haro_core::GUEST_GROUP_ID.into(),
            window_configs: vec![haro_core::ChannelWindowConfig {
                session_key: "dm:987654321".into(),
                reply_mode: Some(ReplyMode::Auto),
                permission_group_id: Some(haro_core::SUPER_ADMIN_GROUP_ID.into()),
            }],
        });

        let save_res: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&bot)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(save_res["status_code"], 0);
        let save_text = save_res.to_string();
        assert!(
            !save_text.contains(raw_token) && !save_text.contains("AAHVerySecretTestToken"),
            "接口响应严禁泄露明文 Telegram Bot Token"
        );
        let mask_key = format!("{}:ch_tg_1", bot.id);
        let mask_val = save_res["data"]["settings"]["channel_secret_masks"][&mask_key]
            .as_str()
            .unwrap_or("");
        assert!(mask_val.starts_with("712345") && mask_val.ends_with("9876"));

        // 2. 写入企微与 Telegram 真实会话及机器人回复，校验 channel-windows 与 sessions 互不串扰
        state
            .store
            .ensure_session("dm:wo_u1", ChatType::Dm, "wo_u1", "企微同事", TrustTier::Internal)
            .unwrap();
        state
            .store
            .insert_message_for_bot(
                "wc-in-1",
                "wecom",
                &bot.id,
                ChatType::Dm,
                "wo_u1",
                "dm:wo_u1",
                "wo_u1",
                "企微同事",
                "in",
                "企微你好",
                true,
            )
            .unwrap();
        state
            .store
            .insert_message_for_bot(
                "wc-out-1",
                "digital_employee",
                &bot.id,
                ChatType::Dm,
                "wo_u1",
                "dm:wo_u1",
                "digital_employee",
                &bot.name,
                "out",
                "企微收到",
                false,
            )
            .unwrap();

        state
            .store
            .ensure_session(
                "dm:tg_987654321",
                ChatType::Dm,
                "tg_987654321",
                "Mafty (@mafty_tg)",
                TrustTier::Owner,
            )
            .unwrap();
        state
            .store
            .insert_message_for_bot(
                "tg-in-1",
                "telegram",
                &bot.id,
                ChatType::Dm,
                "tg_987654321",
                "dm:tg_987654321",
                "tg_987654321",
                "Mafty (@mafty_tg)",
                "in",
                "Telegram 你好",
                true,
            )
            .unwrap();
        state
            .store
            .insert_message_for_bot(
                "tg-out-1",
                "digital_employee",
                &bot.id,
                ChatType::Dm,
                "tg_987654321",
                "dm:tg_987654321",
                "digital_employee",
                &bot.name,
                "out",
                "Telegram 收到",
                false,
            )
            .unwrap();

        let wecom_wins: Value = client
            .get(format!(
                "{base}/api/bots/channel-windows?bot_id={}&channel_id=ch_primary",
                bot.id
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let wc_list = wecom_wins["data"]["windows"].as_array().unwrap();
        assert!(wc_list.iter().any(|w| w["session_key"] == "dm:wo_u1"));
        assert!(
            wc_list.iter().all(|w| w["session_key"] != "dm:tg_987654321"),
            "企微窗口列表不得串入 Telegram 会话"
        );

        let tg_wins: Value = client
            .get(format!(
                "{base}/api/bots/channel-windows?bot_id={}&channel_id=ch_tg_1",
                bot.id
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let tg_list = tg_wins["data"]["windows"].as_array().unwrap();
        assert!(tg_list.iter().any(|w| w["session_key"] == "dm:tg_987654321" && w["is_super_admin"] == true));
        assert!(
            tg_list.iter().all(|w| w["session_key"] != "dm:wo_u1"),
            "Telegram 窗口列表不得串入企微会话"
        );

        // 3. /api/sessions 返回明确 channel 字段区分 telegram 与 wecom
        let sess_res: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id={}&exclude_simulator=true",
                bot.id
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let sess_items = sess_res["data"]["items"].as_array().unwrap();
        let tg_sess = sess_items
            .iter()
            .find(|s| s["session_key"] == "dm:tg_987654321")
            .unwrap();
        let wc_sess = sess_items
            .iter()
            .find(|s| s["session_key"] == "dm:wo_u1")
            .unwrap();
        assert_eq!(tg_sess["channel"], "telegram");
        assert_eq!(wc_sess["channel"], "wecom");

        // 4. 非法代理与空 Token 校验返回 400
        let bad_verify: Value = client
            .post(format!("{base}/api/channels/telegram/verify"))
            .json(&json!({ "bot_token": "", "proxy_url": "" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_verify["status_code"], 400);

        let bad_proxy_verify: Value = client
            .post(format!("{base}/api/channels/telegram/verify"))
            .json(&json!({ "bot_token": "123:abc", "proxy_url": "ftp://bad:21" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_proxy_verify["status_code"], 400);

        // 5. 带认证凭据的代理地址在接口响应中脱敏，但未修改重新保存时保留原凭据
        let mut bot_with_auth_proxy = bot.clone();
        bot_with_auth_proxy.channels[1].proxy_url = "HTTP://alice:myproxypass@127.0.0.1:7890".into();
        let auth_save: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&bot_with_auth_proxy)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(auth_save["status_code"], 0);
        assert!(
            !auth_save.to_string().contains("myproxypass"),
            "接口响应严禁泄露代理密码"
        );
        // 模拟前端回传脱敏代理再次保存：后端应保留完整原始代理地址
        let mut resave_masked = bot_with_auth_proxy.clone();
        resave_masked.channels[1].secret.clear();
        resave_masked.channels[1].proxy_url = "http://***@127.0.0.1:7890".into();
        let auth_resave: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&resave_masked)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(auth_resave["status_code"], 0);
        let stored_after = state.store.load_settings();
        assert_eq!(
            stored_after.bots[0].channels[1].proxy_url,
            "http://alice:myproxypass@127.0.0.1:7890"
        );

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn zero_channel_local_bot_and_desktop_chat_send_api_security_and_isolation() {
        let (state, tmp) = test_app_state();
        let mut settings = state.store.load_settings();
        settings.ensure_bots();
        settings.bots[0].owner_user_ids = vec!["wo_boss".into()];
        settings.bots[0].channels[0].app_id = "aib_main".into();
        settings.bots[0].channels[0].secret = "sec_main_keep".into();
        settings.bots[0].channels[0].window_configs.push(haro_core::ChannelWindowConfig {
            session_key: "dm:wo_boss".into(),
            reply_mode: Some(ReplyMode::Auto),
            permission_group_id: Some(haro_core::SUPER_ADMIN_GROUP_ID.into()),
        });
        settings.bots[0].validate_and_normalize_channels_and_permissions().unwrap();
        settings.sync_runtime_from_primary_bot();
        state.store.save_settings(&settings).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");
        let token = state.local_access_token.as_str();

        // 1. 新建零外部渠道纯本地机器人，无需填写企微或 Telegram 凭证即可保存成功
        let local_payload = json!({
            "id": "",
            "name": "纯本地研发助手",
            "channel": "wecom",
            "enabled": true,
            "app_id": "",
            "secret": "",
            "owner_user_ids": [],
            "orchestrator_harness": "antigravity",
            "default_worker_harness": "codex",
            "workspace_root": tmp.to_string_lossy(),
            "routing_rules": [],
            "channels": [],
            "channels_initialized": true,
            "permission_groups": []
        });
        let save_res: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&local_payload)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(save_res["status_code"], 0, "零渠道机器人应直接保存成功: {save_res}");
        let local_bot_id = save_res["data"]["bot_id"].as_str().unwrap().to_string();
        let saved_settings = state.store.load_settings();
        let saved_local = saved_settings
            .bots
            .iter()
            .find(|b| b.id == local_bot_id)
            .unwrap();
        assert!(saved_local.channels.is_empty());
        assert!(saved_local.channels_initialized);

        // 2. /api/sessions?bot_id=<local_bot>&include_virtual_owner=true 自动置顶 desktop_dm:<bot_id>
        let sess_res: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id={local_bot_id}&exclude_simulator=true&include_virtual_owner=true"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sess_res["status_code"], 0);
        let items = sess_res["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        let expected_sk = format!("desktop_dm:{local_bot_id}");
        assert_eq!(items[0]["session_key"], expected_sk);
        assert_eq!(items[0]["is_owner_dm"], true);
        assert_eq!(items[0]["can_desktop_chat"], true);
        assert_eq!(items[0]["channel"], "desktop");

        // 3. POST /api/chat/send 安全边界校验：无 token 401、外域 Origin 403、无本地来源跨站 Sec-Fetch-Site 403
        let unauth_resp = client
            .post(format!("{base}/api/chat/send"))
            .json(&json!({ "bot_id": local_bot_id, "session_key": expected_sk, "content": "hi" }))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_resp.status(), axum::http::StatusCode::UNAUTHORIZED);

        for evil_origin in [
            "https://evil.example",
            "http://localhost:8787.evil.com",
            "null",
        ] {
            let evil_origin_resp = client
                .post(format!("{base}/api/chat/send"))
                .header("x-haro-token", token)
                .header("origin", evil_origin)
                .header("sec-fetch-site", "cross-site")
                .json(&json!({ "bot_id": local_bot_id, "session_key": expected_sk, "content": "hi" }))
                .send()
                .await
                .unwrap();
            assert_eq!(
                evil_origin_resp.status(),
                axum::http::StatusCode::FORBIDDEN,
                "expected 403 for evil origin {evil_origin}"
            );
        }

        let cross_site_resp = client
            .post(format!("{base}/api/chat/send"))
            .header("x-haro-token", token)
            .header("sec-fetch-site", "cross-site")
            .json(&json!({ "bot_id": local_bot_id, "session_key": expected_sk, "content": "hi" }))
            .send()
            .await
            .unwrap();
        assert_eq!(cross_site_resp.status(), axum::http::StatusCode::FORBIDDEN);

        // 4. 严禁代发外部消息：群聊 / 非主人私聊 / 模拟窗口 / 其他机器人本地会话一律 403
        let forbidden_targets = [
            "group:wr_team",
            "dm:wo_colleague",
            "dm:sim_owner",
            "desktop_dm:bot-wecom-main",
        ];
        for bad_sk in forbidden_targets {
            let resp = client
                .post(format!("{base}/api/chat/send"))
                .header("x-haro-token", token)
                .header("origin", "tauri://localhost")
                .header("sec-fetch-site", "cross-site")
                .json(&json!({
                    "bot_id": local_bot_id,
                    "session_key": bad_sk,
                    "content": "越权测试"
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                axum::http::StatusCode::FORBIDDEN,
                "expected 403 for {bad_sk}"
            );
            let body: Value = resp.json().await.unwrap();
            assert_eq!(body["status_code"], 403);
        }

        // 5. 模拟真实 macOS / Windows Tauri WebView 请求头（Origin + Sec-Fetch-Site: cross-site + x-haro-token）
        // 发送纯本地机器人 desktop_dm:<bot_id> 与已有企微主机器人主人私聊 dm:<owner> 均应 200 正常放行
        let ok_resp = client
            .post(format!("{base}/api/chat/send"))
            .header("x-haro-token", token)
            .header("origin", "tauri://localhost")
            .header("sec-fetch-site", "cross-site")
            .json(&json!({
                "bot_id": local_bot_id,
                "session_key": expected_sk,
                "content": "你好，本地机器人",
                "client_msg_uid": "desk-idem-001"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), axum::http::StatusCode::OK);
        let ok_body: Value = ok_resp.json().await.unwrap();
        assert_eq!(ok_body["status_code"], 0);
        assert_eq!(ok_body["data"]["session_key"], expected_sk);
        assert_eq!(ok_body["data"]["message"]["channel"], "desktop");
        assert_eq!(ok_body["data"]["message"]["direction"], "in");

        let main_bot = state.store.load_settings().bots[0].clone();
        let owner_uid = main_bot
            .owner_user_ids
            .first()
            .cloned()
            .unwrap_or_else(|| "wo_owner_test".to_string());
        let mut settings_with_owner = state.store.load_settings();
        if !settings_with_owner.owner_user_ids.iter().any(|u| u == &owner_uid) {
            settings_with_owner.owner_user_ids.push(owner_uid.clone());
        }
        if let Some(primary) = settings_with_owner.bots.first_mut() {
            if !primary.owner_user_ids.iter().any(|u| u == &owner_uid) {
                primary.owner_user_ids.push(owner_uid.clone());
            }
            if let Some(ch) = primary.channels.first_mut()
                && !ch.window_configs.iter().any(|w| w.session_key == format!("dm:{owner_uid}"))
            {
                ch.window_configs.push(haro_core::ChannelWindowConfig {
                    session_key: format!("dm:{owner_uid}"),
                    reply_mode: None,
                    permission_group_id: Some("super_admin".into()),
                });
            }
        }
        state.store.save_settings(&settings_with_owner).unwrap();

        let primary_ok_resp = client
            .post(format!("{base}/api/chat/send"))
            .header("x-haro-token", token)
            .header("origin", "https://tauri.localhost")
            .header("sec-fetch-site", "cross-site")
            .json(&json!({
                "bot_id": main_bot.id,
                "session_key": format!("dm:{owner_uid}"),
                "content": "主机器人桌面端直聊回归验证",
                "client_msg_uid": "desk-primary-001"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(primary_ok_resp.status(), axum::http::StatusCode::OK);
        let primary_ok_body: Value = primary_ok_resp.json().await.unwrap();
        assert_eq!(primary_ok_body["status_code"], 0);
        assert_eq!(primary_ok_body["data"]["session_key"], format!("dm:{owner_uid}"));
        assert_eq!(primary_ok_body["data"]["message"]["channel"], "desktop");

        let dup_body: Value = client
            .post(format!("{base}/api/chat/send"))
            .header("x-haro-token", token)
            .json(&json!({
                "bot_id": local_bot_id,
                "session_key": expected_sk,
                "content": "你好，本地机器人",
                "client_msg_uid": "desk-idem-001"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(dup_body["data"]["status"], "duplicate_ignored");

        // 6. 删除已有机器人最后一个外部渠道并保存时，不得回填旧 secret 或复活 ch_primary
        let mut stripped = state.store.load_settings().bots[0].clone();
        stripped.channels.clear();
        stripped.channels_initialized = true;
        stripped.app_id.clear();
        stripped.secret.clear();
        stripped.owner_user_ids.clear();
        let strip_res: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&stripped)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(strip_res["status_code"], 0);
        let reloaded_main = state
            .store
            .load_settings()
            .bots
            .into_iter()
            .find(|b| b.id == stripped.id)
            .unwrap();
        assert!(reloaded_main.channels.is_empty());
        assert!(reloaded_main.secret.is_empty());

        // 7. 应用内本地直聊窗口 desktop_dm:<bot_id> 禁止被设为静默观察
        let silent_local: Value = client
            .post(format!("{base}/api/sessions/update"))
            .json(&json!({
                "session_key": expected_sk,
                "reply_mode": "silent"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(silent_local["status_code"], 400);

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn first_run_zero_bot_state_and_creating_first_zero_channel_bot_works() {
        let tmp = std::env::temp_dir().join(format!("haro-first-run-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let state = AppState::bootstrap(tmp.clone()).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. 全新空库首次 GET /api/state 返回 0 个机器人，不自动注入幽灵 bot-wecom-main
        let state_res: Value = client
            .get(format!("{base}/api/state"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(state_res["status_code"], 0);
        let initial_bots = state_res["data"]["settings"]["bots"].as_array().unwrap();
        assert!(initial_bots.is_empty(), "全新空库应返回 0 个机器人: {initial_bots:?}");

        // 2. 通过引导提交流程创建第一个无渠道纯本地机器人，仅落盘这 1 个机器人
        let create_payload = json!({
            "id": "",
            "name": "哈罗助手",
            "channel": "wecom",
            "enabled": true,
            "app_id": "",
            "secret": "",
            "owner_user_ids": [],
            "orchestrator_harness": "antigravity",
            "orchestrator_model": "flash",
            "default_worker_harness": "antigravity",
            "default_worker_model": null,
            "workspace_root": tmp.to_string_lossy(),
            "routing_rules": [],
            "channels": [],
            "channels_initialized": true,
            "permission_groups": []
        });
        let save_res: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&create_payload)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(save_res["status_code"], 0, "首次创建无渠道机器人应成功: {save_res}");
        let created_bot_id = save_res["data"]["bot_id"].as_str().unwrap().to_string();
        let bots_after = save_res["data"]["settings"]["bots"].as_array().unwrap();
        assert_eq!(bots_after.len(), 1, "首次创建后应只有 1 个机器人，不得附带幽灵默认机器人");
        assert_eq!(bots_after[0]["id"], created_bot_id);
        assert_eq!(bots_after[0]["name"], "哈罗助手");
        assert!(bots_after[0]["channels"].as_array().unwrap().is_empty());
        assert_eq!(bots_after[0]["channels_initialized"], true);

        // 3. 创建完成后即可直接查询并置顶该机器人的本地直聊主人窗口
        let sess_res: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id={created_bot_id}&exclude_simulator=true&include_virtual_owner=true"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sess_res["status_code"], 0);
        let items = sess_res["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["session_key"], format!("desktop_dm:{created_bot_id}"));
        assert_eq!(items[0]["can_desktop_chat"], true);

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn legacy_user_with_existing_real_chat_without_saved_settings_keeps_default_bot() {
        let tmp = std::env::temp_dir().join(format!("haro-legacy-chat-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let state = AppState::bootstrap(tmp.clone()).unwrap();

        // 模拟老用户曾在旧版默认 bot-wecom-main 的 desktop_dm 中聊过天，但从未保存过 app_settings
        state
            .store
            .ensure_session(
                "desktop_dm:bot-wecom-main",
                ChatType::Dm,
                "desktop_owner:bot-wecom-main",
                "主人",
                TrustTier::Owner,
            )
            .unwrap();
        let loaded = state.store.load_settings();
        assert_eq!(loaded.bots.len(), 1);
        assert_eq!(loaded.bots[0].id, "bot-wecom-main");

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn task_resume_endpoint_enforces_local_auth_and_hub_tool_enforces_permissions() {
        use haro_core::HarnessKind;

        let tmp = std::env::temp_dir().join(format!("haro-srv-resume-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let ws = tmp.join("task-ws");
        std::fs::create_dir_all(&ws).unwrap();

        let state = AppState::bootstrap(tmp.clone()).unwrap();
        let mut settings = state.store.load_settings();
        settings.owner_user_ids = vec!["mafty".into()];
        settings.ensure_bots();
        state.store.save_settings(&settings).unwrap();

        state
            .store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        state
            .store
            .ensure_session("dm:guest1", ChatType::Dm, "guest1", "访客", TrustTier::External)
            .unwrap();

        // 创建一条已失败且有原会话 ID 的 owner_only 任务
        let created = state
            .store
            .create_task(
                "T-api-resume-1",
                "中断排查任务",
                "排查线上慢查询",
                "owner_only",
                HarnessKind::Codex,
                ws.to_str().unwrap(),
                "dm:mafty",
                "failed",
                "执行异常",
            )
            .unwrap();
        state
            .store
            .update_task(
                "T-api-resume-1",
                None,
                None,
                Some("上次异常中断"),
                Some("codex:sess-api-1"),
            )
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let app = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. 无 x-haro-token 必须返回 401
        let unauth = client
            .post(format!("{base}/api/tasks/resume"))
            .json(&json!({ "task_id": created.short_ref() }))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        // 2. 非法外部 Origin 必须返回 403
        let bad_origin = client
            .post(format!("{base}/api/tasks/resume"))
            .header("x-haro-token", state.local_access_token.as_str())
            .header("origin", "https://evil.example")
            .json(&json!({ "task_id": created.short_ref() }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_origin.status(), reqwest::StatusCode::FORBIDDEN);

        // 3. 全局急停开启时返回 403 且保持原状态不动
        state.store.set_kill_switch(true).unwrap();
        let ks_res: Value = client
            .post(format!("{base}/api/tasks/resume"))
            .header("x-haro-token", state.local_access_token.as_str())
            .header("origin", "tauri://localhost")
            .header("sec-fetch-site", "cross-site")
            .json(&json!({ "task_id": created.short_ref() }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ks_res["status_code"], 403);
        state.store.set_kill_switch(false).unwrap();

        // 4. 访客调用 MCP /api/hub/resume-task 必须被权限校验拦截
        let guest_err = state
            .orchestrator
            .tool_resume_task("dm:guest1", &created.short_ref(), None)
            .unwrap_err();
        assert!(guest_err.to_string().contains("403:"));

        // 5. 合法 Tauri 桌面端请求（含补充说明）成功原地续跑，保留原 task_id、short_id 与 worker_session_id
        let ok_res: Value = client
            .post(format!("{base}/api/tasks/resume"))
            .header("x-haro-token", state.local_access_token.as_str())
            .header("origin", "tauri://localhost")
            .header("sec-fetch-site", "cross-site")
            .json(&json!({
                "task_id": created.short_ref(),
                "instruction": "重点核对索引命中率"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ok_res["status_code"], 0);
        assert_eq!(ok_res["data"]["resumed"], true);
        assert_eq!(ok_res["data"]["reused_session"], true);
        assert_eq!(ok_res["data"]["task_id"], "T-api-resume-1");
        assert_eq!(ok_res["data"]["short_id"], created.short_id);
        assert_eq!(ok_res["data"]["session_id"], "codex:sess-api-1");

        // 6. 取消该任务后验证非终态已完成任务不可续跑
        let _ = state
            .workers
            .cancel_task("T-api-resume-1", TrustTier::Owner)
            .await;
        state
            .store
            .update_task("T-api-resume-1", Some("done"), Some("执行完成"), Some("ok"), None)
            .unwrap();
        let done_res: Value = client
            .post(format!("{base}/api/tasks/resume"))
            .header("x-haro-token", state.local_access_token.as_str())
            .header("origin", "http://127.0.0.1:8787")
            .json(&json!({ "task_id": "T-api-resume-1" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(done_res["status_code"], 409);

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn api_save_bot_deletes_primary_wecom_without_resurrection_and_previews_kook_outbound_image() {
        let tmp = std::env::temp_dir().join(format!("haro-ch-del-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let state = AppState::bootstrap(tmp.clone()).unwrap();

        // 1. 构造含原主企微渠道 ch_primary + KOOK 渠道的机器人并落盘
        let mut settings = state.store.load_settings();
        settings.channels.wecom.enabled = true;
        settings.channels.wecom.bot_id = "aib_legacy_wecom".into();
        settings.channels.wecom.secret = "sec_legacy_wecom".into();
        settings.owner_user_ids = vec!["wo_legacy".into()];
        settings.ensure_bots();
        settings.bots[0].channels.push(haro_core::BotChannelConfig {
            id: "ch_kook_1".into(),
            name: "KOOK · 个人中枢".into(),
            channel: haro_core::ChannelKind::Kook,
            enabled: true,
            app_id: String::new(),
            secret: "1/kook-token==".into(),
            proxy_url: String::new(),
            bot_username: "Haro#8888".into(),
            default_permission_group_id: haro_core::GUEST_GROUP_ID.into(),
            window_configs: vec![haro_core::ChannelWindowConfig {
                session_key: "dm:kook_3597329697".into(),
                reply_mode: Some(ReplyMode::Auto),
                permission_group_id: Some(haro_core::SUPER_ADMIN_GROUP_ID.into()),
            }],
        });
        settings.bots[0]
            .validate_and_normalize_channels_and_permissions()
            .unwrap();
        settings.sync_runtime_from_primary_bot();
        state.store.save_settings(&settings).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let app = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 2. 通过 /api/bots/save 删除 ch_primary 企微渠道，仅保留 KOOK 渠道
        let mut payload = settings.bots[0].clone();
        payload.channels.retain(|c| c.id != haro_core::PRIMARY_CHANNEL_ID);
        payload.channels[0].secret.clear(); // 留空测试服务端自动保留 KOOK 已存密钥
        payload.channels_initialized = true;
        payload.sync_legacy_fields_from_channels();

        let save_res: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&payload)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(save_res["status_code"], 0);

        // 3. 重新打开 SQLite 验证重启后加载：企微渠道彻底消失且永不复活，KOOK 密钥完整保留
        let reopened = Store::open(&tmp.join("state.db")).unwrap();
        let reloaded = reopened.load_settings();
        let bot = &reloaded.bots[0];
        assert!(bot.channels_initialized);
        assert_eq!(bot.channels.len(), 1);
        assert_eq!(bot.channels[0].id, "ch_kook_1");
        assert_eq!(bot.channels[0].channel, haro_core::ChannelKind::Kook);
        assert_eq!(bot.channels[0].secret, "1/kook-token==");
        assert_eq!(bot.channel, haro_core::ChannelKind::Kook);
        assert!(bot.app_id.is_empty());
        assert!(!reloaded.channels.wecom.enabled);
        assert!(reloaded.channels.wecom.bot_id.is_empty());
        assert!(reloaded.channels.wecom.secret.is_empty());

        // 4. 测试桌面端出站图片消息（KOOK 窗口）经 /api/messages/image 正常返回图片字节，且历史旧卡片预览不泄露 JSON
        let img_dir = tmp.join("tasks/T-kook-img");
        std::fs::create_dir_all(&img_dir).unwrap();
        let img_file = img_dir.join("preview.png");
        // 最小合法 1x1 PNG（含完整签名、IHDR、IDAT、IEND）
        let png_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A,
            0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
            0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
            0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
            0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41,
            0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
            0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
            0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        std::fs::write(&img_file, png_bytes).unwrap();

        state
            .store
            .insert_message_with_media_for_bot(
                "img-kook-out-1",
                "digital_employee",
                &bot.id,
                ChatType::Dm,
                "kook_3597329697",
                "dm:kook_3597329697",
                "digital_employee",
                &bot.name,
                "out",
                "[图片] preview.png（0.1 KB）",
                false,
                "image",
                Some(&json!({
                    "file_name": "preview.png",
                    "image_path": img_file.to_string_lossy(),
                    "format": "png",
                    "mime": "image/png"
                })),
            )
            .unwrap();

        let img_resp = client
            .get(format!("{base}/api/messages/image?msg_uid=img-kook-out-1"))
            .send()
            .await
            .unwrap();
        assert_eq!(img_resp.status(), reqwest::StatusCode::OK);
        assert_eq!(
            img_resp.headers().get(reqwest::header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert_eq!(img_resp.bytes().await.unwrap().as_ref(), png_bytes);

        // 验证旧版 KOOK 卡片 JSON 在会话摘要中不再原样露出 JSON
        let legacy_card_msg = Message {
            id: 99,
            msg_uid: "kook-old-card-1".into(),
            channel: "kook".into(),
            bot_id: bot.id.clone(),
            chat_type: ChatType::Dm,
            chat_id: "kook_3597329697".into(),
            session_key: "dm:kook_3597329697".into(),
            sender_id: "kook_3597329697".into(),
            sender_name: "主人".into(),
            direction: "in".into(),
            content: r#"[{"type":"card","modules":[{"type":"container","elements":[{"type":"image","src":"https://img.kookapp.cn/assets/old.png"}]}]}]"#.into(),
            is_mentioned: true,
            created_at: 1798365000000,
            msg_type: "text".into(),
            media_meta: None,
        };
        assert_eq!(summarize_message_preview(&legacy_card_msg), "[图片]");

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }
