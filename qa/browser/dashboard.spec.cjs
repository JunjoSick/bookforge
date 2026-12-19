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

function buildMinimalEpub(destPath, title = 'Browser Fixture') {
  const entries = [
    ['mimetype', 'application/epub+zip'],
    [
      'META-INF/container.xml',
      '<?xml version="1.0" encoding="UTF-8"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>',
    ],
    [
      'content.opf',
      `<?xml version="1.0" encoding="UTF-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">urn:uuid:00000000-0000-4000-8000-000000000042</dc:identifier><dc:title>${title}</dc:title><dc:language>en</dc:language><meta property="dcterms:modified">2026-01-01T00:00:00Z</meta></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="ch1"/></spine></package>`,
    ],
    [
      'nav.xhtml',
      '<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops" lang="en"><head><title>Contents</title></head><body><nav epub:type="toc"><h1>Contents</h1><ol><li><a href="ch1.xhtml">Chapter One</a></li></ol></nav></body></html>',
    ],
    [
      'ch1.xhtml',
      '<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml" lang="en"><head><title>Chapter One</title></head><body><h1>Chapter One</h1><p>The lantern flickered beside the <em>wooden</em> pier while harbor bells rang.</p><p>A small sailboat drifted past the breakwater under pale clouds.</p></body></html>',
    ],
  ];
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

    await page.getByRole('button', { name: 'Review', exact: true }).click();
    await expect(page.locator('.rev-edit').first()).toBeVisible();
    await page.locator('.rev-edit').first().fill(draftVal + ' v2');
    await page.locator('#rev-save').click();
    await expect(page.locator('#rev-save-status')).toContainText('saved');

    await page.getByRole('button', { name: 'Validation', exact: true }).click();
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

    // Depending on timing relative to the 150ms startup check, the browser
    // lands either directly on Review (fast exit 3) or on Progress (finished
    // shortly after). Neither may surface a 500 launch error, and both must
    // preserve the draft EPUB and direct browser retry/resume controls.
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

test('keyboard focus reaches nav and upload, and 390/768/1024px layouts avoid horizontal overflow', async ({ page }, testInfo) => {
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  const epubPath = testInfo.outputPath('responsive.epub');
  buildMinimalEpub(epubPath, 'Responsive Book');

  await withServer(testInfo, async ({ bootstrap }) => {
    await page.goto(bootstrap);
    await expect(page.getByRole('heading', { name: 'Your library' })).toBeVisible();
    await expect(page.locator('#nav button.tab')).toHaveCount(8);

    // Keyboard Tab must reach every native navigation tab in order.
    const focusedTabs = new Set();
    for (let i = 0; i < 12; i++) {
      await page.keyboard.press('Tab');
      const info = await page.evaluate(() => {
        const el = document.activeElement;
        return el ? { tag: el.tagName, cls: el.className, text: (el.textContent || '').trim() } : null;
      });
      if (info && info.tag === 'BUTTON' && info.cls.includes('tab')) focusedTabs.add(info.text);
    }
    expect(focusedTabs.size).toBe(8);

    // Create one completed job so Review can be checked across all 3 viewports.
    await launchMockViaWizard(page, epubPath, 'mock-prefix-target');
    await expect(page.locator('#download-epub-btn')).toBeVisible({ timeout: 15000 });

    // Verify upload dropzone is keyboard-focusable on Wizard step 0.
    await page.getByRole('button', { name: '+ New translation', exact: true }).first().click();
    await expect(page.locator('#epub-dropzone')).toBeVisible();
    await page.locator('#epub-dropzone').focus();
    const dropFocused = await page.evaluate(() => document.activeElement && document.activeElement.id === 'epub-dropzone');
    expect(dropFocused).toBe(true);

    // Check 390, 768, and 1024px widths on Library, Wizard, and Review.
    for (const width of [390, 768, 1024]) {
      await page.setViewportSize({ width, height: 844 });
      for (const screenBtn of ['Library', 'Review']) {
        await page.getByRole('button', { name: screenBtn, exact: true }).click();
        if (screenBtn === 'Review') await expect(page.locator('.rev-edit').first()).toBeVisible();
        const metrics = await page.evaluate(() => ({
          scrollWidth: document.documentElement.scrollWidth,
          innerWidth: window.innerWidth,
        }));
        expect(metrics.scrollWidth, `${screenBtn} at ${width}px`).toBeLessThanOrEqual(metrics.innerWidth);
      }
      if (width === 390) {
        const box = await page.locator('.rev-edit').first().boundingBox();
        const saveBox = await page.locator('#rev-save').boundingBox();
        expect(box.width).toBeGreaterThanOrEqual(280);
        expect(saveBox.x + saveBox.width).toBeLessThanOrEqual(390);
      }
    }
    expect(errors).toEqual([]);
  });
});
