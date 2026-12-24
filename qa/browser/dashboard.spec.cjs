const { test, expect } = require('@playwright/test');
const { spawn } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

// Minimal stored-entry ZIP writer so Playwright tests build real EPUB 3
// fixtures with zero extra npm dependencies.
function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c ^= buf[i];
    for (let k = 0; k < 8; k++) c = (c >>> 1) ^ (0xedb88320 & -(c & 1));
  }
  return (c ^ 0xffffffff) >>> 0;
}

function buildMinimalEpub(destPath, title = 'Browser Fixture', chapterCount = 1) {
  const manifestItems = [
    '<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>',
  ];
  const spineItems = [];
  const navItems = [];
  const entries = [
    ['mimetype', 'application/epub+zip'],
    [
      'META-INF/container.xml',
      '<?xml version="1.0" encoding="UTF-8"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>',
    ],
  ];

  for (let i = 1; i <= chapterCount; i++) {
    const id = `ch${i}`;
    const href = `ch${i}.xhtml`;
    manifestItems.push(`<item id="${id}" href="${href}" media-type="application/xhtml+xml"/>`);
    spineItems.push(`<itemref idref="${id}"/>`);
    navItems.push(`<li><a href="${href}">Chapter ${i}</a></li>`);
    const heading = chapterCount === 1 ? 'Chapter One' : `Chapter ${i}`;
    entries.push([
      href,
      `<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml" lang="en"><head><title>${heading}</title></head><body><h1>${heading}</h1><p>The lantern flickered beside the <em>wooden</em> pier in section ${i} while harbor bells rang.</p><p>A small sailboat drifted past the breakwater under pale clouds during passage ${i}.</p></body></html>`,
    ]);
  }

  entries.splice(
    2,
    0,
    [
      'content.opf',
      `<?xml version="1.0" encoding="UTF-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">urn:uuid:00000000-0000-4000-8000-000000000042</dc:identifier><dc:title>${title}</dc:title><dc:language>en</dc:language><meta property="dcterms:modified">2026-01-01T00:00:00Z</meta></metadata><manifest>${manifestItems.join('')}</manifest><spine>${spineItems.join('')}</spine></package>`,
    ],
    [
      'nav.xhtml',
      `<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops" lang="en"><head><title>Contents</title></head><body><nav epub:type="toc"><h1>Contents</h1><ol>${navItems.join('')}</ol></nav></body></html>`,
    ]
  );

  const locals = [];
  const centrals = [];
  let offset = 0;
  for (const [name, content] of entries) {
    const nameBuf = Buffer.from(name, 'utf8');
    const dataBuf = Buffer.from(content, 'utf8');
    const crc = crc32(dataBuf);
    const local = Buffer.alloc(30 + nameBuf.length);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0, 6);
    local.writeUInt16LE(0, 8);
    local.writeUInt16LE(0, 10);
    local.writeUInt16LE(0x5421, 12);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(dataBuf.length, 18);
    local.writeUInt32LE(dataBuf.length, 22);
    local.writeUInt16LE(nameBuf.length, 26);
    local.writeUInt16LE(0, 28);
    nameBuf.copy(local, 30);
    locals.push(local, dataBuf);

    const central = Buffer.alloc(46 + nameBuf.length);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE(20, 4);
    central.writeUInt16LE(20, 6);
    central.writeUInt16LE(0, 8);
    central.writeUInt16LE(0, 10);
    central.writeUInt16LE(0, 12);
    central.writeUInt16LE(0x5421, 14);
    central.writeUInt32LE(crc, 16);
    central.writeUInt32LE(dataBuf.length, 20);
    central.writeUInt32LE(dataBuf.length, 24);
    central.writeUInt16LE(nameBuf.length, 28);
    central.writeUInt16LE(0, 30);
    central.writeUInt16LE(0, 32);
    central.writeUInt16LE(0, 34);
    central.writeUInt16LE(0, 36);
    central.writeUInt32LE(0, 38);
    central.writeUInt32LE(offset, 42);
    nameBuf.copy(central, 46);
    centrals.push(central);
    offset += local.length + dataBuf.length;
  }
  const centralBuf = Buffer.concat(centrals);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(0, 4);
  eocd.writeUInt16LE(0, 6);
  eocd.writeUInt16LE(entries.length, 8);
  eocd.writeUInt16LE(entries.length, 10);
  eocd.writeUInt32LE(centralBuf.length, 12);
  eocd.writeUInt32LE(offset, 16);
  eocd.writeUInt16LE(0, 20);
  fs.writeFileSync(destPath, Buffer.concat([...locals, centralBuf, eocd]));
}

async function withServer(testInfo, fn) {
  const runtime = testInfo.outputPath('runtime');
  fs.mkdirSync(runtime, { recursive: true });
  const binary = process.env.BOOKFORGE_BIN;
  if (!binary || !path.isAbsolute(binary)) throw new Error('Run scripts/verify.sh browser to build this checkout');
  const server = spawn(binary, ['serve', '--bind', '127.0.0.1:0'], {
    cwd: runtime,
    env: { ...process.env, RUST_LOG: 'bookforge=debug', BOOKFORGE_EPUBCHECK: '/nonexistent' },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let logs = '';
  const stopped = new Promise(resolve => server.once('close', resolve));
  let timer;
  const ready = new Promise((resolve, reject) => {
    timer = setTimeout(() => reject(new Error('Dashboard startup timed out')), 15000);
    server.once('error', reject);
    server.once('exit', code => reject(new Error(`Dashboard exited: ${code}`)));
    server.stdout.on('data', chunk => {
      logs += chunk;
      const match = logs.match(/http:\/\/127\.0\.0\.1:\d+\/\?token=[^\s]+/);
      if (match) resolve(match[0]);
    });
    server.stderr.on('data', chunk => { logs += chunk; });
  });
  try {
    const bootstrap = await ready;
    clearTimeout(timer);
    return await fn({ bootstrap, origin: new URL(bootstrap).origin, runtime });
  } finally {
    clearTimeout(timer);
    server.kill();
    const killTimer = setTimeout(() => server.kill('SIGKILL'), 3000);
    await stopped;
    clearTimeout(killTimer);
    fs.writeFileSync(testInfo.outputPath('server.log'), logs.replace(/token=[^\s]+/g, 'token=[redacted]'));
  }
}

async function navClick(page, label) {
  const menuBtn = page.locator('#menu-toggle');
  if (await menuBtn.isVisible()) {
    await menuBtn.click();
    await expect(page.locator('#shell')).toHaveClass(/drawer-open/);
  }
  await page.locator('#nav button.tab', { hasText: label }).first().click();
}

async function launchMockViaWizard(page, epubPath, modelName) {
  await page.getByRole('button', { name: '+ New translation', exact: true }).first().click();
  await page.locator('#fileinput').setInputFiles(epubPath);
  await expect(page.locator('#epub-dropzone .fname')).toBeVisible();
  await page.locator('#wiznext').click();
  await page.getByRole('button', { name: 'Italian', exact: true }).click();
  await page.locator('#wiznext').click();
  await page.locator('#wiznext').click();
  // Open Advanced, select mock provider and chosen mock model.
  await page.locator('.advtoggle').click();
  await page.locator('.advbody .chip', { hasText: 'mock' }).click();
  await page.locator('#w_modelid').fill(modelName);
  await page.locator('#w_modelid').dispatchEvent('change');
  await expect(page.locator('#costbox')).toContainText('Primary translation estimate');
  await page.locator('#wiznext').click();
}

test('real server exchanges a session, renders the library, and revokes sign-out', async ({ page, context }, testInfo) => {
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await withServer(testInfo, async ({ bootstrap, origin }) => {
    expect((await page.request.get(`${origin}/api/jobs`)).status()).toBe(401);
    // Unauthenticated root shows the styled editorial login page.
    await page.goto(`${origin}/`);
    await expect(page.locator('.auth-card')).toBeVisible();
    await expect(page.locator('.auth-brand')).toContainText('BookForge dashboard');

    await page.goto(bootstrap);
    await expect(page.getByRole('heading', { name: 'Your library' })).toBeVisible();
    await expect(page).toHaveURL(`${origin}/`);
    expect((await page.request.get(`${origin}/api/jobs`)).status()).toBe(200);
    const cookies = await context.cookies();
    expect(cookies.some(cookie => cookie.httpOnly && cookie.sameSite === 'Strict')).toBe(true);
    await page.getByRole('button', { name: '+ New translation', exact: true }).first().click();
    await expect(page.locator('#stage h2')).toBeVisible();
    await page.getByRole('button', { name: 'Sign out', exact: true }).click();
    await expect(page.getByRole('button', { name: 'Sign out', exact: true })).toHaveCount(0);
    expect((await page.request.get(`${origin}/api/jobs`)).status()).toBe(401);
    // Replaying the pre-logout cookie must also fail: clearing it alone is insufficient.
    const staleCookie = cookies.map(cookie => `${cookie.name}=${cookie.value}`).join('; ');
    expect((await page.request.get(`${origin}/api/jobs`, { headers: { Cookie: staleCookie } })).status()).toBe(401);
    expect(errors).toEqual([]);
  });
});

test('full reader workflow: upload, mock translate, review draft preservation, digest re-validation, and EPUB download', async ({ page }, testInfo) => {
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  const epubPath = testInfo.outputPath('harbor.epub');
  buildMinimalEpub(epubPath, 'Harbor Bells');

  await withServer(testInfo, async ({ bootstrap, origin }) => {
    await page.goto(bootstrap);
    await launchMockViaWizard(page, epubPath, 'mock-prefix-target');

    // Wait for Progress to reach finished and expose authenticated EPUB download.
    await expect(page.locator('#download-epub-btn')).toBeVisible({ timeout: 15000 });
    await expect(page.locator('.prog-hero .t')).toHaveText('Harbor Bells');
    const downloadHref = await page.locator('#download-epub-btn').getAttribute('href');
    expect(downloadHref).toMatch(/^\/api\/jobs\/.+\/epub$/);
    const dlResp = await page.request.get(`${origin}${downloadHref}`);
    expect(dlResp.status()).toBe(200);
    expect(dlResp.headers()['content-type']).toBe('application/epub+zip');
    expect(dlResp.headers()['content-disposition']).toContain('harbor.Italian.epub');
    const dlBytes = await dlResp.body();
    expect(dlBytes.subarray(0, 4).toString('binary')).toBe('PK\x03\x04');

    // Open Review, pick the chapter segment containing <em> marker, edit draft, and Flag.
    await page.getByRole('button', { name: 'Open review →' }).click();
    await expect(page.locator('.rev-edit').first()).toBeVisible();
    await expect(page.locator('#bookbar')).toBeVisible();
    const chapterRow = page.locator('.rev-row', { hasText: 'Chapter One' }).first();
    if (await chapterRow.count()) await chapterRow.click();
    await expect(page.locator('.rev-markers')).toContainText('Protected formatting markers intact');

    const firstEdit = page.locator('.rev-edit').first();
    const originalVal = await firstEdit.inputValue();
    const draftVal = originalVal.replace(/pier|molo|harbor|lantern/i, 'lanterna') + ' (bozza)';
    await firstEdit.fill(draftVal);
    await expect(page.locator('#rev-draft-badge')).toContainText('unsaved draft');
    await page.locator('.rev-flag').click();
    await expect(page.locator('.rev-flag')).toContainText('Flagged');
    await expect(page.locator('.rev-edit').first()).toHaveValue(draftVal);

    // Save first correction -> Validate -> Save second correction -> Revisit Validation triggers fresh POST.
    await page.locator('#rev-save').click();
    await expect(page.locator('#rev-save-status')).toContainText('saved');

    let validatePosts = 0;
    page.on('request', req => {
      if (req.method() === 'POST' && /\/api\/jobs\/.+\/validate$/.test(req.url())) validatePosts++;
    });
    await page.getByRole('button', { name: 'Validation', exact: true }).click();
    await expect(page.locator('#val-download-epub')).toBeVisible({ timeout: 10000 });
    expect(validatePosts).toBe(1);

    await page.getByRole('tab', { name: 'Review' }).click();
    await expect(page.locator('.rev-edit').first()).toBeVisible();
    await page.locator('.rev-edit').first().fill(draftVal + ' v2');
    await page.locator('#rev-save').click();
    await expect(page.locator('#rev-save-status')).toContainText('saved');

    await page.getByRole('tab', { name: 'Validation' }).click();
    await expect(page.locator('#val-download-epub')).toBeVisible({ timeout: 10000 });
    expect(validatePosts).toBe(2);
    expect(errors).toEqual([]);
  });
});

test('incomplete mock-malformed-json launch preserves draft EPUB, offers direct browser retry/resume, and opens review', async ({ page }, testInfo) => {
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  const epubPath = testInfo.outputPath('malformed.epub');
  buildMinimalEpub(epubPath, 'Malformed Trial');

  await withServer(testInfo, async ({ bootstrap }) => {
    await page.goto(bootstrap);
    await launchMockViaWizard(page, epubPath, 'mock-malformed-json');

    await expect(
      page.locator('#rev-unresolved-summary, #download-epub-btn').first()
    ).toBeVisible({ timeout: 15000 });

    if (await page.locator('#retrybtn').isVisible()) {
      await expect(page.locator('#download-epub-btn')).toContainText('Download draft EPUB');
      await page.locator('#retrybtn').click();
      await expect(page.locator('#toast')).toContainText('unresolved');
      await expect(page.locator('#retry-resume-now')).toBeVisible();
      await expect(page.locator('#toast')).not.toContainText('bookforge resume');
      await page.getByRole('button', { name: 'Open review →' }).click();
    }

    await expect(page.locator('#rev-unresolved-summary')).toBeVisible({ timeout: 15000 });
    await expect(page.locator('#rev-download-epub')).toContainText('Download draft EPUB');
    await expect(page.locator('#rev-resume-now')).toBeVisible({ timeout: 15000 });
    await expect(page.locator('#stage')).not.toContainText('bookforge resume');
    expect(errors).toEqual([]);
  });
});

test('keyboard focus reaches all sidebar nav tabs and upload, and 390/768/1024/1440px avoid overflow and overlap', async ({ page }, testInfo) => {
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  const epubPath = testInfo.outputPath('responsive.epub');
  buildMinimalEpub(epubPath, 'Responsive Book');

  await withServer(testInfo, async ({ bootstrap }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(bootstrap);
    await expect(page.getByRole('heading', { name: 'Your library' })).toBeVisible();
    await expect(page.locator('#nav button.tab')).toHaveCount(8);

    // Keyboard Tab must reach all 8 native navigation buttons in sidebar order.
    const focusedTabs = new Set();
    for (let i = 0; i < 18; i++) {
      await page.keyboard.press('Tab');
      const info = await page.evaluate(() => {
        const el = document.activeElement;
        return el ? { tag: el.tagName, cls: el.className, text: (el.textContent || '').trim() } : null;
      });
      if (info && info.tag === 'BUTTON' && info.cls.includes('tab')) focusedTabs.add(info.text);
    }
    expect(focusedTabs.size).toBe(8);

    // Theme toggle persists across reload; sidebar collapses and expands cleanly.
    await page.locator('.sidebar-foot .themetoggle').click();
    await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
    await page.reload();
    await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
    await page.locator('#rail-toggle').click();
    await expect(page.locator('#shell')).toHaveClass(/sidebar-collapsed/);
    await page.locator('#rail-toggle').click();
    await expect(page.locator('#shell')).not.toHaveClass(/sidebar-collapsed/);

    // Create one completed job so all book screens can be verified across viewports.
    await launchMockViaWizard(page, epubPath, 'mock-prefix-target');
    await expect(page.locator('#download-epub-btn')).toBeVisible({ timeout: 15000 });

    // Verify Wizard Step 3 browse shortcut opens the searchable model picker, filters in place, and selects without manual ID entry.
    await page.getByRole('button', { name: '+ New translation', exact: true }).first().click();
    await page.locator('#fileinput').setInputFiles(epubPath);
    await page.locator('#wiznext').click();
    await page.locator('#wiznext').click();
    await page.getByRole('button', { name: 'Browse & search all models →', exact: true }).click();
    await expect(page.locator('#w_model_search')).toBeVisible();
    await page.locator('.advbody .chip', { hasText: 'mock' }).click();
    await expect(page.locator('#w_model_source')).toContainText('Built-in');
    await page.locator('#w_model_search').click();
    await page.locator('#w_model_search').fill('uppercase');
    await expect(page.locator('#w_model_search')).toBeFocused();
    await expect(page.locator('#w_model_browser .modelcard')).toHaveCount(1);
    await page.locator('#w_model_browser .modelcard').first().click();
    await expect(page.locator('#w_modelid')).toHaveValue('mock-uppercase');
    await expect(page.locator('#wiz-fact-engine')).toContainText('mock · mock-uppercase');

    // Verify Reasoning / thinking selector updates wire hint and summary for DeepSeek and OpenRouter.
    await page.locator('.advbody .chip', { hasText: 'deepseek' }).first().click();
    await page.locator('#w_reasoning_chips button[data-reasoning="on"]').click();
    await expect(page.locator('#w_reasoning_badge')).toHaveText('on');
    await expect(page.locator('#w_reasoning_hint')).toContainText('thinking: {"type": "enabled"}');
    await expect(page.locator('#wiz-fact-engine')).toContainText('reasoning: on');
    await page.locator('.advbody .chip', { hasText: 'openrouter' }).first().click();
    await page.locator('#w_reasoning_chips button[data-reasoning="high"]').click();
    await expect(page.locator('#w_reasoning_hint')).toContainText('reasoning: {"effort": "high"}');
    await expect(page.locator('#wiz-fact-engine')).toContainText('reasoning: high');

    // Verify upload dropzone is keyboard-focusable on Wizard step 0.
    await page.getByRole('button', { name: '+ New translation', exact: true }).first().click();
    await expect(page.locator('#epub-dropzone')).toBeVisible();
    await page.locator('#epub-dropzone').focus();
    const dropFocused = await page.evaluate(() => document.activeElement && document.activeElement.id === 'epub-dropzone');
    expect(dropFocused).toBe(true);

    // Verify zero horizontal overflow across 390, 768, 1024, and 1440px on all key screens.
    for (const width of [390, 768, 1024, 1440]) {
      await page.setViewportSize({ width, height: 844 });
      for (const screenBtn of ['Library', 'Progress', 'Review', 'Validation', 'Audiobooks', 'Glossary', 'Styles', 'Entities']) {
        await navClick(page, screenBtn);
        if (screenBtn === 'Review') await expect(page.locator('.rev-edit').first()).toBeVisible();
        if (screenBtn === 'Validation') await expect(page.locator('.val-hero')).toBeVisible({ timeout: 10000 });
        const metrics = await page.evaluate(() => ({
          scrollWidth: document.documentElement.scrollWidth,
          innerWidth: window.innerWidth,
        }));
        expect(metrics.scrollWidth, `${screenBtn} at ${width}px`).toBeLessThanOrEqual(metrics.innerWidth);
      }
      if (width === 390) {
        await navClick(page, 'Review');
        await expect(page.locator('.rev-edit').first()).toBeVisible();
        const box = await page.locator('.rev-edit').first().boundingBox();
        const saveBox = await page.locator('#rev-save').boundingBox();
        expect(box.width).toBeGreaterThanOrEqual(280);
        expect(saveBox.x + saveBox.width).toBeLessThanOrEqual(390);
      }
    }
    expect(errors).toEqual([]);
  });
});

test('review preserves segment-list scroll position on selection, supports search and Alt+Arrow navigation', async ({ page }, testInfo) => {
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  const epubPath = testInfo.outputPath('long-book.epub');
  buildMinimalEpub(epubPath, 'Long Scroll Novel', 18);

  await withServer(testInfo, async ({ bootstrap }) => {
    await page.setViewportSize({ width: 1280, height: 760 });
    await page.goto(bootstrap);
    await launchMockViaWizard(page, epubPath, 'mock-prefix-target');
    await expect(page.locator('#download-epub-btn')).toBeVisible({ timeout: 20000 });

    // Library search and filter find the book cleanly by OPF title.
    await navClick(page, 'Library');
    await expect(page.locator('.book-title', { hasText: 'Long Scroll Novel' })).toBeVisible();
    await page.locator('#lib-search-input').fill('Long Scroll');
    await expect(page.locator('.book-card')).toHaveCount(1);
    await page.locator('.book-title-btn', { hasText: 'Long Scroll Novel' }).click();

    // Scroll down the Review segment list, click a lower segment, verify scrollTop does not reset to 0.
    await expect(page.locator('#rev-rows .rev-row').nth(14)).toBeVisible();
    const scrolledTop = await page.evaluate(() => {
      const list = document.querySelector('#rev-rows');
      list.scrollTop = list.scrollHeight;
      return list.scrollTop;
    });
    expect(scrolledTop).toBeGreaterThan(80);
    await page.locator('#rev-rows .rev-row').nth(14).click();
    const afterClickTop = await page.evaluate(() => document.querySelector('#rev-rows').scrollTop);
    expect(afterClickTop).toBeGreaterThan(80);
    await expect(page.locator('.rev-bar .ref')).toContainText('Chapter 14');

    // Alt+ArrowRight advances cleanly to Chapter 15.
    await page.keyboard.press('Alt+ArrowRight');
    await expect(page.locator('.rev-bar .ref')).toContainText('Chapter 15');

    // Searching in the left pane filters rows without resetting right-pane editor or losing search focus.
    await page.evaluate(() => { document.querySelector('#rev-main .rev-bar').dataset.keepAlive = 'yes'; });
    const revSearch = page.locator('#rev-search-input');
    await revSearch.click();
    await revSearch.fill('passage 15');
    await expect(revSearch).toBeFocused();
    await expect(page.locator('#rev-rows .rev-row')).toHaveCount(1);
    await expect(page.locator('.rev-bar .ref')).toContainText('Chapter 15');
    const keptMain = await page.evaluate(() => document.querySelector('#rev-main .rev-bar').dataset.keepAlive);
    expect(keptMain).toBe('yes');
    await revSearch.fill('');

    // At 1024px desktop width with BookBar wrapping, Review stays locked to viewport height (no outer scroll).
    await page.setViewportSize({ width: 1024, height: 760 });
    await expect(page.locator('#shell')).toHaveClass(/screen-review/);
    const verticalOverflow = await page.evaluate(() => document.documentElement.scrollHeight - window.innerHeight);
    expect(verticalOverflow).toBeLessThanOrEqual(1);

    // Sidebar preview text strips raw <m1> formatting markers.
    const previews = await page.locator('#rev-rows .rev-row .prev').allTextContents();
    expect(previews.some(t => /<\/?m\d+>/.test(t))).toBe(false);
    expect(errors).toEqual([]);
  });
});

test('knowledge base CRUD works end-to-end across Glossary, Styles, and Entities with scope ID toggle', async ({ page }, testInfo) => {
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));

  await withServer(testInfo, async ({ bootstrap }) => {
    await page.setViewportSize({ width: 1280, height: 840 });
    await page.goto(bootstrap);

    // Glossary add & remove.
    await navClick(page, 'Glossary');
    await page.locator('#gl_src').fill('Harbor Watch');
    await page.locator('#gl_tgt').fill('Guardia del Porto');
    await page.getByRole('button', { name: 'Add term', exact: true }).click();
    await expect(page.locator('#gl_table')).toContainText('Harbor Watch');
    await expect(page.locator('#gl_table')).toContainText('Guardia del Porto');
    await page.locator('#gl_table .row-action.danger').first().click();
    await expect(page.locator('#gl_table')).not.toContainText('Harbor Watch');

    // Styles: starter template button, add, edit, save resets editor back to add mode, delete.
    await navClick(page, 'Styles');
    await page.getByRole('button', { name: 'Insert starter TOML template', exact: true }).click();
    await expect(page.locator('#st_content')).toHaveValue(/schema_version = 1/);
    await page.getByRole('button', { name: 'Add sheet', exact: true }).click();
    await expect(page.locator('#st_table .gl-row')).toHaveCount(1);
    await page.locator('#st_table .row-action').first().click();
    await expect(page.getByRole('button', { name: 'Save changes', exact: true })).toBeVisible();
    await expect(page.locator('#st_scope')).toBeDisabled();
    await page.getByRole('button', { name: 'Save changes', exact: true }).click();
    await expect(page.getByRole('button', { name: 'Add sheet', exact: true })).toBeVisible();
    await expect(page.locator('#st_scope')).toBeEnabled();
    await page.locator('#st_table .row-action.danger').first().click();
    await expect(page.locator('#st_table')).toContainText('No style sheets stored yet.');

    // Entities: changing Scope from Global to Series reveals #en_scope_id while preserving form text.
    await navClick(page, 'Entities');
    await page.locator('#en_source').fill('Captain Vera');
    await page.locator('#en_target').fill('Capitana Vera');
    await page.locator('#en_scope').selectOption('series');
    await expect(page.locator('#en_scope_id')).toBeVisible();
    await expect(page.locator('#en_source')).toHaveValue('Captain Vera');
    await page.locator('#en_scope_id').fill('harbor-trilogy');
    await page.getByRole('button', { name: 'Add entity', exact: true }).click();
    await expect(page.locator('#en_table')).toContainText('Captain Vera');
    await expect(page.locator('#en_table')).toContainText('Capitana Vera');
    await page.locator('#en_table .row-action.danger').first().click();
    await expect(page.locator('#en_table')).toContainText('No entities stored yet.');
    expect(errors).toEqual([]);
  });
});

test('editorial review drawer runs offline audit, displays consistency sheet and redline card, and applies suggestion in 1 click', async ({ page }, testInfo) => {
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  const epubPath = testInfo.outputPath('editorial.epub');
  buildMinimalEpub(epubPath, 'Editorial Proof');

  await withServer(testInfo, async ({ bootstrap }) => {
    await page.setViewportSize({ width: 1366, height: 860 });
    await page.goto(bootstrap);

    // Create a completed mock translation first.
    await launchMockViaWizard(page, epubPath, 'mock-prefix-target');

    await expect(page.locator('#progpill')).toContainText(/Completed/i, { timeout: 25_000 });
    await expect(page.locator('#prog-editorial-btn')).toBeVisible();

    // Jump straight into Review with the Editorial Reviewer drawer open.
    await page.locator('#prog-editorial-btn').click();
    await expect(page.locator('#rev-ed-drawer')).toBeVisible();
    await page.locator('#ed-start-btn').click();

    // Wait for consistency sheet banner and 1-click redline card (with inline diff) to render.
    await expect(page.locator('#rev-ed-summary')).toBeVisible({ timeout: 20_000 });
    await expect(page.locator('#rev-ed-summary')).toContainText('Book-wide consistency sheet');
    await expect(page.locator('#rev-findings .rev-finding')).toHaveCount(1);
    await expect(page.locator('#rev-findings .rev-finding-diff ins.diff-ins')).toContainText('(reviewed)');

    // Expand consistency sheet, select the rule if unchecked (e.g. typography rule), and promote it to Knowledge Base.
    await page.locator('#rev-ed-rules-details > summary').click();
    const firstChk = page.locator('#rev-ed-rules-details .rev-ed-rule-chk').first();
    if (!(await firstChk.isChecked())) await firstChk.check();
    await expect(page.locator('#rev-promote-rules-btn')).toBeEnabled();
    await page.locator('#rev-promote-rules-btn').click();
    await expect(page.locator('#rev-promote-status')).toContainText(/Saved/i, { timeout: 10_000 });

    // Click 1-click Apply suggestion and verify textarea + EPUB update, finding clears, and Undo button appears.
    await page.locator('#rev-findings button[data-apply-finding]').first().click();
    await expect(page.locator('#rev-findings')).toHaveCount(0, { timeout: 15_000 });
    await expect(page.locator('.rev-edit').first()).toHaveValue(/\(reviewed\)/);
    await expect(page.locator('#rev-undo-btn')).toBeVisible();

    // Click 1-click Undo edit and verify original model translation is restored.
    await page.locator('#rev-undo-btn').click();
    await expect(page.locator('.rev-edit').first()).not.toHaveValue(/\(reviewed\)/, { timeout: 15_000 });
    await expect(page.locator('#rev-undo-btn')).toHaveCount(0);
    expect(errors).toEqual([]);
  });
});

test('wizard Pre-Translation Book Bible generates editable preview, binds book_id, and launches translation', async ({ page }, testInfo) => {
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  const epubPath = testInfo.outputPath('bible-e2e.epub');
  buildMinimalEpub(epubPath, 'Book Bible Proof');

  await withServer(testInfo, async ({ bootstrap }) => {
    await page.setViewportSize({ width: 1366, height: 860 });
    await page.goto(bootstrap);

    await page.getByRole('button', { name: '+ New translation', exact: true }).first().click();
    await page.locator('#fileinput').setInputFiles(epubPath);
    await page.locator('#wiznext').click();
    await page.locator('#wiznext').click();
    await page.locator('#wiznext').click();

    // Switch provider to offline mock in Advanced, then generate Book Bible.
    await page.locator('.advtoggle').click();
    await page.locator('.advbody .chip', { hasText: 'mock' }).first().click();

    await expect(page.locator('#wiz-bible-generate')).toBeVisible();
    await page.locator('#wiz-bible-generate').click();

    await expect(page.locator('#wiz-bible-preview')).toBeVisible({ timeout: 15_000 });
    await expect(page.locator('#wiz-bible-preview')).toContainText('Offline mock Book Bible');
    await page.locator('#wiz-bible-approve').click();
    await expect(page.locator('#wiz-bible-badge')).toContainText(/Active · book_/, { timeout: 10_000 });

    // Launch translation with the bound Book Bible and verify completion.
    await page.locator('#wiznext').click();
    await expect(page.locator('#progpill')).toContainText(/Completed/i, { timeout: 25_000 });
    expect(errors).toEqual([]);
  });
});

test('wizard exposes PDF accept, Anthropic & Gemini native providers, DeepSeek off-peak banner, and bilingual interleaved output', async ({ page }, testInfo) => {
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  const epubPath = testInfo.outputPath('bilingual-e2e.epub');
  buildMinimalEpub(epubPath, 'Bilingual Proof');

  await withServer(testInfo, async ({ bootstrap }) => {
    await page.setViewportSize({ width: 1366, height: 860 });
    await page.goto(bootstrap);

    await page.getByRole('button', { name: '+ New translation', exact: true }).first().click();
    await expect(page.locator('#fileinput')).toHaveAttribute('accept', '.epub,.pdf');
    await page.locator('#fileinput').setInputFiles(epubPath);
    await page.locator('#wiznext').click();
    await page.locator('#wiznext').click();
    await page.locator('#wiznext').click();

    // Verify DeepSeek off-peak pricing banner renders when DeepSeek (default Balanced tier) estimate resolves.
    await expect(page.locator('#wiz-deepseek-window')).toBeVisible({ timeout: 10_000 });

    // Open Advanced and verify direct Anthropic (Claude) and Google Gemini providers + native wire hints.
    await page.locator('.advtoggle').click();
    await page.locator('.advbody .chip', { hasText: 'Anthropic (Claude)' }).first().click();
    await page.locator('#w_reasoning_chips button[data-reasoning="high"]').click();
    await expect(page.locator('#w_reasoning_hint')).toContainText('budget_tokens": 8192');
    await expect(page.locator('#w_modelid')).toHaveValue('claude-sonnet-4-5');

    await page.locator('.advbody .chip', { hasText: 'Google Gemini' }).first().click();
    await page.locator('#w_reasoning_chips button[data-reasoning="low"]').click();
    await expect(page.locator('#w_reasoning_hint')).toContainText('thinkingBudget": 1024');
    await expect(page.locator('#w_modelid')).toHaveValue('gemini-2.5-flash');

    // Switch to mock-prefix-target + Bilingual interleaved layout + Prominent style and run to completion.
    await page.locator('.advbody .chip', { hasText: 'mock' }).first().click();
    await page.locator('#w_model_browser .modelcard', { hasText: 'mock-prefix-target' }).first().click();
    await page.locator('#w_bilingual_modes button[data-bilingual-mode="append-block"]').click();
    await expect(page.locator('#w_bilingual_badge')).toHaveText('Bilingual interleaved');
    await page.locator('#w_bilingual_card button[data-bilingual-style="prominent"]').click();

    await page.locator('#wiznext').click();
    await expect(page.locator('#progpill')).toContainText(/Completed/i, { timeout: 25_000 });
    await expect(page.locator('#download-epub-btn')).toBeVisible();
    expect(errors).toEqual([]);
  });
});
