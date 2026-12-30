(function (root) {
  'use strict';
  const reasons = {
    selected: '本轮注入', below_threshold: '相关度不足', already_injected: '本会话已注入',
    token_budget: '超过记忆预算', item_limit: '达到 8 条上限', needs_trust: '等待信任确认',
    oversized: '文件超限，Haro 已跳过注入（USER_RULES.md 上限 2048 字节，AGENTS.md 上限 65536 字节；引擎仍可能原生读取）',
    trusted_body_injected: '已信任，正文由 Haro 注入', frozen_prefix_reused: '已信任，沿用冻结前缀', native_read_audited_no_body_injected: '已核验，由引擎原生读取'
  };
  function selection(items) {
    const selected = new Set();
    return {
      selected,
      toggle(id, checked) { if (!items.some(i => i.id === id && i.status === 'candidate')) return; if (checked) selected.add(id); else selected.delete(id); },
      reviews(accept) { return items.filter(i => selected.has(i.id)).map(i => reviewPayload(i, items, accept)); }
    };
  }
  function reviewPayload(item, all, accept) {
    const old = all.find(i => i.id === item.supersedes_id);
    return { id: item.id, expected_rev: item.rev, accept, supersedes_rev: old ? old.rev : null };
  }
  function parseLedger(row) {
    let decisions = {}; try { decisions = JSON.parse(row.decisions_json); } catch (_) { decisions = { error: '账本记录无法解析' }; }
    return { ...row, decisions, memories: Array.isArray(decisions.memories) ? decisions.memories : [], rules: Array.isArray(decisions.rules) ? decisions.rules : [] };
  }
  const api = { selection, reviewPayload, parseLedger, reasons };
  if (typeof module !== 'undefined') module.exports = api;
  root.HaroMemoryContext = api;
  if (!root.document) return;
  const document = root.document;
  let base = '', token = '', project = '', allItems = [], sources = [], chosen = selection([]), generation = 0;
  const el = id => document.getElementById(id);
  function node(tag, text, cls) { const n = document.createElement(tag); if (text !== undefined) n.textContent = String(text); if (cls) n.className = cls; return n; }
  function status(message) { el('context-status').textContent = message; }
  async function call(path, body) {
    const res = await fetch(base + path, { method: body === undefined ? 'GET' : 'POST', headers: { 'x-haro-token': token, 'Content-Type': 'application/json' }, ...(body === undefined ? {} : { body: JSON.stringify(body) }) });
    const result = await res.json();
    if (!res.ok || result.status_code !== 0) throw new Error(result.status_msg || '操作失败，请刷新重试');
    return result.data;
  }
  function action(label, fn) {
    const b = node('button', label, 'btn btn-sm'); b.type = 'button';
    b.addEventListener('click', async () => { b.disabled = true; try { await fn(); } catch (e) { status(e.message); } finally { b.disabled = false; } }); return b;
  }
  function detail(label, text) { const d = node('details'); d.append(node('summary', label), node('pre', text, 'context-original')); return d; }
  async function refreshProjects() {
    if (!token) { status('请在 Haro 桌面应用内审阅项目记忆。'); return; }
    const data = await call('/api/context/projects');
    const select = el('context-project'); const previous = project || select.value; select.replaceChildren();
    select.append(new Option('选择项目', ''));
    for (const p of data.projects) select.append(new Option(p.name, p.id));
    select.value = data.projects.some(p => p.id === previous) ? previous : '';
    project = select.value;
    await refreshMemories(); await refreshLedger();
  }
  async function refreshMemories() {
    const gen = ++generation; chosen = selection([]); updateSelection();
    const list = el('context-candidates'); list.replaceChildren();
    if (!project) { list.append(node('p', '打开项目目录即可自动归属，也可以选择已有项目。')); return; }
    const data = await call('/api/context/memories?project_id=' + encodeURIComponent(project));
    if (gen !== generation) return;
    allItems = data.items; sources = data.sources; chosen = selection(allItems); updateSelection();
    const visible = allItems.filter(i => i.status === el('context-memory-state').value);
    if (!visible.length) list.append(node('p', '当前没有这类记忆。'));
    for (const item of visible) {
      const card = node('article', undefined, 'context-card');
      const heading = node('div', undefined, 'context-toolbar');
      if (item.status === 'candidate') {
        const label = node('label', undefined, 'context-select'); const box = node('input'); box.type = 'checkbox'; box.checked = false;
        box.addEventListener('change', () => { chosen.toggle(item.id, box.checked); updateSelection(); });
        label.append(box, node('span', '选择这条')); heading.append(label);
      }
      heading.append(node('strong', ({fact:'事实',decision:'决策',contract:'约定',pref:'偏好'})[item.kind] || item.kind));
      card.append(heading);
      const source = sources.find(t => t.task_id === item.source_task_id);
      card.append(node('p', source ? '来源：#' + source.short_id + ' · ' + source.title : item.source_task_id ? '来源任务：' + item.source_task_id : '来源：桌面手动提案（未绑定任务）', 'context-meta'));
      card.append(node('pre', item.body, 'context-original'));
      if (item.evidence_hash) card.append(node('p', '证据哈希：' + item.evidence_hash, 'context-meta'));
      const old = allItems.find(i => i.id === item.supersedes_id);
      if (item.supersedes_id) card.append(detail('采纳后将替代的原记忆', old ? old.body : '原记录不可用，请刷新后审阅。'));
      if (item.status === 'candidate') {
        const buttons = node('div', undefined, 'context-toolbar');
        buttons.append(action('采纳', () => decide(item, true)), action('丢弃', () => decide(item, false))); card.append(buttons);
      }
      list.append(card);
    }
    status('原文中的敏感值已在入库前脱敏。所有候选默认不选中。');
  }
  function updateSelection() { el('context-accept-selected').disabled = !chosen.selected.size; el('context-reject-selected').disabled = !chosen.selected.size; el('context-selected-count').textContent = '已选 ' + chosen.selected.size + ' 条'; }
  async function decide(item, accept) {
    await call('/api/context/review', reviewPayload(item, allItems, accept)); await refreshMemories(); status(accept ? '已采纳，下次相关查询可召回。' : '已丢弃。');
  }
  async function decideSelected(accept) {
    const payloads = chosen.reviews(accept);
    try { for (const p of payloads) await call('/api/context/review', p); }
    finally { await refreshMemories(); }
    status('已处理 ' + payloads.length + ' 条已选候选。');
  }
  async function inspectRules() {
    const cwd = el('context-cwd').value.trim(); if (!cwd) throw new Error('先填写项目目录');
    const data = await call('/api/context/rules?cwd=' + encodeURIComponent(cwd));
    const list = el('context-rules'); list.replaceChildren();
    list.parentElement.open = true;
    list.append(node('p', data.notice, 'context-meta'));
    if (!data.rules.length) list.append(node('p', '当前目录没有规则文件；未创建 USER_RULES.md 时沿用原有长期记忆。'));
    for (const rule of data.rules) {
      const card = node('article', undefined, 'context-card');
      card.append(node('strong', rule.state === 'oversized' ? reasons.oversized : rule.trusted ? '已信任' : '待确认 · 新文件或内容变化'), node('p', rule.path, 'context-meta'), node('p', rule.sha256, 'context-meta'));
      // Original text is visible before confirmation; never render it as HTML or Markdown.
      card.append(node('pre', rule.body, 'context-original'));
      if (rule.state !== 'oversized') card.append(action(rule.trusted ? '撤销信任' : '信任当前原文', async () => {
        await call(rule.trusted ? '/api/context/revoke' : '/api/context/trust', rule.trusted ? {path:rule.path} : {cwd,path:rule.path,sha256:rule.sha256}); await inspectRules();
      })); list.append(card);
    }
  }
  async function refreshLedger() {
    if (!token) return;
    const params = new URLSearchParams({limit:'30'});
    const session = el('context-session-filter').value.trim(); const task = el('context-task-filter').value.trim();
    if (session) params.set('session_key',session); if (task) params.set('task_id',task);
    const data = await call('/api/context/ledger?' + params);
    const list = el('context-ledger'); list.replaceChildren();
    if (!data.items.length) list.append(node('p', '还没有完成的上下文记录。执行失败的轮次不会消耗记忆去重状态。'));
    for (const raw of data.items) {
      const row = parseLedger(raw); const card = node('article', undefined, 'context-card');
      card.append(node('strong', '第 ' + row.turn_seq + ' 轮 · ' + new Date(row.created_at).toLocaleString()));
      card.append(node('p', row.session_key + (row.task_id ? ' · ' + row.task_id : ''), 'context-meta'));
      card.append(node('p', '规则哈希：' + row.rules_hash, 'context-meta'));
      card.append(node('p', '上下文预算计数 ' + row.total_tokens + ' · 软记忆 ' + (row.decisions.soft_memory_tokens || 0) + ' / ' + (row.decisions.soft_memory_budget || 1200) + (row.decisions.refresh ? ' · 已重建上下文' : ''), 'context-meta'));
      for (const r of row.rules) card.append(node('p', (reasons[r.reason] || r.reason) + ' · ' + r.path, 'context-meta'));
      for (const m of row.memories) {
        const snapshot = (row.decisions.memory_items || []).find(i => i.id === m.id);
        card.append(detail((reasons[m.reason] || m.reason) + ' · 分数 ' + Number(m.score).toFixed(2) + ' · ' + m.id, snapshot ? snapshot.body : '本条未注入正文；历史账本仅保留排除原因与修订号 ' + m.rev));
      }
      if (row.decisions.error) card.append(node('p',row.decisions.error));
      list.append(card);
    }
  }
  let taskRevision = null;
  async function loadCheckpoint() {
    const id=el('context-checkpoint-task').value.trim(); if (!id) throw new Error('填写任务完整编号');
    const data=await call('/api/context/checkpoint?task_id='+encodeURIComponent(id));
    taskRevision={id,rev:data.rev};el('context-checkpoint-body').value=JSON.stringify(JSON.parse(data.checkpoint_json),null,2);
    el('context-execution-mode').value=data.execution_mode || ''; status('已读取任务检查点；历史状态不代表当前授权。');
  }
  function requireTaskRevision() {if (!taskRevision || taskRevision.id!==el('context-checkpoint-task').value.trim()) throw new Error('先读取当前任务，再保存');return taskRevision;}
  function init() {
    if (!el('context-project')) return;
    el('context-project').addEventListener('change', async () => {project=el('context-project').value;try{await refreshMemories();const d=await call('/api/context/repos?project_id='+encodeURIComponent(project));if(d.repos[0])el('context-cwd').value=d.repos[0].path;}catch(e){status(e.message);}});
    el('context-memory-state').addEventListener('change', () => refreshMemories().catch(e=>status(e.message)));
    const bind=(id,fn)=>el(id).addEventListener('click',async()=>{el(id).disabled=true;try{await fn();}catch(e){status(e.message);}finally{el(id).disabled=false;updateSelection();}});
    bind('context-open',async()=>{const d=await call('/api/context/resolve',{cwd:el('context-cwd').value.trim()});project=d.project.id;await refreshProjects();await inspectRules();});
    bind('context-refresh',refreshProjects);bind('context-inspect-rules',inspectRules);
    bind('context-accept-selected',()=>decideSelected(true));bind('context-reject-selected',()=>decideSelected(false));bind('context-refresh-ledger',refreshLedger);
    bind('context-load-checkpoint',loadCheckpoint);
    bind('context-save-checkpoint',async()=>{const t=requireTaskRevision();await call('/api/context/checkpoint',{task_id:t.id,expected_rev:t.rev,checkpoint:JSON.parse(el('context-checkpoint-body').value)});await loadCheckpoint();status('已脱敏并保存检查点。');});
    bind('context-save-mode',async()=>{const t=requireTaskRevision();const mode=el('context-execution-mode').value;if(!mode)throw new Error('选择一个明确模式后再保存');await call('/api/context/execution-mode',{task_id:t.id,expected_rev:t.rev,mode});await loadCheckpoint();status('已保存，下次续跑前会校验引擎实际支持情况。');});
    document.addEventListener('haro:catalog-ready',e=>{base=e.detail.base||'';token=e.detail.token||'';});
    document.addEventListener('haro:tab-activated',e=>{if(e.detail.tab==='memory')refreshProjects().catch(err=>status(err.message));});
  }
  if (!el('context-project') && document.readyState==='loading') document.addEventListener('DOMContentLoaded',init); else init();
})(typeof globalThis !== 'undefined' ? globalThis : this);
