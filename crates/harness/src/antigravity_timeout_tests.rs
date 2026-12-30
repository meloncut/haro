// Regression fixtures contain protocol data only, never real conversation content.
fn timeout_request(root: &Path) -> TurnRequest {
    TurnRequest {
        execution_mode: None,
        existing_session_id: None,
        title: "timeout regression".into(),
        prompt: "test".into(),
        new_session_prompt: None,
        role: TurnRole::Worker,
        workspace_path: root.to_path_buf(),
        model: None,
        reasoning_effort: None,
        project_id: None,
        default_project: None,
        tags: vec![],
        readonly_sandbox: false,
        turn_token: None,
        hard_timeout_sec: Some(8),
        idle_timeout_sec: Some(1),
    }
}

fn timeout_ls(cid: &str, run_state: &str) -> MockLsState {
    let state = MockLsState::default();
    *state.create_conv_id.lock().unwrap() = cid.into();
    *state.get_conv_status.lock().unwrap() = (
        StatusCode::OK,
        json!({"conversation": {"id":cid, "state":{"runState":run_state}}}),
    );
    *state.trajectory_steps.lock().unwrap() = json!({"steps":[]});
    *state.trajectories.lock().unwrap() = json!({
        "trajectorySummaries": {cid: {"status":"CASCADE_RUN_STATUS_IDLE"}}
    });
    state
}

#[tokio::test]
async fn timeout_regression_busy_root_hint_still_checks_child_heartbeats() {
    let root = make_temp_dir("timeout-child-heartbeat");
    let cid = "timeout-child-root";
    let state = timeout_ls(cid, "RUN_STATE_IDLE");
    *state.get_conv_status.lock().unwrap() = (StatusCode::OK, json!({
        "state":{"runState":"RUN_STATE_IDLE"}, "notFullyIdle":true
    }));
    *state.trajectories.lock().unwrap() = json!({"trajectorySummaries": {
        cid: {"status":"CASCADE_RUN_STATUS_IDLE", "notFullyIdle":true},
        "child": {"status":"CASCADE_RUN_STATUS_RUNNING", "stepCount":5,
            "trajectoryMetadata":{"parentConversationId":cid}}
    }});
    let (addr, server) = spawn_mock_ls(state).await;
    let harness = AntigravityHarness::with_test_config(root.clone(), None, Some((addr,"test".into())), None, None);
    let mut signature = String::new();
    for _ in 0..2 {
        let mut fresh = true;
        let (idle, heartbeat, root_idle, cancelled) = harness.check_ls_tree_idle(
            cid, -1, &mut signature, Duration::ZERO, &mut fresh, &TurnHooks::default()
        ).await;
        assert!(!idle && heartbeat && root_idle && !cancelled);
    }
    server.abort();
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn timeout_regression_unknown_state_cannot_keepalive_and_live_tree_cannot_return_partial() {
    async fn check(running: bool) {
        let root = make_temp_dir(if running { "timeout-live-hard" } else { "timeout-offline-idle" });
        let cid = "timeout-negative";
        let state = timeout_ls(cid, if running { "RUN_STATE_RUNNING" } else { "UNKNOWN" });
        if running {
            write_transcript_lines(&root, cid, &[
                json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","content":"An intermediate summary."})
            ]);
        } else {
            *state.get_conv_status.lock().unwrap() = (StatusCode::SERVICE_UNAVAILABLE, json!({}));
        }
        let (addr, server) = spawn_mock_ls(state.clone()).await;
        let harness = AntigravityHarness::with_test_config(root.clone(), None, Some((addr,"test".into())), None, None);
        let mut req = timeout_request(&root);
        req.hard_timeout_sec = if running { Some(1) } else { None };
        let result = tokio::time::timeout(Duration::from_secs(17), harness.run_turn(req, TurnHooks::default())).await.unwrap();
        server.abort();
        let error = result.unwrap_err();
        assert!(error.is::<ReplyTimeout>());
        assert!(error.to_string().contains(if running { "最大运行上限" } else { "静默超时" }));
        assert!(state.calls.lock().unwrap().iter().any(|(m,_)| m == "CancelCascadeInvocation"));
        let _ = std::fs::remove_dir_all(root);
    }
    tokio::join!(check(true), check(false));
}

#[test]
fn timeout_regression_same_step_new_output_counts_but_identical_polls_do_not() {
    let root = make_temp_dir("timeout-same-step");
    let path = root.join("transcript.jsonl");
    std::fs::write(&path, "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"status\":\"RUNNING\",\"content\":\"a\"}\n").unwrap();
    let mut tracker = TranscriptTailTracker::new(-1);
    let first = tracker.poll_path(&path, "test", false);
    let repeated = tracker.poll_path(&path, "test", false);
    assert_eq!(first.latest_record_signature, repeated.latest_record_signature);
    use std::io::Write;
    writeln!(std::fs::OpenOptions::new().append(true).open(&path).unwrap(), "{{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"content\":\"answer\"}}").unwrap();
    let updated = tracker.poll_path(&path, "test", false);
    assert_eq!(updated.max_step, first.max_step);
    assert_ne!(updated.latest_record_signature, first.latest_record_signature);
    assert_eq!(updated.latest_reply.as_deref(), Some("answer"));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn timeout_regression_stale_background_marker_does_not_lose_final_reply() {
    let root = make_temp_dir("timeout-stale-background");
    let cid = "timeout-stale";
    write_transcript_lines(&root, cid, &[
        json!({"step_index":85,"type":"GENERIC","content":
            "Tool is running as a background task with task id: task-85"}),
        json!({"step_index":161,"type":"PLANNER_RESPONSE","status":"DONE","content":"Completed and verified."}),
    ]);
    let state = timeout_ls(cid, "RUN_STATE_IDLE");
    *state.fully_idle_queue.lock().unwrap() = vec![(StatusCode::NOT_IMPLEMENTED, json!({}))];
    let (addr, server) = spawn_mock_ls(state.clone()).await;
    let harness = AntigravityHarness::with_test_config(root.clone(), None, Some((addr,"test".into())), None, None);
    let result = harness.run_turn(timeout_request(&root), TurnHooks::default()).await;
    server.abort();
    assert_eq!(result.unwrap().reply_text, "Completed and verified.");
    assert!(!state.calls.lock().unwrap().iter().any(|(m,_)| m=="CancelCascadeInvocation"));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn timeout_regression_running_heartbeat_survives_without_transcript_steps() {
    let root = make_temp_dir("timeout-running");
    let cid = "timeout-running";
    let state = timeout_ls(cid, "RUN_STATE_RUNNING");
    let (addr, server) = spawn_mock_ls(state.clone()).await;
    let harness = AntigravityHarness::with_test_config(root.clone(), None, Some((addr,"test".into())), None, None);
    let writer_root = root.clone();
    let writer_state = state.clone();
    let writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(2200)).await;
        write_transcript_lines(&writer_root, cid, &[
            json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","content":"Finished after long tool."}),
        ]);
        *writer_state.get_conv_status.lock().unwrap() = (
            StatusCode::OK, json!({"state":{"runState":"RUN_STATE_IDLE"}}),
        );
    });
    let result = harness.run_turn(timeout_request(&root), TurnHooks::default()).await;
    writer.await.unwrap();
    server.abort();
    assert_eq!(result.unwrap().reply_text, "Finished after long tool.");
    assert!(!state.calls.lock().unwrap().iter().any(|(m,_)| m=="CancelCascadeInvocation"));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn timeout_regression_final_reply_arriving_after_hard_boundary_is_recovered() {
    let root = make_temp_dir("timeout-grace");
    let cid = "timeout-grace";
    let state = timeout_ls(cid, "RUN_STATE_IDLE");
    let (addr, server) = spawn_mock_ls(state.clone()).await;
    let harness = AntigravityHarness::with_test_config(root.clone(), None, Some((addr,"test".into())), None, None);
    let writer_root = root.clone();
    let writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1300)).await;
        write_transcript_lines(&writer_root, cid, &[
            json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","content":"Final result flushed."}),
        ]);
    });
    let mut req = timeout_request(&root);
    req.hard_timeout_sec = Some(1);
    req.idle_timeout_sec = None;
    let result = harness.run_turn(req, TurnHooks::default()).await;
    writer.await.unwrap();
    server.abort();
    assert_eq!(result.unwrap().reply_text, "Final result flushed.");
    assert!(!state.calls.lock().unwrap().iter().any(|(m,_)| m=="CancelCascadeInvocation"));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn timeout_regression_orphan_command_cleanup_preserves_completed_worker_result() {
    let root = make_temp_dir("timeout-orphan");
    let cid = "timeout-orphan";
    write_transcript_lines(&root, cid, &[
        json!({"step_index":85,"type":"GENERIC","content":
            "Tool is running as a background task with task id: task-85"}),
        json!({"step_index":161,"type":"PLANNER_RESPONSE","status":"DONE","content":"Verified final result."}),
    ]);
    let state = timeout_ls(cid, "RUN_STATE_IDLE");
    *state.get_conv_status.lock().unwrap() = (StatusCode::OK, json!({
        "state":{"runState":"RUN_STATE_IDLE"}, "notFullyIdle":true
    }));
    *state.trajectories.lock().unwrap() = json!({"trajectorySummaries": {
        cid: {"status":"CASCADE_RUN_STATUS_IDLE", "notFullyIdle":true}
    }});
    let (addr, server) = spawn_mock_ls(state.clone()).await;
    let harness = AntigravityHarness::with_test_config(root.clone(), None, Some((addr,"test".into())), None, None);
    let mut req = timeout_request(&root);
    req.hard_timeout_sec = Some(30);
    let result = tokio::time::timeout(Duration::from_secs(17), harness.run_turn(req, TurnHooks::default())).await;
    server.abort();
    assert_eq!(result.unwrap().unwrap().reply_text, "Verified final result.");
    assert!(state.calls.lock().unwrap().iter().any(|(m,_)| m=="CancelCascadeInvocation"));
    let _ = std::fs::remove_dir_all(root);
}
