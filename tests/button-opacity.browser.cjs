// Run against a disposable, loopback-only Screentra server with an empty database
// and an isolated cached renderer seeded with the same server player.js.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { chromium, request } = require('playwright');

async function main() {
  const baseURL = process.env.SCREENTRA_FIXTURE_URL;
  const cachedURL = process.env.SCREENTRA_CACHED_FIXTURE_URL;
  for (const url of [baseURL, cachedURL]) assert.match(url || '', /^http:\/\/127\.0\.0\.1:\d+$/);
  const password = fs.readFileSync(process.env.SCREENTRA_FIXTURE_PASSWORD_FILE, 'utf8').trim();
  const publicApi = await request.newContext({ baseURL });
  const setup = await publicApi.post('/api/setup', { data: { username: 'fixture-admin', display_name: 'Test admin', password } });
  assert.ok(setup.ok(), `Bootstrap: ${setup.status()}`);
  const { token } = await setup.json();
  const api = await request.newContext({ baseURL, extraHTTPHeaders: { Authorization: `Bearer ${token}` } });
  const browser = await chromium.launch();
  const context = await browser.newContext({ baseURL, viewport: { width: 1400, height: 900 }, reducedMotion: 'reduce' });
  const page = await context.newPage();
  page.setDefaultTimeout(9000);
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const fixture = 'button-opacity-fixture';
  const destination = 'button-opacity-target';
  const editURL = `/api/layouts/${fixture}`;
  const button = (id, y, props) => ({ id, widget_type: 'button', x: 10, y, w: 30, h: 10, z: 1, props: { label: id, action: 'page_switch', targetPageId: destination, ...props } });
  const create = async (layout) => {
    const response = await api.post('/api/layouts', { data: { interactive: true, page_type: 'interactive', ...layout } });
    assert.ok(response.ok(), `Create fixture: ${response.status()}`);
  };
  const read = async () => {
    const r = await api.get(editURL);
    assert.ok(r.ok());
    return r.json();
  };
  const readOpacity = async (expected) => {
    for (let i = 0; i < 30; i++) {
      const layout = await read();
      if (layout.widgets.find((w) => w.id === 'adjustable').props.opacity === expected) return layout;
      await new Promise((r) => setTimeout(r, 100));
    }
    assert.fail(`Opacity ${expected} was not persisted`);
  };
  const paint = async (p, selector, value) => p.waitForFunction(({ selector, value }) => {
    const el = document.querySelector(selector);
    return el && Number(getComputedStyle(el).opacity) === value;
  }, { selector, value }, { timeout: 9000 });
  const editorLayer = '[data-id="adjustable"] .interactive-widget-content';
  const runtimeLayer = (id) => `[data-interactive-widget-id="${id}"]`;
  try {
    await create({ id: destination, name: 'Opacity destination', widgets: [] });
    await create({ id: fixture, name: 'Button opacity fixture', widgets: [
      button('adjustable', 10, { appearance: 'color', background: '#123456' }),
      button('legacy', 25, {}),
      button('image-style', 40, { appearance: 'image', image_url: '/opacity-test.png', opacity: 65 }),
      { id: 'typing', widget_type: 'textbox', x: 10, y: 54, w: 30, h: 10, z: 1, props: { label: 'Focus to open keyboard' } },
      { id: 'keyboard', widget_type: 'keyboard', x: 0, y: 72, w: 100, h: 28, z: 5, props: { visibility: 'on_focus', mode: 'number' } },
    ] });
    await page.goto('/');
    const signIn = async () => {
      await page.locator('#auth-login-username').fill('fixture-admin');
      await page.locator('#auth-login-password').fill(password);
      await page.locator('#auth-login-form button[type="submit"]').click();
      await page.locator('#auth-login-overlay').waitFor({ state: 'hidden' });
    };
    await signIn();
    const open = async () => {
      await page.locator('#layout-browser-button').click();
      await page.locator(`[data-layout-open="${fixture}"]`).click();
      await page.locator('[data-id="adjustable"]').click();
      const appearance = page.locator('[data-section="appearance"]');
      if (!(await appearance.evaluate((el) => el.open))) await appearance.locator('summary').click();
      const input = appearance.getByRole('spinbutton', { name: 'Opacity (%)' });
      await input.waitFor({ state: 'visible' });
      return input;
    };
    let input = await open();
    assert.equal(await input.inputValue(), '100');
    await input.fill('37');
    await input.press('Tab');
    await paint(page, editorLayer, 0.37);
    await readOpacity(37);
    await page.reload();
    await signIn();
    input = await open();
    assert.equal(await input.inputValue(), '37');
    await input.fill('140');
    await input.press('Tab');
    assert.equal(await input.inputValue(), '100');
    await readOpacity(100);
    await input.fill('1');
    await input.press('Tab');
    await paint(page, editorLayer, 0.01);
    await readOpacity(1);
    await input.fill('0');
    await input.press('Tab');
    await paint(page, editorLayer, 0);
    const saved = await readOpacity(0);
    assert.equal(await page.locator('[data-id="adjustable"]').evaluate((el) => getComputedStyle(el).opacity), '1');
    const preview = await context.newPage();
    preview.on('pageerror', (e) => errors.push(e.message));
    // The isolated server uses HTTP; explicitly authenticate its protected preview reads.
    await preview.route((url) => url.origin === baseURL && url.pathname.startsWith('/api/'), (route) =>
      route.continue({ headers: { ...route.request().headers(), authorization: `Bearer ${token}` } }));
    await preview.goto(`/preview.html?layout=${fixture}`);
    await paint(preview, runtimeLayer('adjustable'), 0);
    await paint(preview, runtimeLayer('legacy'), 1);
    await paint(preview, runtimeLayer('image-style'), 0.65);
    await preview.locator('[data-interactive-widget-id="typing"] input').focus();
    await preview.waitForFunction(() => document.getElementById('stage').__keyboardOpen === true);
    await paint(preview, runtimeLayer('image-style'), 0.65);
    await paint(preview, runtimeLayer('adjustable'), 0);
    await preview.locator(runtimeLayer('adjustable')).getByRole('button').click();
    await preview.locator('#preview-status').filter({ hasText: 'Opacity destination' }).waitFor({ state: 'attached' });
    const offline = await context.newPage();
    offline.on('pageerror', (e) => errors.push(e.message));
    // Feed only the saved layout; the actual cached HTML and embedded JS come from the renderer.
    await offline.route('**/assigned-layout.json?*', (route) => route.fulfill({ json: saved }));
    await offline.goto(cachedURL + '/cached');
    await paint(offline, runtimeLayer('adjustable'), 0);
    await paint(offline, runtimeLayer('legacy'), 1);
    await paint(offline, runtimeLayer('image-style'), 0.65);
    assert.equal(await offline.evaluate(() => window.SCREENTRA_PLAYER_EMBED), true);
    assert.deepEqual(errors, []);
    console.log('PASS: Appearance control, save/reopen, clamp, 1% and 0%, legacy default, image style, keyboard motion, transparent click, and cached player');
  } finally {
    await browser.close();
    await api.dispose();
    await publicApi.dispose();
  }
}
main().catch((e) => { console.error(e); process.exitCode = 1; });
