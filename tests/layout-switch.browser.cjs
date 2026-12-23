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
  const api = await request.newContext({ baseURL, extraHTTPHeaders: { Authorization: `Bearer ${auth.token}` } });

  const field = (key, label) => ({ key, label, type: 'text' });
  const { table } = await json(await api.post('/api/data/tables', { data: {
    name: 'Laptop checkout', kind: 'directory', key_field: 'laptop',
    fields: [field('laptop', 'Laptop'), field('name', 'Name'), field('room', 'Room')],
  } }));
  await json(await api.post(`/api/data/tables/${table.id}/records`, { data: { values: { laptop: 'LT-14', name: 'Ada Lovelace', room: 'Lab 1' } } }));

  const modernId = 'laptop-signout-main';
  const classicId = 'laptop-signout';
  const signinId = 'laptop-signin';
  await json(await api.post('/api/layouts', { data: {
    id: classicId, name: 'Laptop Signout', interactive: true, page_type: 'interactive',
    widgets: [
      { id: 'classic-title', type: 'text', x: 8, y: 8, w: 80, h: 12, z: 1, props: { text: 'Classic signout' } },
      { id: 'classic-back', type: 'button', x: 8, y: 28, w: 24, h: 10, z: 2, props: { label: 'Back to menu', action: 'page_switch', targetPageId: modernId } },
    ],
  } }));
  await json(await api.post(`/api/layouts/${classicId}/publish`, { data: {} }));

  await json(await api.post('/api/layouts', { data: {
    id: signinId, name: 'Laptop SignIn', interactive: true, page_type: 'interactive',
    widgets: [
      { id: 'signin-scan', type: 'scanner-input', x: 8, y: 8, w: 40, h: 14, z: 1, props: { label: 'Laptop', placeholder: 'Scan a code', terminator: 'both' } },
      { id: 'signin-who', type: 'field-lookup', x: 8, y: 26, w: 50, h: 14, z: 2, props: { label: 'Checked out to', lookup_table_id: table.id, source_widget_id: 'signin-scan', match_key: 'laptop', display_key: 'name', empty_text: 'Scan a laptop', not_found_text: 'No match' } },
      { id: 'signin-grid', type: 'data-table-display', x: 8, y: 44, w: 70, h: 28, z: 3, props: { display_table_id: table.id, display_columns: ['laptop', 'room'], display_filter_key: '', display_filter_op: 'equals', display_filter_value: '' } },
      { id: 'signin-back', type: 'button', x: 8, y: 76, w: 24, h: 10, z: 4, props: { label: 'Back to menu', action: 'page_switch', targetPageId: modernId } },
    ],
  } }));
  await json(await api.post(`/api/layouts/${signinId}/publish`, { data: {} }));

  await json(await api.post('/api/layouts', { data: {
    id: modernId, name: 'Laptop Signout Main Page', interactive: true, page_type: 'interactive',
    interactive_theme: { version: 1, preset: 'dark' },
    widgets: [
      { id: 'to-classic', type: 'button', x: 8, y: 20, w: 30, h: 12, z: 1, props: { label: 'Classic signout', action: 'page_switch', targetPageId: classicId } },
      { id: 'to-signin', type: 'button', x: 8, y: 38, w: 30, h: 12, z: 2, props: { label: 'Laptop SignIn', action: 'page_switch', targetPageId: signinId } },
    ],
  } }));
  await json(await api.post(`/api/layouts/${modernId}/publish`, { data: {} }));

  const display = await json(await api.post('/api/clients/virtual', { data: { name: 'Lobby display' } }));
  await json(await api.put(`/api/clients/${display.id}/virtual`, { data: { layout_id: modernId } }));
  const cap = (await json(await api.get(`/api/clients/${display.id}/player-capability/0`))).capability;

  const lookupDenied = await anon.get('/api/data/display/lookup?' + new URLSearchParams({
    layout_id: 'unrelated-layout', widget: 'signin-who', q: 'LT-14', client_id: display.id, display_index: '0',
  }), { headers: { 'X-SCREENTRA-PLAYER-CAPABILITY': cap } });
  assert.equal(lookupDenied.status(), 403);

  const browser = await chromium.launch();
  const ctx = await browser.newContext({ baseURL, viewport: { width: 1400, height: 900 }, reducedMotion: 'reduce' });
  const errors = [];
  const page = await ctx.newPage();
  page.setDefaultTimeout(15000);
  page.on('pageerror', (e) => errors.push(e.message));
  const failed = [];
  page.on('response', (res) => {
    const url = res.url();
    if ((url.includes('/api/data/display/player') || url.includes('/api/data/display/lookup')) && res.status() === 403) {
      failed.push(`${res.status()} ${url}`);
    }
  });

  await page.goto(display.url + '&player_capability=' + encodeURIComponent(cap));
  await page.locator('.interactive-live-button', { hasText: 'Classic signout' }).waitFor();
  const modernState = await page.evaluate(() => {
    const layer = document.querySelector('.ly.active') || document.querySelector('.ly');
    return {
      modern: layer && layer.dataset.ixModern,
      rootClass: !!(layer && layer.classList.contains('ix-root')),
      accent: layer ? getComputedStyle(layer).getPropertyValue('--ix-accent').trim() : '',
    };
  });
  assert.equal(modernState.modern, '1');
  assert.equal(modernState.rootClass, true);
  assert.ok(modernState.accent, 'modern layout should publish --ix-accent');
  await page.screenshot({ path: path.join(shotDir, 'layout_switch_modern_main.png') });

  await page.locator('.interactive-live-button', { hasText: 'Classic signout' }).click();
  await page.getByText('Classic signout').waitFor();
  await page.waitForTimeout(200);
  const classicState = await page.evaluate(() => {
    const layer = document.querySelector('.ly.active') || document.querySelector('.ly');
    const style = layer ? getComputedStyle(layer) : null;
    return {
      modern: layer && layer.dataset.ixModern,
      rootClass: !!(layer && layer.classList.contains('ix-root')),
      accent: style ? style.getPropertyValue('--ix-accent').trim() : '',
      surface: style ? style.getPropertyValue('--ix-surface').trim() : '',
      font: style ? style.getPropertyValue('--ix-font').trim() : '',
      container: layer ? layer.style.containerType : '',
    };
  });
  assert.equal(classicState.modern, undefined);
  assert.equal(classicState.rootClass, false);
  assert.equal(classicState.accent, '');
  assert.equal(classicState.surface, '');
  assert.equal(classicState.font, '');
  await page.screenshot({ path: path.join(shotDir, 'layout_switch_classic_cleared.png') });

  await page.locator('.interactive-live-button', { hasText: 'Back to menu' }).click();
  await page.locator('.interactive-live-button', { hasText: 'Laptop SignIn' }).waitFor();
  await page.locator('.interactive-live-button', { hasText: 'Laptop SignIn' }).click();
  await page.locator('[data-ripley-widget-type="data-table-display"] table tbody tr').first().waitFor();
  assert.equal(await page.locator('[data-ripley-widget-type="data-table-display"]').getByText('Table data unavailable').count(), 0);
  const scanner = page.locator('[data-scanner-field]');
  await scanner.waitFor();
  await scanner.fill('LT-14');
  await scanner.press('Enter');
  await page.locator('[data-field-lookup-value]').waitFor();
  for (let i = 0; i < 40; i++) {
    if ((await page.locator('[data-field-lookup-value]').textContent()) === 'Ada Lovelace') break;
    await page.waitForTimeout(100);
  }
  assert.equal(await page.locator('[data-field-lookup-value]').textContent(), 'Ada Lovelace');
  await page.screenshot({ path: path.join(shotDir, 'layout_switch_signin_data.png') });

  await page.locator('.interactive-live-button', { hasText: 'Back to menu' }).click();
  await page.locator('.interactive-live-button', { hasText: 'Laptop SignIn' }).waitFor();
  await page.locator('.interactive-live-button', { hasText: 'Laptop SignIn' }).click();
  await page.locator('[data-ripley-widget-type="data-table-display"] table tbody tr').first().waitFor();
  await page.screenshot({ path: path.join(shotDir, 'layout_switch_signin_return.png') });

  assert.deepEqual(failed, []);
  assert.deepEqual(errors, []);
  await browser.close();
  console.log('layout-switch.browser.cjs: ok');
}

main().catch((error) => { console.error(error); process.exit(1); });
