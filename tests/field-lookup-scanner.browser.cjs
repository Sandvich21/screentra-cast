// Run with Playwright against a disposable loopback Screentra server and DB.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium, request } = require('playwright');

async function main() {
  const baseURL = process.env.SCREENTRA_FIXTURE_URL;
  assert.match(baseURL || '', /^http:\/\/127\.0\.0\.1:\d+$/);
  const password = fs.readFileSync(process.env.SCREENTRA_FIXTURE_PASSWORD_FILE, 'utf8').trim();
  const shotDir = process.env.SCREENTRA_SCREENSHOT_DIR || '/opt/cursor/artifacts';
  fs.mkdirSync(shotDir, { recursive: true });
  const anon = await request.newContext({ baseURL });
  async function json(resp) {
    assert.ok(resp.ok(), `${resp.url()} returned ${resp.status()}: ${await resp.text()}`);
    return resp.json();
  }
  const setup = await anon.post('/api/setup', { data: { username: 'fixture-admin', display_name: 'Test admin', password } });
  const auth = setup.ok() ? await setup.json() : await json(await anon.post('/api/auth/login', { data: { username: 'fixture-admin', password } }));
  const token = auth.token;
  const api = await request.newContext({ baseURL, extraHTTPHeaders: { Authorization: `Bearer ${token}` } });
  const browser = await chromium.launch();
  const ctx = await browser.newContext({ baseURL, viewport: { width: 1400, height: 900 }, reducedMotion: 'reduce' });
  const errors = [];
  const page = await ctx.newPage();
  page.setDefaultTimeout(15000);
  page.on('pageerror', (e) => errors.push(e.message));

  const field = (key, label) => ({ key, label, type: 'text' });
  const { table } = await json(await api.post('/api/data/tables', { data: {
    name: 'Laptop checkout', kind: 'submissions', fields: [field('laptop', 'Laptop'), field('name', 'Name')],
  } }));
  await json(await api.post(`/api/data/tables/${table.id}/records`, { data: { values: { laptop: 'LT-14', name: 'Ada Lovelace' } } }));

  const layoutId = 'field-lookup-fixture';
  await json(await api.post('/api/layouts', { data: {
    id: layoutId, name: 'Laptop confirm', interactive: true, page_type: 'interactive',
    widgets: [
      { id: 'scan', type: 'scanner-input', x: 8, y: 12, w: 40, h: 16, z: 1, props: { label: 'Laptop', placeholder: 'Scan a code', terminator: 'both' } },
      { id: 'who', type: 'field-lookup', x: 8, y: 34, w: 50, h: 18, z: 2, props: { label: 'Checked out to', lookup_table_id: table.id, source_widget_id: 'scan', match_key: 'laptop', display_key: 'name', empty_text: 'Scan a laptop', not_found_text: 'No match' } },
    ],
  } }));
  await json(await api.post(`/api/layouts/${layoutId}/publish`, { data: {} }));

  await page.goto('/');
  await page.locator('#auth-login-username').fill('fixture-admin');
  await page.locator('#auth-login-password').fill(password);
  await page.locator('#auth-login-form button[type="submit"]').click();
  await page.locator('#auth-login-overlay').waitFor({ state: 'hidden' });
  await page.locator('#layout-browser-button').click();
  await page.locator(`[data-layout-open="${layoutId}"]`).click();

  await page.locator('#interactive-widget-mode').selectOption('normal');
  assert.equal(await page.locator('.interactive-palette-item[data-type="field-lookup"]').count(), 1);
  assert.equal(await page.locator('.interactive-palette-item[data-type="checkin-lookup"]').count(), 0);
  await page.locator('.interactive-palette-item[data-type="field-lookup"]').scrollIntoViewIfNeeded();
  await page.screenshot({ path: path.join(shotDir, 'editor-field-lookup-palette.png'), fullPage: true });

  await page.locator('#interactive-widget-mode').selectOption('interactive');
  assert.equal(await page.locator('.interactive-palette-item[data-type="scanner-input"]').count(), 1);
  await page.screenshot({ path: path.join(shotDir, 'editor-scanner-input-palette.png'), fullPage: true });

  await page.locator('[data-id="who"]').click();
  await page.locator('#field-lookup-source, [data-field-lookup], .ix-data-pill').first().waitFor({ timeout: 8000 }).catch(() => {});
  await page.screenshot({ path: path.join(shotDir, 'editor-field-lookup-canvas.png'), fullPage: true });

  const preview = await ctx.newPage();
  preview.setDefaultTimeout(15000);
  preview.on('pageerror', (e) => errors.push(e.message));
  // HTTP fixtures do not get the Secure session cookie, so preview fetches
  // need the same bearer token the editor stores after login.
  await preview.addInitScript(() => {
    const original = window.fetch.bind(window);
    window.fetch = (input, init = {}) => {
      const token = localStorage.getItem('signage.adminToken');
      const headers = new Headers(init.headers || {});
      if (token && !headers.has('Authorization')) headers.set('Authorization', token.startsWith('Bearer ') ? token : `Bearer ${token}`);
      return original(input, Object.assign({}, init, { headers }));
    };
  });
  await preview.goto(`/preview.html?layout=${layoutId}`);
  const scanner = preview.locator('[data-scanner-field]');
  await scanner.waitFor();
  async function scannerFocused() {
    return scanner.evaluate((el) => document.activeElement === el);
  }
  async function waitUntil(check, label) {
    for (let i = 0; i < 40; i++) {
      if (await check()) return;
      await preview.waitForTimeout(100);
    }
    assert.fail(label);
  }
  await waitUntil(scannerFocused, 'scanner input should focus when the layout opens');
  assert.equal(await preview.locator('[data-scanner-status]').textContent(), 'Ready to scan');
  await preview.screenshot({ path: path.join(shotDir, 'player-scanner-ready.png') });

  await scanner.fill('LT-14');
  await scanner.press('Enter');
  await waitUntil(async () => !(await scannerFocused()), 'scanner should blur after Enter');
  assert.equal(await preview.locator('[data-scanner-status]').textContent(), 'Scanned');
  assert.equal(await preview.locator('[data-scanner-value]').textContent(), 'LT-14');
  await preview.locator('[data-field-lookup-value]').waitFor();
  await waitUntil(async () => (await preview.locator('[data-field-lookup-value]').textContent()) === 'Ada Lovelace', 'field lookup should show the matching name');
  await preview.screenshot({ path: path.join(shotDir, 'player-scan-and-lookup.png') });

  await preview.locator('[data-scanner-input]').click();
  await waitUntil(scannerFocused, 'tapping the scanner should arm it again');
  await scanner.fill('NOPE');
  await scanner.press('Tab');
  await waitUntil(async () => !(await scannerFocused()), 'scanner should blur after Tab');
  await waitUntil(async () => (await preview.locator('[data-field-lookup-value]').textContent()) === 'No match', 'field lookup should show the not-found text');
  await preview.screenshot({ path: path.join(shotDir, 'player-wrong-scan.png') });

  assert.deepEqual(errors, []);
  await browser.close();
  console.log('field-lookup-scanner.browser.cjs: ok');
}

main().catch((error) => { console.error(error); process.exit(1); });
