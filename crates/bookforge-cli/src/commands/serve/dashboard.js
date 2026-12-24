/* Auth: the server authenticates every same-origin request through the
 * HttpOnly `bookforge_session` cookie set by the ?token= bootstrap exchange.
 * SameSite=Strict means the browser sends it automatically on same-origin
 * fetch(), so the client never reads, stores, or injects any credential —
 * nothing secret is ever kept or embedded client-side. */
function bfFetch(path, options) {
  return fetch(path, options);
}
function bfSignedOut() {
  const old = $("#auth-notice"); if (old) return;
  const banner = document.createElement("div");
  banner.id = "auth-notice";
  banner.setAttribute("role", "alert");
  banner.style.cssText = "position:fixed;left:0;right:0;top:0;z-index:9999;padding:12px 18px;background:#8c2b1c;color:#fff;font:500 13px system-ui,sans-serif;text-align:center;box-shadow:0 4px 16px rgba(0,0,0,.25)";
  banner.textContent = "Dashboard session expired or signed out — run `bookforge serve` again and open the sign-in link it prints.";
  document.body.appendChild(banner);
}
async function bfSignOut() {
  try { await bfFetch("/api/auth/logout", { method: "POST" }); } catch (e) {}
  location.replace("/");
}

const $ = (sel, el) => (el || document).querySelector(sel);
const ESC = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
function esc(value) { return String(value == null ? "" : value).replace(/[&<>"']/g, ch => ESC[ch]); }
function num(n) { return (n || 0).toLocaleString(); }
function pct(done, total) { return total > 0 ? Math.min(100, Math.round(done / total * 100)) : 0; }
function shorten(s, n) { s = s || ""; return s.length > n ? s.slice(0, n - 1) + "…" : s; }
function badgeClass(status) { return (status || "").toLowerCase().replace(/[^a-z]/g, ""); }
function stripMarkers(s) { return String(s || "").replace(/<\/?[mer]\d+\s*\/?>/g, "").replace(/\s+/g, " ").trim(); }
function baseFilename(path) { return String(path || "").split(/[\\/]/).pop() || ""; }
function titleFromPath(path) {
  let base = baseFilename(path) || "book";
  base = base
    .replace(/\.(epub|pdf)$/i, "")
    .replace(/^\d{6,}-(?:\d+-)?/, "")
    .replace(/\b(z[\s._-]*lib(?:rary)?[\s._-]*sk|1lib[\s._-]*sk|z-lib\.org)\b/gi, "")
    .replace(/[._-]+/g, " ")
    .replace(/[,\s]+$/g, "")
    .replace(/\s+/g, " ")
    .trim();
  return base ? base.charAt(0).toUpperCase() + base.slice(1) : "Untitled";
}
function displayBookTitle(job) {
  if (!job) return "Untitled";
  if (job.book_title && String(job.book_title).trim()) return String(job.book_title).trim();
  if (job.input_path) return titleFromPath(job.input_path);
  return job.id || "Untitled";
}
function coverTone(title) {
  let h = 0;
  const s = String(title || "B");
  for (let i = 0; i < s.length; i++) h = ((h * 31) + s.charCodeAt(i)) >>> 0;
  return "cover-t" + (h % 5);
}
function fmtStatus(status) {
  const raw = String(status || "").trim();
  const key = badgeClass(raw);
  switch (key) {
    case "succeeded": case "done": case "completed": return "Completed";
    case "needsreview": return "Needs review";
    case "running": return "Translating";
    case "paused": return "Paused";
    case "stopped": return "Stopped";
    case "failed": case "error": return "Failed";
    case "retrypending": return "Retry queued";
    case "stitching": return "Stitching";
    case "starting": return "Starting";
    case "cancelled": return "Cancelled";
    case "succeededwithwarnings": return "Completed with warnings";
    default: return raw ? raw.replace(/_/g, " ") : "Unknown";
  }
}
function fmtBytes(bytes) {
  const n = Number(bytes || 0);
  if (!n || !Number.isFinite(n)) return "";
  if (n >= 1024 * 1024) return (n / (1024 * 1024)).toFixed(1) + " MB";
  if (n >= 1024) return Math.round(n / 1024) + " KB";
  return n + " B";
}
function fmtDur(secs) {
  secs = Math.round(secs);
  if (secs <= 0) return "—";
  const h = Math.floor(secs / 3600), m = Math.floor((secs % 3600) / 60), s = secs % 60;
  return h > 0 ? `${h}h${String(m).padStart(2,"0")}m` : (m > 0 ? `${m}m${String(s).padStart(2,"0")}s` : `${s}s`);
}
function elapsedSecs(s) {
  if (s.finished && s.finished_elapsed_ms != null) return s.finished_elapsed_ms / 1000;
  if (s.first_timestamp_ms != null && s.last_timestamp_ms != null && s.last_timestamp_ms >= s.first_timestamp_ms)
    return (s.last_timestamp_ms - s.first_timestamp_ms) / 1000;
  return 0;
}
function runCompleted(s) { return s.run_completed_segments ?? Math.max(0, (s.done_segments || 0) - (s.cached || 0)); }
function segPerMin(s) { const e = elapsedSecs(s); return e > 0 ? runCompleted(s) / e * 60 : 0; }
function etaSecs(s) { const total = s.run_total_segments ?? Math.max(0, (s.total_segments || 0) - (s.cached || 0)); const r = Math.max(0, total - runCompleted(s)); const pm = segPerMin(s); return !s.finished && pm > 0 ? r / (pm / 60) : 0; }
function fmtCost(v) { return v == null ? "n/a" : "$" + Number(v).toFixed(2); }

function initialTheme() {
  const saved = localStorage.getItem("bf-theme");
  if (saved === "light" || saved === "dark") return saved;
  if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
    try { if (window.matchMedia("(prefers-color-scheme: dark)").matches) return "dark"; } catch (_) {}
  }
  return "light";
}

const QUALITY = [
  { id:"economy",  name:"Economy",  desc:"Fastest throughput at minimal cost. Ideal for quick reading drafts.", profile:"fastest",  provider:"deepseek",   model:"deepseek-flash", qa:"off",        context:1 },
  { id:"balanced", name:"Balanced", desc:"Strong literary fidelity with automatic QA checks on flagged passages.", profile:"balanced", provider:"deepseek",   model:"deepseek-flash", qa:"suspicious", context:3, rec:true },
  { id:"finest",   name:"Finest",   desc:"Highest-register literary care with full-book QA and wider context.",   profile:"safe",     provider:"openrouter", model:"openrouter/auto", qa:"all",       context:5 },
];

const App = {
  screen: "library",
  theme: initialTheme(),
  sidebarCollapsed: localStorage.getItem("bf-sidebar") === "collapsed",
  drawerOpen: false,
  jobs: [],
  audiobooks: [],
  libraryFilter: "all",
  libraryQuery: "",
  selected: null,
  selectedJob: null,
  es: null,
  options: { languages: ["English","Italian","Spanish","French","German"], providers: [], audio_providers: [], ffmpeg_available: false },
  providerKeys: {},
  providerModels: {},
  providerModelsReq: 0,
  wizard: null,
  audioWizard: null,
  audioSelected: null,
  audioVoices: null,
  audioVoicesLoading: false,
  audioEstimateTimer: null,
  audioEstimateRequest: 0,
  estimateRequest: 0,
  estimateAbort: null,
  runtimeSettings: null,
  runtimeJob: null,
  runtimeRefreshPending: false,
  reviewDrafts: {},
  reviewPositions: {},
  validationFilter: "all",
  validationGroupByRule: true,
  glossaryQuery: "",
  stylesQuery: "",
  entitiesQuery: "",
};

const REASONING_MODES = [
  { id:"auto",   label:"Auto" },
  { id:"off",    label:"Off" },
  { id:"on",     label:"On" },
  { id:"low",    label:"Low" },
  { id:"medium", label:"Medium" },
  { id:"high",   label:"High" },
];

function freshBookBible() {
  return {
    loading: false,
    saving: false,
    error: "",
    notice: "",
    tab: "entities",
    scope: "book",
    data: null,
    entities: [],
    glossary: [],
    style: null,
    approved: false,
    savedCounts: null,
  };
}

function freshPdfConvertState() {
  return { active: false, loading: false, summary: null, error: "" };
}

function freshWizard() {
  const rec = QUALITY.find(q => q.id === "balanced") || QUALITY[0];
  const opt = providerOption(rec.provider);
  const model = (opt && Array.isArray(opt.models) && opt.models.length)
    ? (opt.models.includes(rec.model) ? rec.model : (opt.default_model || opt.models[0]))
    : rec.model;
  return { step:0, file:null, fileName:"", fileSize:0, from:"", to:"Italian", quality:rec.id,
    provider:rec.provider, model, profile:rec.profile, reasoning:"auto",
    bilingualMode:"replace", bilingualStyle:"minimal", bilingualSeparator:" / ",
    pdfConvert:freshPdfConvertState(), scheduledLaunch:null,
    advancedOpen:false, modelSearch:"", modelTab:"all",
    concurrency:4, qa:rec.qa, context:rec.context, validate:false,
    bookId:"", bible:freshBookBible(),
    apiKey:"", baseUrl:"", estimate:null, status:"" };
}

function freshAudioWizard() {
  const canM4b = App.options.ffmpeg_available === true;
  return { file:null, fileName:"", sourceJobId:"", sourcePath:"", provider:"openai", model:"gpt-4o-mini-tts",
    voice:"alloy", format:"mp3", speed:1, maxChars:2000, concurrency:4,
    instructions:"", baseUrl:"", apiKey:"", stitch:canM4b, m4b:canM4b,
    advancedOpen:false, chapterGap:1200, single:false, loudnorm:false, seed:"", language:"",
    chapters:"", textNormalization:"auto", timeoutSeconds:"",
    estimate:null, launching:false, status:"" };
}

function applyTheme() {
  document.documentElement.setAttribute("data-theme", App.theme);
  const sun = $("#sun"), moon = $("#moon");
  if (sun) sun.classList.toggle("on", App.theme === "light");
  if (moon) moon.classList.toggle("on", App.theme === "dark");
}
function bfTheme() { App.theme = App.theme === "dark" ? "light" : "dark"; localStorage.setItem("bf-theme", App.theme); applyTheme(); }

function applyShellState() {
  const shell = $("#shell");
  if (shell) {
    shell.classList.toggle("sidebar-collapsed", !!App.sidebarCollapsed);
    shell.classList.toggle("drawer-open", !!App.drawerOpen);
    shell.classList.toggle("screen-review", App.screen === "review");
  }
  const backdrop = $("#drawer-backdrop");
  if (backdrop) backdrop.hidden = !App.drawerOpen;
  const menuBtn = $("#menu-toggle");
  if (menuBtn) menuBtn.setAttribute("aria-expanded", App.drawerOpen ? "true" : "false");
  const railBtn = $("#rail-toggle");
  if (railBtn) {
    railBtn.setAttribute("aria-label", App.sidebarCollapsed ? "Expand sidebar" : "Collapse sidebar");
    railBtn.title = App.sidebarCollapsed ? "Expand sidebar" : "Collapse sidebar";
  }
}
function bfToggleSidebar() {
  App.sidebarCollapsed = !App.sidebarCollapsed;
  localStorage.setItem("bf-sidebar", App.sidebarCollapsed ? "collapsed" : "expanded");
  applyShellState();
}
function bfToggleDrawer() { App.drawerOpen = !App.drawerOpen; applyShellState(); }
function bfCloseDrawer() { if (!App.drawerOpen) return; App.drawerOpen = false; applyShellState(); }

function confirmLeaveDirtyReview(nextScreen, opts) {
  if (App.screen !== "review" || !App.review) return true;
  const switchingJob = !!(opts && Object.prototype.hasOwnProperty.call(opts, "selected") && opts.selected !== App.selected);
  if (nextScreen === "review" && !switchingJob) return true;
  const dirty = dirtyReviewDraftCount();
  if (!dirty) return true;
  if (typeof window !== "undefined" && typeof window.confirm === "function") {
    const ok = window.confirm(`You have ${dirty} unsaved review draft${dirty === 1 ? "" : "s"}. Leave Review and discard unsaved edits?`);
    if (!ok) return false;
  }
  if (App.selected && App.reviewDrafts) App.reviewDrafts[App.selected] = {};
  if (App.review) App.review.drafts = {};
  return true;
}
function bfGo(screen, opts) {
  if (!confirmLeaveDirtyReview(screen, opts)) return;
  if (screen !== "wizard") bfCancelScheduledLaunch(true);
  Object.assign(App, opts || {});
  App.screen = screen;
  App.drawerOpen = false;
  if (screen !== "progress") closeStream();
  applyShellState();
  render();
}
function bfStartNew() {
  if (!confirmLeaveDirtyReview("wizard")) return;
  bfCancelScheduledLaunch(true);
  invalidateWizardEstimate();
  App.wizard = freshWizard();
  App.screen = "wizard";
  App.drawerOpen = false;
  closeStream();
  applyShellState();
  render();
}
function bfStartAudiobook() {
  if (!confirmLeaveDirtyReview("audiobook")) return;
  App.audioWizard = freshAudioWizard();
  App.audioSelected = null;
  localStorage.removeItem("bf-audiobook-id");
  App.screen = "audiobook";
  App.drawerOpen = false;
  closeStream();
  applyShellState();
  render();
}

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("beforeunload", e => {
    if (App.screen === "review" && dirtyReviewDraftCount() > 0) {
      e.preventDefault();
      e.returnValue = "";
    }
  });
  window.addEventListener("keydown", e => {
    if (e.key === "Escape" && App.drawerOpen) { bfCloseDrawer(); return; }
    if (App.screen === "review" && App.review && App.review.doc) {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
        e.preventDefault();
        bfReviewSave();
        return;
      }
      if (e.altKey && e.key === "ArrowLeft") { e.preventDefault(); bfReviewNav(-1); return; }
      if (e.altKey && e.key === "ArrowRight") { e.preventDefault(); bfReviewNav(1); return; }
    }
  });
}

/* ---------------- Navigation & Contextual Book Workspace Bar ---------------- */
const NAV_ICONS = {
  library: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 19.5A2.5 2.5 0 0 1 6.5 17H20"/><path d="M6.5 2H20v20H6.5A2.5 2.5 0 0 1 4 19.5v-15A2.5 2.5 0 0 1 6.5 2z"/></svg>`,
  audiobook: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3 18v-6a9 9 0 0 1 18 0v6"/><path d="M21 19a2 2 0 0 1-2 2h-1a2 2 0 0 1-2-2v-3a2 2 0 0 1 2-2h3zM3 19a2 2 0 0 0 2 2h1a2 2 0 0 0 2-2v-3a2 2 0 0 0-2-2H3z"/></svg>`,
  progress: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><polyline points="22 12 18 12 15 21 9 3 6 12 2 12"/></svg>`,
  review: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 20h9"/><path d="M16.5 3.5a2.121 2.121 0 0 1 3 3L7 19l-4 1 1-4L16.5 3.5z"/></svg>`,
  validation: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z"/><polyline points="9 12 11 14 15 10"/></svg>`,
  glossary: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 19.5A2.5 2.5 0 0 1 6.5 17H20"/><path d="M6.5 2H20v20H6.5A2.5 2.5 0 0 1 4 19.5v-15A2.5 2.5 0 0 1 6.5 2z"/><line x1="9" y1="8" x2="16" y2="8"/><line x1="9" y1="12" x2="14" y2="12"/></svg>`,
  styles: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 20V10"/><path d="M18 20V4"/><path d="M6 20v-4"/></svg>`,
  entities: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M17 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/><path d="M23 21v-2a4 4 0 0 0-3-3.87"/><path d="M16 3.13a4 4 0 0 1 0 7.75"/></svg>`,
};
const NAV_GROUPS = [
  { label: "Studio", items: [["library","Library"],["audiobook","Audiobooks"]] },
  { label: "Book workspace", bookScoped: true, items: [["progress","Progress"],["review","Review"],["validation","Validation"]] },
  { label: "Knowledge base", items: [["glossary","Glossary"],["styles","Styles"],["entities","Entities"]] },
];

function activeJobSummary() {
  if (!App.selected) return null;
  const fromList = (App.jobs || []).find(j => j.id === App.selected);
  if (fromList) return Object.assign({}, fromList, App.selectedJob && App.selectedJob.id === App.selected ? App.selectedJob : {});
  if (App.selectedJob && App.selectedJob.id === App.selected) return App.selectedJob;
  return { id: App.selected };
}

function renderNav() {
  const nav = $("#nav");
  if (!nav) return;
  const active = App.screen === "wizard" ? "library" : App.screen;
  const job = activeJobSummary();
  const bookTitle = job ? shorten(displayBookTitle(job), 20) : "";
  const unresolved = job ? ((job.failed || 0) + (job.needs_review || 0) + (job.retry_pending || 0)) : 0;

  nav.innerHTML = NAV_GROUPS.map(group => {
    const hint = group.bookScoped && bookTitle ? `<span class="nav-book-hint" title="${esc(displayBookTitle(job))}">${esc(bookTitle)}</span>` : "";
    const btns = group.items.map(([id, label]) => {
      const isCur = id === active;
      let pill = "";
      if (id === "library" && (App.jobs || []).length) pill = `<span class="tab-pill">${App.jobs.length}</span>`;
      else if (id === "review" && unresolved > 0) pill = `<span class="tab-pill warn">${unresolved}</span>`;
      return `<button type="button" class="tab${isCur ? " active" : ""}" ${isCur ? 'aria-current="page"' : ""} title="${esc(label)}" onclick="bfGo('${id}')">${NAV_ICONS[id] || ""}<span class="tab-label">${label}</span>${pill}</button>`;
    }).join("");
    return `<div class="nav-group-label"><span>${group.label}</span>${hint}</div>${btns}`;
  }).join("");
}

function renderBookBar() {
  const bar = $("#bookbar");
  if (!bar) return;
  const isBookScreen = App.screen === "progress" || App.screen === "review" || App.screen === "validation";
  if (!isBookScreen || !App.selected) {
    bar.hidden = true;
    bar.innerHTML = "";
    return;
  }
  const job = activeJobSummary() || { id: App.selected };
  const title = displayBookTitle(job);
  const st = badgeClass(job.status);
  const unresolved = (job.failed || 0) + (job.needs_review || 0) + (job.retry_pending || 0);
  const langs = job.target_lang ? `${job.source_lang || "auto"} → ${job.target_lang}` : "";
  const switcher = (App.jobs || []).length > 1
    ? `<select class="book-switcher" aria-label="Switch active book" onchange="bfSwitchBook(this.value)">${App.jobs.map(j =>
        `<option value="${esc(j.id)}" ${j.id === App.selected ? "selected" : ""}>${esc(shorten(displayBookTitle(j), 32))}</option>`).join("")}</select>`
    : "";
  const tabs = [["progress","Progress"],["review","Review"],["validation","Validation"]].map(([id, label]) => {
    const active = App.screen === id;
    const count = id === "review" && unresolved > 0 ? ` <span class="tab-pill warn">${unresolved}</span>` : "";
    return `<button type="button" role="tab" aria-selected="${active ? "true" : "false"}" class="bookbar-tab${active ? " active" : ""}" onclick="bfGo('${id}')">${label}${count}</button>`;
  }).join("");

  const dlId = App.screen === "review" ? ' id="rev-download-epub"' : "";
  const dlLabel = job.output_is_draft ? "Download draft EPUB" : "Download EPUB";
  bar.hidden = false;
  bar.innerHTML = `
    <div class="bookbar-id">
      <div class="bookbar-cover ${coverTone(title)}">${esc(title.charAt(0).toUpperCase())}</div>
      <div class="bookbar-meta">
        <div class="bookbar-title-row">
          <span class="bookbar-title">${esc(title)}</span>
          ${job.status ? `<span class="badge ${st}">${esc(fmtStatus(job.status))}</span>` : ""}
        </div>
        <div class="bookbar-sub">${esc([langs, job.model].filter(Boolean).join(" · ") || job.id)}</div>
      </div>
    </div>
    <div class="bookbar-tabs" role="tablist" aria-label="Book workspace views">${tabs}</div>
    <div class="bookbar-actions">
      ${switcher}
      ${job.output_exists && job.download_url && job.status !== "running"
        ? `<a class="btn btn-ghost btn-sm"${dlId} href="${esc(job.download_url)}" download="${esc(job.download_filename || "book.epub")}">${dlLabel}</a>` : ""}
    </div>`;
}
function bfSwitchBook(id) {
  if (!id || id === App.selected) return;
  bfGo(App.screen, { selected: id, selectedJob: null });
}

function render() {
  applyShellState();
  renderNav();
  renderBookBar();
  const stage = $("#stage");
  switch (App.screen) {
    case "library": return renderLibrary(stage);
    case "wizard": return renderWizard(stage);
    case "audiobook": return renderAudiobook(stage);
    case "progress": return renderProgress(stage);
    case "review": return renderReview(stage);
    case "validation": return renderValidation(stage);
    case "glossary": return renderGlossary(stage);
    case "styles": return renderStyles(stage);
    case "entities": return renderEntities(stage);
    default: return renderLibrary(stage);
  }
}

/* ---------------- Library ---------------- */
function jobDone(st) { return st === "succeeded" || st === "done" || st === "completed"; }
function renderLibrary(stage) {
  stage.innerHTML = `<div class="wrap">
    <div class="pagehead">
      <div><h1>Your library</h1><p>Open a translation workspace, inspect quality findings, or narrate a finished edition.</p></div>
    </div>
    <div id="lib-summary"></div>
    <div class="lib-toolbar" id="lib-toolbar">
      <div class="lib-search">
        <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/></svg>
        <input class="inp" id="lib-search-input" type="search" aria-label="Search library" placeholder="Search title, language, or model…" value="${esc(App.libraryQuery || "")}" oninput="bfLibSearch(this.value)">
      </div>
      <div class="lib-filters" id="lib-filters"></div>
    </div>
    <div class="book-grid" id="grid"><div class="empty">Loading…</div></div>
  </div>`;
  drawLibraryFilters();
  loadLibraryJobs();
}
function bfLibFilter(f) { App.libraryFilter = f; drawLibraryFilters(); drawLibraryGrid(); }
function bfLibSearch(q) { App.libraryQuery = String(q || ""); drawLibraryGrid(); }

function drawLibraryFilters() {
  const host = $("#lib-filters");
  if (!host) return;
  const jobs = App.jobs || [], audiobooks = App.audiobooks || [];
  const total = jobs.length + audiobooks.length;
  const activeCount = jobs.filter(j => ["running","paused"].includes(badgeClass(j.status))).length;
  const reviewCount = jobs.filter(j => ["needsreview","failed","stopped","retrypending"].includes(badgeClass(j.status))).length;
  const doneCount = jobs.filter(j => jobDone(badgeClass(j.status))).length;
  const pills = [
    ["all", `All (${total})`],
    ["active", `In progress (${activeCount})`],
    ["review", `Needs review (${reviewCount})`],
    ["done", `Completed (${doneCount})`],
    ["audio", `Audiobooks (${audiobooks.length})`],
  ];
  host.innerHTML = pills.map(([id, label]) =>
    `<button type="button" class="chip ${App.libraryFilter === id ? "on" : ""}" aria-pressed="${App.libraryFilter === id ? "true" : "false"}" onclick="bfLibFilter('${id}')">${esc(label)}</button>`).join("");

  const sum = $("#lib-summary");
  if (sum) {
    if (!total) { sum.innerHTML = ""; return; }
    sum.innerHTML = `<div class="lib-summary">
      <div class="lib-metric"><div class="k">Books</div><div class="v">${num(jobs.length)}</div></div>
      <div class="lib-metric"><div class="k">Completed</div><div class="v good">${num(doneCount)}</div></div>
      <div class="lib-metric"><div class="k">Needs review</div><div class="v ${reviewCount ? "warn" : ""}">${num(reviewCount)}</div></div>
      <div class="lib-metric"><div class="k">Audiobooks</div><div class="v">${num(audiobooks.length)}</div></div>
    </div>`;
  }
}

function drawLibraryGrid() {
  const grid = $("#grid");
  if (!grid || App.screen !== "library") return;
  const q = (App.libraryQuery || "").trim().toLowerCase();
  const f = App.libraryFilter || "all";

  const filteredJobs = (f === "audio") ? [] : (App.jobs || []).filter(j => {
    const st = badgeClass(j.status);
    if (f === "active" && !["running","paused"].includes(st)) return false;
    if (f === "review" && !["needsreview","failed","stopped","retrypending"].includes(st)) return false;
    if (f === "done" && !jobDone(st)) return false;
    if (q) {
      const hay = [displayBookTitle(j), j.input_path, j.target_lang, j.source_lang, j.provider, j.model, j.status].join(" ").toLowerCase();
      if (!hay.includes(q)) return false;
    }
    return true;
  });

  const filteredAudio = (f !== "all" && f !== "audio") ? [] : (App.audiobooks || []).filter(a => {
    if (!q) return true;
    const hay = [a.title, a.input_path, a.synthesis_id, a.status, a.id].join(" ").toLowerCase();
    return hay.includes(q);
  });

  const translationCards = filteredJobs.map(j => {
    const p = pct(j.done, j.total_segments);
    const st = badgeClass(j.status);
    const done = jobDone(st);
    const needsAttention = st === "needsreview" || (j.needs_review || 0) > 0 || (j.failed || 0) > 0;
    const barCls = done && !needsAttention ? "good" : (st === "failed" || st === "error" ? "bad" : (needsAttention ? "warn" : ""));
    const action = done ? "Review →" : (st === "needsreview") ? "Review issues →" : (st === "failed" || st === "error") ? "Inspect →" : (p > 0 ? "View progress →" : "Open →");
    const title = displayBookTitle(j);
    const langs = j.source_lang ? `${j.source_lang} → ${j.target_lang}` : j.target_lang;
    const segDetail = [];
    if (j.total_segments) segDetail.push(`${j.done}/${j.total_segments} segments`);
    if (j.needs_review) segDetail.push(`${j.needs_review} review`);
    if (j.failed) segDetail.push(`${j.failed} failed`);
    const dlBtn = j.output_exists && j.download_url
      ? `<a class="btn btn-ghost btn-sm narrate-action" href="${esc(j.download_url)}" download="${esc(j.download_filename || "book.epub")}">${j.output_is_draft ? "Download draft EPUB" : "Download EPUB"}</a>`
      : "";
    return `<article class="book-card">
      <div class="book-top">
        <div class="cover ${coverTone(title)}">${esc(title.charAt(0).toUpperCase())}</div>
        <div class="book-main">
          <button type="button" class="book-title-btn" onclick="bfOpenJob('${esc(j.id)}','${st}')">
            <div class="book-title">${esc(title)}</div>
          </button>
          <div class="book-sub">${esc(langs)} · ${esc(j.provider)} / ${esc(j.model)}</div>
          <div class="book-meta">
            <span class="badge ${st}">${esc(fmtStatus(j.status))}</span>
            <span class="mono">${esc(segDetail.join(" · ") || `${j.done}/${j.total_segments}`)}</span>
          </div>
        </div>
      </div>
      <div class="book-progress">
        <div class="book-progress-row"><span>${esc(j.download_filename || baseFilename(j.output_path) || "Translation edition")}</span><span>${p}%</span></div>
        <div class="bar-track"><div class="bar-fill ${barCls}" style="width:${p}%"></div></div>
      </div>
      <div class="book-actions">
        <button type="button" class="btn btn-ghost btn-sm" onclick="bfOpenJob('${esc(j.id)}','${st}')"><span class="book-action">${esc(action)}</span></button>
        ${st === "needsreview" ? `<button type="button" class="btn btn-subtle btn-sm" onclick="bfGo('progress',{selected:'${esc(j.id)}'})">Progress</button>` : ""}
        ${dlBtn}
        ${done ? `<button type="button" class="btn btn-subtle btn-sm" onclick="bfNarrateJob('${esc(j.id)}')">Narrate this book</button>` : ""}
      </div>
    </article>`;
  }).join("");

  const audiobookCards = filteredAudio.map(a => {
    const warnings = audioWarnings(a);
    let status = a.status || a.process_status || "starting";
    if (status === "succeeded" && a.process_status === "running") status = "stitching";
    const terminal = audioTerminal(status);
    const p = pct(a.completed_chunks, a.total_chunks);
    const label = audioStatusLabel(status, warnings);
    const st = badgeClass(label);
    const title = a.title || titleFromPath(a.input_path || a.id);
    const action = status === "succeeded" ? "Listen →" : terminal ? "Inspect →" : "View progress →";
    return `<article class="book-card">
      <div class="book-top">
        <div class="cover audio-cover" aria-hidden="true">♪</div>
        <div class="book-main">
          <button type="button" class="book-title-btn" onclick="bfOpenAudiobook('${esc(a.id)}')">
            <div class="book-title">${esc(title)}</div>
          </button>
          <div class="book-sub">Audiobook · ${esc(a.synthesis_id || "planning")}</div>
          <div class="book-meta">
            <span class="badge ${esc(st)}">${esc(fmtStatus(label))}</span>
            <span class="mono">${esc(a.completed_chunks || 0)}/${esc(a.total_chunks || "?")} chunks · ${esc(a.chapters || 0)} ch</span>
          </div>
        </div>
      </div>
      <div class="book-progress">
        <div class="book-progress-row"><span>Audiobook edition</span><span>${p}%</span></div>
        <div class="bar-track"><div class="bar-fill ${terminal && status === "succeeded" ? "good" : ""}" style="width:${esc(p)}%"></div></div>
      </div>
      <div class="book-actions">
        <button type="button" class="btn btn-ghost btn-sm" onclick="bfOpenAudiobook('${esc(a.id)}')"><span class="book-action">${esc(action)}</span></button>
      </div>
    </article>`;
  }).join("");

  const addCard = `<button type="button" class="add-card" onclick="bfStartNew()">
    <span class="plus" aria-hidden="true">＋</span><b>Translate a new book</b><span>Drop an EPUB to begin a new edition</span>
  </button>`;

  const emptyFilter = !translationCards && !audiobookCards && ((App.jobs || []).length + (App.audiobooks || []).length > 0)
    ? `<div class="empty" style="grid-column:1/-1">No books match your current filter. <button type="button" class="btn btn-ghost btn-sm" style="margin-left:8px" onclick="App.libraryFilter='all';App.libraryQuery='';const inp=$('#lib-search-input');if(inp)inp.value='';drawLibraryFilters();drawLibraryGrid()">Reset filters</button></div>`
    : "";

  grid.innerHTML = translationCards + audiobookCards + emptyFilter + addCard;
}

async function loadLibraryJobs() {
  let jobs = [], audiobooks = [];
  try {
    const [jobResponse, audiobookResponse] = await Promise.all([bfFetch("/api/jobs"), bfFetch("/api/audiobooks")]);
    if (jobResponse.ok) jobs = await jobResponse.json();
    if (audiobookResponse.ok) audiobooks = await audiobookResponse.json();
  } catch (e) {}
  if (!Array.isArray(jobs)) jobs = [];
  if (!Array.isArray(audiobooks)) audiobooks = [];
  App.jobs = jobs;
  App.audiobooks = audiobooks;
  renderNav();
  if (App.screen === "library") {
    drawLibraryFilters();
    drawLibraryGrid();
  } else {
    renderBookBar();
  }
}

function bfOpenJob(id, st) {
  if (jobDone(st) || st === "needsreview") bfGo("review", { selected: id });
  else bfGo("progress", { selected: id });
}
function bfOpenAudiobook(id) {
  App.audioSelected = id;
  localStorage.setItem("bf-audiobook-id", id);
  bfGo("audiobook");
}
async function bfNarrateJob(id) {
  try {
    const response = await bfFetch("/api/jobs/" + encodeURIComponent(id));
    const job = await response.json();
    if (!response.ok || !job.output_path) throw new Error(job.error || "translated EPUB is unavailable");
    const w = freshAudioWizard();
    w.sourceJobId = id;
    w.sourcePath = job.output_path;
    w.fileName = displayBookTitle(job) + ".epub";
    App.audioWizard = w;
    App.audioSelected = null;
    localStorage.removeItem("bf-audiobook-id");
    bfGo("audiobook");
  } catch (error) {
    window.alert(error.message || "Could not open this translation for narration.");
  }
}

/* ---------------- Translation Wizard ---------------- */
const WIZ_STEPS = [
  { label:"Book", hint:"EPUB or PDF" },
  { label:"Languages", hint:"Source & target" },
  { label:"Quality", hint:"Tier & QA" },
  { label:"Review & start", hint:"Estimate & launch" },
];
const WIZ_META = [
  ["Step 1 of 4 · Source book","Choose your EPUB or PDF","Structure, footnotes, links, and inline formatting markers are preserved automatically. Dropped PDFs are auto-converted and reflowed into clean EPUBs."],
  ["Step 2 of 4 · Languages","Choose the language pair","Select a target language. Source language can be auto-detected from the book."],
  ["Step 3 of 4 · Quality tier","Balance fidelity, QA, and cost","Each preset configures profile, QA verification, and context window. Override any detail on the next step."],
  ["Step 4 of 4 · Confirm plan","Ready to translate","Review your rendered prompt estimate and launch. Progress is checkpointed every chapter."],
];
function providerOption(id) { return (App.options.providers || []).find(p => p.id === id) || (App.options.providers || [])[0] || { id:"mock", models:[], requires_key:false, requires_base_url:false }; }

function wizardStepComplete(w, idx) {
  if (idx === 0) return !!w.file;
  if (idx === 1) return !!(w.to && w.to.trim());
  if (idx === 2) return w.step > 2;
  return false;
}

function renderWizard(stage) {
  const w = App.wizard || (App.wizard = freshWizard());
  const meta = WIZ_META[w.step];
  const rail = WIZ_STEPS.map((st, i) => {
    const isCurrent = i === w.step;
    const isDone = i < w.step && wizardStepComplete(w, i);
    const isMissing = i < w.step && !wizardStepComplete(w, i);
    const cls = isCurrent ? "current" : isDone ? "done" : isMissing ? "missing" : "";
    return `<button type="button" class="step ${cls}" ${isCurrent ? 'aria-current="step"' : ""} onclick="bfWizGo(${i})">
      <span class="dot">${isDone ? "✓" : isMissing ? "!" : i + 1}</span>
      <div style="flex:1;min-width:0"><div class="lbl">${st.label}</div><div class="hint">${isMissing ? "Required" : st.hint}</div></div>
    </button>`;
  }).join("");
  const summaryTitle = w.fileName ? titleFromPath(w.fileName) : "No book selected";
  stage.innerHTML = `<div class="wiz">
    <div class="rail">
      <div class="kicker">New translation</div>
      <div class="steps">${rail}</div>
      <div class="wizsummary">
        <div class="kicker">Edition plan</div>
        <div class="t">${esc(summaryTitle)}</div>
        <div class="m" id="wiz-summary-m">${esc(w.from || "auto")} → ${esc(w.to || "?")}<br>${esc(qualityName(w.quality))} · ${esc(w.model)}</div>
      </div>
    </div>
    <div class="wizpanel">
      <div class="kicker">${meta[0]}</div>
      <h2>${meta[1]}</h2>
      <div class="sub">${meta[2]}</div>
      <div class="wizbody" id="wizbody"></div>
      <div class="wizfoot">
        <button type="button" class="btn btn-ghost" onclick="bfWizBack()" ${w.step === 0 ? "hidden" : ""}>Back</button>
        <span class="grow"></span>
        <span class="launchstatus ${w.status ? "warn" : ""}" id="launchstatus" role="status">${esc(w.status || "")}</span>
        <button type="button" class="btn btn-primary btn-lg" id="wiznext" onclick="bfWizNext()">${w.step === 3 ? "Start translation" : "Continue"}</button>
      </div>
    </div>
  </div>`;
  renderWizBody();
}
function qualityName(id) { const q = QUALITY.find(q => q.id === id); return q ? q.name : id; }
function bfWizGo(i) {
  syncWizInputs();
  const w = App.wizard;
  const target = Math.max(0, Math.min(3, i));
  if (target > 0 && !w.file && target > w.step) {
    toastWiz("Choose an EPUB or PDF file first.");
    return;
  }
  w.status = "";
  w.step = target;
  renderWizard($("#stage"));
}
function bfWizBack() { syncWizInputs(); App.wizard.status = ""; if (App.wizard.step > 0) { App.wizard.step--; renderWizard($("#stage")); } }

function bilingualModeLabel(mode) {
  if (mode === "append-block") return "Bilingual interleaved";
  if (mode === "append-text") return "Bilingual inline";
  return "Translated only";
}

function syncWizardSummary() {
  const w = App.wizard; if (!w) return;
  const reasoning = w.reasoning || "auto";
  const bMode = w.bilingualMode || "replace";
  const sum = $("#wiz-summary-m");
  if (sum) {
    const rTag = w.provider !== "mock" && reasoning !== "auto" ? ` · reasoning ${esc(reasoning)}` : "";
    const bTag = bMode !== "replace" ? ` · ${esc(bilingualModeLabel(bMode))}` : "";
    sum.innerHTML = `${esc(w.from || "auto")} → ${esc(w.to || "?")}<br>${esc(qualityName(w.quality))} · ${esc(w.model)}${rTag}${bTag}`;
  }
  const eng = $("#wiz-fact-engine");
  if (eng) {
    const rSuffix = w.provider !== "mock" ? ` · reasoning: ${reasoning}` : "";
    eng.textContent = `${w.provider} · ${w.model}${rSuffix}`;
  }
  const qual = $("#wiz-fact-quality");
  if (qual) {
    const bSuffix = bMode !== "replace" ? ` · ${bilingualModeLabel(bMode)}` : "";
    qual.textContent = `${qualityName(w.quality)} (${w.profile}) · QA ${w.qa}${bSuffix}`;
  }
}

function reasoningTargetKind(provider, baseUrl) {
  if (provider === "mock") return "mock";
  if (provider === "openrouter") return "openrouter";
  if (provider === "deepseek") return "deepseek";
  if (provider === "anthropic") return "anthropic";
  if (provider === "gemini") return "gemini";
  if (baseUrl) {
    try {
      const host = new URL(baseUrl).hostname.toLowerCase();
      if (host === "openrouter.ai" || host.endsWith(".openrouter.ai")) return "openrouter";
      if (host === "api.deepseek.com") return "deepseek";
      if (host === "api.anthropic.com") return "anthropic";
      if (host === "generativelanguage.googleapis.com") return "gemini";
      if (host === "api.openai.com") return "openai";
    } catch (e) {}
  }
  return "custom";
}

function reasoningWireHintHtml(provider, baseUrl, mode) {
  const m = mode || "auto";
  const kind = reasoningTargetKind(provider, baseUrl);
  if (kind === "mock") {
    return "Offline mock provider ignores reasoning settings.";
  }
  if (kind === "anthropic") {
    if (m === "auto" || m === "off") {
      return "Anthropic: omits <code>thinking</code> (extended thinking off) and enables ephemeral system-prompt caching.";
    }
    const budget = m === "low" ? 2048 : (m === "high" ? 8192 : 4096);
    return `Anthropic: sends <code>thinking: {"type": "enabled", "budget_tokens": ${budget}}</code> with ephemeral system-prompt caching.`;
  }
  if (kind === "gemini") {
    if (m === "auto") {
      return "Google Gemini: omits <code>thinkingConfig</code> and uses the model's upstream default.";
    }
    if (m === "off") {
      return 'Google Gemini: sends <code>thinkingConfig: {"thinkingBudget": 0}</code> (omitted on <code>gemini-2.5-pro</code>, which always thinks).';
    }
    const budget = m === "low" ? 1024 : (m === "high" ? 8192 : 4096);
    return `Google Gemini: sends <code>thinkingConfig: {"thinkingBudget": ${budget}}</code>.`;
  }
  if (m === "auto") {
    if (kind === "openrouter") return "OpenRouter: omits <code>reasoning</code> and inherits the model's upstream default.";
    if (kind === "deepseek") return "DeepSeek: omits <code>thinking</code> and inherits DeepSeek's upstream default for this model.";
    if (kind === "openai") return "OpenAI: omits <code>reasoning_effort</code> and uses the model's upstream default.";
    return "Custom endpoint: omits reasoning fields and uses the server's default.";
  }
  if (kind === "openrouter") {
    if (m === "off") return 'OpenRouter: sends <code>reasoning: {"enabled": false}</code>.';
    if (m === "on") return 'OpenRouter: sends <code>reasoning: {"enabled": true}</code>.';
    return `OpenRouter: sends <code>reasoning: {"effort": "${esc(m)}"}</code>.`;
  }
  if (kind === "deepseek") {
    if (m === "off") return 'DeepSeek: sends <code>thinking: {"type": "disabled"}</code>.';
    if (m === "on") return 'DeepSeek: sends <code>thinking: {"type": "enabled"}</code>.';
    return 'DeepSeek: sends <code>thinking: {"type": "enabled"}</code> (DeepSeek uses an on/off toggle rather than effort levels).';
  }
  if (kind === "openai") {
    const eff = m === "off" ? "none" : (m === "on" ? "medium" : m);
    return `OpenAI: sends <code>reasoning_effort: "${esc(eff)}"</code>.`;
  }
  return "Custom endpoint: only recognized OpenRouter, DeepSeek, Anthropic, Gemini, and OpenAI hosts receive a native reasoning parameter; other endpoints omit it.";
}

function updateReasoningUi() {
  const w = App.wizard; if (!w) return;
  const mode = w.reasoning || "auto";
  const badge = $("#w_reasoning_badge");
  if (badge) badge.textContent = mode;
  const hint = $("#w_reasoning_hint");
  if (hint) hint.innerHTML = reasoningWireHintHtml(w.provider, w.baseUrl, mode);
  const wrap = $("#w_reasoning_chips");
  if (wrap && typeof wrap.querySelectorAll === "function") {
    wrap.querySelectorAll("button[data-reasoning]").forEach(btn => {
      const on = btn.getAttribute("data-reasoning") === mode;
      btn.classList.toggle("on", on);
      btn.setAttribute("aria-pressed", on ? "true" : "false");
    });
  }
  syncWizardSummary();
}

function bfPickReasoning(mode) {
  if (!App.wizard) return;
  syncWizInputs();
  App.wizard.reasoning = String(mode || "auto");
  invalidateWizardEstimate();
  updateReasoningUi();
  if (App.wizard.file) requestEstimate();
}

function buildWizardPdfStatusHtml(w) {
  const pdf = w && w.pdfConvert;
  if (!pdf || !pdf.active) return "";
  if (pdf.loading) {
    return `<div class="pdf-banner loading" id="wiz-pdf-status" role="status"><b>Converting PDF → EPUB…</b> Extracting layout and reflowing paragraphs automatically.</div>`;
  }
  if (pdf.error) {
    return `<div class="pdf-banner bad" id="wiz-pdf-status" role="alert"><b>PDF conversion error:</b> ${esc(pdf.error)}</div>`;
  }
  if (pdf.summary) {
    const s = pdf.summary;
    const parts = [
      `${num(s.pages || 0)} page${s.pages === 1 ? "" : "s"}`,
      `${num(s.chapters || 1)} chapter${s.chapters === 1 ? "" : "s"}`,
    ];
    if (s.reflow_merges > 0) parts.push(`${num(s.reflow_merges)} paragraphs reflowed`);
    if (s.removed_furniture > 0) parts.push(`${num(s.removed_furniture)} headers/footers cleaned`);
    const warn = s.low_confidence_pages > 0
      ? ` <span class="pdf-warn">(${num(s.low_confidence_pages)} low-confidence page${s.low_confidence_pages === 1 ? "" : "s"} — scanned PDFs may need CLI OCR)</span>`
      : "";
    return `<div class="pdf-banner good" id="wiz-pdf-status" role="status"><b>✓ PDF converted &amp; reflowed</b> · ${esc(parts.join(" · "))}${warn}</div>`;
  }
  return "";
}

function renderWizBody() {
  const w = App.wizard, body = $("#wizbody"); if (!body) return;
  if (w.step === 0) {
    const isPdf = /\.pdf$/i.test(w.fileName || "");
    body.innerHTML = `<button type="button" class="drop ${w.file ? "has" : ""}" id="epub-dropzone" onclick="$('#fileinput').click()"
        ondragover="bfDragOver(event)" ondragenter="bfDragOver(event)" ondragleave="bfDragLeave(event)" ondrop="bfDropFile(event)">
      <span class="drop-icon" aria-hidden="true"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="17 8 12 3 7 8"/><line x1="12" y1="3" x2="12" y2="15"/></svg></span>
      ${w.file
        ? `<div class="fname">${esc(w.fileName)}</div><div class="fmeta">${esc(fmtBytes(w.fileSize) || (isPdf ? "PDF selected" : "EPUB ready"))}${isPdf ? " · PDF auto-convert" : ""} · Click or drop another file to replace</div>`
        : `<div>Drop an <b>EPUB</b> or <b>PDF</b> file here, or click to browse.</div><div class="fmeta">PDFs are automatically converted and reflowed into clean EPUBs. Your book stays on this machine except for text sent to your chosen provider.</div>`}
    </button><input type="file" id="fileinput" accept=".epub,.pdf" hidden onchange="bfPickFile(this)">${buildWizardPdfStatusHtml(w)}`;
  } else if (w.step === 1) {
    const chips = ["Italian","Spanish","French","German","Japanese","Korean","Portuguese","Chinese (Simplified)"];
    body.innerHTML = `<div class="lang-row">
        <div class="col"><label class="field-label" for="w_from">Translate from</label>
          <input class="inp" id="w_from" list="langs" placeholder="Auto-detect" value="${esc(w.from)}" oninput="App.wizard.from=this.value.trim();syncWizardSummary()"></div>
        <button type="button" class="swap" aria-label="Swap languages" title="Swap source and target" onclick="bfSwapLangs()">⇄</button>
        <div class="col"><label class="field-label" for="w_to">Into</label>
          <input class="inp" id="w_to" list="langs" placeholder="Type a language…" value="${esc(w.to)}" oninput="App.wizard.to=this.value.trim();syncWizardSummary()"></div>
      </div>
      <datalist id="langs">${(App.options.languages || []).map(l => `<option value="${esc(l)}">`).join("")}</datalist>
      <div class="field-label">Popular targets</div>
      <div class="chips">${chips.map(n => `<button type="button" class="chip ${w.to === n ? "on" : ""}" aria-pressed="${w.to === n ? "true" : "false"}" onclick="bfPickTo('${esc(n)}')">${esc(n)}</button>`).join("")}</div>`;
  } else if (w.step === 2) {
    body.innerHTML = `<div class="tiers">${QUALITY.map(q => `
      <button type="button" class="tier ${w.quality === q.id ? "on" : ""} ${q.rec ? "rec" : ""}" aria-pressed="${w.quality === q.id ? "true" : "false"}" onclick="bfPickTier('${q.id}')">
        <div class="tbadge">${w.quality === q.id ? "Selected" : q.rec ? "Recommended" : ""}</div>
        <div class="tn">${q.name}</div>
        <div class="td">${q.desc}</div>
        <div class="tier-specs">
          <span class="tier-spec">profile: ${esc(q.profile)}</span>
          <span class="tier-spec">QA: ${esc(q.qa)}</span>
          <span class="tier-spec">ctx: ${q.context}</span>
        </div>
        <div class="tm">${esc(q.provider)} · ${esc(q.model)}</div>
      </button>`).join("")}</div>
      <div class="tier-browse-bar">
        <span>Want to choose a specific model across Anthropic, Gemini, OpenRouter, DeepSeek, an OpenAI-compatible API, or the offline <b>mock</b> engine?</span>
        <button type="button" class="btn btn-ghost btn-sm" onclick="bfBrowseAllModels()">Browse &amp; search all models →</button>
      </div>`;
  } else {
    renderReviewStep(body);
  }
  syncWizardSummary();
}

function wizardEstimateKey(w) {
  if (!w) return "";
  return [w.fileName || "", w.from || "", w.to || "", w.profile || "", w.provider || "", w.model || "", w.reasoning || "auto", w.qa || "", w.doubleCheckMode || "off", String(w.context ?? ""), w.bookId || ""].join("\u001f");
}
function invalidateWizardEstimate() {
  App.estimateRequest += 1;
  if (App.estimateAbort) {
    try { App.estimateAbort.abort(); } catch (e) {}
    App.estimateAbort = null;
  }
  if (App.wizard) App.wizard.estimate = null;
}
function syncWizInputs() {
  const w = App.wizard; if (!w) return;
  const before = wizardEstimateKey(w);
  const from = $("#w_from"); if (from) w.from = from.value.trim();
  const to = $("#w_to"); if (to) w.to = to.value.trim();
  if (w.to.toLowerCase() === "toki pona" && w.qa === "suspicious") w.qa = "off";
  const key = $("#w_key"); if (key) w.apiKey = key.value;
  const base = $("#w_base"); if (base) w.baseUrl = base.value.trim();
  const conc = $("#w_conc"); if (conc) w.concurrency = Math.max(1, Math.min(16, parseInt(conc.value, 10) || 1));
  const mid = $("#w_modelid"); if (mid && mid.value.trim()) w.model = mid.value.trim();
  const revModel = $("#w_rev_model"); if (revModel) w.reviewerModel = revModel.value.trim();
  const revBase = $("#w_rev_base"); if (revBase) w.reviewerBaseUrl = revBase.value.trim();
  const revKey = $("#w_rev_key"); if (revKey) w.reviewerApiKey = revKey.value;
  const biSep = $("#w_bilingual_sep"); if (biSep) w.bilingualSeparator = biSep.value || " / ";
  if (wizardEstimateKey(w) !== before) invalidateWizardEstimate();
}
function bfAttachWizardFile(f) {
  if (!f || !App.wizard) return;
  bfCancelScheduledLaunch(true);
  const w = App.wizard;
  w.file = f;
  w.fileName = f.name || "upload.epub";
  w.fileSize = f.size || 0;
  w.status = "";
  w.bookId = "";
  w.bible = freshBookBible();
  const isPdf = /\.pdf$/i.test(w.fileName);
  w.pdfConvert = isPdf
    ? { active: true, loading: true, summary: null, error: "" }
    : freshPdfConvertState();
  invalidateWizardEstimate();
  renderWizard($("#stage"));
  if (isPdf) convertWizardPdf(f);
}
async function convertWizardPdf(file) {
  const w = App.wizard;
  if (!w || w.file !== file) return;
  const fd = new FormData();
  fd.append("file", file);
  if (w.from) fd.append("source", w.from);
  try {
    const r = await bfFetch("/api/upload/convert-pdf", { method: "POST", body: fd });
    const data = await r.json().catch(() => ({}));
    if (App.wizard !== w || w.file !== file) return;
    if (!r.ok) {
      w.pdfConvert = { active: true, loading: false, summary: null, error: data.error || "Could not convert PDF" };
    } else {
      w.pdfConvert = { active: true, loading: false, summary: data, error: "" };
    }
  } catch (e) {
    if (App.wizard !== w || w.file !== file) return;
    w.pdfConvert = { active: true, loading: false, summary: null, error: e.message || "Could not convert PDF" };
  }
  if (App.screen === "wizard") {
    const el = $("#wiz-pdf-status");
    if (el && w.step === 0) renderWizBody();
    else if (w.step === 3) renderReviewStep($("#wizbody"));
  }
}
function bfPickFile(input) {
  const f = input.files && input.files[0];
  if (!f) return;
  bfAttachWizardFile(f);
}
function bfDragOver(e) { e.preventDefault(); if (e.dataTransfer) e.dataTransfer.dropEffect = "copy"; e.currentTarget.classList.add("dragging"); }
function bfDragLeave(e) { e.currentTarget.classList.remove("dragging"); }
function bfDroppedEpub(e) {
  e.preventDefault();
  if (e.currentTarget) e.currentTarget.classList.remove("dragging");
  const f = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
  if (!f) return null;
  if (!/\.(epub|pdf)$/i.test(f.name)) return null;
  return f;
}
function bfDropFile(e) {
  const f = bfDroppedEpub(e);
  if (!f) { toastWiz("Please drop an EPUB (.epub) or PDF (.pdf) file."); return; }
  bfAttachWizardFile(f);
}
function bfSwapLangs() { syncWizInputs(); const w = App.wizard; const t = w.from; w.from = w.to; w.to = t; w.bookId = ""; w.bible = freshBookBible(); invalidateWizardEstimate(); renderWizBody(); }
function bfPickTo(name) {
  syncWizInputs(); App.wizard.to = name;
  App.wizard.bookId = ""; App.wizard.bible = freshBookBible();
  if (name.toLowerCase() === "toki pona" && App.wizard.qa === "suspicious") App.wizard.qa = "off";
  invalidateWizardEstimate();
  renderWizBody();
}
function bfPickTier(id) {
  const q = QUALITY.find(q => q.id === id); if (!q) return;
  const w = App.wizard;
  w.quality = id; w.profile = q.profile; w.provider = q.provider; w.model = q.model;
  w.qa = (w.to.toLowerCase() === "toki pona" && q.qa === "suspicious") ? "off" : q.qa;
  w.context = q.context;
  invalidateWizardEstimate();
  renderWizBody();
}
function bfBrowseAllModels() {
  syncWizInputs();
  const w = App.wizard; if (!w) return;
  w.step = 3;
  w.advancedOpen = true;
  renderWizard($("#stage"));
}

function providerModelsCacheKey(w) {
  if (!w) return "";
  const base = w.provider === "openai-compatible" ? (w.baseUrl || "").trim() : "";
  return `${w.provider}|${base}`;
}
function fallbackProviderModelItems(providerId) {
  const opt = providerOption(providerId);
  return (opt.models || []).map(id => ({ id, curated: true }));
}
function providerModelsSlot(w) {
  const key = providerModelsCacheKey(w);
  const entry = App.providerModels && App.providerModels[key];
  if (entry) return entry;
  return { loading: false, source: "curated", liveCount: 0, note: "", items: fallbackProviderModelItems(w.provider), fetched: false };
}
function fmtContextLength(n) {
  const v = Number(n || 0);
  if (!Number.isFinite(v) || v <= 0) return "";
  if (v >= 1000000) {
    const m = v / 1000000;
    return m.toFixed(1).replace(/\.0$/, "") + "M ctx";
  }
  return Math.round(v / 1000) + "K ctx";
}
function fmtShortRate(v) {
  const n = Number(v);
  if (!Number.isFinite(n)) return "";
  if (n === 0) return "0";
  if (n < 0.01) return n.toFixed(4).replace(/0+$/, "").replace(/\.$/, "");
  if (n < 1) {
    const s = n.toFixed(3).replace(/0$/, "");
    return s.endsWith(".") ? n.toFixed(2) : s;
  }
  return n.toFixed(2).replace(/\.00$/, "");
}
function fmtModelPriceTag(m) {
  const hasIn = m.input_per_million_usd != null && Number.isFinite(Number(m.input_per_million_usd));
  const hasOut = m.output_per_million_usd != null && Number.isFinite(Number(m.output_per_million_usd));
  if (!hasIn && !hasOut) return "";
  if (hasIn && hasOut && Number(m.input_per_million_usd) === 0 && Number(m.output_per_million_usd) === 0) return "Free";
  const left = hasIn ? "$" + fmtShortRate(m.input_per_million_usd) : "?";
  const right = hasOut ? "$" + fmtShortRate(m.output_per_million_usd) : "?";
  return `${left} / ${right} / 1M`;
}
function filterProviderModels(items, query, tab) {
  const tokens = String(query || "").trim().toLowerCase().split(/\s+/).filter(Boolean);
  return (items || []).filter(m => {
    if (tab === "recommended" && !m.curated) return false;
    if (!tokens.length) return true;
    const hay = `${m.id || ""} ${m.name || ""} ${m.owned_by || ""}`.toLowerCase();
    return tokens.every(tok => hay.includes(tok));
  });
}
function buildModelPickerStatusHtml(slot, opt) {
  const count = (slot.items || []).length;
  if (slot.loading) return `<span class="badge running">Loading live models…</span>`;
  if (slot.source === "live") return `<span class="badge done">Live · ${num(count)} models</span>`;
  if (slot.source === "cached") return `<span class="badge done">Live (cached) · ${num(count)} models</span>`;
  if (slot.source === "built-in") return `<span class="badge info">Built-in · ${num(count)}</span>`;
  return `<span class="badge">Catalog · ${num(count)}${opt && opt.id ? "" : ""}</span>`;
}
function buildModelPickerTabsHtml(w, items) {
  const curatedCount = (items || []).filter(m => m.curated).length;
  if (curatedCount === 0 || curatedCount >= (items || []).length) return "";
  const tabs = [
    ["all", `All (${num(items.length)})`],
    ["recommended", `Recommended (${num(curatedCount)})`],
  ];
  return tabs.map(([id, label]) =>
    `<button type="button" class="chip ${w.modelTab === id ? "on" : ""}" aria-pressed="${w.modelTab === id ? "true" : "false"}" onclick="bfModelTab('${id}')">${esc(label)}</button>`).join("");
}
function buildModelCardsHtml(w, items) {
  const filtered = filterProviderModels(items, w.modelSearch, w.modelTab);
  const query = (w.modelSearch || "").trim();
  if (!filtered.length) {
    return `<div class="model-empty">
      <div>No models match <b>${esc(query || "this filter")}</b>.</div>
      <div style="display:flex;gap:8px;flex-wrap:wrap;justify-content:center">
        ${query ? `<button type="button" class="btn btn-primary btn-sm" data-model-id="${esc(query)}" onclick="bfPickModel(this.dataset.modelId)">Use "${esc(shorten(query, 44))}" as model ID</button>` : ""}
        <button type="button" class="btn btn-ghost btn-sm" onclick="bfClearModelSearch()">Clear search</button>
      </div>
    </div>`;
  }
  return `<div class="modelcards">${filtered.map(m => {
    const selected = w.model === m.id;
    const hasDisplayName = Boolean(m.name && m.name.toLowerCase() !== m.id.toLowerCase());
    const ctxTag = fmtContextLength(m.context_length);
    const priceTag = fmtModelPriceTag(m);
    const badges = [
      selected ? `<span class="model-tag sel">Selected</span>` : "",
      m.curated ? `<span class="model-tag rec">Recommended</span>` : "",
      ctxTag ? `<span class="model-tag">${esc(ctxTag)}</span>` : "",
      priceTag ? `<span class="model-tag">${esc(priceTag)}</span>` : "",
    ].filter(Boolean).join("");
    return `<button type="button" class="modelcard ${selected ? "on" : ""}" aria-pressed="${selected ? "true" : "false"}" data-model-id="${esc(m.id)}" onclick="bfPickModel(this.dataset.modelId)">
      <div class="modelcard-top">
        <div class="ml${hasDisplayName ? "" : " mono-only"}">${esc(hasDisplayName ? m.name : m.id)}</div>
      </div>
      ${hasDisplayName ? `<div class="modelcard-id">${esc(m.id)}</div>` : (m.owned_by ? `<div class="modelcard-id">${esc(m.owned_by)}</div>` : "")}
      ${badges ? `<div class="modelcard-meta">${badges}</div>` : ""}
    </button>`;
  }).join("")}</div>`;
}
function updateModelPickerView() {
  const w = App.wizard; if (!w) return;
  const opt = providerOption(w.provider);
  const slot = providerModelsSlot(w);
  const items = (slot.items && slot.items.length) ? slot.items : fallbackProviderModelItems(w.provider);
  const filtered = filterProviderModels(items, w.modelSearch, w.modelTab);

  const srcEl = $("#w_model_source");
  if (srcEl) srcEl.innerHTML = buildModelPickerStatusHtml(slot, opt);
  const refBtn = $("#w_model_refresh");
  if (refBtn) {
    refBtn.disabled = !!slot.loading;
    refBtn.textContent = slot.loading ? "Refreshing…" : "↻ Refresh list";
  }
  const noteEl = $("#w_model_note");
  if (noteEl) {
    noteEl.hidden = !slot.note;
    noteEl.textContent = slot.note || "";
  }
  const tabsEl = $("#w_model_tabs");
  if (tabsEl) tabsEl.innerHTML = buildModelPickerTabsHtml(w, items);
  const countEl = $("#w_model_count");
  if (countEl) {
    const query = (w.modelSearch || "").trim();
    countEl.innerHTML = `<span>Showing ${num(filtered.length)} of ${num(items.length)} models · Selected: <b>${esc(w.model || "none")}</b></span>`
      + (query ? `<button type="button" class="btn btn-subtle btn-sm" onclick="bfClearModelSearch()">Clear filter</button>` : "");
  }
  const searchEl = $("#w_model_search");
  if (searchEl) {
    searchEl.placeholder = items.length > 8
      ? `Search ${num(items.length)} models by name, vendor, or ID (e.g. claude, gemini, deepseek, gpt)…`
      : `Filter ${esc(opt.label || opt.id)} models…`;
  }
  const browserEl = $("#w_model_browser");
  if (browserEl) {
    const prevScroll = browserEl.scrollTop;
    if (browserEl.classList) browserEl.classList.toggle("compact", items.length <= 6);
    browserEl.innerHTML = buildModelCardsHtml(w, items);
    browserEl.scrollTop = prevScroll;
  }
}
async function loadProviderModels(providerId, forceRefresh) {
  const w = App.wizard;
  if (!w || App.screen !== "wizard" || !w.advancedOpen) return;
  const provider = providerId || w.provider;
  if (!provider) return;
  const key = providerModelsCacheKey(w);
  const existing = App.providerModels[key];
  if (!forceRefresh && existing && (existing.loading || existing.fetched)) {
    updateModelPickerView();
    return;
  }

  const reqId = ++App.providerModelsReq;
  const fallbackItems = existing && existing.items && existing.items.length
    ? existing.items
    : fallbackProviderModelItems(provider);
  App.providerModels[key] = {
    loading: true,
    source: existing ? existing.source : "curated",
    liveCount: existing ? existing.liveCount : 0,
    note: "",
    items: fallbackItems,
    fetched: false,
  };
  updateModelPickerView();

  try {
    const payload = { provider, refresh: !!forceRefresh };
    if (provider === "openai-compatible" && w.baseUrl) payload.base_url = w.baseUrl;
    if (provider !== "mock" && w.apiKey) payload.api_key = w.apiKey;
    const response = await bfFetch("/api/providers/models", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(payload),
    });
    const data = await response.json().catch(() => ({}));
    if (reqId !== App.providerModelsReq || !App.wizard || providerModelsCacheKey(App.wizard) !== key) return;
    if (!response.ok) {
      App.providerModels[key] = {
        loading: false,
        source: "curated",
        liveCount: 0,
        note: data.error || "Could not load models from provider — showing built-in catalog.",
        items: fallbackItems,
        fetched: true,
      };
    } else {
      const items = Array.isArray(data.models) && data.models.length ? data.models : fallbackItems;
      App.providerModels[key] = {
        loading: false,
        source: data.source || "curated",
        liveCount: Number(data.live_count || 0),
        note: data.note || "",
        items,
        fetched: true,
      };
    }
  } catch (e) {
    if (reqId !== App.providerModelsReq || !App.wizard || providerModelsCacheKey(App.wizard) !== key) return;
    App.providerModels[key] = {
      loading: false,
      source: "curated",
      liveCount: 0,
      note: "Could not reach provider model list — showing built-in catalog.",
      items: fallbackItems,
      fetched: true,
    };
  }
  updateModelPickerView();
}
function bfModelSearch(q) {
  if (!App.wizard) return;
  App.wizard.modelSearch = String(q || "");
  updateModelPickerView();
}
function bfModelSearchKey(e) {
  if (!e || e.key !== "Enter" || !App.wizard) return;
  e.preventDefault();
  const w = App.wizard;
  const slot = providerModelsSlot(w);
  const items = (slot.items && slot.items.length) ? slot.items : fallbackProviderModelItems(w.provider);
  const filtered = filterProviderModels(items, w.modelSearch, w.modelTab);
  if (filtered.length) bfPickModel(filtered[0].id);
  else if (w.modelSearch.trim()) bfPickModel(w.modelSearch.trim());
}
function bfModelTab(tab) {
  if (!App.wizard) return;
  App.wizard.modelTab = tab;
  updateModelPickerView();
}
function bfClearModelSearch() {
  if (!App.wizard) return;
  App.wizard.modelSearch = "";
  App.wizard.modelTab = "all";
  const input = $("#w_model_search");
  if (input) { input.value = ""; input.focus(); }
  updateModelPickerView();
}
function bfRefreshProviderModels() {
  syncWizInputs();
  if (App.wizard) loadProviderModels(App.wizard.provider, true);
}

function fmtEstimatePrice(v) {
  if (v == null) return "Unavailable";
  const n = Number(v);
  if (!Number.isFinite(n)) return "Unavailable";
  if (n > 0 && n < 0.01) return "$" + n.toFixed(4);
  return "$" + n.toFixed(2);
}

function renderEstimateSummaryHtml(est, w) {
  if (!est) {
    const label = w.file ? "Calculating…" : "Add a file";
    return `<div><div class="ck">Primary translation estimate</div><div class="cv" id="costv">${label}</div></div>
      <div class="cm"><span id="esttokens">—</span> tokens<br>${w.file ? "calculating from rendered prompts…" : "parses your EPUB"}</div>`;
  }
  const primaryLabel = est.cost_usd == null ? "Unavailable (unpriced)" : fmtEstimatePrice(est.cost_usd);
  const totalTokens = (est.input_tokens || 0) + (est.output_tokens || 0);
  const passEntries = Object.entries(est.est_cost_usd_passes || {});
  const passSummary = passEntries.length
    ? passEntries.map(([name, usd]) => `${esc(name)}: ${usd == null ? "unavailable" : "+" + fmtEstimatePrice(usd)}`).join(" · ")
    : "none";
  const totalLabel = est.est_cost_usd_total == null ? "Unavailable" : fmtEstimatePrice(est.est_cost_usd_total);
  const overhead = est.prompt_overhead_tokens != null ? ` (${num(est.source_tokens || 0)} source + ${num(est.prompt_overhead_tokens)} prompt/context)` : "";
  const mult = Number(est.reasoning_multiplier || 1);
  const reasoningNote = mult > 1
    ? ` · reasoning ${esc(est.reasoning || w.reasoning || "auto")} (~${mult}× out)`
    : (est.reasoning && est.reasoning !== "auto" ? ` · reasoning ${esc(est.reasoning)}` : "");
  const catalog = est.pricing_updated_at
    ? `${esc(est.pricing_source || "catalog")} · updated ${esc(est.pricing_updated_at)}`
    : "priced from catalog";
  return `<div>
      <div class="ck">Primary translation estimate</div>
      <div class="cv" id="costv">${primaryLabel}</div>
      <div class="cm-left" id="estpasses">Optional passes (${esc(est.qa || w.qa)} QA): ${passSummary} · <b>Total incl. passes: ${totalLabel}</b></div>
    </div>
    <div class="cm"><span id="esttokens">${num(totalTokens)}</span> rendered tokens${overhead}<br>${num(est.segments || 0)} segments · ${esc(est.profile || w.profile)} · ctx ${esc(String(est.context_window ?? w.context))}${reasoningNote}<br>${catalog}</div>`;
}

function fmtWindowMinutes(mins) {
  const total = Math.max(0, Math.round(Number(mins || 0)));
  const h = Math.floor(total / 60);
  const m = total % 60;
  if (h > 0 && m > 0) return `${h}h ${m}m`;
  if (h > 0) return `${h}h`;
  return `${m}m`;
}

function fmtCountdownMs(ms) {
  const totalSecs = Math.max(0, Math.ceil(Number(ms || 0) / 1000));
  const h = Math.floor(totalSecs / 3600);
  const m = Math.floor((totalSecs % 3600) / 60);
  const s = totalSecs % 60;
  if (h > 0) return `${h}h ${String(m).padStart(2, "0")}m ${String(s).padStart(2, "0")}s`;
  return `${m}m ${String(s).padStart(2, "0")}s`;
}

function renderDeepSeekWindowHtml(est, w) {
  if (!w || w.provider !== "deepseek" || !est || !est.deepseek_pricing_window) return "";
  const win = est.deepseek_pricing_window;
  const pctOff = Number(win.discount_percent || 50);
  if (win.is_off_peak) {
    const eff = win.effective_cost_usd != null ? fmtEstimatePrice(win.effective_cost_usd) : null;
    const std = win.standard_cost_usd != null ? fmtEstimatePrice(win.standard_cost_usd) : null;
    const pricePart = eff && std
      ? ` · Est. now: <b>${eff}</b> <span class="ds-strike">${std}</span>`
      : "";
    return `<div class="ds-window active" id="wiz-deepseek-window">
      <div class="ds-window-main">
        <span class="ds-pill active">🌙 Off-peak active (−${pctOff}%)</span>
        <span>DeepSeek off-peak window (${esc(win.window_utc || "16:30–00:30 UTC")})${pricePart} · ends in ${esc(fmtWindowMinutes(win.minutes_until_change))}.</span>
      </div>
    </div>`;
  }
  const offPrice = win.off_peak_cost_usd != null ? fmtEstimatePrice(win.off_peak_cost_usd) : null;
  let localTime = "";
  if (win.next_off_peak_start_ms) {
    try {
      const dt = new Date(win.next_off_peak_start_ms);
      if (!Number.isNaN(dt.getTime())) {
        localTime = dt.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
      }
    } catch (_) {}
  }
  const localNote = localTime ? ` (${localTime} local)` : "";
  const savingsNote = offPrice ? ` — est. <b>${offPrice}</b> off-peak` : "";
  const sched = w.scheduledLaunch;
  const actionHtml = sched
    ? `<div class="ds-window-actions">
        <span class="ds-countdown" id="wiz-schedule-countdown">⏱ Starting in ${esc(fmtCountdownMs(sched.targetMs - Date.now()))} (keep tab open)</span>
        <button type="button" class="btn btn-subtle btn-sm" id="wiz-cancel-schedule" onclick="bfCancelScheduledLaunch()">Cancel schedule</button>
        <button type="button" class="btn btn-ghost btn-sm" onclick="bfCancelScheduledLaunch(true);launchTranslation()">Start now</button>
      </div>`
    : `<div class="ds-window-actions">
        <button type="button" class="btn btn-ghost btn-sm" id="wiz-schedule-offpeak" onclick="bfScheduleOffPeakLaunch()">⏱ Schedule for 16:30 UTC</button>
      </div>`;
  return `<div class="ds-window peak" id="wiz-deepseek-window">
    <div class="ds-window-main">
      <span class="ds-pill peak">☀ Standard pricing</span>
      <span>DeepSeek off-peak (−${pctOff}%) starts at <b>16:30 UTC</b>${esc(localNote)}, in ${esc(fmtWindowMinutes(win.minutes_until_change))}${savingsNote}.</span>
    </div>
    ${actionHtml}
  </div>`;
}

function bfScheduleOffPeakLaunch() {
  syncWizInputs();
  const w = App.wizard;
  if (!w || !w.file) return toastWiz("Choose a book first.");
  const win = w.estimate && w.estimate.deepseek_pricing_window;
  if (!win || win.is_off_peak || !win.next_off_peak_start_ms) return;
  bfCancelScheduledLaunch(true);
  const targetMs = Number(win.next_off_peak_start_ms);
  const delayMs = Math.max(500, targetMs - Date.now());
  const timerId = setTimeout(() => {
    bfCancelScheduledLaunch(true);
    if (App.wizard === w && !w.launching) launchTranslation();
  }, delayMs);
  const intervalId = setInterval(() => {
    const el = $("#wiz-schedule-countdown");
    if (!el || !w.scheduledLaunch) return;
    el.textContent = `⏱ Starting in ${fmtCountdownMs(w.scheduledLaunch.targetMs - Date.now())} (keep tab open)`;
  }, 1000);
  w.scheduledLaunch = { targetMs, timerId, intervalId };
  const dsBox = $("#deepseek-window-box");
  if (dsBox) {
    dsBox.innerHTML = renderDeepSeekWindowHtml(w.estimate, w);
    dsBox.hidden = false;
  }
  toastWiz("Scheduled to start automatically when DeepSeek off-peak opens.");
}

function bfCancelScheduledLaunch(silent) {
  const w = App.wizard;
  if (!w || !w.scheduledLaunch) return;
  try { clearTimeout(w.scheduledLaunch.timerId); } catch (_) {}
  try { clearInterval(w.scheduledLaunch.intervalId); } catch (_) {}
  w.scheduledLaunch = null;
  if (!silent) {
    const dsBox = $("#deepseek-window-box");
    if (dsBox) {
      const html = renderDeepSeekWindowHtml(w.estimate, w);
      dsBox.innerHTML = html;
      dsBox.hidden = !html;
    }
    toastWiz("Off-peak schedule cancelled.");
  }
}

function buildWizardBilingualHtml(w) {
  const mode = w.bilingualMode || "replace";
  const style = w.bilingualStyle || "minimal";
  const sep = w.bilingualSeparator != null ? w.bilingualSeparator : " / ";
  const modes = [
    ["replace", "Translated only"],
    ["append-block", "Bilingual interleaved"],
    ["append-text", "Bilingual inline"],
  ];
  const styles = [
    ["minimal", "Minimal"],
    ["prominent", "Prominent"],
    ["inline-only", "Inline only"],
  ];
  return `<div class="layout-card" id="w_bilingual_card">
    <div class="layout-head">
      <div>
        <div class="layout-title">Output layout <span class="reasoning-badge" id="w_bilingual_badge">${esc(bilingualModeLabel(mode))}</span></div>
        <div class="layout-sub">Keep only the translated text, or produce a side-by-side bilingual EPUB pairing each source passage with its translation.</div>
      </div>
    </div>
    <div class="chips" id="w_bilingual_modes">${modes.map(([id, label]) =>
      `<button type="button" class="chip ${mode === id ? "on" : ""}" data-bilingual-mode="${id}" aria-pressed="${mode === id ? "true" : "false"}" onclick="bfPickBilingualMode('${id}')">${esc(label)}</button>`).join("")}</div>
    ${mode !== "replace" ? `<div class="layout-opts">
      <div class="layout-opt">
        <span class="field-label">Bilingual CSS style</span>
        <div class="chips">${styles.map(([id, label]) =>
          `<button type="button" class="chip ${style === id ? "on" : ""}" data-bilingual-style="${id}" aria-pressed="${style === id ? "true" : "false"}" onclick="bfPickBilingualStyle('${id}')">${esc(label)}</button>`).join("")}</div>
      </div>
      ${mode === "append-text" ? `<div class="layout-opt">
        <label class="field-label" for="w_bilingual_sep">Inline separator</label>
        <input class="inp" id="w_bilingual_sep" maxlength="32" value="${esc(sep)}" placeholder=" / " oninput="App.wizard.bilingualSeparator=this.value">
      </div>` : ""}
    </div>` : ""}
  </div>`;
}

function bfPickBilingualMode(mode) {
  syncWizInputs();
  if (!App.wizard) return;
  App.wizard.bilingualMode = String(mode || "replace");
  renderReviewStep($("#wizbody"));
}

function bfPickBilingualStyle(style) {
  syncWizInputs();
  if (!App.wizard) return;
  App.wizard.bilingualStyle = String(style || "minimal");
  renderReviewStep($("#wizbody"));
}

function renderReviewStep(body) {
  const w = App.wizard;
  const opt = providerOption(w.provider);
  const needsKey = opt.requires_key === true && App.providerKeys[w.provider] !== true;
  const needsBase = opt.requires_base_url === true;
  const bMode = w.bilingualMode || "replace";
  const facts = [
    { k:"Languages", v:`${w.from || "Auto-detect"} → ${w.to || "?"}` },
    { k:"Quality & profile", v:`${qualityName(w.quality)} (${w.profile}) · QA ${w.qa}${bMode !== "replace" ? ` · ${bilingualModeLabel(bMode)}` : ""}`, id:"wiz-fact-quality" },
    { k:"Engine", v:`${w.provider} · ${w.model}${w.provider !== "mock" ? ` · reasoning: ${w.reasoning || "auto"}` : ""}`, mono:true, id:"wiz-fact-engine" },
  ];
  const est = w.estimate;
  const dsWindowHtml = renderDeepSeekWindowHtml(est, w);
  const providerChips = (App.options.providers || []).map(p =>
    `<button type="button" class="chip ${w.provider === p.id ? "on" : ""}" aria-pressed="${w.provider === p.id ? "true" : "false"}" onclick="bfPickProvider('${p.id}')">${esc(p.label || p.id)}</button>`).join("");
  const reasoningMode = w.reasoning || "auto";
  const reasoningChips = REASONING_MODES.map(m =>
    `<button type="button" class="chip ${reasoningMode === m.id ? "on" : ""}" data-reasoning="${m.id}" aria-pressed="${reasoningMode === m.id ? "true" : "false"}" onclick="bfPickReasoning('${m.id}')">${esc(m.label)}</button>`).join("");
  const slot = providerModelsSlot(w);
  const modelItems = (slot.items && slot.items.length) ? slot.items : fallbackProviderModelItems(w.provider);
  const filteredModels = filterProviderModels(modelItems, w.modelSearch, w.modelTab);
  const searchPlaceholder = modelItems.length > 8
    ? `Search ${num(modelItems.length)} models by name, vendor, or ID (e.g. claude, gemini, deepseek, gpt)…`
    : `Filter ${opt.label || opt.id} models…`;
  body.innerHTML = `
    <div class="facts">${facts.map(f => `<div class="fact"><div class="k">${esc(f.k)}</div><div class="v ${f.mono ? "mono" : ""}"${f.id ? ` id="${f.id}"` : ""}>${esc(f.v)}</div></div>`).join("")}</div>
    ${buildWizardPdfStatusHtml(w)}
    <div class="costbox" id="costbox">${renderEstimateSummaryHtml(est, w)}</div>
    <div id="deepseek-window-box"${dsWindowHtml ? "" : " hidden"}>${dsWindowHtml}</div>
    ${buildWizardBookBibleHtml(w)}
    ${buildWizardBilingualHtml(w)}
    <button type="button" class="advtoggle" aria-expanded="${w.advancedOpen ? "true" : "false"}" onclick="bfToggleAdvanced()">
      <span><span style="color:var(--accent)">⚙</span> Advanced — provider, searchable model catalog, reasoning, concurrency, QA, context, validation</span>
      <span>${w.advancedOpen ? "▾" : "▸"}</span>
    </button>
    <div class="advbody" ${w.advancedOpen ? "" : "hidden"}>
      <div class="field-label">Provider</div>
      <div class="chips" style="margin-bottom:14px">${providerChips}</div>
      ${needsBase ? `<label class="field-label" for="w_base">Base URL</label><input class="inp" id="w_base" placeholder="https://api.example.com/v1" value="${esc(w.baseUrl)}" style="margin-bottom:14px" onchange="syncWizInputs();updateReasoningUi();loadProviderModels(App.wizard.provider,true)">` : ""}
      ${needsKey ? `<label class="field-label" for="w_key">API key</label><input class="inp" id="w_key" type="password" autocomplete="off" placeholder="Paste once for this session" value="${esc(w.apiKey)}" onchange="syncWizInputs();loadProviderModels(App.wizard.provider,true)"><div class="keyline" style="margin-bottom:14px">Read from the server environment or kept in memory for this session only.</div>` : ""}
      <div class="model-picker">
        <div class="model-picker-head">
          <div class="model-picker-title">
            <span class="field-label">Models · ${esc(opt.label || opt.id)}</span>
            <span id="w_model_source">${buildModelPickerStatusHtml(slot, opt)}</span>
          </div>
          <button type="button" class="btn btn-ghost btn-sm" id="w_model_refresh" ${slot.loading ? "disabled" : ""} onclick="bfRefreshProviderModels()">${slot.loading ? "Refreshing…" : "↻ Refresh list"}</button>
        </div>
        <div class="model-search-bar">
          <div class="model-search-wrap">
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/></svg>
            <input class="inp model-search-inp" id="w_model_search" type="search" aria-label="Search models" placeholder="${esc(searchPlaceholder)}" value="${esc(w.modelSearch || "")}" oninput="bfModelSearch(this.value)" onkeydown="bfModelSearchKey(event)">
          </div>
          <div class="model-filter-tabs" id="w_model_tabs">${buildModelPickerTabsHtml(w, modelItems)}</div>
        </div>
        <div class="model-picker-note" id="w_model_note" ${slot.note ? "" : "hidden"}>${esc(slot.note || "")}</div>
        <div class="model-picker-meta" id="w_model_count">
          <span>Showing ${num(filteredModels.length)} of ${num(modelItems.length)} models · Selected: <b>${esc(w.model || "none")}</b></span>
          ${(w.modelSearch || "").trim() ? `<button type="button" class="btn btn-subtle btn-sm" onclick="bfClearModelSearch()">Clear filter</button>` : ""}
        </div>
        <div class="model-browser scr${modelItems.length <= 6 ? " compact" : ""}" id="w_model_browser">${buildModelCardsHtml(w, modelItems)}</div>
        <div class="model-custom-row">
          <label for="w_modelid">Manual model ID (optional)</label>
          <input class="inp" id="w_modelid" placeholder="provider/model-name" value="${esc(w.model)}" oninput="App.wizard.model=this.value.trim();invalidateWizardEstimate();syncWizardSummary()" onchange="syncWizardSummary();updateModelPickerView();requestEstimate()">
        </div>
      </div>
      <div class="reasoning-box" id="w_reasoning_box">
        <div class="reasoning-head">
          <span class="field-label">Reasoning / thinking</span>
          <span class="reasoning-badge" id="w_reasoning_badge">${esc(reasoningMode)}</span>
        </div>
        <div class="chips" id="w_reasoning_chips">${reasoningChips}</div>
        <div class="reasoning-hint" id="w_reasoning_hint">${reasoningWireHintHtml(w.provider, w.baseUrl, reasoningMode)}</div>
      </div>
      <div class="adv-grid">
        <div class="adv-cell">
          <label for="w_conc" style="font:500 12.5px var(--sans);color:var(--muted)">Concurrency</label>
          <div class="stepper">
            <button type="button" class="stepbtn" aria-label="Decrease concurrency" onclick="bfConc(-1)">−</button>
            <input class="numin" id="w_conc" type="number" min="1" max="16" value="${w.concurrency}">
            <button type="button" class="stepbtn" aria-label="Increase concurrency" onclick="bfConc(1)">+</button>
          </div>
        </div>
        <button type="button" class="adv-cell" onclick="bfCycleQa()"><span>QA pass</span><span class="val">${esc(w.qa)}</span></button>
        <button type="button" class="adv-cell" onclick="bfCycleContext()"><span>Context window</span><span class="val">${w.context}</span></button>
        <button type="button" class="adv-cell" aria-pressed="${w.validate ? "true" : "false"}" onclick="bfToggleValidate()"><span>Validate output</span><span class="val" style="${w.validate ? "color:var(--good)" : ""}">${w.validate ? "On" : "Off"}</span></button>
      </div>
      ${buildWizardReviewerHtml(w)}
    </div>`;
  syncWizardSummary();
  if (w.advancedOpen) loadProviderModels(w.provider, false);
  if (w.file && !w.estimate) requestEstimate();
}
function bfToggleAdvanced() {
  syncWizInputs();
  App.wizard.advancedOpen = !App.wizard.advancedOpen;
  renderReviewStep($("#wizbody"));
}
function bfPickProvider(id) {
  syncWizInputs();
  bfCancelScheduledLaunch(true);
  const w = App.wizard;
  w.provider = id;
  w.modelSearch = "";
  w.modelTab = "all";
  const opt = providerOption(id);
  w.model = opt.default_model || (opt.models || [])[0] || w.model;
  invalidateWizardEstimate();
  renderReviewStep($("#wizbody"));
}
function bfPickModel(m) {
  if (!App.wizard || !m) return;
  syncWizInputs();
  App.wizard.model = String(m).trim();
  const mid = $("#w_modelid");
  if (mid) mid.value = App.wizard.model;
  invalidateWizardEstimate();
  syncWizardSummary();
  if ($("#w_model_browser")) {
    updateModelPickerView();
    if (App.wizard.file) requestEstimate();
  } else {
    renderReviewStep($("#wizbody"));
  }
}
function bfConc(d) { const el = $("#w_conc"); if (!el) return; let v = (parseInt(el.value, 10) || 1) + d; v = Math.max(1, Math.min(16, v)); el.value = v; App.wizard.concurrency = v; }
function bfCycleQa() { syncWizInputs(); const w = App.wizard; w.qa = w.qa === "off" ? "suspicious" : w.qa === "suspicious" ? "all" : "off"; invalidateWizardEstimate(); renderReviewStep($("#wizbody")); }
function bfCycleContext() { syncWizInputs(); const w = App.wizard; w.context = w.context >= 6 ? 0 : w.context + 1; invalidateWizardEstimate(); renderReviewStep($("#wizbody")); }
function bfToggleValidate() { syncWizInputs(); App.wizard.validate = !App.wizard.validate; renderReviewStep($("#wizbody")); }

function buildWizardReviewerHtml(w) {
  const dcMode = w.doubleCheckMode || "off";
  const modes = [
    ["off", "Off"],
    ["audit", "Audit & suggest"],
    ["autofix", "Audit & auto-fix"],
  ];
  const revProv = w.reviewerProvider || "";
  const effectiveProv = revProv || w.provider;
  const revOpt = providerOption(effectiveProv);
  const needsRevKey = dcMode !== "off" && revProv && revOpt.requires_key === true && App.providerKeys[revProv] !== true;
  const needsRevBase = dcMode !== "off" && effectiveProv === "openai-compatible" && revProv === "openai-compatible";
  const revReasoning = w.reviewerReasoning || "auto";
  return `<div class="reasoning-box" id="w_reviewer_box" style="margin-top:14px">
    <div class="reasoning-head">
      <span class="field-label">Editorial reviewer pass (optional)</span>
      <span class="reasoning-badge">${esc(dcMode === "off" ? "off" : dcMode === "autofix" ? "auto-fix" : "review-first")}</span>
    </div>
    <div class="chips" style="margin-bottom:8px">${modes.map(([id, label]) =>
      `<button type="button" class="chip ${dcMode === id ? "on" : ""}" aria-pressed="${dcMode === id ? "true" : "false"}" onclick="bfPickWizardReviewerMode('${id}')">${esc(label)}</button>`).join("")}</div>
    <div class="reasoning-hint">Run a stronger model as a final editor after translation — or leave Off and trigger Editorial Review post-hoc from the Review studio anytime.</div>
    ${dcMode !== "off" ? `
      <div style="margin-top:12px">
        <div class="field-label">Reviewer provider</div>
        <div class="chips" style="margin-bottom:10px">
          <button type="button" class="chip ${!revProv ? "on" : ""}" onclick="bfPickWizardReviewerProvider('')">Same as translator</button>
          ${(App.options.providers || []).map(p =>
            `<button type="button" class="chip ${revProv === p.id ? "on" : ""}" onclick="bfPickWizardReviewerProvider('${esc(p.id)}')">${esc(p.label || p.id)}</button>`).join("")}
        </div>
        <label class="field-label" for="w_rev_model">Reviewer model ID (optional)</label>
        <input class="inp" id="w_rev_model" placeholder="e.g. anthropic/claude-sonnet-4, google/gemini-2.5-pro, deepseek-v4-pro" value="${esc(w.reviewerModel || "")}" onchange="syncWizInputs()" style="margin-bottom:10px">
        ${needsRevBase ? `<label class="field-label" for="w_rev_base">Reviewer base URL</label><input class="inp" id="w_rev_base" placeholder="https://api.example.com/v1" value="${esc(w.reviewerBaseUrl || "")}" onchange="syncWizInputs()" style="margin-bottom:10px">` : ""}
        ${needsRevKey ? `<label class="field-label" for="w_rev_key">Reviewer API key (${esc(revOpt.label || revProv)})</label><input class="inp" id="w_rev_key" type="password" autocomplete="off" placeholder="Paste key for this session" value="${esc(w.reviewerApiKey || "")}" onchange="syncWizInputs()" style="margin-bottom:10px">` : ""}
        <div class="field-label">Reviewer reasoning</div>
        <div class="chips">${REASONING_MODES.map(m =>
          `<button type="button" class="chip ${revReasoning === m.id ? "on" : ""}" onclick="bfPickWizardReviewerReasoning('${m.id}')">${esc(m.label)}</button>`).join("")}</div>
      </div>` : ""}
  </div>`;
}
function bfPickWizardReviewerMode(mode) {
  syncWizInputs();
  App.wizard.doubleCheckMode = mode;
  invalidateWizardEstimate();
  renderReviewStep($("#wizbody"));
}
function bfPickWizardReviewerProvider(prov) {
  syncWizInputs();
  App.wizard.reviewerProvider = prov;
  renderReviewStep($("#wizbody"));
}
function bfPickWizardReviewerReasoning(mode) {
  syncWizInputs();
  App.wizard.reviewerReasoning = mode;
  renderReviewStep($("#wizbody"));
}

/* ---------------- Pre-Translation Book Bible (Wizard Step 4) ---------------- */
function ensureWizardBible(w) {
  if (!w.bible) w.bible = freshBookBible();
  return w.bible;
}
function buildWizardBookBibleHtml(w) {
  const b = ensureWizardBible(w);
  const entChecked = (b.entities || []).filter(e => e.checked && e.source_name.trim() && e.target_name.trim()).length;
  const glChecked = (b.glossary || []).filter(g => g.checked && g.source_text.trim() && g.target_text.trim()).length;
  const hasStyle = Boolean(b.style && Object.values(b.style).some(v => Array.isArray(v) ? v.length > 0 : Boolean(v)));
  const badgeHtml = b.approved && w.bookId
    ? `<span class="badge done" id="wiz-bible-badge">Active · ${esc(w.bookId)}</span>`
    : (b.data ? `<span class="badge info" id="wiz-bible-badge">Preview ready</span>` : `<span class="badge" id="wiz-bible-badge">Optional · ~10s</span>`);
  const costNote = b.data && b.data.cost_usd != null ? ` · ${fmtEstimatePrice(b.data.cost_usd)}` : "";
  const categories = ["person", "place", "object", "invented", "style", "phrase", "other"];

  let previewHtml = "";
  if (b.data) {
    const tab = b.tab || "entities";
    let tabBody = "";
    if (tab === "entities") {
      tabBody = `<div class="bible-rows">${(b.entities || []).map((e, i) => `<div class="bible-row ${e.checked ? "on" : ""}">
          <input type="checkbox" class="rev-ed-rule-chk" aria-label="Include entity ${esc(e.source_name)}" ${e.checked ? "checked" : ""} onchange="bfBibleToggle('entities',${i},this.checked)">
          <input class="inp bible-inp" aria-label="Entity source" placeholder="Source name" value="${esc(e.source_name || "")}" oninput="bfBibleEdit('entities',${i},'source_name',this.value)">
          <span class="rev-ed-arrow">→</span>
          <input class="inp bible-inp" aria-label="Entity target" placeholder="Target rendering" value="${esc(e.target_name || "")}" oninput="bfBibleEdit('entities',${i},'target_name',this.value)">
          <select class="inp bible-sel" aria-label="Gender" onchange="bfBibleEdit('entities',${i},'gender_target',this.value)">
            <option value="" ${!e.gender_target ? "selected" : ""}>Gender —</option>
            <option value="m" ${e.gender_target === "m" ? "selected" : ""}>m</option>
            <option value="f" ${e.gender_target === "f" ? "selected" : ""}>f</option>
            <option value="n" ${e.gender_target === "n" ? "selected" : ""}>n</option>
          </select>
          <input class="inp bible-role" aria-label="Role" placeholder="Role" value="${esc(e.role || "")}" oninput="bfBibleEdit('entities',${i},'role',this.value)">
        </div>`).join("") || `<div class="bible-empty">No entities proposed — add one below if needed.</div>`}
        <button type="button" class="btn btn-subtle btn-sm" style="margin-top:6px" onclick="bfBibleAddRow('entities')">+ Add entity</button>
      </div>`;
    } else if (tab === "glossary") {
      tabBody = `<div class="bible-rows">${(b.glossary || []).map((g, i) => `<div class="bible-row ${g.checked ? "on" : ""}">
          <input type="checkbox" class="rev-ed-rule-chk" aria-label="Include term ${esc(g.source_text)}" ${g.checked ? "checked" : ""} onchange="bfBibleToggle('glossary',${i},this.checked)">
          <input class="inp bible-inp" aria-label="Term source" placeholder="Source term" value="${esc(g.source_text || "")}" oninput="bfBibleEdit('glossary',${i},'source_text',this.value)">
          <span class="rev-ed-arrow">→</span>
          <input class="inp bible-inp" aria-label="Term target" placeholder="Canonical target" value="${esc(g.target_text || "")}" oninput="bfBibleEdit('glossary',${i},'target_text',this.value)">
          <select class="inp bible-sel" aria-label="Category" onchange="bfBibleEdit('glossary',${i},'category',this.value)">
            ${categories.map(c => `<option value="${c}" ${(g.category || "other") === c ? "selected" : ""}>${c}</option>`).join("")}
          </select>
        </div>`).join("") || `<div class="bible-empty">No glossary terms proposed — add one below if needed.</div>`}
        <button type="button" class="btn btn-subtle btn-sm" style="margin-top:6px" onclick="bfBibleAddRow('glossary')">+ Add term</button>
      </div>`;
    } else {
      const st = b.style || {};
      tabBody = `<div class="bible-style-grid">
        <label class="bible-field"><span>Narration &amp; prose</span><input class="inp" value="${esc(st.narration || "")}" oninput="bfBibleStyleEdit('narration',this.value)" placeholder="e.g. Literary non-fiction"></label>
        <label class="bible-field"><span>Narrative tense</span><input class="inp" value="${esc(st.narration_tense || "")}" oninput="bfBibleStyleEdit('narration_tense',this.value)" placeholder="e.g. passato prossimo"></label>
        <label class="bible-field"><span>Dialogue &amp; quotes</span><input class="inp" value="${esc(st.dialogue_default || "")}" oninput="bfBibleStyleEdit('dialogue_default',this.value)" placeholder="e.g. Italian guillemets «...»"></label>
        <label class="bible-field"><span>Loanword policy</span><input class="inp" value="${esc(st.loanword_policy || "")}" oninput="bfBibleStyleEdit('loanword_policy',this.value)" placeholder="e.g. Keep journal titles in italics"></label>
        <label class="bible-field"><span>Do not translate (comma-separated)</span><input class="inp" value="${esc((st.do_not_translate || []).join(", "))}" oninput="bfBibleStyleListEdit('do_not_translate',this.value)" placeholder="e.g. Iskra, Rabocheye Dyelo"></label>
        <label class="bible-field"><span>Typography / punctuation (comma-separated)</span><input class="inp" value="${esc((st.preserve_punctuation || []).join(", "))}" oninput="bfBibleStyleListEdit('preserve_punctuation',this.value)" placeholder="e.g. « », ’"></label>
        <label class="bible-field full"><span>Book-specific editorial instructions</span><textarea class="inp" rows="3" oninput="bfBibleStyleEdit('free_text_instructions',this.value)" placeholder="Concrete rules injected into every chapter prompt...">${esc(st.free_text_instructions || "")}</textarea></label>
      </div>`;
    }

    previewHtml = `<div class="bible-preview" id="wiz-bible-preview">
      ${b.data.proposal && b.data.proposal.summary ? `<div class="bible-brief">${esc(b.data.proposal.summary)}</div>` : ""}
      <div class="bible-meta">Analyzed ${num(b.data.sampled_chapters || 0)} chapter${b.data.sampled_chapters === 1 ? "" : "s"} &amp; ${num(b.data.detected_candidates || 0)} recurring term candidates · <span class="mono">${esc(b.data.provider)} / ${esc(b.data.model)}</span>${costNote}</div>
      <div class="bible-tabs">
        <button type="button" class="chip ${tab === "entities" ? "on" : ""}" onclick="bfBibleTab('entities')">Entities (${entChecked}/${(b.entities || []).length})</button>
        <button type="button" class="chip ${tab === "glossary" ? "on" : ""}" onclick="bfBibleTab('glossary')">Glossary (${glChecked}/${(b.glossary || []).length})</button>
        <button type="button" class="chip ${tab === "style" ? "on" : ""}" onclick="bfBibleTab('style')">Style &amp; typography${hasStyle ? " ✓" : ""}</button>
      </div>
      ${tabBody}
      <div class="bible-actions">
        <div class="chips">
          <button type="button" class="chip ${(b.scope || "book") === "book" ? "on" : ""}" onclick="bfBibleScope('book')">This book only</button>
          <button type="button" class="chip ${b.scope === "global" ? "on" : ""}" onclick="bfBibleScope('global')">Global</button>
        </div>
        <button type="button" class="btn btn-primary btn-sm" id="wiz-bible-approve" ${b.saving ? "disabled" : ""} onclick="bfApproveBookBible()">${b.saving ? "Saving…" : (b.approved ? "↻ Update bound Book Bible" : "✓ Approve & bind to translation")}</button>
        <button type="button" class="btn btn-subtle btn-sm" onclick="bfResetBookBible()">Clear</button>
      </div>
    </div>`;
  }

  return `<div class="bible-card ${b.approved ? "approved" : ""}" id="wiz-bible-card">
    <div class="bible-head">
      <div>
        <div class="bible-title">✦ Pre-Translation Book Bible ${badgeHtml}</div>
        <div class="bible-sub">Pre-scan proper nouns, conceptual terms, grammatical gender, and punctuation/tense conventions in 1 fast call before translating Segment 1.</div>
      </div>
      <button type="button" class="btn ${b.data ? "btn-ghost" : "btn-primary"} btn-sm" id="wiz-bible-generate" ${(!w.file || b.loading) ? "disabled" : ""} onclick="bfGenerateBookBible()">${b.loading ? "Generating…" : (b.data ? "↻ Regenerate" : "✦ Generate Book Bible")}</button>
    </div>
    ${b.error ? `<div class="bible-msg bad" id="wiz-bible-status">${esc(b.error)}</div>` : ""}
    ${b.notice ? `<div class="bible-msg good" id="wiz-bible-status">${esc(b.notice)}</div>` : ""}
    ${previewHtml}
  </div>`;
}
function bfBibleTab(tab) {
  if (!App.wizard) return;
  ensureWizardBible(App.wizard).tab = tab;
  renderReviewStep($("#wizbody"));
}
function bfBibleScope(scope) {
  if (!App.wizard) return;
  ensureWizardBible(App.wizard).scope = scope === "global" ? "global" : "book";
  renderReviewStep($("#wizbody"));
}
function bfBibleToggle(listName, idx, checked) {
  if (!App.wizard) return;
  const b = ensureWizardBible(App.wizard);
  if (b[listName] && b[listName][idx]) b[listName][idx].checked = Boolean(checked);
}
function bfBibleEdit(listName, idx, field, value) {
  if (!App.wizard) return;
  const b = ensureWizardBible(App.wizard);
  if (b[listName] && b[listName][idx]) b[listName][idx][field] = String(value || "");
}
function bfBibleAddRow(listName) {
  if (!App.wizard) return;
  const b = ensureWizardBible(App.wizard);
  if (listName === "entities") {
    b.entities.push({ checked: true, source_name: "", target_name: "", gender_target: "", role: "", notes: "" });
  } else {
    b.glossary.push({ checked: true, source_text: "", target_text: "", category: "other", notes: "", case_sensitive: false });
  }
  renderReviewStep($("#wizbody"));
}
function bfBibleStyleEdit(field, value) {
  if (!App.wizard) return;
  const b = ensureWizardBible(App.wizard);
  b.style = b.style || {};
  b.style[field] = String(value || "").trim() || null;
}
function bfBibleStyleListEdit(field, value) {
  if (!App.wizard) return;
  const b = ensureWizardBible(App.wizard);
  b.style = b.style || {};
  b.style[field] = String(value || "").split(",").map(s => s.trim()).filter(Boolean);
}
function bfResetBookBible() {
  if (!App.wizard) return;
  App.wizard.bookId = "";
  App.wizard.bible = freshBookBible();
  invalidateWizardEstimate();
  renderReviewStep($("#wizbody"));
}
async function bfGenerateBookBible() {
  syncWizInputs();
  const w = App.wizard;
  if (!w || !w.file) return;
  const b = ensureWizardBible(w);
  b.loading = true;
  b.error = "";
  b.notice = "";
  renderReviewStep($("#wizbody"));
  const fd = new FormData();
  fd.append("file", w.file);
  fd.append("target", w.to || "Italian");
  if (w.from) fd.append("source", w.from);
  fd.append("provider", w.provider || "mock");
  if (w.model) fd.append("model", w.model);
  if (w.reasoning) fd.append("reasoning", w.reasoning);
  if (w.baseUrl) fd.append("base_url", w.baseUrl);
  if (w.apiKey) fd.append("api_key", w.apiKey);
  try {
    const r = await bfFetch("/api/bible/generate", { method: "POST", body: fd });
    const data = await r.json().catch(() => ({}));
    if (!r.ok) {
      b.error = data.error || "Could not generate Book Bible";
      if (data.requires_api_key) w.advancedOpen = true;
      b.loading = false;
      renderReviewStep($("#wizbody"));
      return;
    }
    const prop = data.proposal || {};
    b.loading = false;
    b.data = data;
    b.approved = false;
    b.entities = (prop.entities || []).map(e => Object.assign({ checked: true }, e));
    b.glossary = (prop.glossary_terms || []).map(g => Object.assign({ checked: true }, g));
    b.style = Object.assign({ do_not_translate: [], preserve_punctuation: [] }, prop.style || {});
    b.tab = b.entities.length ? "entities" : (b.glossary.length ? "glossary" : "style");
    b.notice = "Review or edit any item below, then click Approve & bind to activate from Segment 1.";
    await loadProviderStatus();
    renderReviewStep($("#wizbody"));
  } catch (e) {
    b.loading = false;
    b.error = e.message || "Could not generate Book Bible";
    renderReviewStep($("#wizbody"));
  }
}
async function bfApproveBookBible() {
  syncWizInputs();
  const w = App.wizard;
  if (!w) return;
  const b = ensureWizardBible(w);
  if (!b.data || !b.data.book_id) return;
  b.saving = true;
  b.error = "";
  renderReviewStep($("#wizbody"));
  const entities = (b.entities || [])
    .filter(e => e.checked && String(e.source_name || "").trim() && String(e.target_name || "").trim())
    .map(e => ({
      source_name: String(e.source_name).trim(),
      target_name: String(e.target_name).trim(),
      gender_target: e.gender_target || null,
      role: e.role ? String(e.role).trim() : null,
      notes: e.notes ? String(e.notes).trim() : null,
    }));
  const glossary_terms = (b.glossary || [])
    .filter(g => g.checked && String(g.source_text || "").trim() && String(g.target_text || "").trim())
    .map(g => ({
      source_text: String(g.source_text).trim(),
      target_text: String(g.target_text).trim(),
      category: g.category || "other",
      notes: g.notes ? String(g.notes).trim() : null,
      case_sensitive: Boolean(g.case_sensitive),
    }));
  try {
    const r = await bfFetch("/api/bible/apply", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        book_id: b.data.book_id,
        scope_kind: b.scope || "book",
        source_language: w.from || b.data.source_language || "auto",
        target_language: w.to || b.data.target_language || "Italian",
        summary: b.data.proposal ? b.data.proposal.summary : null,
        entities,
        glossary_terms,
        style: b.style || {},
      }),
    });
    const saved = await r.json().catch(() => ({}));
    if (!r.ok) throw new Error(saved.error || "Could not save Book Bible");
    w.bookId = saved.book_id || b.data.book_id;
    b.approved = true;
    b.savedCounts = saved;
    b.notice = `Book Bible active (${w.bookId}) · saved ${saved.entities_saved || 0} entities, ${saved.glossary_saved || 0} glossary terms${saved.style_saved ? " & style sheet" : ""}. Every segment from #1 will inherit it.`;
    invalidateWizardEstimate();
  } catch (e) {
    b.error = e.message || "Could not save Book Bible";
  } finally {
    b.saving = false;
    renderReviewStep($("#wizbody"));
  }
}

async function requestEstimate() {
  const w = App.wizard; if (!w || !w.file) return;
  if (App.estimateAbort) {
    try { App.estimateAbort.abort(); } catch (e) {}
    App.estimateAbort = null;
  }
  const reqId = ++App.estimateRequest;
  const requestKey = wizardEstimateKey(w);
  const controller = typeof AbortController !== "undefined" ? new AbortController() : null;
  App.estimateAbort = controller;
  const fd = new FormData();
  fd.append("file", w.file);
  fd.append("provider", w.provider);
  if (w.model) fd.append("model", w.model);
  if (w.from) fd.append("source", w.from);
  if (w.to) fd.append("target", w.to);
  if (w.profile) fd.append("profile", w.profile);
  if (w.reasoning) fd.append("reasoning", w.reasoning);
  if (w.qa) fd.append("qa", w.qa);
  if (w.doubleCheckMode && w.doubleCheckMode !== "off") fd.append("double_check", "full");
  if (w.bookId) fd.append("book_id", w.bookId);
  fd.append("context_window", String(w.context ?? 3));
  try {
    const fetchOpts = { method: "POST", body: fd };
    if (controller) fetchOpts.signal = controller.signal;
    const r = await bfFetch("/api/estimate", fetchOpts);
    const j = await r.json();
    if (!r.ok) return;
    if (reqId === App.estimateRequest && App.screen === "wizard" && App.wizard === w && wizardEstimateKey(w) === requestKey) {
      w.estimate = j;
      const box = $("#costbox");
      if (box) box.innerHTML = renderEstimateSummaryHtml(j, w);
      const dsBox = $("#deepseek-window-box");
      if (dsBox) {
        const html = renderDeepSeekWindowHtml(j, w);
        dsBox.innerHTML = html;
        dsBox.hidden = !html;
      }
    }
  } catch (e) {} finally {
    if (controller && App.estimateAbort === controller) App.estimateAbort = null;
  }
}

async function bfWizNext() {
  syncWizInputs();
  const w = App.wizard;
  w.status = "";
  if (w.step === 0) { if (!w.file) { toastWiz("Choose an EPUB or PDF file to continue."); return; } w.step = 1; return renderWizard($("#stage")); }
  if (w.step === 1) { if (!w.to) { toastWiz("Choose a target language to continue."); return; } w.step = 2; return renderWizard($("#stage")); }
  if (w.step === 2) { w.step = 3; return renderWizard($("#stage")); }
  return launchTranslation();
}
function toastWiz(msg) { const el = $("#launchstatus"); if (el) { el.textContent = msg; if (el.classList) el.classList.toggle("warn", !!msg); } if (App.wizard) App.wizard.status = msg; }

async function launchTranslation() {
  const w = App.wizard;
  bfCancelScheduledLaunch(true);
  if (!w.file) { w.step = 0; renderWizard($("#stage")); return toastWiz("Choose an EPUB or PDF file first."); }
  const opt = providerOption(w.provider);
  if (opt.requires_base_url && !w.baseUrl) { w.advancedOpen = true; renderWizBody(); return toastWiz("Base URL is required for this provider."); }
  if (w.launching) return;
  w.launching = true;
  const btn = $("#wiznext");
  const reenable = () => { w.launching = false; if (btn) { btn.disabled = false; btn.textContent = "Start translation"; } };
  if (btn) { btn.disabled = true; btn.textContent = "Starting…"; }
  toastWiz(/\.pdf$/i.test(w.fileName || "") ? "Converting PDF & starting…" : "Uploading EPUB…");
  const fd = new FormData();
  fd.append("file", w.file);
  fd.append("target", w.to);
  if (w.from) fd.append("source", w.from);
  fd.append("provider", w.provider);
  if (w.model) fd.append("model", w.model);
  fd.append("profile", w.profile);
  if (w.reasoning) fd.append("reasoning", w.reasoning);
  if (w.bilingualMode && w.bilingualMode !== "replace") {
    fd.append("bilingual_mode", w.bilingualMode);
    if (w.bilingualStyle) fd.append("bilingual_style", w.bilingualStyle);
    if (w.bilingualMode === "append-text" && w.bilingualSeparator) {
      fd.append("bilingual_separator", w.bilingualSeparator);
    }
  }
  fd.append("concurrency", String(w.concurrency));
  fd.append("qa", w.qa);
  if (w.doubleCheckMode && w.doubleCheckMode !== "off") {
    fd.append("double_check", "full");
    if (w.doubleCheckMode === "autofix") fd.append("double_check_auto_correct", "true");
    if (w.reviewerProvider) fd.append("double_check_provider", w.reviewerProvider);
    if (w.reviewerModel) fd.append("double_check_model", w.reviewerModel);
    if (w.reviewerBaseUrl) fd.append("double_check_base_url", w.reviewerBaseUrl);
    if (w.reviewerReasoning && w.reviewerReasoning !== "auto") fd.append("double_check_reasoning", w.reviewerReasoning);
    if (w.reviewerApiKey) fd.append("double_check_api_key", w.reviewerApiKey);
  }
  fd.append("context_window", String(w.context));
  if (w.bookId) fd.append("book_id", w.bookId);
  if (w.validate) fd.append("validate_output", "true");
  if (w.apiKey) fd.append("api_key", w.apiKey);
  if (w.baseUrl) fd.append("base_url", w.baseUrl);
  try {
    const r = await bfFetch("/api/translate", { method: "POST", body: fd });
    const j = await r.json();
    if (!r.ok) { reenable(); toastWiz(j.error || "Launch failed"); return; }
    await loadProviderStatus();
    if (j.job_id) {
      toastWiz(j.completed_with_failures ? "Finished with review items — opening review…" : "Started — opening job…");
      bfGo(j.completed_with_failures ? "review" : "progress", { selected: j.job_id, selectedJob: null });
      return;
    }
    toastWiz("Started — locating job…");
    trySelectPending(j.input_path, 0, reenable);
  } catch (e) { reenable(); toastWiz("Launch failed"); }
}
async function trySelectPending(inputPath, attempt, reenable) {
  if (attempt > 25) {
    if (typeof reenable === "function") reenable();
    const el = $("#launchstatus");
    if (el) el.innerHTML = `Still locating job — <button class="btn btn-ghost btn-sm" type="button" onclick="bfGo('library')">Open Library</button>`;
    if (App.wizard) App.wizard.status = "Still locating job — open the Library to view it.";
    return;
  }
  let jobs = [];
  try { jobs = await (await bfFetch("/api/jobs")).json(); } catch (e) {}
  const match = jobs.find(j => j.input_path === inputPath);
  if (match) { bfGo(match.status === "needs_review" && match.output_exists ? "review" : "progress", { selected: match.id, selectedJob: null }); return; }
  setTimeout(() => trySelectPending(inputPath, attempt + 1, reenable), 900);
}

/* ---------------- Audiobooks ---------------- */
function audioWarnings(data) {
  const warnings = data && (Array.isArray(data.warnings) ? data.warnings
    : data.process && Array.isArray(data.process.warnings) ? data.process.warnings : []);
  return warnings || [];
}
function audioWarningMessage(warning) {
  if (typeof warning === "string") return warning;
  if (warning && typeof warning === "object") return warning.message || warning.warning || warning.kind || "Audiobook output may be degraded.";
  return String(warning || "Audiobook output may be degraded.");
}
function audioStatusLabel(status, warnings) {
  return status === "succeeded" && warnings.length ? "Succeeded with warnings" : status;
}
function audioTerminal(status) { return ["succeeded","failed","cancelled"].includes(status); }
function audioHasSource(w) { return !!(w && (w.file || w.sourceJobId)); }
function appendAudioSource(fd, w) {
  if (w.sourceJobId) fd.append("source_job_id", w.sourceJobId);
  else if (w.file) fd.append("file", w.file);
}
function audioProviderOption(id) {
  return (App.options.audio_providers || []).find(p => p.id === id)
    || { id:"mock", label:"mock", models:["mock-silence"], default_model:"mock-silence",
      default_voice:"mock", formats:["wav"], default_format:"wav", requires_key:false,
      requires_voice:false, supports_auto_model:false, supports_instructions:false, supports_speed:true, max_chars:40000 };
}
function audioProviderMaxChars(provider, model) {
  const perModel = provider.model_max_chars || {};
  const limit = Number(perModel[model]);
  if (Number.isFinite(limit) && limit > 0) return limit;
  return Math.max(1, Number(provider.max_chars) || 4096);
}
function bfAudioProvider(id) {
  syncAudioInputs();
  const w = App.audioWizard, p = audioProviderOption(id);
  w.provider = id; w.model = p.default_model; w.voice = p.default_voice;
  w.maxChars = Math.min(w.maxChars, audioProviderMaxChars(p, w.model));
  w.format = p.default_format; w.speed = 1; w.instructions = ""; w.status = ""; w.estimate = null;
  renderAudiobook($("#stage"));
}
function bfAudioFormat(format) { syncAudioInputs(); App.audioWizard.format = format; renderAudiobook($("#stage")); }
function bfAudioModel() { syncAudioInputs(); const w = App.audioWizard, p = audioProviderOption(w.provider); w.maxChars = Math.min(w.maxChars, audioProviderMaxChars(p, w.model)); w.estimate = null; renderAudiobook($("#stage")); }
function bfAudioPickFile(input) {
  const file = input.files && input.files[0]; if (!file) return;
  App.audioWizard.file = file; App.audioWizard.fileName = file.name; App.audioWizard.sourceJobId = ""; App.audioWizard.sourcePath = ""; App.audioWizard.estimate = null; renderAudiobook($("#stage"));
}
function bfAudioDropFile(e) {
  const f = bfDroppedEpub(e);
  if (!f) { audioToast("Please drop an EPUB (.epub) file."); return; }
  App.audioWizard.file = f; App.audioWizard.fileName = f.name; App.audioWizard.sourceJobId = ""; App.audioWizard.sourcePath = ""; App.audioWizard.estimate = null; renderAudiobook($("#stage"));
}
function syncAudioInputs() {
  const w = App.audioWizard; if (!w) return;
  const model = $("#a_model"); if (model) w.model = model.value.trim();
  const voice = $("#a_voice"); if (voice) w.voice = voice.value.trim();
  const speed = $("#a_speed"); if (speed) w.speed = Number(speed.value) || 1;
  const maxChars = $("#a_chars"); if (maxChars) w.maxChars = Math.max(1, Math.min(audioProviderMaxChars(audioProviderOption(w.provider), w.model), parseInt(maxChars.value, 10) || 2000));
  const concurrency = $("#a_conc"); if (concurrency) w.concurrency = Math.max(1, Math.min(16, parseInt(concurrency.value, 10) || 4));
  const instructions = $("#a_instructions"); if (instructions) w.instructions = instructions.value.trim();
  const baseUrl = $("#a_base"); if (baseUrl) w.baseUrl = baseUrl.value.trim();
  const key = $("#a_key"); if (key) w.apiKey = key.value;
  const stitch = $("#a_stitch"); if (stitch) w.stitch = stitch.checked;
  const m4b = $("#a_m4b"); if (m4b) w.m4b = m4b.checked;
  const chapterGap = $("#a_gap_chapter"); if (chapterGap) w.chapterGap = Math.max(0, Math.min(10000, parseInt(chapterGap.value, 10) || 0));
  const single = $("#a_single"); if (single) w.single = single.checked;
  const loudnorm = $("#a_loudnorm"); if (loudnorm) w.loudnorm = loudnorm.checked;
  const seed = $("#a_seed"); if (seed) w.seed = seed.value.trim();
  const language = $("#a_language"); if (language) w.language = language.value.trim();
  const chapters = $("#a_chapters"); if (chapters) w.chapters = chapters.value.trim();
  const norm = $("#a_text_normalization"); if (norm) w.textNormalization = norm.value;
  const timeout = $("#a_timeout"); if (timeout) w.timeoutSeconds = timeout.value.trim();
}
function audioToast(message) { const el = $("#audio-status"); if (el) el.textContent = message; if (App.audioWizard) App.audioWizard.status = message; }

function bfAudioEstimateDebounced() {
  const w = App.audioWizard; if (!w) return;
  syncAudioInputs(); w.estimate = null; App.audioEstimateRequest += 1;
  const line = $("#audio-estimate"); if (line) line.hidden = true;
  if (App.audioEstimateTimer) clearTimeout(App.audioEstimateTimer);
  App.audioEstimateTimer = setTimeout(bfAudioEstimate, 300);
}
function audioEstimateHtml(estimate) {
  if (!estimate) return "";
  const parts = [`${num(estimate.chapters)} chapters`, `${num(estimate.chunks)} chunks`, `${num(estimate.characters)} characters`];
  if (estimate.est_cost_usd != null) parts.push(`~$${Number(estimate.est_cost_usd).toFixed(2)}`);
  if (estimate.est_credits != null) parts.push(`~${num(Math.round(Number(estimate.est_credits)))} credits`);
  if (estimate.quota) {
    const remaining = num(estimate.quota.remaining);
    parts.push(estimate.quota.fits
      ? `quota OK (${remaining} left)`
      : `<span class="audio-estimate-bad">quota exceeded (${remaining} left)</span>`);
  }
  return parts.join(" · ");
}
async function bfAudioEstimate() {
  const w = App.audioWizard; if (!audioHasSource(w) || App.screen !== "audiobook" || App.audioSelected) return;
  syncAudioInputs();
  const request = ++App.audioEstimateRequest;
  const fd = new FormData(); appendAudioSource(fd, w); fd.append("provider", w.provider);
  if (w.model) fd.append("model", w.model);
  fd.append("max_chars", String(w.maxChars));
  try {
    const response = await bfFetch("/api/audiobook/estimate", { method:"POST", body:fd });
    const result = await response.json();
    if (!response.ok || request !== App.audioEstimateRequest || App.audioWizard !== w) throw new Error();
    w.estimate = result;
    const line = $("#audio-estimate"); if (line) { line.innerHTML = audioEstimateHtml(result); line.hidden = false; }
  } catch (error) {
    if (request === App.audioEstimateRequest) { w.estimate = null; const line = $("#audio-estimate"); if (line) line.hidden = true; }
  }
}
async function loadElevenLabsVoices() {
  if (App.audioVoices !== null || App.audioVoicesLoading) return;
  App.audioVoicesLoading = true;
  try {
    const response = await bfFetch("/api/audio/voices?provider=elevenlabs");
    const result = await response.json();
    App.audioVoices = response.ok && Array.isArray(result.voices) ? result.voices : [];
  } catch (error) {
    App.audioVoices = [];
  } finally {
    App.audioVoicesLoading = false;
    if (App.screen === "audiobook" && App.audioWizard && App.audioWizard.provider === "elevenlabs" && !App.audioSelected) {
      renderAudiobook($("#stage"));
    }
  }
}

function renderAudiobook(stage) {
  if (App.audioSelected) return renderAudiobookProgress(stage, App.audioSelected);
  const w = App.audioWizard || (App.audioWizard = freshAudioWizard());
  const p = audioProviderOption(w.provider);
  const estimateLine = audioEstimateHtml(w.estimate);
  const needsKey = p.requires_key && App.providerKeys[`audio:${w.provider}`] !== true;
  const providerChips = (App.options.audio_providers || []).map(provider =>
    `<button type="button" class="chip ${w.provider === provider.id ? "on" : ""}" aria-pressed="${w.provider === provider.id ? "true" : "false"}" onclick="bfAudioProvider('${provider.id}')">${esc(provider.label)}</button>`).join("");
  const formatChips = (p.formats || []).map(format =>
    `<button type="button" class="chip ${w.format === format ? "on" : ""}" aria-pressed="${w.format === format ? "true" : "false"}" onclick="bfAudioFormat('${format}')">${format.toUpperCase()}</button>`).join("");
  const modelField = p.supports_auto_model
    ? `<select class="inp" id="a_model" onchange="bfAudioModel()"><option value="" ${w.model === "" ? "selected" : ""}>Auto (recommended)</option>${(p.models || []).map(model => `<option value="${esc(model)}" ${w.model === model ? "selected" : ""}>${esc(model)}</option>`).join("")}</select>`
    : `<input class="inp" id="a_model" value="${esc(w.model)}" list="audio-models" onchange="bfAudioModel()">`;
  const voices = w.provider === "elevenlabs" && Array.isArray(App.audioVoices) ? App.audioVoices : [];
  const voiceField = voices.length
    ? `<select class="inp" id="a_voice"><option value="">Choose a voice</option>${voices.map(voice => `<option value="${esc(voice.voice_id)}" ${w.voice === voice.voice_id ? "selected" : ""}>${esc(voice.name)} — ${esc(voice.voice_id)}</option>`).join("")}</select>`
    : `<input class="inp" id="a_voice" value="${esc(w.voice)}" placeholder="${p.requires_voice ? "Required ElevenLabs voice ID" : "Voice name"}">`;
  stage.innerHTML = `<div class="wrap wrap-wide">
    <div class="pagehead">
      <div><h1>Audiobook studio</h1><p>Narrate an original or translated EPUB with durable per-chunk checkpoints and chapter stitching.</p></div>
    </div>
    <div class="audio-studio">
      <div class="audio-card">
        <div class="field-label">Source EPUB</div>
        <button type="button" class="drop ${audioHasSource(w) ? "has" : ""}" id="audio-dropzone" onclick="$('#audio-file').click()"
            ondragover="bfDragOver(event)" ondragenter="bfDragOver(event)" ondragleave="bfDragLeave(event)" ondrop="bfAudioDropFile(event)">
          ${w.sourceJobId ? `<div class="fname">${esc(w.sourcePath)}</div><div class="fmeta">Translated EPUB from Library · click to choose another EPUB</div>`
            : w.file ? `<div class="fname">${esc(w.fileName)}</div><div class="fmeta">Click to choose another EPUB</div>`
            : `<div>Drop an <b>EPUB</b> here or click to browse.</div>`}
        </button><input type="file" id="audio-file" accept=".epub" hidden onchange="bfAudioPickFile(this)">

        <div class="field-label" style="margin-top:20px">Speech provider</div>
        <div class="chips">${providerChips}</div>

        <div class="adv-grid" style="margin-top:18px">
          <div><label class="field-label" for="a_model">Model</label>${modelField}</div>
          <div><label class="field-label" for="a_voice">${p.requires_voice ? "Voice ID" : "Voice"}</label>${voiceField}</div>
          <div><label class="field-label" for="a_speed">Speed</label><input class="inp" id="a_speed" type="number" min="0.25" max="4" step="0.05" value="${w.speed}" ${p.supports_speed ? "" : "disabled"}></div>
          <div><label class="field-label" for="a_chars">Chars per request</label><input class="inp" id="a_chars" type="number" min="1" max="${audioProviderMaxChars(p, w.model)}" value="${w.maxChars}" oninput="bfAudioEstimateDebounced()"></div>
          <div><label class="field-label" for="a_conc">Concurrency</label><input class="inp" id="a_conc" type="number" min="1" max="16" value="${w.concurrency}"></div>
          <div><div class="field-label">Format</div><div class="chips">${formatChips}</div></div>
        </div>
        <datalist id="audio-models">${(p.models || []).map(model => `<option value="${esc(model)}">`).join("")}</datalist>

        ${p.supports_instructions ? `<div style="margin-top:16px"><label class="field-label" for="a_instructions">Narration instructions</label><textarea class="inp" id="a_instructions" rows="3" placeholder="Tone, pronunciation, or delivery guidance">${esc(w.instructions)}</textarea></div>` : ""}
        ${w.provider === "openai" ? `<div style="margin-top:16px"><label class="field-label" for="a_base">Optional OpenAI-compatible base URL</label><input class="inp" id="a_base" value="${esc(w.baseUrl)}" placeholder="https://api.openai.com/v1 or http://127.0.0.1:8880/v1"></div>` : ""}
        ${needsKey ? `<div style="margin-top:16px"><label class="field-label" for="a_key">API key</label><input class="inp" id="a_key" type="password" autocomplete="off" placeholder="Held in memory for this dashboard session"><div class="keyline">Injected into the child process environment only — never written to disk or CLI args.</div></div>` : ""}

        <details class="audio-advanced" ${w.advancedOpen ? "open" : ""} ontoggle="if(App.audioWizard)App.audioWizard.advancedOpen=this.open">
          <summary>Advanced narration options</summary>
          <div class="audio-advanced-body"><div class="adv-grid">
            <div><label class="field-label" for="a_gap_chapter">Chapter pause</label><select class="inp" id="a_gap_chapter">
              <option value="0" ${w.chapterGap === 0 ? "selected" : ""}>None</option>
              <option value="600" ${w.chapterGap === 600 ? "selected" : ""}>Short (600ms)</option>
              <option value="1200" ${w.chapterGap === 1200 ? "selected" : ""}>Medium (1200ms)</option>
              <option value="2000" ${w.chapterGap === 2000 ? "selected" : ""}>Long (2000ms)</option>
            </select></div>
            <label class="audio-check"><input id="a_single" type="checkbox" ${w.single ? "checked" : ""}> Flat audio file for on-the-go</label>
            <label class="audio-check"><input id="a_loudnorm" type="checkbox" ${w.loudnorm ? "checked" : ""}> Normalize loudness</label>
            ${w.provider === "elevenlabs" ? `<div><label class="field-label" for="a_seed">Seed</label><input class="inp" id="a_seed" type="number" min="0" max="4294967295" step="1" value="${esc(w.seed)}" placeholder="unset"></div>
            <div><label class="field-label" for="a_language">Language</label><input class="inp" id="a_language" value="${esc(w.language)}" placeholder="auto (from EPUB)"></div>` : ""}
            <div><label class="field-label" for="a_chapters">Chapters subset</label><input class="inp" id="a_chapters" value="${esc(w.chapters)}" placeholder="all (e.g. 1-3,7)"></div>
            ${p.supports_text_normalization ? `<div><label class="field-label" for="a_text_normalization">Text normalization</label><select class="inp" id="a_text_normalization">
              ${["auto","on","off"].map(v => `<option value="${v}" ${w.textNormalization === v ? "selected" : ""}>${v}</option>`).join("")}
            </select></div>` : ""}
            <div><label class="field-label" for="a_timeout">Request timeout (s)</label><input class="inp" id="a_timeout" type="number" min="1" max="86400" step="1" value="${esc(w.timeoutSeconds)}" placeholder="120"></div>
          </div></div>
        </details>
      </div>

      <div class="audio-card audio-sticky">
        <div class="field-label">Output packaging</div>
        <div style="display:flex;flex-direction:column;gap:10px;margin-bottom:16px">
          <label class="audio-check"><input id="a_stitch" type="checkbox" ${w.stitch ? "checked" : ""}> Stitch each chapter</label>
          <label class="audio-check"><input id="a_m4b" type="checkbox" ${w.m4b ? "checked" : ""} ${App.options.ffmpeg_available ? "" : "disabled"}> Create chaptered M4B${App.options.ffmpeg_available ? "" : " (ffmpeg unavailable)"}</label>
        </div>
        <div class="audio-estimate" id="audio-estimate" ${estimateLine ? "" : "hidden"}>${estimateLine}</div>
        <div class="launchstatus" id="audio-status" style="margin-bottom:12px">${esc(w.status || "")}</div>
        <button type="button" class="btn btn-primary btn-lg" style="width:100%" id="audio-launch" onclick="bfLaunchAudiobook()">Start audiobook</button>
      </div>
    </div>
  </div>`;
  if (w.provider === "elevenlabs" && App.providerKeys["audio:elevenlabs"] === true) loadElevenLabsVoices();
  if (audioHasSource(w) && !w.estimate) bfAudioEstimateDebounced();
}

async function bfLaunchAudiobook() {
  syncAudioInputs(); const w = App.audioWizard, p = audioProviderOption(w.provider);
  if (!audioHasSource(w)) return audioToast("Choose an EPUB file first.");
  if (!w.model && !p.supports_auto_model) return audioToast("Model is required.");
  if (p.requires_voice && !w.voice) return audioToast("ElevenLabs voice ID is required.");
  if (w.launching) return; w.launching = true;
  const button = $("#audio-launch"); if (button) { button.disabled = true; button.textContent = "Starting…"; }
  audioToast("Uploading and planning…");
  const fd = new FormData(); appendAudioSource(fd, w); fd.append("provider", w.provider);
  if (w.model) fd.append("model", w.model); fd.append("voice", w.voice); fd.append("format", w.format);
  fd.append("speed", String(w.speed)); fd.append("max_chars", String(w.maxChars)); fd.append("concurrency", String(w.concurrency));
  if (w.instructions) fd.append("instructions", w.instructions); if (w.baseUrl) fd.append("base_url", w.baseUrl);
  if (w.apiKey) fd.append("api_key", w.apiKey); if (w.stitch) fd.append("stitch", "true"); if (w.m4b) fd.append("m4b", "true");
  fd.append("gap_chapter_ms", String(w.chapterGap)); fd.append("gap_title_ms", String(Math.min(800, w.chapterGap)));
  if (w.single) fd.append("single", "true"); if (w.loudnorm) fd.append("loudnorm", "true");
  if (w.chapters) fd.append("chapters", w.chapters);
  if (p.supports_text_normalization && w.textNormalization && w.textNormalization !== "auto") fd.append("text_normalization", w.textNormalization);
  if (/^\d+$/.test(w.timeoutSeconds || "")) fd.append("timeout_seconds", w.timeoutSeconds);
  if (w.provider === "elevenlabs" && w.seed) fd.append("seed", w.seed);
  if (w.provider === "elevenlabs" && w.language) fd.append("language", w.language);
  try {
    const response = await bfFetch("/api/audiobook", { method:"POST", body:fd });
    const result = await response.json();
    if (!response.ok) { w.launching = false; if (button) { button.disabled = false; button.textContent = "Start audiobook"; } return audioToast(result.error || "launch failed"); }
    await loadProviderStatus(); App.audioSelected = result.id; localStorage.setItem("bf-audiobook-id", result.id); renderAudiobook($("#stage"));
  } catch (error) { w.launching = false; if (button) { button.disabled = false; button.textContent = "Start audiobook"; } audioToast("launch failed"); }
}

async function renderAudiobookProgress(stage, id) {
  stage.innerHTML = `<div class="wrap">
    <div class="pagehead">
      <div><h1>Audiobook progress</h1><p>Every synthesized chunk is durably checkpointed for resume and stitching.</p></div>
      <button type="button" class="btn btn-primary" onclick="bfStartAudiobook()">+ New audiobook</button>
    </div>
    <div class="audio-card" id="audio-progress"><div class="empty">Loading…</div></div>
  </div>`;
  await pollAudiobook(id);
}
function audiobookChapterProgress(chunks) {
  const chapters = [], byIndex = new Map();
  for (const chunk of chunks) {
    const key = String(chunk.chapter_index == null ? chapters.length : chunk.chapter_index);
    let chapter = byIndex.get(key);
    if (!chapter) {
      chapter = { index:chunk.chapter_index, title:chunk.chapter_title || `Chapter ${chapters.length + 1}`, done:0, total:0 };
      byIndex.set(key, chapter); chapters.push(chapter);
    }
    chapter.total += 1;
    if (chunk.status === "synthesized" || chunk.status === "cached") chapter.done += 1;
  }
  return chapters;
}
async function pollAudiobook(id) {
  if (App.screen !== "audiobook" || App.audioSelected !== id) return;
  let data;
  try { const response = await bfFetch(`/api/audiobooks/${encodeURIComponent(id)}`); data = await response.json(); if (!response.ok) throw new Error(); }
  catch (error) { const panel = $("#audio-progress"); if (panel) panel.innerHTML = `<div class="empty">Could not load this audiobook operation.</div>`; return; }
  const chunks = data.chunks || [], done = data.completed_chunks || 0, total = chunks.length, progress = pct(done, total);
  const processStatus = data.process && data.process.status;
  let status = data.status || processStatus || "starting";
  if (status === "succeeded" && processStatus === "running") status = "stitching";
  const warnings = audioWarnings(data);
  const statusLabel = audioStatusLabel(status, warnings);
  const terminal = audioTerminal(status);
  const warningList = warnings.map(warning => `<div class="audio-warning">${esc(audioWarningMessage(warning))}</div>`).join("");
  const chapters = audiobookChapterProgress(chunks);
  const chapterList = chapters.map(chapter => {
    const complete = chapter.total > 0 && chapter.done === chapter.total;
    return `<div class="audio-chapter ${complete ? "complete" : ""}"><span class="audio-chapter-check">${complete ? "✓" : ""}</span><span class="audio-chapter-title">${esc(chapter.title)}</span><span class="audio-chapter-count">${chapter.done}/${chapter.total}</span></div>`;
  }).join("");
  const autoSelected = data.process && data.process.auto_model === true;
  const failedChunks = chunks.filter(chunk => chunk.status === "failed").length;
  const panel = $("#audio-progress"); if (!panel) return;
  panel.innerHTML = `<div class="facts">
      <div class="fact"><div class="k">Status</div><div class="v"><span class="badge ${esc(badgeClass(statusLabel))}">${esc(fmtStatus(statusLabel))}</span></div></div>
      <div class="fact"><div class="k">Provider</div><div class="v mono">${esc(data.synthesis_id || "planning")}</div></div>
      <div class="fact"><div class="k">Model</div><div class="v mono">${esc(data.resolved_model || "planning")}${autoSelected && data.resolved_model ? " (auto-selected)" : ""}</div></div>
      <div class="fact"><div class="k">Voice</div><div class="v">${esc(data.voice || "—")}</div></div>
      <div class="fact"><div class="k">Chunks</div><div class="v mono">${done}/${total || "?"}</div></div>
    </div>
    <div class="bar-track" style="margin:18px 0"><div class="bar-fill ${status === "succeeded" ? "good" : ""}" style="width:${progress}%"></div></div>
    ${status === "succeeded" && warningList ? `<div class="audio-warnings"><div class="audio-warnings-title">Succeeded with warnings</div>${warningList}</div>` : ""}
    ${chapterList ? `<div class="audio-chapters"><div class="audio-chapters-head">Chapters (${chapters.length})</div><div class="audio-chapter-list scr">${chapterList}</div></div>` : ""}
    <div class="costbox"><div><div class="ck">Output</div><div class="mono" style="margin-top:6px;word-break:break-all;font-size:12.5px">${esc(data.artifact || data.out_dir || "")}</div></div><div class="cm">${progress}% complete<br>${num(chunks.reduce((sum, chunk) => sum + (chunk.chars || 0), 0))} characters planned</div></div>
    ${failedChunks ? `<div class="audio-warnings"><button type="button" class="btn btn-primary btn-sm" onclick="bfAudiobookRetryFailed('${esc(id)}')">Retry ${failedChunks} failed chunk${failedChunks === 1 ? "" : "s"}</button></div>` : ""}
    <div class="facts"><div class="fact"><div class="k">Maintenance</div><div class="v" style="display:flex;align-items:center;gap:10px;flex-wrap:wrap"><span id="prune-info" style="font-size:13px;font-weight:400;color:var(--muted)"></span>
      <button type="button" class="btn btn-ghost btn-sm" id="prune-preview-btn" onclick="bfPrunePreview('${esc(id)}')">Find stale files</button></div></div></div>
    <div style="display:flex;align-items:center;justify-content:flex-end;gap:10px;flex-wrap:wrap;padding-top:16px;border-top:1px solid var(--line);margin-top:16px">
      ${!terminal ? `<button type="button" class="btn btn-ghost" onclick="bfCancelAudiobook('${esc(id)}')">Cancel</button>` : ""}
      ${status === "succeeded" ? `<audio class="audio-player" id="audio-player" controls preload="none"></audio>
      <button type="button" class="btn btn-primary" id="artifact-download">Download ${data.artifact ? "M4B" : "audio ZIP"}</button>` : ""}
    </div>${data.error ? `<div class="empty" style="color:var(--bad)">${esc(data.error)}</div>` : ""}`;
  hydrateArtifact(id, status === "succeeded");
  if (!terminal) setTimeout(() => pollAudiobook(id), 800);
}

const artifactUrls = new Map();
function cachedArtifactUrl(key) { const url = artifactUrls.get(key); return url ? url.url : null; }
async function hydrateArtifact(id, succeeded) {
  const player = $("#audio-player"), download = $("#artifact-download");
  if (!succeeded || (!player && !download)) return;
  const inlineKey = id + "|inline", downloadKey = id + "|download";
  try {
    if (player) {
      let url = cachedArtifactUrl(inlineKey);
      if (!url) {
        const response = await bfFetch(`/api/audiobooks/${encodeURIComponent(id)}/artifact?disposition=inline`);
        if (response.status === 401) { bfSignedOut(); return; }
        if (!response.ok) throw new Error("artifact unavailable");
        url = URL.createObjectURL(await response.blob());
        artifactUrls.set(inlineKey, { url });
      }
      player.src = url;
    }
    if (download) {
      download.onclick = async () => {
        try {
          let entry = artifactUrls.get(downloadKey);
          if (!entry || !entry.name) {
            const response = await bfFetch(`/api/audiobooks/${encodeURIComponent(id)}/artifact`);
            if (response.status === 401) { bfSignedOut(); return; }
            if (!response.ok) throw new Error("artifact unavailable");
            const disposition = response.headers.get("content-disposition") || "";
            const match = disposition.match(/filename="([^"]+)"/);
            entry = { url: URL.createObjectURL(await response.blob()), name: match ? match[1] : "audiobook.zip" };
            artifactUrls.set(downloadKey, entry);
          }
          const anchor = document.createElement("a");
          anchor.href = entry.url;
          anchor.download = entry.name;
          document.body.appendChild(anchor);
          anchor.click();
          anchor.remove();
        } catch (e) {}
      };
    }
  } catch (e) {
    if (player) player.outerHTML = `<div class="keyline">Audio playback is unavailable for this book.</div>`;
  }
}
async function bfCancelAudiobook(id) {
  try {
    const response = await bfFetch(`/api/audiobooks/${encodeURIComponent(id)}/cancel`, { method:"POST" });
    const result = await response.json();
    if (!response.ok) throw new Error(result.error || "cancel failed");
    pollAudiobook(id);
  } catch (error) {
    const panel = $("#audio-progress"); if (panel) panel.insertAdjacentHTML("beforeend", `<div class="empty" style="color:var(--bad)">${esc(error.message || "cancel failed")}</div>`);
  }
}
async function bfAudiobookRetryFailed(id) {
  const panel = $("#audio-progress"), info = $("#prune-info");
  try {
    const response = await bfFetch(`/api/audiobooks/${encodeURIComponent(id)}/retry-failed`, { method:"POST", body:"{}" });
    const result = await response.json();
    if (!response.ok) throw new Error(result.error || "retry request failed");
    if (info) info.textContent = "";
    pollAudiobook(id);
  } catch (error) {
    if (panel) panel.insertAdjacentHTML("beforeend", `<div class="empty" style="color:var(--bad)">${esc(error.message || "retry request failed")}</div>`);
  }
}
async function bfPrunePreview(id) {
  const info = $("#prune-info"), button = $("#prune-preview-btn");
  if (info) info.textContent = "scanning…";
  try {
    const response = await bfFetch(`/api/audiobooks/${encodeURIComponent(id)}/prune-preview`);
    const result = await response.json();
    if (!response.ok) throw new Error(result.error || "preview failed");
    if (button) button.remove();
    const summary = result.restricted ? `${num(result.stale_files)} crash-debris file(s)` : `${num(result.stale_files)} stale file(s)`;
    if (!result.stale_files) { if (info) info.textContent = "nothing to prune"; return; }
    const megabytes = Math.max(0.1, Math.round(result.stale_bytes / 1024 / 1024 * 10) / 10);
    if (info) info.innerHTML = `${esc(summary)} (~${megabytes} MB). `;
    const confirm = document.createElement("button");
    confirm.type = "button";
    confirm.className = "btn btn-ghost btn-sm";
    confirm.textContent = `Delete ${num(result.stale_files)} file(s)`;
    confirm.onclick = () => bfPruneConfirm(id);
    if (info) info.appendChild(confirm);
  } catch (error) {
    if (info) info.textContent = error.message || "preview failed";
  }
}
async function bfPruneConfirm(id) {
  const info = $("#prune-info");
  try {
    const response = await bfFetch(`/api/audiobooks/${encodeURIComponent(id)}/prune`, { method:"POST" });
    const result = await response.json();
    if (!response.ok) throw new Error(result.error || "prune failed");
    if (info) info.textContent = `removed ${num(result.removed)} file(s)`;
  } catch (error) {
    if (info) info.textContent = error.message || "prune failed";
  }
}

/* ---------------- Progress ---------------- */
async function renderProgress(stage) {
  const id = App.selected;
  if (!id) {
    stage.innerHTML = `<div class="wrap"><div class="empty-card"><h2>No active book selected</h2><p>Choose a translation from your library to inspect live progress, telemetry, and runtime settings.</p><div class="empty-actions"><button type="button" class="btn btn-primary" onclick="bfGo('library')">Open Library</button><button type="button" class="btn btn-ghost" onclick="bfStartNew()">+ New translation</button></div></div></div>`;
    return;
  }
  stage.innerHTML = `<div class="wrap"><div class="empty">Loading job…</div></div>`;
  let d, runtime = null;
  try {
    const [jobResponse, runtimeResponse] = await Promise.all([
      bfFetch("/api/jobs/" + encodeURIComponent(id)),
      bfFetch("/api/jobs/" + encodeURIComponent(id) + "/reconfigure"),
    ]);
    if (!jobResponse.ok) throw new Error();
    d = await jobResponse.json();
    if (runtimeResponse.ok) runtime = await runtimeResponse.json();
  } catch (e) { stage.innerHTML = `<div class="wrap"><div class="empty">Could not load this job.</div></div>`; return; }

  App.selectedJob = Object.assign({ id }, d, d.summary || {});
  App.runtimeSettings = runtime;
  App.runtimeJob = id;
  renderNav();
  renderBookBar();

  const title = d.book_title || (d.input_path ? titleFromPath(d.input_path) : d.id);
  const st = badgeClass(d.status);
  const isRunning = st === "running" || st === "translating";
  const isPaused = st === "paused";
  const hasUnresolved = Boolean((d.summary && (d.summary.needs_review || d.summary.failed || d.summary.retry_pending)) || st === "needsreview" || st === "failed");
  const canResume = isPaused || st === "stopped" || st === "failed" || st === "needsreview" || (runtime && runtime.resumable_work);
  const dlLink = d.output_exists && d.download_url && d.status !== "running"
    ? `<a class="btn btn-primary" id="download-epub-btn" href="${esc(d.download_url)}" download="${esc(d.download_filename || "book.epub")}">${d.output_is_draft ? "Download draft EPUB" : "Download EPUB"}</a>`
    : "";
  const exportName = baseFilename(d.output_path);
  const exportLine = d.output_path ? `<span id="prog-output-path" title="${esc(d.output_path)}">Output: ${esc(exportName || d.output_path)}</span>` : "";

  stage.innerHTML = `<div class="wrap">
    <div class="prog-hero">
      <div class="prog-cover ${coverTone(title)}">${esc(title.charAt(0).toUpperCase())}</div>
      <div class="h">
        <div class="t">${esc(title)}</div>
        <div class="m">
          <span>${esc(d.provider)} / ${esc(d.model)}</span>
          <span>${esc(d.source_lang || "auto")} → ${esc(d.target_lang)}</span>
          <span title="${esc(d.id)}">ID: ${esc(shorten(d.id, 18))}</span>
          ${exportLine}
        </div>
      </div>
      <div class="prog-hero-actions">
        <span id="prog-download-slot">${dlLink}</span>
        <span class="badge ${st}" id="progpill">${esc(fmtStatus(d.status))}</span>
      </div>
    </div>

    <div class="prog-card">
      <div class="prog-top">
        <div class="prog-pct"><span id="pctv">0</span><small>%</small></div>
        <div class="prog-eta" id="etav"></div>
      </div>
      <div class="prog-bar" id="progbar"><i id="barfill" style="width:0%"></i></div>
      <div class="prog-actions">
        <span class="live"><span class="dot" id="livedot"></span><span id="livetxt">connecting…</span></span>
        <span class="grow" style="flex:1"></span>
        <button type="button" class="btn btn-ghost btn-sm" id="pausebtn" ${isRunning ? "" : "disabled"} onclick="bfJobControl('${esc(d.id)}','pause')">Pause</button>
        <button type="button" class="btn btn-ghost btn-sm" id="resumebtn" ${canResume && !isRunning ? "" : "disabled"} onclick="bfJobControl('${esc(d.id)}','resume')">Resume</button>
        <button type="button" class="btn btn-ghost btn-sm" id="stopbtn" ${(isRunning || isPaused) ? "" : "disabled"} onclick="bfJobControl('${esc(d.id)}','stop')">Stop</button>
        <button type="button" class="btn ${hasUnresolved ? "btn-primary" : "btn-ghost"} btn-sm" onclick="bfGo('review',{selected:'${esc(d.id)}'})">Open review →</button>
        <button type="button" class="btn btn-ghost btn-sm" id="prog-editorial-btn" ${(isRunning || isPaused) ? "hidden" : ""} onclick="bfOpenEditorialReview('${esc(d.id)}')">✦ Editorial review</button>
        <button type="button" class="btn btn-ghost btn-sm" id="retrybtn" ${hasUnresolved ? "" : "disabled"} onclick="bfRetry('${esc(d.id)}')">Retry failed / needs-review</button>
      </div>
      <div class="prog-toast" id="toast"></div>
    </div>

    <div class="stat-grid" id="stats"></div>
    <div id="runtime-panel"></div>

    <div class="log-split">
      <div class="log-card">
        <div class="log-card-head"><p class="sectlabel">Live activity</p><span class="badge" id="events-count">0</span></div>
        <div class="logbox scr" id="events"><div class="logline">waiting…</div></div>
      </div>
      <div class="log-card">
        <div class="log-card-head"><p class="sectlabel">Issues</p><span class="badge" id="issues-count">0</span></div>
        <div class="logbox scr" id="issues"><div class="logline">none</div></div>
      </div>
    </div>
  </div>`;
  drawRuntimeSettings(runtime);
  updateState(d.state || {}, d);
  openStream(id);
}

function runtimeOption(value, current, label) { return `<option value="${esc(value)}" ${value === current ? "selected" : ""}>${esc(label || value)}</option>`; }
function drawRuntimeSettings(view) {
  const panel = $("#runtime-panel"); if (!panel) return;
  if (!view) {
    panel.innerHTML = `<div class="prog-card" style="padding:16px 20px"><div class="runtime-head" style="margin-bottom:0"><div><div class="title">Runtime settings</div><div class="meta">No resumable run snapshot is available for this job.</div></div></div></div>`;
    return;
  }
  const e = view.effective || {}, ident = view.identity || {}, lease = view.lease || {};
  const disabled = view.editable ? "" : "disabled";
  const boundaries = (view.next_boundary || []).map(v => v.replace(/_/g, " ")).join(", ") || "none pending";
  const stateLabel = !view.editable && !view.resumable_work
    ? "Read-only"
    : (view.application_state === "live" ? "Live" : view.application_state === "next_boundary" ? "Next boundary" : "Resume required");
  const stateClass = !view.editable && !view.resumable_work ? "" : (lease.state === "fresh" ? "live" : "warn");
  const leaseNote = !view.editable && !view.resumable_work
    ? `completed snapshot · revision r${view.revision || 0}`
    : (lease.state === "fresh" ? `worker ${lease.pid || "?"} · applied r${view.applied_revision || 0} · boundary: ${boundaries}` : `${lease.state || "inactive"} worker · changes apply on resume`);

  const formInner = `
    <div class="runtime-grid">
      <label class="runtime-field">Batch output tokens<input class="inp" id="rt-output" type="number" min="1" value="${e.batch_max_output_tokens == null ? "" : esc(e.batch_max_output_tokens)}" placeholder="provider default" ${disabled}></label>
      <label class="runtime-field">Batch max items<input class="inp" id="rt-items" type="number" min="1" value="${esc(e.batch_max_items)}" ${disabled}></label>
      <label class="runtime-field">Batch target tokens<input class="inp" id="rt-target" type="number" min="1" value="${esc(e.batch_target_tokens)}" ${disabled}></label>
      <label class="runtime-field">Concurrency<input class="inp" id="rt-concurrency" type="number" min="1" value="${esc(e.concurrency)}" ${disabled}></label>
      <label class="runtime-field">Provider attempts<input class="inp" id="rt-attempts" type="number" min="1" value="${esc(e.provider_max_attempts)}" ${disabled}></label>
      <label class="runtime-field">QA<select class="inp" id="rt-qa" ${disabled}>${runtimeOption("off", e.qa, "Off")}${runtimeOption("suspicious", e.qa, "Suspicious")}${runtimeOption("all", e.qa, "All")}</select></label>
      <label class="runtime-field">Double-check<select class="inp" id="rt-double" ${disabled}>${runtimeOption("Off", e.double_check, "Off")}${runtimeOption("Formatting", e.double_check, "Formatting")}${runtimeOption("Semantic", e.double_check, "Semantic")}${runtimeOption("Full", e.double_check, "Full")}</select></label>
      <label class="runtime-field"><span>Validation</span><span class="runtime-check"><input id="rt-validate" type="checkbox" ${e.validate_output ? "checked" : ""} ${disabled}> Validate output</span></label>
      <label class="runtime-field"><span>Adaptive concurrency</span><span class="runtime-check"><input id="rt-adaptive-concurrency" type="checkbox" ${e.adaptive_concurrency ? "checked" : ""} ${disabled}> Enabled</span></label>
      <label class="runtime-field"><span>Adaptive batch sizing</span><span class="runtime-check"><input id="rt-adaptive-batch" type="checkbox" ${e.adaptive_batch_sizing ? "checked" : ""} ${disabled}> Enabled</span></label>
    </div>
    <div class="runtime-identity">Immutable identity: ${esc(ident.provider || "-")} / ${esc(ident.model || "-")} · ${esc(ident.source_language || "auto")} → ${esc(ident.target_language || "-")} · ${esc(ident.profile || "-")} · prompt ${esc(ident.prompt_version || "-")}${ident.reasoning ? ` · reasoning ${esc(ident.reasoning)}` : ""}</div>
    <div class="runtime-foot">
      <button type="button" class="btn btn-primary btn-sm" id="runtime-save" onclick="bfSaveRuntimeSettings()" ${disabled}>Save runtime settings</button>
      <span class="runtime-feedback" id="runtime-feedback">${view.editable ? "Changes apply at the next request, batch, or stage boundary." : (view.resumable_work ? "Pause or resume the job to adjust runtime settings." : "Job finished — runtime snapshot is read-only.")}</span>
    </div>`;

  panel.innerHTML = `<details class="runtime-details" ${view.editable ? "open" : ""}>
    <summary>
      <div class="runtime-head" style="margin-bottom:0;flex:1">
        <div><div class="title">Runtime settings</div><div class="meta">${esc(leaseNote)}</div></div>
        <span class="runtime-state ${stateClass}">${esc(stateLabel)}</span>
      </div>
    </summary>
    <div class="runtime-details-body">${formInner}</div>
  </details>`;
}

function runtimePositiveInt(id, label, optional) {
  const el = $(id), raw = el ? el.value.trim() : "";
  if (optional && raw === "") return null;
  const value = Number(raw);
  if (!Number.isInteger(value) || value < 1) throw new Error(`${label} must be a positive integer`);
  return value;
}
async function bfSaveRuntimeSettings() {
  const view = App.runtimeSettings, feedback = $("#runtime-feedback"), button = $("#runtime-save");
  if (!view || !view.editable) return;
  let values;
  try {
    values = {
      batch_max_output_tokens: runtimePositiveInt("#rt-output", "batch output tokens", true),
      batch_max_items: runtimePositiveInt("#rt-items", "batch max items", false),
      batch_target_tokens: runtimePositiveInt("#rt-target", "batch target tokens", false),
      concurrency: runtimePositiveInt("#rt-concurrency", "concurrency", false),
      provider_max_attempts: runtimePositiveInt("#rt-attempts", "provider attempts", false),
      qa: $("#rt-qa").value,
      double_check: $("#rt-double").value,
      validate_output: $("#rt-validate").checked,
      adaptive_concurrency: $("#rt-adaptive-concurrency").checked,
      adaptive_batch_sizing: $("#rt-adaptive-batch").checked,
    };
  } catch (e) { if (feedback) { feedback.textContent = e.message; feedback.classList.add("bad"); } return; }
  const payload = {}, previous = view.effective || {};
  Object.keys(values).forEach(key => { if (values[key] !== previous[key] && !(key === "batch_max_output_tokens" && values[key] === null)) payload[key] = values[key]; });
  if (!Object.keys(payload).length) { if (feedback) { feedback.textContent = "No runtime settings changed."; feedback.classList.remove("bad"); } return; }
  if (button) button.disabled = true;
  if (feedback) { feedback.textContent = "Saving…"; feedback.classList.remove("bad"); }
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(App.selected)}/reconfigure`, { method:"POST", headers:{"Content-Type":"application/json"}, body:JSON.stringify(payload) });
    const body = await r.json(); if (!r.ok) throw new Error(body.error || "runtime update failed");
    App.runtimeSettings = body; drawRuntimeSettings(body);
    const next = (body.next_boundary || []).map(v => v.replace(/_/g, " ")).join(", ");
    const out = $("#runtime-feedback"); if (out) out.textContent = `Saved revision r${body.revision} — ${body.live ? (next || "live") : "Resume required"}`;
  } catch (e) { if (feedback) { feedback.textContent = e.message || "runtime update failed"; feedback.classList.add("bad"); } }
  finally { const current = $("#runtime-save"); if (current) current.disabled = false; }
}
async function refreshRuntimeSettings() {
  const id = App.selected;
  if (!id || App.runtimeRefreshPending || App.screen !== "progress") return;
  App.runtimeRefreshPending = true;
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(id)}/reconfigure`);
    if (r.ok && App.screen === "progress" && App.selected === id) { App.runtimeSettings = await r.json(); App.runtimeJob = id; drawRuntimeSettings(App.runtimeSettings); }
  } catch (_) {} finally { App.runtimeRefreshPending = false; }
}
function setLive(on, txt) { const dt = $("#livedot"), tx = $("#livetxt"); if (dt) dt.classList.toggle("on", on); if (tx) tx.textContent = txt; }

function syncProgressControls(status, summary, runtime) {
  const st = badgeClass(status);
  const isRunning = st === "running" || st === "translating";
  const isPaused = st === "paused";
  const hasUnresolved = Boolean(
    (summary && (summary.needs_review || summary.failed || summary.retry_pending)) ||
    st === "needsreview" || st === "failed"
  );
  const canResume = isPaused || st === "stopped" || st === "failed" || st === "needsreview" || Boolean(runtime && runtime.resumable_work);
  const pauseBtn = $("#pausebtn"), resumeBtn = $("#resumebtn"), stopBtn = $("#stopbtn"), retryBtn = $("#retrybtn"), edBtn = $("#prog-editorial-btn");
  if (pauseBtn) pauseBtn.disabled = !isRunning;
  if (stopBtn) stopBtn.disabled = !(isRunning || isPaused);
  if (resumeBtn) resumeBtn.disabled = isRunning || !canResume;
  if (retryBtn) retryBtn.disabled = !hasUnresolved;
  if (edBtn) edBtn.hidden = isRunning || isPaused;
}

function updateState(s, detailHint) {
  const meta = detailHint || App.selectedJob || {};
  const summary = (meta && meta.summary && s.finished) ? meta.summary : null;
  const total = summary ? summary.total_segments : (s.total_segments || 0);
  const done = summary ? summary.done : (s.done_segments || 0);
  const succeeded = summary ? summary.succeeded : (s.succeeded || 0);
  const cached = summary ? summary.cached : (s.cached || 0);
  const needsReview = summary ? summary.needs_review : (s.needs_review || 0);
  const failed = summary ? summary.failed : (s.failed || 0);
  const p = pct(done, total);

  if (s.paused) {
    setProgressStatus("paused");
    syncProgressControls("paused", summary || { needs_review: needsReview, failed }, App.runtimeSettings);
  } else if (s.finished) {
    const resolvedStatus = (meta && meta.status && meta.status !== "running")
      ? meta.status
      : (failed > 0 ? "failed" : needsReview > 0 ? "needs_review" : "done");
    setProgressStatus(resolvedStatus);
    syncProgressControls(resolvedStatus, summary || { needs_review: needsReview, failed }, App.runtimeSettings);
  }

  const fill = $("#barfill"); if (fill) fill.style.width = p + "%";
  const pv = $("#pctv"); if (pv) pv.textContent = p;
  const bar = $("#progbar");
  if (bar) {
    const isBad = !!s.finished && failed > 0;
    const isWarn = !!s.finished && !isBad && (needsReview > 0 || badgeClass(meta.status) === "needsreview");
    const isGood = !!s.finished && !isBad && !isWarn;
    bar.classList.toggle("done", isGood);
    bar.classList.toggle("warn", isWarn);
    bar.classList.toggle("bad", isBad);
  }
  const etav = $("#etav");
  if (etav) {
    const finishText = failed > 0 ? `${failed} failed` : needsReview > 0 ? `Finished · ${needsReview} needs review` : "Finished";
    etav.innerHTML = `${done} / ${total} segments<br>${s.finished ? esc(finishText) : "about " + fmtDur(etaSecs(s)) + " remaining"}`;
  }
  const stats = [
    ["done", num(done), ""], ["succeeded", num(succeeded), "good"], ["cached", num(cached), ""],
    ["needs review", num(needsReview), needsReview ? "warn" : ""],
    ["failed", num(failed), failed ? "bad" : ""],
    ["active", `${s.active_requests || 0}/${s.target_concurrency || 0}`, ""],
    ["seg/min", segPerMin(s).toFixed(1), ""], ["elapsed", fmtDur(elapsedSecs(s)), ""],
    ["tokens in", num(s.input_tokens), ""], ["tokens out", num(s.output_tokens), ""],
  ];
  const box = $("#stats"); if (box) box.innerHTML = stats.map(([k, v, c]) => `<div class="stat"><div class="k">${esc(k)}</div><div class="v ${c}">${esc(v)}</div></div>`).join("");
  const issues = s.recent_issues || [];
  const ibox = $("#issues");
  if (ibox) {
    ibox.innerHTML = issues.length ? issues.slice().reverse().map(i => `<div class="logline ${i.level === "Error" ? "bad" : "warn"}">${i.level === "Error" ? "✗" : "⚠"} ${esc(i.kind)}: ${esc(shorten(i.message, 140))}</div>`).join("") : `<div class="logline">No issues recorded.</div>`;
  }
  const icnt = $("#issues-count"); if (icnt) icnt.textContent = String(issues.length);
  const evs = s.recent_events || [];
  const ebox = $("#events");
  if (ebox) {
    ebox.innerHTML = evs.length ? evs.slice().reverse().map(fmtEvent).join("") : `<div class="logline">waiting…</div>`;
  }
  const ecnt = $("#events-count"); if (ecnt) ecnt.textContent = String(evs.length);
  const runtimeRevision = Number(s.runtime_config_revision || 0);
  if (runtimeRevision && (!App.runtimeSettings || runtimeRevision > Number(App.runtimeSettings.applied_revision || 0))) refreshRuntimeSettings();
  if (s.runtime_config_rejection) {
    const feedback = $("#runtime-feedback");
    if (feedback) { feedback.textContent = `Rejected: ${s.runtime_config_rejection}`; feedback.classList.add("bad"); }
  }
}

function fmtEvent(ev) {
  const key = Object.keys(ev)[0]; const v = ev[key] || {}; let cls = "", body = key.replace(/([a-z])([A-Z])/g, "$1 $2").toLowerCase();
  switch (key) {
    case "SegmentFinished": body = `segment ${shorten(v.segment_id, 18)} → ${v.status}`; if (v.status === "failed") cls = "bad"; else if (v.status === "needs_review") cls = "warn"; else cls = "good"; break;
    case "SegmentStarted": body = `segment ${shorten(v.segment_id, 18)} started`; break;
    case "RequestStarted": { const audit = [v.runtime_config_revision == null ? null : `r${v.runtime_config_revision}`, v.provider_max_attempts == null ? null : `${v.provider_max_attempts} attempts`].filter(Boolean).join(" · "); body = `request started (${v.active_requests}/${v.target_concurrency})${audit ? " · " + audit : ""}`; break; }
    case "RequestFinished": body = `request ${v.status} · ${v.latency_ms}ms`; if (v.status !== "ok" && v.status !== "succeeded") cls = "warn"; break;
    case "StageStarted": body = `stage started: ${v.stage}`; break;
    case "StageFinished": body = `stage complete: ${v.stage}`; cls = "good"; break;
    case "SegmentationFinished": body = `segmented into ${v.segment_count} segments`; break;
    case "CacheScanFinished": body = `cache scan: ${v.hits} hits / ${v.misses} misses`; break;
    case "ProgressRestored": body = `restored progress: ${v.succeeded} ok, ${v.cached} cached, ${v.needs_review} review, ${v.failed} failed`; break;
    case "JobPaused": body = `job paused`; cls = "warn"; break;
    case "JobResumed": body = `job resumed`; cls = "good"; break;
    case "CheckpointQueued": body = `checkpoint queued${v.segment_id ? " (" + shorten(v.segment_id, 18) + ")" : ""}`; break;
    case "CheckpointFlushed": body = `checkpoint flushed (${v.flushed_count ?? 1})`; break;
    case "ArtifactWritten": body = `artifact written${v.kind ? ": " + v.kind : ""}`; cls = "good"; break;
    case "BatchRepairStarted": body = `repair pass started${v.segment_id ? " (" + shorten(v.segment_id, 18) + ")" : ""}`; break;
    case "BatchRepairFinished": body = `repair pass complete${v.segment_id ? " (" + shorten(v.segment_id, 18) + ")" : ""}`; break;
    case "ConcurrencyChanged": body = `concurrency ${v.previous} → ${v.current} (${v.reason})`; break;
    case "RuntimeConfigChanged": body = `runtime r${v.revision}: ${(v.changed_fields || []).join(", ") || "updated"} -> ${(v.application || []).join(", ") || "next boundary"}`; cls = "good"; break;
    case "RuntimeConfigRejected": body = `runtime config rejected${v.revision == null ? "" : " r" + v.revision}: ${shorten(v.message || "invalid settings", 90)}`; cls = "bad"; break;
    case "Warning": body = `⚠ ${v.kind}: ${shorten(v.message, 110)}`; cls = "warn"; break;
    case "Error": body = `✗ ${v.kind}: ${shorten(v.message, 110)}`; cls = "bad"; break;
    case "TranslationFinished": body = `finished: ${v.succeeded} ok, ${v.cached} cached, ${v.needs_review} review, ${v.failed} failed`; cls = (v.failed || v.needs_review) ? "warn" : "good"; break;
  }
  return `<div class="logline ${cls}">${esc(body)}</div>`;
}

function openStream(id) {
  closeStream();
  const controller = new AbortController();
  App.es = controller;
  const streamState = { id };
  setLive(true, "live");
  consumeEventStream(streamState, controller);
}
async function consumeEventStream(state, controller) {
  try {
    const response = await bfFetch("/api/jobs/" + encodeURIComponent(state.id) + "/events", { signal: controller.signal });
    if (response.status === 401) { bfSignedOut(); setLive(false, "signed out"); return; }
    if (!response.ok || !response.body) throw new Error("stream unavailable");
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      let boundary;
      while ((boundary = buffer.indexOf("\n\n")) >= 0) {
        const frame = buffer.slice(0, boundary);
        buffer = buffer.slice(boundary + 2);
        handleSseFrame(state, frame);
      }
    }
    scheduleEventStreamRetry(state);
  } catch (e) {
    if (!controller.signal.aborted) scheduleEventStreamRetry(state);
  }
}
function scheduleEventStreamRetry(state) {
  if (App.es !== null && !(App.es instanceof AbortController)) return;
  if (App.screen !== "progress" || App.selected !== state.id) return;
  setLive(false, "reconnecting…");
  setTimeout(() => {
    if (App.screen === "progress" && App.selected === state.id && !state.finished) openStream(state.id);
  }, 1500);
}
function handleSseFrame(state, frame) {
  let event = "message";
  const data = [];
  for (const line of frame.split("\n")) {
    if (line.startsWith(":")) continue;
    if (line.startsWith("event:")) event = line.slice(6).trim();
    else if (line.startsWith("data:")) data.push(line.slice(5).replace(/^ /, ""));
  }
  const payload = data.join("\n");
  if (event === "state" && App.selected === state.id && App.screen === "progress") {
    state.live = true;
    try { updateState(JSON.parse(payload)); } catch (_) {}
  } else if (event === "done") {
    state.live = false;
    state.finished = true;
    setLive(false, "finished");
    if (App.es instanceof AbortController) App.es.abort();
    App.es = null;
    refreshProgressHero(state.id, 0);
    refreshRuntimeSettings();
  }
}
async function refreshProgressHero(id, attempt) {
  if (App.screen !== "progress" || App.selected !== id) return;
  try {
    const r = await bfFetch("/api/jobs/" + encodeURIComponent(id));
    if (!r.ok || App.screen !== "progress" || App.selected !== id) return;
    const d = await r.json();
    App.selectedJob = Object.assign({ id }, d, d.summary || {});
    renderBookBar();
    if (d.status) setProgressStatus(d.status);
    if (d.state) updateState(d.state, d);
    const slot = $("#prog-download-slot");
    if (slot && d.output_exists && d.download_url && d.status !== "running") {
      slot.innerHTML = `<a class="btn btn-primary" id="download-epub-btn" href="${esc(d.download_url)}" download="${esc(d.download_filename || "book.epub")}">${d.output_is_draft ? "Download draft EPUB" : "Download EPUB"}</a>`;
    }
    syncProgressControls(d.status, d.summary, App.runtimeSettings);
    if ((d.status === "running" || !d.output_exists) && attempt < 20) {
      setTimeout(() => refreshProgressHero(id, attempt + 1), 300);
    }
  } catch (_) {}
}
function closeStream() {
  if (App.es) {
    if (App.es instanceof AbortController) App.es.abort();
    App.es = null;
  }
}
async function bfRetry(id) {
  const btn = $("#retrybtn"), toast = $("#toast");
  if (btn) btn.disabled = true; if (toast) toast.textContent = "queuing retries…";
  try {
    const r = await bfFetch("/api/jobs/" + encodeURIComponent(id) + "/retry", { method: "POST" });
    const j = await r.json();
    if (!r.ok) {
      if (toast) toast.textContent = j.error || "retry failed";
    } else {
      const retried = Number(j.retried || 0);
      const queued = j.retry_pending != null ? Number(j.retry_pending) : retried;
      const unresolved = j.unresolved != null ? Number(j.unresolved) : queued;
      if (toast) {
        if (retried > 0 || queued > 0) {
          toast.innerHTML = `Queued ${retried} segment${retried === 1 ? "" : "s"} for retry (${unresolved} unresolved · ${queued} queued). <button class="btn btn-primary btn-sm" id="retry-resume-now" type="button" onclick="bfJobControl('${esc(id)}','resume')">Resume now</button>`;
        } else {
          toast.textContent = unresolved > 0
            ? `No new segments queued (${unresolved} unresolved).`
            : "No failed or needs-review segments to retry.";
        }
      }
    }
  } catch (e) { if (toast) toast.textContent = "retry failed"; }
  if (btn) btn.disabled = false;
}
function setProgressStatus(status) {
  const pill = $("#progpill");
  if (!pill) return;
  pill.textContent = fmtStatus(status);
  pill.className = "badge " + badgeClass(status);
}
function showResumeKeyEntry(id, details, toast) {
  if (!toast) return;
  const provider = details.provider || "this provider";
  const env = details.api_key_env ? ` (${details.api_key_env})` : "";
  toast.innerHTML = `API key for ${esc(provider)}${esc(env)} is unavailable. <input class="inp" id="resume-key" type="password" autocomplete="off" placeholder="Paste API key" style="display:inline-block;width:min(280px,55vw)"><button class="btn btn-primary btn-sm" id="resume-key-submit" type="button">Supply key &amp; resume</button>`;
  const input = $("#resume-key"), submit = $("#resume-key-submit");
  if (submit) submit.onclick = () => bfResumeWithKey(id);
  if (input) input.focus();
}
function bfResumeWithKey(id) {
  const input = $("#resume-key"), toast = $("#toast");
  const apiKey = input ? input.value.trim() : "";
  if (!apiKey) { if (toast) toast.textContent = "Paste the provider API key to resume."; return; }
  if (input) input.value = "";
  bfJobControl(id, "resume", apiKey);
}
async function bfJobControl(id, command, apiKey) {
  const toast = $("#toast");
  const buttons = ["#pausebtn","#resumebtn","#stopbtn"].map(sel => $(sel)).filter(Boolean);
  const prevDisabled = buttons.map(b => b.disabled);
  buttons.forEach(b => b.disabled = true);
  if (toast) toast.textContent = command + " requested…";
  let nextStatus = null;
  try {
    const request = { method: "POST" };
    if (command === "resume") {
      request.headers = { "content-type": "application/json" };
      request.body = JSON.stringify(apiKey ? { api_key: apiKey } : {});
    }
    const r = await bfFetch("/api/jobs/" + encodeURIComponent(id) + "/" + command, request);
    const j = await r.json();
    if (r.ok) {
      if (command === "pause") nextStatus = "paused";
      if (command === "resume") {
        nextStatus = "running";
        if (App.validation) delete App.validation[id];
      }
      if (command === "stop") nextStatus = "stopped";
      if (nextStatus) {
        setProgressStatus(nextStatus);
        if (App.selectedJob && App.selectedJob.id === id) {
          App.selectedJob.status = nextStatus;
          renderBookBar();
        }
      }
      let message = `${command} requested`;
      if (command === "resume" && j.mode === "signaled") message = "Resume signaled to the live worker.";
      if (command === "resume" && j.mode === "spawned") message = `Resume worker started${j.pid ? " (PID " + j.pid + ")" : ""}.`;
      if (command === "resume" && j.mode === "launching") message = "A resume worker is already starting.";
      if (toast) toast.textContent = message;
      setTimeout(refreshRuntimeSettings, 350);
      setTimeout(() => refreshProgressHero(id, 0), 350);
    } else if (command === "resume" && j.requires_api_key) {
      showResumeKeyEntry(id, j, toast);
    } else {
      if (toast) toast.textContent = j.error || `${command} failed`;
    }
  } catch (e) {
    if (toast) toast.textContent = `${command} failed`;
  }
  const resolvedStatus = nextStatus || (App.selectedJob && App.selectedJob.id === id ? App.selectedJob.status : null);
  if (resolvedStatus) {
    syncProgressControls(resolvedStatus, App.selectedJob && App.selectedJob.summary, App.runtimeSettings);
  } else {
    buttons.forEach((b, idx) => { b.disabled = prevDisabled[idx]; });
  }
}

/* ---------------- Review Studio ---------------- */
function placeholder(stage, title, note) {
  stage.innerHTML = `<div class="wrap"><div class="pagehead"><div><h1>${esc(title)}</h1><p>${esc(note)}</p></div></div>
    <div class="empty-card"><h2>${App.selected ? "Loading…" : "Select a book first"}</h2><p>${App.selected ? "Fetching book details…" : "Open any translation from your Library to inspect segments, edit translations, or run validation."}</p>${App.selected ? "" : `<div class="empty-actions"><button type="button" class="btn btn-primary" onclick="bfGo('library')">Open Library</button></div>`}</div></div>`;
}
function reviewDraftsFor(jobId) {
  App.reviewDrafts = App.reviewDrafts || {};
  if (!App.reviewDrafts[jobId]) App.reviewDrafts[jobId] = {};
  return App.reviewDrafts[jobId];
}
function reviewBlockValue(R, seg, block) {
  const segDraft = R && R.drafts && seg && R.drafts[seg.segment_id];
  if (segDraft && Object.prototype.hasOwnProperty.call(segDraft, block.block_id)) return segDraft[block.block_id];
  return block.target_text || "";
}
function syncSegmentDraftState(R, seg) {
  if (!R || !R.drafts || !seg) return;
  const segDraft = R.drafts[seg.segment_id];
  if (!segDraft) return;
  const blocks = seg.blocks || [];
  let dirty = false;
  for (const block of blocks) {
    if (Object.prototype.hasOwnProperty.call(segDraft, block.block_id)) {
      if (segDraft[block.block_id] !== (block.target_text || "")) dirty = true;
      else delete segDraft[block.block_id];
    }
  }
  if (!dirty || !Object.keys(segDraft).length) delete R.drafts[seg.segment_id];
}
function segmentHasDraft(R, seg) {
  return !!(R && R.drafts && seg && R.drafts[seg.segment_id] && Object.keys(R.drafts[seg.segment_id]).length);
}
function captureActiveReviewDraft() {
  const R = App.review;
  if (App.screen !== "review" || !R || !R.doc) return;
  const seg = (R.doc.segments || [])[R.idx];
  if (!seg) return;
  const edits = Array.from(document.querySelectorAll(".rev-edit") || []);
  if (!edits.length) return;
  R.drafts[seg.segment_id] = R.drafts[seg.segment_id] || {};
  for (const el of edits) {
    const blockId = el.dataset && el.dataset.blockId;
    if (blockId) R.drafts[seg.segment_id][blockId] = el.value;
  }
  syncSegmentDraftState(R, seg);
}
function dirtyReviewDraftCount() {
  if (App.screen === "review") captureActiveReviewDraft();
  const R = App.review;
  if (!R || !R.drafts) return 0;
  return Object.keys(R.drafts).filter(segId => R.drafts[segId] && Object.keys(R.drafts[segId]).length > 0).length;
}
function extractFormatMarkers(text) { return String(text || "").match(/<\/?[mer]\d+\s*\/?>/g) || []; }
function missingFormatMarkers(sourceText, draftText) {
  const required = extractFormatMarkers(sourceText);
  if (!required.length) return [];
  const presentCounts = {};
  for (const tok of extractFormatMarkers(draftText)) presentCounts[tok] = (presentCounts[tok] || 0) + 1;
  const missing = [];
  for (const tok of required) {
    if (presentCounts[tok] > 0) presentCounts[tok]--;
    else missing.push(tok);
  }
  return missing;
}
function renderMarkerGuardHtml(segmentId, block, currentValue) {
  const required = extractFormatMarkers(block.source_text || "");
  if (!required.length) return "";
  const missing = missingFormatMarkers(block.source_text || "", currentValue);
  if (missing.length) {
    return `<div class="rev-markers missing" id="rev-markers-${esc(block.block_id)}" role="alert">
      <span>Missing formatting markers:</span>
      ${missing.map(tok => `<code class="rev-marker-chip">${esc(tok)}</code>`).join("")}
      <button type="button" class="btn btn-ghost btn-sm" style="margin-left:auto" onclick="bfReviewRestoreMarkers('${esc(segmentId)}','${esc(block.block_id)}')">Restore missing</button>
    </div>`;
  }
  return `<div class="rev-markers" id="rev-markers-${esc(block.block_id)}">
    <span>Protected formatting markers intact:</span>
    ${required.map(tok => `<code class="rev-marker-chip">${esc(tok)}</code>`).join("")}
  </div>`;
}
function bfReviewRestoreMarkers(segmentId, blockId) {
  const R = App.review; if (!R || !R.doc) return;
  const seg = (R.doc.segments || []).find(s => s.segment_id === segmentId);
  const block = seg && (seg.blocks || []).find(b => b.block_id === blockId);
  if (!block) return;
  const current = reviewBlockValue(R, seg, block);
  const missing = missingFormatMarkers(block.source_text || "", current);
  if (!missing.length) return;
  const restored = (current ? current + " " : "") + missing.join(" ");
  bfReviewDraftInput(segmentId, blockId, restored);
  const el = $(`#rev-edit-${blockId}`);
  if (el) el.value = restored;
}
function bfReviewDraftInput(segmentId, blockId, value) {
  const R = App.review; if (!R || !R.doc) return;
  const seg = (R.doc.segments || []).find(s => s.segment_id === segmentId);
  R.drafts = R.drafts || {};
  R.drafts[segmentId] = R.drafts[segmentId] || {};
  R.drafts[segmentId][blockId] = value;
  if (seg) syncSegmentDraftState(R, seg);
  const badge = $("#rev-draft-badge");
  if (badge) {
    const hasDraft = seg ? segmentHasDraft(R, seg) : true;
    badge.textContent = hasDraft ? "unsaved draft" : "";
  }
  if (seg) {
    const block = (seg.blocks || []).find(b => b.block_id === blockId);
    const guard = block && $(`#rev-markers-${blockId}`);
    if (guard && block) {
      const missing = missingFormatMarkers(block.source_text || "", value);
      guard.className = missing.length ? "rev-markers missing" : "rev-markers";
      const required = extractFormatMarkers(block.source_text || "");
      guard.innerHTML = missing.length
        ? `<span>Missing formatting markers:</span>${missing.map(tok => `<code class="rev-marker-chip">${esc(tok)}</code>`).join("")}<button type="button" class="btn btn-ghost btn-sm" style="margin-left:auto" onclick="bfReviewRestoreMarkers('${esc(segmentId)}','${esc(block.block_id)}')">Restore missing</button>`
        : `<span>Protected formatting markers intact:</span>${required.map(tok => `<code class="rev-marker-chip">${esc(tok)}</code>`).join("")}`;
    }
  }
}
function segEditorialFindings(seg) {
  return ((seg && seg.findings) || []).filter(f => String(f.kind || "").startsWith("editorial_"));
}
function segApplicableEditorialRedlines(seg) {
  return segEditorialFindings(seg).filter(f => f.block_id && f.suggested_translation && String(f.suggested_translation).trim());
}
function docEditorialStats(doc) {
  const segs = (doc && doc.segments) || [];
  let totalFindings = 0, segmentsWithFindings = 0, applicableHigh = 0, applicableAll = 0;
  const kindCounts = Object.create(null);
  for (const s of segs) {
    const ef = segEditorialFindings(s);
    if (ef.length) {
      segmentsWithFindings += 1;
      totalFindings += ef.length;
      for (const f of ef) {
        if (f.block_id && f.suggested_translation && String(f.suggested_translation).trim()) {
          applicableAll += 1;
          if (f.severity === "error" || f.severity === "high") applicableHigh += 1;
          const k = String(f.kind || "editorial_style").toLowerCase();
          kindCounts[k] = (kindCounts[k] || 0) + 1;
        }
      }
    }
  }
  const byKind = Object.keys(kindCounts)
    .map(kind => ({ kind, label: fmtFindingKindLabel(kind), count: kindCounts[kind] }))
    .sort((a, b) => (b.count - a.count) || a.kind.localeCompare(b.kind));
  return { totalFindings, segmentsWithFindings, applicableHigh, applicableAll, byKind };
}

function tokenizeDiffText(text) {
  const str = String(text || "");
  if (!str) return [];
  return str.match(/<[^>]+>|[\p{L}\p{N}_’'-]+|\s+|[^\s]/gu) || [str];
}

function computeWordDiff(oldText, newText) {
  const a = tokenizeDiffText(oldText);
  const b = tokenizeDiffText(newText);
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let endA = a.length - 1, endB = b.length - 1;
  while (endA >= start && endB >= start && a[endA] === b[endB]) { endA--; endB--; }

  const ops = [];
  const pushOp = (type, text) => {
    if (!text) return;
    if (ops.length && ops[ops.length - 1].type === type) ops[ops.length - 1].text += text;
    else ops.push({ type, text });
  };
  if (start > 0) pushOp("eq", a.slice(0, start).join(""));

  const midA = a.slice(start, endA + 1);
  const midB = b.slice(start, endB + 1);
  if (midA.length === 0) {
    if (midB.length) pushOp("ins", midB.join(""));
  } else if (midB.length === 0) {
    pushOp("del", midA.join(""));
  } else if (midA.length * midB.length > 250000) {
    pushOp("del", midA.join(""));
    pushOp("ins", midB.join(""));
  } else {
    const m = midA.length, n = midB.length;
    const cols = n + 1;
    const dp = new Int32Array((m + 1) * cols);
    for (let i = m - 1; i >= 0; i--) {
      const row = i * cols, nextRow = (i + 1) * cols;
      for (let j = n - 1; j >= 0; j--) {
        dp[row + j] = midA[i] === midB[j]
          ? dp[nextRow + j + 1] + 1
          : Math.max(dp[nextRow + j], dp[row + j + 1]);
      }
    }
    let i = 0, j = 0;
    while (i < m && j < n) {
      if (midA[i] === midB[j]) {
        pushOp("eq", midA[i]); i++; j++;
      } else if (dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)]) {
        pushOp("del", midA[i]); i++;
      } else {
        pushOp("ins", midB[j]); j++;
      }
    }
    while (i < m) { pushOp("del", midA[i]); i++; }
    while (j < n) { pushOp("ins", midB[j]); j++; }
  }

  if (endA + 1 < a.length) pushOp("eq", a.slice(endA + 1).join(""));
  return ops;
}

function renderWordDiffHtml(oldText, newText) {
  const ops = computeWordDiff(oldText, newText);
  return ops.map(op => {
    if (op.type === "del") return `<del class="diff-del">${esc(op.text)}</del>`;
    if (op.type === "ins") return `<ins class="diff-ins">${esc(op.text)}</ins>`;
    return esc(op.text);
  }).join("");
}
function segTag(seg, flagged, hasDraft) {
  if (hasDraft) return { label:"draft", cls:"warn" };
  if (flagged) return { label:"Flagged", cls:"bad" };
  const ef = segEditorialFindings(seg);
  if (ef.length) {
    const hasHigh = ef.some(f => f.severity === "error" || f.severity === "high");
    return { label: ef.length === 1 ? "redline" : `${ef.length} redlines`, cls: hasHigh ? "bad" : "warn" };
  }
  if (seg.human_corrected) return { label:"corrected", cls:"" };
  if (seg.status === "retry_pending") return { label:"queued", cls:"warn" };
  if (seg.status === "failed") return { label:"failed", cls:"bad" };
  if (seg.status === "needs_review") return { label:"review", cls:"warn" };
  if ((seg.soft_warnings || []).length || (seg.findings || []).length) return { label:"check", cls:"warn" };
  return { label:"ok", cls:"" };
}
function segNeedsCheck(seg) {
  return Boolean((seg.soft_warnings || []).length || (seg.findings || []).length || (seg.status !== "succeeded" && seg.status !== "skipped_cached"));
}
function bfOpenEditorialReview(jobId) {
  App.openEditorialOnReview = true;
  bfGo("review", { selected: jobId });
}

function reviewDocCounts(doc) {
  const segs = (doc && doc.segments) || [];
  let succeeded = 0, cached = 0, needs_review = 0, failed = 0, retry_pending = 0;
  for (const s of segs) {
    if (s.status === "succeeded") succeeded++;
    else if (s.status === "skipped_cached") cached++;
    else if (s.status === "needs_review") needs_review++;
    else if (s.status === "failed") failed++;
    else if (s.status === "retry_pending") retry_pending++;
  }
  return {
    total_segments: segs.length,
    done: succeeded + cached + needs_review + failed,
    succeeded, cached, needs_review, failed, retry_pending,
  };
}
function syncReviewJobMeta(id, doc, jobMeta) {
  const counts = doc ? reviewDocCounts(doc) : ((jobMeta && jobMeta.summary) || {});
  const merged = Object.assign({ id, book_title: doc && doc.source_book_title }, jobMeta || {}, counts, { summary: counts });
  App.selectedJob = merged;
  if (Array.isArray(App.jobs)) {
    const idx = App.jobs.findIndex(j => j.id === id);
    if (idx >= 0) {
      App.jobs[idx] = Object.assign({}, App.jobs[idx], {
        status: merged.status || App.jobs[idx].status,
        output_exists: merged.output_exists != null ? merged.output_exists : App.jobs[idx].output_exists,
        output_is_draft: merged.output_is_draft != null ? merged.output_is_draft : App.jobs[idx].output_is_draft,
        download_url: merged.download_url != null ? merged.download_url : App.jobs[idx].download_url,
        download_filename: merged.download_filename || App.jobs[idx].download_filename,
        done: counts.done,
        total_segments: counts.total_segments,
        succeeded: counts.succeeded,
        cached: counts.cached,
        needs_review: counts.needs_review,
        failed: counts.failed,
        retry_pending: counts.retry_pending,
      });
    }
  }
  renderNav();
  renderBookBar();
}

async function renderReview(stage) {
  const id = App.selected;
  if (!id) { placeholder(stage, "Review studio", "Side-by-side source and translation editor."); return; }
  stage.innerHTML = `<div class="review"><div class="rev-empty">Loading review…</div></div>`;
  let doc, jobMeta = null, edStatus = null;
  try {
    const [r, jr, er] = await Promise.all([
      bfFetch("/api/jobs/" + encodeURIComponent(id) + "/review"),
      bfFetch("/api/jobs/" + encodeURIComponent(id)).catch(() => null),
      bfFetch("/api/jobs/" + encodeURIComponent(id) + "/editorial-review").catch(() => null),
    ]);
    doc = await r.json();
    if (!r.ok) { stage.innerHTML = `<div class="wrap"><div class="empty">${esc(doc.error || "Review is not available for this job.")}</div></div>`; return; }
    if (jr && jr.ok) jobMeta = await jr.json();
    if (er && er.ok) edStatus = await er.json().catch(() => null);
  } catch (e) { stage.innerHTML = `<div class="wrap"><div class="empty">Could not load review.</div></div>`; return; }

  const segs = doc.segments || [];
  const savedIdx = App.reviewPositions[id] != null ? Math.min(Math.max(0, App.reviewPositions[id]), Math.max(0, segs.length - 1)) : 0;
  const openDrawer = Boolean(App.openEditorialOnReview);
  App.openEditorialOnReview = false;
  const edProv = (edStatus && edStatus.persisted && edStatus.persisted.provider) || doc.provider || "deepseek";
  const edOpt = providerOption(edProv);
  const edModel = (edStatus && edStatus.persisted && edStatus.persisted.model)
    || (edProv === doc.provider ? doc.model : (edOpt.default_model || (edOpt.models || [])[0] || ""));
  const edReasoning = (edStatus && edStatus.persisted && edStatus.persisted.reasoning_mode) || "auto";

  App.review = {
    jobId: id, doc, jobMeta, idx: savedIdx, filter: "all", search: "",
    hintOpen: false, hintText: "", notice: "", canResume: false, resumeKeyPrompt: null,
    drafts: reviewDraftsFor(id),
    diffRaw: {},
    editorial: {
      open: openDrawer,
      provider: edProv,
      model: edModel,
      baseUrl: "",
      apiKey: "",
      reasoning: edReasoning,
      autoFix: "off",
      consistencyPass: true,
      reviewLanguage: "English",
      modelSearch: "",
      modelTab: "all",
      starting: false,
      busy: false,
      error: "",
      needsKeyPrompt: null,
      promoteScope: "book",
      promoteBusy: false,
      promoteNotice: "",
      ruleDrafts: null,
      live: (edStatus && edStatus.live) || null,
      persisted: (edStatus && edStatus.persisted) || null,
    },
  };
  syncReviewJobMeta(id, doc, jobMeta);
  drawReview(true);
  if (openDrawer) loadEditorialModels(edProv, false);
  if (App.review.editorial.live && App.review.editorial.live.status === "running") pollEditorialReview(id);
  if (jobMeta && jobMeta.status === "running") refreshReviewWhileRunning(id, 0);
}
async function refreshReviewWhileRunning(id, attempt) {
  if (attempt >= 25 || App.screen !== "review" || App.selected !== id) return;
  setTimeout(async () => {
    if (App.screen !== "review" || App.selected !== id || !App.review || App.review.jobId !== id) return;
    try {
      const [r, jr] = await Promise.all([
        bfFetch("/api/jobs/" + encodeURIComponent(id) + "/review"),
        bfFetch("/api/jobs/" + encodeURIComponent(id)).catch(() => null),
      ]);
      if (App.screen !== "review" || App.selected !== id || !App.review || App.review.jobId !== id) return;
      if (r.ok) App.review.doc = await r.json();
      if (jr && jr.ok) App.review.jobMeta = await jr.json();
      syncReviewJobMeta(id, App.review.doc, App.review.jobMeta);
      drawReview(false);
      if (App.review.jobMeta && App.review.jobMeta.status === "running") refreshReviewWhileRunning(id, attempt + 1);
    } catch (_) {}
  }, 300);
}
function bfReviewPick(i) {
  captureActiveReviewDraft();
  App.review.idx = i;
  App.reviewPositions[App.review.jobId] = i;
  App.review.hintOpen = false; App.review.hintText = ""; App.review.notice = ""; App.review.canResume = false;
  drawReview(false);
}
function bfReviewNav(d) {
  captureActiveReviewDraft();
  const n = (App.review.doc.segments || []).length;
  App.review.idx = Math.max(0, Math.min(n - 1, App.review.idx + d));
  App.reviewPositions[App.review.jobId] = App.review.idx;
  App.review.hintOpen = false; App.review.hintText = ""; App.review.notice = ""; App.review.canResume = false;
  drawReview(false, true);
}
function bfReviewFilter(f) {
  captureActiveReviewDraft();
  App.review.filter = f;
  const existingFilters = $("#rev-filters"), existingRows = $("#rev-rows");
  if (existingFilters && existingRows) {
    existingFilters.innerHTML = buildReviewMetaAndFiltersHtml(App.review).filtersHtml;
    existingRows.innerHTML = buildReviewRowsHtml(App.review);
    existingRows.scrollTop = 0;
    return;
  }
  drawReview(false);
}
function bfReviewSearch(q) {
  captureActiveReviewDraft();
  App.review.search = String(q || "");
  const existingRows = $("#rev-rows");
  if (existingRows) {
    existingRows.innerHTML = buildReviewRowsHtml(App.review);
    existingRows.scrollTop = 0;
    return;
  }
  drawReview(false);
}

async function bfReviewFlag() {
  captureActiveReviewDraft();
  const R = App.review, seg = R.doc.segments[R.idx]; if (!seg) return;
  const next = !seg.flagged;
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(App.selected)}/segments/${encodeURIComponent(seg.segment_id)}/flag`, {
      method:"POST", headers:{"Content-Type":"application/json"}, body:JSON.stringify({ flagged: next })
    });
    const body = await r.json(); if (!r.ok) throw new Error(body.error || "flag update failed");
    seg.flagged = next; drawReview(false);
  } catch (e) { window.alert(e.message || "flag update failed"); }
}
async function bfReviewSave() {
  captureActiveReviewDraft();
  const R = App.review, seg = R && R.doc.segments[R.idx]; if (!seg) return;
  const status = $("#rev-save-status"), button = $("#rev-save");
  const domEdits = Array.from(document.querySelectorAll(".rev-edit") || []);
  const blocks = domEdits.length
    ? domEdits.map(el => ({ block_id: el.dataset.blockId, text: el.value }))
    : (seg.blocks || []).map(block => ({ block_id: block.block_id, text: reviewBlockValue(R, seg, block) }));
  if (blocks.some(block => !String(block.text || "").trim())) { if (status) status.textContent = "every block needs translation text"; return; }
  for (const edited of blocks) {
    const srcBlock = (seg.blocks || []).find(b => b.block_id === edited.block_id);
    if (srcBlock && srcBlock.source_text) {
      const missing = missingFormatMarkers(srcBlock.source_text, edited.text);
      if (missing.length) {
        if (status) status.textContent = `keep required formatting markers (${missing.join(", ")}) before saving`;
        return;
      }
    }
  }
  if (button) button.disabled = true; if (status) status.textContent = "saving and rebuilding…";
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(App.selected)}/segments/${encodeURIComponent(seg.segment_id)}/translation`, {
      method:"POST", headers:{"Content-Type":"application/json"}, body:JSON.stringify({ blocks })
    });
    const body = await r.json();
    if (!r.ok) throw new Error(body.error || "correction failed");
    if (R.drafts) delete R.drafts[seg.segment_id];
    if (App.validation) delete App.validation[App.selected];
    if (body.output_path || body.output_sha256 || body.download_url) {
      R.jobMeta = Object.assign({}, R.jobMeta || {}, {
        status: body.job_status || (R.jobMeta && R.jobMeta.status),
        output_path: body.output_path || (R.jobMeta && R.jobMeta.output_path),
        output_exists: body.output_exists != null ? body.output_exists : (R.jobMeta && R.jobMeta.output_exists),
        output_is_draft: body.output_is_draft != null ? body.output_is_draft : (R.jobMeta && R.jobMeta.output_is_draft),
        download_url: body.download_url != null ? body.download_url : (R.jobMeta && R.jobMeta.download_url),
        download_filename: body.download_filename || (R.jobMeta && R.jobMeta.download_filename),
        output_sha256: body.output_sha256 || (R.jobMeta && R.jobMeta.output_sha256),
      });
    }
    R.notice = `saved · ${body.job_status}`;
    R.canResume = false;
    if (status) status.textContent = R.notice;
    const refreshed = await bfFetch("/api/jobs/" + encodeURIComponent(App.selected) + "/review");
    if (refreshed.ok) R.doc = await refreshed.json();
    syncReviewJobMeta(App.selected, R.doc, R.jobMeta);
    drawReview(false);
  } catch (e) { if (status) status.textContent = e.message || "correction failed"; }
  finally { if (button) button.disabled = false; }
}
function bfReviewRetry() {
  captureActiveReviewDraft();
  const R = App.review, seg = R && R.doc.segments[R.idx]; if (!seg || seg.human_corrected) return;
  R.hintOpen = true;
  const panel = $("#rev-hint-panel"), input = $("#rev-hint-text");
  if (panel) panel.hidden = false;
  if (input) { input.value = R.hintText || ""; input.focus(); }
}
function bfReviewRetryCancel() {
  const R = App.review; if (!R) return;
  R.hintOpen = false; R.hintText = "";
  const panel = $("#rev-hint-panel"); if (panel) panel.hidden = true;
}
async function bfReviewStopForRetry() {
  const status = $("#rev-save-status"); if (status) status.textContent = "requesting stop…";
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(App.selected)}/stop`, { method:"POST" });
    const body = await r.json(); if (!r.ok) throw new Error(body.error || "stop failed");
    if (status) status.textContent = "Stop requested. Wait for the worker to stop, then queue the retry.";
  } catch (e) { if (status) status.textContent = e.message || "stop failed"; }
}
async function bfReviewRetrySubmit() {
  captureActiveReviewDraft();
  const R = App.review, seg = R && R.doc.segments[R.idx]; if (!seg) return;
  const input = $("#rev-hint-text"), guidance = input ? input.value.trim() : (R.hintText || "").trim();
  R.hintText = guidance;
  const status = $("#rev-save-status"); if (status) status.textContent = "queuing segment retry…";
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(App.selected)}/segments/${encodeURIComponent(seg.segment_id)}/retry`, {
      method:"POST", headers:{"Content-Type":"application/json"}, body:JSON.stringify({ guidance })
    });
    const body = await r.json(); if (!r.ok) throw new Error(body.error || "retry request failed");
    seg.status = "retry_pending";
    const segs = R.doc.segments || [];
    const queued = body.queued_count != null ? Number(body.queued_count) : segs.filter(s => s.status === "retry_pending").length;
    const unresolved = body.unresolved != null ? Number(body.unresolved) : segs.filter(s => s.status === "failed" || s.status === "needs_review" || s.status === "retry_pending").length;
    R.hintOpen = false; R.hintText = ""; R.canResume = true; R.resumeKeyPrompt = null;
    R.notice = `Retry queued (${unresolved} unresolved · ${queued} queued).`;
    syncReviewJobMeta(App.selected, R.doc, R.jobMeta);
    drawReview(false);
  } catch (e) { if (status) status.textContent = e.message || "retry request failed"; }
}
async function bfReviewRetryAll() {
  captureActiveReviewDraft();
  const R = App.review, id = App.selected; if (!R || !id) return;
  const status = $("#rev-save-status"); if (status) status.textContent = "queuing unresolved segments…";
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(id)}/retry`, { method:"POST" });
    const body = await r.json(); if (!r.ok) throw new Error(body.error || "retry failed");
    const retried = Number(body.retried || 0);
    const queued = body.retry_pending != null ? Number(body.retry_pending) : retried;
    const unresolved = body.unresolved != null ? Number(body.unresolved) : queued;
    const refreshed = await bfFetch("/api/jobs/" + encodeURIComponent(id) + "/review");
    if (refreshed.ok) R.doc = await refreshed.json();
    R.canResume = retried > 0 || queued > 0;
    R.resumeKeyPrompt = null;
    R.notice = retried > 0 || queued > 0
      ? `Queued ${retried} segment${retried === 1 ? "" : "s"} for retry (${unresolved} unresolved · ${queued} queued).`
      : (unresolved > 0 ? `No new segments queued (${unresolved} unresolved).` : "No failed or needs-review segments to retry.");
    syncReviewJobMeta(id, R.doc, R.jobMeta);
    drawReview(false);
  } catch (e) { if (status) status.textContent = e.message || "retry failed"; }
}
async function bfReviewResumeNow(apiKey) {
  captureActiveReviewDraft();
  const R = App.review, id = App.selected; if (!R || !id) return;
  const status = $("#rev-save-status"); if (status) status.textContent = "resuming job…";
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(id)}/resume`, {
      method:"POST", headers:{"content-type":"application/json"}, body:JSON.stringify(apiKey ? { api_key: apiKey } : {})
    });
    const j = await r.json();
    if (r.ok) {
      if (App.validation) delete App.validation[id];
      if (R.jobMeta) R.jobMeta.status = "running";
      R.resumeKeyPrompt = null; R.canResume = false;
      if (j.mode === "signaled") R.notice = "Resume signaled to the live worker.";
      else if (j.mode === "spawned") R.notice = `Resume worker started${j.pid ? " (PID " + j.pid + ")" : ""}.`;
      else if (j.mode === "launching") R.notice = "A resume worker is already starting.";
      else R.notice = "Resume requested.";
      syncReviewJobMeta(id, R.doc, R.jobMeta);
      drawReview(false);
    } else if (j.requires_api_key) {
      R.resumeKeyPrompt = j;
      R.notice = `API key required for ${j.provider || "provider"}${j.api_key_env ? " (" + j.api_key_env + ")" : ""}.`;
      drawReview(false);
    } else {
      if (status) status.textContent = j.error || "resume failed";
    }
  } catch (e) { if (status) status.textContent = "resume failed"; }
}
function bfReviewResumeWithKey() {
  const input = $("#rev-resume-key"), status = $("#rev-save-status");
  const apiKey = input ? input.value.trim() : "";
  if (!apiKey) { if (status) status.textContent = "Paste the provider API key to resume."; return; }
  if (input) input.value = "";
  bfReviewResumeNow(apiKey);
}

function buildReviewMetaAndFiltersHtml(R) {
  const doc = R.doc, segs = doc.segments || [];
  const flaggedCount = segs.filter(seg => seg.flagged).length;
  const checkCount = segs.filter(segNeedsCheck).length;
  const edStats = docEditorialStats(doc);
  const failedCount = segs.filter(seg => seg.status === "failed").length;
  const reviewCount = segs.filter(seg => seg.status === "needs_review").length;
  const retryQueuedCount = segs.filter(seg => seg.status === "retry_pending").length;
  const unresolvedCount = failedCount + reviewCount + retryQueuedCount;
  const title = doc.source_book_title || titleFromPath(App.selected);
  const langs = `${esc(doc.source_language || "auto")} → ${esc(doc.target_language)}`;
  const unresolvedParts = [];
  if (failedCount) unresolvedParts.push(`${failedCount} failed`);
  if (reviewCount) unresolvedParts.push(`${reviewCount} needs review`);
  if (retryQueuedCount) unresolvedParts.push(`${retryQueuedCount} queued`);
  const unresolvedSummary = unresolvedCount > 0
    ? `<div class="rev-unresolved-box">
         <div class="m" id="rev-unresolved-summary">${unresolvedCount} unresolved (${esc(unresolvedParts.join(" · "))})</div>
         <div class="rev-unresolved-actions">
           ${failedCount + reviewCount > 0 ? `<button type="button" class="btn btn-ghost btn-sm" id="rev-retry-all" onclick="bfReviewRetryAll()">Retry all unresolved</button>` : ""}
           ${retryQueuedCount > 0 || (R.jobMeta && ["paused","stopped","needs_review","failed"].includes(R.jobMeta.status)) ? `<button type="button" class="btn btn-primary btn-sm" id="rev-resume-now" onclick="bfReviewResumeNow()">Resume now</button>` : ""}
         </div>
       </div>`
    : "";
  const filters = [["all", `All ${segs.length}`], ["warnings", `To check ${checkCount}`]];
  if (edStats.segmentsWithFindings > 0) filters.push(["editorial", `Redlines ${edStats.segmentsWithFindings}`]);
  filters.push(["flagged", `Flagged ${flaggedCount}`]);
  const ed = R.editorial || {};
  const edLive = ed.live;
  const edRunning = Boolean(edLive && edLive.status === "running");
  const isJobActive = Boolean(R.jobMeta && (R.jobMeta.status === "running" || R.jobMeta.status === "paused"));
  const edBoxHtml = `<div class="rev-ed-sidebar" id="rev-editorial-box">
    <div style="display:flex;gap:6px;flex-wrap:wrap;align-items:center">
      <button type="button" class="btn ${ed.open ? "btn-primary" : "btn-ghost"} btn-sm" id="rev-editorial-toggle" ${isJobActive ? "disabled" : ""} onclick="bfToggleEditorialDrawer()">${edRunning ? "✦ Reviewing…" : (doc.editorial_review ? "✦ Re-run editorial review" : "✦ Run editorial review")}</button>
      ${edStats.applicableHigh > 0 ? `<button type="button" class="btn btn-primary btn-sm" id="rev-apply-high-sidebar" ${ed.busy ? "disabled" : ""} onclick="bfApplyAllHighEditorial()">Apply high (${edStats.applicableHigh})</button>` : ""}
    </div>
    ${edRunning ? `<div class="m" id="rev-ed-live-meta" style="margin-top:6px">${esc(editorialLiveProgressText(edLive))} <button type="button" class="btn btn-subtle btn-sm" onclick="bfCancelEditorialReview()" style="margin-left:4px">Cancel</button></div>` : ""}
  </div>`;
  const hasBookBar = !!$("#bookbar");
  const dlHtml = !hasBookBar && R.jobMeta && R.jobMeta.output_exists && R.jobMeta.download_url
    ? `<div style="margin-top:8px"><a class="btn btn-primary btn-sm" id="rev-download-epub" href="${esc(R.jobMeta.download_url)}" download="${esc(R.jobMeta.download_filename || "book.epub")}">${R.jobMeta.output_is_draft ? "Download draft EPUB" : "Download EPUB"}</a></div>`
    : "";
  return {
    metaHtml: `${hasBookBar ? "" : `<div class="t">${esc(shorten(title, 34))}</div>`}
      <div class="m">${segs.length} segments · Saved checkpoints: ${fmtCost(doc.totals && doc.totals.estimated_cost_usd)}</div>
      ${R.jobMeta && R.jobMeta.output_path ? `<div class="m" id="rev-output-path" title="${esc(R.jobMeta.output_path)}">Output: ${esc(baseFilename(R.jobMeta.output_path) || R.jobMeta.output_path)}</div>` : ""}
      ${dlHtml}
      ${edBoxHtml}
      ${unresolvedSummary}`,
    filtersHtml: filters.map(([f, l]) =>
      `<button type="button" class="rev-filter ${R.filter === f ? "on" : ""}" aria-pressed="${R.filter === f ? "true" : "false"}" onclick="bfReviewFilter('${f}')">${esc(l)}</button>`).join(""),
  };
}

function buildReviewRowsHtml(R) {
  const segs = R.doc.segments || [];
  const q = (R.search || "").trim().toLowerCase();
  const visible = segs.map((s, i) => ({ s, i })).filter(({ s }) => {
    if (R.filter === "flagged" && !s.flagged) return false;
    if (R.filter === "warnings" && !segNeedsCheck(s)) return false;
    if (R.filter === "editorial" && !segEditorialFindings(s).length) return false;
    if (q) {
      const hay = [s.chapter_title, s.chapter_id, stripMarkers(s.source_text), stripMarkers(s.target_text)].join(" ").toLowerCase();
      if (!hay.includes(q)) return false;
    }
    return true;
  });
  return visible.map(({ s, i }) => {
    const flagged = !!s.flagged;
    const hasDraft = segmentHasDraft(R, s);
    const tag = segTag(s, flagged, hasDraft);
    const ref = `${s.chapter_title || s.chapter_id} ¶${s.ordinal}`;
    const preview = stripMarkers(s.target_text || s.source_text || "—");
    return `<button type="button" class="rev-row ${i === R.idx ? "on" : ""}" data-seg-idx="${i}" ${i === R.idx ? 'aria-current="true"' : ""} onclick="bfReviewPick(${i})">
      <div class="r"><span class="ref">${esc(shorten(ref, 28))}</span><span class="rev-tag ${tag.cls}">${tag.label}</span></div>
      <div class="prev">${esc(shorten(preview, 130))}</div>
    </button>`;
  }).join("") || `<div style="padding:20px;color:var(--faint);font-size:12.5px;text-align:center">No segments match this filter.</div>`;
}

function buildReviewMainHtml(R) {
  const doc = R.doc, segs = doc.segments || [], cur = segs[R.idx];
  if (!cur) return `<div class="rev-empty">No translated segments yet.</div>`;
  const flagged = !!cur.flagged;
  const hasDraft = segmentHasDraft(R, cur);
  const retryQueuedCount = segs.filter(s => s.status === "retry_pending").length;
  const ref = `${cur.chapter_title || cur.chapter_id} ¶${cur.ordinal}`;
  const warnings = cur.soft_warnings || [];
  const warningBanner = warnings.length
    ? `<details class="rev-warn-banner" ${warnings.length <= 4 ? "open" : ""}>
         <summary><span>⚑ ${warnings.length} quality finding${warnings.length === 1 ? "" : "s"} in this segment</span><span class="mono" style="font-size:11px">toggle details</span></summary>
         <div class="rev-warn-banner-list scr">${warnings.map(w => `<div class="rev-note"><b>⚑ ${esc((w.kind || "note").replace(/_/g, " "))}</b> — ${esc(w.message || "")}</div>`).join("")}</div>
       </details>`
    : "";

  const blocks = cur.blocks || [];
  const pairsHtml = blocks.length
    ? blocks.map(block => {
        const val = reviewBlockValue(R, cur, block);
        const markerGuard = renderMarkerGuardHtml(cur.segment_id, block, val);
        const srcText = block.source_text != null ? block.source_text : (blocks.length === 1 ? cur.source_text : "");
        return `<div class="rev-pair">
          <div class="rev-src-cell">
            <span class="rev-block-id">${esc(block.block_id)}</span>
            <div class="rev-text">${esc(srcText || "—")}</div>
          </div>
          <div class="rev-tgt-cell">
            <label class="rev-block-id" for="rev-edit-${esc(block.block_id)}">${esc(block.block_id)} · translation</label>
            ${markerGuard}
            <textarea class="rev-edit" id="rev-edit-${esc(block.block_id)}" data-block-id="${esc(block.block_id)}" oninput="bfReviewDraftInput('${esc(cur.segment_id)}','${esc(block.block_id)}',this.value)">${esc(val)}</textarea>
          </div>
        </div>`;
      }).join("")
    : `<div class="rev-pair">
        <div class="rev-src-cell"><div class="rev-text">${esc(cur.source_text)}</div></div>
        <div class="rev-tgt-cell"><div class="rev-text">${esc(cur.target_text || "—")}</div></div>
      </div>`;

  const hintPanel = `<div class="rev-hint" id="rev-hint-panel" ${R.hintOpen ? "" : "hidden"}>
    <label for="rev-hint-text">Guidance for the next translation attempt (optional)</label>
    <textarea id="rev-hint-text" oninput="App.review.hintText=this.value" placeholder="Explain terminology, tone, or a specific correction.">${esc(R.hintText || "")}</textarea>
    <div class="note">Stop the job before queuing a retry. Running and paused jobs reject retry changes.</div>
    <div class="actions">
      <button type="button" class="btn btn-primary btn-sm" onclick="bfReviewRetrySubmit()">Queue retry</button>
      <button type="button" class="btn btn-ghost btn-sm" onclick="bfReviewRetryCancel()">Cancel</button>
      <button type="button" class="btn btn-ghost btn-sm" onclick="bfReviewStopForRetry()">Stop job</button>
    </div>
  </div>`;
  const resumeInlineBtn = (R.canResume || retryQueuedCount > 0)
    ? `<button class="btn btn-primary btn-sm" id="rev-inline-resume" type="button" onclick="bfReviewResumeNow()">Resume now</button>`
    : "";
  const resumeKeyBox = R.resumeKeyPrompt
    ? `<div class="rev-hint" id="rev-resume-key-panel">
         <label for="rev-resume-key">API key for ${esc(R.resumeKeyPrompt.provider || "provider")}${R.resumeKeyPrompt.api_key_env ? " (" + esc(R.resumeKeyPrompt.api_key_env) + ")" : ""}</label>
         <input class="inp" id="rev-resume-key" type="password" autocomplete="off" placeholder="Paste API key">
         <div class="actions" style="margin-top:8px"><button class="btn btn-primary btn-sm" id="rev-resume-key-submit" type="button" onclick="bfReviewResumeWithKey()">Supply key &amp; resume</button></div>
       </div>`
    : "";

  const revCount = Number(cur.revision_count || 0);
  const revertBusy = Boolean(R.editorial && R.editorial.busy);

  return `
    <div class="rev-bar">
      <div class="rev-bar-left">
        <span class="ref">${esc(ref)}</span>
        <span class="badge ${badgeClass(cur.status)}">${esc(fmtStatus(cur.status))}</span>
        ${cur.human_corrected ? `<span class="badge info">Manual</span>` : ""}
        ${revCount > 0 ? `<span class="badge" title="Saved revision history available for 1-click undo">${revCount} prior rev${revCount === 1 ? "" : "s"}</span>` : ""}
        <span class="rev-draft-pill" id="rev-draft-badge">${hasDraft ? "unsaved draft" : ""}</span>
      </div>
      <div class="rev-nav">
        <span class="mono" style="font-size:11.5px;color:var(--faint);margin-right:4px">${R.idx + 1} / ${segs.length}</span>
        <button type="button" class="rev-flag ${flagged ? "on" : ""}" onclick="bfReviewFlag()">⚑ ${flagged ? "Flagged" : "Flag"}</button>
        <button type="button" class="rev-btn" title="Previous segment (Alt+←)" aria-label="Previous segment" ${R.idx <= 0 ? "disabled" : ""} onclick="bfReviewNav(-1)">←</button>
        <button type="button" class="rev-btn" title="Next segment (Alt+→)" aria-label="Next segment" ${R.idx >= segs.length - 1 ? "disabled" : ""} onclick="bfReviewNav(1)">→</button>
      </div>
    </div>
    <div class="rev-scroll scr" id="rev-scroll">
      ${buildEditorialDrawerHtml(R)}
      ${buildEditorialSummaryBannerHtml(R)}
      ${buildSegmentFindingsHtml(R, cur)}
      ${warningBanner}
      <div class="rev-col-heads">
        <div class="rev-col-head">Source · ${esc(doc.source_language || "auto")}</div>
        <div class="rev-col-head tgt">Translation · ${esc(doc.target_language)}</div>
      </div>
      <div class="rev-cols">${pairsHtml}</div>
    </div>
    <div class="rev-footer">
      <div class="rev-save-row">
        <button type="button" class="btn btn-primary" id="rev-save" title="Save & rebuild (Ctrl/Cmd+S)" onclick="bfReviewSave()">Save & rebuild</button>
        ${revCount > 0 ? `<button type="button" class="btn btn-ghost" id="rev-undo-btn" ${revertBusy ? "disabled" : ""} onclick="bfReviewRevert(false)">↺ Undo edit</button>` : ""}
        ${revCount > 1 ? `<button type="button" class="btn btn-subtle btn-sm" id="rev-revert-orig-btn" ${revertBusy ? "disabled" : ""} onclick="bfReviewRevert(true)">Revert to model original</button>` : ""}
        <button type="button" class="btn btn-ghost" onclick="bfReviewRetry()" ${cur.human_corrected ? "disabled" : ""}>Re-translate with hint</button>
        ${resumeInlineBtn}
        <span class="rev-save-status" id="rev-save-status">${esc(R.notice || (cur.human_corrected ? "human correction saved" : ""))}</span>
      </div>
      ${resumeKeyBox}${hintPanel}
    </div>`;
}

function drawReview(fullRebuild, scrollActiveIntoView) {
  const R = App.review;
  if (!R || !R.doc) return;
  const { metaHtml, filtersHtml } = buildReviewMetaAndFiltersHtml(R);
  const rowsHtml = buildReviewRowsHtml(R);
  const mainHtml = buildReviewMainHtml(R);

  // In the real browser, update the review sub-panes in place so the left
  // segment list preserves its exact scrollTop and search input keeps focus!
  const existingMeta = !fullRebuild ? $("#rev-meta") : null;
  const existingFilters = !fullRebuild ? $("#rev-filters") : null;
  const existingRows = !fullRebuild ? $("#rev-rows") : null;
  const existingMain = !fullRebuild ? $("#rev-main") : null;

  if (existingMeta && existingFilters && existingRows && existingMain) {
    const prevListScroll = existingRows.scrollTop;
    existingMeta.innerHTML = metaHtml;
    existingFilters.innerHTML = filtersHtml;
    existingRows.innerHTML = rowsHtml;
    existingRows.scrollTop = prevListScroll;
    if (scrollActiveIntoView) {
      const activeBtn = existingRows.querySelector(".rev-row.on");
      if (activeBtn && typeof activeBtn.scrollIntoView === "function") activeBtn.scrollIntoView({ block: "nearest" });
    }
    existingMain.innerHTML = mainHtml;
    const scroller = $("#rev-scroll");
    if (scroller) scroller.scrollTop = 0;
    return;
  }

  $("#stage").innerHTML = `<div class="review">
    <div class="rev-list">
      <div class="lh">
        <div id="rev-meta">${metaHtml}</div>
        <div class="rev-search"><input class="inp" id="rev-search-input" type="search" aria-label="Filter segments" placeholder="Search chapter or text…" value="${esc(R.search || "")}" oninput="bfReviewSearch(this.value)"></div>
        <div class="rev-filters" id="rev-filters">${filtersHtml}</div>
      </div>
      <div class="rev-rows scr" id="rev-rows">${rowsHtml}</div>
    </div>
    <div class="rev-main" id="rev-main">${mainHtml}</div>
  </div>`;
}

/* ---------------- Editorial Reviewer Studio Helpers ---------------- */
function editorialLiveProgressText(live) {
  if (!live) return "";
  const stage = live.stage === "consistency" ? "Pass 1/2: Whole-book consistency" : (live.stage === "audit" ? "Pass 2/2: Semantic & prose audit" : live.stage || "Running");
  const chunkInfo = live.total_chunks > 0 ? ` (${live.completed_chunks || 0}/${live.total_chunks})` : "";
  const foundInfo = live.findings_so_far ? ` · ${live.findings_so_far} finding${live.findings_so_far === 1 ? "" : "s"}` : "";
  return `${stage}${chunkInfo}${foundInfo}`;
}
function editorialModelsSlot(ed) {
  const key = `${ed.provider || ""}\u001f${ed.provider === "openai-compatible" ? (ed.baseUrl || "").trim() : ""}`;
  return App.providerModels[key] || {
    loading: false,
    source: ed.provider === "mock" ? "built-in" : "curated",
    liveCount: 0,
    note: "",
    items: fallbackProviderModelItems(ed.provider),
    fetched: false,
  };
}
function buildEditorialModelCardsHtml(ed, items) {
  const filtered = filterProviderModels(items, ed.modelSearch, ed.modelTab);
  const query = (ed.modelSearch || "").trim();
  if (!filtered.length) {
    return `<div class="model-empty">
      <div>No models match <b>${esc(query || "this filter")}</b>.</div>
      ${query ? `<button type="button" class="btn btn-primary btn-sm" data-model-id="${esc(query)}" onclick="bfEdPickModel(this.dataset.modelId)">Use "${esc(shorten(query, 44))}"</button>` : ""}
    </div>`;
  }
  return `<div class="modelcards">${filtered.map(m => {
    const selected = ed.model === m.id;
    const hasDisplayName = Boolean(m.name && m.name.toLowerCase() !== m.id.toLowerCase());
    const ctxTag = fmtContextLength(m.context_length);
    const priceTag = fmtModelPriceTag(m);
    const badges = [
      selected ? `<span class="model-tag sel">Selected</span>` : "",
      m.curated ? `<span class="model-tag rec">Recommended</span>` : "",
      ctxTag ? `<span class="model-tag">${esc(ctxTag)}</span>` : "",
      priceTag ? `<span class="model-tag">${esc(priceTag)}</span>` : "",
    ].filter(Boolean).join("");
    return `<button type="button" class="modelcard ${selected ? "on" : ""}" aria-pressed="${selected ? "true" : "false"}" data-model-id="${esc(m.id)}" onclick="bfEdPickModel(this.dataset.modelId)">
      <div class="modelcard-top"><div class="ml${hasDisplayName ? "" : " mono-only"}">${esc(hasDisplayName ? m.name : m.id)}</div></div>
      ${hasDisplayName ? `<div class="modelcard-id">${esc(m.id)}</div>` : ""}
      ${badges ? `<div class="modelcard-meta">${badges}</div>` : ""}
    </button>`;
  }).join("")}</div>`;
}
function buildEditorialDrawerHtml(R) {
  const ed = R && R.editorial;
  if (!ed || !ed.open) return "";
  const opt = providerOption(ed.provider);
  const slot = editorialModelsSlot(ed);
  const items = (slot.items && slot.items.length) ? slot.items : fallbackProviderModelItems(ed.provider);
  const filtered = filterProviderModels(items, ed.modelSearch, ed.modelTab);
  const needsKey = (opt.requires_key === true && App.providerKeys[ed.provider] !== true) || Boolean(ed.needsKeyPrompt);
  const needsBase = opt.requires_base_url === true;
  const live = ed.live;
  const isRunning = Boolean(live && live.status === "running");
  const autoFixModes = [
    ["off", "Review-first (suggest redlines)"],
    ["high", "Auto-fix high severity"],
    ["all", "Auto-fix all"],
  ];
  return `<div class="rev-ed-drawer" id="rev-ed-drawer">
    <div class="rev-ed-drawer-head">
      <div>
        <div class="rev-ed-title">✦ Smart Editorial Reviewer</div>
        <div class="rev-ed-sub">Pass 1 scans the entire book for cross-chapter consistency, transliteration, and punctuation drift; Pass 2 audits prose and generates marker-safe 1-click redlines.</div>
      </div>
      <button type="button" class="btn btn-ghost btn-sm" onclick="bfToggleEditorialDrawer()">Close</button>
    </div>
    ${isRunning ? `<div class="rev-ed-running" id="rev-ed-running">
      <div><b>${esc(editorialLiveProgressText(live))}</b> · <span class="mono">${esc(live.provider)} / ${esc(live.model)}</span></div>
      <button type="button" class="btn btn-ghost btn-sm" onclick="bfCancelEditorialReview()">Cancel review</button>
    </div>` : ""}
    <div class="field-label" style="margin-top:10px">Reviewer provider</div>
    <div class="chips" style="margin-bottom:12px">${(App.options.providers || []).map(p =>
      `<button type="button" class="chip ${ed.provider === p.id ? "on" : ""}" aria-pressed="${ed.provider === p.id ? "true" : "false"}" onclick="bfEdProvider('${esc(p.id)}')">${esc(p.label || p.id)}</button>`).join("")}</div>
    ${needsBase ? `<label class="field-label" for="ed-base-url">Reviewer base URL</label><input class="inp" id="ed-base-url" placeholder="https://api.example.com/v1" value="${esc(ed.baseUrl || "")}" onchange="App.review.editorial.baseUrl=this.value.trim();loadEditorialModels(App.review.editorial.provider,true)" style="margin-bottom:10px">` : ""}
    ${needsKey ? `<label class="field-label" for="ed-api-key">API key (${esc(opt.label || ed.provider)})</label><input class="inp" id="ed-api-key" type="password" autocomplete="off" placeholder="Paste API key (kept in memory for this session only)" value="${esc(ed.apiKey || "")}" oninput="App.review.editorial.apiKey=this.value" onchange="loadEditorialModels(App.review.editorial.provider,true)" style="margin-bottom:10px">` : ""}
    <div class="model-picker" style="margin-bottom:12px">
      <div class="model-picker-head">
        <div class="model-picker-title">
          <span class="field-label">Reviewer model · ${esc(opt.label || opt.id)}</span>
          <span id="ed-model-source">${buildModelPickerStatusHtml(slot, opt)}</span>
        </div>
        <button type="button" class="btn btn-ghost btn-sm" id="ed-model-refresh" ${slot.loading ? "disabled" : ""} onclick="bfEdRefreshModels()">${slot.loading ? "Refreshing…" : "↻ Refresh"}</button>
      </div>
      <div class="model-search-bar">
        <div class="model-search-wrap">
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/></svg>
          <input class="inp model-search-inp" id="ed-model-search" type="search" aria-label="Search reviewer models" placeholder="Search ${num(items.length)} models (e.g. claude, gemini, gpt, deepseek)…" value="${esc(ed.modelSearch || "")}" oninput="bfEdModelSearch(this.value)">
        </div>
      </div>
      <div class="model-picker-meta" id="ed-model-count"><span>Showing ${num(filtered.length)} of ${num(items.length)} models · Selected: <b>${esc(ed.model || "default")}</b></span></div>
      <div class="model-browser scr compact" id="ed-model-browser">${buildEditorialModelCardsHtml(ed, items)}</div>
      <div class="model-custom-row">
        <label for="ed-model-id">Model ID</label>
        <input class="inp" id="ed-model-id" value="${esc(ed.model || "")}" placeholder="provider/model-id" oninput="App.review.editorial.model=this.value.trim()">
      </div>
    </div>
    <div class="rev-ed-opts">
      <div>
        <div class="field-label">Reasoning / thinking</div>
        <div class="chips">${REASONING_MODES.map(m =>
          `<button type="button" class="chip ${(ed.reasoning || "auto") === m.id ? "on" : ""}" onclick="bfEdReasoning('${m.id}')">${esc(m.label)}</button>`).join("")}</div>
      </div>
      <div>
        <div class="field-label">Action mode</div>
        <div class="chips">${autoFixModes.map(([id, label]) =>
          `<button type="button" class="chip ${(ed.autoFix || "off") === id ? "on" : ""}" onclick="bfEdAutoFix('${id}')">${esc(label)}</button>`).join("")}</div>
      </div>
    </div>
    <div style="margin:8px 0">
      <div class="field-label">Reviewer commentary language</div>
      <div class="chips">
        <button type="button" class="chip ${(ed.reviewLanguage || "English") === "English" ? "on" : ""}" onclick="bfEdReviewLanguage('English')">English (consistent)</button>
        <button type="button" class="chip ${ed.reviewLanguage === "target" ? "on" : ""}" onclick="bfEdReviewLanguage('target')">Target language (${esc(R.doc && R.doc.target_language || "book")})</button>
      </div>
    </div>
    <label class="audio-check" style="margin:10px 0"><input type="checkbox" id="ed-consistency" ${ed.consistencyPass !== false ? "checked" : ""} onchange="App.review.editorial.consistencyPass=this.checked"> Include Pass 1 whole-book consistency scan (proper nouns, terminology, quotes)</label>
    <div class="rev-ed-foot">
      <button type="button" class="btn btn-primary" id="ed-start-btn" ${(isRunning || ed.starting) ? "disabled" : ""} onclick="bfStartEditorialReview()">${isRunning ? "Review in progress…" : (ed.starting ? "Starting…" : "Start editorial review")}</button>
      <span class="rev-save-status" id="ed-status-msg" style="${ed.error ? "color:var(--danger)" : ""}">${esc(ed.error || "")}</span>
    </div>
  </div>`;
}
function ensureEditorialRuleDrafts(R, rules) {
  const ed = R.editorial;
  const signature = JSON.stringify((rules || []).map(r => [r.topic, r.canonical_form]));
  if (ed.ruleDrafts && ed.ruleDraftsSig === signature) return ed.ruleDrafts;
  const typoRe = /\b(quote|quotation|guillemet|apostroph|dash|hyphen|punctuation|spacing|italics|title formatting|capitaliz)/i;
  const personRe = /\b(person|name|author|character|transliterat|surname|place|city|journal|newspaper|periodical)\b/i;
  ed.ruleDraftsSig = signature;
  ed.ruleDrafts = (rules || []).map(r => {
    const topic = String(r.topic || "").trim();
    const canonical = String(r.canonical_form || "").trim();
    const isTypo = typoRe.test(topic) || typoRe.test(r.guidance || "");
    const isEntity = !isTypo && (personRe.test(topic) || personRe.test(r.guidance || ""));
    return {
      checked: !isTypo && Boolean(topic && canonical),
      targetType: isEntity ? "entity" : "glossary",
      sourceText: topic,
      targetText: canonical,
      notes: String(r.guidance || "").trim(),
      variants: Array.isArray(r.variants_found) ? r.variants_found : [],
    };
  });
  return ed.ruleDrafts;
}
function buildEditorialSummaryBannerHtml(R) {
  const doc = R && R.doc;
  const rev = doc && doc.editorial_review;
  const ed = R && R.editorial || {};
  const live = ed.live;
  if (!rev && !(live && live.status === "failed")) return "";
  if (!rev && live && live.status === "failed") {
    return `<div class="rev-ed-summary failed"><b>Editorial review failed:</b> ${esc(live.error || "unknown error")}</div>`;
  }
  const edStats = docEditorialStats(doc);
  const rules = rev.consistency_rules || [];
  const ruleDrafts = rules.length ? ensureEditorialRuleDrafts(R, rules) : [];
  const selectedRuleCount = ruleDrafts.filter(d => d.checked && d.sourceText.trim() && d.targetText.trim()).length;
  const costText = rev.cost_estimate != null ? ` · ${fmtEstimatePrice(rev.cost_estimate)}` : "";
  const reasoningTag = rev.reasoning_mode ? ` · reasoning ${esc(rev.reasoning_mode)}` : "";
  const categoryBar = edStats.byKind.length
    ? `<div class="rev-ed-batch-bar" id="rev-ed-batch-bar">
         <span class="rev-ed-batch-lbl">Quick-apply category:</span>
         ${edStats.byKind.slice(0, 6).map(item => `<button type="button" class="btn btn-subtle btn-sm rev-ed-cat-btn" data-batch-kind="${esc(item.kind)}" ${ed.busy ? "disabled" : ""} onclick="bfApplyBatchEditorial('all',['${esc(item.kind)}'])">${esc(item.label)} (${item.count})</button>`).join("")}
       </div>`
    : "";
  return `<div class="rev-ed-summary" id="rev-ed-summary">
    <div class="rev-ed-summary-top">
      <div>
        <div class="rev-ed-summary-title">✦ Editorial review · <span class="mono">${esc(rev.provider)} / ${esc(rev.model)}</span>${reasoningTag}${costText}</div>
        ${rev.summary ? `<div class="rev-ed-summary-prose">${esc(rev.summary)}</div>` : ""}
        <div class="rev-ed-summary-meta">${num(rev.findings_count || 0)} finding${rev.findings_count === 1 ? "" : "s"} found (${num(rev.high_severity_count || 0)} high) · ${num(edStats.totalFindings)} remaining${rev.auto_fixed_count ? ` · ${num(rev.auto_fixed_count)} auto-fixed` : ""}</div>
      </div>
      <div style="display:flex;gap:8px;flex-wrap:wrap;align-items:center">
        ${edStats.applicableHigh > 0 ? `<button type="button" class="btn btn-primary btn-sm" id="rev-apply-high-btn" ${ed.busy ? "disabled" : ""} onclick="bfApplyAllHighEditorial()">Apply high (${edStats.applicableHigh})</button>` : ""}
        ${edStats.applicableAll > edStats.applicableHigh && edStats.applicableAll > 0 ? `<button type="button" class="btn btn-ghost btn-sm" id="rev-apply-all-btn" ${ed.busy ? "disabled" : ""} onclick="bfApplyBatchEditorial('all',null)">Apply all safe (${edStats.applicableAll})</button>` : ""}
        ${edStats.segmentsWithFindings > 0 && R.filter !== "editorial" ? `<button type="button" class="btn btn-ghost btn-sm" onclick="bfReviewFilter('editorial')">Show redlines (${edStats.segmentsWithFindings})</button>` : ""}
      </div>
    </div>
    ${categoryBar}
    ${rules.length ? `<details class="rev-ed-rules" id="rev-ed-rules-details">
      <summary>Book-wide consistency sheet (${rules.length} canonical rule${rules.length === 1 ? "" : "s"})</summary>
      <div class="rev-ed-rules-list">${ruleDrafts.map((d, idx) => `<div class="rev-ed-rule ${d.checked ? "selected" : ""}">
        <div class="rev-ed-rule-row">
          <input type="checkbox" class="rev-ed-rule-chk" aria-label="Select rule ${esc(d.sourceText)}" ${d.checked ? "checked" : ""} onchange="bfTogglePromoteRule(${idx},this.checked)">
          <input class="inp rev-ed-rule-inp" aria-label="Source term" value="${esc(d.sourceText)}" placeholder="Source term / topic" oninput="bfUpdatePromoteRule(${idx},'sourceText',this.value)">
          <span class="rev-ed-arrow">→</span>
          <input class="inp rev-ed-rule-inp" aria-label="Canonical target" value="${esc(d.targetText)}" placeholder="Canonical rendering" oninput="bfUpdatePromoteRule(${idx},'targetText',this.value)">
          <select class="inp rev-ed-rule-type" aria-label="Knowledge Base type" onchange="bfUpdatePromoteRule(${idx},'targetType',this.value)">
            <option value="glossary" ${d.targetType === "glossary" ? "selected" : ""}>Glossary</option>
            <option value="entity" ${d.targetType === "entity" ? "selected" : ""}>Entity</option>
          </select>
        </div>
        ${d.variants.length ? `<div class="rev-ed-variants" style="margin:4px 0 0 26px">variants found: ${esc(d.variants.join(", "))}</div>` : ""}
        ${d.notes ? `<div class="rev-ed-rule-g" style="margin-left:26px">${esc(d.notes)}</div>` : ""}
      </div>`).join("")}</div>
      <div class="rev-ed-promote-bar">
        <div class="chips">
          <button type="button" class="chip ${(ed.promoteScope || "book") === "book" ? "on" : ""}" onclick="bfSetPromoteScope('book')">This book</button>
          <button type="button" class="chip ${ed.promoteScope === "global" ? "on" : ""}" onclick="bfSetPromoteScope('global')">Global</button>
        </div>
        <button type="button" class="btn btn-primary btn-sm" id="rev-promote-rules-btn" ${(ed.promoteBusy || selectedRuleCount === 0) ? "disabled" : ""} onclick="bfPromoteConsistencyRules()">${ed.promoteBusy ? "Saving…" : `Save ${selectedRuleCount} rule${selectedRuleCount === 1 ? "" : "s"} to Knowledge Base`}</button>
        ${ed.promoteNotice ? `<span class="rev-save-status" id="rev-promote-status">${esc(ed.promoteNotice)}</span>` : ""}
      </div>
    </details>` : ""}
  </div>`;
}
function fmtFindingKindLabel(kind) {
  return String(kind || "note")
    .replace(/^editorial_/, "")
    .replace(/^llm_/, "")
    .replace(/_/g, " ");
}
function buildSegmentFindingsHtml(R, seg) {
  const findings = (seg && seg.findings) || [];
  if (!findings.length) return "";
  const busy = Boolean(R.editorial && R.editorial.busy);
  const blocksById = Object.create(null);
  for (const b of (seg.blocks || [])) blocksById[b.block_id] = b.target_text || "";
  const diffRaw = R.diffRaw || {};
  return `<div class="rev-findings" id="rev-findings">
    ${findings.map(f => {
      const isHigh = f.severity === "error" || f.severity === "high";
      const isEditorial = String(f.kind || "").startsWith("editorial_");
      const hasSugg = Boolean(f.block_id && f.suggested_translation && String(f.suggested_translation).trim());
      const curText = f.block_id ? (blocksById[f.block_id] || "") : "";
      const canDiff = hasSugg && Boolean(curText) && curText !== f.suggested_translation;
      const showRaw = Boolean(f.id && diffRaw[f.id]);
      const suggBodyHtml = (canDiff && !showRaw)
        ? `<div class="rev-finding-diff">${renderWordDiffHtml(curText, f.suggested_translation)}</div>`
        : `<div class="rev-finding-sugg-txt">${esc(f.suggested_translation)}</div>`;
      return `<div class="rev-finding ${isHigh ? "high" : "med"}" data-finding-id="${esc(f.id || "")}">
        <div class="rev-finding-head">
          <span class="badge ${isHigh ? "failed" : "warn"}">${isHigh ? "High" : "Note"}</span>
          <span class="rev-finding-kind">${esc(fmtFindingKindLabel(f.kind))}</span>
          ${f.block_id ? `<span class="rev-block-id" style="margin:0">${esc(f.block_id)}</span>` : ""}
          ${f.reviewer_model ? `<span class="mono" style="font-size:11px;color:var(--faint);margin-left:auto">${esc(f.reviewer_model)}</span>` : ""}
        </div>
        <div class="rev-finding-msg">${esc(f.message || "")}</div>
        ${(f.source_excerpt || f.translation_excerpt) ? `<div class="rev-finding-excerpts">
          ${f.source_excerpt ? `<div><span>Source:</span> ${esc(f.source_excerpt)}</div>` : ""}
          ${f.translation_excerpt ? `<div><span>Current:</span> ${esc(f.translation_excerpt)}</div>` : ""}
        </div>` : ""}
        ${hasSugg ? `<div class="rev-finding-sugg">
          <div class="rev-finding-sugg-head">
            <span class="rev-finding-sugg-lbl">${canDiff && !showRaw ? "Inline redline diff (marker-safe)" : "Suggested marker-safe redline"}</span>
            ${canDiff ? `<button type="button" class="btn btn-subtle btn-sm rev-diff-toggle" data-diff-toggle="${esc(f.id)}" onclick="bfToggleFindingDiff('${esc(f.id)}')">${showRaw ? "Show inline diff" : "Full text"}</button>` : ""}
          </div>
          ${suggBodyHtml}
          <div class="rev-finding-actions">
            <button type="button" class="btn btn-primary btn-sm" data-apply-finding="${esc(f.id)}" ${busy ? "disabled" : ""} onclick="bfApplyEditorialFinding('${esc(f.id)}')">Apply suggestion</button>
            <button type="button" class="btn btn-ghost btn-sm" onclick="bfLoadSuggestionIntoEditor('${esc(seg.segment_id)}','${esc(f.block_id)}','${esc(f.id)}')">Copy into editor</button>
            <button type="button" class="btn btn-subtle btn-sm" ${busy ? "disabled" : ""} onclick="bfDismissEditorialFinding('${esc(f.id)}')">Dismiss</button>
          </div>
        </div>` : (isEditorial && f.id ? `<div class="rev-finding-actions" style="margin-top:8px"><button type="button" class="btn btn-subtle btn-sm" ${busy ? "disabled" : ""} onclick="bfDismissEditorialFinding('${esc(f.id)}')">Dismiss</button></div>` : "")}
      </div>`;
    }).join("")}
  </div>`;
}
function bfToggleFindingDiff(findingId) {
  const R = App.review; if (!R || !findingId) return;
  R.diffRaw = R.diffRaw || {};
  R.diffRaw[findingId] = !R.diffRaw[findingId];
  drawReview(false);
}
function bfEdReviewLanguage(lang) {
  const R = App.review; if (!R || !R.editorial) return;
  R.editorial.reviewLanguage = lang || "English";
  drawReview(false);
}
function bfTogglePromoteRule(idx, checked) {
  const R = App.review; if (!R || !R.editorial || !Array.isArray(R.editorial.ruleDrafts)) return;
  if (R.editorial.ruleDrafts[idx]) R.editorial.ruleDrafts[idx].checked = Boolean(checked);
  const count = R.editorial.ruleDrafts.filter(d => d.checked && d.sourceText.trim() && d.targetText.trim()).length;
  const btn = $("#rev-promote-rules-btn");
  if (btn) {
    btn.disabled = R.editorial.promoteBusy || count === 0;
    btn.textContent = R.editorial.promoteBusy ? "Saving…" : `Save ${count} rule${count === 1 ? "" : "s"} to Knowledge Base`;
  }
}
function bfUpdatePromoteRule(idx, field, val) {
  const R = App.review; if (!R || !R.editorial || !Array.isArray(R.editorial.ruleDrafts)) return;
  if (R.editorial.ruleDrafts[idx]) R.editorial.ruleDrafts[idx][field] = String(val || "");
  const count = R.editorial.ruleDrafts.filter(d => d.checked && d.sourceText.trim() && d.targetText.trim()).length;
  const btn = $("#rev-promote-rules-btn");
  if (btn) {
    btn.disabled = R.editorial.promoteBusy || count === 0;
    btn.textContent = R.editorial.promoteBusy ? "Saving…" : `Save ${count} rule${count === 1 ? "" : "s"} to Knowledge Base`;
  }
}
function bfSetPromoteScope(scope) {
  const R = App.review; if (!R || !R.editorial) return;
  R.editorial.promoteScope = scope === "global" ? "global" : "book";
  const wasOpen = Boolean($("#rev-ed-rules-details") && $("#rev-ed-rules-details").open);
  drawReview(false);
  const details = $("#rev-ed-rules-details");
  if (details && wasOpen) details.open = true;
}
async function bfPromoteConsistencyRules() {
  const R = App.review, id = App.selected;
  if (!R || !R.editorial || !id || !Array.isArray(R.editorial.ruleDrafts)) return;
  const items = R.editorial.ruleDrafts
    .filter(d => d.checked && d.sourceText.trim() && d.targetText.trim())
    .map(d => ({
      target_type: d.targetType || "glossary",
      source_text: d.sourceText.trim(),
      target_text: d.targetText.trim(),
      notes: d.notes || undefined,
    }));
  if (!items.length) return;
  const wasOpen = Boolean($("#rev-ed-rules-details") && $("#rev-ed-rules-details").open);
  R.editorial.promoteBusy = true;
  R.editorial.promoteNotice = "Saving to Knowledge Base…";
  drawReview(false);
  if ($("#rev-ed-rules-details") && wasOpen) $("#rev-ed-rules-details").open = true;
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(id)}/editorial-review/promote-rules`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ scope_kind: R.editorial.promoteScope || "book", items }),
    });
    const body = await r.json().catch(() => ({}));
    if (!r.ok) throw new Error(body.error || "Could not save consistency rules");
    const parts = [];
    if (body.glossary_saved) parts.push(`${body.glossary_saved} glossary term${body.glossary_saved === 1 ? "" : "s"}`);
    if (body.entities_saved) parts.push(`${body.entities_saved} entit${body.entities_saved === 1 ? "y" : "ies"}`);
    const scopeLbl = body.scope_kind === "global" ? "global Knowledge Base" : `book scope (${body.scope_id || "this book"})`;
    R.editorial.promoteNotice = `Saved ${parts.join(" & ") || "rules"} to ${scopeLbl}.`;
    R.notice = R.editorial.promoteNotice;
  } catch (e) {
    R.editorial.promoteNotice = e.message || "Could not save rules";
  } finally {
    if (App.review && App.review.editorial) App.review.editorial.promoteBusy = false;
    drawReview(false);
    if ($("#rev-ed-rules-details") && wasOpen) $("#rev-ed-rules-details").open = true;
  }
}
function bfToggleEditorialDrawer() {
  const R = App.review; if (!R || !R.editorial) return;
  R.editorial.open = !R.editorial.open;
  drawReview(false);
  if (R.editorial.open) loadEditorialModels(R.editorial.provider, false);
}
function bfEdProvider(provId) {
  const R = App.review; if (!R || !R.editorial) return;
  const ed = R.editorial;
  ed.provider = provId;
  ed.modelSearch = "";
  ed.error = "";
  ed.needsKeyPrompt = null;
  const opt = providerOption(provId);
  ed.model = opt.default_model || (opt.models || [])[0] || "";
  drawReview(false);
  loadEditorialModels(provId, false);
}
function bfEdPickModel(modelId) {
  const R = App.review; if (!R || !R.editorial || !modelId) return;
  R.editorial.model = String(modelId).trim();
  const inp = $("#ed-model-id"); if (inp) inp.value = R.editorial.model;
  updateEditorialModelPickerView();
}
function bfEdModelSearch(q) {
  const R = App.review; if (!R || !R.editorial) return;
  R.editorial.modelSearch = String(q || "");
  updateEditorialModelPickerView();
}
function bfEdRefreshModels() {
  const R = App.review; if (!R || !R.editorial) return;
  loadEditorialModels(R.editorial.provider, true);
}
function bfEdReasoning(mode) {
  const R = App.review; if (!R || !R.editorial) return;
  R.editorial.reasoning = mode;
  drawReview(false);
}
function bfEdAutoFix(mode) {
  const R = App.review; if (!R || !R.editorial) return;
  R.editorial.autoFix = mode;
  drawReview(false);
}
function updateEditorialModelPickerView() {
  const R = App.review; if (!R || !R.editorial || !R.editorial.open) return;
  const ed = R.editorial, opt = providerOption(ed.provider), slot = editorialModelsSlot(ed);
  const items = (slot.items && slot.items.length) ? slot.items : fallbackProviderModelItems(ed.provider);
  const filtered = filterProviderModels(items, ed.modelSearch, ed.modelTab);
  const src = $("#ed-model-source"); if (src) src.innerHTML = buildModelPickerStatusHtml(slot, opt);
  const cnt = $("#ed-model-count"); if (cnt) cnt.innerHTML = `<span>Showing ${num(filtered.length)} of ${num(items.length)} models · Selected: <b>${esc(ed.model || "default")}</b></span>`;
  const br = $("#ed-model-browser"); if (br) br.innerHTML = buildEditorialModelCardsHtml(ed, items);
  const ref = $("#ed-model-refresh"); if (ref) { ref.disabled = !!slot.loading; ref.textContent = slot.loading ? "Refreshing…" : "↻ Refresh"; }
}
async function loadEditorialModels(providerId, forceRefresh) {
  const R = App.review; if (!R || !R.editorial) return;
  const ed = R.editorial;
  const provider = providerId || ed.provider;
  if (!provider) return;
  const key = `${provider}\u001f${provider === "openai-compatible" ? (ed.baseUrl || "").trim() : ""}`;
  const existing = App.providerModels[key];
  if (!forceRefresh && existing && (existing.loading || existing.fetched)) {
    updateEditorialModelPickerView();
    return;
  }
  const fallbackItems = (existing && existing.items && existing.items.length) ? existing.items : fallbackProviderModelItems(provider);
  App.providerModels[key] = { loading: true, source: "curated", liveCount: 0, note: "", items: fallbackItems, fetched: false };
  updateEditorialModelPickerView();
  try {
    const payload = { provider, refresh: !!forceRefresh };
    if (provider === "openai-compatible" && ed.baseUrl) payload.base_url = ed.baseUrl;
    if (provider !== "mock" && ed.apiKey) payload.api_key = ed.apiKey;
    const response = await bfFetch("/api/providers/models", {
      method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(payload),
    });
    const data = await response.json().catch(() => ({}));
    if (response.ok && Array.isArray(data.models) && data.models.length) {
      App.providerModels[key] = { loading: false, source: data.source || "live", liveCount: Number(data.live_count || 0), note: data.note || "", items: data.models, fetched: true };
    } else {
      App.providerModels[key] = { loading: false, source: "curated", liveCount: 0, note: data.error || "", items: fallbackItems, fetched: true };
    }
  } catch (e) {
    App.providerModels[key] = { loading: false, source: "curated", liveCount: 0, note: "", items: fallbackItems, fetched: true };
  }
  updateEditorialModelPickerView();
}
async function bfStartEditorialReview() {
  const R = App.review, id = App.selected;
  if (!R || !R.editorial || !id) return;
  const ed = R.editorial;
  const modelEl = $("#ed-model-id"); if (modelEl && modelEl.value.trim()) ed.model = modelEl.value.trim();
  const baseEl = $("#ed-base-url"); if (baseEl) ed.baseUrl = baseEl.value.trim();
  const keyEl = $("#ed-api-key"); if (keyEl) ed.apiKey = keyEl.value;
  ed.starting = true; ed.error = ""; ed.needsKeyPrompt = null;
  drawReview(false);
  try {
    const payload = {
      provider: ed.provider,
      model: ed.model || undefined,
      base_url: ed.baseUrl || undefined,
      api_key: ed.apiKey || undefined,
      reasoning: ed.reasoning || "auto",
      auto_fix: ed.autoFix || "off",
      consistency_pass: ed.consistencyPass !== false,
      review_language: ed.reviewLanguage || "English",
    };
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(id)}/editorial-review`, {
      method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(payload),
    });
    const body = await r.json().catch(() => ({}));
    if (!r.ok) {
      ed.error = body.error || "Could not start editorial review";
      if (body.requires_api_key) ed.needsKeyPrompt = body;
      ed.starting = false;
      drawReview(false);
      return;
    }
    ed.apiKey = "";
    ed.starting = false;
    ed.live = {
      status: "running",
      stage: ed.consistencyPass !== false ? "consistency" : "audit",
      completed_chunks: 0,
      total_chunks: 1,
      findings_so_far: 0,
      provider: body.provider || ed.provider,
      model: body.model || ed.model,
      reasoning: body.reasoning || ed.reasoning,
    };
    await loadProviderStatus();
    drawReview(false);
    pollEditorialReview(id);
  } catch (e) {
    ed.starting = false;
    ed.error = e.message || "Could not start editorial review";
    drawReview(false);
  }
}
async function bfCancelEditorialReview() {
  const id = App.selected; if (!id) return;
  try {
    await bfFetch(`/api/jobs/${encodeURIComponent(id)}/editorial-review/cancel`, { method: "POST" });
  } catch (_) {}
}
async function pollEditorialReview(id) {
  if (App.screen !== "review" || App.selected !== id || !App.review || App.review.jobId !== id) return;
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(id)}/editorial-review`);
    if (!r.ok) return;
    const data = await r.json();
    if (App.screen !== "review" || App.selected !== id || !App.review || App.review.jobId !== id) return;
    const R = App.review;
    R.editorial.live = data.live || null;
    R.editorial.persisted = data.persisted || null;
    if (data.live && data.live.status === "running") {
      const meta = $("#rev-ed-live-meta");
      if (meta) meta.innerHTML = `${esc(editorialLiveProgressText(data.live))} <button type="button" class="btn btn-subtle btn-sm" onclick="bfCancelEditorialReview()" style="margin-left:4px">Cancel</button>`;
      const runBox = $("#rev-ed-running");
      if (runBox) runBox.innerHTML = `<div><b>${esc(editorialLiveProgressText(data.live))}</b> · <span class="mono">${esc(data.live.provider)} / ${esc(data.live.model)}</span></div><button type="button" class="btn btn-ghost btn-sm" onclick="bfCancelEditorialReview()">Cancel review</button>`;
      setTimeout(() => pollEditorialReview(id), 1100);
      return;
    }
    // Finished (completed, failed, or cancelled) — refresh review doc to surface redlines!
    const refreshed = await bfFetch("/api/jobs/" + encodeURIComponent(id) + "/review");
    if (refreshed.ok) R.doc = await refreshed.json();
    if (data.live && data.live.status === "completed") {
      const out = data.live.outcome || {};
      R.editorial.open = false;
      R.notice = `Editorial review complete · ${out.findings_count || 0} finding(s)${out.auto_fixed_blocks ? `, ${out.auto_fixed_blocks} auto-fixed` : ""}.`;
      const stats = docEditorialStats(R.doc);
      if (stats.segmentsWithFindings > 0) {
        R.filter = "editorial";
        const firstIdx = (R.doc.segments || []).findIndex(s => segEditorialFindings(s).length > 0);
        if (firstIdx >= 0) R.idx = firstIdx;
      }
    } else if (data.live && data.live.error) {
      R.editorial.error = data.live.error;
    }
    syncReviewJobMeta(id, R.doc, R.jobMeta);
    drawReview(false);
  } catch (_) {}
}
function bfLoadSuggestionIntoEditor(segmentId, blockId, findingId) {
  const R = App.review; if (!R || !R.doc) return;
  const seg = (R.doc.segments || []).find(s => s.segment_id === segmentId);
  const finding = seg && (seg.findings || []).find(f => f.id === findingId);
  if (!finding || !finding.suggested_translation) return;
  bfReviewDraftInput(segmentId, blockId, finding.suggested_translation);
  const el = $(`#rev-edit-${blockId}`);
  if (el) { el.value = finding.suggested_translation; el.focus(); }
  const status = $("#rev-save-status");
  if (status) status.textContent = "Suggestion copied into editor — click Save & rebuild when ready.";
}
async function bfApplyEditorialFinding(findingId) {
  const R = App.review, id = App.selected;
  if (!R || !id || !findingId) return;
  R.editorial.busy = true;
  const status = $("#rev-save-status");
  if (status) status.textContent = "Applying suggestion and rebuilding EPUB…";
  drawReview(false);
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(id)}/findings/${encodeURIComponent(findingId)}/apply`, { method: "POST" });
    const body = await r.json().catch(() => ({}));
    if (!r.ok) throw new Error(body.error || "Could not apply suggestion");
    if (App.validation) delete App.validation[id];
    if (body.output_path || body.output_sha256 || body.download_url) {
      R.jobMeta = Object.assign({}, R.jobMeta || {}, {
        status: body.job_status || (R.jobMeta && R.jobMeta.status),
        output_path: body.output_path || (R.jobMeta && R.jobMeta.output_path),
        output_exists: body.output_exists != null ? body.output_exists : (R.jobMeta && R.jobMeta.output_exists),
        output_is_draft: body.output_is_draft != null ? body.output_is_draft : (R.jobMeta && R.jobMeta.output_is_draft),
        download_url: body.download_url != null ? body.download_url : (R.jobMeta && R.jobMeta.download_url),
        download_filename: body.download_filename || (R.jobMeta && R.jobMeta.download_filename),
        output_sha256: body.output_sha256 || (R.jobMeta && R.jobMeta.output_sha256),
      });
    }
    const seg = R.doc.segments && R.doc.segments[R.idx];
    if (seg && R.drafts) delete R.drafts[seg.segment_id];
    const refreshed = await bfFetch("/api/jobs/" + encodeURIComponent(id) + "/review");
    if (refreshed.ok) R.doc = await refreshed.json();
    R.notice = `Suggestion applied & EPUB rebuilt (${body.remaining_editorial_findings || 0} redline${body.remaining_editorial_findings === 1 ? "" : "s"} left).`;
    syncReviewJobMeta(id, R.doc, R.jobMeta);
  } catch (e) {
    R.notice = e.message || "Could not apply suggestion";
  } finally {
    if (App.review && App.review.editorial) App.review.editorial.busy = false;
    drawReview(false);
  }
}
async function bfApplyAllHighEditorial() {
  return bfApplyBatchEditorial("high", null);
}
async function bfApplyBatchEditorial(severity, kinds) {
  const R = App.review, id = App.selected;
  if (!R || !id) return;
  R.editorial.busy = true;
  const label = Array.isArray(kinds) && kinds.length
    ? `${kinds.map(fmtFindingKindLabel).join(", ")} fixes`
    : (severity === "high" ? "high-severity fixes" : "safe suggestions");
  const status = $("#rev-save-status");
  if (status) status.textContent = `Applying ${label} and rebuilding EPUB…`;
  drawReview(false);
  try {
    const useHighEndpoint = severity === "high" && (!kinds || !kinds.length);
    const url = useHighEndpoint
      ? `/api/jobs/${encodeURIComponent(id)}/editorial-review/apply-high`
      : `/api/jobs/${encodeURIComponent(id)}/editorial-review/apply-batch`;
    const fetchOpts = useHighEndpoint
      ? { method: "POST" }
      : {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({
            severity: severity || undefined,
            kinds: Array.isArray(kinds) && kinds.length ? kinds : undefined,
          }),
        };
    const r = await bfFetch(url, fetchOpts);
    const body = await r.json().catch(() => ({}));
    if (!r.ok) throw new Error(body.error || `Could not apply ${label}`);
    if (App.validation) delete App.validation[id];
    if (body.output_path || body.output_sha256 || body.download_url) {
      R.jobMeta = Object.assign({}, R.jobMeta || {}, {
        status: body.job_status || (R.jobMeta && R.jobMeta.status),
        output_path: body.output_path || (R.jobMeta && R.jobMeta.output_path),
        output_exists: body.output_exists != null ? body.output_exists : (R.jobMeta && R.jobMeta.output_exists),
        output_is_draft: body.output_is_draft != null ? body.output_is_draft : (R.jobMeta && R.jobMeta.output_is_draft),
        download_url: body.download_url != null ? body.download_url : (R.jobMeta && R.jobMeta.download_url),
        download_filename: body.download_filename || (R.jobMeta && R.jobMeta.download_filename),
        output_sha256: body.output_sha256 || (R.jobMeta && R.jobMeta.output_sha256),
      });
    }
    const refreshed = await bfFetch("/api/jobs/" + encodeURIComponent(id) + "/review");
    if (refreshed.ok) R.doc = await refreshed.json();
    R.notice = `Applied ${body.applied_blocks || 0} fix${body.applied_blocks === 1 ? "" : "es"} across ${body.updated_segments || 0} segment${body.updated_segments === 1 ? "" : "s"} & rebuilt EPUB.`;
    syncReviewJobMeta(id, R.doc, R.jobMeta);
  } catch (e) {
    R.notice = e.message || `Could not apply ${label}`;
  } finally {
    if (App.review && App.review.editorial) App.review.editorial.busy = false;
    drawReview(false);
  }
}
async function bfReviewRevert(toOriginal) {
  const R = App.review, id = App.selected;
  const seg = R && R.doc && R.doc.segments && R.doc.segments[R.idx];
  if (!R || !id || !seg) return;
  R.editorial.busy = true;
  const status = $("#rev-save-status");
  if (status) status.textContent = toOriginal ? "Reverting to model original & rebuilding EPUB…" : "Undoing last edit & rebuilding EPUB…";
  drawReview(false);
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(id)}/segments/${encodeURIComponent(seg.segment_id)}/revert`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ to_original: Boolean(toOriginal) }),
    });
    const body = await r.json().catch(() => ({}));
    if (!r.ok) throw new Error(body.error || "Could not revert segment");
    if (R.drafts) delete R.drafts[seg.segment_id];
    if (App.validation) delete App.validation[id];
    if (body.output_path || body.output_sha256 || body.download_url) {
      R.jobMeta = Object.assign({}, R.jobMeta || {}, {
        status: body.job_status || (R.jobMeta && R.jobMeta.status),
        output_path: body.output_path || (R.jobMeta && R.jobMeta.output_path),
        output_exists: body.output_exists != null ? body.output_exists : (R.jobMeta && R.jobMeta.output_exists),
        output_is_draft: body.output_is_draft != null ? body.output_is_draft : (R.jobMeta && R.jobMeta.output_is_draft),
        download_url: body.download_url != null ? body.download_url : (R.jobMeta && R.jobMeta.download_url),
        download_filename: body.download_filename || (R.jobMeta && R.jobMeta.download_filename),
        output_sha256: body.output_sha256 || (R.jobMeta && R.jobMeta.output_sha256),
      });
    }
    const refreshed = await bfFetch("/api/jobs/" + encodeURIComponent(id) + "/review");
    if (refreshed.ok) R.doc = await refreshed.json();
    R.notice = toOriginal ? "Reverted segment to original model translation & rebuilt EPUB." : "Undid last edit & rebuilt EPUB.";
    syncReviewJobMeta(id, R.doc, R.jobMeta);
  } catch (e) {
    R.notice = e.message || "Could not revert segment";
  } finally {
    if (App.review && App.review.editorial) App.review.editorial.busy = false;
    drawReview(false);
  }
}
async function bfDismissEditorialFinding(findingId) {
  const R = App.review, id = App.selected;
  if (!R || !id || !findingId) return;
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(id)}/findings/${encodeURIComponent(findingId)}/dismiss`, { method: "POST" });
    if (!r.ok) return;
    for (const seg of (R.doc.segments || [])) {
      if (Array.isArray(seg.findings)) seg.findings = seg.findings.filter(f => f.id !== findingId);
    }
    R.notice = "Finding dismissed.";
    drawReview(false);
  } catch (_) {}
}

/* ---------------- Validation ---------------- */
async function renderValidation(stage) {
  const id = App.selected;
  if (!id) { placeholder(stage, "Validation", "EPUBCheck and BookForge structural validators."); return; }
  App.validation = App.validation || {};
  const cached = App.validation[id];
  if (!cached || !cached.output_sha256) return runValidation();
  try {
    const r = await bfFetch("/api/jobs/" + encodeURIComponent(id));
    if (App.screen !== "validation" || App.selected !== id) return;
    if (r.ok) {
      const detail = await r.json();
      if (App.screen !== "validation" || App.selected !== id) return;
      if (detail && detail.output_sha256 && detail.output_sha256 === cached.output_sha256) {
        drawValidation(cached);
        return;
      }
    }
  } catch (_) {}
  delete App.validation[id];
  return runValidation();
}
async function runValidation() {
  const id = App.selected;
  $("#stage").innerHTML = `<div class="wrap"><div class="empty">Running EPUBCheck and structural validators…</div></div>`;
  try {
    const r = await bfFetch("/api/jobs/" + encodeURIComponent(id) + "/validate", { method:"POST" });
    const j = await r.json();
    if (!r.ok) { $("#stage").innerHTML = `<div class="wrap"><div class="empty">${esc(j.error || "Validation could not run.")}</div></div>`; return; }
    (App.validation = App.validation || {})[id] = j;
    if (App.screen === "validation" && App.selected === id) drawValidation(j);
  } catch (e) { $("#stage").innerHTML = `<div class="wrap"><div class="empty">Could not run validation.</div></div>`; }
}
function bfRevalidate() { runValidation(); }
function bfValFilter(f) { App.validationFilter = f; const rep = App.validation && App.validation[App.selected]; if (rep) drawValidation(rep); }
function bfValToggleGroup() { App.validationGroupByRule = !App.validationGroupByRule; const rep = App.validation && App.validation[App.selected]; if (rep) drawValidation(rep); }
function sevRank(s) { return s === "fatal" || s === "error" ? "bad" : s === "warning" ? "warn" : s === "info" ? "info" : "good"; }
function sevGlyph(cls) { return cls === "bad" ? "✗" : cls === "warn" ? "!" : cls === "info" ? "i" : "✓"; }

function classifyValidationMessages(rep) {
  const ec = rep.epubcheck || {}, bf = rep.bookforge_validators || {};
  const baseline = ec.baseline || null;
  const newCounts = new Map();
  if (baseline && Array.isArray(baseline.new_errors)) {
    for (const item of baseline.new_errors) {
      const k = `${item.code || ""}\u001f${item.location || ""}\u001f${item.text || ""}`;
      newCounts.set(k, (newCounts.get(k) || 0) + 1);
    }
  }
  const hasExplicitNewList = Boolean(baseline && Array.isArray(baseline.new_errors) && baseline.new_errors.length > 0);
  const bfMsgs = (bf.messages || []).map(m => ({ ...m, src: "BookForge", preExisting: false }));
  const ecMsgs = (ec.messages || []).map(m => {
    const isErr = m.severity === "error" || m.severity === "fatal";
    let preExisting = false;
    if (isErr && baseline) {
      if (baseline.new_error_count === 0) {
        preExisting = true;
      } else if (hasExplicitNewList) {
        const k = `${m.code || ""}\u001f${m.location || ""}\u001f${m.text || ""}`;
        const rem = newCounts.get(k) || 0;
        if (rem > 0) newCounts.set(k, rem - 1);
        else preExisting = true;
      }
    }
    return { ...m, src: "EPUBCheck", preExisting };
  });
  return [...bfMsgs, ...ecMsgs];
}

function drawValidation(rep) {
  const ec = rep.epubcheck || {}, bf = rep.bookforge_validators || {};
  const msgs = classifyValidationMessages(rep);
  const bfMsgs = msgs.filter(m => m.src === "BookForge");
  const ecMsgs = msgs.filter(m => m.src === "EPUBCheck");
  const bfErrors = bfMsgs.filter(m => m.severity === "error" || m.severity === "fatal").length;
  const ecErrors = ecMsgs.filter(m => m.severity === "error" || m.severity === "fatal").length;
  const baseline = ec.baseline || null;
  const preExistingOnly = ec.status === "pre_existing_errors" && bf.status !== "errors" && bfErrors === 0;
  const blockingErrors = bfErrors + (preExistingOnly ? 0 : (baseline ? baseline.new_error_count : ecErrors));
  const preExistingCount = baseline ? (baseline.pre_existing_error_count || 0) : 0;
  const warnings = msgs.filter(m => m.severity === "warning").length;
  const overall = blockingErrors ? "bad" : warnings ? "warn" : "good";
  const title = blockingErrors ? "Validation failed"
    : (preExistingOnly && warnings) ? `Passed with ${warnings} warning${warnings === 1 ? "" : "s"} (0 new EPUBCheck regressions)`
    : preExistingOnly ? "Passed (0 new EPUBCheck regressions)"
    : warnings ? `Passed with ${warnings} warning${warnings === 1 ? "" : "s"}`
    : "Passed";
  const ecUnavailable = ec.status === "unavailable";
  const ecStatusLabel = preExistingOnly ? "0 new regressions (pre-existing source errors only)" : (ec.status || "-");
  const sub = ec.ran ? `EPUBCheck ${esc(ec.version || "")} · ${esc(ecStatusLabel)}. BookForge validators: ${esc(bf.status || "-")}.`
    : `EPUBCheck not run. BookForge validators: ${esc(bf.status || "-")}.`;
  const validatedAt = rep.validated_at_ms ? ` · Validated ${esc(new Date(rep.validated_at_ms).toLocaleString())}` : "";
  const outputMeta = rep.output_path
    ? `<div class="s" title="${esc(rep.output_path)}">Output: ${esc(baseFilename(rep.output_path) || rep.output_path)}${validatedAt}</div>`
    : (validatedAt ? `<div class="s">${validatedAt.slice(3)}</div>` : "");
  const dlBtn = rep.download_url
    ? `<a class="btn btn-primary" id="val-download-epub" href="${esc(rep.download_url)}" download="${esc(rep.download_filename || "book.epub")}">${rep.output_is_draft ? "Download draft EPUB" : "Download EPUB"}</a>`
    : "";
  const note = ecUnavailable
    ? `<div class="val-note">EPUBCheck is unavailable — install <b>epubcheck</b> on PATH or set <b>BOOKFORGE_EPUBCHECK</b> to include the reader-compatibility pass. BookForge's own structural validators still ran.</div>`
    : (preExistingOnly && baseline)
      ? `<div class="val-note good">0 new EPUBCheck regressions introduced. All ${esc(baseline.pre_existing_error_count)} EPUBCheck error${baseline.pre_existing_error_count === 1 ? "" : "s"} below already existed in the source EPUB. BookForge's structural validators passed.</div>`
      : (baseline && baseline.new_error_count > 0)
        ? `<div class="val-note bad">${esc(baseline.new_error_count)} new EPUBCheck regression${baseline.new_error_count === 1 ? "" : "s"} detected (${esc(baseline.pre_existing_error_count)} pre-existing error${baseline.pre_existing_error_count === 1 ? "" : "s"} in source EPUB).</div>`
        : "";

  const vf = App.validationFilter || "all";
  const newOnlyCount = msgs.filter(m => !m.preExisting && (m.severity === "error" || m.severity === "fatal")).length;
  const preListCount = msgs.filter(m => m.preExisting).length;
  const filtered = msgs.filter(m => {
    if (vf === "new") return !m.preExisting && (m.severity === "error" || m.severity === "fatal");
    if (vf === "preexisting") return m.preExisting;
    if (vf === "warnings") return m.severity === "warning";
    if (vf === "bookforge") return m.src === "BookForge";
    return true;
  });

  let rows;
  if (!filtered.length) {
    rows = `<div class="val-item"><span class="val-dot good">✓</span><div class="m"><div class="mt">No issues in this view.</div></div></div>`;
  } else if (App.validationGroupByRule && filtered.length > 8) {
    const groups = [];
    const byKey = new Map();
    for (const m of filtered) {
      const gk = `${m.src}\u001f${m.code || ""}\u001f${m.preExisting ? "pre" : "new"}\u001f${m.severity || ""}\u001f${m.text || ""}`;
      let g = byKey.get(gk);
      if (!g) { g = { sample: m, items: [] }; byKey.set(gk, g); groups.push(g); }
      g.items.push(m);
    }
    rows = groups.map(g => {
      const m = g.sample;
      const cls = m.preExisting ? "info" : sevRank(m.severity);
      const pill = m.preExisting ? `<span class="badge">Pre-existing</span>` : (sevRank(m.severity) === "bad" ? `<span class="badge failed">New regression</span>` : "");
      if (g.items.length === 1) {
        return `<div class="val-item ${m.preExisting ? "preexisting" : ""}"><span class="val-dot ${cls}">${m.preExisting ? "·" : sevGlyph(cls)}</span>
          <div class="m"><div class="mt"><span>${esc(m.text || m.code || "message")}</span>${pill}</div>
            <div class="ml">${esc(m.src)} · ${esc(m.code || "")}${m.location ? " · " + esc(m.location) : ""}</div></div></div>`;
      }
      return `<details class="val-group" ${m.preExisting ? "" : "open"}>
        <summary>
          <span class="val-dot ${cls}">${m.preExisting ? "·" : sevGlyph(cls)}</span>
          <div class="m" style="flex:1;min-width:0">
            <div class="mt"><span>${esc(m.text || m.code || "message")}</span>${pill}<span class="badge info">${g.items.length} occurrences</span></div>
            <div class="ml">${esc(m.src)} · ${esc(m.code || "rule")} · click to inspect affected files</div>
          </div>
        </summary>
        <div class="val-group-body">${g.items.map(it => `<div class="val-group-loc">${esc(it.location || it.code || "book")}</div>`).join("")}</div>
      </details>`;
    }).join("");
  } else {
    rows = filtered.map(m => {
      const cls = m.preExisting ? "info" : sevRank(m.severity);
      const pill = m.preExisting ? `<span class="badge">Pre-existing</span>` : (baseline && sevRank(m.severity) === "bad" ? `<span class="badge failed">New regression</span>` : "");
      return `<div class="val-item ${m.preExisting ? "preexisting" : ""}"><span class="val-dot ${cls}">${m.preExisting ? "·" : sevGlyph(cls)}</span>
        <div class="m"><div class="mt"><span>${esc(m.text || m.code || "message")}</span>${pill}</div>
          <div class="ml">${esc(m.src)} · ${esc(m.code || "")}${m.location ? " · " + esc(m.location) : ""}</div></div></div>`;
    }).join("");
  }

  const filterChips = [
    ["all", `All (${msgs.length})`],
    ...(baseline ? [["new", `New errors (${newOnlyCount})`], ["preexisting", `Pre-existing (${preListCount})`]] : []),
    ["warnings", `Warnings (${warnings})`],
    ["bookforge", `BookForge (${bfMsgs.length})`],
  ];

  $("#stage").innerHTML = `<div class="wrap">
    <div class="val-hero">
      <div class="val-icon ${overall}">${overall === "bad" ? "✗" : overall === "warn" ? "!" : "✓"}</div>
      <div class="h"><div class="t">${title}</div><div class="s">${sub}</div>${outputMeta}</div>
      <div class="val-hero-actions">${dlBtn}<button type="button" class="btn btn-ghost" onclick="bfRevalidate()">Re-run check</button></div>
    </div>
    ${note}
    <div class="val-stats">
      <div class="val-stat"><div class="v ${blockingErrors ? "bad" : "good"}">${blockingErrors}</div><div class="l">${baseline ? "New errors" : "Errors"}</div></div>
      ${baseline ? `<div class="val-stat"><div class="v">${preExistingCount}</div><div class="l">Pre-existing source errors</div></div>` : ""}
      <div class="val-stat"><div class="v ${warnings ? "warn" : "good"}">${warnings}</div><div class="l">Warnings</div></div>
      <div class="val-stat"><div class="v">${bf.xml_valid ? "OK" : "—"}</div><div class="l">Structure${bf.files_checked != null ? " · " + bf.files_checked + " files" : ""}</div></div>
    </div>
    <div class="val-toolbar">
      <div class="chips" style="margin-top:0">${filterChips.map(([k, l]) => `<button type="button" class="chip ${vf === k ? "on" : ""}" aria-pressed="${vf === k ? "true" : "false"}" onclick="bfValFilter('${k}')">${esc(l)}</button>`).join("")}</div>
      ${filtered.length > 8 ? `<button type="button" class="btn btn-ghost btn-sm" onclick="bfValToggleGroup()">${App.validationGroupByRule ? "Show flat list" : "Group by rule"}</button>` : ""}
    </div>
    <div class="val-list">${rows}</div>
  </div>`;
}

/* ---------------- Glossary ---------------- */
const GL_CATEGORIES = ["person","place","object","invented","style","phrase","other"];
function renderGlossary(stage) {
  if (!App.glossary) {
    const langs = App.options.languages || [];
    const to = langs.includes("Italian") ? "Italian" : (langs.find(l => l !== "English") || "Italian");
    App.glossary = { from: "English", to, terms: [] };
  }
  const g = App.glossary;
  const langOpts = (App.options.languages || []).map(l => `<option value="${esc(l)}">`).join("");
  stage.innerHTML = `<div class="wrap">
    <div class="pagehead"><div><h1>Glossary</h1><p>Lock recurring terms, names, and idioms to fixed translations across every chapter.</p></div></div>
    <div class="kb-card">
      <div class="kb-card-head"><span class="kb-card-title">Language pair &amp; new term</span></div>
      <div class="gl-langs">
        <div><label class="field-label" for="gl_from">From</label><input class="inp" id="gl_from" list="gllangs" value="${esc(g.from)}"></div>
        <span style="padding-bottom:10px;color:var(--faint)" aria-hidden="true">→</span>
        <div><label class="field-label" for="gl_to">Into</label><input class="inp" id="gl_to" list="gllangs" value="${esc(g.to)}"></div>
        <button type="button" class="btn btn-ghost" onclick="bfGlossaryReload()">Load pair</button>
      </div>
      <div class="kb-form-grid">
        <div><label class="field-label" for="gl_src">Source term</label><input class="inp" id="gl_src" placeholder="e.g. the Grange"></div>
        <div><label class="field-label" for="gl_tgt">Locked translation</label><input class="inp" id="gl_tgt" placeholder="e.g. la Grange"></div>
        <div><label class="field-label" for="gl_cat">Category</label><select class="inp" id="gl_cat">${GL_CATEGORIES.map(c => `<option value="${c}">${c}</option>`).join("")}</select></div>
        <div><button type="button" class="btn btn-primary" style="width:100%" onclick="bfGlossaryAdd()">Add term</button></div>
      </div>
      <div class="gl-status" id="gl_status" style="margin-top:10px;margin-bottom:0"></div>
    </div>
    <datalist id="gllangs">${langOpts}</datalist>
    <div class="kb-toolbar">
      <p class="sectlabel" style="margin:0">Stored terms</p>
      <div class="kb-search"><input class="inp" type="search" aria-label="Filter glossary terms" placeholder="Filter terms…" value="${esc(App.glossaryQuery || "")}" oninput="App.glossaryQuery=this.value;drawGlossaryTable()"></div>
    </div>
    <div class="gl-table kb-glossary" id="gl_table"><div class="empty" style="margin:24px auto">Loading…</div></div>
  </div>`;
  loadGlossary();
}
async function loadGlossary() {
  const g = App.glossary;
  const q = `?source=${encodeURIComponent(g.from)}&target=${encodeURIComponent(g.to)}&scope=global`;
  let terms = [];
  try { terms = await (await bfFetch("/api/glossary" + q)).json(); } catch (e) { terms = []; }
  g.terms = Array.isArray(terms) ? terms : [];
  drawGlossaryTable();
}
function drawGlossaryTable() {
  const g = App.glossary, box = $("#gl_table"); if (!box) return;
  const q = (App.glossaryQuery || "").trim().toLowerCase();
  const visible = g.terms.filter(t => !q || `${t.source} ${t.target} ${t.category || ""}`.toLowerCase().includes(q));
  if (!g.terms.length) { box.innerHTML = `<div class="empty" style="margin:26px auto">No terms saved for ${esc(g.from)} → ${esc(g.to)} yet.</div>`; return; }
  if (!visible.length) { box.innerHTML = `<div class="empty" style="margin:26px auto">No matching glossary terms.</div>`; return; }
  const rows = visible.map(t => `<div class="gl-row">
    <div class="gl-c s">${esc(t.source)}</div>
    <div class="gl-c t">${esc(t.target)}</div>
    <div class="gl-c cat">${esc(t.category || "—")}</div>
    <div class="gl-c x"><button type="button" class="row-action danger" aria-label="Remove ${esc(t.source)}" title="Remove" onclick="bfGlossaryRemove(${Number(t.id)})">×</button></div>
  </div>`).join("");
  box.innerHTML = `<div class="gl-head"><div>Source</div><div>Translation</div><div>Category</div><div></div></div>${rows}
    <div class="gl-foot">${visible.length} of ${g.terms.length} term${g.terms.length === 1 ? "" : "s"} · global scope · ${esc(g.from)} → ${esc(g.to)}</div>`;
}
function bfGlossaryReload() {
  const f = $("#gl_from"), t = $("#gl_to");
  if (f) App.glossary.from = f.value.trim() || "English";
  if (t) App.glossary.to = t.value.trim() || "Italian";
  loadGlossary();
}
async function bfGlossaryAdd() {
  const g = App.glossary, status = $("#gl_status");
  const source = $("#gl_src").value.trim(), target = $("#gl_tgt").value.trim(), category = $("#gl_cat").value;
  if (!source || !target) { status.textContent = "Enter both a source term and its translation."; return; }
  status.textContent = "Saving…";
  try {
    const r = await bfFetch("/api/glossary", {
      method:"POST", headers:{"content-type":"application/json"},
      body:JSON.stringify({ source, target, category, scope:"global", source_language:g.from, target_language:g.to, always_active:true }),
    });
    const j = await r.json();
    if (!r.ok) { status.textContent = j.error || "Could not add term."; return; }
    status.textContent = ""; $("#gl_src").value = ""; $("#gl_tgt").value = "";
    loadGlossary();
  } catch (e) { status.textContent = "Could not add term."; }
}
async function bfGlossaryRemove(id) {
  try { await bfFetch("/api/glossary/" + id, { method:"DELETE" }); loadGlossary(); } catch (e) {}
}

/* ---------------- Style sheets (store CRUD parity with `bookforge style`) ---------------- */
const STYLE_SCOPE_KINDS = [["global","Global"],["series","Series"],["book","Book"]];
const GL_GENDERS = ["", "m", "f", "n"];
function freshStyleEditor(language) {
  return { targetLanguage: language || "Italian", scope: "global", scopeId: "", content: "", editing: null };
}
function styleContentTemplate(editor) {
  const lines = [
    "[meta]",
    "schema_version = 1",
    `target_language = "${editor.targetLanguage || "Italian"}"`,
    "",
    "[meta.scope]",
    `kind = "${editor.scope || "global"}"`,
  ];
  if (editor.scope !== "global" && editor.scopeId) lines.push(`id = "${editor.scopeId}"`);
  lines.push("", "[register]", "# formality = \"literary\"", "", "[voice]", "# tone = \"measured and idiomatic\"", "", "[do_not]", "# avoid = []", "");
  return lines.join("\n");
}
function bfStyleInsertTemplate() {
  syncStyleEditor();
  App.styles.editor.content = styleContentTemplate(App.styles.editor);
  const el = $("#st_content");
  if (el) { el.value = App.styles.editor.content; el.focus(); }
}
function renderStyles(stage) {
  if (!App.styles) App.styles = { editor: null, items: [] };
  if (!App.styles.editor) App.styles.editor = freshStyleEditor(App.options.languages?.includes("Italian") ? "Italian" : undefined);
  const ed = App.styles.editor;
  stage.innerHTML = `<div class="wrap">
    <div class="pagehead"><div><h1>Style sheets</h1><p>Per-language register, voice, and do-not rules folded into every translation run for that language.</p></div></div>
    <div class="kb-card">
      <div class="kb-card-head">
        <span class="kb-card-title">${ed.editing ? `Editing style sheet #${esc(String(ed.editing))}` : "New style sheet"}</span>
        <button type="button" class="btn btn-ghost btn-sm" onclick="bfStyleInsertTemplate()">Insert starter TOML template</button>
      </div>
      <div class="kb-form-grid" style="margin-bottom:12px">
        <div><label class="field-label" for="st_target">Target language</label><input class="inp" id="st_target" list="langopts" placeholder="e.g. Italian" value="${esc(ed.targetLanguage)}"></div>
        <div><label class="field-label" for="st_scope">Scope</label><select class="inp" id="st_scope" onchange="bfStylePickScope(this.value)" ${ed.editing ? "disabled" : ""}>${STYLE_SCOPE_KINDS.map(([k, l]) => `<option value="${k}" ${ed.scope === k ? "selected" : ""}>${l}</option>`).join("")}</select></div>
        ${ed.scope !== "global" ? `<div><label class="field-label" for="st_scope_id">${ed.scope === "book" ? "Book ID" : "Series ID"}</label><input class="inp" id="st_scope_id" placeholder="Required scope identifier" value="${esc(ed.scopeId)}" ${ed.editing ? "disabled" : ""}></div>` : ""}
      </div>
      <div>
        <label class="field-label" for="st_content">Style TOML</label>
        <textarea class="inp toml-editor" id="st_content" rows="8" spellcheck="false" placeholder="[meta]&#10;schema_version = 1&#10;target_language = &quot;Italian&quot;">${esc(ed.content)}</textarea>
      </div>
      <div class="kb-form-foot">
        <span class="gl-status" id="st_status" style="margin:0"></span>
        <div style="display:flex;gap:8px;flex-wrap:wrap">
          ${ed.editing ? `<button type="button" class="btn btn-ghost" onclick="bfStyleCancelEdit()">Cancel</button><button type="button" class="btn btn-primary" onclick="bfStyleSave()">Save changes</button>`
            : `<button type="button" class="btn btn-primary" onclick="bfStyleAdd()">Add sheet</button>`}
        </div>
      </div>
    </div>
    <datalist id="langopts">${(App.options.languages || []).map(l => `<option value="${esc(l)}">`).join("")}</datalist>
    <div class="kb-toolbar">
      <p class="sectlabel" style="margin:0">Stored style sheets</p>
      <div class="kb-search"><input class="inp" type="search" aria-label="Filter style sheets" placeholder="Filter by language or scope…" value="${esc(App.stylesQuery || "")}" oninput="App.stylesQuery=this.value;drawStylesTable()"></div>
    </div>
    <div class="gl-table kb-styles" id="st_table"><div class="empty" style="margin:24px auto">Loading…</div></div>
  </div>`;
  loadStyles();
}
async function loadStyles() {
  let items = [];
  try { items = await (await bfFetch("/api/styles")).json(); } catch (e) {}
  App.styles.items = Array.isArray(items) ? items : [];
  drawStylesTable();
}
function drawStylesTable() {
  const st = App.styles, box = $("#st_table"); if (!box) return;
  const q = (App.stylesQuery || "").trim().toLowerCase();
  const visible = st.items.filter(t => !q || `${t.id} ${t.target_language} ${t.scope || ""} ${t.scope_id || ""}`.toLowerCase().includes(q));
  if (!st.items.length) { box.innerHTML = `<div class="empty" style="margin:26px auto">No style sheets stored yet.</div>`; return; }
  if (!visible.length) { box.innerHTML = `<div class="empty" style="margin:26px auto">No matching style sheets.</div>`; return; }
  const rows = visible.map(t => `<div class="gl-row">
    <div class="gl-c s mono">#${esc(String(t.id))}</div>
    <div class="gl-c t">${esc(t.target_language)}</div>
    <div class="gl-c cat">${esc(t.scope || "global")}${t.scope_id ? ` · ${esc(t.scope_id)}` : ""}</div>
    <div class="gl-c cat mono" title="${esc(t.fingerprint || "")}">${esc(shorten(t.fingerprint || "—", 12))}</div>
    <div class="gl-c x">
      <button type="button" class="row-action" aria-label="Edit style #${Number(t.id)}" title="Edit" onclick="bfStyleEdit(${Number(t.id)})">✎</button>
      <button type="button" class="row-action danger" aria-label="Delete style #${Number(t.id)}" title="Delete" onclick="bfStyleRemove(${Number(t.id)})">×</button>
    </div>
  </div>`).join("");
  box.innerHTML = `<div class="gl-head"><div>ID</div><div>Target</div><div>Scope</div><div>Fingerprint</div><div></div></div>${rows}
    <div class="gl-foot">${visible.length} of ${st.items.length} sheet${st.items.length === 1 ? "" : "s"} stored</div>`;
}
function syncStyleEditor() {
  const ed = App.styles.editor; if (!ed) return;
  const target = $("#st_target"); if (target) ed.targetLanguage = target.value.trim();
  const scope = $("#st_scope"); if (scope) ed.scope = scope.value;
  const scopeId = $("#st_scope_id"); if (scopeId) ed.scopeId = scopeId.value.trim(); else if (ed.scope === "global") ed.scopeId = "";
  const content = $("#st_content"); if (content) ed.content = content.value;
}
function bfStylePickScope(kind) {
  syncStyleEditor(); const ed = App.styles.editor; ed.scope = kind;
  if (!ed.content.trim()) ed.content = styleContentTemplate(ed);
  else if (kind !== "global" && !ed.scopeId) ed.content = ed.content.replace(/^\s*kind\s*=\s*"global"\s*$/m, `kind = "${kind}"`);
  renderStyles($("#stage"));
}
function bfStyleCancelEdit() { App.styles.editor = freshStyleEditor(); renderStyles($("#stage")); }
function bfStyleStartEdit(item) {
  App.styles.editor = {
    targetLanguage: item.target_language, scope: item.scope || "global",
    scopeId: item.scope_id || "", content: item.content_toml || "", editing: item.id,
  };
  renderStyles($("#stage"));
}
async function bfStyleEdit(id) {
  const item = (App.styles.items || []).find(row => Number(row.id) === id); if (!item) return;
  if (!item.content_toml) {
    try {
      const response = await bfFetch(`/api/styles/${id}`);
      if (response.ok) Object.assign(item, await response.json());
    } catch (e) {}
  }
  bfStyleStartEdit(item);
}
function stylePayloadFromForm() {
  syncStyleEditor();
  const ed = App.styles.editor;
  const payload = { target_language: ed.targetLanguage, content_toml: ed.content, scope: ed.scope };
  if (ed.scope !== "global") payload.scope_id = ed.scopeId;
  return payload;
}
async function bfStyleAdd() {
  const status = $("#st_status"), payload = stylePayloadFromForm();
  if (!payload.target_language) { status.textContent = "Choose a target language."; return; }
  if (!payload.content_toml.trim()) { status.textContent = "Paste TOML content or click Insert starter TOML template."; return; }
  status.textContent = "Saving…";
  try {
    const r = await bfFetch("/api/styles", { method:"POST", headers:{"content-type":"application/json"}, body:JSON.stringify(payload) });
    const j = await r.json();
    if (!r.ok) { status.textContent = j.error || "Could not save style sheet."; return; }
    App.styles.editor = freshStyleEditor(payload.target_language);
    renderStyles($("#stage"));
  } catch (e) { status.textContent = "Could not save style sheet."; }
}
async function bfStyleSave() {
  const ed = App.styles.editor, status = $("#st_status");
  if (!ed || !ed.editing) return;
  const payload = stylePayloadFromForm();
  if (!payload.content_toml.trim()) { status.textContent = "TOML content is required."; return; }
  status.textContent = "Saving…";
  try {
    const body = { content_toml: payload.content_toml };
    if (payload.target_language) body.target_language = payload.target_language;
    const r = await bfFetch(`/api/styles/${encodeURIComponent(ed.editing)}`, { method:"PUT", headers:{"content-type":"application/json"}, body:JSON.stringify(body) });
    const j = await r.json();
    if (!r.ok) { status.textContent = j.error || "Could not save style sheet."; return; }
    App.styles.editor = freshStyleEditor(payload.target_language);
    renderStyles($("#stage"));
  } catch (e) { status.textContent = "Could not save style sheet."; }
}
async function bfStyleRemove(id) {
  const status = $("#st_status"); if (status) status.textContent = "Deleting…";
  try {
    const r = await bfFetch(`/api/styles/${id}`, { method:"DELETE" });
    const j = await r.json().catch(() => ({}));
    if (!r.ok) { status.textContent = j.error || "Delete failed."; return; }
    if (status) status.textContent = "";
    loadStyles();
  } catch (e) { if (status) status.textContent = "Delete failed."; }
}

/* ---------------- Entities (store CRUD parity with `bookforge entities`) ---------------- */
function freshEntityEditor() {
  const langs = App.options.languages || [];
  return {
    editing: null, scope: "global", scopeId: "",
    source: "", target: "", gender: "", role: "", notes: "",
    sourceLang: langs.includes("English") ? "English" : "",
    targetLang: langs.includes("Italian") ? "Italian" : "",
  };
}
function syncEntityEditor() {
  const ed = App.entities && App.entities.editor; if (!ed) return;
  const val = sel => { const el = $(sel); return el ? el.value : null; };
  if (val("#en_source") !== null) ed.source = val("#en_source");
  if (val("#en_target") !== null) ed.target = val("#en_target");
  if (val("#en_gender") !== null) ed.gender = val("#en_gender");
  if (val("#en_role") !== null) ed.role = val("#en_role");
  if (val("#en_notes") !== null) ed.notes = val("#en_notes");
  if (val("#en_source_lang") !== null) ed.sourceLang = val("#en_source_lang");
  if (val("#en_target_lang") !== null) ed.targetLang = val("#en_target_lang");
  if (val("#en_scope") !== null) ed.scope = val("#en_scope");
  if (val("#en_scope_id") !== null) ed.scopeId = val("#en_scope_id");
  else if (ed.scope === "global") ed.scopeId = "";
}
function bfEntityPickScope(kind) {
  syncEntityEditor();
  App.entities.editor.scope = kind;
  if (kind === "global") App.entities.editor.scopeId = "";
  renderEntities($("#stage"));
}
function renderEntities(stage) {
  if (!App.entities) App.entities = { editor: freshEntityEditor(), items: [] };
  const ed = App.entities.editor;
  const langOpts = (App.options.languages || []).map(l => `<option value="${esc(l)}">`).join("");
  stage.innerHTML = `<div class="wrap">
    <div class="pagehead"><div><h1>Entities</h1><p>Keep recurring characters, places, grammatical gender, and roles consistent across chapters and series.</p></div></div>
    <div class="kb-card">
      <div class="kb-card-head"><span class="kb-card-title">${ed.editing ? `Editing entity #${esc(String(ed.editing))}` : "New entity"}</span></div>
      <div class="kb-form-grid">
        <div><label class="field-label" for="en_source">Source name</label><input class="inp" id="en_source" placeholder="e.g. Frodo Baggins" value="${esc(ed.source || "")}" ${ed.editing ? "disabled" : ""}></div>
        <div><label class="field-label" for="en_target">Rendered name</label><input class="inp" id="en_target" placeholder="e.g. Frodo Baggins" value="${esc(ed.target || "")}"></div>
        <div><label class="field-label" for="en_gender">Gender</label><select class="inp" id="en_gender"><option value="">Unspecified</option>${GL_GENDERS.filter(Boolean).map(g => `<option value="${g}" ${ed.gender === g ? "selected" : ""}>${g}</option>`).join("")}</select></div>
        <div><label class="field-label" for="en_role">Role (optional)</label><input class="inp" id="en_role" placeholder="e.g. protagonist" value="${esc(ed.role || "")}"></div>
        <div><label class="field-label" for="en_source_lang">Source language</label><input class="inp" id="en_source_lang" list="entlangs" placeholder="Source language" value="${esc(ed.sourceLang || "")}" ${ed.editing ? "disabled" : ""}></div>
        <div><label class="field-label" for="en_target_lang">Target language</label><input class="inp" id="en_target_lang" list="entlangs" placeholder="Target language" value="${esc(ed.targetLang || "")}" ${ed.editing ? "disabled" : ""}></div>
        <div><label class="field-label" for="en_scope">Scope</label><select class="inp" id="en_scope" onchange="bfEntityPickScope(this.value)" ${ed.editing ? "disabled" : ""}>${STYLE_SCOPE_KINDS.map(([k, l]) => `<option value="${k}" ${ed.scope === k ? "selected" : ""}>${l}</option>`).join("")}</select></div>
        ${ed.scope !== "global" ? `<div><label class="field-label" for="en_scope_id">${ed.scope === "book" ? "Book ID" : "Series ID"}</label><input class="inp" id="en_scope_id" placeholder="Required scope identifier" value="${esc(ed.scopeId || "")}" ${ed.editing ? "disabled" : ""}></div>` : ""}
      </div>
      <div style="margin-top:12px">
        <label class="field-label" for="en_notes">Notes (optional)</label>
        <input class="inp" id="en_notes" placeholder="Pronunciation, honorifics, or disambiguation notes" value="${esc(ed.notes || "")}">
      </div>
      <div class="kb-form-foot">
        <span class="gl-status" id="en_status" style="margin:0"></span>
        <div style="display:flex;gap:8px;flex-wrap:wrap">
          ${ed.editing ? `<button type="button" class="btn btn-ghost" onclick="bfEntityCancelEdit()">Cancel</button><button type="button" class="btn btn-primary" onclick="bfEntitySave()">Save changes</button>`
            : `<button type="button" class="btn btn-primary" onclick="bfEntityAdd()">Add entity</button>`}
        </div>
      </div>
    </div>
    <datalist id="entlangs">${langOpts}</datalist>
    <div class="kb-toolbar">
      <p class="sectlabel" style="margin:0">Stored entities</p>
      <div class="kb-search"><input class="inp" type="search" aria-label="Filter entities" placeholder="Filter by name, role, or language…" value="${esc(App.entitiesQuery || "")}" oninput="App.entitiesQuery=this.value;drawEntitiesTable()"></div>
    </div>
    <div class="gl-table kb-entities" id="en_table"><div class="empty" style="margin:24px auto">Loading…</div></div>
  </div>`;
  loadEntities();
}
async function loadEntities() {
  let items = [];
  try { items = await (await bfFetch("/api/entities")).json(); } catch (e) {}
  App.entities.items = Array.isArray(items) ? items : [];
  drawEntitiesTable();
}
function drawEntitiesTable() {
  const en = App.entities, box = $("#en_table"); if (!box) return;
  const q = (App.entitiesQuery || "").trim().toLowerCase();
  const visible = en.items.filter(t => !q || `${t.source} ${t.target} ${t.role || ""} ${t.source_language} ${t.target_language}`.toLowerCase().includes(q));
  if (!en.items.length) { box.innerHTML = `<div class="empty" style="margin:26px auto">No entities stored yet.</div>`; return; }
  if (!visible.length) { box.innerHTML = `<div class="empty" style="margin:26px auto">No matching entities.</div>`; return; }
  const rows = visible.map(t => `<div class="gl-row">
    <div class="gl-c s mono">#${esc(String(t.id))}</div>
    <div class="gl-c s">${esc(t.source)}</div>
    <div class="gl-c t">${esc(t.target)}</div>
    <div class="gl-c cat">${esc([t.gender, t.role].filter(Boolean).join(" · ") || "—")}</div>
    <div class="gl-c cat">${esc(t.source_language)} → ${esc(t.target_language)}</div>
    <div class="gl-c x">
      <button type="button" class="row-action" aria-label="Edit entity ${esc(t.source)}" title="Edit" onclick="bfEntityEdit(${Number(t.id)})">✎</button>
      <button type="button" class="row-action danger" aria-label="Delete entity ${esc(t.source)}" title="Delete" onclick="bfEntityRemove(${Number(t.id)})">×</button>
    </div>
  </div>`).join("");
  box.innerHTML = `<div class="gl-head"><div>ID</div><div>Source</div><div>Rendered</div><div>Gender · Role</div><div>Languages</div><div></div></div>${rows}
    <div class="gl-foot">${visible.length} of ${en.items.length} entit${en.items.length === 1 ? "y" : "ies"} stored</div>`;
}
function entityEditorOpen(id) {
  const item = (App.entities.items || []).find(row => Number(row.id) === Number(id));
  if (!item) return false;
  App.entities.editor = {
    editing: id, scope: item.scope || "global", scopeId: item.scope_id || "",
    source: item.source || "", target: item.target || "",
    gender: item.gender || "", role: item.role || "", notes: item.notes || "",
    sourceLang: item.source_language || "", targetLang: item.target_language || "",
  };
  renderEntities($("#stage"));
  return true;
}
function bfEntityEdit(id) { if (!entityEditorOpen(id)) { const status = $("#en_status"); if (status) status.textContent = "reloading…"; loadEntities().then(() => entityEditorOpen(id)); } }
function bfEntityCancelEdit() { App.entities.editor = freshEntityEditor(); renderEntities($("#stage")); }
function entityPayloadFromForm(requireIdentity) {
  const value = sel => { const el = $(sel); return el ? el.value.trim() : ""; };
  const payload = {
    target_name: value("#en_target"),
    gender: value("#en_gender") || null,
    role: value("#en_role") || null,
    notes: value("#en_notes") || null,
  };
  if (requireIdentity) {
    payload.source_name = value("#en_source");
    payload.source_language = value("#en_source_lang");
    payload.target_language = value("#en_target_lang");
    payload.scope = $("#en_scope") ? $("#en_scope").value : "global";
    if (payload.scope !== "global") payload.scope_id = value("#en_scope_id");
  }
  return payload;
}
async function bfEntityAdd() {
  const status = $("#en_status"), payload = entityPayloadFromForm(true);
  if (!payload.source_name || !payload.target_name) { status.textContent = "Enter both source and rendered names."; return; }
  if (!payload.source_language || !payload.target_language) { status.textContent = "Enter the language pair."; return; }
  if (payload.scope !== "global" && !payload.scope_id) { status.textContent = `${payload.scope} scope needs an ID.`; return; }
  status.textContent = "Saving…";
  try {
    const r = await bfFetch("/api/entities", { method:"POST", headers:{"content-type":"application/json"}, body:JSON.stringify(payload) });
    const j = await r.json();
    if (!r.ok) { status.textContent = j.error || "Could not save entity."; return; }
    App.entities.editor = freshEntityEditor();
    renderEntities($("#stage"));
  } catch (e) { status.textContent = "Could not save entity."; }
}
async function bfEntitySave() {
  const ed = App.entities.editor, status = $("#en_status");
  if (!ed || !ed.editing) return;
  const payload = entityPayloadFromForm(false);
  if (!payload.target_name) { status.textContent = "The rendered name is required."; return; }
  status.textContent = "Saving…";
  try {
    const r = await bfFetch(`/api/entities/${encodeURIComponent(ed.editing)}`, { method:"PUT", headers:{"content-type":"application/json"}, body:JSON.stringify(payload) });
    const j = await r.json();
    if (!r.ok) { status.textContent = j.error || "Could not save entity."; return; }
    App.entities.editor = freshEntityEditor();
    renderEntities($("#stage"));
  } catch (e) { status.textContent = "Could not save entity."; }
}
async function bfEntityRemove(id) {
  const status = $("#en_status"); if (status) status.textContent = "Deleting…";
  try {
    const r = await bfFetch(`/api/entities/${id}`, { method:"DELETE" });
    const j = await r.json().catch(() => ({}));
    if (!r.ok) { status.textContent = j.error || "Delete failed."; return; }
    if (status) status.textContent = "";
    loadEntities();
  } catch (e) { if (status) status.textContent = "Delete failed."; }
}

/* ---------------- boot ---------------- */
async function loadOptions() {
  try {
    const r = await bfFetch("/api/options");
    if (r.ok) App.options = await r.json();
    else if (r.status === 401) bfSignedOut();
  } catch (e) {}
}
async function loadProviderStatus() {
  try {
    const r = await bfFetch("/api/providers");
    if (r.ok) App.providerKeys = await r.json();
    else if (r.status === 401) bfSignedOut();
  } catch (e) { App.providerKeys = {}; }
}
async function boot() {
  applyTheme();
  applyShellState();
  App.audioSelected = localStorage.getItem("bf-audiobook-id");
  await Promise.all([loadOptions(), loadProviderStatus()]);
  render();
  setInterval(() => { if (App.screen === "library") loadLibraryJobs(); }, 4000);
}
boot();
