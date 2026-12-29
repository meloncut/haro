#!/usr/bin/env node
/**
 * Haro UI 信息降噪与隐藏技术细节单元测试（零第三方依赖）。
 */
import assert from "node:assert/strict";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");
const Helpers = require(path.join(repoRoot, "ui", "ui-helpers.js"));

function testSanitizeProgressNote() {
  assert.equal(
    Helpers.sanitizeProgressNote("Antigravity 子会话执行中（已推进 58 步）"),
    "正在后台处理中…"
  );
  assert.equal(
    Helpers.sanitizeProgressNote("正在由 Codex (ChatGPT) 后台子会话执行..."),
    "正在后台处理中…"
  );
  assert.equal(
    Helpers.sanitizeProgressNote("Claude Code 后台子会话已就绪，开始处理..."),
    "已就绪，正在后台处理…"
  );
  assert.equal(
    Helpers.sanitizeProgressNote("子会话已启动（agy:abc123）"),
    "正在后台处理中…"
  );
  assert.equal(
    Helpers.sanitizeProgressNote("Antigravity 子会话已完成任务。"),
    "任务已完成"
  );
  assert.equal(Helpers.sanitizeProgressNote("执行异常：超时"), "执行异常：超时");
}

function testBuildCardBriefText() {
  assert.equal(
    Helpers.buildCardBriefText({
      status: "done",
      progress_note: "执行完成",
      result_summary: "### 核心结果\n已完成 **#46** 清理工作，[报告](https://example.com)已生成。"
    }),
    "核心结果 已完成 #46 清理工作，报告已生成。"
  );

  assert.equal(
    Helpers.buildCardBriefText({
      status: "running",
      progress_note: "Antigravity 子会话执行中（已推进 18 步）",
      result_summary: ""
    }),
    "正在后台处理中…"
  );

  assert.equal(
    Helpers.buildCardBriefText({
      status: "done",
      progress_note: "执行完成",
      result_summary: ""
    }),
    "已完成，点击查看详情"
  );

  assert.equal(
    Helpers.extractConclusionSnippet("已完成 _core_ 检查，保留 `test_ui_helpers.mjs` 与 archive_sync 状态。"),
    "已完成 core 检查，保留 test_ui_helpers.mjs 与 archive_sync 状态。"
  );

  assert.equal(
    Helpers.extractConclusionSnippet("Antigravity 子会话已完成任务。"),
    "任务已完成"
  );
  assert.equal(
    Helpers.sanitizeResultSummary("已补充 Codex 与 Antigravity 用例。"),
    "已补充 Codex 与 Antigravity 用例。"
  );
}

function testDebugTraceTurnAndSpeaker() {
  assert.equal(Helpers.isDebugTraceTurn({ role: "tool", content: "output" }), true);
  assert.equal(Helpers.isDebugTraceTurn({ role: "system", content: "工作目录：/tmp" }), true);
  assert.equal(
    Helpers.isDebugTraceTurn({ role: "assistant", content: "调用工具：read_file、run_command", tools: ["read_file"] }),
    true
  );
  assert.equal(
    Helpers.isDebugTraceTurn({ role: "assistant", content: "已完成优化并验证通过。", tools: [] }),
    false
  );
  assert.equal(
    Helpers.isDebugTraceTurn({ role: "user", content: "帮我检查一下登录流程", tools: [] }),
    false
  );

  assert.equal(
    Helpers.formatConversationSpeaker({ role: "assistant", label: "Codex 回复" }, false),
    "Haro 回复"
  );
  assert.equal(
    Helpers.formatConversationSpeaker({ role: "user", label: "指令输入" }, false),
    "指令 / 用户"
  );
  assert.equal(
    Helpers.formatConversationSpeaker({ role: "tool", label: "调用工具 · rg", tools: ["rg"] }, true),
    "调用工具 · rg"
  );
}

function testOpenClientAndSyncFlags() {
  const cleaned = Helpers.sanitizeOpenClientGuide(
    "可唤醒 Antigravity 客户端定位工作区；请在左侧 History 中搜索会话编号 1234-abcd，或直接在右侧会话详情区免拆浏览。"
  );
  assert.ok(!cleaned.includes("1234-abcd"), `must hide session UUID: ${cleaned}`);
  assert.ok(!cleaned.includes("History"), `must strip internal History lookup hint: ${cleaned}`);
  assert.ok(cleaned.includes("可在") || cleaned.includes("可唤醒"), cleaned);

  assert.equal(
    Helpers.hasFailedArchiveSync({
      archive_sync: { sessions: [{ state: "applied" }, { state: "pending" }] }
    }),
    false
  );
  assert.equal(
    Helpers.hasFailedArchiveSync({
      archive_sync: { sessions: [{ state: "applied" }, { state: "failed" }] }
    }),
    true
  );

  assert.equal(
    Helpers.buildCleanSessionTabLabel({ role: "worker", engine: "codex", archive_state: "active" }, 0, 1),
    "执行对话"
  );
  assert.equal(
    Helpers.buildCleanSessionTabLabel({ role: "orchestrator", engine: "antigravity", archive_state: "archived" }, 0, 1),
    "总管对话（已归档）"
  );
  assert.equal(
    Helpers.buildCleanSessionTabLabel({ role: "worker", engine: "claude_code", archive_state: "active" }, 1, 2),
    "执行对话 2"
  );
}

function testThemeColorPaletteHelpers() {
  assert.ok(Array.isArray(Helpers.THEME_COLOR_PRESETS) && Helpers.THEME_COLOR_PRESETS.length >= 8);
  assert.equal(Helpers.normalizeThemeColor(" #0F9D76 "), "#0f9d76");
  assert.equal(Helpers.normalizeThemeColor("#0f9"), "#00ff99");
  assert.equal(Helpers.normalizeThemeColor("invalid"), "#0f9d76");

  const presetHit = Helpers.resolveThemeColorSelection("#2563EB");
  assert.deepEqual(presetHit, { color: "#2563eb", isCustom: false, label: "钴海蓝" });

  const customHit = Helpers.resolveThemeColorSelection("#3B82F6");
  assert.deepEqual(customHit, { color: "#3b82f6", isCustom: true, label: "自定义颜色" });

  assert.equal(Helpers.isLightHexColor("#ffffff"), true);
  assert.equal(Helpers.isLightHexColor("#fef08a"), true);
  assert.equal(Helpers.isLightHexColor("#0f9d76"), false);
  assert.equal(Helpers.isLightHexColor("#f59e0b"), false);
}

function testWorkspaceFormAndPreviewHelpers() {
  const ownerSettings = {
    home_dir: "/Users/mafty",
    default_workspace_root: "/Users/mafty/workspace",
    dev_skills_repositories_root: "/Users/mafty/code-repos"
  };

  // 1. 兼容主人历史配置（无 workspace_root，但已有标准 wecom-orchestrator-hub & wecom-tasks）
  const legacyOwnerBot = {
    id: "bot-wecom-main",
    workspace_root: "",
    orchestrator_workspace: "/Users/mafty/workspace/wecom-orchestrator-hub",
    tasks_workspace_root: "/Users/mafty/workspace/wecom-tasks",
    repositories_root: ""
  };
  const ownerForm = Helpers.deriveWorkspaceFormState(legacyOwnerBot, ownerSettings);
  assert.equal(ownerForm.workspaceRoot, "/Users/mafty/workspace");
  assert.equal(ownerForm.orchOverride, "");
  assert.equal(ownerForm.tasksOverride, "");
  assert.equal(ownerForm.repoOverride, "");
  assert.equal(ownerForm.overrideCount, 0);
  assert.equal(ownerForm.legacySubpaths, true);

  const ownerPreview = Helpers.computeWorkspacePathPreview(ownerForm, ownerSettings);
  assert.equal(ownerPreview.orchestrator.path, "/Users/mafty/workspace/wecom-orchestrator-hub");
  assert.equal(ownerPreview.orchestrator.source, "旧版布局");
  assert.equal(ownerPreview.tasks.path, "/Users/mafty/workspace/wecom-tasks");
  assert.equal(ownerPreview.tasks.source, "旧版布局");
  assert.equal(ownerPreview.repositories.path, "/Users/mafty/code-repos");
  assert.equal(ownerPreview.repositories.source, "沿用开发配置");
  assert.equal(ownerPreview.skills.path, "/Users/mafty/.agents/skills");
  assert.equal(ownerPreview.skills.source, "传统目录");

  // 1b. 若工作空间设为 ~/workspace 且清空子目录，未启用便携仓前仍保持与后端一致的旧版派生
  const legacyBlankRootPreview = Helpers.computeWorkspacePathPreview(
    { workspaceRoot: "/Users/mafty/workspace", isPrimaryBot: true, botId: "bot-wecom-main" },
    ownerSettings
  );
  assert.equal(legacyBlankRootPreview.orchestrator.path, "/Users/mafty/workspace/wecom-orchestrator-hub");
  assert.equal(legacyBlankRootPreview.tasks.path, "/Users/mafty/workspace/wecom-tasks");
  assert.equal(legacyBlankRootPreview.legacySubpaths, true);

  // 2. 统一便携总目录（主机器人 conversations/orchestrator；额外机器人 conversations/<bot_id>）
  const portableSettings = {
    home_dir: "/Users/alice",
    default_workspace_root: "/Users/alice/haro",
    dev_skills_repositories_root: "/Users/alice/legacy-repos",
    bots: [
      { id: "bot-wecom-main", channel: "wecom", enabled: true },
      { id: "bot-ops-helper", channel: "wecom", enabled: true }
    ]
  };
  const primaryPortable = Helpers.computeWorkspacePathPreview(
    { workspaceRoot: "~/haro/", isPrimaryBot: true, botId: "bot-wecom-main" },
    portableSettings
  );
  assert.equal(primaryPortable.effectiveRoot, "/Users/alice/haro");
  assert.equal(primaryPortable.orchestrator.path, "/Users/alice/haro/conversations/orchestrator");
  assert.equal(primaryPortable.orchestrator.source, "自动派生");
  assert.equal(primaryPortable.personas.path, "/Users/alice/haro/conversations/personas");
  assert.equal(primaryPortable.tasks.path, "/Users/alice/haro/tasks");
  assert.equal(primaryPortable.repositories.path, "/Users/alice/haro/code-repos");
  assert.equal(primaryPortable.repositories.source, "自动派生");
  assert.equal(primaryPortable.skills.path, "/Users/alice/haro/skills");

  const secondaryForm = Helpers.deriveWorkspaceFormState(
    { id: "bot-ops-helper", workspace_root: "/Users/alice/haro" },
    portableSettings
  );
  const secondaryPreview = Helpers.computeWorkspacePathPreview(secondaryForm, portableSettings);
  assert.equal(secondaryPreview.orchestrator.path, "/Users/alice/haro/conversations/bot-ops-helper");
  assert.equal(secondaryPreview.tasks.path, "/Users/alice/haro/tasks");

  // 3. 混合历史自定义旧路径：保留历史覆盖计数值但不丢路径
  const customLegacyBot = {
    id: "bot-wecom-main",
    workspace_root: "",
    orchestrator_workspace: "/opt/custom-orch",
    tasks_workspace_root: "/Users/mafty/workspace/wecom-tasks",
    repositories_root: "/Volumes/SSD/repos"
  };
  const customForm = Helpers.deriveWorkspaceFormState(customLegacyBot, ownerSettings);
  assert.equal(customForm.orchOverride, "/opt/custom-orch");
  assert.equal(customForm.repoOverride, "/Volumes/SSD/repos");
  assert.equal(customForm.overrideCount, 2);

  const customPreview = Helpers.computeWorkspacePathPreview(customForm, ownerSettings);
  assert.equal(customPreview.orchestrator.path, "/opt/custom-orch");
  assert.equal(customPreview.orchestrator.source, "历史兼容");
  assert.equal(customPreview.repositories.path, "/Volumes/SSD/repos");
  assert.equal(customPreview.repositories.source, "历史兼容");
}

function testModelEffortAndBotRoutingHelpers() {
  assert.equal(Helpers.isValidModelToken(""), true);
  assert.equal(Helpers.isValidModelToken("  "), true);
  assert.equal(Helpers.isValidModelToken("gpt-6.3-astra"), true);
  assert.equal(Helpers.isValidModelToken("claude-sonnet-4-5/v1:latest"), true);
  assert.equal(Helpers.isValidModelToken("bad model space"), false);
  assert.equal(Helpers.isValidModelToken("-leading-dash"), false);
  assert.equal(Helpers.isValidModelToken("semi;colon"), false);

  const mockHarnesses = [
    {
      kind: "antigravity",
      display_name: "Antigravity",
      models_live: false,
      model_source: "preset",
      default_model: "pro",
      models: [
        {
          id: "pro",
          label: "旗舰档 (Pro)",
          is_default: true,
          supported_efforts: []
        },
        {
          id: "gemini-4-neon",
          label: "Gemini 4 Neon 系列",
          is_default: false,
          supported_efforts: [
            { id: "low", label: "低 (Low)" },
            { id: "high", label: "高 (High)" }
          ],
          default_effort: "high"
        }
      ]
    },
    {
      kind: "codex",
      display_name: "Codex (ChatGPT)",
      models_live: true,
      model_source: "live",
      default_model: "gpt-6.3-astra",
      models: [
        {
          id: "gpt-6.3-astra",
          label: "GPT-6.3 Astra",
          is_default: true,
          supported_efforts: [
            { id: "low", label: "低 (Low)" },
            { id: "medium", label: "中 (Medium)" },
            { id: "high", label: "高 (High)" },
            { id: "xhigh", label: "超高 (xHigh)" }
          ],
          default_effort: "medium"
        }
      ]
    },
    {
      kind: "claude_code",
      display_name: "Claude Code",
      models_live: true,
      model_source: "cache",
      default_model: "sonnet",
      models: [
        {
          id: "sonnet",
          label: "Sonnet",
          is_default: true,
          supported_efforts: [
            { id: "medium", label: "中 (Medium)" },
            { id: "high", label: "高 (High)" }
          ],
          default_effort: "medium"
        },
        {
          id: "haiku",
          label: "Haiku",
          is_default: false,
          supported_efforts: []
        }
      ]
    }
  ];

  // Antigravity 快捷档位 pro 应锁定思考档位，切换具体系列时解锁联动
  const agyTier = Helpers.resolveModelAndEffortOptions(mockHarnesses[0], "pro", "");
  assert.equal(agyTier.effortLocked, true);
  assert.equal(agyTier.lockReason, "由档位自动决定");
  assert.equal(agyTier.modelsLive, false);

  const agySeries = Helpers.resolveModelAndEffortOptions(mockHarnesses[0], "gemini-4-neon", "high");
  assert.equal(agySeries.effortLocked, false);
  assert.equal(agySeries.efforts.length, 2);
  assert.equal(agySeries.defaultEffortLabel, "高 (High)");

  // Claude Haiku 不支持独立思考档位应锁定；Codex 自定义模型保留标准档位且标记 isCustomModel
  const claudeHaiku = Helpers.resolveModelAndEffortOptions(mockHarnesses[2], "haiku", "");
  assert.equal(claudeHaiku.effortLocked, true);
  assert.equal(claudeHaiku.lockReason, "当前模型不支持独立思考档位");

  const codexCustom = Helpers.resolveModelAndEffortOptions(mockHarnesses[1], "gpt-99-custom", "xhigh");
  assert.equal(codexCustom.isCustomModel, true);
  assert.equal(codexCustom.effortLocked, false);
  assert.equal(codexCustom.effortOutOfCatalog, false);

  const codexOutEffort = Helpers.resolveModelAndEffortOptions(mockHarnesses[1], "gpt-6.3-astra", "persistent");
  assert.equal(codexOutEffort.effortOutOfCatalog, true);

  // 卡片概览摘要应准确且无多余换行/技术噪声
  const botSummary = Helpers.summarizeBotRouting(
    {
      orchestrator_harness: "codex",
      orchestrator_model: "gpt-6.3-astra",
      orchestrator_reasoning_effort: "xhigh",
      default_worker_harness: "claude_code",
      default_worker_model: "",
      default_worker_reasoning_effort: "medium",
      routing_rules: [
        { id: "r1", name: "代码重构", enabled: true },
        { id: "r2", name: "暂停规则", enabled: false },
        { id: "r3", name: "日志排查", enabled: true }
      ]
    },
    mockHarnesses
  );
  assert.equal(botSummary.orchestratorSummary, "Codex · GPT-6.3 Astra · 超高 (xHigh)");
  assert.equal(botSummary.workerSummary, "Claude Code · Sonnet（默认） · 中 (Medium)");
  assert.equal(
    Helpers.formatHarnessModelSummary(
      [{
        kind: "claude_code",
        display_name: "Claude Code",
        models: [{ id: "sonnet", label: "Sonnet（别名·最新均衡）", is_default: true, supported_efforts: [] }]
      }],
      "claude_code",
      "sonnet",
      "medium"
    ),
    "Claude Code · Sonnet"
  );

  // Antigravity 总管留空默认显示 Flash，默认干活留空显示 Pro，与后端运行默认一致
  const agyOrchDefault = Helpers.resolveModelAndEffortOptions(
    {
      kind: "antigravity",
      display_name: "Antigravity",
      default_model: "pro",
      models: [
        { id: "pro", label: "旗舰档 (Pro)", is_default: true, supported_efforts: [] },
        { id: "flash", label: "快速档 (Flash)", is_default: false, supported_efforts: [] }
      ]
    },
    "",
    "",
    "antigravity",
    "orchestrator"
  );
  assert.equal(agyOrchDefault.defaultModelId, "flash");
  assert.equal(agyOrchDefault.defaultModelLabel, "快速档 (Flash)");
  assert.equal(agyOrchDefault.effortLocked, true);
  assert.equal(botSummary.enabledRuleCount, 2);
  assert.equal(botSummary.ruleSummaryText, "已启用 2 条规则（代码重构、日志排查）");

  // 草稿脏状态检测：空差异不算脏，改规则/模型才算脏
  const baseBot = {
    id: "bot-1",
    name: "哈罗",
    channel: "wecom",
    enabled: true,
    orchestrator_harness: "codex",
    orchestrator_model: " ",
    orchestrator_reasoning_effort: null,
    default_worker_harness: "claude_code",
    routing_rules: [{ id: "r1", name: "规则A", keywords: ["a"], target_harness: "codex", enabled: true }]
  };
  const sig = Helpers.computeBotDraftSignature(baseBot);
  const untouched = JSON.parse(JSON.stringify(baseBot));
  untouched.orchestrator_model = "";
  untouched.orchestrator_reasoning_effort = "";
  assert.equal(Helpers.isBotDraftDirty(sig, untouched), false);

  const edited = JSON.parse(JSON.stringify(baseBot));
  edited.routing_rules[0].target_model = "gpt-5.4";
  assert.equal(Helpers.isBotDraftDirty(sig, edited), true);
}

function testMinimalBotConfigHelpers() {
  const harnesses = [
    {
      kind: "codex",
      display_name: "Codex (ChatGPT)",
      default_model: "gpt-6.3-astra",
      models: [
        {
          id: "gpt-6.3-astra",
          label: "GPT-6.3-Astra",
          is_default: true,
          supported_efforts: [
            { id: "low", label: "低 (Low)" },
            { id: "medium", label: "中 (Medium)" },
            { id: "high", label: "高 (High)" }
          ],
          default_effort: "medium"
        }
      ]
    },
    {
      kind: "claude_code",
      display_name: "Claude Code",
      default_model: "sonnet",
      models: [
        {
          id: "sonnet",
          label: "Sonnet（别名·最新均衡）",
          is_default: true,
          supported_efforts: [
            { id: "medium", label: "中 (Medium)" },
            { id: "high", label: "高 (High)" }
          ]
        }
      ]
    },
    {
      kind: "custom_agent",
      display_name: "DeepSeek Agent",
      default_model: "ds-r2",
      models: []
    }
  ];

  assert.equal(Helpers.formatHarnessShortName(harnesses, "claude_code"), "Claude");
  assert.equal(Helpers.formatHarnessShortName(harnesses, "codex"), "Codex");
  assert.equal(Helpers.formatHarnessShortName(harnesses, "antigravity"), "Antigravity");
  assert.equal(Helpers.formatHarnessShortName(harnesses, "custom_agent"), "DeepSeek Agent");

  assert.equal(Helpers.formatCompactEffortLabel(""), "自动");
  assert.equal(Helpers.formatCompactEffortLabel("medium"), "中");
  assert.equal(Helpers.formatCompactEffortLabel("xhigh"), "超高");
  assert.equal(Helpers.formatCompactEffortLabel("custom_level", [{ id: "custom_level", label: "深度 (Deep)" }]), "深度");

  assert.deepEqual(
    Helpers.parseKeywordTokens("打开网页，浏览器, 飞书文档、知识库\n浏览器", ["打开网页"]),
    ["打开网页", "浏览器", "飞书文档", "知识库"]
  );
  assert.deepEqual(Helpers.parseKeywordTokens(" , ， \n ", []), []);

  assert.equal(
    Helpers.formatRuleModelDisplay(harnesses, "codex", "gpt-6.3-astra", "high"),
    "GPT-6.3-Astra · 高"
  );
  assert.equal(
    Helpers.formatRuleModelDisplay(harnesses, "claude_code", "", ""),
    "Sonnet"
  );
  assert.equal(
    Helpers.formatRuleModelDisplay(harnesses, "codex", "gpt-5.4", ""),
    "gpt-5.4"
  );
}

function testChannelsAndPermissionGroupHelpers() {
  const defaults = Helpers.createDefaultPermissionGroups();
  assert.equal(defaults.length, 3);
  assert.equal(defaults[0].id, "super_admin");
  assert.equal(defaults[0].is_super_admin, true);
  assert.equal(defaults[1].id, "readonly");
  assert.equal(defaults[1].allow_spawn_task, true);
  assert.equal(defaults[1].readonly_only, true);
  assert.equal(defaults[2].id, "guest");
  assert.equal(defaults[2].allow_spawn_task, false);

  assert.deepEqual(
    Helpers.normalizeCustomPermissionRules([" 禁止对外报价 ", "", "禁止对外报价", "仅查飞书文档"]),
    ["禁止对外报价", "仅查飞书文档"]
  );

  // 老机器人配置迁移：无 channels / permission_groups 时自动生成默认 3 组与主渠道，并把 owner_user_ids 迁入超级管理员私聊
  const legacyBot = {
    id: "bot-legacy",
    name: "老助手",
    channel: "wecom",
    enabled: true,
    app_id: "aib_test_123",
    secret: "",
    owner_user_ids: ["woOwner001", "dm:woOwner002"]
  };
  Helpers.normalizeBotChannelsAndPermissions(legacyBot);
  assert.equal(legacyBot.permission_groups.length, 3);
  assert.equal(legacyBot.channels.length, 1);
  assert.equal(legacyBot.channels[0].id, "ch_primary");
  assert.equal(legacyBot.channels[0].default_permission_group_id, "guest");
  assert.equal(legacyBot.channels[0].window_configs.length, 2);
  assert.equal(legacyBot.channels[0].window_configs[0].session_key, "dm:woOwner001");
  assert.equal(legacyBot.channels[0].window_configs[0].permission_group_id, "super_admin");
  assert.equal(legacyBot.channels[0].window_configs[1].session_key, "dm:woOwner002");

  // 统计引用次数与摘要文案
  const refsSuper = Helpers.countPermissionGroupReferences(legacyBot, "super_admin");
  assert.equal(refsSuper.channelDefaultCount, 0);
  assert.equal(refsSuper.windowCount, 2);
  const refsGuest = Helpers.countPermissionGroupReferences(legacyBot, "guest");
  assert.equal(refsGuest.channelDefaultCount, 1);
  assert.equal(refsGuest.windowCount, 0);

  assert.ok(Helpers.summarizePermissionGroup(defaults[0]).includes("全部能力开放"));
  assert.ok(Helpers.summarizePermissionGroup(defaults[1]).includes("只读任务"));
  assert.ok(Helpers.summarizePermissionGroup(defaults[2]).includes("仅纯聊天"));

  // 草稿脏状态检测：改自定义规则或改渠道默认权限组应判定为脏
  const baseSig = Helpers.computeBotDraftSignature(legacyBot);
  const editedRule = JSON.parse(JSON.stringify(legacyBot));
  editedRule.permission_groups[1].custom_rules.push("禁止泄露报价");
  assert.equal(Helpers.isBotDraftDirty(baseSig, editedRule), true);

  const editedDefault = JSON.parse(JSON.stringify(legacyBot));
  editedDefault.channels[0].default_permission_group_id = "readonly";
  assert.equal(Helpers.isBotDraftDirty(baseSig, editedDefault), true);
}

function testChatAndMemoryReorgHelpers() {
  // 1. 历史 tab 标识与 URL hash 兼容性（首次打开 / 未知旧页签默认落到第 1 项「聊天」messages）
  assert.equal(Helpers.normalizeTabId("tasks"), "tasks");
  assert.equal(Helpers.normalizeTabId("#board"), "tasks");
  assert.equal(Helpers.normalizeTabId("messages"), "messages");
  assert.equal(Helpers.normalizeTabId("#chat"), "messages");
  assert.equal(Helpers.normalizeTabId("sessions"), "memory");
  assert.equal(Helpers.normalizeTabId("#sessions"), "memory");
  assert.equal(Helpers.normalizeTabId("memory"), "memory");
  assert.equal(Helpers.normalizeTabId("skills"), "memory");
  assert.equal(Helpers.normalizeTabId("bots"), "bots");
  assert.equal(Helpers.normalizeTabId("settings"), "bots");
  assert.equal(Helpers.normalizeTabId("simulator"), "simulator");
  assert.equal(Helpers.normalizeTabId("debug"), "simulator");
  assert.equal(Helpers.normalizeTabId("unknown_legacy_tab"), "messages");
  assert.equal(Helpers.normalizeTabId(""), "messages");
  assert.equal(Helpers.normalizeTabId(null), "messages");
  assert.equal(Helpers.normalizeTabId(undefined), "messages");

  // 2. 会话过滤（自动剔除 sim_* 模拟假账号 + 主人置顶 + 私聊/群聊筛选 + 搜索）
  const sessions = [
    { session_key: "dm:sim_owner", chat_id: "sim_owner", chat_type: "dm", trust_tier: "owner", resolved_display_name: "本地模拟", updated_at: 9000 },
    { session_key: "group:g1", chat_id: "g1", chat_type: "group", trust_tier: "internal", resolved_display_name: "产品交付群", last_message_preview: "周发布核对清单", last_message_at: 5000 },
    { session_key: "dm:u_owner", chat_id: "u_owner", chat_type: "dm", trust_tier: "owner", is_owner_dm: true, resolved_display_name: "主人", last_message_preview: "好的收到", last_message_at: 1000 },
    { session_key: "dm:u_zhang", chat_id: "u_zhang", chat_type: "dm", trust_tier: "internal", resolved_display_name: "研发老张", last_message_preview: "接口字段已对齐", last_message_at: 3000 }
  ];
  const allSorted = Helpers.filterAndSortChatSessions(sessions, { type: "all", query: "" });
  assert.equal(allSorted.length, 3);
  assert.equal(allSorted[0].session_key, "dm:u_owner");
  assert.equal(allSorted[1].session_key, "group:g1");
  assert.equal(allSorted[2].session_key, "dm:u_zhang");

  const onlyGroups = Helpers.filterAndSortChatSessions(sessions, { type: "group", query: "" });
  assert.equal(onlyGroups.length, 1);
  assert.equal(onlyGroups[0].session_key, "group:g1");

  const searchHit = Helpers.filterAndSortChatSessions(sessions, { type: "all", query: "接口字段" });
  assert.equal(searchHit.length, 1);
  assert.equal(searchHit[0].session_key, "dm:u_zhang");

  // 严格遵守 #92 撤权不变量：后端显式传 is_owner_dm=false 时，绝不被陈旧 trust_tier="owner" 置顶
  const revokedSessions = [
    { session_key: "dm:u_revoked", chat_id: "u_revoked", chat_type: "dm", trust_tier: "owner", is_owner_dm: false, resolved_display_name: "已撤权用户", last_message_at: 1000 },
    { session_key: "group:g_newer", chat_id: "g_newer", chat_type: "group", trust_tier: "internal", is_owner_dm: false, resolved_display_name: "最新群聊", last_message_at: 5000 }
  ];
  const revokedSorted = Helpers.filterAndSortChatSessions(revokedSessions, { type: "all", query: "" });
  assert.equal(revokedSorted[0].session_key, "group:g_newer");

  // 3. 紧凑会话时间格式化
  const refNow = new Date(2026, 11, 14, 19, 0, 0).getTime();
  assert.equal(
    Helpers.formatCompactSessionTime(new Date(2026, 11, 14, 9, 5, 0).getTime(), refNow),
    "09:05"
  );
  assert.equal(
    Helpers.formatCompactSessionTime(new Date(2026, 11, 13, 21, 0, 0).getTime(), refNow),
    "昨天"
  );
  assert.equal(
    Helpers.formatCompactSessionTime(new Date(2026, 11, 10, 10, 0, 0).getTime(), refNow),
    "12/10"
  );
  assert.equal(
    Helpers.formatCompactSessionTime(new Date(2025, 11, 10, 10, 0, 0).getTime(), refNow),
    "2025/12/10"
  );

  // 4. 长期记忆有效分节统计
  assert.equal(
    Helpers.countMemoryValidSections("## 对外公开口径\n- a\n## 内部协作偏好\n- b\n## 主人专属偏好\n- c\n## 未分类\n- d"),
    3
  );

  // 5. 技能按状态分组计数与核心预览截断
  const cands = [
    { candidate_id: "1", status: "pending_review" },
    { candidate_id: "2", status: "pending_review" },
    { candidate_id: "3", status: "installed" },
    { candidate_id: "4", status: "rejected" }
  ];
  const pendingRes = Helpers.filterSkillsByStatus(cands, "pending_review");
  assert.equal(pendingRes.items.length, 2);
  assert.deepEqual(pendingRes.counts, { pending_review: 2, installed: 1, rejected: 1 });
  const installedRes = Helpers.filterSkillsByStatus(cands, "installed");
  assert.equal(installedRes.items.length, 1);

  const preview = Helpers.buildSkillPreviewSnippet("l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8", 5);
  assert.equal(preview.truncated, true);
  assert.equal(preview.totalLines, 8);
  assert.equal(preview.snippet.split("\n").length, 5);
}

function testTelegramChannelHelpers() {
  assert.equal(Helpers.formatChannelShortLabel("telegram", "dm:tg_12345"), "Telegram");
  assert.equal(Helpers.formatChannelShortLabel("", "group:tg_-100123456"), "Telegram");
  assert.equal(Helpers.formatChannelShortLabel("wecom", "dm:wo7Vv_abc"), "企微");

  assert.equal(Helpers.normalizeChannelSessionKey("telegram", "dm", "987654321"), "dm:tg_987654321");
  assert.equal(Helpers.normalizeChannelSessionKey("telegram", "group", "-1001234567890"), "group:tg_-1001234567890");
  assert.equal(Helpers.normalizeChannelSessionKey("telegram", "dm", "tg_987654321"), "dm:tg_987654321");
  assert.equal(Helpers.normalizeChannelSessionKey("wecom", "dm", "wo7Vv_123"), "dm:wo7Vv_123");

  const botWithTg = {
    id: "bot-tg",
    name: "随身助手",
    channel: "wecom",
    enabled: true,
    channels: [
      {
        id: "ch_tg_1",
        name: "",
        channel: "telegram",
        enabled: true,
        app_id: "",
        secret: "",
        proxy_url: " socks5://127.0.0.1:1080 ",
        bot_username: "@HaroBot",
        default_permission_group_id: "guest",
        window_configs: []
      }
    ],
    permission_groups: Helpers.createDefaultPermissionGroups()
  };
  Helpers.normalizeBotChannelsAndPermissions(botWithTg);
  assert.equal(botWithTg.channels[0].name, "Telegram · 随身助手");
  assert.equal(botWithTg.channels[0].proxy_url, "socks5://127.0.0.1:1080");
  assert.equal(botWithTg.channels[0].bot_username, "HaroBot");

  const sig1 = Helpers.computeBotDraftSignature(botWithTg);
  const editedProxy = JSON.parse(JSON.stringify(botWithTg));
  editedProxy.channels[0].proxy_url = "http://127.0.0.1:7890";
  assert.equal(Helpers.isBotDraftDirty(sig1, editedProxy), true);
}

function testLocalBotAndDesktopChatHelpers() {
  // 1. 纯本地零渠道机器人归一化后必须保留空 channels，不得自动补企微占位渠道
  const localBot = {
    id: "bot-local-1",
    name: "纯本地助手",
    channel: "wecom",
    enabled: true,
    app_id: "",
    secret: "",
    owner_user_ids: [],
    channels: [],
    channels_initialized: true,
    permission_groups: []
  };
  Helpers.normalizeBotChannelsAndPermissions(localBot);
  assert.equal(localBot.channels.length, 0);
  assert.equal(localBot.channels_initialized, true);
  assert.equal(localBot.permission_groups.length, 3);
  assert.equal(Helpers.isLocalOnlyBot(localBot), true);

  // 2. 桌面直聊短标签与会话判定
  assert.equal(Helpers.isDesktopLocalSession("desktop_dm:bot-local-1"), true);
  assert.equal(Helpers.isDesktopLocalSession({ session_key: "dm:wo7Vv_abc" }), false);
  assert.equal(Helpers.formatChannelShortLabel("desktop", "desktop_dm:bot-local-1"), "本地");
  assert.equal(Helpers.formatChannelShortLabel("", "desktop_dm:bot-local-1"), "本地");

  // 3. 删除机器人最后一个外部渠道时能正确检测草稿脏状态
  const hadCh = {
    id: "bot-a",
    name: "办公助手",
    channel: "wecom",
    enabled: true,
    app_id: "aib1",
    secret: "",
    channels_initialized: true,
    channels: [{ id: "ch_primary", name: "企微", channel: "wecom", enabled: true, app_id: "aib1", secret: "", default_permission_group_id: "guest", window_configs: [] }],
    permission_groups: Helpers.createDefaultPermissionGroups()
  };
  const sigBefore = Helpers.computeBotDraftSignature(hadCh);
  const afterRemove = JSON.parse(JSON.stringify(hadCh));
  afterRemove.channels = [];
  afterRemove.app_id = "";
  assert.equal(Helpers.isBotDraftDirty(sigBefore, afterRemove), true);
  assert.equal(Helpers.isLocalOnlyBot(afterRemove), true);

  // 4. 查找主人直聊窗口与非主人只读提示文案
  const ownerSess = Helpers.findOwnerDesktopChatSession([
    { session_key: "group:wr_1", chat_type: "group", can_desktop_chat: false },
    { session_key: "dm:wo_owner", chat_type: "dm", can_desktop_chat: true }
  ]);
  assert.equal(ownerSess && ownerSess.session_key, "dm:wo_owner");
  assert.equal(Helpers.findOwnerDesktopChatSession([{ session_key: "group:wr_1", can_desktop_chat: false }]), null);

  const groupNotice = Helpers.buildChatReadonlyFooterNotice({ session_key: "group:wr_1", chat_type: "group", channel: "wecom" }, "企微");
  assert.ok(groupNotice.includes("仅支持在「主人」直聊窗口发消息"), groupNotice);
  assert.ok(groupNotice.includes("群聊窗口"), groupNotice);

  const externalDmNotice = Helpers.buildChatReadonlyFooterNotice({ session_key: "dm:wo_colleague", chat_type: "dm", channel: "wecom" }, "企微");
  assert.ok(externalDmNotice.includes("仅支持在「主人」直聊窗口发消息"), externalDmNotice);
  assert.ok(externalDmNotice.includes("非主人私聊窗口"), externalDmNotice);

  const summaryNotice = Helpers.buildChatReadonlyFooterNotice(null, "");
  assert.ok(summaryNotice.includes("汇总视图"), summaryNotice);
}

function testTaskResumeUiHelpers() {
  assert.equal(Helpers.canResumeTask({ status: "failed" }), true);
  assert.equal(Helpers.canResumeTask({ status: "cancelled" }), true);
  assert.equal(Helpers.canResumeTask({ status: "running" }), false);
  assert.equal(Helpers.canResumeTask({ status: "queued" }), false);
  assert.equal(Helpers.canResumeTask({ status: "done" }), false);
  assert.equal(Helpers.canResumeTask(null), false);

  assert.equal(Helpers.hasReusableWorkerSession({ worker_session_id: "agy:abc-123" }), true);
  assert.equal(Helpers.hasReusableWorkerSession({ worker_session_id: "   " }), false);
  assert.equal(
    Helpers.hasReusableWorkerSession({
      sessions: [{ role: "worker", engine_session_id: "thread-9" }]
    }),
    true
  );
  assert.equal(
    Helpers.hasReusableWorkerSession({
      sessions: [{ role: "orchestrator", engine_session_id: "orch-1" }]
    }),
    false
  );

  assert.equal(
    Helpers.buildResumeToastMessage({ short_id: 146, task_id: "T-1" }, { short_ref: "#146", reused_session: true }),
    "已触发 #146 沿用原会话继续执行…"
  );
  assert.equal(
    Helpers.buildResumeToastMessage({ short_id: 146, task_id: "T-1" }, { short_ref: "#146", reused_session: false }),
    "未找到可复用原会话，已触发 #146 在原工作目录继续执行…"
  );

  assert.equal(
    Helpers.sanitizeProgressNote("中枢已重启，正在沿用原会话自动续跑（第 1/2 次）..."),
    "中枢已重启，正在沿用原会话自动续跑（第 1/2 次）..."
  );
  assert.equal(
    Helpers.sanitizeProgressNote("正在沿用原会话继续执行..."),
    "正在沿用原会话继续执行..."
  );
  assert.equal(
    Helpers.isActiveResumingTask({ status: "running", progress_note: "正在沿用原会话继续执行..." }),
    true
  );
  assert.equal(
    Helpers.isActiveResumingTask({ status: "done", progress_note: "正在沿用原会话继续执行..." }),
    false
  );
}

testSanitizeProgressNote();
testBuildCardBriefText();
testDebugTraceTurnAndSpeaker();
testOpenClientAndSyncFlags();
testThemeColorPaletteHelpers();
function testFirstBotOnboardingHelpers() {
  // 1. 精准触发条件：仅 0 机器人且未跳过时自动弹出，老用户（>=1 机器人）永不打扰
  assert.strictEqual(Helpers.shouldShowFirstBotOnboarding([], false), true);
  assert.strictEqual(Helpers.shouldShowFirstBotOnboarding([], true), false);
  assert.strictEqual(Helpers.shouldShowFirstBotOnboarding([{ id: "bot-1" }], false), false);
  assert.strictEqual(Helpers.shouldShowFirstBotOnboarding([{ id: "bot-1" }], true), false);
  assert.strictEqual(Helpers.shouldShowFirstBotOnboarding(null, false), false);

  // 2. 自动探测本机可用 AI 引擎与默认模型
  const pickedAvail = Helpers.pickDefaultOnboardingHarnessAndModel([
    { kind: "antigravity", display_name: "Antigravity", available: false, models: [{ id: "flash", label: "Flash" }] },
    {
      kind: "codex",
      display_name: "Codex",
      available: true,
      default_model: "gpt-5.4",
      models: [{ id: "gpt-5.4", label: "GPT-5.4", is_default: true }]
    }
  ]);
  assert.strictEqual(pickedAvail.harness, "codex");
  assert.strictEqual(pickedAvail.model, "gpt-5.4");
  assert.strictEqual(pickedAvail.detectedAvailable, true);

  const pickedNone = Helpers.pickDefaultOnboardingHarnessAndModel([
    { kind: "antigravity", display_name: "Antigravity", available: false, models: [{ id: "flash", label: "Flash" }] }
  ]);
  assert.strictEqual(pickedNone.harness, "antigravity");
  assert.strictEqual(pickedNone.model, "flash");
  assert.strictEqual(pickedNone.detectedAvailable, false);

  // 3. 构造首次创建机器人载荷：默认不接外部渠道
  const emptyNameRes = Helpers.buildOnboardingBotPayload({ name: "   " }, {}, []);
  assert.strictEqual(emptyNameRes.ok, false);

  const zeroChRes = Helpers.buildOnboardingBotPayload(
    {
      name: "哈罗助手",
      harness: "antigravity",
      model: "flash",
      attachChannel: false
    },
    { default_workspace_root: "/Users/demo/haro" },
    []
  );
  assert.strictEqual(zeroChRes.ok, true);
  assert.strictEqual(zeroChRes.payload.id, "");
  assert.strictEqual(zeroChRes.payload.name, "哈罗助手");
  assert.strictEqual(zeroChRes.payload.channels_initialized, true);
  assert.deepStrictEqual(zeroChRes.payload.channels, []);
  assert.strictEqual(zeroChRes.payload.orchestrator_harness, "antigravity");
  assert.strictEqual(zeroChRes.payload.orchestrator_model, "flash");
  assert.strictEqual(zeroChRes.payload.default_worker_harness, "antigravity");
  assert.strictEqual(zeroChRes.payload.default_worker_model, null);
  assert.strictEqual(zeroChRes.payload.workspace_root, "/Users/demo/haro");
  assert.ok(Array.isArray(zeroChRes.payload.permission_groups) && zeroChRes.payload.permission_groups.length >= 3);

  // 4. 可选顺手配置企业微信或 Telegram 渠道时校验凭据
  const badWecom = Helpers.buildOnboardingBotPayload(
    { name: "办公助手", harness: "codex", model: "gpt-5.4", attachChannel: true, channelKind: "wecom", appId: "aib_1", secret: "" },
    {},
    []
  );
  assert.strictEqual(badWecom.ok, false);

  const okWecom = Helpers.buildOnboardingBotPayload(
    { name: "办公助手", harness: "codex", model: "gpt-5.4", attachChannel: true, channelKind: "wecom", appId: "aib_1", secret: "sec_1" },
    {},
    []
  );
  assert.strictEqual(okWecom.ok, true);
  assert.strictEqual(okWecom.payload.channels.length, 1);
  assert.strictEqual(okWecom.payload.channels[0].channel, "wecom");
  assert.strictEqual(okWecom.payload.channels[0].app_id, "aib_1");
  assert.strictEqual(okWecom.payload.channels[0].secret, "sec_1");
  assert.strictEqual(okWecom.payload.default_worker_model, "gpt-5.4");

  const okTg = Helpers.buildOnboardingBotPayload(
    { name: "电报助手", harness: "codex", model: "", attachChannel: true, channelKind: "telegram", secret: "123:ABC", proxyUrl: "http://127.0.0.1:7890" },
    {},
    []
  );
  assert.strictEqual(okTg.ok, true);
  assert.strictEqual(okTg.payload.channels.length, 1);
  assert.strictEqual(okTg.payload.channels[0].channel, "telegram");
  assert.strictEqual(okTg.payload.channels[0].secret, "123:ABC");
  assert.strictEqual(okTg.payload.channels[0].proxy_url, "http://127.0.0.1:7890");
}

function testChannelDeleteAndLegacyKookCardHelpers() {
  const bot = {
    id: "bot-wecom-main",
    name: "哈罗",
    channel: "wecom",
    enabled: true,
    app_id: "aib_old",
    secret: "sec_old",
    owner_user_ids: ["wo_old", "kook_3597329697"],
    channels_initialized: true,
    permission_groups: Helpers.createDefaultPermissionGroups(),
    channels: [
      {
        id: "ch_primary",
        name: "企业微信 · 哈罗",
        channel: "wecom",
        enabled: true,
        app_id: "aib_old",
        secret: "sec_old",
        proxy_url: "",
        bot_username: "",
        default_permission_group_id: "guest",
        window_configs: [{ session_key: "dm:wo_old", reply_mode: "auto", permission_group_id: "super_admin" }]
      },
      {
        id: "ch_kook_1",
        name: "KOOK · 哈罗",
        channel: "kook",
        enabled: true,
        app_id: "",
        secret: "1/kook==",
        proxy_url: "",
        bot_username: "Haro#8888",
        default_permission_group_id: "guest",
        window_configs: [{ session_key: "dm:kook_3597329697", reply_mode: "auto", permission_group_id: "super_admin" }]
      }
    ]
  };

  // 1. 删除 ch_primary 企微渠道后切到剩余 KOOK 渠道，并清理旧企微字段与主人
  const r1 = Helpers.removeChannelFromBotDraft(bot, "ch_primary");
  assert.ok(r1.removed && r1.removed.id === "ch_primary");
  assert.strictEqual(r1.remainingCount, 1);
  assert.strictEqual(r1.nextActiveChannelId, "ch_kook_1");
  assert.strictEqual(bot.channels_initialized, true);
  assert.strictEqual(bot.channel, "kook");
  assert.strictEqual(bot.enabled, true);
  assert.strictEqual(bot.app_id, "");
  assert.deepStrictEqual(bot.owner_user_ids, ["kook_3597329697"]);
  Helpers.normalizeBotChannelsAndPermissions(bot);
  assert.strictEqual(bot.channels.length, 1);
  assert.strictEqual(bot.channels[0].id, "ch_kook_1");

  // 2. 删除最后一个渠道后转为纯本地机器人，再执行 normalize 绝不复活 ch_primary
  const r2 = Helpers.removeChannelFromBotDraft(bot, "ch_kook_1");
  assert.strictEqual(r2.remainingCount, 0);
  assert.strictEqual(r2.nextActiveChannelId, "");
  assert.strictEqual(bot.channels_initialized, true);
  assert.strictEqual(bot.enabled, true);
  assert.strictEqual(bot.app_id, "");
  assert.strictEqual(bot.secret, "");
  assert.deepStrictEqual(bot.owner_user_ids, []);
  assert.strictEqual(Helpers.isLocalOnlyBot(bot), true);
  Helpers.normalizeBotChannelsAndPermissions(bot);
  assert.strictEqual(bot.channels.length, 0);

  // 3. 历史旧 KOOK CardMessage JSON 只读兜底解析
  const singleImgCard = JSON.stringify([
    {
      type: "card",
      modules: [
        {
          type: "container",
          elements: [
            { type: "image", src: "https://img.kookapp.cn/assets/2026-12/27/legacy.png" }
          ]
        }
      ]
    }
  ]);
  const parsedSingle = Helpers.parseLegacyKookCardContent(singleImgCard);
  assert.ok(parsedSingle && parsedSingle.isLegacyCard);
  assert.strictEqual(parsedSingle.text, "");
  assert.strictEqual(parsedSingle.images.length, 1);
  assert.strictEqual(parsedSingle.images[0].src, "https://img.kookapp.cn/assets/2026-12/27/legacy.png");
  assert.strictEqual(parsedSingle.previewText, "[图片]");

  const mixedCard = JSON.stringify([
    {
      type: "card",
      modules: [
        { type: "header", text: { type: "plain-text", content: "测试卡片" } },
        {
          type: "section",
          text: { type: "kmarkdown", content: "点击 (ins)链接(ins)" },
          accessory: {
            type: "button",
            click: "link",
            value: "https://example.com/doc",
            text: { type: "plain-text", content: "打开文档" }
          }
        },
        {
          type: "image-group",
          elements: [
            { type: "image", src: "https://evil.example/tracker.png" },
            { type: "image", src: "javascript:alert(1)" },
            { type: "image", src: "https://img.kaiheila.cn/assets/ok.jpg" }
          ]
        }
      ]
    }
  ]);
  const parsedMixed = Helpers.parseLegacyKookCardContent(mixedCard);
  assert.ok(parsedMixed && parsedMixed.isLegacyCard);
  assert.ok(parsedMixed.text.includes("测试卡片"));
  assert.ok(parsedMixed.text.includes("点击 链接"));
  assert.ok(parsedMixed.text.includes("[打开文档](https://example.com/doc)"));
  // 仅放行可信 KOOK CDN HTTPS 图片，拦截第三方与 javascript: 链接
  assert.strictEqual(parsedMixed.images.length, 1);
  assert.strictEqual(parsedMixed.images[0].src, "https://img.kaiheila.cn/assets/ok.jpg");

  // 普通文本与非卡片 JSON 不误触发
  assert.strictEqual(Helpers.parseLegacyKookCardContent("你好世界"), null);
  assert.strictEqual(Helpers.parseLegacyKookCardContent("{\"a\":1}"), null);

  // 4. 桌面端外部超链接分类与协议白名单校验
  const extHttps = Helpers.classifyExternalBrowserLink("https://github.com/haro/repo?a=1&b=2#top", "http://tauri.localhost");
  assert.deepStrictEqual(extHttps, {
    isExternal: true,
    blocked: false,
    safeUrl: "https://github.com/haro/repo?a=1&b=2#top"
  });
  const extOtherLocalPort = Helpers.classifyExternalBrowserLink("http://127.0.0.1:18766/app", "http://127.0.0.1:8787");
  assert.strictEqual(extOtherLocalPort.isExternal, true);
  assert.strictEqual(extOtherLocalPort.blocked, false);

  // 同源内部路由、相对路径与锚点保持应用内处理
  assert.strictEqual(Helpers.classifyExternalBrowserLink("#tasks", "http://tauri.localhost").isExternal, false);
  assert.strictEqual(Helpers.classifyExternalBrowserLink("/api/messages/image?msg_uid=1", "http://127.0.0.1:8787").isExternal, false);
  assert.strictEqual(Helpers.classifyExternalBrowserLink("http://127.0.0.1:8787/index.html", "http://127.0.0.1:8787").isExternal, false);
  assert.strictEqual(Helpers.classifyExternalBrowserLink("http://tauri.localhost/index.html", "http://tauri.localhost").isExternal, false);

  // 危险协议与内嵌凭据拦截
  for (const unsafe of [
    "file:///C:/Windows/win.ini",
    "javascript:alert(1)",
    "data:text/html,hi",
    "https://user:pass@example.com/"
  ]) {
    const res = Helpers.classifyExternalBrowserLink(unsafe, "http://tauri.localhost");
    assert.strictEqual(res.isExternal, false);
    assert.strictEqual(res.blocked, true, "must block " + unsafe);
  }
}

testWorkspaceFormAndPreviewHelpers();
testModelEffortAndBotRoutingHelpers();
testMinimalBotConfigHelpers();
testChannelsAndPermissionGroupHelpers();
testChatAndMemoryReorgHelpers();
testTelegramChannelHelpers();
testLocalBotAndDesktopChatHelpers();
testFirstBotOnboardingHelpers();
testTaskResumeUiHelpers();
testChannelDeleteAndLegacyKookCardHelpers();
console.log("ALL UI HELPERS UNIT TESTS PASSED (15/15)");

for (const [kind, id, label] of [["discord", "123456", "Discord"], ["slack", "C123~1700000000.001", "Slack"]]) {
  assert.equal(Helpers.formatChannelShortLabel(kind, ""), label);
  assert.equal(Helpers.normalizeChannelSessionKey(kind, "group", id), "group:" + kind + "_" + id);
  assert.equal(Helpers.formatChannelShortLabel("", "group:" + kind + "_" + id), label);
}
console.log("Overseas channel labels and Thread routing passed");
