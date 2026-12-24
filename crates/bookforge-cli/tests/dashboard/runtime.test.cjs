const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const source = fs.readFileSync(process.env.BOOKFORGE_DASHBOARD_JS || path.join(__dirname, '../../src/commands/serve/dashboard.js'), 'utf8');

async function dashboard() {
  const nodes = new Map();
  const node = () => ({ innerHTML: '', textContent: '', style: {}, classList: { toggle() {}, add() {}, remove() {} }, setAttribute() {}, querySelector() { return null; } });
  for (const id of ['#stage', '#grid', '#nav', '#toast', '#sun', '#moon', '#audio-progress']) nodes.set(id, node());
  const calls = [], redirects = [];
  let respond = () => ({ ok: true, json: async () => [] });
  const context = vm.createContext({
    console, URL, URLSearchParams, FormData, Blob, encodeURIComponent, AbortController, TextDecoder,
    document: { querySelector: id => nodes.get(id) || null, querySelectorAll: () => [], documentElement: node(), createElement: node, body: { appendChild(n) { nodes.set('#' + n.id, n); } } },
    localStorage: { getItem() { return null; }, setItem() {} },
    location: { replace: url => redirects.push(url) },
    setTimeout() {}, clearTimeout() {}, setInterval() {}, clearInterval() {},
    fetch: async (...args) => { calls.push(args); return respond(...args); },
    EventSource: class { addEventListener() {} close() {} },
  });
  await vm.runInContext(source, context);
  // The boot renderer starts loading the library without awaiting it.
  await context.loadLibraryJobs();
  calls.length = 0;
  return { context, nodes, calls, redirects, run: code => vm.runInContext(code, context), respond: fn => { respond = fn; } };
}
const hostile = `<img src=x onerror="alert(1)">&'`;
const escaped = '&lt;img src=x onerror=&quot;alert(1)&quot;&gt;&amp;&#39;';

test('escaping handles markup, quotes, null and scalar values', async () => {
  const d = await dashboard();
  assert.equal(d.context.esc(hostile), escaped);
  assert.equal(d.context.esc(null), '');
  assert.equal(d.context.esc(42), '42');
});

test('library renders escaped translation and audiobook fields from real GET responses', async () => {
  const d = await dashboard();
  d.respond(url => ({ ok: true, json: async () => url === '/api/jobs' ? [{ id: hostile, provider: hostile, model: hostile, status: 'done', target_lang: hostile, done: 1, total_segments: 1 }] : [{ id: hostile, title: hostile, status: 'succeeded' }] }));
  await d.context.loadLibraryJobs();
  assert.deepEqual(d.calls.map(c => c[0]), ['/api/jobs', '/api/audiobooks']);
  const html = d.nodes.get('#grid').innerHTML;
  assert.ok(html.includes(`bfOpenJob('${escaped}'`));
  assert.ok(html.includes(`bfOpenAudiobook('${escaped}'`));
  assert.ok(html.includes(`<div class="book-title">${escaped}</div>`));
  assert.ok(!html.includes(hostile));
});

test('progress, event messages and audiobook source paths are escaped', async () => {
  const d = await dashboard();
  d.context.hostile = hostile;
  d.run('App.selected = hostile');
  d.respond(url => ({ ok: !url.endsWith('/reconfigure'), json: async () => ({ id: hostile, provider: hostile, model: hostile, status: 'done' }) }));
  const stage = { innerHTML: '' };
  await d.context.renderProgress(stage);
  assert.ok(stage.innerHTML.includes(`<div class="t">${escaped}</div>`));
  assert.ok(!stage.innerHTML.includes(hostile));
  const event = d.context.fmtEvent({ Warning: { kind: 'test', message: hostile } });
  assert.ok(event.includes(escaped), event);
  d.run('App.audioWizard = freshAudioWizard(); App.audioWizard.sourceJobId = "job"; App.audioWizard.sourcePath = hostile');
  d.context.renderAudiobook(stage);
  assert.ok(stage.innerHTML.includes(`<div class="fname">${escaped}</div>`));
  d.run('App.screen = "audiobook"; App.audioSelected = "audio"');
  d.respond(() => ({ ok: true, json: async () => ({ status: 'succeeded', warnings: [{ message: hostile }] }) }));
  await d.context.pollAudiobook('audio');
  assert.ok(d.nodes.get('#audio-progress').innerHTML.includes(`<div class="audio-warning">${escaped}</div>`));
});

test('control requests encode IDs and preserve method, JSON headers and body', async () => {
  const d = await dashboard();
  d.respond(() => ({ ok: true, json: async () => ({}) }));
  await d.context.bfJobControl('a/b ?', 'resume', 'test-key');
  assert.equal(d.calls[0][0], '/api/jobs/a%2Fb%20%3F/resume');
  assert.deepEqual(JSON.parse(JSON.stringify(d.calls[0][1])), { method: 'POST', headers: { 'content-type': 'application/json' }, body: '{"api_key":"test-key"}' });
  await d.context.bfJobControl('job', 'pause');
  assert.deepEqual(JSON.parse(JSON.stringify(d.calls[1][1])), { method: 'POST' });
});

test('sign-out posts logout before redirect, including a failed transport', async () => {
  for (const fail of [false, true]) {
    const d = await dashboard();
    d.respond(() => { assert.equal(d.redirects.length, 0); if (fail) throw new Error('offline'); return { ok: true }; });
    await d.context.bfSignOut();
    assert.equal(d.calls[0][0], '/api/auth/logout');
    assert.equal(d.calls[0][1].method, 'POST');
    assert.deepEqual(d.redirects, ['/']);
  }
});

test('unauthorized metadata shows a single signed-out notice', async () => {
  const d = await dashboard();
  d.respond(() => ({ ok: false, status: 401 }));
  await d.context.loadOptions();
  const notice = d.nodes.get('#auth-notice');
  assert.match(notice.textContent, /session expired or signed out/);
  await d.context.loadProviderStatus();
  assert.equal(d.nodes.get('#auth-notice'), notice);
});

test('wizard estimate sends resolved profile, qa, and context_window and separates primary vs pass costs', async () => {
  const d = await dashboard();
  const costbox = { innerHTML: '', textContent: '' };
  d.nodes.set('#costbox', costbox);
  d.nodes.set('#wizbody', { innerHTML: '', textContent: '' });
  d.run(`
    App.screen = "wizard";
    App.options.providers = [
      { id: "deepseek", label: "DeepSeek", default_model: "deepseek-v4-flash", models: ["deepseek-v4-flash"] },
      { id: "openrouter", label: "OpenRouter", default_model: "openai/gpt-5.1", models: ["openai/gpt-5.1"] },
    ];
    App.wizard = freshWizard();
    App.wizard.step = 3;
    App.wizard.file = new Blob(["epub"], { type: "application/epub+zip" });
    App.wizard.fileName = "book.epub";
    App.wizard.from = "English";
  `);
  d.respond((url, opts) => {
    assert.equal(url, '/api/estimate');
    assert.equal(opts.body.get('profile'), 'balanced');
    assert.equal(opts.body.get('qa'), 'suspicious');
    assert.equal(opts.body.get('context_window'), '3');
    assert.equal(opts.body.get('source'), 'English');
    assert.equal(opts.body.get('target'), 'Italian');
    assert.equal(opts.body.get('provider'), 'deepseek');
    assert.equal(opts.body.get('model'), 'deepseek-v4-flash');
    assert.ok(opts.signal instanceof AbortSignal);
    return {
      ok: true,
      json: async () => ({
        segments: 1171,
        source_tokens: 100000,
        prompt_overhead_tokens: 48000,
        input_tokens: 148000,
        output_tokens: 115000,
        profile: 'balanced',
        context_window: 3,
        qa: 'suspicious',
        provider: 'deepseek',
        model: 'deepseek-v4-flash',
        pricing_source: 'bundled pricing/providers.json',
        pricing_updated_at: '2026-06-20',
        cost_usd: 0.42,
        est_cost_usd_passes: { 'qa review': 0.11, 'repair share': 0.02 },
        est_cost_usd_total: 0.55,
      }),
    };
  });
  await d.context.requestEstimate();
  assert.equal(d.run('App.wizard.estimate.profile'), 'balanced');
  assert.ok(costbox.innerHTML.includes('Primary translation estimate'));
  assert.ok(costbox.innerHTML.includes('$0.42'));
  assert.ok(costbox.innerHTML.includes('Optional passes (suspicious QA)'));
  assert.ok(costbox.innerHTML.includes('Total incl. passes: $0.55'));
  assert.ok(costbox.innerHTML.includes('updated 2026-06-20'));
  assert.ok(costbox.innerHTML.includes('prompt/context'));

  // Unpriced model must render Unavailable, never $0.00.
  d.respond(() => ({
    ok: true,
    json: async () => ({
      segments: 10,
      source_tokens: 500,
      prompt_overhead_tokens: 300,
      input_tokens: 800,
      output_tokens: 575,
      profile: 'balanced',
      context_window: 3,
      qa: 'suspicious',
      provider: 'openai-compatible',
      model: 'custom-unpriced',
      pricing_source: 'bundled pricing/providers.json',
      pricing_updated_at: '2026-06-20',
      cost_usd: null,
      est_cost_usd_passes: { 'qa review': null },
      est_cost_usd_total: null,
    }),
  }));
  await d.context.requestEstimate();
  assert.ok(costbox.innerHTML.includes('Unavailable (unpriced)'));
  assert.ok(!costbox.innerHTML.includes('$0.00'));
});

test('rapid provider/model switches abort obsolete requests and ignore delayed out-of-order replies', async () => {
  const d = await dashboard();
  const costbox = { innerHTML: '', textContent: '' };
  d.nodes.set('#costbox', costbox);
  d.nodes.set('#wizbody', { innerHTML: '', textContent: '' });
  d.run(`
    App.screen = "wizard";
    App.options.providers = [
      { id: "deepseek", label: "DeepSeek", default_model: "deepseek-v4-flash", models: ["deepseek-v4-flash"] },
      { id: "openrouter", label: "OpenRouter", default_model: "anthropic/claude-opus-5", models: ["anthropic/claude-opus-5"] },
    ];
    App.wizard = freshWizard();
    App.wizard.step = 3;
    App.wizard.file = new Blob(["epub"], { type: "application/epub+zip" });
    App.wizard.fileName = "book.epub";
  `);

  const pending = [];
  d.respond((url, opts) => new Promise(resolve => {
    pending.push({ model: opts.body.get('model'), qa: opts.body.get('qa'), ctx: opts.body.get('context_window'), signal: opts.signal, resolve });
  }));

  // 1. Trigger initial estimate for deepseek-v4-flash (held in-flight).
  const firstPromise = d.context.requestEstimate();
  assert.equal(pending.length, 1);
  assert.equal(pending[0].model, 'deepseek-v4-flash');
  assert.equal(pending[0].signal.aborted, false);

  // 2. Rapidly switch provider -> openrouter (aborts request #1 and starts request #2).
  d.context.bfPickProvider('openrouter');
  assert.equal(pending[0].signal.aborted, true, 'superseded estimate request must be aborted');
  assert.equal(pending.length, 2);
  assert.equal(pending[1].model, 'anthropic/claude-opus-5');
  assert.equal(pending[1].signal.aborted, false);

  // 3. Resolve request #2 FIRST, then resolve the delayed request #1 AFTERWARD.
  pending[1].resolve({
    ok: true,
    json: async () => ({
      segments: 100, input_tokens: 2000, output_tokens: 1500, source_tokens: 1200,
      prompt_overhead_tokens: 800, profile: 'balanced', context_window: 3, qa: 'suspicious',
      provider: 'openrouter', model: 'anthropic/claude-opus-5',
      pricing_source: 'bundled pricing/providers.json', pricing_updated_at: '2026-06-20',
      cost_usd: 1.25, est_cost_usd_passes: { 'qa review': 0.25 }, est_cost_usd_total: 1.50,
    }),
  });
  await new Promise(r => setImmediate(r));
  assert.equal(d.run('App.wizard.estimate.model'), 'anthropic/claude-opus-5');
  assert.equal(d.run('App.wizard.estimate.cost_usd'), 1.25);

  // Delayed reply from earlier deepseek request arrives now (even without rejecting on abort).
  pending[0].resolve({
    ok: true,
    json: async () => ({
      segments: 100, input_tokens: 2000, output_tokens: 1500, source_tokens: 1200,
      prompt_overhead_tokens: 800, profile: 'balanced', context_window: 3, qa: 'suspicious',
      provider: 'deepseek', model: 'deepseek-v4-flash',
      pricing_source: 'bundled pricing/providers.json', pricing_updated_at: '2026-06-20',
      cost_usd: 0.05, est_cost_usd_passes: { 'qa review': 0.01 }, est_cost_usd_total: 0.06,
    }),
  });
  await firstPromise;
  await new Promise(r => setImmediate(r));

  assert.equal(
    d.run('App.wizard.estimate.model'),
    'anthropic/claude-opus-5',
    'delayed stale estimate reply must never overwrite the newer selected model'
  );
  assert.equal(d.run('App.wizard.estimate.cost_usd'), 1.25);

  // 4. Cycling QA or context window invalidates the quote and sends the updated values.
  d.context.bfCycleQa();
  assert.equal(pending.length, 3);
  assert.equal(pending[2].qa, 'all');
  d.context.bfCycleContext();
  assert.equal(pending[2].signal.aborted, true);
  assert.equal(pending.length, 4);
  assert.equal(pending[3].ctx, '4');
});

test('library, progress, and validation render authenticated EPUB download links and fast exit-3 launches open review', async () => {
  const d = await dashboard();
  d.respond(url => ({
    ok: true,
    json: async () => url === '/api/jobs'
      ? [{
          id: 'job_dl',
          provider: 'mock',
          model: 'mock-prefix-target',
          status: 'succeeded',
          target_lang: 'Italian',
          input_path: '.bookforge/serve-uploads/1765999999000-1-novel.epub',
          output_path: '.bookforge/serve-uploads/1765999999000-1-novel.Italian.epub',
          output_exists: true,
          output_is_draft: false,
          download_url: '/api/jobs/job_dl/epub',
          download_filename: 'novel.Italian.epub',
          done: 4,
          total_segments: 4,
        }]
      : [],
  }));
  await d.context.loadLibraryJobs();
  const gridHtml = d.nodes.get('#grid').innerHTML;
  assert.ok(gridHtml.includes('/api/jobs/job_dl/epub'), 'library card must link to EPUB download route');
  assert.ok(gridHtml.includes('Download EPUB'));
  assert.ok(gridHtml.includes('novel.Italian.epub'));

  // Fast exit-3 launch returning a durable job_id navigates straight to review without polling.
  const launchstatus = { innerHTML: '', textContent: '' };
  const wiznext = { disabled: false, style: {}, textContent: 'Start translation' };
  d.nodes.set('#launchstatus', launchstatus);
  d.nodes.set('#wiznext', wiznext);
  d.run(`
    App.screen = "wizard";
    App.wizard = freshWizard();
    App.wizard.step = 3;
    App.wizard.provider = "mock";
    App.wizard.model = "mock-malformed-json";
    App.wizard.file = new Blob(["epub"], { type: "application/epub+zip" });
    App.wizard.fileName = "novel.epub";
  `);
  d.respond(url => {
    if (url === '/api/translate') {
      return {
        ok: true,
        json: async () => ({
          ok: true,
          job_id: 'job_fast_review',
          input_path: '.bookforge/serve-uploads/1-novel.epub',
          completed_immediately: true,
          completed_with_failures: true,
        }),
      };
    }
    if (url.endsWith('/review')) {
      return { ok: true, json: async () => ({ segments: [], source_language: 'English', target_language: 'Italian', totals: {} }) };
    }
    return { ok: true, json: async () => ({ id: 'job_fast_review', status: 'needs_review', output_exists: true, output_is_draft: true, download_url: '/api/jobs/job_fast_review/epub', download_filename: 'novel.Italian.draft.epub', output_path: 'out.epub' }) };
  });
  await d.context.launchTranslation();
  assert.equal(d.run('App.screen'), 'review');
  assert.equal(d.run('App.selected'), 'job_fast_review');

  // Timeout on trySelectPending re-enables form and links to Library.
  let reenabled = false;
  await d.context.trySelectPending('missing.epub', 26, () => { reenabled = true; });
  assert.equal(reenabled, true);
  assert.ok(launchstatus.innerHTML.includes('Open Library'));
});

function reviewDoc(overrides) {
  return Object.assign({
    source_language: 'English',
    target_language: 'Italian',
    totals: {},
    segments: [
      { segment_id: 'seg_a', chapter_id: 'c1', ordinal: 1, status: 'needs_review', flagged: false, source_text: 'Hello', target_text: 'Ciao', blocks: [{ block_id: 'b1', target_text: 'Ciao' }] },
      { segment_id: 'seg_b', chapter_id: 'c1', ordinal: 2, status: 'failed', flagged: false, source_text: 'World', target_text: 'Mondo', blocks: [{ block_id: 'b2', target_text: 'Mondo' }] },
    ],
  }, overrides || {});
}

test('flagging and navigating keep unsaved review drafts verbatim, keyed by segment', async () => {
  const d = await dashboard();
  d.run('App.selected = "job_r"; App.screen = "review"');
  d.respond(url => ({
    ok: true,
    json: async () => url.endsWith('/review') ? reviewDoc() : (url.endsWith('/flag') ? { flagged: true } : { id: 'job_r', status: 'needs_review' }),
  }));
  await d.context.renderReview(d.nodes.get('#stage'));
  d.context.bfReviewDraftInput('seg_a', 'b1', 'Ciao <draft> & "quoted"');
  await d.context.bfReviewFlag();
  assert.equal(d.run('App.review.doc.segments[0].flagged'), true);
  assert.equal(d.run('App.review.drafts.seg_a.b1'), 'Ciao <draft> & "quoted"');
  let html = d.nodes.get('#stage').innerHTML;
  assert.ok(html.includes('Ciao &lt;draft&gt; &amp; &quot;quoted&quot;</textarea>'), 'flag must not replace unsaved text');
  assert.ok(html.includes('unsaved draft'));

  d.context.bfReviewNav(1);
  d.context.bfReviewFilter('warnings');
  d.context.bfReviewPick(0);
  html = d.nodes.get('#stage').innerHTML;
  assert.ok(html.includes('Ciao &lt;draft&gt; &amp; &quot;quoted&quot;</textarea>'), 'navigation must keep drafts');

  // Leaving Review with a dirty draft asks first; declining keeps the user on Review.
  const prompts = [];
  d.context.window = { confirm: msg => { prompts.push(msg); return false; }, alert() {} };
  d.context.bfGo('library');
  assert.equal(d.run('App.screen'), 'review');
  assert.match(prompts[0], /1 unsaved review draft/);
});

test('saving a correction invalidates validation and a changed digest forces a fresh validate', async () => {
  const d = await dashboard();
  d.run('App.selected = "job_v"; App.screen = "review"');
  let digest = 'a'.repeat(64);
  d.respond((url, opts) => {
    if (url.endsWith('/review')) return { ok: true, json: async () => reviewDoc() };
    if (url.endsWith('/translation')) {
      digest = 'b'.repeat(64);
      return { ok: true, json: async () => ({ job_status: 'needs_review', output_sha256: digest, output_path: 'out.epub', output_exists: true, download_url: '/api/jobs/job_v/epub' }) };
    }
    if (url.endsWith('/validate')) return { ok: true, json: async () => ({ output_sha256: digest, validated_at_ms: 1, epubcheck: {}, bookforge_validators: { status: 'passed', messages: [] } }) };
    return { ok: true, json: async () => ({ id: 'job_v', status: 'needs_review', output_sha256: digest }) };
  });

  // Validate once at digest A.
  d.run('App.screen = "validation"');
  await d.context.renderValidation(d.nodes.get('#stage'));
  assert.equal(d.calls.filter(c => c[0].endsWith('/validate')).length, 1);
  // Revisit with unchanged digest: cached result, zero new validations.
  await d.context.renderValidation(d.nodes.get('#stage'));
  assert.equal(d.calls.filter(c => c[0].endsWith('/validate')).length, 1);

  // Save a correction: cache dropped, digest now B.
  d.run('App.screen = "review"');
  await d.context.renderReview(d.nodes.get('#stage'));
  d.context.bfReviewDraftInput('seg_a', 'b1', 'Ciao corretto');
  await d.context.bfReviewSave();
  const save = d.calls.find(c => c[0].endsWith('/translation'));
  assert.deepEqual(JSON.parse(save[1].body), { blocks: [{ block_id: 'b1', text: 'Ciao corretto' }] });
  assert.equal(d.run('App.validation.job_v'), undefined);
  assert.equal(d.run('App.review.drafts.seg_a'), undefined);
  assert.equal(d.run('App.review.jobMeta.output_sha256'), 'b'.repeat(64));

  d.run('App.screen = "validation"');
  await d.context.renderValidation(d.nodes.get('#stage'));
  assert.equal(d.calls.filter(c => c[0].endsWith('/validate')).length, 2, 'revisit after save must re-validate');

  // Even if the cache survived (e.g. edit from another tab), a digest mismatch re-validates.
  d.run(`App.validation.job_v.output_sha256 = "${'c'.repeat(64)}"`);
  await d.context.renderValidation(d.nodes.get('#stage'));
  assert.equal(d.calls.filter(c => c[0].endsWith('/validate')).length, 3);
});

test('queueing retries shows unresolved counts and resumes directly from the browser', async () => {
  const d = await dashboard();
  d.run('App.selected = "job_q"; App.screen = "review"');
  d.respond((url, opts) => {
    if (url.endsWith('/review')) return { ok: true, json: async () => reviewDoc() };
    if (url.endsWith('/segments/seg_a/retry')) return { ok: true, json: async () => ({ retry_pending: true, queued_count: 1, unresolved: 2 }) };
    if (url.endsWith('/resume')) return { ok: true, json: async () => ({ mode: 'spawned', pid: 42 }) };
    if (url.endsWith('/retry')) return { ok: true, json: async () => ({ retried: 2, unresolved: 2, retry_pending: 2 }) };
    return { ok: true, json: async () => ({ id: 'job_q', status: 'stopped' }) };
  });
  await d.context.renderReview(d.nodes.get('#stage'));
  await d.context.bfReviewRetrySubmit();
  let html = d.nodes.get('#stage').innerHTML;
  assert.ok(html.includes('2 unresolved'), html);
  assert.ok(html.includes('1 queued'));
  assert.ok(html.includes('bfReviewResumeNow()'), 'review must offer a direct Resume now control');
  assert.ok(!/bookforge resume/.test(html), 'review must not tell the reader to run a CLI command');

  await d.context.bfReviewResumeNow();
  const resume = d.calls.find(c => c[0] === '/api/jobs/job_q/resume');
  assert.ok(resume, 'Resume now must POST /api/jobs/{id}/resume');
  assert.equal(resume[1].method, 'POST');
  assert.match(d.nodes.get('#stage').innerHTML, /Resume worker started \(PID 42\)/);

  // Progress screen retry: counts + Resume now button, no CLI instruction.
  const toast = d.nodes.get('#toast');
  await d.context.bfRetry('job_q');
  assert.ok(toast.innerHTML.includes('Queued 2 segments for retry (2 unresolved'), toast.innerHTML);
  assert.ok(toast.innerHTML.includes(`bfJobControl('job_q','resume')`));
  assert.ok(!/bookforge resume/.test(toast.innerHTML + toast.textContent));
});

test('navigation and upload use native buttons and review protects inline formatting markers', async () => {
  const d = await dashboard();
  d.context.renderNav();
  const navHtml = d.nodes.get('#nav').innerHTML;
  assert.ok(navHtml.includes('<button type="button" class="tab active" aria-current="page"'), navHtml);
  assert.ok(!navHtml.includes('<div class="tab'), navHtml);

  // Review formatting marker protection: deleting <m1> blocks save until restored.
  d.run('App.selected = "job_m"; App.screen = "review"');
  const statusEl = { textContent: '' };
  d.nodes.set('#rev-save-status', statusEl);
  const doc = {
    source_language: 'English',
    target_language: 'Italian',
    totals: {},
    segments: [{
      segment_id: 'seg_m',
      chapter_id: 'ch1',
      ordinal: 1,
      status: 'succeeded',
      flagged: false,
      source_text: 'Hello <m1>world</m1>.',
      target_text: 'Ciao <m1>mondo</m1>.',
      blocks: [{ block_id: 'b_m1', source_text: 'Hello <m1>world</m1>.', target_text: 'Ciao <m1>mondo</m1>.' }],
    }],
  };
  d.respond(url => ({ ok: true, json: async () => url.endsWith('/review') ? doc : { id: 'job_m', status: 'succeeded' } }));
  await d.context.renderReview(d.nodes.get('#stage'));
  assert.ok(d.nodes.get('#stage').innerHTML.includes('Protected formatting markers intact'));
  d.context.bfReviewDraftInput('seg_m', 'b_m1', 'Ciao mondo.');
  d.calls.length = 0;
  await d.context.bfReviewSave();
  assert.equal(d.calls.length, 0, 'save must be blocked while required formatting markers are missing');
  assert.match(statusEl.textContent, /keep required formatting markers/);
  d.context.bfReviewRestoreMarkers('seg_m', 'b_m1');
  assert.equal(d.context.missingFormatMarkers('Hello <m1>world</m1>.', d.run('App.review.drafts.seg_m.b_m1')).length, 0);
});

test('validation view distinguishes pre-existing source EPUBCheck errors from new regressions', async () => {
  const d = await dashboard();
  d.context.drawValidation({
    epubcheck: {
      ran: true,
      version: '5.3.0',
      status: 'pre_existing_errors',
      messages: [{ severity: 'error', code: 'RSC-005', location: 'OEBPS/ch1.xhtml(10,4)', text: 'legacy attribute' }],
      baseline: { source_path: 'src.epub', source_error_count: 1, pre_existing_error_count: 1, new_error_count: 0, new_errors: [] },
    },
    bookforge_validators: { status: 'valid', xml_valid: true, files_checked: 4, messages: [] },
  });
  let html = d.nodes.get('#stage').innerHTML;
  assert.ok(html.includes('Passed (0 new EPUBCheck regressions)'), html);
  assert.ok(html.includes('All 1 EPUBCheck error below already existed in the source EPUB'), html);
  assert.ok(html.includes('<div class="v good">0</div><div class="l">New errors</div>'), html);

  d.context.drawValidation({
    epubcheck: {
      ran: true,
      version: '5.3.0',
      status: 'errors',
      messages: [
        { severity: 'error', code: 'RSC-005', location: 'OEBPS/ch1.xhtml(10,4)', text: 'legacy attribute' },
        { severity: 'error', code: 'RSC-007', location: 'OEBPS/ch2.xhtml(8,2)', text: 'broken href' },
      ],
      baseline: { source_path: 'src.epub', source_error_count: 1, pre_existing_error_count: 1, new_error_count: 1, new_errors: [] },
    },
    bookforge_validators: { status: 'valid', xml_valid: true, files_checked: 4, messages: [] },
  });
  html = d.nodes.get('#stage').innerHTML;
  assert.ok(html.includes('Validation failed'), html);
  assert.ok(html.includes('1 new EPUBCheck regression detected (1 pre-existing error in source EPUB)'), html);
  assert.ok(html.includes('<div class="v bad">1</div><div class="l">New errors</div>'), html);
});

test('first-visit theme follows prefers-color-scheme and persists toggles', async () => {
  const stored = new Map();
  const nodes = new Map();
  const node = () => ({ innerHTML: '', textContent: '', style: {}, classList: { toggle() {}, add() {}, remove() {} }, setAttribute() {}, querySelector() { return null; } });
  for (const id of ['#stage', '#grid', '#nav', '#sun', '#moon']) nodes.set(id, node());
  const ctx = vm.createContext({
    console, URL, URLSearchParams, FormData, Blob, encodeURIComponent, AbortController, TextDecoder,
    window: { matchMedia: q => ({ matches: q === '(prefers-color-scheme: dark)' }), addEventListener() {} },
    document: { querySelector: id => nodes.get(id) || null, querySelectorAll: () => [], documentElement: node(), createElement: node, body: { appendChild() {} } },
    localStorage: { getItem: k => stored.get(k) ?? null, setItem: (k, v) => stored.set(k, v), removeItem: k => stored.delete(k) },
    location: { replace() {} },
    setTimeout() {}, clearTimeout() {}, setInterval() {}, clearInterval() {},
    fetch: async () => ({ ok: true, json: async () => [] }),
  });
  await vm.runInContext(source, ctx);
  assert.equal(vm.runInContext('App.theme', ctx), 'dark');
  ctx.bfTheme();
  assert.equal(vm.runInContext('App.theme', ctx), 'light');
  assert.equal(stored.get('bf-theme'), 'light');
});

test('library prefers OPF book_title and supports search and status filters', async () => {
  const d = await dashboard();
  d.respond(url => ({
    ok: true,
    json: async () => url === '/api/jobs'
      ? [
          { id: 'j1', book_title: 'After Work', input_path: '/tmp/After_Work_z_library_sk.epub', status: 'needs_review', provider: 'deepseek', model: 'deepseek-flash', source_lang: 'English', target_lang: 'Italian', done: 24, total_segments: 24, needs_review: 5, failed: 0 },
          { id: 'j2', book_title: 'Donare la morte', input_path: '/tmp/Donare.epub', status: 'succeeded', provider: 'deepseek', model: 'deepseek-flash', source_lang: 'Italian', target_lang: 'Japanese', done: 15, total_segments: 15, needs_review: 0, failed: 0 },
        ]
      : [{ id: 'a1', title: 'Audio Edition', status: 'succeeded', completed_chunks: 4, total_chunks: 4, chapters: 2 }],
  }));
  await d.context.loadLibraryJobs();
  let html = d.nodes.get('#grid').innerHTML;
  assert.ok(html.includes('<div class="book-title">After Work</div>'));
  assert.ok(!html.includes('z_library_sk'));
  assert.ok(html.includes('Needs review'));

  d.context.bfLibFilter('review');
  html = d.nodes.get('#grid').innerHTML;
  assert.ok(html.includes('After Work'));
  assert.ok(!html.includes('Donare la morte'));
  assert.ok(!html.includes('Audio Edition'));

  d.context.bfLibFilter('all');
  d.context.bfLibSearch('japanese');
  html = d.nodes.get('#grid').innerHTML;
  assert.ok(html.includes('Donare la morte'));
  assert.ok(!html.includes('After Work'));
});

test('wizard quality presets set distinct profile/QA/context and gate missing file', async () => {
  const d = await dashboard();
  d.nodes.set('#wizbody', { innerHTML: '', textContent: '' });
  d.nodes.set('#launchstatus', { innerHTML: '', textContent: '', classList: { toggle() {} } });
  d.run('App.screen = "wizard"; App.wizard = freshWizard();');
  d.context.bfWizGo(2);
  assert.equal(d.run('App.wizard.step'), 0, 'cannot jump past step 0 without a file');

  d.context.bfPickTier('economy');
  assert.equal(d.run('App.wizard.profile'), 'fastest');
  assert.equal(d.run('App.wizard.qa'), 'off');
  assert.equal(d.run('App.wizard.context'), 1);

  d.context.bfPickTier('finest');
  assert.equal(d.run('App.wizard.profile'), 'safe');
  assert.equal(d.run('App.wizard.qa'), 'all');
  assert.equal(d.run('App.wizard.context'), 5);
});

test('review strips inline markers from sidebar previews, aligns paired blocks, and groups repeated pre-existing validation errors', async () => {
  const d = await dashboard();
  d.run('App.selected = "job_rev"; App.screen = "review"');
  const doc = {
    source_book_title: 'Clean Title',
    source_language: 'English',
    target_language: 'Italian',
    totals: { estimated_cost_usd: 0.31 },
    segments: [{
      segment_id: 'seg_1',
      chapter_id: 'ch1',
      chapter_title: 'Chapter 1',
      ordinal: 1,
      status: 'needs_review',
      flagged: false,
      source_text: 'Hello <m1>world</m1>',
      target_text: 'Ciao <m1>mondo</m1>',
      soft_warnings: [{ kind: 'number_changed', message: '42 missing' }],
      blocks: [{ block_id: 'b1', source_text: 'Hello <m1>world</m1>', target_text: 'Ciao <m1>mondo</m1>' }],
    }],
  };
  d.respond(url => ({ ok: true, json: async () => url.endsWith('/review') ? doc : { id: 'job_rev', status: 'needs_review' } }));
  await d.context.renderReview(d.nodes.get('#stage'));
  const revHtml = d.nodes.get('#stage').innerHTML;
  assert.ok(revHtml.includes('<div class="prev">Ciao mondo</div>'), 'sidebar preview must strip raw <m1> tags');
  assert.ok(revHtml.includes('rev-pair'), 'review must render paired block rows');
  assert.ok(revHtml.includes('1 quality finding in this segment'), 'warnings must surface at top of review pane');

  // Grouped validation messages for >8 pre-existing occurrences.
  const repeated = Array.from({ length: 12 }, (_, idx) => ({
    severity: 'error', code: 'RSC-005', location: `text/part00${idx}.html(9,48)`, text: 'attribute epub:type not allowed',
  }));
  d.context.drawValidation({
    epubcheck: {
      ran: true, version: '5.3.0', status: 'pre_existing_errors', messages: repeated,
      baseline: { source_path: 'src.epub', source_error_count: 12, pre_existing_error_count: 12, new_error_count: 0, new_errors: [] },
    },
    bookforge_validators: { status: 'valid', xml_valid: true, files_checked: 12, messages: [] },
  });
  const valHtml = d.nodes.get('#stage').innerHTML;
  assert.ok(valHtml.includes('class="val-group"'), 'repeated pre-existing errors should group cleanly');
  assert.ok(valHtml.includes('12 occurrences'));
  assert.ok(valHtml.includes('Pre-existing'));
});

test('entities scope selector toggles scope ID input and preserves typed fields', async () => {
  const d = await dashboard();
  d.run('App.screen = "entities"; App.entities = { editor: freshEntityEditor(), items: [] };');
  d.nodes.set('#en_source', { value: 'Frodo' });
  d.nodes.set('#en_target', { value: 'Frodo' });
  d.nodes.set('#en_scope', { value: 'series' });
  d.context.bfEntityPickScope('series');
  const html = d.nodes.get('#stage').innerHTML;
  assert.ok(html.includes('id="en_scope_id"'), 'selecting series scope must render scope ID input');
  assert.ok(html.includes('value="Frodo"'), 'switching scope must preserve typed entity name');
});

test('review search and filter preserve right-pane DOM and scrollTop without rebuilding editor', async () => {
  const d = await dashboard();
  const rowsEl = { innerHTML: '', scrollTop: 55 };
  const filtersEl = { innerHTML: '' };
  const mainEl = { innerHTML: '<sentinel-editor/>' };
  const scrollEl = { scrollTop: 240 };
  d.nodes.set('#rev-rows', rowsEl);
  d.nodes.set('#rev-filters', filtersEl);
  d.nodes.set('#rev-main', mainEl);
  d.nodes.set('#rev-scroll', scrollEl);
  d.run(`
    App.selected = "job_s";
    App.screen = "review";
    App.review = {
      jobId: "job_s",
      idx: 0,
      filter: "all",
      search: "",
      drafts: {},
      jobMeta: { id: "job_s", status: "needs_review" },
      doc: {
        source_book_title: "Search Book",
        source_language: "English",
        target_language: "Italian",
        totals: {},
        segments: [
          { segment_id: "s1", chapter_id: "c1", chapter_title: "Harbor", ordinal: 1, status: "succeeded", source_text: "Lantern", target_text: "Lanterna", blocks: [{ block_id: "b1", source_text: "Lantern", target_text: "Lanterna" }] },
          { segment_id: "s2", chapter_id: "c2", chapter_title: "Lighthouse", ordinal: 2, status: "needs_review", source_text: "Beacon", target_text: "Faro", blocks: [{ block_id: "b2", source_text: "Beacon", target_text: "Faro" }] },
        ],
      },
    };
  `);

  d.context.bfReviewSearch('Lighthouse');
  assert.ok(rowsEl.innerHTML.includes('Lighthouse'));
  assert.ok(!rowsEl.innerHTML.includes('Harbor'));
  assert.equal(mainEl.innerHTML, '<sentinel-editor/>', 'typing in search must not rewrite #rev-main');
  assert.equal(scrollEl.scrollTop, 240, 'typing in search must preserve #rev-scroll scrollTop');

  d.context.bfReviewSearch('');
  d.context.bfReviewFilter('warnings');
  assert.ok(rowsEl.innerHTML.includes('Lighthouse'));
  assert.ok(!rowsEl.innerHTML.includes('Harbor'));
  assert.equal(mainEl.innerHTML, '<sentinel-editor/>', 'switching filter must not rewrite #rev-main');
  assert.equal(scrollEl.scrollTop, 240, 'switching filter must preserve #rev-scroll scrollTop');
});

test('bfJobControl maintains state-aware disabled buttons after pause, resume, and stop', async () => {
  const d = await dashboard();
  const pauseBtn = { disabled: false };
  const resumeBtn = { disabled: true };
  const stopBtn = { disabled: false };
  const retryBtn = { disabled: true };
  const pill = { textContent: '', className: '' };
  d.nodes.set('#pausebtn', pauseBtn);
  d.nodes.set('#resumebtn', resumeBtn);
  d.nodes.set('#stopbtn', stopBtn);
  d.nodes.set('#retrybtn', retryBtn);
  d.nodes.set('#progpill', pill);
  d.run('App.selected = "job_ctrl"; App.selectedJob = { id: "job_ctrl", status: "running", summary: { needs_review: 0, failed: 0, retry_pending: 0 } };');
  d.respond(() => ({ ok: true, json: async () => ({ mode: 'signaled' }) }));

  await d.context.bfJobControl('job_ctrl', 'pause');
  assert.equal(pauseBtn.disabled, true, 'Pause must stay disabled while paused');
  assert.equal(resumeBtn.disabled, false, 'Resume must be enabled while paused');
  assert.equal(stopBtn.disabled, false, 'Stop must remain enabled while paused');

  await d.context.bfJobControl('job_ctrl', 'resume');
  assert.equal(pauseBtn.disabled, false, 'Pause must be enabled while running');
  assert.equal(resumeBtn.disabled, true, 'Resume must stay disabled while running');
  assert.equal(stopBtn.disabled, false, 'Stop must remain enabled while running');

  await d.context.bfJobControl('job_ctrl', 'stop');
  assert.equal(pauseBtn.disabled, true, 'Pause must stay disabled while stopped');
  assert.equal(resumeBtn.disabled, false, 'Resume must be enabled while stopped');
  assert.equal(stopBtn.disabled, true, 'Stop must stay disabled while stopped');
});

test('bfReviewSave updates sidebar, bookbar, and library job counts immediately', async () => {
  const d = await dashboard();
  const bookbar = { innerHTML: '', hidden: true };
  d.nodes.set('#bookbar', bookbar);
  d.run(`
    App.selected = "job_fix";
    App.screen = "review";
    App.jobs = [{ id: "job_fix", book_title: "Draft Book", status: "needs_review", target_lang: "Italian", needs_review: 1, failed: 0, retry_pending: 0, done: 1, total_segments: 1 }];
  `);
  let resolved = false;
  d.respond(url => {
    if (url.endsWith('/translation')) {
      resolved = true;
      return { ok: true, json: async () => ({ job_status: 'succeeded', output_exists: true, output_is_draft: false, download_url: '/api/jobs/job_fix/epub', download_filename: 'Draft.epub' }) };
    }
    if (url.endsWith('/review')) {
      return {
        ok: true,
        json: async () => ({
          source_book_title: 'Draft Book',
          source_language: 'English',
          target_language: 'Italian',
          totals: {},
          segments: [{
            segment_id: 'seg_1', chapter_id: 'c1', ordinal: 1,
            status: resolved ? 'succeeded' : 'needs_review',
            flagged: false, human_corrected: resolved,
            source_text: 'Hello', target_text: resolved ? 'Salve' : 'Ciao',
            blocks: [{ block_id: 'b1', source_text: 'Hello', target_text: resolved ? 'Salve' : 'Ciao' }],
          }],
        }),
      };
    }
    return { ok: true, json: async () => ({ id: 'job_fix', status: 'needs_review', output_exists: true, output_is_draft: true, download_url: '/api/jobs/job_fix/epub', summary: { total_segments: 1, done: 1, succeeded: 0, cached: 0, needs_review: 1, failed: 0, retry_pending: 0 } }) };
  });

  await d.context.renderReview(d.nodes.get('#stage'));
  assert.ok(d.nodes.get('#nav').innerHTML.includes('tab-pill warn">1<'), 'initial nav badge should show 1 unresolved');
  assert.ok(bookbar.innerHTML.includes('Download draft EPUB'));

  d.context.bfReviewDraftInput('seg_1', 'b1', 'Salve');
  await d.context.bfReviewSave();
  assert.equal(d.run('App.jobs[0].needs_review'), 0);
  assert.equal(d.run('App.jobs[0].status'), 'succeeded');
  assert.ok(!d.nodes.get('#nav').innerHTML.includes('tab-pill warn'), 'nav unresolved pill must clear after saving fix');
  assert.ok(bookbar.innerHTML.includes('Download EPUB') && !bookbar.innerHTML.includes('Download draft EPUB'));
});

test('freshWizard aligns with balanced preset deepseek-flash, syncs wizard summary on model edits, validation surfaces warnings with pre-existing errors, and styles edit locks scope', async () => {
  const d = await dashboard();
  assert.equal(d.context.freshWizard().model, 'deepseek-flash');
  const sumEl = { innerHTML: '' };
  const engEl = { textContent: '' };
  d.nodes.set('#wiz-summary-m', sumEl);
  d.nodes.set('#wiz-fact-engine', engEl);
  d.run('App.wizard = freshWizard(); App.wizard.provider = "mock"; App.wizard.model = "mock-prefix-target";');
  d.context.syncWizardSummary();
  assert.ok(sumEl.innerHTML.includes('mock-prefix-target'));
  assert.equal(engEl.textContent, 'mock · mock-prefix-target');

  d.context.drawValidation({
    epubcheck: {
      ran: true,
      version: '5.3.0',
      status: 'pre_existing_errors',
      messages: [
        { severity: 'error', code: 'RSC-005', location: 'ch1.xhtml(1,1)', text: 'legacy attribute' },
        { severity: 'warning', code: 'RSC-017', location: 'ch1.xhtml(4,2)', text: 'minor warning' },
      ],
      baseline: { source_path: 'src.epub', source_error_count: 1, pre_existing_error_count: 1, new_error_count: 0, new_errors: [] },
    },
    bookforge_validators: { status: 'valid', xml_valid: true, files_checked: 2, messages: [] },
  });
  const valHtml = d.nodes.get('#stage').innerHTML;
  assert.ok(valHtml.includes('val-icon warn'), 'warnings must still show warn icon even with pre-existing-only errors');
  assert.ok(valHtml.includes('Passed with 1 warning (0 new EPUBCheck regressions)'), valHtml);

  d.run('App.screen = "styles"; App.styles = { items: [], editor: { editing: 7, targetLanguage: "Italian", scope: "series", scopeId: "trilogy", content: "[meta]" } };');
  d.context.renderStyles(d.nodes.get('#stage'));
  const stHtml = d.nodes.get('#stage').innerHTML;
  assert.match(stHtml, /id="st_scope"[^>]*disabled/, 'editing a style sheet must disable scope reassignment');
  assert.match(stHtml, /id="st_scope_id"[^>]*disabled/, 'editing a style sheet must disable scope ID reassignment');
});

test('live model picker loads provider catalog, supports multi-token search, tabs, and one-click selection', async () => {
  const d = await dashboard();
  const browserEl = { innerHTML: '', scrollTop: 32, classList: { toggle() {} } };
  const sourceEl = { innerHTML: '' };
  const countEl = { innerHTML: '' };
  const tabsEl = { innerHTML: '' };
  const noteEl = { hidden: true, textContent: '' };
  const searchEl = { placeholder: '', value: '', focus() {} };
  const midEl = { value: '' };
  const engEl = { textContent: '' };
  const sumEl = { innerHTML: '' };
  d.nodes.set('#w_model_browser', browserEl);
  d.nodes.set('#w_model_source', sourceEl);
  d.nodes.set('#w_model_count', countEl);
  d.nodes.set('#w_model_tabs', tabsEl);
  d.nodes.set('#w_model_note', noteEl);
  d.nodes.set('#w_model_search', searchEl);
  d.nodes.set('#w_modelid', midEl);
  d.nodes.set('#wiz-fact-engine', engEl);
  d.nodes.set('#wiz-summary-m', sumEl);

  d.run(`
    App.screen = "wizard";
    App.wizard = freshWizard();
    App.wizard.step = 3;
    App.wizard.advancedOpen = true;
    App.wizard.provider = "openrouter";
    App.wizard.model = "openrouter/auto";
  `);

  d.respond((url, opts) => {
    assert.equal(url, '/api/providers/models');
    assert.equal(opts.method, 'POST');
    return {
      ok: true,
      json: async () => ({
        provider: 'openrouter',
        source: 'live',
        live_count: 3,
        models: [
          { id: 'deepseek/deepseek-flash', name: 'DeepSeek: Flash', owned_by: 'deepseek', context_length: 131072, input_per_million_usd: 0.15, output_per_million_usd: 0.6, curated: true },
          { id: 'anthropic/claude-sonnet-4', name: 'Anthropic: Claude Sonnet 4', owned_by: 'anthropic', context_length: 200000, input_per_million_usd: 3, output_per_million_usd: 15, curated: false },
          { id: 'google/gemini-2.5-flash', name: 'Google: Gemini 2.5 Flash', owned_by: 'google', context_length: 1000000, input_per_million_usd: 0.3, output_per_million_usd: 2.5, curated: true },
        ],
      }),
    };
  });

  await d.context.loadProviderModels('openrouter', false);
  assert.ok(sourceEl.innerHTML.includes('Live · 3 models'), sourceEl.innerHTML);
  assert.ok(tabsEl.innerHTML.includes('Recommended (2)'), tabsEl.innerHTML);
  assert.ok(browserEl.innerHTML.includes('Anthropic: Claude Sonnet 4'));
  assert.ok(browserEl.innerHTML.includes('200K ctx'));
  assert.ok(browserEl.innerHTML.includes('$3 / $15 / 1M'));
  assert.ok(browserEl.innerHTML.includes('1M ctx'));

  // Multi-token search matches across vendor and name in place.
  d.context.bfModelSearch('anthropic sonnet');
  assert.ok(browserEl.innerHTML.includes('anthropic/claude-sonnet-4'));
  assert.ok(!browserEl.innerHTML.includes('deepseek/deepseek-flash'));
  assert.ok(countEl.innerHTML.includes('Showing 1 of 3 models'));

  // Pressing Enter selects the top matching model without typing into #w_modelid.
  d.context.bfModelSearchKey({ key: 'Enter', preventDefault() {} });
  assert.equal(d.run('App.wizard.model'), 'anthropic/claude-sonnet-4');
  assert.equal(midEl.value, 'anthropic/claude-sonnet-4');
  assert.equal(engEl.textContent, 'openrouter · anthropic/claude-sonnet-4 · reasoning: auto');

  // Recommended tab filters to curated entries only.
  d.context.bfClearModelSearch();
  d.context.bfModelTab('recommended');
  assert.ok(browserEl.innerHTML.includes('deepseek/deepseek-flash'));
  assert.ok(!browserEl.innerHTML.includes('anthropic/claude-sonnet-4'));

  // Zero-match search offers one-click custom ID fallback.
  d.context.bfModelTab('all');
  d.context.bfModelSearch('private/custom-novel-70b');
  assert.ok(browserEl.innerHTML.includes('Use "private/custom-novel-70b" as model ID'));
});

test('wizard reasoning selector updates wire hints, engine summary, and forwards reasoning in launch FormData', async () => {
  const d = await dashboard();
  const badgeEl = { textContent: '' };
  const hintEl = { innerHTML: '' };
  const engEl = { textContent: '' };
  const sumEl = { innerHTML: '' };
  const statusEl = { textContent: '', classList: { toggle() {} } };
  const btnEl = { disabled: false, textContent: 'Start translation' };
  const chipStates = new Map();
  const chipsEl = {
    querySelectorAll() {
      return ['auto', 'off', 'on', 'low', 'medium', 'high'].map(id => ({
        getAttribute: attr => (attr === 'data-reasoning' ? id : null),
        classList: { toggle: (cls, on) => chipStates.set(`${id}:${cls}`, on) },
        setAttribute: (k, v) => chipStates.set(`${id}:${k}`, v),
      }));
    },
  };
  const costBoxEl = { innerHTML: '' };
  d.nodes.set('#w_reasoning_badge', badgeEl);
  d.nodes.set('#w_reasoning_hint', hintEl);
  d.nodes.set('#w_reasoning_chips', chipsEl);
  d.nodes.set('#wiz-fact-engine', engEl);
  d.nodes.set('#wiz-summary-m', sumEl);
  d.nodes.set('#costbox', costBoxEl);
  d.nodes.set('#launchstatus', statusEl);
  d.nodes.set('#wiznext', btnEl);

  const estimateCalls = [];
  d.respond((url, opts) => {
    if (url === '/api/estimate') {
      estimateCalls.push(opts.body.get('reasoning'));
      const mode = opts.body.get('reasoning') || 'auto';
      const mult = mode === 'high' ? 4.5 : (mode === 'on' ? 3.0 : 1.0);
      return {
        ok: true,
        json: async () => ({
          segments: 124, input_tokens: 300000, output_tokens: Math.round(130000 * mult),
          source_tokens: 115000, prompt_overhead_tokens: 185000,
          profile: 'safe', context_window: 5, qa: 'all',
          reasoning: mode, reasoning_multiplier: mult, qa_reasoning: 'off',
          cost_usd: 0.13 * mult, est_cost_usd_passes: { 'qa review': 0.075 },
          est_cost_usd_total: 0.13 * mult + 0.075,
        }),
      };
    }
    return { ok: true, json: async () => ({}) };
  });

  d.run(`
    App.screen = "wizard";
    App.wizard = freshWizard();
    App.wizard.step = 3;
    App.wizard.file = new Blob(["epub"], { type: "application/epub+zip" });
    App.wizard.fileName = "lenin.epub";
    App.wizard.to = "Italian";
    App.wizard.provider = "openrouter";
    App.wizard.model = "deepseek/deepseek-v4.1-flash";
    App.wizard.advancedOpen = true;
  `);

  d.context.bfPickReasoning('on');
  assert.equal(d.run('App.wizard.reasoning'), 'on');
  assert.equal(badgeEl.textContent, 'on');
  assert.ok(hintEl.innerHTML.includes('reasoning: {"enabled": true}'), hintEl.innerHTML);
  assert.equal(engEl.textContent, 'openrouter · deepseek/deepseek-v4.1-flash · reasoning: on');
  assert.ok(sumEl.innerHTML.includes('reasoning on'), sumEl.innerHTML);
  assert.equal(chipStates.get('on:aria-pressed'), 'true');
  assert.equal(chipStates.get('auto:aria-pressed'), 'false');

  d.context.bfPickReasoning('high');
  assert.ok(hintEl.innerHTML.includes('reasoning: {"effort": "high"}'), hintEl.innerHTML);
  await new Promise(r => setImmediate(r));
  assert.deepEqual(estimateCalls, ['on', 'high']);
  assert.ok(costBoxEl.innerHTML.includes('reasoning high (~4.5× out)'), costBoxEl.innerHTML);

  d.run('App.wizard.provider = "deepseek"; App.wizard.model = "deepseek-v4.1-flash";');
  d.context.updateReasoningUi();
  assert.ok(hintEl.innerHTML.includes('thinking: {"type": "enabled"}'), hintEl.innerHTML);
  assert.equal(engEl.textContent, 'deepseek · deepseek-v4.1-flash · reasoning: high');

  let capturedFormData = null;
  d.respond((url, opts) => {
    if (url === '/api/translate') {
      capturedFormData = opts.body;
      return { ok: false, json: async () => ({ error: 'dry-run stop' }) };
    }
    return { ok: true, json: async () => ({}) };
  });

  await d.context.launchTranslation();
  assert.ok(capturedFormData, 'launchTranslation must post FormData to /api/translate');
  assert.equal(capturedFormData.get('reasoning'), 'high');
  assert.equal(capturedFormData.get('model'), 'deepseek-v4.1-flash');
});

test('editorial review studio renders consistency sheet, redline cards, 1-click apply/dismiss, and drawer launch', async () => {
  const d = await dashboard();
  const stage = { innerHTML: '' };
  d.nodes.set('#stage', stage);
  d.nodes.set('#nav', { innerHTML: '' });
  d.nodes.set('#bookbar', { innerHTML: '', hidden: false });
  d.nodes.set('#rev-save-status', { textContent: '' });
  d.nodes.set('#launchstatus', { textContent: '', classList: { toggle() {} } });
  d.nodes.set('#wiznext', { disabled: false, textContent: 'Start translation' });

  const reviewDocWithRedline = {
    job_id: 'job_ed_ui',
    source_language: 'English',
    target_language: 'Italian',
    provider: 'deepseek',
    model: 'deepseek-flash',
    source_book_title: 'Test Book',
    totals: { estimated_cost_usd: 0.12 },
    editorial_review: {
      provider: 'openrouter',
      model: 'anthropic/claude-sonnet-4',
      reasoning_mode: 'medium',
      summary: 'Strong overall fidelity with 1 grammar fix.',
      consistency_rules: [
        { topic: 'Plekhanov', canonical_form: 'Plechanov', variants_found: ['Plekhanov', 'Plechanov'], guidance: 'Use Italian transliteration.' },
      ],
      findings_count: 1,
      high_severity_count: 1,
      auto_fixed_count: 0,
      cost_estimate: 0.04,
      reviewed_at: '2026-12-23T20:00:00Z',
    },
    segments: [
      {
        segment_id: 'seg_0',
        chapter_id: 'ch1',
        chapter_title: 'Chapter I',
        ordinal: 1,
        source_text: 'Plekhanov wrote although they march.',
        target_text: 'Plekhanov scrisse benché marciano.',
        status: 'succeeded',
        human_corrected: false,
        flagged: false,
        blocks: [{ block_id: 'b_1', source_text: 'Plekhanov wrote although they march.', target_text: 'Plekhanov scrisse benché marciano.' }],
        soft_warnings: [],
        findings: [
          {
            id: 'qaf_ed_1',
            kind: 'editorial_grammar',
            severity: 'error',
            block_id: 'b_1',
            message: 'Subjunctive mood required after benché and canonical transliteration Plechanov.',
            source_excerpt: 'although they march',
            translation_excerpt: 'benché marciano',
            suggested_translation: 'Plechanov scrisse benché marcino.',
            reviewer_model: 'anthropic/claude-sonnet-4',
          },
        ],
      },
    ],
  };

  let appliedFindingUrl = null;
  let applyHighUrl = null;
  let applyBatchPayload = null;
  let revertPayload = null;
  let promotePayload = null;
  let dismissedUrl = null;
  let startedPayload = null;
  let appliedOnce = false;

  d.respond((url, opts) => {
    if (url === '/api/jobs/job_ed_ui/review') {
      const doc = JSON.parse(JSON.stringify(reviewDocWithRedline));
      if (appliedOnce) {
        doc.segments[0].target_text = 'Plechanov scrisse benché marcino.';
        doc.segments[0].blocks[0].target_text = 'Plechanov scrisse benché marcino.';
        doc.segments[0].human_corrected = true;
        doc.segments[0].revision_count = 1;
        doc.segments[0].findings = [];
      }
      return { ok: true, json: async () => doc };
    }
    if (url === '/api/jobs/job_ed_ui') {
      return { ok: true, json: async () => ({ id: 'job_ed_ui', status: 'succeeded', output_exists: true, download_url: '/api/jobs/job_ed_ui/epub' }) };
    }
    if (url === '/api/jobs/job_ed_ui/editorial-review' && (!opts || !opts.method || opts.method === 'GET')) {
      return { ok: true, json: async () => ({ job_id: 'job_ed_ui', live: null, persisted: reviewDocWithRedline.editorial_review }) };
    }
    if (url === '/api/jobs/job_ed_ui/editorial-review' && opts.method === 'POST') {
      startedPayload = JSON.parse(opts.body);
      return { ok: false, json: async () => ({ error: 'dry-run stop' }) };
    }
    if (url === '/api/jobs/job_ed_ui/findings/qaf_ed_1/apply' && opts.method === 'POST') {
      appliedFindingUrl = url;
      appliedOnce = true;
      return { ok: true, json: async () => ({ job_status: 'succeeded', applied_blocks: 1, updated_segments: 1, remaining_editorial_findings: 0, output_exists: true }) };
    }
    if (url === '/api/jobs/job_ed_ui/editorial-review/apply-high' && opts.method === 'POST') {
      applyHighUrl = url;
      appliedOnce = true;
      return { ok: true, json: async () => ({ job_status: 'succeeded', applied_blocks: 1, updated_segments: 1, remaining_editorial_findings: 0, output_exists: true }) };
    }
    if (url === '/api/jobs/job_ed_ui/editorial-review/apply-batch' && opts.method === 'POST') {
      applyBatchPayload = JSON.parse(opts.body);
      appliedOnce = true;
      return { ok: true, json: async () => ({ job_status: 'succeeded', applied_blocks: 1, updated_segments: 1, remaining_editorial_findings: 0, output_exists: true }) };
    }
    if (url === '/api/jobs/job_ed_ui/segments/seg_0/revert' && opts.method === 'POST') {
      revertPayload = JSON.parse(opts.body);
      appliedOnce = false;
      return { ok: true, json: async () => ({ job_status: 'succeeded', restored_blocks: 1, remaining_revisions: 0, human_corrected: false, origin: 'model', output_exists: true }) };
    }
    if (url === '/api/jobs/job_ed_ui/editorial-review/promote-rules' && opts.method === 'POST') {
      promotePayload = JSON.parse(opts.body);
      return { ok: true, json: async () => ({ ok: true, scope_kind: promotePayload.scope_kind, scope_id: 'book_test', glossary_saved: 1, entities_saved: 0, total_saved: 1 }) };
    }
    if (url === '/api/jobs/job_ed_ui/findings/qaf_ed_1/dismiss' && opts.method === 'POST') {
      dismissedUrl = url;
      return { ok: true, json: async () => ({ ok: true, deleted: true }) };
    }
    if (url === '/api/providers/models') {
      return { ok: true, json: async () => ({ source: 'live', live_count: 1, models: [{ id: 'anthropic/claude-sonnet-4', name: 'Claude Sonnet 4', curated: true }] }) };
    }
    return { ok: true, json: async () => ({}) };
  });

  d.run(`
    App.options.providers = [
      { id: 'deepseek', label: 'DeepSeek', default_model: 'deepseek-flash', models: ['deepseek-flash'], requires_key: true },
      { id: 'openrouter', label: 'OpenRouter', default_model: 'openrouter/auto', models: ['openrouter/auto'], requires_key: true },
      { id: 'mock', label: 'Mock', default_model: 'mock-identity', models: ['mock-identity'], requires_key: false }
    ];
    App.selected = 'job_ed_ui';
    App.screen = 'review';
  `);

  await d.context.renderReview(stage);
  assert.ok(stage.innerHTML.includes('Book-wide consistency sheet (1 canonical rule)'), 'renders consistency sheet');
  assert.ok(stage.innerHTML.includes('<del class="diff-del">Plekhanov</del><ins class="diff-ins">Plechanov</ins>'), 'renders inline word-level diff by default');
  assert.ok(stage.innerHTML.includes('Full text'), 'renders inline/full diff toggle');
  assert.ok(stage.innerHTML.includes('Apply suggestion'), 'renders 1-click apply button');
  assert.ok(stage.innerHTML.includes('Apply high (1)'), 'renders batch apply high button');
  assert.ok(stage.innerHTML.includes('Quick-apply category:'), 'renders category quick-apply bar');
  assert.ok(stage.innerHTML.includes('Redlines 1'), 'renders Redlines filter pill');
  assert.ok(stage.innerHTML.includes('Save 1 rule to Knowledge Base'), 'renders promote rules action');

  // Toggle between inline diff and full replacement text.
  d.context.bfToggleFindingDiff('qaf_ed_1');
  assert.ok(stage.innerHTML.includes('Plechanov scrisse benché marcino.'), 'full text view shows complete suggested block');
  assert.ok(stage.innerHTML.includes('Show inline diff'), 'toggle flips back to inline diff label');
  d.context.bfToggleFindingDiff('qaf_ed_1');

  // Test promoting consistency rules to Knowledge Base.
  await d.context.bfPromoteConsistencyRules();
  assert.equal(promotePayload.scope_kind, 'book');
  assert.equal(promotePayload.items.length, 1);
  assert.equal(promotePayload.items[0].target_text, 'Plechanov');

  // Test starting editorial review from the drawer with separate provider/model/reasoning/auto-fix/review_language.
  d.context.bfToggleEditorialDrawer();
  assert.ok(stage.innerHTML.includes('Smart Editorial Reviewer'), 'drawer opens');
  d.context.bfEdProvider('openrouter');
  d.context.bfEdPickModel('anthropic/claude-sonnet-4');
  d.context.bfEdReasoning('high');
  d.context.bfEdAutoFix('high');
  d.context.bfEdReviewLanguage('target');
  await d.context.bfStartEditorialReview();
  assert.deepEqual(startedPayload, {
    provider: 'openrouter',
    model: 'anthropic/claude-sonnet-4',
    reasoning: 'high',
    auto_fix: 'high',
    consistency_pass: true,
    review_language: 'target',
  });

  // Test 1-click Apply suggestion, verify Undo edit button appears, and revert.
  await d.context.bfApplyEditorialFinding('qaf_ed_1');
  assert.equal(appliedFindingUrl, '/api/jobs/job_ed_ui/findings/qaf_ed_1/apply');
  assert.ok(stage.innerHTML.includes('Plechanov scrisse benché marcino.'), 'refreshed editor shows applied text');
  assert.ok(stage.innerHTML.includes('Undo edit'), 'renders 1-click Undo button when revision_count > 0');

  await d.context.bfReviewRevert(false);
  assert.deepEqual(revertPayload, { to_original: false });
  assert.ok(stage.innerHTML.includes('Undid last edit'), 'revert shows confirmation notice');

  // Test selective batch apply by category & Apply high.
  await d.context.bfApplyBatchEditorial('all', ['editorial_grammar']);
  assert.deepEqual(applyBatchPayload, { severity: 'all', kinds: ['editorial_grammar'] });

  appliedOnce = false;
  await d.context.renderReview(stage);
  await d.context.bfApplyAllHighEditorial();
  assert.equal(applyHighUrl, '/api/jobs/job_ed_ui/editorial-review/apply-high');

  appliedOnce = false;
  await d.context.renderReview(stage);
  await d.context.bfDismissEditorialFinding('qaf_ed_1');
  assert.equal(dismissedUrl, '/api/jobs/job_ed_ui/findings/qaf_ed_1/dismiss');
  assert.equal(d.run('App.review.doc.segments[0].findings.length'), 0);

  // Test Step 4 wizard forwarding optional reviewer overrides in launchTranslation.
  let wizFormData = null;
  d.respond((url, opts) => {
    if (url === '/api/translate') {
      wizFormData = opts.body;
      return { ok: false, json: async () => ({ error: 'dry-run stop' }) };
    }
    return { ok: true, json: async () => ({}) };
  });
  d.run(`
    App.screen = 'wizard';
    App.wizard = freshWizard();
    App.wizard.step = 3;
    App.wizard.file = new Blob(['epub'], { type: 'application/epub+zip' });
    App.wizard.fileName = 'book.epub';
    App.wizard.to = 'Italian';
    App.wizard.provider = 'deepseek';
    App.wizard.model = 'deepseek-flash';
    App.wizard.doubleCheckMode = 'autofix';
    App.wizard.reviewerProvider = 'openrouter';
    App.wizard.reviewerModel = 'anthropic/claude-sonnet-4';
    App.wizard.reviewerReasoning = 'medium';
  `);
  await d.context.launchTranslation();
  assert.equal(wizFormData.get('double_check'), 'full');
  assert.equal(wizFormData.get('double_check_auto_correct'), 'true');
  assert.equal(wizFormData.get('double_check_provider'), 'openrouter');
  assert.equal(wizFormData.get('double_check_model'), 'anthropic/claude-sonnet-4');
  assert.equal(wizFormData.get('double_check_reasoning'), 'medium');
});

test('wizard pre-translation Book Bible generates, edits, approves, and binds book_id into estimate and launch', async () => {
  const d = await dashboard();
  const wizbody = { innerHTML: '' };
  d.nodes.set('#wizbody', wizbody);
  d.nodes.set('#costbox', { innerHTML: '' });
  d.nodes.set('#launchstatus', { textContent: '', classList: { toggle() {} } });
  d.nodes.set('#wiznext', { disabled: false, textContent: 'Start translation' });

  let generatedCalled = false;
  let applyPayload = null;
  let estimateBookId = null;
  let launchBookId = null;

  d.respond((url, opts) => {
    if (url === '/api/bible/generate' && opts.method === 'POST') {
      generatedCalled = true;
      return {
        ok: true,
        json: async () => ({
          book_id: 'book_deadbeef1234',
          book_title: 'What Is To Be Done?',
          source_language: 'English',
          target_language: 'Italian',
          provider: 'deepseek',
          model: 'deepseek-flash',
          detected_candidates: 24,
          sampled_chapters: 6,
          cost_usd: 0.012,
          proposal: {
            summary: 'Polemical monograph requiring consistent Russian transliterations.',
            entities: [
              { source_name: 'Plekhanov', target_name: 'Plechanov', gender_target: 'm', role: 'theorist', notes: '' },
            ],
            glossary_terms: [
              { source_text: 'Economism', target_text: 'economicismo', category: 'style', notes: '' },
            ],
            style: {
              narration: 'Crisp polemical prose',
              narration_tense: 'passato prossimo',
              do_not_translate: ['Iskra'],
              preserve_punctuation: ['« »', '’'],
              free_text_instructions: 'Use Italian guillemets.',
            },
          },
        }),
      };
    }
    if (url === '/api/bible/apply' && opts.method === 'POST') {
      applyPayload = JSON.parse(opts.body);
      return {
        ok: true,
        json: async () => ({
          ok: true,
          book_id: applyPayload.book_id,
          scope_kind: applyPayload.scope_kind,
          scope_id: applyPayload.book_id,
          glossary_saved: applyPayload.glossary_terms.length,
          entities_saved: applyPayload.entities.length,
          style_saved: true,
        }),
      };
    }
    if (url === '/api/estimate' && opts.method === 'POST') {
      estimateBookId = opts.body.get('book_id');
      return { ok: true, json: async () => ({ segments: 12, input_tokens: 4200, output_tokens: 4800, cost_usd: 0.05 }) };
    }
    if (url === '/api/translate' && opts.method === 'POST') {
      launchBookId = opts.body.get('book_id');
      return { ok: false, json: async () => ({ error: 'dry-run stop' }) };
    }
    if (url === '/api/providers/status') {
      return { ok: true, json: async () => ({}) };
    }
    return { ok: true, json: async () => ({}) };
  });

  d.run(`
    App.options.providers = [
      { id: 'deepseek', label: 'DeepSeek', default_model: 'deepseek-flash', models: ['deepseek-flash'], requires_key: true }
    ];
    App.screen = 'wizard';
    App.wizard = freshWizard();
    App.wizard.step = 3;
    App.wizard.file = new Blob(['epub'], { type: 'application/epub+zip' });
    App.wizard.fileName = 'lenin.epub';
    App.wizard.from = 'English';
    App.wizard.to = 'Italian';
  `);

  d.context.renderReviewStep(wizbody);
  assert.ok(wizbody.innerHTML.includes('Pre-Translation Book Bible'), 'renders Book Bible card on step 4');

  await d.context.bfGenerateBookBible();
  assert.equal(generatedCalled, true);
  assert.ok(wizbody.innerHTML.includes('Polemical monograph'), 'renders Book Bible brief');
  assert.ok(wizbody.innerHTML.includes('Plechanov'), 'renders entity target in editable preview');

  // Edit entity target and switch tabs before approving.
  d.context.bfBibleEdit('entities', 0, 'target_name', 'Georgij Plechanov');
  d.context.bfBibleTab('glossary');
  assert.ok(wizbody.innerHTML.includes('economicismo'), 'renders glossary tab');
  d.context.bfBibleTab('style');
  assert.ok(wizbody.innerHTML.includes('passato prossimo'), 'renders style & typography tab');

  await d.context.bfApproveBookBible();
  assert.equal(applyPayload.book_id, 'book_deadbeef1234');
  assert.equal(applyPayload.entities[0].target_name, 'Georgij Plechanov');
  assert.equal(applyPayload.glossary_terms[0].target_text, 'economicismo');
  assert.equal(d.run('App.wizard.bookId'), 'book_deadbeef1234');
  assert.equal(estimateBookId, 'book_deadbeef1234', 'estimate re-runs with bound book_id');

  await d.context.launchTranslation();
  assert.equal(launchBookId, 'book_deadbeef1234', 'launch forwards bound book_id to /api/translate');
});

test('wizard supports PDF auto-convert, Anthropic/Gemini hints, bilingual layout forwarding, and DeepSeek off-peak scheduling', async () => {
  const d = await dashboard();
  const stage = { innerHTML: '' };
  const wizbody = { innerHTML: '' };
  const costbox = { innerHTML: '' };
  const dsBox = { innerHTML: '', hidden: true };
  d.nodes.set('#stage', stage);
  d.nodes.set('#wizbody', wizbody);
  d.nodes.set('#costbox', costbox);
  d.nodes.set('#deepseek-window-box', dsBox);
  d.nodes.set('#launchstatus', { textContent: '', classList: { toggle() {} } });
  d.nodes.set('#wiznext', { disabled: false, textContent: 'Start translation' });

  let pdfConvertCalled = false;
  let capturedLaunchFd = null;
  const futureMs = Date.now() + 90 * 60 * 1000;

  d.respond((url, opts) => {
    if (url === '/api/upload/convert-pdf' && opts.method === 'POST') {
      pdfConvertCalled = true;
      return {
        ok: true,
        json: async () => ({
          ok: true,
          book_id: 'book_pdf123456789',
          converted_from_pdf: true,
          cache_hit: false,
          pages: 14,
          chapters: 3,
          reflow_merges: 22,
          removed_furniture: 10,
          low_confidence_pages: 0,
        }),
      };
    }
    if (url === '/api/estimate' && opts.method === 'POST') {
      return {
        ok: true,
        json: async () => ({
          segments: 20,
          input_tokens: 12000,
          output_tokens: 13000,
          cost_usd: 0.40,
          est_cost_usd_total: 0.40,
          deepseek_pricing_window: {
            is_off_peak: false,
            window_utc: '16:30–00:30 UTC',
            multiplier: 0.5,
            discount_percent: 50,
            standard_cost_usd: 0.40,
            off_peak_cost_usd: 0.20,
            effective_cost_usd: 0.40,
            minutes_until_change: 90,
            next_off_peak_start_ms: futureMs,
          },
        }),
      };
    }
    if (url === '/api/translate' && opts.method === 'POST') {
      capturedLaunchFd = opts.body;
      return { ok: false, json: async () => ({ error: 'stop after capture' }) };
    }
    return { ok: true, json: async () => ({}) };
  });

  // 1. Anthropic & Gemini reasoning wire hints.
  const anthHint = d.context.reasoningWireHintHtml('anthropic', '', 'high');
  assert.ok(anthHint.includes('budget_tokens": 8192'), anthHint);
  assert.ok(anthHint.includes('ephemeral system-prompt caching'), anthHint);
  const gemHint = d.context.reasoningWireHintHtml('gemini', '', 'low');
  assert.ok(gemHint.includes('thinkingBudget": 1024'), gemHint);
  const gemOff = d.context.reasoningWireHintHtml('gemini', '', 'off');
  assert.ok(gemOff.includes('thinkingBudget": 0'), gemOff);

  // 2. Dropping a PDF triggers /api/upload/convert-pdf and renders conversion banner.
  d.run(`
    App.options.providers = [
      { id: 'deepseek', label: 'deepseek', default_model: 'deepseek-v4-flash', models: ['deepseek-v4-flash'], requires_key: true },
      { id: 'anthropic', label: 'Anthropic (Claude)', default_model: 'claude-sonnet-4-5', models: ['claude-sonnet-4-5'], requires_key: true },
      { id: 'gemini', label: 'Google Gemini', default_model: 'gemini-2.5-flash', models: ['gemini-2.5-flash'], requires_key: true }
    ];
    App.screen = 'wizard';
    App.wizard = freshWizard();
    App.wizard.provider = 'deepseek';
    App.wizard.model = 'deepseek-v4-flash';
    App.wizard.to = 'Italian';
  `);
  const fakePdf = new Blob(['%PDF-1.7\nhello'], { type: 'application/pdf' });
  fakePdf.name = 'manuscript.pdf';
  const dropped = d.context.bfDroppedEpub({
    preventDefault() {},
    dataTransfer: { files: [fakePdf] },
  });
  assert.ok(dropped, 'bfDroppedEpub must accept .pdf files');
  d.context.bfAttachWizardFile(fakePdf);
  await new Promise(r => setImmediate(r));
  await new Promise(r => setImmediate(r));
  assert.equal(pdfConvertCalled, true);
  assert.ok(d.run('buildWizardPdfStatusHtml(App.wizard)').includes('14 pages'));
  assert.ok(d.run('buildWizardPdfStatusHtml(App.wizard)').includes('22 paragraphs reflowed'));

  // 3. Step 4 renders DeepSeek off-peak banner and allows scheduling + cancelling cleanly.
  d.run('App.wizard.step = 3;');
  d.context.renderReviewStep(wizbody);
  await d.context.requestEstimate();
  assert.equal(dsBox.hidden, false);
  assert.ok(dsBox.innerHTML.includes('Standard pricing'), dsBox.innerHTML);
  assert.ok(dsBox.innerHTML.includes('16:30 UTC'), dsBox.innerHTML);
  assert.ok(dsBox.innerHTML.includes('$0.20'), dsBox.innerHTML);

  d.context.bfScheduleOffPeakLaunch();
  assert.ok(d.run('Boolean(App.wizard.scheduledLaunch)'), 'off-peak launch should be scheduled');
  assert.ok(dsBox.innerHTML.includes('Cancel schedule'), dsBox.innerHTML);
  d.context.bfCancelScheduledLaunch();
  assert.equal(d.run('App.wizard.scheduledLaunch'), null, 'cancelling clears scheduled timer');

  // 4. Bilingual layout controls forward bilingual_mode, bilingual_style, bilingual_separator.
  d.context.bfPickBilingualMode('append-text');
  d.context.bfPickBilingualStyle('prominent');
  d.run('App.wizard.bilingualSeparator = " — ";');
  assert.ok(wizbody.innerHTML.includes('Bilingual inline'), wizbody.innerHTML);
  await d.context.launchTranslation();
  assert.ok(capturedLaunchFd, 'launchTranslation must submit FormData');
  assert.equal(capturedLaunchFd.get('bilingual_mode'), 'append-text');
  assert.equal(capturedLaunchFd.get('bilingual_style'), 'prominent');
  assert.equal(capturedLaunchFd.get('bilingual_separator'), ' — ');
});
