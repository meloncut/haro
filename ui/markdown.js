/**
 * 纯 DOM 安全 Markdown 渲染、搜索关键词高亮与文本字数估算统一模块。
 *
 * 设计约束：
 * - 零 innerHTML / outerHTML / HTML 字符串拼接，全部节点通过 createElement / createTextNode 构建；
 * - 严格校验链接协议，仅允许 http:// 与 https://（拒绝 javascript:/data:/vbscript: 及内嵌凭证），外链强制 target="_blank" rel="noopener noreferrer"；
 * - 线性索引扫描解析行内语法，杜绝复杂正则回溯卡顿并保护 snake_case 标识符不被误斜体；
 * - 供消息气泡（app.js）、任务详情抽屉（app.js）与史诗详情面板（epics.js）共用，杜绝多套平行解析器。
 */
(function (rootScope) {
  "use strict";

  const MAX_INLINE_DEPTH = 4;
  const MAX_BLOCK_DEPTH = 3;
  const MAX_LIST_DEPTH = 4;
  const MAX_INLINE_LENGTH = 32768;
  const MAX_HIGHLIGHT_TERMS = 12;
  const ESCAPABLE_MD_CHARS = "\\`*_{}[]()#+-.!~|>";

  /**
   * 转义正则元字符。
   * @param {string} raw
   * @returns {string}
   */
  function escapeRegexLiteral(raw) {
    return String(raw || "").replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  }

  /**
   * 严格校验并返回安全的 HTTP(S) URL；不安全协议或非法格式一律返回 null。
   * @param {string} rawUrl
   * @returns {string|null}
   */
  function isSafeHttpUrl(rawUrl) {
    if (typeof rawUrl !== "string") {
      return null;
    }
    const trimmed = rawUrl.trim();
    if (!trimmed || /[\s\u0000-\u001F\u007F<>\\]/.test(trimmed)) {
      return null;
    }
    if (!/^https?:\/\//i.test(trimmed)) {
      return null;
    }
    try {
      const parsed = new URL(trimmed);
      if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
        return null;
      }
      if (parsed.username || parsed.password) {
        return null;
      }
      return parsed.href;
    } catch (_err) {
      return null;
    }
  }

  /**
   * 归一化搜索高亮词列表（去重、去空、按长度降序，限制最大词数）。
   * @param {Array<string>=} terms
   * @returns {Array<string>}
   */
  function normalizeHighlightTerms(terms) {
    if (!Array.isArray(terms) || terms.length === 0) {
      return [];
    }
    const seen = Object.create(null);
    const cleaned = [];
    for (let i = 0; i < terms.length; i += 1) {
      const t = String(terms[i] || "").trim();
      if (!t) {
        continue;
      }
      const lower = t.toLowerCase();
      if (!seen[lower]) {
        seen[lower] = true;
        cleaned.push(t);
      }
    }
    cleaned.sort(function (a, b) {
      return b.length - a.length;
    });
    return cleaned.slice(0, MAX_HIGHLIGHT_TERMS);
  }

  /**
   * 构建搜索高亮正则；无词条时返回 null。
   * @param {Array<string>=} terms
   * @returns {RegExp|null}
   */
  function buildHighlightRegex(terms) {
    const normalized = normalizeHighlightTerms(terms);
    if (normalized.length === 0) {
      return null;
    }
    const pattern = normalized.map(escapeRegexLiteral).filter(Boolean).join("|");
    if (!pattern) {
      return null;
    }
    return new RegExp("(" + pattern + ")", "gi");
  }

  /**
   * 使用纯 DOM 文本节点与 <mark> 为目标容器追加关键词高亮内容。
   * @param {HTMLElement|DocumentFragment} parentEl
   * @param {string} text
   * @param {Array<string>=} terms
   * @param {string=} markClass
   * @param {Document=} docRef
   */
  function appendHighlightedText(parentEl, text, terms, markClass, docRef) {
    const doc = docRef || (parentEl && parentEl.ownerDocument) || document;
    const raw = text === undefined || text === null ? "" : String(text);
    if (!raw) {
      return;
    }
    const regex = buildHighlightRegex(terms);
    if (!regex) {
      parentEl.appendChild(doc.createTextNode(raw));
      return;
    }
    const cls = markClass || "msg-search-mark";
    let lastIndex = 0;
    let match = regex.exec(raw);
    while (match !== null) {
      if (match.index > lastIndex) {
        parentEl.appendChild(doc.createTextNode(raw.slice(lastIndex, match.index)));
      }
      const mark = doc.createElement("mark");
      mark.className = cls;
      mark.textContent = match[0];
      parentEl.appendChild(mark);
      lastIndex = match.index + match[0].length;
      if (match[0].length === 0) {
        regex.lastIndex += 1;
      }
      match = regex.exec(raw);
    }
    if (lastIndex < raw.length) {
      parentEl.appendChild(doc.createTextNode(raw.slice(lastIndex)));
    }
  }

  function appendLeafText(parentEl, text, ctx) {
    if (!text) {
      return;
    }
    if (!ctx.highlightRegex) {
      parentEl.appendChild(ctx.doc.createTextNode(text));
      return;
    }
    const doc = ctx.doc;
    const cls = ctx.highlightClass;
    ctx.highlightRegex.lastIndex = 0;
    let lastIndex = 0;
    let match = ctx.highlightRegex.exec(text);
    while (match !== null) {
      if (match.index > lastIndex) {
        parentEl.appendChild(doc.createTextNode(text.slice(lastIndex, match.index)));
      }
      const mark = doc.createElement("mark");
      mark.className = cls;
      mark.textContent = match[0];
      parentEl.appendChild(mark);
      lastIndex = match.index + match[0].length;
      if (match[0].length === 0) {
        ctx.highlightRegex.lastIndex += 1;
      }
      match = ctx.highlightRegex.exec(text);
    }
    if (lastIndex < text.length) {
      parentEl.appendChild(doc.createTextNode(text.slice(lastIndex)));
    }
  }

  function isAsciiAlphaNum(ch) {
    if (!ch) {
      return false;
    }
    const code = ch.charCodeAt(0);
    return (
      (code >= 48 && code <= 57) ||
      (code >= 65 && code <= 90) ||
      (code >= 97 && code <= 122)
    );
  }

  function isWhitespaceChar(ch) {
    return ch === " " || ch === "\t" || ch === "\n" || ch === "\r";
  }

  /**
   * 查找匹配的连续反引号结束位置（支持单/双反引号，避免代码内部单个反引号提前截断）。
   * @param {string} text
   * @param {number} startAfterOpen
   * @param {number} tickCount
   * @returns {number}
   */
  function findClosingBackticks(text, startAfterOpen, tickCount) {
    let i = startAfterOpen;
    while (i < text.length) {
      if (text[i] === "`") {
        let run = 0;
        while (i + run < text.length && text[i + run] === "`") {
          run += 1;
        }
        if (run === tickCount) {
          return i;
        }
        i += run;
        continue;
      }
      i += 1;
    }
    return -1;
  }

  /**
   * 跳过反引号包裹的行内代码片段，用于定界符匹配时防止代码内容误闭合外层强调语法。
   * @param {string} text
   * @param {number} pos
   * @param {Object=} failedTickCounts 已确认直到文本末尾都无法闭合的 tick 数量缓存
   * @returns {number}
   */
  function skipInlineCodeAt(text, pos, failedTickCounts) {
    if (text[pos] !== "`") {
      return pos;
    }
    let tickCount = 0;
    while (pos + tickCount < text.length && text[pos + tickCount] === "`") {
      tickCount += 1;
    }
    if (failedTickCounts && failedTickCounts[tickCount]) {
      return pos + tickCount;
    }
    const closeIdx = findClosingBackticks(text, pos + tickCount, tickCount);
    if (closeIdx !== -1) {
      return closeIdx + tickCount;
    }
    if (failedTickCounts) {
      failedTickCounts[tickCount] = true;
    }
    return pos + tickCount;
  }

  /**
   * 查找成对双字符定界符（** / __ / ~~）的闭合下标。
   * 对尾部连续 3 个同类定界符（如 **bold *italic*** 或 ***bold italic***）将最内层 1 个留给斜体，外层 2 个闭合粗体。
   * @param {string} text
   * @param {number} openPos
   * @param {string} delim
   * @param {Object=} failedTickCounts
   * @returns {number}
   */
  function findClosingDoubleDelim(text, openPos, delim, failedTickCounts) {
    const ch = delim[0];
    let i = openPos + 2;
    if (i >= text.length || isWhitespaceChar(text[i])) {
      return -1;
    }
    while (i + 1 < text.length) {
      if (text[i] === "\\" && i + 1 < text.length) {
        i += 2;
        continue;
      }
      if (text[i] === "`") {
        i = skipInlineCodeAt(text, i, failedTickCounts);
        continue;
      }
      if (text[i] === ch) {
        let runLen = 1;
        while (i + runLen < text.length && text[i + runLen] === ch) {
          runLen += 1;
        }
        if (runLen >= 2) {
          // 闭合定界符前不能紧邻空格（保证 **bold** 完整闭合，不被内部 " **b" 提前截断）
          if (i > openPos + 2 && !isWhitespaceChar(text[i - 1])) {
            if (runLen === 3 && (delim === "**" || delim === "__")) {
              if (ch === "_" && isAsciiAlphaNum(text[i + 3])) {
                i += runLen;
                continue;
              }
              return i + 1;
            }
            if (ch === "_" && isAsciiAlphaNum(text[i + 2])) {
              i += runLen;
              continue;
            }
            return i;
          }
          i += runLen;
          continue;
        }
      }
      i += 1;
    }
    return -1;
  }

  /**
   * 查找单字符斜体定界符（* / _）的闭合下标，跳过成对 ** / __ 与行内代码。
   * @param {string} text
   * @param {number} openPos
   * @param {string} ch
   * @param {Object=} failedTickCounts
   * @returns {number}
   */
  function findClosingSingleDelim(text, openPos, ch, failedTickCounts) {
    let i = openPos + 1;
    if (i >= text.length || isWhitespaceChar(text[i])) {
      return -1;
    }
    if (ch === "_" && isAsciiAlphaNum(text[openPos - 1])) {
      return -1;
    }
    while (i < text.length) {
      if (text[i] === "\\" && i + 1 < text.length) {
        i += 2;
        continue;
      }
      if (text[i] === "`") {
        i = skipInlineCodeAt(text, i, failedTickCounts);
        continue;
      }
      if (text[i] === ch) {
        if (text[i + 1] === ch) {
          i += 2;
          continue;
        }
        if (i > openPos + 1 && !isWhitespaceChar(text[i - 1])) {
          if (ch === "_" && isAsciiAlphaNum(text[i + 1])) {
            i += 1;
            continue;
          }
          return i;
        }
      }
      i += 1;
    }
    return -1;
  }

  /**
   * 为密集包含 `[` 或 `(` 的长文本构建线性 O(N) 括号配对索引，防止畸形输入反复回溯至末尾。
   * @param {string} text
   * @param {Object=} failedTickCounts
   * @returns {{closeBracket: Object, closeParen: Object}}
   */
  function buildLinkLookup(text, failedTickCounts) {
    const closeBracket = Object.create(null);
    const closeParen = Object.create(null);
    const bracketStack = [];
    const parenStack = [];

    function stepParenChar(idx) {
      const ch = text[idx];
      if (isWhitespaceChar(ch)) {
        parenStack.length = 0;
      } else if (ch === "(") {
        parenStack.push(idx);
      } else if (ch === ")" && parenStack.length > 0) {
        closeParen[parenStack.pop()] = idx;
      }
    }

    let i = 0;
    while (i < text.length) {
      const c = text[i];
      if (c === "\\") {
        stepParenChar(i);
        if (i + 1 < text.length) {
          stepParenChar(i + 1);
        }
        i += 2;
        continue;
      }
      if (c === "`") {
        const nextI = skipInlineCodeAt(text, i, failedTickCounts);
        for (let k = i; k < nextI && k < text.length; k += 1) {
          stepParenChar(k);
        }
        i = nextI;
        continue;
      }
      stepParenChar(i);
      if (c === "[") {
        bracketStack.push(i);
      } else if (c === "]" && bracketStack.length > 0) {
        closeBracket[bracketStack.pop()] = i;
      }
      i += 1;
    }
    return {
      closeBracket: closeBracket,
      closeParen: closeParen
    };
  }

  /**
   * 尝试在当前位置解析 Markdown 链接 [label](url) 或图片占位链接 ![alt](url)。
   * @param {string} text
   * @param {number} pos
   * @param {{closeBracket: Object, closeParen: Object}|null=} linkLookup
   * @param {Object=} failedTickCounts
   * @returns {{label: string, rawUrl: string, nextPos: number, isImage: boolean}|null}
   */
  function tryParseMarkdownLink(text, pos, linkLookup, failedTickCounts) {
    let isImage = false;
    let bracketStart = pos;
    if (text[pos] === "!" && text[pos + 1] === "[") {
      isImage = true;
      bracketStart = pos + 1;
    } else if (text[pos] !== "[") {
      return null;
    }

    if (linkLookup) {
      const closeBracketIdx = linkLookup.closeBracket[bracketStart];
      if (closeBracketIdx === undefined || text[closeBracketIdx + 1] !== "(") {
        return null;
      }
      const closeParenIdx = linkLookup.closeParen[closeBracketIdx + 1];
      if (closeParenIdx === undefined) {
        return null;
      }
      return {
        label: text.slice(bracketStart + 1, closeBracketIdx),
        rawUrl: text.slice(closeBracketIdx + 2, closeParenIdx),
        nextPos: closeParenIdx + 1,
        isImage: isImage
      };
    }

    let i = bracketStart + 1;
    let bracketDepth = 1;
    while (i < text.length && bracketDepth > 0) {
      if (text[i] === "\\") {
        i += 2;
        continue;
      }
      if (text[i] === "`") {
        i = skipInlineCodeAt(text, i, failedTickCounts);
        continue;
      }
      if (text[i] === "[") {
        bracketDepth += 1;
      } else if (text[i] === "]") {
        bracketDepth -= 1;
        if (bracketDepth === 0) {
          break;
        }
      }
      i += 1;
    }
    if (bracketDepth !== 0 || text[i + 1] !== "(") {
      return null;
    }

    const label = text.slice(bracketStart + 1, i);
    let u = i + 2;
    let parenDepth = 1;
    while (u < text.length && parenDepth > 0) {
      const ch = text[u];
      if (isWhitespaceChar(ch)) {
        return null;
      }
      if (ch === "(") {
        parenDepth += 1;
      } else if (ch === ")") {
        parenDepth -= 1;
        if (parenDepth === 0) {
          break;
        }
      }
      u += 1;
    }
    if (parenDepth !== 0) {
      return null;
    }
    const rawUrl = text.slice(i + 2, u);
    return {
      label: label,
      rawUrl: rawUrl,
      nextPos: u + 1,
      isImage: isImage
    };
  }

  /**
   * 尝试在当前位置解析裸露的 http(s):// 链接（保留成对括号，剥离句末中英文标点）。
   * @param {string} text
   * @param {number} pos
   * @returns {{url: string, safeHref: string, nextPos: number}|null}
   */
  function tryParseBareHttpUrl(text, pos) {
    if (pos > 0 && isAsciiAlphaNum(text[pos - 1])) {
      return null;
    }
    const prefix = text.slice(pos, pos + 8).toLowerCase();
    if (prefix.slice(0, 7) !== "http://" && prefix !== "https://") {
      return null;
    }
    const bounded = text.slice(pos, pos + 2560);
    const match = /^https?:\/\/[^\s<>"'`\u3000-\u303F\uFF00-\uFFEF]+/i.exec(bounded);
    if (!match) {
      return null;
    }
    let raw = match[0];
    while (raw.length > 8) {
      const last = raw[raw.length - 1];
      if (".,;:!?".indexOf(last) !== -1) {
        raw = raw.slice(0, -1);
        continue;
      }
      if (last === ")" || last === "]") {
        const openCh = last === ")" ? "(" : "[";
        let balance = 0;
        for (let k = 0; k < raw.length; k += 1) {
          if (raw[k] === openCh) balance += 1;
          else if (raw[k] === last) balance -= 1;
        }
        if (balance < 0) {
          raw = raw.slice(0, -1);
          continue;
        }
      }
      break;
    }
    const safe = isSafeHttpUrl(raw);
    if (!safe) {
      return null;
    }
    return {
      url: raw,
      safeHref: safe,
      nextPos: pos + raw.length
    };
  }

  /**
   * 递归将行内 Markdown 渲染为纯 DOM 节点（支持加粗/斜体/删除线/行内代码嵌套与安全链接）。
   * @param {HTMLElement} parentEl
   * @param {string} text
   * @param {Object} ctx
   * @param {number} depth
   */
  function appendInlineNodes(parentEl, text, ctx, depth) {
    if (!text) {
      return;
    }
    if (depth >= MAX_INLINE_DEPTH || text.length > MAX_INLINE_LENGTH) {
      appendLeafText(parentEl, text, ctx);
      return;
    }

    const doc = ctx.doc;
    let pos = 0;
    let plainStart = 0;
    // 对当前片断按需缓存“直到末尾都未闭合”的反引号/强调/链接索引，确保病态输入保持线性复杂度
    const failedTickCounts = Object.create(null);
    const failedDoubleEOF = Object.create(null);
    const failedSingleEOF = Object.create(null);
    let linkLookup = null;
    let linkMissCount = 0;

    function flushPlain(upTo) {
      if (upTo > plainStart) {
        appendLeafText(parentEl, text.slice(plainStart, upTo), ctx);
      }
    }

    while (pos < text.length) {
      const ch = text[pos];

      if (ch === "\\" && pos + 1 < text.length && ESCAPABLE_MD_CHARS.indexOf(text[pos + 1]) !== -1) {
        flushPlain(pos);
        appendLeafText(parentEl, text[pos + 1], ctx);
        pos += 2;
        plainStart = pos;
        continue;
      }

      if (ch === "`") {
        let tickCount = 0;
        while (pos + tickCount < text.length && text[pos + tickCount] === "`") {
          tickCount += 1;
        }
        let closeIdx = -1;
        if (!failedTickCounts[tickCount]) {
          closeIdx = findClosingBackticks(text, pos + tickCount, tickCount);
          if (closeIdx === -1) {
            failedTickCounts[tickCount] = true;
          }
        }
        if (closeIdx !== -1) {
          flushPlain(pos);
          let codeText = text.slice(pos + tickCount, closeIdx);
          if (
            codeText.length >= 2 &&
            codeText[0] === " " &&
            codeText[codeText.length - 1] === " " &&
            codeText.trim() !== ""
          ) {
            codeText = codeText.slice(1, -1);
          }
          const codeEl = doc.createElement("code");
          if (ctx.codeClass) {
            codeEl.className = ctx.codeClass;
          }
          appendLeafText(codeEl, codeText, ctx);
          parentEl.appendChild(codeEl);
          pos = closeIdx + tickCount;
          plainStart = pos;
          continue;
        }
        pos += tickCount;
        continue;
      }

      if ((ch === "[" || (ch === "!" && text[pos + 1] === "[")) && !ctx.inLink) {
        if (!linkLookup && linkMissCount >= 2) {
          linkLookup = buildLinkLookup(text, failedTickCounts);
        }
        const parsedLink = tryParseMarkdownLink(text, pos, linkLookup, failedTickCounts);
        if (parsedLink) {
          const safeHref = isSafeHttpUrl(parsedLink.rawUrl);
          if (safeHref) {
            flushPlain(pos);
            const anchor = doc.createElement("a");
            anchor.setAttribute("href", safeHref);
            anchor.target = "_blank";
            anchor.rel = "noopener noreferrer";
            const linkCtx = Object.assign({}, ctx, { inLink: true });
            const labelText = parsedLink.isImage
              ? ("图片：" + (parsedLink.label || safeHref))
              : (parsedLink.label || safeHref);
            appendInlineNodes(anchor, labelText, linkCtx, depth + 1);
            parentEl.appendChild(anchor);
            pos = parsedLink.nextPos;
            plainStart = pos;
            continue;
          }
        } else {
          linkMissCount += 1;
        }
      }

      if ((ch === "h" || ch === "H") && !ctx.inLink) {
        const bare = tryParseBareHttpUrl(text, pos);
        if (bare) {
          flushPlain(pos);
          const anchor = doc.createElement("a");
          anchor.setAttribute("href", bare.safeHref);
          anchor.target = "_blank";
          anchor.rel = "noopener noreferrer";
          appendLeafText(anchor, bare.url, ctx);
          parentEl.appendChild(anchor);
          pos = bare.nextPos;
          plainStart = pos;
          continue;
        }
      }

      if ((ch === "*" && text[pos + 1] === "*") || (ch === "_" && text[pos + 1] === "_")) {
        const delim = ch + ch;
        if (ch === "_" && isAsciiAlphaNum(text[pos - 1])) {
          pos += 2;
          continue;
        }
        const canScanDouble = pos + 2 < text.length && !isWhitespaceChar(text[pos + 2]);
        let closeIdx = -1;
        if (canScanDouble && !failedDoubleEOF[delim]) {
          closeIdx = findClosingDoubleDelim(text, pos, delim, failedTickCounts);
          if (closeIdx === -1) {
            failedDoubleEOF[delim] = true;
          }
        }
        if (closeIdx !== -1) {
          flushPlain(pos);
          const strongEl = doc.createElement("strong");
          appendInlineNodes(strongEl, text.slice(pos + 2, closeIdx), ctx, depth + 1);
          parentEl.appendChild(strongEl);
          pos = closeIdx + 2;
          plainStart = pos;
          continue;
        }
        pos += 2;
        continue;
      }

      if (ch === "~" && text[pos + 1] === "~") {
        const canScanStrike = pos + 2 < text.length && !isWhitespaceChar(text[pos + 2]);
        let closeIdx = -1;
        if (canScanStrike && !failedDoubleEOF["~~"]) {
          closeIdx = findClosingDoubleDelim(text, pos, "~~", failedTickCounts);
          if (closeIdx === -1) {
            failedDoubleEOF["~~"] = true;
          }
        }
        if (closeIdx !== -1) {
          flushPlain(pos);
          const delEl = doc.createElement("del");
          appendInlineNodes(delEl, text.slice(pos + 2, closeIdx), ctx, depth + 1);
          parentEl.appendChild(delEl);
          pos = closeIdx + 2;
          plainStart = pos;
          continue;
        }
        pos += 2;
        continue;
      }

      if (ch === "*" || ch === "_") {
        const canScanSingle = (
          pos + 1 < text.length &&
          !isWhitespaceChar(text[pos + 1]) &&
          !(ch === "_" && isAsciiAlphaNum(text[pos - 1]))
        );
        let closeIdx = -1;
        if (canScanSingle && !failedSingleEOF[ch]) {
          closeIdx = findClosingSingleDelim(text, pos, ch, failedTickCounts);
          if (closeIdx === -1) {
            failedSingleEOF[ch] = true;
          }
        }
        if (closeIdx !== -1) {
          flushPlain(pos);
          const emEl = doc.createElement("em");
          appendInlineNodes(emEl, text.slice(pos + 1, closeIdx), ctx, depth + 1);
          parentEl.appendChild(emEl);
          pos = closeIdx + 1;
          plainStart = pos;
          continue;
        }
      }

      pos += 1;
    }

    flushPlain(text.length);
  }

  /**
   * 拆分管线表格行（支持转义 \|，自动剥离首尾外框管线）。
   * @param {string} line
   * @returns {Array<string>}
   */
  function splitPipeCells(line) {
    let raw = String(line || "").trim();
    if (raw.charAt(0) === "|") {
      raw = raw.slice(1);
    }
    if (raw.length > 0 && raw.charAt(raw.length - 1) === "|" && raw.charAt(raw.length - 2) !== "\\") {
      raw = raw.slice(0, -1);
    }
    const cells = [];
    let current = "";
    for (let i = 0; i < raw.length; i += 1) {
      if (raw[i] === "\\" && raw[i + 1] === "|") {
        current += "|";
        i += 1;
        continue;
      }
      if (raw[i] === "|") {
        cells.push(current.trim());
        current = "";
        continue;
      }
      current += raw[i];
    }
    cells.push(current.trim());
    return cells;
  }

  /**
   * 判定并解析表格分隔行对齐方式；非有效分隔行返回 null。
   * @param {string} line
   * @param {number} expectedCols
   * @returns {Array<string>|null}
   */
  function parseTableAlignments(line, expectedCols) {
    if (!line || line.indexOf("|") === -1) {
      return null;
    }
    const cells = splitPipeCells(line);
    if (cells.length === 0 || cells.length !== expectedCols) {
      return null;
    }
    const aligns = [];
    for (let i = 0; i < cells.length; i += 1) {
      const c = cells[i].replace(/\s+/g, "");
      if (!/^:?-{1,}:?$/.test(c)) {
        return null;
      }
      const left = c.charAt(0) === ":";
      const right = c.charAt(c.length - 1) === ":";
      if (left && right) {
        aligns.push("center");
      } else if (right) {
        aligns.push("right");
      } else {
        aligns.push("left");
      }
    }
    return aligns;
  }

  function isFenceStart(trimmedLine) {
    const m = /^(`{3,}|~{3,})(.*)$/.exec(trimmedLine);
    if (!m) {
      return null;
    }
    // CommonMark 规则：反引号围栏的 info string 不能包含反引号（避免 ```inline``` 被误判为代码块开围栏）
    if (m[1].charAt(0) === "`" && m[2].indexOf("`") !== -1) {
      return null;
    }
    return m;
  }

  function isHorizontalRule(trimmedLine) {
    return /^([-*_])(?:\s*\1){2,}\s*$/.test(trimmedLine);
  }

  function isHeadingStart(trimmedLine) {
    return /^(#{1,6})\s+(.+?)\s*$/.exec(trimmedLine);
  }

  function isBlockquoteLine(trimmedLine) {
    return /^>\s?(.*)$/.exec(trimmedLine);
  }

  function parseListMarker(rawLine) {
    const m = /^(\s*)(([-*+])|(\d+)\.)\s+(.*)$/.exec(rawLine);
    if (!m) {
      return null;
    }
    const indentStr = m[1].replace(/\t/g, "  ");
    const isOrdered = Boolean(m[4]);
    return {
      indent: indentStr.length,
      kind: isOrdered ? "ol" : "ul",
      startNum: isOrdered ? Number(m[4]) : 1,
      text: m[5]
    };
  }

  function isTableStartAt(lines, idx) {
    if (idx + 1 >= lines.length) {
      return null;
    }
    const headerLine = lines[idx];
    const sepLine = lines[idx + 1];
    if (headerLine.indexOf("|") === -1 || sepLine.indexOf("|") === -1) {
      return null;
    }
    const trimmedHeader = headerLine.trim();
    if (!trimmedHeader || isFenceStart(trimmedHeader) || isBlockquoteLine(trimmedHeader)) {
      return null;
    }
    const headers = splitPipeCells(headerLine);
    if (headers.length < 2 && trimmedHeader.charAt(0) !== "|") {
      return null;
    }
    const aligns = parseTableAlignments(sepLine, headers.length);
    if (!aligns) {
      return null;
    }
    return { headers: headers, aligns: aligns };
  }

  /**
   * 块级 Markdown 解析并挂载到目标容器（支持代码围栏、标题、引用、分割线、嵌套列表与表格）。
   * @param {HTMLElement|DocumentFragment} container
   * @param {Array<string>} lines
   * @param {Object} ctx
   * @param {number} depth
   */
  function renderBlocks(container, lines, ctx, depth) {
    const doc = ctx.doc;
    let i = 0;

    while (i < lines.length) {
      const line = lines[i];
      const trimmed = line.trim();

      if (!trimmed) {
        i += 1;
        continue;
      }

      const fenceMatch = isFenceStart(trimmed);
      if (fenceMatch) {
        const fenceChar = fenceMatch[1].charAt(0);
        const fenceLen = fenceMatch[1].length;
        const closeMatch = new RegExp("^" + escapeRegexLiteral(fenceChar) + "{" + fenceLen + ",}\\s*$");
        const codeLines = [];
        i += 1;
        while (i < lines.length) {
          const closeTrimmed = lines[i].trim();
          if (closeMatch.test(closeTrimmed)) {
            i += 1;
            break;
          }
          codeLines.push(lines[i]);
          i += 1;
        }
        const pre = doc.createElement("pre");
        const codeBlock = doc.createElement("code");
        appendLeafText(codeBlock, codeLines.join("\n"), ctx);
        pre.appendChild(codeBlock);
        const codeWrap = doc.createElement("div");
        codeWrap.className = "haro-code-wrap";
        const copy = doc.createElement("button");
        copy.type = "button";
        copy.className = "haro-code-copy";
        copy.textContent = "Copy / 复制";
        copy.setAttribute("aria-label", "Copy code / 复制代码");
        copy.onclick = async function () {
          const text = codeLines.join("\n");
          try {
            if (typeof navigator !== "undefined" && navigator.clipboard) {
              await navigator.clipboard.writeText(text);
            } else {
              const area = doc.createElement("textarea");
              area.value = text; area.style.position = "fixed"; area.style.opacity = "0";
              doc.body.appendChild(area); area.select();
              const success = doc.execCommand("copy"); area.remove();
              if (!success) throw new Error("Copy failed");
            }
            copy.textContent = "Copied / 已复制";
          } catch (_) { copy.textContent = "Select code to copy / 请选中复制"; }
        };
        codeWrap.appendChild(copy);
        codeWrap.appendChild(pre);
        container.appendChild(codeWrap);
        continue;
      }

      if (isHorizontalRule(trimmed)) {
        container.appendChild(doc.createElement("hr"));
        i += 1;
        continue;
      }

      const headingMatch = isHeadingStart(trimmed);
      if (headingMatch) {
        const level = Math.min(4, headingMatch[1].length);
        const tag = ctx.headingTag || ("h" + level);
        const hEl = doc.createElement(tag);
        if (ctx.headingClass) {
          hEl.className = ctx.headingClass;
        }
        const headingContent = headingMatch[2].replace(/\s+#+\s*$/, "").trim();
        appendInlineNodes(hEl, headingContent || headingMatch[2], ctx, 0);
        container.appendChild(hEl);
        i += 1;
        continue;
      }

      if (isBlockquoteLine(trimmed)) {
        const bq = doc.createElement("blockquote");
        const bqLines = [];
        while (i < lines.length) {
          const bqMatch = isBlockquoteLine(lines[i].trim());
          if (!bqMatch) {
            break;
          }
          bqLines.push(bqMatch[1]);
          i += 1;
        }
        if (depth < MAX_BLOCK_DEPTH) {
          renderBlocks(bq, bqLines, ctx, depth + 1);
        } else {
          const bqP = doc.createElement("p");
          appendInlineNodes(bqP, bqLines.join(" "), ctx, 0);
          bq.appendChild(bqP);
        }
        container.appendChild(bq);
        continue;
      }

      const tableStart = isTableStartAt(lines, i);
      if (tableStart) {
        const tableWrap = doc.createElement("div");
        tableWrap.className = "md-table-wrap";
        const tableEl = doc.createElement("table");
        const thead = doc.createElement("thead");
        const headTr = doc.createElement("tr");
        const aligns = tableStart.aligns;
        for (let c = 0; c < tableStart.headers.length; c += 1) {
          const th = doc.createElement("th");
          if (aligns[c] && aligns[c] !== "left") {
            th.className = "md-align-" + aligns[c];
          }
          appendInlineNodes(th, tableStart.headers[c], ctx, 0);
          headTr.appendChild(th);
        }
        thead.appendChild(headTr);
        tableEl.appendChild(thead);

        i += 2;
        const tbody = doc.createElement("tbody");
        while (i < lines.length) {
          const rowLine = lines[i];
          const rowTrimmed = rowLine.trim();
          if (
            !rowTrimmed ||
            rowLine.indexOf("|") === -1 ||
            isFenceStart(rowTrimmed) ||
            isHorizontalRule(rowTrimmed) ||
            isHeadingStart(rowTrimmed) ||
            isBlockquoteLine(rowTrimmed) ||
            parseListMarker(rowLine)
          ) {
            break;
          }
          const cells = splitPipeCells(rowLine);
          const tr = doc.createElement("tr");
          for (let colIdx = 0; colIdx < tableStart.headers.length; colIdx += 1) {
            const td = doc.createElement("td");
            if (aligns[colIdx] && aligns[colIdx] !== "left") {
              td.className = "md-align-" + aligns[colIdx];
            }
            appendInlineNodes(td, cells[colIdx] || "", ctx, 0);
            tr.appendChild(td);
          }
          tbody.appendChild(tr);
          i += 1;
        }
        tableEl.appendChild(tbody);
        tableWrap.appendChild(tableEl);
        container.appendChild(tableWrap);
        continue;
      }

      const firstListItem = parseListMarker(line);
      if (firstListItem) {
        const stack = [];
        const rootList = doc.createElement(firstListItem.kind);
        if (firstListItem.kind === "ol" && firstListItem.startNum > 1) {
          rootList.start = firstListItem.startNum;
        }
        stack.push({
          listEl: rootList,
          indent: firstListItem.indent,
          kind: firstListItem.kind,
          lastLi: null
        });

        while (i < lines.length) {
          const curLine = lines[i];
          const curTrimmed = curLine.trim();
          if (!curTrimmed) {
            // 仅在下一行仍属于当前列表缩进续行时跳过空行；否则结束当前列表
            if (i + 1 < lines.length && parseListMarker(lines[i + 1])) {
              i += 1;
              continue;
            }
            break;
          }
          if (isFenceStart(curTrimmed) || isHorizontalRule(curTrimmed) || isHeadingStart(curTrimmed) || isBlockquoteLine(curTrimmed)) {
            break;
          }
          const item = parseListMarker(curLine);
          if (!item) {
            // 同条目的缩进续行或软换行归入最近一条 li
            const topItem = stack[stack.length - 1];
            if (topItem && topItem.lastLi && /^(\s{2,}|\t)/.test(curLine)) {
              topItem.lastLi.appendChild(doc.createElement("br"));
              appendInlineNodes(topItem.lastLi, curTrimmed, ctx, 0);
              i += 1;
              continue;
            }
            break;
          }

          while (stack.length > 1 && item.indent < stack[stack.length - 1].indent) {
            stack.pop();
          }

          let active = stack[stack.length - 1];
          if (item.indent >= active.indent + 2 && stack.length < MAX_LIST_DEPTH && active.lastLi) {
            const subList = doc.createElement(item.kind);
            if (item.kind === "ol" && item.startNum > 1) {
              subList.start = item.startNum;
            }
            active.lastLi.appendChild(subList);
            active = {
              listEl: subList,
              indent: item.indent,
              kind: item.kind,
              lastLi: null
            };
            stack.push(active);
          } else if (item.kind !== active.kind) {
            if (stack.length === 1) {
              container.appendChild(active.listEl);
              const nextRoot = doc.createElement(item.kind);
              if (item.kind === "ol" && item.startNum > 1) {
                nextRoot.start = item.startNum;
              }
              stack[0] = {
                listEl: nextRoot,
                indent: item.indent,
                kind: item.kind,
                lastLi: null
              };
              active = stack[0];
            } else {
              const parentFrame = stack[stack.length - 2];
              stack.pop();
              if (parentFrame && parentFrame.lastLi) {
                const siblingSub = doc.createElement(item.kind);
                if (item.kind === "ol" && item.startNum > 1) {
                  siblingSub.start = item.startNum;
                }
                parentFrame.lastLi.appendChild(siblingSub);
                active = {
                  listEl: siblingSub,
                  indent: item.indent,
                  kind: item.kind,
                  lastLi: null
                };
                stack.push(active);
              }
            }
          }

          const li = doc.createElement("li");
          appendInlineNodes(li, item.text, ctx, 0);
          active.listEl.appendChild(li);
          active.lastLi = li;
          i += 1;
        }

        container.appendChild(stack[0].listEl);
        continue;
      }

      const paraLines = [];
      while (i < lines.length) {
        const pLine = lines[i];
        const pTrimmed = pLine.trim();
        if (
          !pTrimmed ||
          isFenceStart(pTrimmed) ||
          isHorizontalRule(pTrimmed) ||
          isHeadingStart(pTrimmed) ||
          isBlockquoteLine(pTrimmed) ||
          parseListMarker(pLine) ||
          isTableStartAt(lines, i)
        ) {
          break;
        }
        paraLines.push(pTrimmed);
        i += 1;
      }
      const pEl = doc.createElement("p");
      if (ctx.paragraphClass) {
        pEl.className = ctx.paragraphClass;
      }
      if (ctx.preserveLineBreaks) {
        for (let k = 0; k < paraLines.length; k += 1) {
          if (k > 0) {
            pEl.appendChild(doc.createElement("br"));
          }
          appendInlineNodes(pEl, paraLines[k], ctx, 0);
        }
      } else {
        appendInlineNodes(pEl, paraLines.join(" "), ctx, 0);
      }
      container.appendChild(pEl);
    }
  }

  /**
   * 统一安全 Markdown DOM 渲染入口。
   * @param {string} markdownText 原始 Markdown 文本
   * @param {{
   *   wrapperClass?: string,
   *   headingTag?: string,
   *   headingClass?: string,
   *   paragraphClass?: string,
   *   codeClass?: string,
   *   highlightTerms?: Array<string>,
   *   highlightClass?: string,
   *   preserveLineBreaks?: boolean,
   *   document?: Document
   * }=} options
   * @returns {DocumentFragment|HTMLDivElement}
   */
  function renderSafeMarkdown(markdownText, options) {
    const opts = options || {};
    const doc = opts.document || document;
    const container = opts.wrapperClass
      ? (function () {
          const div = doc.createElement("div");
          div.className = opts.wrapperClass;
          return div;
        })()
      : doc.createDocumentFragment();

    const normalized = String(markdownText || "").replace(/\r\n/g, "\n");
    if (!normalized.trim()) {
      return container;
    }

    const ctx = {
      doc: doc,
      headingTag: opts.headingTag || "",
      headingClass: opts.headingClass || "",
      paragraphClass: opts.paragraphClass || "",
      codeClass: opts.codeClass || "",
      highlightRegex: buildHighlightRegex(opts.highlightTerms),
      highlightClass: opts.highlightClass || "msg-search-mark",
      preserveLineBreaks: opts.preserveLineBreaks !== false,
      inLink: false
    };

    const lines = normalized.split("\n");
    renderBlocks(container, lines, ctx, 0);
    return container;
  }

  /**
   * 估算消息正文去除 Markdown 标记与多余空白后的可读字数（用于折叠按钮「约 N 字」）。
   * @param {string} rawText
   * @returns {number}
   */
  function estimateReadableCharCount(rawText) {
    const raw = String(rawText || "");
    if (!raw.trim()) {
      return 0;
    }
    const stripped = raw
      .replace(/```[^\n]*\n?/g, "")
      .replace(/^#{1,6}\s+/gm, "")
      .replace(/^\s*(?:[-*+]|\d+\.)\s+/gm, "")
      .replace(/^>\s?/gm, "")
      .replace(/[*_`~|]/g, "")
      .replace(/\[([^\]]+)\]\(https?:\/\/[^)\s]+\)/g, "$1")
      .replace(/\s+/g, "");
    return stripped.length;
  }

  const api = Object.freeze({
    isSafeHttpUrl: isSafeHttpUrl,
    appendHighlightedText: appendHighlightedText,
    renderSafeMarkdown: renderSafeMarkdown,
    estimateReadableCharCount: estimateReadableCharCount
  });

  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
  if (rootScope) {
    rootScope.HaroMarkdown = api;
  }
})(typeof globalThis !== "undefined" ? globalThis : window);
