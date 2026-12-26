/**
 * Three-column Tree + Timeline + Instant Session Detail workbench controller.
 * Why: Replace multi-level drawers and nested dialogs with synchronized tree
 * navigation, chronological epic timelines, and inline session inspection
 * while preserving the status kanban and light/dark themes.
 */
(function () {
  "use strict";

  const auth = { base: "", token: "" };
  const state = {
    view: "epics",
    board: null,
    boardNextCursor: "",
    boardExtraPages: 0,
    boardLoadingMore: false,
    boardDirSeq: 0,
    pendingRefreshAfterLoadMore: false,
    selectedThemeId: "",
    selectedEpicId: "",
    expandedThemes: {},
    collapsedByUser: {},
    searchQuery: "",
    showArchivedEpics: true,
    includeArchivedTimeline: true,
    timelineKinds: "task",
    timelineOrder: "desc",
    timelineItems: [],
    timelineCursor: null,
    timelineExtraPages: 0,
    selectedNode: null,
    detailInlineMode: "",
    activeTaskDetail: null,
    activeTaskImages: [],
    activeObjectUrls: [],
    activeSessionUid: "",
    resumingTaskIds: {},
    resumeFeedbackByTask: {},
    resumeDraftByTask: {},
    showDebugTrace: false,
    historyCache: {
      sessionUid: "",
      rawItems: [],
      nextCursor: 0,
      totalItems: 0,
      available: true,
      unavailableMsg: "",
      loading: false,
      errorMsg: ""
    },
    syncStatus: null,
    boardSeq: 0,
    timelineSeq: 0,
    detailSeq: 0,
    historySeq: 0,
    debounceTimer: null,
    eventTimer: null,
    pendingLiveKind: "",
    pendingCatalogRefresh: ""
  };

  /**
   * Perform an authenticated JSON request to the local Haro desktop API.
   * Why: Centralize token injection and friendly Chinese error extraction.
   * @param {string} path
   * @param {Object=} body
   * @return {Promise<any>}
   */
  function apiRequest(path, body) {
    const opts = {
      method: body ? "POST" : "GET",
      headers: { "x-haro-token": auth.token }
    };
    if (body) {
      opts.headers["Content-Type"] = "application/json";
      opts.body = JSON.stringify(body);
    }
    return fetch(auth.base + path, opts)
      .then(function (res) {
        return res.json().catch(function () {
          return { status_code: res.status, status_msg: "读取接口响应失败，请稍后重试" };
        });
      })
      .then(function (payload) {
        if (!payload || payload.status_code !== 0) {
          const msg = payload && payload.status_msg ? payload.status_msg : "请求处理失败，请重试";
          throw new Error(msg);
        }
        return payload.data;
      });
  }

  /**
   * Execute an idempotent catalog mutation command with a generated request_id.
   * @param {string} action
   * @param {Object} args
   * @return {Promise<any>}
   */
  function runCatalogCommand(action, args) {
    const reqId = (window.crypto && window.crypto.randomUUID)
      ? window.crypto.randomUUID()
      : String(Date.now()) + "-" + Math.random().toString(16).slice(2);
    const payload = Object.assign({}, args, { request_id: reqId });
    return apiRequest("/api/" + action, payload).then(function (result) {
      return loadBoard(true).then(function () {
        return result;
      });
    });
  }

  const SVG_NS = "http://www.w3.org/2000/svg";
  const ICON_SHAPES = {
    edit: [
      { tag: "path", attrs: { d: "M12 20h9" } },
      { tag: "path", attrs: { d: "M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4 12.5-12.5z" } }
    ],
    zoomIn: [
      { tag: "circle", attrs: { cx: "11", cy: "11", r: "6.5" } },
      { tag: "path", attrs: { d: "M16 16l4 4M11 8v6M8 11h6" } }
    ],
    copy: [
      { tag: "rect", attrs: { x: "9", y: "9", width: "11", height: "11", rx: "2" } },
      { tag: "path", attrs: { d: "M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" } }
    ],
    check: [
      { tag: "path", attrs: { d: "M5 13l4 4L19 7" } }
    ],
    folder: [
      { tag: "path", attrs: { d: "M3 6a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6z" } }
    ],
    archive: [
      { tag: "rect", attrs: { x: "3", y: "4", width: "18", height: "4", rx: "1" } },
      { tag: "path", attrs: { d: "M5 8v10a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8M10 12h4" } }
    ],
    external: [
      { tag: "path", attrs: { d: "M14 4h6v6M10 14L20 4M19 13v5a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2h5" } }
    ],
    tag: [
      { tag: "path", attrs: { d: "M3 7v6a2 2 0 0 0 .6 1.4l6 6a2 2 0 0 0 2.8 0l6.2-6.2a2 2 0 0 0 0-2.8l-6-6A2 2 0 0 0 11.2 5H5a2 2 0 0 0-2 2z" } },
      { tag: "circle", attrs: { cx: "7.5", cy: "9.5", r: "1" } }
    ],
    play: [
      { tag: "polygon", attrs: { points: "6 4 20 12 6 20 6 4" } }
    ]
  };

  /**
   * Build a lightweight inline SVG icon without HTML string concatenation.
   * @param {string} name
   * @return {SVGSVGElement}
   */
  function createIcon(name) {
    const svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("aria-hidden", "true");
    svg.classList.add("ui-svg");
    (ICON_SHAPES[name] || ICON_SHAPES.tag).forEach(function (spec) {
      const node = document.createElementNS(SVG_NS, spec.tag);
      Object.keys(spec.attrs).forEach(function (attr) {
        node.setAttribute(attr, spec.attrs[attr]);
      });
      svg.appendChild(node);
    });
    return svg;
  }

  /**
   * Create a DOM element with optional classes, text content, and attributes.
   * @param {string} tag
   * @param {string=} className
   * @param {string=} text
   * @return {HTMLElement}
   */
  function createEl(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  /**
   * Create a standard UI button element.
   * @param {string} label
   * @param {Function} onClick
   * @param {string=} extraClass
   * @return {HTMLButtonElement}
   */
  function createBtn(label, onClick, extraClass) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = extraClass ? "btn " + extraClass : "btn btn-sm";
    btn.textContent = label;
    btn.addEventListener("click", onClick);
    return btn;
  }

  /**
   * Create a quiet low-saturation ghost button with an optional leading icon.
   * @param {string} label
   * @param {string|null} iconName
   * @param {Function} onClick
   * @param {string=} extraClass
   * @return {HTMLButtonElement}
   */
  function createGhostBtn(label, iconName, onClick, extraClass) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = extraClass || "epic-ghost-btn";
    if (iconName) {
      btn.appendChild(createIcon(iconName));
    }
    btn.appendChild(document.createTextNode(label));
    btn.addEventListener("click", onClick);
    return btn;
  }

  /**
   * Clear all child nodes safely without using innerHTML.
   * @param {HTMLElement|null} container
   */
  function clearNode(container) {
    if (!container) return;
    while (container.firstChild) {
      container.removeChild(container.firstChild);
    }
  }

  /** Reset buffered timeline slices and cursor when switching scope or filter tabs. */
  function resetTimelineFeed() {
    state.timelineItems = [];
    state.timelineCursor = null;
    state.timelineExtraPages = 0;
  }

  /**
   * Build a DocumentFragment with highlighted matches for the current search query.
   * @param {string} rawText
   * @return {DocumentFragment}
   */
  function buildHighlightedText(rawText) {
    const frag = document.createDocumentFragment();
    const q = state.searchQuery.trim();
    window.HaroMarkdown.appendHighlightedText(frag, rawText, q ? [q] : [], "epic-highlight", document);
    return frag;
  }

  /**
   * Render Markdown text safely into structured DOM elements via shared HaroMarkdown helper.
   * Why: Make task summaries scannable and consistent with bubble Markdown without duplicate parsers.
   * @param {string} raw
   * @return {HTMLElement}
   */
  function renderStructuredMarkdown(raw) {
    const q = state.searchQuery.trim();
    return window.HaroMarkdown.renderSafeMarkdown(raw, {
      wrapperClass: "epic-md-view haro-md",
      headingTag: "h4",
      headingClass: "epic-md-heading",
      paragraphClass: "epic-md-para",
      codeClass: "epic-md-code",
      highlightTerms: q ? [q] : [],
      highlightClass: "epic-highlight",
      preserveLineBreaks: false,
      document: document
    });
  }

  /**
   * Show or clear the top banner error without erasing existing rendered panes.
   * @param {Error|string|null} err
   */
  function showBannerError(err) {
    const box = document.getElementById("epic-error");
    if (!box) return;
    if (!err) {
      box.hidden = true;
      box.textContent = "";
      return;
    }
    box.hidden = false;
    box.textContent = err instanceof Error ? err.message : String(err);
  }

  /**
   * Format millisecond timestamps into compact Chinese calendar times.
   * @param {number|string} ms
   * @return {string}
   */
  function formatTime(ms) {
    const num = Number(ms);
    if (!num || Number.isNaN(num)) return "";
    const d = new Date(num);
    if (Number.isNaN(d.getTime())) return String(ms);
    const pad = function (n) { return n < 10 ? "0" + n : String(n); };
    return pad(d.getMonth() + 1) + "-" + pad(d.getDate()) + " " + pad(d.getHours()) + ":" + pad(d.getMinutes());
  }

  /**
   * Format task elapsed duration into a concise Chinese label.
   * @param {number|string} ms
   * @return {string}
   */
  function formatDuration(ms) {
    const num = Number(ms);
    if (!num || Number.isNaN(num) || num <= 0) return "";
    const totalSec = Math.round(num / 1000);
    if (totalSec < 60) return totalSec + "秒";
    const mins = Math.floor(totalSec / 60);
    const secs = totalSec % 60;
    if (mins < 60) return secs > 0 ? mins + "分" + secs + "秒" : mins + "分";
    const hours = Math.floor(mins / 60);
    const remMins = mins % 60;
    return remMins > 0 ? hours + "时" + remMins + "分" : hours + "小时";
  }

  /**
   * Format byte counts into human-readable storage sizes.
   * @param {number} bytes
   * @return {string}
   */
  function formatBytes(bytes) {
    const num = Number(bytes);
    if (!num || Number.isNaN(num) || num <= 0) return "0 B";
    if (num < 1024) return num + " B";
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
   * Copy text using execCommand fallback when navigator.clipboard is unavailable.
   * @param {string} text
   * @return {boolean}
   */
  function fallbackCopyPlainText(text) {
    try {
      const ta = document.createElement("textarea");
      ta.value = text;
      ta.setAttribute("readonly", "readonly");
      ta.className = "epic-sr-copy-ta";
      document.body.appendChild(ta);
      ta.focus();
      ta.select();
      const ok = Boolean(document.execCommand && document.execCommand("copy"));
      document.body.removeChild(ta);
      return ok;
    } catch (_err) {
      return false;
    }
  }

  /**
   * Copy text and briefly swap an icon-only button to a checkmark state.
   * @param {HTMLButtonElement|null} btn
   * @param {string} text
   * @param {string} copiedClass
   */
  function copyTextIconWithFeedback(btn, text, copiedClass) {
    if (!text) return;
    const seq = btn ? String((Number(btn.dataset.copySeq || "0") + 1)) : "";
    if (btn) {
      btn.dataset.copySeq = seq;
    }
    function flashCheck() {
      if (!btn) return;
      clearNode(btn);
      btn.appendChild(createIcon("check"));
      btn.classList.add(copiedClass);
      window.setTimeout(function () {
        if (!btn.isConnected || btn.dataset.copySeq !== seq) return;
        clearNode(btn);
        btn.appendChild(createIcon("copy"));
        btn.classList.remove(copiedClass);
      }, 1500);
    }
    if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      navigator.clipboard.writeText(text).then(flashCheck).catch(function () {
        if (fallbackCopyPlainText(text)) {
          flashCheck();
        } else {
          showBannerError("复制失败，路径：" + text);
        }
      });
      return;
    }
    if (fallbackCopyPlainText(text)) {
      flashCheck();
      return;
    }
    showBannerError("当前环境不支持剪贴板写入，路径：" + text);
  }

  /**
   * Append inline metadata fragments separated by muted middots without stacked capsules.
   * @param {HTMLElement} parent
   * @param {Array<string|HTMLElement>} parts
   */
  function appendMetaParts(parent, parts) {
    let added = 0;
    parts.forEach(function (part) {
      if (!part) return;
      if (added > 0) {
        parent.appendChild(createEl("span", "epic-meta-sep", "·"));
      }
      if (typeof part === "string") {
        parent.appendChild(document.createTextNode(part));
      } else {
        parent.appendChild(part);
      }
      added += 1;
    });
  }

  /**
   * Build a lightweight single-line path strip with ellipsis truncation, tooltip, and icon actions.
   * @param {string} labelText
   * @param {string} fullPath
   * @param {string=} taskIdForFinder
   * @return {HTMLElement}
   */
  function buildSingleLinePathStrip(labelText, fullPath, taskIdForFinder) {
    const strip = createEl("div", "epic-path-strip");
    strip.appendChild(createEl("span", "epic-path-label", labelText));
    const pathEl = createEl("span", "epic-path-text", fullPath);
    pathEl.title = fullPath;
    strip.appendChild(pathEl);

    const actions = createEl("div", "epic-path-actions");
    const copyBtn = createEl("button", "epic-icon-micro-btn");
    copyBtn.type = "button";
    copyBtn.title = "复制路径";
    copyBtn.setAttribute("aria-label", "复制路径");
    copyBtn.appendChild(createIcon("copy"));
    copyBtn.addEventListener("click", function () {
      copyTextIconWithFeedback(copyBtn, fullPath, "epic-icon-micro-btn--copied");
    });
    actions.appendChild(copyBtn);

    if (taskIdForFinder) {
      const openBtn = createEl("button", "epic-icon-micro-btn");
      openBtn.type = "button";
      openBtn.title = "在 Finder 打开";
      openBtn.setAttribute("aria-label", "在 Finder 打开");
      openBtn.appendChild(createIcon("folder"));
      openBtn.addEventListener("click", function () {
        openBtn.disabled = true;
        apiRequest("/api/tasks/open-workspace", { task_id: taskIdForFinder })
          .catch(function (err) { showBannerError(err); })
          .finally(function () { openBtn.disabled = false; });
      });
      actions.appendChild(openBtn);
    }

    strip.appendChild(actions);
    return strip;
  }

  /**
   * Revoke temporary object URLs created for protected image previews.
   */
  function revokeActiveObjectUrls() {
    while (state.activeObjectUrls.length > 0) {
      const u = state.activeObjectUrls.pop();
      if (u) {
        URL.revokeObjectURL(u);
      }
    }
  }

  /**
   * Open an image inside the shared zoomable lightbox viewer.
   * @param {string} url
   * @param {string} filename
   */
  function openImageLightbox(url, filename) {
    if (!url) return;
    document.dispatchEvent(new CustomEvent("haro:open-lightbox", {
      detail: { url: url, filename: filename }
    }));
  }

  /**
   * Fetch a protected epic resource image with x-haro-token and attach it as an object URL.
   * @param {HTMLImageElement} imgEl
   * @param {string} resourceId
   * @param {number} seqSnapshot
   * @param {function(string): void=} onReady
   */
  function loadProtectedResourceImage(imgEl, resourceId, seqSnapshot, onReady) {
    const params = new URLSearchParams({ resource_id: resourceId });
    fetch(auth.base + "/api/get-epic-resource-image?" + params.toString(), {
      headers: { "x-haro-token": auth.token }
    })
      .then(function (res) {
        if (!res.ok) throw new Error("图片加载失败");
        return res.blob();
      })
      .then(function (blob) {
        if (seqSnapshot !== state.detailSeq || !imgEl.isConnected) return;
        const objUrl = URL.createObjectURL(blob);
        state.activeObjectUrls.push(objUrl);
        imgEl.src = objUrl;
        if (typeof onReady === "function") {
          onReady(objUrl);
        }
      })
      .catch(function () {
        if (seqSnapshot !== state.detailSeq || !imgEl.isConnected) return;
        imgEl.alt = "原图片已清理或暂不可读";
      });
  }

  function statusLabel(status) {
    const map = {
      queued: "排队中",
      running: "进行中",
      waiting_approval: "待审批",
      done: "已完成",
      failed: "失败",
      cancelled: "已取消",
      open: "进行中",
      completed: "已完结",
      archived: "已归档"
    };
    return map[status] || status || "未标记";
  }

  function engineLabel(engine) {
    if (engine === "codex") return "Codex";
    if (engine === "antigravity") return "Antigravity";
    if (engine === "claude_code") return "Claude Code";
    return engine || "执行引擎";
  }

  function resolveSyncVersion(obj) {
    return obj && typeof obj.sync_version === "number" ? obj.sync_version : 0;
  }

  function resourceKindLabel(kind, fileKind) {
    if (fileKind === "image") return "图片产物";
    if (fileKind === "markdown") return "Markdown";
    if (fileKind === "text") return "文本文件";
    if (kind === "artifact") return "产出文档";
    if (kind === "workspace") return "工作区";
    return "资料";
  }

  function isActiveStatus(status) {
    return status === "queued" || status === "running" || status === "waiting_approval";
  }

  function itemTimestamp(item) {
    return item.sort_timestamp || item.created_at || item.updated_at || item.ts || 0;
  }

  function itemEngine(item) {
    return item.worker_engine || item.engine || "";
  }

  function isItemArchived(item) {
    return Boolean(item.archived) || item.archive_state === "archived";
  }

  /**
   * Fetch a single page of the epic directory for fast progressive first paint.
   * Why: Avoid draining every backend cursor page eagerly on startup when hundreds of epics exist.
   * @param {string=} cursor
   * @return {Promise<{themes: Array<Object>, epics: Array<Object>, nextCursor: string}>}
   */
  function fetchDirectoryPage(cursor) {
    const params = new URLSearchParams({ include_archived: "true", page_size: "50" });
    if (state.searchQuery.trim()) params.set("q", state.searchQuery.trim());
    if (cursor) params.set("last_id", cursor);
    return apiRequest("/api/get-epic-board?" + params.toString()).then(function (data) {
      return {
        themes: Array.isArray(data.themes) ? data.themes : [],
        epics: Array.isArray(data.epics) ? data.epics : [],
        nextCursor: data.meta && data.meta.next_cursor ? data.meta.next_cursor : ""
      };
    });
  }

  /**
   * Fetch all epics across pages on demand (only when a modal like merge needs the full list).
   * @return {Promise<{themes: Array<Object>, epics: Array<Object>, nextCursor: string}>}
   */
  function fetchFullDirectory() {
    const collectedEpics = [];
    let themes = [];

    function nextPage(cursor) {
      return fetchDirectoryPage(cursor).then(function (page) {
        themes = page.themes;
        page.epics.forEach(function (ep) { collectedEpics.push(ep); });
        if (page.nextCursor) {
          return nextPage(page.nextCursor);
        }
        return { themes: themes, epics: collectedEpics, nextCursor: "" };
      });
    }

    return nextPage("");
  }

  /**
   * Fetch directory pages up to `targetPages` sequentially, stopping early if no cursor remains.
   * Why: Preserve user-expanded page depth on live refreshes while opening page 1 immediately on init.
   * @param {number} targetPages
   * @return {Promise<{themes: Array<Object>, epics: Array<Object>, nextCursor: string, pagesLoaded: number}>}
   */
  function fetchDirectoryDepth(targetPages) {
    const maxPages = Math.max(1, Math.min(8, targetPages || 1));
    const collectedEpics = [];
    const seen = {};
    let themes = [];

    function nextPage(cursor, pageCount) {
      return fetchDirectoryPage(cursor).then(function (page) {
        themes = page.themes;
        page.epics.forEach(function (ep) {
          if (!seen[ep.epic_id]) {
            seen[ep.epic_id] = true;
            collectedEpics.push(ep);
          }
        });
        if (page.nextCursor && pageCount < maxPages) {
          return nextPage(page.nextCursor, pageCount + 1);
        }
        return {
          themes: themes,
          epics: collectedEpics,
          nextCursor: page.nextCursor,
          pagesLoaded: pageCount
        };
      });
    }

    return nextPage("", 1);
  }

  /**
   * Append the next directory page into `state.board` without resetting active timeline selection.
   * @return {Promise<void>}
   */
  function loadMoreBoardEpics() {
    if (!state.boardNextCursor || state.boardLoadingMore) return Promise.resolve();
    const cursor = state.boardNextCursor;
    const seq = state.boardSeq;
    const dirSeq = ++state.boardDirSeq;
    state.boardLoadingMore = true;
    renderTree(state.board);
    return fetchDirectoryPage(cursor)
      .then(function (page) {
        if (seq !== state.boardSeq || dirSeq !== state.boardDirSeq) return;
        if (!state.board) {
          state.board = { themes: page.themes, epics: page.epics };
        } else {
          const seen = {};
          state.board.epics.forEach(function (e) { seen[e.epic_id] = true; });
          page.epics.forEach(function (ep) {
            if (!seen[ep.epic_id]) state.board.epics.push(ep);
          });
          if (page.themes.length > 0) state.board.themes = page.themes;
        }
        state.boardNextCursor = page.nextCursor;
        state.boardExtraPages = (state.boardExtraPages || 0) + 1;
        state.boardLoadingMore = false;
        const needResync = state.pendingRefreshAfterLoadMore;
        state.pendingRefreshAfterLoadMore = false;
        syncSelectOptions(state.board);
        syncStatusEpicSelect();
        renderOverview(state.board);
        renderTree(state.board);
        if (needResync) {
          scheduleLiveRefresh("timeline", null);
        }
      })
      .catch(function (err) {
        if (seq !== state.boardSeq || dirSeq !== state.boardDirSeq) return;
        state.boardLoadingMore = false;
        const needResync = state.pendingRefreshAfterLoadMore;
        state.pendingRefreshAfterLoadMore = false;
        renderTree(state.board);
        showBannerError(err);
        if (needResync) {
          scheduleLiveRefresh("timeline", null);
        }
      });
  }

  /**
   * Reload the board directory, synchronize status filters, and render the workbench.
   * @param {boolean=} preserveSelection
   * @return {Promise<void>}
   */
  function loadBoard(preserveSelection) {
    const seq = ++state.boardSeq;
    state.boardDirSeq += 1;
    state.boardLoadingMore = false;
    state.pendingRefreshAfterLoadMore = false;
    const pagesWanted = preserveSelection ? (1 + Math.max(0, state.boardExtraPages || 0)) : 1;
    showBannerError(null);
    return fetchDirectoryDepth(pagesWanted)
      .then(function (dir) {
        if (seq !== state.boardSeq) return;
        state.board = { themes: dir.themes, epics: dir.epics };
        state.boardNextCursor = dir.nextCursor;
        state.boardExtraPages = Math.max(0, (dir.pagesLoaded || 1) - 1);
        syncSelectOptions(state.board);
        normalizeThemeExpansion(state.board.themes);

        const visibleEpics = getVisibleEpics(state.board);
        const stillExists = visibleEpics.some(function (ep) {
          return ep.epic_id === state.selectedEpicId;
        });
        if (!preserveSelection || !stillExists) {
          const nextEpic = visibleEpics[0] || null;
          if (state.selectedEpicId !== (nextEpic ? nextEpic.epic_id : "")) {
            resetTimelineFeed();
          }
          state.selectedEpicId = nextEpic ? nextEpic.epic_id : "";
          state.selectedNode = null;
          state.detailInlineMode = "";
        }

        syncStatusEpicSelect();
        renderOverview(state.board);
        renderTree(state.board);
        renderStageHeader();
        if (state.selectedEpicId) {
          return loadTimeline(true);
        }
        renderTimelineEmpty("当前筛选条件下没有匹配的史诗。");
        renderDetailPlaceholder("请选择左侧史诗，或放宽搜索与归档筛选条件。");
      })
      .catch(function (err) {
        if (seq === state.boardSeq) {
          showBannerError(err);
        }
      });
  }

  /**
   * Auto-expand when there is only 1 theme unless explicitly collapsed by user.
   * Why: Keep single-product views immediately actionable while preserving fold controls.
   * @param {Array<Object>} themes
   */
  function normalizeThemeExpansion(themes) {
    if (!Array.isArray(themes)) return;
    if (themes.length === 1) {
      const onlyId = themes[0].theme_id;
      if (!state.collapsedByUser[onlyId]) {
        state.expandedThemes[onlyId] = true;
      }
      return;
    }
    if (state.selectedThemeId) {
      state.expandedThemes[state.selectedThemeId] = true;
    } else if (themes.length > 0) {
      const anyExpanded = themes.some(function (t) { return Boolean(state.expandedThemes[t.theme_id]); });
      if (!anyExpanded) {
        state.expandedThemes[themes[0].theme_id] = true;
      }
    }
  }

  function sortEpics(epics) {
    return epics.slice().sort(function (a, b) {
      const sa = Number.isFinite(Number(a.sort_order)) ? Number(a.sort_order) : 9999;
      const sb = Number.isFinite(Number(b.sort_order)) ? Number(b.sort_order) : 9999;
      if (sa !== sb) return sa - sb;
      return (b.updated_at || 0) - (a.updated_at || 0);
    });
  }

  function getVisibleEpics(dir) {
    if (!dir) return [];
    return sortEpics(dir.epics.filter(function (ep) {
      if (state.selectedThemeId && ep.theme_id !== state.selectedThemeId) return false;
      if (!state.showArchivedEpics && ep.status === "archived") return false;
      return true;
    }));
  }

  function findEpic(epicId) {
    if (!state.board || !epicId) return null;
    return state.board.epics.find(function (ep) { return ep.epic_id === epicId; }) || null;
  }

  function findTheme(themeId) {
    if (!state.board || !themeId) return null;
    return state.board.themes.find(function (t) { return t.theme_id === themeId; }) || null;
  }

  /**
   * Classify an epic's real runtime activity so completed-but-unarchived epics
   * are never mislabeled as actively running.
   * @param {Object} ep
   * @return {{key: string, label: string, isRunning: boolean, isSettledOpen: boolean}}
   */
  function classifyEpicState(ep) {
    if (!ep) {
      return { key: "idle", label: "未标记", isRunning: false, isSettledOpen: false };
    }
    if (ep.status === "archived") {
      return { key: "archived", label: "已归档", isRunning: false, isSettledOpen: false };
    }
    const activeCount = Number(ep.active || 0);
    if (activeCount > 0) {
      return { key: "running", label: "进行中", isRunning: true, isSettledOpen: false };
    }
    const totalCount = Number(ep.total || 0);
    const endedCount = Number(ep.done || 0) + Number(ep.failed || 0) + Number(ep.cancelled || 0);
    if (ep.status === "completed" || (totalCount > 0 && endedCount >= totalCount)) {
      return { key: "settled", label: "子任务已完结 · 待收口", isRunning: false, isSettledOpen: true };
    }
    if (totalCount === 0) {
      return { key: "idle", label: "待启动", isRunning: false, isSettledOpen: false };
    }
    return { key: "open", label: "待继续", isRunning: false, isSettledOpen: false };
  }

  /**
   * Map a task/epic status to its lightweight micro-badge modifier class.
   * @param {string} status
   * @return {string}
   */
  function statusMicroClass(status) {
    if (status === "running" || status === "queued" || status === "open") {
      return "epic-status-micro epic-status-micro--active";
    }
    if (status === "waiting_approval") {
      return "epic-status-micro epic-status-micro--warn";
    }
    if (status === "failed") {
      return "epic-status-micro epic-status-micro--danger";
    }
    if (status === "done" || status === "completed") {
      return "epic-status-micro epic-status-micro--done";
    }
    if (status === "archived" || status === "cancelled") {
      return "epic-status-micro epic-status-micro--archived";
    }
    return "epic-status-micro";
  }

  function renderOverview(dir) {
    const overview = document.getElementById("epic-overview");
    if (!overview) return;
    clearNode(overview);
    const totalTasks = dir.epics.reduce(function (sum, ep) { return sum + (ep.total || 0); }, 0);
    let runningEpics = 0;
    let settledOpenEpics = 0;
    let archivedEpics = 0;
    dir.epics.forEach(function (ep) {
      const cls = classifyEpicState(ep);
      if (cls.isRunning) {
        runningEpics += 1;
      } else if (cls.isSettledOpen) {
        settledOpenEpics += 1;
      } else if (ep.status === "archived") {
        archivedEpics += 1;
      }
    });

    const parts = [
      createEl("span", "", dir.themes.length + " 主题 · " + dir.epics.length + " 史诗 · " + totalTasks + " 任务")
    ];
    if (runningEpics > 0) {
      const liveEl = createEl("span", "epic-overview-live");
      liveEl.append(createEl("span", "epic-overview-live-dot"), document.createTextNode(runningEpics + " 史诗进行中"));
      parts.push(liveEl);
    } else {
      parts.push(createEl("span", "epic-overview-settled", "0 进行中"));
    }
    if (settledOpenEpics > 0) {
      parts.push(createEl("span", "epic-overview-settled", settledOpenEpics + " 已全完结待收口"));
    }
    if (archivedEpics > 0) {
      parts.push(createEl("span", "epic-overview-settled", archivedEpics + " 已归档"));
    }

    parts.forEach(function (part, idx) {
      if (idx > 0) {
        overview.appendChild(createEl("span", "epic-overview-sep", "·"));
      }
      overview.appendChild(part);
    });
  }

  function syncSelectOptions(dir) {
    const epicThemeSelect = document.getElementById("epic-theme-filter");
    const statusThemeSelect = document.getElementById("status-theme-filter");
    const epicThemeWrap = document.getElementById("epic-theme-select-wrap");
    const statusThemeWrap = document.getElementById("status-theme-select-wrap");
    const singleTheme = dir.themes.length <= 1;
    if (singleTheme) {
      state.selectedThemeId = "";
    }
    [epicThemeWrap, statusThemeWrap].forEach(function (wrap) {
      if (!wrap) return;
      wrap.hidden = singleTheme;
      wrap.classList.toggle("hidden", singleTheme);
    });
    const allLabel = dir.themes.length > 1 ? "全部主题（" + dir.themes.length + "）" : "全部主题";
    [epicThemeSelect, statusThemeSelect].forEach(function (sel) {
      if (!sel) return;
      const prev = singleTheme ? "" : sel.value;
      clearNode(sel);
      const allOpt = createEl("option", "", allLabel);
      allOpt.value = "";
      sel.appendChild(allOpt);
      dir.themes.forEach(function (theme) {
        const opt = createEl("option", "", theme.name);
        opt.value = theme.theme_id;
        sel.appendChild(opt);
      });
      if (!singleTheme && dir.themes.some(function (t) { return t.theme_id === prev; })) {
        sel.value = prev;
      } else {
        sel.value = "";
      }
    });
  }

  function syncStatusEpicSelect() {
    const statusEpicSelect = document.getElementById("status-epic-filter");
    const statusThemeSelect = document.getElementById("status-theme-filter");
    if (!statusEpicSelect || !state.board) return;
    const prev = statusEpicSelect.value;
    const themeFilter = statusThemeSelect ? statusThemeSelect.value : "";
    clearNode(statusEpicSelect);
    const allOpt = createEl("option", "", "全部史诗");
    allOpt.value = "";
    statusEpicSelect.appendChild(allOpt);
    sortEpics(state.board.epics).forEach(function (ep) {
      if (themeFilter && ep.theme_id !== themeFilter) return;
      const opt = createEl("option", "", ep.title);
      opt.value = ep.epic_id;
      statusEpicSelect.appendChild(opt);
    });
    if (prev && Array.from(statusEpicSelect.options).some(function (o) { return o.value === prev; })) {
      statusEpicSelect.value = prev;
    }
  }

  /**
   * Render the left theme tree with smooth accordion collapse and gliding active pill.
   * @param {{themes: Array<Object>, epics: Array<Object>}} dir
   */
  function renderTree(dir) {
    const list = document.getElementById("epic-tree-list");
    const meta = document.getElementById("epic-tree-meta");
    if (!list) return;
    clearNode(list);

    const themes = dir.themes.filter(function (t) {
      return !state.selectedThemeId || t.theme_id === state.selectedThemeId;
    });
    const visibleEpics = getVisibleEpics(dir);
    if (meta) {
      meta.textContent = themes.length > 1
        ? themes.length + " 主题 · " + visibleEpics.length + " 史诗"
        : visibleEpics.length + " 史诗";
    }

    if (themes.length === 0) {
      list.appendChild(createEl("p", "epic-empty", "当前还没有主题，点击上方「更多 → 新建主题」即可创建。"));
      return;
    }

    themes.forEach(function (theme) {
      const themeEpics = sortEpics(dir.epics.filter(function (ep) {
        if (ep.theme_id !== theme.theme_id) return false;
        if (!state.showArchivedEpics && ep.status === "archived") return false;
        return true;
      }));
      if (state.searchQuery.trim() && themeEpics.length === 0) return;

      const isExpanded = Boolean(state.expandedThemes[theme.theme_id]);
      const themeCard = createEl(
        "section",
        "epic-tree-theme" + (isExpanded ? " epic-tree-theme--expanded" : "")
      );
      themeCard.dataset.themeId = theme.theme_id;

      const headRow = createEl("div", "epic-tree-theme-row");
      const themeBtn = createEl("button", "epic-tree-theme-btn");
      themeBtn.type = "button";
      themeBtn.setAttribute("aria-expanded", String(isExpanded));

      const chev = createEl("span", "epic-tree-chevron", "▸");
      const orb = createEl("span", "epic-tree-orb");
      orb.style.background = theme.color || "var(--accent)";
      const label = createEl("span", "epic-tree-theme-label");
      label.appendChild(buildHighlightedText(theme.name));

      const badge = createEl("span", "epic-tree-theme-count", String(themeEpics.length));
      themeBtn.append(chev, orb, label, badge);

      themeBtn.addEventListener("click", function () {
        const nextExpanded = !Boolean(state.expandedThemes[theme.theme_id]);
        state.expandedThemes[theme.theme_id] = nextExpanded;
        if (nextExpanded) {
          delete state.collapsedByUser[theme.theme_id];
        } else {
          state.collapsedByUser[theme.theme_id] = true;
        }
        themeCard.classList.toggle("epic-tree-theme--expanded", nextExpanded);
        themeBtn.setAttribute("aria-expanded", String(nextExpanded));
        syncTreeGlider(themeCard);
      });

      const renameBtn = createEl("button", "epic-tree-rename-btn");
      renameBtn.type = "button";
      renameBtn.title = "编辑主题名称、定位与色标";
      renameBtn.setAttribute("aria-label", "编辑主题名称、定位与色标");
      renameBtn.appendChild(createIcon("edit"));
      renameBtn.addEventListener("click", function (ev) {
        ev.stopPropagation();
        openThemeEditModal(theme);
      });

      headRow.append(themeBtn, renameBtn);
      themeCard.appendChild(headRow);

      const collapse = createEl("div", "epic-tree-collapse");
      const collapseInner = createEl("div", "epic-tree-collapse-inner");
      const childrenWrap = createEl("div", "epic-tree-children");
      const glider = createEl("span", "epic-tree-glider");
      childrenWrap.appendChild(glider);

      if (themeEpics.length === 0) {
        childrenWrap.appendChild(createEl("p", "epic-empty", "该主题下暂无史诗"));
      } else {
        themeEpics.forEach(function (ep, idx) {
          const isSelected = ep.epic_id === state.selectedEpicId;
          const isArchived = ep.status === "archived";
          const epMeta = classifyEpicState(ep);
          const epBtn = createEl(
            "button",
            "epic-tree-epic" +
              (isSelected ? " epic-tree-epic--active" : "") +
              (isArchived ? " epic-tree-epic--archived" : "")
          );
          epBtn.type = "button";
          epBtn.dataset.epicId = ep.epic_id;
          epBtn.style.setProperty("--item-idx", String(idx));

          const top = createEl("div", "epic-tree-epic-top");
          const dotClass = isArchived
            ? "epic-tree-dot epic-tree-dot--archived"
            : epMeta.isRunning
            ? "epic-tree-dot"
            : epMeta.isSettledOpen
            ? "epic-tree-dot epic-tree-dot--done"
            : "epic-tree-dot epic-tree-dot--idle";
          const dot = createEl("span", dotClass);
          const epTitle = createEl("span", "epic-tree-epic-title");
          epTitle.appendChild(buildHighlightedText(ep.title));
          top.append(dot, epTitle);
          if (isArchived) {
            top.appendChild(createEl("span", "epic-tree-epic-tag epic-tree-epic-tag--muted", "归档"));
          } else if (ep.active > 0) {
            top.appendChild(createEl("span", "epic-tree-epic-tag", "活跃 " + ep.active));
          }

          const metaRow = createEl("div", "epic-tree-epic-meta");
          const total = ep.total || 0;
          const done = ep.done || 0;
          const pct = total > 0 ? Math.round((done / total) * 100) : 0;
          const bar = createEl("span", "epic-mini-bar");
          const fill = createEl("span", "epic-mini-bar-fill");
          fill.style.width = pct + "%";
          bar.appendChild(fill);
          metaRow.append(bar, createEl("span", "epic-tree-epic-count", done + "/" + total));

          epBtn.append(top, metaRow);
          epBtn.addEventListener("click", function () {
            if (state.selectedEpicId === ep.epic_id) return;
            state.selectedEpicId = ep.epic_id;
            resetTimelineFeed();
            state.selectedNode = null;
            state.detailInlineMode = "";
            state.activeTaskDetail = null;
            state.activeTaskImages = [];
            renderTree(state.board);
            renderStageHeader();
            loadTimeline(true);
          });
          childrenWrap.appendChild(epBtn);
        });
      }

      collapseInner.appendChild(childrenWrap);
      collapse.appendChild(collapseInner);
      themeCard.appendChild(collapse);
      list.appendChild(themeCard);
      syncTreeGlider(themeCard);
    });

    if (list.children.length === 0) {
      list.appendChild(createEl("p", "epic-empty", "没有搜到匹配的史诗或任务，试试更换关键词。"));
    } else if (state.boardNextCursor) {
      const moreWrap = createEl("div", "epic-tree-more-row");
      const moreBtn = createEl(
        "button",
        "btn btn-sm",
        state.boardLoadingMore ? "正在加载…" : "加载更多史诗"
      );
      moreBtn.type = "button";
      moreBtn.disabled = state.boardLoadingMore;
      moreBtn.addEventListener("click", loadMoreBoardEpics);
      moreWrap.appendChild(moreBtn);
      list.appendChild(moreWrap);
    }
  }

  /**
   * Align the active vertical glider pill inside an expanded theme group.
   * Why: Animates active focus continuously rather than snapping abruptly.
   * @param {HTMLElement} themeCard
   */
  function syncTreeGlider(themeCard) {
    const childrenWrap = themeCard.querySelector(".epic-tree-children");
    const glider = themeCard.querySelector(".epic-tree-glider");
    if (!childrenWrap || !glider) return;
    window.requestAnimationFrame(function () {
      const activeBtn = childrenWrap.querySelector(".epic-tree-epic--active");
      if (!activeBtn || !themeCard.classList.contains("epic-tree-theme--expanded")) {
        glider.style.opacity = "0";
        return;
      }
      const top = activeBtn.offsetTop + 6;
      const height = Math.max(20, activeBtn.offsetHeight - 12);
      glider.style.height = height + "px";
      glider.style.transform = "translateY(" + top + "px)";
      glider.style.opacity = "1";
    });
  }

  /**
   * Re-measure and align all rendered theme gliders once the Tasks tab becomes visible.
   * Why: Startup now defaults to the Chat tab, so initial `loadBoard` measures zero height while hidden.
   */
  function syncAllTreeGliders() {
    const list = document.getElementById("epic-tree-list");
    if (!list) return;
    list.querySelectorAll(".epic-tree-theme").forEach(function (themeCard) {
      syncTreeGlider(themeCard);
    });
  }

  /**
   * Render middle-pane epic summary header and timeline filter controls.
   */
  function renderStageHeader() {
    const stage = document.getElementById("epic-stage-header");
    const controls = document.getElementById("epic-timeline-controls");
    if (!stage || !controls) return;
    clearNode(stage);
    clearNode(controls);

    const epic = findEpic(state.selectedEpicId);
    if (!epic) {
      stage.appendChild(createEl("p", "epic-empty", "在左侧树中点击一条史诗查看进度时间轴。"));
      return;
    }

    const theme = findTheme(epic.theme_id);
    const epMeta = classifyEpicState(epic);
    const top = createEl("div", "epic-stage-top");
    const left = createEl("div");
    const crumbs = createEl("div", "epic-stage-crumbs");
    const stateTag = createEl(
      "span",
      "epic-stage-state-text" + (epMeta.isRunning ? " epic-stage-state-text--active" : "")
    );
    stateTag.append(createEl("span", "epic-stage-state-dot"), document.createTextNode(epMeta.label));
    if (theme && state.board && state.board.themes.length > 1) {
      appendMetaParts(crumbs, [theme.name, stateTag]);
    } else {
      crumbs.appendChild(stateTag);
    }
    const title = createEl("h2", "epic-stage-title");
    title.appendChild(buildHighlightedText(epic.title));
    left.append(crumbs, title);

    const actions = createEl("div", "epic-stage-actions");
    actions.appendChild(createGhostBtn("编辑", null, function () { openEpicEditModal(epic); }, "epic-ghost-action"));
    if (state.board && state.board.themes.length > 1) {
      actions.appendChild(createGhostBtn("移主题", null, function () { openMoveEpicModal(epic); }, "epic-ghost-action"));
    }
    actions.appendChild(createGhostBtn("合并", null, function () { openMergeEpicModal(epic); }, "epic-ghost-action"));
    actions.appendChild(createGhostBtn(
      epic.status === "archived" ? "重开" : "归档",
      null,
      function () { handleEpicArchiveOrReopen(epic); },
      "epic-ghost-action"
    ));

    top.append(left, actions);
    stage.appendChild(top);

    const goalText = epic.summary || epic.goal || "";
    if (goalText) {
      const goal = createEl("p", "epic-stage-goal");
      goal.appendChild(buildHighlightedText(goalText));
      stage.appendChild(goal);
    }

    const total = epic.total || 0;
    const done = epic.done || 0;
    const pct = total > 0 ? Math.round((done / total) * 100) : 0;
    const progressRow = createEl("div", "epic-stage-progress");
    const track = createEl("div", "epic-progress-track");
    const fill = createEl("div", "epic-progress-fill");
    fill.style.width = pct + "%";
    track.appendChild(fill);
    const summaryText = "共 " + total + " 项 · 已完成 " + done +
      (epic.active ? " · 进行中 " + epic.active : "") +
      (epic.archived ? " · 已归档 " + epic.archived : "");
    progressRow.append(track, createEl("span", "", summaryText));
    stage.appendChild(progressRow);

    // Timeline filter controls: keep 任务 | 会话 | 资料 (default desc, single quiet archived toggle)
    const tabs = createEl("div", "epic-seg-tabs");
    [
      { key: "task", label: "任务" },
      { key: "session", label: "会话" },
      { key: "resource", label: "资料" }
    ].forEach(function (tab) {
      const btn = createEl(
        "button",
        "epic-seg-tab" + (state.timelineKinds === tab.key ? " epic-seg-tab--active" : ""),
        tab.label
      );
      btn.type = "button";
      btn.dataset.timelineKind = tab.key;
      btn.addEventListener("click", function () {
        if (state.timelineKinds === tab.key) return;
        state.timelineKinds = tab.key;
        resetTimelineFeed();
        renderStageHeader();
        loadTimeline(true);
      });
      tabs.appendChild(btn);
    });

    const archLabel = createEl(
      "label",
      "epic-quiet-toggle" + (state.includeArchivedTimeline ? " epic-quiet-toggle--checked" : "")
    );
    archLabel.title = "切换是否显示已归档节点";
    const archInput = document.createElement("input");
    archInput.id = "epic-timeline-include-archived";
    archInput.type = "checkbox";
    archInput.checked = state.includeArchivedTimeline;
    archInput.addEventListener("change", function () {
      state.includeArchivedTimeline = archInput.checked;
      archLabel.classList.toggle("epic-quiet-toggle--checked", archInput.checked);
      resetTimelineFeed();
      loadTimeline(true);
    });
    archLabel.append(
      createEl("span", "epic-quiet-switch"),
      createEl("span", "", "含已归档")
    );
    archLabel.insertBefore(archInput, archLabel.firstChild);
    controls.append(tabs, archLabel);
  }

  /**
   * Deduplicate timeline items by stable kind:id key while preserving server sort order.
   * @param {Array<Object>} items
   * @return {Array<Object>}
   */
  function dedupeTimelineItems(items) {
    const seen = {};
    const out = [];
    items.forEach(function (item) {
      if (!item) return;
      const key = item.key || (String(item.kind || "") + ":" + String(item.id || ""));
      if (seen[key]) return;
      seen[key] = true;
      out.push(item);
    });
    return out;
  }

  /**
   * Load chronological timeline items for the selected epic.
   * Why: Default to descending order so newest items stay at top on page 1,
   * while preserving loaded scroll depth on live refreshes and bounded drain for asc mode.
   * @param {boolean} reset
   * @return {Promise<void>}
   */
  function loadTimeline(reset) {
    if (!state.selectedEpicId) return Promise.resolve();
    const seq = ++state.timelineSeq;
    const epicId = state.selectedEpicId;
    const moreBtn = document.getElementById("epic-timeline-more");
    if (moreBtn && !reset) moreBtn.disabled = true;

    function fetchSlice(cursorValue) {
      const params = new URLSearchParams({
        epic_id: epicId,
        include_archived: String(state.includeArchivedTimeline),
        kinds: state.timelineKinds || "task",
        order: state.timelineOrder || "desc",
        page_size: "50"
      });
      if (cursorValue) {
        params.set("last_id", cursorValue);
      }
      return apiRequest("/api/get-epic-timeline?" + params.toString());
    }

    const baseItems = reset ? [] : state.timelineItems.slice();
    const startCursor = reset ? "" : (state.timelineCursor || "");
    const targetPages = reset
      ? Math.min(4, 1 + Math.max(0, state.timelineExtraPages || 0))
      : 1;

    function drainPagesWithTarget(accumulated, cursorValue, pageCount) {
      return fetchSlice(cursorValue).then(function (data) {
        if (seq !== state.timelineSeq || epicId !== state.selectedEpicId) {
          return { aborted: true };
        }
        const incoming = Array.isArray(data.items) ? data.items : [];
        const merged = dedupeTimelineItems(accumulated.concat(incoming));
        const nextCursor = data.meta && data.meta.next_cursor ? data.meta.next_cursor : null;
        const shouldDrain = reset && nextCursor && pageCount < targetPages;
        if (shouldDrain) {
          return drainPagesWithTarget(merged, nextCursor, pageCount + 1);
        }
        return { aborted: false, items: merged, nextCursor: nextCursor };
      });
    }

    return drainPagesWithTarget(baseItems, startCursor, 1)
      .then(function (outcome) {
        if (!outcome || outcome.aborted) return;
        if (!reset) {
          state.timelineExtraPages = (state.timelineExtraPages || 0) + 1;
        }
        state.timelineItems = outcome.items;
        state.timelineCursor = outcome.nextCursor;
        if (moreBtn) {
          moreBtn.hidden = !state.timelineCursor;
          moreBtn.textContent = state.timelineOrder === "asc" ? "加载后续节点" : "加载更早节点";
          moreBtn.disabled = false;
        }

        const visibleNodes = filterDisplayTimeline(state.timelineItems);
        const keptNode = state.selectedNode
          ? visibleNodes.find(function (item) {
              return item.kind === state.selectedNode.kind && item.id === state.selectedNode.id;
            })
          : null;

        if (!keptNode) {
          const preferred = pickDefaultNode(visibleNodes);
          state.selectedNode = preferred;
          renderTimelineList(visibleNodes);
          if (preferred) {
            loadNodeDetail(preferred);
          } else {
            renderDetailPlaceholder("该史诗下当前暂无符合筛选条件的记录。");
          }
        } else {
          state.selectedNode = keptNode;
          renderTimelineList(visibleNodes);
        }
      })
      .catch(function (err) {
        if (seq === state.timelineSeq) {
          if (moreBtn) moreBtn.disabled = false;
          showBannerError(err);
        }
      });
  }

  /**
   * Filter raw backend timeline rows for clean readability.
   * @param {Array<Object>} items
   * @return {Array<Object>}
   */
  function filterDisplayTimeline(items) {
    return items.slice();
  }

  /**
   * Pick the top-most active or newest timeline node when opening or switching an epic in desc mode.
   * @param {Array<Object>} visibleNodes
   * @return {Object|null}
   */
  function pickDefaultNode(visibleNodes) {
    if (!visibleNodes || visibleNodes.length === 0) return null;
    if (state.timelineOrder === "desc") {
      const activeTop = visibleNodes.find(function (n) {
        return n.kind === "task" && isActiveStatus(n.status);
      });
      if (activeTop) return activeTop;
      return visibleNodes[0];
    }
    const tasks = visibleNodes.filter(function (n) { return n.kind === "task"; });
    const withSummary = tasks.filter(function (t) { return Boolean(t.summary && t.summary.trim()); });
    if (withSummary.length > 0) {
      return withSummary[withSummary.length - 1];
    }
    if (tasks.length > 0) {
      return tasks[tasks.length - 1];
    }
    return visibleNodes[visibleNodes.length - 1];
  }

  function renderTimelineEmpty(msg) {
    const list = document.getElementById("epic-timeline-list");
    const moreBtn = document.getElementById("epic-timeline-more");
    if (moreBtn) moreBtn.hidden = true;
    if (!list) return;
    clearNode(list);
    list.appendChild(createEl("p", "epic-empty", msg));
  }

  /**
   * Render compact title-only timeline nodes along the animated emerald rail.
   * Why: Keep the timeline list scannable with #short_id + title + status + time;
   * full summaries, artifacts, and transcripts live in the right detail pane.
   * @param {Array<Object>} nodes
   */
  function renderTimelineList(nodes) {
    const list = document.getElementById("epic-timeline-list");
    if (!list) return;
    clearNode(list);

    if (!nodes || nodes.length === 0) {
      list.appendChild(createEl("p", "epic-empty", "当前筛选条件下没有可展示的时间轴节点。"));
      return;
    }

    list.appendChild(createEl("span", "epic-tl-line"));

    nodes.forEach(function (item, idx) {
      const isSelected = Boolean(
        state.selectedNode &&
        state.selectedNode.kind === item.kind &&
        state.selectedNode.id === item.id
      );
      const isArchived = isItemArchived(item);
      const itemTs = itemTimestamp(item);
      const nodeBtn = createEl(
        "button",
        "epic-tl-node" +
          (isSelected ? " epic-tl-node--selected" : "") +
          (isArchived ? " epic-tl-node--archived" : "")
      );
      nodeBtn.type = "button";
      nodeBtn.dataset.nodeKind = item.kind;
      nodeBtn.dataset.nodeId = item.id;
      nodeBtn.style.setProperty("--tl-idx", String(idx));

      let dotClass = "epic-tl-dot";
      if (item.kind === "resource") {
        dotClass += " epic-tl-dot--resource";
      } else if (item.kind === "session") {
        dotClass += " epic-tl-dot--session";
      } else if (isActiveStatus(item.status)) {
        dotClass += " epic-tl-dot--active";
      } else if (item.status === "failed") {
        dotClass += " epic-tl-dot--failed";
      } else if (item.status === "cancelled") {
        dotClass += " epic-tl-dot--cancelled";
      } else if (isArchived) {
        dotClass += " epic-tl-dot--archived";
      } else if (item.status === "done") {
        dotClass += " epic-tl-dot--done";
      }
      nodeBtn.appendChild(createEl("span", dotClass));

      const head = createEl("div", "epic-tl-head");
      const metaLine = createEl("div", "epic-tl-meta-line");
      const metaParts = [];
      if (item.kind === "task") {
        if (item.short_id) {
          metaParts.push(createEl("span", "epic-tl-short", "#" + item.short_id));
        }
        const stClass = isActiveStatus(item.status)
          ? "epic-tl-state--active"
          : item.status === "failed"
          ? "epic-tl-state--danger"
          : "";
        metaParts.push(stClass ? createEl("span", stClass, statusLabel(item.status)) : statusLabel(item.status));
      } else if (item.kind === "session") {
        metaParts.push(item.role === "orchestrator" ? "总管对话" : "执行会话");
      } else if (item.kind === "resource") {
        if (item.task_short_id) {
          metaParts.push(createEl("span", "epic-tl-short", "#" + item.task_short_id));
        }
        metaParts.push(resourceKindLabel(item.resource_kind, item.file_kind));
        if (item.resource_state === "missing") {
          metaParts.push("已清理");
        }
      }
      if (isArchived) {
        metaParts.push("已归档");
      }
      appendMetaParts(metaLine, metaParts);
      head.append(metaLine, createEl("span", "epic-tl-time", formatTime(itemTs)));

      const title = createEl("div", "epic-tl-title");
      title.appendChild(buildHighlightedText(item.title || item.id));
      title.title = item.title || item.id || "";

      nodeBtn.append(head, title);

      nodeBtn.addEventListener("click", function () {
        state.selectedNode = item;
        state.detailInlineMode = "";
        state.activeSessionUid = "";
        renderTimelineList(nodes);
        loadNodeDetail(item);
      });
      list.appendChild(nodeBtn);
    });
  }

  /**
   * Re-trigger smooth entrance transition when switching the right detail pane.
   * @param {HTMLElement} container
   */
  function triggerDetailEntrance(container) {
    container.classList.remove("epic-detail-content--animate");
    window.requestAnimationFrame(function () {
      container.classList.add("epic-detail-content--animate");
    });
  }

  function renderDetailPlaceholder(message) {
    revokeActiveObjectUrls();
    const box = document.getElementById("epic-detail-content");
    if (!box) return;
    clearNode(box);
    const card = createEl("div", "epic-empty-card");
    card.appendChild(createEl("h3", "", "即时史诗详情"));
    card.appendChild(createEl("p", "", message));
    box.appendChild(card);
    triggerDetailEntrance(box);
  }

  /**
   * Load and display details for the selected timeline node in the right column.
   * @param {Object} item
   */
  function loadNodeDetail(item) {
    if (!item) return;
    if (item.kind === "task") {
      loadTaskDetailPane(item.id);
      return;
    }
    if (item.kind === "session") {
      loadSessionDetailPane(item);
      return;
    }
    if (item.kind === "resource") {
      loadResourceDetailPane(item);
    }
  }

  /**
   * Fetch and render rich task details, output docs, images, and linked session history.
   * @param {string} taskId
   */
  function loadTaskDetailPane(taskId) {
    const seq = ++state.detailSeq;
    revokeActiveObjectUrls();
    const box = document.getElementById("epic-detail-content");
    if (!box) return;
    clearNode(box);
    box.appendChild(createEl("p", "epic-empty", "正在读取任务详情与关联会话…"));

    Promise.all([
      apiRequest("/api/get-epic-task?" + new URLSearchParams({ task_id: taskId })),
      apiRequest("/api/tasks/images?" + new URLSearchParams({ task_id: taskId })).catch(function () {
        return { items: [] };
      })
    ])
      .then(function (results) {
        if (seq !== state.detailSeq) return;
        const task = results[0];
        const imagesPayload = results[1] || {};
        state.activeTaskDetail = task;
        state.activeTaskImages = Array.isArray(imagesPayload.items) ? imagesPayload.items : [];
        const sessions = Array.isArray(task.sessions) ? task.sessions : [];
        const preferredSession =
          sessions.find(function (s) { return s.role === "worker"; }) ||
          sessions[0] ||
          null;
        state.activeSessionUid = preferredSession ? preferredSession.session_uid : "";
        renderTaskDetailPane(task, state.activeTaskImages);
      })
      .catch(function (err) {
        if (seq !== state.detailSeq) return;
        clearNode(box);
        const errBox = createEl("p", "epic-error", err instanceof Error ? err.message : String(err));
        box.appendChild(errBox);
      });
  }

  /**
   * Render the right-column detail workbench for a single task node,
   * including execution conclusion, output artifacts (Markdown/text preview + images),
   * and embedded read-only session logs.
   * @param {Object} task
   * @param {Array<Object>} imageItems
   */
  function renderTaskDetailPane(task, imageItems) {
    revokeActiveObjectUrls();
    const box = document.getElementById("epic-detail-content");
    if (!box) return;
    clearNode(box);
    const detailSeqSnapshot = state.detailSeq;

    const hero = createEl("div", "epic-detail-hero");
    const metaLine = createEl("div", "epic-detail-meta-line");
    const metaParts = [];
    if (task.short_id) {
      metaParts.push(createEl("span", "epic-detail-short", "#" + task.short_id));
    }
    metaParts.push(createEl("span", statusMicroClass(task.status), statusLabel(task.status)));
    if (task.archived) {
      metaParts.push("已归档");
    }
    if (task.updated_at) {
      metaParts.push("更新 " + formatTime(task.updated_at));
    }
    appendMetaParts(metaLine, metaParts);

    const title = createEl("h2", "epic-detail-title");
    title.appendChild(buildHighlightedText(task.title || task.task_id));

    const actions = createEl("div", "epic-detail-actions");
    const archivedFlag = Boolean(task.archived);
    const canResume = window.HaroUiHelpers.canResumeTask(task);
    const isSubmittingResume = Boolean(state.resumingTaskIds[task.task_id]);

    if (canResume) {
      const resumeBtn = createGhostBtn(
        isSubmittingResume ? "正在启动续跑…" : "继续执行",
        "play",
        function () {
          triggerTaskResume(task, "");
        },
        "epic-ghost-btn epic-ghost-btn--accent epic-resume-primary-btn"
      );
      resumeBtn.disabled = isSubmittingResume;
      resumeBtn.title = window.HaroUiHelpers.hasReusableWorkerSession(task)
        ? "沿用原任务号与原底层会话继续执行"
        : "未找到历史会话，将在原工作目录继续执行";
      actions.appendChild(resumeBtn);

      const resumeWithNoteBtn = createGhostBtn(
        "附言续跑",
        null,
        function () {
          state.detailInlineMode = state.detailInlineMode === "resume" ? "" : "resume";
          renderTaskDetailPane(task, imageItems);
        },
        state.detailInlineMode === "resume" ? "epic-ghost-btn epic-ghost-btn--accent" : "epic-ghost-btn"
      );
      resumeWithNoteBtn.disabled = isSubmittingResume;
      actions.appendChild(resumeWithNoteBtn);
    }

    if (!isActiveStatus(task.status)) {
      actions.appendChild(createGhostBtn(
        archivedFlag ? "取消归档" : "归档任务",
        "archive",
        function (ev) {
          const btn = ev.currentTarget;
          btn.disabled = true;
          apiRequest("/api/tasks/board-move", {
            task_id: task.task_id,
            action: archivedFlag ? "unarchive" : "archive"
          })
            .then(function () {
              return loadBoard(true).then(function () {
                loadTaskDetailPane(task.task_id);
              });
            })
            .catch(function (err) {
              btn.disabled = false;
              showBannerError(err);
            });
        }
      ));
    }

    actions.appendChild(createGhostBtn("调整史诗", "tag", function () {
      state.detailInlineMode = state.detailInlineMode === "reassign" ? "" : "reassign";
      renderTaskDetailPane(task, imageItems);
    }));

    if (Array.isArray(task.sessions) && task.sessions.length > 0) {
      actions.appendChild(createGhostBtn("原客户端", "external", function () {
        state.detailInlineMode = state.detailInlineMode === "client" ? "" : "client";
        renderTaskDetailPane(task, imageItems);
      }));
    }

    hero.append(metaLine, title, actions);
    box.appendChild(hero);

    if (!isSubmittingResume && !isActiveStatus(task.status) && state.resumeFeedbackByTask[task.task_id]) {
      delete state.resumeFeedbackByTask[task.task_id];
    }
    const feedbackText = state.resumeFeedbackByTask[task.task_id] || "";
    const showLiveResumeBanner =
      isSubmittingResume ||
      (isActiveStatus(task.status) && (Boolean(feedbackText) || window.HaroUiHelpers.isActiveResumingTask(task)));
    if (showLiveResumeBanner) {
      const banner = createEl("div", "epic-resume-feedback");
      banner.setAttribute("role", "status");
      banner.setAttribute("aria-live", "polite");
      banner.appendChild(createEl("span", "epic-resume-feedback-dot"));
      const bannerText =
        (isActiveStatus(task.status) && window.HaroUiHelpers.sanitizeProgressNote(task.progress_note)) ||
        feedbackText ||
        "正在沿用原会话继续执行…";
      banner.appendChild(createEl("span", "epic-resume-feedback-text", bannerText));
      box.appendChild(banner);
    }

    if (state.detailInlineMode === "resume" && canResume) {
      box.appendChild(buildInlineResumePanel(task));
    } else if (state.detailInlineMode === "reassign") {
      box.appendChild(buildInlineReassignPanel(task));
    } else if (state.detailInlineMode === "client") {
      const targetSess =
        task.sessions.find(function (s) { return s.session_uid === state.activeSessionUid; }) ||
        task.sessions[0];
      if (targetSess) {
        box.appendChild(buildInlineOpenClientPanel(targetSess));
      }
    }

    const resultSec = createEl("section", "epic-detail-section");
    const resultHead = createEl("div", "epic-detail-section-head");
    resultHead.appendChild(createEl("h3", "", "执行结果与结论"));
    const cleanProgressNote = window.HaroUiHelpers.sanitizeProgressNote(task.progress_note);
    const cleanSummary = window.HaroUiHelpers.sanitizeResultSummary(task.result_summary).trim();
    const resultText = cleanSummary || cleanProgressNote || "暂未沉淀最终结果摘要。";
    const resultActions = createEl("div", "epic-inline-row");
    const isLongResult = resultText.length > 260 || resultText.split("\n").length > 5;
    const resultView = renderStructuredMarkdown(resultText);
    if (isLongResult) {
      resultView.classList.add("epic-md-view--clamped");
      resultActions.appendChild(createGhostBtn("展开全文", null, function (ev) {
        const clamped = resultView.classList.toggle("epic-md-view--clamped");
        ev.currentTarget.textContent = clamped ? "展开全文" : "收起";
      }, "epic-ghost-action"));
    }
    if (Array.isArray(task.sessions) && task.sessions.length > 0) {
      resultActions.appendChild(createGhostBtn("直达会话 ↓", null, function () {
        const sessAnchor = document.getElementById("epic-detail-session-section");
        const scroller = document.getElementById("epic-detail-scroll");
        if (sessAnchor && scroller) {
          scroller.scrollTo({ top: Math.max(0, sessAnchor.offsetTop - 12), behavior: "smooth" });
        }
      }, "epic-ghost-action"));
    }
    resultHead.appendChild(resultActions);
    resultSec.append(resultHead, resultView);
    box.appendChild(resultSec);

    box.appendChild(buildTaskArtifactsSection(task, imageItems, detailSeqSnapshot));

    const resources = Array.isArray(task.resources) ? task.resources : [];
    const wsRes = resources.find(function (r) { return r.kind === "workspace"; });
    const wsPath = (wsRes && wsRes.locator) || task.workspace_path || "";

    state.showDebugTrace = false;
    const sessions = Array.isArray(task.sessions) ? task.sessions : [];
    if (sessions.length > 0) {
      box.appendChild(buildEmbeddedSessionSection(sessions, task.task_id));
    } else {
      const emptySess = createEl("section", "epic-detail-section");
      emptySess.appendChild(createEl("h3", "", "关联对话记录"));
      emptySess.appendChild(createEl("p", "epic-tl-summary", "该任务暂未关联可查看的对话记录。"));
      box.appendChild(emptySess);
    }

    const debugSec = buildTaskDebugSection(task, wsPath);
    if (debugSec) {
      box.appendChild(debugSec);
    }

    triggerDetailEntrance(box);
  }

  /**
   * Build the default-collapsed low-profile debug accordion at the bottom of task details.
   * Why: Keep raw dispatch prompts, engine metrics, task UUIDs, and long workspace paths out of the primary view.
   * @param {Object} task
   * @param {string} wsPath
   * @return {HTMLElement|null}
   */
  function buildTaskDebugSection(task, wsPath) {
    const durationText = formatDuration(task.elapsed_ms);
    const hasStats = Boolean(task.worker_engine || task.steps || durationText);
    if (!hasStats && !task.task_id && !wsPath && !task.prompt) {
      return null;
    }

    const sec = createEl("section", "epic-detail-section epic-detail-section--debug");
    const details = createEl("details", "epic-debug-details");
    details.appendChild(createEl("summary", "epic-debug-summary", "调试信息"));

    const body = createEl("div", "epic-debug-body");
    if (hasStats) {
      const statParts = [];
      if (task.worker_engine) statParts.push("引擎 " + engineLabel(task.worker_engine));
      if (task.steps) statParts.push(task.steps + " 步");
      if (durationText) statParts.push("耗时 " + durationText);
      const statRow = createEl("div", "epic-debug-kv");
      statRow.append(
        createEl("span", "epic-debug-label", "执行统计"),
        createEl("span", "epic-debug-val", statParts.join(" · "))
      );
      body.appendChild(statRow);
    }

    if (task.task_id) {
      const idRow = createEl("div", "epic-debug-kv");
      idRow.appendChild(createEl("span", "epic-debug-label", "底层编号"));
      const idVal = createEl("div", "epic-debug-id-wrap");
      idVal.appendChild(createEl("code", "epic-debug-code", task.task_id));
      const copyIdBtn = createEl("button", "epic-icon-micro-btn");
      copyIdBtn.type = "button";
      copyIdBtn.title = "复制底层编号";
      copyIdBtn.setAttribute("aria-label", "复制底层编号");
      copyIdBtn.appendChild(createIcon("copy"));
      copyIdBtn.addEventListener("click", function () {
        copyTextIconWithFeedback(copyIdBtn, task.task_id, "epic-icon-micro-btn--copied");
      });
      idVal.appendChild(copyIdBtn);
      idRow.appendChild(idVal);
      body.appendChild(idRow);
    }

    if (wsPath) {
      body.appendChild(buildSingleLinePathStrip("目录", wsPath, task.task_id));
    }

    if (task.prompt) {
      const promptDetails = createEl("details", "epic-prompt-details");
      promptDetails.appendChild(createEl("summary", "", "原始派单指令"));
      const promptP = createEl("p", "epic-detail-prose epic-debug-prompt-text");
      promptP.appendChild(buildHighlightedText(task.prompt));
      promptDetails.appendChild(promptP);
      body.appendChild(promptDetails);
    }

    details.appendChild(body);
    sec.appendChild(details);
    return sec;
  }

  /**
   * Render the unified "产出文件" section showing task images (direct click lightbox + hover micro-icons)
   * and Markdown/text artifacts (inline preview with DB excerpt fallback when cleaned on disk).
   * @param {Object} task
   * @param {Array<Object>} imageItems
   * @param {number} detailSeqSnapshot
   * @return {HTMLElement}
   */
  function buildTaskArtifactsSection(task, imageItems, detailSeqSnapshot) {
    const resources = Array.isArray(task.resources) ? task.resources : [];
    const docArtifacts = resources.filter(function (r) {
      return r.kind === "artifact" && r.file_kind !== "image";
    });
    const indexedImageArtifacts = resources.filter(function (r) {
      return r.kind === "artifact" && r.file_kind === "image";
    });

    // Merge /api/tasks/images and indexed image resources without duplicates.
    const mergedImages = [];
    const seenPaths = {};
    (Array.isArray(imageItems) ? imageItems : []).forEach(function (img) {
      const key = img.file_path || img.file_name || img.url;
      if (key && seenPaths[key]) return;
      if (key) seenPaths[key] = true;
      mergedImages.push({
        fileName: img.file_name || "任务截图",
        filePath: img.file_path || "",
        directUrl: img.url ? auth.base + img.url : "",
        resourceId: "",
        available: true
      });
    });
    indexedImageArtifacts.forEach(function (res) {
      const key = res.locator || res.title || res.resource_id;
      if (key && seenPaths[key]) return;
      if (key) seenPaths[key] = true;
      mergedImages.push({
        fileName: res.title || "图片产物",
        filePath: res.locator || "",
        directUrl: "",
        resourceId: res.resource_id,
        available: res.available !== false
      });
    });

    const totalArtifacts = docArtifacts.length + mergedImages.length;
    const artSec = createEl("section", "epic-detail-section");
    artSec.id = "epic-detail-artifacts-section";
    const artHead = createEl("div", "epic-detail-section-head");
    artHead.appendChild(createEl("h3", "", "产出文件（" + totalArtifacts + "）"));
    artSec.appendChild(artHead);

    if (mergedImages.length > 0) {
      const grid = createEl("div", "epic-detail-images");
      mergedImages.forEach(function (imgEntry) {
        const card = createEl("div", "epic-artifact-img-card");
        let resolvedUrl = imgEntry.directUrl || "";

        if (imgEntry.available) {
          const thumbBtn = createEl("button", "epic-artifact-img-btn");
          thumbBtn.type = "button";
          thumbBtn.title = "点击放大查看原图";
          const img = document.createElement("img");
          img.alt = imgEntry.fileName;
          img.loading = "lazy";
          if (resolvedUrl) {
            img.src = resolvedUrl;
          } else if (imgEntry.resourceId) {
            loadProtectedResourceImage(img, imgEntry.resourceId, detailSeqSnapshot, function (objUrl) {
              resolvedUrl = objUrl;
            });
          }
          thumbBtn.appendChild(img);
          thumbBtn.addEventListener("click", function () {
            if (resolvedUrl) {
              openImageLightbox(resolvedUrl, imgEntry.fileName);
            }
          });
          card.appendChild(thumbBtn);
        }

        if (imgEntry.available) {
          const overlay = createEl("div", "epic-artifact-img-overlay");
          const zoomBtn = createEl("button", "epic-overlay-icon-btn");
          zoomBtn.type = "button";
          zoomBtn.title = "放大预览";
          zoomBtn.setAttribute("aria-label", "放大预览 " + imgEntry.fileName);
          zoomBtn.appendChild(createIcon("zoomIn"));
          zoomBtn.addEventListener("click", function (ev) {
            ev.stopPropagation();
            if (resolvedUrl) {
              openImageLightbox(resolvedUrl, imgEntry.fileName);
            }
          });
          overlay.appendChild(zoomBtn);
          if (imgEntry.filePath) {
            const copyBtn = createEl("button", "epic-overlay-icon-btn");
            copyBtn.type = "button";
            copyBtn.title = "复制图片路径";
            copyBtn.setAttribute("aria-label", "复制路径 " + imgEntry.fileName);
            copyBtn.appendChild(createIcon("copy"));
            copyBtn.addEventListener("click", function (ev) {
              ev.stopPropagation();
              copyTextIconWithFeedback(copyBtn, imgEntry.filePath, "epic-overlay-icon-btn--copied");
            });
            overlay.appendChild(copyBtn);
          }
          card.appendChild(overlay);
        }

        const caption = createEl("div", "epic-artifact-img-caption");
        const nameEl = createEl("span", "epic-artifact-img-name", imgEntry.fileName);
        nameEl.title = imgEntry.filePath || imgEntry.fileName;
        caption.appendChild(nameEl);
        if (!imgEntry.available) {
          const tail = createEl("div", "epic-artifact-img-caption-actions");
          tail.appendChild(createEl("span", "epic-status-micro epic-status-micro--archived", "已清理"));
          if (imgEntry.filePath) {
            const copyMissingBtn = createEl("button", "epic-icon-micro-btn");
            copyMissingBtn.type = "button";
            copyMissingBtn.title = "复制图片路径";
            copyMissingBtn.setAttribute("aria-label", "复制路径 " + imgEntry.fileName);
            copyMissingBtn.appendChild(createIcon("copy"));
            copyMissingBtn.addEventListener("click", function () {
              copyTextIconWithFeedback(copyMissingBtn, imgEntry.filePath, "epic-icon-micro-btn--copied");
            });
            tail.appendChild(copyMissingBtn);
          }
          caption.appendChild(tail);
        }
        card.appendChild(caption);
        grid.appendChild(card);
      });
      artSec.appendChild(grid);
    }

    if (docArtifacts.length > 0) {
      const docList = createEl("div", "epic-doc-list");
      docArtifacts.forEach(function (res) {
        const card = createEl("div", "epic-doc-card");
        const cHead = createEl("div", "epic-doc-card-head");
        const leftGroup = createEl("div", "epic-tl-meta-line");
        leftGroup.appendChild(createEl("strong", "epic-doc-title", res.title || "产出文档"));
        leftGroup.appendChild(createEl("span", "epic-meta-sep", "·"));
        leftGroup.appendChild(document.createTextNode(resourceKindLabel(res.kind, res.file_kind)));
        if (res.available === false) {
          leftGroup.appendChild(createEl("span", "epic-meta-sep", "·"));
          leftGroup.appendChild(createEl(
            "span",
            "epic-status-micro epic-status-micro--warn",
            res.has_excerpt ? "原文件已清理 · 库内摘录" : "原文件已清理"
          ));
        }

        const actionGroup = createEl("div", "epic-inline-row");
        const readBtn = createGhostBtn("预览全文", null, function () {
          const existing = card.querySelector(".epic-artifact-preview");
          if (existing) {
            existing.remove();
            readBtn.textContent = "预览全文";
            return;
          }
          readBtn.disabled = true;
          apiRequest("/api/get-epic-resource?" + new URLSearchParams({ resource_id: res.resource_id }))
            .then(function (data) {
              const previewBox = createEl("div", "epic-artifact-preview");
              if (data.available === false) {
                previewBox.appendChild(createEl(
                  "div",
                  "epic-fallback-banner",
                  data.status_msg || "原文件已清理，展示库内摘录"
                ));
              }
              const txt = data.excerpt || res.summary || "";
              if (txt) {
                if (res.file_kind === "markdown" || data.file_kind === "markdown") {
                  previewBox.appendChild(renderStructuredMarkdown(txt));
                } else {
                  const p = createEl("p", "epic-detail-prose");
                  p.appendChild(buildHighlightedText(txt));
                  previewBox.appendChild(p);
                }
              } else if (data.available !== false) {
                previewBox.appendChild(createEl("p", "epic-tl-summary", "该文件当前为空。"));
              }
              card.appendChild(previewBox);
              readBtn.textContent = "收起";
            })
            .catch(function (err) {
              showBannerError(err);
            })
            .finally(function () {
              readBtn.disabled = false;
            });
        }, "epic-ghost-action");
        actionGroup.appendChild(readBtn);
        if (res.locator) {
          const copyDocBtn = createEl("button", "epic-icon-micro-btn");
          copyDocBtn.type = "button";
          copyDocBtn.title = "复制文档路径";
          copyDocBtn.setAttribute("aria-label", "复制文档路径");
          copyDocBtn.appendChild(createIcon("copy"));
          copyDocBtn.addEventListener("click", function () {
            copyTextIconWithFeedback(copyDocBtn, res.locator, "epic-icon-micro-btn--copied");
          });
          actionGroup.appendChild(copyDocBtn);
        }

        cHead.append(leftGroup, actionGroup);
        card.appendChild(cHead);
        docList.appendChild(card);
      });
      artSec.appendChild(docList);
    }

    if (totalArtifacts === 0) {
      artSec.appendChild(createEl("p", "epic-tl-summary", "该任务暂无文档或截图等产出文件。"));
    }

    return artSec;
  }

  /**
   * Trigger in-place resume for a failed or cancelled task, keeping original task_id and session,
   * and immediately reflect live status feedback in the three-column workbench.
   * @param {Object} task
   * @param {string=} instruction
   * @return {Promise<void>}
   */
  function triggerTaskResume(task, instruction) {
    if (!task || !task.task_id || state.resumingTaskIds[task.task_id]) {
      return Promise.resolve();
    }
    const taskId = task.task_id;
    const cleanInstruction = String(instruction || "").trim();
    const payload = { task_id: taskId };
    if (cleanInstruction) {
      payload.instruction = cleanInstruction;
    }
    state.resumingTaskIds[taskId] = true;
    state.resumeFeedbackByTask[taskId] = window.HaroUiHelpers.hasReusableWorkerSession(task)
      ? "正在沿用原会话继续执行…"
      : "未找到可复用原会话，正在原工作目录继续执行…";
    if (state.activeTaskDetail && state.activeTaskDetail.task_id === taskId) {
      renderTaskDetailPane(state.activeTaskDetail, state.activeTaskImages || []);
    }

    return apiRequest("/api/tasks/resume", payload)
      .then(function (data) {
        delete state.resumeDraftByTask[taskId];
        if (state.activeTaskDetail && state.activeTaskDetail.task_id === taskId) {
          state.detailInlineMode = "";
        }
        const resumedTask = data && data.task ? data.task : null;
        state.resumeFeedbackByTask[taskId] =
          (resumedTask && resumedTask.progress_note) ||
          window.HaroUiHelpers.buildResumeToastMessage(task, data);
        if (state.activeTaskDetail && state.activeTaskDetail.task_id === taskId && resumedTask) {
          state.activeTaskDetail = Object.assign({}, state.activeTaskDetail, {
            status: resumedTask.status,
            archived: resumedTask.archived,
            progress_note: resumedTask.progress_note,
            result_summary: resumedTask.result_summary || "",
            updated_at: resumedTask.updated_at || Date.now()
          });
          renderTaskDetailPane(state.activeTaskDetail, state.activeTaskImages || []);
        }
        return loadBoard(true).then(function () {
          return loadTimeline(true);
        }).then(function () {
          if (state.selectedNode && state.selectedNode.kind === "task" && state.selectedNode.id === taskId) {
            loadTaskDetailPane(taskId);
          }
        });
      })
      .catch(function (err) {
        delete state.resumeFeedbackByTask[taskId];
        showBannerError(err);
      })
      .finally(function () {
        delete state.resumingTaskIds[taskId];
        if (state.activeTaskDetail && state.activeTaskDetail.task_id === taskId) {
          renderTaskDetailPane(state.activeTaskDetail, state.activeTaskImages || []);
        }
      });
  }

  /**
   * Build compact inline panel allowing an optional one-line supplement before resuming.
   * @param {Object} task
   * @return {HTMLElement}
   */
  function buildInlineResumePanel(task) {
    const panel = createEl("div", "epic-inline-panel");
    const hasSession = window.HaroUiHelpers.hasReusableWorkerSession(task);
    panel.appendChild(createEl("strong", "", "原任务继续执行"));
    panel.appendChild(createEl(
      "span",
      "epic-resume-inline-hint",
      hasSession
        ? "保留原任务编号、原工作目录与原底层会话继续执行；可附带一句补充要求（选填）。"
        : "未检测到可复用的历史底层会话，将保留原任务编号并在原工作目录继续执行。"
    ));
    const row = createEl("div", "epic-inline-row");
    const isSubmitting = Boolean(state.resumingTaskIds[task.task_id]);
    const input = document.createElement("input");
    input.type = "text";
    input.maxLength = 4000;
    input.value = state.resumeDraftByTask[task.task_id] || "";
    input.disabled = isSubmitting;
    input.placeholder = "可选：补充一句续跑说明，留空则直接沿用原会话继续…";
    input.addEventListener("input", function () {
      state.resumeDraftByTask[task.task_id] = input.value;
    });
    const submitAction = function () {
      if (state.resumingTaskIds[task.task_id]) {
        return;
      }
      state.resumeDraftByTask[task.task_id] = input.value;
      triggerTaskResume(task, input.value);
    };
    input.addEventListener("keydown", function (ev) {
      if (ev.key === "Enter") {
        ev.preventDefault();
        submitAction();
      }
    });
    const confirmBtn = createBtn(isSubmitting ? "续跑中…" : "继续执行", submitAction, "btn-primary btn-sm");
    confirmBtn.disabled = isSubmitting;
    const cancelBtn = createBtn("取消", function () {
      state.detailInlineMode = "";
      renderTaskDetailPane(task, state.activeTaskImages || []);
    }, "btn-sm");
    cancelBtn.disabled = isSubmitting;
    row.append(input, confirmBtn, cancelBtn);
    panel.appendChild(row);
    return panel;
  }

  /**
   * Build inline selector for reassigning a task to another epic and locking it.
   * @param {Object} task
   * @return {HTMLElement}
   */
  function buildInlineReassignPanel(task) {
    const panel = createEl("div", "epic-inline-panel");
    panel.appendChild(createEl("strong", "", "调整任务所属史诗（保存后锁定，不被自动整理改回）"));
    const row = createEl("div", "epic-inline-row");
    const select = document.createElement("select");
    const choices = state.board
      ? sortEpics(state.board.epics).filter(function (ep) { return ep.status !== "merged"; })
      : [];
    choices.forEach(function (ep) {
      const opt = createEl("option", "", ep.title + (ep.status === "archived" ? "（已归档）" : ""));
      opt.value = ep.epic_id;
      if (ep.epic_id === task.epic_id) opt.selected = true;
      select.appendChild(opt);
    });
    const saveBtn = createBtn("保存归属", function () {
      saveBtn.disabled = true;
      runCatalogCommand("assign-task-epic", {
        task_id: task.task_id,
        epic_id: select.value,
        expected_updated_at: task.updated_at,
        reason: "主人在三栏详情页中手动调整"
      })
        .then(function () {
          state.detailInlineMode = "";
          loadTaskDetailPane(task.task_id);
        })
        .catch(function (err) {
          saveBtn.disabled = false;
          showBannerError(err);
        });
    }, "btn-primary btn-sm");
    const cancelBtn = createBtn("取消", function () {
      state.detailInlineMode = "";
      renderTaskDetailPane(task, state.activeTaskImages || []);
    });
    row.append(select, saveBtn, cancelBtn);
    panel.appendChild(row);
    return panel;
  }

  /**
   * Build an inline non-modal guide for opening/resuming a session in its native client.
   * @param {Object} sessionObj
   * @return {HTMLElement}
   */
  function buildInlineOpenClientPanel(sessionObj) {
    const panel = createEl("div", "epic-inline-panel");
    const statusLine = createEl("span", "epic-tl-summary", "正在读取原客户端启动方式…");
    const actionRow = createEl("div", "epic-inline-row");
    panel.append(statusLine, actionRow);
    const seqSnapshot = state.detailSeq;
    const expectedUid = sessionObj.session_uid;

    apiRequest("/api/open-engine-session", {
      session_uid: expectedUid,
      dry_run: true
    })
      .then(function (info) {
        if (seqSnapshot !== state.detailSeq || !panel.isConnected) return;
        statusLine.textContent = window.HaroUiHelpers.sanitizeOpenClientGuide(info.guide || info.note);
        clearNode(actionRow);
        if (info.deep_link) {
          const link = createEl("a", "btn btn-sm", "深度链接跳转");
          link.href = info.deep_link;
          actionRow.appendChild(link);
        }
        actionRow.appendChild(createBtn("立即打开原客户端", function (ev) {
          const btn = ev.currentTarget;
          btn.disabled = true;
          apiRequest("/api/open-engine-session", { session_uid: expectedUid })
            .then(function (live) {
              if (seqSnapshot !== state.detailSeq || !panel.isConnected) return;
              statusLine.textContent = window.HaroUiHelpers.sanitizeOpenClientGuide(live.guide || live.note || "已尝试唤醒原客户端。");
            })
            .catch(function (err) {
              showBannerError(err);
            })
            .finally(function () {
              btn.disabled = false;
            });
        }, "btn-primary btn-sm"));

        if (info.cli_hint || info.engine_session_id) {
          const oldDebug = panel.querySelector(".epic-debug-details--inline");
          if (oldDebug) oldDebug.remove();
          const debugWrap = createEl("details", "epic-debug-details epic-debug-details--inline");
          debugWrap.appendChild(createEl("summary", "epic-debug-summary", "调试与启动参数"));
          const debugBody = createEl("div", "epic-debug-body");
          if (info.cli_hint) {
            const cliRow = createEl("div", "epic-inline-row");
            cliRow.appendChild(createEl("span", "epic-code-chip", info.cli_hint));
            cliRow.appendChild(createBtn("复制启动命令", function (ev) {
              const btn = ev.currentTarget;
              if (navigator.clipboard && navigator.clipboard.writeText) {
                navigator.clipboard.writeText(info.cli_hint).then(function () {
                  btn.textContent = "已复制";
                }).catch(function () {
                  btn.textContent = "复制受限";
                });
              } else {
                btn.textContent = "不支持复制";
              }
            }));
            debugBody.appendChild(cliRow);
          }
          if (info.engine_session_id) {
            const sidRow = createEl("div", "epic-debug-kv");
            sidRow.appendChild(createEl("span", "epic-debug-label", "检索编号"));
            sidRow.appendChild(createEl("code", "epic-debug-code", info.engine_session_id));
            debugBody.appendChild(sidRow);
          }
          debugWrap.appendChild(debugBody);
          panel.appendChild(debugWrap);
        }
      })
      .catch(function (err) {
        if (seqSnapshot !== state.detailSeq || !panel.isConnected) return;
        statusLine.textContent = err instanceof Error ? err.message : String(err);
      });

    return panel;
  }

  /**
   * Build embedded read-only session conversation viewer with pagination and worker archive controls.
   * @param {Array<Object>} sessions
   * @param {string=} taskId
   * @return {HTMLElement}
   */
  function buildEmbeddedSessionSection(sessions, taskId) {
    const sec = createEl("section", "epic-detail-section");
    sec.id = "epic-detail-session-section";
    const head = createEl("div", "epic-detail-section-head");
    head.appendChild(createEl("h3", "", "关联对话记录"));

    const activeSess =
      sessions.find(function (s) { return s.session_uid === state.activeSessionUid; }) ||
      sessions[0];
    state.activeSessionUid = activeSess.session_uid;

    const rightControls = createEl("div", "epic-inline-row");
    const feedWrap = createEl("div", "epic-chat-feed");
    feedWrap.appendChild(createEl("p", "epic-empty", "正在读取只读对话记录…"));
    const footerRow = createEl("div", "epic-more-row");

    const traceBtn = createGhostBtn(
      state.showDebugTrace ? "隐藏调试流水" : "调试流水",
      null,
      function () {
        state.showDebugTrace = !state.showDebugTrace;
        traceBtn.textContent = state.showDebugTrace ? "隐藏调试流水" : "调试流水";
        traceBtn.classList.toggle("epic-ghost-action--active", state.showDebugTrace);
        renderEmbeddedHistoryFeed(activeSess.session_uid, feedWrap, footerRow, true);
      },
      "epic-ghost-action" + (state.showDebugTrace ? " epic-ghost-action--active" : "")
    );
    rightControls.appendChild(traceBtn);

    if (activeSess.role === "worker") {
      const archived = activeSess.archive_state === "archived";
      rightControls.appendChild(createGhostBtn(
        archived ? "取消归档会话" : "归档会话",
        "archive",
        function (ev) {
          const btn = ev.currentTarget;
          btn.disabled = true;
          runCatalogCommand(
            archived ? "unarchive-engine-session" : "archive-engine-session",
            { session_uid: activeSess.session_uid, expected_version: resolveSyncVersion(activeSess) }
          )
            .then(function () {
              if (taskId) {
                loadTaskDetailPane(taskId);
              } else if (state.selectedNode && state.selectedNode.kind === "session") {
                loadSessionDetailPane(state.selectedNode);
              }
            })
            .catch(function (err) {
              btn.disabled = false;
              showBannerError(err);
            });
        },
        "epic-ghost-action"
      ));
    }
    head.appendChild(rightControls);
    sec.appendChild(head);

    if (sessions.length > 1) {
      const switcher = createEl("div", "epic-session-tabs");
      const roleTotals = { worker: 0, orchestrator: 0 };
      const roleSeen = { worker: 0, orchestrator: 0 };
      sessions.forEach(function (sess) {
        const rKey = sess.role === "orchestrator" ? "orchestrator" : "worker";
        roleTotals[rKey] += 1;
      });
      sessions.forEach(function (sess) {
        const rKey = sess.role === "orchestrator" ? "orchestrator" : "worker";
        const idxInRole = roleSeen[rKey];
        roleSeen[rKey] += 1;
        const pill = createEl(
          "button",
          "epic-session-tab" + (sess.session_uid === activeSess.session_uid ? " epic-session-tab--active" : ""),
          window.HaroUiHelpers.buildCleanSessionTabLabel(sess, idxInRole, roleTotals[rKey])
        );
        pill.type = "button";
        pill.addEventListener("click", function () {
          if (state.activeSessionUid === sess.session_uid) return;
          state.activeSessionUid = sess.session_uid;
          if (state.activeTaskDetail) {
            renderTaskDetailPane(state.activeTaskDetail, state.activeTaskImages || []);
          }
        });
        switcher.appendChild(pill);
      });
      sec.appendChild(switcher);
    }

    const metaLine = createEl("div", "epic-detail-meta-line");
    const isArchivedSess = activeSess.archive_state === "archived";
    appendMetaParts(metaLine, [
      isArchivedSess ? "已归档（只读可查）" : "进行中对话"
    ]);
    sec.appendChild(metaLine);

    sec.append(feedWrap, footerRow);

    loadEmbeddedHistory(activeSess.session_uid, feedWrap, footerRow, 0, true);
    return sec;
  }

  /**
   * Render cached conversation turns inside the embedded session viewer,
   * hiding tool/system trace noise unless the user explicitly enables debug trace.
   * @param {string} sessionUid
   * @param {HTMLElement} feedWrap
   * @param {HTMLElement} footerRow
   * @param {boolean=} preserveScroll
   */
  function renderEmbeddedHistoryFeed(sessionUid, feedWrap, footerRow, preserveScroll) {
    const cache = state.historyCache;
    if (!cache || cache.sessionUid !== sessionUid || !feedWrap.isConnected) return;
    const shouldKeepScroll = preserveScroll !== false;
    const prevScrollTop = shouldKeepScroll ? feedWrap.scrollTop : 0;
    clearNode(feedWrap);
    clearNode(footerRow);

    if (cache.loading && cache.rawItems.length === 0) {
      feedWrap.appendChild(createEl("p", "epic-empty", "正在读取只读对话记录…"));
      return;
    }

    if (!cache.available) {
      feedWrap.appendChild(createEl("p", "epic-empty", cache.unavailableMsg || "当前会话记录暂不可读。"));
      return;
    }

    const visibleItems = state.showDebugTrace
      ? cache.rawItems
      : cache.rawItems.filter(function (turn) { return !window.HaroUiHelpers.isDebugTraceTurn(turn); });

    if (visibleItems.length === 0) {
      let emptyMsg = "该会话还没有可展示的对话消息。";
      if (cache.rawItems.length > 0 && !state.showDebugTrace) {
        emptyMsg = cache.nextCursor < cache.totalItems
          ? "最近这几步主要是工具操作，可点击「加载更早对话」或右上角「调试流水」查看。"
          : "该会话暂无文字对话正文，可点击右上角「调试流水」查看过程记录。";
      }
      feedWrap.appendChild(createEl("p", "epic-empty", emptyMsg));
    } else {
      visibleItems.forEach(function (turn) {
        const roleClass = turn.role === "user"
          ? "epic-turn epic-turn--user"
          : turn.role === "tool"
          ? "epic-turn epic-turn--tool"
          : turn.role === "system"
          ? "epic-turn epic-turn--system"
          : "epic-turn epic-turn--assistant";
        const card = createEl("article", roleClass);
        const tHead = createEl("div", "epic-turn-head");
        const who = window.HaroUiHelpers.formatConversationSpeaker(turn, state.showDebugTrace);
        tHead.append(createEl("strong", "", who), createEl("span", "", turn.timestamp || ""));
        card.appendChild(tHead);

        const textValue = turn.content || turn.text || "";
        const toolsList = Array.isArray(turn.tools) ? turn.tools.filter(Boolean) : [];
        if (textValue) {
          const body = createEl("p", "epic-turn-body");
          body.appendChild(buildHighlightedText(textValue));
          card.appendChild(body);
        } else if (toolsList.length > 0) {
          card.appendChild(createEl("p", "epic-turn-body", "调用工具：" + toolsList.join(", ")));
        }
        feedWrap.appendChild(card);
      });
    }

    if (shouldKeepScroll && prevScrollTop > 0) {
      feedWrap.scrollTop = prevScrollTop;
    }

    if (cache.loading) {
      const loadingBtn = createBtn("正在加载更早对话…", function () {});
      loadingBtn.disabled = true;
      footerRow.appendChild(loadingBtn);
      return;
    }

    if (cache.errorMsg) {
      footerRow.appendChild(createEl("p", "epic-error", "加载更多失败：" + cache.errorMsg));
      footerRow.appendChild(createBtn("重试加载", function (ev) {
        ev.currentTarget.disabled = true;
        loadEmbeddedHistory(sessionUid, feedWrap, footerRow, cache.nextCursor, false);
      }));
      return;
    }

    if (cache.nextCursor < cache.totalItems) {
      const moreLabel = state.showDebugTrace
        ? "加载更多记录（" + cache.nextCursor + " / " + cache.totalItems + "）"
        : "加载更早对话";
      footerRow.appendChild(createBtn(
        moreLabel,
        function (ev) {
          ev.currentTarget.disabled = true;
          loadEmbeddedHistory(sessionUid, feedWrap, footerRow, cache.nextCursor, false);
        }
      ));
    }
  }

  /**
   * Append pages of redacted engine turns into the right-pane conversation feed.
   * Why: In clean dialogue mode tool/system rows are hidden, so bounded multi-page accumulation
   * ensures human conversation turns appear immediately without requiring repeated clicks.
   * @param {string} sessionUid
   * @param {HTMLElement} feedWrap
   * @param {HTMLElement} footerRow
   * @param {number} cursor
   * @param {boolean} reset
   */
  function loadEmbeddedHistory(sessionUid, feedWrap, footerRow, cursor, reset) {
    const seq = ++state.historySeq;
    if (reset || state.historyCache.sessionUid !== sessionUid) {
      state.historyCache = {
        sessionUid: sessionUid,
        rawItems: [],
        nextCursor: 0,
        totalItems: 0,
        available: true,
        unavailableMsg: "",
        loading: true,
        errorMsg: ""
      };
    } else {
      state.historyCache.loading = true;
      state.historyCache.errorMsg = "";
    }

    const shouldPreserveScroll = !reset;
    const maxPagesPerBatch = state.showDebugTrace ? 1 : 12;
    const minDialogueTarget = 8;
    let dialogueGained = 0;

    function fetchBatch(curCursor, pagesFetched) {
      const params = new URLSearchParams({
        session_uid: sessionUid,
        cursor: String(curCursor),
        limit: "30"
      });
      return apiRequest("/api/get-engine-session-history?" + params.toString()).then(function (data) {
        if (seq !== state.historySeq) return;
        const cache = state.historyCache;
        if (!data.available) {
          cache.available = cache.rawItems.length > 0;
          cache.unavailableMsg = data.status_msg || data.note || "当前会话日志暂不可读。";
          cache.loading = false;
          renderEmbeddedHistoryFeed(sessionUid, feedWrap, footerRow, shouldPreserveScroll);
          return;
        }
        const items = Array.isArray(data.items) ? data.items : [];
        items.forEach(function (turn) {
          cache.rawItems.push(turn);
          if (!window.HaroUiHelpers.isDebugTraceTurn(turn)) {
            dialogueGained += 1;
          }
        });
        const nextCursor = curCursor + items.length;
        const totalItems = Number(data.total_items || nextCursor);
        cache.nextCursor = nextCursor;
        cache.totalItems = totalItems;
        cache.available = true;

        if (
          !state.showDebugTrace &&
          items.length > 0 &&
          nextCursor < totalItems &&
          dialogueGained < minDialogueTarget &&
          pagesFetched < maxPagesPerBatch
        ) {
          return fetchBatch(nextCursor, pagesFetched + 1);
        }

        cache.loading = false;
        renderEmbeddedHistoryFeed(sessionUid, feedWrap, footerRow, shouldPreserveScroll);
      });
    }

    fetchBatch(cursor, 1).catch(function (err) {
      if (seq !== state.historySeq) return;
      const msg = err instanceof Error ? err.message : String(err);
      if (reset && state.historyCache.rawItems.length === 0) {
        clearNode(feedWrap);
        clearNode(footerRow);
        feedWrap.appendChild(createEl("p", "epic-error", msg));
      } else {
        state.historyCache.loading = false;
        state.historyCache.errorMsg = msg;
        renderEmbeddedHistoryFeed(sessionUid, feedWrap, footerRow, shouldPreserveScroll);
      }
    });
  }

  /**
   * Load and render a timeline session node directly inside the right detail column.
   * @param {Object} item
   */
  function loadSessionDetailPane(item) {
    revokeActiveObjectUrls();
    const seq = ++state.detailSeq;
    const box = document.getElementById("epic-detail-content");
    if (!box) return;
    clearNode(box);
    box.appendChild(createEl("p", "epic-empty", "正在读取会话详情与完整历史…"));

    const params = new URLSearchParams({
      session_uid: item.id,
      epic_id: state.selectedEpicId,
      last_id: "0"
    });
    apiRequest("/api/get-engine-session?" + params.toString())
      .then(function (data) {
        if (seq !== state.detailSeq) return;
        clearNode(box);
        const hero = createEl("div", "epic-detail-hero");
        const metaLine = createEl("div", "epic-detail-meta-line");
        const sessArchived = isItemArchived(item);
        appendMetaParts(metaLine, [
          item.role === "orchestrator" ? "总管会话" : "执行会话",
          createEl(
            "span",
            sessArchived ? "epic-status-micro epic-status-micro--archived" : "epic-status-micro epic-status-micro--active",
            sessArchived ? "已归档（只读可查）" : "进行中对话"
          )
        ]);
        const title = createEl("h2", "epic-detail-title");
        title.appendChild(buildHighlightedText(item.title || item.id));

        const actions = createEl("div", "epic-detail-actions");
        actions.appendChild(createGhostBtn("原客户端", "external", function () {
          state.detailInlineMode = state.detailInlineMode === "client" ? "" : "client";
          loadSessionDetailPane(item);
        }));
        if (item.task_id) {
          actions.appendChild(createGhostBtn("查看关联任务", "tag", function () {
            const matchTask = state.timelineItems.find(function (t) {
              return t.kind === "task" && t.id === item.task_id;
            });
            if (matchTask) {
              state.selectedNode = matchTask;
              renderTimelineList(filterDisplayTimeline(state.timelineItems));
            }
            loadTaskDetailPane(item.task_id);
          }, "epic-ghost-btn epic-ghost-btn--accent"));
        }

        hero.append(metaLine, title, actions);
        box.appendChild(hero);

        if (state.detailInlineMode === "client") {
          box.appendChild(buildInlineOpenClientPanel({ session_uid: item.id }));
        }

        if (Array.isArray(data.segments) && data.segments.length > 0) {
          const segSec = createEl("section", "epic-detail-section");
          segSec.appendChild(createEl("h3", "", "关联史诗片段（" + data.segments.length + "）"));
          if (data.excerpt_note) {
            segSec.appendChild(createEl("p", "epic-tl-summary", data.excerpt_note));
          }
          data.segments.forEach(function (seg) {
            const segCard = createEl("div", "epic-doc-card");
            const sHead = createEl("div", "epic-doc-card-head");
            sHead.appendChild(createEl(
              "span",
              "epic-status-micro",
              seg.direction === "in" ? "主人消息" : "总管回复"
            ));
            if (seg.created_at) {
              sHead.appendChild(createEl("span", "epic-tl-time", formatTime(seg.created_at)));
            }
            const p = createEl("p", "epic-detail-prose");
            p.appendChild(buildHighlightedText(seg.content || seg.summary || seg.note || ""));
            segCard.append(sHead, p);
            segSec.appendChild(segCard);
          });
          box.appendChild(segSec);
        }

        state.activeSessionUid = item.id;
        state.showDebugTrace = false;
        box.appendChild(buildEmbeddedSessionSection([{
          session_uid: item.id,
          engine: itemEngine(item),
          role: item.role || "worker",
          archive_state: isItemArchived(item) ? "archived" : "active",
          sync_version: resolveSyncVersion(item)
        }], item.task_id));
        triggerDetailEntrance(box);
      })
      .catch(function (err) {
        if (seq !== state.detailSeq) return;
        clearNode(box);
        box.appendChild(createEl("p", "epic-error", err instanceof Error ? err.message : String(err)));
      });
  }

  /**
   * Load and render a timeline document/image/workspace resource in the right detail pane.
   * @param {Object} item
   */
  function loadResourceDetailPane(item) {
    revokeActiveObjectUrls();
    const seq = ++state.detailSeq;
    const box = document.getElementById("epic-detail-content");
    if (!box) return;
    clearNode(box);
    box.appendChild(createEl("p", "epic-empty", "正在读取产出文件内容…"));

    apiRequest("/api/get-epic-resource?" + new URLSearchParams({ resource_id: item.id }))
      .then(function (data) {
        if (seq !== state.detailSeq) return;
        clearNode(box);
        const fileKind = data.file_kind || item.file_kind || "";
        const hero = createEl("div", "epic-detail-hero");
        const metaLine = createEl("div", "epic-detail-meta-line");
        const metaParts = [
          createEl("span", "epic-status-micro epic-status-micro--warn", resourceKindLabel(item.resource_kind, fileKind))
        ];
        if (data.available === false) {
          metaParts.push(data.fallback_excerpt ? "原文件已清理 · 库内摘录" : "原文件已清理");
        }
        if (itemTimestamp(item)) {
          metaParts.push(formatTime(itemTimestamp(item)));
        }
        appendMetaParts(metaLine, metaParts);
        const title = createEl("h2", "epic-detail-title");
        title.appendChild(buildHighlightedText(item.title || item.id));
        const actions = createEl("div", "epic-detail-actions");
        if (item.task_id) {
          actions.appendChild(createGhostBtn("查看关联任务与对话", "tag", function () {
            const matchTask = state.timelineItems.find(function (t) {
              return t.kind === "task" && t.id === item.task_id;
            });
            if (matchTask) {
              state.selectedNode = matchTask;
              renderTimelineList(filterDisplayTimeline(state.timelineItems));
            }
            loadTaskDetailPane(item.task_id);
          }, "epic-ghost-btn epic-ghost-btn--accent"));
        }
        hero.append(metaLine, title, actions);
        box.appendChild(hero);

        const sec = createEl("section", "epic-detail-section");
        sec.appendChild(createEl("h3", "", fileKind === "image" ? "产出图片与路径" : "文件路径与内容预览"));
        if (item.locator) {
          sec.appendChild(buildSingleLinePathStrip("路径", item.locator, ""));
        }
        if (data.available === false) {
          sec.appendChild(createEl("div", "epic-fallback-banner", data.status_msg || "原文件已清理，展示库内摘录"));
        }
        if (fileKind === "image" && data.available !== false) {
          const imgCard = createEl("div", "epic-artifact-img-card");
          const imgBtn = createEl("button", "epic-artifact-img-btn");
          imgBtn.type = "button";
          imgBtn.title = "点击放大查看原图";
          const img = document.createElement("img");
          img.alt = item.title || "产出图片";
          img.style.height = "auto";
          img.style.maxHeight = "320px";
          img.style.objectFit = "contain";
          let loadedUrl = "";
          loadProtectedResourceImage(img, item.id, seq, function (objUrl) {
            loadedUrl = objUrl;
          });
          imgBtn.appendChild(img);
          imgBtn.addEventListener("click", function () {
            if (loadedUrl) {
              openImageLightbox(loadedUrl, item.title || "产出图片");
            }
          });
          const overlay = createEl("div", "epic-artifact-img-overlay");
          const zoomBtn = createEl("button", "epic-overlay-icon-btn");
          zoomBtn.type = "button";
          zoomBtn.title = "放大预览";
          zoomBtn.setAttribute("aria-label", "放大预览");
          zoomBtn.appendChild(createIcon("zoomIn"));
          zoomBtn.addEventListener("click", function (ev) {
            ev.stopPropagation();
            if (loadedUrl) {
              openImageLightbox(loadedUrl, item.title || "产出图片");
            }
          });
          overlay.appendChild(zoomBtn);
          if (item.locator) {
            const copyBtn = createEl("button", "epic-overlay-icon-btn");
            copyBtn.type = "button";
            copyBtn.title = "复制图片路径";
            copyBtn.setAttribute("aria-label", "复制图片路径");
            copyBtn.appendChild(createIcon("copy"));
            copyBtn.addEventListener("click", function (ev) {
              ev.stopPropagation();
              copyTextIconWithFeedback(copyBtn, item.locator, "epic-overlay-icon-btn--copied");
            });
            overlay.appendChild(copyBtn);
          }
          imgCard.append(imgBtn, overlay);
          sec.appendChild(imgCard);
        } else {
          const excerpt = data.excerpt || item.summary || "";
          if (excerpt) {
            if (fileKind === "markdown") {
              sec.appendChild(renderStructuredMarkdown(excerpt));
            } else {
              const body = createEl("p", "epic-detail-prose");
              body.appendChild(buildHighlightedText(excerpt));
              sec.appendChild(body);
            }
          } else if (data.available !== false) {
            sec.appendChild(createEl("p", "epic-tl-summary", "该资料已索引，暂无额外正文摘录。"));
          }
        }
        box.appendChild(sec);
        triggerDetailEntrance(box);
      })
      .catch(function (err) {
        if (seq !== state.detailSeq) return;
        clearNode(box);
        box.appendChild(createEl("p", "epic-error", err instanceof Error ? err.message : String(err)));
      });
  }

  /**
   * 构造主题色标点选控件（一排预设圆点 + 原生系统取色器圆钮），无需用户手输十六进制色值。
   * @param {Object} field
   * @returns {{node: HTMLElement, getValue: Function}}
   */
  function buildThemeColorPickerField(field) {
    const helpers = window.HaroUiHelpers;
    const initial = helpers.resolveThemeColorSelection(field.value);
    let currentColor = initial.color;

    const wrap = createEl("div", "epic-color-field");
    const head = createEl("div", "epic-color-field-head");
    const titleEl = createEl("span", "epic-color-field-label", field.label);
    const currentChip = createEl("span", "epic-color-current");
    const currentDot = createEl("span", "epic-color-current-dot");
    const currentText = createEl("span", "epic-color-current-name");
    currentChip.append(currentDot, currentText);
    head.append(titleEl, currentChip);

    const palette = createEl("div", "epic-color-palette");
    palette.setAttribute("role", "radiogroup");
    palette.setAttribute("aria-label", field.label || "选择主题色标");

    const swatchButtons = [];
    const customLabel = createEl("label", "epic-color-custom");
    customLabel.title = "自定义任意颜色";
    customLabel.setAttribute("aria-label", "自定义任意颜色");

    const nativeInput = document.createElement("input");
    nativeInput.type = "color";
    nativeInput.className = "epic-color-native";
    nativeInput.value = currentColor;
    nativeInput.setAttribute("aria-label", "自定义任意颜色");

    const customRing = createEl("span", "epic-color-custom-ring");
    customRing.setAttribute("aria-hidden", "true");
    const customDot = createEl("span", "epic-color-custom-dot");
    customDot.setAttribute("aria-hidden", "true");
    const customCheck = createIcon("check");
    customCheck.classList.add("epic-color-check");
    customDot.appendChild(customCheck);
    customLabel.append(nativeInput, customRing, customDot);

    function syncSelection(nextRaw) {
      const resolved = helpers.resolveThemeColorSelection(nextRaw);
      currentColor = resolved.color;
      currentDot.style.background = resolved.color;
      currentText.textContent = resolved.label;
      if (nativeInput.value !== resolved.color) {
        nativeInput.value = resolved.color;
      }

      swatchButtons.forEach(function (entry) {
        const active = !resolved.isCustom && entry.color === resolved.color;
        entry.btn.classList.toggle("is-selected", active);
        entry.btn.setAttribute("aria-checked", active ? "true" : "false");
      });

      const lightCustom = resolved.isCustom && helpers.isLightHexColor(resolved.color);
      customLabel.classList.toggle("is-selected", resolved.isCustom);
      customLabel.style.setProperty("--custom-color", resolved.color);
      customDot.style.background = resolved.isCustom ? resolved.color : "transparent";
      customDot.style.color = lightCustom ? "#0f172a" : "#ffffff";
      customDot.classList.toggle("is-light-color", lightCustom);
    }

    helpers.THEME_COLOR_PRESETS.forEach(function (preset, idx) {
      const btn = createEl("button", "epic-color-swatch");
      btn.type = "button";
      btn.dataset.color = preset.color;
      btn.title = preset.label;
      btn.setAttribute("role", "radio");
      btn.setAttribute("aria-label", preset.label);
      btn.style.setProperty("--swatch-color", preset.color);
      const checkIcon = createIcon("check");
      checkIcon.classList.add("epic-color-check");
      btn.appendChild(checkIcon);
      btn.addEventListener("click", function () {
        syncSelection(preset.color);
      });
      btn.addEventListener("keydown", function (ev) {
        if (ev.key !== "ArrowRight" && ev.key !== "ArrowDown" && ev.key !== "ArrowLeft" && ev.key !== "ArrowUp") {
          return;
        }
        ev.preventDefault();
        const step = ev.key === "ArrowRight" || ev.key === "ArrowDown" ? 1 : -1;
        const total = swatchButtons.length + 1;
        const nextIdx = (idx + step + total) % total;
        if (nextIdx === swatchButtons.length) {
          nativeInput.focus();
        } else {
          const nextEntry = swatchButtons[nextIdx];
          syncSelection(nextEntry.color);
          nextEntry.btn.focus();
        }
      });
      swatchButtons.push({ color: preset.color, btn: btn });
      palette.appendChild(btn);
    });

    nativeInput.addEventListener("keydown", function (ev) {
      if (ev.key === "ArrowLeft" || ev.key === "ArrowUp") {
        ev.preventDefault();
        const lastEntry = swatchButtons[swatchButtons.length - 1];
        if (lastEntry) {
          syncSelection(lastEntry.color);
          lastEntry.btn.focus();
        }
      } else if (ev.key === "ArrowRight" || ev.key === "ArrowDown") {
        ev.preventDefault();
        const firstEntry = swatchButtons[0];
        if (firstEntry) {
          syncSelection(firstEntry.color);
          firstEntry.btn.focus();
        }
      }
    });

    const divider = createEl("span", "epic-color-divider");
    divider.setAttribute("aria-hidden", "true");
    palette.append(divider, customLabel);

    nativeInput.addEventListener("input", function () {
      syncSelection(nativeInput.value);
    });
    nativeInput.addEventListener("change", function () {
      syncSelection(nativeInput.value);
    });

    syncSelection(currentColor);
    wrap.append(head, palette);
    return {
      node: wrap,
      getValue: function () {
        return currentColor;
      }
    };
  }

  /**
   * Open the lightweight centered utility modal for auxiliary CRUD forms.
   * @param {string} title
   * @param {Array<Object>} fields
   * @param {string} submitLabel
   * @param {Function} onSubmit
   */
  function openFormModal(title, fields, submitLabel, onSubmit) {
    const backdrop = document.getElementById("epic-modal-backdrop");
    const panel = document.getElementById("epic-modal-panel");
    const header = document.getElementById("epic-modal-header");
    const content = document.getElementById("epic-modal-content");
    const actions = document.getElementById("epic-modal-actions");
    const errBox = document.getElementById("epic-modal-error");
    if (!backdrop || !panel || !header || !content || !actions || !errBox) return;

    clearNode(header);
    clearNode(content);
    clearNode(actions);
    errBox.hidden = true;
    errBox.textContent = "";

    const h2 = createEl("h2", "", title);
    h2.id = "epic-modal-title";
    const closeBtn = createBtn("关闭", closeModal);
    header.append(h2, closeBtn);

    const form = createEl("form", "epic-form");
    const refs = {};
    fields.forEach(function (field) {
      if (field.type === "colorPicker") {
        const picker = buildThemeColorPickerField(field);
        refs[field.name] = { getValue: picker.getValue };
        form.appendChild(picker.node);
        return;
      }
      const label = createEl("label");
      label.appendChild(createEl("span", "", field.label));
      let input;
      if (field.options) {
        input = document.createElement("select");
        field.options.forEach(function (opt) {
          const o = createEl("option", "", opt.label);
          o.value = opt.value;
          input.appendChild(o);
        });
        if (field.value !== undefined) input.value = field.value;
      } else if (field.multiline) {
        input = document.createElement("textarea");
        input.rows = 4;
        input.value = field.value || "";
      } else if (field.checkbox) {
        input = document.createElement("input");
        input.type = "checkbox";
        input.checked = Boolean(field.value);
      } else {
        input = document.createElement("input");
        input.value = field.value || "";
      }
      if (field.required) input.required = true;
      if (field.max) input.maxLength = field.max;
      refs[field.name] = {
        getValue: function () {
          return field.checkbox ? input.checked : input.value;
        }
      };
      label.appendChild(input);
      form.appendChild(label);
    });
    content.appendChild(form);

    function submitHandler() {
      if (typeof form.reportValidity === "function" && !form.reportValidity()) return;
      errBox.hidden = true;
      const values = {};
      Object.keys(refs).forEach(function (key) {
        values[key] = refs[key].getValue();
      });
      submitBtn.disabled = true;
      Promise.resolve()
        .then(function () { return onSubmit(values); })
        .then(function (keepOpen) {
          if (keepOpen !== true) closeModal();
        })
        .catch(function (err) {
          submitBtn.disabled = false;
          errBox.hidden = false;
          errBox.textContent = err instanceof Error ? err.message : String(err);
        });
    }

    const submitBtn = createBtn(submitLabel, submitHandler, "btn-primary");
    actions.append(createBtn("取消", closeModal), submitBtn);
    form.addEventListener("submit", function (ev) {
      ev.preventDefault();
      submitHandler();
    });

    backdrop.hidden = false;
    panel.hidden = false;
  }

  function closeModal() {
    const backdrop = document.getElementById("epic-modal-backdrop");
    const panel = document.getElementById("epic-modal-panel");
    if (backdrop) backdrop.hidden = true;
    if (panel) panel.hidden = true;
  }

  function openThemeEditModal(theme) {
    openFormModal("编辑主题", [
      { name: "name", label: "主题名称", value: theme.name, required: true, max: 80 },
      { name: "summary", label: "一句话定位", value: theme.summary || "", multiline: true, max: 400 },
      { name: "color", label: "主题色标", type: "colorPicker", value: theme.color || "#0f9d76" }
    ], "保存主题", function (values) {
      return runCatalogCommand("update-theme", Object.assign({}, values, {
        theme_id: theme.theme_id,
        expected_version: theme.version
      }));
    });
  }

  function openEpicEditModal(epic) {
    openFormModal("编辑史诗", [
      { name: "title", label: "史诗名称", value: epic.title, required: true, max: 100 },
      { name: "goal", label: "目标与演进范围", value: epic.goal || "", multiline: true, max: 1000 },
      { name: "summary", label: "史诗总结（自动凝练，支持人工微调）", value: epic.summary || "", multiline: true, max: 1200 }
    ], "保存修改", function (values) {
      return runCatalogCommand("update-epic", Object.assign({}, values, {
        epic_id: epic.epic_id,
        expected_version: epic.version
      })).then(function () {
        renderStageHeader();
      });
    });
  }

  function openMoveEpicModal(epic) {
    if (!state.board) return;
    openFormModal("移动到其他主题", [
      {
        name: "target_theme_id",
        label: "目标主题",
        value: epic.theme_id,
        options: state.board.themes.map(function (t) { return { label: t.name, value: t.theme_id }; })
      }
    ], "确认移动", function (values) {
      return runCatalogCommand("move-epic", Object.assign({}, values, {
        epic_id: epic.epic_id,
        expected_version: epic.version
      }));
    });
  }

  function openMergeEpicModal(epic) {
    fetchFullDirectory()
      .then(function (dir) {
        const candidates = sortEpics(dir.epics).filter(function (e) {
          return e.epic_id !== epic.epic_id && e.status !== "archived";
        });
        if (candidates.length === 0) {
          showBannerError("没有可合并到的其他活跃史诗。");
          return;
        }
        openFormModal("合并到另一条史诗", [
          {
            name: "target_id",
            label: "选择保留的目标史诗",
            options: candidates.map(function (e) { return { label: e.title, value: e.epic_id }; })
          }
        ], "先看影响范围", function (values) {
          return apiRequest("/api/preview-epic-merge", {
            source_id: epic.epic_id,
            target_id: values.target_id
          }).then(function (preview) {
            const msg = "将合并 " + preview.tasks + " 项任务、" + preview.sessions +
              " 个会话、" + preview.resources + " 份资料" +
              (preview.cross_theme ? "，并改到目标主题" : "");
            openFormModal(msg, [], "确认合并", function () {
              state.selectedEpicId = values.target_id;
              resetTimelineFeed();
              return runCatalogCommand("merge-epics", preview);
            });
            return true;
          });
        });
      })
      .catch(showBannerError);
  }

  function handleEpicArchiveOrReopen(epic) {
    if (epic.status === "archived") {
      runCatalogCommand("reopen-epic", {
        epic_id: epic.epic_id,
        expected_version: epic.version
      }).catch(showBannerError);
      return;
    }
    openFormModal("归档这条史诗", [
      {
        name: "cascade_ended_tasks",
        label: "顺带归档已结束任务及对应对话记录",
        checkbox: true,
        value: false
      }
    ], "下一步", function (values) {
      const baseArgs = {
        epic_id: epic.epic_id,
        expected_version: epic.version,
        cascade_ended_tasks: values.cascade_ended_tasks,
        cascade_standalone_sessions: values.cascade_ended_tasks
      };
      if (!values.cascade_ended_tasks) {
        return runCatalogCommand("archive-epic", baseArgs);
      }
      return apiRequest("/api/preview-epic-archive", { epic_id: epic.epic_id })
        .then(function (preview) {
          openFormModal(
            "将同时归档 " + preview.sessions.length + " 段任务对话记录；主对话窗口会继续保留",
            [],
            "确认归档",
            function () {
              return runCatalogCommand("archive-epic", Object.assign({}, baseArgs, {
                preview_hash: preview.preview_hash
              }));
            }
          );
          return true;
        });
    });
  }

  /**
   * Open the background archive sync diagnostic modal (accessible only from 本地联调).
   */
  function openSyncStatusModal() {
    const backdrop = document.getElementById("epic-modal-backdrop");
    const panel = document.getElementById("epic-modal-panel");
    const header = document.getElementById("epic-modal-header");
    const content = document.getElementById("epic-modal-content");
    const actions = document.getElementById("epic-modal-actions");
    const errBox = document.getElementById("epic-modal-error");
    if (!backdrop || !panel || !header || !content || !actions || !errBox) return;

    clearNode(header);
    clearNode(content);
    clearNode(actions);
    errBox.hidden = true;
    errBox.textContent = "";

    const h2 = createEl("h2", "", "客户端对话同步诊断");
    h2.id = "epic-modal-title";
    header.append(h2, createBtn("关闭", closeModal));
    content.appendChild(createEl("p", "epic-empty", "正在读取各客户端对话同步状态…"));
    actions.appendChild(createBtn("关闭", closeModal));
    backdrop.hidden = false;
    panel.hidden = false;

    apiRequest("/api/archive-sync-status")
      .then(function (status) {
        if (panel.hidden) return;
        state.syncStatus = status;
        clearNode(content);

        const engines = Array.isArray(status.engines)
          ? status.engines
          : Object.keys(status.engines || {}).map(function (k) {
              return Object.assign({ engine: k }, status.engines[k]);
            });
        engines.forEach(function (eng) {
          const card = createEl("div", "epic-sync-card");
          const supported = eng.supported !== false;
          const badgeText = !supported
            ? "暂不支持自动同步"
            : eng.ready
            ? "同步已启用"
            : statusLabel(eng.status || "待验证");
          card.appendChild(createEl("strong", "", engineLabel(eng.engine) + "：" + badgeText));
          card.appendChild(createEl("span", "", eng.detail || eng.last_note || "等待探测验证"));
          const row = createEl("div", "epic-inline-row");
          if (supported) {
            row.appendChild(createBtn("探测验证", function (ev) {
              const actionBtn = ev.currentTarget;
              actionBtn.disabled = true;
              apiRequest("/api/verify-archive-adapter", { engine: eng.engine })
                .then(function () { openSyncStatusModal(); })
                .catch(function (err) {
                  actionBtn.disabled = false;
                  errBox.hidden = false;
                  errBox.textContent = err instanceof Error ? err.message : String(err);
                });
            }, "btn-primary btn-sm"));
            if (eng.ready) {
              row.appendChild(createBtn("暂停同步", function (ev) {
                const actionBtn = ev.currentTarget;
                actionBtn.disabled = true;
                apiRequest("/api/disable-archive-adapter", { engine: eng.engine })
                  .then(function () { openSyncStatusModal(); })
                  .catch(function (err) {
                    actionBtn.disabled = false;
                    errBox.hidden = false;
                    errBox.textContent = err instanceof Error ? err.message : String(err);
                  });
              }));
            }
          } else {
            row.appendChild(createEl("span", "epic-pane-meta", "仅展示运行状态，无需探测验证"));
          }
          card.appendChild(row);
          content.appendChild(card);
        });
      })
      .catch(function (err) {
        if (panel.hidden) return;
        clearNode(content);
        errBox.hidden = false;
        errBox.textContent = err instanceof Error ? err.message : String(err);
      });
  }

  /**
   * Open the Space Governance quick modal from the epic toolbar.
   */
  function openMaintenanceModal() {
    const backdrop = document.getElementById("epic-modal-backdrop");
    const panel = document.getElementById("epic-modal-panel");
    const header = document.getElementById("epic-modal-header");
    const content = document.getElementById("epic-modal-content");
    const actions = document.getElementById("epic-modal-actions");
    const errBox = document.getElementById("epic-modal-error");
    if (!backdrop || !panel || !header || !content || !actions || !errBox) return;

    clearNode(header);
    clearNode(content);
    clearNode(actions);
    errBox.hidden = true;
    errBox.textContent = "";

    const h2 = createEl("h2", "", "空间瘦身与清理");
    h2.id = "epic-modal-title";
    header.append(h2, createBtn("关闭", closeModal));
    content.appendChild(createEl("p", "epic-empty", "正在统计任务目录与旧备份占用…"));
    actions.appendChild(createBtn("关闭", closeModal));
    backdrop.hidden = false;
    panel.hidden = false;

    function paintStatus(data) {
      errBox.hidden = true;
      errBox.textContent = "";
      clearNode(content);
      clearNode(actions);
      const usage = data.disk_usage || {};
      const stats = data.stats || {};
      const grid = createEl("div", "epic-maint-grid");
      [
        { label: "任务目录总占用", value: formatBytes(usage.tasks_root_bytes || 0) },
        { label: "旧备份占用", value: formatBytes(usage.backups_bytes || 0) },
        { label: "当前可安全释放", value: formatBytes(usage.reclaimable_bytes_est || 0) },
        { label: "累计已释放空间", value: formatBytes(stats.total_freed_bytes || 0) }
      ].forEach(function (entry) {
        const box = createEl("div", "epic-maint-stat");
        box.appendChild(createEl("span", "", entry.label));
        box.appendChild(createEl("strong", "", entry.value));
        grid.appendChild(box);
      });
      content.appendChild(grid);

      const summaryNote = stats.last_summary
        ? "最近清理：" + stats.last_summary + (stats.last_run_at ? "（" + formatTime(stats.last_run_at) + "）" : "")
        : "仅清理已合入代码的已结束任务缓存并保留最近 2 份旧备份；进行中的任务与文档截图永久保留。";
      content.appendChild(createEl("p", "epic-tl-summary", summaryNote));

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

      const logs = Array.isArray(data.recent_logs) ? data.recent_logs.slice(0, 6) : [];
      if (logs.length > 0) {
        const logHead = createEl("strong", "", "最近清理记录");
        content.appendChild(logHead);
        logs.forEach(function (entry) {
          const row = createEl("div", "epic-maint-log");
          const top = createEl("div", "epic-doc-card-head");
          const actionText = actionLabels[entry.action_kind] || entry.action_kind || "空间清理";
          const statusText = statusLabels[entry.status] || entry.status || "";
          top.appendChild(createEl("strong", "", statusText ? actionText + " · " + statusText : actionText));
          top.appendChild(createEl(
            "span",
            "epic-tl-time",
            (entry.freed_bytes > 0 ? "释放 " + formatBytes(entry.freed_bytes) + " · " : "") + formatTime(entry.created_at)
          ));
          row.append(top, createEl("span", "", entry.detail || ""));
          content.appendChild(row);
        });
      }

      const settingsBtn = createBtn("清理设置", function () {
        closeModal();
        document.dispatchEvent(new CustomEvent("haro:switch-tab", {
          detail: { tab: "bots", scrollToId: "maintenance-settings-card" }
        }));
      });
      const pruneBtn = createBtn("立即安全瘦身", function () {
        errBox.hidden = true;
        errBox.textContent = "";
        pruneBtn.disabled = true;
        pruneBtn.textContent = "正在安全瘦身…";
        apiRequest("/api/maintenance/prune", { dry_run: false })
          .then(function () {
            document.dispatchEvent(new CustomEvent("haro:maintenance-updated"));
            return apiRequest("/api/maintenance/status");
          })
          .then(function (fresh) {
            paintStatus(fresh);
          })
          .catch(function (err) {
            pruneBtn.disabled = false;
            pruneBtn.textContent = "立即安全瘦身";
            errBox.hidden = false;
            errBox.textContent = err instanceof Error ? err.message : String(err);
          });
      }, "btn-primary");
      actions.append(settingsBtn, createBtn("关闭", closeModal), pruneBtn);
    }

    apiRequest("/api/maintenance/status")
      .then(paintStatus)
      .catch(function (err) {
        clearNode(content);
        errBox.hidden = false;
        errBox.textContent = err instanceof Error ? err.message : String(err);
      });
  }

  /**
   * Close the overflow management dropdown menu cleanly.
   */
  function closeMoreMenu() {
    const moreBtn = document.getElementById("epic-more-button");
    const moreMenu = document.getElementById("epic-more-menu");
    if (moreMenu) moreMenu.hidden = true;
    if (moreBtn) moreBtn.setAttribute("aria-expanded", "false");
  }

  /**
   * Toggle between "按史诗看" 3-column workbench and "按状态看" 4-column board.
   * @param {"epics"|"status"} view
   */
  function setView(view) {
    state.view = view;
    closeMoreMenu();
    const epicView = document.getElementById("epic-view");
    const statusView = document.querySelector("#tab-tasks .kanban-panel");
    const topToolbar = document.getElementById("epic-top-toolbar");
    const epicBtn = document.getElementById("epic-view-button");
    const statusBtn = document.getElementById("status-view-button");

    if (epicView) epicView.hidden = view !== "epics";
    if (statusView) statusView.hidden = view !== "status";
    if (topToolbar) topToolbar.hidden = view !== "epics";
    if (epicBtn) epicBtn.setAttribute("aria-pressed", String(view === "epics"));
    if (statusBtn) statusBtn.setAttribute("aria-pressed", String(view === "status"));
  }

  /**
   * Check whether the Tasks/Epics workspace is currently visible in the foreground.
   * Why: Skip unnecessary DOM work while the tab is inactive or desktop window is minimized.
   * @return {boolean}
   */
  function isEpicsWorkbenchActive() {
    if (document.hidden) return false;
    const tasksTab = document.getElementById("tab-tasks");
    return Boolean(tasksTab && tasksTab.classList.contains("active"));
  }

  /**
   * Queue a debounced catalog refresh, preserving upgrades from timeline to full board
   * and deferring DOM work when the Tasks workbench is hidden.
   * @param {"board"|"timeline"} kind
   * @param {Object=} payload
   */
  function scheduleLiveRefresh(kind, payload) {
    if (!auth.token) return;
    if (!isEpicsWorkbenchActive()) {
      if (state.pendingCatalogRefresh !== "board") {
        state.pendingCatalogRefresh = kind;
      }
      return;
    }
    if (state.pendingLiveKind !== "board") {
      state.pendingLiveKind = kind;
    }
    if (state.eventTimer) window.clearTimeout(state.eventTimer);
    state.eventTimer = window.setTimeout(function () {
      const resolvedKind = state.pendingLiveKind || kind;
      state.pendingLiveKind = "";
      runCatalogRefresh(resolvedKind, resolvedKind === "board" ? null : payload);
    }, 280);
  }

  /**
   * Apply a targeted or full board refresh once visible again.
   * @param {"board"|"timeline"} kind
   * @param {Object=} payload
   */
  function runCatalogRefresh(kind, payload) {
    if (kind === "timeline" && state.board && state.selectedEpicId) {
      const seq = state.boardSeq;
      const dirSeq = state.boardDirSeq;
      const pagesWanted = 1 + Math.max(0, state.boardExtraPages || 0);
      fetchDirectoryDepth(pagesWanted).then(function (dir) {
        if (seq !== state.boardSeq) return;
        const currentPagesWanted = 1 + Math.max(0, state.boardExtraPages || 0);
        if (state.boardLoadingMore) {
          state.pendingRefreshAfterLoadMore = true;
        } else if (dirSeq !== state.boardDirSeq || pagesWanted < currentPagesWanted) {
          scheduleLiveRefresh("timeline", payload);
        } else if (state.board) {
          state.board.themes = dir.themes;
          state.board.epics = dir.epics.slice();
          state.boardNextCursor = dir.nextCursor;
          state.boardExtraPages = Math.max(0, (dir.pagesLoaded || 1) - 1);
          syncSelectOptions(state.board);
          syncStatusEpicSelect();
          renderOverview(state.board);
          renderTree(state.board);
          renderStageHeader();
        }
        const taskInCurrentTimeline = payload && payload.task_id && state.timelineItems.some(function (n) {
          return n.kind === "task" && n.id === payload.task_id;
        });
        const epicMatches = payload && payload.epic_id && payload.epic_id === state.selectedEpicId;
        if (!payload || !payload.task_id || taskInCurrentTimeline || epicMatches || payload.epic_id === undefined) {
          loadTimeline(true);
          if (state.selectedNode && payload && payload.task_id && state.selectedNode.id === payload.task_id) {
            loadNodeDetail(state.selectedNode);
          }
        }
      }).catch(showBannerError);
      return;
    }
    loadBoard(true);
  }

  function flushPendingCatalogRefresh() {
    const pending = state.pendingCatalogRefresh;
    if (!pending || !auth.token || !isEpicsWorkbenchActive()) return;
    state.pendingCatalogRefresh = "";
    runCatalogRefresh(pending, null);
  }

  function wireEvents() {
    const viewEpicBtn = document.getElementById("epic-view-button");
    const viewStatusBtn = document.getElementById("status-view-button");
    if (viewEpicBtn) viewEpicBtn.addEventListener("click", function () { setView("epics"); });
    if (viewStatusBtn) viewStatusBtn.addEventListener("click", function () { setView("status"); });

    const themeSelect = document.getElementById("epic-theme-filter");
    if (themeSelect) {
      themeSelect.addEventListener("change", function () {
        state.selectedThemeId = themeSelect.value;
        state.boardExtraPages = 0;
        if (state.selectedThemeId) {
          state.expandedThemes[state.selectedThemeId] = true;
        }
        loadBoard(true);
      });
    }

    const searchInput = document.getElementById("epic-search");
    if (searchInput) {
      searchInput.addEventListener("input", function () {
        state.searchQuery = searchInput.value;
        state.boardExtraPages = 0;
        if (state.debounceTimer) window.clearTimeout(state.debounceTimer);
        state.debounceTimer = window.setTimeout(function () {
          loadBoard(true);
        }, 200);
      });
    }

    const showArchToggle = document.getElementById("epic-show-archived-epics");
    if (showArchToggle) {
      const toggleItem = showArchToggle.closest(".epic-more-toggle");
      if (toggleItem) toggleItem.setAttribute("aria-checked", String(showArchToggle.checked));
      showArchToggle.addEventListener("change", function () {
        state.showArchivedEpics = showArchToggle.checked;
        state.boardExtraPages = 0;
        if (toggleItem) toggleItem.setAttribute("aria-checked", String(showArchToggle.checked));
        loadBoard(true);
      });
    }

    const moreBtn = document.getElementById("epic-more-button");
    const moreMenu = document.getElementById("epic-more-menu");
    if (moreBtn && moreMenu) {
      moreBtn.addEventListener("click", function (ev) {
        ev.stopPropagation();
        const nextOpen = Boolean(moreMenu.hidden);
        moreMenu.hidden = !nextOpen;
        moreBtn.setAttribute("aria-expanded", String(nextOpen));
      });
      moreMenu.addEventListener("click", function (ev) {
        ev.stopPropagation();
      });
      document.addEventListener("click", closeMoreMenu);
    }

    const moreTimelineBtn = document.getElementById("epic-timeline-more");
    if (moreTimelineBtn) {
      moreTimelineBtn.addEventListener("click", function () {
        loadTimeline(false);
      });
    }

    const retryBtn = document.getElementById("epic-retry-button");
    if (retryBtn) {
      retryBtn.addEventListener("click", function () {
        loadBoard(true);
        document.dispatchEvent(new CustomEvent("haro:refresh-state"));
      });
    }

    const newEpicBtn = document.getElementById("new-epic-button");
    if (newEpicBtn) {
      newEpicBtn.addEventListener("click", function () {
        if (!state.board) return;
        closeMoreMenu();
        openFormModal("新建史诗", [
          {
            name: "theme_id",
            label: "所属主题",
            value: state.selectedThemeId || (state.board.themes[0] ? state.board.themes[0].theme_id : ""),
            options: state.board.themes.map(function (t) { return { label: t.name, value: t.theme_id }; })
          },
          { name: "title", label: "史诗名称（如：界面视觉与看板演进）", required: true, max: 100 },
          { name: "goal", label: "目标与范围", required: true, multiline: true, max: 1000 }
        ], "创建史诗", function (values) {
          return runCatalogCommand("create-epic", values).then(function (res) {
            if (res && res.epic_id) {
              state.selectedEpicId = res.epic_id;
              resetTimelineFeed();
              return loadBoard(true);
            }
          });
        });
      });
    }

    const newThemeBtn = document.getElementById("new-theme-button");
    if (newThemeBtn) {
      newThemeBtn.addEventListener("click", function () {
        closeMoreMenu();
        openFormModal("新建主题", [
          { name: "name", label: "主题名称", required: true, max: 80 },
          { name: "summary", label: "一句话定位", max: 400 },
          { name: "color", label: "主题色标", type: "colorPicker", value: "#0f9d76" }
        ], "新建主题", function (values) {
          return runCatalogCommand("create-theme", values);
        });
      });
    }

    const syncBtn = document.getElementById("epic-sync-status-button");
    if (syncBtn) syncBtn.addEventListener("click", openSyncStatusModal);

    const maintBtn = document.getElementById("epic-maintenance-button");
    if (maintBtn) {
      maintBtn.addEventListener("click", function () {
        closeMoreMenu();
        openMaintenanceModal();
      });
    }

    window.addEventListener("beforeunload", revokeActiveObjectUrls);

    const backdrop = document.getElementById("epic-modal-backdrop");
    if (backdrop) backdrop.addEventListener("click", closeModal);

    document.addEventListener("keydown", function (ev) {
      if (ev.key === "Escape") {
        const menuWasOpen = moreMenu && !moreMenu.hidden;
        const focusInMenu = menuWasOpen && moreMenu.contains(document.activeElement);
        closeMoreMenu();
        if (focusInMenu && moreBtn) moreBtn.focus();
        closeModal();
      }
    });

    document.addEventListener("haro:catalog-ready", function (ev) {
      auth.base = ev.detail && ev.detail.base ? ev.detail.base : "";
      auth.token = ev.detail && ev.detail.token ? ev.detail.token : "";
      setView("epics");
      loadBoard(false);
    });

    document.addEventListener("visibilitychange", flushPendingCatalogRefresh);
    document.addEventListener("haro:tab-activated", function (ev) {
      if (ev.detail && ev.detail.tab === "tasks") {
        flushPendingCatalogRefresh();
        syncAllTreeGliders();
      }
    });

    window.addEventListener("haro:task-resumed", function (ev) {
      if (!auth.token) return;
      const taskId = ev.detail && ev.detail.taskId ? ev.detail.taskId : "";
      if (taskId) {
        state.resumeFeedbackByTask[taskId] = "正在沿用原会话继续执行…";
      }
      scheduleLiveRefresh("board", { task_id: taskId });
    });

    document.addEventListener("haro:catalog-event", function (ev) {
      if (!auth.token) return;
      const raw = ev.detail;
      const type = typeof raw === "string" ? raw : (raw && raw.type ? raw.type : "");
      const payload = raw && typeof raw === "object" ? (raw.payload || null) : null;
      const fullBoardEvents = {
        reconnected: true,
        sync_resync: true,
        task_assignment_updated: true,
        epic_updated: true,
        theme_updated: true,
        catalog_updated: true
      };
      const timelineEvents = {
        task_created: true,
        task_updated: true,
        task_completed: true,
        archive_adapter_status_updated: true,
        engine_session_archive_updated: true
      };
      const kind = fullBoardEvents[type] ? "board" : (timelineEvents[type] ? "timeline" : "");
      if (!kind) return;
      scheduleLiveRefresh(kind, payload);
    });
  }

  wireEvents();
})();
