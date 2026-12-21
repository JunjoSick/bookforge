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
  banner.style.cssText = "position:fixed;left:0;right:0;top:0;z-index:9999;padding:12px 18px;background:#7a1f1f;color:#fff;font:500 13px system-ui,sans-serif;text-align:center";
  banner.textContent = "Dashboard session expired or signed out — run `bookforge serve` again and open the sign-in link it prints.";
  document.body.appendChild(banner);
}
// Sign out: the server forgets this session and expires the cookie; the clean
// reload then lands on the login screen.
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
function titleFromPath(path) {
  let base = String(path || "").split(/[\\/]/).pop() || "book";
  base = base.replace(/\.epub$/i, "").replace(/^\d{6,}-/, "").replace(/[._-]+/g, " ").trim();
  return base ? base.charAt(0).toUpperCase() + base.slice(1) : "Untitled";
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
// Rate and ETA describe this invocation's fresh work only: cache hits and
// checkpoints restored by a resume are progress, not throughput.
function runCompleted(s) { return s.run_completed_segments ?? Math.max(0, (s.done_segments || 0) - (s.cached || 0)); }
function segPerMin(s) { const e = elapsedSecs(s); return e > 0 ? runCompleted(s) / e * 60 : 0; }
function etaSecs(s) { const total = s.run_total_segments ?? Math.max(0, (s.total_segments || 0) - (s.cached || 0)); const r = Math.max(0, total - runCompleted(s)); const pm = segPerMin(s); return !s.finished && pm > 0 ? r / (pm / 60) : 0; }
function fmtCost(v) { return v == null ? "n/a" : "$" + Number(v).toFixed(2); }

const QUALITY = [
  { id:"economy",  name:"Economy",  desc:"Fast, very cheap. Good for drafts.", profile:"fastest",  provider:"deepseek", model:"deepseek-v4-flash" },
  { id:"balanced", name:"Balanced", desc:"Strong quality, sensible price.",   profile:"balanced", provider:"deepseek", model:"deepseek-v4-flash", rec:true },
  { id:"finest",   name:"Finest",   desc:"Top models, literary register.",    profile:"safe",     provider:"openrouter", model:"openrouter/auto" },
];

const App = {
  screen: "library",
  theme: localStorage.getItem("bf-theme") || "light",
  jobs: [],
  audiobooks: [],
  selected: null,
  es: null,
  options: { languages: ["English","Italian","Spanish","French","German"], providers: [], audio_providers: [], ffmpeg_available: false },
  providerKeys: {},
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
};

function freshWizard() {
  return { step:0, file:null, fileName:"", from:"", to:"Italian", quality:"balanced",
    provider:"deepseek", model:"deepseek-v4-flash", profile:"balanced",
    advancedOpen:false, concurrency:4, qa:"suspicious", context:3, validate:false,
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
  $("#sun").classList.toggle("on", App.theme === "light");
  $("#moon").classList.toggle("on", App.theme === "dark");
}
function bfTheme() { App.theme = App.theme === "dark" ? "light" : "dark"; localStorage.setItem("bf-theme", App.theme); applyTheme(); }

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
function bfGo(screen, opts) { if (!confirmLeaveDirtyReview(screen, opts)) return; Object.assign(App, opts || {}); App.screen = screen; if (screen !== "progress") closeStream(); render(); }
function bfStartNew() { if (!confirmLeaveDirtyReview("wizard")) return; invalidateWizardEstimate(); App.wizard = freshWizard(); App.screen = "wizard"; closeStream(); render(); }
function bfStartAudiobook() { if (!confirmLeaveDirtyReview("audiobook")) return; App.audioWizard = freshAudioWizard(); App.audioSelected = null; localStorage.removeItem("bf-audiobook-id"); App.screen = "audiobook"; closeStream(); render(); }
if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("beforeunload", e => {
    if (App.screen === "review" && dirtyReviewDraftCount() > 0) {
      e.preventDefault();
      e.returnValue = "";
    }
  });
}

const NAV = [["library","Library"],["audiobook","Audiobooks"],["progress","Progress"],["review","Review"],["validation","Validation"],["glossary","Glossary"],["styles","Styles"],["entities","Entities"]];
function renderNav() {
  const active = App.screen === "wizard" ? "library" : App.screen;
  $("#nav").innerHTML = NAV.map(([id,label]) =>
    `<button type="button" class="tab ${id===active?"active":""}" ${id===active?'aria-current="page"':""} onclick="bfGo('${id}')">${label}</button>`).join("");
}

function render() {
  renderNav();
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
async function renderLibrary(stage) {
  stage.innerHTML = `<div class="wrap">
    <div class="pagehead"><div><h1>Your library</h1><p>Pick up a translation or audiobook, review a finished book, or start a new one.</p></div>
      <div class="library-actions"><button class="btn btn-ghost" onclick="bfStartAudiobook()">+ New audiobook</button><button class="btn btn-primary" onclick="bfStartNew()">+ New translation</button></div></div>
    <div class="book-grid" id="grid"><div class="empty">Loading…</div></div></div>`;
  loadLibraryJobs();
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
  const grid = $("#grid");
  if (!grid || App.screen !== "library") return;
  const translationCards = jobs.map(j => {
    const p = pct(j.done, j.total_segments);
    const st = badgeClass(j.status);
    const done = jobDone(st);
    const action = done ? "Review →" : (st === "failed" || st === "error") ? "Inspect →" : (p > 0 ? "View progress →" : "Open →");
    const title = titleFromPath(j.input_path);
    const dlBtn = j.output_exists && j.download_url
      ? `<a class="narrate-action" href="${esc(j.download_url)}" download="${esc(j.download_filename || "book.epub")}" onclick="event.stopPropagation()">${j.output_is_draft ? "Download draft EPUB" : "Download EPUB"}</a>`
      : "";
    return `<div class="book-card" onclick="bfOpenJob('${esc(j.id)}','${st}')">
      <div class="cover">${esc(title.charAt(0))}</div>
      <div class="book-main">
        <div class="book-title">${esc(title)}</div>
        <div class="book-sub">${esc(j.provider)} / ${esc(j.model)}</div>
        <div class="book-meta"><span class="badge ${st}">${esc(j.status)}</span><span class="mono">${j.done}/${j.total_segments} · ${esc(j.target_lang)}</span></div>
        ${j.output_path ? `<div class="book-sub" style="font-size:11px;opacity:.8">${esc(j.output_path)}</div>` : ""}
        <div class="bar-track" ${p?"":'style="opacity:0"'}><div class="bar-fill" style="width:${p}%;${done?"background:var(--good)":""}"></div></div>
      </div>
      <div class="book-actions"><span class="book-action">${esc(action)}</span>${dlBtn}${done?`<button class="narrate-action" onclick="event.stopPropagation();bfNarrateJob('${esc(j.id)}')">Narrate this book</button>`:""}</div></div>`;
  }).join("");
  const audiobookCards = audiobooks.map(a => {
    const warnings = audioWarnings(a);
    let status = a.status || a.process_status || "starting";
    if (status === "succeeded" && a.process_status === "running") status = "stitching";
    const terminal = audioTerminal(status);
    const p = pct(a.completed_chunks, a.total_chunks);
    const label = audioStatusLabel(status, warnings);
    const st = badgeClass(label);
    const title = a.title || titleFromPath(a.input_path || a.id);
    const action = status === "succeeded" ? "Listen →" : terminal ? "Inspect →" : "View progress →";
    return `<div class="book-card" onclick="bfOpenAudiobook('${esc(a.id)}')">
      <div class="cover audio-cover">♪</div>
      <div class="book-main">
        <div class="book-title">${esc(title)}</div>
        <div class="book-sub">Audiobook · ${esc(a.synthesis_id||"planning")}</div>
        <div class="book-meta"><span class="badge ${esc(st)}">${esc(label)}</span><span class="mono">${esc(a.completed_chunks||0)}/${esc(a.total_chunks||"?")} · ${esc(a.chapters||0)} chapters</span></div>
        <div class="bar-track" ${p?"":'style="opacity:0"'}><div class="bar-fill" style="width:${esc(p)}%;${terminal?"background:var(--good)":""}"></div></div>
      </div>
      <div class="book-actions"><span class="book-action">${esc(action)}</span></div></div>`;
  }).join("");
  grid.innerHTML = translationCards + audiobookCards + `<div class="add-card" onclick="bfStartNew()">
      <div class="plus">＋</div><b>Translate a new book</b><span>Drop an EPUB to begin</span></div>`;
}
function bfOpenJob(id, st) {
  if (jobDone(st)) bfGo("review", { selected: id });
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
    w.fileName = titleFromPath(job.output_path) + ".epub";
    App.audioWizard = w;
    App.audioSelected = null;
    localStorage.removeItem("bf-audiobook-id");
    bfGo("audiobook");
  } catch (error) {
    window.alert(error.message || "Could not open this translation for narration.");
  }
}

/* ---------------- Wizard ---------------- */
const WIZ_STEPS = [
  { label:"Book", hint:"Source file" },
  { label:"Languages", hint:"Pair" },
  { label:"Quality", hint:"Tier" },
  { label:"Review & start", hint:"Confirm plan" },
];
const WIZ_META = [
  ["Step 1 · Your book","Pick the source file","This is the EPUB BookForge will translate. Structure, footnotes and code blocks are protected."],
  ["Step 2 · Languages","Choose the pair","Pick the source (or leave it to auto-detect) and the target language."],
  ["Step 3 · Quality","How good, how cheap","Sets the model and pricing tier. Fine-tune the exact model under Advanced on the next step."],
  ["Step 4 of 4 · Review","Ready when you are","Review the plan, then start. The job is checkpointed every chapter, so you can resume or retry anytime."],
];
function providerOption(id) { return (App.options.providers || []).find(p => p.id === id) || (App.options.providers || [])[0] || { id:"mock", models:[], requires_key:false, requires_base_url:false }; }

function renderWizard(stage) {
  const w = App.wizard || (App.wizard = freshWizard());
  const meta = WIZ_META[w.step];
  const rail = WIZ_STEPS.map((st,i) => {
    const cls = i < w.step ? "done" : i === w.step ? "current" : "";
    return `<button type="button" class="step ${cls}" ${i===w.step?'aria-current="step"':""} onclick="bfWizGo(${i})"><span class="dot">${i<w.step?"✓":i+1}</span>
      <div style="flex:1"><div class="lbl">${st.label}</div><div class="hint">${st.hint}</div></div></button>`;
  }).join("");
  stage.innerHTML = `<div class="wiz">
    <div class="rail"><div class="kicker">New translation</div><div class="steps">${rail}</div>
      <div class="wizsummary"><div class="kicker">Translating</div>
        <div class="t">${esc(w.fileName ? titleFromPath(w.fileName) : "No file yet")}</div>
        <div class="m">${esc((w.from||"auto"))} → ${esc(w.to||"?")} · ${esc(qualityName(w.quality))}</div></div></div>
    <div class="wizpanel"><div class="kicker">${meta[0]}</div><h2>${meta[1]}</h2><div class="sub">${meta[2]}</div>
      <div class="wizbody" id="wizbody"></div>
      <div class="wizfoot">
        <button class="btn btn-ghost" onclick="bfWizBack()" ${w.step===0?"hidden":""}>Back</button>
        <span class="grow"></span><span class="launchstatus" id="launchstatus">${esc(w.status||"")}</span>
        <button class="btn btn-primary" id="wiznext" style="padding:13px 26px;font-size:14px" onclick="bfWizNext()">${w.step===3?"Start translation":"Continue"}</button>
      </div></div></div>`;
  renderWizBody();
}
function qualityName(id) { const q = QUALITY.find(q => q.id === id); return q ? q.name : id; }
function bfWizGo(i) { syncWizInputs(); App.wizard.step = Math.max(0, Math.min(3, i)); renderWizard($("#stage")); }
function bfWizBack() { syncWizInputs(); if (App.wizard.step > 0) { App.wizard.step--; renderWizard($("#stage")); } }

function renderWizBody() {
  const w = App.wizard, body = $("#wizbody"); if (!body) return;
  if (w.step === 0) {
    body.innerHTML = `<button type="button" class="drop ${w.file?"has":""}" id="epub-dropzone" onclick="$('#fileinput').click()"
        ondragover="bfDragOver(event)" ondragenter="bfDragOver(event)" ondragleave="bfDragLeave(event)" ondrop="bfDropFile(event)">
      ${w.file ? `<div class="fname">${esc(w.fileName)}</div><div style="color:var(--muted);font-size:12px;margin-top:6px">Click to choose a different file</div>`
               : `<div>Drop an <b>EPUB</b> here or click to browse.</div>`}
      </button><input type="file" id="fileinput" accept=".epub" hidden onchange="bfPickFile(this)">`;
  } else if (w.step === 1) {
    const chips = ["Italian","Spanish","French","German","Japanese","Korean","Portuguese","Chinese (Simplified)"];
    body.innerHTML = `<div class="lang-row">
        <div class="col"><label class="field-label" for="w_from" style="display:block">Translate from</label>
          <input class="inp" id="w_from" list="langs" placeholder="Auto-detect" value="${esc(w.from)}"></div>
        <button type="button" class="swap" aria-label="Swap languages" onclick="bfSwapLangs()">⇄</button>
        <div class="col"><label class="field-label" for="w_to" style="display:block">Into</label>
          <input class="inp" id="w_to" list="langs" placeholder="Type a language…" value="${esc(w.to)}"></div>
      </div>
      <datalist id="langs">${(App.options.languages||[]).map(l=>`<option value="${esc(l)}">`).join("")}</datalist>
      <div class="field-label">Quick pick</div>
      <div class="chips">${chips.map(n=>`<button type="button" class="chip ${w.to===n?"on":""}" aria-pressed="${w.to===n?"true":"false"}" onclick="bfPickTo('${esc(n)}')">${esc(n)}</button>`).join("")}</div>`;
  } else if (w.step === 2) {
    body.innerHTML = `<div class="tiers">${QUALITY.map(q=>`
      <button type="button" class="tier ${w.quality===q.id?"on":""} ${q.rec?"rec":""}" aria-pressed="${w.quality===q.id?"true":"false"}" onclick="bfPickTier('${q.id}')">
        <div class="tbadge">${w.quality===q.id?"Selected":q.rec?"Recommended":""}</div>
        <div class="tn">${q.name}</div><div class="td">${q.desc}</div>
        <div class="tm">${esc(q.provider)} · ${esc(q.model)}</div></button>`).join("")}</div>
      <p style="font:400 12.5px var(--sans);color:var(--muted)">You can override the provider and exact model under <b>Advanced</b> on the next step — including the offline <b>mock</b> provider for a dry run.</p>`;
  } else {
    renderReviewStep(body);
  }
}
function wizardEstimateKey(w) {
  if (!w) return "";
  return [
    w.fileName || "",
    w.from || "",
    w.to || "",
    w.profile || "",
    w.provider || "",
    w.model || "",
    w.qa || "",
    String(w.context ?? ""),
  ].join("\u001f");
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
  const conc = $("#w_conc"); if (conc) w.concurrency = Math.max(1, Math.min(16, parseInt(conc.value,10) || 1));
  const mid = $("#w_modelid"); if (mid && mid.value.trim()) w.model = mid.value.trim();
  if (wizardEstimateKey(w) !== before) invalidateWizardEstimate();
}
function bfPickFile(input) {
  const f = input.files && input.files[0];
  if (!f) return;
  App.wizard.file = f; App.wizard.fileName = f.name; invalidateWizardEstimate();
  renderWizard($("#stage"));
}
/* Drag-and-drop onto a .drop zone. dragover/dragenter must preventDefault or the
   browser navigates to the dropped file instead of firing our drop handler. */
function bfDragOver(e) { e.preventDefault(); if (e.dataTransfer) e.dataTransfer.dropEffect = "copy"; e.currentTarget.classList.add("dragging"); }
function bfDragLeave(e) { e.currentTarget.classList.remove("dragging"); }
function bfDroppedEpub(e) {
  e.preventDefault();
  if (e.currentTarget) e.currentTarget.classList.remove("dragging");
  const f = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
  if (!f) return null;
  if (!/\.epub$/i.test(f.name)) return null;
  return f;
}
function bfDropFile(e) {
  const f = bfDroppedEpub(e);
  if (!f) { toastWiz("drop an EPUB (.epub) file"); return; }
  App.wizard.file = f; App.wizard.fileName = f.name; invalidateWizardEstimate();
  renderWizard($("#stage"));
}
function bfSwapLangs() { syncWizInputs(); const w = App.wizard; const t = w.from; w.from = w.to; w.to = t; invalidateWizardEstimate(); renderWizBody(); }
function bfPickTo(name) {
  syncWizInputs(); App.wizard.to = name;
  if (name.toLowerCase() === "toki pona" && App.wizard.qa === "suspicious") App.wizard.qa = "off";
  invalidateWizardEstimate();
  renderWizBody();
}
function bfPickTier(id) {
  const q = QUALITY.find(q => q.id === id); if (!q) return;
  const w = App.wizard; w.quality = id; w.profile = q.profile; w.provider = q.provider; w.model = q.model;
  invalidateWizardEstimate(); renderWizBody();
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
    const label = w.file ? "…" : "add a file";
    return `<div><div class="ck">Primary translation estimate</div><div class="cv" id="costv">${label}</div></div>
      <div class="cm"><span id="esttokens">—</span> tokens<br>${w.file ? "calculating from rendered prompts…" : "parses your EPUB"}</div>`;
  }
  const primaryLabel = est.cost_usd == null ? "Unavailable (unpriced)" : fmtEstimatePrice(est.cost_usd);
  const totalTokens = (est.input_tokens || 0) + (est.output_tokens || 0);
  const passEntries = Object.entries(est.est_cost_usd_passes || {});
  const passSummary = passEntries.length
    ? passEntries.map(([name, usd]) => `${esc(name)}: ${usd == null ? "unavailable" : "+" + fmtEstimatePrice(usd)}`).join(" · ")
    : "none";
  const totalLabel = est.est_cost_usd_total == null
    ? "Unavailable"
    : fmtEstimatePrice(est.est_cost_usd_total);
  const overhead = est.prompt_overhead_tokens != null ? ` (${num(est.source_tokens || 0)} source + ${num(est.prompt_overhead_tokens)} prompt/context)` : "";
  const catalog = est.pricing_updated_at
    ? `${esc(est.pricing_source || "catalog")} · updated ${esc(est.pricing_updated_at)}`
    : "priced from catalog";
  return `<div>
      <div class="ck">Primary translation estimate</div>
      <div class="cv" id="costv">${primaryLabel}</div>
      <div class="cm" id="estpasses" style="margin-top:4px">Optional passes (${esc(est.qa || w.qa)} QA): ${passSummary} · <b>Total incl. passes: ${totalLabel}</b></div>
    </div>
    <div class="cm"><span id="esttokens">${num(totalTokens)}</span> rendered tokens${overhead}<br>${num(est.segments || 0)} segments · ${esc(est.profile || w.profile)} · ctx ${esc(String(est.context_window ?? w.context))}<br>${catalog}</div>`;
}

function renderReviewStep(body) {
  const w = App.wizard;
  const opt = providerOption(w.provider);
  const needsKey = opt.requires_key === true && App.providerKeys[w.provider] !== true;
  const needsBase = opt.requires_base_url === true;
  const facts = [
    { k:"Languages", v:`${w.from||"auto"} → ${w.to||"?"}` },
    { k:"Quality", v:qualityName(w.quality) },
    { k:"Model", v:`${esc(w.provider)} · ${esc(w.model)}`, mono:true },
    { k:"Profile", v:esc(w.profile) },
  ];
  const est = w.estimate;
  const providerChips = (App.options.providers||[]).map(p =>
    `<button type="button" class="chip ${w.provider===p.id?"on":""}" aria-pressed="${w.provider===p.id?"true":"false"}" onclick="bfPickProvider('${p.id}')">${esc(p.label||p.id)}</button>`).join("");
  const models = (opt.models||[]).map(m =>
    `<button type="button" class="modelcard ${w.model===m?"on":""}" aria-pressed="${w.model===m?"true":"false"}" onclick="bfPickModel('${esc(m)}')"><div style="min-width:0"><div class="ml">${esc(m)}</div></div></button>`).join("");
  body.innerHTML = `
    <div class="facts">${facts.map(f=>`<div class="fact"><div class="k">${f.k}</div><div class="v ${f.mono?"mono":""}">${f.v}</div></div>`).join("")}</div>
    <div class="costbox" id="costbox">${renderEstimateSummaryHtml(est, w)}</div>
    <button type="button" class="advtoggle" aria-expanded="${w.advancedOpen?"true":"false"}" onclick="bfToggleAdvanced()"><span><span style="color:var(--accent)">⚙</span> Advanced — provider, model, concurrency, QA, context, validation</span><span>${w.advancedOpen?"▾":"▸"}</span></button>
    <div class="advbody" ${w.advancedOpen?"":"hidden"}>
      <div class="field-label">Provider</div>
      <div class="chips" style="margin-bottom:15px">${providerChips}</div>
      ${needsBase?`<div class="field-label">Base URL</div><input class="inp" id="w_base" placeholder="https://api.example.com/v1" value="${esc(w.baseUrl)}" style="margin-bottom:15px">`:""}
      ${needsKey?`<div class="field-label">API key</div><input class="inp" id="w_key" type="password" autocomplete="off" placeholder="Paste once for this session" value="${esc(w.apiKey)}"><div class="keyline">Read from the server environment or remembered for this server session.</div>`:""}
      <div class="field-label" style="margin-top:15px">Model · ${esc((opt.label||opt.id))}</div>
      <div class="modelcards">${models||`<div style="color:var(--faint);font-size:12px;padding:8px">No preset models</div>`}</div>
      <div style="display:flex;align-items:center;gap:8px;margin:2px 0 6px">
        <span style="font:400 11px var(--sans);color:var(--faint);white-space:nowrap">Or type any ID</span>
        <input class="inp" id="w_modelid" placeholder="provider/model-name" value="${esc(w.model)}" oninput="App.wizard.model=this.value.trim();invalidateWizardEstimate()" onchange="requestEstimate()"></div>
      <div class="adv-grid" style="margin-top:6px">
        <div class="adv-cell"><span>Concurrency</span><div class="stepper">
          <div class="stepbtn" onclick="bfConc(-1)">−</div>
          <input class="numin" id="w_conc" type="number" min="1" max="16" value="${w.concurrency}">
          <div class="stepbtn" onclick="bfConc(1)">+</div></div></div>
        <div class="adv-cell" onclick="bfCycleQa()"><span>QA pass</span><span class="val">${esc(w.qa)}</span></div>
        <div class="adv-cell" onclick="bfCycleContext()"><span>Context window</span><span class="val">${w.context}</span></div>
        <div class="adv-cell" onclick="bfToggleValidate()"><span>Validate output</span><span class="val" style="${w.validate?"color:var(--good)":""}">${w.validate?"On":"Off"}</span></div>
      </div>
    </div>`;
  if (w.file && !w.estimate) requestEstimate();
}
function bfToggleAdvanced() { syncWizInputs(); App.wizard.advancedOpen = !App.wizard.advancedOpen; renderReviewStep($("#wizbody")); }
function bfPickProvider(id) { syncWizInputs(); const w = App.wizard; w.provider = id; const opt = providerOption(id); w.model = opt.default_model || (opt.models||[])[0] || w.model; invalidateWizardEstimate(); renderReviewStep($("#wizbody")); }
function bfPickModel(m) { syncWizInputs(); App.wizard.model = m; invalidateWizardEstimate(); renderReviewStep($("#wizbody")); }
function bfConc(d) { const el = $("#w_conc"); if (!el) return; let v = (parseInt(el.value,10)||1) + d; v = Math.max(1, Math.min(16, v)); el.value = v; App.wizard.concurrency = v; }
function bfCycleQa() { syncWizInputs(); const w = App.wizard; w.qa = w.qa === "off" ? "suspicious" : w.qa === "suspicious" ? "all" : "off"; invalidateWizardEstimate(); renderReviewStep($("#wizbody")); }
function bfCycleContext() { syncWizInputs(); const w = App.wizard; w.context = w.context >= 6 ? 0 : w.context + 1; invalidateWizardEstimate(); renderReviewStep($("#wizbody")); }
function bfToggleValidate() { syncWizInputs(); App.wizard.validate = !App.wizard.validate; renderReviewStep($("#wizbody")); }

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
  if (w.qa) fd.append("qa", w.qa);
  fd.append("context_window", String(w.context ?? 3));
  try {
    const fetchOpts = { method: "POST", body: fd };
    if (controller) fetchOpts.signal = controller.signal;
    const r = await bfFetch("/api/estimate", fetchOpts);
    const j = await r.json();
    if (!r.ok) return;
    if (
      reqId === App.estimateRequest &&
      App.screen === "wizard" &&
      App.wizard === w &&
      wizardEstimateKey(w) === requestKey
    ) {
      w.estimate = j;
      const box = $("#costbox");
      if (box) box.innerHTML = renderEstimateSummaryHtml(j, w);
    }
  } catch (e) {} finally {
    if (controller && App.estimateAbort === controller) {
      App.estimateAbort = null;
    }
  }
}

async function bfWizNext() {
  syncWizInputs();
  const w = App.wizard;
  if (w.step === 0) { if (!w.file) { toastWiz("choose an EPUB file"); return; } w.step = 1; return renderWizard($("#stage")); }
  if (w.step === 1) { if (!w.to) { toastWiz("choose a target language"); return; } w.step = 2; return renderWizard($("#stage")); }
  if (w.step === 2) { w.step = 3; return renderWizard($("#stage")); }
  return launchTranslation();
}
function toastWiz(msg) { const el = $("#launchstatus"); if (el) el.textContent = msg; if (App.wizard) App.wizard.status = msg; }

async function launchTranslation() {
  const w = App.wizard;
  const opt = providerOption(w.provider);
  if (opt.requires_base_url && !w.baseUrl) { w.advancedOpen = true; renderWizBody(); return toastWiz("base URL is required for this provider"); }
  if (w.launching) return;
  w.launching = true;
  const btn = $("#wiznext");
  const reenable = () => { w.launching = false; if (btn) { btn.disabled = false; btn.style.opacity = ""; btn.textContent = "Start translation"; } };
  if (btn) { btn.disabled = true; btn.style.opacity = ".6"; btn.textContent = "Starting…"; }
  toastWiz("uploading…");
  const fd = new FormData();
  fd.append("file", w.file);
  fd.append("target", w.to);
  if (w.from) fd.append("source", w.from);
  fd.append("provider", w.provider);
  if (w.model) fd.append("model", w.model);
  fd.append("profile", w.profile);
  fd.append("concurrency", String(w.concurrency));
  fd.append("qa", w.qa);
  fd.append("context_window", String(w.context));
  if (w.validate) fd.append("validate_output", "true");
  if (w.apiKey) fd.append("api_key", w.apiKey);
  if (w.baseUrl) fd.append("base_url", w.baseUrl);
  try {
    const r = await bfFetch("/api/translate", { method: "POST", body: fd });
    const j = await r.json();
    if (!r.ok) { reenable(); toastWiz(j.error || "launch failed"); return; }
    await loadProviderStatus();
    if (j.job_id) {
      toastWiz(j.completed_with_failures ? "finished with review items — opening review…" : "started — opening job…");
      bfGo(j.completed_with_failures ? "review" : "progress", { selected: j.job_id });
      return;
    }
    toastWiz("started — locating job…");
    trySelectPending(j.input_path, 0, reenable);
  } catch (e) { reenable(); toastWiz("launch failed"); }
}
async function trySelectPending(inputPath, attempt, reenable) {
  if (attempt > 25) {
    if (typeof reenable === "function") reenable();
    const el = $("#launchstatus");
    if (el) {
      el.innerHTML = `Still locating job — <button class="btn btn-ghost" type="button" style="padding:2px 8px;font-size:12px" onclick="bfGo('library')">Open Library</button>`;
    }
    if (App.wizard) App.wizard.status = "Still locating job — open the Library to view it.";
    return;
  }
  let jobs = [];
  try { jobs = await (await bfFetch("/api/jobs")).json(); } catch (e) {}
  const match = jobs.find(j => j.input_path === inputPath);
  if (match) { bfGo(match.status === "needs_review" && match.output_exists ? "review" : "progress", { selected: match.id }); return; }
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
// Per-model ceilings come from /api/options, which sources them from the same
// Rust function the synthesis path uses. Do not reintroduce a table here: a
// second copy of a provider's limits will drift from the first.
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
function bfAudioModel() { syncAudioInputs(); const w=App.audioWizard, p=audioProviderOption(w.provider); w.maxChars=Math.min(w.maxChars,audioProviderMaxChars(p,w.model)); w.estimate=null; renderAudiobook($("#stage")); }
function bfAudioPickFile(input) {
  const file = input.files && input.files[0]; if (!file) return;
  App.audioWizard.file = file; App.audioWizard.fileName = file.name; App.audioWizard.sourceJobId = ""; App.audioWizard.sourcePath = ""; App.audioWizard.estimate = null; renderAudiobook($("#stage"));
}
function bfAudioDropFile(e) {
  const f = bfDroppedEpub(e);
  if (!f) { audioToast("drop an EPUB (.epub) file"); return; }
  App.audioWizard.file = f; App.audioWizard.fileName = f.name; App.audioWizard.sourceJobId = ""; App.audioWizard.sourcePath = ""; App.audioWizard.estimate = null; renderAudiobook($("#stage"));
}
function syncAudioInputs() {
  const w = App.audioWizard; if (!w) return;
  const model = $("#a_model"); if (model) w.model = model.value.trim();
  const voice = $("#a_voice"); if (voice) w.voice = voice.value.trim();
  const speed = $("#a_speed"); if (speed) w.speed = Number(speed.value) || 1;
  const maxChars = $("#a_chars"); if (maxChars) w.maxChars = Math.max(1, Math.min(audioProviderMaxChars(audioProviderOption(w.provider), w.model), parseInt(maxChars.value,10)||2000));
  const concurrency = $("#a_conc"); if (concurrency) w.concurrency = Math.max(1, Math.min(16, parseInt(concurrency.value,10)||4));
  const instructions = $("#a_instructions"); if (instructions) w.instructions = instructions.value.trim();
  const baseUrl = $("#a_base"); if (baseUrl) w.baseUrl = baseUrl.value.trim();
  const key = $("#a_key"); if (key) w.apiKey = key.value;
  const stitch = $("#a_stitch"); if (stitch) w.stitch = stitch.checked;
  const m4b = $("#a_m4b"); if (m4b) w.m4b = m4b.checked;
  const chapterGap = $("#a_gap_chapter"); if (chapterGap) w.chapterGap = Math.max(0, Math.min(10000, parseInt(chapterGap.value,10)||0));
  const single = $("#a_single"); if (single) w.single = single.checked;
  const loudnorm = $("#a_loudnorm"); if (loudnorm) w.loudnorm = loudnorm.checked;
  const seed = $("#a_seed"); if (seed) w.seed = seed.value.trim();
  const language = $("#a_language"); if (language) w.language = language.value.trim();
  // AUDIO parity knobs (chapters / text normalization / timeout). The server
  // re-validates everything through the same CLI parsers and capability
  // matrix; the fields only pre-shape the payload.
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
    const response = await bfFetch("/api/audiobook/estimate", {method:"POST", body:fd});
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
    `<div class="chip ${w.provider===provider.id?"on":""}" onclick="bfAudioProvider('${provider.id}')">${esc(provider.label)}</div>`).join("");
  const formatChips = (p.formats || []).map(format =>
    `<div class="chip ${w.format===format?"on":""}" onclick="bfAudioFormat('${format}')">${format.toUpperCase()}</div>`).join("");
  const modelField = p.supports_auto_model
    ? `<select class="inp" id="a_model" onchange="bfAudioModel()"><option value="" ${w.model===""?"selected":""}>Auto (recommended)</option>${(p.models||[]).map(model=>`<option value="${esc(model)}" ${w.model===model?"selected":""}>${esc(model)}</option>`).join("")}</select>`
    : `<input class="inp" id="a_model" value="${esc(w.model)}" list="audio-models" onchange="bfAudioModel()">`;
  const voices = w.provider === "elevenlabs" && Array.isArray(App.audioVoices) ? App.audioVoices : [];
  const voiceField = voices.length
    ? `<select class="inp" id="a_voice"><option value="">Choose a voice</option>${voices.map(voice=>`<option value="${esc(voice.voice_id)}" ${w.voice===voice.voice_id?"selected":""}>${esc(voice.name)} — ${esc(voice.voice_id)}</option>`).join("")}</select>`
    : `<input class="inp" id="a_voice" value="${esc(w.voice)}" placeholder="${p.requires_voice?"Required ElevenLabs voice ID":"Voice name"}">`;
  stage.innerHTML = `<div class="wrap">
    <div class="pagehead"><div><h1>Create an audiobook</h1><p>Narrate an original or translated EPUB directly. Translation is optional.</p></div>
      <button class="btn btn-ghost" onclick="bfGo('library')">Back to library</button></div>
    <div class="wizpanel" style="max-width:920px;margin:0 auto">
      <div class="kicker">Source EPUB</div>
      <button type="button" class="drop ${audioHasSource(w)?"has":""}" id="audio-dropzone" onclick="$('#audio-file').click()"
          ondragover="bfDragOver(event)" ondragenter="bfDragOver(event)" ondragleave="bfDragLeave(event)" ondrop="bfAudioDropFile(event)">
        ${w.sourceJobId ? `<div class="fname">${esc(w.sourcePath)}</div><div style="color:var(--muted);font-size:12px;margin-top:6px">Translated EPUB from the Library · click to choose another EPUB</div>`
          : w.file ? `<div class="fname">${esc(w.fileName)}</div><div style="color:var(--muted);font-size:12px;margin-top:6px">Click to choose another EPUB</div>` : `<div>Drop an <b>EPUB</b> here or click to browse.</div>`}
      </button><input type="file" id="audio-file" accept=".epub" hidden onchange="bfAudioPickFile(this)">
      <div class="field-label" style="margin-top:20px">Speech provider</div><div class="chips">${providerChips}</div>
      <div class="adv-grid" style="margin-top:18px">
        <div><div class="field-label">Model</div>${modelField}</div>
        <div><div class="field-label">${p.requires_voice?"Voice ID":"Voice"}</div>${voiceField}</div>
        <div><div class="field-label">Speed</div><input class="inp" id="a_speed" type="number" min="0.25" max="4" step="0.05" value="${w.speed}" ${p.supports_speed?"":"disabled"}></div>
        <div><div class="field-label">Characters per request</div><input class="inp" id="a_chars" type="number" min="1" max="${audioProviderMaxChars(p,w.model)}" value="${w.maxChars}" oninput="bfAudioEstimateDebounced()"></div>
        <div><div class="field-label">Concurrency</div><input class="inp" id="a_conc" type="number" min="1" max="16" value="${w.concurrency}"></div>
        <div><div class="field-label">Format</div><div class="chips">${formatChips}</div></div>
      </div>
      <datalist id="audio-models">${(p.models||[]).map(model=>`<option value="${esc(model)}">`).join("")}</datalist>
      ${p.supports_instructions?`<div class="field-label" style="margin-top:18px">Narration instructions</div><textarea class="inp" id="a_instructions" rows="3" placeholder="Tone, pronunciation, or delivery guidance">${esc(w.instructions)}</textarea>`:""}
      ${w.provider==="openai"?`<div class="field-label" style="margin-top:18px">Optional OpenAI-compatible base URL</div><input class="inp" id="a_base" value="${esc(w.baseUrl)}" placeholder="https://api.openai.com/v1 or http://127.0.0.1:8880/v1">`:""}
      ${needsKey?`<div class="field-label" style="margin-top:18px">API key</div><input class="inp" id="a_key" type="password" autocomplete="off" placeholder="Held in memory for this dashboard session"><div class="keyline">The key is injected into the child process and is never put on the command line or disk.</div>`:""}
      <div class="facts" style="margin-top:20px">
        <label class="fact"><div class="k">Chapter files</div><div class="v"><input id="a_stitch" type="checkbox" ${w.stitch?"checked":""}> Stitch each chapter</div></label>
        <label class="fact"><div class="k">Single book</div><div class="v"><input id="a_m4b" type="checkbox" ${w.m4b?"checked":""} ${App.options.ffmpeg_available?"":"disabled"}> Create M4B${App.options.ffmpeg_available?"":" (ffmpeg unavailable)"}</div></label>
      </div>
      <details class="audio-advanced" ${w.advancedOpen?"open":""} ontoggle="if(App.audioWizard)App.audioWizard.advancedOpen=this.open">
        <summary>Advanced</summary>
        <div class="audio-advanced-body"><div class="adv-grid">
          <div><div class="field-label">Chapter pause</div><select class="inp" id="a_gap_chapter">
            <option value="0" ${w.chapterGap===0?"selected":""}>None</option>
            <option value="600" ${w.chapterGap===600?"selected":""}>Short</option>
            <option value="1200" ${w.chapterGap===1200?"selected":""}>Medium</option>
            <option value="2000" ${w.chapterGap===2000?"selected":""}>Long</option>
          </select></div>
          <label class="audio-check"><input id="a_single" type="checkbox" ${w.single?"checked":""}> Flat audio file for on-the-go</label>
          <label class="audio-check"><input id="a_loudnorm" type="checkbox" ${w.loudnorm?"checked":""}> Normalize loudness</label>
          ${w.provider==="elevenlabs"?`<div><div class="field-label">Seed</div><input class="inp" id="a_seed" type="number" min="0" max="4294967295" step="1" value="${esc(w.seed)}" placeholder="unset"></div>
          <div><div class="field-label">Language</div><input class="inp" id="a_language" value="${esc(w.language)}" placeholder="auto (from EPUB)"></div>`:""}
          <div><div class="field-label">Chapters subset</div><input class="inp" id="a_chapters" value="${esc(w.chapters)}" placeholder="all (e.g. 1-3,7)"></div>
          ${p.supports_text_normalization?`<div><div class="field-label">Text normalization</div><select class="inp" id="a_text_normalization">
            ${["auto","on","off"].map(v=>`<option value="${v}" ${w.textNormalization===v?"selected":""}>${v}</option>`).join("")}
          </select></div>`:""}
          <div><div class="field-label">Request timeout (s)</div><input class="inp" id="a_timeout" type="number" min="1" max="86400" step="1" value="${esc(w.timeoutSeconds)}" placeholder="120"></div>
        </div></div>
      </details>
      <div class="audio-estimate" id="audio-estimate" ${estimateLine?"":"hidden"}>${estimateLine}</div>
      <div class="wizfoot" style="padding:22px 0 0"><span class="launchstatus" id="audio-status">${esc(w.status||"")}</span><span class="grow"></span>
        <button class="btn btn-primary" id="audio-launch" onclick="bfLaunchAudiobook()">Start audiobook</button></div>
    </div></div>`;
  if (w.provider === "elevenlabs" && App.providerKeys["audio:elevenlabs"] === true) loadElevenLabsVoices();
  if (audioHasSource(w) && !w.estimate) bfAudioEstimateDebounced();
}

async function bfLaunchAudiobook() {
  syncAudioInputs(); const w = App.audioWizard, p = audioProviderOption(w.provider);
  if (!audioHasSource(w)) return audioToast("choose an EPUB file");
  if (!w.model && !p.supports_auto_model) return audioToast("model is required");
  if (p.requires_voice && !w.voice) return audioToast("ElevenLabs voice ID is required");
  if (w.launching) return; w.launching = true;
  const button = $("#audio-launch"); if (button) { button.disabled=true; button.textContent="Starting…"; }
  audioToast("uploading and planning…");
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
    const response = await bfFetch("/api/audiobook", {method:"POST", body:fd});
    const result = await response.json();
    if (!response.ok) { w.launching=false; if(button){button.disabled=false;button.textContent="Start audiobook";} return audioToast(result.error||"launch failed"); }
    await loadProviderStatus(); App.audioSelected = result.id; localStorage.setItem("bf-audiobook-id", result.id); renderAudiobook($("#stage"));
  } catch (error) { w.launching=false; if(button){button.disabled=false;button.textContent="Start audiobook";} audioToast("launch failed"); }
}

async function renderAudiobookProgress(stage, id) {
  stage.innerHTML = `<div class="wrap"><div class="pagehead"><div><h1>Audiobook progress</h1><p>Every completed chunk is durably checkpointed.</p></div><button class="btn btn-primary" onclick="bfStartAudiobook()">+ New audiobook</button></div><div class="wizpanel" id="audio-progress"><div class="empty">Loading…</div></div></div>`;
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
  let data; try { const response=await bfFetch(`/api/audiobooks/${encodeURIComponent(id)}`); data=await response.json(); if(!response.ok) throw new Error(); }
  catch(error) { const panel=$("#audio-progress"); if(panel) panel.innerHTML=`<div class="empty">Could not load this audiobook operation.</div>`; return; }
  const chunks = data.chunks || [], done = data.completed_chunks || 0, total = chunks.length, progress = pct(done,total);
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
    return `<div class="audio-chapter ${complete?"complete":""}"><span class="audio-chapter-check">${complete?"✓":""}</span><span class="audio-chapter-title">${esc(chapter.title)}</span><span class="audio-chapter-count">${chapter.done}/${chapter.total}</span></div>`;
  }).join("");
  const autoSelected = data.process && data.process.auto_model === true;
  const failedChunks = chunks.filter(chunk => chunk.status === "failed").length;
  const panel = $("#audio-progress"); if (!panel) return;
  panel.innerHTML = `<div class="facts">
      <div class="fact"><div class="k">Status</div><div class="v"><span class="badge ${esc(badgeClass(statusLabel))}">${esc(statusLabel)}</span></div></div>
      <div class="fact"><div class="k">Provider</div><div class="v mono">${esc(data.synthesis_id||"planning")}</div></div>
      <div class="fact"><div class="k">Model</div><div class="v mono">${esc(data.resolved_model||"planning")}${autoSelected&&data.resolved_model?" (auto-selected)":""}</div></div>
      <div class="fact"><div class="k">Voice</div><div class="v">${esc(data.voice||"—")}</div></div>
      <div class="fact"><div class="k">Progress</div><div class="v mono">${done}/${total||"?"}</div></div>
    </div><div class="bar-track" style="margin:22px 0"><div class="bar-fill" style="width:${progress}%"></div></div>
    ${status==="succeeded"&&warningList?`<div class="audio-warnings"><div class="audio-warnings-title">Succeeded with warnings</div>${warningList}</div>`:""}
    ${chapterList?`<div class="audio-chapters"><div class="audio-chapters-head">Chapters</div><div class="audio-chapter-list">${chapterList}</div></div>`:""}
    <div class="costbox"><div><div class="ck">Output</div><div class="mono" style="margin-top:8px;word-break:break-all">${esc(data.artifact||data.out_dir||"")}</div></div><div class="cm">${progress}% complete<br>${num(chunks.reduce((sum,chunk)=>sum+(chunk.chars||0),0))} characters planned</div></div>
    ${failedChunks?`<div class="audio-warnings"><button class="btn btn-primary" onclick="bfAudiobookRetryFailed('${esc(id)}')">Retry ${failedChunks} failed chunk${failedChunks===1?"":"s"}</button></div>`:""}
    <div class="facts"><div class="fact"><div class="k">Maintenance</div><div class="v"><span id="prune-info"></span>
      <button class="btn btn-ghost" id="prune-preview-btn" onclick="bfPrunePreview('${esc(id)}')">Find stale files</button></div></div></div>
    <div class="wizfoot" style="padding:18px 0 0"><span class="grow"></span>
      ${!terminal?`<button class="btn btn-ghost" onclick="bfCancelAudiobook('${esc(id)}')">Cancel</button>`:""}
      ${status==="succeeded"?`<audio class="audio-player" id="audio-player" controls preload="none"></audio>
      <button class="btn btn-primary" id="artifact-download">Download ${data.artifact?"M4B":"audio ZIP"}</button>`:""}
    </div>${data.error?`<div class="empty" style="color:var(--bad)">${esc(data.error)}</div>`:""}`;
  hydrateArtifact(id, status === "succeeded");
  if (!terminal) setTimeout(()=>pollAudiobook(id), 800);
}

// Artifact playback/download must go through the authenticated API, which
// plain audio `src=` / anchor `href=` navigation cannot. Fetch the bytes with
// the header and hand the DOM a one-off blob: URL instead.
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
    if (player) player.outerHTML = `<div class="empty">Audio playback is unavailable for this book.</div>`;
  }
}
async function bfCancelAudiobook(id) {
  try {
    const response = await bfFetch(`/api/audiobooks/${encodeURIComponent(id)}/cancel`, {method:"POST"});
    const result = await response.json();
    if (!response.ok) throw new Error(result.error || "cancel failed");
    pollAudiobook(id);
  } catch (error) {
    const panel=$("#audio-progress"); if(panel) panel.insertAdjacentHTML("beforeend", `<div class="empty" style="color:var(--bad)">${esc(error.message||"cancel failed")}</div>`);
  }
}

// Relaunch a finished-but-failed operation in place: the server re-reads the
// recorded launch settings and passes the CLI's --retry-failed, so only
// manifest-marked failed chunks can call the provider again.
async function bfAudiobookRetryFailed(id) {
  const panel = $("#audio-progress");
  const info = $("#prune-info");
  try {
    const response = await bfFetch(`/api/audiobooks/${encodeURIComponent(id)}/retry-failed`, {
      method: "POST",
      body: "{}",
    });
    const result = await response.json();
    if (!response.ok) throw new Error(result.error || "retry request failed");
    if (info) info.textContent = "";
    pollAudiobook(id);
  } catch (error) {
    if (panel) panel.insertAdjacentHTML("beforeend", `<div class="empty" style="color:var(--bad)">${esc(error.message||"retry request failed")}</div>`);
  }
}

// Prune is deliberately two-step: preview first (dry run — counts only,
// nothing deleted), then an explicit confirm executes the deletion and the
// poll refreshes. `restricted` means the scan could only vouch for crash
// debris (the recorded run used a chapter subset), so far less is offered.
async function bfPrunePreview(id) {
  const info = $("#prune-info"), button = $("#prune-preview-btn");
  if (info) info.textContent = "scanning…";
  try {
    const response = await bfFetch(`/api/audiobooks/${encodeURIComponent(id)}/prune-preview`);
    const result = await response.json();
    if (!response.ok) throw new Error(result.error || "preview failed");
    if (button) button.remove();
    const summary = result.restricted
      ? `${num(result.stale_files)} crash-debris file(s)`
      : `${num(result.stale_files)} stale file(s)`;
    if (!result.stale_files) { if (info) info.textContent = "nothing to prune"; return; }
    const megabytes = Math.max(0.1, Math.round(result.stale_bytes / 1024 / 1024 * 10) / 10);
    if (info) info.innerHTML = `${esc(summary)} (~${megabytes} MB). `;
    const confirm = document.createElement("button");
    confirm.className = "btn btn-ghost";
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
    const response = await bfFetch(`/api/audiobooks/${encodeURIComponent(id)}/prune`, {
      method: "POST",
    });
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
  if (!id) { stage.innerHTML = `<div class="wrap"><div class="empty">Open a translation from the library to watch its progress.</div></div>`; return; }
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
  }
  catch (e) { stage.innerHTML = `<div class="wrap"><div class="empty">Could not load this job.</div></div>`; return; }
  App.runtimeSettings = runtime;
  App.runtimeJob = id;
  const title = titleFromPath(d.input_path);
  const dlLink = d.output_exists && d.download_url && d.status !== "running"
    ? `<a class="btn btn-primary" id="download-epub-btn" href="${esc(d.download_url)}" download="${esc(d.download_filename || "book.epub")}">${d.output_is_draft ? "Download draft EPUB" : "Download EPUB"}</a>`
    : "";
  const exportLine = d.output_path ? `<div class="m" id="prog-output-path">Output: ${esc(d.output_path)}</div>` : "";
  stage.innerHTML = `<div class="wrap">
    <div class="prog-hero"><div class="prog-cover">${esc(title.charAt(0))}</div>
      <div class="h"><div class="t">${esc(d.id)}</div>
        <div class="m">${esc(d.provider)} / ${esc(d.model)} · ${esc(d.source_lang||"auto")} → ${esc(d.target_lang)}</div>${exportLine}</div>
      <span id="prog-download-slot">${dlLink}</span>
      <span class="badge ${badgeClass(d.status)}" id="progpill">${esc(d.status)}</span></div>
    <div class="prog-card">
      <div class="prog-top"><div class="prog-pct"><span id="pctv">0</span><small>%</small></div>
        <div class="prog-eta" id="etav"></div></div>
      <div class="prog-bar" id="progbar"><i id="barfill" style="width:0%"></i></div>
      <div class="prog-actions"><span class="live"><span class="dot" id="livedot"></span><span id="livetxt">connecting…</span></span>
        <span class="grow" style="flex:1"></span>
        <button class="btn btn-ghost" id="pausebtn" onclick="bfJobControl('${esc(d.id)}','pause')">Pause</button>
        <button class="btn btn-ghost" id="resumebtn" onclick="bfJobControl('${esc(d.id)}','resume')">Resume</button>
        <button class="btn btn-ghost" id="stopbtn" onclick="bfJobControl('${esc(d.id)}','stop')">Stop</button>
        <button class="btn btn-ghost" onclick="bfGo('review',{selected:'${esc(d.id)}'})">Open review →</button>
        <button class="btn btn-ghost" id="retrybtn" onclick="bfRetry('${esc(d.id)}')">Retry failed / needs-review</button></div></div>
    <div class="stat-grid" id="stats"></div>
    <div id="runtime-panel"></div>
    <p class="sectlabel">Live activity</p>
    <div class="logbox scr" id="events"><div class="logline">waiting…</div></div>
    <div style="margin-top:16px"><p class="sectlabel">Issues</p><div class="logbox scr" id="issues"><div class="logline">none</div></div></div>
    <span class="toast" id="toast" style="font:400 12px var(--sans);color:var(--muted)"></span>
    </div>`;
  drawRuntimeSettings(runtime);
  updateState(d.state || {});
  openStream(id);
}
function runtimeOption(value, current, label) { return `<option value="${esc(value)}" ${value===current?"selected":""}>${esc(label||value)}</option>`; }
function drawRuntimeSettings(view) {
  const panel = $("#runtime-panel"); if (!panel) return;
  if (!view) { panel.innerHTML = `<div class="prog-card"><div class="runtime-head"><div><div class="title">Runtime settings</div><div class="meta">No resumable run snapshot is available.</div></div></div></div>`; return; }
  const e = view.effective || {}, ident = view.identity || {}, lease = view.lease || {};
  const disabled = view.editable ? "" : "disabled";
  const boundaries = (view.next_boundary || []).map(v => v.replace(/_/g," ")).join(", ") || "none pending";
  const leaseNote = lease.state === "fresh" ? `worker ${lease.pid || "?"} - applied r${view.applied_revision || 0}` : `${lease.state || "missing"} worker - Resume required`;
  panel.innerHTML = `<div class="prog-card">
    <div class="runtime-head"><div><div class="title">Runtime settings</div><div class="meta">revision r${view.revision || 0} - ${esc(leaseNote)} - boundary: ${esc(boundaries)}</div></div><span class="runtime-state ${esc(lease.state || "missing")}">${esc(view.application_state || "resume_required")}</span></div>
    <div class="runtime-grid">
      <label class="runtime-field">Batch output tokens<input class="inp" id="rt-output" type="number" min="1" value="${e.batch_max_output_tokens == null ? "" : esc(e.batch_max_output_tokens)}" placeholder="provider default" ${disabled}></label>
      <label class="runtime-field">Batch max items<input class="inp" id="rt-items" type="number" min="1" value="${esc(e.batch_max_items)}" ${disabled}></label>
      <label class="runtime-field">Batch target tokens<input class="inp" id="rt-target" type="number" min="1" value="${esc(e.batch_target_tokens)}" ${disabled}></label>
      <label class="runtime-field">Concurrency<input class="inp" id="rt-concurrency" type="number" min="1" value="${esc(e.concurrency)}" ${disabled}></label>
      <label class="runtime-field">Provider attempts<input class="inp" id="rt-attempts" type="number" min="1" value="${esc(e.provider_max_attempts)}" ${disabled}></label>
      <label class="runtime-field">QA<select class="inp" id="rt-qa" ${disabled}>${runtimeOption("off",e.qa,"Off")}${runtimeOption("suspicious",e.qa,"Suspicious")}${runtimeOption("all",e.qa,"All")}</select></label>
      <label class="runtime-field">Double-check<select class="inp" id="rt-double" ${disabled}>${runtimeOption("Off",e.double_check,"Off")}${runtimeOption("Formatting",e.double_check,"Formatting")}${runtimeOption("Semantic",e.double_check,"Semantic")}${runtimeOption("Full",e.double_check,"Full")}</select></label>
      <label class="runtime-field"><span>Validation</span><span class="runtime-check"><input id="rt-validate" type="checkbox" ${e.validate_output?"checked":""} ${disabled}> Validate output</span></label>
      <label class="runtime-field"><span>Adaptive concurrency</span><span class="runtime-check"><input id="rt-adaptive-concurrency" type="checkbox" ${e.adaptive_concurrency?"checked":""} ${disabled}> Enabled</span></label>
      <label class="runtime-field"><span>Adaptive batch sizing</span><span class="runtime-check"><input id="rt-adaptive-batch" type="checkbox" ${e.adaptive_batch_sizing?"checked":""} ${disabled}> Enabled</span></label>
    </div>
    <div class="runtime-identity">Immutable identity: ${esc(ident.provider || "-")} / ${esc(ident.model || "-")} - ${esc(ident.source_language || "auto")} to ${esc(ident.target_language || "-")} - ${esc(ident.profile || "-")} - prompt ${esc(ident.prompt_version || "-")}</div>
    <div class="runtime-foot"><button class="btn btn-primary" id="runtime-save" onclick="bfSaveRuntimeSettings()" ${disabled}>Save runtime settings</button><span class="runtime-feedback" id="runtime-feedback">${view.editable ? "Changes apply at the named request, batch, or stage boundary." : (view.resumable_work ? "This job is not in an editable state." : "No resumable work remains.")}</span></div>
  </div>`;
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
      batch_max_output_tokens: runtimePositiveInt("#rt-output","batch output tokens",true),
      batch_max_items: runtimePositiveInt("#rt-items","batch max items",false),
      batch_target_tokens: runtimePositiveInt("#rt-target","batch target tokens",false),
      concurrency: runtimePositiveInt("#rt-concurrency","concurrency",false),
      provider_max_attempts: runtimePositiveInt("#rt-attempts","provider attempts",false),
      qa: $("#rt-qa").value,
      double_check: $("#rt-double").value,
      validate_output: $("#rt-validate").checked,
      adaptive_concurrency: $("#rt-adaptive-concurrency").checked,
      adaptive_batch_sizing: $("#rt-adaptive-batch").checked,
    };
  } catch (e) { if (feedback) { feedback.textContent=e.message; feedback.classList.add("bad"); } return; }
  const payload = {}, previous = view.effective || {};
  Object.keys(values).forEach(key => { if (values[key] !== previous[key] && !(key === "batch_max_output_tokens" && values[key] === null)) payload[key] = values[key]; });
  if (!Object.keys(payload).length) { if (feedback) { feedback.textContent="No runtime settings changed."; feedback.classList.remove("bad"); } return; }
  if (button) button.disabled = true;
  if (feedback) { feedback.textContent="Saving..."; feedback.classList.remove("bad"); }
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(App.selected)}/reconfigure`, {method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify(payload)});
    const body = await r.json(); if (!r.ok) throw new Error(body.error || "runtime update failed");
    App.runtimeSettings = body; drawRuntimeSettings(body);
    const next = (body.next_boundary || []).map(v => v.replace(/_/g," ")).join(", ");
    const out = $("#runtime-feedback"); if (out) out.textContent = `Saved revision r${body.revision} - ${body.live ? (next || "live") : "Resume required"}`;
  } catch (e) { if (feedback) { feedback.textContent=e.message || "runtime update failed"; feedback.classList.add("bad"); } }
  finally { const current=$("#runtime-save"); if (current) current.disabled=false; }
}
async function refreshRuntimeSettings() {
  const id = App.selected;
  if (!id || App.runtimeRefreshPending || App.screen !== "progress") return;
  App.runtimeRefreshPending = true;
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(id)}/reconfigure`);
    if (r.ok && App.screen === "progress" && App.selected === id) { App.runtimeSettings = await r.json(); App.runtimeJob=id; drawRuntimeSettings(App.runtimeSettings); }
  } catch (_) {}
  finally { App.runtimeRefreshPending=false; }
}
function setLive(on, txt) { const dt = $("#livedot"), tx = $("#livetxt"); if (dt) dt.classList.toggle("on", on); if (tx) tx.textContent = txt; }
function updateState(s) {
  const total = s.total_segments || 0, done = s.done_segments || 0, p = pct(done, total);
  const liveStatus = s.paused ? "paused" : (s.finished ? "done" : null);
  if (liveStatus) setProgressStatus(liveStatus);
  const fill = $("#barfill"); if (fill) fill.style.width = p + "%";
  const pv = $("#pctv"); if (pv) pv.textContent = p;
  const bar = $("#progbar"); if (bar) bar.classList.toggle("done", !!s.finished);
  const etav = $("#etav"); if (etav) etav.innerHTML = `${done} / ${total} segments<br>${s.finished ? "Finished" : "about " + fmtDur(etaSecs(s)) + " remaining"}`;
  const stats = [
    ["done", num(done), ""], ["succeeded", num(s.succeeded || 0), "good"], ["cached", num(s.cached || 0), ""],
    ["needs review", num(s.needs_review || 0), s.needs_review ? "warn" : ""],
    ["failed", num(s.failed || 0), s.failed ? "bad" : ""],
    ["active", `${s.active_requests || 0}/${s.target_concurrency || 0}`, ""],
    ["seg/min", segPerMin(s).toFixed(1), ""], ["elapsed", fmtDur(elapsedSecs(s)), ""],
    ["tokens in", num(s.input_tokens), ""], ["tokens out", num(s.output_tokens), ""],
  ];
  const box = $("#stats"); if (box) box.innerHTML = stats.map(([k,v,c]) => `<div class="stat"><div class="k">${esc(k)}</div><div class="v ${c}">${esc(v)}</div></div>`).join("");
  const ibox = $("#issues");
  if (ibox) { const issues = s.recent_issues || [];
    ibox.innerHTML = issues.length ? issues.slice().reverse().map(i => `<div class="logline ${i.level==="Error"?"bad":"warn"}">${i.level==="Error"?"✗":"⚠"} ${esc(i.kind)}: ${esc(shorten(i.message,120))}</div>`).join("") : `<div class="logline">none</div>`;
  }
  const ebox = $("#events");
  if (ebox) { const evs = s.recent_events || [];
    ebox.innerHTML = evs.length ? evs.slice().reverse().map(fmtEvent).join("") : `<div class="logline">waiting…</div>`;
  }
  const runtimeRevision = Number(s.runtime_config_revision || 0);
  if (runtimeRevision && (!App.runtimeSettings || runtimeRevision > Number(App.runtimeSettings.applied_revision || 0))) refreshRuntimeSettings();
  if (s.runtime_config_rejection) {
    const feedback = $("#runtime-feedback");
    if (feedback) { feedback.textContent = `Rejected: ${s.runtime_config_rejection}`; feedback.classList.add("bad"); }
  }
}
function fmtEvent(ev) {
  const key = Object.keys(ev)[0]; const v = ev[key] || {}; let cls = "", body = key;
  switch (key) {
    case "SegmentFinished": body = `segment ${shorten(v.segment_id,18)} → ${v.status}`; if (v.status==="failed") cls="bad"; else if (v.status==="needs_review") cls="warn"; break;
    case "SegmentStarted": body = `segment ${shorten(v.segment_id,18)} started`; break;
    case "RequestStarted": { const audit = [v.runtime_config_revision == null ? null : `r${v.runtime_config_revision}`, v.provider_max_attempts == null ? null : `${v.provider_max_attempts} attempts`].filter(Boolean).join(" - "); body = `request started (${v.active_requests}/${v.target_concurrency})${audit ? " - " + audit : ""}`; break; }
    case "RequestFinished": body = `request ${v.status} · ${v.latency_ms}ms`; if (v.status!=="ok"&&v.status!=="succeeded") cls="warn"; break;
    case "StageStarted": body = `stage: ${v.stage}`; break;
    case "StageFinished": body = `stage complete: ${v.stage}`; break;
    case "SegmentationFinished": body = `segmented into ${v.segment_count} segments`; break;
    case "CacheScanFinished": body = `cache scan: ${v.hits} hits / ${v.misses} misses`; break;
    case "ProgressRestored": body = `restored progress: ${v.succeeded} ok, ${v.cached} cached, ${v.needs_review} review, ${v.failed} failed`; break;
    case "JobPaused": body = `paused`; cls="warn"; break;
    case "JobResumed": body = `resumed`; cls="good"; break;
    case "CheckpointFlushed": body = `checkpoint flushed (${v.flushed_count})`; break;
    case "ConcurrencyChanged": body = `concurrency ${v.previous} → ${v.current} (${v.reason})`; break;
    case "RuntimeConfigChanged": body = `runtime r${v.revision}: ${(v.changed_fields || []).join(", ") || "updated"} -> ${(v.application || []).join(", ") || "next boundary"}`; cls="good"; break;
    case "RuntimeConfigRejected": body = `runtime config rejected${v.revision == null ? "" : " r" + v.revision}: ${shorten(v.message || "invalid settings",90)}`; cls="bad"; break;
    case "Warning": body = `⚠ ${v.kind}: ${shorten(v.message,90)}`; cls="warn"; break;
    case "Error": body = `✗ ${v.kind}: ${shorten(v.message,90)}`; cls="bad"; break;
    case "TranslationFinished": body = `finished: ${v.succeeded} ok, ${v.cached} cached, ${v.needs_review} review, ${v.failed} failed`; cls="good"; break;
  }
  return `<div class="logline ${cls}">${esc(body)}</div>`;
}
function openStream(id) {
  closeStream();
  // Auth is cookie-based (HttpOnly, SameSite=Strict) and EventSource cannot
  // carry extra headers anyway — so consume the SSE stream with fetch
  // and parse the same wire format (event:/data: frames, blank-line
  // separated, `:`-prefixed keepalive comments ignored).
  const controller = new AbortController();
  App.es = controller;
  const streamState = { id };
  setLive(true, "live");
  consumeEventStream(streamState, controller);
}
async function consumeEventStream(state, controller) {
  try {
    const response = await bfFetch("/api/jobs/" + encodeURIComponent(state.id) + "/events", {
      signal: controller.signal,
    });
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
    // Stream ended server-side (crash/restart): retry like EventSource did.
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
    if (d.status) setProgressStatus(d.status);
    const slot = $("#prog-download-slot");
    if (slot && d.output_exists && d.download_url && d.status !== "running") {
      slot.innerHTML = `<a class="btn btn-primary" id="download-epub-btn" href="${esc(d.download_url)}" download="${esc(d.download_filename || "book.epub")}">${d.output_is_draft ? "Download draft EPUB" : "Download EPUB"}</a>`;
    }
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
          toast.innerHTML = `Queued ${retried} segment${retried === 1 ? "" : "s"} for retry (${unresolved} unresolved · ${queued} queued). <button class="btn btn-primary" id="retry-resume-now" type="button" style="margin-left:8px" onclick="bfJobControl('${esc(id)}','resume')">Resume now</button>`;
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
  pill.textContent = status;
  pill.className = "badge " + badgeClass(status);
}
function showResumeKeyEntry(id, details, toast) {
  if (!toast) return;
  const provider = details.provider || "this provider";
  const env = details.api_key_env ? ` (${details.api_key_env})` : "";
  toast.innerHTML = `API key for ${esc(provider)}${esc(env)} is unavailable. <input class="inp" id="resume-key" type="password" autocomplete="off" placeholder="Paste API key" style="display:inline-block;width:min(280px,55vw);margin-left:8px"><button class="btn btn-primary" id="resume-key-submit" type="button" style="margin-left:6px">Supply key &amp; resume</button>`;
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
  const buttons = ["#pausebtn","#resumebtn","#stopbtn"].map(id => $(id)).filter(Boolean);
  buttons.forEach(b => b.disabled = true);
  if (toast) toast.textContent = command + " requested…";
  try {
    const request = { method: "POST" };
    if (command === "resume") {
      request.headers = { "content-type": "application/json" };
      request.body = JSON.stringify(apiKey ? { api_key: apiKey } : {});
    }
    const r = await bfFetch("/api/jobs/" + encodeURIComponent(id) + "/" + command, request);
    const j = await r.json();
    if (r.ok) {
      if (command === "pause") setProgressStatus("paused");
      if (command === "resume") {
        setProgressStatus("running");
        if (App.validation) delete App.validation[id];
      }
      if (command === "stop") setProgressStatus("stopped");
      let message = `${command} requested`;
      if (command === "resume" && j.mode === "signaled") message = "Resume signaled to the live worker.";
      if (command === "resume" && j.mode === "spawned") message = `Resume worker started${j.pid ? " (PID " + j.pid + ")" : ""}.`;
      if (command === "resume" && j.mode === "launching") message = "A resume worker is already starting.";
      if (toast) toast.textContent = message;
      setTimeout(refreshRuntimeSettings, 350);
    } else if (command === "resume" && j.requires_api_key) {
      showResumeKeyEntry(id, j, toast);
    } else {
      if (toast) toast.textContent = j.error || `${command} failed`;
    }
  } catch (e) {
    if (toast) toast.textContent = `${command} failed`;
  }
  buttons.forEach(b => b.disabled = false);
}

/* ---------------- Review / Validation / Glossary (wired in later milestones) ---------------- */
function placeholder(stage, title, note) {
  stage.innerHTML = `<div class="wrap"><div class="pagehead"><div><h1>${title}</h1><p>${note}</p></div></div>
    <div class="empty">${App.selected ? "Loading…" : "Open a job from the library first."}</div></div>`;
}
function reviewDraftsFor(jobId) {
  App.reviewDrafts = App.reviewDrafts || {};
  if (!App.reviewDrafts[jobId]) App.reviewDrafts[jobId] = {};
  return App.reviewDrafts[jobId];
}
function reviewBlockValue(R, seg, block) {
  const segDraft = R && R.drafts && seg && R.drafts[seg.segment_id];
  if (segDraft && Object.prototype.hasOwnProperty.call(segDraft, block.block_id)) {
    return segDraft[block.block_id];
  }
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
function extractFormatMarkers(text) {
  return String(text || "").match(/<\/?[mer]\d+\s*\/?>/g) || [];
}
function missingFormatMarkers(sourceText, draftText) {
  const required = extractFormatMarkers(sourceText);
  if (!required.length) return [];
  const presentCounts = {};
  for (const tok of extractFormatMarkers(draftText)) {
    presentCounts[tok] = (presentCounts[tok] || 0) + 1;
  }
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
      <button type="button" class="btn btn-ghost" style="padding:2px 8px;font-size:11px;margin-left:auto" onclick="bfReviewRestoreMarkers('${esc(segmentId)}','${esc(block.block_id)}')">Restore missing</button>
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
    badge.textContent = hasDraft ? " · unsaved draft" : "";
  }
  if (seg) {
    const block = (seg.blocks || []).find(b => b.block_id === blockId);
    const guard = block && $(`#rev-markers-${blockId}`);
    if (guard && block) {
      const missing = missingFormatMarkers(block.source_text || "", value);
      guard.className = missing.length ? "rev-markers missing" : "rev-markers";
      const required = extractFormatMarkers(block.source_text || "");
      guard.innerHTML = missing.length
        ? `<span>Missing formatting markers:</span>${missing.map(tok => `<code class="rev-marker-chip">${esc(tok)}</code>`).join("")}<button type="button" class="btn btn-ghost" style="padding:2px 8px;font-size:11px;margin-left:auto" onclick="bfReviewRestoreMarkers('${esc(segmentId)}','${esc(blockId)}')">Restore missing</button>`
        : `<span>Protected formatting markers intact:</span>${required.map(tok => `<code class="rev-marker-chip">${esc(tok)}</code>`).join("")}`;
    }
  }
}
function segTag(seg, flagged, hasDraft) {
  if (hasDraft) return { label:"draft", cls:"warn" };
  if (flagged) return { label:"Flagged", cls:"bad" };
  if (seg.human_corrected) return { label:"corrected", cls:"" };
  if (seg.status === "retry_pending") return { label:"queued", cls:"warn" };
  if (seg.status === "failed") return { label:"failed", cls:"bad" };
  if (seg.status === "needs_review") return { label:"review", cls:"warn" };
  if ((seg.soft_warnings || []).length) return { label:"check", cls:"warn" };
  return { label:"ok", cls:"" };
}
async function renderReview(stage) {
  const id = App.selected;
  if (!id) { placeholder(stage, "Review", "Side-by-side source and translation."); return; }
  stage.innerHTML = `<div class="review"><div class="rev-empty">Loading review…</div></div>`;
  let doc, jobMeta = null;
  try {
    const [r, jr] = await Promise.all([
      bfFetch("/api/jobs/" + encodeURIComponent(id) + "/review"),
      bfFetch("/api/jobs/" + encodeURIComponent(id)).catch(() => null),
    ]);
    doc = await r.json();
    if (!r.ok) { stage.innerHTML = `<div class="wrap"><div class="empty">${esc(doc.error || "Review is not available for this job.")}</div></div>`; return; }
    if (jr && jr.ok) jobMeta = await jr.json();
  } catch (e) { stage.innerHTML = `<div class="wrap"><div class="empty">Could not load review.</div></div>`; return; }
  App.review = { jobId: id, doc, jobMeta, idx: 0, filter: "all", hintOpen: false, hintText: "", notice: "", canResume: false, resumeKeyPrompt: null, drafts: reviewDraftsFor(id) };
  drawReview();
  if (jobMeta && jobMeta.status === "running") {
    refreshReviewWhileRunning(id, 0);
  }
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
      drawReview();
      if (App.review.jobMeta && App.review.jobMeta.status === "running") {
        refreshReviewWhileRunning(id, attempt + 1);
      }
    } catch (_) {}
  }, 300);
}
function bfReviewPick(i) { captureActiveReviewDraft(); App.review.idx = i; App.review.hintOpen=false; App.review.hintText=""; App.review.notice=""; App.review.canResume=false; drawReview(); }
function bfReviewNav(d) { captureActiveReviewDraft(); const n = (App.review.doc.segments || []).length; App.review.idx = Math.max(0, Math.min(n - 1, App.review.idx + d)); App.review.hintOpen=false; App.review.hintText=""; App.review.notice=""; App.review.canResume=false; drawReview(); }
function bfReviewFilter(f) { captureActiveReviewDraft(); App.review.filter = f; drawReview(); }
async function bfReviewFlag() {
  captureActiveReviewDraft();
  const R = App.review, seg = R.doc.segments[R.idx]; if (!seg) return;
  const next = !seg.flagged;
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(App.selected)}/segments/${encodeURIComponent(seg.segment_id)}/flag`, {
      method:"POST", headers:{"Content-Type":"application/json"}, body:JSON.stringify({flagged:next})
    });
    const body = await r.json(); if (!r.ok) throw new Error(body.error || "flag update failed");
    seg.flagged = next; drawReview();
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
      method: "POST", headers: { "Content-Type":"application/json" }, body: JSON.stringify({ blocks })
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
    drawReview();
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
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(App.selected)}/stop`, {method:"POST"});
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
      method:"POST", headers:{"Content-Type":"application/json"}, body:JSON.stringify({guidance})
    });
    const body = await r.json(); if (!r.ok) throw new Error(body.error || "retry request failed");
    seg.status = "retry_pending";
    const segs = R.doc.segments || [];
    const queued = body.queued_count != null ? Number(body.queued_count) : segs.filter(s => s.status === "retry_pending").length;
    const unresolved = body.unresolved != null ? Number(body.unresolved) : segs.filter(s => s.status === "failed" || s.status === "needs_review" || s.status === "retry_pending").length;
    R.hintOpen = false; R.hintText = ""; R.canResume = true; R.resumeKeyPrompt = null;
    R.notice = `Retry queued (${unresolved} unresolved · ${queued} queued).`;
    drawReview();
  } catch (e) { if (status) status.textContent = e.message || "retry request failed"; }
}
async function bfReviewRetryAll() {
  captureActiveReviewDraft();
  const R = App.review, id = App.selected; if (!R || !id) return;
  const status = $("#rev-save-status"); if (status) status.textContent = "queuing unresolved segments…";
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(id)}/retry`, { method: "POST" });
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
    drawReview();
  } catch (e) { if (status) status.textContent = e.message || "retry failed"; }
}
async function bfReviewResumeNow(apiKey) {
  captureActiveReviewDraft();
  const R = App.review, id = App.selected; if (!R || !id) return;
  const status = $("#rev-save-status"); if (status) status.textContent = "resuming job…";
  try {
    const r = await bfFetch(`/api/jobs/${encodeURIComponent(id)}/resume`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(apiKey ? { api_key: apiKey } : {}),
    });
    const j = await r.json();
    if (r.ok) {
      if (App.validation) delete App.validation[id];
      if (R.jobMeta) R.jobMeta.status = "running";
      R.resumeKeyPrompt = null;
      R.canResume = false;
      if (j.mode === "signaled") R.notice = "Resume signaled to the live worker.";
      else if (j.mode === "spawned") R.notice = `Resume worker started${j.pid ? " (PID " + j.pid + ")" : ""}.`;
      else if (j.mode === "launching") R.notice = "A resume worker is already starting.";
      else R.notice = "Resume requested.";
      drawReview();
    } else if (j.requires_api_key) {
      R.resumeKeyPrompt = j;
      R.notice = `API key required for ${j.provider || "provider"}${j.api_key_env ? " (" + j.api_key_env + ")" : ""}.`;
      drawReview();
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
function drawReview() {
  const R = App.review, doc = R.doc, segs = doc.segments || [];
  const flaggedCount = segs.filter(seg => seg.flagged).length;
  const failedCount = segs.filter(seg => seg.status === "failed").length;
  const reviewCount = segs.filter(seg => seg.status === "needs_review").length;
  const retryQueuedCount = segs.filter(seg => seg.status === "retry_pending").length;
  const unresolvedCount = failedCount + reviewCount + retryQueuedCount;
  const visible = segs.map((s, i) => ({ s, i })).filter(({ s }) => {
    if (R.filter === "flagged") return !!s.flagged;
    if (R.filter === "warnings") return (s.soft_warnings || []).length || (s.status !== "succeeded" && s.status !== "skipped_cached");
    return true;
  });
  const filters = [["all", `All ${segs.length}`], ["warnings", "To check"], ["flagged", `Flagged ${flaggedCount}`]];
  const rows = visible.map(({ s, i }) => {
    const flagged = !!s.flagged;
    const hasDraft = segmentHasDraft(R, s);
    const tag = segTag(s, flagged, hasDraft);
    const ref = `${s.chapter_title || s.chapter_id} ¶${s.ordinal}`;
    return `<button type="button" class="rev-row ${i === R.idx ? "on" : ""}" ${i === R.idx ? 'aria-current="true"' : ""} onclick="bfReviewPick(${i})">
      <div class="r"><span class="ref">${esc(shorten(ref, 24))}</span><span class="rev-tag ${tag.cls}">${tag.label}</span></div>
      <div class="prev">${esc(shorten(s.target_text || "—", 150))}</div></button>`;
  }).join("") || `<div style="padding:18px;color:var(--faint);font-size:12px">Nothing here.</div>`;
  const cur = segs[R.idx];
  const title = doc.source_book_title || titleFromPath(App.selected);
  const langs = `${esc(doc.source_language || "auto")} → ${esc(doc.target_language)}`;
  const unresolvedParts = [];
  if (failedCount) unresolvedParts.push(`${failedCount} failed`);
  if (reviewCount) unresolvedParts.push(`${reviewCount} needs review`);
  if (retryQueuedCount) unresolvedParts.push(`${retryQueuedCount} queued`);
  const unresolvedSummary = unresolvedCount > 0
    ? `<div class="m" id="rev-unresolved-summary" style="margin-top:6px;color:var(--warn)">${unresolvedCount} unresolved (${esc(unresolvedParts.join(" · "))})</div>
       <div style="display:flex;gap:6px;flex-wrap:wrap;margin-top:6px">
         ${failedCount + reviewCount > 0 ? `<button class="btn btn-ghost" id="rev-retry-all" style="padding:4px 8px;font-size:12px" onclick="bfReviewRetryAll()">Retry all unresolved</button>` : ""}
         ${retryQueuedCount > 0 || (R.jobMeta && ["paused","stopped","needs_review","failed"].includes(R.jobMeta.status)) ? `<button class="btn btn-primary" id="rev-resume-now" style="padding:4px 8px;font-size:12px" onclick="bfReviewResumeNow()">Resume now</button>` : ""}
       </div>`
    : "";
  let main;
  if (!cur) {
    main = `<div class="rev-empty">No translated segments yet.</div>`;
  } else {
    const flagged = !!cur.flagged;
    const hasDraft = segmentHasDraft(R, cur);
    const ref = `${cur.chapter_title || cur.chapter_id} ¶${cur.ordinal}`;
    const notes = (cur.soft_warnings || []).map(w =>
      `<div class="rev-note"><b>⚑ ${esc((w.kind || "note").replace(/_/g, " "))}</b> — ${esc(w.message || "")}</div>`).join("");
    const blockEditors = (cur.blocks || []).map(block => {
      const val = reviewBlockValue(R, cur, block);
      const markerGuard = renderMarkerGuardHtml(cur.segment_id, block, val);
      return `<div class="rev-block"><label class="rev-block-id" for="rev-edit-${esc(block.block_id)}">${esc(block.block_id)}</label>${markerGuard}<textarea class="rev-edit" id="rev-edit-${esc(block.block_id)}" data-block-id="${esc(block.block_id)}" oninput="bfReviewDraftInput('${esc(cur.segment_id)}','${esc(block.block_id)}',this.value)">${esc(val)}</textarea></div>`;
    }).join("");
    const hintPanel = `<div class="rev-hint" id="rev-hint-panel" ${R.hintOpen ? "" : "hidden"}><label for="rev-hint-text">Guidance for the next translation attempt (optional)</label><textarea id="rev-hint-text" oninput="App.review.hintText=this.value" placeholder="Explain terminology, tone, or a specific correction.">${esc(R.hintText || "")}</textarea><div class="note">Stop the job before queuing a retry. Running and paused jobs reject retry changes.</div><div class="actions"><button class="btn btn-primary" onclick="bfReviewRetrySubmit()">Queue retry</button><button class="btn btn-ghost" onclick="bfReviewRetryCancel()">Cancel</button><button class="btn btn-ghost" onclick="bfReviewStopForRetry()">Stop job</button></div></div>`;
    const resumeInlineBtn = (R.canResume || retryQueuedCount > 0)
      ? `<button class="btn btn-primary" id="rev-inline-resume" type="button" onclick="bfReviewResumeNow()">Resume now</button>`
      : "";
    const resumeKeyBox = R.resumeKeyPrompt
      ? `<div class="rev-hint" id="rev-resume-key-panel"><label for="rev-resume-key">API key for ${esc(R.resumeKeyPrompt.provider || "provider")}${R.resumeKeyPrompt.api_key_env ? " (" + esc(R.resumeKeyPrompt.api_key_env) + ")" : ""}</label><input class="inp" id="rev-resume-key" type="password" autocomplete="off" placeholder="Paste API key"><div class="actions"><button class="btn btn-primary" id="rev-resume-key-submit" type="button" onclick="bfReviewResumeWithKey()">Supply key &amp; resume</button></div></div>`
      : "";
    main = `<div class="rev-bar"><span class="ref">${esc(ref)} · ${esc(cur.status)}${cur.human_corrected ? " · manual" : ""}<span id="rev-draft-badge">${hasDraft ? " · unsaved draft" : ""}</span></span>
        <div class="rev-nav"><button class="rev-flag ${flagged ? "on" : ""}" onclick="bfReviewFlag()">⚑ ${flagged ? "Flagged" : "Flag"}</button>
          <button class="rev-btn" onclick="bfReviewNav(-1)">←</button><button class="rev-btn" onclick="bfReviewNav(1)">→</button></div></div>
      <div class="rev-cols scr">
        <div class="rev-col"><div class="cl">Source · ${esc(doc.source_language || "auto")}</div><div class="rev-text">${esc(cur.source_text)}</div></div>
        <div class="rev-col tgt"><div class="cl">Translation · ${esc(doc.target_language)}</div>${blockEditors}<div class="rev-save-row"><button class="btn btn-primary" id="rev-save" onclick="bfReviewSave()">Save & rebuild</button><button class="btn btn-ghost" onclick="bfReviewRetry()" ${cur.human_corrected ? "disabled" : ""}>Re-translate with hint</button>${resumeInlineBtn}<span class="rev-save-status" id="rev-save-status">${esc(R.notice || (cur.human_corrected ? "human correction saved" : ""))}</span></div>${resumeKeyBox}${hintPanel}${notes}</div>
      </div>`;
  }
  $("#stage").innerHTML = `<div class="review">
    <div class="rev-list"><div class="lh"><div class="t">${esc(shorten(title, 32))}</div>
        <div class="m">${langs} · ${segs.length} segments</div>
        <div class="m" title="Latest saved checkpoints at primary model rates, including fallback results. Excludes replaced checkpoints and separate QA/double-check calls.">Saved checkpoints: ${fmtCost(doc.totals && doc.totals.estimated_cost_usd)}</div>
        ${R.jobMeta && R.jobMeta.output_path ? `<div class="m" id="rev-output-path" style="font-size:11px;word-break:break-all">Output: ${esc(R.jobMeta.output_path)}</div>` : ""}
        ${R.jobMeta && R.jobMeta.output_exists && R.jobMeta.download_url ? `<div style="margin-top:8px"><a class="btn btn-primary" id="rev-download-epub" style="padding:5px 10px;font-size:12px" href="${esc(R.jobMeta.download_url)}" download="${esc(R.jobMeta.download_filename || "book.epub")}">${R.jobMeta.output_is_draft ? "Download draft EPUB" : "Download EPUB"}</a></div>` : ""}
        ${unresolvedSummary}
        <div class="rev-filters">${filters.map(([f, l]) => `<button type="button" class="rev-filter ${R.filter === f ? "on" : ""}" aria-pressed="${R.filter === f ? "true" : "false"}" onclick="bfReviewFilter('${f}')">${esc(l)}</button>`).join("")}</div></div>
      <div class="rev-rows scr">${rows}</div></div>
    <div class="rev-main">${main}</div></div>`;
}
async function renderValidation(stage) {
  const id = App.selected;
  if (!id) { placeholder(stage, "Validation", "EPUBCheck and structural validators."); return; }
  App.validation = App.validation || {};
  const cached = App.validation[id];
  if (!cached || !cached.output_sha256) {
    return runValidation();
  }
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
  $("#stage").innerHTML = `<div class="wrap"><div class="empty">Running validators…</div></div>`;
  try {
    const r = await bfFetch("/api/jobs/" + encodeURIComponent(id) + "/validate", { method: "POST" });
    const j = await r.json();
    if (!r.ok) { $("#stage").innerHTML = `<div class="wrap"><div class="empty">${esc(j.error || "Validation could not run.")}</div></div>`; return; }
    (App.validation = App.validation || {})[id] = j;
    if (App.screen === "validation" && App.selected === id) drawValidation(j);
  } catch (e) { $("#stage").innerHTML = `<div class="wrap"><div class="empty">Could not run validation.</div></div>`; }
}
function bfRevalidate() { runValidation(); }
function sevRank(s) { return s === "fatal" || s === "error" ? "bad" : s === "warning" ? "warn" : s === "info" ? "info" : "good"; }
function sevGlyph(cls) { return cls === "bad" ? "✗" : cls === "warn" ? "!" : cls === "info" ? "i" : "✓"; }
function drawValidation(rep) {
  const ec = rep.epubcheck || {}, bf = rep.bookforge_validators || {};
  const bfMsgs = (bf.messages || []).map(m => ({ ...m, src: "BookForge" }));
  const ecMsgs = (ec.messages || []).map(m => ({ ...m, src: "EPUBCheck" }));
  const msgs = [...bfMsgs, ...ecMsgs];
  const bfErrors = bfMsgs.filter(m => m.severity === "error" || m.severity === "fatal").length;
  const ecErrors = ecMsgs.filter(m => m.severity === "error" || m.severity === "fatal").length;
  const baseline = ec.baseline || null;
  const preExistingOnly = ec.status === "pre_existing_errors" && bf.status !== "errors" && bfErrors === 0;
  const blockingErrors = bfErrors + (preExistingOnly ? 0 : (baseline ? baseline.new_error_count : ecErrors));
  const warnings = msgs.filter(m => m.severity === "warning").length;
  const overall = blockingErrors ? "bad" : (preExistingOnly || warnings) ? "warn" : "good";
  const title = blockingErrors ? "Validation failed"
    : preExistingOnly ? "Passed (0 new EPUBCheck regressions)"
    : warnings ? `Passed with ${warnings} warning${warnings === 1 ? "" : "s"}`
    : "Passed";
  const ecUnavailable = ec.status === "unavailable";
  const ecStatusLabel = preExistingOnly ? "0 new regressions (pre-existing source errors only)" : (ec.status || "-");
  const sub = ec.ran ? `EPUBCheck ${esc(ec.version || "")} · ${esc(ecStatusLabel)}. BookForge validators: ${esc(bf.status || "-")}.`
    : `EPUBCheck not run. BookForge validators: ${esc(bf.status || "-")}.`;
  const validatedAt = rep.validated_at_ms ? ` · Validated ${esc(new Date(rep.validated_at_ms).toLocaleString())}` : "";
  const outputMeta = rep.output_path ? `<div class="s">Output: ${esc(rep.output_path)}${validatedAt}</div>` : (validatedAt ? `<div class="s">${validatedAt.slice(3)}</div>` : "");
  const dlBtn = rep.download_url
    ? `<a class="btn btn-primary" id="val-download-epub" href="${esc(rep.download_url)}" download="${esc(rep.download_filename || "book.epub")}">${rep.output_is_draft ? "Download draft EPUB" : "Download EPUB"}</a>`
    : "";
  const note = ecUnavailable
    ? `<div class="val-note">EPUBCheck is unavailable — install <b>epubcheck</b> on PATH or set <b>BOOKFORGE_EPUBCHECK</b> to include the reader-compatibility pass. BookForge's own structural validators still ran.</div>`
    : (preExistingOnly && baseline)
      ? `<div class="val-note">0 new EPUBCheck regressions introduced. All ${esc(baseline.pre_existing_error_count)} EPUBCheck error${baseline.pre_existing_error_count === 1 ? "" : "s"} below already existed in the source EPUB. BookForge's structural validators passed.</div>`
      : (baseline && baseline.new_error_count > 0)
        ? `<div class="val-note">${esc(baseline.new_error_count)} new EPUBCheck regression${baseline.new_error_count === 1 ? "" : "s"} detected (${esc(baseline.pre_existing_error_count)} pre-existing error${baseline.pre_existing_error_count === 1 ? "" : "s"} in source EPUB).</div>`
        : "";
  const rows = msgs.length ? msgs.map(m => {
    const cls = sevRank(m.severity);
    return `<div class="val-item"><span class="val-dot ${cls}">${sevGlyph(cls)}</span>
      <div class="m"><div class="mt">${esc(m.text || m.code || "message")}</div>
        <div class="ml">${esc(m.src)} · ${esc(m.code || "")}${m.location ? " · " + esc(m.location) : ""}</div></div></div>`;
  }).join("") : `<div class="val-item"><span class="val-dot good">✓</span><div class="m"><div class="mt">No issues reported.</div></div></div>`;
  $("#stage").innerHTML = `<div class="wrap">
    <div class="val-hero"><div class="val-icon ${overall}">${overall === "bad" ? "✗" : overall === "warn" ? "!" : "✓"}</div>
      <div class="h"><div class="t">${title}</div><div class="s">${sub}</div>${outputMeta}</div>
      ${dlBtn}
      <button class="btn btn-ghost" onclick="bfRevalidate()">Re-run check</button></div>
    ${note}
    <div class="val-stats">
      <div class="val-stat"><div class="v ${blockingErrors ? "bad" : "good"}">${blockingErrors}</div><div class="l">${baseline ? "New errors" : "Errors"}</div></div>
      <div class="val-stat"><div class="v ${warnings ? "warn" : "good"}">${warnings}</div><div class="l">Warnings</div></div>
      <div class="val-stat"><div class="v">${bf.xml_valid ? "OK" : "—"}</div><div class="l">Structure${bf.files_checked != null ? " · " + bf.files_checked + " files" : ""}</div></div>
    </div>
    <p class="sectlabel">Validator messages</p>
    <div class="val-list">${rows}</div></div>`;
}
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
    <div class="pagehead"><div><h1>Glossary</h1><p>Lock names, places and recurring terms to a fixed translation. Applied across every chapter for consistency.</p></div></div>
    <div class="gl-langs">
      <div><div class="field-label">From</div><input class="inp" id="gl_from" list="gllangs" value="${esc(g.from)}"></div>
      <span style="align-self:end;padding-bottom:12px;color:var(--faint)">→</span>
      <div><div class="field-label">Into</div><input class="inp" id="gl_to" list="gllangs" value="${esc(g.to)}"></div>
      <button class="btn btn-ghost" style="align-self:end" onclick="bfGlossaryReload()">Show</button>
    </div>
    <datalist id="gllangs">${langOpts}</datalist>
    <div class="gl-add">
      <input class="inp" id="gl_src" placeholder="Source term (e.g. the Grange)">
      <span style="color:var(--faint)">→</span>
      <input class="inp" id="gl_tgt" placeholder="Translation (e.g. la Grange)">
      <select class="inp" id="gl_cat" style="max-width:140px">${GL_CATEGORIES.map(c => `<option value="${c}">${c}</option>`).join("")}</select>
      <button class="btn btn-primary" style="white-space:nowrap;padding:11px 18px" onclick="bfGlossaryAdd()">Add term</button>
    </div>
    <div class="gl-status" id="gl_status"></div>
    <div class="gl-table" id="gl_table"><div class="empty" style="margin-top:20px">Loading…</div></div></div>`;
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
  if (!g.terms.length) { box.innerHTML = `<div class="empty" style="margin-top:20px">No terms for ${esc(g.from)} → ${esc(g.to)} yet.</div>`; return; }
  const rows = g.terms.map(t => `<div class="gl-row">
    <div class="gl-c s">${esc(t.source)}</div><div class="gl-c t">${esc(t.target)}</div>
    <div class="gl-c cat">${esc(t.category || "")}</div>
    <div class="gl-c x" title="Remove" onclick="bfGlossaryRemove(${Number(t.id)})">×</div></div>`).join("");
  box.innerHTML = `<div class="gl-head"><div>Source</div><div>Translation</div><div>Category</div><div></div></div>${rows}
    <div class="gl-foot">${g.terms.length} term${g.terms.length === 1 ? "" : "s"} · global scope · ${esc(g.from)} → ${esc(g.to)}</div>`;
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
  if (!source || !target) { status.textContent = "enter a source term and its translation"; return; }
  status.textContent = "saving…";
  try {
    const r = await bfFetch("/api/glossary", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ source, target, category, scope: "global", source_language: g.from, target_language: g.to, always_active: true }),
    });
    const j = await r.json();
    if (!r.ok) { status.textContent = j.error || "could not add term"; return; }
    status.textContent = ""; $("#gl_src").value = ""; $("#gl_tgt").value = "";
    loadGlossary();
  } catch (e) { status.textContent = "could not add term"; }
}
async function bfGlossaryRemove(id) {
  try { await bfFetch("/api/glossary/" + id, { method: "DELETE" }); loadGlossary(); } catch (e) {}
}

/* ---------------- Style sheets (store CRUD parity with `bookforge style`) ---------------- */
// The store keys a sheet on (scope, scope_id, target_language) and keeps its
// full TOML verbatim, so the form edits exactly those fields plus the raw
// content; there is intentionally no name or source-language field because the
// storage schema has neither.
const STYLE_SCOPE_KINDS = [["global","Global"],["series","Series"],["book","Book"]];
const GL_GENDERS = ["", "m", "f", "n"];
function freshStyleEditor(language) {
  return { targetLanguage: language || "Italian", scope: "global", scopeId: "", content: "", editing: null };
}
function styleContentTemplate(editor) {
  const lines = [
    "[meta]",
    "schema_version = 1",
    `target_language = "${editor.targetLanguage}"`,
    "",
    "[meta.scope]",
    `kind = "${editor.scope}"`,
  ];
  if (editor.scope !== "global" && editor.scopeId) lines.push(`id = "${editor.scopeId}"`);
  lines.push("", "[register]", "[voice]", "[do_not]", "");
  return lines.join("\n");
}
function renderStyles(stage) {
  if (!App.styles) App.styles = { editor: null, items: [] };
  if (!App.styles.editor) App.styles.editor = freshStyleEditor(App.options.languages?.includes("Italian") ? "Italian" : undefined);
  const ed = App.styles.editor;
  stage.innerHTML = `<div class="wrap">
    <div class="pagehead"><div><h1>Styles</h1><p>Per-language register, voice and do-not rules folded into every translation run for that language.</p></div></div>
    <div class="gl-add" style="flex-wrap:wrap">
      <input class="inp" id="st_target" list="langopts" placeholder="Target language (e.g. Italian)" style="max-width:220px" value="${esc(ed.targetLanguage)}">
      <select class="inp" id="st_scope" style="max-width:150px" onchange="bfStylePickScope(this.value)">${STYLE_SCOPE_KINDS.map(([k,l]) => `<option value="${k}" ${ed.scope===k?"selected":""}>${l}</option>`).join("")}</select>
      ${ed.scope !== "global" ? `<input class="inp" id="st_scope_id" placeholder="${ed.scope === "book" ? "Book id" : "Series id"} (required)" style="max-width:180px" value="${esc(ed.scopeId)}">` : ""}
      <textarea class="inp" id="st_content" rows="7" spellcheck="false" style="flex-basis:100%" placeholder="[meta] … schema_version = 1 …">${esc(ed.content)}</textarea>
      <span class="grow"></span>${ed.editing ? `<button class="btn btn-primary" onclick="bfStyleSave()">Save changes</button><button class="btn btn-ghost" onclick="bfStyleCancelEdit()">Cancel</button>` : `<button class="btn btn-primary" onclick="bfStyleAdd()">Add sheet</button>`}
    </div>
    <datalist id="langopts">${(App.options.languages || []).map(l => `<option value="${esc(l)}">`).join("")}</datalist>
    <div class="gl-status" id="st_status"></div>
    <div class="gl-table" id="st_table"><div class="empty" style="margin-top:20px">Loading…</div></div></div>`;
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
  if (!st.items.length) { box.innerHTML = `<div class="empty" style="margin-top:20px">No style sheets stored yet.</div>`; return; }
  const rows = st.items.map(t => `<div class="gl-row">
    <div class="gl-c s mono">${esc(String(t.id))}</div>
    <div class="gl-c t">${esc(t.target_language)}</div>
    <div class="gl-c cat">${esc(t.scope || "global")}${t.scope_id ? ` · ${esc(t.scope_id)}` : ""}</div>
    <div class="gl-c cat mono" title="fingerprint">${esc(shorten(t.fingerprint || "", 12))}</div>
    <div class="gl-c x" style="display:flex;gap:10px">
      <span title="Edit" style="cursor:pointer" onclick="bfStyleEdit(${Number(t.id)})">✎</span>
      <span title="Delete" style="cursor:pointer;color:var(--bad)" onclick="bfStyleRemove(${Number(t.id)})">×</span>
    </div></div>`).join("");
  box.innerHTML = `<div class="gl-head"><div>ID</div><div>Target</div><div>Scope</div><div>Fingerprint</div><div></div></div>${rows}
    <div class="gl-foot">${st.items.length} sheet${st.items.length === 1 ? "" : "s"} stored</div>`;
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
function bfStyleCancelEdit() { App.styles.editor = freshStyleEditor(); loadStyles(); renderStyles($("#stage")); }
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
  const payload = {
    target_language: ed.targetLanguage,
    content_toml: ed.content,
    scope: ed.scope,
  };
  if (ed.scope !== "global") payload.scope_id = ed.scopeId;
  return payload;
}
async function bfStyleAdd() {
  const status = $("#st_status"), payload = stylePayloadFromForm();
  if (!payload.target_language) { status.textContent = "choose a target language"; return; }
  if (!payload.content_toml.trim()) { status.textContent = "paste or generate the TOML content"; return; }
  status.textContent = "saving…";
  try {
    const r = await bfFetch("/api/styles", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(payload),
    });
    const j = await r.json();
    if (!r.ok) { status.textContent = j.error || "could not save the style sheet"; return; }
    status.textContent = ""; App.styles.editor = freshStyleEditor(payload.target_language);
    loadStyles();
  } catch (e) { status.textContent = "could not save the style sheet"; }
}
async function bfStyleSave() {
  const ed = App.styles.editor, status = $("#st_status");
  if (!ed || !ed.editing) return;
  const payload = stylePayloadFromForm();
  if (!payload.content_toml.trim()) { status.textContent = "the TOML content is required"; return; }
  status.textContent = "saving…";
  try {
    const body = { content_toml: payload.content_toml };
    if (payload.target_language) body.target_language = payload.target_language;
    const r = await bfFetch(`/api/styles/${encodeURIComponent(ed.editing)}`, {
      method: "PUT",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(body),
    });
    const j = await r.json();
    if (!r.ok) { status.textContent = j.error || "could not save the style sheet"; return; }
    status.textContent = ""; App.styles.editor = freshStyleEditor(payload.target_language);
    loadStyles();
  } catch (e) { status.textContent = "could not save the style sheet"; }
}
async function bfStyleRemove(id) {
  const status = $("#st_status"); if (status) status.textContent = "deleting…";
  try {
    const r = await bfFetch(`/api/styles/${id}`, { method: "DELETE" });
    const j = await r.json().catch(() => ({}));
    if (!r.ok) { status.textContent = j.error || "delete failed"; return; }
    if (status) status.textContent = "";
    loadStyles();
  } catch (e) { if (status) status.textContent = "delete failed"; }
}

/* ---------------- Entities (store CRUD parity with `bookforge entities`) ---------------- */
function freshEntityEditor() { return { editing: null, scope: "global", scopeId: "" }; }
function renderEntities(stage) {
  if (!App.entities) App.entities = { editor: freshEntityEditor(), items: [] };
  const ed = App.entities.editor;
  const langOpts = (App.options.languages || []).map(l => `<option value="${esc(l)}">`).join("");
  const title = ed.editing ? `Editing entity #${ed.editing}` : "Add an entity";
  stage.innerHTML = `<div class="wrap">
    <div class="pagehead"><div><h1>Entities</h1><p>Name-level guidance: how recurring characters, places and objects render across scopes and books.</p></div></div>
    <div class="gl-add" style="flex-wrap:wrap">
      <input class="inp" id="en_source" placeholder="Source name (e.g. Frodo Baggins)" style="max-width:240px">
      <span style="color:var(--faint)">→</span>
      <input class="inp" id="en_target" placeholder="Rendered name" style="max-width:240px">
      <select class="inp" id="en_gender" style="max-width:130px"><option value="">gender —</option>${GL_GENDERS.filter(Boolean).map(g => `<option value="${g}">${g}</option>`).join("")}</select>
      <input class="inp" id="en_role" placeholder="Role (optional)" style="max-width:180px">
      <input class="inp" id="en_notes" placeholder="Notes (optional)" style="flex-basis:46%">
      <input class="inp" id="en_source_lang" list="entlangs" placeholder="Source language" style="max-width:170px" value="${esc(App.options.languages?.includes("English") ? "English" : "")}">
      <input class="inp" id="en_target_lang" list="entlangs" placeholder="Target language" style="max-width:170px" value="${esc(App.options.languages?.includes("Italian") ? "Italian" : "")}">
      <select class="inp" id="en_scope" style="max-width:130px">${STYLE_SCOPE_KINDS.map(([k, l]) => `<option value="${k}" ${ed.scope === k ? "selected" : ""}>${l}</option>`).join("")}</select>
      ${ed.scope !== "global" ? `<input class="inp" id="en_scope_id" placeholder="${ed.scope === "book" ? "Book id" : "Series id"} (required)" style="max-width:170px" value="${esc(ed.scopeId || "")}">` : ""}
      <span class="grow"></span>${ed.editing ? `<button class="btn btn-primary" onclick="bfEntitySave()">Save changes</button><button class="btn btn-ghost" onclick="bfEntityCancelEdit()">Cancel</button>` : `<button class="btn btn-primary" onclick="bfEntityAdd()">Add entity</button>`}
      <div class="keyline" style="flex-basis:100%;margin-top:6px">${esc(title)}</div>
    </div>
    <datalist id="entlangs">${langOpts}</datalist>
    <div class="gl-status" id="en_status"></div>
    <div class="gl-table" id="en_table"><div class="empty" style="margin-top:20px">Loading…</div></div></div>`;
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
  if (!en.items.length) { box.innerHTML = `<div class="empty" style="margin-top:20px">No entities stored yet.</div>`; return; }
  const rows = en.items.map(t => `<div class="gl-row">
    <div class="gl-c s mono">${esc(String(t.id))}</div>
    <div class="gl-c s">${esc(t.source)}</div><div class="gl-c t">${esc(t.target)}</div>
    <div class="gl-c cat">${esc(t.gender || "")}${t.role ? ` · ${esc(t.role)}` : ""}</div>
    <div class="gl-c cat">${esc(t.source_language)} → ${esc(t.target_language)}</div>
    <div class="gl-c x" style="display:flex;gap:10px">
      <span title="Edit" style="cursor:pointer" onclick="bfEntityEdit(${Number(t.id)})">✎</span>
      <span title="Delete" style="cursor:pointer;color:var(--bad)" onclick="bfEntityRemove(${Number(t.id)})">×</span>
    </div></div>`).join("");
  box.innerHTML = `<div class="gl-head"><div>ID</div><div>Source</div><div>Rendered</div><div>Gender · Role</div><div>Languages</div><div></div></div>${rows}
    <div class="gl-foot">${en.items.length} entit${en.items.length === 1 ? "y" : "ies"} stored</div>`;
}
function entityEditorOpen(id) {
  const item = (App.entities.items || []).find(row => Number(row.id) === Number(id));
  if (!item) return false;
  Object.assign(App.entities.editor, { editing: id, scope: item.scope || "global", scopeId: item.scope_id || "" });
  renderEntities($("#stage"));
  const set = (sel, value) => { const el = $(sel); if (el) el.value = value == null ? "" : value; };
  set("#en_source", item.source); set("#en_target", item.target);
  set("#en_gender", item.gender || ""); set("#en_role", item.role || ""); set("#en_notes", item.notes || "");
  set("#en_source_lang", item.source_language); set("#en_target_lang", item.target_language);
  set("#en_scope", item.scope || "global"); set("#en_scope_id", item.scope_id || "");
  return true;
}
function bfEntityEdit(id) { if (!entityEditorOpen(id)) { const status = $("#en_status"); if (status) status.textContent = "reloading…"; loadEntities().then(() => entityEditorOpen(id)); } }
function bfEntityCancelEdit() { App.entities.editor = freshEntityEditor(); loadEntities().then(() => renderEntities($("#stage"))); }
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
  if (!payload.source_name || !payload.target_name) { status.textContent = "enter both names"; return; }
  if (!payload.source_language || !payload.target_language) { status.textContent = "enter the language pair"; return; }
  if (payload.scope !== "global" && !payload.scope_id) { status.textContent = `${payload.scope} scope needs an id`; return; }
  status.textContent = "saving…";
  try {
    const r = await bfFetch("/api/entities", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(payload),
    });
    const j = await r.json();
    if (!r.ok) { status.textContent = j.error || "could not save the entity"; return; }
    status.textContent = ""; loadEntities();
  } catch (e) { status.textContent = "could not save the entity"; }
}
async function bfEntitySave() {
  const ed = App.entities.editor, status = $("#en_status");
  if (!ed || !ed.editing) return;
  const payload = entityPayloadFromForm(false);
  if (!payload.target_name) { status.textContent = "the rendered name is required"; return; }
  status.textContent = "saving…";
  try {
    const r = await bfFetch(`/api/entities/${encodeURIComponent(ed.editing)}`, {
      method: "PUT",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(payload),
    });
    const j = await r.json();
    if (!r.ok) { status.textContent = j.error || "could not save the entity"; return; }
    status.textContent = ""; bfEntityCancelEdit();
  } catch (e) { status.textContent = "could not save the entity"; }
}
async function bfEntityRemove(id) {
  const status = $("#en_status"); if (status) status.textContent = "deleting…";
  try {
    const r = await bfFetch(`/api/entities/${id}`, { method: "DELETE" });
    const j = await r.json().catch(() => ({}));
    if (!r.ok) { status.textContent = j.error || "delete failed"; return; }
    if (status) status.textContent = "";
    loadEntities();
  } catch (e) { if (status) status.textContent = "delete failed"; }
}

/* ---------------- boot ---------------- */
async function loadOptions() {
  try { const r = await bfFetch("/api/options");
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
  App.audioSelected = localStorage.getItem("bf-audiobook-id");
  await Promise.all([loadOptions(), loadProviderStatus()]);
  render();
  // Keep the library list live while it's on screen (statuses/progress advance).
  setInterval(() => { if (App.screen === "library") loadLibraryJobs(); }, 4000);
}
boot();
