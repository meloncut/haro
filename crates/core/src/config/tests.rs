    use super::*;

    #[test]
    fn worker_timeouts_legacy_defaults_preserve_other_settings() {
        let mut raw = serde_json::to_value(AppSettings::default()).unwrap();
        raw["bot_name"] = serde_json::json!("legacy bot");
        raw.as_object_mut().unwrap().remove("worker_hard_timeout_sec");
        raw.as_object_mut().unwrap().remove("worker_idle_timeout_sec");
        let settings: AppSettings = serde_json::from_value(raw).unwrap();
        let saved = serde_json::to_value(settings).unwrap();
        assert_eq!(saved["bot_name"], "legacy bot");
        assert_eq!(saved["worker_hard_timeout_sec"], 86400);
        assert_eq!(saved["worker_idle_timeout_sec"], 1800);
        assert_eq!(saved["orchestrator_timeout_sec"], 90);
    }

    #[test]
    fn worker_timeouts_toml_overrides_are_scoped_to_store_and_worker() {
        let root = std::env::temp_dir().join(format!("haro-timeouts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let store = crate::Store::open(&root.join("state.db")).unwrap();
        let saved = AppSettings { orchestrator_timeout_sec: 42, worker_idle_timeout_sec: 2400, ..Default::default() };
        store.save_settings(&saved).unwrap();
        std::fs::write(root.join("config.toml"), "[worker]\nhard_timeout_sec = 21600\nidle_timeout_sec = 3000\n").unwrap();
        // load_settings() stays pure DB so unrelated saves never persist TOML overlays.
        let persisted = store.load_settings();
        assert_eq!(persisted.worker_hard_timeout_sec, 86400);
        assert_eq!(persisted.worker_idle_timeout_sec, 2400);
        assert_eq!(persisted.orchestrator_timeout_sec, 42);
        assert_eq!(store.effective_worker_timeout_budget(&persisted), (Some(21600), 3000));
        // Invalid input (including unknown top-level table names) must fall back atomically,
        // never disable timeouts or reset unrelated settings.
        for bad in [
            "[worker]\nidle_timeout_sec = 0\n",
            "[worker]\nidle_timeout_sec = -1\n",
            "[worker]\nhard_timeout_sec = 20000\nidle_timeout_secs = 10\n",
            "[workers]\nhard_timeout_sec = 0\n",
            "[worker",
        ] {
            std::fs::write(root.join("config.toml"), bad).unwrap();
            let loaded = store.load_settings();
            assert_eq!(store.effective_worker_timeout_budget(&loaded), (Some(86400), 2400));
            assert_eq!(loaded.orchestrator_timeout_sec, 42);
        }
        // Unrelated setting save while config.toml sets hard=0, idle=3600 must NOT poison SQLite.
        std::fs::write(root.join("config.toml"), "[worker]\nhard_timeout_sec = 0\nidle_timeout_sec = 3600\n").unwrap();
        assert_eq!(store.effective_worker_timeout_budget(&store.load_settings()), (None, 3600));
        let mut unrelated = store.load_settings();
        unrelated.ui_theme = "dark".into();
        unrelated.bot_name = "updated bot".into();
        store.save_settings(&unrelated).unwrap();
        std::fs::remove_file(root.join("config.toml")).unwrap();
        let after_delete = store.load_settings();
        assert_eq!(after_delete.ui_theme, "dark");
        assert_eq!(after_delete.bot_name, "updated bot");
        assert_eq!(after_delete.worker_hard_timeout_sec, 86400);
        assert_eq!(after_delete.worker_idle_timeout_sec, 2400);
        assert_eq!(store.effective_worker_timeout_budget(&after_delete), (Some(86400), 2400));
        // Legacy persisted idle=0 still falls back to 1800s at execution time.
        let legacy_zero = AppSettings { worker_hard_timeout_sec: 0, worker_idle_timeout_sec: 0, ..Default::default() };
        assert_eq!(store.effective_worker_timeout_budget(&legacy_zero), (None, 1800));
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deserializes_legacy_app_settings_with_relay_defaults() {
        let mut base = AppSettings {
            bot_name: "哈罗".into(),
            ..AppSettings::default()
        };
        base.channels.wecom.bot_id = "bot_legacy_123".into();
        let mut raw_val = serde_json::to_value(&base).unwrap();
        let obj = raw_val.as_object_mut().unwrap();
        obj.remove("relay_task_result_via_orchestrator");
        obj.remove("orchestrator_relay_timeout_sec");
        obj.remove("auto_reflect_tasks");
        obj.remove("tasks_project_id");
        obj.remove("maintenance");

        let restored: AppSettings = serde_json::from_value(raw_val).unwrap();
        assert_eq!(restored.bot_name, "哈罗");
        assert_eq!(restored.channels.wecom.bot_id, "bot_legacy_123");
        assert!(restored.auto_reflect_tasks);
        assert!(restored.relay_task_result_via_orchestrator);
        assert_eq!(restored.orchestrator_relay_timeout_sec, 40);
        assert_eq!(restored.max_concurrent_workers, 4);
        assert!(restored.tasks_project_id.is_empty());
        assert_eq!(restored.owner_display_name, "主人");
        assert!(restored.close_to_tray);
        assert_eq!(restored.ui_theme, "light");
        assert!(restored.channels.wecom.corp_id.is_empty());
        assert!(restored.channels.wecom.corp_secret.is_empty());
        assert_eq!(restored.maintenance, SpaceGovernanceSettings::default());
        assert!(restored.maintenance.auto_prune_enabled);
        assert_eq!(restored.maintenance.backup_keep_count, 2);
        assert!(!restored.maintenance.auto_archive_enabled);
        assert!(restored.repositories_root.is_empty());
    }

    #[test]
    fn derives_workspace_subdirs_while_preserving_legacy_and_overrides() {
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!(
            "haro-ws-root-{}-{uniq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let dev_cfg = tmp.join("dev-config.json");
        std::fs::write(&dev_cfg, r#"{"repositoriesRoot": "/Users/mafty/code-repos"}"#).unwrap();

        // 1. 兼容历史布局（无 workspace_root 字段，保留原有三个生效目录并推断 workspace_root）
        let legacy_json = serde_json::json!({
            "bot_name": "哈罗",
            "channels": AppSettings::default().channels,
            "owner_user_ids": ["mafty"],
            "default_unknown_dm_tier": "external",
            "orchestrator_harness": "antigravity",
            "default_worker_harness": "antigravity",
            "routing_rules": [],
            "orchestrator_workspace": "/Users/mafty/workspace/wecom-orchestrator-hub",
            "tasks_workspace_root": "/Users/mafty/workspace/wecom-tasks",
            "repositories_root": "",
            "skills_install_root": "/Users/mafty/.agents/skills",
            "antigravity_project_id": "",
            "antigravity_orchestrator_model": "flash",
            "antigravity_worker_model": "pro",
            "debounce_window_ms": 1500,
            "orchestrator_timeout_sec": 90,
            "worker_idle_timeout_sec": 1800,
            "port": 8787,
            "bots": [{
                "id": "bot-wecom-main",
                "name": "哈罗",
                "channel": "wecom",
                "enabled": true,
                "app_id": "a1",
                "secret": "s1",
                "owner_user_ids": ["mafty"],
                "orchestrator_harness": "antigravity",
                "orchestrator_workspace": "/Users/mafty/workspace/wecom-orchestrator-hub",
                "default_worker_harness": "antigravity",
                "tasks_workspace_root": "/Users/mafty/workspace/wecom-tasks",
                "repositories_root": "",
                "routing_rules": []
            }]
        });
        let legacy: AppSettings = serde_json::from_value(legacy_json).unwrap();
        let legacy_bot = legacy.primary_bot_profile();
        assert!(legacy_bot.workspace_root.is_empty());
        assert_eq!(
            legacy.effective_workspace_root(Some(&legacy_bot)),
            "/Users/mafty/workspace"
        );
        assert_eq!(
            legacy.effective_orchestrator_workspace(Some(&legacy_bot)),
            "/Users/mafty/workspace/wecom-orchestrator-hub"
        );
        assert_eq!(
            legacy.effective_tasks_workspace_root(Some(&legacy_bot)),
            "/Users/mafty/workspace/wecom-tasks"
        );
        assert_eq!(
            legacy
                .effective_repositories_root_with_dev_config(Some(&legacy_bot), Some(&dev_cfg))
                .as_deref(),
            Some("/Users/mafty/code-repos")
        );

        // 2. 统一便携目录配置：只填 workspace_root，自动派生 8 项布局（主机器人 conversations/orchestrator，其余 bots/<id>，tasks，code-repos）
        let mut simple = AppSettings {
            workspace_root: "/tmp/haro-alice/".into(),
            orchestrator_workspace: String::new(),
            tasks_workspace_root: String::new(),
            repositories_root: String::new(),
            ..AppSettings::default()
        };
        simple.ensure_bots();
        let b1 = simple.primary_bot_profile();
        assert_eq!(simple.effective_workspace_root(Some(&b1)), "/tmp/haro-alice");
        assert_eq!(
            simple.effective_orchestrator_workspace(Some(&b1)).replace('\\', "/"),
            "/tmp/haro-alice/conversations/orchestrator"
        );
        assert_eq!(
            simple.effective_tasks_workspace_root(Some(&b1)).replace('\\', "/"),
            "/tmp/haro-alice/tasks"
        );
        assert_eq!(
            simple.effective_personas_dir(Some(&b1)).replace('\\', "/"),
            "/tmp/haro-alice/conversations/personas"
        );
        assert_eq!(
            simple
                .effective_repositories_root_with_dev_config(Some(&b1), None)
                .map(|p| p.replace('\\', "/")).as_deref(),
            Some("/tmp/haro-alice/code-repos")
        );
        // 统一便携工作空间总目录优先级高于旧 dev_config，防止跨仓/跨环境迁移串库
        assert_eq!(
            simple
                .effective_repositories_root_with_dev_config(Some(&b1), Some(&dev_cfg))
                .map(|p| p.replace('\\', "/")).as_deref(),
            Some("/tmp/haro-alice/code-repos")
        );

        // 2b. 多机器人共享便携仓时，额外机器人自动隔离到 conversations/<bot_id>/
        let mut multi = simple.clone();
        let mut second_bot = b1.clone();
        second_bot.id = "bot-ops-helper".into();
        second_bot.name = "运维分身".into();
        multi.bots.push(second_bot.clone());
        assert_eq!(
            multi.effective_orchestrator_workspace(Some(&b1)).replace('\\', "/"),
            "/tmp/haro-alice/conversations/orchestrator"
        );
        assert_eq!(
            multi.effective_orchestrator_workspace(Some(&second_bot)).replace('\\', "/"),
            "/tmp/haro-alice/conversations/bot-ops-helper"
        );

        // 3. 历史自定义覆盖兼容性：仅覆盖 tasks_workspace_root 与 repositories_root，总管目录仍随 workspace_root
        let mut custom = simple.clone();
        custom.bots[0].tasks_workspace_root = "/Volumes/FastSSD/haro-tasks".into();
        custom.bots[0].repositories_root = "/Volumes/FastSSD/repos".into();
        custom.sync_runtime_from_primary_bot();
        let b2 = custom.primary_bot_profile();
        assert_eq!(
            custom.effective_orchestrator_workspace(Some(&b2)).replace('\\', "/"),
            "/tmp/haro-alice/conversations/orchestrator"
        );
        assert_eq!(
            custom.effective_tasks_workspace_root(Some(&b2)),
            "/Volumes/FastSSD/haro-tasks"
        );
        assert_eq!(
            custom
                .effective_repositories_root_for_workspace(
                    "/Volumes/FastSSD/haro-tasks/T-1",
                    Some(&dev_cfg)
                )
                .as_deref(),
            Some("/Volumes/FastSSD/repos")
        );

        // 4. 校验 vault 脱敏快照（data/config.json）不包含任何 Secret
        let vault_tmp = tmp.join("vault-snap");
        let vault = crate::vault::VaultPaths::from_root(&vault_tmp);
        vault.ensure_layout().unwrap();
        let mut secret_cfg = simple.clone();
        secret_cfg.ensure_bots();
        secret_cfg.channels.wecom.secret = "super-secret-wecom".into();
        secret_cfg.bots[0].secret = "super-secret-bot".into();
        secret_cfg.workspace_root = vault_tmp.to_string_lossy().to_string();
        secret_cfg.bots[0].workspace_root = vault_tmp.to_string_lossy().to_string();
        secret_cfg.sync_vault_config_snapshot(&vault.data_dir()).unwrap();
        let snap_raw = std::fs::read_to_string(vault.config_json_path()).unwrap();
        assert!(!snap_raw.contains("super-secret"));
        let snap_json: serde_json::Value = serde_json::from_str(&snap_raw).unwrap();
        assert_eq!(
            snap_json["effective_paths"]["tasks"],
            vault.tasks_dir().to_string_lossy().as_ref()
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn resolves_repositories_root_with_dev_config_fallback_and_overrides() {
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!(
            "haro-cfg-root-{}-{uniq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let dev_cfg = tmp.join("config.json");
        std::fs::write(&dev_cfg, r#"{"repositoriesRoot": "/tmp/company-repos"}"#).unwrap();

        let mut settings = AppSettings {
            workspace_root: String::new(),
            orchestrator_workspace: String::new(),
            tasks_workspace_root: String::new(),
            repositories_root: String::new(),
            ..AppSettings::default()
        };
        assert_eq!(
            settings
                .effective_repositories_root_with_dev_config(None, Some(&dev_cfg))
                .as_deref(),
            Some("/tmp/company-repos")
        );

        settings.repositories_root = "/tmp/app-repos".into();
        assert_eq!(
            settings
                .effective_repositories_root_with_dev_config(None, Some(&dev_cfg))
                .as_deref(),
            Some("/tmp/app-repos")
        );

        let mut bot = settings.primary_bot_profile();
        bot.workspace_root.clear();
        bot.repositories_root = "/tmp/bot-repos".into();
        assert_eq!(
            settings
                .effective_repositories_root_with_dev_config(Some(&bot), Some(&dev_cfg))
                .as_deref(),
            Some("/tmp/bot-repos")
        );

        // 多机器人下，主机器人设自定义路径并同步到 settings.repositories_root 时，
        // 留空 repositories_root 的第二个机器人仍必须回退到 dev_config，不被主机器人污染。
        let mut bot2 = settings.primary_bot_profile();
        bot2.id = "bot-ops".into();
        bot2.workspace_root.clear();
        bot2.tasks_workspace_root = "/tmp/bot2-ws".into();
        bot2.repositories_root.clear();
        settings.bots = vec![bot.clone(), bot2];
        settings.sync_runtime_from_primary_bot();
        assert_eq!(settings.repositories_root, "/tmp/bot-repos");
        assert_eq!(
            settings
                .effective_repositories_root_for_workspace("/tmp/bot2-ws/T-1", Some(&dev_cfg))
                .as_deref(),
            Some("/tmp/company-repos")
        );
        assert_eq!(
            settings
                .default_repositories_root_with_dev_config(Some(&dev_cfg))
                .as_deref(),
            Some("/tmp/company-repos")
        );

        // 无 dev_config 时：
        // a) 历史标准布局（未填 workspace_root，但有标准子目录）仍能反推出共享总目录下的 code-repos；
        // b) 显式留空 workspace_root 且仅填自定义子目录（bot2）时返回 None；
        // c) 留空所有路径的新机器人（bot3）与 default_repositories_root 不被主机器人 workspace_root 污染。
        settings.bots[0].workspace_root = "/tmp/bot1-custom-ws".into();
        settings.bots[1].workspace_root.clear();
        settings.bots[1].orchestrator_workspace = "/tmp/bot2-orch".into();
        let mut bot3 = settings.bots[1].clone();
        bot3.id = "bot-fresh".into();
        bot3.workspace_root.clear();
        bot3.orchestrator_workspace.clear();
        bot3.tasks_workspace_root.clear();
        bot3.repositories_root.clear();
        settings.bots.push(bot3.clone());
        settings.sync_runtime_from_primary_bot();

        let expected_host_repo = std::path::Path::new(&settings.default_workspace_root()).join("code-repos").to_string_lossy().to_string();
        assert_ne!(settings.default_workspace_root(), "/tmp/bot1-custom-ws");
        assert_eq!(
            settings.effective_repositories_root_with_dev_config(Some(&bot3), None),
            Some(expected_host_repo.clone())
        );
        assert_eq!(
            settings.default_repositories_root_with_dev_config(None),
            Some(expected_host_repo)
        );
        assert_eq!(
            settings.effective_repositories_root_for_workspace("/tmp/bot2-ws/T-1", None),
            None
        );

        let mut legacy_no_dev = AppSettings::default();
        legacy_no_dev.bots.push(BotProfile {
            id: "legacy-bot".into(),
            name: "Legacy".into(),
            channel: ChannelKind::WeCom,
            enabled: true,
            app_id: "b1".into(),
            secret: "s1".into(),
            owner_user_ids: vec![],
            orchestrator_harness: HarnessKind::Antigravity,
            orchestrator_model: None,
            orchestrator_reasoning_effort: None,
            workspace_root: String::new(),
            orchestrator_workspace: "/Users/alice/ws/wecom-orchestrator-hub".into(),
            default_worker_harness: HarnessKind::Codex,
            default_worker_model: None,
            default_worker_reasoning_effort: None,
            tasks_workspace_root: "/Users/alice/ws/wecom-tasks".into(),
            repositories_root: String::new(),
            routing_rules: vec![],
            channels: vec![],
            channels_initialized: false,
            permission_groups: vec![],
        });
        assert_eq!(
            legacy_no_dev.effective_repositories_root_with_dev_config(
                Some(&legacy_no_dev.bots[0]),
                None
            ).map(|p|p.replace('\\',"/")),
            Some("/Users/alice/ws/code-repos".to_string())
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn resolve_worker_route_enforces_priority_and_isolates_harnesses() {
        let settings = AppSettings::default();
        let bot = BotProfile {
            id: "bot-main".into(),
            name: "哈罗".into(),
            channel: ChannelKind::WeCom,
            enabled: true,
            app_id: "b1".into(),
            secret: String::new(),
            owner_user_ids: vec!["mafty".into()],
            orchestrator_harness: HarnessKind::Codex,
            orchestrator_model: None,
            orchestrator_reasoning_effort: Some("medium".into()),
            workspace_root: String::new(),
            orchestrator_workspace: String::new(),
            default_worker_harness: HarnessKind::Codex,
            default_worker_model: Some("gpt-6.3-astra".into()),
            default_worker_reasoning_effort: Some("high".into()),
            tasks_workspace_root: String::new(),
            repositories_root: String::new(),
            routing_rules: vec![
                RoutingRule {
                    id: "r-codex-fast".into(),
                    name: "快速脚本".into(),
                    keywords: vec!["脚本".into()],
                    target_harness: HarnessKind::Codex,
                    target_model: Some("gpt-6.2-sol".into()),
                    target_reasoning_effort: Some("low".into()),
                    enabled: true,
                },
                RoutingRule {
                    id: "r-claude".into(),
                    name: "评审".into(),
                    keywords: vec!["评审".into()],
                    target_harness: HarnessKind::ClaudeCode,
                    target_model: Some("claude-opus-5-5".into()),
                    target_reasoning_effort: Some("max".into()),
                    enabled: true,
                },
                RoutingRule {
                    id: "r-agy-disabled".into(),
                    name: "停用规则".into(),
                    keywords: vec!["网页".into()],
                    target_harness: HarnessKind::Antigravity,
                    target_model: Some("gemini-4-neon".into()),
                    target_reasoning_effort: Some("xhigh".into()),
                    enabled: false,
                },
            ],
            channels: vec![],
            channels_initialized: false,
            permission_groups: vec![],
        };

        // 0. Codex 总管留空模型时绝不串用 Antigravity 的 "flash"
        assert_eq!(
            bot.effective_orchestrator_model_and_effort(&settings),
            (None, Some("medium".into()))
        );

        // 1. 未命中规则 -> 走同底座默认（Codex）
        let r_def = bot.resolve_worker_route(&settings, None, None, None, "查一个数据库字段");
        assert_eq!(r_def.harness, HarnessKind::Codex);
        assert_eq!(r_def.model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(r_def.reasoning_effort.as_deref(), Some("high"));

        // 2. 命中启用规则，未指定引擎 -> 继承规则引擎、模型与思考强度
        let r_rule = bot.resolve_worker_route(&settings, None, None, None, "帮我写个脚本");
        assert_eq!(r_rule.harness, HarnessKind::Codex);
        assert_eq!(r_rule.model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(r_rule.reasoning_effort.as_deref(), Some("low"));

        // 3. 手动指定同引擎但未传 model/effort -> 同样继承命中的同引擎规则模型与思考强度
        let r_same_eng = bot.resolve_worker_route(
            &settings,
            Some(HarnessKind::ClaudeCode),
            None,
            None,
            "做一次代码评审",
        );
        assert_eq!(r_same_eng.harness, HarnessKind::ClaudeCode);
        assert_eq!(r_same_eng.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(r_same_eng.reasoning_effort.as_deref(), Some("max"));

        // 4. 手动指定其他引擎（Antigravity），未命中启用规则 -> 不串用 Codex 默认模型，按 Antigravity 默认 "pro"
        let r_cross = bot.resolve_worker_route(
            &settings,
            Some(HarnessKind::Antigravity),
            None,
            None,
            "打开网页看看",
        );
        assert_eq!(r_cross.harness, HarnessKind::Antigravity);
        assert_eq!(r_cross.model.as_deref(), Some("pro"));
        assert_eq!(r_cross.reasoning_effort, None);

        // 5. 显式传入 model / reasoning_effort -> 覆盖一切规则
        let r_exp = bot.resolve_worker_route(
            &settings,
            Some(HarnessKind::ClaudeCode),
            Some("claude-sonnet-5-5"),
            Some("medium"),
            "做一次代码评审",
        );
        assert_eq!(r_exp.harness, HarnessKind::ClaudeCode);
        assert_eq!(r_exp.model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(r_exp.reasoning_effort.as_deref(), Some("medium"));

        // 6. 显式更换不同模型但未传 effort -> 不把原规则的思考强度错配给新模型
        let r_exp_model_only = bot.resolve_worker_route(
            &settings,
            Some(HarnessKind::Codex),
            Some("gpt-6-luna"),
            None,
            "帮我写个脚本",
        );
        assert_eq!(r_exp_model_only.model.as_deref(), Some("gpt-6-luna"));
        assert_eq!(r_exp_model_only.reasoning_effort, None);

        // 7. 另一底座为默认且未配默认模型 -> Codex/Claude 返回 None，绝不返回 Antigravity "pro"
        let claude_bot = BotProfile {
            default_worker_harness: HarnessKind::ClaudeCode,
            default_worker_model: None,
            default_worker_reasoning_effort: None,
            routing_rules: vec![],
            ..bot.clone()
        };
        let r_claude_none =
            claude_bot.resolve_worker_route(&settings, None, None, None, "普通任务");
        assert_eq!(r_claude_none.harness, HarnessKind::ClaudeCode);
        assert_eq!(r_claude_none.model, None);
        assert_eq!(r_claude_none.reasoning_effort, None);
    }

    #[test]
    fn sanitize_models_rejects_unsafe_characters_and_normalizes_empty() {
        let mut bot = AppSettings::default().primary_bot_profile();
        bot.orchestrator_model = Some("  ".into());
        bot.default_worker_model = Some("gpt-6.3-astra".into());
        bot.default_worker_reasoning_effort = Some("xhigh".into());
        bot.sanitize_models_and_efforts().unwrap();
        assert_eq!(bot.orchestrator_model, None);
        assert_eq!(bot.default_worker_model.as_deref(), Some("gpt-6.3-astra"));

        bot.orchestrator_model = Some("bad\"value\n".into());
        assert!(bot.sanitize_models_and_efforts().is_err());

        bot.orchestrator_model = Some("-bad-flag".into());
        assert!(bot.sanitize_models_and_efforts().is_err());
    }

    #[test]
    fn antigravity_primary_bot_reset_to_default_resets_legacy_fields_and_isolates_siblings() {
        let mut settings = AppSettings::default();
        let mut primary = settings.primary_bot_profile();
        primary.id = "bot-primary".into();
        primary.orchestrator_harness = HarnessKind::Antigravity;
        primary.orchestrator_model = Some("gemini-4-neon".into());
        primary.default_worker_harness = HarnessKind::Antigravity;
        primary.default_worker_model = Some("claude-opus-5-5".into());

        let mut secondary = primary.clone();
        secondary.id = "bot-secondary".into();
        secondary.orchestrator_model = None;
        secondary.default_worker_model = None;
        secondary.routing_rules = vec![RoutingRule {
            id: "r-agy-empty".into(),
            name: "Antigravity 默认".into(),
            keywords: vec!["画图".into()],
            target_harness: HarnessKind::Antigravity,
            target_model: None,
            target_reasoning_effort: None,
            enabled: true,
        }];

        settings.bots = vec![primary.clone(), secondary.clone()];
        settings.sync_runtime_from_primary_bot();
        assert_eq!(settings.antigravity_orchestrator_model, "gemini-4-neon");
        assert_eq!(settings.antigravity_worker_model, "claude-opus-5-5");

        // 同批另一个未设模型的 Antigravity 机器人与规则不得串用到主机器人的专用型号
        assert_eq!(
            secondary.effective_orchestrator_model_and_effort(&settings).0.as_deref(),
            Some("flash")
        );
        let r_sec = secondary.resolve_worker_route(&settings, None, None, None, "帮我画图");
        assert_eq!(r_sec.model.as_deref(), Some("pro"));

        // 主机器人将模型切回默认 (None) 后应复位历史兼容字段并返回 flash / pro
        settings.bots[0].orchestrator_model = None;
        settings.bots[0].default_worker_model = None;
        settings.sync_runtime_from_primary_bot();
        assert_eq!(settings.antigravity_orchestrator_model, "flash");
        assert_eq!(settings.antigravity_worker_model, "pro");

        // 显式指定模型时，若命中规则或机器人默认未绑定该同型号，不得错配旧 thinking effort
        let rule_empty_model_with_effort = BotProfile {
            default_worker_harness: HarnessKind::ClaudeCode,
            default_worker_model: None,
            default_worker_reasoning_effort: Some("high".into()),
            routing_rules: vec![RoutingRule {
                id: "r-no-model".into(),
                name: "强推理规则".into(),
                keywords: vec!["架构".into()],
                target_harness: HarnessKind::ClaudeCode,
                target_model: None,
                target_reasoning_effort: Some("max".into()),
                enabled: true,
            }],
            ..primary
        };
        let r_explicit_haiku = rule_empty_model_with_effort.resolve_worker_route(
            &settings,
            Some(HarnessKind::ClaudeCode),
            Some("claude-haiku-4-5-20251001"),
            None,
            "看看架构文档",
        );
        assert_eq!(r_explicit_haiku.model.as_deref(), Some("claude-haiku-4-5-20251001"));
        assert_eq!(r_explicit_haiku.reasoning_effort, None);
    }

    #[test]
    fn default_settings_has_no_placeholder_owners_and_normalization_dedups() {
        let mut defaults = AppSettings::default();
        assert!(defaults.owner_user_ids.is_empty());
        defaults.ensure_bots();
        assert!(defaults.bots[0].owner_user_ids.is_empty());

        let normalized = normalize_owner_user_ids(&[
            "  wo7Vv_OWNER_1  ".into(),
            "".into(),
            "   ".into(),
            "wo7Vv_OWNER_1".into(),
            "wo7Vv_OWNER_2".into(),
        ]);
        assert_eq!(
            normalized,
            vec!["wo7Vv_OWNER_1".to_string(), "wo7Vv_OWNER_2".to_string()]
        );
    }

    #[test]
    fn bot_channels_and_permission_groups_migrate_validate_and_prevent_group_escalation() {
        let mut settings = AppSettings {
            bot_name: "办公助手".into(),
            owner_user_ids: vec!["wo_owner_1".into()],
            ..Default::default()
        };
        settings.channels.wecom.bot_id = "aib_test_1".into();
        settings.channels.wecom.secret = "sec_test_1".into();
        settings.ensure_bots();

        let bot = &settings.bots[0];
        assert_eq!(bot.permission_groups.len(), 3);
        assert!(bot.permission_groups[0].is_super_admin);
        assert_eq!(bot.channels.len(), 1);
        assert_eq!(bot.channels[0].id, PRIMARY_CHANNEL_ID);
        assert_eq!(bot.channels[0].app_id, "aib_test_1");
        assert_eq!(bot.channels[0].default_permission_group_id, GUEST_GROUP_ID);

        // 原主人私聊平滑映射为超级管理员
        let owner_perm = bot.resolve_effective_permission(
            Some(PRIMARY_CHANNEL_ID),
            "dm:wo_owner_1",
            ChatType::Dm,
            Some("wo_owner_1"),
            TrustTier::External,
        );
        assert!(owner_perm.is_super_admin);
        assert!(owner_perm.allow_spawn_task);
        assert!(!owner_perm.readonly_only);
        assert_eq!(owner_perm.trust_tier, TrustTier::Owner);

        // 未知新群默认落入默认访客（禁止派单）
        let guest_group = bot.resolve_effective_permission(
            Some(PRIMARY_CHANNEL_ID),
            "group:wr_new_1",
            ChatType::Group,
            Some("wo_owner_1"),
            TrustTier::External,
        );
        assert!(!guest_group.is_super_admin);
        assert!(!guest_group.allow_spawn_task);
        assert!(guest_group.readonly_only);
        assert_eq!(guest_group.trust_tier, TrustTier::External);

        // 校验层硬拦截群聊绑定超级管理员与渠道默认组设为超级管理员
        let mut bad_bot = bot.clone();
        bad_bot.channels[0].window_configs.push(ChannelWindowConfig {
            session_key: "group:wr_evil".into(),
            reply_mode: Some(ReplyMode::MentionOnly),
            permission_group_id: Some(SUPER_ADMIN_GROUP_ID.into()),
        });
        assert!(bad_bot.validate_and_normalize_channels_and_permissions().is_err());

        let mut bad_default = bot.clone();
        bad_default.channels[0].default_permission_group_id = SUPER_ADMIN_GROUP_ID.into();
        assert!(bad_default.validate_and_normalize_channels_and_permissions().is_err());

        // 即使强行写入脏配置，运行时防提权硬校验也绝不放行群聊拿超管权限
        let runtime_guard = bad_bot.resolve_effective_permission(
            Some(PRIMARY_CHANNEL_ID),
            "group:wr_evil",
            ChatType::Group,
            Some("wo_owner_1"),
            TrustTier::Owner,
        );
        assert!(!runtime_guard.is_super_admin);
        assert!(!runtime_guard.allow_spawn_task);

        // 删除被窗口引用的自定义组后自动安全回退默认组
        let mut editable = bot.clone();
        editable.channels[0].window_configs.push(ChannelWindowConfig {
            session_key: "dm:wo_colleague".into(),
            reply_mode: Some(ReplyMode::Auto),
            permission_group_id: Some(READONLY_GROUP_ID.into()),
        });
        editable.validate_and_normalize_channels_and_permissions().unwrap();
        let ro_perm = editable.resolve_effective_permission(
            Some(PRIMARY_CHANNEL_ID),
            "dm:wo_colleague",
            ChatType::Dm,
            Some("wo_colleague"),
            TrustTier::External,
        );
        assert!(!ro_perm.is_super_admin);
        assert!(ro_perm.allow_spawn_task);
        assert!(ro_perm.readonly_only);
        assert!(!ro_perm.custom_rules.is_empty());

        editable.permission_groups.retain(|g| g.id != READONLY_GROUP_ID);
        editable.validate_and_normalize_channels_and_permissions().unwrap();
        let after_del = editable.resolve_effective_permission(
            Some(PRIMARY_CHANNEL_ID),
            "dm:wo_colleague",
            ChatType::Dm,
            Some("wo_colleague"),
            TrustTier::Internal,
        );
        assert_eq!(after_del.group_id, GUEST_GROUP_ID);
        assert!(!after_del.allow_spawn_task);
        assert!(after_del.readonly_only);
        assert_eq!(after_del.trust_tier, TrustTier::External);

        // 即使 DB 曾落库 Owner，取消超级管理员并移出主人列表后也必须立即回落为默认访客
        editable.owner_user_ids.clear();
        editable.channels[0].window_configs.clear();
        let after_revoke_owner = editable.resolve_effective_permission(
            Some(PRIMARY_CHANNEL_ID),
            "dm:wo_owner_1",
            ChatType::Dm,
            Some("wo_owner_1"),
            TrustTier::Owner,
        );
        assert!(!after_revoke_owner.is_super_admin);
        assert!(!after_revoke_owner.allow_spawn_task);
        assert_eq!(after_revoke_owner.group_id, GUEST_GROUP_ID);
        assert_eq!(after_revoke_owner.trust_tier, TrustTier::External);
    }

    #[test]
    fn telegram_channel_validation_masking_anti_escalation_and_default_isolation() {
        // 1. Token 掩码绝不暴露完整明文
        let raw_tok = "7123456789:AAHSecretTokenXYZ_9876";
        let masked = mask_secret_token(raw_tok);
        assert!(!masked.contains("AAHSecretTokenXYZ"));
        assert!(masked.starts_with("712345"));
        assert!(masked.ends_with("9876"));

        // 2. 代理地址校验：空值允许、http/https/socks5/socks5h 允许、非法协议或含空格拒绝
        assert_eq!(validate_proxy_url_format("  ").unwrap(), "");
        assert_eq!(
            validate_proxy_url_format("socks5://127.0.0.1:1080").unwrap(),
            "socks5://127.0.0.1:1080"
        );
        assert_eq!(
            validate_proxy_url_format("http://127.0.0.1:7890").unwrap(),
            "http://127.0.0.1:7890"
        );
        assert!(validate_proxy_url_format("ftp://127.0.0.1:21").is_err());
        assert!(validate_proxy_url_format("http://127.0.0.1:7890 bad").is_err());
        assert!(validate_proxy_url_format("http://127.0.0.1:abc").is_err());
        assert!(validate_proxy_url_format("http://127.0.0.1:99999").is_err());
        assert_eq!(
            validate_proxy_url_format("SOCKS5://alice:pass@127.0.0.1:1080").unwrap(),
            "socks5://alice:pass@127.0.0.1:1080"
        );
        assert_eq!(
            redact_proxy_credentials("HTTP://alice:secret@127.0.0.1:7890"),
            "HTTP://***@127.0.0.1:7890"
        );

        // 3. Telegram 渠道配置：数字预配置 ID 自动补 tg_ 前缀、群聊严禁选超管、私聊可选超管
        let mut settings = AppSettings::default();
        settings.ensure_bots();
        let mut bot = settings.bots[0].clone();
        bot.channels[0].default_permission_group_id = READONLY_GROUP_ID.into();
        bot.channels.push(BotChannelConfig {
            id: "ch_tg_1".into(),
            name: "Telegram · 随身助手".into(),
            channel: ChannelKind::Telegram,
            enabled: true,
            app_id: String::new(),
            secret: raw_tok.into(),
            proxy_url: "socks5://127.0.0.1:1080".into(),
            bot_username: "@my_haro_bot".into(),
            default_permission_group_id: GUEST_GROUP_ID.into(),
            window_configs: vec![ChannelWindowConfig {
                session_key: "dm:987654321".into(),
                reply_mode: Some(ReplyMode::Auto),
                permission_group_id: Some(SUPER_ADMIN_GROUP_ID.into()),
            }],
        });
        bot.validate_and_normalize_channels_and_permissions().unwrap();
        let tg_ch = bot.channels.iter().find(|c| c.id == "ch_tg_1").unwrap();
        assert_eq!(tg_ch.bot_username, "my_haro_bot");
        assert_eq!(tg_ch.window_configs[0].session_key, "dm:tg_987654321");
        assert!(bot.is_owner("tg_987654321"));

        // 设为超管的 Telegram 私聊享有完整超管权限
        let owner_perm = bot.resolve_effective_permission(
            None,
            "dm:tg_987654321",
            ChatType::Dm,
            Some("tg_987654321"),
            TrustTier::External,
        );
        assert!(owner_perm.is_super_admin);
        assert_eq!(owner_perm.trust_tier, TrustTier::Owner);

        // 未显式配置的 Telegram 新窗口（即使未传 channel_id）也必须落入 Telegram 渠道默认组（guest），绝不误落入企微默认组（readonly）
        let new_tg_perm = bot.resolve_effective_permission(
            None,
            "dm:tg_555666",
            ChatType::Dm,
            Some("tg_555666"),
            TrustTier::External,
        );
        assert_eq!(new_tg_perm.group_id, GUEST_GROUP_ID);
        assert!(!new_tg_perm.allow_spawn_task);

        // Telegram 群聊绑定超级管理员必须被硬拒绝
        let mut bad_group = bot.clone();
        bad_group.channels[1].window_configs.push(ChannelWindowConfig {
            session_key: "group:-1001234567890".into(),
            reply_mode: Some(ReplyMode::MentionOnly),
            permission_group_id: Some(SUPER_ADMIN_GROUP_ID.into()),
        });
        assert!(bad_group.validate_and_normalize_channels_and_permissions().is_err());
    }

    #[test]
    fn zero_channel_local_bot_and_desktop_dm_permission_isolation() {
        let mut settings = AppSettings::default();
        let mut local_bot = BotProfile {
            id: "bot-local-1".into(),
            name: "本地小助手".into(),
            channel: ChannelKind::WeCom,
            enabled: true,
            app_id: String::new(),
            secret: String::new(),
            owner_user_ids: vec![],
            orchestrator_harness: HarnessKind::Antigravity,
            orchestrator_model: None,
            orchestrator_reasoning_effort: None,
            workspace_root: String::new(),
            orchestrator_workspace: String::new(),
            default_worker_harness: HarnessKind::Codex,
            default_worker_model: None,
            default_worker_reasoning_effort: None,
            tasks_workspace_root: String::new(),
            repositories_root: String::new(),
            routing_rules: vec![],
            channels: vec![],
            channels_initialized: true,
            permission_groups: vec![],
        };
        local_bot
            .validate_and_normalize_channels_and_permissions()
            .unwrap();
        assert!(local_bot.channels.is_empty());
        assert!(local_bot.channels_initialized);
        assert!(local_bot.enabled);
        assert!(!local_bot.has_external_channels());
        assert_eq!(local_bot.permission_groups.len(), 3);

        // 重载/二次 ensure 不得重新生成占位企微渠道
        local_bot.ensure_channels_and_permissions();
        assert!(local_bot.channels.is_empty());

        settings.bots = vec![local_bot.clone()];
        settings.sync_runtime_from_primary_bot();
        assert!(!settings.channels.wecom.enabled);
        assert!(settings.channels.wecom.bot_id.is_empty());

        // 零渠道机器人的桌面默认直聊会话为 desktop_dm:<bot_id>
        assert_eq!(
            local_bot.desktop_owner_session_key(&settings),
            "desktop_dm:bot-local-1"
        );
        assert!(local_bot.is_allowed_desktop_chat_session(&settings, "desktop_dm:bot-local-1"));
        // 严禁跨机器人、群聊、外聊或模拟窗口直聊
        assert!(!local_bot.is_allowed_desktop_chat_session(&settings, "desktop_dm:bot-other"));
        assert!(!local_bot.is_allowed_desktop_chat_session(&settings, "group:wr_team"));
        assert!(!local_bot.is_allowed_desktop_chat_session(&settings, "dm:wo_colleague"));
        assert!(!local_bot.is_allowed_desktop_chat_session(&settings, "dm:sim_owner"));

        // 本机器人 desktop_dm 固定享受超级管理员权限，跨机器人 desktop_dm 与群聊形态强制 fail-closed
        let own_perm = local_bot.resolve_effective_permission(
            None,
            "desktop_dm:bot-local-1",
            ChatType::Dm,
            Some("desktop_owner:bot-local-1"),
            TrustTier::External,
        );
        assert!(own_perm.is_super_admin);
        assert!(own_perm.allow_spawn_task);
        assert!(!own_perm.readonly_only);
        assert_eq!(own_perm.trust_tier, TrustTier::Owner);

        let other_perm = local_bot.resolve_effective_permission(
            None,
            "desktop_dm:bot-other",
            ChatType::Dm,
            Some("desktop_owner:bot-other"),
            TrustTier::Owner,
        );
        assert!(!other_perm.is_super_admin);
        assert!(!other_perm.allow_spawn_task);
        assert_eq!(other_perm.trust_tier, TrustTier::External);

        let fake_group_perm = local_bot.resolve_effective_permission(
            None,
            "desktop_dm:bot-local-1",
            ChatType::Group,
            None,
            TrustTier::Owner,
        );
        assert!(!fake_group_perm.is_super_admin);
        assert!(!fake_group_perm.allow_spawn_task);
    }

    #[test]
    fn normalize_bots_preserving_empty_keeps_fresh_install_zero_bots_and_migrates_legacy() {
        // 1. 全新空配置不伪造默认机器人，留给首次启动引导创建
        let mut fresh = AppSettings::default();
        assert!(!fresh.has_legacy_flat_bot_config());
        fresh.normalize_bots_preserving_empty();
        assert!(fresh.bots.is_empty());

        // 2. 旧版扁平企微配置仍自动迁移为 bot-wecom-main，确保老用户无损
        let mut legacy = AppSettings::default();
        legacy.channels.wecom.bot_id = "aib_legacy_01".into();
        legacy.channels.wecom.secret = "sec_legacy_01".into();
        legacy.channels.wecom.enabled = true;
        assert!(legacy.has_legacy_flat_bot_config());
        legacy.normalize_bots_preserving_empty();
        assert_eq!(legacy.bots.len(), 1);
        assert_eq!(legacy.bots[0].id, "bot-wecom-main");
        assert_eq!(legacy.bots[0].channels[0].app_id, "aib_legacy_01");
    }

    #[test]
    fn deleting_primary_wecom_channel_clears_legacy_fields_and_never_resurrects_on_reload() {
        let mut settings = AppSettings::default();
        settings.channels.wecom.enabled = true;
        settings.channels.wecom.bot_id = "aib_old_wecom".into();
        settings.channels.wecom.secret = "sec_old_wecom".into();
        settings.owner_user_ids = vec!["wo_old_owner".into()];
        settings.ensure_bots();
        assert_eq!(settings.bots[0].channels.len(), 1);
        assert_eq!(settings.bots[0].channels[0].id, PRIMARY_CHANNEL_ID);

        // 添加 KOOK 渠道，并配置 KOOK 主人
        settings.bots[0].channels.push(BotChannelConfig {
            id: "ch_kook_1".into(),
            name: "KOOK · 个人中枢".into(),
            channel: ChannelKind::Kook,
            enabled: true,
            app_id: String::new(),
            secret: "1/kook-token==".into(),
            proxy_url: String::new(),
            bot_username: "Haro#8888".into(),
            default_permission_group_id: GUEST_GROUP_ID.into(),
            window_configs: vec![ChannelWindowConfig {
                session_key: "dm:kook_3597329697".into(),
                reply_mode: Some(ReplyMode::Auto),
                permission_group_id: Some(SUPER_ADMIN_GROUP_ID.into()),
            }],
        });
        settings.bots[0]
            .validate_and_normalize_channels_and_permissions()
            .unwrap();
        settings.sync_runtime_from_primary_bot();

        // 场景一：删除原主企微渠道 ch_primary，仅保留 KOOK 渠道
        settings.bots[0]
            .channels
            .retain(|c| c.id != PRIMARY_CHANNEL_ID);
        settings.bots[0].channels_initialized = true;
        settings.bots[0]
            .validate_and_normalize_channels_and_permissions()
            .unwrap();
        settings.sync_runtime_from_primary_bot();

        // 模拟落盘后重新加载并归一化，企微渠道绝不复活
        let serialized = serde_json::to_string(&settings).unwrap();
        let mut reloaded: AppSettings = serde_json::from_str(&serialized).unwrap();
        reloaded.normalize_bots_preserving_empty();

        let bot = &reloaded.bots[0];
        assert!(bot.channels_initialized);
        assert_eq!(bot.channels.len(), 1);
        assert_eq!(bot.channels[0].id, "ch_kook_1");
        assert_eq!(bot.channels[0].channel, ChannelKind::Kook);
        assert_eq!(bot.channel, ChannelKind::Kook);
        assert!(bot.enabled);
        assert!(bot.app_id.is_empty());
        assert_eq!(bot.owner_user_ids, vec!["kook_3597329697".to_string()]);
        // 已删企微渠道的旧主人不能污染 KOOK 窗口配置
        assert!(
            !bot.channels[0]
                .window_configs
                .iter()
                .any(|w| w.session_key == "dm:wo_old_owner")
        );
        // 旧版顶层企微配置已彻底清空
        assert!(!reloaded.channels.wecom.enabled);
        assert!(reloaded.channels.wecom.bot_id.is_empty());
        assert!(reloaded.channels.wecom.secret.is_empty());
        assert!(reloaded.channels.kook.enabled);

        // 场景二：继续删除最后一个 KOOK 渠道，即使请求体残留脏顶层字段，保存校验后彻底清空且重载不得复活 ch_primary
        reloaded.bots[0].channels.clear();
        reloaded.bots[0].app_id = "stale_app_id".into();
        reloaded.bots[0].secret = "stale_secret".into();
        reloaded.bots[0].owner_user_ids = vec!["kook_3597329697".into()];
        reloaded.bots[0].channels_initialized = true;
        reloaded.bots[0]
            .validate_and_normalize_channels_and_permissions()
            .unwrap();
        reloaded.sync_runtime_from_primary_bot();

        let serialized_empty = serde_json::to_string(&reloaded).unwrap();
        let mut reloaded_empty: AppSettings = serde_json::from_str(&serialized_empty).unwrap();
        reloaded_empty.normalize_bots_preserving_empty();

        let empty_bot = &reloaded_empty.bots[0];
        assert!(empty_bot.channels_initialized);
        assert!(empty_bot.channels.is_empty());
        assert!(empty_bot.enabled);
        assert!(empty_bot.app_id.is_empty());
        assert!(empty_bot.secret.is_empty());
        assert!(empty_bot.owner_user_ids.is_empty());
        assert!(!reloaded_empty.channels.wecom.enabled);
        assert!(reloaded_empty.channels.wecom.bot_id.is_empty());
        assert!(!reloaded_empty.channels.kook.enabled);
        assert!(reloaded_empty.channels.kook.bot_token.is_empty());
    }

    #[test]
    fn disabled_wecom_with_enabled_kook_keeps_bot_enabled() {
        let mut bot = BotProfile {
            id: "bot-mixed".into(),
            name: "混排机器人".into(),
            channel: ChannelKind::WeCom,
            enabled: false,
            app_id: String::new(),
            secret: String::new(),
            owner_user_ids: vec![],
            orchestrator_harness: HarnessKind::Antigravity,
            orchestrator_model: None,
            orchestrator_reasoning_effort: None,
            workspace_root: String::new(),
            orchestrator_workspace: String::new(),
            default_worker_harness: HarnessKind::Codex,
            default_worker_model: None,
            default_worker_reasoning_effort: None,
            tasks_workspace_root: String::new(),
            repositories_root: String::new(),
            routing_rules: vec![],
            channels: vec![
                BotChannelConfig {
                    id: PRIMARY_CHANNEL_ID.into(),
                    name: "企微".into(),
                    channel: ChannelKind::WeCom,
                    enabled: false,
                    app_id: "aib_disabled".into(),
                    secret: "sec_disabled".into(),
                    proxy_url: String::new(),
                    bot_username: String::new(),
                    default_permission_group_id: GUEST_GROUP_ID.into(),
                    window_configs: vec![],
                },
                BotChannelConfig {
                    id: "ch_kook_1".into(),
                    name: "KOOK".into(),
                    channel: ChannelKind::Kook,
                    enabled: true,
                    app_id: String::new(),
                    secret: "1/kook==".into(),
                    proxy_url: String::new(),
                    bot_username: String::new(),
                    default_permission_group_id: GUEST_GROUP_ID.into(),
                    window_configs: vec![],
                },
            ],
            channels_initialized: true,
            permission_groups: vec![],
        };
        bot.validate_and_normalize_channels_and_permissions().unwrap();
        assert!(bot.enabled);
        assert_eq!(bot.channel, ChannelKind::Kook);
    }
