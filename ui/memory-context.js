(function (root) {
  "use strict";
  function reviewPayload(item, all, accept) {
    return {
      id: item.id,
      expected_rev: item.rev,
      accept,
      supersedes_rev: all.find((i) => i.id === item.supersedes_id)?.rev ?? null,
    };
  }
  function parseLedger(row) {
    let decisions;
    try {
      decisions = JSON.parse(row.decisions_json);
      if (!decisions || typeof decisions !== "object") throw Error();
    } catch (_) {
      decisions = { error: "这条参考记录暂时无法读取" };
    }
    return {
      ...row,
      decisions,
      items: Array.isArray(decisions.memory_items)
        ? decisions.memory_items
        : [],
    };
  }
  function capacity(text, limit = 2048) {
    const used = new TextEncoder().encode(text).length;
    return {
      used,
      percent: Math.ceil((used / limit) * 100),
      over: used > limit,
    };
  }
  function defaultProject(projects, previous) {
    if (projects.some((p) => p.id === previous)) return previous;
    return (
      [...projects].sort(
        (a, b) =>
          Number(b.pending_count > 0) - Number(a.pending_count > 0) ||
          b.last_active - a.last_active ||
          a.name.localeCompare(b.name),
      )[0]?.id || ""
    );
  }
  const api = { reviewPayload, parseLedger, capacity, defaultProject };
  if (typeof module !== "undefined") module.exports = api;
  root.HaroMemoryContext = api;
  if (!root.document) return;
  const document = root.document,
    el = (id) => document.getElementById(id);
  let base = "",
    token = "",
    project = "",
    projects = [],
    allItems = [],
    sources = [],
    tab = "candidate",
    generation = 0,
    projectGeneration = 0,
    userHash = "",
    savedRules = null,
    rulesTrusted = false,
    rulesExists = false,
    replaceConfirmed = false,
    rulesLoading = false;
  function node(tag, text, cls) {
    const n = document.createElement(tag);
    if (text !== undefined) n.textContent = String(text);
    if (cls) n.className = cls;
    return n;
  }
  function status(text) {
    el("context-status").textContent = text;
  }
  async function call(path, body) {
    const res = await fetch(base + path, {
      method: body === undefined ? "GET" : "POST",
      headers: { "x-haro-token": token, "Content-Type": "application/json" },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
    const data = await res.json();
    if (!res.ok || data.status_code !== 0) {
      const error = Error(data.status_msg || "操作没完成，请重试");
      error.code = data.status_code;
      throw error;
    }
    return data.data;
  }
  function action(label, fn, cls = "btn btn-sm") {
    const b = node("button", label, cls);
    b.type = "button";
    b.addEventListener("click", async () => {
      b.disabled = true;
      try {
        await fn();
      } catch (e) {
        status(e.message);
      } finally {
        b.disabled = false;
      }
    });
    return b;
  }
  function detail(label, text) {
    const d = node("details", undefined, "context-fold");
    d.append(node("summary", label), node("pre", text, "context-original"));
    return d;
  }
  function updateCapacity() {
    const c = capacity(el("context-user-rules").value);
    el("context-capacity-label").textContent = c.over
      ? "内容有点多，请精简一下"
      : "已用 " + c.percent + "%";
    el("context-capacity").value = Math.min(c.percent, 100);
    el("context-save-rules").disabled =
      c.over ||
      rulesLoading ||
      savedRules === null ||
      (rulesTrusted && el("context-user-rules").value === savedRules);
  }
  async function loadRules(discard = false) {
    if (
      !discard &&
      savedRules !== null &&
      el("context-user-rules").value !== savedRules
    )
      return;
    const before = el("context-user-rules").value,
      data = await call("/api/context/user-rules");
    if (el("context-user-rules").value !== before) return;
    savedRules = data.body;
    userHash = data.sha256;
    rulesTrusted = data.trusted !== false;
    rulesExists = data.exists !== false;
    replaceConfirmed = false;
    el("context-user-rules").value = data.body;
    el("context-rules-hint").textContent = data.exists
      ? rulesTrusted
        ? "保存后会在下一次对话中生效。"
        : "规矩在别处有过修改，暂时沿用旧版长期记忆；请确认内容后点保存。"
      : "还没有个人规矩，私聊暂时沿用下方的旧版长期记忆（MEMORY.md）。首次保存后，这里的内容将作为你的全局个人规矩替代旧长期记忆。";
    updateCapacity();
  }
  // Saving the first trusted personal rules replaces MEMORY.md in owner chats: say so first.
  function needsReplaceConfirm() {
    return !replaceConfirmed && (!rulesExists || !rulesTrusted);
  }
  async function saveRules() {
    const body = el("context-user-rules").value;
    if (capacity(body).over) return;
    if (needsReplaceConfirm()) {
      el("context-rules-hint").replaceChildren(
        node(
          "span",
          "保存后将作为你的全局个人规矩，替代旧长期记忆（MEMORY.md）在私聊中的作用；旧记忆不会删除，可在下方「旧版长期记忆」里查看。 ",
        ),
        action(
          "确认保存并替代",
          async () => {
            replaceConfirmed = true;
            await saveRules();
          },
          "btn btn-primary btn-sm",
        ),
      );
      return;
    }
    rulesLoading = true;
    updateCapacity();
    try {
      const data = await call("/api/context/user-rules", {
        body,
        expected_hash: userHash,
      });
      savedRules = data.body;
      userHash = data.sha256;
      rulesTrusted = data.trusted !== false;
      rulesExists = true;
      replaceConfirmed = false;
      el("context-rules-hint").textContent = "已保存，下一次对话就会带上。";
      status("个人规矩已保存。");
    } catch (error) {
      if (error.code === 409)
        el("context-rules-hint").replaceChildren(
          node("span", "规矩已在别处更新，你的修改还保留在上面。 "),
          action("放弃修改，读取最新内容", () => loadRules(true)),
        );
      throw error;
    } finally {
      rulesLoading = false;
      updateCapacity();
    }
  }
  function renderProjects() {
    const list = el("context-projects");
    list.replaceChildren();
    for (const p of projects) {
      const b = action(
        p.name,
        async () => {
          project = p.id;
          el("context-editor").hidden = true;
          renderProjects();
          await refreshMemories();
        },
        "context-project" + (p.id === project ? " selected" : ""),
      );
      b.setAttribute("aria-pressed", String(p.id === project));
      if (p.pending_count)
        b.append(node("span", p.pending_count, "context-dot"));
      list.append(b);
    }
    el("context-add-memory").disabled = !project;
  }
  async function refreshProjects() {
    if (!token) {
      status("在 Haro 桌面里打开，就能管理你的记忆。");
      return;
    }
    const gen = ++projectGeneration,
      data = await call("/api/context/projects");
    if (gen !== projectGeneration) return;
    projects = data.projects;
    project = defaultProject(projects, project);
    renderProjects();
    await refreshMemories();
  }
  function renderMemories() {
    const list = el("context-candidates");
    list.replaceChildren();
    el("context-pending-count").textContent = allItems.filter(
      (i) => i.status === "candidate",
    ).length;
    for (const state of ["candidate", "active"])
      el("context-tab-" + state).setAttribute(
        "aria-selected",
        String(state === tab),
      );
    const visible = allItems.filter((i) => i.status === tab);
    if (!visible.length) {
      const empty = node("div", undefined, "context-empty");
      empty.append(
        node(
          "strong",
          !project
            ? "从一个项目文件夹开始"
            : tab === "candidate"
              ? "没有待确认的记忆"
              : "值得记住的事，放在这里",
        ),
        node(
          "p",
          !project
            ? "添加后，Haro 会在聊到它时自动找到相关记忆。"
            : tab === "candidate"
              ? "有新建议时，Haro 也会在对话里顺手问你。"
              : "点「记一条」，或在对话里告诉 Haro。",
        ),
      );
      list.append(empty);
    }
    for (const item of visible) {
      const card = node("article", undefined, "context-card"),
        source = sources.find((s) => s.task_id === item.source_task_id);
      card.append(
        node(
          "p",
          source
            ? "来自任务 #" + source.short_id + " · " + source.title
            : item.source_task_id
              ? "来自历史任务"
              : "由你记下",
          "context-meta",
        ),
      );
      if (item.status === "candidate")
        card.append(node("span", "建议记住", "context-card-label"));
      card.append(node("p", item.body, "context-original"));
      if (item.supersedes_id)
        card.append(
          detail(
            "将替换这条旧记忆",
            allItems.find((i) => i.id === item.supersedes_id)?.body ||
              "原记忆暂时无法读取，请刷新后再确认",
          ),
        );
      const buttons = node("div", undefined, "context-card-actions");
      if (item.status === "candidate") {
        for (const accept of [true, false])
          buttons.append(
            action(
              accept ? "记住" : "忽略",
              async () => {
                await call(
                  "/api/context/review",
                  reviewPayload(item, allItems, accept),
                );
                await refreshProjects();
                status(
                  accept
                    ? "记住了，下次聊到这个项目时会参考。"
                    : "已忽略这条建议。",
                );
              },
              accept ? "btn btn-primary btn-sm" : "btn btn-sm context-quiet",
            ),
          );
      } else {
        buttons.append(
          action("编辑", () => editMemory(item)),
          action(
            "删除",
            () => {
              buttons.replaceChildren(
                node("span", "确定删除这条记忆？"),
                action("确定删除", async () => {
                  await call("/api/context/memories/delete", {
                    id: item.id,
                    expected_rev: item.rev,
                  });
                  await refreshProjects();
                  status("已删除，不会再参考这条记忆。");
                }),
                action("取消", renderMemories),
              );
            },
            "btn btn-sm context-quiet",
          ),
        );
      }
      card.append(buttons);
      list.append(card);
    }
  }
  async function refreshMemories() {
    const gen = ++generation,
      selected = project;
    el("context-rule-alert").hidden = true;
    el("context-rules").replaceChildren();
    el("context-repo-rules").open = false;
    el("context-repo-rules").hidden = true;
    allItems = [];
    sources = [];
    renderMemories();
    if (!selected) return;
    const data = await call(
      "/api/context/memories?project_id=" + encodeURIComponent(selected),
    );
    if (gen !== generation) return;
    allItems = data.items;
    sources = data.sources || [];
    renderMemories();
    await inspectRules(selected, gen);
  }
  function editMemory(item) {
    const selected = project,
      editor = el("context-editor");
    editor.hidden = false;
    editor.replaceChildren();
    const textarea = node("textarea");
    textarea.value = item?.body || "";
    textarea.rows = 4;
    textarea.setAttribute(
      "aria-label",
      item ? "编辑这条记忆" : "记一条项目记忆",
    );
    const save = action(
      "保存",
      async () => {
        if (selected !== project) throw Error("项目已切换，请重新编辑");
        if (!textarea.value.trim()) throw Error("先写点内容吧");
        await call(
          item ? "/api/context/memories/edit" : "/api/context/memories",
          item
            ? { id: item.id, expected_rev: item.rev, body: textarea.value }
            : { project_id: selected, body: textarea.value },
        );
        editor.hidden = true;
        tab = "active";
        await refreshProjects();
        status("已记住。");
      },
      "btn btn-primary btn-sm",
    );
    editor.append(
      node("label", item ? "编辑这条记忆" : "有什么值得记住？"),
      textarea,
      save,
      action("取消", () => {
        editor.hidden = true;
      }),
    );
    textarea.focus();
  }
  async function addProject() {
    const invoke =
      root.__TAURI__?.core?.invoke || root.__TAURI_INTERNALS__?.invoke;
    const cwd = invoke
      ? await invoke("choose_project_folder")
      : root.prompt("输入要添加的项目文件夹路径");
    if (!cwd?.trim()) return;
    const data = await call("/api/context/resolve", { cwd: cwd.trim() });
    project = data.project.id;
    await refreshProjects();
    status("项目已添加，以后聊到它就能自动找到。");
  }
  async function inspectRules(selected, gen) {
    const repos = await call(
        "/api/context/repos?project_id=" + encodeURIComponent(selected),
      ),
      cards = [],
      changed = [];
    for (const repo of repos.repos) {
      const data = await call(
        "/api/context/rules?cwd=" + encodeURIComponent(repo.path),
      );
      for (const rule of data.rules.filter((r) =>
        /(?:^|[\\/])AGENTS\.md$/i.test(r.path),
      )) {
        const card = node("article", undefined, "context-card");
        card.append(
          node(
            "strong",
            rule.state === "oversized"
              ? "规则内容太长，请先精简"
              : rule.trusted
                ? "已信任的仓库规则"
                : "仓库规则有更新",
          ),
          node("pre", rule.body, "context-original"),
          detail("技术详情", rule.path + "\nSHA-256: " + rule.sha256),
        );
        if (!rule.trusted && rule.state !== "oversized")
          card.append(
            action("信任这份规则", async () => {
              await call("/api/context/trust", {
                cwd: repo.path,
                path: rule.path,
                sha256: rule.sha256,
              });
              await refreshMemories();
              status("已信任这份规则。");
            }),
          );
        if (!rule.trusted) changed.push(rule);
        cards.push(card);
      }
    }
    if (gen !== generation) return;
    el("context-rules").replaceChildren(...cards);
    el("context-repo-rules").hidden = !cards.length;
    const alert = el("context-rule-alert");
    alert.replaceChildren();
    alert.hidden = !changed.length;
    if (changed.length)
      alert.append(
        node("span", "检测到仓库规则有更新"),
        action(
          "查看并信任",
          () => {
            el("context-repo-rules").open = true;
            el("context-repo-rules").scrollIntoView({
              block: "nearest",
              behavior: "smooth",
            });
          },
          "context-text-button",
        ),
      );
  }
  const ledgerRequests = new WeakMap();
  async function renderLedger(target, taskId) {
    const request = {};
    ledgerRequests.set(target, request);
    let data;
    try {
      data = await call(
        "/api/context/ledger?limit=12" +
          (taskId ? "&task_id=" + encodeURIComponent(taskId) : ""),
      );
    } catch (error) {
      if (ledgerRequests.get(target) === request) throw error;
      return;
    }
    if (ledgerRequests.get(target) !== request) return;
    target.replaceChildren();
    if (!data.items.length)
      target.append(node("p", "还没有参考记录。", "context-meta"));
    for (const raw of data.items) {
      const row = parseLedger(raw),
        card = node("article", undefined, "context-ledger-row");
      card.append(
        node(
          "p",
          new Date(row.created_at).toLocaleString() +
            " · " +
            (row.decisions.project_name ||
              projects.find((p) => p.id === row.decisions.project_id)?.name ||
              (row.decisions.project_id ? "历史项目" : "日常对话")),
          "context-meta",
        ),
      );
      if (row.items.length)
        for (const item of row.items)
          card.append(node("p", item.body, "context-original"));
      else
        card.append(
          node(
            "p",
            row.decisions.error ||
              (row.decisions.memories?.some(
                (m) => m.reason === "already_injected",
              )
                ? "沿用了本次对话已经参考的记忆。"
                : "这次没有参考项目记忆。"),
          ),
        );
      card.append(
        detail(
          "技术详情",
          JSON.stringify(
            {
              ...row.decisions,
              rules_hash: row.rules_hash,
              total_tokens: row.total_tokens,
            },
            null,
            2,
          ),
        ),
      );
      target.append(card);
    }
  }
  api.invalidateTaskLedger = (target) => ledgerRequests.delete(target);
  api.showTaskLedger = async (taskId, target) => {
    target.hidden = false;
    target.replaceChildren(node("p", "正在读取参考记录…"));
    try {
      await renderLedger(target, taskId);
    } catch (e) {
      target.replaceChildren(node("p", e.message));
    }
  };
  function init() {
    if (!el("context-projects")) return;
    function bind(id, fn) {
      el(id).addEventListener("click", async () => {
        try {
          await fn();
        } catch (e) {
          status(e.message);
        }
      });
    }
    el("context-user-rules").addEventListener("input", updateCapacity);
    bind("context-save-rules", saveRules);
    bind("context-add-project", addProject);
    bind("context-add-memory", () => editMemory());
    for (const state of ["candidate", "active"])
      bind("context-tab-" + state, async () => {
        tab = state;
        await refreshMemories();
      });
    el("context-recent").addEventListener("toggle", async () => {
      if (el("context-recent").open)
        try {
          await renderLedger(el("context-ledger"));
        } catch (e) {
          status(e.message);
        }
    });
    document.addEventListener("haro:catalog-ready", (e) => {
      base = e.detail.base || "";
      token = e.detail.token || "";
    });
    document.addEventListener("haro:tab-activated", async (e) => {
      if (e.detail.tab === "memory")
        try {
          await Promise.all([loadRules(), refreshProjects()]);
        } catch (err) {
          status(err.message);
        }
    });
    updateCapacity();
  }
  if (!el("context-projects") && document.readyState === "loading")
    document.addEventListener("DOMContentLoaded", init);
  else init();
})(typeof globalThis !== "undefined" ? globalThis : this);
