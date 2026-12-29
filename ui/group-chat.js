(function (root) {
  "use strict";
  const defaults = { role: "", debounce_sec: 10, cooldown_sec: 60, hourly_limit: 8, context_limit: 20, gatekeeper_model: null, gatekeeper_engine: null };
  function config(raw) {
    const value = Object.assign({}, defaults, raw || {});
    value.role = String(value.role || "").trim();
    if (Array.from(value.role).length > 120) throw new Error("群定位最多 120 字");
    [["debounce_sec", 1, 60], ["cooldown_sec", 10, 3600], ["hourly_limit", 0, 60], ["context_limit", 1, 20]].forEach(function (rule) {
      const rawValue = value[rule[0]];
      const n = Number(rawValue);
      if (rawValue === "" || !Number.isInteger(n) || n < rule[1] || n > rule[2]) throw new Error("群聊参数超出范围：" + rule[0]);
      value[rule[0]] = n;
    });
    value.gatekeeper_model = String(value.gatekeeper_model || "").trim() || null;
    if (value.gatekeeper_model && !/^[a-zA-Z0-9][a-zA-Z0-9._:/-]{0,127}$/.test(value.gatekeeper_model)) throw new Error("门卫模型名无效");
    return value;
  }
  function modes(group) {
    return group ? [["mention_only", "仅 @ 回复"], ["auto", "智能插话"]] : [["auto", "自动回复"], ["mention_only", "仅 @ 回复"], ["silent", "静默观察"]];
  }
  function canPullHistory(session) { return !!session && session.chat_type === "group" && /^group:(?:kook_[0-9]+|discord_[0-9]+|slack_[CG][A-Z0-9]+(?:~[0-9]+\.[0-9]+)?)$/.test(session.session_key || "") && !session.is_virtual; }
  const api = { defaults: defaults, config: config, modes: modes, canPullHistory: canPullHistory };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.HaroGroupChat = api;
})(typeof window !== "undefined" ? window : globalThis);
