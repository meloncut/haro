import assert from "node:assert/strict";
import { createRequire } from "node:module";
import fs from "node:fs";
import vm from "node:vm";
const require = createRequire(import.meta.url),
  {
    reviewPayload,
    parseLedger,
    capacity,
    defaultProject,
  } = require("../ui/memory-context.js");
let count = 0;
const check = (...args) => {
  assert.ok(...args);
  count++;
};
assert.deepEqual(
  reviewPayload(
    { id: "new", rev: 2, supersedes_id: "old" },
    [{ id: "old", rev: 4 }],
    true,
  ),
  { id: "new", expected_rev: 2, accept: true, supersedes_rev: 4 },
);
count++;
check(capacity("中".repeat(683)).over);
check(!capacity("a".repeat(2048)).over);
check(capacity("中").used === 3);
check(parseLedger({ decisions_json: "null" }).decisions.error);
check(parseLedger({ decisions_json: "bad" }).items.length === 0);
check(
  defaultProject([
    { id: "a", pending_count: 0, last_active: 20 },
    { id: "b", pending_count: 1, last_active: 1 },
  ]) === "b",
);
check(
  defaultProject(
    [
      { id: "a", pending_count: 0, last_active: 20 },
      { id: "b", pending_count: 1, last_active: 1 },
    ],
    "a",
  ) === "a",
);
const js = fs.readFileSync(
  new URL("../ui/memory-context.js", import.meta.url),
  "utf8",
);
const html = fs.readFileSync(
  new URL("../ui/index.html", import.meta.url),
  "utf8",
);
check(!js.includes(".innerHTML"), "untrusted originals must be text nodes");
for (const id of [
  "context-cwd",
  "context-session-filter",
  "context-task-filter",
  "context-checkpoint-task",
  "context-checkpoint-body",
  "context-execution-mode",
])
  check(!html.includes('id="' + id + '"'));
class Element {
  constructor(tag = "div") {
    this.tag = tag;
    this.children = [];
    this.listeners = {};
    this.value = "";
    this.textContent = "";
    this.attrs = {};
    this.hidden = false;
    this.disabled = false;
    this.open = false;
  }
  append(...children) {
    this.children.push(...children);
  }
  replaceChildren(...children) {
    this.children = children;
  }
  addEventListener(event, fn) {
    this.listeners[event] = fn;
  }
  setAttribute(key, value) {
    this.attrs[key] = value;
  }
  focus() {}
  scrollIntoView() {}
}
const elements = new Map(
  [...html.matchAll(/id="(context-[^"]+)"/g)].map((m) => [m[1], new Element()]),
);
elements.get("context-user-rules").value = "";
const events = {},
  requests = [];
const descendants = (n) => [n, ...n.children.flatMap(descendants)];
const textOf = (n) => String(n.textContent) + n.children.map(textOf).join(" ");
const findButton = (node, label) =>
  descendants(node).find((n) => n.tag === "button" && n.textContent === label);
const click = async (n) => {
  check(!!n, "button exists");
  await n.listeners.click();
};
let items = [
    {
      id: "c1",
      project_id: "a",
      rev: 1,
      status: "candidate",
      body: "<img src=x onerror=alert(1)>",
      source_task_id: "task-42",
    },
    { id: "a1", rev: 7, status: "active", body: "Old memory" },
  ],
  saved = "先说结论",
  rulesExists = true,
  trusted = false,
  pickerCalls = 0;
const sandbox = vm.createContext({
  document: {
    getElementById: (id) => elements.get(id),
    createElement: (tag) => new Element(tag),
    addEventListener: (event, fn) => {
      events[event] = fn;
    },
  },
  TextEncoder,
  URLSearchParams,
  Date,
  console,
  prompt: () => "/workspace/a",
  fetch: async (url, init) => {
    const body = init.body ? JSON.parse(init.body) : null;
    requests.push({ url, body, headers: init.headers });
    let data = {};
    if (url === "/api/context/projects")
      data = {
        projects: [
          {
            id: "a",
            name: "Haro",
            pending_count: items.filter((i) => i.status === "candidate").length,
            last_active: 100,
          },
          { id: "b", name: "沙海之间", pending_count: 0, last_active: 0 },
        ],
      };
    else if (url === "/api/context/user-rules") {
      if (body) {
        saved = body.body;
      }
      data = { body: saved, sha256: "hash", exists: rulesExists };
    } else if (url.includes("/memories?"))
      data = {
        items: url.includes("project_id=a") ? items : [],
        sources: [{ task_id: "task-42", short_id: 42, title: "修复界面" }],
      };
    else if (url.includes("/repos?"))
      data = { repos: [{ path: "/workspace/a" }] };
    else if (url.includes("/rules?"))
      data = {
        rules: [
          {
            path: "/workspace/a/AGENTS.md",
            sha256: "a".repeat(64),
            body: "rule",
            trusted,
            state: trusted ? "trusted" : "needs_trust",
          },
        ],
      };
    else if (url === "/api/context/trust") trusted = true;
    else if (url === "/api/context/review") {
      items = items.map((i) =>
        i.id === body.id
          ? {
              ...i,
              rev: i.rev + 1,
              status: body.accept ? "active" : "rejected",
            }
          : i,
      );
    } else if (url === "/api/context/memories") {
      items.push({ id: "manual", rev: 1, status: "active", body: body.body });
    } else if (url === "/api/context/memories/edit") {
      items = items.map((i) =>
        i.id === body.id ? { ...i, body: body.body, rev: i.rev + 1 } : i,
      );
    } else if (url === "/api/context/memories/delete") {
      items = items.filter((i) => i.id !== body.id);
    } else if (url === "/api/context/resolve") data = { project: { id: "a" } };
    else if (url.includes("/ledger?"))
      data = {
        items: [
          {
            created_at: 1,
            decisions_json: JSON.stringify({
              project_name: "Haro",
              memory_items: [{ body: "snapshot text" }],
              memories: [{ score: 5 }],
            }),
          },
        ],
      };
    else throw Error("unexpected URL " + url);
    return { ok: true, json: async () => ({ status_code: 0, data }) };
  },
});
vm.runInContext(js, sandbox);
events["haro:catalog-ready"]({ detail: { base: "", token: "desktop-test" } });
await events["haro:tab-activated"]({ detail: { tab: "memory" } });
check(
  requests.every((r) => r.body === null),
  "opening does not accept or mutate anything",
);
check(
  textOf(elements.get("context-candidates")).includes(
    "来自任务 #42 · 修复界面",
  ),
);
check(
  textOf(elements.get("context-candidates")).includes(
    "<img src=x onerror=alert(1)>",
  ),
);
check(
  !descendants(elements.get("context-candidates")).some(
    (n) => n.tag === "input",
  ),
  "no default selection or checkboxes",
);
check(!elements.get("context-rule-alert").hidden);
check(!elements.get("context-repo-rules").open, "rules stay collapsed");
await click(findButton(elements.get("context-candidates"), "记住"));
const review = requests.find((r) => r.url === "/api/context/review");
check(
  review.body.id === "c1" &&
    review.body.expected_rev === 1 &&
    review.body.accept === true,
);
check(
  !textOf(elements.get("context-candidates")).includes("<img"),
  "accepted leaves pending view",
);
await click(elements.get("context-tab-active"));
check(
  textOf(elements.get("context-candidates")).includes("<img"),
  "accepted visible in remembered tab",
);
await click(elements.get("context-add-memory"));
const editor = elements.get("context-editor"),
  textarea = editor.children.find((n) => n.tag === "textarea");
textarea.value = "A new note";
await click(findButton(editor, "保存"));
check(textOf(elements.get("context-candidates")).includes("A new note"));
await click(findButton(elements.get("context-candidates"), "编辑"));
editor.children.find((n) => n.tag === "textarea").value = "Edited note";
await click(findButton(editor, "保存"));
check(textOf(elements.get("context-candidates")).includes("Edited note"));
let deletes = requests.filter((r) => r.url.endsWith("/delete")).length;
await click(findButton(elements.get("context-candidates"), "删除"));
check(
  requests.filter((r) => r.url.endsWith("/delete")).length === deletes,
  "delete needs explicit second click",
);
await click(findButton(elements.get("context-candidates"), "确定删除"));
check(requests.filter((r) => r.url.endsWith("/delete")).length === deletes + 1);
elements.get("context-user-rules").value = "未保存的规矩";
elements.get("context-user-rules").listeners.input();
await events["haro:tab-activated"]({ detail: { tab: "memory" } });
check(
  elements.get("context-user-rules").value === "未保存的规矩",
  "refresh preserves unsaved edits",
);
await click(elements.get("context-save-rules"));
check(saved === "未保存的规矩");
check(
  requests.find((r) => r.url === "/api/context/user-rules" && r.body).body
    .expected_hash === "hash",
);
rulesExists = false;
await events["haro:tab-activated"]({ detail: { tab: "memory" } });
check(
  textOf(elements.get("context-rules-hint")).includes("旧版长期记忆"),
  "first-time hint explains the legacy memory stays until saved",
);
elements.get("context-user-rules").value = "第一次的规矩";
elements.get("context-user-rules").listeners.input();
const ruleSaves = () =>
  requests.filter((r) => r.url === "/api/context/user-rules" && r.body).length;
const savesBefore = ruleSaves();
await click(elements.get("context-save-rules"));
check(
  ruleSaves() === savesBefore,
  "first save asks before replacing MEMORY.md",
);
check(
  textOf(elements.get("context-rules-hint")).includes("替代旧长期记忆"),
);
await click(findButton(elements.get("context-rules-hint"), "确认保存并替代"));
check(ruleSaves() === savesBefore + 1 && saved === "第一次的规矩");
rulesExists = true;
check(
  /<details id="context-legacy-compat"/.test(html) &&
    !/id="context-legacy-compat"[^>]*hidden/.test(html),
  "legacy MEMORY.md stays reachable in a collapsed fold",
);
elements.get("context-user-rules").value = "中".repeat(683);
elements.get("context-user-rules").listeners.input();
check(elements.get("context-save-rules").disabled);
await click(findButton(elements.get("context-rules"), "信任这份规则"));
check(elements.get("context-rule-alert").hidden, "trust clears update alert");
await click(elements.get("context-add-project"));
check(
  requests.some(
    (r) => r.url === "/api/context/resolve" && r.body.cwd === "/workspace/a",
  ),
);
sandbox.__TAURI__ = {
  core: {
    invoke: async (command) => {
      check(command === "choose_project_folder");
      pickerCalls++;
      return "/workspace/a";
    },
  },
};
await click(elements.get("context-add-project"));
check(pickerCalls === 1, "desktop uses native dialog");
const target = new Element();
await sandbox.HaroMemoryContext.showTaskLedger("task-42", target);
check(
  requests.at(-1).url.includes("task_id=task-42"),
  "task ledger passes task directly",
);
check(textOf(target).includes("snapshot text"));
check(
  descendants(target).some(
    (n) => n.tag === "summary" && n.textContent === "技术详情",
  ),
);
check(requests.every((r) => r.headers["x-haro-token"] === "desktop-test"));
await click(findButton(elements.get("context-projects"), "沙海之间"));
check(
  !textOf(elements.get("context-candidates")).includes("A new note"),
  "switching projects cannot show previous project memories",
);
let finishOld;
sandbox.fetch = async () =>
  new Promise((resolve) => {
    finishOld = resolve;
  });
const oldRequest = sandbox.HaroMemoryContext.showTaskLedger("old-task", target);
sandbox.HaroMemoryContext.invalidateTaskLedger(target);
target.replaceChildren(new Element());
target.children[0].textContent = "new task";
finishOld({
  ok: true,
  json: async () => ({ status_code: 0, data: { items: [] } }),
});
await oldRequest;
check(
  textOf(target).includes("new task"),
  "late old-task response cannot overwrite current task",
);
let failOld;
sandbox.fetch = async () =>
  new Promise((_, reject) => {
    failOld = reject;
  });
const failedRequest = sandbox.HaroMemoryContext.showTaskLedger(
  "old-task",
  target,
);
sandbox.HaroMemoryContext.invalidateTaskLedger(target);
target.replaceChildren(new Element());
target.children[0].textContent = "new task";
failOld(Error("old task failed"));
await failedRequest;
check(
  textOf(target).includes("new task"),
  "late old-task errors cannot overwrite current task",
);
console.log("Memory context UI: " + count + " behavioral checks passed");
