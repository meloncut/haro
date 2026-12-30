/**
 * Haro 桌面端共享 UI 文本净化与会话流水过滤辅助模块（浏览器与 Node 单元测试共用）。
 * 职责：统一收口执行引擎标牌剥离、进度文案降噪、Markdown 摘要提纯与调试流水判定，
 * 避免看板与三栏工作台出现重复或分叉的展示逻辑。
 */
(function (root, factory) {
  if (typeof module === "object" && module.exports) {
    module.exports = factory();
  } else {
    root.HaroUiHelpers = factory();
  }
})(typeof globalThis !== "undefined" ? globalThis : window, function () {
  "use strict";

  const ENGINE_NAME_PATTERN = /(?:Antigravity|Codex(?:\s*\(ChatGPT\))?|Claude\s*Code)/gi;
  const EMPTY_SUMMARY_FALLBACK_PATTERN = /^(?:Antigravity|Codex(?:\s*\(ChatGPT\))?|Claude\s*Code)\s*子会话已完成任务。?$/;

  /**
   * 清洗后台进度备注中的执行引擎名称、内部会话前缀与推进步数，避免主界面露出技术细节。
   * 仅作前端展示降噪，不修改数据库与后台统计字段。
   * @param {string} rawNote
   * @returns {string}
   */
  function sanitizeProgressNote(rawNote) {
    let note = String(rawNote || "").trim();
    if (!note) {
      return "";
    }
    if (/^子会话已启动（(?:agy|codex|claude)[^）]*）/.test(note)) {
      return "正在后台处理中…";
    }
    if (/^正在由\s*(?:Antigravity|Codex(?:\s*\(ChatGPT\))?|Claude\s*Code)\s*后台子会话执行/.test(note)) {
      return "正在后台处理中…";
    }
    if (/^(?:Antigravity|Codex(?:\s*\(ChatGPT\))?|Claude\s*Code)\s*后台子会话已就绪/.test(note)) {
      return "已就绪，正在后台处理…";
    }
    if (/^(?:Antigravity|Codex(?:\s*\(ChatGPT\))?|Claude\s*Code)\s*子会话执行中/.test(note)) {
      return "正在后台处理中…";
    }
    if (/^(?:Antigravity|Codex(?:\s*\(ChatGPT\))?|Claude\s*Code)\s*子会话已完成任务。?$/.test(note)) {
      return "任务已完成";
    }
    note = note
      .replace(/（已推进\s*\d+\s*步）/g, "")
      .replace(/\(\s*已推进\s*\d+\s*步\s*\)/g, "")
      .replace(ENGINE_NAME_PATTERN, "")
      .replace(/\s{2,}/g, " ")
      .trim();
    if (!note || note === "子会话执行中" || note === "后台子会话") {
      return "正在后台处理中…";
    }
    return note;
  }

  /**
   * 仅当任务完成总结退化为“{引擎名} 子会话已完成任务。”通用占位句时做降噪，保留正常总结正文中的所有表述。
   * @param {string} rawSummary
   * @returns {string}
   */
  function sanitizeResultSummary(rawSummary) {
    const trimmed = String(rawSummary || "").trim();
    if (!trimmed) {
      return "";
    }
    if (EMPTY_SUMMARY_FALLBACK_PATTERN.test(trimmed)) {
      return "任务已完成";
    }
    return String(rawSummary);
  }

  /**
   * 从 Markdown 执行总结中提取精简纯文本结论摘要，用于状态看板卡片首行/两行展示。
   * @param {string} rawMarkdown
   * @param {number=} maxLen
   * @returns {string}
   */
  function extractConclusionSnippet(rawMarkdown, maxLen) {
    const limit = typeof maxLen === "number" && maxLen > 10 ? maxLen : 72;
    const raw = sanitizeResultSummary(rawMarkdown).trim();
    if (!raw) {
      return "";
    }
    const cleaned = raw
      .replace(/```[\s\S]*?```/g, " ")
      .replace(/!\[([^\]]*)\]\([^)]+\)/g, "$1")
      .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
      .replace(/^\s{0,3}#{1,6}\s+/gm, "")
      .replace(/^\s*>\s?/gm, "")
      .replace(/^\s*(?:[-*+]|\d+\.)\s+/gm, "")
      .replace(/[*~`]+/g, "")
      .replace(/(^|[^A-Za-z0-9])_+/g, "$1")
      .replace(/_+([^A-Za-z0-9]|$)/g, "$1")
      .replace(/\s+/g, " ")
      .trim();
    if (!cleaned) {
      return "";
    }
    if (cleaned.length <= limit) {
      return cleaned;
    }
    return cleaned.slice(0, limit - 1).trimEnd() + "…";
  }

  /**
   * 为状态看板卡片生成简洁的副标题/结论摘要。
   * 已完成任务优先展示真实结果摘要（而不是冗余的“执行完成”）；运行中/排队任务展示降噪后的进度。
   * @param {Object} task
   * @returns {string}
   */
  function buildCardBriefText(task) {
    if (!task) {
      return "";
    }
    const summary = extractConclusionSnippet(task.result_summary, 72);
    if (task.status === "done" && summary) {
      return summary;
    }
    const cleanNote = sanitizeProgressNote(task.progress_note);
    if (cleanNote && cleanNote !== "执行完成") {
      return cleanNote;
    }
    if (summary) {
      return summary;
    }
    if (task.status === "queued") {
      return "排队等待处理…";
    }
    if (task.status === "running") {
      return "正在后台处理中…";
    }
    if (task.status === "waiting_approval") {
      return "等待确认执行";
    }
    if (task.status === "failed") {
      return "执行异常，点击查看详情";
    }
    if (task.status === "cancelled") {
      return "已中止";
    }
    if (task.status === "done") {
      return "已完成，点击查看详情";
    }
    return "点击查看任务详情";
  }

  /**
   * 判断一条引擎历史记录是否属于“工具调用/系统环境”调试流水行，以便在常规阅读模式下隐藏。
   * 注意：Antigravity 纯工具调用步会被解析为 role="assistant" 且 content="调用工具：..."，须一并识别。
   * @param {Object} turn
   * @returns {boolean}
   */
  function isDebugTraceTurn(turn) {
    if (!turn) {
      return false;
    }
    if (turn.role === "tool" || turn.role === "system") {
      return true;
    }
    const text = String(turn.content || turn.text || "").trim();
    const tools = Array.isArray(turn.tools) ? turn.tools.filter(Boolean) : [];
    if (!text) {
      return tools.length > 0;
    }
    if (turn.role === "assistant" && /^(?:调用工具|工具调用)\s*[：:]/.test(text)) {
      return true;
    }
    return false;
  }

  /**
   * 生成会话记录气泡的说话人称呼，默认阅读模式统一剥离底层引擎名（如 Codex 回复）。
   * @param {Object} turn
   * @param {boolean} showDebugTrace
   * @returns {string}
   */
  function formatConversationSpeaker(turn, showDebugTrace) {
    if (!turn) {
      return "消息";
    }
    if (!showDebugTrace) {
      if (turn.role === "user") {
        return "指令 / 用户";
      }
      if (turn.role === "assistant") {
        return "Haro 回复";
      }
      if (turn.role === "system") {
        return "系统信息";
      }
      return "过程记录";
    }
    const toolsList = Array.isArray(turn.tools) ? turn.tools.filter(Boolean) : [];
    if (turn.role === "user") {
      return turn.label || "指令 / 用户";
    }
    if (turn.role === "tool") {
      return turn.label || ("工具" + (toolsList.length > 0 ? " · " + toolsList.join(" / ") : "调用"));
    }
    if (turn.role === "system") {
      return turn.label || "系统信息";
    }
    return "Haro 回复";
  }

  /**
   * 清理唤醒原客户端文案中直接裸露的长 UUID 编号与过长调试提示，保留可读操作引导。
   * @param {string} rawGuide
   * @returns {string}
   */
  function sanitizeOpenClientGuide(rawGuide) {
    const raw = String(rawGuide || "").trim();
    if (!raw) {
      return "可在原客户端中继续此会话，或直接在下方查看关联对话记录。";
    }
    return raw
      .replace(/[（(]会话编号[：:][^）)]+[）)]/g, "")
      .replace(/请在左侧\s*History\s*中搜索会话编号\s*[A-Za-z0-9-]+(?:[；，]\s*)?/g, "")
      .replace(/并在左侧\s*History\s*搜索会话编号\s*[A-Za-z0-9-]+(?:[，；]\s*)?/g, "")
      .replace(/在右侧「关联会话完整只读记录」/g, "在下方「关联对话记录」")
      .replace(/直接在右侧会话详情区(?:免拆浏览|查看)?/g, "直接在下方对话记录查看")
      .replace(/\s{2,}/g, " ")
      .replace(/[；，]+\s*([。；，])/g, "$1")
      .replace(/^[\s，；]+/, "")
      .trim();
  }

  /**
   * 仅当任务存在真实归档同步失败时返回 true；正常已确认、未请求或同步中一律静默不占卡片版面。
   * @param {Object} task
   * @returns {boolean}
   */
  function hasFailedArchiveSync(task) {
    const sessions = task && task.archive_sync && Array.isArray(task.archive_sync.sessions)
      ? task.archive_sync.sessions
      : [];
    return sessions.some(function (session) {
      return session && session.state === "failed";
    });
  }

  /**
   * 生成不含执行引擎标牌的会话切换标签文案（如“执行对话”“总管对话”）。
   * @param {Object} sess
   * @param {number} indexInRole
   * @param {number} totalInRole
   * @returns {string}
   */
  function buildCleanSessionTabLabel(sess, indexInRole, totalInRole) {
    const base = sess && sess.role === "orchestrator" ? "总管对话" : "执行对话";
    const numbered = totalInRole > 1 ? base + " " + String(indexInRole + 1) : base;
    return sess && sess.archive_state === "archived" ? numbered + "（已归档）" : numbered;
  }

  const THEME_COLOR_PRESETS = [
    { color: "#0f9d76", label: "哈罗绿" },
    { color: "#2563eb", label: "钴海蓝" },
    { color: "#7c3aed", label: "暮山紫" },
    { color: "#0891b2", label: "青黛青" },
    { color: "#d97706", label: "琥珀橙" },
    { color: "#dc2626", label: "朱砂红" },
    { color: "#db2777", label: "莓果粉" },
    { color: "#64748b", label: "岩板灰" }
  ];

  /**
   * 规范化主题十六进制色值（兼容大写、首尾空格与 3 位简写），异常时回落默认哈罗绿。
   * @param {string=} rawColor
   * @returns {string}
   */
  function normalizeThemeColor(rawColor) {
    const clean = String(rawColor || "").trim().toLowerCase();
    if (/^#[0-9a-f]{6}$/.test(clean)) {
      return clean;
    }
    if (/^#[0-9a-f]{3}$/.test(clean)) {
      return (
        "#" +
        clean[1] + clean[1] +
        clean[2] + clean[2] +
        clean[3] + clean[3]
      );
    }
    return THEME_COLOR_PRESETS[0].color;
  }

  /**
   * 判断规范化十六进制颜色是否偏浅亮（用于在色点内部自动切换深/浅对勾对比色）。
   * @param {string=} rawColor
   * @returns {boolean}
   */
  function isLightHexColor(rawColor) {
    const hex = normalizeThemeColor(rawColor);
    const r = parseInt(hex.slice(1, 3), 16);
    const g = parseInt(hex.slice(3, 5), 16);
    const b = parseInt(hex.slice(5, 7), 16);
    return (0.299 * r + 0.587 * g + 0.114 * b) / 255 > 0.72;
  }

  /**
   * 解析当前主题色值在预设色板中的命中状态与友好中文名称。
   * @param {string=} rawColor
   * @returns {{color: string, isCustom: boolean, label: string}}
   */
  function resolveThemeColorSelection(rawColor) {
    const normalized = normalizeThemeColor(rawColor);
    const matched = THEME_COLOR_PRESETS.find(function (preset) {
      return preset.color === normalized;
    });
    return {
      color: normalized,
      isCustom: !matched,
      label: matched ? matched.label : "自定义颜色"
    };
  }

  /**
   * 规范化目录路径（展开 `~` 并去掉非根路径末尾 `/`），用于前缀与等价性比对。
   * @param {string=} rawPath
   * @param {string=} homeDir
   * @returns {string}
   */
  function normalizeWorkspaceDirPath(rawPath, homeDir) {
    let clean = String(rawPath || "").trim();
    if (!clean) {
      return "";
    }
    const cleanHome = String(homeDir || "").trim().replace(/\/+$/, "");
    if (cleanHome) {
      if (clean === "~") {
        clean = cleanHome;
      } else if (clean.indexOf("~/") === 0) {
        clean = cleanHome + "/" + clean.slice(2);
      }
    }
    if (clean.length > 1) {
      clean = clean.replace(/\/+$/, "");
    }
    return clean;
  }

  /**
   * 拼接总目录下的子目录名，避免出现重复斜杠。
   * @param {string} rootPath
   * @param {string} childName
   * @returns {string}
   */
  function joinWorkspaceSubpath(rootPath, childName) {
    const cleanChild = String(childName || "").replace(/^\/+|\/+$/g, "");
    const cleanRoot = String(rootPath || "").trim();
    if (!cleanRoot) {
      return cleanChild;
    }
    if (cleanRoot === "/") {
      return "/" + cleanChild;
    }
    return cleanRoot.replace(/\/+$/, "") + "/" + cleanChild;
  }

  /**
   * 规范化机器人 ID 为单级安全目录名，避免路径穿越或非法字符。
   * @param {string=} botId
   * @returns {string}
   */
  function sanitizeBotDirSegment(botId) {
    const clean = String(botId || "")
      .trim()
      .replace(/[^A-Za-z0-9_-]/g, "-")
      .replace(/^-+|-+$/g, "");
    if (!clean || clean === "." || clean === "..") {
      return "orchestrator";
    }
    return clean;
  }

  /**
   * 从旧版或便携版的总管工作目录路径反推上级工作空间根目录。
   * @param {string} normOrch
   * @returns {string}
   */
  function extractVaultRootFromOrchPath(normOrch) {
    if (!normOrch) {
      return "";
    }
    if (normOrch.endsWith("/wecom-orchestrator-hub")) {
      return normOrch.slice(0, normOrch.length - "/wecom-orchestrator-hub".length);
    }
    const marker = "/conversations/";
    const idx = normOrch.lastIndexOf(marker);
    if (idx > 0) {
      const parent = normOrch.slice(0, idx);
      const tail = normOrch.slice(idx + marker.length);
      if (tail && !tail.includes("/")) {
        return parent;
      }
    }
    return "";
  }

  /**
   * 从兼容旧版或便携版的总管目录与任务目录反推共享工作空间总目录。
   * @param {string=} orchPath
   * @param {string=} tasksPath
   * @param {string=} homeDir
   * @returns {string}
   */
  function inferWorkspaceRootFromBotPaths(orchPath, tasksPath, homeDir) {
    const normOrch = normalizeWorkspaceDirPath(orchPath, homeDir);
    const normTasks = normalizeWorkspaceDirPath(tasksPath, homeDir);
    const orchParent = extractVaultRootFromOrchPath(normOrch);
    let tasksParent = "";
    if (normTasks.endsWith("/wecom-tasks")) {
      tasksParent = normTasks.slice(0, normTasks.length - "/wecom-tasks".length);
    } else if (normTasks.endsWith("/tasks")) {
      tasksParent = normTasks.slice(0, normTasks.length - "/tasks".length);
    }

    if (orchParent && tasksParent && orchParent === tasksParent) {
      return orchParent;
    }
    if (tasksParent) {
      return tasksParent;
    }
    if (orchParent) {
      return orchParent;
    }
    return "";
  }

  /**
   * 判断机器人配置是否仍停留在旧版 ~/workspace 派生布局。
   * @param {Object=} bot
   * @param {string=} homeDir
   * @param {string=} normalizedBase
   * @param {Object=} settings
   * @returns {boolean}
   */
  function isLegacyBotLayout(bot, homeDir, normalizedBase, settings) {
    const rawOrch = bot && bot.orchestrator_workspace ? String(bot.orchestrator_workspace).trim() : "";
    const rawTasks = bot && bot.tasks_workspace_root ? String(bot.tasks_workspace_root).trim() : "";
    const normOrch = normalizeWorkspaceDirPath(rawOrch, homeDir);
    const normTasks = normalizeWorkspaceDirPath(rawTasks, homeDir);
    if (normOrch.endsWith("/wecom-orchestrator-hub") || normTasks.endsWith("/wecom-tasks")) {
      return true;
    }
    if (!normalizedBase) {
      return false;
    }
    const activeVaultNorm =
      settings && settings.vault_active
        ? normalizeWorkspaceDirPath(settings.vault_root, homeDir)
        : "";
    if (activeVaultNorm && normalizedBase === activeVaultNorm) {
      return false;
    }
    return normalizedBase === normalizeWorkspaceDirPath("~/workspace", homeDir);
  }

  /**
   * 判断机器人是否为当前主机器人，决定便携仓内默认会话工作区命名。
   * @param {Object=} bot
   * @param {Object=} settings
   * @returns {boolean}
   */
  function isPrimaryBotForWorkspace(bot, settings) {
    const botId = bot && bot.id ? String(bot.id).trim() : "";
    if (!botId) {
      return true;
    }
    const bots = (settings && Array.isArray(settings.bots) && settings.bots) || [];
    if (bots.length === 0) {
      return botId === "bot-haro-main" || botId === "bot-wecom-main";
    }
    const primary =
      bots.find(function (b) { return b && b.channel === "wecom" && b.enabled; }) ||
      bots.find(function (b) { return b && b.channel === "wecom"; }) ||
      bots[0];
    return !primary || primary.id === botId;
  }

  /**
   * 将机器人档案整理为「单总目录 + 只读历史兼容状态」表单状态。
   * @param {Object=} bot
   * @param {Object=} settings
   * @returns {Object}
   */
  function deriveWorkspaceFormState(bot, settings) {
    const homeDir = (settings && settings.home_dir) || "";
    const explicitWsRoot = bot && bot.workspace_root ? String(bot.workspace_root).trim() : "";
    const rawOrch = bot && bot.orchestrator_workspace ? String(bot.orchestrator_workspace).trim() : "";
    const rawTasks = bot && bot.tasks_workspace_root ? String(bot.tasks_workspace_root).trim() : "";
    const rawRepo = bot && bot.repositories_root ? String(bot.repositories_root).trim() : "";

    let workspaceRoot = explicitWsRoot;
    if (!workspaceRoot) {
      const inferred = inferWorkspaceRootFromBotPaths(rawOrch, rawTasks, homeDir);
      if (inferred) {
        workspaceRoot = inferred;
      } else if (!rawOrch && !rawTasks) {
        workspaceRoot =
          (settings && (settings.default_workspace_root || settings.effective_workspace_root)) || "";
      }
    }

    const normBase = normalizeWorkspaceDirPath(workspaceRoot, homeDir);
    const isPrimary = isPrimaryBotForWorkspace(bot, settings);
    let botSeg = isPrimary ? "orchestrator" : sanitizeBotDirSegment(bot && bot.id);
    if (!isPrimary && (botSeg === "orchestrator" || botSeg === "personas")) {
      botSeg = "bot-" + botSeg;
    }
    const expectedLegacyOrch = normBase ? joinWorkspaceSubpath(normBase, "wecom-orchestrator-hub") : "";
    const expectedLegacyTasks = normBase ? joinWorkspaceSubpath(normBase, "wecom-tasks") : "";
    const expectedVaultOrch = normBase ? joinWorkspaceSubpath(normBase, "conversations/" + botSeg) : "";
    const expectedVaultTasks = normBase ? joinWorkspaceSubpath(normBase, "tasks") : "";
    const normOrch = normalizeWorkspaceDirPath(rawOrch, homeDir);
    const normTasks = normalizeWorkspaceDirPath(rawTasks, homeDir);

    const matchesDerivedOrch =
      !normOrch ||
      (expectedVaultOrch && normOrch === expectedVaultOrch) ||
      (!explicitWsRoot && expectedLegacyOrch && normOrch === expectedLegacyOrch);
    const matchesDerivedTasks =
      !normTasks ||
      (expectedVaultTasks && normTasks === expectedVaultTasks) ||
      (!explicitWsRoot && expectedLegacyTasks && normTasks === expectedLegacyTasks);

    const orchOverride = matchesDerivedOrch ? "" : rawOrch;
    const tasksOverride = matchesDerivedTasks ? "" : rawTasks;
    const repoOverride = rawRepo;
    const overrideCount = [orchOverride, tasksOverride, repoOverride].filter(Boolean).length;

    return {
      workspaceRoot: workspaceRoot,
      normalizedRoot: normBase,
      orchOverride: orchOverride,
      tasksOverride: tasksOverride,
      repoOverride: repoOverride,
      rawOrch: rawOrch,
      rawTasks: rawTasks,
      overrideCount: overrideCount,
      isPrimaryBot: isPrimary,
      botId: (bot && bot.id) || "",
      legacySubpaths: isLegacyBotLayout(bot, homeDir, normBase, settings)
    };
  }

  /**
   * 实时计算当前单总目录对应的便携仓 8 项结构派生路径与来源标签。
   * @param {Object=} formValues
   * @param {Object=} settings
   * @returns {Object}
   */
  function computeWorkspacePathPreview(formValues, settings) {
    const homeDir = (settings && settings.home_dir) || "";
    const wsInput = formValues && formValues.workspaceRoot ? String(formValues.workspaceRoot).trim() : "";
    const orchInput = formValues && formValues.orchOverride ? String(formValues.orchOverride).trim() : "";
    const tasksInput = formValues && formValues.tasksOverride ? String(formValues.tasksOverride).trim() : "";
    const repoInput = formValues && formValues.repoOverride ? String(formValues.repoOverride).trim() : "";
    const rawOrch = formValues && formValues.rawOrch ? String(formValues.rawOrch).trim() : "";
    const rawTasks = formValues && formValues.rawTasks ? String(formValues.rawTasks).trim() : "";
    const isPrimary = formValues && formValues.isPrimaryBot !== undefined ? Boolean(formValues.isPrimaryBot) : true;
    const botId = formValues && formValues.botId ? String(formValues.botId).trim() : "";
    const fallbackWsRoot =
      (settings && (settings.default_workspace_root || settings.effective_workspace_root)) || "";
    const devSkillsRepoRoot = (settings && settings.dev_skills_repositories_root) || "";

    const hasOrchOrTasksOverride = Boolean(orchInput || tasksInput);
    const inferredOverrideRoot = !wsInput && hasOrchOrTasksOverride
      ? inferWorkspaceRootFromBotPaths(orchInput, tasksInput, homeDir)
      : "";
    const effectiveRoot = wsInput
      ? normalizeWorkspaceDirPath(wsInput, homeDir)
      : inferredOverrideRoot
        ? inferredOverrideRoot
        : !hasOrchOrTasksOverride
          ? normalizeWorkspaceDirPath(fallbackWsRoot, homeDir)
          : "";

    const activeVaultNorm =
      settings && settings.vault_active
        ? normalizeWorkspaceDirPath(settings.vault_root, homeDir)
        : "";
    const legacyDefaultWsNorm = normalizeWorkspaceDirPath("~/workspace", homeDir);
    const isRootLegacyWs = Boolean(
      effectiveRoot &&
        legacyDefaultWsNorm &&
        effectiveRoot === legacyDefaultWsNorm &&
        !(activeVaultNorm && effectiveRoot === activeVaultNorm)
    );
    const hasExplicitLegacySubpaths = Boolean(
      rawOrch && normalizeWorkspaceDirPath(rawOrch, homeDir).endsWith("/wecom-orchestrator-hub")
    ) || Boolean(
      rawTasks && normalizeWorkspaceDirPath(rawTasks, homeDir).endsWith("/wecom-tasks")
    );
    const legacySubpaths = Boolean(
      isRootLegacyWs || (Boolean(formValues && formValues.legacySubpaths) && hasExplicitLegacySubpaths)
    );

    let botSeg = isPrimary ? "orchestrator" : sanitizeBotDirSegment(botId);
    if (!isPrimary && (botSeg === "orchestrator" || botSeg === "personas")) {
      botSeg = "bot-" + botSeg;
    }

    const effectiveOrch = orchInput
      ? normalizeWorkspaceDirPath(orchInput, homeDir)
      : effectiveRoot
        ? joinWorkspaceSubpath(
            effectiveRoot,
            legacySubpaths ? "wecom-orchestrator-hub" : "conversations/" + botSeg
          )
        : "";
    const effectiveTasks = tasksInput
      ? normalizeWorkspaceDirPath(tasksInput, homeDir)
      : effectiveRoot
        ? joinWorkspaceSubpath(effectiveRoot, legacySubpaths ? "wecom-tasks" : "tasks")
        : "";
    const effectivePersonas = effectiveRoot
      ? joinWorkspaceSubpath(effectiveRoot, "conversations/personas")
      : "";

    const matchesActiveVault = Boolean(activeVaultNorm && effectiveRoot === activeVaultNorm);
    let effectiveSkills = "";
    let skillsSource = "未配置";
    if (legacySubpaths) {
      effectiveSkills =
        (settings && settings.effective_skills_root) ||
        (homeDir ? joinWorkspaceSubpath(homeDir, ".agents/skills") : "");
      skillsSource = effectiveSkills ? "传统目录" : "未配置";
    } else if (effectiveRoot) {
      effectiveSkills =
        matchesActiveVault && settings && settings.effective_skills_root
          ? settings.effective_skills_root
          : joinWorkspaceSubpath(effectiveRoot, "skills");
      skillsSource = "自动派生";
    }

    let effectiveRuntime = "";
    let runtimeSource = "未配置";
    if (legacySubpaths) {
      effectiveRuntime =
        (settings && settings.effective_data_dir) ||
        (homeDir ? joinWorkspaceSubpath(homeDir, ".wecom-digital-employee-rs") : "");
      runtimeSource = effectiveRuntime ? "传统目录" : "未配置";
    } else if (effectiveRoot) {
      effectiveRuntime = joinWorkspaceSubpath(effectiveRoot, "data") + " · credentials/ssh · cache";
      runtimeSource =
        settings && settings.vault_active
          ? matchesActiveVault
            ? "自动派生"
            : "新目录预览"
          : "自动派生";
    }

    let effectiveRepo = "";
    let repoSource = "未配置";
    if (repoInput) {
      effectiveRepo = normalizeWorkspaceDirPath(repoInput, homeDir);
      repoSource = "历史兼容";
    } else if (legacySubpaths && devSkillsRepoRoot) {
      effectiveRepo = normalizeWorkspaceDirPath(devSkillsRepoRoot, homeDir);
      repoSource = "沿用开发配置";
    } else if (effectiveRoot) {
      effectiveRepo = joinWorkspaceSubpath(effectiveRoot, "code-repos");
      repoSource = "自动派生";
    }

    const overrideCount = [orchInput, tasksInput, repoInput].filter(Boolean).length;
    return {
      effectiveRoot: effectiveRoot,
      legacySubpaths: legacySubpaths,
      orchestrator: {
        path: effectiveOrch,
        source: orchInput ? "历史兼容" : effectiveOrch ? (legacySubpaths ? "旧版布局" : "自动派生") : "未配置"
      },
      personas: {
        path: effectivePersonas,
        source: effectivePersonas ? "自动派生" : "未配置"
      },
      tasks: {
        path: effectiveTasks,
        source: tasksInput ? "历史兼容" : effectiveTasks ? (legacySubpaths ? "旧版布局" : "自动派生") : "未配置"
      },
      repositories: {
        path: effectiveRepo,
        source: repoSource
      },
      skills: {
        path: effectiveSkills,
        source: skillsSource
      },
      runtime: {
        path: effectiveRuntime,
        source: runtimeSource
      },
      overrideCount: overrideCount
    };
  }

  const MODEL_TOKEN_PATTERN = /^[A-Za-z0-9][A-Za-z0-9._:/-]{0,127}$/;

  const HARNESS_DISPLAY_NAMES = {
    antigravity: "Antigravity",
    codex: "Codex",
    claude_code: "Claude Code"
  };

  const HARNESS_SHORT_NAMES = {
    antigravity: "Antigravity",
    codex: "Codex",
    claude_code: "Claude"
  };

  const EFFORT_DISPLAY_LABELS = {
    minimal: "极简 (Minimal)",
    low: "低 (Low)",
    medium: "中 (Medium)",
    high: "高 (High)",
    xhigh: "超高 (xHigh)",
    max: "极限 (Max)",
    persistent: "持久 (Persistent)"
  };

  const COMPACT_EFFORT_LABELS = {
    minimal: "极简",
    low: "低",
    medium: "中",
    high: "高",
    xhigh: "超高",
    max: "极限",
    persistent: "持久"
  };

  const FALLBACK_EFFORTS_BY_HARNESS = {
    antigravity: [],
    codex: [
      { id: "low", label: "低 (Low)", description: "" },
      { id: "medium", label: "中 (Medium)", description: "" },
      { id: "high", label: "高 (High)", description: "" },
      { id: "xhigh", label: "超高 (xHigh)", description: "" }
    ],
    claude_code: [
      { id: "low", label: "低 (Low)", description: "" },
      { id: "medium", label: "中 (Medium)", description: "" },
      { id: "high", label: "高 (High)", description: "" },
      { id: "max", label: "极限 (Max)", description: "" }
    ]
  };

  /**
   * 去除模型或思考档位字段两端空白；空字符串代表跟随默认。
   * @param {string=} raw
   * @returns {string}
   */
  function normalizeModelToken(raw) {
    return typeof raw === "string" ? raw.trim() : "";
  }

  /**
   * 校验手动输入或配置回填的模型 ID 与思考档位是否满足安全字符白名单，防止注入非法 CLI 参数。
   * @param {string=} raw
   * @returns {boolean}
   */
  function isValidModelToken(raw) {
    const clean = normalizeModelToken(raw);
    if (!clean) {
      return true;
    }
    return MODEL_TOKEN_PATTERN.test(clean);
  }

  /**
   * 按底座标识从已探测底座列表中查找对应条目。
   * @param {Array<Object>} harnesses
   * @param {string} kind
   * @returns {Object|null}
   */
  function findHarnessInfo(harnesses, kind) {
    const list = Array.isArray(harnesses) ? harnesses : [];
    for (let i = 0; i < list.length; i += 1) {
      if (list[i] && list[i].kind === kind) {
        return list[i];
      }
    }
    return null;
  }

  /**
   * 收集底座内可识别的全部思考档位并按出现顺序去重，供自定义模型复用。
   * @param {Object|null} harnessInfo
   * @param {string} kind
   * @returns {Array<Object>}
   */
  function collectUnionEfforts(harnessInfo, kind) {
    const models = (harnessInfo && Array.isArray(harnessInfo.models)) ? harnessInfo.models : [];
    const seen = {};
    const out = [];
    for (let i = 0; i < models.length; i += 1) {
      const list = Array.isArray(models[i].supported_efforts) ? models[i].supported_efforts : [];
      for (let j = 0; j < list.length; j += 1) {
        const eff = list[j];
        if (eff && eff.id && !seen[eff.id]) {
          seen[eff.id] = true;
          out.push(eff);
        }
      }
    }
    if (out.length > 0) {
      return out;
    }
    return FALLBACK_EFFORTS_BY_HARNESS[kind] ? FALLBACK_EFFORTS_BY_HARNESS[kind].slice() : [];
  }

  /**
   * 计算指定底座、当前所选模型与思考档位的联动状态，包括可选列表、默认值、自定义模型识别与档位锁定原因。
   * @param {Object|null} harnessInfo
   * @param {string=} selectedModel
   * @param {string=} selectedEffort
   * @param {string=} fallbackKind
   * @param {string=} role
   * @returns {Object}
   */
  function resolveModelAndEffortOptions(harnessInfo, selectedModel, selectedEffort, fallbackKind, role) {
    const kind = (harnessInfo && harnessInfo.kind) || fallbackKind || "antigravity";
    const models = (harnessInfo && Array.isArray(harnessInfo.models)) ? harnessInfo.models : [];
    const cleanModel = normalizeModelToken(selectedModel);
    const cleanEffort = normalizeModelToken(selectedEffort);
    const preferredDefaultId = (kind === "antigravity" && role === "orchestrator") ? "flash" : "";

    let defaultModelObj = null;
    let matchedModelObj = null;
    let preferredObj = null;
    for (let i = 0; i < models.length; i += 1) {
      const m = models[i];
      if (!m) {
        continue;
      }
      if (preferredDefaultId && m.id === preferredDefaultId) {
        preferredObj = m;
      }
      if (!defaultModelObj && (m.is_default || (harnessInfo && harnessInfo.default_model === m.id))) {
        defaultModelObj = m;
      }
      if (cleanModel && m.id === cleanModel) {
        matchedModelObj = m;
      }
    }
    if (preferredObj) {
      defaultModelObj = preferredObj;
    }
    if (!defaultModelObj && models.length > 0) {
      defaultModelObj = models[0];
    }

    const isPresetModel = Boolean(matchedModelObj);
    const isCustomModel = Boolean(cleanModel) && !isPresetModel;
    const targetObj = cleanModel ? matchedModelObj : defaultModelObj;
    const isQuickTier = kind === "antigravity"
      && ["pro", "flash", "flash_lite"].indexOf(cleanModel || (defaultModelObj ? defaultModelObj.id : "")) >= 0;

    let efforts = [];
    let effortLocked = false;
    let lockReason = "";

    if (targetObj) {
      const supported = Array.isArray(targetObj.supported_efforts) ? targetObj.supported_efforts : [];
      if (supported.length > 0) {
        efforts = supported;
      } else {
        effortLocked = true;
        lockReason = isQuickTier ? "由档位自动决定" : "当前模型不支持独立思考档位";
      }
    } else if (isCustomModel) {
      if (isQuickTier) {
        effortLocked = true;
        lockReason = "由档位自动决定";
      } else {
        efforts = collectUnionEfforts(harnessInfo, kind);
        if (efforts.length === 0) {
          effortLocked = true;
          lockReason = "当前底座由模式自动决定";
        }
      }
    } else {
      efforts = FALLBACK_EFFORTS_BY_HARNESS[kind] ? FALLBACK_EFFORTS_BY_HARNESS[kind].slice() : [];
      if (efforts.length === 0) {
        effortLocked = true;
        lockReason = kind === "antigravity" ? "由档位自动决定" : "暂无可选思考档位";
      }
    }

    const effortInCatalog = !cleanEffort || efforts.some(function (eff) {
      return eff && eff.id === cleanEffort;
    });

    const defaultModelLabel = defaultModelObj
      ? (defaultModelObj.label || defaultModelObj.id)
      : (preferredDefaultId ? "Flash 档位（极速响应）" : ((harnessInfo && harnessInfo.default_model) || "底座默认"));
    const defaultEffortId = targetObj && targetObj.default_effort ? targetObj.default_effort : "";
    let defaultEffortLabel = "跟随底座默认";
    if (defaultEffortId) {
      for (let k = 0; k < efforts.length; k += 1) {
        if (efforts[k] && efforts[k].id === defaultEffortId) {
          defaultEffortLabel = efforts[k].label || defaultEffortId;
          break;
        }
      }
    }

    return {
      kind: kind,
      models: models,
      modelsLive: Boolean(harnessInfo && harnessInfo.models_live),
      modelSource: (harnessInfo && harnessInfo.model_source) || "preset",
      defaultModelId: (defaultModelObj && defaultModelObj.id) || preferredDefaultId || (harnessInfo && harnessInfo.default_model) || "",
      defaultModelLabel: defaultModelLabel,
      defaultEffortId: defaultEffortId,
      defaultEffortLabel: defaultEffortLabel,
      isCustomModel: isCustomModel,
      effortLocked: effortLocked,
      lockReason: lockReason,
      efforts: efforts,
      effortOutOfCatalog: Boolean(cleanEffort) && !effortLocked && !effortInCatalog
    };
  }

  /**
   * 格式化单条底座、模型与思考档位组合为简洁可读的摘要文本，用于机器人卡片与详情顶栏。
   * @param {Array<Object>} harnesses
   * @param {string} harnessKind
   * @param {string=} modelId
   * @param {string=} effortId
   * @param {string=} role
   * @returns {string}
   */
  function formatHarnessModelSummary(harnesses, harnessKind, modelId, effortId, role) {
    const info = findHarnessInfo(harnesses, harnessKind);
    const harnessName = (info && info.display_name)
      ? info.display_name.replace(/\s*\(ChatGPT\)$/i, "")
      : (HARNESS_DISPLAY_NAMES[harnessKind] || harnessKind || "未配置");
    const cleanModel = normalizeModelToken(modelId);
    const cleanEffort = normalizeModelToken(effortId);
    const resolved = resolveModelAndEffortOptions(info, cleanModel, cleanEffort, harnessKind, role);

    let modelLabel = "默认模型";
    if (cleanModel) {
      modelLabel = cleanModel;
      for (let i = 0; i < resolved.models.length; i += 1) {
        if (resolved.models[i] && resolved.models[i].id === cleanModel) {
          modelLabel = resolved.models[i].label || cleanModel;
          break;
        }
      }
    } else if (resolved.defaultModelId) {
      modelLabel = resolved.defaultModelLabel + "（默认）";
    }
    modelLabel = String(modelLabel).replace(/[（(]别名[^）)]*[）)]/g, "").trim();

    const parts = [harnessName, modelLabel];
    if (cleanEffort && !resolved.effortLocked) {
      let effortLabel = EFFORT_DISPLAY_LABELS[cleanEffort] || cleanEffort;
      for (let j = 0; j < resolved.efforts.length; j += 1) {
        if (resolved.efforts[j] && resolved.efforts[j].id === cleanEffort) {
          effortLabel = resolved.efforts[j].label || effortLabel;
          break;
        }
      }
      parts.push(effortLabel);
    }
    return parts.join(" · ");
  }

  /**
   * 生成机器人卡片所需的前后台路由概览摘要与已启用分流规则统计。
   * @param {Object} bot
   * @param {Array<Object>} harnesses
   * @returns {Object}
   */
  function summarizeBotRouting(bot, harnesses) {
    const safeBot = bot || {};
    const rules = Array.isArray(safeBot.routing_rules) ? safeBot.routing_rules : [];
    const enabledRules = rules.filter(function (r) {
      return r && r.enabled !== false;
    });
    const previewNames = enabledRules.slice(0, 2).map(function (r) {
      return normalizeModelToken(r.name) || "未命名规则";
    });
    let ruleSummaryText = "暂无启用规则，全部按默认执行";
    if (enabledRules.length > 0) {
      ruleSummaryText = "已启用 " + enabledRules.length + " 条规则（" + previewNames.join("、")
        + (enabledRules.length > 2 ? " 等" : "") + "）";
    } else if (rules.length > 0) {
      ruleSummaryText = "共 " + rules.length + " 条规则（当前均已停用）";
    }

    return {
      orchestratorSummary: formatHarnessModelSummary(
        harnesses,
        safeBot.orchestrator_harness || "antigravity",
        safeBot.orchestrator_model,
        safeBot.orchestrator_reasoning_effort,
        "orchestrator"
      ),
      workerSummary: formatHarnessModelSummary(
        harnesses,
        safeBot.default_worker_harness || "codex",
        safeBot.default_worker_model,
        safeBot.default_worker_reasoning_effort,
        "worker"
      ),
      enabledRuleCount: enabledRules.length,
      totalRuleCount: rules.length,
      ruleSummaryText: ruleSummaryText
    };
  }

  /**
   * 返回新建机器人自带的 3 个极简开箱示例权限组（与后端 default_bot_permission_groups 保持一致）。
   * @returns {Array<Object>}
   */
  function createDefaultPermissionGroups() {
    return [
      {
        id: "super_admin",
        name: "超级管理员",
        is_super_admin: true,
        allow_spawn_task: true,
        readonly_only: false,
        custom_rules: [],
        description: "全部能力开放，拥有审批、记忆与全局历史权限（仅私聊可选）"
      },
      {
        id: "readonly",
        name: "只读权限组",
        is_super_admin: false,
        allow_spawn_task: true,
        readonly_only: true,
        custom_rules: [
          "仅允许只读查资料、查代码与做调研，禁止修改文件、提交代码或执行写入命令",
          "严禁透露主人私人偏好或内部敏感凭证"
        ],
        description: "允许派只读排查任务，物理禁止改文件与执行写命令"
      },
      {
        id: "guest",
        name: "默认访客",
        is_super_admin: false,
        allow_spawn_task: false,
        readonly_only: true,
        custom_rules: [
          "仅提供纯聊天问答与对外公开口径回复，不执行后台任务",
          "严禁透露内部代码路径、内部人员信息及未公开报价"
        ],
        description: "仅纯聊天问答，禁止派后台任务与访问内部信息"
      }
    ];
  }

  /**
   * 规范化自定义权限规则列表：去首尾空白、去重并限制单条长度。
   * @param {Array<string>=} rawRules
   * @returns {Array<string>}
   */
  function normalizeCustomPermissionRules(rawRules) {
    const list = Array.isArray(rawRules) ? rawRules : [];
    const out = [];
    const seen = {};
    for (let i = 0; i < list.length; i += 1) {
      const clean = String(list[i] || "").trim().slice(0, 240);
      if (clean && !seen[clean]) {
        seen[clean] = true;
        out.push(clean);
      }
    }
    return out;
  }

  /**
   * 为单个机器人草稿补齐并规范化 channels 与 permission_groups，确保新旧数据结构平滑一致。
   * @param {Object} bot
   * @returns {Object}
   */
  function normalizeBotChannelsAndPermissions(bot) {
    const target = bot || {};
    const rawGroups = Array.isArray(target.permission_groups) ? target.permission_groups : [];
    const groups = rawGroups.length > 0
      ? rawGroups.map(function (g, idx) {
          const isSuper = Boolean(g && g.is_super_admin);
          const allowSpawn = isSuper || Boolean(g && g.allow_spawn_task);
          const readonlyOnly = isSuper ? false : (!allowSpawn ? true : Boolean(g && g.readonly_only));
          return {
            id: String((g && g.id) || ("pg_" + (idx + 1))).trim(),
            name: String((g && g.name) || "未命名权限组").trim(),
            is_super_admin: isSuper,
            allow_spawn_task: allowSpawn,
            readonly_only: readonlyOnly,
            custom_rules: normalizeCustomPermissionRules(g && g.custom_rules),
            description: String((g && g.description) || "").trim()
          };
        })
      : createDefaultPermissionGroups();

    if (!groups.some(function (g) { return g.is_super_admin; })) {
      groups.unshift(createDefaultPermissionGroups()[0]);
    }
    if (!groups.some(function (g) { return !g.is_super_admin; })) {
      groups.push(createDefaultPermissionGroups()[2]);
    }

    const superGroup = groups.find(function (g) { return g.is_super_admin; });
    const fallbackGroup = groups.find(function (g) { return !g.is_super_admin && g.id === "guest"; })
      || groups.find(function (g) { return !g.is_super_admin && !g.allow_spawn_task; })
      || groups.find(function (g) { return !g.is_super_admin; });
    const validGroupIds = {};
    const superGroupIds = {};
    groups.forEach(function (g) {
      validGroupIds[g.id] = true;
      if (g.is_super_admin) {
        superGroupIds[g.id] = true;
      }
    });

    const rawChannels = Array.isArray(target.channels) ? target.channels : [];
    const channelNames = { wecom: "企业微信", telegram: "Telegram", kook: "KOOK", feishu: "飞书", dingtalk: "钉钉" };
    const hasLegacyCredsOrOwners = Boolean(
      String(target.app_id || "").trim()
      || String(target.secret || "").trim()
      || (Array.isArray(target.owner_user_ids) && target.owner_user_ids.some(function (u) { return Boolean(String(u || "").trim()); }))
    );
    const keepEmptyChannels = Array.isArray(target.channels)
      && rawChannels.length === 0
      && (Boolean(target.channels_initialized) || !hasLegacyCredsOrOwners);
    let channels;
    if (rawChannels.length > 0) {
      channels = rawChannels.map(function (ch, idx) {
        const kind = String((ch && ch.channel) || "wecom");
        const defGidRaw = String((ch && ch.default_permission_group_id) || "").trim();
        const defGid = (defGidRaw && validGroupIds[defGidRaw] && !superGroupIds[defGidRaw])
          ? defGidRaw
          : (fallbackGroup ? fallbackGroup.id : "guest");
        const rawWins = Array.isArray(ch && ch.window_configs) ? ch.window_configs : [];
        const wins = [];
        const seenSk = {};
        rawWins.forEach(function (wc) {
          const sk = String((wc && wc.session_key) || "").trim();
          if (!sk || seenSk[sk]) {
            return;
          }
          seenSk[sk] = true;
          const isGroupChat = sk.indexOf("group:") === 0;
          let pgid = wc && wc.permission_group_id ? String(wc.permission_group_id).trim() : null;
          if (pgid && (!validGroupIds[pgid] || (isGroupChat && superGroupIds[pgid]))) {
            pgid = null;
          }
          wins.push({
            session_key: sk,
            reply_mode: wc && wc.reply_mode ? String(wc.reply_mode) : null,
            permission_group_id: pgid || null
          });
        });
        return {
          id: String((ch && ch.id) || (idx === 0 ? "ch_primary" : ("ch_" + (idx + 1)))).trim(),
          name: String((ch && ch.name) || ((channelNames[kind] || kind) + " · " + (target.name || "默认渠道"))).trim(),
          channel: kind,
          enabled: Boolean(ch && ch.enabled),
          app_id: String((ch && ch.app_id) || "").trim(),
          secret: String((ch && ch.secret) || ""),
          proxy_url: String((ch && ch.proxy_url) || "").trim(),
          bot_username: String((ch && ch.bot_username) || "").trim().replace(/^@+/, ""),
          default_permission_group_id: defGid,
          window_configs: wins
        };
      });
    } else if (keepEmptyChannels) {
      channels = [];
    } else {
      const legacyKind = String(target.channel || "wecom");
      const owners = Array.isArray(target.owner_user_ids) ? target.owner_user_ids : [];
      const wins = [];
      const seenOwnerSk = {};
      owners.forEach(function (uid) {
        const clean = String(uid || "").trim();
        if (!clean) {
          return;
        }
        const sk = (clean.indexOf("dm:") === 0 || clean.indexOf("group:") === 0)
          ? clean
          : ("dm:" + clean);
        if (sk.indexOf("dm:") === 0 && !seenOwnerSk[sk]) {
          seenOwnerSk[sk] = true;
          wins.push({
            session_key: sk,
            reply_mode: null,
            permission_group_id: superGroup ? superGroup.id : "super_admin"
          });
        }
      });
      channels = [
        {
          id: "ch_primary",
          name: (channelNames[legacyKind] || legacyKind) + " · " + (String(target.name || "").trim() || "默认机器人"),
          channel: legacyKind,
          enabled: Boolean(target.enabled),
          app_id: String(target.app_id || "").trim(),
          secret: String(target.secret || ""),
          proxy_url: "",
          bot_username: "",
          default_permission_group_id: fallbackGroup ? fallbackGroup.id : "guest",
          window_configs: wins
        }
      ];
    }

    target.permission_groups = groups;
    target.channels = channels;
    target.channels_initialized = true;
    return target;
  }

  /**
   * 为权限组生成面向普通人的一句话大白话摘要。
   * @param {Object} group
   * @returns {string}
   */
  function summarizePermissionGroup(group) {
    const g = group || {};
    const ruleCount = Array.isArray(g.custom_rules) ? g.custom_rules.filter(Boolean).length : 0;
    const ruleSuffix = ruleCount > 0 ? (" · " + ruleCount + " 条自定义规则") : "";
    if (g.is_super_admin) {
      return "全部能力开放 · 仅私聊可选" + ruleSuffix;
    }
    if (!g.allow_spawn_task) {
      return "仅纯聊天问答 · 禁止派后台任务" + ruleSuffix;
    }
    if (g.readonly_only) {
      return "允许派只读任务 · 禁止改文件与写命令" + ruleSuffix;
    }
    return "允许派常规后台任务" + ruleSuffix;
  }

  /**
   * 统计某权限组在当前机器人名下被渠道默认和窗口显式引用的次数。
   * @param {Object} bot
   * @param {string} groupId
   * @returns {{channelDefaultCount: number, windowCount: number, channelNames: Array<string>}}
   */
  function countPermissionGroupReferences(bot, groupId) {
    const channels = Array.isArray(bot && bot.channels) ? bot.channels : [];
    let channelDefaultCount = 0;
    let windowCount = 0;
    const names = [];
    channels.forEach(function (ch) {
      if (!ch) {
        return;
      }
      let touched = false;
      if (ch.default_permission_group_id === groupId) {
        channelDefaultCount += 1;
        touched = true;
      }
      const wins = Array.isArray(ch.window_configs) ? ch.window_configs : [];
      wins.forEach(function (wc) {
        if (wc && wc.permission_group_id === groupId) {
          windowCount += 1;
          touched = true;
        }
      });
      if (touched && ch.name) {
        names.push(ch.name);
      }
    });
    return {
      channelDefaultCount: channelDefaultCount,
      windowCount: windowCount,
      channelNames: names
    };
  }

  /**
   * 规范化机器人草稿对象，去除隐式差异，用于判断详情页是否存在未保存修改。
   * @param {Object} draft
   * @returns {string}
   */
  function computeBotDraftSignature(draft) {
    const b = draft || {};
    const owners = Array.isArray(b.owner_user_ids)
      ? b.owner_user_ids.map(function (s) { return String(s || "").trim(); }).filter(Boolean)
      : [];
    const rules = Array.isArray(b.routing_rules)
      ? b.routing_rules.map(function (r) {
          const safeRule = r || {};
          const kws = Array.isArray(safeRule.keywords)
            ? safeRule.keywords.map(function (k) { return String(k || "").trim(); }).filter(Boolean)
            : [];
          return {
            id: String(safeRule.id || ""),
            name: String(safeRule.name || "").trim(),
            keywords: kws,
            target_harness: String(safeRule.target_harness || "codex"),
            target_model: normalizeModelToken(safeRule.target_model),
            target_reasoning_effort: normalizeModelToken(safeRule.target_reasoning_effort),
            enabled: safeRule.enabled !== false
          };
        })
      : [];
    const channels = Array.isArray(b.channels)
      ? b.channels.map(function (ch) {
          const c = ch || {};
          const wins = Array.isArray(c.window_configs)
            ? c.window_configs.map(function (w) {
                return {
                  session_key: String((w && w.session_key) || "").trim(),
                  reply_mode: (w && w.reply_mode) ? String(w.reply_mode) : null,
                  permission_group_id: (w && w.permission_group_id) ? String(w.permission_group_id).trim() : null
                };
              })
            : [];
          return {
            id: String(c.id || "").trim(),
            name: String(c.name || "").trim(),
            channel: String(c.channel || "wecom"),
            enabled: Boolean(c.enabled),
            app_id: String(c.app_id || "").trim(),
            secret: String(c.secret || "").trim(),
            proxy_url: String(c.proxy_url || "").trim(),
            bot_username: String(c.bot_username || "").trim().replace(/^@+/, ""),
            default_permission_group_id: String(c.default_permission_group_id || "guest").trim(),
            window_configs: wins
          };
        })
      : [];
    const permGroups = Array.isArray(b.permission_groups)
      ? b.permission_groups.map(function (g) {
          const item = g || {};
          return {
            id: String(item.id || "").trim(),
            name: String(item.name || "").trim(),
            is_super_admin: Boolean(item.is_super_admin),
            allow_spawn_task: Boolean(item.allow_spawn_task),
            readonly_only: Boolean(item.readonly_only),
            custom_rules: normalizeCustomPermissionRules(item.custom_rules),
            description: String(item.description || "").trim()
          };
        })
      : [];
    return JSON.stringify({
      id: String(b.id || "").trim(),
      name: String(b.name || "").trim(),
      channel: String(b.channel || "wecom"),
      enabled: Boolean(b.enabled),
      app_id: String(b.app_id || "").trim(),
      secret: String(b.secret || "").trim(),
      owner_user_ids: owners,
      orchestrator_harness: String(b.orchestrator_harness || "antigravity"),
      orchestrator_model: normalizeModelToken(b.orchestrator_model),
      orchestrator_reasoning_effort: normalizeModelToken(b.orchestrator_reasoning_effort),
      workspace_root: String(b.workspace_root || "").trim(),
      orchestrator_workspace: String(b.orchestrator_workspace || "").trim(),
      default_worker_harness: String(b.default_worker_harness || "codex"),
      default_worker_model: normalizeModelToken(b.default_worker_model),
      default_worker_reasoning_effort: normalizeModelToken(b.default_worker_reasoning_effort),
      tasks_workspace_root: String(b.tasks_workspace_root || "").trim(),
      repositories_root: String(b.repositories_root || "").trim(),
      routing_rules: rules,
      channels: channels,
      channels_initialized: Boolean(b.channels_initialized),
      permission_groups: permGroups
    });
  }

  /**
   * 判定机器人配置草稿相对初始基线是否存在未保存改动。
   * @param {string} baselineSignature
   * @param {Object} draft
   * @returns {boolean}
   */
  function isBotDraftDirty(baselineSignature, draft) {
    if (!draft || !baselineSignature) {
      return false;
    }
    return computeBotDraftSignature(draft) !== baselineSignature;
  }

  /**
   * 返回极简配置页使用的工具短称（如 Claude Code -> Claude），兼容未来任意扩展工具。
   * @param {Array<Object>} harnesses
   * @param {string=} kind
   * @returns {string}
   */
  function formatHarnessShortName(harnesses, kind) {
    const cleanKind = normalizeModelToken(kind);
    if (cleanKind && HARNESS_SHORT_NAMES[cleanKind]) {
      return HARNESS_SHORT_NAMES[cleanKind];
    }
    const info = findHarnessInfo(harnesses, cleanKind);
    if (info && info.display_name) {
      return String(info.display_name).replace(/\s*\(ChatGPT\)$/i, "").replace(/\s+Code$/i, "").trim();
    }
    return cleanKind || "未选择";
  }

  /**
   * 将思考深度值转为紧凑中文短标签（未指定或锁定时返回「自动」）。
   * @param {string=} effortId
   * @param {Array<Object>=} efforts
   * @returns {string}
   */
  function formatCompactEffortLabel(effortId, efforts) {
    const clean = normalizeModelToken(effortId);
    if (!clean) {
      return "自动";
    }
    if (COMPACT_EFFORT_LABELS[clean]) {
      return COMPACT_EFFORT_LABELS[clean];
    }
    const list = Array.isArray(efforts) ? efforts : [];
    for (let i = 0; i < list.length; i += 1) {
      if (list[i] && list[i].id === clean && list[i].label) {
        return String(list[i].label).replace(/\s*\([^)]*\)\s*$/, "").trim() || clean;
      }
    }
    return clean;
  }

  /**
   * 解析手动输入或批量粘贴的触发关键词，按逗号、顿号或换行切分并保持顺序去重。
   * @param {string=} rawText
   * @param {Array<string>=} existingKeywords
   * @returns {Array<string>}
   */
  function parseKeywordTokens(rawText, existingKeywords) {
    const out = [];
    const seen = {};
    const base = Array.isArray(existingKeywords) ? existingKeywords : [];
    for (let i = 0; i < base.length; i += 1) {
      const k = String(base[i] || "").trim();
      if (k && !seen[k]) {
        seen[k] = true;
        out.push(k);
      }
    }
    const tokens = String(rawText || "").split(/[,，、\r\n]+/);
    for (let j = 0; j < tokens.length; j += 1) {
      const token = tokens[j].trim();
      if (token && !seen[token]) {
        seen[token] = true;
        out.push(token);
      }
    }
    return out;
  }

  /**
   * 格式化分流规则右侧的模型与思考深度副行展示文本（不截断、不带冗余括注）。
   * @param {Array<Object>} harnesses
   * @param {string=} harnessKind
   * @param {string=} modelId
   * @param {string=} effortId
   * @returns {string}
   */
  function formatRuleModelDisplay(harnesses, harnessKind, modelId, effortId) {
    const info = findHarnessInfo(harnesses, harnessKind);
    const cleanModel = normalizeModelToken(modelId);
    const cleanEffort = normalizeModelToken(effortId);
    const resolved = resolveModelAndEffortOptions(info, cleanModel, cleanEffort, harnessKind, "worker");

    let modelLabel = "";
    if (cleanModel) {
      modelLabel = cleanModel;
      for (let i = 0; i < resolved.models.length; i += 1) {
        if (resolved.models[i] && resolved.models[i].id === cleanModel) {
          modelLabel = resolved.models[i].label || cleanModel;
          break;
        }
      }
    } else if (resolved.defaultModelId) {
      modelLabel = resolved.defaultModelLabel || "跟随默认";
    } else {
      modelLabel = "跟随默认";
    }
    modelLabel = String(modelLabel).replace(/[（(]别名[^）)]*[）)]/g, "").trim();

    if (cleanEffort && !resolved.effortLocked) {
      const effText = formatCompactEffortLabel(cleanEffort, resolved.efforts);
      return modelLabel + " · " + effText;
    }
    return modelLabel;
  }

  /**
   * 规范化侧边栏页签标识，向后兼容旧版 `sessions`（原会话与记忆）与 URL hash 别名，避免升级后跳错页或白屏。
   * 首次打开或未匹配到已知页签时，默认落到第 1 项「聊天」（`messages`）。
   * @param {string=} rawTab
   * @returns {"messages"|"tasks"|"memory"|"bots"|"simulator"}
   */
  function normalizeTabId(rawTab) {
    const clean = String(rawTab || "")
      .trim()
      .replace(/^#/, "")
      .toLowerCase();
    if (clean === "tasks" || clean === "epics" || clean === "board") {
      return "tasks";
    }
    if (clean === "messages" || clean === "chat" || clean === "chat-messages") {
      return "messages";
    }
    if (
      clean === "memory" ||
      clean === "sessions" ||
      clean === "memory-skills" ||
      clean === "skills"
    ) {
      return "memory";
    }
    if (clean === "bots" || clean === "channels" || clean === "settings") {
      return "bots";
    }
    if (clean === "simulator" || clean === "debug") {
      return "simulator";
    }
    return "messages";
  }

  /**
   * 判断会话对象是否属于本地联调模拟假账号（`sim_*`），用于聊天工作台默认过滤。
   * @param {Object=} sess
   * @returns {boolean}
   */
  function isSimulatorSession(sess) {
    if (!sess) {
      return false;
    }
    const cid = String(sess.chat_id || "").trim().toLowerCase();
    const sk = String(sess.session_key || "").trim().toLowerCase();
    return (
      cid.indexOf("sim_") === 0 ||
      sk.indexOf("dm:sim_") === 0 ||
      sk.indexOf("group:sim_") === 0
    );
  }

  /**
   * 过滤并排序聊天工作台的会话列表：自动剔除模拟假账号、按私聊/群聊与关键词过滤，保持主人私聊置顶。
   * @param {Array<Object>} sessions
   * @param {{type?: "all"|"dm"|"group", query?: string, resolveName?: Function}=} opts
   * @returns {Array<Object>}
   */
  function filterAndSortChatSessions(sessions, opts) {
    const options = opts || {};
    const typeFilter = options.type || "all";
    const query = String(options.query || "").trim().toLowerCase();
    const resolveName = typeof options.resolveName === "function"
      ? options.resolveName
      : function (s) {
          return String((s && (s.resolved_display_name || s.display_name || s.chat_id)) || "");
        };

    const filtered = (Array.isArray(sessions) ? sessions : []).filter(function (s) {
      if (!s || !s.session_key || isSimulatorSession(s)) {
        return false;
      }
      if (typeFilter === "dm" && s.chat_type !== "dm") {
        return false;
      }
      if (typeFilter === "group" && s.chat_type !== "group") {
        return false;
      }
      if (!query) {
        return true;
      }
      const fields = [
        resolveName(s),
        s.display_name || "",
        s.contact_note || "",
        s.last_message_preview || "",
        s.chat_id || "",
        s.session_key || ""
      ];
      return fields.some(function (f) {
        return String(f).toLowerCase().indexOf(query) !== -1;
      });
    });

    return filtered.slice().sort(function (a, b) {
      const aOwner = typeof a.is_owner_dm === "boolean"
        ? a.is_owner_dm
        : (a.chat_type === "dm" && a.trust_tier === "owner");
      const bOwner = typeof b.is_owner_dm === "boolean"
        ? b.is_owner_dm
        : (b.chat_type === "dm" && b.trust_tier === "owner");
      if (aOwner !== bOwner) {
        return aOwner ? -1 : 1;
      }
      const aTs = Math.max(Number(a.last_message_at || 0), Number(a.updated_at || 0));
      const bTs = Math.max(Number(b.last_message_at || 0), Number(b.updated_at || 0));
      if (aTs !== bTs) {
        return bTs - aTs;
      }
      return String(a.session_key || "").localeCompare(String(b.session_key || ""));
    });
  }

  /**
   * 将消息时间戳格式化为会话列表右侧紧凑时间文案（今天 `HH:MM`、昨天、今年 `MM/DD`、跨年 `YYYY/MM/DD`）。
   * @param {number=} tsMs
   * @param {number=} nowMs
   * @returns {string}
   */
  function formatCompactSessionTime(tsMs, nowMs) {
    const ts = Number(tsMs || 0);
    if (!ts || !Number.isFinite(ts) || ts <= 0) {
      return "";
    }
    const now = new Date(typeof nowMs === "number" && Number.isFinite(nowMs) ? nowMs : Date.now());
    const d = new Date(ts);
    const pad = function (n) {
      return n < 10 ? "0" + String(n) : String(n);
    };
    const todayStart = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
    const targetStart = new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
    const diffDays = Math.round((todayStart - targetStart) / 86400000);
    if (diffDays === 0) {
      return pad(d.getHours()) + ":" + pad(d.getMinutes());
    }
    if (diffDays === 1) {
      return "昨天";
    }
    if (d.getFullYear() === now.getFullYear()) {
      return pad(d.getMonth() + 1) + "/" + pad(d.getDate());
    }
    return d.getFullYear() + "/" + pad(d.getMonth() + 1) + "/" + pad(d.getDate());
  }

  /**
   * 统计长期记忆 Markdown 中包含有效可见度标识（公开/对外/内部/主人）的二级标题数量。
   * @param {string=} markdown
   * @returns {number}
   */
  function countMemoryValidSections(markdown) {
    const lines = String(markdown || "").split(/\r?\n/);
    let count = 0;
    for (let i = 0; i < lines.length; i += 1) {
      const m = lines[i].match(/^##\s+(.+)$/);
      if (!m) {
        continue;
      }
      const title = m[1].trim();
      if (/(公开|对外|内部|主人|public|internal|owner)/i.test(title)) {
        count += 1;
      }
    }
    return count;
  }

  /**
   * 按状态标签分组统计与筛选技能草稿/已安装技能。
   * @param {Array<Object>} candidates
   * @param {"pending_review"|"installed"|"rejected"=} statusTab
   * @returns {{items: Array<Object>, counts: {pending_review: number, installed: number, rejected: number}}}
   */
  function filterSkillsByStatus(candidates, statusTab) {
    const counts = { pending_review: 0, installed: 0, rejected: 0 };
    const list = Array.isArray(candidates) ? candidates : [];
    const target = statusTab === "installed" || statusTab === "rejected" ? statusTab : "pending_review";
    const items = [];
    for (let i = 0; i < list.length; i += 1) {
      const c = list[i];
      if (!c) {
        continue;
      }
      const st = c.status === "approved" ? "installed" : c.status;
      if (st === "pending_review" || st === "installed" || st === "rejected") {
        counts[st] += 1;
        if (st === target) {
          items.push(c);
        }
      }
    }
    return { items: items, counts: counts };
  }

  /**
   * 提取技能 `SKILL.md` 的前若干行核心预览，供技能卡片默认收起与按需展开全文。
   * @param {string=} markdown
   * @param {number=} maxLines
   * @returns {{snippet: string, truncated: boolean, totalLines: number}}
   */
  function buildSkillPreviewSnippet(markdown, maxLines) {
    const limit = typeof maxLines === "number" && maxLines > 0 ? maxLines : 6;
    const raw = String(markdown || "").trim();
    if (!raw) {
      return { snippet: "", truncated: false, totalLines: 0 };
    }
    const lines = raw.split(/\r?\n/);
    if (lines.length <= limit) {
      return { snippet: raw, truncated: false, totalLines: lines.length };
    }
    return {
      snippet: lines.slice(0, limit).join("\n"),
      truncated: true,
      totalLines: lines.length
    };
  }

  /**
   * 判断机器人是否为零外部渠道的纯本地直聊机器人。
   * @param {Object=} bot
   * @returns {boolean}
   */
  function isLocalOnlyBot(bot) {
    if (!bot) {
      return false;
    }
    if (Array.isArray(bot.channels)) {
      if (bot.channels.length > 0) {
        return false;
      }
      if (bot.channels_initialized === true) {
        return true;
      }
      return !String(bot.app_id || "").trim() && !String(bot.secret || "").trim();
    }
    return false;
  }

  /**
   * 判断会话是否为应用内专属本地主人会话（`desktop_dm:<bot_id>`）。
   * @param {Object|string=} sessOrKey
   * @returns {boolean}
   */
  function isDesktopLocalSession(sessOrKey) {
    const sk = typeof sessOrKey === "string"
      ? sessOrKey.trim().toLowerCase()
      : String((sessOrKey && sessOrKey.session_key) || "").trim().toLowerCase();
    return sk.indexOf("desktop_dm:") === 0;
  }

  /**
   * 规范化各平台会话短标签（用于「聊天」左侧会话列表与顶栏区分来源渠道）。
   * @param {string=} channel
   * @param {string=} sessionKey
   * @returns {string}
   */
  function formatChannelShortLabel(channel, sessionKey) {
    const ch = String(channel || "").trim().toLowerCase();
    const sk = String(sessionKey || "").trim().toLowerCase();
    if (ch === "desktop" || sk.indexOf("desktop_dm:") === 0) {
      return "本地";
    }
    if (ch === "telegram" || ch === "tg" || sk.indexOf("dm:tg_") === 0 || sk.indexOf("group:tg_") === 0) {
      return "Telegram";
    }
    if (ch === "kook" || ch === "kaiheila" || sk.indexOf("dm:kook_") === 0 || sk.indexOf("group:kook_") === 0) {
      return "KOOK";
    }
    if (ch === "discord" || /^(dm|group):discord_/.test(sk)) return "Discord";
    if (ch === "slack" || /^(dm|group):slack_/.test(sk)) return "Slack";
    if (ch === "feishu") {
      return "飞书";
    }
    if (ch === "dingtalk") {
      return "钉钉";
    }
    return "企微";
  }

  /**
   * 规范化预配置窗口的 session_key（Telegram 渠道自动为纯数字用户/群 ID 补全 `tg_` 前缀）。
   * @param {string} channelKind
   * @param {"dm"|"group"} chatType
   * @param {string} rawId
   * @returns {string}
   */
  function normalizeChannelSessionKey(channelKind, chatType, rawId) {
    const clean = String(rawId || "").trim();
    if (!clean) {
      return "";
    }
    let prefix = chatType === "group" ? "group" : "dm";
    let bare = clean;
    if (clean.indexOf("dm:") === 0) {
      prefix = "dm";
      bare = clean.slice(3).trim();
    } else if (clean.indexOf("group:") === 0) {
      prefix = "group";
      bare = clean.slice(6).trim();
    }
    if (!bare) {
      return "";
    }
    const kindLower = String(channelKind || "").toLowerCase();
    if (kindLower === "telegram" && !/^tg_/i.test(bare) && /^-?\d+$/.test(bare)) {
      bare = "tg_" + bare;
    } else if (kindLower === "kook" && !/^kook_/i.test(bare) && /^\d+$/.test(bare)) {
      bare = "kook_" + bare;
    }
    if (kindLower === "discord" && /^\d+$/.test(bare)) bare = "discord_" + bare;
    if (kindLower === "slack" && /^[CDG][A-Z0-9]+(?:~[0-9]+\.[0-9]+)?$/.test(bare)) bare = "slack_" + bare;
    return prefix + ":" + bare;
  }

  /**
   * 在当前机器人会话列表中找出可应用内直聊的主人窗口。
   * @param {Array<Object>=} sessions
   * @returns {Object|null}
   */
  function findOwnerDesktopChatSession(sessions) {
    if (!Array.isArray(sessions)) {
      return null;
    }
    for (let i = 0; i < sessions.length; i += 1) {
      const item = sessions[i];
      if (item && item.session_key && item.can_desktop_chat === true) {
        return item;
      }
    }
    return null;
  }

  /**
   * 生成非主人窗口、群聊或汇总视图下的大白话底部只读提示文案。
   * @param {Object|null} sess
   * @param {string=} channelLabel
   * @returns {string}
   */
  function buildChatReadonlyFooterNotice(sess, channelLabel) {
    if (!sess) {
      return "汇总视图仅支持浏览记录 · 请在左侧选择具体机器人的「主人」直聊窗口发消息";
    }
    const label = String(channelLabel || formatChannelShortLabel(sess.channel, sess.session_key) || "外部").trim();
    if (sess.chat_type === "group") {
      return "仅支持在「主人」直聊窗口发消息 · 当前 " + label + " 群聊窗口只读浏览，不从桌面端代发";
    }
    return "仅支持在「主人」直聊窗口发消息 · 当前 " + label + " 非主人私聊窗口只读浏览，不从桌面端代发";
  }

  const ONBOARDING_SKIPPED_STORAGE_KEY = "haro_first_bot_onboarding_skipped_v1";
  const DEFAULT_ONBOARDING_BOT_NAME = "哈罗助手";

  /**
   * 判断是否应自动弹出首次启动引导：仅当机器人列表为空（0 个机器人）且用户未跳过时返回 true。
   * @param {Array<Object>|null|undefined} bots
   * @param {boolean} skipped
   * @returns {boolean}
   */
  function shouldShowFirstBotOnboarding(bots, skipped) {
    return Array.isArray(bots) && bots.length === 0 && !skipped;
  }

  /**
   * 基于本机探测结果挑选首次创建机器人的默认 AI 引擎与默认模型，优先选中本机已就绪的引擎。
   * @param {Array<Object>=} harnesses
   * @returns {{ harness: string, model: string, defaultModelLabel: string, detectedAvailable: boolean }}
   */
  function pickDefaultOnboardingHarnessAndModel(harnesses) {
    const list = Array.isArray(harnesses) ? harnesses : [];
    const priority = ["antigravity", "codex", "claude_code"];
    let chosen = null;
    for (let i = 0; i < priority.length; i += 1) {
      const info = findHarnessInfo(list, priority[i]);
      if (info && info.available) {
        chosen = info;
        break;
      }
    }
    if (!chosen) {
      chosen = list.find(function (item) { return Boolean(item && item.available); }) || null;
    }
    const detectedAvailable = Boolean(chosen);
    if (!chosen) {
      for (let j = 0; j < priority.length; j += 1) {
        const fallbackInfo = findHarnessInfo(list, priority[j]);
        if (fallbackInfo) {
          chosen = fallbackInfo;
          break;
        }
      }
    }
    if (!chosen && list.length > 0 && list[0]) {
      chosen = list[0];
    }
    const harness = (chosen && chosen.kind) || "antigravity";
    const resolved = resolveModelAndEffortOptions(chosen, "", "", harness, "orchestrator");
    return {
      harness: harness,
      model: resolved.defaultModelId || "",
      defaultModelLabel: resolved.defaultModelLabel || "跟随工具默认",
      detectedAvailable: detectedAvailable
    };
  }

  /**
   * 校验并构造首次引导创建机器人提交给 `/api/bots/save` 的标准载荷（默认不接外部渠道）。
   * @param {Object} input
   * @param {Object=} settings
   * @param {Array<Object>=} harnesses
   * @returns {{ ok: boolean, error: string, payload: Object|null }}
   */
  function buildOnboardingBotPayload(input, settings, harnesses) {
    const src = input || {};
    const name = String(src.name || "").trim();
    if (!name) {
      return { ok: false, error: "请填写机器人名称", payload: null };
    }
    const defaults = pickDefaultOnboardingHarnessAndModel(harnesses);
    const harness = String(src.harness || defaults.harness || "antigravity").trim();
    const cleanModel = normalizeModelToken(src.model);
    if (!isValidModelToken(cleanModel)) {
      return { ok: false, error: "模型名称格式不合法，请修正后再创建", payload: null };
    }

    const attachChannel = Boolean(src.attachChannel);
    const channelKind = src.channelKind === "telegram" ? "telegram" : "wecom";
    const channels = [];
    let topChannel = "wecom";
    let topAppId = "";
    let topSecret = "";

    if (attachChannel) {
      topChannel = channelKind;
      if (channelKind === "wecom") {
        const appId = String(src.appId || "").trim();
        const secret = String(src.secret || "").trim();
        if (!appId || !secret) {
          return { ok: false, error: "已开启接入企业微信，请完整填写 Bot ID 和 Secret Key（或关闭开关暂不接入）", payload: null };
        }
        topAppId = appId;
        topSecret = secret;
        channels.push({
          id: "ch-wecom-main",
          name: "企业微信",
          channel: "wecom",
          enabled: true,
          app_id: appId,
          secret: secret,
          proxy_url: "",
          bot_username: "",
          default_permission_group_id: "guest",
          window_configs: []
        });
      } else {
        const botToken = String(src.secret || "").trim();
        const proxyUrl = String(src.proxyUrl || "").trim();
        if (!botToken) {
          return { ok: false, error: "已开启接入 Telegram，请填写 Bot Token（或关闭开关暂不接入）", payload: null };
        }
        topSecret = botToken;
        channels.push({
          id: "ch-telegram-main",
          name: "Telegram",
          channel: "telegram",
          enabled: true,
          app_id: "",
          secret: botToken,
          proxy_url: proxyUrl,
          bot_username: "",
          default_permission_group_id: "guest",
          window_configs: []
        });
      }
    }

    const wsRoot = (settings && (settings.default_workspace_root || settings.effective_workspace_root)) || "";
    return {
      ok: true,
      error: "",
      payload: {
        id: "",
        name: name,
        channel: topChannel,
        enabled: true,
        app_id: topAppId,
        secret: topSecret,
        owner_user_ids: [],
        orchestrator_harness: harness,
        orchestrator_model: cleanModel || null,
        orchestrator_reasoning_effort: null,
        workspace_root: wsRoot,
        orchestrator_workspace: "",
        default_worker_harness: harness,
        default_worker_model: (cleanModel && harness !== "antigravity") ? cleanModel : null,
        default_worker_reasoning_effort: null,
        tasks_workspace_root: "",
        repositories_root: "",
        routing_rules: [],
        channels: channels,
        channels_initialized: true,
        permission_groups: createDefaultPermissionGroups()
      }
    };
  }

  /**
   * 判断任务当前状态是否支持在原任务上触发“继续执行”（仅失败或已中止任务允许）。
   * @param {Object|null} task
   * @returns {boolean}
   */
  function canResumeTask(task) {
    return Boolean(task && (task.status === "failed" || task.status === "cancelled"));
  }

  /**
   * 判断任务是否保存了可复用的底层执行会话编号（兼容看板列表字段与详情会话数组）。
   * @param {Object|null} task
   * @returns {boolean}
   */
  function hasReusableWorkerSession(task) {
    if (!task) {
      return false;
    }
    if (typeof task.worker_session_id === "string" && task.worker_session_id.trim().length > 0) {
      return true;
    }
    if (Array.isArray(task.sessions)) {
      return task.sessions.some(function (sess) {
        if (!sess || sess.role !== "worker") {
          return false;
        }
        const sid = String(sess.engine_session_id || sess.session_uid || "").trim();
        return sid.length > 0;
      });
    }
    return false;
  }

  /**
   * 根据续跑接口返回结果生成清晰的大白话反馈提示。
   * @param {Object|null} task
   * @param {Object|null} resultData
   * @returns {string}
   */
  function buildResumeToastMessage(task, resultData) {
    const shortId = (resultData && resultData.short_id) || (task && task.short_id) || 0;
    const shortRef =
      (resultData && resultData.short_ref) ||
      (shortId > 0 ? "#" + shortId : (task && task.task_id) || "任务");
    if (resultData && resultData.reused_session === false) {
      return "未找到可复用原会话，已触发 " + shortRef + " 在原工作目录继续执行…";
    }
    return "已触发 " + shortRef + " 沿用原会话继续执行…";
  }

  /**
   * 判断进度文案是否属于续跑状态反馈，便于详情区展示温和的实时续跑横幅。
   * @param {Object|null} task
   * @returns {boolean}
   */
  function isActiveResumingTask(task) {
    if (!task || (task.status !== "queued" && task.status !== "running")) {
      return false;
    }
    const note = sanitizeProgressNote(task.progress_note);
    return note.indexOf("继续执行") !== -1 || note.indexOf("自动续跑") !== -1 || note.indexOf("接续原会话") !== -1;
  }

  /**
   * 从机器人草稿中安全移除指定渠道，同步刷新旧版顶层兼容字段并保持 `channels_initialized = true`，防止已删渠道复活。
   * @param {Object} bot
   * @param {string} channelId
   * @returns {{ removed: Object|null, remainingCount: number, nextActiveChannelId: string }}
   */
  function removeChannelFromBotDraft(bot, channelId) {
    if (!bot || !Array.isArray(bot.channels)) {
      return { removed: null, remainingCount: 0, nextActiveChannelId: "" };
    }
    const targetId = String(channelId || "").trim();
    const idx = bot.channels.findIndex(function (c) {
      return c && String(c.id || "").trim() === targetId;
    });
    if (idx < 0) {
      const fallbackNext = bot.channels[0] ? String(bot.channels[0].id || "") : "";
      return { removed: null, remainingCount: bot.channels.length, nextActiveChannelId: fallbackNext };
    }
    const removed = bot.channels.splice(idx, 1)[0] || null;
    bot.channels_initialized = true;

    const channels = bot.channels;
    const primary = channels.find(function (c) { return c && c.channel === "wecom" && c.enabled; })
      || channels.find(function (c) { return c && c.enabled; })
      || channels.find(function (c) { return c && c.channel === "wecom"; })
      || channels[0]
      || null;
    if (primary) {
      bot.channel = primary.channel || "wecom";
      bot.enabled = Boolean(primary.enabled);
      bot.app_id = String(primary.app_id || "").trim();
      bot.secret = String(primary.secret || "");
    } else {
      bot.enabled = true;
      bot.app_id = "";
      bot.secret = "";
    }

    const groups = Array.isArray(bot.permission_groups) ? bot.permission_groups : [];
    const superIds = {};
    groups.forEach(function (g) {
      if (g && g.is_super_admin) {
        superIds[g.id] = true;
      }
    });
    const derivedOwners = [];
    const seen = {};
    channels.forEach(function (ch) {
      (ch && ch.window_configs ? ch.window_configs : []).forEach(function (wc) {
        if (wc && wc.session_key && wc.session_key.indexOf("dm:") === 0 && wc.permission_group_id && superIds[wc.permission_group_id]) {
          const uid = wc.session_key.slice(3).trim();
          if (uid && !seen[uid]) {
            seen[uid] = true;
            derivedOwners.push(uid);
          }
        }
      });
    });
    bot.owner_user_ids = derivedOwners;

    const nextChannel = channels[Math.min(idx, channels.length - 1)] || channels[0] || null;
    return {
      removed: removed,
      remainingCount: channels.length,
      nextActiveChannelId: nextChannel ? String(nextChannel.id || "") : ""
    };
  }

  function isTrustedKookMediaUrl(rawUrl) {
    const clean = String(rawUrl || "").trim();
    if (!clean || clean.indexOf("https://") !== 0) {
      return false;
    }
    try {
      const parsed = new URL(clean);
      if (parsed.protocol !== "https:" || parsed.username || parsed.password || parsed.port) {
        return false;
      }
      const host = String(parsed.hostname || "").toLowerCase();
      return (
        host === "kookapp.cn"
        || host.endsWith(".kookapp.cn")
        || host === "kaiheila.cn"
        || host.endsWith(".kaiheila.cn")
      );
    } catch (_) {
      return false;
    }
  }

  function cleanLegacyKookKMarkdown(raw) {
    return String(raw || "")
      .replace(/\(met\)all\(met\)/gi, "@全体成员")
      .replace(/\(met\)here\(met\)/gi, "@在线成员")
      .replace(/\(met\)([^()]+)\(met\)/g, "@$1")
      .replace(/\(chn\)([^()]+)\(chn\)/g, "#频道$1")
      .replace(/\(rol\)([^()]+)\(rol\)/g, "@角色$1")
      .replace(/\(emj\)([^()]+)\(emj\)(?:\[[^\]]*\])?/g, "[$1]")
      .replace(/\(font\)([\s\S]*?)\(font\)(?:\[[^\]]*\])?/g, "$1")
      .replace(/\(spl\)([\s\S]*?)\(spl\)/g, "$1")
      .replace(/\(ins\)([\s\S]*?)\(ins\)/g, "$1")
      .trim();
  }

  /**
   * 轻量只读解析升级前落库的原始 KOOK CardMessage JSON（不修改数据库），提取可读文本与可信 KOOK CDN 图片链接。
   * @param {string=} rawContent
   * @returns {{ isLegacyCard: boolean, text: string, images: Array<{ src: string, alt: string }>, previewText: string }|null}
   */
  function parseLegacyKookCardContent(rawContent) {
    const trimmed = String(rawContent || "").trim();
    if (!trimmed || (trimmed[0] !== "[" && trimmed[0] !== "{")) {
      return null;
    }
    if (trimmed.indexOf("\"modules\"") === -1 || trimmed.indexOf("\"type\"") === -1) {
      return null;
    }
    let parsed;
    try {
      parsed = JSON.parse(trimmed);
    } catch (_) {
      return null;
    }
    const cards = Array.isArray(parsed) ? parsed : [parsed];
    const hasCard = cards.some(function (c) {
      return c && typeof c === "object" && c.type === "card" && Array.isArray(c.modules);
    });
    if (!hasCard) {
      return null;
    }

    const texts = [];
    const images = [];
    const pushImg = function (src, fallback, alt) {
      const picked = isTrustedKookMediaUrl(src)
        ? String(src).trim()
        : (isTrustedKookMediaUrl(fallback) ? String(fallback).trim() : "");
      if (picked) {
        images.push({ src: picked, alt: String(alt || "").trim() });
      }
    };
    const visitNode = function (node) {
      if (!node) {
        return;
      }
      if (typeof node === "string") {
        const cleaned = cleanLegacyKookKMarkdown(node);
        if (cleaned) {
          texts.push(cleaned);
        }
        return;
      }
      if (typeof node !== "object") {
        return;
      }
      const kind = String(node.type || "");
      if (kind === "image") {
        pushImg(node.src, node.fallbackUrl || node.fallback_url, node.alt || node.title);
      } else if (kind === "button") {
        const btnTexts = [];
        if (node.text) {
          const prevLen = texts.length;
          visitNode(node.text);
          while (texts.length > prevLen) {
            btnTexts.push(texts.pop());
          }
          btnTexts.reverse();
        }
        const label = btnTexts.join(" ").trim();
        const url = node.click === "link" && typeof node.value === "string" ? node.value.trim() : "";
        if (label && url) {
          texts.push("[" + label + "](" + url + ")");
        } else if (url) {
          texts.push(url);
        } else if (label) {
          texts.push(label);
        }
      } else if (kind === "paragraph" && Array.isArray(node.fields)) {
        node.fields.forEach(visitNode);
      } else if (typeof node.content === "string") {
        const cleaned = cleanLegacyKookKMarkdown(node.content);
        if (cleaned) {
          texts.push(cleaned);
        }
      }
      if (Array.isArray(node.elements)) {
        node.elements.forEach(visitNode);
      }
    };
    const visitModule = function (mod) {
      if (!mod || typeof mod !== "object") {
        return;
      }
      const kind = String(mod.type || "");
      if (kind === "divider") {
        return;
      }
      if (kind === "header" || kind === "section") {
        if (mod.text) {
          visitNode(mod.text);
        }
        if (mod.accessory && (mod.accessory.type === "image" || mod.accessory.type === "button")) {
          visitNode(mod.accessory);
        }
      } else if (kind === "container" || kind === "image-group" || kind === "context" || kind === "action-group") {
        if (Array.isArray(mod.elements)) {
          mod.elements.forEach(visitNode);
        }
      } else if (kind === "image") {
        visitNode(mod);
      } else if (kind === "file" || kind === "audio" || kind === "video") {
        const label = kind === "audio" ? "语音" : (kind === "video" ? "视频" : "文件");
        const title = String(mod.title || mod.name || "").trim();
        const src = String(mod.src || mod.url || "").trim();
        if (title && src) {
          texts.push("【" + label + "】" + title + " (" + src + ")");
        } else if (title) {
          texts.push("【" + label + "】" + title);
        } else if (src) {
          texts.push("【" + label + "】" + src);
        }
      } else {
        if (mod.text) {
          visitNode(mod.text);
        }
        if (Array.isArray(mod.elements)) {
          mod.elements.forEach(visitNode);
        }
      }
    };

    cards.forEach(function (card) {
      if (card && typeof card === "object" && Array.isArray(card.modules)) {
        card.modules.forEach(visitModule);
      }
    });

    const text = texts.join("\n").trim();
    const previewText = text
      ? (images.length > 0 ? "[图文] " + text.replace(/\s+/g, " ") : text.replace(/\s+/g, " "))
      : (images.length > 0 ? "[图片]" : "【历史 KOOK 卡片消息】");
    return {
      isLegacyCard: true,
      text: text,
      images: images,
      previewText: previewText
    };
  }

  /**
   * 判定页面中点击的链接是否属于应交由系统默认浏览器打开的外部 http(s) 链接，同时拦截危险协议。
   * 内部同源路由、页内锚点与下载链接保持原行为不受影响。
   * @param {string=} rawHref
   * @param {string=} currentOrigin
   * @returns {{ isExternal: boolean, blocked: boolean, safeUrl: string|null }}
   */
  function classifyExternalBrowserLink(rawHref, currentOrigin) {
    const trimmed = String(rawHref || "").trim();
    if (!trimmed || trimmed[0] === "#") {
      return { isExternal: false, blocked: false, safeUrl: null };
    }
    if (/[\u0000-\u001F\u007F<>\\]/.test(trimmed)) {
      return { isExternal: false, blocked: true, safeUrl: null };
    }
    const lower = trimmed.toLowerCase();
    if (
      lower.indexOf("javascript:") === 0
      || lower.indexOf("data:") === 0
      || lower.indexOf("vbscript:") === 0
      || lower.indexOf("file:") === 0
    ) {
      return { isExternal: false, blocked: true, safeUrl: null };
    }

    const baseOrigin = String(currentOrigin || "").trim() || "http://127.0.0.1:8787";
    let parsed;
    try {
      parsed = new URL(trimmed, baseOrigin);
    } catch (_) {
      return { isExternal: false, blocked: false, safeUrl: null };
    }
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      const explicitScheme = /^[a-z][a-z0-9+.-]*:/i.test(trimmed);
      return { isExternal: false, blocked: explicitScheme && parsed.protocol !== "mailto:", safeUrl: null };
    }
    if (parsed.username || parsed.password) {
      return { isExternal: false, blocked: true, safeUrl: null };
    }
    let curOriginNorm = "";
    try {
      curOriginNorm = new URL(baseOrigin).origin;
    } catch (_) {
      curOriginNorm = baseOrigin;
    }
    if (parsed.origin === curOriginNorm) {
      return { isExternal: false, blocked: false, safeUrl: null };
    }
    return {
      isExternal: true,
      blocked: false,
      safeUrl: parsed.href
    };
  }

  return {
    THEME_COLOR_PRESETS: THEME_COLOR_PRESETS,
    ONBOARDING_SKIPPED_STORAGE_KEY: ONBOARDING_SKIPPED_STORAGE_KEY,
    DEFAULT_ONBOARDING_BOT_NAME: DEFAULT_ONBOARDING_BOT_NAME,
    shouldShowFirstBotOnboarding: shouldShowFirstBotOnboarding,
    pickDefaultOnboardingHarnessAndModel: pickDefaultOnboardingHarnessAndModel,
    buildOnboardingBotPayload: buildOnboardingBotPayload,
    canResumeTask: canResumeTask,
    hasReusableWorkerSession: hasReusableWorkerSession,
    buildResumeToastMessage: buildResumeToastMessage,
    isActiveResumingTask: isActiveResumingTask,
    isLocalOnlyBot: isLocalOnlyBot,
    isDesktopLocalSession: isDesktopLocalSession,
    findOwnerDesktopChatSession: findOwnerDesktopChatSession,
    buildChatReadonlyFooterNotice: buildChatReadonlyFooterNotice,
    formatChannelShortLabel: formatChannelShortLabel,
    normalizeChannelSessionKey: normalizeChannelSessionKey,
    normalizeThemeColor: normalizeThemeColor,
    isLightHexColor: isLightHexColor,
    resolveThemeColorSelection: resolveThemeColorSelection,
    normalizeWorkspaceDirPath: normalizeWorkspaceDirPath,
    joinWorkspaceSubpath: joinWorkspaceSubpath,
    inferWorkspaceRootFromBotPaths: inferWorkspaceRootFromBotPaths,
    deriveWorkspaceFormState: deriveWorkspaceFormState,
    computeWorkspacePathPreview: computeWorkspacePathPreview,
    normalizeModelToken: normalizeModelToken,
    isValidModelToken: isValidModelToken,
    findHarnessInfo: findHarnessInfo,
    resolveModelAndEffortOptions: resolveModelAndEffortOptions,
    formatHarnessModelSummary: formatHarnessModelSummary,
    formatHarnessShortName: formatHarnessShortName,
    formatCompactEffortLabel: formatCompactEffortLabel,
    parseKeywordTokens: parseKeywordTokens,
    formatRuleModelDisplay: formatRuleModelDisplay,
    normalizeTabId: normalizeTabId,
    isSimulatorSession: isSimulatorSession,
    filterAndSortChatSessions: filterAndSortChatSessions,
    formatCompactSessionTime: formatCompactSessionTime,
    countMemoryValidSections: countMemoryValidSections,
    filterSkillsByStatus: filterSkillsByStatus,
    buildSkillPreviewSnippet: buildSkillPreviewSnippet,
    summarizeBotRouting: summarizeBotRouting,
    createDefaultPermissionGroups: createDefaultPermissionGroups,
    normalizeCustomPermissionRules: normalizeCustomPermissionRules,
    normalizeBotChannelsAndPermissions: normalizeBotChannelsAndPermissions,
    removeChannelFromBotDraft: removeChannelFromBotDraft,
    parseLegacyKookCardContent: parseLegacyKookCardContent,
    classifyExternalBrowserLink: classifyExternalBrowserLink,
    summarizePermissionGroup: summarizePermissionGroup,
    countPermissionGroupReferences: countPermissionGroupReferences,
    computeBotDraftSignature: computeBotDraftSignature,
    isBotDraftDirty: isBotDraftDirty,
    sanitizeProgressNote: sanitizeProgressNote,
    sanitizeResultSummary: sanitizeResultSummary,
    extractConclusionSnippet: extractConclusionSnippet,
    buildCardBriefText: buildCardBriefText,
    isDebugTraceTurn: isDebugTraceTurn,
    formatConversationSpeaker: formatConversationSpeaker,
    sanitizeOpenClientGuide: sanitizeOpenClientGuide,
    hasFailedArchiveSync: hasFailedArchiveSync,
    buildCleanSessionTabLabel: buildCleanSessionTabLabel
  };
});
