import { findMatches } from "./search.js";
import {
  initSearchPanel,
  enterSearchMode,
  exitSearchMode,
  isSearchModeOpen,
} from "./folder_search.js";
import {
  exportFilename,
  baseName,
  documentNeedsKatex,
  inlineFontUrls,
  forceLightCss,
  buildHtmlDocument,
  isPathInsideDir,
} from "./export.js";
import {
  releaseUrlFor,
  bannerMessage,
  progressText,
  extractChangelog,
} from "./update.js";
import {
  THEME_KEY,
  isValidTheme,
  resolveTheme,
  nextTheme,
  themeButtonFace,
} from "./theme.js";
import { anyDirty, themeFromStorageEvent } from "./windowscope.js";
import { serialize, latestOnly, coalesce } from "./serialize.js";
import {
  MARKDOWN_EXT,
  viewKind,
  isEditable,
  hasSplitPreview,
  hasRawToggle,
  isAnnotatable,
  isRetainable,
  isExportable,
  rendersFromDisk,
  bustsCacheOnChange,
  isHtmlPath,
} from "./filetype.js";
import { modeForPath } from "./editor-modes.js";
import { modelFormat, keepCamera } from "./model.js";
import { classifyFileChange, isDirty } from "./editor.js";
import { validateName, treeAncestors } from "./treeops.js";
import { buildDirStatuses, rowStatus } from "./gitstatus.js";
import { RenderCache } from "./rendercache.js";
import {
  DomCache,
  canRetain,
  entryUsable,
  revalidationApplies,
} from "./domcache.js";
import { formatReview, reanchorReviews, quoteBlock } from "./review.js";
import {
  reviewButtonLabel,
  mcpHintText,
  reviewBusy,
  viewerState,
} from "./mcp.js";
import { shouldNudge } from "./integration.js";
import {
  settingsToCss,
  marginMm,
  paperMm,
  defaultSettings,
  mergeSettings,
  tableFitCss,
} from "./pdf-presets.js";

// mdviewer frontend
// Uses Tauri v2 IPC; window.__TAURI__ is injected because tauri.conf.json sets withGlobalTauri.

const { invoke, convertFileSrc } = window.__TAURI__.core;
// render_file / render_preview run on a backend thread pool, so two in flight
// could finish out of order and paint a superseded document last. Queueing
// them keeps replies in request order, as when they ran on the main thread.
const invokeRender = serialize((cmd, args) => invoke(cmd, args));
const { emitTo } = window.__TAURI__.event;
// Window-scoped: the global event.listen() defaults to target Any and would
// also receive events the backend emit_to's at OTHER windows.
const currentWindow = window.__TAURI__.webviewWindow.getCurrentWebviewWindow();
const listen = (event, handler) => currentWindow.listen(event, handler);
const dialogApi = window.__TAURI__.dialog;

let IS_MAC = false;

async function detectPlatform() {
  try {
    const os = await invoke("platform");
    IS_MAC = os === "macos";
  } catch (e) {
    // Fallback to the navigator heuristic if the command is ever unavailable
    // (e.g., during HMR with a stale frontend). Don't fail init over this.
    IS_MAC = navigator.platform.toLowerCase().includes("mac");
  }
}

const DOUBLE_CLICK_MS = 280;

const tree = document.getElementById("tree");
const treeTitle = document.getElementById("tree-title");
const preview = document.getElementById("preview");
const previewEmpty = document.getElementById("preview-empty");
const previewScroll = document.getElementById("preview-scroll");
const tabBar = document.getElementById("tab-bar");
const tabsEl = document.getElementById("tabs");
const rawBtn = document.getElementById("toggle-raw");
const themeBtn = document.getElementById("toggle-theme");
const splitter = document.getElementById("splitter");
const editBtn = document.getElementById("toggle-edit");
const reviewBtn = document.getElementById("toggle-review");
const browserBtn = document.getElementById("open-browser");
const saveBtn = document.getElementById("save-file");
const editorPane = document.getElementById("editor-pane");
const editorSplitter = document.getElementById("editor-splitter");
const paneBody = document.getElementById("pane-body");

let cm = null; // the single CodeMirror instance (created lazily, reused)
let previewDebounce = null;
const EDITOR_PREVIEW_DEBOUNCE_MS = 150;

let treeRoot = null;
// path → reload counter; bumped on file-changed so the asset: URL cache-busts.
const assetVersions = new Map();
let currentTheme = resolveTheme(localStorage.getItem(THEME_KEY), colorScheme());
// Set as early as the CSP allows (no inline <head> script) to minimize the
// first-paint flash before the rest of the module runs.
document.documentElement.dataset.theme = currentTheme;
const childCache = new Map();

// Rendered HTML per (file, theme, raw), so revisiting a tab skips the render
// pass when the file on disk is unchanged. Bounded by total HTML length in
// characters (UTF-16 code units — see rendercache.js; ~2x that in bytes
// resident); the backend's stamp is what decides freshness, so a file edited by
// another app while its tab sat in the background still re-renders.
const RENDER_CACHE_CHARS = 32 * 1024 * 1024;
const renderCache = new RenderCache(RENDER_CACHE_CHARS);

// Retained rendered DOM for the hottest tabs, so a revisit reattaches nodes
// that are already painted, highlighted and diagrammed instead of repainting.
const DOM_CACHE_ENTRIES = 8;
const domCache = new DomCache(DOM_CACHE_ENTRIES);
// What #preview currently shows, including the file stamp it was rendered
// from. Gates retention: only a disk render of the active tab in its current
// raw mode and theme may be kept.
let liveRender = null;
let validateSeq = 0;
// Bumped by every paint. postRender yields, so two paints of the SAME tab can
// overlap; only the newest may claim the finished document.
let paintSeq = 0;

// The shared 3D viewer (ui/model-viewer.js), created on the first model open so
// three.js is never loaded for people who don't open one. modelShownPath is the
// model its canvas last showed in #preview; every other paint clears it, which
// is what tells a live reload (keep the camera) from a fresh open.
let modelViewer = null;
let modelLoadSeq = 0;
let modelShownPath = null;

/* ---- Git decoration state ---- */

// Plain object map: absolute path → 2-char porcelain code. Empty when the
// current folder isn't inside a git working tree.
let gitEntries = Object.create(null);
// Aggregated badge code per ancestor directory, rebuilt whenever gitEntries
// is. Precomputed so decorating a row is a map lookup rather than a scan of
// every entry.
let gitDirStatus = new Map();
let gitRepoRoot = null;
let gitRefreshTimer = null;
const GIT_REFRESH_DEBOUNCE_MS = 200;

// Tabs model
const tabs = []; // [{ path, sticky, raw, editing, dirty, savedContent, reviewMode, reviews, generalNote, orphanedReviews, mcpRequestId, mcpInstructions }]
let activeIdx = -1;
let restoring = true; // suppress session persistence until init() finishes restoring

function activeTab() {
  return activeIdx >= 0 && activeIdx < tabs.length ? tabs[activeIdx] : null;
}

function findTab(path) {
  return tabs.findIndex((t) => t.path === path);
}

function colorScheme() {
  return window.matchMedia("(prefers-color-scheme: dark)").matches
    ? "dark"
    : "light";
}

function mermaidTheme(theme) {
  return theme === "dark" ? "dark" : "default";
}

function initMermaid() {
  if (!window.mermaid) return;
  window.mermaid.initialize({
    startOnLoad: false,
    securityLevel: "strict",
    theme: mermaidTheme(currentTheme),
  });
}

function mermaidSource(el) {
  return (el.textContent || "").trim();
}

/** Insert via a parsed node rather than a raw HTML string so nothing in the
 *  SVG can execute even if it slipped past mermaid's strict sanitization. */
function setSvg(el, svg) {
  const node = new DOMParser().parseFromString(svg, "text/html").body
    .firstElementChild;
  if (!node) throw new Error("mermaid produced no SVG element");
  el.replaceChildren(node);
}

let mermaidIdSeq = 0;

async function renderMermaid({ force = false } = {}) {
  if (!window.mermaid) return;
  for (const el of preview.querySelectorAll("pre.mermaid")) {
    // Already-rendered/errored blocks that morphdom preserved keep their
    // state; only (re)render fresh, changed, or force-reset ones.
    if (!force && el.dataset.mvState) continue;
    const src = mermaidSource(el);
    const id = "mmd-" + mermaidIdSeq++;
    try {
      const { svg } = await window.mermaid.render(id, src);
      setSvg(el, svg);
      el.dataset.mvState = "ok";
      el.dataset.mermaidSrc = src;
    } catch (e) {
      const orphan =
        document.getElementById("d" + id) || document.getElementById(id);
      if (orphan) orphan.remove();
      el.replaceChildren(buildMermaidError(src, e));
      el.dataset.mvState = "err";
      el.dataset.mermaidSrc = src;
    }
  }
}

function buildMermaidError(src, err) {
  const wrap = document.createElement("div");
  wrap.className = "mermaid-error";
  const msg = document.createElement("div");
  msg.className = "mermaid-error-msg";
  msg.textContent =
    "Mermaid diagram error: " + (err && err.message ? err.message : String(err));
  const pre = document.createElement("pre");
  pre.className = "mermaid-error-src";
  const code = document.createElement("code");
  code.textContent = src;
  pre.appendChild(code);
  wrap.appendChild(msg);
  wrap.appendChild(pre);
  return wrap;
}

function basename(path) {
  const i = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  return i === -1 ? path : path.slice(i + 1);
}

function parentDir(path) {
  const i = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  if (i < 0) return path;
  if (i === 0) return path.slice(0, 1); // "/foo" → "/"
  return path.slice(0, i);
}

function cssEscape(s) {
  return s.replace(/(["\\])/g, "\\$1");
}

/** Returns a click handler that distinguishes single from double clicks. */
function singleOrDouble(onSingle, onDouble, delay = DOUBLE_CLICK_MS) {
  let timer = null;
  return () => {
    if (timer != null) {
      clearTimeout(timer);
      timer = null;
      onDouble();
      return;
    }
    timer = setTimeout(() => {
      timer = null;
      onSingle();
    }, delay);
  };
}

async function init() {
  await detectPlatform();
  initMermaid();
  initSearchPanel({
    invoke,
    openResult: (path, line) => openTabAtLine(path, line),
  });
  const initial = await invoke("get_initial_state");

  // Register listeners before the readiness handshake so a file opened the
  // instant the app becomes ready isn't missed.
  await listen("file-changed", async (ev) => {
    renderCache.deleteByPath(ev.payload);
    domCache.delete(ev.payload);
    const tab = activeTab();
    if (tab && ev.payload === tab.path) {
      if (tab.editing) {
        await onEditingFileChanged(tab);
      } else {
        if (bustsCacheOnChange(viewKind(tab.path))) {
          assetVersions.set(tab.path, (assetVersions.get(tab.path) || 0) + 1);
        }
        await renderActive({ scrollLock: true });
      }
    }
    scheduleGitRefresh();
  });

  await listen("tree-changed", async () => {
    await refreshTree();
    scheduleGitRefresh();
  });

  await listen("open-file", async (ev) => {
    await openSticky(ev.payload);
  });

  await listen("open-folder", async (ev) => {
    await openExternalFolder(ev.payload);
  });

  await listen("edit-action", async (ev) => {
    await runEditAction(ev.payload);
  });

  await listen("export", async (ev) => {
    await onExport(ev.payload);
  });

  await listen("menu-check-updates", async () => {
    await checkForUpdates({ silent: false });
  });

  // The Settings window changed the update channel: clear any banner left from
  // the old channel and re-check on the new one immediately (no relaunch).
  await listen("channel-changed", async () => {
    if (updateInProgress) return;
    updateBanner.hidden = true;
    await checkForUpdates({ silent: true });
  });

  await listen("menu-install-cli", async () => {
    if (!IS_MAC) return;
    await installCli();
  });

  integrationNudgeSetup.addEventListener("click", () => {
    invoke("show_integration_window").catch((e) => console.error(e));
  });
  integrationNudgeDismiss.addEventListener("click", () => {
    try {
      localStorage.setItem(INTEGRATION_NUDGE_KEY, "1");
    } catch (_) {}
    integrationNudge.hidden = true;
  });

  await listen("integration-changed", () => {
    maybeShowIntegrationNudge();
  });

  await listen("mcp-open-document", async (ev) => {
    const { requestId, path, line } = ev.payload;
    try {
      if (line != null) await openTabAtLine(path, line);
      else await openSticky(path);
      await invoke("mcp_respond", { requestId, text: `Opened ${path}`, isError: false });
    } catch (e) {
      await invoke("mcp_respond", { requestId, text: String(e), isError: true }).catch(() => {});
    }
  });

  await listen("mcp-request-review", async (ev) => {
    const { requestId, path, instructions } = ev.payload;
    if (reviewBusy(tabs)) {
      await invoke("mcp_respond", {
        requestId,
        text: "a review is already in progress",
        isError: true,
      }).catch(() => {});
      return;
    }
    try {
      await openSticky(path);
    } catch (e) {
      await invoke("mcp_respond", { requestId, text: String(e), isError: true }).catch(() => {});
      return;
    }
    // Resolve by path — the user may have clicked another tab during the await.
    const idx = findTab(path);
    if (idx === -1) {
      await invoke("mcp_respond", { requestId, text: "could not open the document", isError: true }).catch(() => {});
      return;
    }
    const t = tabs[idx];
    // Second busy-check after the await: two near-simultaneous requests can
    // both pass the pre-await guard; decline the loser so no Claude session hangs.
    if (t.reviewMode || t.mcpRequestId != null || reviewBusy(tabs)) {
      await invoke("mcp_respond", {
        requestId,
        text: "a review is already in progress",
        isError: true,
      }).catch(() => {});
      return;
    }
    // Ensure rendered view — a review is a rendered-view activity.
    t.raw = false;
    t.reviewMode = true;
    t.mcpRequestId = requestId;
    t.mcpInstructions = instructions || "";
    renderTabBar();
    // Review chrome is painted by renderReviewMarkers, a postRender hook — and
    // the reattach path skips postRender. A background tab's retained nodes
    // would come back without the gutters and Decline button its state now
    // says it has, so drop them and let the return repaint.
    if (t === activeTab()) await renderActive({ scrollLock: false });
    else domCache.delete(t.path);
  });

  await listen("mcp-get-state", async (ev) => {
    const { requestId } = ev.payload;
    await invoke("mcp_respond", {
      requestId,
      text: JSON.stringify(viewerState(tabs, activeIdx)),
      isError: false,
    }).catch(() => {});
  });

  await listen("mcp-generate-pdf", async (ev) => {
    // `output` is the GUI-validated destination (inside the workspace, .pdf).
    const { requestId, path, output } = ev.payload;
    if (exportInProgress || reviewBusy(tabs)) {
      await invoke("mcp_respond", {
        requestId,
        text: "an export or review is already in progress",
        isError: true,
      }).catch(() => {});
      return;
    }
    try {
      await openSticky(path);
    } catch (e) {
      await invoke("mcp_respond", { requestId, text: String(e), isError: true }).catch(() => {});
      return;
    }
    // Export operates on the active tab; resolve by path and re-activate in
    // case focus changed during the await.
    const idx = findTab(path);
    if (idx === -1) {
      await invoke("mcp_respond", { requestId, text: "could not open the document", isError: true }).catch(() => {});
      return;
    }
    if (idx !== activeIdx) await setActiveTab(idx);
    const ok = await exportDocument("pdf", output, await savedPdfSettings());
    await invoke("mcp_respond", {
      requestId,
      text: ok ? `Wrote PDF to ${output}` : "PDF export failed",
      isError: !ok,
    }).catch(() => {});
  });

  await listen("pdf-export-request-preview", (ev) => {
    const t = activeTab();
    if (t) emitTo("pdf-export", "pdf-export-active-name", { name: exportFilename(t.path, "pdf") }).catch(() => {});
    // The Export-to-PDF window is opened unconditionally from the menu (no
    // gate on the active tab), so a PDF tab's own iframe #preview can be live
    // underneath it — exportDocument/servePreview must not run against that.
    if (!t || !isExportable(viewKind(t.path))) {
      emitTo("pdf-export", "pdf-export-preview-html", {
        html: "",
        error: "Export is only available for Markdown and spreadsheets.",
      }).catch(() => {});
      return;
    }
    pendingPreviewSettings = ev.payload.settings;
    servePreview();
  });

  await listen("pdf-export-run", async (ev) => {
    const { settings, mode, path } = ev.payload;
    if (exportInProgress) {
      await emitTo("pdf-export", "pdf-export-done", { ok: false, error: "an export is already in progress" });
      return;
    }
    {
      const t = activeTab();
      if (!t || !isExportable(viewKind(t.path))) {
        await emitTo("pdf-export", "pdf-export-done", {
          ok: false,
          error: "Export is only available for Markdown and spreadsheets.",
        });
        return;
      }
    }
    // Compute dest before the previewRendering guard so no await sits between
    // the guard's exit and exportDocument setting exportInProgress = true.
    let dest = path;
    try {
      if (mode === "exact") {
        const dir = await window.__TAURI__.path.tempDir();
        dest = await window.__TAURI__.path.join(dir, "mdviewer-pdf-preview.pdf");
      }
      // exportDocument snapshots the same global view state servePreview uses;
      // an export must not overlap an in-flight live-preview render or the main
      // window can be stranded in the forced light theme. Previews are
      // sub-second, so wait briefly rather than dropping the user's click.
      for (let i = 0; i < 50 && previewRendering; i++) {
        await new Promise((r) => setTimeout(r, 50));
      }
      if (previewRendering) {
        await emitTo("pdf-export", "pdf-export-done", { ok: false, error: "a preview render is still in progress" });
        return;
      }
      const ok = await exportDocument("pdf", dest, settings);
      if (ok && mode === "save") {
        await invoke("save_pdf_settings", { settings }).catch(() => {});
      }
      const url = ok && mode === "exact" ? convertFileSrc(dest) + "?v=" + Date.now() : undefined;
      await emitTo("pdf-export", "pdf-export-done", { ok, url, error: ok ? undefined : "PDF export failed" });
    } catch (e) {
      await emitTo("pdf-export", "pdf-export-done", { ok: false, error: String(e) });
    }
  });

  window
    .matchMedia("(prefers-color-scheme: dark)")
    .addEventListener("change", async () => {
      // Auto-follow the OS only until the user has made an explicit choice.
      if (hasThemePref()) return;
      await applyTheme(colorScheme());
    });

  rawBtn.addEventListener("click", onToggleRaw);
  editBtn.addEventListener("click", onToggleEdit);
  reviewBtn.addEventListener("click", onToggleReview);
  saveBtn.addEventListener("click", () => saveActive());
  browserBtn.addEventListener("click", () => {
    const t = activeTab();
    if (t && isHtmlPath(t.path)) openInBrowser(t.path);
  });
  themeBtn.addEventListener("click", onToggleTheme);
  updateThemeButton();

  window.addEventListener("storage", (e) => {
    const theme = themeFromStorageEvent(e, THEME_KEY, isValidTheme);
    if (theme && theme !== currentTheme) applyTheme(theme);
  });

  await currentWindow.onCloseRequested(async (event) => {
    if (anyDirty(tabs)) {
      const discard = await dialogApi.ask(
        "This window has unsaved changes. Close it and discard them?",
        { title: "MDViewer", kind: "warning", okLabel: "Discard", cancelLabel: "Cancel" },
      );
      if (!discard) {
        event.preventDefault();
        return;
      }
    }
    await persistSession();
  });

  // Drain files Finder buffered during a cold launch; afterwards, files opened
  // while running arrive live via the "open-file" listener above. The backend
  // reports the window's current root: a Finder open during a cold launch may
  // have repointed a placeholder main at the file's repo.
  let ready = { root: initial.tree_root, files: [] };
  try {
    ready = await invoke("frontend_ready");
  } catch (e) {
    console.error("frontend_ready failed", e);
  }

  treeRoot = ready.root;
  treeTitle.textContent = basename(treeRoot) || treeRoot;
  treeTitle.title = treeRoot;

  await renderRoot();
  refreshGitStatus();

  // Restore the root's saved tabs first and open incoming files on top, so a
  // launch that opens a file doesn't overwrite the project's session with just
  // that file. A retargeted placeholder main's restore_tabs belong to the old
  // (never-persisted) root, so they're skipped.
  if (ready.root === initial.tree_root) {
    await restoreSession(initial.restore_tabs, initial.active_tab);
  }
  if (initial.initial_file) await openSticky(initial.initial_file);
  for (const p of ready.files) await openSticky(p);

  restoring = false;
  persistSession();
}

/* ---- Git decoration ---- */

/** Map a porcelain XY code to { label, cls } or null for "no badge".
 *  Worktree column (Y) wins for display when present — that's what the
 *  user is actively editing. Otherwise show the staged column (X). */
function gitDecoration(code) {
  if (!code || code.length < 2) return null;
  const x = code[0];
  const y = code[1];
  if (x === "?" && y === "?") return { label: "U", cls: "git-untracked" };
  if (x === "!" && y === "!") return { label: "!", cls: "git-ignored" };
  if (x === "U" || y === "U" || (x === "A" && y === "A") || (x === "D" && y === "D")) {
    return { label: "C", cls: "git-conflict" };
  }
  const c = y !== " " ? y : x;
  switch (c) {
    case "M":
      return { label: "M", cls: "git-modified" };
    case "A":
      return { label: "A", cls: "git-added" };
    case "D":
      return { label: "D", cls: "git-deleted" };
    case "R":
      return { label: "R", cls: "git-renamed" };
    case "C":
      return { label: "C", cls: "git-copied" };
    case "T":
      return { label: "T", cls: "git-modified" };
    default:
      return null;
  }
}

/** Set or clear the `.badge` element on a tree row according to `code`. */
function applyBadge(row, code) {
  let badge = row.querySelector(":scope > .badge");
  const deco = gitDecoration(code);
  if (!deco) {
    if (badge) badge.remove();
    row.classList.remove("git-decorated");
    return;
  }
  if (!badge) {
    badge = document.createElement("span");
    badge.className = "badge";
    row.appendChild(badge);
  }
  badge.textContent = deco.label;
  badge.className = "badge " + deco.cls;
  row.classList.add("git-decorated");
}

/** Walk every rendered tree row and (re)apply its badge. Idempotent. */
function applyGitDecorations(scope = tree) {
  const lis = scope === tree ? tree.querySelectorAll("li[data-path]")
                              : scope.querySelectorAll(":scope li[data-path], :scope[data-path]");
  for (const li of lis) {
    const row = li.querySelector(":scope > .row");
    if (!row) continue;
    const path = li.dataset.path;
    const isDir = li.dataset.isDir === "1";
    applyBadge(row, rowStatus(path, isDir, gitEntries, gitDirStatus));
  }
}

const gitStatusSeq = latestOnly();

async function refreshGitStatus() {
  if (!treeRoot) return;
  const token = gitStatusSeq.next();
  const root = treeRoot;
  try {
    const report = await invoke("git_status", { path: root });
    if (!gitStatusSeq.isCurrent(token) || root !== treeRoot) return;
    gitRepoRoot = report.repo_root;
    gitEntries = report.entries || Object.create(null);
    gitDirStatus = buildDirStatuses(gitEntries);
  } catch (e) {
    if (!gitStatusSeq.isCurrent(token) || root !== treeRoot) return;
    // Not in a repo, git unavailable, or another transient error. Treat as
    // "no decorations" rather than surfacing — git status is a nice-to-have.
    console.debug("git_status skipped:", e);
    gitRepoRoot = null;
    gitEntries = Object.create(null);
    gitDirStatus = new Map();
  }
  applyGitDecorations();
  maybeShowIntegrationNudge();
}

/** Show/hide the first-run integration nudge. Cheap and idempotent: a global
 *  localStorage dismissal or a non-git folder short-circuits before any IPC. */
// Roots known to have the hook or MCP server installed. The nudge can never
// show for them again, so they skip re-reading both config files on every git
// refresh (which runs after every file and tree change).
const integratedRoots = new Set();

async function maybeShowIntegrationNudge() {
  const dismissed = !!localStorage.getItem(INTEGRATION_NUDGE_KEY);
  const isGitRepo = !!gitRepoRoot;
  const root = treeRoot;
  let hook = integratedRoots.has(root);
  let mcp = false;
  if (isGitRepo && !dismissed && !hook) {
    try {
      const s = await invoke("integration_status");
      if (root !== treeRoot) return; // the root's own refresh re-evaluates
      hook = s.hook;
      mcp = s.mcp;
      if (hook || mcp) integratedRoots.add(root);
    } catch (e) {
      console.debug("integration_status failed", e);
      return;
    }
  }
  // The update banner shares the same grid cell and outranks the nudge; only
  // show the nudge when no update banner is visible.
  const updateVisible = !updateBanner.hidden;
  integrationNudge.hidden = updateVisible || !shouldNudge(isGitRepo, hook, mcp, dismissed);
}

function scheduleGitRefresh() {
  if (gitRefreshTimer != null) clearTimeout(gitRefreshTimer);
  gitRefreshTimer = setTimeout(() => {
    gitRefreshTimer = null;
    refreshGitStatus();
  }, GIT_REFRESH_DEBOUNCE_MS);
}

/* ---- Tree ---- */

async function renderRoot() {
  const root = treeRoot;
  tree.replaceChildren();
  const children = await listDir(root);
  if (root !== treeRoot) return;
  tree.replaceChildren();
  for (const entry of children) {
    tree.appendChild(makeNode(entry, 1));
  }
  applyGitDecorations();
  updateTreeWatch();
}

/** Tell the backend which directories to watch for live tree updates: the
 *  root plus every currently-expanded folder. Re-sent whenever the visible
 *  set changes, and skipped when it hasn't: the backend rebuilds every watch
 *  on each call, and a refresh after every tree-changed event used to do that
 *  even though the set was the same. Best-effort — a failure just means the
 *  tree won't auto-refresh until the next change to the visible set. */
let watchedDirsKey = null;

function updateTreeWatch() {
  const dirs = visibleDirs();
  const key = dirs.join("\0");
  if (key === watchedDirsKey) return;
  watchedDirsKey = key;
  invoke("watch_tree", { dirs }).catch((e) => {
    if (watchedDirsKey === key) watchedDirsKey = null;
    console.error("watch_tree failed", e);
  });
}

/** Root plus every expanded folder currently rendered in the tree. */
function visibleDirs() {
  const dirs = treeRoot ? [treeRoot] : [];
  for (const li of tree.querySelectorAll('li[data-is-dir="1"]')) {
    const row = li.querySelector(":scope > .row");
    if (row && row.classList.contains("open")) dirs.push(li.dataset.path);
  }
  return dirs;
}

function depthOf(li) {
  const d = parseInt(li.dataset.depth, 10);
  return Number.isFinite(d) ? d : 1;
}

/** Re-read the root and every expanded folder and reconcile each listing in
 *  place, so files added/removed/renamed by other apps appear without a
 *  restart. Reconciling reuses existing rows (preserving expanded subtrees,
 *  selection, and scroll) and only touches what actually changed.
 *
 *  Overlapping refreshes (a burst of tree-changed events, or a file op's own
 *  refresh racing one) collapse into the running pass plus one trailing pass,
 *  so two passes never reconcile the same folders with interleaved listings. */
const refreshTree = coalesce(refreshTreeOnce);

async function refreshTreeOnce() {
  if (!treeRoot) return;
  const root = treeRoot;
  const folders = [{ path: root, container: tree, depth: 1, li: null }];
  for (const li of tree.querySelectorAll('li[data-is-dir="1"]')) {
    const row = li.querySelector(":scope > .row");
    const ul = li.querySelector(":scope > ul");
    if (!row || !row.classList.contains("open") || !ul) continue;
    folders.push({ path: li.dataset.path, container: ul, depth: depthOf(li) + 1, li });
  }
  // List every folder at once rather than one round trip after another; the
  // backend reads them in parallel off the main thread.
  const listings = await Promise.all(
    folders.map((f) => {
      childCache.delete(f.path);
      return listDir(f.path).catch((e) => {
        // Folder vanished or unreadable; its row (if any) is dropped when its
        // parent reconciles, so there's nothing to update here.
        console.debug("tree refresh skipped:", f.path, e);
        return null;
      });
    }),
  );
  // The root switched mid-refresh: these listings belong to the old tree, and
  // reconciling them into the new one would mix the two.
  if (root !== treeRoot) return;
  // Document order puts parents first, so a folder whose parent's reconcile
  // just removed it (or that was collapsed during the await) is skipped.
  folders.forEach((f, i) => {
    if (!listings[i]) return;
    if (f.li && (!tree.contains(f.li) || !f.container.isConnected)) return;
    reconcileChildren(f.container, listings[i], f.depth);
  });
  applyGitDecorations();
  updateTreeWatch();
}

/** Update a rendered <ul> (root or a folder's) in place to match `entries`:
 *  reuse existing <li> by path, insert new entries in sorted order, drop
 *  vanished ones. A path whose type flipped (file <-> dir) is recreated. */
function reconcileChildren(container, entries, depth) {
  const existing = new Map();
  for (const li of [...container.children]) {
    if (li.dataset && li.dataset.path) existing.set(li.dataset.path, li);
  }
  const seen = new Set();
  let prev = null;
  for (const entry of entries) {
    let li = existing.get(entry.path);
    const wantDir = entry.is_dir ? "1" : "0";
    if (li && li.dataset.isDir !== wantDir) {
      li.remove();
      li = null;
    }
    if (!li) li = makeNode(entry, depth);
    seen.add(entry.path);
    if (prev) prev.after(li);
    else container.prepend(li);
    prev = li;
  }
  for (const [path, li] of existing) {
    if (!seen.has(path)) li.remove();
  }
}

async function setTreeRoot(path) {
  await persistSession(); // saved under the outgoing root, before the backend switches
  let focusedElsewhere = null;
  try {
    focusedElsewhere = await invoke("remember_folder", { path });
  } catch (e) {
    console.error("remember_folder failed", e);
  }
  if (focusedElsewhere) return;
  if (isSearchModeOpen()) exitSearchMode();
  treeRoot = path;
  treeTitle.textContent = basename(path) || path;
  treeTitle.title = path;
  childCache.clear();
  await renderRoot();
  refreshGitStatus();
  const tab = activeTab();
  if (tab) revealInTree(tab.path);
}

async function openExternalFolder(path) {
  await setTreeRoot(path);
}

async function listDir(path) {
  if (childCache.has(path)) return childCache.get(path);
  const entries = await invoke("list_dir", { path });
  childCache.set(path, entries);
  return entries;
}

function makeNode(entry, depth) {
  const li = document.createElement("li");
  li.dataset.path = entry.path;
  li.dataset.isDir = entry.is_dir ? "1" : "0";
  li.dataset.depth = String(depth);

  const row = document.createElement("div");
  row.className = "row " + (entry.is_dir ? "dir" : "file");
  if (!entry.is_dir && MARKDOWN_EXT.test(entry.name)) row.classList.add("is-md");
  row.style.setProperty("--row-indent", `${depth * 12 + 4}px`);

  const chev = document.createElement("span");
  chev.className = "chev";
  chev.textContent = "▶";
  row.appendChild(chev);

  const icon = document.createElement("span");
  icon.className = "icon";
  icon.textContent = entry.is_dir
    ? "\u{1F4C1}"
    : MARKDOWN_EXT.test(entry.name)
      ? "\u{1F4C4}"
      : "·";
  row.appendChild(icon);

  const name = document.createElement("span");
  name.className = "name";
  name.textContent = entry.name;
  row.appendChild(name);

  if (entry.is_dir) {
    row.addEventListener("click", () => onDirClick(entry, li, row, depth));
  } else {
    const handler = singleOrDouble(
      () => onTreeFileSingle(entry.path),
      () => onTreeFileDouble(entry.path),
    );
    row.addEventListener("click", handler);
  }

  li.appendChild(row);
  return li;
}

/** Expand a directory `<li>` (lazy-load + render its children). No-op if it
 *  isn't a directory row or is already open. Shared by onDirClick and
 *  revealInTree so click-expand and reveal-expand behave identically. */
async function expandDir(li) {
  const row = li.querySelector(":scope > .row");
  if (!row || li.dataset.isDir !== "1") return;
  if (li.querySelector(":scope > ul")) return; // already open
  const path = li.dataset.path;
  const depth = parseInt(li.dataset.depth, 10);
  row.classList.add("open");
  let children;
  try {
    children = await listDir(path);
  } catch (e) {
    console.error("list_dir failed", e);
    row.classList.remove("open");
    return;
  }
  const ul = document.createElement("ul");
  for (const child of children) {
    ul.appendChild(makeNode(child, depth + 1));
  }
  li.appendChild(ul);
  applyGitDecorations(ul);
  updateTreeWatch();
}

async function onDirClick(entry, li, row, depth) {
  const open = li.querySelector(":scope > ul");
  if (open) {
    open.remove();
    row.classList.remove("open");
    // Bust the cache so a folder that changes while collapsed (and thus
    // unwatched) reads fresh on the next expand.
    childCache.delete(entry.path);
    updateTreeWatch();
    return;
  }
  await expandDir(li);
}

async function onTreeFileSingle(path) {
  const existing = findTab(path);
  if (existing !== -1) {
    await setActiveTab(existing);
    return;
  }
  await openPreview(path);
}

async function onTreeFileDouble(path) {
  await openSticky(path);
}

let revealSeq = 0;

/** Reveal a file in the tree for the active tab: clear any prior selection,
 *  expand the collapsed ancestor folders, then highlight + scroll the file's
 *  row into view. A file not under the current tree root (treeAncestors → null)
 *  is a no-op beyond clearing the selection. */
async function revealInTree(path) {
  const token = ++revealSeq;
  for (const el of document.querySelectorAll(".tree .row.selected")) {
    el.classList.remove("selected");
  }
  const ancestors = treeAncestors(treeRoot, path);
  if (ancestors === null) return;
  for (const dir of ancestors) {
    const li = tree.querySelector(`li[data-path="${cssEscape(dir)}"]`);
    if (!li) return; // an ancestor row is missing (e.g. stale tab) — give up quietly
    await expandDir(li);
    if (revealSeq !== token) return; // a newer reveal superseded us mid-expand
  }
  if (revealSeq !== token) return; // superseded after the last await (or when no IPC was needed)
  const li = tree.querySelector(`li[data-path="${cssEscape(path)}"]`);
  if (!li) return;
  const row = li.querySelector(":scope > .row");
  if (row) {
    row.classList.add("selected");
    row.scrollIntoView({ block: "nearest" });
  }
}

/* ---- Tree file operations ---- */

/** After a rename, rewrite any open tab whose path is the renamed entry or
 *  nested under it (folder rename), and rewire the active tab's watcher. */
function retargetTabsForRename(from, to) {
  domCache.clear();
  let activeChanged = false;
  for (let i = 0; i < tabs.length; i++) {
    const p = tabs[i].path;
    if (p === from) {
      tabs[i].path = to;
      if (i === activeIdx) activeChanged = true;
    } else if (p.startsWith(from + "/")) {
      tabs[i].path = to + p.slice(from.length);
      if (i === activeIdx) activeChanged = true;
    }
  }
  // Keeps a live reload of the renamed model recognisable as a reload.
  if (modelShownPath === from) modelShownPath = to;
  else if (modelShownPath && modelShownPath.startsWith(from + "/")) {
    modelShownPath = to + modelShownPath.slice(from.length);
  }
  renderTabBar();
  if (activeChanged && activeIdx >= 0) {
    invoke("open_file", { path: tabs[activeIdx].path }).catch((e) =>
      console.warn("rewire watcher after rename failed", e),
    );
    // An in-flight model load treats the path change as stale and bails, so
    // nothing else would ever paint the renamed model.
    if (viewKind(tabs[activeIdx].path) === "model") {
      void renderActive().catch((e) => console.error("re-render after rename failed", e));
    }
  }
}

/** Close any tab pointing at `path` or nested under it (folder delete). */
function closeTabsUnder(path) {
  domCache.clear();
  for (let i = tabs.length - 1; i >= 0; i--) {
    const p = tabs[i].path;
    if (p === path || p.startsWith(path + "/")) {
      tabs[i].dirty = false; // deleted on disk — don't prompt to save
      closeTab(i);
    }
  }
}

/** Replace a tree row's name span with an <input> for editing. Resolves to the
 *  committed (validated) name, or null on cancel. Does not touch disk. */
function promptInlineName(row, initial) {
  return new Promise((resolve) => {
    const nameEl = row.querySelector(":scope > .name");
    const input = document.createElement("input");
    input.className = "tree-rename-input";
    input.type = "text";
    input.value = initial;
    input.spellcheck = false;
    if (nameEl) nameEl.replaceWith(input);
    else row.appendChild(input);
    input.focus();
    const dot = initial.lastIndexOf(".");
    input.setSelectionRange(0, dot > 0 ? dot : initial.length);

    let settled = false;
    const restore = () => {
      const span = document.createElement("span");
      span.className = "name";
      span.textContent = initial;
      input.replaceWith(span);
    };
    const commit = () => {
      if (settled) return;
      const value = input.value;
      const err = validateName(value);
      if (err) {
        input.classList.add("invalid");
        input.title = err;
        return;
      }
      settled = true;
      resolve(value.trim());
    };
    const cancel = () => {
      if (settled) return;
      settled = true;
      restore();
      resolve(null);
    };
    input.addEventListener("keydown", (ev) => {
      ev.stopPropagation();
      if (ev.key === "Enter") {
        ev.preventDefault();
        commit();
      } else if (ev.key === "Escape") {
        ev.preventDefault();
        cancel();
      }
    });
    input.addEventListener("blur", cancel);
  });
}

async function renameTreeEntry(li) {
  const from = li.dataset.path;
  const row = li.querySelector(":scope > .row");
  if (!row) return;
  const newName = await promptInlineName(row, basename(from));
  if (newName == null || newName === basename(from)) {
    await refreshTree();
    return;
  }
  const to = parentDir(from) + "/" + newName;
  try {
    await invoke("rename_path", { from, to });
  } catch (e) {
    showTransientError("Rename failed: " + e);
    await refreshTree();
    return;
  }
  retargetTabsForRename(from, to);
  await refreshTree();
}

/** Insert a placeholder row into `container` and inline-edit its name to create
 *  a new file or folder via the backend. */
async function createTreeEntry(container, dir, depth, isDir) {
  const li = document.createElement("li");
  li.dataset.isDir = isDir ? "1" : "0";
  li.dataset.depth = String(depth);
  const row = document.createElement("div");
  row.className = "row " + (isDir ? "dir" : "file");
  row.style.setProperty("--row-indent", `${depth * 12 + 4}px`);
  const icon = document.createElement("span");
  icon.className = "icon";
  icon.textContent = isDir ? "\u{1F4C1}" : "·";
  row.appendChild(icon);
  const name = document.createElement("span");
  name.className = "name";
  row.appendChild(name);
  li.appendChild(row);
  container.prepend(li);

  const newName = await promptInlineName(row, isDir ? "untitled" : "untitled.md");
  if (newName == null) {
    li.remove();
    return;
  }
  try {
    const cmd = isDir ? "create_folder" : "create_file";
    const created = await invoke(cmd, { dir, name: newName });
    li.remove();
    await refreshTree();
    if (!isDir) {
      await openSticky(created);
      const t = activeTab();
      if (t && t.path === created) await enterEditMode(t);
    }
  } catch (e) {
    showTransientError("Create failed: " + e);
    li.remove();
    await refreshTree();
  }
}

/** A folder target's directory: the folder itself if `li` is a dir, else its
 *  parent. Used to decide where New File / New Folder land. */
function dirForNewEntry(li) {
  return li.dataset.isDir === "1" ? li.dataset.path : parentDir(li.dataset.path);
}

/** Ensure a directory row is expanded so a new child is visible after creation. */
async function ensureExpanded(li) {
  const row = li.querySelector(":scope > .row");
  if (row && !row.classList.contains("open")) {
    const entry = { path: li.dataset.path, is_dir: true, name: basename(li.dataset.path) };
    await onDirClick(entry, li, row, depthOf(li));
  }
}

/** The <ul> a new entry should be inserted into for `li`: the folder's own list
 *  (creating it if missing) when `li` is a dir, else `li`'s parent list. */
function newEntryContainer(li, isDir) {
  if (isDir) {
    let ul = li.querySelector(":scope > ul");
    if (!ul) {
      ul = document.createElement("ul");
      li.appendChild(ul);
    }
    return ul;
  }
  return li.parentElement || tree;
}

async function duplicateTreeEntry(li) {
  try {
    const created = await invoke("duplicate_file", { path: li.dataset.path });
    await refreshTree();
    await openPreview(created);
  } catch (e) {
    showTransientError("Duplicate failed: " + e);
  }
}

async function deleteTreeEntry(li) {
  const path = li.dataset.path;
  const ok = await dialogApi.ask(`Move "${basename(path)}" to Trash?`, {
    title: "MDViewer",
    kind: "warning",
  });
  if (!ok) return;
  try {
    await invoke("delete_to_trash", { path });
  } catch (e) {
    showTransientError("Delete failed: " + e);
    return;
  }
  closeTabsUnder(path);
  await refreshTree();
}

/* ---- Tabs ---- */

async function openPreview(path) {
  const existing = findTab(path);
  if (existing !== -1) {
    await setActiveTab(existing);
    return;
  }
  const previewIdx = tabs.findIndex((t) => !t.sticky);
  if (previewIdx !== -1) {
    // Retained entries are keyed by path but their nodes' listeners close over
    // the TAB OBJECT (task checkboxes call toggle_task with `t.path`, review
    // gutters push into `t.reviews`). Repurposing this tab severs its object
    // from its old path, so the entry filed under that path would reattach
    // handlers now pointing at a different file. Any site that breaks that
    // pairing must evict first.
    domCache.delete(tabs[previewIdx].path);
    tabs[previewIdx].path = path;
    tabs[previewIdx].raw = false;
    tabs[previewIdx].editing = false;
    tabs[previewIdx].dirty = false;
    tabs[previewIdx].savedContent = null;
    tabs[previewIdx].reviewMode = false;
    tabs[previewIdx].reviews = [];
    tabs[previewIdx].generalNote = "";
    tabs[previewIdx].orphanedReviews = [];
    if (tabs[previewIdx].mcpRequestId != null) {
      // Reusing a tab with a parked MCP review orphans Claude's request —
      // decline it so the agent isn't left hanging. (Shouldn't happen: MCP
      // reviews open sticky tabs. Defense in depth.)
      invoke("mcp_review_result", {
        requestId: tabs[previewIdx].mcpRequestId,
        review: null,
      }).catch(() => {});
    }
    tabs[previewIdx].mcpRequestId = null;
    tabs[previewIdx].mcpInstructions = "";
    tabs[previewIdx].pendingJumpLine = null;
    tabs[previewIdx].scrollTop = 0;
    tabs[previewIdx].scrollLeft = 0;
    tabs[previewIdx].modelCamera = null;
    // `revalidating` is deliberately NOT reset: a validation for the old path
    // may still be in flight, and it releases its own hold when it returns.
    await setActiveTab(previewIdx, { forceRender: true });
    return;
  }
  tabs.push({ path, sticky: false, raw: false, editing: false, dirty: false, savedContent: null, reviewMode: false, reviews: [], generalNote: "", orphanedReviews: [], scrollTop: 0, scrollLeft: 0, revalidating: 0, modelCamera: null });
  await setActiveTab(tabs.length - 1);
}

async function openSticky(path) {
  const existing = findTab(path);
  if (existing !== -1) {
    tabs[existing].sticky = true;
    await setActiveTab(existing);
    return;
  }
  tabs.push({ path, sticky: true, raw: false, editing: false, dirty: false, savedContent: null, reviewMode: false, reviews: [], generalNote: "", orphanedReviews: [], scrollTop: 0, scrollLeft: 0, revalidating: 0, modelCamera: null });
  await setActiveTab(tabs.length - 1);
}

async function openTabAtLine(path, line) {
  const idx = findTab(path);
  if (idx !== -1) {
    tabs[idx].pendingJumpLine = line;
    await setActiveTab(idx, { forceRender: true });
    return;
  }
  const previewIdx = tabs.findIndex((t) => !t.sticky);
  await openPreview(path);
  const finalIdx = previewIdx !== -1 ? previewIdx : tabs.length - 1;
  if (finalIdx >= 0 && finalIdx < tabs.length) {
    tabs[finalIdx].pendingJumpLine = line;
    await renderActive({ scrollLock: false });
  }
}

function persistSession() {
  if (restoring) return Promise.resolve();
  return invoke("save_session", {
    tabs: tabs.map((t) => t.path),
    active: activeIdx >= 0 ? activeIdx : null,
  }).catch((e) => console.error("save_session failed", e));
}

async function restoreSession(paths, active) {
  for (const p of paths) {
    tabs.push({ path: p, sticky: true, raw: false, editing: false, dirty: false, savedContent: null, reviewMode: false, reviews: [], generalNote: "", orphanedReviews: [], scrollTop: 0, scrollLeft: 0, revalidating: 0, modelCamera: null });
  }
  if (tabs.length === 0) return;
  const idx =
    active != null && active >= 0 && active < tabs.length ? active : 0;
  await setActiveTab(idx);
}

/** Detach the active tab's rendered nodes into the DOM cache, so returning to
 *  it can reattach them instead of repainting. The stamp is carried on the
 *  descriptor by whatever painted these nodes, so the entry always records the
 *  version it actually holds — reading it back out of the HTML cache instead
 *  would file these nodes under whichever stamp landed there last. Without one
 *  (an uncacheable render) the retained DOM is still reattached, it just always
 *  revalidates with a full render. */
function stashActiveTab(t) {
  if (
    !canRetain({
      tab: t,
      live: liveRender,
      theme: currentTheme,
      exporting: exportInProgress,
      previewRendering,
    })
  ) {
    domCache.delete(t.path);
    return;
  }
  const fragment = document.createDocumentFragment();
  fragment.append(...preview.childNodes);
  domCache.set(t.path, {
    fragment,
    className: preview.className,
    stamp: liveRender.stamp || null,
    raw: t.raw,
    theme: currentTheme,
  });
  clearFindHighlights();
  liveRender = null;
}

/** The reattached document has not been checked against disk yet, so anything
 *  that would write through it (a task-list toggle resolves its line from the
 *  DOM's sourcepos) has to wait. Counted rather than boolean: switching away
 *  and straight back leaves two validations in flight, and the first to return
 *  must not clear a mark the second still needs. */
function beginRevalidation(t) {
  t.revalidating = (t.revalidating || 0) + 1;
}

function endRevalidation(t) {
  // Never below zero: a stray release would make the count negative and so
  // permanently truthy, refusing every toggle for the rest of the session.
  if (t.revalidating > 0) t.revalidating -= 1;
}

/** Reattach `t`'s retained render. Returns the stamp to revalidate against, or
 *  null when there was nothing usable to reattach. */
function restoreTabDom(t) {
  const entry = domCache.get(t.path);
  if (!entryUsable(entry, { raw: t.raw, theme: currentTheme })) return null;
  previewEmpty.hidden = true;
  preview.hidden = false;
  preview.className = entry.className;
  preview.replaceChildren(entry.fragment);
  previewScroll.scrollTop = t.scrollTop || 0;
  previewScroll.scrollLeft = t.scrollLeft || 0;
  // replaceChildren MOVES the nodes out of the fragment, leaving it empty — the
  // entry is spent, and the nodes are live again until the next stash.
  domCache.delete(t.path);
  modelShownPath = null;
  liveRender = {
    path: t.path,
    raw: t.raw,
    theme: currentTheme,
    fromDisk: true,
    stamp: entry.stamp,
  };
  beginRevalidation(t);
  if (findOpen()) runFind({ keepCurrent: true, scroll: false });
  return { stamp: entry.stamp };
}

/** Confirm a reattached render still matches disk, repainting if it doesn't.
 *  Runs after the paint, so the switch itself never waits on IPC. */
async function validateRestored(t, stamp) {
  const token = ++validateSeq;
  // The view state this render is being asked for. Everything below keys off
  // these, not the globals, so a result that arrives after the view moved on
  // is recognisable as such instead of being filed (or painted) as current.
  // `path` in particular is not recoverable from `t`: openPreview repoints an
  // existing tab object at another file, so `t.path` can name a different
  // document by the time this returns.
  const theme = currentTheme;
  const raw = t.raw;
  const path = t.path;
  // Every exit — answered, failed, or dropped as stale — has to release the
  // interaction hold taken when the retained nodes went on screen.
  try {
    let result;
    try {
      result = await invokeRender("render_file", { path, theme, raw, stamp });
    } catch (e) {
      // The retained nodes are still the last known-good render; keep them on
      // screen rather than blanking the preview the way a cold failure does.
      console.error("render_file (revalidation) failed", e);
      showTransientError(String(e));
      return;
    }
    // Each condition is a distinct way the view moved on while the IPC was in
    // flight, and dropping the repaint is safe in all of them because whatever
    // changed the state repaints: a newer validation (token), a tab switch
    // (active) — its own render, the tab being repointed at another file
    // (path) whose own render is already under way, entering the split editor
    // (editing) where #preview is the live-preview pane and disk HTML does not
    // belong, an export (exporting) whose light re-render this would stomp
    // mid-capture and whose `finally` restores the view, a theme toggle
    // (applyTheme re-renders), a raw toggle (onToggleRaw re-renders). None is
    // redundant.
    const applies = revalidationApplies({
      token,
      seq: validateSeq,
      path,
      tab: t,
      active: activeTab(),
      exporting: exportInProgress,
      theme,
      currentTheme,
      raw,
    });
    if (!applies) return;
    if (result.html == null) return; // the retained render was current
    if (result.stamp) {
      renderCache.set(path, theme, raw, result.html, result.stamp);
    }
    await paintHtml(t, result.html, result.raw, {
      scrollLock: true,
      fromDisk: true,
      stamp: result.stamp || null,
    });
  } finally {
    endRevalidation(t);
  }
}

async function setActiveTab(idx, { forceRender = false } = {}) {
  if (idx < 0 || idx >= tabs.length) {
    activeIdx = -1;
    renderTabBar();
    showEditorChrome(false);
    showEmptyState();
    return;
  }
  const same = idx === activeIdx;
  if (!same) {
    const outgoing = activeTab();
    if (outgoing) {
      outgoing.scrollTop = previewScroll.scrollTop;
      outgoing.scrollLeft = previewScroll.scrollLeft;
      // Only if the canvas is really showing this tab's model: after a failed
      // load it still holds the previous model's camera.
      if (modelViewer && modelShownPath === outgoing.path) {
        outgoing.modelCamera = modelViewer.camera();
      }
      stashActiveTab(outgoing);
    }
  }
  activeIdx = idx;
  if (typeof hideConflict === "function") hideConflict();
  renderTabBar();
  persistSession();
  revealInTree(tabs[idx].path);
  const t = tabs[idx];
  let restored = null;
  if (!forceRender && !same && !t.editing && isRetainable(viewKind(t.path))) {
    // Settle the chrome before painting: the outgoing tab may have been in the
    // split editor, and the restored document must not flash beside it.
    showEditorChrome(false);
    restored = restoreTabDom(t);
  }
  try {
    await invoke("open_file", { path: tabs[idx].path });
  } catch (e) {
    console.warn("open_file failed", e);
  }
  if (t.editing) {
    // open_file yields, so the tab can have entered the split editor since the
    // restore; the editor owns #preview from here, and nothing revalidates it.
    if (restored) endRevalidation(t);
    ensureCm();
    const inPlace = !hasSplitPreview(viewKind(t.path));
    cm.setOption("mode", modeForPath(t.path));
    cm.setOption("lineWrapping", !inPlace);
    showEditorChrome(true, inPlace);
    cm.setValue(t.editBuffer != null ? t.editBuffer : t.savedContent);
    cm.clearHistory();
    cm.refresh();
    if (!inPlace) await renderFromEditor(t, { scrollLock: same && !forceRender });
  } else {
    showEditorChrome(false);
    if (restored) {
      // Deliberately not awaited — the whole point is that the switch does not
      // wait on IPC — so it needs its own rejection sink.
      void validateRestored(t, restored.stamp).catch((e) =>
        console.error("revalidation failed", e),
      );
    } else {
      await renderActive({
        scrollLock: same && !forceRender,
        scrollTo: same ? 0 : t.scrollTop || 0,
        modelReason: same ? null : "switch",
      });
    }
  }
}

function makeStickyAt(idx) {
  if (idx < 0 || idx >= tabs.length) return;
  if (tabs[idx].sticky) return;
  tabs[idx].sticky = true;
  renderTabBar();
}

function closeTab(idx) {
  if (idx < 0 || idx >= tabs.length) return;
  const t = tabs[idx];
  if (t.editing && t.dirty) {
    dialogApi
      .ask(`Discard unsaved changes to ${basename(t.path)}?`, {
        title: "MDViewer",
        kind: "warning",
      })
      .then((discard) => {
        if (discard) {
          t.dirty = false;
          closeTab(idx);
        }
      });
    return;
  }
  if (t.mcpRequestId != null) {
    // Closing the reviewed tab is an unambiguous "not now".
    invoke("mcp_review_result", { requestId: t.mcpRequestId, review: null }).catch(() => {});
  }
  const displayed = activeTab();
  if (displayed) {
    displayed.scrollTop = previewScroll.scrollTop;
    displayed.scrollLeft = previewScroll.scrollLeft;
    if (modelViewer && modelShownPath === displayed.path) {
      displayed.modelCamera = modelViewer.camera();
    }
  }
  domCache.delete(t.path);
  tabs.splice(idx, 1);
  if (displayed && displayed !== t && modelShownPath === displayed.path) {
    // A background tab closed while a model is on screen: the canvas already
    // shows the surviving active tab, so re-activating it would only flash
    // the loading placeholder and re-read the file.
    activeIdx = tabs.indexOf(displayed);
    renderTabBar();
    persistSession();
    return;
  }
  if (tabs.length === 0) {
    activeIdx = -1;
    renderTabBar();
    showEmptyState();
    persistSession();
    return;
  }
  let next;
  if (idx < activeIdx) next = activeIdx - 1;
  else if (idx === activeIdx) next = Math.min(idx, tabs.length - 1);
  else next = activeIdx;
  activeIdx = -1;
  setActiveTab(next);
}

function renderTabBar() {
  if (tabs.length === 0) {
    tabBar.hidden = true;
    tabsEl.replaceChildren();
    return;
  }
  tabBar.hidden = false;
  tabsEl.replaceChildren();
  for (let i = 0; i < tabs.length; i++) {
    tabsEl.appendChild(makeTabEl(tabs[i], i));
  }
  const t = activeTab();
  if (t) {
    const kind = viewKind(t.path);
    editBtn.hidden = !isEditable(kind);
    if (isEditable(kind)) {
      editBtn.textContent = t.editing ? "Done" : "Edit";
      editBtn.setAttribute("aria-pressed", t.editing ? "true" : "false");
    }
    saveBtn.hidden = !t.editing;
    browserBtn.hidden = !isHtmlPath(t.path);
    rawBtn.hidden = !hasRawToggle(kind) || t.editing;
    if (hasRawToggle(kind)) {
      rawBtn.textContent = t.raw ? "Rendered" : "Raw";
      rawBtn.setAttribute("aria-pressed", t.raw ? "true" : "false");
    }
    reviewBtn.hidden = !isAnnotatable(kind) || t.editing || t.raw;
    if (!reviewBtn.hidden) {
      reviewBtn.setAttribute("aria-pressed", t.reviewMode ? "true" : "false");
      reviewBtn.textContent = reviewButtonLabel(t.reviewMode, t.mcpRequestId);
      reviewBtn.title = !t.reviewMode
        ? "Comment on this document and copy your review for Claude Code"
        : t.mcpRequestId != null
          ? "Send your review to the waiting Claude Code session"
          : "Copy your review to the clipboard and exit review mode";
    }
  }
}

function makeTabEl(tab, idx) {
  const el = document.createElement("div");
  el.className = "tab";
  if (!tab.sticky) el.classList.add("preview");
  if (idx === activeIdx) el.classList.add("active");
  if (tab.editing) el.classList.add("editing");
  el.title = tab.path;
  el.setAttribute("role", "tab");

  const name = document.createElement("span");
  name.className = "tab-name";
  name.textContent = basename(tab.path);
  el.appendChild(name);

  if (tab.dirty) {
    const dot = document.createElement("span");
    dot.className = "tab-dirty";
    dot.textContent = "●";
    dot.title = "Unsaved changes";
    el.appendChild(dot);
  }

  const close = document.createElement("span");
  close.className = "tab-close";
  close.textContent = "×";
  close.title = "Close tab";
  close.addEventListener("click", (e) => {
    e.stopPropagation();
    closeTab(idx);
  });
  el.appendChild(close);

  const handler = singleOrDouble(
    () => setActiveTab(idx),
    () => makeStickyAt(idx),
  );
  el.addEventListener("click", handler);
  el.addEventListener("auxclick", (e) => {
    if (e.button === 1) {
      e.preventDefault();
      closeTab(idx);
    }
  });
  return el;
}

function onToggleRaw() {
  const t = activeTab();
  if (!t) return;
  t.raw = !t.raw;
  renderTabBar();
  renderActive({ scrollLock: false });
}

function onToggleReview() {
  const t = activeTab();
  if (!t) return;
  if (t.reviewMode) {
    finishReview(t);
  } else {
    t.reviewMode = true;
    renderTabBar();
    renderReviewMarkers(t);
  }
}

/* ---- Source editor ---- */

function ensureCm() {
  if (cm) return cm;
  cm = window.CodeMirror(editorPane, {
    value: "",
    mode: "markdown",
    lineNumbers: true,
    lineWrapping: true,
    theme: "default",
  });
  cm.on("change", onEditorChange);
  cm.setOption("extraKeys", {
    "Cmd-S": () => saveActive(),
    "Ctrl-S": () => saveActive(),
  });
  return cm;
}

async function onToggleEdit() {
  const t = activeTab();
  if (!t || !isEditable(viewKind(t.path))) return;
  if (t.editing) {
    await exitEditMode(t);
  } else {
    await enterEditMode(t);
  }
}

async function enterEditMode(t) {
  let src;
  try {
    src = await invoke("read_source", { path: t.path });
  } catch (e) {
    showTransientError("Can't open this file for editing: " + e);
    return;
  }
  t.editing = true;
  t.raw = false;
  t.savedContent = src;
  t.dirty = false;
  t.editBuffer = src;
  ensureCm();
  const inPlace = !hasSplitPreview(viewKind(t.path));
  cm.setOption("mode", modeForPath(t.path));
  cm.setOption("lineWrapping", !inPlace);
  cm.setValue(src);
  cm.clearHistory();
  showEditorChrome(true, inPlace);
  renderTabBar();
  cm.refresh();
  cm.focus();
  if (!inPlace) await renderFromEditor(t, { scrollLock: false });
}

async function exitEditMode(t) {
  if (t.dirty) {
    const discard = await dialogApi.ask(
      `Discard unsaved changes to ${basename(t.path)}?`,
      { title: "MDViewer", kind: "warning" },
    );
    if (!discard) return;
  }
  t.editing = false;
  t.dirty = false;
  hideConflict();
  showEditorChrome(false);
  renderTabBar();
  await renderActive({ scrollLock: false });
}

function showEditorChrome(on, inPlace = false) {
  editorPane.hidden = !on;
  editorSplitter.hidden = !on || inPlace;
  paneBody.classList.toggle("editing", on);
  paneBody.classList.toggle("editing-inplace", on && inPlace);
}

function onEditorChange() {
  const t = activeTab();
  if (!t || !t.editing) return;
  t.editBuffer = cm.getValue();
  const dirty = isDirty(t.editBuffer, t.savedContent);
  if (dirty !== t.dirty) {
    t.dirty = dirty;
    renderTabBar();
  }
  if (!hasSplitPreview(viewKind(t.path))) return; // in-place editor has no live-preview pane
  if (previewDebounce) clearTimeout(previewDebounce);
  const path = t.path;
  previewDebounce = setTimeout(() => {
    previewDebounce = null;
    const current = activeTab();
    if (!current || !current.editing || current.path !== path) return;
    renderFromEditor(current, { scrollLock: true }).catch((e) =>
      console.error("live preview failed", e),
    );
  }, EDITOR_PREVIEW_DEBOUNCE_MS);
}

/** Render the editor buffer (not disk) into the preview via render_preview. */
async function renderFromEditor(t, { scrollLock = true, forceMermaid = false } = {}) {
  if (!cm || !t.editing) return;
  let html;
  try {
    html = await invokeRender("render_preview", {
      source: cm.getValue(),
      path: t.path,
      theme: currentTheme,
    });
  } catch (e) {
    console.error("render_preview failed", e);
    return;
  }
  await paintHtml(t, html, false, { scrollLock, forceMermaid });
}

async function saveActive() {
  const t = activeTab();
  if (!t || !t.editing || !cm) return;
  const content = cm.getValue();
  try {
    await invoke("save_file", {
      path: t.path,
      contents: content,
      expected: t.savedContent,
    });
    t.savedContent = content;
    t.editBuffer = content;
    t.dirty = false;
    hideConflict();
    renderTabBar();
  } catch (e) {
    if (String(e).includes("changed on disk")) {
      showConflict(t);
    } else {
      showTransientError("Save failed: " + e);
    }
  }
}

const conflictBanner = document.getElementById("editor-conflict");
const conflictReload = document.getElementById("editor-conflict-reload");
const conflictKeep = document.getElementById("editor-conflict-keep");

function showConflict(t) {
  conflictReload.onclick = () => reloadFromDisk(t);
  conflictKeep.onclick = () => forceSave(t);
  conflictBanner.hidden = false;
}

function hideConflict() {
  conflictBanner.hidden = true;
}

async function reloadFromDisk(t) {
  let disk;
  try {
    disk = await invoke("read_source", { path: t.path });
  } catch (e) {
    showTransientError("Reload failed: " + e);
    return;
  }
  if (cm) cm.setValue(disk);
  t.savedContent = disk;
  t.editBuffer = disk;
  t.dirty = false;
  hideConflict();
  renderTabBar();
  if (hasSplitPreview(viewKind(t.path))) await renderFromEditor(t, { scrollLock: false });
}

async function forceSave(t) {
  if (!cm) return;
  const content = cm.getValue();
  try {
    await invoke("save_file", { path: t.path, contents: content, expected: null });
    t.savedContent = content;
    t.editBuffer = content;
    t.dirty = false;
    hideConflict();
    renderTabBar();
  } catch (e) {
    showTransientError("Save failed: " + e);
  }
}

async function onEditingFileChanged(t) {
  let disk;
  try {
    disk = await invoke("read_source", { path: t.path });
  } catch (e) {
    // File may have been removed/renamed externally; leave the buffer intact.
    console.debug("editing file-changed read skipped:", e);
    return;
  }
  const cls = classifyFileChange({
    editing: t.editing,
    dirty: t.dirty,
    diskContent: disk,
    savedContent: t.savedContent,
  });
  if (cls === "self") return; // our own write; nothing to do
  if (cls === "reload") {
    await reloadFromDisk(t);
  } else {
    showConflict(t);
  }
}

function hasThemePref() {
  return isValidTheme(localStorage.getItem(THEME_KEY));
}

function updateThemeButton() {
  const face = themeButtonFace(currentTheme);
  themeBtn.textContent = face.icon;
  themeBtn.title = face.label;
  themeBtn.setAttribute("aria-label", face.label);
}

async function applyTheme(theme) {
  currentTheme = theme;
  domCache.clear();
  document.documentElement.dataset.theme = theme;
  initMermaid();
  updateThemeButton();
  const t = activeTab();
  if (t) {
    if (viewKind(t.path) === "model") {
      // Recolor in place: re-reading the file would be wasted work, and
      // re-showing it could move the camera.
      if (modelViewer) modelViewer.applyTheme();
    } else if (t.editing && hasSplitPreview(viewKind(t.path))) {
      await renderFromEditor(t, { scrollLock: false, forceMermaid: true });
    } else {
      await renderActive({ scrollLock: false, forceMermaid: true });
    }
  }
}

let themeToggling = false;

async function onToggleTheme() {
  if (themeToggling) return;
  themeToggling = true;
  try {
    const next = nextTheme(currentTheme);
    localStorage.setItem(THEME_KEY, next);
    await applyTheme(next);
  } finally {
    themeToggling = false;
  }
}

/* ---- Rendering ---- */

function showEmptyState() {
  preview.hidden = true;
  previewEmpty.hidden = false;
  preview.replaceChildren();
  preview.classList.remove("raw-body");
  if (findOpen()) closeFind();
  liveRender = null;
  modelShownPath = null;
}

/** `modelReason` is set by setActiveTab for a tab switch; otherwise a model
 *  render is a live reload when its canvas already shows that file. */
async function renderActive({ scrollLock = true, forceMermaid = false, scrollTo = 0, modelReason = null } = {}) {
  const t = activeTab();
  if (!t) {
    showEmptyState();
    return;
  }
  const kind = viewKind(t.path);
  if (kind === "model") {
    await renderModel(t, {
      reason: modelReason || (modelShownPath === t.path ? "reload" : "open"),
    });
    return;
  }
  if (rendersFromDisk(kind)) {
    if (kind === "image") renderImage(t, { scrollLock });
    else renderPdf(t);
    return;
  }
  const cached = renderCache.get(t.path, currentTheme, t.raw);
  let result;
  try {
    result = await invokeRender("render_file", {
      path: t.path,
      theme: currentTheme,
      raw: t.raw,
      stamp: cached ? cached.stamp : null,
    });
    if (result.html == null && !cached) {
      // "Unchanged" with nothing to reuse can't happen (we only send a stamp
      // we hold HTML for), but painting nothing would blank the document.
      result = await invokeRender("render_file", {
        path: t.path,
        theme: currentTheme,
        raw: t.raw,
        stamp: null,
      });
    }
  } catch (e) {
    console.error("render_file failed", e);
    showError(String(e));
    return;
  }
  let html = result.html;
  if (html == null) {
    html = cached.html;
  } else if (result.stamp) {
    renderCache.set(t.path, currentTheme, t.raw, html, result.stamp);
  }
  // Unchanged answers carry the stamp they were checked against, so this is the
  // version on screen either way.
  const stamp = result.stamp || (cached ? cached.stamp : null);
  await paintHtml(t, html, result.raw, {
    scrollLock,
    forceMermaid,
    scrollTo,
    fromDisk: true,
    stamp,
  });
}

/** Diff `html` into #preview and run the post-render pipeline. Shared by the
 *  disk renderer (renderActive) and the editor's live preview. */
async function paintHtml(t, html, raw, { scrollLock = true, forceMermaid = false, scrollTo = 0, fromDisk = false, stamp = null } = {}) {
  const gen = ++paintSeq;
  previewEmpty.hidden = true;
  preview.hidden = false;
  modelShownPath = null;
  // Never let morphdom diff against the 3D viewer's stage: it would morph the
  // viewer's own (reused) element into this document's first div.
  if (preview.classList.contains("model-view")) preview.replaceChildren();
  const kind = viewKind(t.path);
  preview.classList.toggle("raw-body", raw && kind === "markdown");

  const anchor = scrollLock ? captureAnchor() : null;

  const incoming = document.createElement("article");
  incoming.className =
    kind === "code"
      ? "code-body"
      : kind === "sheet"
        ? "sheet-body"
        : "markdown-body" + (raw ? " raw-body" : "");
  incoming.id = "preview";
  incoming.innerHTML = html;

  window.morphdom(preview, incoming, {
    onBeforeElUpdated: (fromEl, toEl) => {
      // Keep an already-rendered diagram if its source is unchanged, so
      // editing nearby prose doesn't re-render (and flicker) the SVG.
      if (
        !forceMermaid &&
        fromEl.dataset.mvState &&
        fromEl.classList.contains("mermaid") &&
        fromEl.dataset.mermaidSrc === mermaidSource(toEl)
      ) {
        return false;
      }
      // Keep an already-rendered math span if its source is unchanged — same
      // reasoning as mermaid. Comrak re-emits the bare LaTeX on every render.
      if (
        fromEl.dataset.mathState === "ok" &&
        toEl.hasAttribute &&
        toEl.hasAttribute("data-math-style") &&
        (toEl.textContent || "").trim() === fromEl.dataset.mathSrc
      ) {
        return false;
      }
      // Keep an already-resolved image whose source file is unchanged, so the
      // asset:// rewrite below isn't undone (and the image re-fetched) on every
      // live reload.
      if (fromEl.tagName === "IMG" && toEl.tagName === "IMG") {
        const want = localImageUrl(parentDir(t.path), toEl.getAttribute("src"));
        if (want && fromEl.src === want) return false;
      }
      return !fromEl.isEqualNode(toEl);
    },
  });

  // Null for the whole of postRender, which yields at the mermaid await: a tab
  // switch landing in that window must find no descriptor, so it declines to
  // retain nodes that are only half-decorated (no mermaid export buttons, no
  // review markers). The descriptor goes up only once the document is whole.
  liveRender = null;

  const hadPendingJump = t.pendingJumpLine != null;
  await postRender(t, { raw, forceMermaid });

  // A newer paint started while postRender was yielding — into this same tab,
  // so postRender's own `activeTab() !== t` bail does not catch it. Its DOM is
  // what #preview holds now; claiming it as whole (and scrolling it) would
  // certify a half-decorated document and let it be retained that way.
  if (gen !== paintSeq) return;

  liveRender = fromDisk
    ? { path: t.path, raw, theme: currentTheme, fromDisk: true, stamp }
    : null;

  if (!hadPendingJump) {
    if (anchor) restoreAnchor(anchor);
    else previewScroll.scrollTop = scrollTo;
  }

  if (findOpen()) runFind({ keepCurrent: true, scroll: false });
}

/** Render a standalone image file via the asset protocol, at natural size.
 *  Preserves scroll only when the same image is re-rendered (live reload),
 *  not when switching to a different image. */
function renderImage(t, { scrollLock = true } = {}) {
  previewEmpty.hidden = true;
  preview.hidden = false;
  modelShownPath = null;
  if (findOpen()) closeFind();

  const base = convertFileSrc(t.path);
  const existing = preview.querySelector("img");
  const sameImage =
    preview.classList.contains("image-view") &&
    existing &&
    existing.src.split("?")[0] === base.split("?")[0];
  const top = sameImage && scrollLock ? previewScroll.scrollTop : 0;
  const left = sameImage && scrollLock ? previewScroll.scrollLeft : 0;

  preview.className = "image-view";

  const v = assetVersions.get(t.path) || 0;
  const img = document.createElement("img");
  img.alt = basename(t.path);
  img.onerror = () => {
    const err = document.createElement("div");
    err.className = "image-error";
    err.textContent = "Can't display this image.";
    preview.replaceChildren(err);
  };
  img.src = base + (v ? `?v=${v}` : "");

  preview.replaceChildren(img);
  previewScroll.scrollTop = top;
  previewScroll.scrollLeft = left;
  liveRender = null;
}

/** Frame a PDF for the webview's own viewer. Unlike renderImage there is no
 *  same-file scroll preservation: the iframe owns its scroll, zoom, and page,
 *  and we cannot read them back across the boundary. */
function renderPdf(t) {
  previewEmpty.hidden = true;
  preview.hidden = false;
  modelShownPath = null;
  if (findOpen()) closeFind();

  preview.className = "pdf-view";

  const v = assetVersions.get(t.path) || 0;
  const frame = document.createElement("iframe");
  frame.title = basename(t.path);
  frame.src = convertFileSrc(t.path) + (v ? `?v=${v}` : "");

  preview.replaceChildren(frame);
  previewScroll.scrollTop = 0;
  previewScroll.scrollLeft = 0;
  liveRender = null;
}

/** read_model answers with raw bytes, which arrive as an ArrayBuffer over
 *  Tauri's custom-protocol IPC but as a plain array of numbers when Tauri has
 *  fallen back to postMessage — which it does here, because the CSP has no
 *  `connect-src ipc:`. Accept both. */
function modelBytes(data) {
  if (data instanceof ArrayBuffer) return data;
  if (ArrayBuffer.isView(data)) {
    return data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength);
  }
  if (Array.isArray(data)) return Uint8Array.from(data).buffer;
  throw new Error("unexpected response from read_model");
}

/** Show an STL / 3MF / OBJ file in the shared 3D viewer. `reason` is "reload"
 *  (live reload: keep the current camera), "switch" (restore the tab's own
 *  camera) or "open" (frame fresh). Bytes come over IPC because the CSP blocks
 *  fetching the asset URL. Every await can be overtaken by a newer load, a tab
 *  switch, or the tab being repointed at another file, so each is followed by
 *  a staleness check before #preview is touched. */
async function renderModel(t, { reason }) {
  const seq = ++modelLoadSeq;
  const path = t.path;
  const stale = () => seq !== modelLoadSeq || activeTab() !== t || t.path !== path;
  if (findOpen()) closeFind();
  liveRender = null;
  if (reason !== "reload") {
    // Paint now, not after read_model: until the bytes arrive the previous
    // document would otherwise sit under this tab's name, still interactive —
    // and on preview-tab reuse its listeners close over this repointed tab.
    // setActiveTab has already stashed the outgoing camera; only a reload
    // needs modelShownPath.
    modelShownPath = null;
    const loading = document.createElement("div");
    loading.className = "model-loading";
    loading.textContent = "Loading model…";
    previewEmpty.hidden = true;
    preview.hidden = false;
    preview.className = "model-view";
    preview.replaceChildren(loading);
    previewScroll.scrollTop = 0;
    previewScroll.scrollLeft = 0;
  }
  try {
    if (!modelViewer) {
      const mod = await import("./model-viewer.js");
      // Two first opens can race the import; only one viewer (and so one
      // WebGL context) may ever exist.
      if (!modelViewer) {
        modelViewer = mod.createModelViewer({ getTheme: () => currentTheme });
      }
      if (stale()) return;
    }
    const bytes = modelBytes(await invoke("read_model", { path }));
    if (stale()) return;
    const camera = keepCamera(modelShownPath, path, reason)
      ? modelViewer.camera()
      : reason === "switch"
        ? t.modelCamera
        : null;
    previewEmpty.hidden = true;
    preview.hidden = false;
    preview.className = "model-view";
    preview.replaceChildren();
    previewScroll.scrollTop = 0;
    previewScroll.scrollLeft = 0;
    modelViewer.show(preview, bytes, modelFormat(path), { camera });
    modelShownPath = path;
  } catch (e) {
    if (stale()) return;
    console.error("renderModel failed", e);
    // modelShownPath is left alone: a half-written file fails to parse, and the
    // reload that follows should still keep the camera.
    const err = document.createElement("div");
    err.className = "model-error";
    err.textContent = "Can't display this model: " + (e instanceof Error ? e.message : String(e));
    previewEmpty.hidden = true;
    preview.hidden = false;
    preview.className = "model-view";
    preview.replaceChildren(err);
  }
}

/* ---- Post-render hooks ---- */

/** Runs after each morphdom patch. New hooks go here so the call site in
 *  renderActive stays one line and the ordering — link annotation, image
 *  resolution, copy buttons, then math/diagram rendering (both of which
 *  change element heights) — lives in one place. */
async function postRender(t, { raw = false, forceMermaid = false } = {}) {
  annotateLinks();
  resolveImages(parentDir(t.path));
  addCopyButtons();
  hookTaskListCheckboxes(t);
  if (!raw) {
    renderMath();
    await renderMermaid({ force: forceMermaid });
    // renderMermaid is the one yield in this pipeline, and everything below
    // queries the live #preview. If the tab changed while it ran, #preview now
    // holds another document: decorating it here would strip that tab's review
    // markers (renderReviewMarkers is keyed on `t`) and scroll it to this tab's
    // pending line. Bail instead — the switch painted what it needs.
    if (activeTab() !== t) return;
    addMermaidExportButtons();
    renderReviewMarkers(t);
  }
  if (t.pendingJumpLine != null) {
    const line = t.pendingJumpLine;
    t.pendingJumpLine = null;
    jumpToLine(line);
  }
}

function jumpToLine(line) {
  const target = findElementForLine(line);
  if (!target) return;
  target.scrollIntoView({ block: "center" });
  pulseJumpHighlight(target);
}

function findElementForLine(line) {
  // Comrak emits data-sourcepos="L1:C1-L2:C2"; pick the deepest element whose
  // [L1, L2] range contains `line`. Walk depth-first so nested blocks win
  // over their parents.
  const all = preview.querySelectorAll("[data-sourcepos]");
  let best = null;
  for (const el of all) {
    const m = el.dataset.sourcepos.match(/^(\d+):\d+-(\d+):\d+$/);
    if (!m) continue;
    const a = parseInt(m[1], 10);
    const b = parseInt(m[2], 10);
    if (a <= line && line <= b) {
      best = el;
    }
  }
  return best;
}

function pulseJumpHighlight(el) {
  if (
    typeof CSS === "undefined" ||
    !CSS.highlights ||
    typeof Highlight === "undefined"
  ) {
    return;
  }
  try {
    const range = document.createRange();
    range.selectNodeContents(el);
    const hl = new Highlight(range);
    CSS.highlights.set("search-jump", hl);
    setTimeout(() => CSS.highlights.delete("search-jump"), 1500);
  } catch {
    // selectNodeContents can throw on unusual targets; ignore.
  }
}

// Keys "path|line" for toggles currently in flight. Prevents wasted IPC
// from rapid double-clicks and avoids overlapping read-modify-write races
// on the same checkbox before the watcher delivers the final state.
const pendingToggles = new Set();

/** comrak's tasklist extension emits <input type="checkbox" disabled> inside
 *  an <li> with data-sourcepos. Strip disabled and attach a click handler.
 *  Morphdom may re-add the disabled attribute on the next live reload (the
 *  incoming HTML has it), but this function runs again from postRender and
 *  is idempotent via the dataset marker. */
function hookTaskListCheckboxes(t) {
  for (const input of preview.querySelectorAll(
    "li[data-sourcepos] > input[type=checkbox]",
  )) {
    input.removeAttribute("disabled");
    if (input.dataset.mvTaskHook === "1") continue;
    input.dataset.mvTaskHook = "1";
    input.addEventListener("click", (ev) => {
      onTaskCheckboxClick(ev, input, t);
    });
  }
}

async function onTaskCheckboxClick(ev, input, t) {
  const li = input.closest("li[data-sourcepos]");
  if (!li) return;
  const line = parseStartLine(li.getAttribute("data-sourcepos"));
  if (line == null) return;
  // input.checked has ALREADY been flipped by the browser to the new state.
  const newState = input.checked;
  const expectedCurrent = !newState;

  if (t.revalidating) {
    // These nodes were reattached optimistically and haven't been confirmed
    // against disk yet. `line` comes from their sourcepos, so if the file
    // changed while this tab was in the background, the write would land on
    // whatever item now sits at that line — toggle_task verifies the checkbox
    // state there, not which item it belongs to.
    ev.preventDefault();
    input.checked = expectedCurrent;
    showTransientMessage("Checking this file for changes — try again.");
    return;
  }

  const key = `${t.path}|${line}`;
  if (pendingToggles.has(key)) {
    ev.preventDefault();
    input.checked = expectedCurrent;
    return;
  }
  pendingToggles.add(key);
  try {
    await invoke("toggle_task", {
      path: t.path,
      line,
      newState,
      expectedCurrent,
    });
    // Success: file watcher fires file-changed and re-renders. The browser-
    // flipped state already matches what's now on disk so there's no flicker.
  } catch (e) {
    console.error("toggle_task failed", e);
    input.checked = expectedCurrent;
    showTransientError(String(e));
  } finally {
    pendingToggles.delete(key);
  }
}

let transientErrorTimer = null;
/** Show a short-lived error banner without disturbing the rendered document
 *  (unlike showError, which clears the preview). Used for transient operation
 *  failures — task-list toggles and export. */
async function openInBrowser(path) {
  try {
    await invoke("open_in_browser", { path });
  } catch (e) {
    console.error("open_in_browser failed", e);
    showTransientError(`Couldn't open in browser: ${e}`);
  }
}

function showTransientError(msg) {
  let banner = document.getElementById("task-error-banner");
  if (!banner) {
    banner = document.createElement("div");
    banner.id = "task-error-banner";
    banner.className = "task-error-banner";
    document.body.appendChild(banner);
  }
  banner.textContent = msg;
  banner.classList.remove("info");
  banner.hidden = false;
  if (transientErrorTimer) clearTimeout(transientErrorTimer);
  transientErrorTimer = setTimeout(() => {
    banner.hidden = true;
  }, 3000);
}

/** Neutral, auto-dismissing toast (reuses the transient banner element with an
 *  `info` style). Unlike showError, it never clears the preview. */
function showTransientMessage(msg) {
  let banner = document.getElementById("task-error-banner");
  if (!banner) {
    banner = document.createElement("div");
    banner.id = "task-error-banner";
    banner.className = "task-error-banner";
    document.body.appendChild(banner);
  }
  banner.textContent = msg;
  banner.classList.add("info");
  banner.hidden = false;
  if (transientErrorTimer) clearTimeout(transientErrorTimer);
  transientErrorTimer = setTimeout(() => {
    banner.hidden = true;
    banner.classList.remove("info");
  }, 3000);
}

/* ---- Document export ---- */

let exportInProgress = false;
let previewRendering = false;
let pendingPreviewSettings = null;

async function servePreview() {
  if (previewRendering) return;
  previewRendering = true;
  try {
    while (pendingPreviewSettings && !exportInProgress) {
      const s = pendingPreviewSettings;
      pendingPreviewSettings = null;
      try {
        const html = await renderExportPreviewHtml(s);
        await emitTo("pdf-export", "pdf-export-preview-html", { html });
      } catch (e) {
        console.error("preview build failed", e);
        await emitTo("pdf-export", "pdf-export-preview-html", { html: "", error: String(e) });
      }
    }
  } finally {
    previewRendering = false;
  }
}

const EXPORT_PAGE_CSS = `
html { color-scheme: light; }
body { margin: 0; background: #ffffff; }
.markdown-body { box-sizing: border-box; min-width: 200px; max-width: 980px; margin: 0 auto; padding: 32px 24px; }
.col-type { display: block; font-size: 0.8em; font-weight: 400; color: #59636e; }
.sheet-summary { color: #59636e; margin: 0 0 8px; }
`;

/** Menu entry point: pick a destination, then export. */
async function savedPdfSettings() {
  try {
    return mergeSettings(defaultSettings(), await invoke("get_pdf_settings"));
  } catch (e) {
    console.error("get_pdf_settings failed", e);
    return defaultSettings();
  }
}

async function onExport(format) {
  const t = activeTab();
  if (!t) {
    showTransientError("Open a document before exporting.");
    return;
  }
  if (!isExportable(viewKind(t.path))) {
    showTransientError("Export is only available for Markdown and spreadsheets.");
    return;
  }
  const ext = format === "pdf" ? "pdf" : "html";
  const filters =
    ext === "pdf"
      ? [{ name: "PDF document", extensions: ["pdf"] }]
      : [{ name: "HTML document", extensions: ["html"] }];
  const path = await dialogApi.save({
    defaultPath: exportFilename(t.path, ext),
    filters,
  });
  if (!path) return;
  const settings = await savedPdfSettings();
  await exportDocument(format, path, settings);
}

/** Snapshot the live view state so a light export re-render can be undone. */
function snapshotViewState(t) {
  return {
    theme: currentTheme,
    dataTheme: document.documentElement.dataset.theme,
    raw: t.raw,
    reviewMode: t.reviewMode,
    scroll: previewScroll.scrollTop,
  };
}

/** Force a faithful light, raw-off, review-off render through the real
 *  renderActive pipeline (so math/Mermaid/code come out light and correct). */
async function beginLightRender(t) {
  currentTheme = "light";
  document.documentElement.dataset.theme = "light";
  t.raw = false;
  t.reviewMode = false;
  initMermaid();
  await renderActive({ scrollLock: false, forceMermaid: true });
}

/** Restore the view captured by snapshotViewState and re-render the live tab. */
async function restoreViewState(t, snap) {
  currentTheme = snap.theme;
  document.documentElement.dataset.theme = snap.dataTheme;
  t.raw = snap.raw;
  t.reviewMode = snap.reviewMode;
  initMermaid();
  if (t.editing && hasSplitPreview(viewKind(t.path))) {
    await renderFromEditor(t, { scrollLock: false, forceMermaid: true });
  } else {
    await renderActive({ scrollLock: false, forceMermaid: true });
  }
  previewScroll.scrollTop = snap.scroll;
}

/** Snapshot view state, force a light rendered view, run the format-specific
 *  export, then restore. The light re-render reuses the real renderActive
 *  pipeline so math/Mermaid/code come out light and faithful. */
async function exportDocument(format, path, settings) {
  if (exportInProgress) return false;
  const t = activeTab();
  if (!t) return false;
  settings = settings || defaultSettings();
  exportInProgress = true;
  const snap = snapshotViewState(t);
  let fittedTables = [];
  let headingWraps = [];
  let styleEl = null;
  let succeeded = false;
  try {
    await beginLightRender(t);

    // Re-render Mermaid with the export-safe config (no <foreignObject> labels,
    // which WebKit can't rasterize for the PDF print pipeline and which break
    // when an exported .html is later printed). Applies to BOTH formats.
    await swapMermaidForPrint();

    // Apply the preset's typography/accent/left-right margins to the live
    // #preview during capture; removed in the finally block.
    styleEl = document.createElement("style");
    styleEl.id = "pdf-export-style";
    styleEl.textContent = settingsToCss(settings);
    document.head.appendChild(styleEl);

    // Files outside the opened workspace must not be embedded (HTML) or
    // rendered (PDF). Use the tree root as the boundary, falling back to the
    // document's own directory when no folder is open.
    const boundary = treeRoot || parentDir(t.path);
    if (format === "html") {
      await exportHtml(t, path, boundary, settings);
    } else if (format === "pdf") {
      // The native print uses WebKit's print pipeline, so the @media print
      // stylesheet (chrome hidden, preview reflowed, backgrounds forced on)
      // applies during capture. Strip out-of-workspace images from the live
      // preview first; the finally block's re-render restores them.
      await neutralizeOutsideWorkspaceImages(preview, boundary);
      // Shrink any table too wide for the page so it fits whole instead of
      // clipping, and keep headings attached to their following block. Both are
      // undone in the finally block.
      // Fit mode scales wide tables down as a unit; Wrap mode skips the scaler
      // and injects wrap CSS (PDF-only — appended to the export style element,
      // never into the shared settingsToCss / HTML output). Sheet cells are
      // `white-space: nowrap` (ui/styles.css), so Wrap's CSS-only reflow can't
      // shrink a spreadsheet table — force the scaler regardless of the
      // chosen preset for sheet tabs.
      if (settings.tableFit === "fit" || viewKind(t.path) === "sheet") {
        fittedTables = fitWideTablesForPrint(printContentWidthPx(settings));
      } else {
        styleEl.textContent += "\n" + tableFitCss(settings);
      }
      headingWraps = keepHeadingsWithNext();
      await invoke("export_pdf", {
        path,
        paper: settings.paper,
        margins: marginMm(settings.margins),
        pageNumbers: settings.pageNumbers,
        landscape: settings.orientation === "landscape",
      });
    }
    succeeded = true;
  } catch (e) {
    console.error("export failed", e);
    showTransientError("Export failed: " + e);
  } finally {
    // Clear the lock first so a throw while restoring the view can't leave
    // export permanently disabled for the session.
    exportInProgress = false;
    if (styleEl) styleEl.remove();
    unwrapForPrint(headingWraps);
    unfitWideTables(fittedTables);
    try {
      await restoreViewState(t, snap);
    } finally {
      // Whatever the capture left in #preview is print-shaped, not the
      // document. Dropping the entry unconditionally matters most when the
      // restore threw and the mutations are still on screen.
      domCache.delete(t.path);
    }
  }
  return succeeded;
}

/** Build the standalone export HTML for the active tab, wrapped in a simulated
 *  page sheet, for the PDF export window's live preview. Reuses the real light
 *  render pipeline (faithful Mermaid/KaTeX/images) and restores the live view
 *  in a finally — same snapshot/restore contract as exportDocument, but returns
 *  a string and writes nothing. */
async function renderExportPreviewHtml(settings) {
  const t = activeTab();
  if (!t) throw new Error("no active document");
  const snap = snapshotViewState(t);
  let fitted = [];
  try {
    await beginLightRender(t);
    await swapMermaidForPrint();
    const boundary = treeRoot || parentDir(t.path);
    await neutralizeOutsideWorkspaceImages(preview, boundary);
    if (settings.tableFit === "fit" || viewKind(t.path) === "sheet") {
      fitted = fitWideTablesForPrint(printContentWidthPx(settings));
    }
    const body = await buildExportHtml(t, boundary, settings);
    return wrapInPageSheet(body, settings);
  } finally {
    unfitWideTables(fitted);
    try {
      await restoreViewState(t, snap);
    } finally {
      // Same contract as exportDocument: this function mutates the live
      // preview for print across several awaits, so any entry stashed while it
      // ran describes a print-shaped document that would revalidate as fresh.
      // `previewRendering` stops new stashes; this drops one already taken.
      domCache.delete(t.path);
    }
  }
}

/** Inject a stylesheet that paints buildExportHtml's article.markdown-body as a
 *  white page at the chosen paper aspect ratio, with the top/bottom margins as
 *  padding (left/right already come from settingsToCss). One tall sheet: page
 *  breaks are not drawn (the documented live-preview trade-off). */
function wrapInPageSheet(docHtml, settings) {
  const paper = paperMm(settings.paper);
  const m = marginMm(settings.margins);
  const landscape = settings.orientation === "landscape";
  const sheetW = landscape ? paper.h : paper.w;
  const sheetH = landscape ? paper.w : paper.h;
  // Wrap mode needs its layout CSS in the preview too (settingsToCss carries
  // only the paint style, not the PDF-only fit behavior).
  const wrapCss = settings.tableFit === "wrap" ? "\n" + tableFitCss(settings) : "";
  // The sheet fits the preview width (reflowing when the pane is narrower than
  // the paper) so the whole page is always visible — the Exact PDF tab is the
  // pixel-faithful, paginated view. min-height keeps the empty-page proportions.
  const sheetCss = `
  body { background: #777; margin: 0; padding: 16px; }
  article.markdown-body {
    background: #fff;
    width: 100%;
    max-width: ${sheetW}mm;
    min-height: ${sheetH}mm;
    margin: 0 auto;
    padding-top: ${m.top}mm;
    padding-bottom: ${m.bottom}mm;
    box-shadow: 0 2px 16px rgba(0,0,0,.4);
  }${wrapCss}`;
  return docHtml.replace("</head>", `<style>${sheetCss}</style></head>`);
}

/** Build the standalone HTML document string for `t` (clone of the
 *  already-light-rendered preview, inlined images, vendored CSS + the preset's
 *  settingsToCss). Shared by the HTML export and the live-preview reuse. */
async function buildExportHtml(t, boundary, settings) {
  const clone = preview.cloneNode(true);
  // Drop UI chrome injected after render (copy buttons, mermaid export buttons).
  clone
    .querySelectorAll(".export-btn-group, .copy-btn")
    .forEach((el) => el.remove());
  // The live checkboxes were made interactive by hookTaskListCheckboxes; the
  // exported file has no JS, so render them disabled like GitHub does.
  clone
    .querySelectorAll('input[type="checkbox"]')
    .forEach((cb) => cb.setAttribute("disabled", ""));
  await inlineImages(clone, boundary);
  const bodyHtml = clone.innerHTML;

  // github-markdown.css is attribute-driven (light base, dark only under
  // [data-theme="dark"]); the exported document sets no data-theme, so the
  // light base always wins. forceLightCss is now a defensive no-op on this
  // file — kept in case the vendored CSS ever reintroduces media-query themes.
  let css = forceLightCss(await fetchText("github-markdown.css"));
  if (documentNeedsKatex(bodyHtml)) {
    let katexCss = await fetchText("katex/katex.min.css");
    katexCss = inlineFontUrls(katexCss, await buildKatexFontMap(katexCss));
    css += "\n" + katexCss;
  }
  css += "\n" + EXPORT_PAGE_CSS;
  css += "\n" + settingsToCss(settings);

  return buildHtmlDocument({
    title: baseName(t.path),
    css,
    bodyHtml,
  });
}

/** Serialize the (already light-rendered) preview into one standalone HTML file
 *  and write it via the save_export command. */
async function exportHtml(t, path, boundary, settings) {
  const html = await buildExportHtml(t, boundary, settings);
  await invoke("save_export", { path, data: html, base64Encoded: false });
}

async function fetchText(url) {
  const res = await fetch(url);
  if (!res.ok) throw new Error(`fetch ${url} failed: ${res.status}`);
  return await res.text();
}

/** Replace local (asset:// or relative) <img> sources with data: URLs so the
 *  exported file is standalone. Remote (http/https) and existing data: srcs are
 *  left as-is. Per-image failures are logged and skipped (the original src
 *  stays, still valid online). macOS asset URLs use the asset:// scheme, so the
 *  http(s) check below correctly leaves only true remote images alone. */
async function inlineImages(root, boundary) {
  // Drop out-of-workspace images first so their bytes are never fetched/embedded.
  await neutralizeOutsideWorkspaceImages(root, boundary);
  const imgs = [...root.querySelectorAll("img")];
  await Promise.all(
    imgs.map(async (img) => {
      const src = img.getAttribute("src") || "";
      if (!src || src.startsWith("data:") || /^https?:/i.test(src)) return;
      try {
        const blob = await (await fetch(src)).blob();
        const mime = blob.type || "image/png";
        img.setAttribute(
          "src",
          `data:${mime};base64,` + (await blobToBase64(blob)),
        );
      } catch (e) {
        console.warn("image inline failed:", src, e);
      }
    }),
  );
}

/** Build { "fonts/X.woff2": "data:font/woff2;base64,…" } for every woff2 the
 *  KaTeX CSS references. Only woff2 exists on disk; woff/ttf fallbacks are left
 *  untouched (browsers prefer the inlined woff2 via its format() hint). */
async function buildKatexFontMap(katexCss) {
  const refs = [
    ...new Set(
      [...katexCss.matchAll(/url\((fonts\/[^)]+\.woff2)\)/g)].map((m) => m[1]),
    ),
  ];
  const map = {};
  await Promise.all(
    refs.map(async (ref) => {
      const blob = await (await fetch("katex/" + ref)).blob();
      map[ref] = "data:font/woff2;base64," + (await blobToBase64(blob));
    }),
  );
  return map;
}

/** Add hover-revealed SVG / PNG export buttons to each rendered mermaid block.
 *  Only attaches once renderMermaid has produced an SVG; idempotent across
 *  morphdom updates via the :scope > .export-btn-group existence check. */
function addMermaidExportButtons() {
  for (const pre of preview.querySelectorAll("pre.mermaid")) {
    if (pre.dataset.mvState !== "ok") continue;
    if (pre.querySelector(":scope > .export-btn-group")) continue;
    const group = document.createElement("div");
    group.className = "export-btn-group";
    group.appendChild(makeExportButton("SVG", (btn) => exportMermaidSvg(pre, btn)));
    group.appendChild(makeExportButton("PNG", (btn) => exportMermaidPng(pre, btn)));
    pre.appendChild(group);
  }
}

function makeExportButton(label, onClick) {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "export-btn";
  btn.textContent = label;
  btn.title = `Save diagram as ${label}`;
  btn.addEventListener("click", (ev) => {
    ev.preventDefault();
    ev.stopPropagation();
    onClick(btn);
  });
  return btn;
}

function flashButton(btn, msg, durationMs = 1200) {
  const original = btn.textContent;
  btn.textContent = msg;
  btn.classList.add("ok");
  setTimeout(() => {
    btn.textContent = original;
    btn.classList.remove("ok");
  }, durationMs);
}

/** Re-render the mermaid source with a guaranteed-portable config: light
 *  theme (so exports look right pasted into any document) and HTML labels
 *  disabled (mermaid's default uses <foreignObject>, which WebKit can't
 *  reliably rasterize to canvas — that was the cause of silent PNG failures).
 *  The viewing diagrams' config is restored on the way out. */
async function renderMermaidForExport(src) {
  const exportConfig = {
    startOnLoad: false,
    securityLevel: "strict",
    theme: "default",
    flowchart: { htmlLabels: false },
    sequence: { htmlLabels: false },
    class: { htmlLabels: false },
    state: { htmlLabels: false },
  };
  window.mermaid.initialize(exportConfig);
  try {
    const id = "mmd-export-" + mermaidIdSeq++;
    const { svg } = await window.mermaid.render(id, src);
    return svg;
  } finally {
    // Restore the on-screen config so subsequent live-reload renders keep
    // the user's current theme.
    initMermaid();
  }
}

// Printable width available to the markdown body when shrinking wide tables to
// fit the PDF page. WKWebView's print pipeline ignores both the CSS `@page`
// margin and programmatic NSPrintInfo margins, falling back to its built-in
// ~1-inch (25.4mm) default — so size to that worst case: A4 (210mm) − 2×25.4mm
// = 159.2mm ≈ 602px at 96dpi, minus the .markdown-body horizontal padding
// (2×48px, styles.css), minus an 8px safety buffer. Larger paper (Letter) or
// smaller margins only leave MORE room, so a table that fits this never clips;
// it may just sit a little narrow.
/** Printable width (px) available to the markdown body when shrinking wide
 *  tables to fit. Generalizes the old A4-portrait constant: uses the chosen
 *  paper's width in the active orientation (landscape uses the long edge),
 *  minus WKWebView's ~1in default margins, the .markdown-body padding, and an
 *  8px safety buffer. Only consulted in Scale-to-fit mode. */
function printContentWidthPx(settings) {
  const paper = paperMm(settings.paper);
  const landscape = settings.orientation === "landscape";
  const pageWmm = landscape ? paper.h : paper.w;
  return Math.round(((pageWmm - 2 * 25.4) * 96) / 25.4) - 2 * 48 - 8;
}

/** Shrink each table wider than the printable page so it fits whole instead of
 *  clipping at the right margin — scaling the table as a unit (font and all),
 *  not the rest of the document. Uses `transform: scale()`, NOT `zoom`: WebKit's
 *  print pipeline ignores `zoom` but honors transforms. The table is sized to
 *  its full natural (max-content) width so it scales down un-wrapped, and is
 *  wrapped in a fixed-height `overflow:hidden` div so the layout reserves the
 *  scaled height and clips the now-empty original box. Returns the wrappers so
 *  the caller can unwrap and restore afterward. */
function fitWideTablesForPrint(contentWidthPx) {
  const fitted = [];
  for (const table of preview.querySelectorAll("table")) {
    // Lay the table out at its full natural width (independent of the current
    // window, which is wider than the page) and measure it.
    table.style.width = "max-content";
    table.style.maxWidth = "none";
    const rect = table.getBoundingClientRect();
    if (rect.width <= contentWidthPx + 1) {
      table.style.width = "";
      table.style.maxWidth = "";
      continue;
    }
    const scale = contentWidthPx / rect.width;
    const wrap = document.createElement("div");
    wrap.style.position = "relative";
    wrap.style.width = `${contentWidthPx}px`;
    wrap.style.height = `${Math.ceil(rect.height * scale)}px`;
    wrap.style.overflow = "hidden";
    table.parentNode.insertBefore(wrap, table);
    wrap.appendChild(table);
    // Take the natural-width table out of flow so its box can't influence page
    // pagination; the wrapper's explicit width is the hard clip boundary.
    table.style.position = "absolute";
    table.style.top = "0";
    table.style.left = "0";
    table.style.transform = `scale(${scale})`;
    table.style.transformOrigin = "top left";
    fitted.push({ wrap, table });
  }
  return fitted;
}

/** Keep each heading glued to the block that follows it. WKWebView's print
 *  pipeline ignores `break-after: avoid` (keep-with-next), so instead wrap each
 *  top-level heading together with its next non-heading block in a
 *  `break-inside: avoid` div — break-inside IS honored, so the pair can't split
 *  across a page and the heading is pushed onto the next page with its content
 *  rather than stranded at the foot of one. A heading immediately followed by
 *  another heading is wrapped alone (the lower heading pairs with its own
 *  content). Returns the wrappers for the caller to unwind. */
function keepHeadingsWithNext() {
  const wrapped = [];
  const isHeading = (el) => el && /^H[1-6]$/.test(el.tagName);
  for (const h of [...preview.children]) {
    if (!isHeading(h)) continue;
    const next = h.nextElementSibling;
    const wrap = document.createElement("div");
    wrap.style.breakInside = "avoid";
    preview.insertBefore(wrap, h);
    wrap.appendChild(h);
    if (next && !isHeading(next)) wrap.appendChild(next);
    wrapped.push(wrap);
  }
  return wrapped;
}

/** Undo a set of export-time wrapper divs: move their children back into place
 *  and remove the wrappers. */
function unwrapForPrint(wrappers) {
  for (const wrap of wrappers) {
    const parent = wrap.parentNode;
    if (!parent) continue;
    while (wrap.firstChild) parent.insertBefore(wrap.firstChild, wrap);
    wrap.remove();
  }
}

/** Undo fitWideTablesForPrint: strip the inline sizing/transform and move each
 *  table back out of its wrapper. (The finally block's full re-render would
 *  reconcile this away too, but unwinding explicitly keeps the DOM clean.) */
function unfitWideTables(fitted) {
  for (const { wrap, table } of fitted) {
    table.style.transform = "";
    table.style.transformOrigin = "";
    table.style.position = "";
    table.style.top = "";
    table.style.left = "";
    table.style.width = "";
    table.style.maxWidth = "";
    if (wrap.parentNode) {
      wrap.parentNode.insertBefore(table, wrap);
      wrap.remove();
    }
  }
}

/** Replace every successfully-rendered on-screen Mermaid diagram in the live
 *  preview with an export-config render (light theme, htmlLabels:false → plain
 *  <text> labels). The on-screen config uses <foreignObject> labels, which
 *  WebKit's print pipeline can't rasterize — so without this swap, diagram
 *  labels print blank. Reuses setSvg so the inserted SVG stays inert. The
 *  export's finally block re-renders the live diagrams, restoring the user's
 *  theme. Failed/errored blocks are left untouched. */
async function swapMermaidForPrint() {
  for (const el of preview.querySelectorAll("pre.mermaid")) {
    if (el.dataset.mvState !== "ok") continue;
    const src = el.dataset.mermaidSrc;
    if (!src) continue;
    try {
      const svg = await renderMermaidForExport(src);
      setSvg(el, svg);
    } catch {
      // Keep the on-screen diagram if the export render fails — better a
      // theme-mismatched diagram than a blank one.
    }
  }
}

async function exportMermaidSvg(pre, btn) {
  const src = pre.dataset.mermaidSrc;
  if (!src) return;
  try {
    const path = await dialogApi.save({
      defaultPath: "diagram.svg",
      filters: [{ name: "SVG image", extensions: ["svg"] }],
    });
    if (!path) return;
    const svg = await renderMermaidForExport(src);
    const xml = '<?xml version="1.0" encoding="UTF-8"?>\n' + svg;
    await invoke("save_export", { path, data: xml, base64Encoded: false });
    flashButton(btn, "Saved");
  } catch (e) {
    console.error("SVG export failed", e);
    flashButton(btn, "Failed");
  }
}

async function exportMermaidPng(pre, btn) {
  const src = pre.dataset.mermaidSrc;
  if (!src) return;
  try {
    const path = await dialogApi.save({
      defaultPath: "diagram.png",
      filters: [{ name: "PNG image", extensions: ["png"] }],
    });
    if (!path) return;
    const svgStr = await renderMermaidForExport(src);
    const base64 = await rasterizeSvgStringToPng(svgStr, 2);
    await invoke("save_export", { path, data: base64, base64Encoded: true });
    flashButton(btn, "Saved");
  } catch (e) {
    console.error("PNG export failed", e);
    flashButton(btn, "Failed");
  }
}

/** Rasterize an SVG (as a string) to a PNG, returning base64. The SVG's
 *  viewBox (or width/height attributes) sets the natural pixel size; `scale`
 *  multiplies for Retina crispness. A white fill is laid down first so the
 *  PNG isn't transparent (most viewers show transparent PNGs on black/checker
 *  backgrounds, which makes mermaid diagrams unreadable).
 *
 *  Uses a data: URL rather than blob: — blob: would require adding `blob:`
 *  to the CSP's img-src, which we'd rather not broaden for one feature. The
 *  size overhead for a typical mermaid SVG (a few KB) is negligible. */
async function rasterizeSvgStringToPng(svgStr, scale = 2) {
  const { width: naturalW, height: naturalH } = readSvgNaturalSize(svgStr);
  const dataUrl = svgStringToDataUrl(svgStr);
  const img = await loadImage(dataUrl);
  const canvas = document.createElement("canvas");
  canvas.width = Math.max(1, Math.ceil(naturalW * scale));
  canvas.height = Math.max(1, Math.ceil(naturalH * scale));
  const ctx = canvas.getContext("2d");
  ctx.fillStyle = "#ffffff";
  ctx.fillRect(0, 0, canvas.width, canvas.height);
  ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
  const blob = await new Promise((resolve, reject) => {
    canvas.toBlob(
      (b) => (b ? resolve(b) : reject(new Error("canvas.toBlob returned null"))),
      "image/png",
    );
  });
  return await blobToBase64(blob);
}

function svgStringToDataUrl(svgStr) {
  // UTF-8 → byte array → binary string → base64. TextEncoder handles BMP
  // and non-BMP correctly; btoa alone would mishandle multi-byte chars.
  const bytes = new TextEncoder().encode(svgStr);
  let s = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    s += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return "data:image/svg+xml;base64," + btoa(s);
}

function readSvgNaturalSize(svgStr) {
  const doc = new DOMParser().parseFromString(svgStr, "image/svg+xml");
  const root = doc.documentElement;
  const vb = (root.getAttribute("viewBox") || "").trim();
  if (vb) {
    const parts = vb.split(/[\s,]+/).map(Number);
    if (parts.length === 4 && parts[2] > 0 && parts[3] > 0) {
      return { width: parts[2], height: parts[3] };
    }
  }
  const w = parseFloat(root.getAttribute("width"));
  const h = parseFloat(root.getAttribute("height"));
  return {
    width: Number.isFinite(w) && w > 0 ? w : 800,
    height: Number.isFinite(h) && h > 0 ? h : 600,
  };
}

function loadImage(src) {
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = () => reject(new Error("image load failed"));
    img.src = src;
  });
}

async function blobToBase64(blob) {
  const buf = await blob.arrayBuffer();
  const bytes = new Uint8Array(buf);
  // String.fromCharCode(...big_array) blows the stack; chunk into 32K windows.
  let s = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    s += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(s);
}

/** Render every comrak math span via KaTeX. Each span starts as
 *  <span data-math-style="inline|display">SRC</span>; after render it has
 *  KaTeX HTML inside plus a dataset.mathState marker that the morphdom
 *  diff uses to skip unchanged spans on live reload (mirrors the mermaid
 *  preservation pattern). */
function renderMath() {
  if (!window.katex) return;
  for (const el of preview.querySelectorAll("span[data-math-style]")) {
    if (el.dataset.mathState) continue;
    const source = (el.textContent || "").trim();
    const displayMode = el.getAttribute("data-math-style") === "display";
    try {
      window.katex.render(source, el, {
        displayMode,
        // Render parse errors inline (red) instead of throwing — one bad
        // expression must not break the rest of the document.
        throwOnError: false,
        output: "html",
      });
    } catch (e) {
      console.error("KaTeX render failed", e);
      el.classList.add("math-error");
      el.textContent = source;
    }
    el.dataset.mathState = "ok";
    el.dataset.mathSrc = source;
  }
}

/** Attach a hover-revealed "Copy" button to every code block. Idempotent:
 *  morphdom strips the button on each render (it isn't in the incoming HTML),
 *  so we just re-attach. Mermaid blocks are skipped — their textContent is
 *  source code, but the user already sees a rendered diagram and would expect
 *  a different affordance there. */
function addCopyButtons() {
  for (const pre of preview.querySelectorAll("pre")) {
    if (pre.classList.contains("mermaid")) continue;
    if (pre.classList.contains("code-view")) continue;
    if (pre.querySelector(":scope > .copy-btn")) continue;
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "copy-btn";
    btn.setAttribute("aria-label", "Copy code");
    btn.textContent = "Copy";
    btn.addEventListener("click", (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      onCopyButtonClick(btn, pre);
    });
    pre.appendChild(btn);
  }
}

async function onCopyButtonClick(btn, pre) {
  const code = pre.querySelector(":scope > code");
  // textContent gives the raw source: syntect's <span> tokens flatten back to
  // the original characters, and the newlines between them are real text nodes.
  const text = (code || pre).textContent || "";
  await copyText(text);
  btn.textContent = "Copied";
  btn.classList.add("ok");
  setTimeout(() => {
    btn.textContent = "Copy";
    btn.classList.remove("ok");
  }, 1200);
}

/* ---- Review Mode ---- */

const ANNOTATABLE_TAGS = new Set([
  "P", "H1", "H2", "H3", "H4", "H5", "H6", "LI", "PRE", "BLOCKQUOTE",
]);

function annotatableBlocks() {
  return [...preview.querySelectorAll("[data-sourcepos]")].filter(
    (el) => ANNOTATABLE_TAGS.has(el.tagName) && !el.classList.contains("mermaid"),
  );
}

/** A block's source text with our injected UI stripped, normalized the same way
 *  quoteBlock normalizes — so it matches reanchorReviews keys exactly. */
function blockText(block) {
  const clone = block.cloneNode(true);
  for (const el of clone.querySelectorAll(
    ".review-gutter, .review-card, .review-input, .copy-btn",
  )) {
    el.remove();
  }
  return quoteBlock(clone.textContent, Infinity);
}

/** postRender hook: re-anchor against the fresh DOM, then inject gutter + and
 *  cards. Removes its own prior nodes first so it is idempotent across patches. */
function renderReviewMarkers(t) {
  for (const el of preview.querySelectorAll(
    ".review-gutter, .review-card, .review-input, .review-bar",
  )) {
    el.remove();
  }
  preview.classList.toggle("reviewing", !!t.reviewMode);
  if (!t.reviewMode) {
    for (const el of preview.querySelectorAll(".reviewed")) {
      el.classList.remove("reviewed");
    }
    return;
  }

  if (t.reviews && t.reviews.length) {
    const newBlocks = annotatableBlocks().map((b) => ({
      sourcepos: b.dataset.sourcepos,
      text: blockText(b),
    }));
    const { anchored, orphaned } = reanchorReviews(t.reviews, newBlocks);
    t.reviews = anchored;
    if (orphaned.length) {
      t.orphanedReviews = (t.orphanedReviews || []).concat(orphaned);
    }
  }

  renderReviewBar(t);

  for (const block of annotatableBlocks()) {
    const sp = block.dataset.sourcepos;
    const existing = (t.reviews || []).find((r) => r.sourcepos === sp);
    block.appendChild(makeGutterButton(t, block));
    if (existing) {
      block.classList.add("reviewed");
      block.appendChild(makeReviewCard(t, existing));
    } else {
      block.classList.remove("reviewed");
    }
  }
}

function makeGutterButton(t, block) {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "review-gutter";
  btn.textContent = "+";
  btn.setAttribute("aria-label", "Add review comment");
  btn.addEventListener("click", (ev) => {
    ev.preventDefault();
    ev.stopPropagation();
    openCommentBox(t, block, null);
  });
  return btn;
}

function makeReviewCard(t, review) {
  const card = document.createElement("div");
  card.className = "review-card";

  const text = document.createElement("span");
  text.className = "review-comment-text";
  text.textContent = review.comment;
  text.title = "Click to edit";
  text.addEventListener("click", (ev) => {
    ev.stopPropagation();
    openCommentBox(t, null, review);
  });

  const del = document.createElement("button");
  del.type = "button";
  del.className = "review-delete";
  del.textContent = "×";
  del.setAttribute("aria-label", "Delete comment");
  del.addEventListener("click", (ev) => {
    ev.preventDefault();
    ev.stopPropagation();
    t.reviews = (t.reviews || []).filter((r) => r !== review);
    renderReviewMarkers(t);
  });

  card.append(text, del);
  return card;
}

/** Inline editor under a block. `block` for a new comment, `existing` to edit. */
function openCommentBox(t, block, existing) {
  const prior = preview.querySelector(".review-input");
  if (prior) prior.remove();

  const host = block || findBlockForSourcepos(existing.sourcepos);
  if (!host) return;

  const box = document.createElement("div");
  box.className = "review-input";
  const input = document.createElement("textarea");
  input.rows = 2;
  input.value = existing ? existing.comment : "";
  input.placeholder = "Comment…";
  box.appendChild(input);

  const actions = document.createElement("div");
  actions.className = "review-input-actions";
  const saveBtn = document.createElement("button");
  saveBtn.type = "button";
  saveBtn.className = "review-save-btn";
  saveBtn.textContent = "Save";
  const cancelBtn = document.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.className = "review-cancel-btn";
  cancelBtn.textContent = "Cancel";
  actions.append(saveBtn, cancelBtn);
  box.appendChild(actions);

  host.appendChild(box);
  input.focus();

  const commit = () => {
    const val = input.value.trim();
    if (val) {
      if (existing) {
        existing.comment = val;
      } else {
        if (!t.reviews) t.reviews = [];
        t.reviews.push({
          sourcepos: host.dataset.sourcepos,
          quotedText: blockText(host),
          comment: val,
        });
      }
    }
    renderReviewMarkers(t);
  };
  const dismiss = () => renderReviewMarkers(t);

  saveBtn.addEventListener("click", (ev) => {
    ev.preventDefault();
    ev.stopPropagation();
    commit();
  });
  cancelBtn.addEventListener("click", (ev) => {
    ev.preventDefault();
    ev.stopPropagation();
    dismiss();
  });
  input.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter" && !ev.shiftKey) {
      ev.preventDefault();
      commit();
    } else if (ev.key === "Escape") {
      ev.preventDefault();
      dismiss();
    }
  });
}

function findBlockForSourcepos(sp) {
  return [...preview.querySelectorAll("[data-sourcepos]")].find(
    (el) => el.dataset.sourcepos === sp,
  );
}

function renderReviewBar(t) {
  const bar = document.createElement("div");
  bar.className = "review-bar";

  const hint = document.createElement("div");
  hint.className = "review-hint";

  if (t.mcpRequestId != null) {
    bar.classList.add("mcp");
    hint.textContent = "💬 " + mcpHintText(basename(t.path), t.mcpInstructions);
    const decline = document.createElement("button");
    decline.type = "button";
    decline.className = "review-decline-btn";
    decline.textContent = "Decline";
    decline.title = "Tell Claude you're skipping this review";
    decline.addEventListener("click", (ev) => {
      ev.preventDefault();
      declineMcpReview(t);
    });
    const row = document.createElement("div");
    row.className = "review-mcp-row";
    row.append(hint, decline);
    bar.appendChild(row);
  } else {
    hint.textContent =
      "Comment on any block (hover for the +), then Finish & Copy to paste your review into Claude Code.";
    bar.appendChild(hint);
  }

  const note = document.createElement("textarea");
  note.className = "review-general-note";
  note.rows = 2;
  note.placeholder = "General note about this document (optional)";
  note.value = t.generalNote || "";
  note.addEventListener("input", () => {
    t.generalNote = note.value;
  });

  bar.appendChild(note);
  preview.prepend(bar);
}

/** Decline Claude's pending review request and exit review mode. The reply is
 *  best-effort — a dead proxy just means nobody is listening anymore. */
function declineMcpReview(t) {
  const requestId = t.mcpRequestId;
  t.reviews = [];
  t.orphanedReviews = [];
  t.generalNote = "";
  t.reviewMode = false;
  t.mcpRequestId = null;
  t.mcpInstructions = "";
  renderTabBar();
  // Retained nodes still carry this review's chrome; the reattach path won't
  // re-run renderReviewMarkers to strip it.
  if (t === activeTab()) renderReviewMarkers(t);
  else domCache.delete(t.path);
  invoke("mcp_review_result", { requestId, review: null }).catch(() => {});
}

/** Finish a review: commit any open comment box, then deliver it — to the
 *  waiting MCP request when Claude asked for the review, else to the
 *  clipboard — clear the annotations, exit review mode, and confirm with a
 *  toast. On delivery failure the review is kept (clipboard path) or falls
 *  back to the clipboard (MCP path) so the user's work is never lost. */
async function finishReview(t) {
  const pendingSave = preview.querySelector(".review-input .review-save-btn");
  if (pendingSave) pendingSave.click();

  const hasContent =
    (t.reviews && t.reviews.length > 0) ||
    (t.orphanedReviews && t.orphanedReviews.length > 0) ||
    (t.generalNote || "").trim() !== "";
  const rel = relativeToRoot(t.path, treeRoot) || basename(t.path);
  const text = hasContent
    ? formatReview(t.reviews || [], t.generalNote || "", rel, t.orphanedReviews || [])
    : "";

  if (t.mcpRequestId != null) {
    const requestId = t.mcpRequestId;
    const instructions = t.mcpInstructions;
    t.mcpRequestId = null;
    t.mcpInstructions = "";
    const review = hasContent
      ? text
      : `Review of ${rel}\n\nThe user finished the review without comments.\n`;
    try {
      await invoke("mcp_review_result", { requestId, review });
      showTransientMessage("Review sent to Claude Code");
    } catch (e) {
      console.error("mcp_review_result failed", e);
      // Claude's session is gone — preserve the user's work on the clipboard.
      const copied = hasContent ? await copyText(text) : true;
      if (!copied) {
        t.mcpRequestId = requestId;
        t.mcpInstructions = instructions;
        showTransientError("Couldn't deliver or copy the review");
        return; // keep the review intact so the user can retry
      }
      showTransientError("Claude is gone — review copied to clipboard instead");
    }
  } else if (hasContent) {
    const copied = await copyText(text);
    if (!copied) {
      showTransientError("Couldn't copy the review to the clipboard");
      return; // keep the review intact so the user can retry
    }
    showTransientMessage("Review copied — paste into Claude Code");
  }
  t.reviews = [];
  t.orphanedReviews = [];
  t.generalNote = "";
  t.reviewMode = false;
  renderTabBar();
  // The delivery above awaits, so the user can have switched away: the retained
  // nodes would still show cards for a review that has already been sent.
  if (t === activeTab()) renderReviewMarkers(t);
  else domCache.delete(t.path);
}

/* ---- Link handling ---- */

const URL_SCHEME = /^[a-z][a-z0-9+.\-]*:/i;

function isExternalUrl(href) {
  return URL_SCHEME.test(href);
}

function annotateLinks() {
  for (const a of preview.querySelectorAll("a[href]")) {
    const href = a.getAttribute("href");
    if (!href) continue;
    if (isExternalUrl(href)) {
      a.title = `${href}\n(⌘-click to open in browser)`;
    } else {
      a.title = href;
    }
  }
}

/** Asset-protocol URL for a local (relative or absolute) image path, resolved
 *  against the document's directory. Returns null for remote/data/already-asset
 *  srcs, which the WebView loads as-is. */
function localImageUrl(baseDir, src) {
  if (!src || isExternalUrl(src)) return null;
  return convertFileSrc(resolveRelative(baseDir, src));
}

/** Rewrite local <img> sources to asset:// URLs so the WebView can load files
 *  next to the document (a bare relative/absolute path is not fetchable from
 *  the tauri://localhost origin). */
function resolveImages(baseDir) {
  // Files outside the opened workspace must never be embedded into an export
  // (a malicious doc could reference ~/.ssh/id_rsa). Use the tree root as the
  // boundary so in-project images still inline; fall back to the document's own
  // directory when no folder is open.
  const boundary = treeRoot || baseDir;
  for (const img of preview.querySelectorAll("img[src]")) {
    const rawSrc = img.getAttribute("src");
    const url = localImageUrl(baseDir, rawSrc);
    if (!url) continue;
    img.src = url;
    const resolved = resolveRelative(baseDir, rawSrc);
    img.dataset.localPath = resolved;
    if (isPathInsideDir(resolved, boundary)) {
      delete img.dataset.exportBlocked;
    } else {
      img.dataset.exportBlocked = "1";
    }
  }
}

/** Strip the `src` from any local image that escapes `boundary`, so export
 *  never embeds (HTML) or renders (PDF) a file outside the opened workspace.
 *  `data-export-blocked` is a fast textual first pass; `path_within_dir` (Rust)
 *  is the authoritative check — it canonicalizes, so an in-workspace symlink
 *  pointing at e.g. ~/.ssh/id_rsa is caught too. */
async function neutralizeOutsideWorkspaceImages(root, boundary) {
  await Promise.all(
    [...root.querySelectorAll("img")].map(async (img) => {
      const local = img.dataset.localPath;
      if (!local) return; // remote / data: image — not a local file
      if (img.dataset.exportBlocked === "1") {
        img.removeAttribute("src");
        return;
      }
      const ok = await invoke("path_within_dir", {
        path: local,
        dir: boundary,
      }).catch(() => false);
      if (!ok) img.removeAttribute("src");
    }),
  );
}

/** Resolve a markdown link's href against the active tab's directory. */
function resolveRelative(baseDir, href) {
  let p = href.split("#")[0].split("?")[0];
  try {
    p = decodeURIComponent(p);
  } catch (_) {}
  if (p.startsWith("/")) return p;
  const segs = baseDir.split("/").filter(Boolean);
  for (const seg of p.split("/")) {
    if (seg === "" || seg === ".") continue;
    if (seg === "..") segs.pop();
    else segs.push(seg);
  }
  return "/" + segs.join("/");
}

preview.addEventListener("click", async (ev) => {
  const a = ev.target.closest("a[href]");
  if (!a || !preview.contains(a)) return;
  const href = a.getAttribute("href");
  if (!href) return;

  // Always intercept; default would navigate the WebView and destroy app state.
  ev.preventDefault();

  // Fragment-only: scroll within the current document.
  if (href.startsWith("#")) {
    let target = null;
    try {
      target = preview.querySelector(href);
    } catch (_) {}
    if (!target) {
      // Fragments emitted by comrak's header_id_prefix look like "md-h-foo".
      target = preview.querySelector(`[id="${CSS.escape(href.slice(1))}"]`);
    }
    if (target) target.scrollIntoView({ behavior: "smooth", block: "start" });
    return;
  }

  // Absolute URL (http, https, mailto, ftp, etc.): require ⌘ to open.
  if (isExternalUrl(href)) {
    if (ev.metaKey || ev.ctrlKey) {
      try {
        await invoke("open_url", { url: href });
      } catch (e) {
        console.error("open_url failed", e);
      }
    }
    return;
  }

  // Relative path: resolve against the active tab's directory.
  const tab = activeTab();
  if (!tab) return;
  const resolved = resolveRelative(parentDir(tab.path), href);

  if (MARKDOWN_EXT.test(resolved)) {
    if (ev.metaKey || ev.ctrlKey) {
      await openSticky(resolved);
    } else {
      await openPreview(resolved);
    }
  } else if (ev.metaKey || ev.ctrlKey) {
    try {
      await invoke("open_path", { path: resolved });
    } catch (e) {
      // A refusal (missing file, or a launchable/executable type the backend
      // declines to hand to the system opener) used to be console-only, so the
      // ⌘-click just looked like a dead link. Say why.
      console.error("open_path failed", e);
      showTransientError(`Can't open ${baseName(resolved)}: ${e}`);
    }
  }
  // Plain click on a non-markdown relative path: no-op (tooltip shows path).
});

function showError(msg) {
  preview.hidden = false;
  previewEmpty.hidden = true;
  modelShownPath = null;
  preview.replaceChildren();
  const div = document.createElement("div");
  div.style.color = "#cf222e";
  div.style.padding = "12px 16px";
  div.textContent = "Failed to render: " + msg;
  preview.appendChild(div);
  liveRender = null;
}

/* ---- Scroll anchoring across live reloads ---- */

function parseStartLine(pos) {
  if (!pos) return null;
  const m = /^(\d+):/.exec(pos);
  return m ? parseInt(m[1], 10) : null;
}

function captureAnchor() {
  const paneRect = previewScroll.getBoundingClientRect();
  const nodes = preview.querySelectorAll("[data-sourcepos]");
  for (const node of nodes) {
    const rect = node.getBoundingClientRect();
    if (rect.bottom >= paneRect.top + 2) {
      const line = parseStartLine(node.getAttribute("data-sourcepos"));
      if (line != null) {
        return { line, offset: rect.top - paneRect.top };
      }
    }
  }
  return null;
}

function restoreAnchor(anchor) {
  const nodes = preview.querySelectorAll("[data-sourcepos]");
  let best = null;
  let bestDelta = Infinity;
  for (const node of nodes) {
    const line = parseStartLine(node.getAttribute("data-sourcepos"));
    if (line == null) continue;
    const delta = Math.abs(line - anchor.line);
    if (delta < bestDelta) {
      bestDelta = delta;
      best = node;
    }
  }
  if (!best) return;
  const paneRect = previewScroll.getBoundingClientRect();
  const targetRect = best.getBoundingClientRect();
  const correction = targetRect.top - paneRect.top - anchor.offset;
  previewScroll.scrollTop += correction;
}

/* ---- Edit actions (shared by Edit menu and right-click menu) ---- */

async function actionCopySelection() {
  await copyText(selectedText());
}

async function actionCopySource() {
  const t = activeTab();
  if (!t) return;
  try {
    const src = await invoke("read_source", { path: t.path });
    await copyText(src);
  } catch (e) {
    console.error("read_source failed", e);
  }
}

async function runEditAction(name) {
  const t = activeTab();
  const kind = t ? viewKind(t.path) : "code";
  const labels = { image: "images", pdf: "PDFs", sheet: "spreadsheets", model: "3D models" };
  if (
    t &&
    !isEditable(kind) &&
    (name === "copy-source" || name === "toggle-raw" || name === "toggle-edit")
  ) {
    showTransientError(`Not available for ${labels[kind] || "this file type"}.`);
    return;
  }
  if (t && !hasRawToggle(kind) && name === "toggle-raw") {
    showTransientError("Raw view isn't available for this file type.");
    return;
  }
  switch (name) {
    case "copy-source":
      await actionCopySource();
      break;
    case "toggle-raw":
      onToggleRaw();
      break;
    case "toggle-edit":
      await onToggleEdit();
      break;
    case "save":
      await saveActive();
      break;
    case "find":
      openFind();
      break;
    case "search-files":
      if (treeRoot) enterSearchMode(treeRoot, { treeRoot });
      break;
  }
}

/* ---- Custom context menu ---- */

const EDITABLE_SELECTOR = ".CodeMirror, textarea, input:not([type=checkbox])";

async function clipboardReadText() {
  try {
    return await navigator.clipboard.readText();
  } catch (e) {
    console.error("clipboard read failed", e);
    showTransientError("Paste failed — clipboard not available. Try ⌘V.");
    return null;
  }
}

// Reads/writes the focused editable through CodeMirror's API when inside the
// editor, else through the field's native selection range. Both copy via the
// shared copyText (system clipboard) and paste via clipboardReadText, so the
// system clipboard is the single source of truth — pasting also works from
// other apps, and copying here pastes into them.
function editableOps(el) {
  if (cm && el.closest(".CodeMirror")) {
    return {
      hasSelection: () => cm.somethingSelected(),
      getSelection: () => cm.getSelection(),
      replaceSelection: (text) => {
        cm.replaceSelection(text);
        cm.focus();
      },
      selectAll: () => {
        cm.execCommand("selectAll");
        cm.focus();
      },
    };
  }
  return {
    hasSelection: () => el.selectionStart !== el.selectionEnd,
    getSelection: () => el.value.slice(el.selectionStart, el.selectionEnd),
    replaceSelection: (text) => {
      const start = el.selectionStart;
      el.setRangeText(text, start, el.selectionEnd, "end");
      el.dispatchEvent(new Event("input", { bubbles: true }));
      el.focus();
    },
    selectAll: () => {
      el.focus();
      el.select();
    },
  };
}

function buildEditableContextMenu(el, x, y) {
  const ops = editableOps(el);
  const hasSel = ops.hasSelection();
  const mod = IS_MAC ? "⌘" : "Ctrl+";
  const items = [
    {
      label: "Cut",
      shortcut: `${mod}X`,
      disabled: !hasSel,
      action: async () => {
        if (ops.hasSelection() && (await copyText(ops.getSelection()))) {
          ops.replaceSelection("");
        }
      },
    },
    {
      label: "Copy",
      shortcut: `${mod}C`,
      disabled: !hasSel,
      action: () => {
        if (ops.hasSelection()) copyText(ops.getSelection());
      },
    },
    {
      label: "Paste",
      shortcut: `${mod}V`,
      action: async () => {
        const text = await clipboardReadText();
        if (text) ops.replaceSelection(text);
      },
    },
    "---",
    { label: "Select All", shortcut: `${mod}A`, action: () => ops.selectAll() },
  ];
  buildContextMenu(items, x, y);
}

const ctxMenu = document.createElement("div");
ctxMenu.className = "ctx-menu";
ctxMenu.hidden = true;
document.body.appendChild(ctxMenu);

function hideContextMenu() {
  ctxMenu.hidden = true;
  ctxMenu.replaceChildren();
}

function buildContextMenu(items, x, y) {
  ctxMenu.replaceChildren();
  for (const item of items) {
    if (item === "---") {
      const sep = document.createElement("div");
      sep.className = "ctx-separator";
      ctxMenu.appendChild(sep);
      continue;
    }
    const el = document.createElement("div");
    el.className = "ctx-item";
    if (item.disabled) el.classList.add("disabled");
    const label = document.createElement("span");
    label.textContent = item.label;
    el.appendChild(label);
    if (item.shortcut) {
      const sc = document.createElement("span");
      sc.className = "ctx-shortcut";
      sc.textContent = item.shortcut;
      el.appendChild(sc);
    }
    if (!item.disabled) {
      el.addEventListener("mousedown", (ev) => {
        ev.preventDefault();
        hideContextMenu();
        Promise.resolve().then(item.action).catch((e) => console.error(e));
      });
    }
    ctxMenu.appendChild(el);
  }
  ctxMenu.hidden = false;
  ctxMenu.style.left = "0px";
  ctxMenu.style.top = "0px";
  const w = ctxMenu.offsetWidth;
  const h = ctxMenu.offsetHeight;
  const clampedX = Math.min(x, window.innerWidth - w - 4);
  const clampedY = Math.min(y, window.innerHeight - h - 4);
  ctxMenu.style.left = Math.max(2, clampedX) + "px";
  ctxMenu.style.top = Math.max(2, clampedY) + "px";
}

function selectedText() {
  const sel = window.getSelection();
  return sel ? sel.toString() : "";
}

async function copyText(text) {
  if (!text) return false;
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch (e) {
    console.error("clipboard write failed", e);
    return false;
  }
}

function relativeToRoot(path, root) {
  if (!root) return path;
  if (path === root) return "";
  const sep = root.endsWith("/") || root.endsWith("\\") ? "" : "/";
  const prefix = root + sep;
  if (path.startsWith(prefix)) return path.slice(prefix.length);
  return path;
}

document.addEventListener("contextmenu", (ev) => {
  ev.preventDefault();

  // Inside an editable area (the CodeMirror editor, or a plain input/textarea
  // like the search box, inline rename, or a review note) show a compact
  // Cut/Copy/Paste menu instead of macOS's giant native text menu — and
  // instead of our preview menu, which has no paste.
  const editable =
    ev.target instanceof Element ? ev.target.closest(EDITABLE_SELECTOR) : null;
  if (editable) {
    buildEditableContextMenu(editable, ev.clientX, ev.clientY);
    return;
  }

  const items = [];
  const text = selectedText();
  const tab = activeTab();

  const treeRow =
    ev.target instanceof Element
      ? ev.target.closest("li[data-path]")
      : null;
  if (treeRow && tree.contains(treeRow)) {
    const absolute = treeRow.dataset.path;
    const isDir = treeRow.dataset.isDir === "1";
    const relative = relativeToRoot(absolute, treeRoot);
    const dir = dirForNewEntry(treeRow);
    const depth = depthOf(treeRow) + (isDir ? 1 : 0);

    if (isDir) {
      items.push({
        label: "Search in Folder…",
        action: () => enterSearchMode(absolute, { treeRoot }),
      });
      items.push("---");
    }
    items.push({
      label: "New File…",
      action: async () => {
        if (isDir) await ensureExpanded(treeRow);
        await createTreeEntry(newEntryContainer(treeRow, isDir), dir, depth, false);
      },
    });
    items.push({
      label: "New Folder…",
      action: async () => {
        if (isDir) await ensureExpanded(treeRow);
        await createTreeEntry(newEntryContainer(treeRow, isDir), dir, depth, true);
      },
    });
    items.push("---");
    items.push({ label: "Rename…", action: () => renameTreeEntry(treeRow) });
    if (!isDir) {
      items.push({ label: "Duplicate", action: () => duplicateTreeEntry(treeRow) });
    }
    if (!isDir && isHtmlPath(absolute)) {
      items.push({ label: "Open in Browser", action: () => openInBrowser(absolute) });
    }
    items.push({ label: "Delete", action: () => deleteTreeEntry(treeRow) });
    items.push("---");
    items.push({
      label: "Copy Relative Path",
      action: () => copyText(relative),
      disabled: !relative,
    });
    items.push({ label: "Copy Absolute Path", action: () => copyText(absolute) });
    buildContextMenu(items, ev.clientX, ev.clientY);
    return;
  }

  // Right-click on the sidebar background (header, padding, empty area below
  // the tree) → offer to create files/folders and search the entire open tree.
  const sidebar =
    ev.target instanceof Element ? ev.target.closest("#sidebar") : null;
  if (sidebar && treeRoot) {
    items.push({
      label: "New File…",
      action: () => createTreeEntry(tree, treeRoot, 1, false),
    });
    items.push({
      label: "New Folder…",
      action: () => createTreeEntry(tree, treeRoot, 1, true),
    });
    items.push("---");
    items.push({
      label: "Search in Folder…",
      action: () => enterSearchMode(treeRoot, { treeRoot }),
    });
    buildContextMenu(items, ev.clientX, ev.clientY);
    return;
  }

  if (text) {
    items.push({
      label: "Copy",
      shortcut: "⌘C",
      action: actionCopySelection,
    });
  }

  if (tab) {
    const kind = viewKind(tab.path);
    const menuLenBefore = items.length;
    if (isEditable(kind)) {
      items.push({
        label: "Copy Source",
        action: actionCopySource,
      });
    }
    if (hasRawToggle(kind)) {
      if (items.length > menuLenBefore) items.push("---");
      items.push({
        label: tab.raw ? "Show Rendered" : "Show Raw",
        action: onToggleRaw,
      });
    }
  }

  if (items.length === 0) return;
  buildContextMenu(items, ev.clientX, ev.clientY);
});

document.addEventListener("mousedown", (ev) => {
  if (!ctxMenu.hidden && !ctxMenu.contains(ev.target)) hideContextMenu();
});
document.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape") hideContextMenu();
});
window.addEventListener("blur", hideContextMenu);
window.addEventListener("resize", hideContextMenu);
previewScroll.addEventListener("scroll", hideContextMenu);

/* ---- Resizable splitter ---- */
(() => {
  let dragging = false;
  splitter.addEventListener("mousedown", (e) => {
    dragging = true;
    splitter.classList.add("dragging");
    e.preventDefault();
  });
  window.addEventListener("mousemove", (e) => {
    if (!dragging) return;
    const min = 160;
    const max = Math.max(min + 100, window.innerWidth - 200);
    const w = Math.min(max, Math.max(min, e.clientX));
    document.documentElement.style.setProperty("--sidebar-width", `${w}px`);
  });
  window.addEventListener("mouseup", () => {
    if (dragging) {
      dragging = false;
      splitter.classList.remove("dragging");
    }
  });
})();

/* ---- Editor splitter ---- */
(() => {
  let dragging = false;
  editorSplitter.addEventListener("mousedown", (e) => {
    dragging = true;
    editorSplitter.classList.add("dragging");
    e.preventDefault();
  });
  window.addEventListener("mousemove", (e) => {
    if (!dragging) return;
    const rect = paneBody.getBoundingClientRect();
    const min = 200;
    const max = Math.max(min + 100, rect.width - 200);
    const w = Math.min(max, Math.max(min, e.clientX - rect.left));
    document.documentElement.style.setProperty("--editor-width", `${w}px`);
    if (cm) cm.refresh();
  });
  window.addEventListener("mouseup", () => {
    if (dragging) {
      dragging = false;
      editorSplitter.classList.remove("dragging");
    }
  });
})();

/* ---- In-document find ---- */

const findBar = document.getElementById("find-bar");
const findInput = document.getElementById("find-input");
const findCount = document.getElementById("find-count");
const findCaseBtn = document.getElementById("find-case");
const findWordBtn = document.getElementById("find-word");
const findPrevBtn = document.getElementById("find-prev");
const findNextBtn = document.getElementById("find-next");
const findCloseBtn = document.getElementById("find-close");

const HIGHLIGHT_SUPPORTED =
  typeof CSS !== "undefined" &&
  CSS.highlights &&
  typeof Highlight !== "undefined";

const findState = {
  caseSensitive: false,
  wholeWord: false,
  matches: [], // Range[]
  current: -1,
};

function findOpen() {
  return !findBar.hidden;
}

function openFind() {
  const t = activeTab();
  if (!t) return;
  if (viewKind(t.path) === "pdf") {
    showTransientError("Use the PDF viewer's own search for PDF files.");
    return;
  }
  if (viewKind(t.path) === "model") {
    showTransientError("Find isn't available for 3D models.");
    return;
  }
  const sel = selectedText();
  if (sel && sel.length <= 200 && !sel.includes("\n")) {
    findInput.value = sel;
  }
  findBar.hidden = false;
  findInput.focus();
  findInput.select();
  runFind({ keepCurrent: false });
}

function closeFind() {
  findBar.hidden = true;
  clearFindHighlights();
  findState.matches = [];
  findState.current = -1;
}

function clearFindHighlights() {
  if (!HIGHLIGHT_SUPPORTED) return;
  CSS.highlights.delete("search-match");
  CSS.highlights.delete("search-current");
}

/** Flatten the preview's text into one string plus an offset→node map,
 *  skipping rendered mermaid diagrams. */
function collectFindSegments() {
  const walker = document.createTreeWalker(preview, NodeFilter.SHOW_TEXT, {
    acceptNode(node) {
      if (!node.nodeValue) return NodeFilter.FILTER_REJECT;
      const parent = node.parentElement;
      if (!parent) return NodeFilter.FILTER_ACCEPT;
      if (parent.closest("pre.mermaid")) return NodeFilter.FILTER_REJECT;
      if (parent.closest("[data-math-style]")) return NodeFilter.FILTER_REJECT;
      return NodeFilter.FILTER_ACCEPT;
    },
  });
  let text = "";
  const segs = []; // { node, start } — start is the offset of node within text
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    segs.push({ node: n, start: text.length });
    text += n.nodeValue;
  }
  return { text, segs };
}

/** Map a global text offset to its containing node and local offset. */
function locateFindOffset(segs, offset) {
  let lo = 0;
  let hi = segs.length - 1;
  let found = 0;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (segs[mid].start <= offset) {
      found = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  const seg = segs[found];
  return { node: seg.node, offset: offset - seg.start };
}

function findRangeFor(segs, start, end) {
  const a = locateFindOffset(segs, start);
  const b = locateFindOffset(segs, end);
  const range = document.createRange();
  range.setStart(a.node, a.offset);
  range.setEnd(b.node, b.offset);
  return range;
}

function runFind({ keepCurrent = true, scroll = true } = {}) {
  const query = findInput.value;
  const { text, segs } = collectFindSegments();
  const spans = segs.length
    ? findMatches(text, query, {
        caseSensitive: findState.caseSensitive,
        wholeWord: findState.wholeWord,
      })
    : [];
  const prev = keepCurrent ? findState.current : -1;
  findState.matches = spans.map(([s, e]) => findRangeFor(segs, s, e));
  if (findState.matches.length === 0) {
    findState.current = -1;
  } else {
    findState.current = Math.min(
      Math.max(prev, 0),
      findState.matches.length - 1,
    );
  }
  paintFindHighlights();
  updateFindCount(query);
  if (scroll && findState.current >= 0) scrollToFindCurrent();
}

function paintFindHighlights() {
  if (!HIGHLIGHT_SUPPORTED) return;
  CSS.highlights.delete("search-match");
  CSS.highlights.delete("search-current");
  if (findState.matches.length === 0) return;
  CSS.highlights.set("search-match", new Highlight(...findState.matches));
  if (findState.current >= 0) {
    const cur = new Highlight(findState.matches[findState.current]);
    cur.priority = 1;
    CSS.highlights.set("search-current", cur);
  }
}

function updateFindCount(query) {
  const n = findState.matches.length;
  if (!query) {
    findCount.textContent = "";
    findBar.classList.remove("no-match");
    return;
  }
  if (n === 0) {
    findCount.textContent = "No results";
    findBar.classList.add("no-match");
    return;
  }
  findBar.classList.remove("no-match");
  findCount.textContent = `${findState.current + 1} / ${n}`;
}

function scrollToFindCurrent() {
  const range = findState.matches[findState.current];
  if (!range) return;
  const rect = range.getBoundingClientRect();
  const paneRect = previewScroll.getBoundingClientRect();
  if (rect.top < paneRect.top || rect.bottom > paneRect.bottom) {
    const target =
      previewScroll.scrollTop +
      (rect.top - paneRect.top) -
      paneRect.height / 3;
    previewScroll.scrollTop = Math.max(0, target);
  }
}

function findStep(delta) {
  const n = findState.matches.length;
  if (n === 0) return;
  findState.current = (findState.current + delta + n) % n;
  paintFindHighlights();
  updateFindCount(findInput.value);
  scrollToFindCurrent();
}

function toggleFindOption(key, btn) {
  findState[key] = !findState[key];
  btn.setAttribute("aria-pressed", findState[key] ? "true" : "false");
  runFind({ keepCurrent: false });
  findInput.focus();
}

findInput.addEventListener("input", () => runFind({ keepCurrent: false }));
findCaseBtn.addEventListener("click", () =>
  toggleFindOption("caseSensitive", findCaseBtn),
);
findWordBtn.addEventListener("click", () =>
  toggleFindOption("wholeWord", findWordBtn),
);
findPrevBtn.addEventListener("click", () => findStep(-1));
findNextBtn.addEventListener("click", () => findStep(1));
findCloseBtn.addEventListener("click", () => closeFind());

findInput.addEventListener("keydown", (ev) => {
  if (ev.key === "Enter") {
    ev.preventDefault();
    findStep(ev.shiftKey ? -1 : 1);
  }
});

// ⌘G / ⇧⌘G navigate and Esc closes while the bar is open. (⌘F is delivered by
// the native Find… menu accelerator, not here.)
document.addEventListener("keydown", (ev) => {
  if (!findOpen()) return;
  const meta = ev.metaKey || ev.ctrlKey;
  if (meta && (ev.key === "g" || ev.key === "G")) {
    ev.preventDefault();
    findStep(ev.shiftKey ? -1 : 1);
  } else if (ev.key === "Escape") {
    ev.preventDefault();
    closeFind();
  }
});

/* ---- Update check & auto-update ---- */

const REPO = "larsakeekstrand/mdviewer";
const DISMISS_KEY = "mdviewer.update.dismissed_version";
const INTEGRATION_NUDGE_KEY = "mdviewer.integration.nudge_dismissed";
const integrationNudge = document.getElementById("integration-nudge");
const integrationNudgeSetup = document.getElementById("integration-nudge-setup");
const integrationNudgeDismiss = document.getElementById("integration-nudge-dismiss");
const UPDATE_CHECK_INTERVAL_MS = 60 * 60 * 1000;
/** Wrap the metadata returned by the `check_update` command into the same
 *  surface the banner already consumes. `downloadAndInstall` reuses the updater
 *  plugin's own command via the resource id. */
function wrapUpdate(meta) {
  if (!meta) return null;
  return {
    version: meta.version,
    currentVersion: meta.currentVersion,
    body: meta.body,
    async downloadAndInstall(onEvent) {
      const channel = new window.__TAURI__.core.Channel();
      if (onEvent) channel.onmessage = onEvent;
      await invoke("plugin:updater|download_and_install", {
        rid: meta.rid,
        onEvent: channel,
      });
    },
  };
}
let updateInProgress = false;

const updateBanner = document.getElementById("update-banner");
const updateBannerText = document.getElementById("update-banner-text");
const updateBannerUpdate = document.getElementById("update-banner-update");
const updateBannerRestart = document.getElementById("update-banner-restart");
const updateBannerWhatsNew = document.getElementById("update-banner-whatsnew");
const updateBannerDismiss = document.getElementById("update-banner-dismiss");

const notesModal = document.getElementById("notes-modal");
const notesDialog = document.getElementById("notes-dialog");
const notesModalTitle = document.getElementById("notes-modal-title");
const notesModalBody = document.getElementById("notes-modal-body");
const notesModalLink = document.getElementById("notes-modal-link");
const notesModalUpdate = document.getElementById("notes-modal-update");
const notesModalClose = document.getElementById("notes-modal-close");
const notesModalX = document.getElementById("notes-modal-x");
let notesModalTrigger = null;

function setUpdateButtons({
  update = false,
  restart = false,
  whatsNew = false,
  dismiss = false,
} = {}) {
  updateBannerUpdate.hidden = !update;
  updateBannerRestart.hidden = !restart;
  updateBannerWhatsNew.hidden = !whatsNew;
  updateBannerDismiss.hidden = !dismiss;
}

function openNotesModal(update) {
  notesModalTrigger = document.activeElement;
  notesModalTitle.textContent = `What's new in ${update.version}`;
  notesModalLink.href = releaseUrlFor(REPO, update.version);

  notesModalUpdate.onclick = () => {
    closeNotesModal();
    runUpdate(update);
  };

  const md = extractChangelog(update.body);
  if (!md) {
    notesModalBody.textContent = "No release notes available.";
    revealNotesModal();
    return;
  }
  notesModalBody.textContent = "Loading…";
  revealNotesModal();
  invoke("render_notes", { source: md, theme: currentTheme })
    .then((html) => {
      const doc = new DOMParser().parseFromString(html, "text/html");
      notesModalBody.replaceChildren(...doc.body.childNodes);
    })
    .catch((e) => {
      console.error("render_notes failed", e);
      notesModalBody.textContent = md;
    });
}

function revealNotesModal() {
  notesModal.hidden = false;
  notesModalX.focus();
}

function closeNotesModal() {
  notesModal.hidden = true;
  if (notesModalTrigger && typeof notesModalTrigger.focus === "function") {
    notesModalTrigger.focus();
  }
  notesModalTrigger = null;
}

notesModalClose.addEventListener("click", closeNotesModal);
notesModalX.addEventListener("click", closeNotesModal);
notesModal.addEventListener("click", (ev) => {
  if (ev.target === notesModal) closeNotesModal();
});
document.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape" && !notesModal.hidden) closeNotesModal();
});
notesDialog.addEventListener("click", (ev) => {
  const a = ev.target.closest("a[href]");
  if (!a || !notesDialog.contains(a)) return;
  ev.preventDefault();
  const href = a.getAttribute("href");
  if (href && isExternalUrl(href)) {
    invoke("open_url", { url: href }).catch((e) =>
      console.error("open_url failed", e),
    );
  }
});

/** The silent startup/hourly check runs in every window; the backend lets one
 *  window per interval win the claim, so there's one banner and one install. */
async function claimedUpdateCheck() {
  let claimed = false;
  try {
    claimed = await invoke("claim_update_check");
  } catch (e) {
    console.debug("claim_update_check failed:", e);
  }
  if (claimed) await checkForUpdates({ silent: true });
}

async function checkForUpdates({ silent = true } = {}) {
  if (updateInProgress) return;
  let update;
  try {
    update = wrapUpdate(await invoke("check_update"));
  } catch (e) {
    if (silent) {
      // No published release yet, network error, etc.
      console.debug("update check skipped:", e);
      return;
    }
    await dialogApi.message("Couldn't check for updates.\n\n" + e, {
      title: "MDViewer",
      kind: "error",
    });
    return;
  }

  if (update) {
    if (silent) {
      let dismissed = null;
      try {
        dismissed = localStorage.getItem(DISMISS_KEY);
      } catch (_) {}
      if (dismissed === update.version) return;
    }
    showUpdateAvailable(update);
    return;
  }

  if (!silent) {
    await dialogApi.message("You're on the latest version.", {
      title: "MDViewer",
      kind: "info",
    });
  }
}

async function installCli() {
  const proceed = await dialogApi.ask(
    'This adds an "mdviewer" command to your terminal, so you can open files with "mdviewer file.md" from any shell.\n\nmacOS will ask for your password to link it into /usr/local/bin.',
    {
      title: "Install Command Line Tool",
      kind: "info",
      okLabel: "Install",
      cancelLabel: "Cancel",
    },
  );
  if (!proceed) return;
  let outcome;
  try {
    outcome = await invoke("install_cli");
  } catch (e) {
    await dialogApi.message("Couldn't install the command line tool.\n\n" + e, {
      title: "MDViewer",
      kind: "error",
    });
    return;
  }
  if (outcome === "cancelled") return;
  const msg =
    outcome === "already_installed"
      ? "The mdviewer command line tool is already installed."
      : "Installed. You can now run mdviewer from a terminal.";
  await dialogApi.message(msg, { title: "MDViewer", kind: "info" });
}

function showUpdateAvailable(update) {
  updateBannerText.textContent = bannerMessage(
    update.version,
    update.currentVersion,
  );
  setUpdateButtons({ update: true, whatsNew: true, dismiss: true });

  updateBannerUpdate.onclick = () => runUpdate(update);
  updateBannerWhatsNew.onclick = () => openNotesModal(update);
  updateBannerDismiss.onclick = () => {
    try {
      localStorage.setItem(DISMISS_KEY, update.version);
    } catch (_) {}
    updateBanner.hidden = true;
    maybeShowIntegrationNudge();
  };

  updateBanner.hidden = false;
  maybeShowIntegrationNudge();
}

async function runUpdate(update) {
  updateInProgress = true;
  setUpdateButtons();
  let downloaded = 0;
  let contentLength = 0;
  updateBannerText.textContent = "Downloading…";

  try {
    await update.downloadAndInstall((event) => {
      switch (event.event) {
        case "Started":
          contentLength = event.data.contentLength ?? 0;
          break;
        case "Progress":
          downloaded += event.data.chunkLength;
          updateBannerText.textContent = progressText(downloaded, contentLength);
          break;
        case "Finished":
          updateBannerText.textContent = "Installing…";
          break;
      }
    });
  } catch (e) {
    updateInProgress = false;
    console.error("update failed", e);
    updateBannerText.textContent = "Update failed: " + e;
    setUpdateButtons({ whatsNew: true, dismiss: true });
    updateBannerWhatsNew.onclick = () => openNotesModal(update);
    updateBannerDismiss.onclick = () => {
      updateBanner.hidden = true;
      maybeShowIntegrationNudge();
    };
    return;
  }

  updateBannerText.textContent = "Update installed.";
  setUpdateButtons({ restart: true });
  updateBannerRestart.onclick = async () => {
    try {
      await invoke("restart");
    } catch (e) {
      console.error("restart failed", e);
    }
  };
}

init()
  .then(() => {
    // Fire-and-forget — the check runs in the background and won't block
    // anything in init. Silent if no update or if the network call fails.
    claimedUpdateCheck();
    setInterval(claimedUpdateCheck, UPDATE_CHECK_INTERVAL_MS);
  })
  .catch((e) => {
    console.error("init failed", e);
    document.body.innerText = "Failed to start: " + e;
  });
