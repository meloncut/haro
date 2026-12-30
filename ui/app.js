(function () {
  "use strict";

  const THEME_STORAGE_KEY = "haro_ui_theme";
  const ACTIVE_TAB_STORAGE_KEY = "haro_active_tab";
  const SVG_NS = "http://www.w3.org/2000/svg";

  let apiBase = "";
  let localAccessToken = "";
  let currentState = null;
  let selectedBotId = null;
  let botDraft = null;
  let botsSubView = "list";
  let botDetailSubTab = "routing";
  let botDraftBaselineSig = "";
  let customModelExpanded = { orch: false, worker: false };
  let activeFloatingMenu = null;
  let floatingMenuDismissedOnPointerDown = false;
  let ruleModalState = {
    open: false,
    editIndex: -1,
    draft: null,
    customMode: false,
    initialRulesSnapshot: null,
    reordered: false
  };
  let activeChannelId = "";
  let channelWindowsCache = {};
  let channelWindowsFetchSeq = 0;
  let channelWindowsFilter = { type: "all", query: "" };
  let permModalState = {
    open: false,
    editIndex: -1,
    draft: null,
    initialGroupsSnapshot: null,
    reordered: false
  };
  let channelModalState = {
    open: false,
    editIndex: -1,
    draft: null,
    verifyFeedback: null
  };
  let onboardingModalState = {
    open: false,
    submitting: false,
    harness: "antigravity",
    model: "",
    customMode: false,
    userTouchedEngine: false,
    attachChannel: false,
    channelKind: "wecom"
  };
  let onboardingDismissedThisSession = false;
  let telegramInlineFeedback = {};
  const historyCursors = {};
  function historyKey(sess) { return (messagesFilter.botId || "all") + ":" + sess.session_key; }
  let refreshTimer = null;
  let skillEditDrafts = {};
  let expandedSkillIds = {};
  let activeSkillsStatusTab = "pending_review";
  let memoryEditorExpanded = false;
  let lastMemorySavedAt = 0;
  let lastServerMemory = "";

  // 页签激活与脏刷新标记：默认进入第 1 项「聊天」（messages），后台隐藏或非当前页签跳过重绘 DOM，切回时按需补偿
  let activeTab = "messages";
  let dirtyTabs = { bots: false, tasks: false, messages: false, memory: false, simulator: false };
  let pendingHiddenSync = false;
  let pendingHiddenMessagesSync = false;
  let pendingHiddenContactsSync = false;

  // 任务看板与右侧详情抽屉状态
  let boardFilter = { query: "", showArchived: false };
  let selectedTaskId = null;
  let isRenamingTask = false;
  let dragState = null;
  let pendingSseRender = false;
  let pendingConfirmAction = null;
  let drawerImagesCache = {};
  let liveDurationTimer = null;
  let taskSearchTimer = null;

  // 消息流水按天日历索引、会话分页与联系人备注状态
  const MAX_RENDERED_MESSAGES = 240;
  const MAX_RENDERED_SEARCH_HITS = 250;
  const MSG_COLLAPSE_MAX_HEIGHT_PX = 176;
  const MSG_COLLAPSE_HYSTERESIS_PX = 36;
  const MSG_COLLAPSE_TRIGGER_PX = MSG_COLLAPSE_MAX_HEIGHT_PX + MSG_COLLAPSE_HYSTERESIS_PX;
  const MSG_COLLAPSE_SAFE_VISIBLE_PX = 136;
  const MAX_EXPANDED_MESSAGE_KEYS = 500;
  const expandedMessageKeys = new Map();
  let messagesFilter = { botId: "", sessionKey: "all", query: "" };
  let chatSessionFilter = { type: "all", query: "" };
  let chatSessionsState = {
    items: [],
    total: 0,
    hasMore: false,
    loading: false,
    botId: "",
    loadedOnce: false
  };
  let chatSessionsFetchSeq = 0;
  let chatDraftByKey = {};
  let chatSending = false;
  let chatThinkingMap = {};
  let chatThinkingClearedAt = {};
  let chatThinkingTimer = null;
  let seenLiveMessageIds = new Set();
  let chatCalendarPopoverOpen = false;
  let chatSettingsPopoverOpen = false;
  let groupConfigScope = "";
  let groupConfigLoaded = null;
  let chatInlineSearchOpen = false;
  let messagesSearchTimer = null;
  let calendarFetchSeq = 0;
  let calendarFetchController = null;
  let messagesFetchSeq = 0;
  let messagesFetchController = null;
  let messagesRenderRaf = 0;
  let calendarRenderRaf = 0;
  let configuredBotsCount = 1;
  let messagesCalendar = {
    initialized: false,
    month: "",
    selectedDate: "",
    daysMap: {},
    sortedDays: [],
    monthTotal: 0,
    latestDate: null,
    prevMonthLastDate: null,
    nextMonthFirstDate: null,
    loading: false
  };
  let messagesPagination = {
    mode: "continuous",
    items: [],
    hasMoreOlder: false,
    hasMoreNewer: false,
    nextBeforeId: null,
    nextBeforeCreatedAt: null,
    nextAfterId: null,
    nextAfterCreatedAt: null,
    total: 0,
    loading: false,
    pendingAnchorId: null,
    lastSearchReturnQuery: "",
    trimmedNotice: false,
    hasUnseenLiveToday: false
  };
  let sessionsPagination = {
    items: [],
    total: 0,
    hasMore: false,
    loading: false
  };
  let extraContactsById = {};
  let aliasFetchSeq = 0;
  let pendingAliasTarget = null;
  let lastAppliedServerTheme = null;
  let maintenanceLoadSeq = 0;
  let maintenanceInFlight = null;
  let maintenanceInFlightSync = false;
  let maintenancePassiveTimer = null;
  let maintenanceLastLoadedAt = 0;

  const SVG_ICON_PATHS = {
    bots: [
      { tag: "rect", attrs: { x: "4", y: "6", width: "16", height: "12", rx: "3" } },
      { tag: "circle", attrs: { cx: "9", cy: "12", r: "1.5" } },
      { tag: "circle", attrs: { cx: "15", cy: "12", r: "1.5" } },
      { tag: "path", attrs: { d: "M12 3v3M8 18v2M16 18v2" } }
    ],
    tasks: [
      { tag: "rect", attrs: { x: "3", y: "4", width: "5", height: "14", rx: "1.5" } },
      { tag: "rect", attrs: { x: "10", y: "4", width: "5", height: "10", rx: "1.5" } },
      { tag: "rect", attrs: { x: "17", y: "4", width: "4", height: "16", rx: "1.5" } }
    ],
    messages: [
      { tag: "path", attrs: { d: "M21 12a8 8 0 0 1-8 8H6l-3 2V12a8 8 0 0 1 8-8h2a8 8 0 0 1 8 8z" } },
      { tag: "path", attrs: { d: "M8 12h8M8 9h5" } }
    ],
    sessions: [
      { tag: "path", attrs: { d: "M12 3l7 3v5c0 4.5-3 8.2-7 9.8C8 19.2 5 15.5 5 11V6l7-3z" } },
      { tag: "path", attrs: { d: "M9.5 12l1.8 1.8 3.5-3.8" } }
    ],
    simulator: [
      { tag: "rect", attrs: { x: "3", y: "4", width: "18", height: "16", rx: "2.5" } },
      { tag: "path", attrs: { d: "M7 9l3 3-3 3M13 15h4" } }
    ],
    search: [
      { tag: "circle", attrs: { cx: "11", cy: "11", r: "6.5" } },
      { tag: "path", attrs: { d: "M16 16l4 4" } }
    ],
    refresh: [
      { tag: "path", attrs: { d: "M20 12a8 8 0 1 1-2.34-5.66L20 8.7" } },
      { tag: "path", attrs: { d: "M20 4.2v4.5h-4.5" } }
    ],
    copy: [
      { tag: "rect", attrs: { x: "9", y: "9", width: "11", height: "11", rx: "2" } },
      { tag: "path", attrs: { d: "M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" } }
    ],
    folder: [
      { tag: "path", attrs: { d: "M3 6a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6z" } }
    ],
    lock: [
      { tag: "rect", attrs: { x: "5", y: "11", width: "14", height: "9", rx: "2" } },
      { tag: "path", attrs: { d: "M8 11V7a4 4 0 0 1 8 0v4" } }
    ],
    edit: [
      { tag: "path", attrs: { d: "M12 20h9" } },
      { tag: "path", attrs: { d: "M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4 12.5-12.5z" } }
    ],
    sun: [
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "4" } },
      { tag: "path", attrs: { d: "M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" } }
    ],
    moon: [
      { tag: "path", attrs: { d: "M20 14.5A8 8 0 1 1 9.5 4a6.5 6.5 0 0 0 10.5 10.5z" } }
    ],
    close: [
      { tag: "path", attrs: { d: "M6 6l12 12M18 6l-12 12" } }
    ],
    help: [
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "9" } },
      { tag: "path", attrs: { d: "M9.5 9.2a2.6 2.6 0 0 1 5 1c0 1.8-2.5 2.2-2.5 3.8M12 17.2h.01" } }
    ],
    plus: [
      { tag: "path", attrs: { d: "M12 5v14M5 12h14" } }
    ],
    more: [
      { tag: "circle", attrs: { cx: "5", cy: "12", r: "1.4" } },
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "1.4" } },
      { tag: "circle", attrs: { cx: "19", cy: "12", r: "1.4" } }
    ],
    chevronDown: [
      { tag: "path", attrs: { d: "M6 9l6 6 6-6" } }
    ],
    key: [
      { tag: "circle", attrs: { cx: "7.5", cy: "15.5", r: "4" } },
      { tag: "path", attrs: { d: "M10.5 12.5L20 3M16 7l2.5 2.5M18.5 4.5L21 7" } }
    ],
    crown: [
      { tag: "path", attrs: { d: "M3 18h18l-1.5-10-4.5 4-3-6-3 6-4.5-4L3 18z" } }
    ],
    shield: [
      { tag: "path", attrs: { d: "M12 3l7 3v5c0 4.5-3 8.2-7 9.8C8 19.2 5 15.5 5 11V6l7-3z" } }
    ],
    info: [
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "9" } },
      { tag: "path", attrs: { d: "M12 10v6M12 7h.01" } }
    ],
    users: [
      { tag: "circle", attrs: { cx: "9", cy: "8", r: "3" } },
      { tag: "path", attrs: { d: "M3 19a6 6 0 0 1 12 0" } },
      { tag: "circle", attrs: { cx: "16.5", cy: "9", r: "2.3" } },
      { tag: "path", attrs: { d: "M16 14.2a4.8 4.8 0 0 1 5 4.8" } }
    ],
    feishu: [
      { tag: "path", attrs: { d: "M4 6l16 4-7 10-3-7-6-7z" } }
    ],
    dingtalk: [
      { tag: "path", attrs: { d: "M5 5l14 4-4 5 2 5-6-3-5 2 2-6-3-7z" } }
    ],
    telegram: [
      { tag: "path", attrs: { d: "M21 4L3 11.2l6.2 2.2L18 7.5l-6.6 7.8 5.2 4.2L21 4z" } },
      { tag: "path", attrs: { d: "M9.2 13.4v5.1l2.8-2.8" } }
    ],
    kook: [
      { tag: "path", attrs: { d: "M4 13a8 8 0 0 1 16 0" } },
      { tag: "rect", attrs: { x: "3", y: "13", width: "4", height: "6", rx: "1.5" } },
      { tag: "rect", attrs: { x: "17", y: "13", width: "4", height: "6", rx: "1.5" } },
      { tag: "path", attrs: { d: "M17 19a3 3 0 0 1-3 3h-2" } }
    ],
    eye: [
      { tag: "path", attrs: { d: "M2 12s3.8-6 10-6 10 6 10 6-3.8 6-10 6-10-6-10-6z" } },
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "2.8" } }
    ],
    eyeOff: [
      { tag: "path", attrs: { d: "M3 3l18 18" } },
      { tag: "path", attrs: { d: "M10.6 10.6a2.5 2.5 0 0 0 2.8 2.8" } },
      { tag: "path", attrs: { d: "M6.5 6.8C4 8.4 2 12 2 12s3.8 6 10 6c1.9 0 3.6-.5 5-1.3" } },
      { tag: "path", attrs: { d: "M14.1 6.3A10.7 10.7 0 0 1 22 12s-1.2 2-3.4 3.7" } }
    ],
    chevronLeft: [
      { tag: "path", attrs: { d: "M15 18l-6-6 6-6" } }
    ],
    chevronRight: [
      { tag: "path", attrs: { d: "M9 18l6-6-6-6" } }
    ],
    epicView: [
      { tag: "rect", attrs: { x: "3", y: "4", width: "6", height: "6", rx: "1.5" } },
      { tag: "rect", attrs: { x: "13", y: "5", width: "8", height: "4", rx: "1" } },
      { tag: "rect", attrs: { x: "13", y: "14", width: "8", height: "4", rx: "1" } },
      { tag: "path", attrs: { d: "M6 10v6h7M6 10h7" } }
    ],
    sparkles: [
      { tag: "path", attrs: { d: "M12 3l1.7 4.3L18 9l-4.3 1.7L12 15l-1.7-4.3L6 9l4.3-1.7L12 3z" } },
      { tag: "path", attrs: { d: "M18.5 15.5l.8 2 2 .8-2 .8-.8 2-.8-2-2-.8 2-.8.8-2z" } }
    ],
    cpu: [
      { tag: "rect", attrs: { x: "6", y: "6", width: "12", height: "12", rx: "2" } },
      { tag: "rect", attrs: { x: "9.5", y: "9.5", width: "5", height: "5", rx: "0.8" } },
      { tag: "path", attrs: { d: "M9 2v4M15 2v4M9 18v4M15 18v4M2 9h4M2 15h4M18 9h4M18 15h4" } }
    ],
    archive: [
      { tag: "rect", attrs: { x: "3", y: "4", width: "18", height: "4", rx: "1" } },
      { tag: "path", attrs: { d: "M5 8v10a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8" } },
      { tag: "path", attrs: { d: "M10 12h4" } }
    ],
    arrowLeft: [
      { tag: "path", attrs: { d: "M19 12H5M12 19l-7-7 7-7" } }
    ],
    check: [
      { tag: "path", attrs: { d: "M5 13l4 4L19 7" } }
    ],
    pointer: [
      { tag: "circle", attrs: { cx: "12", cy: "11", r: "6.5" } },
      { tag: "circle", attrs: { cx: "12", cy: "11", r: "3" } },
      { tag: "path", attrs: { d: "M12 11l5.5 7.5" } }
    ],
    globe: [
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "8.5" } },
      { tag: "path", attrs: { d: "M3.5 12h17M12 3.5a13 13 0 0 1 0 17M12 3.5a13 13 0 0 0 0 17" } }
    ],
    docSearch: [
      { tag: "path", attrs: { d: "M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z" } },
      { tag: "path", attrs: { d: "M14 3v5h5M9 12h6M9 16h4" } }
    ],
    terminal: [
      { tag: "rect", attrs: { x: "3.5", y: "5", width: "17", height: "14", rx: "2.5" } },
      { tag: "path", attrs: { d: "M8 10l3 2.5L8 15M13 15h3.5" } }
    ],
    sliders: [
      { tag: "path", attrs: { d: "M4 7h16M4 12h16M4 17h16" } },
      { tag: "circle", attrs: { cx: "9", cy: "7", r: "1.8" } },
      { tag: "circle", attrs: { cx: "15", cy: "12", r: "1.8" } },
      { tag: "circle", attrs: { cx: "11", cy: "17", r: "1.8" } }
    ],
    calendar: [
      { tag: "rect", attrs: { x: "3.5", y: "5", width: "17", height: "15.5", rx: "2.5" } },
      { tag: "path", attrs: { d: "M8 3v4M16 3v4M3.5 10h17" } }
    ],
    settings: [
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "3" } },
      { tag: "path", attrs: { d: "M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.26.6.85 1 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" } }
    ],
    user: [
      { tag: "circle", attrs: { cx: "12", cy: "8.5", r: "3.5" } },
      { tag: "path", attrs: { d: "M5 20a7 7 0 0 1 14 0" } }
    ],
    expand: [
      { tag: "path", attrs: { d: "M15 3h6v6M9 21H3v-6M21 3l-7 7M3 21l7-7" } }
    ],
    minimize: [
      { tag: "path", attrs: { d: "M4 14h6v6M20 10h-6V4M14 10l7-7M3 21l7-7" } }
    ],
    fileText: [
      { tag: "path", attrs: { d: "M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z" } },
      { tag: "path", attrs: { d: "M14 3v5h5M9 13h6M9 17h4" } }
    ],
    trash: [
      { tag: "path", attrs: { d: "M4 7h16M10 11v6M14 11v6M6 7l1 13a2 2 0 0 0 2 2h6a2 2 0 0 0 2-2l1-13M9 7V4a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v3" } }
    ]
  };

  const CHANNEL_META = [
    {
      kind: "wecom",
      name: "企业微信",
      supported: true,
      idLabel: "Bot ID（AccessKey）",
      secretLabel: "Secret Key",
      desc: "智能机器人长连接 · 已打通"
    },
    {
      kind: "telegram",
      name: "Telegram",
      supported: true,
      idLabel: "",
      secretLabel: "Bot Token（BotFather）",
      desc: "官方 Bot API 长轮询 · 免公网直连"
    },
    {
      kind: "kook",
      name: "KOOK",
      supported: true,
      idLabel: "",
      secretLabel: "Bot Token（KOOK 开发者中心）",
      desc: "官方 WebSocket 长连接 · 国内直连免代理"
    },
    {kind: "discord", name: "Discord", supported: true, idLabel: "", secretLabel: "Bot Token", desc: "Gateway · DM / Guild / Thread · Proxy"},
    {kind: "slack", name: "Slack", supported: true, idLabel: "App-Level Token (xapp-)", secretLabel: "Bot Token (xoxb-)", desc: "Socket Mode · DM / Channel / Thread · Proxy"},
    {
      kind: "feishu",
      name: "飞书",
      supported: false,
      idLabel: "App ID",
      secretLabel: "App Secret",
      desc: "事件长连接 · 架构已预留"
    },
    {
      kind: "dingtalk",
      name: "钉钉",
      supported: false,
      idLabel: "Client ID",
      secretLabel: "Client Secret",
      desc: "Stream 模式 · 架构已预留"
    }
  ];

  const HARNESS_LABELS = {
    antigravity: "Antigravity",
    codex: "Codex (ChatGPT)",
    claude_code: "Claude Code"
  };

  const TRUST_TIER_LABELS = {
    owner: "主人",
    internal: "内部同事",
    external: "外部客户"
  };

  const REPLY_MODE_LABELS = {
    auto: "自动回复",
    mention_only: "仅 @ 回复",
    silent: "静默观察"
  };

  const APPROVAL_ACTION_LABELS = {
    merge: "合并主干分支",
    git_merge: "合并主干分支",
    merge_main: "合并主干分支",
    merge_master: "合并主干分支",
    push: "推送远端分支",
    git_push: "推送远端分支",
    deploy: "生产环境发布",
    publish: "生产环境发布",
    release: "生产环境发布",
    prod_deploy: "生产环境发布",
    db_write: "数据库写入变更",
    sql_write: "数据库写入变更",
    write_db: "数据库写入变更",
    migrate: "数据库写入变更",
    delete: "删除或清理操作",
    cleanup: "删除或清理操作",
    restart: "重启服务",
    reboot: "重启服务"
  };

  const TAB_META = {
    bots: {
      title: "机器人",
      desc: "以每个机器人为单位，清晰管理「① 对接哪个平台 → ② 总管放哪 → ③ 干活会话放哪」。"
    },
    tasks: {
      title: "任务",
      desc: "实时追踪任务进度、成果结论与待拍板事项。"
    },
    messages: {
      title: "聊天",
      desc: "按机器人管理私聊与群聊窗口，随时弹出日历回看历史对话与跨天搜索。"
    },
    memory: {
      title: "记忆",
      desc: "管理数字员工的长期规矩（MEMORY.md）与自动沉淀的可复用技能（SKILL.md）。"
    },
    simulator: {
      title: "联调",
      desc: "无需打扰真实企业微信群，直接验证总管回复、路由派单与权限边界。"
    }
  };

  function el(id) {
    return document.getElementById(id);
  }

  function clearNode(node) {
    if (!node) {
      return;
    }
    while (node.firstChild) {
      node.removeChild(node.firstChild);
    }
  }

  /**
   * 使用 SVG DOM 构造统一轻量线条图标，绝不拼接 HTML 字符串。
   * @param {string} name 图标名称
   * @returns {SVGSVGElement}
   */
  function createSvgIcon(name) {
    const svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("aria-hidden", "true");
    svg.classList.add("ui-svg");
    const shapes = SVG_ICON_PATHS[name] || SVG_ICON_PATHS.help;
    shapes.forEach(function (spec) {
      const node = document.createElementNS(SVG_NS, spec.tag);
      Object.keys(spec.attrs).forEach(function (attr) {
        node.setAttribute(attr, spec.attrs[attr]);
      });
      svg.appendChild(node);
    });
    return svg;
  }

  function mountStaticIcons() {
    document.querySelectorAll("[data-icon]").forEach(function (slot) {
      const iconName = slot.getAttribute("data-icon");
      if (!iconName) {
        return;
      }
      clearNode(slot);
      slot.appendChild(createSvgIcon(iconName));
    });
  }

  function createEmptyState(iconName, text) {
    const box = document.createElement("div");
    box.className = "empty-state";
    const iconWrap = document.createElement("span");
    iconWrap.className = "empty-state-icon";
    iconWrap.appendChild(createSvgIcon(iconName));
    const desc = document.createElement("span");
    desc.textContent = text;
    box.appendChild(iconWrap);
    box.appendChild(desc);
    return box;
  }

  function readStoredTheme() {
    try {
      const saved = window.localStorage.getItem(THEME_STORAGE_KEY);
      if (saved === "dark" || saved === "light") {
        return saved;
      }
    } catch (_err) {
      // 隐私沙盒或受限 webview 忽略存储读取失败
    }
    return "light";
  }

  function applyTheme(theme, persistServer) {
    const nextTheme = theme === "dark" ? "dark" : "light";
    document.documentElement.setAttribute("data-theme", nextTheme);
    try {
      window.localStorage.setItem(THEME_STORAGE_KEY, nextTheme);
    } catch (_err) {
      // 忽略受限环境 localStorage 异常
    }
    document.querySelectorAll("[data-theme-choice]").forEach(function (btn) {
      btn.classList.toggle("active", btn.getAttribute("data-theme-choice") === nextTheme);
    });
    if (persistServer) {
      apiPost("/api/preferences", { ui_theme: nextTheme }).catch(function () {
        // 本地偏好已即时生效，后端保存异常时不打断切换体验
      });
    }
  }

  // 在渲染前立即应用主题，防止首屏闪烁
  applyTheme(readStoredTheme(), false);

  function showToast(msg) {
    const box = el("toast");
    box.textContent = msg;
    box.classList.remove("hidden");
    window.setTimeout(function () {
      box.classList.add("hidden");
    }, 2600);
  }

  /**
   * 发起 GET 请求；支持传入 AbortSignal，便于快速切换日历/筛选时取消过期请求。
   * @param {string} path
   * @param {{signal?: AbortSignal}=} options
   * @returns {Promise<Object>}
   */
  function apiGet(path, options) {
    const fetchOpts = { headers: { "x-haro-token": localAccessToken } };
    if (options && options.signal) {
      fetchOpts.signal = options.signal;
    }
    return fetch(apiBase + path, fetchOpts).then(function (r) {
      return r.json();
    });
  }

  function isTauriDesktopRuntime() {
    return Boolean(window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke);
  }

  function ensureLocalAccessToken(forceRefresh, notifyCatalog) {
    if (!forceRefresh && localAccessToken) {
      return Promise.resolve(localAccessToken);
    }
    if (!isTauriDesktopRuntime()) {
      return Promise.resolve(localAccessToken);
    }
    const prevToken = localAccessToken;
    return window.__TAURI__.core.invoke("api_access_token")
      .then(function (token) {
        const clean = typeof token === "string" ? token.trim() : "";
        if (clean) {
          localAccessToken = clean;
          if (notifyCatalog && clean !== prevToken) {
            document.dispatchEvent(new CustomEvent("haro:catalog-ready", { detail: { base: apiBase, token: localAccessToken } }));
          }
        }
        return localAccessToken;
      })
      .catch(function () {
        return localAccessToken;
      });
  }

  function apiPost(path, body) {
    return fetch(apiBase + path, {
      method: "POST",
      headers: { "Content-Type": "application/json", "x-haro-token": localAccessToken },
      body: JSON.stringify(body)
    }).then(function (r) {
      return r.json().catch(function () {
        return {
          status_code: r.status || 500,
          status_msg: r.status === 401
            ? (isTauriDesktopRuntime()
              ? "本地安全校验未通过，请重新打开 Haro 应用"
              : "当前操作仅限 Haro 桌面应用窗口使用")
            : (r.status === 403 ? "当前操作未通过本地安全校验" : ("请求失败（HTTP " + r.status + "）")),
          data: {}
        };
      });
    });
  }

  function resolveApiBase() {
    if (isTauriDesktopRuntime()) {
      return window.__TAURI__.core.invoke("api_base_url").then(function (url) {
        apiBase = url;
        return ensureLocalAccessToken(true, false);
      }).catch(function () {
        apiBase = "http://127.0.0.1:8787";
        return ensureLocalAccessToken(true, false);
      });
    }
    apiBase = "";
    return Promise.resolve();
  }

  function isOpaqueId(candidate, rawId) {
    const trimmed = (candidate || "").trim();
    if (!trimmed) {
      return true;
    }
    if (
      trimmed.indexOf("dm:") === 0 ||
      trimmed.indexOf("group:") === 0 ||
      trimmed.indexOf("desktop_dm:") === 0 ||
      trimmed.indexOf("desktop_owner") === 0 ||
      trimmed.indexOf("agy:") === 0 ||
      trimmed.indexOf("联系人(") === 0 ||
      trimmed.indexOf("群(") === 0
    ) {
      return true;
    }
    const token = trimmed.indexOf("群聊 ") === 0 ? trimmed.slice(3).trim() : trimmed;
    if (!/^[A-Za-z0-9_-]+$/.test(token)) {
      return false;
    }
    if (token.indexOf("sim_") === 0) {
      return true;
    }
    if (/^(wo|wm|wr|wb)/.test(token) && token.length >= 12) {
      return true;
    }
    if (/^(T-|AP-|SK-)/.test(token) && token.length >= 10 && /\d/.test(token)) {
      return true;
    }
    if (/^[A-Fa-f0-9_-]+$/.test(token) && token.replace(/[^A-Fa-f0-9]/g, "").length >= 16) {
      return true;
    }
    if (rawId && token === rawId && token.length >= 12 && (token.indexOf("_") !== -1 || /\d/.test(token))) {
      return true;
    }
    if (token.length > 16 && /\d/.test(token) && /[A-Za-z]/.test(token) && !isReadableMultiwordCode(token)) {
      return true;
    }
    return false;
  }

  function isReadableMultiwordCode(token) {
    const parts = token.split(/[-_]+/).filter(Boolean);
    if (parts.length < 2) {
      return false;
    }
    let alphaWords = 0;
    parts.forEach(function (part) {
      if (part.length >= 3 && /^[A-Za-z]+$/.test(part)) {
        alphaWords += 1;
      }
    });
    return alphaWords >= 2;
  }

  function tailTag(raw) {
    const stripped = (raw || "").trim().replace(/^(dm:|group:)/, "");
    const alnum = stripped.replace(/[^A-Za-z0-9]/g, "");
    if (alnum.length >= 4) {
      return alnum.slice(-4);
    }
    return stripped.slice(-4) || "未知";
  }

  function getContactsMap() {
    const map = {};
    Object.keys(extraContactsById).forEach(function (cid) {
      map[cid] = extraContactsById[cid];
    });
    const list = (currentState && currentState.contacts) || [];
    list.forEach(function (c) {
      map[c.contact_id] = c;
    });
    return map;
  }

  function getSessionsMap() {
    const map = {};
    const stateList = (currentState && currentState.sessions) || [];
    stateList.forEach(function (s) {
      if (s && s.session_key) {
        map[s.session_key] = s;
      }
    });
    const pageList = (sessionsPagination && sessionsPagination.items) || [];
    pageList.forEach(function (s) {
      if (s && s.session_key) {
        map[s.session_key] = s;
      }
    });
    return map;
  }

  /**
   * 判断系统全局或任一机器人是否已配置主人 ID（用于单人未配全时的兜底判定）。
   * @returns {boolean}
   */
  function hasConfiguredOwners() {
    const settings = currentState && currentState.settings;
    if (!settings) {
      return false;
    }
    if (Array.isArray(settings.owner_user_ids) && settings.owner_user_ids.length > 0) {
      return true;
    }
    const bots = settings.bots || [];
    return bots.some(function (b) {
      return Array.isArray(b.owner_user_ids) && b.owner_user_ids.length > 0;
    });
  }

  function getOwnerLabel() {
    const raw = currentState && currentState.settings && currentState.settings.owner_display_name;
    return raw && raw.trim() ? raw.trim() : "主人";
  }

  function isOwnerId(userId) {
    const uid = (userId || "").trim();
    if (!uid || !currentState || !currentState.settings) {
      return false;
    }
    const rootOwners = currentState.settings.owner_user_ids || [];
    if (rootOwners.indexOf(uid) !== -1) {
      return true;
    }
    const bots = currentState.settings.bots || [];
    return bots.some(function (b) {
      return (b.owner_user_ids || []).indexOf(uid) !== -1;
    });
  }

  function resolveUserFallback(userId, rawName) {
    const uid = (userId || "").trim();
    if (uid === "digital_employee") {
      return (currentState && currentState.settings && currentState.settings.bot_name) || "数字员工";
    }
    if (uid === "owner_app") {
      return "桌面控制台";
    }
    if (uid === "simulator") {
      return "本地联调";
    }
    if (uid === "desktop_owner" || uid.indexOf("desktop_owner:") === 0) {
      const desktopContact = getContactsMap()[uid];
      if (desktopContact && desktopContact.source === "manual" && desktopContact.display_name && desktopContact.display_name.trim()) {
        return desktopContact.display_name.trim();
      }
      return getOwnerLabel();
    }
    const contacts = getContactsMap();
    const c = contacts[uid];
    if (c) {
      if (c.source === "manual" && c.display_name && c.display_name.trim()) {
        return c.display_name.trim();
      }
      if (c.real_name && c.real_name.trim() && !isOpaqueId(c.real_name, uid)) {
        return c.real_name.trim();
      }
      if (c.display_name && c.display_name.trim() && !isOpaqueId(c.display_name, uid)) {
        return c.display_name.trim();
      }
    }
    if (rawName && rawName.trim() && !isOpaqueId(rawName, uid)) {
      return rawName.trim();
    }
    if (isOwnerId(uid)) {
      return getOwnerLabel();
    }
    if (uid === "sim_owner") {
      return "本地联调（主人）";
    }
    if (uid.indexOf("sim_") === 0) {
      return "模拟用户 · 尾号" + tailTag(uid);
    }
    return "私聊用户 · 尾号" + tailTag(uid);
  }

  function resolveSessionDisplay(sess) {
    if (!sess) {
      return "未知窗口";
    }
    if (sess.session_key === "owner_app") {
      return "桌面控制台";
    }
    const c = getContactsMap()[sess.chat_id];
    if (c && c.source === "manual" && c.display_name && c.display_name.trim()) {
      return c.display_name.trim();
    }
    if (sess.resolved_display_name && !isOpaqueId(sess.resolved_display_name, sess.chat_id)) {
      return sess.resolved_display_name;
    }
    if (sess.chat_type === "group") {
      if (c && c.real_name && c.real_name.trim() && !isOpaqueId(c.real_name, sess.chat_id)) {
        return c.real_name.trim();
      }
      if (c && c.display_name && !isOpaqueId(c.display_name, sess.chat_id)) {
        return c.display_name;
      }
      if (sess.display_name && !isOpaqueId(sess.display_name, sess.chat_id)) {
        return sess.display_name;
      }
      return (sess.trust_tier === "external" ? "外部群 · 尾号" : "内部群 · 尾号") + tailTag(sess.chat_id);
    }
    return resolveUserFallback(sess.chat_id, sess.display_name);
  }

  function resolveSessionDisplayByKey(sessionKey) {
    const key = (sessionKey || "").trim();
    if (!key) {
      return "-";
    }
    if (key === "owner_app") {
      return "桌面控制台";
    }
    if (key === "digital_employee") {
      return (currentState && currentState.settings && currentState.settings.bot_name) || "数字员工";
    }
    const sess = getSessionsMap()[key];
    if (sess) {
      return resolveSessionDisplay(sess);
    }
    if (key.indexOf("dm:") === 0) {
      return resolveUserFallback(key.slice(3), "");
    }
    if (key.indexOf("desktop_dm:") === 0) {
      return getOwnerLabel();
    }
    if (key.indexOf("group:") === 0) {
      const gid = key.slice(6);
      const c = getContactsMap()[gid];
      if (c && c.source === "manual" && c.display_name && c.display_name.trim()) {
        return c.display_name.trim();
      }
      if (c && c.real_name && c.real_name.trim() && !isOpaqueId(c.real_name, gid)) {
        return c.real_name.trim();
      }
      if (c && c.display_name && !isOpaqueId(c.display_name, gid)) {
        return c.display_name;
      }
      return "内部群 · 尾号" + tailTag(gid);
    }
    return isOpaqueId(key, key) ? "私聊用户 · 尾号" + tailTag(key) : key;
  }

  function resolveMessageSenderDisplay(m) {
    if (m.sender_display_name && !isOpaqueId(m.sender_display_name, m.sender_id)) {
      return m.sender_display_name;
    }
    if (m.direction === "out") {
      return resolveMessageBotDisplay(m);
    }
    return resolveUserFallback(m.sender_id, m.sender_name);
  }

  function resolveMessageSessionDisplay(m) {
    if (m.session_display_name && !isOpaqueId(m.session_display_name, m.chat_id)) {
      return m.session_display_name;
    }
    return resolveSessionDisplayByKey(m.session_key);
  }

  function trustTierZh(tier) {
    return TRUST_TIER_LABELS[tier] || "外部客户";
  }

  function replyModeZh(mode) {
    return REPLY_MODE_LABELS[mode] || "自动回复";
  }

  function approvalActionZh(actionType) {
    const key = (actionType || "").trim().toLowerCase();
    if (APPROVAL_ACTION_LABELS[key]) {
      return APPROVAL_ACTION_LABELS[key];
    }
    if (/[^\x00-\x7F]/.test(actionType || "")) {
      return (actionType || "").trim();
    }
    return "高危操作确认";
  }

  function syncMainContentBotsClass() {
    const mainContent = el("main-content");
    if (!mainContent) {
      return;
    }
    const isBotsSubpage = activeTab === "bots" && (botsSubView === "detail" || botsSubView === "maintenance");
    mainContent.classList.toggle("content--bots-subpage", isBotsSubpage);
  }

  /**
   * 读取启动初始页签：优先 URL hash，其次恢复上次停留页，首次打开默认落到第 1 项「聊天」（messages）。
   * @returns {"messages"|"tasks"|"memory"|"bots"|"simulator"}
   */
  function readStoredActiveTab() {
    try {
      const hashRaw = window.location && window.location.hash ? window.location.hash : "";
      if (hashRaw && hashRaw.replace(/^#/, "").trim()) {
        return window.HaroUiHelpers.normalizeTabId(hashRaw);
      }
      const saved = window.localStorage.getItem(ACTIVE_TAB_STORAGE_KEY);
      if (saved) {
        return window.HaroUiHelpers.normalizeTabId(saved);
      }
    } catch (_err) {
      // 忽略受限环境 localStorage 异常
    }
    return "messages";
  }

  function persistActiveTab(tab) {
    try {
      window.localStorage.setItem(ACTIVE_TAB_STORAGE_KEY, tab);
    } catch (_err) {
      // 忽略受限环境 localStorage 异常
    }
  }

  function switchTab(rawTab) {
    const tab = window.HaroUiHelpers.normalizeTabId(rawTab);
    const prevTab = activeTab;
    activeTab = tab;
    persistActiveTab(tab);
    closeFloatingMenu();
    closeChatPopovers();
    if (prevTab === "messages" && tab !== "messages") {
      releaseMessagesViewMemory();
    }
    const mainContent = el("main-content");
    if (mainContent) {
      mainContent.classList.toggle("content--tasks", tab === "tasks");
      mainContent.classList.toggle("content--messages", tab === "messages");
      mainContent.classList.toggle("content--memory", tab === "memory");
    }
    syncMainContentBotsClass();
    const navButtons = document.querySelectorAll(".nav-item");
    navButtons.forEach(function (b) {
      b.classList.toggle("active", b.getAttribute("data-tab") === tab);
    });
    document.querySelectorAll(".tab-panel").forEach(function (p) {
      p.classList.toggle("active", p.id === "tab-" + tab);
    });
    if (TAB_META[tab]) {
      el("page-title").textContent = TAB_META[tab].title;
      el("page-desc").textContent = TAB_META[tab].desc;
    }
    document.dispatchEvent(new CustomEvent("haro:tab-activated", { detail: { tab: tab } }));
    if (currentState && dirtyTabs[tab]) {
      dirtyTabs[tab] = false;
      if (tab === "tasks") {
        renderTasksAndApprovals(currentState);
      } else if (tab === "memory") {
        renderMemoryAndSkills(currentState, false);
      } else if (tab === "simulator") {
        renderSimulatorPreview(currentState);
      } else if (tab === "bots") {
        renderPreferencesSection(currentState.settings, false);
        renderBotList();
        if (botsSubView === "detail" && botDraft) {
          syncBotDraftFromInputs();
          renderBotEditor();
        } else if (botsSubView === "detail") {
          botsSubView = "list";
        }
        setBotsSubView(botsSubView);
      }
    }
    if (tab === "messages") {
      const wasDirty = dirtyTabs.messages;
      dirtyTabs.messages = false;
      if (currentState) {
        renderChatBotSwitcher(currentState.settings);
        ensureChatWorkbenchLoaded(wasDirty);
      }
    }
    if (tab === "bots" && localAccessToken) {
      loadMaintenanceStatus(false);
    }
  }

  function findChannelStatus(kind) {
    const list = (currentState && currentState.channels) || [];
    for (let i = 0; i < list.length; i += 1) {
      if (list[i].kind === kind) {
        return list[i];
      }
    }
    return null;
  }

  function channelName(kind) {
    for (let i = 0; i < CHANNEL_META.length; i += 1) {
      if (CHANNEL_META[i].kind === kind) {
        return CHANNEL_META[i].name;
      }
    }
    return kind;
  }

  function renderSidebarHarnesses(harnesses) {
    const list = el("sidebar-harness-list");
    clearNode(list);
    let okCount = 0;

    harnesses.forEach(function (h) {
      if (h.available) {
        okCount += 1;
      }
      const row = document.createElement("div");
      row.className = "mini-harness-row";

      const left = document.createElement("span");
      const dot = document.createElement("span");
      dot.className = h.available ? "status-dot ok" : "status-dot";
      left.appendChild(dot);
      left.appendChild(document.createTextNode(h.display_name));

      const tag = document.createElement("span");
      tag.className = h.available ? "mini-harness-state mini-harness-state--ok" : "mini-harness-state";
      tag.textContent = h.available ? "可用" : "未装";

      row.appendChild(left);
      row.appendChild(tag);
      list.appendChild(row);
    });

    const enginesCountEl = el("sidebar-engines-count");
    if (enginesCountEl) {
      enginesCountEl.textContent = okCount + "/" + harnesses.length;
    }

    const activeTasks = currentState ? (currentState.active_task_ids || []).length : 0;
    el("mini-summary").textContent = activeTasks > 0
      ? ("服务在线 · " + activeTasks + " 项进行中")
      : "服务在线 · 当前空闲";

    const wecom = findChannelStatus("wecom");
    const telegram = findChannelStatus("telegram");
    const kook = findChannelStatus("kook");
    const brandDot = el("brand-status-dot");
    const brandText = el("brand-status-text");
    const wecomOnline = Boolean(wecom && wecom.online);
    const tgOnline = Boolean(telegram && telegram.online);
    const kookOnline = Boolean(kook && kook.online);
    const allBots = (currentState && currentState.settings && Array.isArray(currentState.settings.bots))
      ? currentState.settings.bots
      : [];
    const hasAnyEnabledExternalChannel = allBots.some(function (b) {
      if (!b) {
        return false;
      }
      if (Array.isArray(b.channels)) {
        return b.channels.some(function (c) {
          return c && isSupportedChannelKind(c.channel) && c.enabled;
        });
      }
      return !window.HaroUiHelpers.isLocalOnlyBot(b) && isSupportedChannelKind(b.channel) && Boolean(b.enabled);
    });
    const onlineNames = [];
    if (wecomOnline) onlineNames.push("企微");
    if (tgOnline) onlineNames.push("Telegram");
    if (kookOnline) onlineNames.push("KOOK");
    ["discord", "slack"].forEach(function (kind) { const channel = findChannelStatus(kind); if (channel && channel.online) onlineNames.push(channelName(kind)); });
    if (onlineNames.length > 1 || (onlineNames.length && !wecomOnline && !tgOnline && !kookOnline)) {
      brandDot.classList.add("online");
      brandText.textContent = onlineNames.join(" · ") + " 在线";
    } else if (wecomOnline) {
      brandDot.classList.add("online");
      brandText.textContent = "企微长连接在线";
    } else if (tgOnline) {
      brandDot.classList.add("online");
      brandText.textContent = "Telegram 长轮询在线";
    } else if (kookOnline) {
      brandDot.classList.add("online");
      brandText.textContent = "KOOK 长连接在线";
    } else if (!hasAnyEnabledExternalChannel) {
      brandDot.classList.add("online");
      brandText.textContent = "本地就绪（未接外部渠道）";
    } else {
      brandDot.classList.remove("online");
      brandText.textContent = "等待渠道连接";
    }
  }

  function isSupportedChannelKind(kind) {
    return ["wecom", "telegram", "kook", "discord", "slack"].includes(kind);
  }

  function isBotOnline(bot) {
    if (!bot) {
      return false;
    }
    if (window.HaroUiHelpers.isLocalOnlyBot(bot)) {
      return false;
    }
    const channels = Array.isArray(bot.channels)
      ? bot.channels
      : [{ id: "ch_primary", channel: bot.channel, enabled: bot.enabled }];
    const hasEnabledSupported = channels.some(function (c) {
      return c && isSupportedChannelKind(c.channel) && c.enabled;
    });
    if (!hasEnabledSupported) {
      return false;
    }
    const flags = (currentState && currentState.bot_online_flags) || {};
    return Boolean(flags[bot.id]);
  }

  /**
   * 切换机器人配置页的顶层视图（概览卡片 / 单机器人极简详情 / 全局与空间维护）。
   * 仅在目标视图确实变化时关闭浮动下拉菜单，避免后台 SSE 周期刷新打断用户展开的菜单。
   * @param {string} view
   */
  function setBotsSubView(view) {
    const allowed = ["list", "detail", "maintenance"];
    let nextView = allowed.indexOf(view) >= 0 ? view : "list";
    if (nextView === "detail" && !botDraft) {
      nextView = "list";
    }
    if (nextView !== botsSubView) {
      closeFloatingMenu();
    }
    botsSubView = nextView;
    const overviewEl = el("bots-overview-view");
    const detailEl = el("bots-detail-view");
    const maintEl = el("bots-maintenance-view");
    if (overviewEl) {
      overviewEl.classList.toggle("hidden", botsSubView !== "list");
    }
    if (detailEl) {
      detailEl.classList.toggle("hidden", botsSubView !== "detail");
    }
    if (maintEl) {
      maintEl.classList.toggle("hidden", botsSubView !== "maintenance");
    }
    syncMainContentBotsClass();
  }

  /**
   * 切换单机器人详情页的 4 个平铺分页签（模型与分流 / 接入渠道 / 权限组 / 工作空间），保留未保存草稿。
   * @param {string} subTab
   */
  function setBotDetailSubTab(subTab) {
    closeFloatingMenu();
    const normalizedTab = subTab === "channel" ? "channels" : subTab;
    const allowed = ["routing", "channels", "permissions", "workspace"];
    botDetailSubTab = allowed.indexOf(normalizedTab) >= 0 ? normalizedTab : "routing";
    document.querySelectorAll(".bot-subtab-btn").forEach(function (btn) {
      const target = btn.getAttribute("data-bot-subtab");
      const active = target === botDetailSubTab;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-selected", active ? "true" : "false");
    });
    const panels = {
      routing: el("bot-subpanel-routing"),
      channels: el("bot-subpanel-channels"),
      permissions: el("bot-subpanel-permissions"),
      workspace: el("bot-subpanel-workspace")
    };
    Object.keys(panels).forEach(function (key) {
      if (panels[key]) {
        panels[key].classList.toggle("hidden", key !== botDetailSubTab);
      }
    });
    const refreshModelsBtn = el("btn-refresh-harness-models");
    if (refreshModelsBtn) {
      refreshModelsBtn.classList.toggle("hidden", botDetailSubTab !== "routing");
    }
    const rightNote = el("bot-subtab-right-note");
    if (rightNote) {
      if (botDetailSubTab === "channels") {
        rightNote.textContent = "选中渠道后，统一管理连接与聊天窗口";
        rightNote.classList.remove("hidden");
      } else if (botDetailSubTab === "permissions") {
        rightNote.textContent = "仅对当前机器人生效";
        rightNote.classList.remove("hidden");
      } else {
        rightNote.textContent = "";
        rightNote.classList.add("hidden");
      }
    }
    if (botDraft) {
      if (botDetailSubTab === "channels") {
        renderBotChannelsTab();
        fetchChannelWindowsForActive();
      } else if (botDetailSubTab === "permissions") {
        renderBotPermissionsTab();
      }
    }
  }

  /**
   * 从当前草稿的 channels 与 permission_groups 反向同步旧版顶层单渠道字段与 owner_user_ids，确保草稿与后端完全一致。
   */
  function syncLegacyBotFieldsFromChannels() {
    if (!botDraft) {
      return;
    }
    const channels = Array.isArray(botDraft.channels) ? botDraft.channels : [];
    const groups = Array.isArray(botDraft.permission_groups) ? botDraft.permission_groups : [];
    const primary = channels.find(function (c) { return c.channel === "wecom" && c.enabled; })
      || channels.find(function (c) { return c.enabled; })
      || channels.find(function (c) { return c.channel === "wecom"; })
      || channels[0];
    if (primary) {
      botDraft.channel = primary.channel || "wecom";
      botDraft.enabled = Boolean(primary.enabled);
      botDraft.app_id = String(primary.app_id || "").trim();
      botDraft.secret = String(primary.secret || "");
    } else {
      botDraft.enabled = true;
      botDraft.app_id = "";
      botDraft.secret = "";
    }
    botDraft.channels_initialized = true;
    const superIds = {};
    groups.forEach(function (g) {
      if (g && g.is_super_admin) {
        superIds[g.id] = true;
      }
    });
    const derivedOwners = [];
    const seen = {};
    channels.forEach(function (ch) {
      (ch.window_configs || []).forEach(function (wc) {
        if (wc && wc.session_key && wc.session_key.indexOf("dm:") === 0 && wc.permission_group_id && superIds[wc.permission_group_id]) {
          const uid = wc.session_key.slice(3).trim();
          if (uid && !seen[uid]) {
            seen[uid] = true;
            derivedOwners.push(uid);
          }
        }
      });
    });
    botDraft.owner_user_ids = derivedOwners;
  }

  /**
   * 将详情页跨页签的表单输入框同步回内存草稿对象，确保切换分类与脏检查一致。
   */
  function syncBotDraftFromInputs() {
    if (!botDraft) {
      return;
    }
    syncLegacyBotFieldsFromChannels();
    if (el("bot-workspace-root")) {
      const wsInput = el("bot-workspace-root").value.trim();
      const activeOverrides = getActiveBotOverrides();
      botDraft.workspace_root = wsInput;
      botDraft.orchestrator_workspace = activeOverrides.orchOverride || "";
      botDraft.tasks_workspace_root = activeOverrides.tasksOverride || "";
      botDraft.repositories_root = activeOverrides.repoOverride || "";
    }
  }

  /**
   * 刷新详情页顶部标题、连接状态副文案与“未保存”提示标记。
   */
  function updateBotDirtyBadge() {
    if (!botDraft) {
      return;
    }
    syncBotDraftFromInputs();
    const helpers = window.HaroUiHelpers;
    const isDirty = helpers.isBotDraftDirty(botDraftBaselineSig, botDraft);
    const dirtyPill = el("bot-detail-dirty-pill");
    if (dirtyPill) {
      dirtyPill.classList.toggle("hidden", !isDirty);
    }
    const titleEl = el("bot-detail-title");
    if (titleEl) {
      titleEl.textContent = (botDraft.name || "").trim() || "未命名机器人";
    }
  }

  /**
   * 返回机器人列表前检测是否有未保存修改；如有改动先弹确认框避免误丢草稿。
   */
  function requestBackToBotsOverview() {
    if (!botDraft) {
      setBotsSubView("list");
      return;
    }
    syncBotDraftFromInputs();
    if (window.HaroUiHelpers.isBotDraftDirty(botDraftBaselineSig, botDraft)) {
      openConfirmDialog({
        title: "放弃未保存修改？",
        desc: "当前机器人的配置有尚未保存的调整，直接返回列表将丢弃这些改动。",
        okText: "放弃并返回",
        danger: true,
        onConfirm: function () {
          botDraft = null;
          selectedBotId = null;
          botDraftBaselineSig = "";
          setBotsSubView("list");
          renderBotList();
        }
      });
      return;
    }
    botDraft = null;
    selectedBotId = null;
    botDraftBaselineSig = "";
    setBotsSubView("list");
    renderBotList();
  }

  function renderBotList() {
    const box = el("bot-cards-grid");
    if (!box) {
      return;
    }
    clearNode(box);
    const bots = (currentState && currentState.settings && currentState.settings.bots) || [];
    const harnesses = (currentState && currentState.harnesses) || [];
    const helpers = window.HaroUiHelpers;

    if (bots.length === 0) {
      const empty = document.createElement("div");
      empty.className = "rule-empty-state";
      empty.textContent = "暂无已配置机器人，点击右上角「+ 新建机器人」开始创建。";
      box.appendChild(empty);
      return;
    }

    bots.forEach(function (bot) {
      const card = document.createElement("div");
      card.className = "bot-overview-card";
      card.setAttribute("role", "button");
      card.setAttribute("tabindex", "0");
      card.addEventListener("click", function () {
        selectBot(bot, { resetSubTab: true });
      });
      card.addEventListener("keydown", function (ev) {
        if (ev.key === "Enter" || ev.key === " ") {
          ev.preventDefault();
          selectBot(bot, { resetSubTab: true });
        }
      });

      const top = document.createElement("div");
      top.className = "bot-overview-card-top";

      const name = document.createElement("div");
      name.className = "bot-overview-card-name";
      const localOnly = helpers.isLocalOnlyBot(bot);
      const online = isBotOnline(bot);
      const dot = document.createElement("span");
      dot.className = (online || localOnly) ? "status-dot ok" : "status-dot";
      name.appendChild(dot);
      name.appendChild(document.createTextNode(bot.name || "未命名机器人"));

      const pill = document.createElement("span");
      const botChannels = Array.isArray(bot.channels)
        ? bot.channels
        : [{ channel: bot.channel, enabled: bot.enabled }];
      const supportedChannels = botChannels.filter(function (c) {
        return c && isSupportedChannelKind(c.channel);
      });
      const anyEnabled = supportedChannels.some(function (c) { return c.enabled; });
      if (localOnly || botChannels.length === 0) {
        pill.className = "pill pill-ok";
        pill.textContent = "本地就绪";
      } else if (supportedChannels.length === 0) {
        pill.className = "pill pill-muted";
        pill.textContent = channelName(bot.channel) + " · 预留";
      } else if (online) {
        pill.className = "pill pill-ok";
        const onlineKinds = [];
        supportedChannels.forEach(function (c) {
          if (isChannelOnline(bot.id, c)) {
            const label = window.HaroUiHelpers.formatChannelShortLabel(c.channel, "");
            if (onlineKinds.indexOf(label) === -1) {
              onlineKinds.push(label);
            }
          }
        });
        pill.textContent = (onlineKinds.length > 0 ? onlineKinds.join(" · ") : "渠道") + "在线";
      } else {
        pill.className = "pill pill-warn";
        pill.textContent = anyEnabled ? "连接中" : "已暂停";
      }

      top.appendChild(name);
      top.appendChild(pill);
      card.appendChild(top);

      const summary = helpers.summarizeBotRouting(bot, harnesses);
      const list = document.createElement("div");
      list.className = "bot-overview-summary-list";

      [
        ["对话", summary.orchestratorSummary],
        ["任务", summary.workerSummary],
        ["分流规则", summary.ruleSummaryText]
      ].forEach(function (pair) {
        const row = document.createElement("div");
        row.className = "bot-overview-summary-row";
        const lbl = document.createElement("span");
        lbl.className = "bot-overview-summary-label";
        lbl.textContent = pair[0];
        const val = document.createElement("span");
        val.className = "bot-overview-summary-val";
        val.textContent = pair[1];
        val.title = pair[1];
        row.appendChild(lbl);
        row.appendChild(val);
        list.appendChild(row);
      });
      card.appendChild(list);

      const foot = document.createElement("div");
      foot.className = "bot-overview-card-foot";
      const chSpan = document.createElement("span");
      chSpan.className = "hint";
      const chCount = Array.isArray(bot.channels) ? bot.channels.length : 1;
      chSpan.textContent = chCount === 0
        ? "本地直聊（未接外部渠道）"
        : (chCount > 1
          ? (channelName(bot.channel) + " 等 " + chCount + " 个渠道")
          : channelName(bot.channels && bot.channels[0] ? bot.channels[0].channel : bot.channel));
      const actionCue = document.createElement("span");
      actionCue.textContent = "进入配置 →";
      foot.appendChild(chSpan);
      foot.appendChild(actionCue);
      card.appendChild(foot);

      box.appendChild(card);
    });
  }

  /**
   * 关闭当前打开的自定义浮动下拉菜单并清理外部点击与滚动监听。
   */
  function closeFloatingMenu() {
    if (!activeFloatingMenu) {
      return;
    }
    const state = activeFloatingMenu;
    activeFloatingMenu = null;
    if (state.menuEl && state.menuEl.parentNode) {
      state.menuEl.parentNode.removeChild(state.menuEl);
    }
    if (state.triggerEl) {
      state.triggerEl.classList.remove("is-open");
      state.triggerEl.setAttribute("aria-expanded", "false");
    }
    if (state.cleanup) {
      state.cleanup();
    }
  }

  /**
   * 在触发按钮正下方（空间不足时自动向上翻转）展示统一的极简浮动菜单，支持滚动与固定底项。
   * @param {HTMLElement} triggerEl
   * @param {Object} opts
   */
  function openFloatingMenu(triggerEl, opts) {
    if (!triggerEl) {
      return;
    }
    if (activeFloatingMenu && activeFloatingMenu.triggerEl === triggerEl) {
      closeFloatingMenu();
      return;
    }
    closeFloatingMenu();

    const menu = document.createElement("div");
    menu.className = "cfg-floating-menu";
    menu.setAttribute("role", opts.role || "listbox");
    const rect = triggerEl.getBoundingClientRect();
    const minWidth = Math.max(Math.round(rect.width), opts.minWidth || 180);
    const maxWidth = opts.maxWidth || Math.min(360, window.innerWidth - 24);
    menu.style.minWidth = minWidth + "px";
    menu.style.maxWidth = maxWidth + "px";

    const scrollBox = document.createElement("div");
    scrollBox.className = "cfg-floating-menu-scroll";

    function buildItemNode(item, isFooter) {
      if (item.divider) {
        const div = document.createElement("div");
        div.className = "cfg-menu-divider";
        return div;
      }
      if (item.staticText) {
        const row = document.createElement("div");
        row.className = "cfg-menu-item cfg-menu-item--static";
        row.textContent = item.staticText;
        return row;
      }
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "cfg-menu-item"
        + (item.danger ? " cfg-menu-item--danger" : "")
        + (isFooter ? " cfg-menu-item--footer" : "")
        + (item.accentFooter ? " floating-menu-item--footer-link" : "");
      btn.setAttribute("role", opts.role === "menu" ? "menuitem" : "option");
      if (item.selected) {
        btn.setAttribute("aria-selected", "true");
      }
      if (item.disabled) {
        btn.disabled = true;
      }

      const main = document.createElement("span");
      main.className = "cfg-menu-item-main";
      if (typeof item.available === "boolean") {
        const dot = document.createElement("span");
        dot.className = "cfg-tool-dot " + (item.available ? "is-available" : "is-unavailable");
        main.appendChild(dot);
      }
      if (item.sub) {
        const col = document.createElement("span");
        col.style.display = "flex";
        col.style.flexDirection = "column";
        col.style.gap = "2px";
        col.style.minWidth = "0";
        const label = document.createElement("span");
        label.className = "cfg-menu-item-label";
        label.textContent = item.label || "";
        const sub = document.createElement("span");
        sub.style.fontSize = "11.5px";
        sub.style.color = "var(--muted)";
        sub.style.whiteSpace = "normal";
        sub.style.lineHeight = "1.35";
        sub.textContent = item.sub;
        col.appendChild(label);
        col.appendChild(sub);
        main.appendChild(col);
      } else {
        const label = document.createElement("span");
        label.className = "cfg-menu-item-label";
        label.textContent = item.label || "";
        main.appendChild(label);
      }
      btn.appendChild(main);

      if (item.lockText || item.meta || opts.showCheckColumn || item.selected) {
        const right = document.createElement("span");
        right.className = "cfg-menu-item-right";
        if (item.lockText) {
          const lk = document.createElement("span");
          lk.className = "floating-menu-item-lock";
          lk.textContent = item.lockText;
          right.appendChild(lk);
        }
        if (item.meta) {
          const meta = document.createElement("span");
          meta.className = "cfg-menu-item-meta";
          meta.textContent = item.meta;
          right.appendChild(meta);
        }
        if (item.selected) {
          const chk = document.createElement("span");
          chk.className = "cfg-menu-check";
          chk.appendChild(createSvgIcon("check"));
          right.appendChild(chk);
        } else if (opts.showCheckColumn && !item.lockText) {
          const pad = document.createElement("span");
          pad.className = "cfg-menu-check-placeholder";
          right.appendChild(pad);
        }
        btn.appendChild(right);
      }

      btn.addEventListener("click", function (ev) {
        ev.stopPropagation();
        closeFloatingMenu();
        if (typeof item.onSelect === "function") {
          item.onSelect();
        }
      });
      return btn;
    }

    if (opts.headerText) {
      const hdr = document.createElement("div");
      hdr.className = "floating-menu-header-note";
      hdr.textContent = opts.headerText;
      menu.appendChild(hdr);
    }

    (opts.items || []).forEach(function (item) {
      scrollBox.appendChild(buildItemNode(item, false));
    });
    menu.appendChild(scrollBox);

    if (opts.footerItem) {
      const foot = document.createElement("div");
      foot.className = "cfg-menu-footer";
      foot.appendChild(buildItemNode(opts.footerItem, true));
      menu.appendChild(foot);
    }

    document.body.appendChild(menu);

    const menuRect = menu.getBoundingClientRect();
    let left = opts.alignRight ? (rect.right - menuRect.width) : rect.left;
    if (left + menuRect.width > window.innerWidth - 12) {
      left = window.innerWidth - menuRect.width - 12;
    }
    if (left < 12) {
      left = 12;
    }
    const spaceBelow = window.innerHeight - rect.bottom - 12;
    const spaceAbove = rect.top - 12;
    let top = rect.bottom + 6;
    if (menuRect.height > spaceBelow && spaceAbove > spaceBelow) {
      top = Math.max(12, rect.top - menuRect.height - 6);
    }
    menu.style.left = Math.round(left) + "px";
    menu.style.top = Math.round(top) + "px";

    triggerEl.classList.add("is-open");
    triggerEl.setAttribute("aria-expanded", "true");

    function handleOutsidePointer(ev) {
      if (menu.contains(ev.target) || triggerEl.contains(ev.target)) {
        return;
      }
      floatingMenuDismissedOnPointerDown = true;
      window.setTimeout(function () {
        floatingMenuDismissedOnPointerDown = false;
      }, 0);
      closeFloatingMenu();
    }
    function handleWindowScroll(ev) {
      if (ev.target && menu.contains(ev.target)) {
        return;
      }
      closeFloatingMenu();
    }
    function handleWindowResize() {
      closeFloatingMenu();
    }

    document.addEventListener("mousedown", handleOutsidePointer, true);
    window.addEventListener("scroll", handleWindowScroll, true);
    window.addEventListener("resize", handleWindowResize);

    activeFloatingMenu = {
      menuEl: menu,
      triggerEl: triggerEl,
      cleanup: function () {
        document.removeEventListener("mousedown", handleOutsidePointer, true);
        window.removeEventListener("scroll", handleWindowScroll, true);
        window.removeEventListener("resize", handleWindowResize);
      }
    };
  }

  /**
   * 获取当前可用工具清单，后端尚未返回时退回默认三工具，支持未来扩展任意数量工具。
   * @returns {Array<Object>}
   */
  function getSelectableHarnesses() {
    const list = (currentState && Array.isArray(currentState.harnesses) && currentState.harnesses.length > 0)
      ? currentState.harnesses
      : [
          { kind: "codex", display_name: "Codex", available: false },
          { kind: "claude_code", display_name: "Claude Code", available: false },
          { kind: "antigravity", display_name: "Antigravity", available: false }
        ];
    return list;
  }

  /**
   * 展开可扩展工具下拉菜单（圆点与文字共同表达可用状态，勾号标示已选，超过 6 项菜单内滚动）。
   * @param {HTMLElement} triggerEl
   * @param {string} currentKind
   * @param {Function} onSelect
   */
  function openToolMenu(triggerEl, currentKind, onSelect) {
    const helpers = window.HaroUiHelpers;
    const harnesses = getSelectableHarnesses();
    const items = harnesses.map(function (h) {
      return {
        label: helpers.formatHarnessShortName(harnesses, h.kind),
        available: Boolean(h.available),
        meta: h.available ? "可用" : "未连接",
        selected: h.kind === currentKind,
        onSelect: function () {
          onSelect(h.kind);
        }
      };
    });
    openFloatingMenu(triggerEl, {
      items: items,
      showCheckColumn: true,
      minWidth: Math.max(220, Math.round(triggerEl.getBoundingClientRect().width))
    });
  }

  /**
   * 展开模型下拉菜单（首项「跟随工具默认」、中间列出工具模型、末项固定「手动输入其他模型…」）。
   * @param {HTMLElement} triggerEl
   * @param {Object} opts
   */
  function openModelMenu(triggerEl, opts) {
    const helpers = window.HaroUiHelpers;
    const harnesses = (currentState && currentState.harnesses) || [];
    const harnessInfo = helpers.findHarnessInfo(harnesses, opts.harnessKind);
    const resolved = helpers.resolveModelAndEffortOptions(
      harnessInfo,
      opts.modelValue,
      opts.effortValue,
      opts.harnessKind,
      opts.role
    );
    const cleanModel = helpers.normalizeModelToken(opts.modelValue);
    const inCustom = Boolean(opts.customMode || resolved.isCustomModel);

    const items = [
      {
        label: "跟随工具默认",
        selected: !inCustom && !cleanModel,
        onSelect: function () {
          opts.onSelectPreset("");
        }
      }
    ];
    if (resolved.models.length > 0) {
      items.push({ divider: true });
      resolved.models.forEach(function (m) {
        const display = String(m.label || m.id).replace(/[（(]别名[^）)]*[）)]/g, "").trim();
        items.push({
          label: display,
          selected: !inCustom && cleanModel === m.id,
          onSelect: function () {
            opts.onSelectPreset(m.id);
          }
        });
      });
    }

    openFloatingMenu(triggerEl, {
      items: items,
      footerItem: {
        label: "手动输入其他模型...",
        selected: inCustom,
        onSelect: function () {
          opts.onSelectCustom();
        }
      },
      showCheckColumn: true,
      minWidth: Math.max(240, Math.round(triggerEl.getBoundingClientRect().width))
    });
  }

  /**
   * 展开思考深度下拉菜单（仅列当前所选模型支持的档位，锁定时禁止展开）。
   * @param {HTMLElement} triggerEl
   * @param {Object} opts
   */
  function openEffortMenu(triggerEl, opts) {
    const helpers = window.HaroUiHelpers;
    const harnesses = (currentState && currentState.harnesses) || [];
    const harnessInfo = helpers.findHarnessInfo(harnesses, opts.harnessKind);
    const resolved = helpers.resolveModelAndEffortOptions(
      harnessInfo,
      opts.modelValue,
      opts.effortValue,
      opts.harnessKind,
      opts.role
    );
    if (resolved.effortLocked) {
      return;
    }
    const cleanEffort = helpers.normalizeModelToken(opts.effortValue);
    const items = [
      {
        label: "自动",
        selected: !cleanEffort,
        onSelect: function () {
          opts.onSelect("");
        }
      }
    ];
    if (resolved.efforts.length > 0) {
      items.push({ divider: true });
      resolved.efforts.forEach(function (eff) {
        items.push({
          label: helpers.formatCompactEffortLabel(eff.id, resolved.efforts),
          selected: cleanEffort === eff.id,
          onSelect: function () {
            opts.onSelect(eff.id);
          }
        });
      });
    }
    if (resolved.effortOutOfCatalog && cleanEffort) {
      items.push({ divider: true });
      items.push({
        label: cleanEffort,
        meta: "当前保留",
        selected: true,
        onSelect: function () {
          opts.onSelect(cleanEffort);
        }
      });
    }

    openFloatingMenu(triggerEl, {
      items: items,
      showCheckColumn: true,
      minWidth: Math.max(168, Math.round(triggerEl.getBoundingClientRect().width))
    });
  }

  /**
   * 计算模型按钮收起态展示文本（跟随默认、所选模型名或「手动输入其他模型...」）。
   * @param {Object} resolved
   * @param {string} cleanModel
   * @param {boolean} showCustom
   * @returns {string}
   */
  function resolveModelTriggerLabel(resolved, cleanModel, showCustom) {
    if (showCustom) {
      return "手动输入其他模型...";
    }
    if (!cleanModel) {
      return "跟随工具默认";
    }
    for (let i = 0; i < resolved.models.length; i += 1) {
      if (resolved.models[i] && resolved.models[i].id === cleanModel) {
        return String(resolved.models[i].label || cleanModel).replace(/[（(]别名[^）)]*[）)]/g, "").trim();
      }
    }
    return cleanModel;
  }

  /**
   * 同步校验并展示自定义模型输入框的即时错误提示（无异常时保持界面零干扰）。
   * @param {HTMLElement|null} errEl
   * @param {string} rawVal
   * @param {boolean} requireNonEmpty
   * @returns {boolean}
   */
  function syncCustomModelError(errEl, rawVal, requireNonEmpty) {
    if (!errEl) {
      return true;
    }
    const helpers = window.HaroUiHelpers;
    const clean = helpers.normalizeModelToken(rawVal);
    if (requireNonEmpty && !clean) {
      errEl.textContent = "请填写模型名称";
      errEl.classList.remove("hidden");
      return false;
    }
    if (!helpers.isValidModelToken(rawVal)) {
      errEl.textContent = "仅允许字母、数字及 . _ : / -（开头须为字母或数字）";
      errEl.classList.remove("hidden");
      return false;
    }
    errEl.classList.add("hidden");
    return true;
  }

  /**
   * 统一刷新「对话」或「任务」单行三段选择器（工具 / 模型 / 思考深度）及条件手填输入框。
   * @param {Object} opts
   */
  function renderRoleModelControls(opts) {
    const helpers = window.HaroUiHelpers;
    const harnesses = (currentState && currentState.harnesses) || [];
    const harnessInfo = helpers.findHarnessInfo(harnesses, opts.harnessKind);
    const resolved = helpers.resolveModelAndEffortOptions(
      harnessInfo,
      opts.modelValue,
      opts.effortValue,
      opts.harnessKind,
      opts.role
    );
    const cleanModel = helpers.normalizeModelToken(opts.modelValue);
    const cleanEffort = helpers.normalizeModelToken(opts.effortValue);
    const showCustom = Boolean(customModelExpanded[opts.customKey] || resolved.isCustomModel);

    const harnessValEl = el(opts.prefix + "-harness-value");
    if (harnessValEl) {
      harnessValEl.textContent = helpers.formatHarnessShortName(harnesses, opts.harnessKind);
    }

    const modelValEl = el(opts.prefix + "-model-value");
    if (modelValEl) {
      modelValEl.textContent = resolveModelTriggerLabel(resolved, cleanModel, showCustom);
    }
    const modelBtn = el("btn-" + opts.prefix + "-model");
    if (modelBtn) {
      modelBtn.title = !cleanModel && !showCustom
        ? ("跟随工具默认（" + resolved.defaultModelLabel + "）")
        : "";
    }

    const customWrap = el(opts.prefix + "-model-custom-wrap");
    const customInput = el(opts.prefix + "-model-custom-input");
    const customErr = el(opts.prefix + "-model-custom-error");
    if (customWrap) {
      customWrap.classList.toggle("hidden", !showCustom);
    }
    if (customInput && document.activeElement !== customInput) {
      customInput.value = cleanModel;
    }
    if (customErr && customInput) {
      if (!showCustom) {
        customErr.classList.add("hidden");
      } else {
        syncCustomModelError(customErr, customInput.value, false);
      }
    }

    const effortBtn = el("btn-" + opts.prefix + "-effort");
    const effortValEl = el(opts.prefix + "-effort-value");
    if (effortBtn) {
      effortBtn.disabled = Boolean(resolved.effortLocked);
      effortBtn.title = resolved.effortLocked ? (resolved.lockReason || "由模型自动决定") : "";
    }
    if (effortValEl) {
      effortValEl.textContent = resolved.effortLocked
        ? "自动"
        : helpers.formatCompactEffortLabel(cleanEffort, resolved.efforts);
    }
  }

  /**
   * 主动触发所有工具的模型与可用状态探测，并平滑更新界面选项。
   * @param {HTMLButtonElement=} triggerBtn
   */
  function refreshHarnessCatalog(triggerBtn) {
    const btns = [el("btn-probe-harnesses"), el("btn-refresh-harness-models")].filter(Boolean);
    btns.forEach(function (b) {
      b.disabled = true;
    });
    const textSpan = triggerBtn ? triggerBtn.querySelector("span:last-child") : null;
    const origLabel = textSpan ? textSpan.textContent : "";
    if (textSpan) {
      textSpan.textContent = "刷新中...";
    }
    apiGet("/api/harnesses")
      .then(function (res) {
        if (res.status_code === 0 && currentState) {
          currentState.harnesses = res.data.harnesses || [];
          renderSidebarHarnesses(currentState.harnesses);
          renderBotList();
          if (botsSubView === "detail" && botDraft) {
            syncBotDraftFromInputs();
            renderBotEditor();
          }
          if (ruleModalState.open) {
            renderRuleModal();
          }
          showToast("已刷新各工具可用模型");
        } else if (res) {
          showToast("刷新模型失败：" + (res.status_msg || "未知错误"));
        }
      })
      .catch(function (err) {
        showToast("刷新模型失败：" + ((err && err.message) ? err.message : "网络错误"));
      })
      .finally(function () {
        btns.forEach(function (b) {
          b.disabled = false;
        });
        if (textSpan && origLabel) {
          textSpan.textContent = origLabel;
        }
      });
  }

  /**
   * 判定指定机器人的指定渠道是否在线。
   * @param {string} botId
   * @param {Object} ch
   * @returns {boolean}
   */
  function getChannelRuntimeStatus(botId, ch) {
    if (!ch) {
      return { online: false, bot_username: null, last_error: null };
    }
    const rtMap = (currentState && currentState.channel_runtime_status) || {};
    const rkey = String(botId || "").trim() + ":" + String(ch.id || "").trim();
    const st = rtMap[rkey] || {};
    return {
      online: Boolean(st.online),
      bot_username: st.bot_username || (ch.bot_username ? String(ch.bot_username).replace(/^@+/, "") : null),
      last_error: st.last_error || null
    };
  }

  function getChannelSecretMask(botId, ch) {
    if (!ch) {
      return "";
    }
    const settings = (currentState && currentState.settings) || {};
    const masks = settings.channel_secret_masks || {};
    const rkey = String(botId || "").trim() + ":" + String(ch.id || "").trim();
    return masks[rkey] || "";
  }

  function isChannelOnline(botId, ch) {
    if (!ch || !isSupportedChannelKind(ch.channel) || !ch.enabled) {
      return false;
    }
    const chFlags = (currentState && currentState.channel_online_flags) || {};
    const rkey = String(botId || "").trim() + ":" + String(ch.id || "").trim();
    if (typeof chFlags[rkey] === "boolean") {
      return chFlags[rkey];
    }
    const rt = getChannelRuntimeStatus(botId, ch);
    if (rt.online) {
      return true;
    }
    const botFlags = (currentState && currentState.bot_online_flags) || {};
    return Boolean(ch.id === "ch_primary" && botFlags[botId]);
  }

  /**
   * 检查指定渠道是否已在本地保存 Secret（含未保存的新填草稿）。
   * @param {string} botId
   * @param {Object} ch
   * @returns {boolean}
   */
  function hasChannelSecret(botId, ch) {
    if (!ch) {
      return false;
    }
    if (String(ch.secret || "").trim()) {
      return true;
    }
    const settings = (currentState && currentState.settings) || {};
    const chFlags = settings.channel_secret_flags || {};
    const rkey = String(botId || "").trim() + ":" + String(ch.id || "").trim();
    if (typeof chFlags[rkey] === "boolean") {
      return chFlags[rkey];
    }
    const botFlags = settings.bot_secret_flags || {};
    return Boolean(ch.id === "ch_primary" && botFlags[botId]);
  }

  /**
   * 返回当前选中的接入渠道对象（若未选中或不存在则自动回落至首条渠道）。
   * @returns {Object|null}
   */
  function getActiveBotChannel() {
    if (!botDraft || !Array.isArray(botDraft.channels) || botDraft.channels.length === 0) {
      return null;
    }
    const found = botDraft.channels.find(function (c) {
      return c && c.id === activeChannelId;
    });
    if (found) {
      return found;
    }
    activeChannelId = botDraft.channels[0].id;
    return botDraft.channels[0];
  }

  /**
   * 按平台类型挑选素净单色图标。
   * @param {string} kind
   * @returns {string}
   */
  function pickChannelIconName(kind) {
    if (kind === "telegram") {
      return "telegram";
    }
    if (kind === "kook") {
      return "kook";
    }
    if (kind === "feishu") {
      return "feishu";
    }
    if (kind === "dingtalk") {
      return "dingtalk";
    }
    return "messages";
  }

  /**
   * 脱敏展示 App ID / Bot ID，避免长串挤压顶栏。
   * @param {string} rawId
   * @returns {string}
   */
  function maskChannelAppId(rawId) {
    const clean = String(rawId || "").trim();
    if (!clean) {
      return "未填写 Bot ID";
    }
    if (clean.length <= 12) {
      return clean;
    }
    return clean.slice(0, 8) + "…";
  }

  /**
   * 格式化最近活跃时间为简洁大白话相对时间。
   * @param {number} tsMs
   * @param {boolean} hasHistory
   * @returns {string}
   */
  function formatWindowRelativeTime(tsMs, hasHistory) {
    if (!hasHistory || !tsMs) {
      return "预配置 · 尚未发过消息";
    }
    const diffSec = Math.max(0, Math.floor((Date.now() - Number(tsMs)) / 1000));
    if (diffSec < 60) {
      return "刚刚活跃";
    }
    if (diffSec < 3600) {
      return Math.floor(diffSec / 60) + " 分钟前活跃";
    }
    if (diffSec < 86400) {
      return Math.floor(diffSec / 3600) + " 小时前活跃";
    }
    const days = Math.floor(diffSec / 86400);
    if (days === 1) {
      return "昨天活跃";
    }
    if (days < 30) {
      return days + " 天前活跃";
    }
    return formatMaintTime(tsMs) + " 活跃";
  }

  /**
   * 格式化回复方式枚举为中文标签。
   * @param {string} mode
   * @returns {string}
   */
  function formatReplyModeLabel(mode) {
    if (mode === "silent") {
      return "静默观察";
    }
    if (mode === "mention_only") {
      return "仅 @ 回复";
    }
    return "自动回复";
  }

  /**
   * 从服务端拉取当前选中渠道下的真实聊天窗口列表（自动过滤本地联调 sim_* 假账号）。
   */
  function fetchChannelWindowsForActive() {
    if (!botDraft || !botDraft.id) {
      return;
    }
    const ch = getActiveBotChannel();
    if (!ch || !ch.id) {
      return;
    }
    const cacheKey = botDraft.id + ":" + ch.id;
    const seq = ++channelWindowsFetchSeq;
    apiGet("/api/bots/channel-windows?bot_id=" + encodeURIComponent(botDraft.id) + "&channel_id=" + encodeURIComponent(ch.id))
      .then(function (res) {
        if (seq !== channelWindowsFetchSeq) {
          return;
        }
        if (res && res.status_code === 0 && res.data && Array.isArray(res.data.windows)) {
          channelWindowsCache[cacheKey] = res.data.windows;
          if (res.data.runtime_status && currentState) {
            currentState.channel_runtime_status = currentState.channel_runtime_status || {};
            currentState.channel_runtime_status[cacheKey] = res.data.runtime_status;
          }
          if (botDetailSubTab === "channels" && botDraft) {
            renderBotChannelsTab();
          }
        }
      })
      .catch(function () {
        // 保留已有缓存或草稿窗口，不打断编辑
      });
  }

  /**
   * 将服务端真实窗口快照与本地未保存草稿的 window_configs 合并为当前渠道的展示行列表。
   * @param {Object} ch
   * @returns {Array<Object>}
   */
  function buildMergedChannelWindows(ch) {
    if (!botDraft || !ch) {
      return [];
    }
    const cacheKey = String(botDraft.id || "") + ":" + String(ch.id || "");
    const serverRows = Array.isArray(channelWindowsCache[cacheKey]) ? channelWindowsCache[cacheKey] : [];
    const groups = Array.isArray(botDraft.permission_groups) ? botDraft.permission_groups : [];
    const groupById = {};
    groups.forEach(function (g) {
      groupById[g.id] = g;
    });
    const defaultGroup = groupById[ch.default_permission_group_id]
      || groups.find(function (g) { return !g.is_super_admin; })
      || groups[0];

    const draftWinMap = {};
    (ch.window_configs || []).forEach(function (wc) {
      if (wc && wc.session_key) {
        draftWinMap[wc.session_key] = wc;
      }
    });

    const out = [];
    const seen = {};
    serverRows.forEach(function (row) {
      if (!row || !row.session_key || seen[row.session_key]) {
        return;
      }
      seen[row.session_key] = true;
      const wc = draftWinMap[row.session_key] || null;
      const defaultReply = row.chat_type === "group" ? "mention_only" : "auto";
      const explicitGid = wc ? (wc.permission_group_id || null) : (row.permission_group_id || null);
      const effGroup = (explicitGid && groupById[explicitGid]) ? groupById[explicitGid] : defaultGroup;
      out.push({
        session_key: row.session_key,
        chat_type: row.chat_type === "group" ? "group" : "dm",
        chat_id: row.chat_id || row.session_key.replace(/^(dm|group):/, ""),
        display_name: row.display_name || row.chat_id || row.session_key,
        updated_at: row.updated_at || 0,
        has_history: Boolean(row.has_history),
        reply_mode: (wc && wc.reply_mode) || row.reply_mode || defaultReply,
        explicit_reply_mode: wc ? (wc.reply_mode || null) : (row.explicit_reply_mode || null),
        permission_group_id: explicitGid,
        effective_group: effGroup,
        is_default_group: !explicitGid
      });
    });

    (ch.window_configs || []).forEach(function (wc) {
      if (!wc || !wc.session_key || seen[wc.session_key]) {
        return;
      }
      seen[wc.session_key] = true;
      const isGroup = wc.session_key.indexOf("group:") === 0;
      const chatId = wc.session_key.replace(/^(dm|group):/, "");
      const defaultReply = isGroup ? "mention_only" : "auto";
      const explicitGid = wc.permission_group_id || null;
      const effGroup = (explicitGid && groupById[explicitGid]) ? groupById[explicitGid] : defaultGroup;
      const displayName = isGroup
        ? ("群聊 · " + tailTag(chatId))
        : resolveUserFallback(chatId, "");
      out.push({
        session_key: wc.session_key,
        chat_type: isGroup ? "group" : "dm",
        chat_id: chatId,
        display_name: displayName || chatId,
        updated_at: 0,
        has_history: false,
        reply_mode: wc.reply_mode || defaultReply,
        explicit_reply_mode: wc.reply_mode || null,
        permission_group_id: explicitGid,
        effective_group: effGroup,
        is_default_group: !explicitGid
      });
    });

    out.sort(function (a, b) {
      const aSuper = a.effective_group && a.effective_group.is_super_admin ? 1 : 0;
      const bSuper = b.effective_group && b.effective_group.is_super_admin ? 1 : 0;
      if (aSuper !== bSuper) {
        return bSuper - aSuper;
      }
      return (b.updated_at || 0) - (a.updated_at || 0);
    });
    return out;
  }

  /**
   * 更新当前选中渠道中某个窗口的回复方式或权限组覆盖配置。
   * @param {Object} ch
   * @param {string} sessionKey
   * @param {{reply_mode?: string|null, permission_group_id?: string|null}} patch
   */
  function upsertChannelWindowConfig(ch, sessionKey, patch) {
    if (!ch || !sessionKey) {
      return;
    }
    ch.window_configs = Array.isArray(ch.window_configs) ? ch.window_configs : [];
    let existing = ch.window_configs.find(function (w) {
      return w && w.session_key === sessionKey;
    });
    if (!existing) {
      existing = {
        session_key: sessionKey,
        reply_mode: null,
        permission_group_id: null
      };
      ch.window_configs.push(existing);
    }
    if (Object.prototype.hasOwnProperty.call(patch, "reply_mode")) {
      existing.reply_mode = patch.reply_mode || null;
    }
    if (Object.prototype.hasOwnProperty.call(patch, "permission_group_id")) {
      existing.permission_group_id = patch.permission_group_id || null;
    }
    syncLegacyBotFieldsFromChannels();
    renderBotChannelsTab();
    updateBotDirtyBadge();
  }

  /**
   * 弹出权限组自定义气泡下拉（带来源提示、群聊灰锁超级管理员与底部跳转「权限组」分页）。
   * @param {HTMLElement} triggerEl
   * @param {Object} opts
   */
  function openPermissionGroupMenu(triggerEl, opts) {
    if (!botDraft || !triggerEl) {
      return;
    }
    const helpers = window.HaroUiHelpers;
    const groups = Array.isArray(botDraft.permission_groups) ? botDraft.permission_groups : [];
    const items = [];
    if (opts.allowFollowDefault) {
      const defGroup = groups.find(function (g) { return g.id === opts.defaultGroupId; });
      items.push({
        label: "跟随渠道默认（" + (defGroup ? defGroup.name : "默认访客") + "）",
        sub: defGroup ? helpers.summarizePermissionGroup(defGroup) : "自动随渠道默认组生效",
        selected: !opts.selectedGroupId,
        onSelect: function () {
          opts.onSelect(null);
        }
      });
      items.push({ divider: true });
    }
    groups.forEach(function (g) {
      const lockedForGroup = Boolean(opts.forbidSuperAdmin && g.is_super_admin);
      items.push({
        label: g.name,
        sub: helpers.summarizePermissionGroup(g),
        selected: Boolean(opts.selectedGroupId && opts.selectedGroupId === g.id),
        disabled: lockedForGroup,
        lockText: lockedForGroup ? "仅私聊可选" : "",
        onSelect: function () {
          if (!lockedForGroup) {
            opts.onSelect(g.id);
          }
        }
      });
    });

    openFloatingMenu(triggerEl, {
      role: "listbox",
      alignRight: true,
      minWidth: 256,
      maxWidth: 320,
      showCheckColumn: true,
      headerText: "来自本机器人「权限组」分页",
      items: items,
      footerItem: {
        label: "前往「权限组」分页管理 ↗",
        accentFooter: true,
        onSelect: function () {
          setBotDetailSubTab("permissions");
        }
      }
    });
  }

  /**
   * 同步底部预配置表单的权限组选项（选择群聊时自动过滤超级管理员组）。
   */
  function renderPreconfigPermSelect() {
    const permSelect = el("ch-preconfig-perm");
    const typeSelect = el("ch-preconfig-type");
    if (!permSelect || !botDraft) {
      return;
    }
    const ch = getActiveBotChannel();
    const isGroup = typeSelect && typeSelect.value === "group";
    const prevVal = permSelect.value;
    clearNode(permSelect);
    const followOpt = document.createElement("option");
    followOpt.value = "";
    const defGroup = (botDraft.permission_groups || []).find(function (g) {
      return ch && g.id === ch.default_permission_group_id;
    });
    followOpt.textContent = "跟随默认（" + (defGroup ? defGroup.name : "默认访客") + "）";
    permSelect.appendChild(followOpt);

    (botDraft.permission_groups || []).forEach(function (g) {
      const opt = document.createElement("option");
      opt.value = g.id;
      opt.textContent = g.name + (isGroup && g.is_super_admin ? "（仅私聊可选）" : "");
      if (isGroup && g.is_super_admin) {
        opt.disabled = true;
      }
      permSelect.appendChild(opt);
    });
    if (prevVal && Array.prototype.some.call(permSelect.options, function (o) { return o.value === prevVal && !o.disabled; })) {
      permSelect.value = prevVal;
    } else {
      permSelect.value = "";
    }
  }

  /**
   * 渲染第 2 分页「接入渠道」：顶部渠道选择栏 + 当前渠道一体化大面板（连接凭证 + 默认组 + 真实聊天窗口）。
   */
  function renderBotChannelsTab() {
    if (!botDraft) {
      return;
    }
    window.HaroUiHelpers.normalizeBotChannelsAndPermissions(botDraft);
    const stripEl = el("bot-channel-strip");
    const panelEl = el("bot-channel-panel");
    const emptyEl = el("bot-channels-empty-state");
    if (!stripEl) {
      return;
    }

    const channelsList = Array.isArray(botDraft.channels) ? botDraft.channels : [];
    const ch = getActiveBotChannel();

    // 1. 顶部渠道选择条（即使零外部渠道也保留「+ 新增渠道」按钮，便于随时挂载）
    clearNode(stripEl);
    channelsList.forEach(function (item) {
      const active = Boolean(ch && item.id === ch.id);
      const online = isChannelOnline(botDraft.id, item);
      const winCount = buildMergedChannelWindows(item).length;
      const btn = document.createElement("button");
      btn.type = "button";
      btn.setAttribute("role", "tab");
      btn.setAttribute("aria-selected", active ? "true" : "false");
      btn.className = "ch-strip-card" + (active ? " is-active" : "");

      const left = document.createElement("div");
      left.className = "ch-strip-card-left";
      const iconBox = document.createElement("span");
      iconBox.className = "ch-strip-icon";
      iconBox.appendChild(createSvgIcon(pickChannelIconName(item.channel)));

      const meta = document.createElement("div");
      meta.className = "ch-strip-meta";
      const nameEl = document.createElement("span");
      nameEl.className = "ch-strip-name";
      nameEl.textContent = item.name || channelName(item.channel);

      const subEl = document.createElement("span");
      subEl.className = "ch-strip-sub";
      const supported = isSupportedChannelKind(item.channel);
      const itemRt = getChannelRuntimeStatus(botDraft.id, item);
      const hasErr = Boolean(supported && item.enabled && !online && itemRt.last_error);
      const dot = document.createElement("span");
      dot.className = "ch-strip-dot"
        + (online ? " is-online" : (hasErr ? " is-error" : (supported && item.enabled ? " is-pending" : "")));
      const stateText = !supported
        ? "架构预留"
        : (online ? "在线" : (hasErr ? "连接异常" : (item.enabled ? "连接中" : "未启用")));
      const subText = document.createElement("span");
      subText.className = "ch-strip-sub-text";
      subText.textContent = stateText + " · " + winCount + " 个窗口";
      subEl.appendChild(dot);
      subEl.appendChild(subText);

      meta.appendChild(nameEl);
      meta.appendChild(subEl);
      left.appendChild(iconBox);
      left.appendChild(meta);
      btn.appendChild(left);

      if (active) {
        const badge = document.createElement("span");
        badge.className = "ch-strip-badge";
        badge.textContent = "当前";
        btn.appendChild(badge);
      }

      btn.addEventListener("click", function () {
        if (activeChannelId !== item.id) {
          activeChannelId = item.id;
          channelWindowsFilter = { type: "all", query: "" };
          if (el("ch-windows-search")) {
            el("ch-windows-search").value = "";
          }
          resetSecretInputVisibility(el("ch-tg-token-input"), el("btn-ch-tg-toggle-token"));
          renderBotChannelsTab();
          fetchChannelWindowsForActive();
        }
      });
      stripEl.appendChild(btn);
    });

    const addBtn = document.createElement("button");
    addBtn.type = "button";
    addBtn.id = "btn-add-bot-channel";
    addBtn.className = "ch-strip-add";
    const addTitle = document.createElement("span");
    addTitle.className = "ch-strip-add-title";
    addTitle.textContent = "+ 新增渠道";
    const addSub = document.createElement("span");
    addSub.className = "ch-strip-add-sub";
    addSub.textContent = "企微 · Telegram · KOOK · 飞书 · 钉钉";
    addBtn.appendChild(addTitle);
    addBtn.appendChild(addSub);
    addBtn.addEventListener("click", function () {
      openChannelCredModal(-1);
    });
    stripEl.appendChild(addBtn);

    if (!ch || channelsList.length === 0) {
      stripEl.classList.add("hidden");
      if (emptyEl) {
        emptyEl.classList.remove("hidden");
      }
      if (panelEl) {
        panelEl.classList.add("hidden");
      }
      return;
    }
    stripEl.classList.remove("hidden");
    if (emptyEl) {
      emptyEl.classList.add("hidden");
    }
    if (panelEl) {
      panelEl.classList.remove("hidden");
    }

    // 2. 当前渠道连接与凭证顶栏
    const panelIcon = el("ch-panel-icon");
    if (panelIcon) {
      clearNode(panelIcon);
      panelIcon.appendChild(createSvgIcon(pickChannelIconName(ch.channel)));
    }
    if (el("ch-panel-name")) {
      el("ch-panel-name").textContent = ch.name || channelName(ch.channel);
    }
    const online = isChannelOnline(botDraft.id, ch);
    const supported = isSupportedChannelKind(ch.channel);
    const rtStatus = getChannelRuntimeStatus(botDraft.id, ch);
    const hasErr = Boolean(supported && ch.enabled && rtStatus.last_error);
    const statusBadge = el("ch-panel-status-badge");
    if (statusBadge) {
      statusBadge.className = "ch-status-badge"
        + (online ? " is-online" : (hasErr ? " is-error" : (supported && ch.enabled ? " is-pending" : "")));
      if (!supported) {
        statusBadge.textContent = "● 架构预留";
      } else if (online) {
        statusBadge.textContent = hasErr ? "● 已连接 · 发送异常" : "● 已连接";
      } else if (hasErr) {
        statusBadge.textContent = "● 连接异常";
      } else {
        statusBadge.textContent = ch.enabled ? "● 等待连接" : "● 未启用";
      }
    }
    const usernamePill = el("ch-panel-username-pill");
    if (usernamePill) {
      const isTokenOnly = ["telegram", "kook", "discord", "slack"].includes(ch.channel);
      const uname = isTokenOnly ? (rtStatus.bot_username || ch.bot_username || "") : "";
      if (uname) {
        usernamePill.textContent = ch.channel === "telegram"
          ? ("@" + String(uname).replace(/^@+/, ""))
          : String(uname);
        usernamePill.classList.remove("hidden");
      } else {
        usernamePill.textContent = "";
        usernamePill.classList.add("hidden");
      }
    }
    const editCredLabel = el("btn-edit-channel-cred-label");
    if (editCredLabel) {
      editCredLabel.textContent = (ch.channel === "telegram" || ch.channel === "kook") ? "编辑渠道" : "编辑凭证";
    }
    const credSummary = el("ch-panel-cred-summary");
    if (credSummary) {
      const secretSaved = hasChannelSecret(botDraft.id, ch);
      const secretMask = getChannelSecretMask(botDraft.id, ch);
      if (["telegram", "discord", "slack"].includes(ch.channel)) {
        const connHint = online
          ? "官方长轮询在线"
          : (hasErr ? ("连接失败：" + rtStatus.last_error) : (ch.enabled ? "官方长轮询 · 等待连接" : "已暂停连接"));
        const tokPart = ch.secret && ch.secret.trim()
          ? "Token 已填写（未保存）"
          : (secretSaved ? ("Token 已保存" + (secretMask ? " (" + secretMask + ")" : "")) : "Token 未填写");
        const proxyPart = ch.proxy_url && ch.proxy_url.trim()
          ? "已配自定义代理"
          : "沿用系统/环境代理";
        credSummary.textContent = (hasErr ? rtStatus.last_error : (ch.channel === "telegram" ? connHint : (online ? "Socket online / 长连接在线" : (ch.enabled ? "Connecting / 正在连接" : "Paused / 已暂停")))) + " · " + tokPart + " · " + proxyPart;
      } else if (ch.channel === "kook") {
        const connHint = online
          ? "官方 WebSocket 长连接在线"
          : (hasErr ? ("连接失败：" + rtStatus.last_error) : (ch.enabled ? "官方 WebSocket · 等待连接" : "已暂停连接"));
        const tokPart = ch.secret && ch.secret.trim()
          ? "Token 已填写（未保存）"
          : (secretSaved ? ("Token 已保存" + (secretMask ? " (" + secretMask + ")" : "")) : "Token 未填写");
        credSummary.textContent = connHint + " · " + tokPart;
      } else {
        const idLabel = ch.channel === "wecom" ? "Bot ID" : "App ID";
        const connHint = !supported
          ? "扩展渠道已预留，配置可先保存"
          : (online ? "长连接在线" : (ch.enabled ? "已开启长连接" : "已暂停连接"));
        credSummary.textContent = connHint
          + " · " + idLabel + " " + maskChannelAppId(ch.app_id)
          + " · " + (secretSaved ? "密钥已保存" : "密钥未填写");
      }
    }
    if (el("ch-panel-enabled")) {
      el("ch-panel-enabled").checked = Boolean(ch.enabled);
    }

    // 2b. Token 类渠道（Telegram / KOOK）行内配置区（Bot Token + 可选代理 + 测试连接）
    const tgBar = el("ch-telegram-config-bar");
    if (tgBar) {
      const isTg = ch.channel === "telegram";
      const isKook = ch.channel === "kook";
      const isTokenCh = isTg || isKook;
      tgBar.classList.toggle("hidden", !isTokenCh);
      if (el("ch-tg-proxy-row")) {
        el("ch-tg-proxy-row").classList.toggle("hidden", !isTg);
      }
      if (isTokenCh) {
        const secretSaved = hasChannelSecret(botDraft.id, ch);
        const secretMask = getChannelSecretMask(botDraft.id, ch);
        const tokInput = el("ch-tg-token-input");
        if (tokInput) {
          tokInput.placeholder = secretSaved
            ? ("已安全保存" + (secretMask ? "（" + secretMask + "）" : "") + "，留空保持不变，输入新值可替换")
            : (isKook
                ? "粘贴 KOOK 开发者中心颁发的 Bot Token（如 1/MTIz...==）"
                : "粘贴 BotFather 颁发的 Bot Token，如 123456:ABC-DEF...");
          if (document.activeElement !== tokInput) {
            tokInput.value = ch.secret || "";
          }
        }
        const proxyInput = el("ch-tg-proxy-input");
        if (proxyInput && document.activeElement !== proxyInput) {
          proxyInput.value = isTg ? (ch.proxy_url || "") : "";
        }
        const fbEl = el("ch-tg-verify-feedback");
        if (fbEl) {
          const fbKey = String(botDraft.id || "") + ":" + String(ch.id || "");
          const fb = telegramInlineFeedback[fbKey] || null;
          if (fb && fb.message) {
            fbEl.textContent = fb.message;
            fbEl.className = "ch-tg-feedback"
              + (fb.status === "ok" ? " is-ok" : (fb.status === "error" ? " is-error" : ""));
          } else if (rtStatus.last_error && ch.enabled && !online) {
            fbEl.textContent = "最近连接错误：" + rtStatus.last_error;
            fbEl.className = "ch-tg-feedback is-error";
          } else {
            fbEl.textContent = "";
            fbEl.className = "ch-tg-feedback hidden";
          }
        }
      }
    }

    const preconfigInput = el("ch-preconfig-id");
    if (preconfigInput) {
      preconfigInput.placeholder = ch.channel === "telegram"
        ? "输入 Telegram 用户 ID（如 123456789）或群 Chat ID（如 -1001234567890）"
        : (ch.channel === "kook"
            ? "输入 KOOK 用户 ID（私聊）或文字频道 ID（群聊），纯数字将自动补 kook_ 前缀"
            : "输入成员 ID（如 wo...）或群 ID（如 wr...）");
    }

    // 3. 新窗口默认权限组条
    const defGroup = (botDraft.permission_groups || []).find(function (g) {
      return g.id === ch.default_permission_group_id;
    }) || (botDraft.permission_groups || []).find(function (g) { return !g.is_super_admin; });
    if (el("ch-default-perm-label")) {
      el("ch-default-perm-label").textContent = defGroup ? defGroup.name : "默认访客";
    }

    // 4. 聊天窗口列表（统计、筛选、搜索与行渲染）
    const allWins = buildMergedChannelWindows(ch);
    const dmCount = allWins.filter(function (w) { return w.chat_type === "dm"; }).length;
    const groupCount = allWins.filter(function (w) { return w.chat_type === "group"; }).length;
    const explicitCount = allWins.filter(function (w) { return !w.is_default_group; }).length;
    const defaultCount = allWins.length - explicitCount;

    if (el("ch-windows-stats")) {
      el("ch-windows-stats").textContent = "共 " + allWins.length + " 个（" + explicitCount + " 个已指定，" + defaultCount + " 个走默认）";
    }
    if (el("ch-filter-all-count")) {
      el("ch-filter-all-count").textContent = String(allWins.length);
    }
    if (el("ch-filter-dm-count")) {
      el("ch-filter-dm-count").textContent = String(dmCount);
    }
    if (el("ch-filter-group-count")) {
      el("ch-filter-group-count").textContent = String(groupCount);
    }
    document.querySelectorAll("#ch-windows-filter .ch-filter-btn").forEach(function (btn) {
      const f = btn.getAttribute("data-win-filter");
      const active = f === channelWindowsFilter.type;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-selected", active ? "true" : "false");
    });

    const queryLower = String(channelWindowsFilter.query || "").trim().toLowerCase();
    const filtered = allWins.filter(function (w) {
      if (channelWindowsFilter.type === "dm" && w.chat_type !== "dm") {
        return false;
      }
      if (channelWindowsFilter.type === "group" && w.chat_type !== "group") {
        return false;
      }
      if (queryLower) {
        const hay = (w.display_name + " " + w.chat_id + " " + (w.effective_group ? w.effective_group.name : "")).toLowerCase();
        return hay.indexOf(queryLower) >= 0;
      }
      return true;
    });

    const listEl = el("bot-channel-windows-list");
    if (listEl) {
      clearNode(listEl);
      if (filtered.length === 0) {
        const empty = document.createElement("div");
        empty.className = "ch-win-empty";
        empty.textContent = allWins.length === 0
          ? "该渠道暂未收到真实人或群消息，可在下方折叠入口提前预配置账号或群 ID。"
          : "没有匹配的聊天窗口，请调整筛选条件或搜索关键词。";
        listEl.appendChild(empty);
      } else {
        filtered.forEach(function (win) {
          const isSuper = Boolean(win.effective_group && win.effective_group.is_super_admin);
          const row = document.createElement("div");
          row.className = "ch-win-row";

          const userCell = document.createElement("div");
          userCell.className = "ch-win-user";
          const avatar = document.createElement("div");
          avatar.className = "ch-win-avatar" + (isSuper ? " ch-win-avatar--super" : "");
          if (win.chat_type === "group") {
            avatar.appendChild(createSvgIcon("users"));
          } else {
            const firstChar = String(win.display_name || "用").trim().charAt(0) || "用";
            avatar.textContent = firstChar;
          }
          const meta = document.createElement("div");
          meta.className = "ch-win-meta";
          const titleRow = document.createElement("div");
          titleRow.className = "ch-win-title-row";
          const nameSpan = document.createElement("span");
          nameSpan.className = "ch-win-name";
          nameSpan.textContent = win.display_name;
          nameSpan.title = win.display_name + " (" + win.chat_id + ")";
          const kindTag = document.createElement("span");
          kindTag.className = "ch-win-kind-tag";
          kindTag.textContent = win.chat_type === "group" ? "群聊" : "私聊";
          titleRow.appendChild(nameSpan);
          titleRow.appendChild(kindTag);

          const subSpan = document.createElement("span");
          subSpan.className = "ch-win-sub";
          subSpan.textContent = formatWindowRelativeTime(win.updated_at, win.has_history);

          meta.appendChild(titleRow);
          meta.appendChild(subSpan);
          userCell.appendChild(avatar);
          userCell.appendChild(meta);

          // 中列：回复方式下拉
          const replyBtn = document.createElement("button");
          replyBtn.type = "button";
          replyBtn.className = "ch-select-btn ch-win-reply-btn";
          replyBtn.setAttribute("aria-haspopup", "listbox");
          replyBtn.setAttribute("aria-expanded", "false");
          const replyLabel = document.createElement("span");
          replyLabel.textContent = formatReplyModeLabel(win.reply_mode);
          const replyChev = document.createElement("span");
          replyChev.className = "cfg-select-chevron";
          replyChev.appendChild(createSvgIcon("chevronDown"));
          replyBtn.appendChild(replyLabel);
          replyBtn.appendChild(replyChev);
          replyBtn.addEventListener("click", function () {
            openFloatingMenu(replyBtn, {
              role: "listbox",
              minWidth: 150,
              showCheckColumn: true,
              items: [
                {
                  label: win.chat_type === "group" ? "智能插话" : "自动回复",
                  sub: win.chat_type === "group" ? "聚合消息，经门卫判断后插话" : "收到消息自动应答",
                  selected: win.reply_mode === "auto",
                  onSelect: function () {
                    upsertChannelWindowConfig(ch, win.session_key, { reply_mode: "auto" });
                  }
                },
                {
                  label: "仅 @ 回复",
                  sub: "仅响应显式 @ 或直接回复机器人",
                  selected: win.reply_mode === "mention_only",
                  onSelect: function () {
                    upsertChannelWindowConfig(ch, win.session_key, { reply_mode: "mention_only" });
                  }
                },
                {
                  label: "静默观察",
                  sub: "仅记录消息不主动回复",
                  selected: win.reply_mode === "silent",
                  onSelect: function () {
                    upsertChannelWindowConfig(ch, win.session_key, { reply_mode: "silent" });
                  }
                }
              ]
            });
          });

          // 右列：权限组下拉
          const permBtn = document.createElement("button");
          permBtn.type = "button";
          permBtn.className = "ch-select-btn ch-win-perm-btn"
            + (isSuper ? " ch-select-btn--super" : (win.is_default_group ? " ch-select-btn--default-val" : ""));
          permBtn.setAttribute("aria-haspopup", "listbox");
          permBtn.setAttribute("aria-expanded", "false");
          const permLabel = document.createElement("span");
          permLabel.className = "ch-win-perm-label";
          const gName = win.effective_group ? win.effective_group.name : "默认访客";
          permLabel.textContent = win.is_default_group ? (gName + " (默认)") : gName;
          const permChev = document.createElement("span");
          permChev.className = "cfg-select-chevron";
          permChev.appendChild(createSvgIcon("chevronDown"));
          permBtn.appendChild(permLabel);
          permBtn.appendChild(permChev);
          permBtn.addEventListener("click", function () {
            openPermissionGroupMenu(permBtn, {
              selectedGroupId: win.permission_group_id,
              defaultGroupId: ch.default_permission_group_id,
              allowFollowDefault: true,
              forbidSuperAdmin: win.chat_type === "group",
              onSelect: function (nextGid) {
                upsertChannelWindowConfig(ch, win.session_key, { permission_group_id: nextGid });
              }
            });
          });

          row.appendChild(userCell);
          row.appendChild(replyBtn);
          row.appendChild(permBtn);
          listEl.appendChild(row);
        });
      }
    }

    renderPreconfigPermSelect();
  }

  /**
   * 渲染第 3 分页「权限组」：当前机器人的极简可自定义权限组列表。
   */
  function renderBotPermissionsTab() {
    if (!botDraft) {
      return;
    }
    const helpers = window.HaroUiHelpers;
    helpers.normalizeBotChannelsAndPermissions(botDraft);
    const box = el("bot-perm-groups-list");
    if (!box) {
      return;
    }
    clearNode(box);

    const scopeEl = el("perm-info-scope-text");
    if (scopeEl) {
      const botName = (botDraft.name || "").trim() || "当前机器人";
      scopeEl.textContent = "这里的权限组只归「" + botName + "」独立持有，在「接入渠道」给每个人或群选组时直接下拉使用，不会影响其他机器人。";
    }

    const groups = botDraft.permission_groups || [];
    groups.forEach(function (group, idx) {
      const usage = helpers.countPermissionGroupReferences(botDraft, group.id);
      const row = document.createElement("div");
      row.className = "perm-group-row";

      const iconWrap = document.createElement("div");
      iconWrap.className = "perm-group-icon" + (group.is_super_admin ? " perm-group-icon--super" : "");
      const iconName = group.is_super_admin
        ? "crown"
        : (!group.allow_spawn_task ? "shield" : (group.readonly_only ? "search" : "sliders"));
      iconWrap.appendChild(createSvgIcon(iconName));

      const main = document.createElement("div");
      main.className = "perm-group-main";

      const titleRow = document.createElement("div");
      titleRow.className = "perm-group-title-row";
      const nameEl = document.createElement("span");
      nameEl.className = "perm-group-name";
      nameEl.textContent = group.name || "未命名权限组";
      titleRow.appendChild(nameEl);

      if (group.is_super_admin) {
        const t1 = document.createElement("span");
        t1.className = "perm-tag perm-tag--dark";
        t1.textContent = "全部开放 · 仅私聊";
        titleRow.appendChild(t1);
      } else if (!group.allow_spawn_task) {
        const t2 = document.createElement("span");
        t2.className = "perm-tag";
        t2.textContent = "仅纯聊天";
        titleRow.appendChild(t2);
      } else if (group.readonly_only) {
        const t3 = document.createElement("span");
        t3.className = "perm-tag perm-tag--accent";
        t3.textContent = "物理只读";
        titleRow.appendChild(t3);
      } else {
        const t4 = document.createElement("span");
        t4.className = "perm-tag";
        t4.textContent = "允许派单";
        titleRow.appendChild(t4);
      }
      if (usage.channelDefaultCount > 0) {
        const defTag = document.createElement("span");
        defTag.className = "perm-tag";
        defTag.textContent = "渠道默认";
        titleRow.appendChild(defTag);
      }
      main.appendChild(titleRow);

      const summaryEl = document.createElement("div");
      summaryEl.className = "perm-group-summary";
      summaryEl.textContent = group.description || helpers.summarizePermissionGroup(group);
      main.appendChild(summaryEl);

      const customRules = Array.isArray(group.custom_rules) ? group.custom_rules.filter(Boolean) : [];
      if (customRules.length > 0) {
        const preview = document.createElement("div");
        preview.className = "perm-group-rules-preview";
        customRules.slice(0, 2).forEach(function (ruleText) {
          const chip = document.createElement("span");
          chip.className = "perm-rule-mini-chip";
          chip.textContent = ruleText;
          chip.title = ruleText;
          preview.appendChild(chip);
        });
        if (customRules.length > 2) {
          const moreChip = document.createElement("span");
          moreChip.className = "perm-rule-mini-chip";
          moreChip.textContent = "+" + (customRules.length - 2) + " 条规则";
          preview.appendChild(moreChip);
        }
        main.appendChild(preview);
      }

      const usageCol = document.createElement("div");
      usageCol.className = "perm-group-usage";
      const usageNum = document.createElement("span");
      usageNum.className = "perm-group-usage-num";
      if (usage.channelDefaultCount === 0 && usage.windowCount === 0) {
        usageNum.textContent = "暂未引用";
      } else {
        const parts = [];
        if (usage.channelDefaultCount > 0) {
          parts.push(usage.channelDefaultCount + " 个渠道默认");
        }
        if (usage.windowCount > 0) {
          parts.push(usage.windowCount + " 个窗口");
        }
        usageNum.textContent = parts.join(" · ");
      }
      const usageSub = document.createElement("span");
      usageSub.className = "perm-group-usage-sub";
      usageSub.textContent = usage.channelNames.length > 0 ? usage.channelNames.slice(0, 2).join("、") : "可在接入渠道选用";
      usageCol.appendChild(usageNum);
      usageCol.appendChild(usageSub);

      const editBtn = document.createElement("button");
      editBtn.type = "button";
      editBtn.className = "cfg-rule-edit-btn";
      editBtn.textContent = "编辑";
      editBtn.addEventListener("click", function (ev) {
        ev.stopPropagation();
        openPermGroupModal(idx);
      });
      row.style.cursor = "pointer";
      row.addEventListener("click", function () {
        openPermGroupModal(idx);
      });

      row.appendChild(iconWrap);
      row.appendChild(main);
      row.appendChild(usageCol);
      row.appendChild(editBtn);
      box.appendChild(row);
    });
  }

  /**
   * 渲染 500px 权限组编辑弹窗中的自定义规则条目列表。
   */
  function renderPermModalCustomRules() {
    const listEl = el("perm-modal-rules-list");
    if (!listEl || !permModalState.draft) {
      return;
    }
    clearNode(listEl);
    const rules = Array.isArray(permModalState.draft.custom_rules) ? permModalState.draft.custom_rules : [];
    if (rules.length === 0) {
      const empty = document.createElement("div");
      empty.className = "perm-custom-rules-empty";
      empty.textContent = "暂无自定义规则，在下方输入大白话要求（如「禁止对外报价」）按回车添加。";
      listEl.appendChild(empty);
      return;
    }
    rules.forEach(function (text, i) {
      const item = document.createElement("div");
      item.className = "perm-custom-rule-item";
      const idxEl = document.createElement("span");
      idxEl.className = "perm-custom-rule-idx";
      idxEl.textContent = String(i + 1) + ".";
      const txtEl = document.createElement("span");
      txtEl.className = "perm-custom-rule-text";
      txtEl.textContent = text;
      const rmBtn = document.createElement("button");
      rmBtn.type = "button";
      rmBtn.className = "perm-custom-rule-rm";
      rmBtn.setAttribute("aria-label", "删除规则");
      rmBtn.textContent = "×";
      rmBtn.addEventListener("click", function () {
        if (!permModalState.draft) {
          return;
        }
        permModalState.draft.custom_rules.splice(i, 1);
        renderPermModalCustomRules();
      });
      item.appendChild(idxEl);
      item.appendChild(txtEl);
      item.appendChild(rmBtn);
      listEl.appendChild(item);
    });
  }

  /**
   * 将权限组弹窗中规则输入框的文本追加到自定义规则列表。
   * @param {string=} explicitText
   */
  function appendPermModalCustomRule(explicitText) {
    if (!permModalState.draft) {
      return;
    }
    const input = el("perm-modal-rule-input");
    const raw = typeof explicitText === "string" ? explicitText : (input ? input.value : "");
    const clean = String(raw || "").trim().slice(0, 240);
    if (!clean) {
      return;
    }
    permModalState.draft.custom_rules = window.HaroUiHelpers.normalizeCustomPermissionRules(
      (permModalState.draft.custom_rules || []).concat([clean])
    );
    if (typeof explicitText !== "string" && input) {
      input.value = "";
    }
    renderPermModalCustomRules();
  }

  /**
   * 刷新 500px 权限组编辑弹窗的控件状态。
   */
  function renderPermGroupModal() {
    if (!permModalState.open || !permModalState.draft || !botDraft) {
      return;
    }
    const d = permModalState.draft;
    const isEdit = permModalState.editIndex >= 0;
    if (el("perm-modal-title")) {
      el("perm-modal-title").textContent = isEdit ? "编辑权限组" : "新建权限组";
    }
    if (el("btn-perm-modal-more")) {
      el("btn-perm-modal-more").classList.toggle("hidden", !isEdit);
    }

    const usageBanner = el("perm-modal-usage-banner");
    if (usageBanner) {
      if (isEdit) {
        const usage = window.HaroUiHelpers.countPermissionGroupReferences(botDraft, d.id);
        if (usage.channelDefaultCount > 0 || usage.windowCount > 0) {
          const botTitle = (botDraft.name || "").trim() || "当前机器人";
          usageBanner.textContent = "在「" + botTitle + "」下已被 "
            + usage.channelDefaultCount + " 个渠道默认、" + usage.windowCount + " 个窗口直接引用";
          usageBanner.classList.remove("hidden");
        } else {
          usageBanner.classList.add("hidden");
        }
      } else {
        usageBanner.classList.add("hidden");
      }
    }

    const nameInp = el("perm-modal-name");
    if (nameInp && document.activeElement !== nameInp) {
      nameInp.value = d.name || "";
    }
    const descInp = el("perm-modal-desc");
    if (descInp && document.activeElement !== descInp) {
      descInp.value = d.description || "";
    }

    const superBanner = el("perm-modal-super-banner");
    const guardrailsBox = el("perm-modal-guardrails");
    if (superBanner) {
      superBanner.classList.toggle("hidden", !d.is_super_admin);
    }
    if (guardrailsBox) {
      guardrailsBox.classList.toggle("hidden", Boolean(d.is_super_admin));
    }

    if (!d.is_super_admin) {
      const allowSpawnEl = el("perm-modal-allow-spawn");
      const readonlyEl = el("perm-modal-readonly-only");
      const readonlyRow = el("perm-modal-readonly-row");
      if (allowSpawnEl) {
        allowSpawnEl.checked = Boolean(d.allow_spawn_task);
      }
      if (readonlyEl) {
        readonlyEl.checked = d.allow_spawn_task ? Boolean(d.readonly_only) : true;
        readonlyEl.disabled = !d.allow_spawn_task;
      }
      if (readonlyRow) {
        readonlyRow.classList.toggle("is-locked", !d.allow_spawn_task);
      }
    }
    renderPermModalCustomRules();
  }

  /**
   * 打开 500px 权限组编辑/新建弹窗。
   * @param {number} editIndex
   */
  function openPermGroupModal(editIndex) {
    if (!botDraft) {
      return;
    }
    closeFloatingMenu();
    const groups = botDraft.permission_groups || [];
    const existing = editIndex >= 0 && groups[editIndex] ? groups[editIndex] : null;
    const draft = existing
      ? {
          id: existing.id,
          name: existing.name || "",
          is_super_admin: Boolean(existing.is_super_admin),
          allow_spawn_task: Boolean(existing.allow_spawn_task),
          readonly_only: Boolean(existing.readonly_only),
          custom_rules: Array.isArray(existing.custom_rules) ? existing.custom_rules.slice() : [],
          description: existing.description || ""
        }
      : {
          id: "pg_" + Date.now().toString(36),
          name: "",
          is_super_admin: false,
          allow_spawn_task: true,
          readonly_only: true,
          custom_rules: [],
          description: ""
        };
    permModalState = {
      open: true,
      editIndex: existing ? editIndex : -1,
      draft: draft,
      initialGroupsSnapshot: groups.slice(),
      reordered: false
    };
    if (el("perm-modal-name-error")) {
      el("perm-modal-name-error").classList.add("hidden");
    }
    if (el("perm-modal-rule-input")) {
      el("perm-modal-rule-input").value = "";
    }
    renderPermGroupModal();
    el("perm-group-modal").classList.remove("hidden");
    if (el("perm-modal-name")) {
      el("perm-modal-name").focus();
    }
  }

  /**
   * 关闭 500px 权限组编辑弹窗；取消时若曾调整过排序则自动恢复。
   * @param {{restoreOrder?: boolean}=} opts
   */
  function closePermGroupModal(opts) {
    closeFloatingMenu();
    const shouldRestore = Boolean(opts && opts.restoreOrder);
    if (shouldRestore && permModalState.reordered && botDraft && Array.isArray(permModalState.initialGroupsSnapshot)) {
      botDraft.permission_groups = permModalState.initialGroupsSnapshot.slice();
      renderBotPermissionsTab();
      updateBotDirtyBadge();
    }
    permModalState = {
      open: false,
      editIndex: -1,
      draft: null,
      initialGroupsSnapshot: null,
      reordered: false
    };
    if (el("perm-group-modal")) {
      el("perm-group-modal").classList.add("hidden");
    }
  }

  /**
   * 校验并提交权限组编辑结果至机器人草稿。
   */
  function commitPermGroupModal() {
    if (!permModalState.open || !permModalState.draft || !botDraft) {
      return;
    }
    appendPermModalCustomRule();
    const nameInp = el("perm-modal-name");
    const nameErr = el("perm-modal-name-error");
    const cleanName = String(nameInp ? nameInp.value : permModalState.draft.name || "").trim();
    if (!cleanName) {
      if (nameErr) {
        nameErr.classList.remove("hidden");
      }
      if (nameInp) {
        nameInp.focus();
      }
      return;
    }
    if (nameErr) {
      nameErr.classList.add("hidden");
    }

    const descInp = el("perm-modal-desc");
    const d = permModalState.draft;
    const isSuper = Boolean(d.is_super_admin);
    const allowSpawn = isSuper || Boolean(d.allow_spawn_task);
    const readonlyOnly = isSuper ? false : (!allowSpawn ? true : Boolean(d.readonly_only));
    const nextGroup = {
      id: d.id || ("pg_" + Date.now().toString(36)),
      name: cleanName,
      is_super_admin: isSuper,
      allow_spawn_task: allowSpawn,
      readonly_only: readonlyOnly,
      custom_rules: window.HaroUiHelpers.normalizeCustomPermissionRules(d.custom_rules),
      description: String(descInp ? descInp.value : d.description || "").trim()
    };

    botDraft.permission_groups = botDraft.permission_groups || [];
    if (permModalState.editIndex >= 0 && permModalState.editIndex < botDraft.permission_groups.length) {
      botDraft.permission_groups[permModalState.editIndex] = nextGroup;
    } else {
      botDraft.permission_groups.push(nextGroup);
    }

    syncLegacyBotFieldsFromChannels();
    closePermGroupModal();
    renderBotPermissionsTab();
    renderBotChannelsTab();
    updateBotDirtyBadge();
  }

  /**
   * 删除当前编辑中的权限组，并把被其引用的渠道默认或窗口安全回退到兜底组。
   */
  function deleteEditingPermGroup() {
    if (!permModalState.open || permModalState.editIndex < 0 || !botDraft) {
      return;
    }
    const groups = botDraft.permission_groups || [];
    const target = groups[permModalState.editIndex];
    if (!target) {
      return;
    }
    const superCount = groups.filter(function (g) { return g.is_super_admin; }).length;
    const nonSuperCount = groups.filter(function (g) { return !g.is_super_admin; }).length;
    if (target.is_super_admin && superCount <= 1) {
      showToast("至少需要保留 1 个超级管理员权限组");
      return;
    }
    if (!target.is_super_admin && nonSuperCount <= 1) {
      showToast("至少需要保留 1 个普通/兜底权限组");
      return;
    }
    const usage = window.HaroUiHelpers.countPermissionGroupReferences(botDraft, target.id);
    const fallback = groups.find(function (g) { return g.id !== target.id && !g.is_super_admin && g.id === "guest"; })
      || groups.find(function (g) { return g.id !== target.id && !g.is_super_admin; });
    const doRemove = function () {
      botDraft.permission_groups.splice(permModalState.editIndex, 1);
      (botDraft.channels || []).forEach(function (ch) {
        if (ch.default_permission_group_id === target.id && fallback) {
          ch.default_permission_group_id = fallback.id;
        }
        (ch.window_configs || []).forEach(function (wc) {
          if (wc.permission_group_id === target.id) {
            wc.permission_group_id = null;
          }
        });
      });
      syncLegacyBotFieldsFromChannels();
      closePermGroupModal();
      renderBotPermissionsTab();
      renderBotChannelsTab();
      updateBotDirtyBadge();
      showToast("已删除权限组「" + target.name + "」（点击右上角「保存」后生效）");
    };

    if (usage.channelDefaultCount > 0 || usage.windowCount > 0) {
      openConfirmDialog({
        title: "删除权限组「" + target.name + "」？",
        desc: "该组正被 " + usage.channelDefaultCount + " 个渠道默认、" + usage.windowCount
          + " 个窗口引用；删除后这些引用会自动安全回落到「" + (fallback ? fallback.name : "默认访客") + "」。",
        okText: "确认删除",
        danger: true,
        onConfirm: doRemove
      });
    } else {
      doRemove();
    }
  }

  /**
   * 渲染 500px 接入渠道新增/编辑凭证弹窗内容。
   */
  function renderChannelCredModal() {
    if (!channelModalState.open || !channelModalState.draft || !botDraft) {
      return;
    }
    const d = channelModalState.draft;
    const isEdit = channelModalState.editIndex >= 0;
    if (el("ch-modal-title")) {
      el("ch-modal-title").textContent = isEdit ? "编辑渠道凭证" : "新增接入渠道";
    }
    if (el("btn-ch-modal-more")) {
      el("btn-ch-modal-more").classList.toggle("hidden", !isEdit);
    }

    const kindBox = el("ch-modal-kind-picker");
    if (kindBox) {
      clearNode(kindBox);
      CHANNEL_META.forEach(function (meta) {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.setAttribute("role", "radio");
        const selected = d.channel === meta.kind;
        btn.setAttribute("aria-checked", selected ? "true" : "false");
        btn.className = "cfg-segment-btn" + (selected ? " selected" : "");
        btn.textContent = meta.supported ? meta.name : (meta.name + " · 预留");
        btn.addEventListener("click", function () {
          if (d.channel !== meta.kind) {
            d.secret = ""; d.app_id = ""; d.bot_username = ""; d.window_configs = [];
            channelModalState.verifyFeedback = null;
          }
          d.channel = meta.kind;
          renderChannelCredModal();
        });
        kindBox.appendChild(btn);
      });
    }

    const meta = CHANNEL_META.find(function (m) { return m.kind === d.channel; }) || CHANNEL_META[0];
    const isTg = d.channel === "telegram";
    const isKook = d.channel === "kook";
    const isSocket = d.channel === "discord" || d.channel === "slack";
    const guide = {
      discord: "1. Developer Portal → New Application → Bot → Reset Token.\n2. Enable Message Content Intent (Privileged Gateway Intents).\n3. OAuth2 → bot scope: View Channels, Send Messages, Send Messages in Threads, Read Message History, Attach Files. Invite bot to your server. Private threads require membership.\n4. Paste Bot Token, set proxy if needed, Test Connection, then Save. DM: allow messages from server members. / 开启消息内容权限、邀请入服后保存。",
      slack: "1. Create Slack App → Socket Mode ON. App-Level Token: connections:write → xapp-.\n2. Bot Scopes: chat:write, files:read, files:write, channels:history, groups:history, im:history, mpim:history, app_mentions:read.\n3. Subscribe bot events: message.channels, message.groups, message.im, message.mpim, app_mention. Enable Messages tab in App Home. Install/Reinstall to Workspace → xoxb-.\n4. Invite bot into each channel, enter both tokens, Test Connection, then Save. Replies remain in the original Thread. External unlisted apps may only fetch 15 history messages per minute. / 开启 Socket Mode、订阅事件、安装后邀请入群。",
      telegram: "1. Open @BotFather → /newbot → copy Bot Token.\n2. Add bot to your group. For smart participation, @BotFather → /setprivacy → Disable; remove and re-add the bot if needed.\n3. DM: open the bot and press Start. Set proxy if needed, Test Connection, then Save. Telegram does not offer arbitrary past-chat history to bots. / 智能插话需关闭 Group Privacy。"
    };
    if (el("ch-modal-setup-guide")) el("ch-modal-setup-guide").textContent = guide[d.channel] || "";

    const isTokenOnly = isTg || isKook || d.channel === "discord";
    if (el("ch-modal-appid-field")) {
      el("ch-modal-appid-field").classList.toggle("hidden", isTokenOnly);
    }
    if (el("ch-modal-proxy-field")) {
      el("ch-modal-proxy-field").classList.toggle("hidden", !(isTg || isSocket));
    }
    if (el("ch-modal-verify-row")) {
      el("ch-modal-verify-row").classList.toggle("hidden", !(isTokenOnly || isSocket));
    }
    if (el("lbl-ch-modal-appid")) {
      el("lbl-ch-modal-appid").textContent = meta.idLabel || "Bot ID";
      el("ch-modal-appid").type = d.channel === "slack" ? "password" : "text";
      el("ch-modal-appid").placeholder = d.channel === "slack" ? "xapp-… · 留空保留已保存 Token / Leave blank to keep saved token" : "Bot ID / App ID";
    }
    if (el("lbl-ch-modal-secret")) {
      el("lbl-ch-modal-secret").textContent = meta.secretLabel;
    }
    if (el("ch-modal-secret-badge")) {
      const savedCh = isEdit ? botDraft.channels[channelModalState.editIndex] : null;
      const saved = Boolean(savedCh && savedCh.channel === d.channel && hasChannelSecret(botDraft.id, savedCh));
      const mask = savedCh ? getChannelSecretMask(botDraft.id, savedCh) : "";
      el("ch-modal-secret-badge").textContent = saved
        ? ("（已保存" + (mask ? " " + mask : "") + "）")
        : "（未填写）";
    }
    if (el("ch-modal-name")) {
      el("ch-modal-name").placeholder = isTg
        ? "例如：Telegram · 随身助手"
        : (isKook ? "例如：KOOK · 个人中枢" : "例如：企业微信 · 办公助手");
      if (document.activeElement !== el("ch-modal-name")) {
        el("ch-modal-name").value = d.name || "";
      }
    }
    if (el("ch-modal-appid") && document.activeElement !== el("ch-modal-appid")) {
      el("ch-modal-appid").value = d.app_id || "";
    }
    if (el("ch-modal-secret")) {
      el("ch-modal-secret").placeholder = isKook
        ? (isEdit ? "留空保持本地已保存 Token 不变，输入新值可替换" : "粘贴 KOOK 开发者中心颁发的 Bot Token")
        : (isTg
            ? (isEdit ? "留空保持本地已保存 Token 不变，输入新值可替换" : "粘贴 BotFather 颁发的 Bot Token，如 123456:ABC...")
            : "留空表示保持本地已保存密钥不变");
      if (document.activeElement !== el("ch-modal-secret")) {
        el("ch-modal-secret").value = d.secret || "";
      }
    }
    if (el("ch-modal-proxy") && document.activeElement !== el("ch-modal-proxy")) {
      el("ch-modal-proxy").value = d.proxy_url || "";
    }
    if (el("ch-modal-tg-feedback")) {
      const fb = channelModalState.verifyFeedback;
      if (fb && fb.message) {
        el("ch-modal-tg-feedback").textContent = fb.message;
        el("ch-modal-tg-feedback").className = "ch-modal-tg-feedback"
          + (fb.status === "ok" ? " is-ok" : (fb.status === "error" ? " is-error" : ""));
      } else if (isTg && d.bot_username) {
        el("ch-modal-tg-feedback").textContent = "已校验机器人：@" + String(d.bot_username).replace(/^@+/, "");
        el("ch-modal-tg-feedback").className = "ch-modal-tg-feedback is-ok";
      } else if (isKook && d.bot_username) {
        el("ch-modal-tg-feedback").textContent = "已校验 KOOK 机器人：" + String(d.bot_username);
        el("ch-modal-tg-feedback").className = "ch-modal-tg-feedback is-ok";
      } else {
        el("ch-modal-tg-feedback").textContent = "";
        el("ch-modal-tg-feedback").className = "ch-modal-tg-feedback";
      }
    }
    if (el("ch-modal-enabled")) {
      el("ch-modal-enabled").checked = Boolean(d.enabled);
    }
  }

  /**
   * 重置密码输入框回隐藏态（切换渠道、切换机器人或保存后调用，避免明文残留）。
   * @param {HTMLInputElement|null} inputEl
   * @param {HTMLButtonElement|null} btnEl
   */
  function resetSecretInputVisibility(inputEl, btnEl) {
    if (inputEl) {
      inputEl.type = "password";
    }
    if (btnEl) {
      btnEl.setAttribute("aria-pressed", "false");
      const iconSpan = btnEl.querySelector(".btn-icon");
      if (iconSpan) {
        clearNode(iconSpan);
        iconSpan.appendChild(createSvgIcon("eye"));
      }
    }
  }

  /**
   * 切换密码输入框的显示/隐藏状态并更新按钮图标与无障碍标记。
   * @param {HTMLInputElement|null} inputEl
   * @param {HTMLButtonElement|null} btnEl
   */
  function toggleSecretInputVisibility(inputEl, btnEl) {
    if (!inputEl || !btnEl) {
      return;
    }
    const show = inputEl.type === "password";
    inputEl.type = show ? "text" : "password";
    btnEl.setAttribute("aria-pressed", show ? "true" : "false");
    const iconSpan = btnEl.querySelector(".btn-icon");
    if (iconSpan) {
      clearNode(iconSpan);
      iconSpan.appendChild(createSvgIcon(show ? "eyeOff" : "eye"));
    }
  }

  /**
   * 调用后端 `/api/channels/telegram/verify` 实时校验 Telegram Bot Token 连通性并拿 `@username`。
   * @param {Object} opts
   */
  function runTelegramVerifyRequest(opts) {
    const btn = opts.buttonEl;
    if (btn) {
      btn.disabled = true;
      btn.textContent = "测试中...";
    }
    if (typeof opts.onStart === "function") {
      opts.onStart();
    }
    apiPost("/api/channels/telegram/verify", {
      bot_id: opts.botId || "",
      channel_id: opts.channelId || "",
      bot_token: opts.token || "",
      proxy_url: opts.proxyUrl !== undefined ? opts.proxyUrl : ""
    })
      .then(function (res) {
        if (res && res.status_code === 0 && res.data) {
          const uname = res.data.username ? String(res.data.username).replace(/^@+/, "") : "";
          const label = uname ? ("@" + uname) : (res.data.first_name || "Telegram 机器人");
          const msg = "连接成功 · 已识别 " + label;
          if (typeof opts.onSuccess === "function") {
            opts.onSuccess(res.data, msg);
          }
          showToast(msg);
        } else {
          const errMsg = (res && res.status_msg) ? res.status_msg : "连接校验失败";
          if (typeof opts.onError === "function") {
            opts.onError(errMsg);
          }
          showToast(errMsg);
        }
      })
      .catch(function (err) {
        const errMsg = "测试连接失败：" + ((err && err.message) ? err.message : "网络异常");
        if (typeof opts.onError === "function") {
          opts.onError(errMsg);
        }
        showToast(errMsg);
      })
      .finally(function () {
        if (btn) {
          btn.disabled = false;
          btn.textContent = "测试连接";
        }
      });
  }

  function runKookVerifyRequest(opts) {
    const btn = opts.buttonEl;
    if (btn) {
      btn.disabled = true;
      btn.textContent = "测试中...";
    }
    if (typeof opts.onStart === "function") {
      opts.onStart();
    }
    apiPost("/api/channels/kook/verify", {
      bot_id: opts.botId || "",
      channel_id: opts.channelId || "",
      bot_token: opts.token || ""
    })
      .then(function (res) {
        if (res && res.status_code === 0 && res.data) {
          const label = res.data.display_tag || res.data.username || "KOOK 机器人";
          const msg = "连接成功 · 已识别 " + label;
          if (typeof opts.onSuccess === "function") {
            opts.onSuccess(res.data, msg);
          }
          showToast(msg);
        } else {
          const errMsg = (res && res.status_msg) ? res.status_msg : "连接校验失败";
          if (typeof opts.onError === "function") {
            opts.onError(errMsg);
          }
          showToast(errMsg);
        }
      })
      .catch(function (err) {
        const errMsg = "测试连接失败：" + ((err && err.message) ? err.message : "网络异常");
        if (typeof opts.onError === "function") {
          opts.onError(errMsg);
        }
        showToast(errMsg);
      })
      .finally(function () {
        if (btn) {
          btn.disabled = false;
          btn.textContent = "测试连接";
        }
      });
  }

  /**
   * 打开新增/编辑接入渠道凭证弹窗。
   * @param {number} editIndex
   */
  function openChannelCredModal(editIndex) {
    if (!botDraft) {
      return;
    }
    closeFloatingMenu();
    const list = botDraft.channels || [];
    const existing = editIndex >= 0 && list[editIndex] ? list[editIndex] : null;
    const defNonSuper = (botDraft.permission_groups || []).find(function (g) { return !g.is_super_admin && g.id === "guest"; })
      || (botDraft.permission_groups || []).find(function (g) { return !g.is_super_admin; });
    if (el("ch-modal-secret")) {
      el("ch-modal-secret").type = "password";
    }
    if (el("btn-ch-modal-toggle-secret")) {
      el("btn-ch-modal-toggle-secret").setAttribute("aria-pressed", "false");
      const iconSpan = el("btn-ch-modal-toggle-secret").querySelector(".btn-icon");
      if (iconSpan) {
        clearNode(iconSpan);
        iconSpan.appendChild(createSvgIcon("eye"));
      }
    }
    channelModalState = {
      open: true,
      editIndex: existing ? editIndex : -1,
      verifyFeedback: null,
      draft: existing
        ? {
            id: existing.id,
            name: existing.name || "",
            channel: existing.channel || "wecom",
            enabled: Boolean(existing.enabled),
            app_id: existing.app_id || "",
            secret: existing.secret || "",
            proxy_url: existing.proxy_url || "",
            bot_username: existing.bot_username || "",
            default_permission_group_id: existing.default_permission_group_id || (defNonSuper ? defNonSuper.id : "guest"),
            window_configs: Array.isArray(existing.window_configs) ? existing.window_configs.slice() : []
          }
        : {
            id: "ch_" + Date.now().toString(36),
            name: "",
            channel: "telegram",
            enabled: true,
            app_id: "",
            secret: "",
            proxy_url: "",
            bot_username: "",
            default_permission_group_id: defNonSuper ? defNonSuper.id : "guest",
            window_configs: []
          }
    };
    renderChannelCredModal();
    el("channel-cred-modal").classList.remove("hidden");
    if (el("ch-modal-name")) {
      el("ch-modal-name").focus();
    }
  }

  /**
   * 关闭接入渠道凭证弹窗。
   */
  function closeChannelCredModal() {
    closeFloatingMenu();
    channelModalState = { open: false, editIndex: -1, draft: null, verifyFeedback: null };
    if (el("channel-cred-modal")) {
      el("channel-cred-modal").classList.add("hidden");
    }
  }

  /**
   * 提交渠道凭证弹窗修改到机器人草稿。
   */
  function commitChannelCredModal() {
    if (!channelModalState.open || !channelModalState.draft || !botDraft) {
      return;
    }
    const d = channelModalState.draft;
    const shortLabels = { discord: "Discord", slack: "Slack", wecom: "企业微信", telegram: "Telegram", kook: "KOOK", feishu: "飞书", dingtalk: "钉钉" };
    const cleanName = String(el("ch-modal-name") ? el("ch-modal-name").value : d.name || "").trim()
      || ((shortLabels[d.channel] || d.channel) + " · " + ((botDraft.name || "").trim() || "新渠道"));
    const isTokenOnly = ["telegram", "kook", "discord"].includes(d.channel);
    const nextChannel = {
      id: d.id || ("ch_" + Date.now().toString(36)),
      name: cleanName,
      channel: d.channel || "wecom",
      enabled: Boolean(el("ch-modal-enabled") ? el("ch-modal-enabled").checked : d.enabled),
      app_id: isTokenOnly ? "" : String(el("ch-modal-appid") ? el("ch-modal-appid").value : d.app_id || "").trim(),
      secret: String(el("ch-modal-secret") ? el("ch-modal-secret").value : d.secret || "").trim(),
      proxy_url: ["telegram", "discord", "slack"].includes(d.channel) ? String(el("ch-modal-proxy") ? el("ch-modal-proxy").value : d.proxy_url || "").trim() : "",
      bot_username: d.channel === "telegram"
        ? String(d.bot_username || "").trim().replace(/^@+/, "")
        : String(d.bot_username || "").trim(),
      default_permission_group_id: d.default_permission_group_id || "guest",
      window_configs: Array.isArray(d.window_configs) ? d.window_configs : []
    };
    botDraft.channels = botDraft.channels || [];
    if (channelModalState.editIndex >= 0 && channelModalState.editIndex < botDraft.channels.length) {
      botDraft.channels[channelModalState.editIndex] = nextChannel;
    } else {
      botDraft.channels.push(nextChannel);
    }
    activeChannelId = nextChannel.id;
    syncLegacyBotFieldsFromChannels();
    closeChannelCredModal();
    renderBotChannelsTab();
    renderBotPermissionsTab();
    updateBotDirtyBadge();
  }

  /**
   * 弹出二次确认框并删除指定接入渠道；若机器人已存在，确认后立即保存生效并断开旧连接，避免重启复活。
   * @param {number} idx
   */
  function confirmDeleteBotChannel(idx) {
    if (!botDraft || !Array.isArray(botDraft.channels)) {
      return;
    }
    const target = botDraft.channels[idx];
    if (!target) {
      return;
    }
    const chLabel = target.name || channelName(target.channel);
    const kindLabel = channelName(target.channel);
    const winCount = Array.isArray(target.window_configs) ? target.window_configs.length : 0;
    const isLastChannel = botDraft.channels.length <= 1;
    const isPersistedBot = Boolean(String(botDraft.id || "").trim());
    const descParts = [
      "将彻底移除「" + chLabel + "」（" + kindLabel + "）及其本地保存的连接凭证" + (winCount > 0 ? "与 " + winCount + " 条窗口配置" : "") + "，并立即停止该渠道的长连接/重连。"
    ];
    if (isLastChannel) {
      descParts.push("移除后该机器人将转为「纯本地直聊机器人」，不再连接外部平台，随时可重新新增渠道。");
    } else {
      descParts.push("同机器人保留的其他渠道（如 KOOK / Telegram）不受影响，会继续正常工作。");
    }

    openConfirmDialog({
      title: "删除渠道「" + chLabel + "」？",
      desc: descParts.join(" "),
      okText: isPersistedBot ? "确认删除并保存" : "确认删除",
      danger: true,
      onConfirm: function () {
        if (!botDraft || !Array.isArray(botDraft.channels)) {
          return;
        }
        const cacheKey = String(botDraft.id || "") + ":" + String(target.id || "");
        delete channelWindowsCache[cacheKey];
        delete telegramInlineFeedback[cacheKey];
        const res = window.HaroUiHelpers.removeChannelFromBotDraft(botDraft, target.id);
        activeChannelId = res.nextActiveChannelId;
        closeChannelCredModal();
        renderBotChannelsTab();
        renderBotPermissionsTab();
        updateBotDirtyBadge();
        if (isPersistedBot) {
          saveCurrentBot();
        } else {
          showToast(
            res.remainingCount === 0
              ? "已移除最后一个外部渠道，保存后将转为纯本地直聊机器人"
              : ("已移除渠道「" + chLabel + "」（点击右上角「保存」生效）")
          );
        }
      }
    });
  }

  /**
   * 打开轻量重命名机器人弹窗（从顶部「更多」菜单进入）。
   */
  function openBotRenameModal() {
    if (!botDraft || !el("bot-rename-modal")) {
      return;
    }
    closeFloatingMenu();
    if (el("bot-rename-input")) {
      el("bot-rename-input").value = botDraft.name || "";
    }
    el("bot-rename-modal").classList.remove("hidden");
    if (el("bot-rename-input")) {
      el("bot-rename-input").focus();
      el("bot-rename-input").select();
    }
  }

  /**
   * 关闭重命名机器人弹窗。
   */
  function closeBotRenameModal() {
    if (el("bot-rename-modal")) {
      el("bot-rename-modal").classList.add("hidden");
    }
  }

  /**
   * 按规则名称与关键词挑选素净单色图标，避免花哨彩色标签干扰视觉层次。
   * @param {Object} rule
   * @returns {string}
   */
  function pickRuleIconName(rule) {
    const text = (String(rule && rule.name || "") + " " + ((rule && rule.keywords) || []).join(" ")).toLowerCase();
    if (/桌面|屏幕|截屏|点击|窗口|computer/.test(text)) {
      return "pointer";
    }
    if (/网页|浏览器|飞书|文档|表格|知识库|云盘|mcp|url|http/.test(text)) {
      return "globe";
    }
    if (/分析|报告|数据|对比|核对|总结|深度|资料/.test(text)) {
      return "docSearch";
    }
    if (/代码|重构|接口|数据库|sql|bug|脚本|git|开发/.test(text)) {
      return "terminal";
    }
    return "sliders";
  }

  /**
   * 渲染极简分流规则列表：左侧图标+完整规则名与自动换行关键词，中间上下对齐工具与模型，右侧开关与编辑按钮。
   */
  function renderRoutingRules() {
    const box = el("routing-rules-list");
    if (!box) {
      return;
    }
    clearNode(box);
    const rules = (botDraft && botDraft.routing_rules) || [];
    const harnesses = (currentState && currentState.harnesses) || [];
    const helpers = window.HaroUiHelpers;

    if (rules.length === 0) {
      const empty = document.createElement("div");
      empty.className = "rule-empty-state";
      empty.textContent = "暂无分流规则，所有任务默认交给上方「任务」工具处理。";
      box.appendChild(empty);
      return;
    }

    rules.forEach(function (rule, idx) {
      const isEnabled = rule.enabled !== false;
      const row = document.createElement("div");
      row.className = "cfg-rule-row" + (isEnabled ? "" : " is-disabled");

      const iconWrap = document.createElement("div");
      iconWrap.className = "cfg-rule-icon";
      iconWrap.appendChild(createSvgIcon(pickRuleIconName(rule)));

      const main = document.createElement("div");
      main.className = "cfg-rule-main";

      const title = document.createElement("div");
      title.className = "cfg-rule-name";
      title.textContent = (rule.name || "").trim() || "未命名规则";
      main.appendChild(title);

      const kwWrap = document.createElement("div");
      kwWrap.className = "cfg-rule-keywords";
      const kws = Array.isArray(rule.keywords) ? rule.keywords.filter(Boolean) : [];
      if (kws.length > 0) {
        kws.forEach(function (kw) {
          const span = document.createElement("span");
          span.className = "cfg-rule-kw";
          span.textContent = kw;
          kwWrap.appendChild(span);
        });
      } else {
        const emptyKw = document.createElement("span");
        emptyKw.textContent = "未设置触发关键词";
        kwWrap.appendChild(emptyKw);
      }
      main.appendChild(kwWrap);

      const target = document.createElement("div");
      target.className = "cfg-rule-target";

      const toolEl = document.createElement("div");
      toolEl.className = "cfg-rule-tool";
      toolEl.textContent = helpers.formatHarnessShortName(harnesses, rule.target_harness || "codex");

      const modelEl = document.createElement("div");
      modelEl.className = "cfg-rule-model";
      modelEl.textContent = helpers.formatRuleModelDisplay(
        harnesses,
        rule.target_harness || "codex",
        rule.target_model,
        rule.target_reasoning_effort
      );

      target.appendChild(toolEl);
      target.appendChild(modelEl);

      const actions = document.createElement("div");
      actions.className = "cfg-rule-actions";

      const swLabel = document.createElement("label");
      swLabel.className = "haro-switch";
      swLabel.setAttribute("aria-label", (isEnabled ? "关闭" : "开启") + "规则：" + title.textContent);
      const swInput = document.createElement("input");
      swInput.type = "checkbox";
      swInput.checked = isEnabled;
      swInput.addEventListener("change", function () {
        botDraft.routing_rules[idx].enabled = swInput.checked;
        row.classList.toggle("is-disabled", !swInput.checked);
        swLabel.setAttribute("aria-label", (swInput.checked ? "关闭" : "开启") + "规则：" + title.textContent);
        updateBotDirtyBadge();
      });
      const swTrack = document.createElement("span");
      swTrack.className = "haro-switch-track";
      swLabel.appendChild(swInput);
      swLabel.appendChild(swTrack);

      const editBtn = document.createElement("button");
      editBtn.type = "button";
      editBtn.className = "cfg-rule-edit-btn";
      editBtn.textContent = "编辑";
      editBtn.addEventListener("click", function () {
        openRuleModal(idx);
      });

      actions.appendChild(swLabel);
      actions.appendChild(editBtn);

      row.appendChild(iconWrap);
      row.appendChild(main);
      row.appendChild(target);
      row.appendChild(actions);
      box.appendChild(row);
    });
  }

  /**
   * 渲染 500px 分流规则编辑弹窗中的关键词标签列表。
   */
  function renderRuleModalKeywords() {
    const box = el("rule-modal-kw-tags");
    if (!box || !ruleModalState.draft) {
      return;
    }
    clearNode(box);
    const kws = ruleModalState.draft.keywords || [];
    kws.forEach(function (kw, i) {
      const chip = document.createElement("span");
      chip.className = "kw-tag";
      const txt = document.createElement("span");
      txt.textContent = kw;
      const rmBtn = document.createElement("button");
      rmBtn.type = "button";
      rmBtn.className = "kw-tag-remove";
      rmBtn.setAttribute("aria-label", "移除关键词 " + kw);
      rmBtn.textContent = "×";
      rmBtn.addEventListener("click", function (ev) {
        ev.stopPropagation();
        if (!ruleModalState.draft) {
          return;
        }
        ruleModalState.draft.keywords.splice(i, 1);
        renderRuleModalKeywords();
      });
      chip.appendChild(txt);
      chip.appendChild(rmBtn);
      box.appendChild(chip);
    });
    const kwInput = el("rule-modal-kw-input");
    if (kwInput) {
      kwInput.placeholder = kws.length === 0 ? "输入关键词后按回车或逗号添加" : "继续添加...";
    }
  }

  /**
   * 将规则编辑弹窗关键词输入框中未提交的文本切分为标签。
   */
  function flushRuleModalKeywordInput() {
    const kwInput = el("rule-modal-kw-input");
    if (!kwInput || !ruleModalState.draft) {
      return;
    }
    const raw = kwInput.value;
    if (!raw || !raw.trim()) {
      kwInput.value = "";
      return;
    }
    ruleModalState.draft.keywords = window.HaroUiHelpers.parseKeywordTokens(raw, ruleModalState.draft.keywords);
    kwInput.value = "";
    renderRuleModalKeywords();
  }

  /**
   * 刷新 500px 分流规则编辑弹窗的标题、工具/模型/思考深度选择器、手填框与启用开关。
   */
  function renderRuleModal() {
    if (!ruleModalState.open || !ruleModalState.draft) {
      return;
    }
    const helpers = window.HaroUiHelpers;
    const harnesses = (currentState && currentState.harnesses) || [];
    const d = ruleModalState.draft;
    const harnessInfo = helpers.findHarnessInfo(harnesses, d.target_harness);
    const resolved = helpers.resolveModelAndEffortOptions(
      harnessInfo,
      d.target_model,
      d.target_reasoning_effort,
      d.target_harness,
      "worker"
    );
    const cleanModel = helpers.normalizeModelToken(d.target_model);
    const cleanEffort = helpers.normalizeModelToken(d.target_reasoning_effort);
    const showCustom = Boolean(ruleModalState.customMode || resolved.isCustomModel);

    const titleEl = el("rule-modal-title");
    if (titleEl) {
      titleEl.textContent = ruleModalState.editIndex >= 0 ? "编辑分流规则" : "新增分流规则";
    }
    const moreBtn = el("btn-rule-modal-more");
    if (moreBtn) {
      moreBtn.classList.toggle("hidden", ruleModalState.editIndex < 0);
    }

    const nameInput = el("rule-modal-name");
    if (nameInput && document.activeElement !== nameInput) {
      nameInput.value = d.name || "";
    }
    renderRuleModalKeywords();

    if (el("rule-modal-harness-value")) {
      el("rule-modal-harness-value").textContent = helpers.formatHarnessShortName(harnesses, d.target_harness);
    }
    if (el("rule-modal-model-value")) {
      el("rule-modal-model-value").textContent = resolveModelTriggerLabel(resolved, cleanModel, showCustom);
    }
    const effortBtn = el("btn-rule-modal-effort");
    if (effortBtn) {
      effortBtn.disabled = Boolean(resolved.effortLocked);
      effortBtn.title = resolved.effortLocked ? (resolved.lockReason || "由模型自动决定") : "";
    }
    if (el("rule-modal-effort-value")) {
      el("rule-modal-effort-value").textContent = resolved.effortLocked
        ? "自动"
        : helpers.formatCompactEffortLabel(cleanEffort, resolved.efforts);
    }

    const customWrap = el("rule-modal-custom-wrap");
    const customInput = el("rule-modal-custom-input");
    const customErr = el("rule-modal-custom-error");
    if (customWrap) {
      customWrap.classList.toggle("hidden", !showCustom);
    }
    if (customInput && document.activeElement !== customInput) {
      customInput.value = cleanModel;
    }
    if (customErr && customInput) {
      if (!showCustom) {
        customErr.classList.add("hidden");
      } else {
        syncCustomModelError(customErr, customInput.value, false);
      }
    }

    const enabledEl = el("rule-modal-enabled");
    if (enabledEl) {
      enabledEl.checked = d.enabled !== false;
    }
  }

  /**
   * 打开 500px 分流规则编辑弹窗（editIndex >= 0 为编辑已有规则，-1 为新增规则）。
   * @param {number} editIndex
   */
  function openRuleModal(editIndex) {
    if (!botDraft) {
      return;
    }
    closeFloatingMenu();
    const helpers = window.HaroUiHelpers;
    const harnesses = (currentState && currentState.harnesses) || [];
    const rules = botDraft.routing_rules || [];
    const existing = editIndex >= 0 && rules[editIndex] ? rules[editIndex] : null;
    const draft = existing
      ? {
          id: existing.id || ("rule-" + Date.now()),
          name: existing.name || "",
          keywords: Array.isArray(existing.keywords) ? existing.keywords.slice() : [],
          target_harness: existing.target_harness || "codex",
          target_model: helpers.normalizeModelToken(existing.target_model),
          target_reasoning_effort: helpers.normalizeModelToken(existing.target_reasoning_effort),
          enabled: existing.enabled !== false
        }
      : {
          id: "rule-" + Date.now(),
          name: "",
          keywords: [],
          target_harness: botDraft.default_worker_harness || "codex",
          target_model: "",
          target_reasoning_effort: "",
          enabled: true
        };

    const hInfo = helpers.findHarnessInfo(harnesses, draft.target_harness);
    const resolved = helpers.resolveModelAndEffortOptions(
      hInfo,
      draft.target_model,
      draft.target_reasoning_effort,
      draft.target_harness,
      "worker"
    );

    ruleModalState = {
      open: true,
      editIndex: existing ? editIndex : -1,
      draft: draft,
      customMode: Boolean(resolved.isCustomModel),
      initialRulesSnapshot: rules.slice(),
      reordered: false
    };
    if (el("rule-modal-name-error")) {
      el("rule-modal-name-error").classList.add("hidden");
    }
    if (el("rule-modal-custom-error")) {
      el("rule-modal-custom-error").classList.add("hidden");
    }
    if (el("rule-modal-kw-input")) {
      el("rule-modal-kw-input").value = "";
    }
    renderRuleModal();
    el("routing-rule-modal").classList.remove("hidden");
    if (el("rule-modal-name")) {
      el("rule-modal-name").focus();
    }
  }

  /**
   * 关闭分流规则编辑弹窗并清理临时草稿；取消关闭时如曾调整过顺序则同步回滚。
   * @param {{restoreOrder?: boolean}=} opts
   */
  function closeRuleModal(opts) {
    closeFloatingMenu();
    const shouldRestore = Boolean(opts && opts.restoreOrder);
    if (shouldRestore && ruleModalState.reordered && botDraft && Array.isArray(ruleModalState.initialRulesSnapshot)) {
      botDraft.routing_rules = ruleModalState.initialRulesSnapshot.slice();
      renderRoutingRules();
      updateBotDirtyBadge();
    }
    ruleModalState = {
      open: false,
      editIndex: -1,
      draft: null,
      customMode: false,
      initialRulesSnapshot: null,
      reordered: false
    };
    const modal = el("routing-rule-modal");
    if (modal) {
      modal.classList.add("hidden");
    }
  }

  /**
   * 校验并提交弹窗内的规则修改至页面草稿（点击顶部「保存」后统一落盘）。
   */
  function commitRuleModal() {
    if (!ruleModalState.open || !ruleModalState.draft || !botDraft) {
      return;
    }
    flushRuleModalKeywordInput();
    const helpers = window.HaroUiHelpers;
    const nameInput = el("rule-modal-name");
    const nameErr = el("rule-modal-name-error");
    const cleanName = String(nameInput ? nameInput.value : ruleModalState.draft.name || "").trim();
    if (!cleanName) {
      if (nameErr) {
        nameErr.classList.remove("hidden");
      }
      if (nameInput) {
        nameInput.focus();
      }
      return;
    }
    if (nameErr) {
      nameErr.classList.add("hidden");
    }

    const customInput = el("rule-modal-custom-input");
    const customErr = el("rule-modal-custom-error");
    if (ruleModalState.customMode) {
      const rawCustom = customInput ? customInput.value : ruleModalState.draft.target_model;
      if (!syncCustomModelError(customErr, rawCustom, true)) {
        if (customInput) {
          customInput.focus();
        }
        return;
      }
      ruleModalState.draft.target_model = helpers.normalizeModelToken(rawCustom);
    }

    const enabledEl = el("rule-modal-enabled");
    const nextRule = {
      id: ruleModalState.draft.id || ("rule-" + Date.now()),
      name: cleanName,
      keywords: Array.isArray(ruleModalState.draft.keywords) ? ruleModalState.draft.keywords.slice() : [],
      target_harness: ruleModalState.draft.target_harness || "codex",
      target_model: helpers.normalizeModelToken(ruleModalState.draft.target_model),
      target_reasoning_effort: helpers.normalizeModelToken(ruleModalState.draft.target_reasoning_effort),
      enabled: enabledEl ? Boolean(enabledEl.checked) : ruleModalState.draft.enabled !== false
    };

    botDraft.routing_rules = botDraft.routing_rules || [];
    if (ruleModalState.editIndex >= 0 && ruleModalState.editIndex < botDraft.routing_rules.length) {
      botDraft.routing_rules[ruleModalState.editIndex] = nextRule;
    } else {
      botDraft.routing_rules.push(nextRule);
    }

    closeRuleModal();
    renderRoutingRules();
    updateBotDirtyBadge();
  }

  /**
   * 弹出机器人删除确认框（供顶部「更多」菜单调用）。
   */
  function requestDeleteCurrentBot() {
    if (!botDraft || !botDraft.id) {
      return;
    }
    const targetId = botDraft.id;
    const targetName = (botDraft.name || "该机器人").trim();
    openConfirmDialog({
      title: "删除机器人配置？",
      desc: "确定要移除「" + targetName + "」的接入与分流配置吗？历史聊天与任务记录会继续保留。",
      okText: "确认删除",
      danger: true,
      onConfirm: function () {
        apiPost("/api/bots/delete", { id: targetId })
          .then(function (res) {
            if (res.status_code === 0) {
              selectedBotId = null;
              botDraft = null;
              botDraftBaselineSig = "";
              setBotsSubView("list");
              showToast("已删除该机器人配置");
              return loadState(true);
            }
            showToast("删除失败：" + res.status_msg);
            return null;
          })
          .catch(function (err) {
            showToast("删除机器人失败：" + ((err && err.message) ? err.message : "网络错误"));
          });
      }
    });
  }

  let botWorkspaceMeta = {
    loadedRootNorm: "",
    orchOverride: "",
    tasksOverride: "",
    repoOverride: "",
    rawOrch: "",
    rawTasks: "",
    isPrimaryBot: true,
    botId: "",
    legacySubpaths: false
  };

  /**
   * 判定当前工作空间总目录是否仍保持未改动，以便无感兼容历史独立路径或在切到新目录时清空旧覆盖。
   * @returns {Object}
   */
  function getActiveBotOverrides() {
    const wsInput = el("bot-workspace-root") ? el("bot-workspace-root").value.trim() : "";
    const homeDir = (currentState && currentState.settings && currentState.settings.home_dir) || "";
    const curNorm = window.HaroUiHelpers.normalizeWorkspaceDirPath(wsInput, homeDir);
    const rootChanged = Boolean(botWorkspaceMeta.loadedRootNorm && curNorm !== botWorkspaceMeta.loadedRootNorm)
      || (!botWorkspaceMeta.loadedRootNorm && curNorm !== "");
    if (rootChanged) {
      return { orchOverride: "", tasksOverride: "", repoOverride: "", legacySubpaths: false };
    }
    return {
      orchOverride: botWorkspaceMeta.orchOverride,
      tasksOverride: botWorkspaceMeta.tasksOverride,
      repoOverride: botWorkspaceMeta.repoOverride,
      legacySubpaths: botWorkspaceMeta.legacySubpaths
    };
  }

  function renderWorkspacePreview() {
    const helpers = window.HaroUiHelpers;
    const settings = (currentState && currentState.settings) || {};
    const wsInput = el("bot-workspace-root");
    if (!wsInput) {
      return;
    }

    const active = getActiveBotOverrides();
    const preview = helpers.computeWorkspacePathPreview(
      {
        workspaceRoot: wsInput.value,
        orchOverride: active.orchOverride,
        tasksOverride: active.tasksOverride,
        repoOverride: active.repoOverride,
        rawOrch: botWorkspaceMeta.rawOrch,
        rawTasks: botWorkspaceMeta.rawTasks,
        isPrimaryBot: botWorkspaceMeta.isPrimaryBot,
        botId: botWorkspaceMeta.botId,
        legacySubpaths: active.legacySubpaths
      },
      settings
    );

    const setPreviewRow = function (pathId, tagId, item) {
      const pathEl = el(pathId);
      const tagEl = el(tagId);
      if (pathEl) {
        pathEl.textContent = (item && item.path) || "未配置";
        pathEl.title = (item && item.path) || "";
      }
      if (tagEl) {
        const src = (item && item.source) || "未配置";
        tagEl.textContent = src;
        tagEl.classList.toggle("is-override", src === "历史兼容" || src === "旧版布局" || src === "传统目录");
        tagEl.classList.toggle("is-dev-config", src === "沿用开发配置");
      }
    };

    setPreviewRow("bot-preview-orch", "bot-preview-orch-tag", preview.orchestrator);
    setPreviewRow("bot-preview-personas", "bot-preview-personas-tag", preview.personas);
    setPreviewRow("bot-preview-tasks", "bot-preview-tasks-tag", preview.tasks);
    setPreviewRow("bot-preview-repos", "bot-preview-repos-tag", preview.repositories);
    setPreviewRow("bot-preview-skills", "bot-preview-skills-tag", preview.skills);
    setPreviewRow("bot-preview-runtime", "bot-preview-runtime-tag", preview.runtime);

    const legacyNotice = el("bot-legacy-paths-notice");
    if (legacyNotice) {
      const hasLegacyOrSplit = preview.overrideCount > 0 || active.legacySubpaths;
      legacyNotice.classList.toggle("hidden", !hasLegacyOrSplit);
    }
  }

  let isPickingDirectory = false;

  /**
   * 调起系统原生文件夹选择面板并将选中目录回填至目标输入框。
   * @param {string} target
   * @param {string} inputId
   * @param {HTMLButtonElement=} triggerBtn
   */
  function pickDirectoryForInput(target, inputId, triggerBtn) {
    const input = el(inputId);
    if (!input || isPickingDirectory) {
      return;
    }
    const settings = (currentState && currentState.settings) || {};
    const initialPath =
      input.value.trim() ||
      (el("bot-workspace-root") ? el("bot-workspace-root").value.trim() : "") ||
      settings.effective_workspace_root ||
      settings.home_dir ||
      "";
    const pickerBtns = Array.prototype.slice.call(document.querySelectorAll(".dir-picker-btn"));
    isPickingDirectory = true;
    pickerBtns.forEach(function (btn) {
      btn.disabled = true;
    });
    if (triggerBtn) {
      triggerBtn.disabled = true;
    }
    fetch(apiBase + "/api/system/pick-directory", {
      method: "POST",
      headers: { "Content-Type": "application/json", "x-haro-token": localAccessToken },
      body: JSON.stringify({ target: target, initial_path: initialPath })
    })
      .then(function (resp) {
        if (resp.status === 401 || resp.status === 403) {
          throw new Error("AUTH_REQUIRED");
        }
        return resp.json().catch(function () {
          throw new Error("读取文件夹选择器响应失败");
        });
      })
      .then(function (res) {
        if (!res || res.status_code !== 0) {
          showToast((res && res.status_msg) || "选择文件夹失败");
          return;
        }
        if (res.data && !res.data.cancelled && res.data.path) {
          input.value = res.data.path;
          renderWorkspacePreview();
          updateBotDirtyBadge();
          showToast("已选定目录，记得点击保存使其生效");
        }
      })
      .catch(function (err) {
        if (err && err.message === "AUTH_REQUIRED") {
          showToast("请在 Haro 桌面应用中选择，或直接在输入框填写路径");
          input.focus();
          return;
        }
        showToast("无法打开系统文件夹选择器，请直接输入路径");
        input.focus();
      })
      .finally(function () {
        isPickingDirectory = false;
        pickerBtns.forEach(function (btn) {
          btn.disabled = false;
        });
        if (triggerBtn) {
          triggerBtn.disabled = false;
        }
      });
  }

  function renderBotEditor() {
    if (!botDraft) {
      return;
    }
    const helpers = window.HaroUiHelpers;
    helpers.normalizeBotChannelsAndPermissions(botDraft);
    const settings = (currentState && currentState.settings) || {};
    const wsState = helpers.deriveWorkspaceFormState(botDraft, settings);
    botWorkspaceMeta = {
      loadedRootNorm: wsState.normalizedRoot || "",
      orchOverride: wsState.orchOverride || "",
      tasksOverride: wsState.tasksOverride || "",
      repoOverride: wsState.repoOverride || "",
      rawOrch: wsState.rawOrch || "",
      rawTasks: wsState.rawTasks || "",
      isPrimaryBot: wsState.isPrimaryBot,
      botId: wsState.botId || "",
      legacySubpaths: Boolean(wsState.legacySubpaths)
    };

    if (el("bot-workspace-root")) {
      el("bot-workspace-root").value = wsState.workspaceRoot;
    }
    botDraft.workspace_root = wsState.workspaceRoot;
    botDraft.orchestrator_workspace = botWorkspaceMeta.orchOverride || "";
    botDraft.tasks_workspace_root = botWorkspaceMeta.tasksOverride || "";
    botDraft.repositories_root = botWorkspaceMeta.repoOverride || "";
    renderWorkspacePreview();

    const collapseTag = el("bot-workspace-collapse-tag");
    if (collapseTag) {
      collapseTag.textContent = (botWorkspaceMeta.legacySubpaths || botWorkspaceMeta.orchOverride || botWorkspaceMeta.tasksOverride || botWorkspaceMeta.repoOverride)
        ? "含自定义路径"
        : "已自动派生";
    }

    renderRoleModelControls({
      prefix: "orch",
      harnessKind: botDraft.orchestrator_harness,
      modelValue: botDraft.orchestrator_model,
      effortValue: botDraft.orchestrator_reasoning_effort,
      customKey: "orch",
      role: "orchestrator"
    });

    renderRoleModelControls({
      prefix: "worker",
      harnessKind: botDraft.default_worker_harness,
      modelValue: botDraft.default_worker_model,
      effortValue: botDraft.default_worker_reasoning_effort,
      customKey: "worker",
      role: "worker"
    });

    renderRoutingRules();
    renderBotChannelsTab();
    renderBotPermissionsTab();
    updateBotDirtyBadge();
  }

  /**
   * 选中机器人进入极简详情编辑态并记录脏比较基线。
   * @param {Object} bot
   * @param {Object=} opts
   */
  function selectBot(bot, opts) {
    const options = opts || {};
    const helpers = window.HaroUiHelpers;
    closeFloatingMenu();
    closeRuleModal();
    closePermGroupModal();
    closeChannelCredModal();
    closeBotRenameModal();
    resetSecretInputVisibility(el("ch-tg-token-input"), el("btn-ch-tg-toggle-token"));
    selectedBotId = bot.id;
    botDraft = JSON.parse(JSON.stringify(bot));
    botDraft.secret = "";
    helpers.normalizeBotChannelsAndPermissions(botDraft);
    botDraft.channels.forEach(function (c) {
      c.secret = "";
    });
    if (!botDraft.channels.some(function (c) { return c.id === activeChannelId; })) {
      activeChannelId = botDraft.channels[0] ? botDraft.channels[0].id : "";
    }
    channelWindowsFilter = { type: "all", query: "" };
    if (el("ch-windows-search")) {
      el("ch-windows-search").value = "";
    }
    botDraft.orchestrator_model = helpers.normalizeModelToken(botDraft.orchestrator_model);
    botDraft.orchestrator_reasoning_effort = helpers.normalizeModelToken(botDraft.orchestrator_reasoning_effort);
    botDraft.default_worker_model = helpers.normalizeModelToken(botDraft.default_worker_model);
    botDraft.default_worker_reasoning_effort = helpers.normalizeModelToken(botDraft.default_worker_reasoning_effort);
    botDraft.routing_rules = (botDraft.routing_rules || []).map(function (r) {
      return {
        id: r.id || ("rule-" + Date.now()),
        name: r.name || "",
        keywords: Array.isArray(r.keywords) ? r.keywords.slice() : [],
        target_harness: r.target_harness || "codex",
        target_model: helpers.normalizeModelToken(r.target_model),
        target_reasoning_effort: helpers.normalizeModelToken(r.target_reasoning_effort),
        enabled: r.enabled !== false
      };
    });
    const harnesses = (currentState && currentState.harnesses) || [];
    const orchResolved = helpers.resolveModelAndEffortOptions(
      helpers.findHarnessInfo(harnesses, botDraft.orchestrator_harness),
      botDraft.orchestrator_model,
      botDraft.orchestrator_reasoning_effort,
      botDraft.orchestrator_harness,
      "orchestrator"
    );
    const workerResolved = helpers.resolveModelAndEffortOptions(
      helpers.findHarnessInfo(harnesses, botDraft.default_worker_harness),
      botDraft.default_worker_model,
      botDraft.default_worker_reasoning_effort,
      botDraft.default_worker_harness,
      "worker"
    );
    customModelExpanded = {
      orch: Boolean(orchResolved.isCustomModel),
      worker: Boolean(workerResolved.isCustomModel)
    };
    if (options.resetSubTab) {
      setBotDetailSubTab("routing");
    }
    setBotsSubView("detail");
    const detailsEl = el("bot-workspace-details");
    if (detailsEl && options.resetSubTab) {
      detailsEl.open = false;
    }
    renderBotEditor();
    syncBotDraftFromInputs();
    botDraftBaselineSig = helpers.computeBotDraftSignature(botDraft);
    updateBotDirtyBadge();
    fetchChannelWindowsForActive();
  }

  function renderPreferencesSection(settings, resetEditor) {
    if (!settings) {
      return;
    }
    const active = document.activeElement;
    const ownerInput = el("pref-owner-display-name");
    const corpIdInput = el("pref-wecom-corp-id");
    const corpSecInput = el("pref-wecom-corp-secret");
    const closeToTrayInput = el("pref-close-to-tray");
    if (closeToTrayInput && (resetEditor || active !== closeToTrayInput)) {
      closeToTrayInput.checked = settings.close_to_tray !== false;
    }
    if (resetEditor || (active !== ownerInput)) {
      ownerInput.value = settings.owner_display_name || "主人";
    }
    if (resetEditor || (active !== corpIdInput)) {
      corpIdInput.value = (settings.channels && settings.channels.wecom && settings.channels.wecom.corp_id) || "";
    }
    if (resetEditor) {
      corpSecInput.value = "";
    }
    const hasCorpSec = Boolean(
      settings.secret_flags && settings.secret_flags.wecom_corp
    );
    el("pref-wecom-corp-secret-badge").textContent = hasCorpSec
      ? "（已安全保存在本地）"
      : "（未填写，不影响手动备注）";
    el("btn-clear-corp-secret").classList.toggle("hidden", !hasCorpSec);
  }

  /**
   * Format byte sizes cleanly for storage governance metrics.
   * @param {number} bytes
   * @return {string}
   */
  function formatStorageBytes(bytes) {
    const num = Number(bytes);
    if (!num || Number.isNaN(num) || num <= 0) {
      return "0 B";
    }
    if (num < 1024) {
      return num + " B";
    }
    const units = ["KB", "MB", "GB", "TB"];
    let val = num / 1024;
    let idx = 0;
    while (val >= 1024 && idx < units.length - 1) {
      val /= 1024;
      idx += 1;
    }
    return (val >= 10 ? val.toFixed(1) : val.toFixed(2)) + " " + units[idx];
  }

  /**
   * Format epoch milliseconds into local MM-DD HH:MM string.
   * @param {number} ms
   * @return {string}
   */
  function formatMaintTime(ms) {
    const num = Number(ms);
    if (!num || Number.isNaN(num)) {
      return "";
    }
    const d = new Date(num);
    if (Number.isNaN(d.getTime())) {
      return "";
    }
    const pad = function (n) { return n < 10 ? "0" + n : String(n); };
    return pad(d.getMonth() + 1) + "-" + pad(d.getDate()) + " " + pad(d.getHours()) + ":" + pad(d.getMinutes());
  }

  /**
   * Render disk usage stats, governance settings, and recent audit logs into #maintenance-settings-card.
   * @param {Object} data
   * @param {boolean} syncInputs
   */
  function renderMaintenanceSection(data, syncInputs) {
    if (!data) {
      return;
    }
    const usage = data.disk_usage || {};
    const stats = data.stats || {};
    const cfg = data.settings || {};

    const tasksEl = el("maint-stat-tasks-size");
    const backupsEl = el("maint-stat-backups-size");
    const reclaimEl = el("maint-stat-reclaimable");
    const freedEl = el("maint-stat-freed");
    const lastRunEl = el("maint-stat-last-run");

    if (tasksEl) tasksEl.textContent = formatStorageBytes(usage.tasks_root_bytes || 0);
    if (backupsEl) backupsEl.textContent = formatStorageBytes(usage.backups_bytes || 0);
    if (reclaimEl) reclaimEl.textContent = formatStorageBytes(usage.reclaimable_bytes_est || 0);
    if (freedEl) freedEl.textContent = formatStorageBytes(stats.total_freed_bytes || 0);
    if (lastRunEl) {
      const when = stats.last_run_at ? "（" + formatMaintTime(stats.last_run_at) + "）" : "";
      lastRunEl.textContent = "最近清理：" + (stats.last_summary || "尚未执行") + when;
    }

    if (syncInputs) {
      const activeEl = document.activeElement;
      const autoPruneEl = el("maint-auto-prune-enabled");
      const worktreeEl = el("maint-prune-worktrees");
      const graceEl = el("maint-grace-hours");
      const keepEl = el("maint-backup-keep-count");
      const autoArchEl = el("maint-auto-archive-enabled");
      const archDaysEl = el("maint-auto-archive-days");

      if (autoPruneEl && activeEl !== autoPruneEl) autoPruneEl.checked = cfg.auto_prune_enabled !== false;
      if (worktreeEl && activeEl !== worktreeEl) worktreeEl.checked = cfg.prune_merged_worktrees !== false;
      if (graceEl && activeEl !== graceEl) graceEl.value = String(cfg.prune_grace_hours !== undefined ? cfg.prune_grace_hours : 24);
      if (keepEl && activeEl !== keepEl) keepEl.value = String(cfg.backup_keep_count !== undefined ? cfg.backup_keep_count : 2);
      if (autoArchEl && activeEl !== autoArchEl) autoArchEl.checked = Boolean(cfg.auto_archive_enabled);
      if (archDaysEl && activeEl !== archDaysEl) archDaysEl.value = String(cfg.auto_archive_after_days !== undefined ? cfg.auto_archive_after_days : 7);
    }

    const logsBox = el("maintenance-logs-list");
    if (!logsBox) {
      return;
    }
    clearNode(logsBox);
    const logs = Array.isArray(data.recent_logs) ? data.recent_logs.slice(0, 10) : [];
    if (logs.length === 0) {
      logsBox.appendChild(createEmptyState("folder", "暂无清理或归档记录，可点击上方「立即安全瘦身」试跑或执行。"));
      return;
    }

    const actionLabels = {
      build_cache: "清理构建与依赖缓存",
      backup_rotate: "清理多余旧备份",
      worktree_prune: "清理多余工作目录",
      auto_archive: "超期自动归档",
      workspace_guard: "进行中目录保护",
      grace_guard: "缓冲期保护"
    };
    const statusLabels = {
      cleaned: "已释放",
      archived: "已归档",
      skipped: "已保护跳过",
      failed: "失败"
    };

    logs.forEach(function (entry) {
      const row = document.createElement("div");
      row.className = "maint-log-row";
      const head = document.createElement("div");
      head.className = "maint-log-head";
      const left = document.createElement("strong");
      left.textContent = (actionLabels[entry.action_kind] || entry.action_kind || "空间清理") +
        " · " + (statusLabels[entry.status] || entry.status || "");
      const right = document.createElement("span");
      right.className = "hint";
      const freedText = entry.freed_bytes > 0 ? "释放 " + formatStorageBytes(entry.freed_bytes) + " · " : "";
      right.textContent = freedText + formatMaintTime(entry.created_at);
      head.append(left, right);

      const detail = document.createElement("span");
      detail.textContent = entry.detail || "";
      row.append(head, detail);
      if (entry.target_path) {
        const pathEl = document.createElement("span");
        pathEl.className = "maint-log-path";
        pathEl.textContent = entry.target_path;
        row.appendChild(pathEl);
      }
      logsBox.appendChild(row);
    });
  }

  /**
   * Fetch current disk usage, maintenance settings, and audit logs from backend.
   * Why: Deduplicates overlapping passive refreshes from SSE and modal events while
   * surfacing real errors on explicit user actions.
   * @param {boolean} syncInputs
   * @param {{silent?: boolean, force?: boolean}=} options
   * @return {Promise<Object|null>}
   */
  function loadMaintenanceStatus(syncInputs, options) {
    const opts = options || {};
    const silent = opts.silent !== false;
    const shouldSync = syncInputs !== false;
    if (maintenancePassiveTimer) {
      window.clearTimeout(maintenancePassiveTimer);
      maintenancePassiveTimer = null;
    }
    if (maintenanceInFlight && !opts.force) {
      if (shouldSync) {
        maintenanceInFlightSync = true;
      }
      return maintenanceInFlight;
    }
    const seq = ++maintenanceLoadSeq;
    maintenanceInFlightSync = shouldSync;
    const req = apiGet("/api/maintenance/status")
      .then(function (res) {
        if (seq !== maintenanceLoadSeq) {
          return res;
        }
        if (res && res.status_code === 0 && res.data) {
          maintenanceLastLoadedAt = Date.now();
          renderMaintenanceSection(res.data, maintenanceInFlightSync);
          return res;
        }
        const msg = (res && res.status_msg) || "读取空间统计失败";
        if (!silent) {
          throw new Error(msg);
        }
        console.warn("读取空间治理统计失败：", msg);
        return null;
      })
      .catch(function (err) {
        if (!silent) {
          throw err;
        }
        console.warn("加载空间治理统计失败", err);
        return null;
      })
      .finally(function () {
        if (maintenanceInFlight === req) {
          maintenanceInFlight = null;
        }
      });
    maintenanceInFlight = req;
    return req;
  }

  /**
   * Coalesce passive SSE/custom-event maintenance refreshes into a single backend scan.
   * @param {boolean} syncInputs
   */
  function scheduleMaintenanceStatusRefresh(syncInputs) {
    if (maintenanceInFlight || Date.now() - maintenanceLastLoadedAt < 400) {
      return;
    }
    if (maintenancePassiveTimer) {
      window.clearTimeout(maintenancePassiveTimer);
    }
    maintenancePassiveTimer = window.setTimeout(function () {
      maintenancePassiveTimer = null;
      loadMaintenanceStatus(syncInputs, { silent: true });
    }, 90);
  }

  /**
   * 锁住或解锁备注弹窗提交按钮，防止异步回填老联系人长备注前误提交空串覆盖数据。
   * @param {boolean} loading
   */
  function setAliasModalLoadingState(loading) {
    const saveBtn = el("btn-alias-save");
    const clearBtn = el("btn-alias-clear");
    if (saveBtn) {
      saveBtn.disabled = loading;
      saveBtn.textContent = loading ? "加载备注中..." : "保存备注";
    }
    if (clearBtn) {
      clearBtn.disabled = loading;
    }
  }

  /**
   * 打开统一的联系人/群聊备注弹窗，避免 SSE 局部重绘打断行内输入。
   * @param {{contactId: string, kind: string, currentDisplay: string, desc: string, contactNote?: string, contactSource?: string}} opts
   */
  function openAliasModal(opts) {
    const fetchSeq = ++aliasFetchSeq;
    pendingAliasTarget = {
      contactId: opts.contactId,
      kind: opts.kind === "group" ? "group" : "user"
    };
    const contacts = getContactsMap();
    const existing = contacts[opts.contactId];
    el("alias-modal-title").textContent = pendingAliasTarget.kind === "group"
      ? "设置群聊备注名称"
      : "设置联系人备注名称";
    el("alias-modal-desc").textContent = opts.desc || "设置后将立即同步消息流水与会话列表。";
    const inp = el("alias-input");
    const noteInp = el("alias-note-input");
    const hasEmbeddedNote = typeof opts.contactNote === "string";
    inp.value = existing && existing.source === "manual"
      ? existing.display_name
      : (opts.currentDisplay && !isOpaqueId(opts.currentDisplay, opts.contactId) ? opts.currentDisplay : "");
    noteInp.value = existing ? (existing.note || "") : (hasEmbeddedNote ? opts.contactNote : "");
    setAliasModalLoadingState(false);
    el("alias-modal").classList.remove("hidden");

    const missingDetails = !existing && !hasEmbeddedNote && Boolean(currentState && currentState.contacts_has_more);
    if (missingDetails) {
      setAliasModalLoadingState(true);
      apiGet("/api/contacts?contact_id=" + encodeURIComponent(opts.contactId))
        .then(function (res) {
          if (fetchSeq !== aliasFetchSeq || !pendingAliasTarget || pendingAliasTarget.contactId !== opts.contactId) {
            return;
          }
          if (res.status_code !== 0 || !res.data || !Array.isArray(res.data.items)) {
            showToast("读取该联系人原备注失败，为防覆盖请重试打开弹窗");
            return;
          }
          const remote = res.data.items[0] || null;
          if (remote) {
            extraContactsById[remote.contact_id] = remote;
            if (remote.source === "manual" && remote.display_name) {
              inp.value = remote.display_name;
            }
            noteInp.value = remote.note || "";
          }
          setAliasModalLoadingState(false);
          inp.focus();
          inp.select();
        })
        .catch(function () {
          if (fetchSeq === aliasFetchSeq) {
            showToast("读取该联系人原备注失败，为防覆盖已暂禁保存");
          }
        });
      return;
    }

    inp.focus();
    inp.select();
  }

  function closeAliasModal() {
    aliasFetchSeq += 1;
    pendingAliasTarget = null;
    setAliasModalLoadingState(false);
    el("alias-modal").classList.add("hidden");
  }

  function submitAliasModal(clearManual) {
    if (!pendingAliasTarget) {
      return;
    }
    const actionBtn = clearManual ? el("btn-alias-clear") : el("btn-alias-save");
    if (actionBtn && actionBtn.disabled) {
      return;
    }
    const target = pendingAliasTarget;
    const nextName = clearManual ? "" : (el("alias-input").value || "").trim();
    const nextNote = (el("alias-note-input").value || "").trim();
    if (!clearManual && !nextName) {
      showToast("请输入备注名称，或点「恢复默认」");
      return;
    }
    apiPost("/api/contacts/update", {
      contact_id: target.contactId,
      kind: target.kind,
      display_name: nextName,
      note: nextNote
    }).then(function (res) {
      if (res.status_code === 0) {
        if (res.data && res.data.contact) {
          extraContactsById[res.data.contact.contact_id] = res.data.contact;
        } else if (clearManual) {
          delete extraContactsById[target.contactId];
        }
        closeAliasModal();
        showToast(clearManual ? "已恢复默认称呼" : "备注名已保存并同步");
        refreshVisibleViewsAfterContactChange();
      } else {
        showToast("保存失败：" + res.status_msg);
      }
    }).catch(function (err) {
      showToast("请求失败：" + (err && err.message ? err.message : "网络错误"));
    });
  }

  function refreshVisibleViewsAfterContactChange() {
    const tasks = [loadState(false)];
    if (activeTab === "messages") {
      tasks.push(
        loadChatSessionsForActiveBot({ preserveSelection: true }).then(function (r) {
          if (r && r.aborted) {
            return;
          }
          return refreshMessagesCalendarAndStream(true, { autoPickDate: false });
        })
      );
    } else {
      dirtyTabs.messages = true;
    }
    return Promise.all(tasks);
  }

  function getTaskShortRef(task) {
    return task.short_id && task.short_id > 0 ? "#" + task.short_id : task.task_id;
  }

  function getNaturalColumn(task) {
    if (task.status === "queued") {
      return "queued";
    }
    if (task.status === "running") {
      return "running";
    }
    if (task.status === "done") {
      return "done";
    }
    return "attention";
  }

  function getTaskColumn(task) {
    return task.archived ? "archived" : getNaturalColumn(task);
  }

  function formatDurationMs(ms) {
    if (!ms || ms <= 0) {
      return "0s";
    }
    const totalSec = Math.max(1, Math.round(ms / 1000));
    if (totalSec < 60) {
      return totalSec + "s";
    }
    const mins = Math.floor(totalSec / 60);
    const secs = totalSec % 60;
    return mins + "m " + (secs < 10 ? "0" + secs : secs) + "s";
  }

  function formatCardTime(tsMs) {
    if (!tsMs) {
      return "-";
    }
    const d = new Date(tsMs);
    const now = new Date();
    const pad = function (n) {
      return n < 10 ? "0" + n : String(n);
    };
    const hm = pad(d.getHours()) + ":" + pad(d.getMinutes());
    if (
      d.getFullYear() === now.getFullYear() &&
      d.getMonth() === now.getMonth() &&
      d.getDate() === now.getDate()
    ) {
      return hm;
    }
    return pad(d.getMonth() + 1) + "-" + pad(d.getDate()) + " " + hm;
  }

  function formatTimestampMs(tsMs) {
    if (!tsMs) {
      return "-";
    }
    const d = new Date(tsMs);
    const pad = function (n) {
      return n < 10 ? "0" + n : String(n);
    };
    return d.getFullYear() + "-" + pad(d.getMonth() + 1) + "-" + pad(d.getDate())
      + " " + pad(d.getHours()) + ":" + pad(d.getMinutes());
  }

  function formatBubbleDayLabel(tsMs) {
    if (!tsMs) {
      return "未知日期";
    }
    const d = new Date(tsMs);
    const now = new Date();
    const startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
    const startOfMsgDay = new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
    if (startOfMsgDay === startOfToday) {
      return "今天";
    }
    if (startOfToday - startOfMsgDay === 86400000) {
      return "昨天";
    }
    const pad = function (n) {
      return n < 10 ? "0" + n : String(n);
    };
    return pad(d.getMonth() + 1) + "-" + pad(d.getDate());
  }

  function formatClockTime(tsMs) {
    if (!tsMs) {
      return "";
    }
    const d = new Date(tsMs);
    const pad = function (n) {
      return n < 10 ? "0" + n : String(n);
    };
    return pad(d.getHours()) + ":" + pad(d.getMinutes());
  }

  function getCardBriefLine(task) {
    return window.HaroUiHelpers.buildCardBriefText(task);
  }

  function getStatusMeta(status) {
    const map = {
      queued: { label: "排队中", pillClass: "pill pill-muted" },
      running: { label: "进行中", pillClass: "pill pill-ok" },
      waiting_approval: { label: "待拍板", pillClass: "pill pill-warn" },
      done: { label: "已完成", pillClass: "pill pill-ok" },
      failed: { label: "执行异常", pillClass: "pill pill-danger" },
      cancelled: { label: "已中止", pillClass: "pill pill-muted" }
    };
    return map[status] || { label: "状态异常", pillClass: "pill pill-muted" };
  }

  function getEffectiveOrder(task) {
    if (typeof task.board_order === "number" && task.board_order !== 0) {
      return task.board_order;
    }
    return -(task.created_at || task.updated_at || 0);
  }

  function resolveDropRule(task, targetColumn) {
    const currentCol = getTaskColumn(task);
    if (targetColumn === currentCol) {
      return { action: "reorder", hint: "松手调整同栏显示顺序", tone: "ok" };
    }
    if (task.archived) {
      if (targetColumn === getNaturalColumn(task)) {
        return { action: "unarchive", hint: "拖出归档，恢复到原状态栏", tone: "archive" };
      }
      return null;
    }
    if (task.status === "running") {
      return null;
    }
    if (task.status === "done") {
      if (targetColumn === "archived") {
        return { action: "archive", hint: "拖入此处归档清桌面（保留历史）", tone: "archive" };
      }
      return null;
    }
    if (task.status === "waiting_approval") return null;
    if (task.status === "queued") {
      if (targetColumn === "attention") {
        return {
          action: "cancel",
          hint: "拖入此处 = 中止排队任务",
          tone: "danger",
          confirmTitle: "确认中止排队任务 " + getTaskShortRef(task) + "？",
          confirmDesc: "中止「" + getCardDisplayTitle(task) + "」后，该任务将停止等待并进入已中止状态。"
        };
      }
      return null;
    }
    if (task.status === "failed" || task.status === "cancelled") {
      if (targetColumn === "queued") {
        return { action: "resume", hint: "拖回排队 = 原会话继续执行", tone: "ok" };
      }
      if (targetColumn === "archived") {
        return { action: "archive", hint: "拖入此处归档清桌面（保留记录）", tone: "archive" };
      }
      return null;
    }
    return null;
  }

  function openConfirmDialog(opts) {
    pendingConfirmAction = opts.onConfirm;
    el("confirm-modal-title").textContent = opts.title;
    el("confirm-modal-desc").textContent = opts.desc;
    const okBtn = el("btn-confirm-ok");
    okBtn.textContent = opts.okText || "确认执行";
    okBtn.className = opts.danger ? "btn btn-danger" : "btn btn-primary";
    el("confirm-modal").classList.remove("hidden");
  }

  function closeConfirmDialog() {
    pendingConfirmAction = null;
    el("confirm-modal").classList.add("hidden");
  }

  function copyTextSafely(text, label) {
    if (!text) {
      return;
    }
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(text).then(function () {
        showToast("已复制" + label);
      }).catch(function () {
        fallbackCopyText(text, label);
      });
      return;
    }
    fallbackCopyText(text, label);
  }

  function fallbackCopyText(text, label) {
    try {
      const ta = document.createElement("textarea");
      ta.value = text;
      ta.setAttribute("readonly", "readonly");
      ta.className = "hidden";
      document.body.appendChild(ta);
      ta.select();
      document.execCommand("copy");
      document.body.removeChild(ta);
      showToast("已复制" + label);
    } catch (_err) {
      showToast("复制失败，请手动选中复制");
    }
  }

  /**
   * 触发失败或已中止任务在原任务号与原会话上原地继续执行，并即时同步界面反馈。
   * @param {Object} task
   * @param {string=} instruction
   * @param {HTMLButtonElement=} triggerBtn
   * @returns {Promise<any>}
   */
  function resumeTaskInPlace(task, instruction, triggerBtn) {
    if (!task || !task.task_id) {
      return Promise.resolve(null);
    }
    const cleanInstruction = String(instruction || "").trim();
    const payload = { task_id: task.task_id };
    if (cleanInstruction) {
      payload.instruction = cleanInstruction;
    }
    const prevLabel = triggerBtn ? triggerBtn.textContent : "";
    if (triggerBtn) {
      triggerBtn.disabled = true;
      triggerBtn.textContent = "续跑中…";
    }
    return apiPost("/api/tasks/resume", payload).then(function (res) {
      if (res.status_code === 0) {
        const toastMsg = window.HaroUiHelpers.buildResumeToastMessage(task, res.data);
        showToast(toastMsg);
        const resumeInput = el("drawer-resume-input");
        if (resumeInput && selectedTaskId === task.task_id) {
          resumeInput.value = "";
        }
        if (currentState && Array.isArray(currentState.tasks) && res.data && res.data.task) {
          currentState.tasks = currentState.tasks.map(function (item) {
            return item.task_id === task.task_id ? Object.assign({}, item, res.data.task) : item;
          });
          renderTasksAndApprovals(currentState);
        }
        window.dispatchEvent(new CustomEvent("haro:task-resumed", { detail: { taskId: task.task_id } }));
        return loadState(false);
      }
      showToast("继续执行失败：" + (res.status_msg || "请稍后重试"));
      return null;
    }).catch(function (err) {
      showToast("继续执行请求失败：" + (err && err.message ? err.message : "网络错误"));
      return null;
    }).finally(function () {
      if (triggerBtn && triggerBtn.isConnected) {
        triggerBtn.disabled = false;
        triggerBtn.textContent = prevLabel;
      }
    });
  }

  function postBoardMove(payload, successToast) {
    return apiPost("/api/tasks/board-move", payload).then(function (res) {
      if (res.status_code === 0) {
        if (payload.action === "retry" && res.data && res.data.retried_task) {
          const rt = res.data.retried_task;
          showToast("已新建重试任务 " + getTaskShortRef(rt) + "（原记录保持不动）");
        } else if (successToast) {
          showToast(successToast);
        }
        return loadState(false);
      }
      showToast("操作失败：" + res.status_msg);
      return null;
    }).catch(function (err) {
      showToast("请求失败：" + (err && err.message ? err.message : "网络错误"));
    });
  }

  function matchesTaskFilter(task) {
    const q = boardFilter.query.trim().toLowerCase();
    if (!q) {
      return true;
    }
    const shortRef = getTaskShortRef(task).toLowerCase();
    const shortNum = task.short_id ? String(task.short_id) : "";
    return (
      shortRef.indexOf(q) !== -1 ||
      shortNum === q ||
      (task.task_id || "").toLowerCase().indexOf(q) !== -1 ||
      (task.title || "").toLowerCase().indexOf(q) !== -1 ||
      (task.progress_note || "").toLowerCase().indexOf(q) !== -1 ||
      (task.result_summary || "").toLowerCase().indexOf(q) !== -1
    );
  }

  function renderApprovalsBanner(data) {
    const section = el("approvals-section");
    const apBox = el("approvals-list");
    clearNode(apBox);
    const pending = (data.approvals || []).filter(function (a) {
      return a.status === "pending";
    });
    el("approvals-pending-badge").textContent = String(pending.length);
    const navApBadge = el("nav-approvals-badge");
    navApBadge.textContent = String(pending.length);
    navApBadge.classList.toggle("hidden", pending.length === 0);

    if (pending.length === 0) {
      section.classList.add("hidden");
      return;
    }
    section.classList.remove("hidden");

    const tasksById = {};
    (data.tasks || []).forEach(function (t) {
      tasksById[t.task_id] = t;
    });

    pending.forEach(function (ap) {
      const row = document.createElement("div");
      row.className = "list-item approval-card-row";
      const linked = tasksById[ap.task_id];
      const shortRef = ap.task_short_ref || (linked ? getTaskShortRef(linked) : "");
      const actionLabel = ap.action_label || approvalActionZh(ap.action_type);
      const sourceDisplay = ap.session_display_name || resolveSessionDisplayByKey(ap.session_key);
      const taskTitle = ap.task_title || (linked ? getCardDisplayTitle(linked) : "");

      const main = document.createElement("div");
      main.className = "list-main";
      const titleEl = document.createElement("div");
      titleEl.className = "list-title";
      titleEl.textContent = (shortRef ? shortRef + " · " : "") + actionLabel + (taskTitle ? " · " + taskTitle : "");
      const subEl = document.createElement("div");
      subEl.className = "list-sub";
      subEl.textContent = ap.approval_id + " · " + ap.summary + (sourceDisplay ? "（来自：" + sourceDisplay + "）" : "");
      main.appendChild(titleEl);
      main.appendChild(subEl);

      const btns = document.createElement("div");
      btns.className = "approval-row-actions";

      if (linked) {
        const viewBtn = document.createElement("button");
        viewBtn.type = "button";
        viewBtn.className = "btn btn-sm";
        viewBtn.textContent = "详情";
        viewBtn.addEventListener("click", function () {
          openTaskDrawer(linked.task_id);
        });
        btns.appendChild(viewBtn);
      }

      const okBtn = document.createElement("button");
      okBtn.type = "button";
      okBtn.className = "btn btn-primary btn-sm";
      okBtn.textContent = "批准";
      function review(approve) {
        apiPost("/api/approvals/review", { approval_id: ap.approval_id }).then(function (view) {
          if (view.status_code !== 0) {
            showToast(view.status_msg);
            return loadState(false);
          }
          const verb = approve ? "批准" : "驳回";
          openConfirmDialog({
            title: "确认" + verb + "这张审批单？",
            desc: view.data.detail,
            okText: "仅" + verb + "本单",
            danger: true,
            onConfirm: function () {
              apiPost("/api/approvals/decide", { approval_id: ap.approval_id, code: view.data.code, approve: approve })
                .then(function (res) {
                  showToast(res.status_code === 0 ? res.data.message : res.status_msg);
                  loadState(false);
                }).catch(function () {
                  showToast("没有收到回执，请刷新核对，勿重复操作");
                  loadState(false);
                });
            }
          });
        }).catch(function () { showToast("无法读取最新详情，未操作"); });
      }
      okBtn.addEventListener("click", function () { review(true); });
      const rejBtn = document.createElement("button");
      rejBtn.type = "button";
      rejBtn.className = "btn btn-sm btn-danger-outline";
      rejBtn.textContent = "驳回";
      rejBtn.addEventListener("click", function () { review(false); });

      btns.appendChild(okBtn);
      btns.appendChild(rejBtn);
      row.appendChild(main);
      row.appendChild(btns);
      apBox.appendChild(row);
    });
  }

  function renderKanbanFilters(allTasks) {
    const archivedCount = allTasks.filter(function (t) {
      return Boolean(t.archived);
    }).length;
    const toggleBtn = el("btn-toggle-archived");
    if (toggleBtn) {
      toggleBtn.textContent = (boardFilter.showArchived ? "收起已归档 (" : "展开已归档 (") + archivedCount + ")";
    }
  }

  function buildCardQuickActions(task) {
    const wrap = document.createElement("div");
    wrap.className = "kanban-card-actions";
    const shortRef = getTaskShortRef(task);

    const addActionBtn = function (label, cls, handler) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "btn btn-xs " + cls;
      btn.textContent = label;
      btn.addEventListener("click", function (e) {
        e.stopPropagation();
        handler(btn);
      });
      wrap.appendChild(btn);
    };

    if (task.archived) {
      addActionBtn("还原", "", function () {
        postBoardMove({ task_id: task.task_id, action: "unarchive" }, "已将 " + shortRef + " 还原到看板");
      });
      return wrap;
    }

    if (task.status === "queued" || task.status === "running") {
      addActionBtn("中止", "btn-danger-outline", function () {
        openConfirmDialog({
          title: "确认中止任务 " + shortRef + "？",
          desc: "「" + getCardDisplayTitle(task) + "」将立即停止运行。",
          okText: "确认中止",
          danger: true,
          onConfirm: function () {
            postBoardMove({ task_id: task.task_id, action: "cancel" }, "已中止任务 " + shortRef);
          }
        });
      });
    } else if (task.status === "waiting_approval") {
      addActionBtn("查看审批单", "btn-primary", function () {
        el("approvals-section").scrollIntoView({ block: "start" });
      });
    } else if (task.status === "failed" || task.status === "cancelled") {
      addActionBtn("继续执行", "btn-primary", function (btn) {
        resumeTaskInPlace(task, "", btn);
      });
      addActionBtn("新开重跑", "", function () {
        postBoardMove({ task_id: task.task_id, action: "retry" });
      });
      addActionBtn("归档", "", function () {
        postBoardMove({ task_id: task.task_id, action: "archive" }, "已归档 " + shortRef);
      });
    } else if (task.status === "done") {
      addActionBtn("归档", "", function () {
        postBoardMove({ task_id: task.task_id, action: "archive" }, "已归档 " + shortRef);
      });
    }

    return wrap;
  }

  function getCardDisplayTitle(task) {
    if (task.title_display && task.title_display.trim()) {
      return task.title_display.trim();
    }
    const raw = (task.title || "").trim();
    if (!raw || raw === "未命名排查任务") {
      const promptLine = (task.prompt || "").split("\n")[0] || "";
      const cleaned = promptLine.replace(/\s+/g, " ").trim();
      return cleaned ? (cleaned.length > 24 ? cleaned.slice(0, 24) + "..." : cleaned) : "后台处理任务";
    }
    return raw.replace(/^T-\d{8}-\d{3}-[a-zA-Z0-9]+\s*[·:\-]?\s*/, "") || raw;
  }

  function buildKanbanCard(task, colTasks, colKey) {
    const card = document.createElement("div");
    const stateClass = task.archived ? "kanban-card--archived" : "kanban-card--" + task.status;
    card.className = "kanban-card " + stateClass + (task.task_id === selectedTaskId ? " selected" : "");
    card.setAttribute("draggable", "true");
    card.setAttribute("data-task-id", task.task_id);

    card.addEventListener("click", function () {
      openTaskDrawer(task.task_id);
    });

    card.addEventListener("dragstart", function (e) {
      if (e.target && (e.target.tagName === "BUTTON" || e.target.tagName === "INPUT")) {
        e.preventDefault();
        return;
      }
      dragState = {
        task: task,
        fromColumn: colKey,
        colTasks: colTasks
      };
      card.classList.add("is-dragging");
      if (e.dataTransfer) {
        e.dataTransfer.effectAllowed = "move";
        e.dataTransfer.setData("text/plain", task.task_id);
      }
      window.setTimeout(function () {
        applyDragHighlights();
      }, 0);
    });

    card.addEventListener("dragend", function () {
      card.classList.remove("is-dragging");
      clearDragDropIndicators();
      dragState = null;
      if (pendingSseRender) {
        pendingSseRender = false;
        renderKanbanBoard((currentState && currentState.tasks) || []);
      } else {
        applyDragHighlights();
      }
    });

    card.addEventListener("dragover", function (e) {
      if (!dragState || dragState.fromColumn !== colKey || dragState.task.task_id === task.task_id) {
        return;
      }
      e.preventDefault();
      const rect = card.getBoundingClientRect();
      const before = e.clientY < rect.top + rect.height / 2;
      card.classList.toggle("drop-before", before);
      card.classList.toggle("drop-after", !before);
    });

    card.addEventListener("dragleave", function () {
      card.classList.remove("drop-before");
      card.classList.remove("drop-after");
    });

    card.addEventListener("drop", function (e) {
      if (!dragState || dragState.fromColumn !== colKey || dragState.task.task_id === task.task_id) {
        return;
      }
      e.preventDefault();
      e.stopPropagation();
      const rect = card.getBoundingClientRect();
      const insertBefore = e.clientY < rect.top + rect.height / 2;
      const dropped = dragState.task;
      resetDragState();
      handleSameColumnReorder(dropped, task, insertBefore, colTasks, colKey);
    });

    const top = document.createElement("div");
    top.className = "kanban-card-top";
    const shortBadge = document.createElement("span");
    shortBadge.className = "short-id-badge";
    shortBadge.textContent = getTaskShortRef(task);
    const titleEl = document.createElement("div");
    titleEl.className = "kanban-card-title";
    titleEl.textContent = getCardDisplayTitle(task);
    top.appendChild(shortBadge);
    top.appendChild(titleEl);
    card.appendChild(top);

    const note = document.createElement("div");
    note.className = "kanban-card-note";
    note.textContent = getCardBriefLine(task);
    card.appendChild(note);

    const foot = document.createElement("div");
    foot.className = "kanban-card-foot";
    const footLeft = document.createElement("div");
    footLeft.className = "kanban-card-foot-left";
    const timeEl = document.createElement("span");
    timeEl.className = "kanban-card-time";
    timeEl.textContent = formatCardTime(task.created_at);
    footLeft.appendChild(timeEl);

    if (colKey === "attention" || colKey === "archived") {
      const stMeta = getStatusMeta(task.status);
      const stPill = document.createElement("span");
      stPill.className = stMeta.pillClass;
      stPill.textContent = stMeta.label;
      footLeft.appendChild(stPill);
    }

    foot.appendChild(footLeft);
    foot.appendChild(buildCardQuickActions(task));
    card.appendChild(foot);

    if (window.HaroUiHelpers.hasFailedArchiveSync(task)) {
      const syncWarn = document.createElement("div");
      syncWarn.className = "kanban-card-sync-warn";
      syncWarn.textContent = "对话归档同步异常，请在联调诊断中核对";
      card.appendChild(syncWarn);
    }
    return card;
  }

  function handleSameColumnReorder(dragTask, targetTask, insertBefore, colTasks, colKey) {
    const filtered = colTasks.filter(function (t) {
      return t.task_id !== dragTask.task_id;
    });
    let targetIdx = -1;
    for (let i = 0; i < filtered.length; i += 1) {
      if (filtered[i].task_id === targetTask.task_id) {
        targetIdx = i;
        break;
      }
    }
    if (targetIdx === -1) {
      return;
    }
    const insertIdx = insertBefore ? targetIdx : targetIdx + 1;
    let nextOrder = 0;
    if (insertIdx === 0) {
      nextOrder = getEffectiveOrder(filtered[0]) - 1000;
    } else if (insertIdx >= filtered.length) {
      nextOrder = getEffectiveOrder(filtered[filtered.length - 1]) + 1000;
    } else {
      const prevOrder = getEffectiveOrder(filtered[insertIdx - 1]);
      const afterOrder = getEffectiveOrder(filtered[insertIdx]);
      nextOrder = (prevOrder + afterOrder) / 2;
      if (Math.abs(afterOrder - prevOrder) < 0.001) {
        nextOrder = prevOrder + 0.5;
      }
    }
    if (nextOrder === 0) {
      nextOrder = -0.5;
    }
    postBoardMove(
      {
        task_id: dragTask.task_id,
        action: "reorder",
        target_column: colKey,
        target_order: nextOrder
      },
      "已调整 " + getTaskShortRef(dragTask) + " 显示顺序"
    );
  }

  function resetDragState() {
    document.querySelectorAll(".kanban-card.is-dragging").forEach(function (c) {
      c.classList.remove("is-dragging");
    });
    clearDragDropIndicators();
    dragState = null;
    applyDragHighlights();
  }

  function clearDragDropIndicators() {
    document.querySelectorAll(".kanban-card.drop-before, .kanban-card.drop-after").forEach(function (elCard) {
      elCard.classList.remove("drop-before");
      elCard.classList.remove("drop-after");
    });
  }

  function applyDragHighlights() {
    const cols = document.querySelectorAll(".kanban-col");
    const archiveCol = document.querySelector(".kanban-col[data-col='archived']");
    const board = el("kanban-board");

    if (!dragState) {
      cols.forEach(function (col) {
        col.classList.remove("drop-allowed", "drop-allowed--danger", "drop-allowed--archive", "drop-locked");
        const hintEl = col.querySelector(".kanban-drop-hint");
        if (hintEl) {
          hintEl.remove();
        }
      });
      if (archiveCol && !boardFilter.showArchived) {
        archiveCol.classList.add("hidden");
      }
      if (board) {
        board.classList.toggle("kanban-board--with-archived", boardFilter.showArchived);
      }
      return;
    }

    const canArchiveDrag = Boolean(resolveDropRule(dragState.task, "archived"));
    if (archiveCol && (boardFilter.showArchived || canArchiveDrag)) {
      archiveCol.classList.remove("hidden");
      if (board) {
        board.classList.add("kanban-board--with-archived");
      }
    }

    cols.forEach(function (col) {
      const colKey = col.getAttribute("data-col");
      const oldHint = col.querySelector(".kanban-drop-hint");
      if (oldHint) {
        oldHint.remove();
      }
      col.classList.remove("drop-allowed", "drop-allowed--danger", "drop-allowed--archive", "drop-locked");

      if (colKey === dragState.fromColumn) {
        return;
      }

      const rule = resolveDropRule(dragState.task, colKey);
      const hint = document.createElement("div");
      if (rule) {
        col.classList.add("drop-allowed");
        if (rule.tone === "danger") {
          col.classList.add("drop-allowed--danger");
          hint.className = "kanban-drop-hint kanban-drop-hint--danger";
        } else if (rule.tone === "archive") {
          col.classList.add("drop-allowed--archive");
          hint.className = "kanban-drop-hint kanban-drop-hint--archive";
        } else {
          hint.className = "kanban-drop-hint";
        }
        hint.textContent = rule.hint;
      } else {
        col.classList.add("drop-locked");
        hint.className = "kanban-drop-hint kanban-drop-hint--locked";
        if (dragState.task.status === "running") {
          hint.textContent = "进行中已锁死，禁止跨栏硬拖";
        } else if (dragState.task.status === "done") {
          hint.textContent = "已完成不可回退，仅可右拖归档";
        } else {
          hint.textContent = "不可直接拖入此栏";
        }
      }
      const cardsWrap = col.querySelector(".kanban-col-cards");
      col.insertBefore(hint, cardsWrap);
    });
  }

  function renderKanbanBoard(allTasks) {
    const epicFilter = el("status-epic-filter").value; const themeFilter = el("status-theme-filter").value;
    allTasks = allTasks.filter(function (task) { return (!epicFilter || task.epic_id === epicFilter) && (!themeFilter || task.theme_id === themeFilter); });
    if (dragState) {
      pendingSseRender = true;
      return;
    }
    renderKanbanFilters(allTasks);

    const board = el("kanban-board");
    clearNode(board);
    board.classList.toggle("kanban-board--with-archived", boardFilter.showArchived);

    const visibleTasks = allTasks.filter(matchesTaskFilter);
    const grouped = { queued: [], running: [], attention: [], done: [], archived: [] };
    visibleTasks.forEach(function (t) {
      grouped[getTaskColumn(t)].push(t);
    });

    Object.keys(grouped).forEach(function (key) {
      grouped[key].sort(function (a, b) {
        return getEffectiveOrder(a) - getEffectiveOrder(b);
      });
    });

    const columns = [
      { key: "queued", title: "排队 / 待处理", dotClass: "kanban-col-dot", lockLabel: "", showLockIcon: false },
      { key: "running", title: "进行中", dotClass: "kanban-col-dot kanban-col-dot--running", lockLabel: "锁状态", showLockIcon: true },
      { key: "attention", title: "待拍板 / 异常", dotClass: "kanban-col-dot kanban-col-dot--attention", lockLabel: "", showLockIcon: false },
      { key: "done", title: "已完成", dotClass: "kanban-col-dot kanban-col-dot--done", lockLabel: "不可回退", showLockIcon: true },
      { key: "archived", title: "已归档", dotClass: "kanban-col-dot kanban-col-dot--archived", lockLabel: "清桌面", showLockIcon: false, hiddenByDefault: true }
    ];

    columns.forEach(function (colDef) {
      const colTasks = grouped[colDef.key];
      const col = document.createElement("div");
      col.className = "kanban-col" + (colDef.key === "archived" ? " kanban-col--archived" : "");
      if (colDef.hiddenByDefault && !boardFilter.showArchived) {
        col.classList.add("hidden");
      }
      col.setAttribute("data-col", colDef.key);

      col.addEventListener("dragover", function (e) {
        if (!dragState) {
          return;
        }
        const rule = resolveDropRule(dragState.task, colDef.key);
        if (rule) {
          e.preventDefault();
          if (e.dataTransfer) {
            e.dataTransfer.dropEffect = "move";
          }
        }
      });

      col.addEventListener("drop", function (e) {
        if (!dragState) {
          return;
        }
        e.preventDefault();
        const droppedTask = dragState.task;
        const rule = resolveDropRule(droppedTask, colDef.key);
        resetDragState();
        if (!rule) {
          showToast("当前阶段不允许直接拖入「" + colDef.title + "」");
          return;
        }
        if (rule.action === "reorder") {
          const list = colTasks;
          if (list.length > 0 && list[list.length - 1].task_id !== droppedTask.task_id) {
            const endOrder = getEffectiveOrder(list[list.length - 1]) + 1000;
            postBoardMove({
              task_id: droppedTask.task_id,
              action: "reorder",
              target_column: colDef.key,
              target_order: endOrder === 0 ? 1 : endOrder
            });
          }
          return;
        }
        if (rule.confirmTitle) {
          openConfirmDialog({
            title: rule.confirmTitle,
            desc: rule.confirmDesc,
            okText: rule.tone === "danger" ? "确认中止" : "确认批准",
            danger: rule.tone === "danger",
            onConfirm: function () {
              postBoardMove({ task_id: droppedTask.task_id, action: rule.action }, "操作已执行");
            }
          });
          return;
        }
        if (rule.action === "resume") {
          resumeTaskInPlace(droppedTask, "");
          return;
        }
        postBoardMove(
          { task_id: droppedTask.task_id, action: rule.action },
          rule.action === "archive" ? "已归档 " + getTaskShortRef(droppedTask) : "已恢复 " + getTaskShortRef(droppedTask)
        );
      });

      const head = document.createElement("div");
      head.className = "kanban-col-head";
      const left = document.createElement("div");
      left.className = "kanban-col-title-wrap";
      const dot = document.createElement("span");
      dot.className = colDef.dotClass;
      const title = document.createElement("span");
      title.className = "kanban-col-title";
      title.textContent = colDef.title;
      left.appendChild(dot);
      left.appendChild(title);

      const right = document.createElement("div");
      right.className = "kanban-col-right";
      if (colDef.lockLabel) {
        const lockSpan = document.createElement("span");
        lockSpan.className = "kanban-col-lock";
        if (colDef.showLockIcon) {
          lockSpan.appendChild(createSvgIcon("lock"));
        }
        lockSpan.appendChild(document.createTextNode(colDef.lockLabel));
        right.appendChild(lockSpan);
      }
      const cnt = document.createElement("span");
      cnt.className = "kanban-col-count";
      cnt.textContent = String(colTasks.length);
      right.appendChild(cnt);

      head.appendChild(left);
      head.appendChild(right);
      col.appendChild(head);

      const cardsWrap = document.createElement("div");
      cardsWrap.className = "kanban-col-cards";
      if (colTasks.length === 0) {
        const empty = document.createElement("div");
        empty.className = "kanban-empty";
        empty.textContent = colDef.key === "archived"
          ? "拖入已结束任务即可清桌面"
          : "暂无任务";
        cardsWrap.appendChild(empty);
      } else {
        colTasks.forEach(function (task) {
          cardsWrap.appendChild(buildKanbanCard(task, colTasks, colDef.key));
        });
      }
      col.appendChild(cardsWrap);
      board.appendChild(col);
    });
  }

  /**
   * 统一复用 HaroMarkdown 纯 DOM 安全渲染器。
   * @param {string} markdownText 原始 Markdown 文本
   * @returns {HTMLDivElement|DocumentFragment}
   */
  function renderSafeMarkdown(markdownText) {
    return window.HaroMarkdown.renderSafeMarkdown(markdownText, {
      wrapperClass: "haro-md",
      preserveLineBreaks: false,
      document: document
    });
  }

  function findTaskById(taskId) {
    const list = (currentState && currentState.tasks) || [];
    for (let i = 0; i < list.length; i += 1) {
      if (list[i].task_id === taskId) {
        return list[i];
      }
    }
    return null;
  }

  function setLightboxZoom(zoomed) {
    const img = el("lightbox-img");
    const wrap = el("lightbox-img-wrap");
    const zoomBtn = el("btn-lightbox-zoom");
    if (!img) return;
    img.classList.toggle("lightbox-img--zoomed", zoomed);
    if (wrap) {
      wrap.classList.toggle("lightbox-img-wrap--zoomed", zoomed);
      wrap.scrollTop = 0;
      wrap.scrollLeft = 0;
    }
    if (zoomBtn) {
      zoomBtn.textContent = zoomed ? "适应窗口" : "放大查看";
    }
  }

  function openImageLightbox(url, filename) {
    const label = filename || "任务产出原图";
    const filenameEl = el("lightbox-filename");
    filenameEl.textContent = label;
    filenameEl.title = label;
    setLightboxZoom(false);
    el("lightbox-img").src = url;
    el("image-lightbox").classList.remove("hidden");
  }

  function closeImageLightbox() {
    el("image-lightbox").classList.add("hidden");
    setLightboxZoom(false);
    el("lightbox-img").removeAttribute("src");
  }

  function renderDrawerImages(task) {
    const section = el("drawer-images-section");
    const grid = el("drawer-images-grid");
    const cached = drawerImagesCache[task.task_id];

    const paintItems = function (items) {
      clearNode(grid);
      if (!items || items.length === 0) {
        section.classList.add("hidden");
        return;
      }
      section.classList.remove("hidden");
      el("drawer-images-count").textContent = "共 " + items.length + " 张 · 点击放大看原图";
      items.forEach(function (item) {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "drawer-image-card";
        const fullUrl = apiBase + item.url;
        const img = document.createElement("img");
        img.className = "drawer-image-thumb";
        img.src = fullUrl;
        img.alt = item.file_name;
        img.loading = "lazy";
        const cap = document.createElement("span");
        cap.className = "drawer-image-name";
        cap.textContent = item.file_name;
        btn.appendChild(img);
        btn.appendChild(cap);
        btn.addEventListener("click", function () {
          openImageLightbox(fullUrl, item.file_name);
        });
        grid.appendChild(btn);
      });
    };

    if (cached && cached.updatedAt === task.updated_at) {
      paintItems(cached.items);
      return;
    }

    clearNode(grid);
    section.classList.add("hidden");

    apiGet("/api/tasks/images?task_id=" + encodeURIComponent(task.task_id)).then(function (res) {
      if (res.status_code !== 0) {
        if (selectedTaskId === task.task_id) {
          clearNode(grid);
          section.classList.add("hidden");
        }
        return;
      }
      const items = (res.data && res.data.items) || [];
      drawerImagesCache[task.task_id] = { updatedAt: task.updated_at, items: items };
      if (selectedTaskId === task.task_id) {
        paintItems(items);
      }
    }).catch(function () {
      if (selectedTaskId === task.task_id) {
        clearNode(grid);
        section.classList.add("hidden");
      }
    });
  }

  function renderTaskDrawer(task) {
    if (!task) {
      closeTaskDrawer();
      return;
    }

    const bodyScroll = el("drawer-body").scrollTop;
    el("drawer-short-id").textContent = getTaskShortRef(task);
    if (!isRenamingTask) {
      el("drawer-title-text").textContent = getCardDisplayTitle(task);
      el("drawer-title-display-wrap").classList.remove("hidden");
      el("drawer-title-edit-wrap").classList.add("hidden");
    }

    const metaPills = el("drawer-meta-pills");
    clearNode(metaPills);
    const stMeta = getStatusMeta(task.status);
    const stPill = document.createElement("span");
    stPill.className = stMeta.pillClass;
    stPill.textContent = stMeta.label;
    metaPills.appendChild(stPill);

    if (task.archived) {
      const archPill = document.createElement("span");
      archPill.className = "pill pill-muted";
      archPill.textContent = "已归档";
      metaPills.appendChild(archPill);
    }

    const liveMs = task.status === "running"
      ? Math.max(task.elapsed_ms || 0, Date.now() - (task.created_at || Date.now()))
      : (task.elapsed_ms || 0);
    const createdByDisplay = task.created_by_display_name || resolveSessionDisplayByKey(task.created_by_session);
    el("drawer-time-meta").textContent =
      "创建：" + formatTimestampMs(task.created_at) +
      " · 来源：" + createdByDisplay;

    const cleanPrompt = (task.prompt || "").trim();
    el("drawer-prompt-preview").textContent = cleanPrompt.replace(/\s+/g, " ");
    el("drawer-prompt-full").textContent = cleanPrompt || "（无指令详情）";

    const cleanSummary = window.HaroUiHelpers.sanitizeResultSummary(task.result_summary).trim();
    const hasSummary = Boolean(cleanSummary);
    el("drawer-progress-hint").textContent = "";
    const mdBox = el("drawer-markdown-body");
    clearNode(mdBox);
    if (hasSummary) {
      mdBox.appendChild(renderSafeMarkdown(cleanSummary));
    } else {
      const placeholder = document.createElement("p");
      placeholder.className = "hint";
      const brief = getCardBriefLine(task);
      placeholder.textContent = brief === "正在后台处理中…"
        ? "正在后台处理中，完成后结论将显示在这里。"
        : (brief || "任务尚未产出总结文本。");
      mdBox.appendChild(placeholder);
    }

    const canSteer = task.status === "queued" || task.status === "running";
    el("drawer-steer-section").classList.toggle("hidden", !canSteer);

    const canResume = window.HaroUiHelpers.canResumeTask(task);
    const resumeSection = el("drawer-resume-section");
    if (resumeSection) {
      resumeSection.classList.toggle("hidden", !canResume);
      const resumeHint = el("drawer-resume-hint");
      if (resumeHint) {
        resumeHint.textContent = window.HaroUiHelpers.hasReusableWorkerSession(task)
          ? "沿用原任务号与原会话继续"
          : "无历史会话，将在原工作目录继续";
      }
    }

    const debugParts = [
      "引擎 " + (HARNESS_LABELS[task.worker_engine] || task.worker_engine || "-"),
      (task.steps || 0) + " 步"
    ];
    if (liveMs > 0) {
      debugParts.push("耗时 " + formatDurationMs(liveMs));
    }
    debugParts.push(task.visibility === "owner_only" ? "仅主人" : "内部共享");
    const debugStatsEl = el("drawer-debug-stats");
    if (debugStatsEl) {
      debugStatsEl.textContent = debugParts.join(" · ");
    }
    el("drawer-workspace-path").textContent = task.workspace_path || "-";
    el("drawer-long-id").textContent = task.task_id;

    const footerActions = el("drawer-footer-actions");
    clearNode(footerActions);
    const quickActions = buildCardQuickActions(task);
    while (quickActions.firstChild) {
      footerActions.appendChild(quickActions.firstChild);
    }

    renderDrawerImages(task);
    el("drawer-body").scrollTop = bodyScroll;
  }

  function openTaskDrawer(taskId) {
    const task = findTaskById(taskId);
    if (!task) {
      return;
    }
    selectedTaskId = taskId;
    isRenamingTask = false;
    clearNode(el("drawer-images-grid"));
    el("drawer-images-section").classList.add("hidden");
    el("drawer-prompt-box").open = false;
    el("drawer-tech-details").open = false;
    el("drawer-steer-input").value = "";
    const drawerResumeInput = el("drawer-resume-input");
    if (drawerResumeInput) {
      drawerResumeInput.value = "";
    }
    renderTaskDrawer(task);
    el("task-drawer-backdrop").classList.remove("hidden");
    el("task-drawer").classList.remove("hidden");
    document.querySelectorAll(".kanban-card").forEach(function (c) {
      c.classList.toggle("selected", c.getAttribute("data-task-id") === taskId);
    });
  }

  function closeTaskDrawer() {
    selectedTaskId = null;
    isRenamingTask = false;
    el("task-drawer-backdrop").classList.add("hidden");
    el("task-drawer").classList.add("hidden");
    document.querySelectorAll(".kanban-card.selected").forEach(function (c) {
      c.classList.remove("selected");
    });
  }

  function startLiveDurationTicker() {
    if (liveDurationTimer) {
      window.clearInterval(liveDurationTimer);
      liveDurationTimer = null;
    }
    liveDurationTimer = window.setInterval(function () {
      if (!selectedTaskId) {
        return;
      }
      const detailsEl = el("drawer-tech-details");
      const statsEl = el("drawer-debug-stats");
      if (!detailsEl || !detailsEl.open || !statsEl) {
        return;
      }
      const task = findTaskById(selectedTaskId);
      if (!task || task.status !== "running") {
        return;
      }
      const liveMs = Math.max(task.elapsed_ms || 0, Date.now() - (task.created_at || Date.now()));
      statsEl.textContent = [
        "引擎 " + (HARNESS_LABELS[task.worker_engine] || task.worker_engine || "-"),
        (task.steps || 0) + " 步",
        "耗时 " + formatDurationMs(liveMs),
        task.visibility === "owner_only" ? "仅主人" : "内部共享"
      ].join(" · ");
    }, 1000);
  }

  function renderTasksAndApprovals(data) {
    renderApprovalsBanner(data);
    renderKanbanBoard(data.tasks || []);

    if (selectedTaskId) {
      const currentSelected = findTaskById(selectedTaskId);
      if (currentSelected) {
        renderTaskDrawer(currentSelected);
      }
    }

    const bulletins = data.bulletins || [];
    el("bulletins-count-badge").textContent = String(bulletins.length);
    const bBox = el("bulletins-list");
    clearNode(bBox);
    if (bulletins.length === 0) {
      bBox.appendChild(createEmptyState("messages", "暂无跨群公共黑板报"));
    } else {
      bulletins.forEach(function (b) {
        const row = document.createElement("div");
        row.className = "list-item";
        const main = document.createElement("div");
        main.className = "list-main";
        const t = document.createElement("div");
        t.className = "list-title";
        t.textContent = b.summary;
        const s = document.createElement("div");
        s.className = "list-sub";
        const srcDisplay = b.source_display_name || resolveSessionDisplayByKey(b.source_session);
        s.textContent = "来源：" + srcDisplay + " · " + formatCardTime(b.created_at);
        main.appendChild(t);
        main.appendChild(s);

        const del = document.createElement("button");
        del.type = "button";
        del.className = "btn btn-sm";
        del.textContent = "删除";
        del.addEventListener("click", function () {
          apiPost("/api/bulletins/delete", { bulletin_id: b.id }).then(function () {
            loadState(false);
          });
        });
        row.appendChild(main);
        row.appendChild(del);
        bBox.appendChild(row);
      });
    }
  }

  function syncFrontmatterSkillName(markdown, newName) {
    const lines = (markdown || "").split("\n");
    if (lines.length < 3 || lines[0].trim() !== "---") {
      return markdown;
    }
    let endIdx = -1;
    for (let i = 1; i < lines.length; i += 1) {
      if (lines[i].trim() === "---") {
        endIdx = i;
        break;
      }
    }
    if (endIdx === -1) {
      return markdown;
    }
    let replaced = false;
    for (let j = 1; j < endIdx; j += 1) {
      if (/^\s*name\s*:/.test(lines[j])) {
        lines[j] = "name: " + newName;
        replaced = true;
        break;
      }
    }
    if (!replaced) {
      lines.splice(1, 0, "name: " + newName);
    }
    return lines.join("\n");
  }

  function validateSkillDraft(skillName, markdown) {
    const cleanName = (skillName || "").trim();
    if (!/^[a-z0-9]+(-[a-z0-9]+)*$/.test(cleanName) || cleanName.length < 2 || cleanName.length > 64) {
      return {
        valid: false,
        message: "技能名称需为 2~64 位小写英文、数字和连字符（kebab-case），例如 check-refund-log"
      };
    }
    const trimmedMd = (markdown || "").trim();
    const lines = trimmedMd.split("\n");
    if (lines.length < 4 || lines[0].trim() !== "---") {
      return {
        valid: false,
        message: "SKILL.md 首行必须包含 YAML frontmatter 起始标记 `---`"
      };
    }
    let endIdx = -1;
    for (let i = 1; i < lines.length; i += 1) {
      if (lines[i].trim() === "---") {
        endIdx = i;
        break;
      }
    }
    if (endIdx === -1) {
      return {
        valid: false,
        message: "SKILL.md 缺少 YAML frontmatter 结束标记 `---`"
      };
    }
    let fmName = "";
    let fmDesc = "";
    for (let j = 1; j < endIdx; j += 1) {
      const line = lines[j].trim();
      const colonIdx = line.indexOf(":");
      if (colonIdx <= 0) {
        continue;
      }
      const k = line.slice(0, colonIdx).trim();
      const v = line.slice(colonIdx + 1).trim().replace(/^["']|["']$/g, "");
      if (k === "name") {
        fmName = v;
      } else if (k === "description") {
        fmDesc = v;
      }
    }
    if (!fmName || fmName !== cleanName) {
      return {
        valid: false,
        message: "frontmatter 中的 name（" + (fmName || "空") + "）必须与技能名称（" + cleanName + "）一致"
      };
    }
    if (!fmDesc) {
      return {
        valid: false,
        message: "frontmatter 缺少有效的 description 字段（用于触发技能）"
      };
    }
    const body = lines.slice(endIdx + 1).join("\n").trim();
    if (!body) {
      return {
        valid: false,
        message: "SKILL.md 正文不能为空，请补充适用场景与执行步骤"
      };
    }
    return { valid: true, message: "" };
  }

  function renderMemoryWarnings(warnings) {
    const box = el("memory-warnings");
    if (box) {
      if (!warnings || warnings.length === 0) {
        box.textContent = "";
        box.classList.add("hidden");
      } else {
        box.textContent = "提醒：以下章节标题未包含「公开/对外/内部/主人」标识，为防泄密仅主人会话可读：" + warnings.join("、");
        box.classList.remove("hidden");
      }
    }
    updateMemoryStatusUi(warnings);
  }

  function updateMemoryStatusUi(serverWarnings) {
    const memInput = el("txt-memory");
    const dirtyPill = el("memory-dirty-pill");
    const fmtEl = el("memory-format-status");
    const saveEl = el("memory-save-status");
    const currentVal = memInput ? memInput.value : "";
    const isDirty = currentVal !== lastServerMemory;

    if (dirtyPill) {
      dirtyPill.classList.toggle("hidden", !isDirty);
    }
    if (fmtEl) {
      const validSections = window.HaroUiHelpers.countMemoryValidSections(currentVal);
      const warns = Array.isArray(serverWarnings)
        ? serverWarnings
        : ((currentState && currentState.memory_warnings) || []);
      if (warns.length > 0 && !isDirty) {
        fmtEl.textContent = "有 " + warns.length + " 个章节未标注可见范围 · " + validSections + " 个有效分节";
        fmtEl.classList.add("mem-meta-left--warn");
      } else if (validSections > 0) {
        fmtEl.textContent = "格式校验通过 · " + validSections + " 个有效分节";
        fmtEl.classList.remove("mem-meta-left--warn");
      } else if (currentVal.trim()) {
        fmtEl.textContent = "建议按「## 对外公开 / 内部协作 / 主人专属」分节管理";
        fmtEl.classList.remove("mem-meta-left--warn");
      } else {
        fmtEl.textContent = "尚未填写长期记忆，保存后自动注入对话";
        fmtEl.classList.remove("mem-meta-left--warn");
      }
    }
    if (saveEl) {
      if (isDirty) {
        saveEl.textContent = "有未保存修改";
      } else if (lastMemorySavedAt > 0) {
        saveEl.textContent = "上次保存：" + formatCardTime(lastMemorySavedAt);
      } else {
        saveEl.textContent = "已与本地 MEMORY.md 同步";
      }
    }
  }

  function openMemoryScopeMenu() {
    const trigger = el("btn-memory-scope");
    const bots = getAvailableBotsList(currentState && currentState.settings);
    const items = [
      {
        label: "全局共享 MEMORY.md",
        sub: "当前所有机器人共用同一份长期记忆文件",
        selected: true,
        onSelect: function () {
          const lbl = el("memory-scope-label");
          if (lbl) {
            lbl.textContent = "全局共享 MEMORY.md";
          }
        }
      }
    ];
    if (bots.length > 0) {
      items.push({ divider: true });
      items.push({ staticText: "已生效的机器人（共享本文件）" });
      bots.forEach(function (bot) {
        items.push({
          label: (bot.name || "").trim() || "数字员工",
          sub: "沿用全局 MEMORY.md（多机器人独立记忆后续按需开启）",
          disabled: true
        });
      });
    }
    openFloatingMenu(trigger, {
      minWidth: 260,
      maxWidth: 320,
      showCheckColumn: true,
      items: items
    });
  }

  function renderSkillBadges(candidates) {
    const grouped = window.HaroUiHelpers.filterSkillsByStatus(candidates || [], activeSkillsStatusTab);
    const counts = grouped.counts;

    const navBadge = el("nav-skills-badge");
    if (navBadge) {
      navBadge.textContent = String(counts.pending_review);
      navBadge.classList.toggle("hidden", counts.pending_review === 0);
    }

    const pendingCountEl = el("skills-tab-pending-count");
    const installedCountEl = el("skills-tab-installed-count");
    const rejectedCountEl = el("skills-tab-rejected-count");
    if (pendingCountEl) {
      pendingCountEl.textContent = String(counts.pending_review);
    }
    if (installedCountEl) {
      installedCountEl.textContent = String(counts.installed);
    }
    if (rejectedCountEl) {
      rejectedCountEl.textContent = String(counts.rejected);
    }

    document.querySelectorAll("#skills-status-tabs .mem-seg-btn").forEach(function (btn) {
      const tabKey = btn.getAttribute("data-skill-tab");
      const isActive = tabKey === activeSkillsStatusTab;
      btn.classList.toggle("active", isActive);
      btn.setAttribute("aria-selected", isActive ? "true" : "false");
    });
  }

  function isEditingSkillsDom() {
    const skBox = el("skills-list");
    const active = document.activeElement;
    if (!skBox || !active || !skBox.contains(active)) {
      return false;
    }
    return active.tagName === "INPUT" || active.tagName === "TEXTAREA";
  }

  function formatSkillSourceText(cand, tasksById) {
    if (cand.source_task_short_ref) {
      return "来源任务 " + cand.source_task_short_ref + (cand.source_task_title ? "（" + cand.source_task_title + "）" : "");
    }
    if (cand.source_task_id && tasksById[cand.source_task_id]) {
      const t = tasksById[cand.source_task_id];
      return "来源任务 " + getTaskShortRef(t) + "（" + getCardDisplayTitle(t) + "）";
    }
    if (cand.source_task_id) {
      return "来源：历史后台任务";
    }
    return "来源：主人私聊沉淀";
  }

  function deleteSkillCandidateRecord(cand, isInstalled) {
    const title = isInstalled ? "删除已安装技能记录？" : "删除技能草稿记录？";
    const desc = isInstalled
      ? ("将从列表中移除「" + cand.skill_name + "」的记录，不会误删磁盘上已安装的 SKILL.md 文件。")
      : ("确认删除「" + cand.skill_name + "」的记录？删除后不可恢复。");
    openConfirmDialog({
      title: title,
      desc: desc,
      okText: "确认删除",
      danger: true,
      onConfirm: function () {
        apiPost("/api/skills/delete", { candidate_id: cand.candidate_id }).then(function (res) {
          if (res.status_code === 0) {
            delete expandedSkillIds[cand.candidate_id];
            delete skillEditDrafts[cand.candidate_id];
            showToast("已删除技能记录 " + cand.skill_name);
            loadState(false);
          } else {
            showToast("删除失败：" + res.status_msg);
          }
        }).catch(function (err) {
          showToast("删除请求失败：" + (err && err.message ? err.message : "网络错误"));
        });
      }
    });
  }

  function buildSkillPreviewCard(cand, tasksById) {
    const status = cand.status === "approved" ? "installed" : cand.status;
    const isPending = status === "pending_review";
    const isInstalled = status === "installed";
    const isRejected = status === "rejected";

    const card = document.createElement("div");
    card.className = "mem-skill-card";

    const top = document.createElement("div");
    top.className = "mem-skill-top";

    const ident = document.createElement("div");
    ident.className = "mem-skill-ident";

    const iconBox = document.createElement("div");
    iconBox.className = "mem-skill-icon" + (isInstalled ? " mem-skill-icon--installed" : "");
    iconBox.appendChild(createSvgIcon(isInstalled ? "shield" : "fileText"));

    const info = document.createElement("div");
    info.className = "mem-skill-info";

    const titleRow = document.createElement("div");
    titleRow.className = "mem-skill-title-row";
    const nameEl = document.createElement("span");
    nameEl.className = "mem-skill-name";
    nameEl.textContent = cand.skill_name;
    const tagEl = document.createElement("span");
    tagEl.className = "mem-skill-tag" + (isInstalled ? " mem-skill-tag--installed" : "");
    tagEl.textContent = isInstalled ? "已安装" : (isRejected ? "已驳回" : "SKILL.md 草稿");
    titleRow.appendChild(nameEl);
    titleRow.appendChild(tagEl);
    info.appendChild(titleRow);

    const meta = document.createElement("div");
    meta.className = "mem-skill-meta";
    const timeLabel = isInstalled && cand.updated_at ? ("安装于 " + formatCardTime(cand.updated_at)) : formatCardTime(cand.created_at);
    meta.textContent = formatSkillSourceText(cand, tasksById) + " · " + timeLabel;
    info.appendChild(meta);

    if (cand.reason) {
      const reason = document.createElement("div");
      reason.className = "mem-skill-reason";
      reason.textContent = cand.reason;
      info.appendChild(reason);
    }

    if (isInstalled && cand.installed_path) {
      const pathRow = document.createElement("div");
      pathRow.className = "mem-skill-path-row";
      const pathCode = document.createElement("code");
      pathCode.className = "mem-skill-path-code";
      pathCode.textContent = cand.installed_path;
      const copyBtn = document.createElement("button");
      copyBtn.type = "button";
      copyBtn.className = "link-btn";
      copyBtn.textContent = "复制路径";
      copyBtn.addEventListener("click", function () {
        copyTextSafely(cand.installed_path, "技能安装路径");
      });
      pathRow.appendChild(pathCode);
      pathRow.appendChild(copyBtn);
      info.appendChild(pathRow);
    }

    ident.appendChild(iconBox);
    ident.appendChild(info);

    const actions = document.createElement("div");
    actions.className = "mem-skill-actions";

    if (isPending) {
      const editBtn = document.createElement("button");
      editBtn.type = "button";
      editBtn.className = "btn btn-subtle btn-sm";
      editBtn.textContent = "编辑";
      editBtn.addEventListener("click", function () {
        skillEditDrafts[cand.candidate_id] = {
          skill_name: cand.skill_name,
          markdown_content: cand.markdown_content
        };
        renderSkillsList((currentState && currentState.skill_candidates) || []);
      });

      const rejectBtn = document.createElement("button");
      rejectBtn.type = "button";
      rejectBtn.className = "btn btn-subtle btn-sm";
      rejectBtn.textContent = "驳回";
      rejectBtn.addEventListener("click", function () {
        apiPost("/api/skills/decide", { candidate_id: cand.candidate_id, approve: false }).then(function (res) {
          if (res.status_code === 0) {
            showToast("已驳回技能草稿 " + cand.skill_name);
            loadState(false);
          } else {
            showToast("驳回失败：" + res.status_msg);
          }
        }).catch(function (err) {
          showToast("驳回请求失败：" + (err && err.message ? err.message : "网络错误"));
        });
      });

      const okBtn = document.createElement("button");
      okBtn.type = "button";
      okBtn.className = "btn btn-primary btn-sm";
      okBtn.textContent = "批准安装";
      okBtn.addEventListener("click", function () {
        apiPost("/api/skills/decide", { candidate_id: cand.candidate_id, approve: true }).then(function (res) {
          if (res.status_code === 0) {
            const installedPath = res.data && res.data.skill_candidate && res.data.skill_candidate.installed_path;
            showToast(installedPath ? "技能已安装至 " + installedPath : "技能已安装");
            loadState(false);
          } else {
            showToast("安装失败：" + res.status_msg);
          }
        }).catch(function (err) {
          showToast("安装请求失败：" + (err && err.message ? err.message : "网络错误"));
        });
      });

      actions.appendChild(editBtn);
      actions.appendChild(rejectBtn);
      actions.appendChild(okBtn);
    } else {
      const isExpanded = Boolean(expandedSkillIds[cand.candidate_id]);
      const viewBtn = document.createElement("button");
      viewBtn.type = "button";
      viewBtn.className = "btn btn-subtle btn-sm";
      viewBtn.textContent = isExpanded ? "收起详情" : "查看详情";
      viewBtn.addEventListener("click", function () {
        expandedSkillIds[cand.candidate_id] = !isExpanded;
        renderSkillsList((currentState && currentState.skill_candidates) || []);
      });

      const delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "btn btn-subtle btn-sm";
      delBtn.textContent = "删除";
      delBtn.addEventListener("click", function () {
        deleteSkillCandidateRecord(cand, isInstalled);
      });

      actions.appendChild(viewBtn);
      actions.appendChild(delBtn);
    }

    top.appendChild(ident);
    top.appendChild(actions);
    card.appendChild(top);

    const previewInfo = window.HaroUiHelpers.buildSkillPreviewSnippet(cand.markdown_content, 6);
    const expanded = Boolean(expandedSkillIds[cand.candidate_id]);
    if (isPending || expanded) {
      const previewWrap = document.createElement("div");
      previewWrap.className = "mem-skill-preview-wrap";
      const pre = document.createElement("pre");
      pre.className = "mem-skill-preview";
      pre.textContent = (expanded || !previewInfo.truncated)
        ? (cand.markdown_content || "")
        : (previewInfo.snippet + "\n...");
      previewWrap.appendChild(pre);

      if (isPending && previewInfo.truncated) {
        const toggleBtn = document.createElement("button");
        toggleBtn.type = "button";
        toggleBtn.className = "mem-skill-toggle-btn";
        toggleBtn.textContent = expanded
          ? "收起正文"
          : ("展开全文（共 " + previewInfo.totalLines + " 行）");
        toggleBtn.addEventListener("click", function () {
          expandedSkillIds[cand.candidate_id] = !expanded;
          renderSkillsList((currentState && currentState.skill_candidates) || []);
        });
        previewWrap.appendChild(toggleBtn);
      }
      card.appendChild(previewWrap);
    }

    return card;
  }

  function buildSkillEditCard(cand, draft) {
    const card = document.createElement("div");
    card.className = "mem-skill-card";

    const head = document.createElement("div");
    head.className = "skill-card-head";
    const titleRow = document.createElement("div");
    titleRow.className = "skill-title-row";
    const badge = document.createElement("span");
    badge.className = "mem-skill-tag mem-skill-tag--installed";
    badge.textContent = "编辑技能草稿";
    titleRow.appendChild(badge);

    const actions = document.createElement("div");
    actions.className = "mem-skill-actions";
    const saveBtn = document.createElement("button");
    saveBtn.type = "button";
    saveBtn.className = "btn btn-subtle btn-sm";
    saveBtn.textContent = "保存修改";

    const installBtn = document.createElement("button");
    installBtn.type = "button";
    installBtn.className = "btn btn-primary btn-sm";
    installBtn.textContent = "保存并安装";

    const cancelBtn = document.createElement("button");
    cancelBtn.type = "button";
    cancelBtn.className = "btn btn-subtle btn-sm";
    cancelBtn.textContent = "取消";

    actions.appendChild(saveBtn);
    actions.appendChild(installBtn);
    actions.appendChild(cancelBtn);
    head.appendChild(titleRow);
    head.appendChild(actions);
    card.appendChild(head);

    const editBox = document.createElement("div");
    editBox.className = "skill-edit-box";

    const nameField = document.createElement("label");
    nameField.className = "field";
    const nameLbl = document.createElement("span");
    nameLbl.textContent = "技能名称（kebab-case 小写英文+连字符，同步 frontmatter name）";
    const nameInput = document.createElement("input");
    nameInput.type = "text";
    nameInput.value = draft.skill_name;
    nameField.appendChild(nameLbl);
    nameField.appendChild(nameInput);

    const mdField = document.createElement("label");
    mdField.className = "field";
    const mdLbl = document.createElement("span");
    mdLbl.textContent = "SKILL.md 正文（需保留顶部 --- name / description ---）";
    const mdInput = document.createElement("textarea");
    mdInput.rows = 11;
    mdInput.value = draft.markdown_content;
    mdField.appendChild(mdLbl);
    mdField.appendChild(mdInput);

    const errEl = document.createElement("div");
    errEl.className = "skill-edit-error hidden";

    const refreshValidation = function () {
      const check = validateSkillDraft(draft.skill_name, draft.markdown_content);
      if (check.valid) {
        errEl.textContent = "";
        errEl.classList.add("hidden");
      } else {
        errEl.textContent = "格式校验：" + check.message;
        errEl.classList.remove("hidden");
      }
      return check;
    };
    refreshValidation();

    nameInput.addEventListener("input", function () {
      draft.skill_name = nameInput.value;
      const synced = syncFrontmatterSkillName(draft.markdown_content, draft.skill_name.trim());
      if (synced !== draft.markdown_content) {
        draft.markdown_content = synced;
        mdInput.value = synced;
      }
      refreshValidation();
    });

    mdInput.addEventListener("input", function () {
      draft.markdown_content = mdInput.value;
      refreshValidation();
    });

    saveBtn.addEventListener("click", function () {
      const check = refreshValidation();
      if (!check.valid) {
        showToast(check.message);
        return;
      }
      apiPost("/api/skills/update", {
        candidate_id: cand.candidate_id,
        skill_name: draft.skill_name.trim(),
        markdown_content: draft.markdown_content
      }).then(function (res) {
        if (res.status_code === 0) {
          delete skillEditDrafts[cand.candidate_id];
          showToast("技能草稿已更新");
          loadState(false);
        } else {
          errEl.textContent = res.status_msg;
          errEl.classList.remove("hidden");
          showToast("保存失败：" + res.status_msg);
        }
      }).catch(function (err) {
        showToast("保存请求失败：" + (err && err.message ? err.message : "网络错误"));
      });
    });

    installBtn.addEventListener("click", function () {
      const check = refreshValidation();
      if (!check.valid) {
        showToast(check.message);
        return;
      }
      apiPost("/api/skills/decide", {
        candidate_id: cand.candidate_id,
        approve: true,
        skill_name: draft.skill_name.trim(),
        markdown_content: draft.markdown_content
      }).then(function (res) {
        if (res.status_code === 0) {
          delete skillEditDrafts[cand.candidate_id];
          const installedPath = res.data && res.data.skill_candidate && res.data.skill_candidate.installed_path;
          showToast(installedPath ? "已保存并安装至 " + installedPath : "技能已保存并安装");
          loadState(false);
        } else {
          errEl.textContent = res.status_msg;
          errEl.classList.remove("hidden");
          showToast("安装失败：" + res.status_msg);
        }
      }).catch(function (err) {
        showToast("安装请求失败：" + (err && err.message ? err.message : "网络错误"));
      });
    });

    cancelBtn.addEventListener("click", function () {
      delete skillEditDrafts[cand.candidate_id];
      renderSkillsList((currentState && currentState.skill_candidates) || []);
    });

    editBox.appendChild(nameField);
    editBox.appendChild(mdField);
    editBox.appendChild(errEl);
    card.appendChild(editBox);
    return card;
  }

  function renderSkillsList(candidates, forceRender) {
    renderSkillBadges(candidates);
    if (!forceRender && isEditingSkillsDom()) {
      return;
    }

    const skBox = el("skills-list");
    if (!skBox) {
      return;
    }
    clearNode(skBox);
    const grouped = window.HaroUiHelpers.filterSkillsByStatus(candidates || [], activeSkillsStatusTab);
    const list = grouped.items;
    if (list.length === 0) {
      let emptyMsg = "暂无待审核草稿：在企微私聊交代长期规矩，或后台完成复杂任务后，会自动提炼并出现在这里。";
      if (activeSkillsStatusTab === "installed") {
        emptyMsg = "暂无已安装的技能记录：批准待审核草稿后，会在这里清晰列出已生效的技能与安装路径。";
      } else if (activeSkillsStatusTab === "rejected") {
        emptyMsg = "暂无已驳回的技能草稿。";
      }
      skBox.appendChild(createEmptyState("sparkles", emptyMsg));
      return;
    }
    const tasksById = {};
    ((currentState && currentState.tasks) || []).forEach(function (t) {
      tasksById[t.task_id] = t;
    });
    list.forEach(function (cand) {
      const draft = activeSkillsStatusTab === "pending_review" ? skillEditDrafts[cand.candidate_id] : null;
      skBox.appendChild(draft ? buildSkillEditCard(cand, draft) : buildSkillPreviewCard(cand, tasksById));
    });
  }

  function syncSessionsPageFromState(headItems, total, hasMore) {
    const map = {};
    const merged = [];
    (headItems || []).forEach(function (s) {
      if (!map[s.session_key]) {
        map[s.session_key] = true;
        merged.push(s);
      }
    });
    if (sessionsPagination.items.length > (headItems || []).length) {
      sessionsPagination.items.forEach(function (s) {
        if (!map[s.session_key]) {
          map[s.session_key] = true;
          merged.push(s);
        }
      });
    }
    sessionsPagination.items = merged;
    sessionsPagination.total = typeof total === "number" ? total : merged.length;
    sessionsPagination.hasMore = Boolean(hasMore) && merged.length < sessionsPagination.total;
  }

  function renderMemoryAndSkills(data, overwriteMemory) {
    const serverMem = data.memory_content || "";
    const memInput = el("txt-memory");
    if (memInput && (overwriteMemory || (document.activeElement !== memInput && memInput.value === lastServerMemory))) {
      memInput.value = serverMem;
    }
    lastServerMemory = serverMem;
    renderMemoryWarnings(data.memory_warnings || []);
    renderSkillsList(data.skill_candidates || []);
  }

  function pad2(n) {
    return n < 10 ? "0" + n : String(n);
  }

  function getTzOffsetMinutes() {
    return -new Date().getTimezoneOffset();
  }

  function formatLocalDateKey(tsMs) {
    if (!tsMs) {
      return "";
    }
    const d = new Date(tsMs);
    return d.getFullYear() + "-" + pad2(d.getMonth() + 1) + "-" + pad2(d.getDate());
  }

  function getTodayDateKey() {
    return formatLocalDateKey(Date.now());
  }

  function shiftMonthKey(monthKey, deltaMonths) {
    const parts = (monthKey || getTodayDateKey().slice(0, 7)).split("-");
    const year = Number(parts[0]) || 2026;
    const month = Number(parts[1]) || 1;
    const shifted = new Date(year, month - 1 + deltaMonths, 1);
    return shifted.getFullYear() + "-" + pad2(shifted.getMonth() + 1);
  }

  function formatMonthTitle(monthKey) {
    const parts = (monthKey || "").split("-");
    if (parts.length !== 2) {
      return monthKey || "-";
    }
    return parts[0] + "年" + Number(parts[1]) + "月";
  }

  function formatDateHeaderTitle(dateKey) {
    if (!dateKey) {
      return "今天";
    }
    const today = getTodayDateKey();
    if (dateKey === today) {
      return dateKey + "（今天）";
    }
    const parts = dateKey.split("-");
    if (parts.length !== 3) {
      return dateKey;
    }
    const y = Number(parts[0]);
    const m = Number(parts[1]);
    const d = Number(parts[2]);
    const target = new Date(y, m - 1, d);
    const todayDate = new Date();
    const todayStart = new Date(todayDate.getFullYear(), todayDate.getMonth(), todayDate.getDate()).getTime();
    if (todayStart - target.getTime() === 86400000) {
      return dateKey + "（昨天）";
    }
    const weekdays = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];
    return dateKey + "（" + weekdays[target.getDay()] + "）";
  }

  /**
   * 构造周一为首列的紧凑月历格子列表（按实际跨周数生成 35 或 42 格）。
   * @param {string} monthKey YYYY-MM
   * @returns {Array<{dateKey: string, dayNum: number, isOutside: boolean}>}
   */
  function buildCalendarCells(monthKey) {
    const parts = (monthKey || getTodayDateKey().slice(0, 7)).split("-");
    const year = Number(parts[0]) || 2026;
    const month = Number(parts[1]) || 1;
    const firstDay = new Date(year, month - 1, 1);
    const daysInMonth = new Date(year, month, 0).getDate();
    const leading = (firstDay.getDay() + 6) % 7;
    const totalCells = Math.ceil((leading + daysInMonth) / 7) * 7;
    const startDate = new Date(year, month - 1, 1 - leading);
    const cells = [];
    for (let i = 0; i < totalCells; i += 1) {
      const cur = new Date(startDate.getFullYear(), startDate.getMonth(), startDate.getDate() + i);
      const curMonthKey = cur.getFullYear() + "-" + pad2(cur.getMonth() + 1);
      cells.push({
        dateKey: curMonthKey + "-" + pad2(cur.getDate()),
        dayNum: cur.getDate(),
        isOutside: curMonthKey !== monthKey
      });
    }
    return cells;
  }

  function getAvailableBotsList(settings) {
    if (settings && Array.isArray(settings.bots)) {
      return settings.bots;
    }
    return [];
  }

  function isBotOnlineInState(bot) {
    if (!bot) {
      return false;
    }
    if (window.HaroUiHelpers.isLocalOnlyBot(bot)) {
      return false;
    }
    const flags = (currentState && currentState.bot_online_flags) || {};
    if (typeof flags[bot.id] === "boolean") {
      return flags[bot.id];
    }
    return Boolean(bot.enabled);
  }

  function resolveDefaultChatBotId(settings) {
    const bots = getAvailableBotsList(settings);
    const primary =
      bots.find(function (b) { return b && b.channel === "wecom" && b.enabled; }) ||
      bots.find(function (b) { return b && b.channel === "wecom"; }) ||
      bots.find(function (b) { return b && b.enabled; }) ||
      bots[0];
    return primary ? primary.id : "all";
  }

  function getActiveChatBot(settings) {
    const bots = getAvailableBotsList(settings);
    if (!messagesFilter.botId || messagesFilter.botId === "all") {
      return null;
    }
    return bots.find(function (b) {
      return b.id === messagesFilter.botId;
    }) || null;
  }

  function findActiveChatSession() {
    const sk = messagesFilter.sessionKey;
    if (!sk || sk === "all") {
      return null;
    }
    const found = (chatSessionsState.items || []).find(function (s) {
      return s.session_key === sk;
    });
    if (found) {
      return found;
    }
    return (sessionsPagination.items || []).find(function (s) {
      return s.session_key === sk;
    }) || null;
  }

  function formatShortDateBadge(dateKey) {
    if (!dateKey) {
      return "日历";
    }
    const parts = dateKey.split("-");
    if (parts.length !== 3) {
      return dateKey;
    }
    return Number(parts[1]) + "月" + Number(parts[2]) + "日";
  }

  function closeChatPopovers() {
    const calPop = el("chat-calendar-popover");
    const calBtn = el("btn-chat-calendar-toggle");
    if (calPop) {
      calPop.classList.add("hidden");
    }
    if (calBtn) {
      calBtn.setAttribute("aria-expanded", "false");
    }
    chatCalendarPopoverOpen = false;

    const setPop = el("chat-settings-popover");
    const setBtn = el("btn-chat-session-settings");
    if (setPop) {
      setPop.classList.add("hidden");
    }
    if (setBtn) {
      setBtn.setAttribute("aria-expanded", "false");
    }
    chatSettingsPopoverOpen = false;
  }

  function toggleChatCalendarPopover(forceState) {
    const next = typeof forceState === "boolean" ? forceState : !chatCalendarPopoverOpen;
    closeFloatingMenu();
    if (next && chatSettingsPopoverOpen) {
      closeChatPopovers();
    }
    chatCalendarPopoverOpen = next;
    const pop = el("chat-calendar-popover");
    const btn = el("btn-chat-calendar-toggle");
    if (pop) {
      pop.classList.toggle("hidden", !next);
    }
    if (btn) {
      btn.setAttribute("aria-expanded", next ? "true" : "false");
    }
    if (next) {
      const targetMonth = (messagesCalendar.selectedDate && messagesCalendar.selectedDate.slice(0, 7))
        || messagesCalendar.month
        || getTodayDateKey().slice(0, 7);
      loadMessagesCalendar({ month: targetMonth, preserveSelected: true, loadStreamAfter: false, animateSwap: false });
    }
  }

  function toggleChatSettingsPopover(forceState) {
    const activeSess = findActiveChatSession();
    if (!activeSess) {
      closeChatPopovers();
      return;
    }
    const next = typeof forceState === "boolean" ? forceState : !chatSettingsPopoverOpen;
    closeFloatingMenu();
    if (next && chatCalendarPopoverOpen) {
      closeChatPopovers();
    }
    chatSettingsPopoverOpen = next;
    const pop = el("chat-settings-popover");
    const btn = el("btn-chat-session-settings");
    if (pop) {
      pop.classList.toggle("hidden", !next);
    }
    if (btn) {
      btn.setAttribute("aria-expanded", next ? "true" : "false");
    }
    if (next) {
      renderChatSettingsPopover(activeSess);
    }
  }

  function renderChatSettingsPopover(sess) {
    if (!sess) {
      return;
    }
    const titleEl = el("chat-setting-title");
    const metaEl = el("chat-setting-meta");
    const permEl = el("chat-setting-perm-label");
    const modeSel = el("chat-setting-reply-mode");
    const aliasBtn = el("btn-chat-setting-alias");

    if (titleEl) {
      titleEl.textContent = resolveSessionDisplay(sess);
    }
    if (metaEl) {
      const typeLabel = sess.chat_type === "group" ? "群聊" : "私聊";
      const tailInfo = isOpaqueId(sess.chat_id, sess.chat_id) ? (" · 尾号 " + tailTag(sess.chat_id)) : "";
      metaEl.textContent = typeLabel + tailInfo + (sess.is_virtual ? " · 尚未有历史对话" : "");
    }
    if (permEl) {
      permEl.textContent = sess.effective_permission_group_name || sess.trust_tier_label || trustTierZh(sess.trust_tier);
    }
    if (modeSel) {
      const isLocalDesktop = Boolean(window.HaroUiHelpers && window.HaroUiHelpers.isDesktopLocalSession(sess));
      modeSel.replaceChildren();
      window.HaroGroupChat.modes(sess.chat_type === "group").forEach(function (row) {
        const option = document.createElement("option"); option.value = row[0]; option.textContent = row[1]; modeSel.appendChild(option);
      });
      modeSel.value = isLocalDesktop ? "auto" : (sess.chat_type === "group" && sess.reply_mode === "silent" ? "mention_only" : (sess.reply_mode || (sess.chat_type === "group" ? "mention_only" : "auto")));
      modeSel.disabled = Boolean(sess.is_virtual) || isLocalDesktop;
      modeSel.title = isLocalDesktop
        ? "应用内本地直聊窗口固定为主人自动回复"
        : (sess.is_virtual
          ? "首次产生对话后可调整回复方式"
          : (sess.has_channel_reply_override ? "将同步更新当前渠道下该窗口的回复方式" : ""));
    }
    if (aliasBtn) {
      aliasBtn.disabled = false;
    }
    renderGroupChatControls(sess);
  }

  function groupQuery(sess) {
    const q = { session_key: sess.session_key };
    if (messagesFilter.botId && messagesFilter.botId !== "all") q.bot_id = messagesFilter.botId;
    return q;
  }

  function renderGroupChatControls(sess) {
    const group = sess.chat_type === "group";
    el("group-chat-settings").classList.toggle("hidden", !group);
    el("group-chat-muted").checked = sess.reply_mode === "silent";
    el("group-chat-muted").disabled = Boolean(sess.is_virtual);
    if (!group || sess.is_virtual) { groupConfigScope = ""; groupConfigLoaded = null; return; }
    const q = groupQuery(sess);
    const scope = JSON.stringify(q);
    if (scope === groupConfigScope) return;
    groupConfigScope = scope;
    groupConfigLoaded = null;
    el("btn-save-group-chat").disabled = true;
    apiGet("/api/sessions/group-config?" + new URLSearchParams(q).toString()).then(function (res) {
      if (groupConfigScope !== scope) return;
      if (res.status_code !== 0) throw new Error(res.status_msg);
      const data = res.data || res;
      const cfg = window.HaroGroupChat.config(data.config);
      groupConfigLoaded = { bot_id: data.bot_id, config: cfg };
      el("group-chat-role").value = cfg.role;
      el("group-chat-debounce").value = cfg.debounce_sec;
      el("group-chat-cooldown").value = cfg.cooldown_sec;
      el("group-chat-hourly").value = cfg.hourly_limit;
      el("group-chat-context").value = cfg.context_limit;
      el("group-chat-model").value = cfg.gatekeeper_model || "";
      el("group-chat-model").placeholder = "默认：" + data.default_gatekeeper_model;
      el("group-chat-gate-note").textContent = data.gatekeeper_note || "";
      el("btn-save-group-chat").disabled = false;
    }).catch(function (error) {
      if (groupConfigScope !== scope) return;
      groupConfigScope = "";
      showToast("群聊参数读取失败：" + error.message);
    });
  }

  function setChatInlineSearchOpen(open, opts) {
    const options = opts || {};
    chatInlineSearchOpen = Boolean(open);
    const bar = el("chat-inline-search-bar");
    const btn = el("btn-chat-toggle-search");
    const inp = el("messages-search-input");
    if (bar) {
      bar.classList.toggle("hidden", !chatInlineSearchOpen);
    }
    if (btn) {
      btn.setAttribute("aria-expanded", chatInlineSearchOpen ? "true" : "false");
      btn.classList.toggle("chat-icon-btn--active", chatInlineSearchOpen || Boolean((messagesFilter.query || "").trim()));
    }
    if (chatInlineSearchOpen && inp) {
      if (typeof options.initialQuery === "string") {
        inp.value = options.initialQuery;
        messagesFilter.query = options.initialQuery;
      }
      window.requestAnimationFrame(function () {
        inp.focus();
      });
    } else if (!chatInlineSearchOpen && options.clearQuery) {
      clearMessagesSearchTimer();
      messagesFilter.query = "";
      messagesPagination.lastSearchReturnQuery = "";
      if (inp) {
        inp.value = "";
      }
      refreshMessagesCalendarAndStream(true, { autoPickDate: false });
    }
  }

  /**
   * 同步「聊天」左栏顶部的机器人切换按钮，与机器人列表实时对齐。
   * @param {Object=} settings
   */
  function renderChatBotSwitcher(settings) {
    const bots = getAvailableBotsList(settings);
    configuredBotsCount = bots.length;

    const prevBot = messagesFilter.botId;
    const isValidPrev = (prevBot === "all" && bots.length > 1) || bots.some(function (b) {
      return b.id === prevBot;
    });
    if (!isValidPrev) {
      messagesFilter.botId = resolveDefaultChatBotId(settings);
    }

    const activeBot = getActiveChatBot(settings);
    const dotEl = el("chat-bot-status-dot");
    const nameEl = el("chat-bot-switcher-name");
    const subEl = el("chat-bot-switcher-sub");
    const idxEl = el("chat-sidebar-bot-index");
    const headingEl = el("chat-sessions-heading");

    if (bots.length === 0) {
      if (dotEl) {
        dotEl.className = "chat-bot-dot";
      }
      if (nameEl) {
        nameEl.textContent = "暂无机器人";
      }
      if (subEl) {
        subEl.textContent = "· 点击创建";
      }
      if (headingEl) {
        headingEl.textContent = "尚未创建机器人";
      }
      if (idxEl) {
        idxEl.textContent = "0 / 0";
      }
    } else if (activeBot) {
      const localOnly = window.HaroUiHelpers.isLocalOnlyBot(activeBot);
      const online = isBotOnlineInState(activeBot);
      if (dotEl) {
        dotEl.className = "chat-bot-dot" + ((online || localOnly) ? " chat-bot-dot--online" : "");
      }
      if (nameEl) {
        nameEl.textContent = (activeBot.name || "").trim() || "数字员工";
      }
      if (subEl) {
        subEl.textContent = online ? "· 在线" : (localOnly ? "· 本地就绪" : "· 离线");
      }
      if (headingEl) {
        headingEl.textContent = "该机器人名下会话";
      }
      if (idxEl) {
        const pos = bots.findIndex(function (b) { return b.id === activeBot.id; });
        idxEl.textContent = String((pos >= 0 ? pos : 0) + 1) + " / " + String(bots.length);
      }
    } else {
      const anyReady = bots.some(function (b) {
        return isBotOnlineInState(b) || window.HaroUiHelpers.isLocalOnlyBot(b);
      });
      if (dotEl) {
        dotEl.className = "chat-bot-dot" + (anyReady ? " chat-bot-dot--online" : "");
      }
      if (nameEl) {
        nameEl.textContent = "全部机器人";
      }
      if (subEl) {
        subEl.textContent = "· 汇总";
      }
      if (headingEl) {
        headingEl.textContent = "全部真实会话";
      }
      if (idxEl) {
        idxEl.textContent = "全部 " + String(bots.length);
      }
    }
  }

  function openChatBotSwitcherMenu() {
    const trigger = el("btn-chat-bot-switcher");
    const bots = getAvailableBotsList(currentState && currentState.settings);
    if (bots.length === 0) {
      openFloatingMenu(trigger, {
        minWidth: 252,
        maxWidth: 320,
        showCheckColumn: false,
        items: [
          {
            label: "+ 创建第一个机器人",
            sub: "默认不接外部渠道，建好即可直接对话",
            onSelect: function () {
              openFirstBotOnboardingModal();
            }
          }
        ]
      });
      return;
    }
    const items = bots.map(function (bot) {
      const localOnly = window.HaroUiHelpers.isLocalOnlyBot(bot);
      const online = isBotOnlineInState(bot);
      return {
        label: (bot.name || "").trim() || "数字员工",
        sub: online
          ? "渠道在线 · 支持应用内直聊与外部消息"
          : (localOnly ? "本地就绪（未接外部渠道）· 可直接应用内对话" : "外部渠道未连接 · 仍可应用内直聊"),
        available: online || localOnly,
        selected: messagesFilter.botId === bot.id,
        onSelect: function () {
          switchChatBotScope(bot.id);
        }
      };
    });
    if (bots.length > 1) {
      items.push({ divider: true });
      items.push({
        label: "全部机器人（汇总）",
        sub: "跨机器人合并查看全部真实对话流水",
        selected: messagesFilter.botId === "all",
        onSelect: function () {
          switchChatBotScope("all");
        }
      });
    }
    openFloatingMenu(trigger, {
      minWidth: 252,
      maxWidth: 320,
      showCheckColumn: true,
      items: items
    });
  }

  function switchChatBotScope(nextBotId) {
    if (messagesFilter.botId === nextBotId && chatSessionsState.loadedOnce) {
      return;
    }
    closeChatPopovers();
    clearMessagesSearchTimer();
    messagesFilter.botId = nextBotId;
    messagesFilter.sessionKey = "all";
    messagesFilter.query = "";
    messagesCalendar.selectedDate = "";
    messagesPagination.lastSearchReturnQuery = "";
    messagesPagination.hasUnseenLiveToday = false;
    const searchInp = el("messages-search-input");
    if (searchInp) {
      searchInp.value = "";
    }
    setChatInlineSearchOpen(false);
    renderChatBotSwitcher(currentState && currentState.settings);
    loadChatSessionsForActiveBot({ preserveSelection: false }).then(function (r) {
      if (r && r.aborted) {
        return;
      }
      return refreshMessagesCalendarAndStream(true, { autoPickDate: false });
    });
  }

  function loadChatSessionsForActiveBot(opts) {
    const options = opts || {};
    const botId = messagesFilter.botId || resolveDefaultChatBotId(currentState && currentState.settings);
    messagesFilter.botId = botId;
    chatSessionsFetchSeq += 1;
    const reqSeq = chatSessionsFetchSeq;
    chatSessionsState.loading = true;
    chatSessionsState.botId = botId;

    const params = [
      "limit=100",
      "offset=0",
      "exclude_simulator=true"
    ];
    if (botId && botId !== "all") {
      params.push("bot_id=" + encodeURIComponent(botId));
      params.push("include_virtual_owner=true");
    }

    return apiGet("/api/sessions?" + params.join("&"))
      .then(function (res) {
        if (reqSeq !== chatSessionsFetchSeq || botId !== (messagesFilter.botId || "all")) {
          return { aborted: true };
        }
        chatSessionsState.loading = false;
        chatSessionsState.loadedOnce = true;
        if (!res || res.status_code !== 0 || !res.data) {
          renderChatSessionsList();
          updateChatHeaderAndFooter();
          return { aborted: false };
        }
        const incoming = Array.isArray(res.data.items) ? res.data.items : [];
        chatSessionsState.items = incoming;
        chatSessionsState.total = typeof res.data.total === "number" ? res.data.total : incoming.length;
        chatSessionsState.hasMore = Boolean(res.data.has_more);

        const prevKey = messagesFilter.sessionKey;
        const stillExists = prevKey !== "all" && incoming.some(function (s) {
          return s.session_key === prevKey;
        });

        if (options.preserveSelection && (stillExists || (prevKey === "all" && botId === "all"))) {
          // 保留用户当前选中的会话
        } else if (stillExists) {
          messagesFilter.sessionKey = prevKey;
        } else if (botId === "all") {
          messagesFilter.sessionKey = "all";
        } else if (incoming.length > 0) {
          messagesFilter.sessionKey = incoming[0].session_key;
        } else {
          messagesFilter.sessionKey = "all";
        }

        renderChatSessionsList();
        updateChatHeaderAndFooter();
        return { aborted: false };
      })
      .catch(function () {
        if (reqSeq === chatSessionsFetchSeq && botId === (messagesFilter.botId || "all")) {
          chatSessionsState.loading = false;
          renderChatSessionsList();
          updateChatHeaderAndFooter();
          return { aborted: false };
        }
        return { aborted: true };
      });
  }

  function loadMoreChatSessions() {
    if (chatSessionsState.loading || !chatSessionsState.hasMore) {
      return Promise.resolve();
    }
    const reqSeq = chatSessionsFetchSeq;
    const botId = messagesFilter.botId || "all";
    chatSessionsState.loading = true;
    const offset = chatSessionsState.items.length;
    const params = [
      "limit=100",
      "offset=" + offset,
      "exclude_simulator=true"
    ];
    if (botId !== "all") {
      params.push("bot_id=" + encodeURIComponent(botId));
      params.push("include_virtual_owner=true");
    }
    return apiGet("/api/sessions?" + params.join("&"))
      .then(function (res) {
        if (reqSeq !== chatSessionsFetchSeq || botId !== (messagesFilter.botId || "all")) {
          return;
        }
        if (!res || res.status_code !== 0 || !res.data) {
          return;
        }
        const incoming = Array.isArray(res.data.items) ? res.data.items : [];
        const seen = {};
        chatSessionsState.items.forEach(function (s) {
          seen[s.session_key] = true;
        });
        incoming.forEach(function (s) {
          if (!seen[s.session_key]) {
            seen[s.session_key] = true;
            chatSessionsState.items.push(s);
          }
        });
        chatSessionsState.total = typeof res.data.total === "number" ? res.data.total : chatSessionsState.items.length;
        chatSessionsState.hasMore = Boolean(res.data.has_more);
      })
      .catch(function () {
        if (reqSeq === chatSessionsFetchSeq && botId === (messagesFilter.botId || "all")) {
          showToast("加载更多会话失败，请稍后重试");
        }
      })
      .finally(function () {
        if (reqSeq === chatSessionsFetchSeq && botId === (messagesFilter.botId || "all")) {
          chatSessionsState.loading = false;
          renderChatSessionsList();
        }
      });
  }

  function renderChatSessionsList() {
    const listEl = el("chat-sessions-list");
    if (!listEl) {
      return;
    }
    const helpers = window.HaroUiHelpers;
    const rawItems = chatSessionsState.items || [];

    const allClean = helpers.filterAndSortChatSessions(rawItems, {
      type: "all",
      query: "",
      resolveName: resolveSessionDisplay
    });
    const dmCount = allClean.filter(function (s) { return s.chat_type === "dm"; }).length;
    const groupCount = allClean.filter(function (s) { return s.chat_type === "group"; }).length;

    const allCntEl = el("chat-type-all-count");
    const dmCntEl = el("chat-type-dm-count");
    const grpCntEl = el("chat-type-group-count");
    if (allCntEl) {
      allCntEl.textContent = String(allClean.length);
    }
    if (dmCntEl) {
      dmCntEl.textContent = String(dmCount);
    }
    if (grpCntEl) {
      grpCntEl.textContent = String(groupCount);
    }

    document.querySelectorAll("#chat-session-type-tabs .chat-type-tab").forEach(function (btn) {
      const active = btn.getAttribute("data-session-type") === chatSessionFilter.type;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-selected", active ? "true" : "false");
    });

    const filtered = helpers.filterAndSortChatSessions(rawItems, {
      type: chatSessionFilter.type,
      query: chatSessionFilter.query,
      resolveName: resolveSessionDisplay
    });

    const countEl = el("chat-sessions-count");
    if (countEl) {
      countEl.textContent = filtered.length + " 个";
    }

    const shortcutBtn = el("btn-chat-search-fulltext-shortcut");
    const shortcutLabel = el("chat-fulltext-shortcut-label");
    const cleanQ = (chatSessionFilter.query || "").trim();
    if (shortcutBtn && shortcutLabel) {
      shortcutBtn.classList.toggle("hidden", !cleanQ);
      if (cleanQ) {
        shortcutLabel.textContent = "在历史消息中全文搜索「" + cleanQ + "」";
      }
    }

    const moreRow = el("chat-sessions-load-more-row");
    const moreBtn = el("btn-sessions-load-more");
    if (moreRow && moreBtn) {
      const showMore = Boolean(chatSessionsState.hasMore && !cleanQ);
      moreRow.classList.toggle("hidden", !showMore);
      moreBtn.disabled = chatSessionsState.loading;
      moreBtn.textContent = chatSessionsState.loading ? "加载中..." : "加载更多会话";
    }

    clearNode(listEl);

    const hasAnyBots = getAvailableBotsList(currentState && currentState.settings).length > 0;
    if (!hasAnyBots) {
      listEl.appendChild(createEmptyState("messages", "尚未创建机器人"));
      return;
    }

    // 「全部机器人」汇总视角下提供首行「全部窗口汇总」入口
    if (messagesFilter.botId === "all" && !cleanQ && chatSessionFilter.type === "all") {
      const allBtn = document.createElement("button");
      allBtn.type = "button";
      allBtn.className = "chat-session-item" + (messagesFilter.sessionKey === "all" ? " chat-session-item--active" : "");
      allBtn.setAttribute("role", "option");
      allBtn.setAttribute("aria-selected", messagesFilter.sessionKey === "all" ? "true" : "false");

      const avatar = document.createElement("span");
      avatar.className = "chat-session-avatar chat-session-avatar--all";
      avatar.appendChild(createSvgIcon("messages"));

      const body = document.createElement("span");
      body.className = "chat-session-body";
      const top = document.createElement("span");
      top.className = "chat-session-top";
      const nameWrap = document.createElement("span");
      nameWrap.className = "chat-session-name-wrap";
      const name = document.createElement("span");
      name.className = "chat-session-name";
      name.textContent = "全部窗口汇总";
      nameWrap.appendChild(name);
      top.appendChild(nameWrap);
      const preview = document.createElement("span");
      preview.className = "chat-session-preview";
      preview.textContent = "按时间合并浏览所有真实会话消息";
      body.appendChild(top);
      body.appendChild(preview);

      allBtn.appendChild(avatar);
      allBtn.appendChild(body);
      allBtn.addEventListener("click", function () {
        selectChatSession("all");
      });
      listEl.appendChild(allBtn);
    }

    if (filtered.length === 0) {
      const emptyMsg = chatSessionsState.loading
        ? "正在加载会话列表..."
        : (cleanQ
          ? "未找到匹配的联系人或群聊"
          : (messagesFilter.botId === "all" ? "暂无真实会话记录" : "当前机器人暂无真实会话记录"));
      listEl.appendChild(createEmptyState("messages", emptyMsg));
      return;
    }

    const nowMs = Date.now();
    filtered.forEach(function (sess) {
      const isSelected = messagesFilter.sessionKey === sess.session_key;
      const isOwner = typeof sess.is_owner_dm === "boolean"
        ? sess.is_owner_dm
        : (sess.chat_type === "dm" && sess.trust_tier === "owner");
      const isGroup = sess.chat_type === "group";

      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "chat-session-item" + (isSelected ? " chat-session-item--active" : "");
      btn.setAttribute("role", "option");
      btn.setAttribute("aria-selected", isSelected ? "true" : "false");
      btn.setAttribute("data-session-key", sess.session_key);

      const avatar = document.createElement("span");
      avatar.className = "chat-session-avatar" + (isOwner ? " chat-session-avatar--owner" : "");
      avatar.appendChild(createSvgIcon(isGroup ? "users" : "user"));

      const body = document.createElement("span");
      body.className = "chat-session-body";

      const top = document.createElement("span");
      top.className = "chat-session-top";

      const nameWrap = document.createElement("span");
      nameWrap.className = "chat-session-name-wrap";

      const nameEl = document.createElement("span");
      nameEl.className = "chat-session-name";
      nameEl.textContent = resolveSessionDisplay(sess);
      nameWrap.appendChild(nameEl);

      const chLabel = helpers.formatChannelShortLabel(sess.channel, sess.session_key);
      const isTgSess = chLabel === "Telegram";
      const isLocalSess = chLabel === "本地";
      const chBadge = document.createElement("span");
      chBadge.className = "chat-channel-badge"
        + (isTgSess ? " chat-channel-badge--tg" : (isLocalSess ? " chat-channel-badge--local" : ""));
      chBadge.textContent = isTgSess ? "TG" : chLabel;
      chBadge.title = isLocalSess
        ? "应用内本地直聊窗口"
        : (isTgSess ? "来源渠道：Telegram" : ("来源渠道：" + chLabel));
      nameWrap.appendChild(chBadge);

      const tagEl = document.createElement("span");
      tagEl.className = "chat-session-tag" + (isOwner ? " chat-session-tag--owner" : "");
      if (isOwner) {
        tagEl.textContent = "主人";
      } else if (isGroup) {
        tagEl.textContent = sess.reply_mode === "mention_only" ? "仅 @" : "群聊";
      } else if (sess.effective_permission_group_name) {
        tagEl.textContent = sess.effective_permission_group_name.length > 5
          ? sess.effective_permission_group_name.slice(0, 5)
          : sess.effective_permission_group_name;
      } else {
        tagEl.textContent = sess.trust_tier === "internal" ? "内部" : "外部";
      }
      nameWrap.appendChild(tagEl);

      const timeEl = document.createElement("span");
      timeEl.className = "chat-session-time";
      const lastTs = Math.max(Number(sess.last_message_at || 0), Number(sess.updated_at || 0));
      timeEl.textContent = helpers.formatCompactSessionTime(lastTs, nowMs);

      top.appendChild(nameWrap);
      if (timeEl.textContent) {
        top.appendChild(timeEl);
      }

      const previewEl = document.createElement("span");
      previewEl.className = "chat-session-preview";
      const previewText = (sess.last_message_preview || "").trim();
      if (previewText) {
        previewEl.textContent = (isGroup && sess.last_message_sender)
          ? (sess.last_message_sender + ": " + previewText)
          : previewText;
      } else {
        previewEl.textContent = sess.is_virtual ? "暂无历史消息" : (replyModeZh(sess.reply_mode) + " · 暂无摘要");
      }

      body.appendChild(top);
      body.appendChild(previewEl);

      btn.appendChild(avatar);
      btn.appendChild(body);
      btn.addEventListener("click", function () {
        selectChatSession(sess.session_key);
      });
      listEl.appendChild(btn);
    });
  }

  function selectChatSession(sessionKey) {
    const nextKey = sessionKey || "all";
    if (messagesFilter.sessionKey === nextKey && messagesPagination.items.length > 0 && !messagesCalendar.selectedDate) {
      return;
    }
    closeChatPopovers();
    clearMessagesSearchTimer();
    messagesFilter.sessionKey = nextKey;
    messagesCalendar.selectedDate = "";
    messagesPagination.lastSearchReturnQuery = "";
    messagesPagination.hasUnseenLiveToday = false;
    renderChatSessionsList();
    updateChatHeaderAndFooter();
    refreshMessagesCalendarAndStream(true, { autoPickDate: false });
  }

  function getActiveChatScopeKey() {
    const activeBot = getActiveChatBot(currentState && currentState.settings);
    const sess = findActiveChatSession();
    if (!activeBot || !sess || !sess.session_key) {
      return "";
    }
    return activeBot.id + "::" + sess.session_key;
  }

  function autoResizeChatComposer(textarea) {
    if (!textarea) {
      return;
    }
    textarea.style.height = "auto";
    const nextH = Math.min(Math.max(textarea.scrollHeight, 24), 132);
    textarea.style.height = nextH + "px";
  }

  function renderChatThinkingIndicator() {
    const bar = el("chat-thinking-bar");
    const textEl = el("chat-thinking-text");
    if (!bar || !textEl) {
      return;
    }
    if (chatThinkingTimer) {
      clearTimeout(chatThinkingTimer);
      chatThinkingTimer = null;
    }
    const scopeKey = getActiveChatScopeKey();
    const entry = scopeKey ? chatThinkingMap[scopeKey] : null;
    const elapsed = entry ? (Date.now() - entry.updatedAt) : Infinity;
    const isFresh = Boolean(entry && entry.active && elapsed < 150000);
    if (!isFresh && entry && entry.active) {
      delete chatThinkingMap[scopeKey];
    }
    bar.classList.toggle("hidden", !isFresh);
    if (isFresh) {
      textEl.textContent = entry.text || "正在思考...";
      const remainingMs = Math.max(100, 150000 - elapsed + 50);
      chatThinkingTimer = setTimeout(function () {
        chatThinkingTimer = null;
        renderChatThinkingIndicator();
      }, remainingMs);
    }
  }

  function handleChatProgressEvent(payload) {
    if (!payload || !payload.session_key) {
      return;
    }
    const bid = String(payload.bot_id || "").trim() || resolveDefaultChatBotId(currentState && currentState.settings);
    const key = bid + "::" + String(payload.session_key).trim();
    const now = Date.now();
    if (payload.status === "thinking") {
      chatThinkingMap[key] = {
        active: true,
        text: String(payload.text || "正在思考..."),
        updatedAt: now
      };
    } else {
      delete chatThinkingMap[key];
      chatThinkingClearedAt[key] = now;
    }
    if (activeTab === "messages" && getActiveChatScopeKey() === key) {
      renderChatThinkingIndicator();
      if (payload.status === "thinking") {
        scrollMessagesToBottom(true);
      }
    }
  }

  function updateChatComposerState() {
    const inputEl = el("chat-composer-input");
    const sendBtn = el("btn-chat-send");
    const sendLbl = el("btn-chat-send-label");
    const statusEl = el("chat-composer-status");
    const activeBot = getActiveChatBot(currentState && currentState.settings);
    const sess = findActiveChatSession();
    const canChat = Boolean(activeBot && sess && sess.can_desktop_chat);
    const killed = Boolean(currentState && currentState.kill_switch);
    const hasText = Boolean(inputEl && inputEl.value.trim().length > 0);
    if (inputEl) {
      inputEl.disabled = !canChat || killed;
      if (canChat && activeBot) {
        const botName = (activeBot.name || "").trim() || "机器人";
        inputEl.placeholder = killed
          ? "已开启全局急停，关闭后即可继续发送消息"
          : ("发消息给「" + botName + "」…（Enter 发送，Shift+Enter 换行）");
      }
    }
    if (sendBtn) {
      sendBtn.disabled = !canChat || killed || chatSending || !hasText;
    }
    if (sendLbl) {
      sendLbl.textContent = chatSending ? "发送中..." : "发送";
    }
    if (statusEl) {
      if (killed) {
        statusEl.textContent = "全局急停中";
        statusEl.classList.remove("hidden");
      } else if (chatSending) {
        statusEl.textContent = "正在送达...";
        statusEl.classList.remove("hidden");
      } else {
        statusEl.textContent = "";
        statusEl.classList.add("hidden");
      }
    }
    renderChatThinkingIndicator();
  }

  function syncChatComposerDraftForActiveSession() {
    const inputEl = el("chat-composer-input");
    if (!inputEl) {
      return;
    }
    const scopeKey = getActiveChatScopeKey();
    const nextDraft = scopeKey ? (chatDraftByKey[scopeKey] || "") : "";
    if (inputEl.value !== nextDraft) {
      inputEl.value = nextDraft;
    }
    autoResizeChatComposer(inputEl);
    updateChatComposerState();
  }

  function sendDesktopChatMessage() {
    if (chatSending) {
      return;
    }
    const inputEl = el("chat-composer-input");
    const activeBot = getActiveChatBot(currentState && currentState.settings);
    const sess = findActiveChatSession();
    if (!inputEl || !activeBot || !sess || !sess.can_desktop_chat) {
      return;
    }
    if (currentState && currentState.kill_switch) {
      showToast("当前已开启全局急停，关闭急停后即可发送消息");
      return;
    }
    const rawText = inputEl.value;
    const text = rawText.trim();
    if (!text) {
      updateChatComposerState();
      return;
    }

    const scopeKey = activeBot.id + "::" + sess.session_key;
    const prevDraft = rawText;
    const clientMsgUid = "desktop-" + Date.now() + "-" + Math.random().toString(36).slice(2, 10);

    // 若当前停留在历史日期或全文搜索模式，先回到连续最新视图以便立即看到发送气泡和实时回复
    const needResetToLatest = Boolean(
      messagesCalendar.selectedDate
      || messagesPagination.mode === "search"
      || (messagesFilter.query || "").trim()
    );
    if (needResetToLatest) {
      messagesCalendar.selectedDate = "";
      messagesFilter.query = "";
      messagesPagination.mode = "continuous";
      messagesPagination.hasMoreNewer = false;
      const searchInp = el("messages-search-input");
      if (searchInp) {
        searchInp.value = "";
      }
      setChatInlineSearchOpen(false);
    }

    chatSending = true;
    inputEl.value = "";
    chatDraftByKey[scopeKey] = "";
    autoResizeChatComposer(inputEl);
    updateChatComposerState();

    const targetBotId = activeBot.id;
    const targetSessionKey = sess.session_key;
    const sendStartedAt = Date.now();
    const requestPayload = {
      bot_id: targetBotId,
      session_key: targetSessionKey,
      content: text,
      client_msg_uid: clientMsgUid
    };

    ensureLocalAccessToken(false, true)
      .then(function (token) {
        if (!token && !isTauriDesktopRuntime()) {
          throw new Error("应用内直聊仅限在 Haro 桌面应用窗口中使用");
        }
        const usedToken = token || "";
        return apiPost("/api/chat/send", requestPayload).then(function (res) {
          if (res && res.status_code === 401 && isTauriDesktopRuntime()) {
            return ensureLocalAccessToken(true, true).then(function (refreshed) {
              if (!refreshed || refreshed === usedToken) {
                return res;
              }
              return apiPost("/api/chat/send", requestPayload);
            });
          }
          return res;
        });
      })
      .then(function (res) {
        if (!res || res.status_code !== 0) {
          throw new Error((res && res.status_msg) || "发送消息失败");
        }
        // 仅在真正排入本轮调度且尚未收到更快抵达的 idle/回复事件时补亮思考态，防止竞态卡死
        if (
          res.data
          && res.data.status === "scheduled"
          && (chatThinkingClearedAt[scopeKey] || 0) < sendStartedAt
        ) {
          chatThinkingMap[scopeKey] = {
            active: true,
            text: "正在思考...",
            updatedAt: Date.now()
          };
        }
        const sentMsg = res.data && res.data.message;
        if (needResetToLatest) {
          return loadMessagesWindow({ direction: "replace", scrollToBottom: true }).then(function () {
            if (sentMsg) {
              syncChatSessionListFromLiveMessage(sentMsg);
            }
          });
        }
        if (sentMsg) {
          handleLiveMessageCreated(sentMsg);
          scrollMessagesToBottom(true);
        }
        return null;
      })
      .catch(function (err) {
        // 发送失败回填原草稿，绝不丢失用户已输入的文字
        if (!chatDraftByKey[scopeKey]) {
          chatDraftByKey[scopeKey] = prevDraft;
        }
        if (getActiveChatScopeKey() === scopeKey && inputEl && !inputEl.value.trim()) {
          inputEl.value = prevDraft;
          autoResizeChatComposer(inputEl);
          inputEl.focus();
        }
        delete chatThinkingMap[scopeKey];
        showToast("发送失败：" + ((err && err.message) ? err.message : "请稍后重试"));
      })
      .finally(function () {
        chatSending = false;
        updateChatComposerState();
      });
  }

  function updateChatHeaderAndFooter() {
    const availableBots = getAvailableBotsList(currentState && currentState.settings);
    const activeBot = getActiveChatBot(currentState && currentState.settings);
    const botLabel = activeBot ? ((activeBot.name || "").trim() || "数字员工") : "全部机器人";
    const sess = findActiveChatSession();
    el("kook-history-controls").classList.toggle("hidden", !window.HaroGroupChat.canPullHistory(sess));
    el("btn-kook-pull-history").textContent = sess && historyCursors[historyKey(sess)] ? "继续拉取历史 / Next page" : "拉取历史";

    const titleEl = el("chat-active-title");
    const subEl = el("chat-active-subtitle");
    const settingsBtn = el("btn-chat-session-settings");
    const calWrap = el("chat-cal-trigger-wrap");
    const calLbl = el("chat-calendar-btn-label");
    const calClear = el("chat-cal-clear-btn") || el("btn-chat-calendar-clear");
    const ownerFoot = el("chat-footer-owner");
    const ownerHint = el("chat-footer-owner-hint");
    const readonlyFoot = el("chat-footer-readonly");
    const readonlyText = el("chat-footer-readonly-text");
    const gotoOwnerBtn = el("btn-chat-goto-owner");
    const ownerChatSession = activeBot
      ? window.HaroUiHelpers.findOwnerDesktopChatSession(chatSessionsState.items)
      : null;

    if (availableBots.length === 0) {
      if (titleEl) {
        titleEl.textContent = "欢迎使用 Haro";
      }
      if (subEl) {
        subEl.textContent = "创建你的第一个本地机器人，马上就能在应用内直接聊天";
      }
      if (settingsBtn) {
        settingsBtn.classList.add("hidden");
      }
      if (ownerFoot) {
        ownerFoot.classList.add("hidden");
      }
      if (readonlyFoot) {
        readonlyFoot.classList.add("hidden");
      }
      if (gotoOwnerBtn) {
        gotoOwnerBtn.classList.add("hidden");
      }
      return;
    }

    if (sess) {
      const displayName = resolveSessionDisplay(sess);
      const channelLabel = window.HaroUiHelpers.formatChannelShortLabel(sess.channel, sess.session_key);
      const isLocalSess = window.HaroUiHelpers.isDesktopLocalSession(sess);
      const typeLabel = sess.chat_type === "group" ? "群聊" : "私聊";
      const modeLabel = sess.chat_type === "group" && sess.reply_mode === "auto" ? "智能插话" : (sess.reply_mode_label || replyModeZh(sess.reply_mode));
      const permLabel = sess.effective_permission_group_name || sess.trust_tier_label || trustTierZh(sess.trust_tier);
      if (titleEl) {
        titleEl.textContent = displayName;
      }
      if (subEl) {
        subEl.textContent = isLocalSess
          ? ("应用内本地直聊 · " + botLabel + " · " + permLabel)
          : (channelLabel + " · " + typeLabel + " · " + botLabel + " · " + modeLabel + " · " + permLabel);
      }
      if (settingsBtn) {
        settingsBtn.classList.remove("hidden");
      }
      const isOwnerDm = Boolean(activeBot && (
        typeof sess.can_desktop_chat === "boolean"
          ? sess.can_desktop_chat
          : (typeof sess.is_owner_dm === "boolean"
            ? sess.is_owner_dm
            : (sess.chat_type === "dm" && sess.trust_tier === "owner"))
      ));
      const hasDesktopChatAuth = isTauriDesktopRuntime() || Boolean(localAccessToken);
      const canShowComposer = isOwnerDm && hasDesktopChatAuth;
      if (ownerFoot && readonlyFoot) {
        ownerFoot.classList.toggle("hidden", !canShowComposer);
        readonlyFoot.classList.toggle("hidden", canShowComposer);
        if (canShowComposer && ownerHint) {
          ownerHint.textContent = isLocalSess
            ? ("本地直聊 · 超级管理员 · 仅在应用内收发")
            : ("与「" + botLabel + "」的 " + channelLabel + " 主人私聊共用上下文 · 默认仅在桌面展示，不刷屏外部");
        } else if (!canShowComposer && readonlyText) {
          readonlyText.textContent = isOwnerDm
            ? "当前为外部浏览器预览模式 · 为保障安全，应用内直聊仅限在 Haro 桌面应用窗口中发送消息"
            : window.HaroUiHelpers.buildChatReadonlyFooterNotice(sess, channelLabel);
        }
        if (gotoOwnerBtn) {
          const canJumpOwner = !isOwnerDm && hasDesktopChatAuth && Boolean(ownerChatSession && ownerChatSession.session_key !== sess.session_key);
          gotoOwnerBtn.classList.toggle("hidden", !canJumpOwner);
        }
      }
    } else {
      if (titleEl) {
        titleEl.textContent = activeBot ? (botLabel + " · 全部对话") : "全部机器人 · 汇总消息";
      }
      if (subEl) {
        subEl.textContent = "在左侧选择任意私聊或群聊窗口单独浏览";
      }
      if (settingsBtn) {
        settingsBtn.classList.add("hidden");
      }
      if (ownerFoot && readonlyFoot) {
        ownerFoot.classList.add("hidden");
        readonlyFoot.classList.remove("hidden");
        if (readonlyText) {
          readonlyText.textContent = window.HaroUiHelpers.buildChatReadonlyFooterNotice(null, "");
        }
        if (gotoOwnerBtn) {
          gotoOwnerBtn.classList.toggle("hidden", !(ownerChatSession && (isTauriDesktopRuntime() || Boolean(localAccessToken))));
        }
      }
    }

    const hasDateFilter = Boolean(messagesCalendar.selectedDate);
    if (calLbl) {
      calLbl.textContent = hasDateFilter ? formatShortDateBadge(messagesCalendar.selectedDate) : "日历";
    }
    if (calClear) {
      calClear.classList.toggle("hidden", !hasDateFilter);
    }
    if (calWrap) {
      calWrap.classList.toggle("chat-cal-trigger-wrap--active", hasDateFilter);
    }

    syncChatComposerDraftForActiveSession();

    if (chatSettingsPopoverOpen && sess) {
      renderChatSettingsPopover(sess);
    }
  }

  function ensureChatWorkbenchLoaded(forceReloadSessions) {
    renderChatBotSwitcher(currentState && currentState.settings);
    const botChanged = chatSessionsState.botId !== (messagesFilter.botId || "");
    if (forceReloadSessions || !chatSessionsState.loadedOnce || botChanged) {
      return loadChatSessionsForActiveBot({ preserveSelection: true }).then(function (r) {
        if (r && r.aborted) {
          return;
        }
        return refreshMessagesCalendarAndStream(false, { autoPickDate: false });
      });
    }
    renderChatSessionsList();
    updateChatHeaderAndFooter();
    return refreshMessagesCalendarAndStream(false, { autoPickDate: false });
  }

  function clearCalendarDateFilter() {
    closeChatPopovers();
    messagesCalendar.selectedDate = "";
    messagesPagination.hasUnseenLiveToday = false;
    updateChatHeaderAndFooter();
    updateCalendarSelectedHighlight();
    return loadMessagesWindow({ direction: "replace", animateSwap: true });
  }

  function clearMessagesSearchTimer() {
    if (messagesSearchTimer) {
      window.clearTimeout(messagesSearchTimer);
      messagesSearchTimer = 0;
    }
  }

  function abortCalendarFetch() {
    calendarFetchSeq += 1;
    if (calendarFetchController) {
      calendarFetchController.abort();
      calendarFetchController = null;
    }
  }

  function abortMessagesFetch() {
    messagesFetchSeq += 1;
    if (messagesFetchController) {
      messagesFetchController.abort();
      messagesFetchController = null;
    }
  }

  /**
   * 离开「消息流水」页签时中止未完成请求并释放大列表 DOM/数组引用，保障长驻内存稳定不膨胀。
   */
  function releaseMessagesViewMemory() {
    clearMessagesSearchTimer();
    abortCalendarFetch();
    abortMessagesFetch();
    if (messagesRenderRaf) {
      window.cancelAnimationFrame(messagesRenderRaf);
      messagesRenderRaf = 0;
    }
    if (calendarRenderRaf) {
      window.cancelAnimationFrame(calendarRenderRaf);
      calendarRenderRaf = 0;
    }
    messagesPagination.items = [];
    messagesPagination.loading = false;
    messagesCalendar.loading = false;
    clearNode(el("messages-list"));
  }

  function scrollMessagesToBottom(smooth) {
    const timeline = el("messages-timeline");
    if (!timeline) {
      return;
    }
    timeline.scrollTo({
      top: timeline.scrollHeight,
      behavior: smooth ? "smooth" : "auto"
    });
  }

  function isAbortError(err) {
    return Boolean(err && err.name === "AbortError");
  }

  function dotLevelClass(count) {
    if (count >= 50) {
      return "msg-cal-dot--lvl3";
    }
    if (count >= 10) {
      return "msg-cal-dot--lvl2";
    }
    if (count >= 1) {
      return "msg-cal-dot--lvl1";
    }
    return "";
  }

  function formatCalendarDayTooltip(dateKey, count, isSearchMode) {
    if (!count || count <= 0) {
      return dateKey + " · 暂无消息";
    }
    return isSearchMode
      ? (dateKey + " · 命中 " + count + " 条")
      : (dateKey + " · " + count + " 条消息");
  }

  function findAdjacentActiveDate(direction) {
    const sel = messagesCalendar.selectedDate;
    const days = messagesCalendar.sortedDays || [];
    if (!sel || sel.slice(0, 7) !== messagesCalendar.month) {
      return direction < 0
        ? (days.length > 0 ? days[days.length - 1] : messagesCalendar.prevMonthLastDate)
        : (days.length > 0 ? days[0] : messagesCalendar.nextMonthFirstDate);
    }
    if (direction < 0) {
      for (let i = days.length - 1; i >= 0; i -= 1) {
        if (days[i] < sel) {
          return days[i];
        }
      }
      return messagesCalendar.prevMonthLastDate;
    }
    for (let j = 0; j < days.length; j += 1) {
      if (days[j] > sel) {
        return days[j];
      }
    }
    return messagesCalendar.nextMonthFirstDate;
  }

  function updateCalendarJumpControls() {
    const monthLabel = el("msg-cal-month-label");
    if (monthLabel) {
      monthLabel.textContent = formatMonthTitle(messagesCalendar.month || getTodayDateKey().slice(0, 7));
    }
    const prevBtn = el("btn-cal-prev-active");
    const nextBtn = el("btn-cal-next-active");
    const prevTarget = findAdjacentActiveDate(-1);
    const nextTarget = findAdjacentActiveDate(1);
    if (prevBtn) {
      prevBtn.disabled = !prevTarget;
      prevBtn.title = prevTarget ? ("跳到 " + prevTarget) : "没有更早的有消息日期";
    }
    if (nextBtn) {
      nextBtn.disabled = !nextTarget;
      nextBtn.title = nextTarget ? ("跳到 " + nextTarget) : "没有更晚的有消息日期";
    }
    const liveDot = el("msg-cal-today-live-dot");
    if (liveDot) {
      liveDot.classList.toggle("hidden", !messagesPagination.hasUnseenLiveToday);
    }
    const foot = el("msg-cal-foot");
    if (foot) {
      const dayCount = (messagesCalendar.sortedDays || []).length;
      const total = messagesCalendar.monthTotal || 0;
      const isSearch = Boolean((messagesFilter.query || "").trim());
      if (messagesCalendar.loading) {
        foot.textContent = "正在索引本月日期...";
      } else if (dayCount === 0) {
        foot.textContent = isSearch ? "本月无命中日期" : "本月暂无消息记录";
      } else if (isSearch) {
        foot.textContent = "本月 " + dayCount + " 天命中 · 共 " + total + " 条";
      } else {
        foot.textContent = "本月 " + dayCount + " 天有对话 · 共 " + total + " 条";
      }
    }
  }

  function updateCalendarSelectedHighlight() {
    const grid = el("msg-cal-grid");
    if (!grid) {
      return;
    }
    const sel = messagesCalendar.selectedDate;
    const isSearch = Boolean((messagesFilter.query || "").trim());
    grid.querySelectorAll(".msg-cal-day").forEach(function (btn) {
      const dKey = btn.getAttribute("data-date") || "";
      const active = !isSearch && dKey === sel;
      btn.classList.toggle("msg-cal-day--selected", active);
      btn.setAttribute("aria-selected", active ? "true" : "false");
    });
    updateCalendarJumpControls();
  }

  function updateCalendarDayCell(dateKey) {
    const grid = el("msg-cal-grid");
    if (!grid) {
      return;
    }
    const cell = grid.querySelector('[data-date="' + dateKey + '"]');
    if (!cell) {
      return;
    }
    const cnt = messagesCalendar.daysMap[dateKey] || 0;
    const isSearch = Boolean((messagesFilter.query || "").trim());
    const isOutside = cell.classList.contains("msg-cal-day--outside");
    cell.classList.toggle("msg-cal-day--has-msg", cnt > 0);
    cell.classList.toggle("msg-cal-day--empty", cnt <= 0 && !isOutside);
    cell.classList.toggle("msg-cal-day--search-hit", isSearch && cnt > 0);
    cell.title = formatCalendarDayTooltip(dateKey, cnt, isSearch);
    const dot = cell.querySelector(".msg-cal-dot");
    if (dot) {
      dot.className = "msg-cal-dot" + (cnt > 0 ? (" " + dotLevelClass(cnt)) : "");
    }
    updateCalendarJumpControls();
  }

  function runGpuSwapAnimation(node) {
    if (!node || typeof node.animate !== "function") {
      return;
    }
    if (window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
      return;
    }
    node.animate(
      [
        { opacity: 0.84, transform: "translateY(4px)" },
        { opacity: 1, transform: "translateY(0)" }
      ],
      { duration: 145, easing: "cubic-bezier(0.22, 1, 0.36, 1)" }
    );
  }

  function renderCalendarGrid(animateSwap) {
    if (calendarRenderRaf) {
      window.cancelAnimationFrame(calendarRenderRaf);
    }
    calendarRenderRaf = window.requestAnimationFrame(function () {
      calendarRenderRaf = 0;
      if (activeTab !== "messages") {
        return;
      }
      const grid = el("msg-cal-grid");
      if (!grid) {
        return;
      }
      const monthKey = messagesCalendar.month || getTodayDateKey().slice(0, 7);
      const todayKey = getTodayDateKey();
      const isSearch = Boolean((messagesFilter.query || "").trim());
      const cells = buildCalendarCells(monthKey);
      const frag = document.createDocumentFragment();

      for (let i = 0; i < cells.length; i += 7) {
        const rowEl = document.createElement("div");
        rowEl.className = "msg-cal-row";
        rowEl.setAttribute("role", "row");
        cells.slice(i, i + 7).forEach(function (cell) {
          const cnt = messagesCalendar.daysMap[cell.dateKey] || 0;
          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "msg-cal-day";
          btn.setAttribute("data-date", cell.dateKey);
          btn.setAttribute("role", "gridcell");
          const isSelected = !isSearch && cell.dateKey === messagesCalendar.selectedDate;
          btn.setAttribute("aria-selected", isSelected ? "true" : "false");
          if (cell.isOutside) {
            btn.classList.add("msg-cal-day--outside");
          } else if (cnt <= 0) {
            btn.classList.add("msg-cal-day--empty");
          }
          if (cnt > 0) {
            btn.classList.add("msg-cal-day--has-msg");
          }
          if (cell.dateKey === todayKey) {
            btn.classList.add("msg-cal-day--today");
          }
          if (isSearch && cnt > 0) {
            btn.classList.add("msg-cal-day--search-hit");
          }
          if (isSelected) {
            btn.classList.add("msg-cal-day--selected");
          }
          btn.title = formatCalendarDayTooltip(cell.dateKey, cnt, isSearch);

          const num = document.createElement("span");
          num.className = "msg-cal-num";
          num.textContent = String(cell.dayNum);

          const dot = document.createElement("span");
          dot.className = "msg-cal-dot";
          const lvl = dotLevelClass(cnt);
          if (lvl) {
            dot.classList.add(lvl);
          }

          btn.appendChild(num);
          btn.appendChild(dot);
          rowEl.appendChild(btn);
        });
        frag.appendChild(rowEl);
      }

      clearNode(grid);
      grid.appendChild(frag);
      if (animateSwap) {
        runGpuSwapAnimation(grid);
      }
      updateCalendarJumpControls();
    });
  }

  /**
   * 查询单月按天日历索引；连点切月时自动 AbortController 取消过期请求。
   * @param {{month?: string, autoPickDate?: boolean, preserveSelected?: boolean, animateSwap?: boolean}=} opts
   * @returns {Promise<void>}
   */
  function loadMessagesCalendar(opts) {
    const options = opts || {};
    const targetMonth = options.month || messagesCalendar.month || getTodayDateKey().slice(0, 7);
    const targetBot = messagesFilter.botId || "all";
    const targetSession = messagesFilter.sessionKey || "all";
    const targetQuery = (messagesFilter.query || "").trim();

    abortCalendarFetch();
    const reqSeq = calendarFetchSeq;
    const controller = typeof AbortController === "function" ? new AbortController() : null;
    calendarFetchController = controller;

    messagesCalendar.month = targetMonth;
    messagesCalendar.loading = true;
    // 切换月份时仅刷新顶部年月标签与加载文案，保留现有网格直到数据就绪一次性渲染，避免绿点闪烁与双倍重建
    updateCalendarJumpControls();

    const params = [
      "month=" + encodeURIComponent(targetMonth),
      "tz_offset_minutes=" + encodeURIComponent(String(getTzOffsetMinutes())),
      "exclude_simulator=true"
    ];
    if (targetBot !== "all") {
      params.push("bot_id=" + encodeURIComponent(targetBot));
    }
    if (targetSession !== "all") {
      params.push("session_key=" + encodeURIComponent(targetSession));
    }
    if (targetQuery) {
      params.push("q=" + encodeURIComponent(targetQuery));
    }

    return apiGet("/api/messages/calendar?" + params.join("&"), controller ? { signal: controller.signal } : undefined)
      .then(function (res) {
        if (
          activeTab !== "messages" ||
          reqSeq !== calendarFetchSeq ||
          targetBot !== (messagesFilter.botId || "all") ||
          targetSession !== (messagesFilter.sessionKey || "all") ||
          targetQuery !== (messagesFilter.query || "").trim()
        ) {
          return { aborted: true };
        }
        messagesCalendar.loading = false;
        if (!res || res.status_code !== 0 || !res.data) {
          updateCalendarJumpControls();
          return { aborted: false };
        }
        const d = res.data;
        const map = {};
        const sorted = [];
        (d.days || []).forEach(function (entry) {
          if (entry && entry.date) {
            map[entry.date] = entry.count || 0;
            sorted.push(entry.date);
          }
        });
        messagesCalendar.initialized = true;
        messagesCalendar.month = d.month || targetMonth;
        messagesCalendar.daysMap = map;
        messagesCalendar.sortedDays = sorted;
        messagesCalendar.monthTotal = d.month_total || 0;
        messagesCalendar.latestDate = d.latest_date || null;
        messagesCalendar.prevMonthLastDate = d.prev_month_last_date || null;
        messagesCalendar.nextMonthFirstDate = d.next_month_first_date || null;

        if (options.autoPickDate && !targetQuery && messagesCalendar.selectedDate) {
          const todayKey = getTodayDateKey();
          const curSel = messagesCalendar.selectedDate;
          if (curSel && map[curSel] > 0) {
            // 保留当前仍有消息的选中日
          } else if (map[todayKey] > 0) {
            messagesCalendar.selectedDate = todayKey;
          } else if (d.latest_date) {
            messagesCalendar.selectedDate = d.latest_date;
            if (d.latest_date.slice(0, 7) !== messagesCalendar.month) {
              return loadMessagesCalendar({
                month: d.latest_date.slice(0, 7),
                preserveSelected: true,
                animateSwap: Boolean(options.animateSwap),
                loadStreamAfter: false
              }).then(function (innerRes) {
                if (innerRes && innerRes.aborted) {
                  return { aborted: true };
                }
                if (activeTab === "messages" && !messagesFilter.query.trim()) {
                  return loadMessagesWindow({ direction: "replace", animateSwap: true }).then(function () {
                    return { aborted: false };
                  });
                }
                return { aborted: false };
              });
            }
          }
        }

        renderCalendarGrid(Boolean(options.animateSwap));
        updateChatHeaderAndFooter();
        if (options.loadStreamAfter && activeTab === "messages" && !targetQuery) {
          return loadMessagesWindow({ direction: "replace", animateSwap: Boolean(options.animateSwap) }).then(function () {
            return { aborted: false };
          });
        }
        return { aborted: false };
      })
      .catch(function (err) {
        if (isAbortError(err)) {
          return { aborted: true };
        }
        if (reqSeq === calendarFetchSeq) {
          messagesCalendar.loading = false;
          updateCalendarJumpControls();
        }
        return { aborted: false };
      });
  }

  function refreshMessagesCalendarAndStream(animateSwap, opts) {
    const options = opts || {};
    const query = (messagesFilter.query || "").trim();
    const targetMonth = (messagesCalendar.selectedDate && messagesCalendar.selectedDate.slice(0, 7))
      || messagesCalendar.month
      || getTodayDateKey().slice(0, 7);
    if (query) {
      return Promise.all([
        loadMessagesCalendar({ month: targetMonth, preserveSelected: true, animateSwap: false }),
        loadMessagesWindow({ direction: "replace", animateSwap: animateSwap })
      ]);
    }
    return Promise.all([
      loadMessagesCalendar({
        month: targetMonth,
        autoPickDate: Boolean(options.autoPickDate),
        loadStreamAfter: false,
        animateSwap: false
      }),
      loadMessagesWindow({ direction: "replace", animateSwap: animateSwap })
    ]);
  }

  /**
   * 选中日历中某一天并拉取当日对话切片（可选 aroundId 从全局搜索精准定位上下文）。
   * @param {string} dateKey YYYY-MM-DD
   * @param {{aroundId?: number, clearSearch?: boolean, preserveReturnQuery?: string}=} opts
   * @returns {Promise<void>}
   */
  function selectCalendarDate(dateKey, opts) {
    const options = opts || {};
    const targetDate = (dateKey || "").trim();
    if (!targetDate) {
      return Promise.resolve();
    }
    closeChatPopovers();
    if (options.clearSearch) {
      clearMessagesSearchTimer();
      messagesFilter.query = "";
      const inp = el("messages-search-input");
      if (inp) {
        inp.value = "";
      }
      messagesPagination.lastSearchReturnQuery = options.preserveReturnQuery || "";
      setChatInlineSearchOpen(false);
    }
    if (targetDate === getTodayDateKey()) {
      messagesPagination.hasUnseenLiveToday = false;
    }
    messagesCalendar.selectedDate = targetDate;
    updateChatHeaderAndFooter();
    const targetMonth = targetDate.slice(0, 7);
    const needMonthReload = targetMonth !== messagesCalendar.month || Boolean(options.clearSearch);

    if (!needMonthReload) {
      updateCalendarSelectedHighlight();
      return loadMessagesWindow({
        direction: "replace",
        aroundId: options.aroundId,
        animateSwap: true
      });
    }

    return Promise.all([
      loadMessagesCalendar({ month: targetMonth, preserveSelected: true, animateSwap: true }),
      loadMessagesWindow({
        direction: "replace",
        aroundId: options.aroundId,
        animateSwap: true
      })
    ]);
  }

  function jumpAdjacentActiveDate(direction) {
    const currentDate = messagesCalendar.selectedDate;
    if (currentDate && currentDate.slice(0, 7) !== messagesCalendar.month) {
      return loadMessagesCalendar({ month: currentDate.slice(0, 7), preserveSelected: true }).then(function (res) {
        if (!res || res.aborted || activeTab !== "messages") {
          return;
        }
        const target = findAdjacentActiveDate(direction);
        if (target) {
          return selectCalendarDate(target);
        }
      });
    }
    const target = findAdjacentActiveDate(direction);
    if (!target) {
      return Promise.resolve();
    }
    return selectCalendarDate(target);
  }

  function jumpToTodayOrLatest() {
    clearMessagesSearchTimer();
    const todayKey = getTodayDateKey();
    const todayMonth = todayKey.slice(0, 7);
    messagesFilter.query = "";
    const inp = el("messages-search-input");
    if (inp) {
      inp.value = "";
    }
    setChatInlineSearchOpen(false);
    messagesPagination.lastSearchReturnQuery = "";
    messagesPagination.hasUnseenLiveToday = false;

    return loadMessagesCalendar({ month: todayMonth, preserveSelected: true, animateSwap: true }).then(function (res) {
      if (!res || res.aborted || activeTab !== "messages") {
        return;
      }
      if ((messagesCalendar.daysMap[todayKey] || 0) > 0) {
        return selectCalendarDate(todayKey);
      }
      if (messagesCalendar.latestDate) {
        showToast("今日暂无消息，已定位到最近有消息日 " + messagesCalendar.latestDate);
        return selectCalendarDate(messagesCalendar.latestDate);
      }
      return selectCalendarDate(todayKey);
    });
  }

  /**
   * 分页拉取单日对话切片或跨全库全局搜索结果（自动取消过期请求并限制 DOM 窗口上限）。
   * @param {{direction?: "replace"|"older"|"newer", aroundId?: number, animateSwap?: boolean}=} opts
   * @returns {Promise<void>}
   */
  function loadMessagesWindow(opts) {
    const options = opts || {};
    const direction = options.direction || "replace";
    const targetBot = messagesFilter.botId || "all";
    const targetSession = messagesFilter.sessionKey || "all";
    const targetQuery = (messagesFilter.query || "").trim();
    const targetDate = (messagesCalendar.selectedDate || "").trim();
    const isSearch = Boolean(targetQuery);
    const hasDateFilter = Boolean(targetDate) || Boolean(options.aroundId);
    const targetMode = isSearch ? "search" : (hasDateFilter ? "day" : "continuous");

    if (direction === "older" && (messagesPagination.loading || !messagesPagination.hasMoreOlder)) {
      return Promise.resolve();
    }
    if (direction === "newer" && (messagesPagination.loading || !messagesPagination.hasMoreNewer || isSearch)) {
      return Promise.resolve();
    }

    abortMessagesFetch();
    const reqSeq = messagesFetchSeq;
    const controller = typeof AbortController === "function" ? new AbortController() : null;
    messagesFetchController = controller;

    if (direction === "replace") {
      messagesPagination.mode = targetMode;
      messagesPagination.trimmedNotice = false;
      messagesPagination.pendingAnchorId = options.aroundId || null;
    }

    const timeline = el("messages-timeline");
    let preserveAnchor = null;
    if ((direction === "older" || direction === "newer") && messagesPagination.items.length > 0) {
      if (isSearch && direction === "older") {
        const lastHit = messagesPagination.items[messagesPagination.items.length - 1];
        const hitCard = lastHit
          ? document.querySelector('#messages-list .msg-search-hit-card[data-msg-id="' + lastHit.id + '"]')
          : null;
        const offset = (timeline && hitCard)
          ? (hitCard.getBoundingClientRect().top - timeline.getBoundingClientRect().top)
          : null;
        preserveAnchor = {
          selector: lastHit ? ('.msg-search-hit-card[data-msg-id="' + lastHit.id + '"]') : null,
          offset: offset,
          prevHeight: timeline ? timeline.scrollHeight : 0,
          prevTop: timeline ? timeline.scrollTop : 0
        };
      } else if (!isSearch) {
        const anchorItem = direction === "older"
          ? messagesPagination.items[0]
          : messagesPagination.items[messagesPagination.items.length - 1];
        const anchorRow = anchorItem ? document.getElementById("msg-row-" + anchorItem.id) : null;
        const offset = (timeline && anchorRow)
          ? (anchorRow.getBoundingClientRect().top - timeline.getBoundingClientRect().top)
          : null;
        preserveAnchor = {
          id: anchorItem ? anchorItem.id : null,
          offset: offset,
          prevHeight: timeline ? timeline.scrollHeight : 0,
          prevTop: timeline ? timeline.scrollTop : 0
        };
      }
    } else if (options.preserveScroll && timeline) {
      preserveAnchor = {
        preserveExactScrollTop: timeline.scrollTop
      };
    }

    messagesPagination.loading = true;
    updateMessagesPaginationControls();

    const params = [
      "tz_offset_minutes=" + encodeURIComponent(String(getTzOffsetMinutes())),
      "limit=" + encodeURIComponent(String(isSearch ? 50 : 60)),
      "exclude_simulator=true"
    ];
    if (targetBot !== "all") {
      params.push("bot_id=" + encodeURIComponent(targetBot));
    }
    if (targetSession !== "all") {
      params.push("session_key=" + encodeURIComponent(targetSession));
    }
    if (isSearch) {
      params.push("q=" + encodeURIComponent(targetQuery));
      if (direction === "older" && messagesPagination.nextBeforeId) {
        params.push("before_id=" + encodeURIComponent(String(messagesPagination.nextBeforeId)));
        if (messagesPagination.nextBeforeCreatedAt !== null) {
          params.push("before_created_at=" + encodeURIComponent(String(messagesPagination.nextBeforeCreatedAt)));
        }
      }
    } else if (hasDateFilter) {
      if (targetDate) {
        params.push("date=" + encodeURIComponent(targetDate));
      }
      if (direction === "replace" && options.aroundId) {
        params.push("around_id=" + encodeURIComponent(String(options.aroundId)));
      } else if (direction === "older" && messagesPagination.nextBeforeId) {
        params.push("before_id=" + encodeURIComponent(String(messagesPagination.nextBeforeId)));
        if (messagesPagination.nextBeforeCreatedAt !== null) {
          params.push("before_created_at=" + encodeURIComponent(String(messagesPagination.nextBeforeCreatedAt)));
        }
      } else if (direction === "newer" && messagesPagination.nextAfterId) {
        params.push("after_id=" + encodeURIComponent(String(messagesPagination.nextAfterId)));
        if (messagesPagination.nextAfterCreatedAt !== null) {
          params.push("after_created_at=" + encodeURIComponent(String(messagesPagination.nextAfterCreatedAt)));
        }
      }
    } else {
      // 连续最新消息流：不传 date，支持向上 before 与向下 after 双向游标翻页
      if (direction === "older" && messagesPagination.nextBeforeId) {
        params.push("before_id=" + encodeURIComponent(String(messagesPagination.nextBeforeId)));
        if (messagesPagination.nextBeforeCreatedAt !== null) {
          params.push("before_created_at=" + encodeURIComponent(String(messagesPagination.nextBeforeCreatedAt)));
        }
      } else if (direction === "newer" && messagesPagination.nextAfterId) {
        params.push("after_id=" + encodeURIComponent(String(messagesPagination.nextAfterId)));
        if (messagesPagination.nextAfterCreatedAt !== null) {
          params.push("after_created_at=" + encodeURIComponent(String(messagesPagination.nextAfterCreatedAt)));
        }
      }
    }

    return apiGet("/api/messages?" + params.join("&"), controller ? { signal: controller.signal } : undefined)
      .then(function (res) {
        if (
          activeTab !== "messages" ||
          reqSeq !== messagesFetchSeq ||
          targetBot !== (messagesFilter.botId || "all") ||
          targetSession !== (messagesFilter.sessionKey || "all") ||
          targetQuery !== (messagesFilter.query || "").trim() ||
          (!isSearch && targetDate !== (messagesCalendar.selectedDate || "").trim())
        ) {
          if (reqSeq === messagesFetchSeq) {
            messagesPagination.loading = false;
            updateMessagesPaginationControls();
          }
          return;
        }
        if (!res || res.status_code !== 0 || !res.data) {
          messagesPagination.loading = false;
          updateMessagesPaginationControls();
          if (direction !== "replace") {
            showToast("加载消息失败：" + (res && res.status_msg ? res.status_msg : "请重试"));
          }
          return;
        }

        const d = res.data;
        const incoming = d.items || [];
        let hasOlder = Boolean(d.has_more_older);
        let hasNewer = Boolean(d.has_more_newer);
        let nextBeforeId = d.next_before_id || null;
        let nextBeforeTs = typeof d.next_before_created_at === "number" ? d.next_before_created_at : null;
        let nextAfterId = d.next_after_id || null;
        let nextAfterTs = typeof d.next_after_created_at === "number" ? d.next_after_created_at : null;

        if (direction === "older") {
          const combined = mergeUniqueMessages(
            isSearch ? messagesPagination.items : incoming,
            isSearch ? incoming : messagesPagination.items
          );
          if (isSearch) {
            if (combined.length > MAX_RENDERED_SEARCH_HITS) {
              messagesPagination.items = combined.slice(0, MAX_RENDERED_SEARCH_HITS);
              hasOlder = false;
              nextBeforeId = null;
              nextBeforeTs = null;
              messagesPagination.trimmedNotice = true;
            } else {
              messagesPagination.items = combined;
            }
          } else {
            if (combined.length > MAX_RENDERED_MESSAGES) {
              messagesPagination.items = combined.slice(0, MAX_RENDERED_MESSAGES);
              hasNewer = true;
              const tail = messagesPagination.items[messagesPagination.items.length - 1];
              nextAfterId = tail ? tail.id : null;
              nextAfterTs = tail ? tail.created_at : null;
              messagesPagination.trimmedNotice = true;
            } else {
              messagesPagination.items = combined;
              hasNewer = messagesPagination.hasMoreNewer;
              nextAfterId = messagesPagination.nextAfterId;
              nextAfterTs = messagesPagination.nextAfterCreatedAt;
            }
          }
        } else if (direction === "newer") {
          const combined = mergeUniqueMessages(messagesPagination.items, incoming);
          if (combined.length > MAX_RENDERED_MESSAGES) {
            messagesPagination.items = combined.slice(combined.length - MAX_RENDERED_MESSAGES);
            hasOlder = true;
            const head = messagesPagination.items[0];
            nextBeforeId = head ? head.id : null;
            nextBeforeTs = head ? head.created_at : null;
            messagesPagination.trimmedNotice = true;
          } else {
            messagesPagination.items = combined;
            hasOlder = messagesPagination.hasMoreOlder;
            nextBeforeId = messagesPagination.nextBeforeId;
            nextBeforeTs = messagesPagination.nextBeforeCreatedAt;
          }
        } else {
          messagesPagination.items = incoming;
        }

        messagesPagination.mode = targetMode;
        messagesPagination.hasMoreOlder = hasOlder;
        messagesPagination.hasMoreNewer = hasNewer;
        messagesPagination.nextBeforeId = nextBeforeId;
        messagesPagination.nextBeforeCreatedAt = nextBeforeTs;
        messagesPagination.nextAfterId = nextAfterId;
        messagesPagination.nextAfterCreatedAt = nextAfterTs;
        messagesPagination.total = typeof d.total === "number" ? d.total : messagesPagination.items.length;

        renderMessagesStream({
          fetchSeq: reqSeq,
          preserveAnchor: preserveAnchor,
          scrollToBottom: direction === "replace" && !isSearch && !d.anchor_id && !options.preserveScroll,
          scrollToTop: direction === "replace" && isSearch && !options.preserveScroll,
          anchorId: direction === "replace" ? (d.anchor_id || null) : null,
          animateSwap: Boolean(options.animateSwap && direction === "replace")
        });
      })
      .catch(function (err) {
        if (isAbortError(err)) {
          return;
        }
        if (reqSeq === messagesFetchSeq) {
          messagesPagination.loading = false;
          updateMessagesPaginationControls();
        }
      });
  }

  function mergeUniqueMessages(firstList, secondList) {
    const seen = {};
    const out = [];
    (firstList || []).forEach(function (m) {
      if (m && !seen[m.id]) {
        seen[m.id] = true;
        out.push(m);
      }
    });
    (secondList || []).forEach(function (m) {
      if (m && !seen[m.id]) {
        seen[m.id] = true;
        out.push(m);
      }
    });
    return out;
  }

  function updateMessagesPaginationControls() {
    const isSearch = messagesPagination.mode === "search";
    const isDay = messagesPagination.mode === "day" && Boolean(messagesCalendar.selectedDate);
    const bannerEl = el("chat-context-banner");
    const titleEl = el("messages-active-date-title");
    const badge = el("messages-count-badge");
    const windowBadge = el("messages-window-badge");
    const returnBtn = el("btn-messages-return-search");
    const backLatestBtn = el("btn-messages-back-latest");
    const olderRow = el("messages-load-older-row");
    const olderBtn = el("btn-messages-load-older");
    const newerRow = el("messages-load-newer-row");
    const newerBtn = el("btn-messages-load-newer");
    const scrollBtn = el("btn-messages-scroll-bottom");
    const liveNotice = el("btn-messages-live-notice");

    const shown = messagesPagination.items.length;
    const total = Math.max(shown, messagesPagination.total || 0);
    const showTrim = Boolean(messagesPagination.trimmedNotice);
    const canReturn = !isSearch && Boolean(messagesPagination.lastSearchReturnQuery);
    const hasLiveNotice = Boolean(messagesPagination.hasUnseenLiveToday);

    if (bannerEl) {
      const showBanner = isSearch || isDay || showTrim || canReturn || hasLiveNotice;
      bannerEl.classList.toggle("hidden", !showBanner);
    }

    if (titleEl) {
      if (isSearch) {
        titleEl.textContent = "全文搜索「" + (messagesFilter.query || "").trim() + "」";
      } else if (isDay) {
        titleEl.textContent = "正在查看 " + formatDateHeaderTitle(messagesCalendar.selectedDate);
      } else {
        titleEl.textContent = "连续最新对话";
      }
    }
    if (badge) {
      if (isSearch) {
        badge.textContent = total > shown
          ? ("已展示 " + shown + " / 共 " + total + " 条命中")
          : ("共 " + total + " 条命中");
      } else if (isDay) {
        badge.textContent = total > shown
          ? ("已展示 " + shown + " / 当日 " + total + " 条")
          : ("共 " + total + " 条");
      } else {
        badge.textContent = total + " 条";
      }
    }
    if (windowBadge) {
      windowBadge.classList.toggle("hidden", !showTrim);
      if (showTrim) {
        windowBadge.textContent = isSearch
          ? ("最多展示 " + MAX_RENDERED_SEARCH_HITS + " 条")
          : ("仅展示最近 " + MAX_RENDERED_MESSAGES + " 条");
        windowBadge.title = isSearch
          ? ("跨全库检索单次最多展示 " + MAX_RENDERED_SEARCH_HITS + " 条（共命中 " + total + " 条），可补充关键词缩小范围")
          : ("已仅加载最近 " + MAX_RENDERED_MESSAGES + " 条对话，可继续上下分段加载");
      }
    }
    if (backLatestBtn) {
      backLatestBtn.classList.toggle("hidden", !isDay);
    }
    if (returnBtn) {
      returnBtn.classList.toggle("hidden", !canReturn);
      if (canReturn) {
        returnBtn.textContent = "返回搜索「" + messagesPagination.lastSearchReturnQuery + "」";
      }
    }
    if (scrollBtn) {
      scrollBtn.textContent = isSearch ? "回到顶部" : "跳到最新";
    }
    if (liveNotice) {
      liveNotice.classList.toggle("hidden", !hasLiveNotice);
    }

    if (olderRow && olderBtn) {
      const showTopMore = !isSearch && Boolean(messagesPagination.hasMoreOlder && messagesPagination.nextBeforeId);
      olderRow.classList.toggle("hidden", !showTopMore);
      olderBtn.disabled = messagesPagination.loading;
      olderBtn.textContent = messagesPagination.loading
        ? "正在加载更早消息..."
        : "加载更早消息";
    }

    if (newerRow && newerBtn) {
      const showBottomMore = isSearch
        ? Boolean(messagesPagination.hasMoreOlder && messagesPagination.nextBeforeId)
        : Boolean(messagesPagination.hasMoreNewer && messagesPagination.nextAfterId);
      newerRow.classList.toggle("hidden", !showBottomMore);
      newerBtn.disabled = messagesPagination.loading;
      if (isSearch) {
        newerBtn.textContent = messagesPagination.loading
          ? "正在加载更多命中..."
          : ("加载更多搜索结果（还有 " + Math.max(0, total - shown) + " 条）");
      } else {
        newerBtn.textContent = messagesPagination.loading
          ? "正在加载更晚消息..."
          : "加载更晚消息";
      }
    }
  }

  function resolveMessageBotDisplay(m) {
    if (m.bot_display_name && m.bot_display_name.trim()) {
      return m.bot_display_name.trim();
    }
    const bots = (currentState && currentState.settings && currentState.settings.bots) || [];
    const matched = m.bot_id ? bots.find(function (b) { return b.id === m.bot_id; }) : null;
    if (matched && matched.name && matched.name.trim()) {
      return matched.name.trim();
    }
    return (currentState && currentState.settings && currentState.settings.bot_name) || "数字员工";
  }

  /**
   * 提取稳定的消息展开状态键，确保增量更新与重绘时准确保留用户展开状态。
   * @param {Object} m
   * @returns {string}
   */
  function getMessageExpandKey(m) {
    if (!m) {
      return "";
    }
    if (m.msg_uid) {
      return "uid:" + String(m.msg_uid);
    }
    if (m.id !== undefined && m.id !== null) {
      return "id:" + String(m.id);
    }
    return "";
  }

  /**
   * 查询用户是否已手动展开某条长消息气泡。
   * @param {string} key
   * @returns {boolean}
   */
  function isMessageExpandedByUser(key) {
    return Boolean(key && expandedMessageKeys.has(key));
  }

  /**
   * 记录或移除消息气泡展开状态，并按 LRU 上限淘汰最旧键防内存增长。
   * @param {string} key
   * @param {boolean} expanded
   */
  function setMessageExpandedByUser(key, expanded) {
    if (!key) {
      return;
    }
    if (!expanded) {
      expandedMessageKeys.delete(key);
      return;
    }
    if (expandedMessageKeys.has(key)) {
      expandedMessageKeys.delete(key);
    }
    expandedMessageKeys.set(key, true);
    while (expandedMessageKeys.size > MAX_EXPANDED_MESSAGE_KEYS) {
      const oldestKey = expandedMessageKeys.keys().next().value;
      expandedMessageKeys.delete(oldestKey);
    }
  }

  /**
   * 将可读字符数格式化为贴近日常阅读感知的“约 N 字”文案。
   * @param {number} charCount
   * @returns {string}
   */
  function formatApproxCharCount(charCount) {
    const count = Number(charCount) || 0;
    if (count < 10) {
      return "";
    }
    if (count < 100) {
      return "约 " + count + " 字";
    }
    if (count < 10000) {
      return "约 " + (Math.round(count / 10) * 10) + " 字";
    }
    return "约 " + (Math.round(count / 100) * 100) + " 字";
  }

  function getActiveBubbleHighlightTerms() {
    const q = messagesPagination.mode === "search"
      ? (messagesFilter.query || "").trim()
      : (messagesPagination.lastSearchReturnQuery || "").trim();
    if (!q) {
      return [];
    }
    return q.split(/\s+/).filter(Boolean);
  }

  /**
   * 同步折叠/展开胶囊按钮文字与箭头方向。
   * @param {HTMLElement|null} btn
   * @param {boolean} expanded
   * @param {number} charCount
   * @param {boolean} autoExpandedBySearch
   */
  function updateBubbleToggleButton(btn, expanded, charCount, autoExpandedBySearch) {
    if (!btn) {
      return;
    }
    btn.setAttribute("aria-expanded", expanded ? "true" : "false");
    clearNode(btn);
    const labelSpan = document.createElement("span");
    if (expanded) {
      labelSpan.textContent = autoExpandedBySearch ? "收起（已自动展开命中位置）" : "收起";
    } else {
      const approx = formatApproxCharCount(charCount);
      labelSpan.textContent = approx ? ("展开全文（" + approx + "）") : "展开全文";
    }
    const iconWrap = document.createElement("span");
    iconWrap.className = expanded
      ? "msg-bubble-toggle-icon msg-bubble-toggle-icon--up"
      : "msg-bubble-toggle-icon";
    iconWrap.appendChild(createSvgIcon("chevronDown"));
    btn.appendChild(labelSpan);
    btn.appendChild(iconWrap);
  }

  /**
   * 创建长消息气泡底部的展开/收起交互按钮容器。
   * @param {boolean} expanded
   * @param {number} charCount
   * @param {boolean} autoExpandedBySearch
   * @returns {HTMLDivElement}
   */
  function createBubbleToggleRow(expanded, charCount, autoExpandedBySearch) {
    const row = document.createElement("div");
    row.className = "msg-bubble-toggle-row";
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "msg-bubble-toggle-btn";
    updateBubbleToggleButton(btn, expanded, charCount, autoExpandedBySearch);
    row.appendChild(btn);
    return row;
  }

  /**
   * 批量测量新挂载气泡的渲染高度与搜索命中位置，统一执行折叠与临时展开。
   * 遵循先全量读取再统一写入，避免循环内交替读写触发布局抖动。
   * @param {Array<HTMLDivElement>} rows
   * @param {{anchorId?: number|string|null, hasHighlight?: boolean}=} opts
   */
  function applyMessageBubbleCollapsing(rows, opts) {
    const options = opts || {};
    const anchorId = options.anchorId ? String(options.anchorId) : "";
    const hasHighlight = Boolean(options.hasHighlight);
    const pending = [];

    for (let i = 0; i < rows.length; i += 1) {
      const row = rows[i];
      if (!row) {
        continue;
      }
      const bubble = row.querySelector(".msg-bubble");
      const bodyEl = bubble ? bubble.querySelector(".msg-bubble-body") : null;
      if (!bubble || !bodyEl) {
        continue;
      }
      const naturalHeight = bodyEl.scrollHeight;
      if (naturalHeight <= MSG_COLLAPSE_TRIGGER_PX) {
        continue;
      }

      const expandKey = bubble.getAttribute("data-expand-key") || "";
      const charCount = Number(bubble.getAttribute("data-char-count") || "0");
      const isAnchor = Boolean(anchorId && row.getAttribute("data-msg-id") === anchorId);
      const userExpanded = isMessageExpandedByUser(expandKey);
      let autoExpandSearch = false;

      if (!userExpanded && hasHighlight) {
        const bodyTop = bodyEl.getBoundingClientRect().top;
        const marks = bodyEl.querySelectorAll(".msg-search-mark");
        if (marks.length > 0) {
          const firstBottom = marks[0].getBoundingClientRect().bottom - bodyTop;
          if (firstBottom > MSG_COLLAPSE_SAFE_VISIBLE_PX) {
            autoExpandSearch = true;
          } else if (isAnchor) {
            const lastBottom = marks[marks.length - 1].getBoundingClientRect().bottom - bodyTop;
            if (lastBottom > MSG_COLLAPSE_SAFE_VISIBLE_PX) {
              autoExpandSearch = true;
            }
          }
        } else if (isAnchor) {
          autoExpandSearch = true;
        }
      }

      pending.push({
        bubble: bubble,
        charCount: charCount,
        userExpanded: userExpanded,
        autoExpandSearch: autoExpandSearch
      });
    }

    for (let j = 0; j < pending.length; j += 1) {
      const item = pending[j];
      const shouldExpand = item.userExpanded || item.autoExpandSearch;
      const showAutoHint = !item.userExpanded && item.autoExpandSearch;
      item.bubble.classList.add("msg-bubble--collapsible");
      item.bubble.classList.toggle("msg-bubble--collapsed", !shouldExpand);
      item.bubble.classList.toggle("msg-bubble--auto-expanded", showAutoHint);

      let toggleRow = item.bubble.querySelector(".msg-bubble-toggle-row");
      if (!toggleRow) {
        toggleRow = createBubbleToggleRow(shouldExpand, item.charCount, showAutoHint);
        const imgThumb = item.bubble.querySelector(".msg-image-thumb");
        if (imgThumb) {
          item.bubble.insertBefore(toggleRow, imgThumb);
        } else {
          item.bubble.appendChild(toggleRow);
        }
      } else {
        updateBubbleToggleButton(
          toggleRow.querySelector(".msg-bubble-toggle-btn"),
          shouldExpand,
          item.charCount,
          showAutoHint
        );
      }
    }
  }

  /**
   * 判断消息气泡是否置于右侧「自己/主人」侧。
   * 遵循微信/即时通讯直觉：自己/主人发言放右侧哈罗绿气泡；机器人回复及群内他人发言放左侧中性气泡。
   * @param {Object} m
   * @returns {boolean}
   */
  function isSelfSideMessage(m) {
    if (!m || m.direction === "out") {
      return false;
    }
    const sid = (m.sender_id || "").trim();
    if (sid === "digital_employee") {
      return false;
    }
    if (
      isOwnerId(sid)
      || sid === "owner_app"
      || m.channel === "desktop"
      || sid === "desktop_owner"
      || sid.indexOf("desktop_owner:") === 0
      || String(m.session_key || "").indexOf("desktop_dm:") === 0
    ) {
      return true;
    }
    const isDmChat = m.chat_type === "dm" || (!m.chat_type && String(m.session_key || "").indexOf("dm:") === 0);
    const sess = m.session_key ? getSessionsMap()[m.session_key] : null;
    if (m.channel === "simulator" && sid === "sim_owner" && (!sess || sess.trust_tier !== "external")) {
      return true;
    }
    if (isDmChat && sess && sess.trust_tier === "owner") {
      return true;
    }
    if (isDmChat && !hasConfiguredOwners() && (!sess || sess.trust_tier !== "external")) {
      return true;
    }
    return false;
  }

  /**
   * 构造单条消息气泡 DOM（供整页渲染与实时 SSE 单条追加共用，杜绝重复 DOM 拼接）。
   * @param {Object} m
   * @param {boolean} showBotTag
   * @param {Array<string>=} highlightTerms
   * @returns {HTMLDivElement}
   */
  function createMessageBubbleElement(m, showBotTag, highlightTerms) {
    const isBotOut = m.direction === "out";
    const isSelfRight = isSelfSideMessage(m);
    const row = document.createElement("div");
    row.className = "msg-row " + (isSelfRight ? "msg-row--self" : "msg-row--other");
    row.setAttribute("data-direction", isBotOut ? "out" : "in");
    row.setAttribute("data-side", isSelfRight ? "self" : "other");
    if (m.id) {
      row.id = "msg-row-" + m.id;
      row.setAttribute("data-msg-id", String(m.id));
    }

    const senderDisplay = resolveMessageSenderDisplay(m);
    const sessionDisplay = resolveMessageSessionDisplay(m);

    const avatar = document.createElement("div");
    if (isBotOut) {
      avatar.className = "msg-avatar msg-avatar--bot";
      const logoImg = document.createElement("img");
      logoImg.src = "logo.png";
      logoImg.alt = senderDisplay;
      avatar.appendChild(logoImg);
    } else {
      avatar.className = isSelfRight ? "msg-avatar msg-avatar--self" : "msg-avatar";
      const initial = senderDisplay.replace(/^[^\u4e00-\u9fa5A-Za-z0-9]+/, "").charAt(0) || "友";
      avatar.textContent = initial.toUpperCase();
    }

    const col = document.createElement("div");
    col.className = "msg-bubble-col";

    const metaLine = document.createElement("div");
    metaLine.className = "msg-meta-line";

    if (isBotOut) {
      const botLabel = document.createElement("span");
      botLabel.className = "msg-sender-static";
      botLabel.textContent = senderDisplay;
      metaLine.appendChild(botLabel);
    } else {
      const senderBtn = document.createElement("button");
      senderBtn.type = "button";
      senderBtn.className = "msg-sender-btn";
      senderBtn.title = "点击设置该联系人备注名";
      senderBtn.appendChild(document.createTextNode(senderDisplay));
      senderBtn.appendChild(createSvgIcon("edit"));
      senderBtn.addEventListener("click", function () {
        openAliasModal({
          contactId: m.sender_contact_id || m.sender_id,
          kind: "user",
          currentDisplay: senderDisplay,
          contactSource: m.sender_contact_source,
          contactNote: m.sender_contact_note,
          desc: "给发信人设置友好备注名（将同步更新该联系人的历史消息与会话名称）。"
        });
      });
      metaLine.appendChild(senderBtn);
    }

    if (messagesFilter.sessionKey === "all") {
      const sessTag = document.createElement("button");
      sessTag.type = "button";
      sessTag.className = "msg-session-tag";
      sessTag.textContent = sessionDisplay;
      sessTag.title = "点击给该窗口设置备注或筛选查看";
      sessTag.addEventListener("click", function () {
        openAliasModal({
          contactId: m.session_contact_id || m.chat_id,
          kind: m.chat_type === "group" ? "group" : "user",
          currentDisplay: sessionDisplay,
          contactSource: m.session_contact_source,
          contactNote: m.session_contact_note,
          desc: (m.chat_type === "group" ? "设置群聊备注名称" : "设置私聊对象备注名称")
        });
      });
      metaLine.appendChild(sessTag);
    }

    if (showBotTag) {
      const botTag = document.createElement("span");
      botTag.className = "msg-bot-tag";
      botTag.textContent = resolveMessageBotDisplay(m);
      metaLine.appendChild(botTag);
    }

    const timeSpan = document.createElement("span");
    timeSpan.textContent = formatClockTime(m.created_at);
    metaLine.appendChild(timeSpan);

    const bubble = document.createElement("div");
    bubble.className = "msg-bubble";
    const expandKey = getMessageExpandKey(m);
    const rawContent = m.content || "";
    if (expandKey) {
      bubble.setAttribute("data-expand-key", expandKey);
    }
    if (m.media_meta && m.media_meta.quote) {
      const quote = document.createElement("blockquote"); quote.className = "msg-quote";
      quote.textContent = (m.media_meta.quote.sender || "Reply / 引用") + "\n" + (m.media_meta.quote.text || ""); bubble.appendChild(quote);
    }
    (Array.isArray(m.media_meta?.files) ? m.media_meta.files : []).forEach(function (file, index) {
      const tag = document.createElement(file.path && !file.error ? "a" : "span"); tag.className = "msg-file-tag";
      tag.textContent = (file.quoted ? "↪ " : "📎 ") + (file.name || "Attachment") + (file.error ? " · " + file.error : (file.bytes ? " · " + Math.ceil(file.bytes / 1024) + " KB" : ""));
      if (file.path && !file.error) {
        tag.href = "#";
        tag.addEventListener("click", async function (event) {
          event.preventDefault();
          if (tag.dataset.downloading) return;
          tag.dataset.downloading = "1";
          try {
            const response = await fetch(apiBase + "/api/messages/attachment?msg_uid=" + encodeURIComponent(m.msg_uid) + "&index=" + index, {headers: {"x-haro-token": localAccessToken}});
            if (!response.ok) throw new Error("Attachment unavailable / 附件不可用");
            const url = URL.createObjectURL(await response.blob());
            const link = document.createElement("a"); link.href = url; link.download = file.name || "attachment";
            document.body.appendChild(link); link.click(); link.remove();
            setTimeout(function () { URL.revokeObjectURL(url); }, 10000);
          } catch (error) { showToast(error.message || "Download failed / 下载失败"); }
          finally { delete tag.dataset.downloading; }
        });
      }
      bubble.appendChild(tag);
    });
    const inboundImages = Array.isArray(m.media_meta?.images)
      ? m.media_meta.images
      : [];
    const hasRenderableInboundImage = inboundImages.some(function (item) {
      return Boolean(item && item.path && !item.error && m.msg_uid);
    });
    const legacyKookCard = inboundImages.length === 0 && m.msg_type !== "image"
      ? window.HaroUiHelpers.parseLegacyKookCardContent(rawContent)
      : null;
    const effectiveText = legacyKookCard ? legacyKookCard.text : rawContent;
    const isPurePlaceholderText = (hasRenderableInboundImage && effectiveText.trim() === "【图片】")
      || (legacyKookCard && legacyKookCard.images.length > 0 && !effectiveText.trim());

    if (effectiveText.trim() && !isPurePlaceholderText) {
      const charCount = window.HaroMarkdown.estimateReadableCharCount(effectiveText);
      bubble.setAttribute("data-char-count", String(charCount));
      const bodyWrap = document.createElement("div");
      bodyWrap.className = "msg-bubble-body";
      bodyWrap.appendChild(window.HaroMarkdown.renderSafeMarkdown(effectiveText, {
        wrapperClass: "msg-bubble-md haro-md",
        preserveLineBreaks: true,
        highlightTerms: highlightTerms || [],
        highlightClass: "msg-search-mark",
        document: document
      }));
      bubble.appendChild(bodyWrap);
    } else if (legacyKookCard && legacyKookCard.images.length === 0) {
      const note = document.createElement("div");
      note.className = "msg-image-caption";
      note.textContent = "【历史 KOOK 卡片消息】";
      bubble.appendChild(note);
    } else if (!rawContent.trim() && m.msg_type !== "image" && inboundImages.length === 0) {
      bubble.textContent = rawContent;
    }

    if (inboundImages.length > 0) {
      const gallery = document.createElement("div");
      gallery.className = "msg-image-list";
      inboundImages.forEach((item, index) => {
        const label = (item && item.quoted ? "引用图片 " : "图片 ") + (index + 1);
        if (item && item.path && !item.error && m.msg_uid) {
          const itemWrap = document.createElement("div");
          itemWrap.className = "msg-image-item";
          if (item.quoted) {
            const tag = document.createElement("div");
            tag.className = "msg-image-caption";
            tag.textContent = label;
            itemWrap.appendChild(tag);
          }
          const imgUrl = apiBase
            + "/api/messages/image?msg_uid=" + encodeURIComponent(m.msg_uid)
            + "&index=" + encodeURIComponent(String(index));
          const thumb = document.createElement("img");
          thumb.className = "msg-image-thumb";
          thumb.alt = label;
          thumb.loading = "lazy";
          thumb.src = imgUrl;
          thumb.addEventListener("click", function () {
            openImageLightbox(imgUrl, label);
          });
          thumb.addEventListener("error", function () {
            if (thumb.parentNode) {
              const fallback = document.createElement("div");
              fallback.className = "msg-image-caption";
              fallback.textContent = label + " · 本地图片不可用";
              thumb.parentNode.replaceChild(fallback, thumb);
            }
          });
          itemWrap.appendChild(thumb);
          gallery.appendChild(itemWrap);
        } else {
          const status = document.createElement("div");
          status.className = "msg-image-caption";
          status.textContent = label + " · " + ((item && item.error) || "图片未缓存");
          gallery.appendChild(status);
        }
      });
      bubble.appendChild(gallery);
    } else if (legacyKookCard && legacyKookCard.images.length > 0) {
      const gallery = document.createElement("div");
      gallery.className = "msg-image-list";
      legacyKookCard.images.forEach(function (item, index) {
        const label = item.alt || ("历史 KOOK 图片 " + (index + 1));
        const itemWrap = document.createElement("div");
        itemWrap.className = "msg-image-item";
        const thumb = document.createElement("img");
        thumb.className = "msg-image-thumb";
        thumb.alt = label;
        thumb.loading = "lazy";
        thumb.referrerPolicy = "no-referrer";
        thumb.src = item.src;
        thumb.addEventListener("click", function () {
          openImageLightbox(item.src, label);
        });
        thumb.addEventListener("error", function () {
          if (thumb.parentNode) {
            const fallback = document.createElement("div");
            fallback.className = "msg-image-caption";
            fallback.textContent = label + " · 原图链接已过期或不可用";
            thumb.parentNode.replaceChild(fallback, thumb);
          }
        });
        itemWrap.appendChild(thumb);
        gallery.appendChild(itemWrap);
      });
      bubble.appendChild(gallery);
    } else if (m.msg_type === "image" && m.msg_uid) {
      const gallery = document.createElement("div");
      gallery.className = "msg-image-list";
      const itemWrap = document.createElement("div");
      itemWrap.className = "msg-image-item";
      const imgUrl = apiBase + "/api/messages/image?msg_uid=" + encodeURIComponent(m.msg_uid);
      const label = (m.media_meta && m.media_meta.file_name) || "图片预览";
      const thumb = document.createElement("img");
      thumb.className = "msg-image-thumb";
      thumb.alt = label;
      thumb.loading = "lazy";
      thumb.src = imgUrl;
      thumb.addEventListener("click", function () {
        openImageLightbox(imgUrl, (m.media_meta && m.media_meta.file_name) || "消息图片原图");
      });
      thumb.addEventListener("error", function () {
        if (thumb.parentNode) {
          const fallback = document.createElement("div");
          fallback.className = "msg-image-caption";
          fallback.textContent = label + " · 本地图片不可用";
          thumb.parentNode.replaceChild(fallback, thumb);
        }
      });
      itemWrap.appendChild(thumb);
      gallery.appendChild(itemWrap);
      bubble.appendChild(gallery);
    }

    col.appendChild(metaLine);
    col.appendChild(bubble);
    row.appendChild(avatar);
    row.appendChild(col);
    return row;
  }

  /**
   * 纯 DOM 安全高亮文本关键词（复用统一 HaroMarkdown 构建器）。
   * @param {HTMLElement} parentEl
   * @param {string} text
   * @param {Array<string>} terms
   */
  function appendHighlightedText(parentEl, text, terms) {
    window.HaroMarkdown.appendHighlightedText(parentEl, text, terms, "msg-search-mark", document);
  }

  function buildSearchSnippet(content, terms) {
    const legacyCard = window.HaroUiHelpers.parseLegacyKookCardContent(content);
    const source = legacyCard ? legacyCard.previewText : (content || "");
    const clean = source.replace(/\s+/g, " ").trim();
    if (clean.length <= 160) {
      return clean;
    }
    const lower = clean.toLowerCase();
    let hitPos = -1;
    for (let i = 0; i < terms.length; i += 1) {
      const idx = lower.indexOf(terms[i].toLowerCase());
      if (idx !== -1 && (hitPos === -1 || idx < hitPos)) {
        hitPos = idx;
      }
    }
    if (hitPos <= 48) {
      return clean.slice(0, 160) + "...";
    }
    const start = Math.max(0, hitPos - 36);
    const end = Math.min(clean.length, start + 160);
    return (start > 0 ? "..." : "") + clean.slice(start, end) + (end < clean.length ? "..." : "");
  }

  function createSearchHitCardElement(m, terms, showBotTag) {
    const card = document.createElement("button");
    card.type = "button";
    card.className = "msg-search-hit-card";
    card.setAttribute("data-msg-id", String(m.id));
    card.setAttribute("data-local-date", m.local_date || formatLocalDateKey(m.created_at));

    const meta = document.createElement("div");
    meta.className = "msg-search-hit-meta";

    const who = document.createElement("span");
    who.className = "msg-search-hit-who";

    const dirPill = document.createElement("span");
    dirPill.className = m.direction === "out" ? "pill pill-ok" : "pill pill-muted";
    dirPill.textContent = m.direction === "out" ? "发出" : "收到";
    who.appendChild(dirPill);

    const senderEl = document.createElement("span");
    senderEl.className = "msg-search-hit-sender";
    appendHighlightedText(senderEl, resolveMessageSenderDisplay(m), terms);
    who.appendChild(senderEl);

    const sessTag = document.createElement("span");
    sessTag.className = "msg-session-tag";
    sessTag.textContent = resolveMessageSessionDisplay(m);
    who.appendChild(sessTag);

    if (showBotTag) {
      const botTag = document.createElement("span");
      botTag.className = "msg-bot-tag";
      botTag.textContent = resolveMessageBotDisplay(m);
      who.appendChild(botTag);
    }

    const timeEl = document.createElement("span");
    timeEl.textContent = formatClockTime(m.created_at);
    who.appendChild(timeEl);

    const jumpHint = document.createElement("span");
    jumpHint.className = "msg-search-hit-jump";
    jumpHint.textContent = "定位当天上下文 →";

    meta.appendChild(who);
    meta.appendChild(jumpHint);

    const snippetEl = document.createElement("div");
    snippetEl.className = "msg-search-hit-snippet";
    appendHighlightedText(snippetEl, buildSearchSnippet(m.content || "", terms), terms);

    card.appendChild(meta);
    card.appendChild(snippetEl);
    card.addEventListener("click", function () {
      const targetDate = m.local_date || formatLocalDateKey(m.created_at);
      const returnQuery = (messagesFilter.query || "").trim();
      selectCalendarDate(targetDate, {
        aroundId: m.id,
        clearSearch: true,
        preserveReturnQuery: returnQuery
      });
    });
    return card;
  }

  /**
   * 在单次 requestAnimationFrame 中合批提交气泡或分组搜索结果，避免强制同步重排与帧抖动。
   * @param {{preserveTopAnchor?: {prevHeight: number, prevTop: number}|null, scrollToBottom?: boolean, anchorId?: number|null, animateSwap?: boolean}=} opts
   */
  function renderMessagesStream(opts) {
    const options = opts || {};
    if (messagesRenderRaf) {
      window.cancelAnimationFrame(messagesRenderRaf);
    }
    messagesRenderRaf = window.requestAnimationFrame(function () {
      messagesRenderRaf = 0;
      const isCurrentSeq = !options.fetchSeq || options.fetchSeq === messagesFetchSeq;
      if (activeTab !== "messages" || !isCurrentSeq) {
        if (isCurrentSeq) {
          messagesPagination.loading = false;
        }
        return;
      }
      const timeline = el("messages-timeline");
      const list = el("messages-list");
      if (!timeline || !list) {
        messagesPagination.loading = false;
        return;
      }

      const isSearch = messagesPagination.mode === "search";
      const items = messagesPagination.items || [];
      const showBotTag = configuredBotsCount > 1 && messagesFilter.botId === "all";
      const highlightTerms = isSearch
        ? (messagesFilter.query || "").trim().split(/\s+/).filter(Boolean)
        : getActiveBubbleHighlightTerms();
      const renderedRows = [];

      const frag = document.createDocumentFragment();
      const hasAnyBots = getAvailableBotsList(currentState && currentState.settings).length > 0;
      if (!hasAnyBots) {
        frag.appendChild(createZeroBotChatEmptyState());
      } else if (items.length === 0) {
        let emptyText = "当前会话暂无消息记录";
        if (isSearch) {
          emptyText = "没有找到匹配「" + (messagesFilter.query || "").trim() + "」的历史消息";
        } else if (messagesCalendar.selectedDate) {
          emptyText = messagesCalendar.selectedDate + " 暂无消息记录 · 可点右上角日历切换日期或回到连续最新对话";
        }
        frag.appendChild(createEmptyState("messages", emptyText));
      } else if (isSearch) {
        const terms = highlightTerms;
        const groups = [];
        const groupMap = {};
        items.forEach(function (m) {
          const dKey = m.local_date || formatLocalDateKey(m.created_at) || "未知日期";
          if (!groupMap[dKey]) {
            groupMap[dKey] = { dateKey: dKey, hits: [] };
            groups.push(groupMap[dKey]);
          }
          groupMap[dKey].hits.push(m);
        });
        groups.forEach(function (grp) {
          const sec = document.createElement("div");
          sec.className = "msg-search-group";
          const head = document.createElement("div");
          head.className = "msg-search-group-head";
          const headTitle = document.createElement("span");
          headTitle.textContent = formatDateHeaderTitle(grp.dateKey);
          const headCount = document.createElement("span");
          headCount.className = "msg-search-group-count";
          headCount.textContent = grp.hits.length + " 条命中";
          head.appendChild(headTitle);
          head.appendChild(headCount);
          sec.appendChild(head);
          grp.hits.forEach(function (m) {
            sec.appendChild(createSearchHitCardElement(m, terms, showBotTag));
          });
          frag.appendChild(sec);
        });
      } else {
        let lastDateKey = "";
        items.forEach(function (m) {
          const curDateKey = m.local_date || formatLocalDateKey(m.created_at) || messagesCalendar.selectedDate;
          if (curDateKey && curDateKey !== lastDateKey) {
            lastDateKey = curDateKey;
            const divider = document.createElement("div");
            divider.className = "msg-date-divider";
            divider.setAttribute("data-date-divider", curDateKey);
            const chip = document.createElement("span");
            chip.className = "msg-date-chip";
            chip.textContent = formatDateHeaderTitle(curDateKey);
            divider.appendChild(chip);
            frag.appendChild(divider);
          }
          const rowEl = createMessageBubbleElement(m, showBotTag, highlightTerms);
          renderedRows.push(rowEl);
          frag.appendChild(rowEl);
        });
      }

      clearNode(list);
      list.appendChild(frag);
      if (renderedRows.length > 0) {
        applyMessageBubbleCollapsing(renderedRows, {
          anchorId: options.anchorId || null,
          hasHighlight: highlightTerms.length > 0
        });
      }
      if (options.animateSwap) {
        runGpuSwapAnimation(list);
      }

      if (options.anchorId) {
        const anchorRow = document.getElementById("msg-row-" + options.anchorId);
        if (anchorRow) {
          anchorRow.classList.add("msg-row--locate-flash");
          const focusMark = anchorRow.querySelector(".msg-bubble-body .msg-search-mark");
          const scrollTarget = focusMark || anchorRow;
          if (typeof scrollTarget.scrollIntoView === "function") {
            scrollTarget.scrollIntoView({ block: "center", inline: "nearest", behavior: "auto" });
          }
        }
      } else if (options.preserveAnchor) {
        const pa = options.preserveAnchor;
        if (typeof pa.preserveExactScrollTop === "number") {
          timeline.scrollTop = pa.preserveExactScrollTop;
        } else {
          const anchorEl = pa.id
            ? document.getElementById("msg-row-" + pa.id)
            : (pa.selector ? list.querySelector(pa.selector) : null);
          if (anchorEl && typeof pa.offset === "number") {
            const curOffset = anchorEl.getBoundingClientRect().top - timeline.getBoundingClientRect().top;
            timeline.scrollTop = Math.max(0, timeline.scrollTop + (curOffset - pa.offset));
          } else if (typeof pa.prevHeight === "number" && !isSearch) {
            const addedHeight = timeline.scrollHeight - pa.prevHeight;
            timeline.scrollTop = Math.max(0, pa.prevTop + addedHeight);
          } else if (typeof pa.prevTop === "number") {
            timeline.scrollTop = pa.prevTop;
          }
        }
      } else if (options.scrollToBottom) {
        timeline.scrollTop = timeline.scrollHeight;
      } else if (options.scrollToTop) {
        timeline.scrollTop = 0;
      }

      messagesPagination.loading = false;
      updateMessagesPaginationControls();
    });
  }

  function matchesActiveMessageFilters(msg) {
    if (!msg) {
      return false;
    }
    if (msg.channel === "simulator" || window.HaroUiHelpers.isSimulatorSession(msg)) {
      return false;
    }
    if (messagesFilter.botId && messagesFilter.botId !== "all") {
      const msgBot = (msg.bot_id || "").trim();
      const primaryId = resolveDefaultChatBotId(currentState && currentState.settings);
      const isPrimaryMatch = messagesFilter.botId === primaryId && !msgBot;
      if (msgBot !== messagesFilter.botId && !isPrimaryMatch) {
        return false;
      }
    }
    if (messagesFilter.sessionKey !== "all" && msg.session_key !== messagesFilter.sessionKey) {
      return false;
    }
    return true;
  }

  function syncChatSessionListFromLiveMessage(msg) {
    if (!msg || !msg.session_key || msg.channel === "simulator" || window.HaroUiHelpers.isSimulatorSession(msg)) {
      return;
    }
    if (messagesFilter.botId && messagesFilter.botId !== "all") {
      const msgBot = (msg.bot_id || "").trim();
      const primaryId = resolveDefaultChatBotId(currentState && currentState.settings);
      const isPrimaryMatch = messagesFilter.botId === primaryId && !msgBot;
      if (msgBot !== messagesFilter.botId && !isPrimaryMatch) {
        return;
      }
    }
    const items = chatSessionsState.items || [];
    const target = items.find(function (s) {
      return s.session_key === msg.session_key;
    });
    const legacyCardPreview = msg.msg_type !== "image"
      ? window.HaroUiHelpers.parseLegacyKookCardContent(msg.content)
      : null;
    const preview = msg.msg_type === "image"
      ? ("[图片]" + (msg.content && msg.content.trim() && msg.content.trim() !== "【图片】" ? (" " + msg.content.trim().slice(0, 60)) : ""))
      : msg.msg_type === "mixed"
        ? ("[图文] " + String(msg.content || "").replace(/\s+/g, " ").trim().slice(0, 68))
        : (legacyCardPreview ? legacyCardPreview.previewText.slice(0, 72) : String(msg.content || "").replace(/\s+/g, " ").trim().slice(0, 72));
    if (target) {
      target.last_message_preview = preview;
      target.last_message_at = msg.created_at;
      target.updated_at = Math.max(Number(target.updated_at || 0), Number(msg.created_at || 0));
      target.last_message_sender = resolveMessageSenderDisplay(msg);
      target.is_virtual = false;
      if (activeTab === "messages") {
        renderChatSessionsList();
      }
    } else if (activeTab === "messages" && chatSessionsState.loadedOnce) {
      loadChatSessionsForActiveBot({ preserveSelection: true });
    }
  }

  /**
   * 实时 SSE 新消息局部增量处理：绝不整页推倒重绘，也不往历史日期视图误插新消息。
   * @param {Object} msg
   */
  function handleLiveMessageCreated(msg) {
    if (!msg || !msg.id || !msg.created_at) {
      return;
    }
    // 防止 HTTP 响应回调与 SSE message_created 双达时重复累加日历计数
    if (seenLiveMessageIds.has(msg.id)) {
      return;
    }
    seenLiveMessageIds.add(msg.id);
    if (seenLiveMessageIds.size > 500) {
      const oldest = seenLiveMessageIds.values().next().value;
      if (oldest !== undefined) {
        seenLiveMessageIds.delete(oldest);
      }
    }
    if (msg.direction === "out" && msg.session_key) {
      const replyBotId = (msg.bot_id || "").trim() || resolveDefaultChatBotId(currentState && currentState.settings);
      const replyScopeKey = replyBotId + "::" + msg.session_key;
      chatThinkingClearedAt[replyScopeKey] = Date.now();
      if (chatThinkingMap[replyScopeKey]) {
        delete chatThinkingMap[replyScopeKey];
        if (activeTab === "messages" && getActiveChatScopeKey() === replyScopeKey) {
          renderChatThinkingIndicator();
        }
      }
    }
    syncChatSessionListFromLiveMessage(msg);
    if (!matchesActiveMessageFilters(msg)) {
      return;
    }
    const msgDate = formatLocalDateKey(msg.created_at);
    const msgMonth = msgDate.slice(0, 7);
    const todayKey = getTodayDateKey();

    if (messagesCalendar.initialized) {
      if (!messagesCalendar.latestDate || msgDate > messagesCalendar.latestDate) {
        messagesCalendar.latestDate = msgDate;
      }
      if (!(messagesFilter.query || "").trim() && msgMonth === messagesCalendar.month) {
        messagesCalendar.daysMap[msgDate] = (messagesCalendar.daysMap[msgDate] || 0) + 1;
        if (messagesCalendar.sortedDays.indexOf(msgDate) === -1) {
          messagesCalendar.sortedDays.push(msgDate);
          messagesCalendar.sortedDays.sort();
        }
        messagesCalendar.monthTotal = (messagesCalendar.monthTotal || 0) + 1;
        updateCalendarDayCell(msgDate);
      }
    }

    if (activeTab !== "messages") {
      dirtyTabs.messages = true;
      return;
    }

    const isSearch = messagesPagination.mode === "search" || Boolean((messagesFilter.query || "").trim());
    const isContinuous = messagesPagination.mode === "continuous" && !messagesCalendar.selectedDate;
    const canAppendLive = !isSearch && !messagesPagination.hasMoreNewer && (
      isContinuous || (messagesCalendar.selectedDate === todayKey && msgDate === todayKey)
    );
    if (canAppendLive) {
      const already = messagesPagination.items.some(function (item) {
        return item.id === msg.id;
      });
      if (already) {
        return;
      }
      const timeline = el("messages-timeline");
      const list = el("messages-list");
      if (!timeline || !list) {
        return;
      }
      const wasNearBottom = timeline.scrollHeight - timeline.scrollTop - timeline.clientHeight < 80;
      const hadEmpty = list.querySelector(".empty-state");
      if (hadEmpty) {
        clearNode(list);
      }
      const prevTail = messagesPagination.items[messagesPagination.items.length - 1];
      const prevTailDate = prevTail ? (prevTail.local_date || formatLocalDateKey(prevTail.created_at)) : "";
      if (!prevTailDate || prevTailDate !== msgDate) {
        const divider = document.createElement("div");
        divider.className = "msg-date-divider";
        divider.setAttribute("data-date-divider", msgDate);
        const chip = document.createElement("span");
        chip.className = "msg-date-chip";
        chip.textContent = formatDateHeaderTitle(msgDate);
        divider.appendChild(chip);
        list.appendChild(divider);
      }
      messagesPagination.items.push(msg);
      messagesPagination.total = (messagesPagination.total || 0) + 1;
      if (messagesPagination.items.length > MAX_RENDERED_MESSAGES) {
        messagesPagination.items.shift();
        messagesPagination.hasMoreOlder = true;
        messagesPagination.trimmedNotice = true;
        const head = messagesPagination.items[0];
        messagesPagination.nextBeforeId = head ? head.id : null;
        messagesPagination.nextBeforeCreatedAt = head ? head.created_at : null;
        const firstBubble = list.querySelector(".msg-row");
        if (firstBubble && firstBubble.parentNode) {
          firstBubble.parentNode.removeChild(firstBubble);
        }
      }
      const liveHighlightTerms = getActiveBubbleHighlightTerms();
      const newRow = createMessageBubbleElement(
        msg,
        configuredBotsCount > 1 && messagesFilter.botId === "all",
        liveHighlightTerms
      );
      list.appendChild(newRow);
      applyMessageBubbleCollapsing([newRow], {
        hasHighlight: liveHighlightTerms.length > 0
      });
      if (!wasNearBottom) {
        messagesPagination.hasUnseenLiveToday = true;
      }
      updateMessagesPaginationControls();
      if (wasNearBottom) {
        scrollMessagesToBottom(true);
      }
      return;
    }

    if (msgDate === todayKey) {
      messagesPagination.hasUnseenLiveToday = true;
      updateMessagesPaginationControls();
      updateCalendarJumpControls();
    }
  }

  function renderSimulatorPreview(data) {
    const box = el("sim-recent-preview");
    if (!box) {
      return;
    }
    clearNode(box);
    const simMsgs = (data.recent_messages || []).filter(function (m) {
      return (m.chat_id || "").indexOf("sim_") === 0 || m.channel === "simulator";
    }).slice(-6).reverse();

    if (simMsgs.length === 0) {
      box.appendChild(createEmptyState("simulator", "暂无本地联调消息，发送一条即可在此实时预览回执。"));
      return;
    }

    simMsgs.forEach(function (m) {
      const row = document.createElement("div");
      row.className = "list-item";
      const main = document.createElement("div");
      main.className = "list-main";
      const t = document.createElement("div");
      t.className = "list-title";
      t.textContent = resolveMessageSessionDisplay(m) + " · " + resolveMessageSenderDisplay(m);
      const s = document.createElement("div");
      s.className = "list-sub";
      s.textContent = m.content;
      main.appendChild(t);
      main.appendChild(s);
      row.appendChild(main);
      box.appendChild(row);
    });
  }

  function renderKillSwitch(enabled) {
    const btn = el("btn-kill-switch");
    const label = el("kill-switch-label");
    if (btn) {
      btn.className = enabled ? "kill-chip kill-chip--stopped" : "kill-chip";
    }
    if (label) {
      label.textContent = enabled ? "已急停" : "运行正常";
    } else if (btn) {
      btn.textContent = enabled ? "已急停" : "运行正常";
    }
  }

  function loadState(resetEditor) {
    return apiGet("/api/state").then(function (res) {
      if (res.status_code !== 0) {
        return;
      }
      currentState = res.data;
      if (res.data.settings && res.data.settings.ui_theme) {
        const srvTheme = res.data.settings.ui_theme;
        if (lastAppliedServerTheme !== srvTheme && (srvTheme === "light" || srvTheme === "dark")) {
          lastAppliedServerTheme = srvTheme;
          applyTheme(srvTheme, false);
        }
      }
      syncSessionsPageFromState(
        res.data.sessions || [],
        res.data.sessions_total,
        res.data.sessions_has_more
      );
      renderChatBotSwitcher(res.data.settings);
      renderSkillBadges(res.data.skill_candidates || []);
      renderSidebarHarnesses(res.data.harnesses || []);
      renderKillSwitch(Boolean(res.data.kill_switch));

      if (activeTab === "tasks" || resetEditor) {
        renderTasksAndApprovals(res.data);
        dirtyTabs.tasks = false;
      } else {
        dirtyTabs.tasks = true;
      }
      if (activeTab === "memory" || resetEditor) {
        renderMemoryAndSkills(res.data, resetEditor);
        dirtyTabs.memory = false;
      } else {
        dirtyTabs.memory = true;
      }
      let chatInitPromise = null;
      if (activeTab === "messages") {
        const needChatReload = resetEditor
          || !chatSessionsState.loadedOnce
          || chatSessionsState.botId !== (messagesFilter.botId || "");
        if (needChatReload) {
          chatInitPromise = ensureChatWorkbenchLoaded(resetEditor);
        }
        dirtyTabs.messages = false;
      } else {
        dirtyTabs.messages = true;
      }
      if (activeTab === "simulator" || resetEditor) {
        renderSimulatorPreview(res.data);
        dirtyTabs.simulator = false;
      } else {
        dirtyTabs.simulator = true;
      }
      if (activeTab === "bots" || resetEditor) {
        renderPreferencesSection(res.data.settings, resetEditor);
      } else {
        dirtyTabs.bots = true;
      }

      const bots = (res.data.settings && res.data.settings.bots) || [];
      renderBotList();
      if (botsSubView === "detail" && bots.length > 0 && selectedBotId) {
        const found = bots.find(function (b) {
          return b.id === selectedBotId;
        });
        if (found) {
          const renameOpen = Boolean(el("bot-rename-modal") && !el("bot-rename-modal").classList.contains("hidden"));
          if (
            resetEditor
            || (
              !window.HaroUiHelpers.isBotDraftDirty(botDraftBaselineSig, botDraft)
              && !ruleModalState.open
              && !permModalState.open
              && !channelModalState.open
              && !renameOpen
              && !activeFloatingMenu
            )
          ) {
            selectBot(found, { resetSubTab: false });
          } else {
            updateBotDirtyBadge();
          }
        }
      } else if (botsSubView === "detail" && !botDraft) {
        setBotsSubView("list");
      }
      if (activeTab === "bots") {
        setBotsSubView(botsSubView);
      }
      maybeOpenFirstBotOnboarding(bots);
      return chatInitPromise;
    }).catch(function () {
      el("brand-status-text").textContent = "等待本地服务启动...";
    });
  }

  function saveCurrentBot() {
    if (!botDraft) {
      return;
    }
    const helpers = window.HaroUiHelpers;
    syncBotDraftFromInputs();

    const orchModel = helpers.normalizeModelToken(botDraft.orchestrator_model);
    const orchEffort = helpers.normalizeModelToken(botDraft.orchestrator_reasoning_effort);
    const workerModel = helpers.normalizeModelToken(botDraft.default_worker_model);
    const workerEffort = helpers.normalizeModelToken(botDraft.default_worker_reasoning_effort);

    if (customModelExpanded.orch && !syncCustomModelError(el("orch-model-custom-error"), orchModel, true)) {
      setBotDetailSubTab("routing");
      if (el("orch-model-custom-input")) {
        el("orch-model-custom-input").focus();
      }
      showToast("请填写对话模型的名称，或改选列表中的模型");
      return;
    }
    if (!helpers.isValidModelToken(orchModel)) {
      setBotDetailSubTab("routing");
      syncCustomModelError(el("orch-model-custom-error"), orchModel, false);
      showToast("对话模型名称格式不合法，请修正后再保存");
      return;
    }
    if (customModelExpanded.worker && !syncCustomModelError(el("worker-model-custom-error"), workerModel, true)) {
      setBotDetailSubTab("routing");
      if (el("worker-model-custom-input")) {
        el("worker-model-custom-input").focus();
      }
      showToast("请填写任务模型的名称，或改选列表中的模型");
      return;
    }
    if (!helpers.isValidModelToken(workerModel)) {
      setBotDetailSubTab("routing");
      syncCustomModelError(el("worker-model-custom-error"), workerModel, false);
      showToast("任务模型名称格式不合法，请修正后再保存");
      return;
    }

    const rules = botDraft.routing_rules || [];
    for (let i = 0; i < rules.length; i += 1) {
      const ruleModel = helpers.normalizeModelToken(rules[i].target_model);
      if (!helpers.isValidModelToken(ruleModel)) {
        setBotDetailSubTab("routing");
        showToast("分流规则「" + (rules[i].name || ("第 " + (i + 1) + " 条")) + "」的模型名称格式不合法");
        return;
      }
    }

    const workspaceRoot = el("bot-workspace-root") ? el("bot-workspace-root").value.trim() : "";
    const activeOverrides = getActiveBotOverrides();
    const orchOverride = activeOverrides.orchOverride;
    const tasksOverride = activeOverrides.tasksOverride;
    const repoOverride = activeOverrides.repoOverride;
    if (!workspaceRoot && (!orchOverride || !tasksOverride)) {
      setBotDetailSubTab("workspace");
      showToast("请先选定工作空间总目录");
      if (el("bot-workspace-root")) {
        el("bot-workspace-root").focus();
      }
      return;
    }

    const saveBtn = el("btn-save-bot");
    if (saveBtn) {
      saveBtn.disabled = true;
    }
    syncLegacyBotFieldsFromChannels();
    const cleanPermGroups = (botDraft.permission_groups || []).map(function (g) {
      const isSuper = Boolean(g.is_super_admin);
      const allowSpawn = isSuper || Boolean(g.allow_spawn_task);
      const readonlyOnly = isSuper ? false : (!allowSpawn ? true : Boolean(g.readonly_only));
      return {
        id: String(g.id || "").trim(),
        name: String(g.name || "").trim() || "未命名权限组",
        is_super_admin: isSuper,
        allow_spawn_task: allowSpawn,
        readonly_only: readonlyOnly,
        custom_rules: helpers.normalizeCustomPermissionRules(g.custom_rules),
        description: String(g.description || "").trim()
      };
    });
    const cleanChannels = (botDraft.channels || []).map(function (ch) {
      const isTg = ch.channel === "telegram";
      const isKook = ch.channel === "kook";
      return {
        id: String(ch.id || "").trim(),
        name: String(ch.name || "").trim() || channelName(ch.channel || "wecom"),
        channel: ch.channel || "wecom",
        enabled: Boolean(ch.enabled),
        app_id: (isTg || isKook || ch.channel === "discord") ? "" : String(ch.app_id || "").trim(),
        secret: String(ch.secret || "").trim(),
        proxy_url: ["telegram", "discord", "slack"].includes(ch.channel) ? String(ch.proxy_url || "").trim() : "",
        bot_username: isTg
          ? String(ch.bot_username || "").trim().replace(/^@+/, "")
          : String(ch.bot_username || "").trim(),
        default_permission_group_id: String(ch.default_permission_group_id || "guest").trim(),
        window_configs: (ch.window_configs || []).map(function (wc) {
          return {
            session_key: String(wc.session_key || "").trim(),
            permission_group_id: wc.permission_group_id ? String(wc.permission_group_id).trim() : null,
            reply_mode: wc.reply_mode ? String(wc.reply_mode).trim() : null
          };
        }).filter(function (wc) {
          return Boolean(wc.session_key);
        })
      };
    });
    const payload = {
      id: botDraft.id,
      name: (botDraft.name || "").trim() || "未命名机器人",
      channel: botDraft.channel,
      enabled: Boolean(botDraft.enabled),
      app_id: (botDraft.app_id || "").trim(),
      secret: (botDraft.secret || "").trim(),
      owner_user_ids: Array.isArray(botDraft.owner_user_ids) ? botDraft.owner_user_ids : [],
      orchestrator_harness: botDraft.orchestrator_harness,
      orchestrator_model: orchModel || null,
      orchestrator_reasoning_effort: orchEffort || null,
      workspace_root: workspaceRoot,
      orchestrator_workspace: orchOverride,
      default_worker_harness: botDraft.default_worker_harness,
      default_worker_model: workerModel || null,
      default_worker_reasoning_effort: workerEffort || null,
      tasks_workspace_root: tasksOverride,
      repositories_root: repoOverride,
      routing_rules: rules.map(function (r) {
        const rm = helpers.normalizeModelToken(r.target_model);
        const re = helpers.normalizeModelToken(r.target_reasoning_effort);
        return {
          id: r.id || ("rule-" + Date.now()),
          name: String(r.name || "").trim() || "未命名规则",
          keywords: Array.isArray(r.keywords) ? r.keywords : [],
          target_harness: r.target_harness || "codex",
          target_model: rm || null,
          target_reasoning_effort: re || null,
          enabled: r.enabled !== false
        };
      }),
      channels: cleanChannels,
      channels_initialized: true,
      permission_groups: cleanPermGroups
    };

    apiPost("/api/bots/save", payload)
      .then(function (res) {
        if (res.status_code === 0) {
          selectedBotId = res.data.bot_id;
          const prefix = selectedBotId + ":";
          Object.keys(channelWindowsCache).forEach(function (k) {
            if (k.indexOf(prefix) === 0) {
              delete channelWindowsCache[k];
            }
          });
          Object.keys(telegramInlineFeedback).forEach(function (k) {
            if (k.indexOf(prefix) === 0) {
              delete telegramInlineFeedback[k];
            }
          });
          resetSecretInputVisibility(el("ch-tg-token-input"), el("btn-ch-tg-toggle-token"));
          showToast("机器人配置已保存到本地并生效");
          return loadState(true);
        }
        showToast("保存失败：" + res.status_msg);
        return null;
      })
      .catch(function (err) {
        showToast("保存机器人配置失败：" + ((err && err.message) ? err.message : "网络错误"));
      })
      .finally(function () {
        if (saveBtn) {
          saveBtn.disabled = false;
        }
      });
  }

  /**
   * 读取用户是否已在本地点击「稍后再说」跳过首次启动引导。
   * @returns {boolean}
   */
  function readOnboardingSkipped() {
    const key = window.HaroUiHelpers.ONBOARDING_SKIPPED_STORAGE_KEY;
    try {
      return window.localStorage.getItem(key) === "1";
    } catch (_) {
      return false;
    }
  }

  /**
   * 写入或清除首次启动引导的本地跳过标记。
   * @param {boolean} skipped
   */
  function writeOnboardingSkipped(skipped) {
    const key = window.HaroUiHelpers.ONBOARDING_SKIPPED_STORAGE_KEY;
    try {
      if (skipped) {
        window.localStorage.setItem(key, "1");
      } else {
        window.localStorage.removeItem(key);
      }
    } catch (_) {
      // 受限环境忽略 localStorage 写入异常
    }
  }

  /**
   * 创建 0 机器人状态下「聊天」主区域的空态引导卡片，保留随时可点击的「创建第一个机器人」入口。
   * @returns {HTMLElement}
   */
  function createZeroBotChatEmptyState() {
    const wrap = document.createElement("div");
    wrap.id = "chat-zero-bot-empty";
    wrap.className = "chat-zero-bot-empty";

    const logoBox = document.createElement("div");
    logoBox.className = "chat-zero-bot-logo";
    logoBox.setAttribute("aria-hidden", "true");
    const img = document.createElement("img");
    img.src = "/haro-logo.svg";
    img.alt = "";
    logoBox.appendChild(img);

    const title = document.createElement("h3");
    title.className = "chat-zero-bot-title";
    title.textContent = "还没有机器人";

    const desc = document.createElement("p");
    desc.className = "chat-zero-bot-desc";
    desc.textContent = "创建一个纯本地机器人，无需接入企微或 Telegram，建好即可在 Haro 应用内直接聊天。";

    const btn = document.createElement("button");
    btn.id = "btn-chat-empty-create-bot";
    btn.type = "button";
    btn.className = "btn btn-primary chat-zero-bot-cta";
    btn.textContent = "创建第一个机器人";
    btn.addEventListener("click", function () {
      openFirstBotOnboardingModal();
    });

    wrap.appendChild(logoBox);
    wrap.appendChild(title);
    wrap.appendChild(desc);
    wrap.appendChild(btn);
    return wrap;
  }

  /**
   * 在首次引导弹窗内展示或清除表单校验/接口错误提示。
   * @param {string} msg
   */
  function setOnboardingFormError(msg) {
    const errEl = el("onboarding-form-error");
    if (!errEl) {
      return;
    }
    const clean = String(msg || "").trim();
    errEl.textContent = clean;
    errEl.classList.toggle("hidden", !clean);
  }

  /**
   * 根据当前 onboardingModalState 刷新首次引导向导中的引擎、模型、探测提示与可选渠道区域。
   */
  function renderOnboardingModal() {
    if (!onboardingModalState.open) {
      return;
    }
    const helpers = window.HaroUiHelpers;
    const harnesses = (currentState && currentState.harnesses) || [];
    const harnessInfo = helpers.findHarnessInfo(harnesses, onboardingModalState.harness);
    const resolved = helpers.resolveModelAndEffortOptions(
      harnessInfo,
      onboardingModalState.model,
      "",
      onboardingModalState.harness,
      "orchestrator"
    );
    const cleanModel = helpers.normalizeModelToken(onboardingModalState.model);
    const showCustom = Boolean(onboardingModalState.customMode || resolved.isCustomModel);

    const harnessValEl = el("onboarding-harness-value");
    if (harnessValEl) {
      harnessValEl.textContent = helpers.formatHarnessShortName(harnesses, onboardingModalState.harness);
    }
    const modelValEl = el("onboarding-model-value");
    if (modelValEl) {
      modelValEl.textContent = resolveModelTriggerLabel(resolved, cleanModel, showCustom);
    }

    const customWrap = el("onboarding-custom-model-wrap");
    const customInput = el("onboarding-custom-model-input");
    if (customWrap) {
      customWrap.classList.toggle("hidden", !showCustom);
    }
    if (customInput && document.activeElement !== customInput) {
      customInput.value = cleanModel;
    }

    const statusEl = el("onboarding-harness-status");
    if (statusEl) {
      const anyAvailable = harnesses.some(function (h) { return Boolean(h && h.available); });
      if (harnessInfo && harnessInfo.available) {
        statusEl.textContent = "✓ 已自动探测到本机可用引擎「" + helpers.formatHarnessShortName(harnesses, onboardingModalState.harness) + "」，建好即可直接聊天";
        statusEl.className = "onboarding-field-hint onboarding-field-hint--ok";
      } else if (anyAvailable) {
        statusEl.textContent = "当前所选引擎未就绪，可切换其他本机可用引擎，或稍后在「环境」中完成安装";
        statusEl.className = "onboarding-field-hint";
      } else if (harnesses.length > 0) {
        statusEl.textContent = "暂未探测到已安装的本机引擎，仍可先创建机器人，稍后在「环境」查看安装指引";
        statusEl.className = "onboarding-field-hint";
      } else {
        statusEl.textContent = "正在探测本机可用的 AI 引擎...";
        statusEl.className = "onboarding-field-hint";
      }
    }

    const chToggle = el("onboarding-channel-toggle");
    const chBadge = el("onboarding-channel-badge");
    const chPanel = el("onboarding-channel-panel");
    const wecomFields = el("onboarding-ch-wecom-fields");
    const tgFields = el("onboarding-ch-tg-fields");
    if (chToggle) {
      chToggle.checked = Boolean(onboardingModalState.attachChannel);
    }
    if (chBadge) {
      chBadge.textContent = onboardingModalState.attachChannel ? "将同步接入" : "默认不接入";
      chBadge.className = "onboarding-channel-badge" + (onboardingModalState.attachChannel ? " onboarding-channel-badge--active" : "");
    }
    if (chPanel) {
      chPanel.classList.toggle("hidden", !onboardingModalState.attachChannel);
    }
    document.querySelectorAll("#onboarding-channel-kind-picker [data-onboarding-ch]").forEach(function (btn) {
      const isActive = btn.getAttribute("data-onboarding-ch") === onboardingModalState.channelKind;
      btn.classList.toggle("is-active", isActive);
      btn.setAttribute("aria-checked", isActive ? "true" : "false");
    });
    if (wecomFields) {
      wecomFields.classList.toggle("hidden", onboardingModalState.channelKind !== "wecom");
    }
    if (tgFields) {
      tgFields.classList.toggle("hidden", onboardingModalState.channelKind !== "telegram");
    }

    const submitting = Boolean(onboardingModalState.submitting);
    const submitBtn = el("btn-onboarding-submit");
    const skipBtn = el("btn-onboarding-skip");
    if (submitBtn) {
      submitBtn.disabled = submitting;
      submitBtn.textContent = submitting ? "正在创建..." : "创建并开始聊天";
    }
    if (skipBtn) {
      skipBtn.disabled = submitting;
    }
    [
      "onboarding-bot-name",
      "btn-onboarding-harness",
      "btn-onboarding-model",
      "onboarding-custom-model-input",
      "onboarding-channel-toggle",
      "onboarding-wecom-appid",
      "onboarding-wecom-secret",
      "onboarding-tg-token",
      "onboarding-tg-proxy"
    ].forEach(function (id) {
      const node = el(id);
      if (node) {
        node.disabled = submitting;
      }
    });
    document.querySelectorAll("#onboarding-channel-kind-picker [data-onboarding-ch]").forEach(function (btn) {
      btn.disabled = submitting;
    });
  }

  /**
   * 打开「首次引导创建机器人」向导弹窗，自动填充默认名称与本机探测到的可用引擎/模型，默认收起外部渠道。
   */
  function openFirstBotOnboardingModal() {
    const modal = el("first-bot-onboarding-modal");
    if (!modal) {
      return;
    }
    const helpers = window.HaroUiHelpers;
    const harnesses = (currentState && currentState.harnesses) || [];
    const picked = helpers.pickDefaultOnboardingHarnessAndModel(harnesses);

    onboardingModalState = {
      open: true,
      submitting: false,
      harness: picked.harness,
      model: picked.model,
      customMode: false,
      userTouchedEngine: false,
      attachChannel: false,
      channelKind: "wecom"
    };

    const nameInput = el("onboarding-bot-name");
    if (nameInput) {
      nameInput.value = helpers.DEFAULT_ONBOARDING_BOT_NAME;
    }
    if (el("onboarding-custom-model-input")) {
      el("onboarding-custom-model-input").value = "";
    }
    if (el("onboarding-wecom-appid")) {
      el("onboarding-wecom-appid").value = "";
    }
    if (el("onboarding-wecom-secret")) {
      el("onboarding-wecom-secret").value = "";
    }
    if (el("onboarding-tg-token")) {
      el("onboarding-tg-token").value = "";
    }
    if (el("onboarding-tg-proxy")) {
      el("onboarding-tg-proxy").value = "";
    }
    resetSecretInputVisibility(el("onboarding-wecom-secret"), el("btn-onboarding-toggle-wecom-secret"));
    resetSecretInputVisibility(el("onboarding-tg-token"), el("btn-onboarding-toggle-tg-token"));
    setOnboardingFormError("");

    modal.classList.remove("hidden");
    renderOnboardingModal();

    if (nameInput) {
      nameInput.focus();
      nameInput.select();
    }

    // 若首次冷启动时缓存探测尚为空，后台静默触发一次探测以便自动选中可用引擎
    if (harnesses.length === 0) {
      apiGet("/api/harnesses").then(function (res) {
        if (res && res.status_code === 0 && res.data && Array.isArray(res.data.harnesses)) {
          if (currentState) {
            currentState.harnesses = res.data.harnesses;
          }
          renderSidebarHarnesses(res.data.harnesses);
          if (onboardingModalState.open && !onboardingModalState.submitting && !onboardingModalState.userTouchedEngine) {
            const nextPicked = helpers.pickDefaultOnboardingHarnessAndModel(res.data.harnesses);
            onboardingModalState.harness = nextPicked.harness;
            onboardingModalState.model = nextPicked.model;
            onboardingModalState.customMode = false;
            renderOnboardingModal();
          }
        }
      }).catch(function () {
        // 探测失败不阻断引导创建
      });
    }
  }

  /**
   * 关闭首次引导弹窗，并按调用意图决定是否持久化跳过标记或仅在本次会话内收起。
   * @param {{ markSkipped?: boolean, dismissSession?: boolean }=} opts
   */
  function closeFirstBotOnboardingModal(opts) {
    const options = opts || {};
    closeFloatingMenu();
    onboardingModalState.open = false;
    onboardingModalState.submitting = false;
    if (options.markSkipped) {
      writeOnboardingSkipped(true);
    }
    if (options.dismissSession !== false) {
      onboardingDismissedThisSession = true;
    } else {
      onboardingDismissedThisSession = false;
    }
    const modal = el("first-bot-onboarding-modal");
    if (modal) {
      modal.classList.add("hidden");
    }
    resetSecretInputVisibility(el("onboarding-wecom-secret"), el("btn-onboarding-toggle-wecom-secret"));
    resetSecretInputVisibility(el("onboarding-tg-token"), el("btn-onboarding-toggle-tg-token"));
    setOnboardingFormError("");
  }

  /**
   * 依据机器人列表决定是否自动展示首次引导；老用户（bots.length > 0）绝不弹窗。
   * @param {Array<Object>} bots
   */
  function maybeOpenFirstBotOnboarding(bots) {
    const list = Array.isArray(bots) ? bots : [];
    if (list.length > 0) {
      if (readOnboardingSkipped()) {
        writeOnboardingSkipped(false);
      }
      if (onboardingModalState.open && !onboardingModalState.submitting) {
        closeFirstBotOnboardingModal({ markSkipped: false });
      }
      return;
    }
    if (onboardingModalState.open || onboardingDismissedThisSession) {
      return;
    }
    if (window.HaroUiHelpers.shouldShowFirstBotOnboarding(list, readOnboardingSkipped())) {
      openFirstBotOnboardingModal();
    }
  }

  /**
   * 提交首次引导表单创建机器人（默认无渠道），成功后关闭弹窗并跳转到第 1 项「聊天」页选中新机器人。
   */
  function submitFirstBotOnboarding() {
    if (onboardingModalState.submitting) {
      return;
    }
    const helpers = window.HaroUiHelpers;
    const harnesses = (currentState && currentState.harnesses) || [];
    const settings = (currentState && currentState.settings) || {};
    const nameInput = el("onboarding-bot-name");
    const customInput = el("onboarding-custom-model-input");
    const modelValue = onboardingModalState.customMode && customInput
      ? customInput.value
      : onboardingModalState.model;

    const built = helpers.buildOnboardingBotPayload(
      {
        name: nameInput ? nameInput.value : "",
        harness: onboardingModalState.harness,
        model: modelValue,
        attachChannel: onboardingModalState.attachChannel,
        channelKind: onboardingModalState.channelKind,
        appId: el("onboarding-wecom-appid") ? el("onboarding-wecom-appid").value : "",
        secret: onboardingModalState.channelKind === "telegram"
          ? (el("onboarding-tg-token") ? el("onboarding-tg-token").value : "")
          : (el("onboarding-wecom-secret") ? el("onboarding-wecom-secret").value : ""),
        proxyUrl: el("onboarding-tg-proxy") ? el("onboarding-tg-proxy").value : ""
      },
      settings,
      harnesses
    );

    if (!built.ok) {
      setOnboardingFormError(built.error);
      if (!String(nameInput ? nameInput.value : "").trim() && nameInput) {
        nameInput.focus();
      }
      return;
    }

    setOnboardingFormError("");
    onboardingModalState.submitting = true;
    renderOnboardingModal();

    apiPost("/api/bots/save", built.payload)
      .then(function (res) {
        if (!res || res.status_code !== 0) {
          onboardingModalState.submitting = false;
          renderOnboardingModal();
          setOnboardingFormError("创建失败：" + ((res && res.status_msg) || "服务返回异常"));
          return null;
        }
        const createdBotId = (res.data && res.data.bot_id) ? res.data.bot_id : "";
        if (currentState && res.data && res.data.settings) {
          currentState.settings = res.data.settings;
        }
        writeOnboardingSkipped(false);
        closeFirstBotOnboardingModal({ markSkipped: false, dismissSession: false });

        selectedBotId = createdBotId;
        messagesFilter.botId = createdBotId || "all";
        messagesFilter.sessionKey = "all";
        messagesFilter.query = "";
        messagesCalendar.selectedDate = "";
        chatSessionsState.loadedOnce = false;
        chatSessionsState.botId = "";

        switchTab("messages");
        showToast("已创建机器人「" + built.payload.name + "」，现在可以直接开始聊天");
        return loadState(true).then(function () {
          if (createdBotId && messagesFilter.botId !== createdBotId) {
            switchChatBotScope(createdBotId);
          }
          const composer = el("chat-composer-input");
          const ownerFoot = el("chat-footer-owner");
          if (composer && ownerFoot && !ownerFoot.classList.contains("hidden")) {
            composer.focus();
          }
        });
      })
      .catch(function (err) {
        onboardingModalState.submitting = false;
        renderOnboardingModal();
        setOnboardingFormError("创建机器人失败：" + ((err && err.message) ? err.message : "网络错误"));
      });
  }

  function bindEvents() {
    document.querySelectorAll(".nav-item").forEach(function (btn) {
      btn.addEventListener("click", function () {
        switchTab(btn.getAttribute("data-tab"));
      });
    });

    document.querySelectorAll("[data-theme-choice]").forEach(function (btn) {
      btn.addEventListener("click", function () {
        const next = btn.getAttribute("data-theme-choice");
        lastAppliedServerTheme = next;
        applyTheme(next, true);
        showToast(next === "dark" ? "已切换深色模式" : "已切换浅色模式");
      });
    });

    el("btn-refresh").addEventListener("click", function () {
      loadState(true).then(function () {
        showToast("已刷新最新状态");
      });
    });

    el("btn-probe-harnesses").addEventListener("click", function () {
      refreshHarnessCatalog(el("btn-probe-harnesses"));
    });

    if (el("btn-refresh-harness-models")) {
      el("btn-refresh-harness-models").addEventListener("click", function () {
        refreshHarnessCatalog(el("btn-refresh-harness-models"));
      });
    }

    if (el("btn-open-maintenance")) {
      el("btn-open-maintenance").addEventListener("click", function () {
        setBotsSubView("maintenance");
        if (localAccessToken) {
          loadMaintenanceStatus(false);
        }
      });
    }

    if (el("btn-back-from-maintenance")) {
      el("btn-back-from-maintenance").addEventListener("click", function () {
        setBotsSubView("list");
        renderBotList();
      });
    }

    if (el("btn-back-to-bots")) {
      el("btn-back-to-bots").addEventListener("click", requestBackToBotsOverview);
    }

    document.querySelectorAll(".bot-subtab-btn").forEach(function (btn) {
      btn.addEventListener("click", function () {
        syncBotDraftFromInputs();
        setBotDetailSubTab(btn.getAttribute("data-bot-subtab"));
      });
    });

    function bindRoleModelEvents(prefix, harnessField, modelField, effortField, customKey) {
      const harnessBtn = el("btn-" + prefix + "-harness");
      const modelBtn = el("btn-" + prefix + "-model");
      const effortBtn = el("btn-" + prefix + "-effort");
      const customInput = el(prefix + "-model-custom-input");
      const customErr = el(prefix + "-model-custom-error");
      const helpers = window.HaroUiHelpers;
      const roleName = prefix === "orch" ? "orchestrator" : "worker";

      function refreshThisRole() {
        renderRoleModelControls({
          prefix: prefix,
          harnessKind: botDraft[harnessField],
          modelValue: botDraft[modelField],
          effortValue: botDraft[effortField],
          customKey: customKey,
          role: roleName
        });
        updateBotDirtyBadge();
      }

      if (harnessBtn) {
        harnessBtn.addEventListener("click", function () {
          if (!botDraft) {
            return;
          }
          openToolMenu(harnessBtn, botDraft[harnessField], function (nextKind) {
            if (botDraft[harnessField] !== nextKind) {
              botDraft[harnessField] = nextKind;
              botDraft[modelField] = "";
              botDraft[effortField] = "";
              customModelExpanded[customKey] = false;
            }
            refreshThisRole();
          });
        });
      }

      if (modelBtn) {
        modelBtn.addEventListener("click", function () {
          if (!botDraft) {
            return;
          }
          openModelMenu(modelBtn, {
            harnessKind: botDraft[harnessField],
            modelValue: botDraft[modelField],
            effortValue: botDraft[effortField],
            customMode: customModelExpanded[customKey],
            role: roleName,
            onSelectPreset: function (modelId) {
              botDraft[modelField] = modelId;
              customModelExpanded[customKey] = false;
              const hInfo = helpers.findHarnessInfo((currentState && currentState.harnesses) || [], botDraft[harnessField]);
              const nextResolved = helpers.resolveModelAndEffortOptions(hInfo, botDraft[modelField], botDraft[effortField], botDraft[harnessField], roleName);
              if (nextResolved.effortLocked) {
                botDraft[effortField] = "";
              }
              refreshThisRole();
            },
            onSelectCustom: function () {
              customModelExpanded[customKey] = true;
              refreshThisRole();
              if (customInput) {
                customInput.focus();
                customInput.select();
              }
            }
          });
        });
      }

      if (customInput) {
        customInput.addEventListener("input", function () {
          if (!botDraft) {
            return;
          }
          customModelExpanded[customKey] = true;
          const val = customInput.value;
          syncCustomModelError(customErr, val, false);
          botDraft[modelField] = helpers.normalizeModelToken(val);
          const hInfo = helpers.findHarnessInfo((currentState && currentState.harnesses) || [], botDraft[harnessField]);
          const nextResolved = helpers.resolveModelAndEffortOptions(hInfo, botDraft[modelField], botDraft[effortField], botDraft[harnessField], roleName);
          if (nextResolved.effortLocked) {
            botDraft[effortField] = "";
          }
          refreshThisRole();
        });
      }

      if (effortBtn) {
        effortBtn.addEventListener("click", function () {
          if (!botDraft || effortBtn.disabled) {
            return;
          }
          openEffortMenu(effortBtn, {
            harnessKind: botDraft[harnessField],
            modelValue: botDraft[modelField],
            effortValue: botDraft[effortField],
            role: roleName,
            onSelect: function (effortId) {
              botDraft[effortField] = effortId;
              refreshThisRole();
            }
          });
        });
      }
    }

    bindRoleModelEvents("orch", "orchestrator_harness", "orchestrator_model", "orchestrator_reasoning_effort", "orch");
    bindRoleModelEvents("worker", "default_worker_harness", "default_worker_model", "default_worker_reasoning_effort", "worker");

    if (el("btn-bot-more-menu")) {
      el("btn-bot-more-menu").addEventListener("click", function () {
        if (!botDraft) {
          return;
        }
        const bots = (currentState && currentState.settings && currentState.settings.bots) || [];
        const isExisting = bots.some(function (b) {
          return b.id === botDraft.id;
        });
        const online = isBotOnline(botDraft);
        const chCount = Array.isArray(botDraft.channels) ? botDraft.channels.length : 1;
        const statusText = botDraft.channel !== "wecom"
          ? (channelName(botDraft.channel) + " · 架构预留")
          : (online ? ("企业微信 · 在线" + (chCount > 1 ? ("（" + chCount + " 渠道）") : "")) : (botDraft.enabled ? "企业微信 · 等待连接" : "企业微信 · 已暂停"));

        const items = [
          { staticText: statusText },
          { divider: true },
          {
            label: "重命名机器人",
            onSelect: openBotRenameModal
          },
          { divider: true }
        ];
        if (isExisting && bots.length > 1) {
          items.push({
            label: "删除机器人",
            danger: true,
            onSelect: requestDeleteCurrentBot
          });
        } else {
          items.push({
            label: isExisting ? "删除机器人（至少保留 1 个）" : "未保存的新草稿",
            disabled: true
          });
        }
        openFloatingMenu(el("btn-bot-more-menu"), {
          role: "menu",
          alignRight: true,
          minWidth: 196,
          items: items
        });
      });
    }

    // 全局拦截桌面端外部 http(s) 超链接，交由操作系统默认浏览器打开；内部路由、锚点与下载链接保持原行为
    document.addEventListener("click", function (ev) {
      if (!ev || ev.defaultPrevented || ev.button !== 0) {
        return;
      }
      const targetEl = ev.target && typeof ev.target.closest === "function"
        ? ev.target.closest("a[href]")
        : null;
      if (!targetEl || targetEl.hasAttribute("download")) {
        return;
      }
      const rawHref = targetEl.getAttribute("href");
      const helpers = window.HaroUiHelpers;
      if (!helpers || typeof helpers.classifyExternalBrowserLink !== "function") {
        return;
      }
      const classified = helpers.classifyExternalBrowserLink(rawHref, window.location.origin);
      if (classified.blocked) {
        ev.preventDefault();
        showToast("已拦截不安全协议链接");
        return;
      }
      if (!classified.isExternal || !classified.safeUrl) {
        return;
      }
      if (isTauriDesktopRuntime()) {
        ev.preventDefault();
        window.__TAURI__.core
          .invoke("open_external_url", { url: classified.safeUrl })
          .catch(function (err) {
            const msg = (err && err.message) ? err.message : String(err || "无法打开系统浏览器");
            showToast("打开外部链接失败：" + msg);
          });
      }
    });

    // Tab 2：接入渠道事件绑定
    if (el("btn-edit-channel-cred")) {
      el("btn-edit-channel-cred").addEventListener("click", function () {
        if (!botDraft || !Array.isArray(botDraft.channels)) {
          return;
        }
        const idx = botDraft.channels.findIndex(function (c) { return c.id === activeChannelId; });
        openChannelCredModal(idx >= 0 ? idx : 0);
      });
    }
    if (el("btn-delete-channel")) {
      el("btn-delete-channel").addEventListener("click", function () {
        if (!botDraft || !Array.isArray(botDraft.channels)) {
          return;
        }
        const idx = botDraft.channels.findIndex(function (c) { return c.id === activeChannelId; });
        if (idx >= 0) {
          confirmDeleteBotChannel(idx);
        }
      });
    }
    if (el("ch-panel-enabled")) {
      el("ch-panel-enabled").addEventListener("change", function () {
        const ch = getActiveBotChannel();
        if (!ch) {
          return;
        }
        ch.enabled = Boolean(el("ch-panel-enabled").checked);
        syncLegacyBotFieldsFromChannels();
        renderBotChannelsTab();
        updateBotDirtyBadge();
      });
    }
    if (el("btn-ch-default-perm")) {
      el("btn-ch-default-perm").addEventListener("click", function () {
        const ch = getActiveBotChannel();
        if (!ch) {
          return;
        }
        openPermissionGroupMenu(el("btn-ch-default-perm"), {
          allowFollowDefault: false,
          forbidSuperAdmin: true,
          selectedGroupId: ch.default_permission_group_id,
          onSelect: function (nextId) {
            if (!nextId) {
              return;
            }
            ch.default_permission_group_id = nextId;
            syncLegacyBotFieldsFromChannels();
            renderBotChannelsTab();
            renderBotPermissionsTab();
            updateBotDirtyBadge();
          }
        });
      });
    }
    if (el("btn-jump-to-permissions")) {
      el("btn-jump-to-permissions").addEventListener("click", function () {
        setBotDetailSubTab("permissions");
      });
    }
    document.querySelectorAll("#ch-windows-filter .ch-filter-btn").forEach(function (btn) {
      btn.addEventListener("click", function () {
        channelWindowsFilter.type = btn.getAttribute("data-win-filter") || "all";
        renderBotChannelsTab();
      });
    });
    if (el("ch-windows-search")) {
      el("ch-windows-search").addEventListener("input", function () {
        channelWindowsFilter.query = el("ch-windows-search").value || "";
        renderBotChannelsTab();
      });
    }
    if (el("ch-preconfig-type")) {
      el("ch-preconfig-type").addEventListener("change", renderPreconfigPermSelect);
    }
    if (el("ch-tg-token-input")) {
      el("ch-tg-token-input").addEventListener("input", function () {
        const ch = getActiveBotChannel();
        if (!ch || (ch.channel !== "telegram" && ch.channel !== "kook")) {
          return;
        }
        ch.secret = el("ch-tg-token-input").value.trim();
        syncLegacyBotFieldsFromChannels();
        updateBotDirtyBadge();
      });
    }
    if (el("ch-tg-proxy-input")) {
      el("ch-tg-proxy-input").addEventListener("input", function () {
        const ch = getActiveBotChannel();
        if (!ch || ch.channel !== "telegram") {
          return;
        }
        ch.proxy_url = el("ch-tg-proxy-input").value.trim();
        updateBotDirtyBadge();
      });
    }
    if (el("btn-ch-tg-toggle-token")) {
      el("btn-ch-tg-toggle-token").addEventListener("click", function () {
        toggleSecretInputVisibility(el("ch-tg-token-input"), el("btn-ch-tg-toggle-token"));
      });
    }
    if (el("btn-ch-tg-verify")) {
      el("btn-ch-tg-verify").addEventListener("click", function () {
        const ch = getActiveBotChannel();
        if (!ch || (ch.channel !== "telegram" && ch.channel !== "kook") || !botDraft) {
          return;
        }
        const tokVal = el("ch-tg-token-input") ? el("ch-tg-token-input").value.trim() : (ch.secret || "");
        const fbKey = String(botDraft.id || "") + ":" + String(ch.id || "");
        if (ch.channel === "kook") {
          runKookVerifyRequest({
            botId: botDraft.id,
            channelId: ch.id,
            token: tokVal,
            buttonEl: el("btn-ch-tg-verify"),
            onStart: function () {
              telegramInlineFeedback[fbKey] = { status: "testing", message: "正在调用 KOOK user/me 校验连通性..." };
              renderBotChannelsTab();
            },
            onSuccess: function (data, msg) {
              if (data && (data.display_tag || data.username)) {
                ch.bot_username = String(data.display_tag || data.username);
              }
              telegramInlineFeedback[fbKey] = { status: "ok", message: msg };
              renderBotChannelsTab();
              updateBotDirtyBadge();
            },
            onError: function (errMsg) {
              telegramInlineFeedback[fbKey] = { status: "error", message: errMsg };
              renderBotChannelsTab();
            }
          });
          return;
        }
        const proxyVal = el("ch-tg-proxy-input") ? el("ch-tg-proxy-input").value.trim() : (ch.proxy_url || "");
        runTelegramVerifyRequest({
          botId: botDraft.id,
          channelId: ch.id,
          token: tokVal,
          proxyUrl: proxyVal,
          buttonEl: el("btn-ch-tg-verify"),
          onStart: function () {
            telegramInlineFeedback[fbKey] = { status: "testing", message: "正在调用 Telegram getMe 校验连通性..." };
            renderBotChannelsTab();
          },
          onSuccess: function (data, msg) {
            if (data && data.username) {
              ch.bot_username = String(data.username).replace(/^@+/, "");
            }
            telegramInlineFeedback[fbKey] = { status: "ok", message: msg };
            renderBotChannelsTab();
            updateBotDirtyBadge();
          },
          onError: function (errMsg) {
            telegramInlineFeedback[fbKey] = { status: "error", message: errMsg };
            renderBotChannelsTab();
          }
        });
      });
    }
    if (el("btn-add-preconfig-window")) {
      el("btn-add-preconfig-window").addEventListener("click", function () {
        const ch = getActiveBotChannel();
        if (!ch || !botDraft) {
          return;
        }
        const typeEl = el("ch-preconfig-type");
        const idEl = el("ch-preconfig-id");
        const replyEl = el("ch-preconfig-reply");
        const permEl = el("ch-preconfig-perm");
        const rawId = String(idEl ? idEl.value : "").trim();
        if (!rawId) {
          showToast("请先输入账号 ID 或群 ID");
          if (idEl) {
            idEl.focus();
          }
          return;
        }
        const kind = (typeEl && typeEl.value === "group") ? "group" : "dm";
        const sessionKey = window.HaroUiHelpers.normalizeChannelSessionKey(ch.channel, kind, rawId);
        const inferredType = sessionKey.indexOf("group:") === 0 ? "group" : "dm";
        const bareId = sessionKey.replace(/^(dm|group):/, "").trim();
        if (!bareId) {
          showToast("请输入有效的账号 ID 或群 ID");
          if (idEl) {
            idEl.focus();
          }
          return;
        }
        if (bareId.indexOf("sim_") === 0 || bareId === "simulator") {
          showToast("不能把本地联调模拟账号配置到真实接入渠道");
          if (idEl) {
            idEl.focus();
          }
          return;
        }
        const permId = permEl && permEl.value ? permEl.value : null;
        if (inferredType === "group" && permId) {
          const picked = (botDraft.permission_groups || []).find(function (g) { return g.id === permId; });
          if (picked && picked.is_super_admin) {
            showToast("群聊窗口不可绑定「超级管理员」类最高权限");
            return;
          }
        }
        const replyMode = replyEl && replyEl.value ? replyEl.value : null;
        upsertChannelWindowConfig(ch, sessionKey, {
          chat_type: inferredType,
          permission_group_id: permId,
          reply_mode: replyMode
        });
        if (idEl) {
          idEl.value = "";
        }
        syncLegacyBotFieldsFromChannels();
        renderBotChannelsTab();
        renderBotPermissionsTab();
        updateBotDirtyBadge();
        showToast("已预配置窗口 " + sessionKey + "（点右上角「保存」生效）");
      });
    }

    // Tab 3：权限组与 500px 自定义规则弹窗事件绑定
    if (el("btn-add-perm-group")) {
      el("btn-add-perm-group").addEventListener("click", function () {
        openPermGroupModal(-1);
      });
    }
    if (el("perm-group-modal")) {
      el("perm-group-modal").addEventListener("click", function (ev) {
        if (ev.target === el("perm-group-modal")) {
          closePermGroupModal({ restoreOrder: true });
        }
      });
    }
    if (el("btn-perm-modal-close")) {
      el("btn-perm-modal-close").addEventListener("click", function () {
        closePermGroupModal({ restoreOrder: true });
      });
    }
    if (el("btn-perm-modal-cancel")) {
      el("btn-perm-modal-cancel").addEventListener("click", function () {
        closePermGroupModal({ restoreOrder: true });
      });
    }
    if (el("btn-perm-modal-save")) {
      el("btn-perm-modal-save").addEventListener("click", commitPermGroupModal);
    }
    if (el("perm-modal-name")) {
      el("perm-modal-name").addEventListener("input", function () {
        if (permModalState.draft) {
          permModalState.draft.name = el("perm-modal-name").value;
        }
        if (el("perm-modal-name-error") && el("perm-modal-name").value.trim()) {
          el("perm-modal-name-error").classList.add("hidden");
        }
      });
    }
    if (el("perm-modal-desc")) {
      el("perm-modal-desc").addEventListener("input", function () {
        if (permModalState.draft) {
          permModalState.draft.description = el("perm-modal-desc").value;
        }
      });
    }
    if (el("perm-modal-allow-spawn")) {
      el("perm-modal-allow-spawn").addEventListener("change", function () {
        if (!permModalState.draft || permModalState.draft.is_super_admin) {
          return;
        }
        permModalState.draft.allow_spawn_task = Boolean(el("perm-modal-allow-spawn").checked);
        if (!permModalState.draft.allow_spawn_task) {
          permModalState.draft.readonly_only = true;
        }
        renderPermGroupModal();
      });
    }
    if (el("perm-modal-readonly-only")) {
      el("perm-modal-readonly-only").addEventListener("change", function () {
        if (!permModalState.draft || permModalState.draft.is_super_admin) {
          return;
        }
        permModalState.draft.readonly_only = Boolean(el("perm-modal-readonly-only").checked);
        renderPermGroupModal();
      });
    }
    if (el("perm-modal-rule-input")) {
      el("perm-modal-rule-input").addEventListener("keydown", function (ev) {
        if (ev.key === "Enter") {
          ev.preventDefault();
          appendPermModalCustomRule();
        }
      });
    }
    if (el("btn-perm-add-rule")) {
      el("btn-perm-add-rule").addEventListener("click", function () {
        appendPermModalCustomRule();
      });
    }
    document.querySelectorAll("[data-perm-preset]").forEach(function (btn) {
      btn.addEventListener("click", function () {
        appendPermModalCustomRule(btn.getAttribute("data-perm-preset") || "");
      });
    });
    if (el("btn-perm-modal-more")) {
      el("btn-perm-modal-more").addEventListener("click", function () {
        if (!botDraft || !permModalState.open || permModalState.editIndex < 0) {
          return;
        }
        const groups = botDraft.permission_groups || [];
        const idx = permModalState.editIndex;
        openFloatingMenu(el("btn-perm-modal-more"), {
          role: "menu",
          alignRight: true,
          minWidth: 148,
          items: [
            {
              label: "上移",
              disabled: idx <= 0,
              onSelect: function () {
                if (idx <= 0) {
                  return;
                }
                const item = botDraft.permission_groups[idx];
                botDraft.permission_groups[idx] = botDraft.permission_groups[idx - 1];
                botDraft.permission_groups[idx - 1] = item;
                permModalState.editIndex = idx - 1;
                permModalState.reordered = true;
                renderBotPermissionsTab();
                updateBotDirtyBadge();
                showToast("已上移权限组顺序");
              }
            },
            {
              label: "下移",
              disabled: idx >= groups.length - 1,
              onSelect: function () {
                if (idx >= botDraft.permission_groups.length - 1) {
                  return;
                }
                const item = botDraft.permission_groups[idx];
                botDraft.permission_groups[idx] = botDraft.permission_groups[idx + 1];
                botDraft.permission_groups[idx + 1] = item;
                permModalState.editIndex = idx + 1;
                permModalState.reordered = true;
                renderBotPermissionsTab();
                updateBotDirtyBadge();
                showToast("已下移权限组顺序");
              }
            },
            { divider: true },
            {
              label: "删除权限组",
              danger: true,
              onSelect: deleteEditingPermGroup
            }
          ]
        });
      });
    }

    // 接入渠道凭证弹窗事件绑定
    if (el("channel-cred-modal")) {
      el("channel-cred-modal").addEventListener("click", function (ev) {
        if (ev.target === el("channel-cred-modal")) {
          closeChannelCredModal();
        }
      });
    }
    if (el("btn-ch-modal-cancel")) {
      el("btn-ch-modal-cancel").addEventListener("click", closeChannelCredModal);
    }
    if (el("btn-ch-modal-save")) {
      el("btn-ch-modal-save").addEventListener("click", commitChannelCredModal);
    }
    if (el("ch-modal-name")) {
      el("ch-modal-name").addEventListener("input", function () {
        if (channelModalState.draft) {
          channelModalState.draft.name = el("ch-modal-name").value;
        }
      });
    }
    if (el("ch-modal-appid")) {
      el("ch-modal-appid").addEventListener("input", function () {
        if (channelModalState.draft) {
          channelModalState.draft.app_id = el("ch-modal-appid").value;
        }
      });
    }
    if (el("ch-modal-secret")) {
      el("ch-modal-secret").addEventListener("input", function () {
        if (channelModalState.draft) {
          channelModalState.draft.secret = el("ch-modal-secret").value;
        }
      });
    }
    if (el("ch-modal-proxy")) {
      el("ch-modal-proxy").addEventListener("input", function () {
        if (channelModalState.draft) {
          channelModalState.draft.proxy_url = el("ch-modal-proxy").value;
        }
      });
    }
    if (el("btn-ch-modal-toggle-secret")) {
      el("btn-ch-modal-toggle-secret").addEventListener("click", function () {
        toggleSecretInputVisibility(el("ch-modal-secret"), el("btn-ch-modal-toggle-secret"));
      });
    }
    if (el("btn-ch-modal-tg-verify")) {
      el("btn-ch-modal-tg-verify").addEventListener("click", function () {
        if (!channelModalState.open || !channelModalState.draft || !botDraft) {
          return;
        }
        const d = channelModalState.draft;
        const tokVal = el("ch-modal-secret") ? el("ch-modal-secret").value.trim() : (d.secret || "");
        if (d.channel === "discord" || d.channel === "slack") {
          const testedKind = d.channel;
          const button = el("btn-ch-modal-tg-verify"); button.disabled = true;
          channelModalState.verifyFeedback = {status: "testing", message: "Testing connection… / 正在测试连接"};
          const payload = {bot_id: botDraft.id || "", channel_id: channelModalState.editIndex >= 0 ? d.id : "", bot_token: tokVal, app_token: el("ch-modal-appid").value.trim(), proxy_url: el("ch-modal-proxy").value.trim()};
          apiPost("/api/channels/" + d.channel + "/verify", payload).then(function (res) {
            if (!res || res.status_code !== 0) throw new Error(res && res.status_msg || "Connection failed");
            if (channelModalState.draft !== d || d.channel !== testedKind) return;
            const data = res.data || res; d.bot_username = data.username || "";
            channelModalState.verifyFeedback = {status: "ok", message: (data.username || "Connected") + " · " + (data.warning || "")};
          }).catch(function (e) {if (channelModalState.draft === d && d.channel === testedKind) channelModalState.verifyFeedback = {status:"error", message:String(e.message || e)};})
            .finally(function () {button.disabled = false; if (channelModalState.draft === d) renderChannelCredModal();});
          return;
        }

        if (d.channel === "kook") {
          runKookVerifyRequest({
            botId: botDraft.id,
            channelId: channelModalState.editIndex >= 0 ? d.id : "",
            token: tokVal,
            buttonEl: el("btn-ch-modal-tg-verify"),
            onStart: function () {
              channelModalState.verifyFeedback = { status: "testing", message: "正在测试 KOOK 连接..." };
              renderChannelCredModal();
            },
            onSuccess: function (data, msg) {
              if (data && (data.display_tag || data.username)) {
                d.bot_username = String(data.display_tag || data.username);
              }
              channelModalState.verifyFeedback = { status: "ok", message: msg };
              renderChannelCredModal();
            },
            onError: function (errMsg) {
              channelModalState.verifyFeedback = { status: "error", message: errMsg };
              renderChannelCredModal();
            }
          });
          return;
        }
        const proxyVal = el("ch-modal-proxy") ? el("ch-modal-proxy").value.trim() : (d.proxy_url || "");
        runTelegramVerifyRequest({
          botId: botDraft.id,
          channelId: channelModalState.editIndex >= 0 ? d.id : "",
          token: tokVal,
          proxyUrl: proxyVal,
          buttonEl: el("btn-ch-modal-tg-verify"),
          onStart: function () {
            channelModalState.verifyFeedback = { status: "testing", message: "正在测试连接..." };
            renderChannelCredModal();
          },
          onSuccess: function (data, msg) {
            if (data && data.username) {
              d.bot_username = String(data.username).replace(/^@+/, "");
            }
            channelModalState.verifyFeedback = { status: "ok", message: msg };
            renderChannelCredModal();
          },
          onError: function (errMsg) {
            channelModalState.verifyFeedback = { status: "error", message: errMsg };
            renderChannelCredModal();
          }
        });
      });
    }
    if (el("ch-modal-enabled")) {
      el("ch-modal-enabled").addEventListener("change", function () {
        if (channelModalState.draft) {
          channelModalState.draft.enabled = Boolean(el("ch-modal-enabled").checked);
        }
      });
    }
    if (el("btn-ch-modal-more")) {
      el("btn-ch-modal-more").addEventListener("click", function () {
        if (!botDraft || !channelModalState.open || channelModalState.editIndex < 0) {
          return;
        }
        const idx = channelModalState.editIndex;
        openFloatingMenu(el("btn-ch-modal-more"), {
          role: "menu",
          alignRight: true,
          minWidth: 148,
          items: [
            {
              label: "删除该渠道",
              danger: true,
              onSelect: function () {
                confirmDeleteBotChannel(idx);
              }
            }
          ]
        });
      });
    }

    if (el("btn-empty-add-channel")) {
      el("btn-empty-add-channel").addEventListener("click", function () {
        openChannelCredModal(-1);
      });
    }
    if (el("btn-empty-goto-chat")) {
      el("btn-empty-goto-chat").addEventListener("click", function () {
        if (!botDraft || !botDraft.id) {
          showToast("请先点击右上角「保存」，保存后即可立即在「聊天」直接对话");
          return;
        }
        const targetBotId = botDraft.id;
        switchTab("messages");
        switchChatBotScope(targetBotId);
      });
    }

    // 重命名机器人弹窗事件绑定
    if (el("bot-rename-modal")) {
      el("bot-rename-modal").addEventListener("click", function (ev) {
        if (ev.target === el("bot-rename-modal")) {
          closeBotRenameModal();
        }
      });
    }
    if (el("btn-bot-rename-cancel")) {
      el("btn-bot-rename-cancel").addEventListener("click", closeBotRenameModal);
    }
    const commitBotRename = function () {
      if (!botDraft || !el("bot-rename-input")) {
        closeBotRenameModal();
        return;
      }
      const nextName = el("bot-rename-input").value.trim();
      if (!nextName) {
        showToast("机器人名称不能为空");
        el("bot-rename-input").focus();
        return;
      }
      botDraft.name = nextName;
      closeBotRenameModal();
      renderBotPermissionsTab();
      updateBotDirtyBadge();
      showToast("已更新机器人名称（点右上角「保存」生效）");
    };
    if (el("btn-bot-rename-save")) {
      el("btn-bot-rename-save").addEventListener("click", commitBotRename);
    }
    if (el("bot-rename-input")) {
      el("bot-rename-input").addEventListener("keydown", function (ev) {
        if (ev.key === "Enter") {
          ev.preventDefault();
          commitBotRename();
        }
      });
    }

    const wsRootInput = el("bot-workspace-root");
    if (wsRootInput) {
      wsRootInput.addEventListener("input", function () {
        renderWorkspacePreview();
        updateBotDirtyBadge();
      });
    }

    document.querySelectorAll(".dir-picker-btn").forEach(function (btn) {
      btn.addEventListener("click", function () {
        const target = btn.getAttribute("data-pick-target") || "workspace_root";
        const inputId = btn.getAttribute("data-pick-input") || "bot-workspace-root";
        pickDirectoryForInput(target, inputId, btn);
      });
    });

    const resetLegacyPathsBtn = el("btn-reset-legacy-paths");
    if (resetLegacyPathsBtn) {
      resetLegacyPathsBtn.addEventListener("click", function () {
        const helpers = window.HaroUiHelpers;
        const settings = (currentState && currentState.settings) || {};
        const homeDir = settings.home_dir || "";
        const wsEl = el("bot-workspace-root");
        const curRootNorm = helpers.normalizeWorkspaceDirPath(wsEl ? wsEl.value : "", homeDir);
        const legacyWsNorm = helpers.normalizeWorkspaceDirPath("~/workspace", homeDir);
        const preferredVault =
          settings.vault_root ||
          (homeDir ? helpers.joinWorkspaceSubpath(homeDir, "haro") : "");
        if (wsEl && preferredVault && (!curRootNorm || (legacyWsNorm && curRootNorm === legacyWsNorm))) {
          wsEl.value = preferredVault;
        }
        botWorkspaceMeta.orchOverride = "";
        botWorkspaceMeta.tasksOverride = "";
        botWorkspaceMeta.repoOverride = "";
        botWorkspaceMeta.rawOrch = "";
        botWorkspaceMeta.rawTasks = "";
        botWorkspaceMeta.legacySubpaths = false;
        renderWorkspacePreview();
        updateBotDirtyBadge();
        showToast("已切换为统一便携目录派生（保存后生效）");
      });
    }

    el("btn-new-bot").addEventListener("click", function () {
      const defaults = (currentState && currentState.settings) || {};
      selectedBotId = "";
      customModelExpanded = { orch: false, worker: false };
      botDraft = {
        id: "",
        name: "新数字员工",
        channel: "wecom",
        enabled: true,
        app_id: "",
        secret: "",
        owner_user_ids: [],
        orchestrator_harness: "antigravity",
        orchestrator_model: "",
        orchestrator_reasoning_effort: "",
        workspace_root: defaults.default_workspace_root || defaults.effective_workspace_root || "",
        orchestrator_workspace: "",
        default_worker_harness: "codex",
        default_worker_model: "",
        default_worker_reasoning_effort: "",
        tasks_workspace_root: "",
        repositories_root: "",
        routing_rules: [],
        channels: [],
        channels_initialized: true,
        permission_groups: []
      };
      window.HaroUiHelpers.normalizeBotChannelsAndPermissions(botDraft);
      activeChannelId = botDraft.channels[0] ? botDraft.channels[0].id : "";
      channelWindowsFilter = { type: "all", query: "" };
      if (el("ch-windows-search")) {
        el("ch-windows-search").value = "";
      }
      setBotDetailSubTab("routing");
      setBotsSubView("detail");
      renderBotEditor();
      syncBotDraftFromInputs();
      botDraftBaselineSig = window.HaroUiHelpers.computeBotDraftSignature(botDraft);
      updateBotDirtyBadge();
      showToast("已新建纯本地机器人草稿，无需外部渠道，保存后即可应用内直聊");
    });

    el("btn-save-bot").addEventListener("click", saveCurrentBot);

    const closeToTrayToggle = el("pref-close-to-tray");
    if (closeToTrayToggle) {
      closeToTrayToggle.addEventListener("change", function () {
        const enabled = Boolean(closeToTrayToggle.checked);
        apiPost("/api/preferences", { close_to_tray: enabled }).then(function (res) {
          if (res.status_code === 0) {
            showToast(enabled ? "已开启：关闭窗口时最小化到托盘并在后台运行" : "已关闭：关闭窗口时将直接退出应用");
            loadState(false);
          } else {
            closeToTrayToggle.checked = !enabled;
            showToast("保存失败：" + res.status_msg);
          }
        }).catch(function (err) {
          closeToTrayToggle.checked = !enabled;
          showToast("保存请求失败：" + (err && err.message ? err.message : "网络错误"));
        });
      });
    }

    el("btn-save-preferences").addEventListener("click", function () {
      const payload = {
        owner_display_name: el("pref-owner-display-name").value.trim() || "主人",
        wecom_corp_id: el("pref-wecom-corp-id").value.trim(),
        wecom_corp_secret: el("pref-wecom-corp-secret").value.trim()
      };
      apiPost("/api/preferences", payload).then(function (res) {
        if (res.status_code === 0) {
          el("pref-wecom-corp-secret").value = "";
          showToast("称呼与企业微信通讯录凭证已保存");
          loadState(true);
        } else {
          showToast("保存失败：" + res.status_msg);
        }
      }).catch(function (err) {
        showToast("保存请求失败：" + (err && err.message ? err.message : "网络错误"));
      });
    });

    el("btn-clear-corp-secret").addEventListener("click", function () {
      apiPost("/api/preferences", { clear_wecom_corp_secret: true }).then(function (res) {
        if (res.status_code === 0) {
          el("pref-wecom-corp-secret").value = "";
          showToast("已清空本地保存的自建应用密钥");
          loadState(true);
        } else {
          showToast("操作失败：" + res.status_msg);
        }
      });
    });

    el("btn-sync-contacts").addEventListener("click", function () {
      apiPost("/api/contacts/sync", { force: false }).then(function (res) {
        if (res.status_code === 0) {
          const d = res.data || {};
          showToast("已检查 " + (d.checked || 0) + " 条记录，同步更新 " + (d.updated || 0) + " 位联系人/群聊真名");
          loadState(false);
        } else {
          showToast(res.status_msg || "同步失败");
        }
      }).catch(function (err) {
        showToast("同步请求失败：" + (err && err.message ? err.message : "网络错误"));
      });
    });

    el("btn-maintenance-refresh").addEventListener("click", function () {
      const btn = el("btn-maintenance-refresh");
      btn.disabled = true;
      loadMaintenanceStatus(true, { silent: false, force: true })
        .then(function () { showToast("已刷新空间占用与可释放估算"); })
        .catch(function (err) {
          showToast("刷新空间统计失败：" + (err && err.message ? err.message : "网络错误"));
        })
        .finally(function () { btn.disabled = false; });
    });

    el("btn-maintenance-prune-now").addEventListener("click", function () {
      const btn = el("btn-maintenance-prune-now");
      btn.disabled = true;
      btn.textContent = "正在安全瘦身...";
      apiPost("/api/maintenance/prune", { dry_run: false })
        .then(function (res) {
          if (res && res.status_code === 0 && res.data) {
            const d = res.data;
            const cleanedCnt = Array.isArray(d.cleaned_items) ? d.cleaned_items.length : 0;
            const archivedCnt = Array.isArray(d.archived_task_ids) ? d.archived_task_ids.length : 0;
            showToast(
              "安全瘦身完成：释放 " + formatStorageBytes(d.freed_bytes || 0) +
                "（清理 " + cleanedCnt + " 项，自动归档 " + archivedCnt + " 项）"
            );
            return loadMaintenanceStatus(false, { silent: true, force: true });
          }
          showToast("瘦身失败：" + ((res && res.status_msg) || "未知错误"));
        })
        .catch(function (err) {
          showToast("安全瘦身失败：" + (err && err.message ? err.message : "网络错误"));
        })
        .finally(function () {
          btn.disabled = false;
          btn.textContent = "立即安全瘦身";
        });
    });

    el("btn-save-maintenance-settings").addEventListener("click", function () {
      const btn = el("btn-save-maintenance-settings");
      btn.disabled = true;
      const payload = {
        auto_prune_enabled: Boolean(el("maint-auto-prune-enabled").checked),
        prune_merged_worktrees: Boolean(el("maint-prune-worktrees").checked),
        prune_grace_hours: Math.max(0, Math.min(720, Math.floor(Number(el("maint-grace-hours").value || 24)))),
        backup_keep_count: Math.max(1, Math.min(50, Math.floor(Number(el("maint-backup-keep-count").value || 2)))),
        auto_archive_enabled: Boolean(el("maint-auto-archive-enabled").checked),
        auto_archive_after_days: Math.max(1, Math.min(3650, Math.floor(Number(el("maint-auto-archive-days").value || 7))))
      };
      apiPost("/api/maintenance/settings", payload)
        .then(function (res) {
          if (res && res.status_code === 0) {
            showToast("空间清理与自动归档设置已保存");
            return loadMaintenanceStatus(true, { silent: true, force: true });
          }
          showToast("保存清理设置失败：" + ((res && res.status_msg) || "未知错误"));
        })
        .catch(function (err) {
          showToast("保存清理设置失败：" + (err && err.message ? err.message : "网络错误"));
        })
        .finally(function () {
          btn.disabled = false;
        });
    });

    el("btn-add-rule").addEventListener("click", function () {
      openRuleModal(-1);
    });

    if (el("routing-rule-modal")) {
      el("routing-rule-modal").addEventListener("click", function (ev) {
        if (ev.target === el("routing-rule-modal")) {
          if (floatingMenuDismissedOnPointerDown) {
            floatingMenuDismissedOnPointerDown = false;
            return;
          }
          if (activeFloatingMenu) {
            closeFloatingMenu();
            return;
          }
          closeRuleModal({ restoreOrder: true });
        }
      });
    }
    if (el("btn-rule-modal-cancel")) {
      el("btn-rule-modal-cancel").addEventListener("click", function () {
        closeRuleModal({ restoreOrder: true });
      });
    }
    if (el("btn-rule-modal-save")) {
      el("btn-rule-modal-save").addEventListener("click", commitRuleModal);
    }
    if (el("rule-modal-name")) {
      el("rule-modal-name").addEventListener("input", function () {
        if (!ruleModalState.draft) {
          return;
        }
        ruleModalState.draft.name = el("rule-modal-name").value;
        if (el("rule-modal-name-error") && ruleModalState.draft.name.trim()) {
          el("rule-modal-name-error").classList.add("hidden");
        }
      });
    }
    if (el("rule-modal-kw-box")) {
      el("rule-modal-kw-box").addEventListener("click", function () {
        if (el("rule-modal-kw-input")) {
          el("rule-modal-kw-input").focus();
        }
      });
    }
    if (el("rule-modal-kw-input")) {
      const kwInp = el("rule-modal-kw-input");
      kwInp.addEventListener("keydown", function (ev) {
        if (!ruleModalState.draft || ev.isComposing || ev.keyCode === 229) {
          return;
        }
        if (ev.key === "Enter" || ev.key === "," || ev.key === "，") {
          ev.preventDefault();
          flushRuleModalKeywordInput();
        } else if (ev.key === "Backspace" && !kwInp.value && ruleModalState.draft.keywords.length > 0) {
          ruleModalState.draft.keywords.pop();
          renderRuleModalKeywords();
        }
      });
      kwInp.addEventListener("paste", function (ev) {
        if (!ruleModalState.draft || !ev.clipboardData) {
          return;
        }
        const pasted = ev.clipboardData.getData("text");
        if (pasted && /[,，、\r\n]/.test(pasted)) {
          ev.preventDefault();
          const combined = (kwInp.value ? kwInp.value + "," : "") + pasted;
          ruleModalState.draft.keywords = window.HaroUiHelpers.parseKeywordTokens(combined, ruleModalState.draft.keywords);
          kwInp.value = "";
          renderRuleModalKeywords();
        }
      });
      kwInp.addEventListener("blur", function () {
        flushRuleModalKeywordInput();
      });
    }
    if (el("btn-rule-modal-harness")) {
      el("btn-rule-modal-harness").addEventListener("click", function () {
        if (!ruleModalState.draft) {
          return;
        }
        openToolMenu(el("btn-rule-modal-harness"), ruleModalState.draft.target_harness, function (nextKind) {
          if (ruleModalState.draft.target_harness !== nextKind) {
            ruleModalState.draft.target_harness = nextKind;
            ruleModalState.draft.target_model = "";
            ruleModalState.draft.target_reasoning_effort = "";
            ruleModalState.customMode = false;
          }
          renderRuleModal();
        });
      });
    }
    if (el("btn-rule-modal-model")) {
      el("btn-rule-modal-model").addEventListener("click", function () {
        if (!ruleModalState.draft) {
          return;
        }
        const helpers = window.HaroUiHelpers;
        openModelMenu(el("btn-rule-modal-model"), {
          harnessKind: ruleModalState.draft.target_harness,
          modelValue: ruleModalState.draft.target_model,
          effortValue: ruleModalState.draft.target_reasoning_effort,
          customMode: ruleModalState.customMode,
          role: "worker",
          onSelectPreset: function (modelId) {
            ruleModalState.draft.target_model = modelId;
            ruleModalState.customMode = false;
            const hInfo = helpers.findHarnessInfo((currentState && currentState.harnesses) || [], ruleModalState.draft.target_harness);
            const nextResolved = helpers.resolveModelAndEffortOptions(hInfo, modelId, ruleModalState.draft.target_reasoning_effort, ruleModalState.draft.target_harness, "worker");
            if (nextResolved.effortLocked) {
              ruleModalState.draft.target_reasoning_effort = "";
            }
            renderRuleModal();
          },
          onSelectCustom: function () {
            ruleModalState.customMode = true;
            renderRuleModal();
            if (el("rule-modal-custom-input")) {
              el("rule-modal-custom-input").focus();
              el("rule-modal-custom-input").select();
            }
          }
        });
      });
    }
    if (el("rule-modal-custom-input")) {
      el("rule-modal-custom-input").addEventListener("input", function () {
        if (!ruleModalState.draft) {
          return;
        }
        ruleModalState.customMode = true;
        const helpers = window.HaroUiHelpers;
        const val = el("rule-modal-custom-input").value;
        syncCustomModelError(el("rule-modal-custom-error"), val, false);
        ruleModalState.draft.target_model = helpers.normalizeModelToken(val);
        const hInfo = helpers.findHarnessInfo((currentState && currentState.harnesses) || [], ruleModalState.draft.target_harness);
        const nextResolved = helpers.resolveModelAndEffortOptions(hInfo, ruleModalState.draft.target_model, ruleModalState.draft.target_reasoning_effort, ruleModalState.draft.target_harness, "worker");
        if (nextResolved.effortLocked) {
          ruleModalState.draft.target_reasoning_effort = "";
        }
        renderRuleModal();
      });
    }
    if (el("btn-rule-modal-effort")) {
      el("btn-rule-modal-effort").addEventListener("click", function () {
        if (!ruleModalState.draft || el("btn-rule-modal-effort").disabled) {
          return;
        }
        openEffortMenu(el("btn-rule-modal-effort"), {
          harnessKind: ruleModalState.draft.target_harness,
          modelValue: ruleModalState.draft.target_model,
          effortValue: ruleModalState.draft.target_reasoning_effort,
          role: "worker",
          onSelect: function (effortId) {
            ruleModalState.draft.target_reasoning_effort = effortId;
            renderRuleModal();
          }
        });
      });
    }
    if (el("rule-modal-enabled")) {
      el("rule-modal-enabled").addEventListener("change", function () {
        if (ruleModalState.draft) {
          ruleModalState.draft.enabled = Boolean(el("rule-modal-enabled").checked);
        }
      });
    }
    if (el("btn-rule-modal-more")) {
      el("btn-rule-modal-more").addEventListener("click", function () {
        if (!botDraft || !ruleModalState.open || ruleModalState.editIndex < 0) {
          return;
        }
        const rules = botDraft.routing_rules || [];
        const idx = ruleModalState.editIndex;
        openFloatingMenu(el("btn-rule-modal-more"), {
          role: "menu",
          alignRight: true,
          minWidth: 148,
          items: [
            {
              label: "上移",
              disabled: idx <= 0,
              onSelect: function () {
                if (idx <= 0) {
                  return;
                }
                const item = botDraft.routing_rules[idx];
                botDraft.routing_rules[idx] = botDraft.routing_rules[idx - 1];
                botDraft.routing_rules[idx - 1] = item;
                ruleModalState.editIndex = idx - 1;
                ruleModalState.reordered = true;
                renderRoutingRules();
                updateBotDirtyBadge();
                showToast("已上移规则优先级");
              }
            },
            {
              label: "下移",
              disabled: idx >= rules.length - 1,
              onSelect: function () {
                if (idx >= botDraft.routing_rules.length - 1) {
                  return;
                }
                const item = botDraft.routing_rules[idx];
                botDraft.routing_rules[idx] = botDraft.routing_rules[idx + 1];
                botDraft.routing_rules[idx + 1] = item;
                ruleModalState.editIndex = idx + 1;
                ruleModalState.reordered = true;
                renderRoutingRules();
                updateBotDirtyBadge();
                showToast("已下移规则优先级");
              }
            },
            { divider: true },
            {
              label: "删除规则",
              danger: true,
              onSelect: function () {
                botDraft.routing_rules.splice(idx, 1);
                closeRuleModal();
                renderRoutingRules();
                updateBotDirtyBadge();
                showToast("已移除该分流规则");
              }
            }
          ]
        });
      });
    }

    el("btn-kill-switch").addEventListener("click", function () {
      const next = !(currentState && currentState.kill_switch);
      apiPost("/api/kill-switch", { enabled: next }).then(function () {
        showToast(next ? "已开启全局急停" : "已恢复运行");
        loadState(false);
      });
    });

    el("btn-save-memory").addEventListener("click", function () {
      const nextContent = el("txt-memory").value;
      apiPost("/api/memory/save", { content: nextContent }).then(function (res) {
        if (res.status_code === 0) {
          lastServerMemory = nextContent;
          lastMemorySavedAt = Date.now();
          const warnings = (res.data && res.data.warnings) || [];
          renderMemoryWarnings(warnings);
          showToast(warnings.length > 0 ? "记忆已保存（请注意下方章节提醒）" : "长期记忆已保存并自动保留 .bak 备份");
        } else {
          showToast("保存失败：" + res.status_msg);
        }
      }).catch(function (err) {
        showToast("保存记忆失败：" + (err && err.message ? err.message : "网络错误"));
      });
    });

    const txtMemoryEl = el("txt-memory");
    if (txtMemoryEl) {
      txtMemoryEl.addEventListener("input", function () {
        updateMemoryStatusUi();
      });
    }

    const btnMemExpand = el("btn-memory-expand");
    if (btnMemExpand) {
      btnMemExpand.addEventListener("click", function () {
        memoryEditorExpanded = !memoryEditorExpanded;
        const wrap = el("memory-editor-wrap");
        const lbl = el("btn-memory-expand-label");
        if (wrap) {
          wrap.classList.toggle("mem-editor-wrap--expanded", memoryEditorExpanded);
        }
        btnMemExpand.setAttribute("aria-pressed", memoryEditorExpanded ? "true" : "false");
        if (lbl) {
          lbl.textContent = memoryEditorExpanded ? "收起高度" : "放大编辑";
        }
        const iconSlot = btnMemExpand.querySelector(".btn-icon");
        if (iconSlot) {
          clearNode(iconSlot);
          iconSlot.appendChild(createSvgIcon(memoryEditorExpanded ? "minimize" : "expand"));
        }
      });
    }

    const btnMemScope = el("btn-memory-scope");
    if (btnMemScope) {
      btnMemScope.addEventListener("click", function (e) {
        e.stopPropagation();
        openMemoryScopeMenu();
      });
    }

    const skillsTabsWrap = el("skills-status-tabs");
    if (skillsTabsWrap) {
      skillsTabsWrap.addEventListener("click", function (ev) {
        const btn = ev.target && ev.target.closest ? ev.target.closest(".mem-seg-btn") : null;
        if (!btn) {
          return;
        }
        const nextTab = btn.getAttribute("data-skill-tab") || "pending_review";
        if (nextTab === activeSkillsStatusTab) {
          return;
        }
        activeSkillsStatusTab = nextTab;
        renderSkillsList((currentState && currentState.skill_candidates) || [], true);
      });
    }

    el("btn-create-bulletin").addEventListener("click", function () {
      const val = el("inp-bulletin").value.trim();
      if (!val) {
        return;
      }
      apiPost("/api/bulletins/create", { summary: val }).then(function () {
        el("inp-bulletin").value = "";
        showToast("已发布公共黑板报");
        loadState(false);
      });
    });

    el("task-search-input").addEventListener("input", function () {
      boardFilter.query = el("task-search-input").value || "";
      if (taskSearchTimer) {
        window.clearTimeout(taskSearchTimer);
      }
      taskSearchTimer = window.setTimeout(function () {
        renderKanbanBoard((currentState && currentState.tasks) || []);
      }, 220);
    });

    el("btn-toggle-archived").addEventListener("click", function () {
      boardFilter.showArchived = !boardFilter.showArchived;
      renderKanbanBoard((currentState && currentState.tasks) || []);
    });

    const rulesToggleBtn = el("btn-kanban-rules-toggle");
    const rulesPopover = el("kanban-rules-popover");
    rulesToggleBtn.addEventListener("click", function (e) {
      e.stopPropagation();
      const willOpen = rulesPopover.classList.contains("hidden");
      rulesPopover.classList.toggle("hidden", !willOpen);
      rulesToggleBtn.setAttribute("aria-expanded", String(willOpen));
    });
    document.addEventListener("click", function (e) {
      if (!rulesPopover.classList.contains("hidden") && !rulesPopover.contains(e.target) && e.target !== rulesToggleBtn) {
        rulesPopover.classList.add("hidden");
        rulesToggleBtn.setAttribute("aria-expanded", "false");
      }
      if (chatCalendarPopoverOpen) {
        const calPop = el("chat-calendar-popover");
        const calWrap = el("chat-cal-trigger-wrap");
        if (calPop && !calPop.contains(e.target) && (!calWrap || !calWrap.contains(e.target))) {
          toggleChatCalendarPopover(false);
        }
      }
      if (chatSettingsPopoverOpen) {
        const setPop = el("chat-settings-popover");
        const setBtn = el("btn-chat-session-settings");
        if (setPop && !setPop.contains(e.target) && (!setBtn || !setBtn.contains(e.target))) {
          toggleChatSettingsPopover(false);
        }
      }
    });

    const btnChatBotSwitcher = el("btn-chat-bot-switcher");
    if (btnChatBotSwitcher) {
      btnChatBotSwitcher.addEventListener("click", function (e) {
        e.stopPropagation();
        closeChatPopovers();
        openChatBotSwitcherMenu();
      });
    }

    const chatSessionSearchInp = el("chat-session-search");
    if (chatSessionSearchInp) {
      chatSessionSearchInp.addEventListener("input", function () {
        chatSessionFilter.query = chatSessionSearchInp.value || "";
        renderChatSessionsList();
      });
      chatSessionSearchInp.addEventListener("keydown", function (e) {
        if (e.key === "Enter") {
          const cleanQ = (chatSessionSearchInp.value || "").trim();
          if (cleanQ) {
            setChatInlineSearchOpen(true, { initialQuery: cleanQ });
            const targetMonth = messagesCalendar.month || getTodayDateKey().slice(0, 7);
            Promise.all([
              loadMessagesCalendar({ month: targetMonth, preserveSelected: true, animateSwap: false }),
              loadMessagesWindow({ direction: "replace", animateSwap: true })
            ]);
          }
        }
      });
    }

    const btnChatFulltextShortcut = el("btn-chat-search-fulltext-shortcut");
    if (btnChatFulltextShortcut) {
      btnChatFulltextShortcut.addEventListener("click", function () {
        const cleanQ = (chatSessionFilter.query || "").trim();
        if (!cleanQ) {
          return;
        }
        setChatInlineSearchOpen(true, { initialQuery: cleanQ });
        const targetMonth = messagesCalendar.month || getTodayDateKey().slice(0, 7);
        Promise.all([
          loadMessagesCalendar({ month: targetMonth, preserveSelected: true, animateSwap: false }),
          loadMessagesWindow({ direction: "replace", animateSwap: true })
        ]);
      });
    }

    const chatTypeTabsWrap = el("chat-session-type-tabs");
    if (chatTypeTabsWrap) {
      chatTypeTabsWrap.addEventListener("click", function (ev) {
        const btn = ev.target && ev.target.closest ? ev.target.closest(".chat-type-tab") : null;
        if (!btn) {
          return;
        }
        chatSessionFilter.type = btn.getAttribute("data-session-type") || "all";
        renderChatSessionsList();
      });
    }

    const btnChatToggleSearch = el("btn-chat-toggle-search");
    if (btnChatToggleSearch) {
      btnChatToggleSearch.addEventListener("click", function () {
        closeChatPopovers();
        if (chatInlineSearchOpen) {
          setChatInlineSearchOpen(false, { clearQuery: true });
        } else {
          setChatInlineSearchOpen(true);
        }
      });
    }

    const btnChatSearchClear = el("btn-chat-search-clear");
    if (btnChatSearchClear) {
      btnChatSearchClear.addEventListener("click", function () {
        setChatInlineSearchOpen(false, { clearQuery: true });
      });
    }

    const btnChatCalToggle = el("btn-chat-calendar-toggle");
    if (btnChatCalToggle) {
      btnChatCalToggle.addEventListener("click", function (e) {
        e.stopPropagation();
        toggleChatCalendarPopover();
      });
    }

    const btnChatCalClear = el("btn-chat-calendar-clear");
    if (btnChatCalClear) {
      btnChatCalClear.addEventListener("click", function (e) {
        e.stopPropagation();
        clearCalendarDateFilter();
      });
    }

    const btnCalClearDate = el("btn-cal-clear-date");
    if (btnCalClearDate) {
      btnCalClearDate.addEventListener("click", function () {
        clearCalendarDateFilter();
      });
    }

    const btnMessagesBackLatest = el("btn-messages-back-latest");
    if (btnMessagesBackLatest) {
      btnMessagesBackLatest.addEventListener("click", function () {
        clearCalendarDateFilter();
      });
    }

    const btnChatSessionSettings = el("btn-chat-session-settings");
    if (btnChatSessionSettings) {
      btnChatSessionSettings.addEventListener("click", function (e) {
        e.stopPropagation();
        toggleChatSettingsPopover();
      });
    }

    const btnChatSettingAlias = el("btn-chat-setting-alias");
    if (btnChatSettingAlias) {
      btnChatSettingAlias.addEventListener("click", function () {
        const sess = findActiveChatSession();
        if (!sess) {
          return;
        }
        toggleChatSettingsPopover(false);
        openAliasModal({
          contactId: sess.chat_id,
          kind: sess.chat_type === "group" ? "group" : "user",
          currentDisplay: resolveSessionDisplay(sess),
          contactSource: sess.contact_source,
          contactNote: sess.contact_note,
          desc: (sess.chat_type === "group" ? "给该群聊" : "给该联系人") + "设置友好名称，将在全界面及历史对话中显示。"
        });
      });
    }

    const chatSettingReplyMode = el("chat-setting-reply-mode");
    if (chatSettingReplyMode) {
      chatSettingReplyMode.addEventListener("change", function () {
        const sess = findActiveChatSession();
        if (!sess || sess.is_virtual) {
          return;
        }
        const nextMode = sess.chat_type === "group" && el("group-chat-muted").checked ? "silent" : chatSettingReplyMode.value;
        const payload = { session_key: sess.session_key, reply_mode: nextMode };
        if (messagesFilter.botId && messagesFilter.botId !== "all") {
          payload.bot_id = messagesFilter.botId;
        }
        apiPost("/api/sessions/update", payload).then(function (res) {
          if (res.status_code === 0) {
            sess.reply_mode = nextMode;
            sess.reply_mode_label = replyModeZh(nextMode);
            renderChatSessionsList();
            updateChatHeaderAndFooter();
            showToast("已更新窗口回复方式");
          } else {
            renderChatSettingsPopover(findActiveChatSession());
            showToast("更新失败：" + res.status_msg);
          }
        }).catch(function () {
          renderChatSettingsPopover(findActiveChatSession());
          showToast("更新回复方式失败，请稍后重试");
        });
      });
    }

    el("group-chat-muted").addEventListener("change", function () {
      chatSettingReplyMode.dispatchEvent(new Event("change"));
    });
    el("btn-save-group-chat").addEventListener("click", function () {
      const sess = findActiveChatSession();
      if (!sess || !groupConfigLoaded || sess.chat_type !== "group") return;
      let cfg;
      try {
        cfg = window.HaroGroupChat.config(Object.assign({}, groupConfigLoaded.config, {
          role: el("group-chat-role").value,
          debounce_sec: el("group-chat-debounce").value, cooldown_sec: el("group-chat-cooldown").value,
          hourly_limit: el("group-chat-hourly").value, context_limit: el("group-chat-context").value,
          gatekeeper_model: el("group-chat-model").value
        }));
      } catch (error) { showToast(error.message); return; }
      const scope = groupConfigScope;
      const payload = {session_key: sess.session_key, bot_id: groupConfigLoaded.bot_id, config: cfg};
      el("btn-save-group-chat").disabled = true;
      apiPost("/api/sessions/group-config", payload).then(function (res) {
        if (res.status_code !== 0) throw new Error(res.status_msg);
        if (groupConfigScope === scope && groupConfigLoaded) groupConfigLoaded.config = cfg;
        showToast("已保存群聊参数");
      }).catch(function (e) {showToast("保存失败：" + e.message);}).finally(function () {
        if (groupConfigScope === scope) el("btn-save-group-chat").disabled = false;
      });
    });
    el("btn-kook-pull-history").addEventListener("click", function () {
      const sess = findActiveChatSession();
      if (!window.HaroGroupChat.canPullHistory(sess)) return;
      const btn = el("btn-kook-pull-history");
      const payload = Object.assign(groupQuery(sess), {limit: Number(el("kook-history-limit").value), cursor: historyCursors[historyKey(sess)] || null});
      const cursorKey = historyKey(sess);
      btn.disabled = true; btn.textContent = "正在补拉…";
      apiPost("/api/channels/history", payload).then(function (res) {
        if (res && res.status_code === 0) historyCursors[cursorKey] = res.data.next_cursor || null;
        if (res.status_code !== 0) throw new Error(res.status_msg);
        showToast("已补齐 " + res.data.imported + " 条，跳过重复 " + res.data.duplicates + " 条" + (res.data.warning ? "；" + res.data.warning : ""));
        const current = findActiveChatSession();
        if (current && current.session_key === sess.session_key) return loadMessagesWindow({direction:"replace",scrollToBottom:false});
      }).catch(function (error) {showToast("历史补拉失败：" + error.message);}).finally(function () {
        btn.disabled = false; const current = findActiveChatSession(); btn.textContent = current && historyCursors[historyKey(current)] ? "继续拉取历史 / Next page" : "拉取历史";
      });
    });

    const chatComposerInput = el("chat-composer-input");
    if (chatComposerInput) {
      chatComposerInput.addEventListener("input", function () {
        const scopeKey = getActiveChatScopeKey();
        if (scopeKey) {
          chatDraftByKey[scopeKey] = chatComposerInput.value;
        }
        autoResizeChatComposer(chatComposerInput);
        updateChatComposerState();
      });
      chatComposerInput.addEventListener("keydown", function (ev) {
        if (ev.key === "Enter" && !ev.shiftKey && !ev.isComposing && ev.keyCode !== 229) {
          ev.preventDefault();
          sendDesktopChatMessage();
        }
      });
    }
    const btnChatSend = el("btn-chat-send");
    if (btnChatSend) {
      btnChatSend.addEventListener("click", function () {
        sendDesktopChatMessage();
      });
    }
    const btnChatGotoOwner = el("btn-chat-goto-owner");
    if (btnChatGotoOwner) {
      btnChatGotoOwner.addEventListener("click", function () {
        const ownerSess = window.HaroUiHelpers.findOwnerDesktopChatSession(chatSessionsState.items);
        if (ownerSess && ownerSess.session_key) {
          if (chatSessionFilter.type === "group") {
            chatSessionFilter.type = "all";
          }
          if ((chatSessionFilter.query || "").trim()) {
            chatSessionFilter.query = "";
            const searchInp = el("chat-session-search-input");
            if (searchInp) {
              searchInp.value = "";
            }
          }
          selectChatSession(ownerSess.session_key);
        }
      });
    }

    const btnChatSettingGotoChannel = el("btn-chat-setting-goto-channel");
    if (btnChatSettingGotoChannel) {
      btnChatSettingGotoChannel.addEventListener("click", function () {
        const activeSess = findActiveChatSession();
        toggleChatSettingsPopover(false);
        const activeBot = getActiveChatBot(currentState && currentState.settings);
        const bots = getAvailableBotsList(currentState && currentState.settings);
        const targetBot = activeBot || bots[0];
        if (targetBot) {
          selectBot(targetBot, { resetSubTab: false });
          if (activeSess && botDraft && Array.isArray(botDraft.channels)) {
            const shortLbl = window.HaroUiHelpers.formatChannelShortLabel(activeSess.channel, activeSess.session_key);
            const wantKind = ({Telegram:"telegram", KOOK:"kook", Discord:"discord", Slack:"slack"})[shortLbl] || "wecom";
            const matchedCh = botDraft.channels.find(function (c) { return c && c.channel === wantKind; });
            if (matchedCh) {
              activeChannelId = matchedCh.id;
            }
          }
          setBotDetailSubTab("channels");
          setBotsSubView("detail");
        }
        switchTab("bots");
      });
    }

    el("btn-cal-prev-month").addEventListener("click", function () {
      const prevMonth = shiftMonthKey(messagesCalendar.month, -1);
      loadMessagesCalendar({ month: prevMonth, preserveSelected: true, animateSwap: true });
    });

    el("btn-cal-next-month").addEventListener("click", function () {
      const nextMonth = shiftMonthKey(messagesCalendar.month, 1);
      loadMessagesCalendar({ month: nextMonth, preserveSelected: true, animateSwap: true });
    });

    el("btn-cal-today").addEventListener("click", function () {
      jumpToTodayOrLatest();
    });

    el("btn-cal-prev-active").addEventListener("click", function () {
      jumpAdjacentActiveDate(-1);
    });

    el("btn-cal-next-active").addEventListener("click", function () {
      jumpAdjacentActiveDate(1);
    });

    el("msg-cal-grid").addEventListener("click", function (ev) {
      const btn = ev.target && ev.target.closest ? ev.target.closest(".msg-cal-day") : null;
      if (!btn) {
        return;
      }
      const dKey = btn.getAttribute("data-date");
      if (!dKey) {
        return;
      }
      const hadSearch = Boolean((messagesFilter.query || "").trim());
      selectCalendarDate(dKey, { clearSearch: hadSearch });
    });

    el("messages-search-input").addEventListener("input", function () {
      messagesFilter.query = el("messages-search-input").value || "";
      messagesPagination.lastSearchReturnQuery = "";
      clearMessagesSearchTimer();
      messagesSearchTimer = window.setTimeout(function () {
        const cleanQ = (messagesFilter.query || "").trim();
        const targetMonth = messagesCalendar.month || getTodayDateKey().slice(0, 7);
        Promise.all([
          loadMessagesCalendar({ month: targetMonth, preserveSelected: true, animateSwap: false }),
          loadMessagesWindow({ direction: "replace", animateSwap: true })
        ]).then(function () {
          if (!cleanQ && activeTab === "messages") {
            updateCalendarSelectedHighlight();
          }
        });
      }, 250);
    });

    el("btn-messages-return-search").addEventListener("click", function () {
      clearMessagesSearchTimer();
      const prevQ = (messagesPagination.lastSearchReturnQuery || "").trim();
      if (!prevQ) {
        return;
      }
      messagesPagination.lastSearchReturnQuery = "";
      setChatInlineSearchOpen(true, { initialQuery: prevQ });
      const targetMonth = messagesCalendar.month || getTodayDateKey().slice(0, 7);
      Promise.all([
        loadMessagesCalendar({ month: targetMonth, preserveSelected: true, animateSwap: false }),
        loadMessagesWindow({ direction: "replace", animateSwap: true })
      ]);
    });

    const btnLoadOlderMsgs = el("btn-messages-load-older");
    if (btnLoadOlderMsgs) {
      btnLoadOlderMsgs.addEventListener("click", function () {
        loadMessagesWindow({ direction: "older" });
      });
    }

    const btnLoadNewerMsgs = el("btn-messages-load-newer");
    if (btnLoadNewerMsgs) {
      btnLoadNewerMsgs.addEventListener("click", function () {
        if (messagesPagination.mode === "search") {
          loadMessagesWindow({ direction: "older" });
        } else {
          loadMessagesWindow({ direction: "newer" });
        }
      });
    }

    const msgsListEl = el("messages-list");
    if (msgsListEl) {
      msgsListEl.addEventListener("click", function (ev) {
        const btn = ev.target && ev.target.closest ? ev.target.closest(".msg-bubble-toggle-btn") : null;
        if (!btn) {
          return;
        }
        const bubble = btn.closest(".msg-bubble");
        const row = btn.closest(".msg-row");
        const bodyEl = bubble ? bubble.querySelector(".msg-bubble-body") : null;
        if (!bubble || !bodyEl) {
          return;
        }

        const expandKey = bubble.getAttribute("data-expand-key") || "";
        const charCount = Number(bubble.getAttribute("data-char-count") || "0");
        const willExpand = bubble.classList.contains("msg-bubble--collapsed");
        const prefersReduced = Boolean(
          window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches
        );

        const animSeq = String(Number(bodyEl.getAttribute("data-anim-seq") || "0") + 1);
        bodyEl.setAttribute("data-anim-seq", animSeq);
        if (typeof bodyEl.getAnimations === "function") {
          bodyEl.getAnimations().forEach(function (anim) {
            anim.cancel();
          });
        }
        bodyEl.classList.remove("msg-bubble-body--animating");

        setMessageExpandedByUser(expandKey, willExpand);
        bubble.classList.remove("msg-bubble--auto-expanded");

        if (willExpand) {
          const startH = bodyEl.getBoundingClientRect().height || MSG_COLLAPSE_MAX_HEIGHT_PX;
          bubble.classList.remove("msg-bubble--collapsed");
          updateBubbleToggleButton(btn, true, charCount, false);
          const endH = bodyEl.scrollHeight;
          if (!prefersReduced && typeof bodyEl.animate === "function" && endH > startH + 8) {
            bodyEl.classList.add("msg-bubble-body--animating");
            const anim = bodyEl.animate(
              [{ maxHeight: startH + "px" }, { maxHeight: endH + "px" }],
              { duration: 210, easing: "cubic-bezier(0.22, 1, 0.36, 1)" }
            );
            const cleanupExpand = function () {
              if (bodyEl.getAttribute("data-anim-seq") === animSeq) {
                bodyEl.classList.remove("msg-bubble-body--animating");
              }
            };
            anim.onfinish = cleanupExpand;
            anim.oncancel = cleanupExpand;
          }
          return;
        }

        const startH = bodyEl.getBoundingClientRect().height;
        const timeline = el("messages-timeline");
        const scrollTopBefore = timeline ? timeline.scrollTop : 0;
        const rowTopBefore = (timeline && row)
          ? (row.getBoundingClientRect().top - timeline.getBoundingClientRect().top)
          : 0;
        bubble.classList.add("msg-bubble--collapsed");
        updateBubbleToggleButton(btn, false, charCount, false);

        if (timeline && row && rowTopBefore < 0) {
          timeline.scrollTop = Math.max(0, scrollTopBefore + rowTopBefore - 14);
        }

        if (!prefersReduced && typeof bodyEl.animate === "function" && startH > MSG_COLLAPSE_MAX_HEIGHT_PX + 8) {
          bodyEl.classList.add("msg-bubble-body--animating");
          const anim = bodyEl.animate(
            [
              { maxHeight: Math.min(startH, 680) + "px" },
              { maxHeight: MSG_COLLAPSE_MAX_HEIGHT_PX + "px" }
            ],
            { duration: 180, easing: "cubic-bezier(0.22, 1, 0.36, 1)" }
          );
          const cleanupCollapse = function () {
            if (bodyEl.getAttribute("data-anim-seq") === animSeq) {
              bodyEl.classList.remove("msg-bubble-body--animating");
            }
          };
          anim.onfinish = cleanupCollapse;
          anim.oncancel = cleanupCollapse;
        }
      });
    }

    const msgsTimelineEl = el("messages-timeline");
    if (msgsTimelineEl) {
      msgsTimelineEl.addEventListener("scroll", function () {
        if (activeTab !== "messages" || messagesPagination.loading) {
          return;
        }
        if (
          (messagesPagination.mode === "day" || messagesPagination.mode === "continuous") &&
          msgsTimelineEl.scrollTop <= 24 &&
          messagesPagination.hasMoreOlder
        ) {
          loadMessagesWindow({ direction: "older" });
          return;
        }
        const nearBottom = msgsTimelineEl.scrollHeight - msgsTimelineEl.scrollTop - msgsTimelineEl.clientHeight <= 24;
        if (nearBottom) {
          if (
            messagesPagination.hasUnseenLiveToday
            && (!messagesCalendar.selectedDate || messagesCalendar.selectedDate === getTodayDateKey())
          ) {
            messagesPagination.hasUnseenLiveToday = false;
            updateMessagesPaginationControls();
          }
          if ((messagesPagination.mode === "day" || messagesPagination.mode === "continuous") && messagesPagination.hasMoreNewer) {
            loadMessagesWindow({ direction: "newer" });
          } else if (messagesPagination.mode === "search" && messagesPagination.hasMoreOlder) {
            loadMessagesWindow({ direction: "older" });
          }
        }
      }, { passive: true });
    }

    const btnLoadMoreSessions = el("btn-sessions-load-more");
    if (btnLoadMoreSessions) {
      btnLoadMoreSessions.addEventListener("click", function () {
        loadMoreChatSessions();
      });
    }

    el("btn-messages-scroll-bottom").addEventListener("click", function () {
      if (messagesPagination.mode === "search") {
        const timeline = el("messages-timeline");
        if (timeline) {
          timeline.scrollTo({ top: 0, behavior: "smooth" });
        }
        return;
      }
      if (messagesPagination.hasMoreNewer) {
        loadMessagesWindow({ direction: "replace", animateSwap: true });
        return;
      }
      if (!messagesFilter.query.trim() && (!messagesCalendar.selectedDate || messagesCalendar.selectedDate === getTodayDateKey())) {
        messagesPagination.hasUnseenLiveToday = false;
        updateMessagesPaginationControls();
      }
      scrollMessagesToBottom(true);
    });

    const btnMessagesRefresh = el("btn-messages-refresh");
    if (btnMessagesRefresh) {
      btnMessagesRefresh.addEventListener("click", function () {
        Promise.all([
          loadState(false),
          loadChatSessionsForActiveBot({ preserveSelection: true }).then(function (r) {
            if (r && r.aborted) {
              return;
            }
            return refreshMessagesCalendarAndStream(true, { autoPickDate: false });
          })
        ]).then(function () {
          showToast("已刷新会话列表与最新对话");
        });
      });
    }

    el("btn-messages-live-notice").addEventListener("click", function () {
      messagesPagination.hasUnseenLiveToday = false;
      if (messagesFilter.query.trim() || messagesCalendar.selectedDate) {
        setChatInlineSearchOpen(false);
        messagesFilter.query = "";
        const inp = el("messages-search-input");
        if (inp) {
          inp.value = "";
        }
        clearCalendarDateFilter();
        return;
      }
      if (messagesPagination.hasMoreNewer) {
        loadMessagesWindow({ direction: "replace", animateSwap: true });
        return;
      }
      updateMessagesPaginationControls();
      scrollMessagesToBottom(true);
    });

    el("btn-goto-messages").addEventListener("click", function () {
      switchTab("messages");
    });

    el("btn-drawer-close").addEventListener("click", closeTaskDrawer);
    el("task-drawer-backdrop").addEventListener("click", closeTaskDrawer);

    el("btn-drawer-rename").addEventListener("click", function () {
      const task = selectedTaskId ? findTaskById(selectedTaskId) : null;
      if (!task) {
        return;
      }
      isRenamingTask = true;
      el("drawer-title-display-wrap").classList.add("hidden");
      el("drawer-title-edit-wrap").classList.remove("hidden");
      const inp = el("drawer-title-input");
      inp.value = getCardDisplayTitle(task);
      inp.focus();
      inp.select();
    });

    el("btn-drawer-rename-cancel").addEventListener("click", function () {
      isRenamingTask = false;
      const task = selectedTaskId ? findTaskById(selectedTaskId) : null;
      if (task) {
        renderTaskDrawer(task);
      }
    });

    const submitTaskRename = function () {
      if (!selectedTaskId) {
        return;
      }
      const nextTitle = (el("drawer-title-input").value || "").trim();
      if (!nextTitle) {
        showToast("标题不能为空");
        return;
      }
      apiPost("/api/tasks/rename", { task_id: selectedTaskId, title: nextTitle }).then(function (res) {
        if (res.status_code === 0) {
          isRenamingTask = false;
          showToast("标题已更新");
          loadState(false);
        } else {
          showToast("改名失败：" + res.status_msg);
        }
      }).catch(function (err) {
        showToast("改名请求失败：" + (err && err.message ? err.message : "网络错误"));
      });
    };

    el("btn-drawer-rename-save").addEventListener("click", submitTaskRename);
    el("drawer-title-input").addEventListener("keydown", function (e) {
      if (e.key === "Enter") {
        submitTaskRename();
      } else if (e.key === "Escape") {
        e.stopPropagation();
        isRenamingTask = false;
        const task = selectedTaskId ? findTaskById(selectedTaskId) : null;
        if (task) {
          renderTaskDrawer(task);
        }
      }
    });

    el("btn-drawer-steer").addEventListener("click", function () {
      if (!selectedTaskId) {
        return;
      }
      const instruction = (el("drawer-steer-input").value || "").trim();
      if (!instruction) {
        showToast("请输入纠偏指令");
        return;
      }
      apiPost("/api/tasks/steer", { task_id: selectedTaskId, instruction: instruction }).then(function (res) {
        if (res.status_code === 0) {
          el("drawer-steer-input").value = "";
          showToast("纠偏指令已下发给后台子会话");
          loadState(false);
        } else {
          showToast("纠偏失败：" + res.status_msg);
        }
      }).catch(function (err) {
        showToast("纠偏请求失败：" + (err && err.message ? err.message : "网络错误"));
      });
    });

    const submitDrawerResume = function () {
      const btn = el("btn-drawer-resume");
      if (btn && btn.disabled) {
        return;
      }
      if (!selectedTaskId) {
        return;
      }
      const task = findTaskById(selectedTaskId);
      if (!task || !window.HaroUiHelpers.canResumeTask(task)) {
        showToast("当前任务状态不支持继续执行");
        return;
      }
      const inputEl = el("drawer-resume-input");
      const instruction = inputEl ? (inputEl.value || "").trim() : "";
      resumeTaskInPlace(task, instruction, btn);
    };

    const drawerResumeBtn = el("btn-drawer-resume");
    if (drawerResumeBtn) {
      drawerResumeBtn.addEventListener("click", submitDrawerResume);
    }
    const drawerResumeInputEl = el("drawer-resume-input");
    if (drawerResumeInputEl) {
      drawerResumeInputEl.addEventListener("keydown", function (e) {
        if (e.key === "Enter") {
          e.preventDefault();
          submitDrawerResume();
        }
      });
    }

    el("btn-drawer-copy-path").addEventListener("click", function () {
      const task = selectedTaskId ? findTaskById(selectedTaskId) : null;
      if (task) {
        copyTextSafely(task.workspace_path, "任务目录路径");
      }
    });

    el("btn-drawer-copy-id").addEventListener("click", function () {
      const task = selectedTaskId ? findTaskById(selectedTaskId) : null;
      if (task) {
        copyTextSafely(task.task_id, "底层编号");
      }
    });

    el("btn-drawer-open-finder").addEventListener("click", function () {
      if (!selectedTaskId) {
        return;
      }
      apiPost("/api/tasks/open-workspace", { task_id: selectedTaskId }).then(function (res) {
        if (res.status_code === 0) {
          showToast("已在 Finder 中打开任务目录");
        } else {
          showToast("打开目录失败：" + res.status_msg);
        }
      }).catch(function (err) {
        showToast("打开目录失败：" + (err && err.message ? err.message : "网络错误"));
      });
    });

    el("btn-confirm-cancel").addEventListener("click", closeConfirmDialog);
    el("confirm-modal").addEventListener("click", function (e) {
      if (e.target === el("confirm-modal")) {
        closeConfirmDialog();
      }
    });
    el("btn-confirm-ok").addEventListener("click", function () {
      const action = pendingConfirmAction;
      closeConfirmDialog();
      if (typeof action === "function") {
        action();
      }
    });

    el("btn-alias-cancel").addEventListener("click", closeAliasModal);
    el("alias-modal").addEventListener("click", function (e) {
      if (e.target === el("alias-modal")) {
        closeAliasModal();
      }
    });
    el("btn-alias-save").addEventListener("click", function () {
      submitAliasModal(false);
    });
    el("btn-alias-clear").addEventListener("click", function () {
      submitAliasModal(true);
    });
    el("alias-input").addEventListener("keydown", function (e) {
      if (e.key === "Enter") {
        submitAliasModal(false);
      }
    });

    el("btn-lightbox-close").addEventListener("click", closeImageLightbox);
    el("btn-lightbox-zoom").addEventListener("click", function () {
      const zoomed = !el("lightbox-img").classList.contains("lightbox-img--zoomed");
      setLightboxZoom(zoomed);
    });
    el("lightbox-img").addEventListener("click", function () {
      const zoomed = !el("lightbox-img").classList.contains("lightbox-img--zoomed");
      setLightboxZoom(zoomed);
    });
    el("image-lightbox").addEventListener("click", function (e) {
      if (e.target === el("image-lightbox")) {
        closeImageLightbox();
      }
    });
    document.addEventListener("haro:open-lightbox", function (ev) {
      const detail = ev.detail || {};
      if (detail.url) {
        openImageLightbox(detail.url, detail.filename);
      }
    });
    document.addEventListener("haro:switch-tab", function (ev) {
      const detail = ev.detail || {};
      if (detail.tab === "bots") {
        if (detail.subView === "maintenance" || detail.scrollToId === "maintenance-settings-card") {
          setBotsSubView("maintenance");
          if (localAccessToken) {
            loadMaintenanceStatus(false);
          }
        } else if (detail.subView === "list") {
          setBotsSubView("list");
        }
      }
      if (detail.tab) {
        switchTab(detail.tab);
      }
      if (detail.scrollToId) {
        window.requestAnimationFrame(function () {
          const target = el(detail.scrollToId);
          if (target && typeof target.scrollIntoView === "function") {
            target.scrollIntoView({ behavior: "smooth", block: "start" });
          }
        });
      }
    });
    document.addEventListener("haro:maintenance-updated", function () {
      scheduleMaintenanceStatusRefresh(false);
    });
    document.addEventListener("haro:refresh-state", function () {
      loadState(false);
    });

    document.addEventListener("keydown", function (e) {
      if (e.key !== "Escape") {
        return;
      }
      if (activeFloatingMenu) {
        closeFloatingMenu();
      } else if (onboardingModalState.open) {
        if (!onboardingModalState.submitting) {
          closeFirstBotOnboardingModal({ markSkipped: false });
        }
      } else if (chatCalendarPopoverOpen || chatSettingsPopoverOpen) {
        closeChatPopovers();
      } else if (ruleModalState.open) {
        closeRuleModal({ restoreOrder: true });
      } else if (permModalState.open) {
        closePermGroupModal({ restoreOrder: true });
      } else if (channelModalState.open) {
        closeChannelCredModal();
      } else if (el("bot-rename-modal") && !el("bot-rename-modal").classList.contains("hidden")) {
        closeBotRenameModal();
      } else if (!el("image-lightbox").classList.contains("hidden")) {
        closeImageLightbox();
      } else if (!el("alias-modal").classList.contains("hidden")) {
        closeAliasModal();
      } else if (!el("confirm-modal").classList.contains("hidden")) {
        closeConfirmDialog();
      } else if (!rulesPopover.classList.contains("hidden")) {
        rulesPopover.classList.add("hidden");
        rulesToggleBtn.setAttribute("aria-expanded", "false");
      } else if (!el("task-drawer").classList.contains("hidden")) {
        closeTaskDrawer();
      }
    });

    el("btn-sim-send").addEventListener("click", function () {
      const content = el("sim-content").value.trim();
      if (!content) {
        return;
      }
      apiPost("/api/simulator/send", {
        chat_type: el("sim-chat-type").value,
        chat_id: el("sim-chat-id").value.trim() || "sim_local",
        chat_display_name: "本地测试窗口",
        sender_id: el("sim-sender-id").value.trim() || "sim_owner",
        sender_name: "本地测试",
        trust_tier: el("sim-tier").value,
        content: content,
        is_mentioned: true
      }).then(function () {
        el("sim-content").value = "";
        showToast("已发出模拟消息");
        loadState(false);
      });
    });

    // 首次启动引导创建机器人向导事件绑定
    const onboardingModal = el("first-bot-onboarding-modal");
    if (onboardingModal) {
      onboardingModal.addEventListener("click", function (ev) {
        if (ev.target !== onboardingModal) {
          return;
        }
        if (floatingMenuDismissedOnPointerDown) {
          floatingMenuDismissedOnPointerDown = false;
          return;
        }
        if (activeFloatingMenu) {
          closeFloatingMenu();
          return;
        }
        if (!onboardingModalState.submitting) {
          closeFirstBotOnboardingModal({ markSkipped: false });
        }
      });
    }
    const onboardingNameInput = el("onboarding-bot-name");
    if (onboardingNameInput) {
      onboardingNameInput.addEventListener("input", function () {
        setOnboardingFormError("");
      });
      onboardingNameInput.addEventListener("keydown", function (ev) {
        if (ev.key === "Enter" && !ev.isComposing) {
          ev.preventDefault();
          submitFirstBotOnboarding();
        }
      });
    }
    const onboardingHarnessBtn = el("btn-onboarding-harness");
    if (onboardingHarnessBtn) {
      onboardingHarnessBtn.addEventListener("click", function () {
        if (onboardingModalState.submitting) {
          return;
        }
        openToolMenu(onboardingHarnessBtn, onboardingModalState.harness, function (nextKind) {
          onboardingModalState.userTouchedEngine = true;
          onboardingModalState.harness = nextKind;
          const harnesses = (currentState && currentState.harnesses) || [];
          const hInfo = window.HaroUiHelpers.findHarnessInfo(harnesses, nextKind);
          const resolved = window.HaroUiHelpers.resolveModelAndEffortOptions(hInfo, "", "", nextKind, "orchestrator");
          onboardingModalState.model = resolved.defaultModelId || "";
          onboardingModalState.customMode = false;
          renderOnboardingModal();
        });
      });
    }
    const onboardingModelBtn = el("btn-onboarding-model");
    if (onboardingModelBtn) {
      onboardingModelBtn.addEventListener("click", function () {
        if (onboardingModalState.submitting) {
          return;
        }
        openModelMenu(onboardingModelBtn, {
          harnessKind: onboardingModalState.harness,
          modelValue: onboardingModalState.model,
          effortValue: "",
          role: "orchestrator",
          customMode: onboardingModalState.customMode,
          onSelectPreset: function (modelId) {
            onboardingModalState.userTouchedEngine = true;
            onboardingModalState.model = modelId;
            onboardingModalState.customMode = false;
            setOnboardingFormError("");
            renderOnboardingModal();
          },
          onSelectCustom: function () {
            onboardingModalState.userTouchedEngine = true;
            onboardingModalState.customMode = true;
            renderOnboardingModal();
            if (el("onboarding-custom-model-input")) {
              el("onboarding-custom-model-input").focus();
            }
          }
        });
      });
    }
    const onboardingCustomModelInput = el("onboarding-custom-model-input");
    if (onboardingCustomModelInput) {
      onboardingCustomModelInput.addEventListener("input", function () {
        onboardingModalState.userTouchedEngine = true;
        onboardingModalState.model = onboardingCustomModelInput.value;
        setOnboardingFormError("");
      });
    }
    const onboardingChToggle = el("onboarding-channel-toggle");
    if (onboardingChToggle) {
      onboardingChToggle.addEventListener("change", function () {
        if (onboardingModalState.submitting) {
          onboardingChToggle.checked = Boolean(onboardingModalState.attachChannel);
          return;
        }
        onboardingModalState.attachChannel = Boolean(onboardingChToggle.checked);
        setOnboardingFormError("");
        renderOnboardingModal();
      });
    }
    document.querySelectorAll("#onboarding-channel-kind-picker [data-onboarding-ch]").forEach(function (btn) {
      btn.addEventListener("click", function () {
        if (onboardingModalState.submitting) {
          return;
        }
        onboardingModalState.channelKind = btn.getAttribute("data-onboarding-ch") === "telegram" ? "telegram" : "wecom";
        setOnboardingFormError("");
        renderOnboardingModal();
      });
    });
    if (el("btn-onboarding-toggle-wecom-secret")) {
      el("btn-onboarding-toggle-wecom-secret").addEventListener("click", function () {
        toggleSecretInputVisibility(el("onboarding-wecom-secret"), el("btn-onboarding-toggle-wecom-secret"));
      });
    }
    if (el("btn-onboarding-toggle-tg-token")) {
      el("btn-onboarding-toggle-tg-token").addEventListener("click", function () {
        toggleSecretInputVisibility(el("onboarding-tg-token"), el("btn-onboarding-toggle-tg-token"));
      });
    }
    if (el("btn-onboarding-skip")) {
      el("btn-onboarding-skip").addEventListener("click", function () {
        closeFirstBotOnboardingModal({ markSkipped: true });
      });
    }
    if (el("btn-onboarding-submit")) {
      el("btn-onboarding-submit").addEventListener("click", submitFirstBotOnboarding);
    }
  }

  function connectSse() {
    const es = new EventSource(apiBase + "/api/events");
    let sseOpenedOnce = false;
    let sseDisconnected = false;
    function syncMessagesAfterResumeOrReconnect(forceContactsReload) {
      if (activeTab !== "messages") {
        if (forceContactsReload) {
          dirtyTabs.messages = true;
        }
        return;
      }
      const todayKey = getTodayDateKey();
      const prevTodayCount = messagesCalendar.daysMap[todayKey] || 0;
      const canRefreshTodayTail = !messagesFilter.query.trim()
        && (!messagesCalendar.selectedDate || messagesCalendar.selectedDate === todayKey)
        && !messagesPagination.hasMoreNewer;
      const timeline = el("messages-timeline");
      const nearBottom = !timeline
        || (timeline.scrollHeight - timeline.scrollTop - timeline.clientHeight < 120);
      if (canRefreshTodayTail && nearBottom) {
        loadChatSessionsForActiveBot({ preserveSelection: true }).then(function (r) {
          if (r && r.aborted) {
            return;
          }
          return refreshMessagesCalendarAndStream(false, { autoPickDate: false });
        });
        return;
      }
      loadChatSessionsForActiveBot({ preserveSelection: true });
      loadMessagesCalendar({
        month: messagesCalendar.month || todayKey.slice(0, 7),
        preserveSelected: true,
        loadStreamAfter: false,
        animateSwap: false
      }).then(function (calRes) {
        if (!calRes || calRes.aborted || activeTab !== "messages") {
          return;
        }
        const nextTodayCount = messagesCalendar.daysMap[todayKey] || 0;
        if (canRefreshTodayTail && !nearBottom && nextTodayCount > prevTodayCount) {
          messagesPagination.hasUnseenLiveToday = true;
          updateMessagesPaginationControls();
        }
        if (forceContactsReload) {
          loadMessagesWindow({ direction: "replace", preserveScroll: true });
        }
      });
    }

    es.onopen = function () {
      if (!sseOpenedOnce) {
        sseOpenedOnce = true;
        return;
      }
      if (sseDisconnected) {
        sseDisconnected = false;
        document.dispatchEvent(new CustomEvent("haro:catalog-event", { detail: { type: "reconnected", payload: null } }));
        if (!document.hidden) {
          loadState(false);
          syncMessagesAfterResumeOrReconnect(false);
        } else {
          pendingHiddenSync = true;
          pendingHiddenMessagesSync = true;
        }
      }
    };
    es.onerror = function () {
      sseDisconnected = true;
    };

    document.addEventListener("visibilitychange", function () {
      if (!document.hidden && (pendingHiddenSync || pendingHiddenMessagesSync || pendingHiddenContactsSync)) {
        const needContacts = pendingHiddenContactsSync;
        pendingHiddenContactsSync = false;
        if (pendingHiddenSync) {
          pendingHiddenSync = false;
          loadState(false);
        }
        if (pendingHiddenMessagesSync || needContacts) {
          pendingHiddenMessagesSync = false;
          syncMessagesAfterResumeOrReconnect(needContacts);
        }
      }
    });

    es.onmessage = function (event) {
      let message = null;
      try {
        message = JSON.parse(event.data);
        document.dispatchEvent(new CustomEvent("haro:catalog-event", {
          detail: { type: message.event_type, payload: message.payload || null }
        }));
      } catch (error) {
        console.warn("无法读取看板更新通知", error);
      }
      if (!message) {
        return;
      }
      const evType = message.event_type || "";
      if (evType === "harnesses_updated" && message.payload && Array.isArray(message.payload.harnesses)) {
        if (currentState) {
          currentState.harnesses = message.payload.harnesses;
          renderSidebarHarnesses(currentState.harnesses);
          if (onboardingModalState.open && !onboardingModalState.submitting) {
            if (!onboardingModalState.userTouchedEngine) {
              const nextPicked = window.HaroUiHelpers.pickDefaultOnboardingHarnessAndModel(currentState.harnesses);
              onboardingModalState.harness = nextPicked.harness;
              onboardingModalState.model = nextPicked.model;
              onboardingModalState.customMode = false;
            }
            renderOnboardingModal();
          }
          if (!document.hidden && activeTab === "bots") {
            renderBotList();
            const activeEl = document.activeElement;
            const detailBox = el("bots-detail-view");
            const editingInside = Boolean(activeEl && detailBox && detailBox.contains(activeEl) && /^(INPUT|SELECT|TEXTAREA)$/.test(activeEl.tagName));
            const renameOpen = Boolean(el("bot-rename-modal") && !el("bot-rename-modal").classList.contains("hidden"));
            if (
              botsSubView === "detail"
              && botDraft
              && !editingInside
              && !ruleModalState.open
              && !permModalState.open
              && !channelModalState.open
              && !renameOpen
              && !activeFloatingMenu
            ) {
              syncBotDraftFromInputs();
              renderBotEditor();
            }
          } else {
            dirtyTabs.bots = true;
          }
        }
        return;
      }
      if (evType === "kill_switch_changed" && message.payload) {
        const enabled = Boolean(message.payload.enabled);
        if (currentState) {
          currentState.kill_switch = enabled;
        }
        renderKillSwitch(enabled);
        updateChatComposerState();
        return;
      }
      if (evType === "chat_progress" && message.payload) {
        handleChatProgressEvent(message.payload);
        return;
      }
      if (evType === "maintenance_updated") {
        if (!document.hidden && activeTab === "bots") {
          scheduleMaintenanceStatusRefresh(false);
        } else {
          dirtyTabs.bots = true;
        }
        return;
      }
      if (evType === "message_created" && message.payload) {
        if (!document.hidden) {
          handleLiveMessageCreated(message.payload);
        } else {
          pendingHiddenSync = true;
          pendingHiddenMessagesSync = true;
        }
      }
      if (evType === "sync_resync") {
        chatThinkingMap = {};
        if (activeTab === "messages") {
          renderChatThinkingIndicator();
        }
        if (!document.hidden) {
          syncMessagesAfterResumeOrReconnect(false);
        } else {
          pendingHiddenMessagesSync = true;
        }
      }
      if (evType === "settings_updated" || evType === "session_updated") {
        if (!document.hidden && activeTab === "messages") {
          loadChatSessionsForActiveBot({ preserveSelection: true });
        } else {
          dirtyTabs.messages = true;
        }
      }
      if (evType === "contacts_updated") {
        if (!document.hidden && activeTab === "messages") {
          loadChatSessionsForActiveBot({ preserveSelection: true }).then(function (r) {
            if (r && r.aborted) {
              return;
            }
            return loadMessagesWindow({ direction: "replace", preserveScroll: true });
          });
        } else if (document.hidden) {
          pendingHiddenMessagesSync = true;
          pendingHiddenContactsSync = true;
        }
      }
      if (document.hidden) {
        pendingHiddenSync = true;
        return;
      }
      if (refreshTimer) {
        window.clearTimeout(refreshTimer);
      }
      refreshTimer = window.setTimeout(function () {
        if (document.hidden) {
          pendingHiddenSync = true;
          return;
        }
        loadState(false);
      }, 220);
    };
  }

  mountStaticIcons();
  resolveApiBase().then(function () {
    document.dispatchEvent(new CustomEvent("haro:catalog-ready", { detail: { base: apiBase, token: localAccessToken } }));
    bindEvents();
    el("status-theme-filter").addEventListener("change", function () { if (currentState) renderTasksAndApprovals(currentState); });
    el("status-epic-filter").addEventListener("change", function () { if (currentState) renderTasksAndApprovals(currentState); });
    switchTab(readStoredActiveTab());
    window.addEventListener("hashchange", function () {
      const h = (window.location.hash || "").replace(/^#/, "").trim();
      if (h) {
        switchTab(h);
      }
    });
    startLiveDurationTicker();
    if (localAccessToken) {
      loadMaintenanceStatus(true);
    }
    return loadState(true);
  }).then(function () {
    connectSse();
  });
})();
