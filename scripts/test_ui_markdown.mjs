#!/usr/bin/env node
/**
 * HaroMarkdown 纯 DOM 安全渲染与 XSS 防护单元测试（零第三方依赖）。
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");
const HaroMarkdown = require(path.join(repoRoot, "ui", "markdown.js"));

/**
 * 极简内存 DOM 实现，用于验证纯 createElement / createTextNode 树结构与零 HTML 注入。
 */
function createMockDocument() {
  class MockNode {
    constructor(nodeType, nodeName) {
      this.nodeType = nodeType;
      this.nodeName = nodeName;
      this.childNodes = [];
      this.parentNode = null;
    }
    appendChild(child) {
      if (child.nodeType === 11) {
        const kids = child.childNodes.slice();
        for (const k of kids) {
          this.appendChild(k);
        }
        return child;
      }
      child.parentNode = this;
      this.childNodes.push(child);
      return child;
    }
  }

  class MockText extends MockNode {
    constructor(text) {
      super(3, "#text");
      this.nodeValue = String(text);
    }
  }

  class MockElement extends MockNode {
    constructor(tagName) {
      super(1, tagName.toUpperCase());
      this.tagName = tagName.toUpperCase();
      this.attributes = Object.create(null);
      this._className = "";
    }
    set className(val) {
      this._className = String(val || "");
      this.attributes.class = this._className;
    }
    get className() {
      return this._className;
    }
    set textContent(val) {
      this.childNodes = [];
      if (val !== undefined && val !== null && val !== "") {
        this.appendChild(new MockText(String(val)));
      }
    }
    get textContent() {
      return this.childNodes.map((c) => (c.nodeType === 3 ? c.nodeValue : c.textContent)).join("");
    }
    setAttribute(k, v) {
      this.attributes[k] = String(v);
    }
    getAttribute(k) {
      return Object.prototype.hasOwnProperty.call(this.attributes, k) ? this.attributes[k] : null;
    }
    set href(v) {
      this.setAttribute("href", v);
    }
    get href() {
      return this.getAttribute("href") || "";
    }
    set target(v) {
      this.setAttribute("target", v);
    }
    set rel(v) {
      this.setAttribute("rel", v);
    }
    set start(v) {
      this.setAttribute("start", String(v));
    }
  }

  class MockFragment extends MockNode {
    constructor() {
      super(11, "#document-fragment");
    }
    get textContent() {
      return this.childNodes.map((c) => (c.nodeType === 3 ? c.nodeValue : c.textContent)).join("");
    }
  }

  return {
    createElement(tag) {
      return new MockElement(tag);
    },
    createTextNode(text) {
      return new MockText(text);
    },
    createDocumentFragment() {
      return new MockFragment();
    }
  };
}

function walkElements(node, out = []) {
  for (const child of node.childNodes || []) {
    if (child.nodeType === 1) {
      out.push(child);
      walkElements(child, out);
    }
  }
  return out;
}

function testBlockAndInlineMarkdown() {
  const doc = createMockDocument();
  const sample = [
    "# 一级标题",
    "## 二级标题",
    "### 三级标题",
    "#### 四级标题",
    "###### 六级收敛",
    "",
    "普通段落包含 **加粗与 `行内代码`** 以及 *斜体与 **嵌套粗体*** 还有 msg_uid_123 与 ~~旧方案~~。",
    "",
    "> 引用第一行",
    "> - 引用列表项",
    "",
    "---",
    "",
    "1. 第一步",
    "   - 子步骤 A",
    "   - 子步骤 B",
    "2. 第二步",
    "",
    "```rust",
    "fn main() { println!(\"hello <script>\"); }",
    "```",
    "",
    "| 模块 | 状态 | 耗时 |",
    "| :--- | :---: | ---: |",
    "| 日历索引 | 通过 | 1.2ms |",
    "| 折叠渲染 | `OK` | 0.8ms |"
  ].join("\n");

  const root = HaroMarkdown.renderSafeMarkdown(sample, {
    wrapperClass: "msg-bubble-md haro-md",
    document: doc
  });
  const els = walkElements(root);
  const tags = els.map((e) => e.tagName);

  assert.ok(tags.includes("H1"));
  assert.ok(tags.includes("H2"));
  assert.ok(tags.includes("H3"));
  assert.equal(tags.filter((t) => t === "H4").length, 2, "h4 and h6 should both clamp to H4");
  assert.ok(tags.includes("BLOCKQUOTE"));
  assert.ok(tags.includes("HR"));
  assert.ok(tags.includes("OL"));
  assert.ok(tags.includes("UL"));
  assert.ok(tags.includes("PRE"));
  assert.ok(tags.includes("TABLE"));
  assert.ok(tags.includes("DEL"));

  // 验证 snake_case 未被误拆分为 <em>
  const emTexts = els.filter((e) => e.tagName === "EM").map((e) => e.textContent);
  assert.ok(emTexts.some((t) => t.includes("斜体与")), "explicit *italic* should render");
  assert.ok(!emTexts.some((t) => t.includes("uid")), "snake_case msg_uid_123 must not create <em>");

  // 验证嵌套 **加粗与 `行内代码`**
  const strongWithCode = els.find(
    (e) => e.tagName === "STRONG" && e.childNodes.some((c) => c.tagName === "CODE")
  );
  assert.ok(strongWithCode, "nested inline code inside strong should render");

  // 验证表格对齐 class，且无内联 style
  const centerTh = els.find((e) => e.tagName === "TH" && e.className === "md-align-center");
  const rightTd = els.find((e) => e.tagName === "TD" && e.className === "md-align-right");
  assert.ok(centerTh && rightTd);
  assert.ok(els.every((e) => e.getAttribute("style") === null), "must not inject inline style attributes");
}

function testXssAndLinkSafety() {
  const doc = createMockDocument();
  const payload = [
    "<script>alert(1)</script> <img src=x onerror=alert(2)> <svg onload=alert(3)>",
    "[坏链1](javascript:alert(1))",
    "[坏链2](JAVASCRIPT:alert(1))",
    "[坏链3](data:text/html,<script>alert(1)</script>)",
    "[坏链4](vbscript:msgbox(1))",
    "[坏链5](https://user:pass@evil.example/a)",
    "[好链](https://en.wikipedia.org/wiki/Rust_(programming_language))",
    "访问 https://example.com/docs?q=1&b=2。",
    "![追踪图](https://evil.example/pixel.png)"
  ].join("\n");

  const root = HaroMarkdown.renderSafeMarkdown(payload, {
    wrapperClass: "msg-bubble-md",
    document: doc
  });
  const els = walkElements(root);
  const badTags = els.filter((e) => ["SCRIPT", "IMG", "SVG", "IFRAME", "OBJECT"].includes(e.tagName));
  assert.equal(badTags.length, 0, "must never emit script/img/svg elements from markdown");

  const links = els.filter((e) => e.tagName === "A");
  assert.equal(links.length, 3, "only the 2 safe https links + 1 markdown image converted to safe link should be <a>");
  for (const a of links) {
    assert.ok(a.href.startsWith("https://"));
    assert.equal(a.getAttribute("target"), "_blank");
    assert.equal(a.getAttribute("rel"), "noopener noreferrer");
  }
  assert.equal(links[0].href, "https://en.wikipedia.org/wiki/Rust_(programming_language)");
  assert.equal(links[1].href, "https://example.com/docs?q=1&b=2");
  assert.ok(root.textContent.includes("<script>alert(1)</script>"), "raw HTML tags should remain escaped text");

  assert.equal(HaroMarkdown.isSafeHttpUrl("javascript:alert(1)"), null);
  assert.equal(HaroMarkdown.isSafeHttpUrl("http://127.0.0.1:8787/health"), "http://127.0.0.1:8787/health");
}

function testSearchHighlightAndCharCount() {
  const doc = createMockDocument();
  const md = [
    "### 核心进展",
    "已完成 **`#45`** 的 `SQLite` 索引与表格验证：",
    "",
    "| 项目 | 说明 |",
    "| --- | --- |",
    "| 关键字 | SQLite 高性能 |",
    "",
    "```sql",
    "SELECT * FROM messages WHERE content MATCH 'SQLite';",
    "```"
  ].join("\n");

  const root = HaroMarkdown.renderSafeMarkdown(md, {
    wrapperClass: "msg-bubble-md",
    highlightTerms: ["SQLite", "#45"],
    highlightClass: "msg-search-mark",
    document: doc
  });
  const marks = walkElements(root).filter((e) => e.tagName === "MARK");
  assert.equal(marks.length, 4, "should highlight #45 and SQLite across inline code, table, and code block");
  assert.ok(marks.every((m) => m.className === "msg-search-mark"));

  const count = HaroMarkdown.estimateReadableCharCount("**`#45`** 你好世界\n\n- 第一条");
  assert.equal(count, 10);
}

function testNoUnsafeInnerHtmlInUi() {
  for (const fname of ["markdown.js", "ui-helpers.js", "app.js", "epics.js"]) {
    const content = fs.readFileSync(path.join(repoRoot, "ui", fname), "utf8");
    assert.equal(/\.\s*(?:innerHTML|outerHTML|insertAdjacentHTML)\b/.test(content), false, `${fname} must not use raw HTML injection`);
  }
}

function testMarkdownEdgeAndLinearPerformance() {
  const doc = createMockDocument();

  // 1. 单行 ```inline``` 应渲染为段落内的行内 <code>，而非代码块 <pre>
  const inlineTicksRoot = HaroMarkdown.renderSafeMarkdown("请执行 ```cargo test --workspace``` 确认通过。", {
    wrapperClass: "msg-bubble-md haro-md",
    document: doc
  });
  const inlineEls = walkElements(inlineTicksRoot);
  assert.equal(inlineEls.filter((e) => e.tagName === "PRE").length, 0, "single-line triple backticks must not open <pre>");
  const inlineCode = inlineEls.find((e) => e.tagName === "CODE");
  assert.ok(inlineCode && inlineCode.textContent === "cargo test --workspace", "inline triple backticks should preserve code text");

  // 2. 尾部连续 *** 嵌套闭合：**bold *italic*** 与 ***bold italic***
  const nestedRoot = HaroMarkdown.renderSafeMarkdown("示例 **粗体套 *斜体*** 以及 ***斜粗体***。", {
    wrapperClass: "msg-bubble-md haro-md",
    document: doc
  });
  const nestedEls = walkElements(nestedRoot);
  const strongWithNestedEm = nestedEls.filter(
    (e) => e.tagName === "STRONG" && walkElements(e).some((c) => c.tagName === "EM")
  );
  assert.equal(strongWithNestedEm.length, 2, "both **bold *italic*** and ***bold italic*** should nest EM inside STRONG");
  assert.equal(strongWithNestedEm[0].textContent, "粗体套 斜体");
  assert.equal(strongWithNestedEm[1].textContent, "斜粗体");

  // 3. 对抗性病态未闭合语法（O(N) 线性耗时防护）
  const chunkCount = 4000;
  const adversarial = [
    "[a](http://x".repeat(1200),
    "[".repeat(chunkCount) + "text",
    "**unclosed ".repeat(chunkCount / 2),
    "*single ".repeat(chunkCount / 2),
    "`one ``two ```three ".repeat(400),
    "h".repeat(chunkCount) + "not-a-url"
  ].join(" ");
  const boundedInput = adversarial.slice(0, 22000);
  const startMs = Date.now();
  const perfRoot = HaroMarkdown.renderSafeMarkdown(boundedInput, {
    wrapperClass: "msg-bubble-md haro-md",
    document: doc
  });
  const elapsedMs = Date.now() - startMs;
  assert.ok(perfRoot && perfRoot.textContent.length > 0);
  assert.ok(elapsedMs < 250, `adversarial markdown render took too long: ${elapsedMs}ms`);
}

testBlockAndInlineMarkdown();
testXssAndLinkSafety();
testSearchHighlightAndCharCount();
testNoUnsafeInnerHtmlInUi();
testMarkdownEdgeAndLinearPerformance();
console.log("ALL UI MARKDOWN UNIT TESTS PASSED (5/5)");

const copyDoc = createMockDocument();
const originalCode = 'const token = "<untrusted>";\n' + 'console.log("😀");\n'.repeat(500);
const copyRoot = HaroMarkdown.renderSafeMarkdown('```js\n' + originalCode + '```', {document: copyDoc});
const copyButton = walkElements(copyRoot).find(e => e.tagName === 'BUTTON');
assert.ok(copyButton && copyButton.getAttribute('aria-label').includes('Copy code'));
let copiedCode = '';
Object.defineProperty(globalThis, 'navigator', {configurable:true,value:{clipboard:{writeText:async text => {copiedCode=text;}}}});
await copyButton.onclick();
assert.equal(copiedCode, originalCode.trimEnd());
assert.ok(copyButton.textContent.includes('Copied'));
delete globalThis.navigator;
console.log('Long code copy preserves exact text and Unicode');
