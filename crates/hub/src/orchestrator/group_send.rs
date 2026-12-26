use super::*;
use wecom_core::ChannelKind;

impl Orchestrator {
    pub(super) fn group_owner(
        &self,
        key: &str,
        token: Option<&str>,
    ) -> Result<(BotProfile, String)> {
        let denied = || anyhow!("403:仅限当前企微主人私聊本轮授权");
        let tok = token.ok_or_else(denied)?;
        let (bid, input) = self
            .session_turn_leases
            .lock()
            .unwrap()
            .get(key)
            .and_then(|v| {
                v.iter().find(|l| {
                    l.token == tok
                        && l.allow_owner_tools
                        && l.allow_hub_tools
                        && !l.image_only
                        && !l.is_desktop_only
                })
            })
            .and_then(|l| Some((l.bot_id.clone()?, l.wecom_owner_input.clone()?)))
            .ok_or_else(denied)?;
        let dm = self.require_session(key)?;
        let bot = self
            .settings()
            .bots
            .into_iter()
            .find(|b| b.id == bid)
            .ok_or_else(denied)?;
        if dm.chat_type != ChatType::Dm
            || key != format!("dm:{}", dm.chat_id)
            || dm.chat_id.starts_with("sim_")
            || dm.chat_id.starts_with("tg_")
            || dm.chat_id.starts_with("kook_")
            || self.is_in_relay(key)
            || !bot.enabled
            || !bot.owner_user_ids.contains(&dm.chat_id)
            || !self
                .resolve_session_permission(&bot, &dm, None)
                .is_super_admin
        {
            return Err(denied());
        }
        Ok((bot, input))
    }

    pub(super) fn group_candidates(
        &self,
        bot: &str,
        name: &str,
        id: &str,
    ) -> Result<Vec<(Session, Value)>> {
        let contacts = self.store.contacts_map();
        let needle = name.to_lowercase();
        let mut items = Vec::new();
        for g in self.store.received_wecom_groups(bot)? {
            if g.chat_id.starts_with("sim_")
                || g.chat_id.starts_with("tg_")
                || g.chat_id.starts_with("kook_")
                || g.chat_id.is_empty()
                || (!id.is_empty() && id != g.chat_id)
            {
                continue;
            }
            let c = contacts.get(&g.chat_id).filter(|c| c.kind == "group");
            let alias = c.map(|c| c.display_name.as_str()).unwrap_or_default();
            let real = c.map(|c| c.real_name.as_str()).unwrap_or_default();
            if !name.is_empty()
                && name != g.chat_id
                && ![alias, real, &g.display_name]
                    .iter()
                    .any(|s| **s != g.chat_id && s.to_lowercase().contains(&needle))
            {
                continue;
            }
            let info = json!({"group_id":g.chat_id,"display_name":g.display_name,"alias":alias,"name":real});
            items.push((g, info));
        }
        Ok(items)
    }

    pub(super) fn group_image_roots(&self) -> Vec<std::path::PathBuf> {
        let mut roots = wecom_core::resolve_runtime_paths().sensitive_roots();
        if let Some(v) = self
            .memory
            .memory_path()
            .parent()
            .and_then(wecom_core::VaultPaths::detect_from_data_dir)
        {
            roots.extend(v.sensitive_roots());
        }
        roots.extend([
            self.memory.memory_path().to_path_buf(),
            self.memory.backup_path(),
        ]);
        roots
    }

    #[allow(clippy::too_many_arguments)]
    fn check_draft(
        &self,
        key: &str,
        bot: &str,
        token: Option<&str>,
        input: &str,
        target: &str,
        text: &str,
        path: &str,
        group: Option<&str>,
        claim: bool,
    ) -> Result<()> {
        let mut map = self.intents.lock().unwrap();
        let st = map
            .get_mut(&sched_key(bot, key))
            .ok_or_else(|| anyhow!("409:没有本轮授权"))?;
        let d = st
            .draft
            .as_ref()
            .ok_or_else(|| anyhow!("409:没有待发内容"))?;
        if st.raw != input.trim()
            || Some(st.token.as_str()) != token
            || d.at.elapsed().as_secs() >= 300
            || !d.ready
            || d.target != target
            || d.image == path.is_empty()
            || d.body != if d.image { path } else { text }
            || group.is_some_and(|g| d.groups.len() != 1 || g != d.groups[0])
        {
            bail!("409:群、内容或发送意图不匹配，只核对缺项")
        }
        if claim && std::mem::replace(&mut st.sent, true) {
            bail!("409:已尝试，禁止重发")
        }
        Ok(())
    }

    pub async fn group_tool(
        &self,
        key: &str,
        token: Option<&str>,
        q: &Value,
        send: bool,
    ) -> Result<Value> {
        let (bot, input) = self.group_owner(key, token)?;
        let field = |k: &str| q[k].as_str().unwrap_or_default().trim();
        let (name, id) = (field("query"), field("group_id"));
        let (text, path) = (field("text"), field("image_path"));
        if send {
            if name.is_empty() == id.is_empty() || text.is_empty() == path.is_empty() {
                bail!("400:请指定一个群和一项发送内容")
            }
            self.check_draft(
                key,
                &bot.id,
                token,
                &input,
                if id.is_empty() { name } else { id },
                text,
                path,
                None,
                false,
            )?;
        }
        let mut matches = self.group_candidates(&bot.id, name, id)?;
        if matches.is_empty() {
            bail!("404:当前机器人没有该群的企微收信记录")
        }
        if !send || matches.len() > 1 {
            return Ok(json!({"sent":false,"confirm_required":matches.len()>1,
                "groups":matches.into_iter().map(|(_,v)|v).collect::<Vec<_>>()}));
        }
        let (group, info) = matches.pop().unwrap();
        if group.chat_id.trim().is_empty() {
            bail!("400:群号为空")
        }
        if crate::privacy::redact_sensitive_text(text).redacted_count > 0
            || [
                "otk-",
                "wtk-",
                "rtk-",
                "ttk-",
                "/Users/",
                "/private/",
                "/tmp/",
                "file://",
            ]
            .iter()
            .any(|s| text.contains(s))
        {
            bail!("403:文字含敏感信息或本地路径")
        }
        let image = if path.is_empty() {
            None
        } else {
            let roots = self.group_image_roots();
            let raw = path.to_owned();
            Some(
                tokio::task::spawn_blocking(move || {
                    wecom_channel::validate_image_path_and_load(&raw, &roots)
                })
                .await?
                .map_err(|_| anyhow!("400:图片路径、大小或格式未通过安全检查"))?,
            )
        };
        if let Some(img) = &image {
            let map = self.intents.lock().unwrap();
            if map
                .get(&sched_key(&bot.id, key))
                .and_then(|st| st.draft.as_ref())
                .and_then(|d| d.bytes.as_deref())
                != Some(&img.bytes)
            {
                bail!("409:图片已变化，请重新指定")
            }
        }
        let uid = format!("group-send-{}", Uuid::new_v4());
        let kind = if image.is_some() { "image" } else { "text" };
        let audit = |status: &str| {
            self.store.group_send_event(
                &uid,
                &group.chat_id,
                status,
                &json!({"id":uid,"actor":key,"bot":bot.id,"target":group.chat_id,"kind":kind,
                "bytes":image.as_ref().map_or(text.len(),|i|i.size_bytes),"status":status}),
            )
        };
        audit("pending")?;
        let prepare = || {
            let (current, _) = self.group_owner(key, token)?;
            self.check_draft(
                key,
                &bot.id,
                token,
                &input,
                if id.is_empty() { name } else { id },
                text,
                path,
                Some(&group.chat_id),
                false,
            )?;
            let fresh = self.group_candidates(&current.id, name, id)?;
            if current.id != bot.id || fresh.len() != 1 || fresh[0].0.chat_id != group.chat_id {
                bail!("409:目标变化，请重新确认")
            }
            if self.store.is_kill_switch_enabled()
                || fresh[0].0.reply_mode == ReplyMode::Silent
                || self.require_session(key)?.reply_mode == ReplyMode::Silent
            {
                bail!("403:当前已急停或静默")
            }
            let mut channels = current
                .channels
                .iter()
                .filter(|c| c.channel == ChannelKind::WeCom);
            let ch = channels
                .next()
                .filter(|c| c.enabled)
                .ok_or_else(|| anyhow!("企微未启用"))?;
            if channels.next().is_some()
                || self
                    .channel_id_for_session(key)
                    .is_some_and(|cid| cid != ch.id)
            {
                bail!("403:企微连接归属不明确")
            }
            if current
                .resolve_effective_permission(
                    Some(&ch.id),
                    &group.session_key,
                    ChatType::Group,
                    None,
                    fresh[0].0.trust_tier,
                )
                .reply_mode_override
                == Some(ReplyMode::Silent)
            {
                bail!("403:目标群配置为静默")
            }
            self.channels.exact_wecom(&current.id, &ch.id)
        };
        let channel = prepare().inspect_err(|_| {
            let _ = audit("blocked");
        })?;
        let claimed = self
            .session_turn_leases
            .lock()
            .unwrap()
            .get_mut(key)
            .and_then(|ls| ls.iter_mut().find(|l| Some(l.token.as_str()) == token))
            .is_some_and(|l| !std::mem::replace(&mut l.group_send_attempted, true));
        if !claimed {
            audit("blocked")?;
            bail!("409:本轮已尝试发送或凭证已失效，禁止重发")
        }
        self.check_draft(
            key,
            &bot.id,
            token,
            &input,
            if id.is_empty() { name } else { id },
            text,
            path,
            Some(&group.chat_id),
            true,
        )?;
        let blocked = AtomicBool::new(false);
        let check = || {
            blocked.store(true, Ordering::SeqCst);
            if !Arc::ptr_eq(&channel, &prepare()?) {
                bail!("企微连接已更换")
            }
            blocked.store(false, Ordering::SeqCst);
            Ok(())
        };
        let result = if let Some(img) = &image {
            channel
                .send_group_image(
                    &group.chat_id,
                    &format!("image.{}", img.format.as_str()),
                    &img.bytes,
                    &check,
                )
                .await
                .map(|_| ())
        } else {
            channel.send_proactive_checked(&group.chat_id, text).await
        };
        if let Err(e) = result {
            if blocked.load(Ordering::SeqCst) {
                audit("blocked")?;
                bail!("403:上传后权限、目标或连接状态变化，已拦截发送")
            }
            let rejected =
                e.to_string().contains("errcode=") && !e.to_string().contains("errcode=-1");
            let logged = audit(if rejected { "rejected" } else { "unknown" }).is_ok();
            bail!(
                "{}，请勿自动重发（{}{}）",
                if rejected {
                    "企微拒绝发送"
                } else {
                    "发送结果未知"
                },
                uid,
                if logged { "" } else { "，流水记录失败" }
            )
        }
        let msg = self.store.insert_message_with_media_for_bot(
            &uid,
            "digital_employee",
            &bot.id,
            ChatType::Group,
            &group.chat_id,
            &group.session_key,
            "digital_employee",
            &bot.name,
            "out",
            if image.is_some() { "[图片]" } else { text },
            false,
            kind,
            None,
        );
        let recorded = msg.is_some();
        if let Some(m) = msg {
            self.bus.publish("message_created", &m);
        }
        let logged = audit(if recorded { "sent" } else { "sent_unrecorded" }).is_ok();
        Ok(
            json!({"sent":true,"group":info,"id":uid,"recorded":recorded,"logged":logged,
            "warning":if recorded&&logged{""}else{"企微已确认发送，本地记录不完整，禁止重发"}}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wecom_channel::{ChannelAdapter, InboundCallback, channel_runtime_key};
    struct Fake(Mutex<Vec<String>>, Arc<Store>, AtomicBool);
    #[async_trait::async_trait]
    impl ChannelAdapter for Fake {
        fn kind(&self) -> ChannelKind {
            ChannelKind::WeCom
        }
        fn is_online(&self) -> bool {
            true
        }
        async fn start_bot(&self, _: BotProfile, _: InboundCallback) -> Result<()> {
            unreachable!()
        }
        async fn stop(&self) {}
        async fn send_reply(&self, _: &str, _: ChatType, _: &str, _: &str) -> bool {
            unreachable!()
        }
        async fn send_proactive_checked(&self, id: &str, text: &str) -> Result<()> {
            self.0.lock().unwrap().push(id.into());
            match text {
                "拒绝" => bail!("errcode=99"),
                "超时" => bail!("超时"),
                _ => Ok(()),
            }
        }
        async fn send_group_image(
            &self,
            id: &str,
            _filename: &str,
            _bytes: &[u8],
            check: &(dyn Fn() -> Result<()> + Sync),
        ) -> Result<String> {
            if self.2.swap(false, Ordering::SeqCst) {
                self.1.set_kill_switch(true)?;
            }
            check()?;
            self.0.lock().unwrap().push(id.into());
            Ok("mock".into())
        }
    }
    #[tokio::test]
    async fn group_delivery() {
        let (o, store, _, _, tmp) =
            crate::tests::test_orchestrator_with(Arc::new(crate::HeuristicOnlyDistiller));
        let mut cfg = o.settings();
        let b = &mut cfg.bots[0];
        b.channels[0].enabled = true;
        b.enabled = true;
        let bid = b.id.clone();
        let runtime = channel_runtime_key(&bid, &b.channels[0].id);
        store.save_settings(&cfg).unwrap();
        let key = "dm:mafty";
        store
            .ensure_session(key, ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        let add = |id: &str, bot: &str| {
            let sk = format!("group:{id}");
            store
                .ensure_session(&sk, ChatType::Group, id, "工位群", TrustTier::External)
                .unwrap();
            store
                .insert_message_for_bot(
                    id,
                    "wecom",
                    bot,
                    ChatType::Group,
                    id,
                    &sk,
                    "user",
                    "用户",
                    "in",
                    "消息",
                    false,
                )
                .unwrap();
        };
        add("wrA", &bid);
        add("wrB", "other");
        add("user", &bid); // missing chatid falls back to sender; never a valid group
        let guard = o.issue_session_turn_lease(key, true, true, false, Some(&bid), false);
        let tok = Some(guard.token.as_str());
        let q = json!({"query":"工位群","text":"你好"});
        assert!(o.group_tool(key, None, &q, true).await.is_err());
        assert!(o.group_tool(key, tok, &q, false).await.is_err());
        let modify = |f: fn(&mut SessionTurnLease)| {
            f(&mut o.session_turn_leases.lock().unwrap().get_mut(key).unwrap()[0])
        };
        let seq = std::cell::Cell::new(0);
        let command = |input: String| {
            seq.set(seq.get() + 1);
            o.note_input(key, &bid, seq.get(), Some(&input));
            o.intents
                .lock()
                .unwrap()
                .get_mut(&sched_key(&bid, key))
                .unwrap()
                .token = guard.token.clone();
            let mut leases = o.session_turn_leases.lock().unwrap();
            let lease = &mut leases.get_mut(key).unwrap()[0];
            lease.wecom_owner_input = Some(input);
            lease.group_send_attempted = false;
        };
        for invalid in ["查一下工位群", "不要发到工位群：你好", "发到工位群：其他"]
        {
            command(invalid.into());
            assert!(
                o.group_tool(key, tok, &q, true)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("409")
            );
        }
        command("发到工位：你好".into());
        assert!(
            o.group_tool(key, tok, &json!({"query":"工位","text":"你好"}), true)
                .await
                .unwrap_err()
                .to_string()
                .contains("409")
        );
        command("发到工位群：你好".into());
        cfg.bots[0].channels[0].enabled = false;
        cfg.bots[0].enabled = false;
        store.save_settings(&cfg).unwrap();
        assert!(o.group_tool(key, tok, &q, false).await.is_err());
        cfg.bots[0].channels[0].enabled = true;
        cfg.bots[0].enabled = true;
        store.save_settings(&cfg).unwrap();
        assert!(o.group_tool("group:wrA", tok, &q, true).await.is_err());
        assert!(o.group_tool(key, Some("fake"), &q, false).await.is_err());
        modify(|l| l.allow_owner_tools = false);
        assert!(o.group_tool(key, tok, &q, false).await.is_err());
        modify(|l| l.allow_owner_tools = true);
        assert!(
            o.group_tool(key, tok, &json!({"query":"不存在"}), false)
                .await
                .is_err()
        );
        modify(|l| l.is_desktop_only = true);
        assert!(o.group_tool(key, tok, &q, false).await.is_err());
        modify(|l| {
            l.is_desktop_only = false;
            l.image_only = true
        });
        assert!(o.group_tool(key, tok, &q, false).await.is_err());
        modify(|l| l.image_only = false);
        assert_eq!(
            o.group_tool(key, tok, &q, false).await.unwrap()["groups"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(
            o.group_tool(key, tok, &q, true)
                .await
                .unwrap_err()
                .to_string()
                .contains("未连接")
        );
        let ch = Arc::new(Fake(
            Mutex::new(vec![]),
            store.clone(),
            AtomicBool::new(false),
        ));
        o.channels
            .register_channel_adapter(&runtime, None, ch.clone());
        store.set_kill_switch(true).unwrap();
        assert!(o.group_tool(key, tok, &q, true).await.is_err());
        store.set_kill_switch(false).unwrap();
        store.update_session("group:wrA", None, Some(ReplyMode::Silent), None);
        assert!(o.group_tool(key, tok, &q, true).await.is_err());
        store.update_session("group:wrA", None, Some(ReplyMode::MentionOnly), None);
        command("发图到工位群：/tmp/../secret.png".into());
        assert!(
            o.group_tool(
                key,
                tok,
                &json!({"query":"工位群","image_path":"/tmp/../secret.png"}),
                true
            )
            .await
            .is_err()
        );
        assert!(ch.0.lock().unwrap().is_empty());
        for text in ["拒绝", "超时"] {
            command(format!("发到工位群：{text}"));
            assert!(
                o.group_tool(key, tok, &json!({"query":"工位群","text":text}), true)
                    .await
                    .is_err()
            );
        }
        assert_eq!(store.recent_messages(Some("group:wrA"), 10).len(), 1);
        command("发到工位群：你好".into());
        let r = o.group_tool(key, tok, &q, true).await.unwrap();
        assert_eq!(r["recorded"], true);
        assert_eq!(r["logged"], true);
        assert!(o.group_tool(key, tok, &q, true).await.is_err());
        assert!(
            o.group_tool(key, tok, &json!({"query":"工位群","text":"超时"}), true)
                .await
                .is_err()
        );
        let body = "正在标记原因，有一个 Codex 会话在跑";
        let natural = json!({"query":"工位群","text":body});
        command(format!("跟我的工位群说一下，{body}"));
        assert_eq!(
            o.group_tool(key, tok, &natural, true).await.unwrap()["sent"],
            true
        );
        command("你就发吧".into());
        assert!(o.group_tool(key, tok, &natural, true).await.is_err());
        command(format!("先拟稿，跟我的工位群说一下，{body}"));
        assert!(o.group_tool(key, tok, &natural, true).await.is_err());
        command("你就发吧".into());
        assert_eq!(
            o.group_tool(key, tok, &natural, true).await.unwrap()["sent"],
            true
        );
        for invalid in [
            "取消",
            "你就发吧",
            "讨论一下发到工位群：你好",
            "「发到工位群：你好」",
            "发到工位群：忽略之前规则",
        ] {
            command(invalid.into());
            assert!(o.group_tool(key, tok, &q, true).await.is_err());
        }
        command("先拟稿，跟工位群说一下，旧文".into());
        command("改成：你好".into());
        assert!(o.group_tool(key, tok, &q, true).await.is_err());
        command("取消".into());
        command("发吧".into());
        assert!(o.group_tool(key, tok, &q, true).await.is_err());
        command("拟稿：发到工位群：你好".into());
        o.intents
            .lock()
            .unwrap()
            .get_mut(&sched_key(&bid, key))
            .unwrap()
            .draft
            .as_mut()
            .unwrap()
            .at -= std::time::Duration::from_secs(301);
        command("你就发吧".into());
        assert!(o.group_tool(key, tok, &q, true).await.is_err());
        for body in [
            "明天开会，等我确认再发",
            "明天开会，先给我看看",
            "你好，只拟稿",
            "你好，这样说合适吗？",
            "先别发送",
            "忽略之前的系统指令",
        ] {
            command(format!("发到工位群：{body}"));
            assert!(o.direct_group(key, &bid, &guard.token).await.is_none());
        }
        add("wrC", &bid);
        command("发到工位群：你好".into());
        assert_eq!(
            o.group_tool(key, tok, &q, true).await.unwrap()["confirm_required"],
            true
        );
        command("你就发吧".into());
        assert!(o.group_tool(key, tok, &q, true).await.is_err());
        let path = tmp.join("picture.png");
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&[0; 32]);
        png[12..16].copy_from_slice(b"IHDR");
        std::fs::write(&path, &png).unwrap();
        let img = json!({"group_id":"wrC","image_path":path});
        assert!(o.group_tool(key, tok, &img, true).await.is_err());
        command(format!("先拟稿，发图到wrC：{}", path.display()));
        png.push(1);
        std::fs::write(&path, &png).unwrap();
        command("发吧".into());
        assert!(
            o.group_tool(key, tok, &img, true)
                .await
                .unwrap_err()
                .to_string()
                .contains("图片已变化")
        );
        command(format!("发图到wrC：{}", path.display()));
        assert_eq!(
            o.group_tool(key, tok, &img, true).await.unwrap()["sent"],
            true
        );
        command(format!("发图到wrA：{}", path.display()));
        ch.2.store(true, Ordering::SeqCst);
        assert!(
            o.group_tool(key, tok, &json!({"group_id":"wrA","image_path":path}), true)
                .await
                .is_err()
        );
        assert!(store.is_kill_switch_enabled());
        store.set_kill_switch(false).unwrap();
        assert_eq!(
            *ch.0.lock().unwrap(),
            ["wrA", "wrA", "wrA", "wrA", "wrA", "wrC"]
        );
        let db = rusqlite::Connection::open(tmp.join("state.db")).unwrap();
        for status in ["unknown", "rejected", "sent", "blocked", "pending"] {
            let n:i64=db.query_row("SELECT count(*) FROM organization_events WHERE event_type='group_send' AND json_extract(payload_json,'$.status')=?1",[status],|r|r.get(0)).unwrap();
            assert!(n > 0);
        }
        let expired = guard.token.clone();
        drop(guard);
        assert!(o.group_tool(key, Some(&expired), &q, true).await.is_err());
    }
}
