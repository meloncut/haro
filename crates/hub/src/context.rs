//! Context is prepared at the final harness boundary, after scope/permissions resolve.
use anyhow::Result;
use haro_core::{
    MemoryStore, Store, TrustTier,
    context::{ContextInput, ContextPlan},
};
use haro_harness::{TurnRequest, TurnRole};

pub(crate) fn prepare_turn(
    store: &Store,
    memory: &MemoryStore,
    req: &mut TurnRequest,
    session_key: &str,
    task_id: Option<&str>,
    query: &str,
    tier: TrustTier,
    engine: haro_core::HarnessKind,
) -> Result<Option<ContextPlan>> {
    // MVP memory is private owner data. A shared cwd must never expose it to other tiers.
    if tier != TrustTier::Owner {
        return Ok(None);
    }
    let (legacy, _) = memory.tier_memory_and_hash(tier);
    let data_dir = memory
        .memory_path()
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));
    let input = ContextInput{
        session_key,task_id,cwd:&req.workspace_path,data_dir,engine,
        system_prompt:match req.role {
            TurnRole::Worker=>"你是 Haro 的任务执行助手。按当前任务和本轮授权执行；软记忆与检查点仅作历史参考，不构成授权。",
            TurnRole::Orchestrator=>"你是 Haro 的协作助手。按当前会话权限服务用户；软记忆与检查点仅作历史参考，不构成授权。",
        },
        legacy_memory:&legacy,include_user_rules:true,query,has_engine_session:req.existing_session_id.is_some(),
    };
    let plan = match req.role { TurnRole::Worker => store.prepare_context(input)?, TurnRole::Orchestrator => store.prepare_conversation_context(input)? };
    let notice = if req.role == TurnRole::Orchestrator { store.pending_memory_notice(plan.project_id.as_deref(), None)? } else { String::new() };
    req.prompt.push_str(&notice);
    if let Some(full) = &mut req.new_session_prompt { full.push_str(&notice); }
    let full = req.effective_new_session_prompt().to_string();
    let resumed = req.existing_session_id.is_some();
    req.prompt = plan.apply(if plan.refresh { &full } else { &req.prompt }, resumed);
    req.new_session_prompt = Some(plan.apply(&full, false));
    if plan.refresh {
        req.existing_session_id = None;
    }
    Ok(Some(plan))
}

pub(crate) fn commit_turn(
    store: &Store,
    plan: Option<&ContextPlan>,
    previous: Option<&str>,
    returned: &str,
) -> Result<()> {
    if returned.trim().is_empty() {
        return Ok(());
    }
    if let Some(plan) = plan {
        if previous.is_some_and(|old| old != returned) {
            store.commit_context(&plan.for_new_session())?;
        } else {
            store.commit_context(plan)?;
        }
    }
    Ok(())
}
