(function (root, factory) {
  const api = factory();
  if (typeof module === "object" && module.exports) module.exports = api;
  else root.HaroChannels = api;
})(typeof globalThis !== "undefined" ? globalThis : this, function () {
  const entries = [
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
  const protocol = {
    wecom: { shortName: "企微", aliases: [], prefix: "" },
    telegram: { shortName: "Telegram", aliases: ["tg"], prefix: "tg_", rawTarget: /^-?\d+$/ },
    kook: { shortName: "KOOK", aliases: ["kaiheila"], prefix: "kook_", rawTarget: /^\d+$/ },
    discord: { shortName: "Discord", aliases: [], prefix: "discord_", rawTarget: /^\d+$/ },
    slack: { shortName: "Slack", aliases: [], prefix: "slack_", rawTarget: /^[CDG][A-Z0-9]+(?:~[0-9]+\.[0-9]+)?$/ },
    feishu: { shortName: "飞书", aliases: [], prefix: "" },
    dingtalk: { shortName: "钉钉", aliases: [], prefix: "" }
  };
  entries.forEach(function (e) { Object.assign(e, protocol[e.kind]); });
  const byKind = Object.fromEntries(entries.map(function (entry) { return [entry.kind, Object.freeze(entry)]; }));
  return Object.freeze({ entries: Object.freeze(entries), get: function (kind) { return byKind[kind] || null; },
    name: function (kind) { return byKind[kind] ? byKind[kind].name : kind; },
    shortLabel: function (channel, session) {
      const ch = String(channel || "").trim().toLowerCase();
      const sk = String(session || "").trim().toLowerCase();
      if (ch === "desktop" || sk.startsWith("desktop_dm:")) return "本地";
      const match = entries.find(function (e) {
        return e.kind !== "wecom" && (e.kind === ch || e.aliases.includes(ch) || (e.prefix && (sk.startsWith("dm:" + e.prefix) || sk.startsWith("group:" + e.prefix))));
      });
      return match ? match.shortName : "企微";
    },
    normalizeTarget: function (kind, bare) {
      const e = byKind[String(kind || "").toLowerCase()];
      return e && e.prefix && e.rawTarget && e.rawTarget.test(bare) ? e.prefix + bare : bare;
    },
    supported: function (kind) { return Boolean(byKind[kind] && byKind[kind].supported); }
  });
});
