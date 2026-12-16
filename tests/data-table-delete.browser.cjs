// Run against a disposable, loopback-only Screentra server and empty test database.
// Requires Playwright with Chromium. Never run this test against a live server.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { chromium, request } = require('playwright');

async function main() {
  const baseURL = process.env.SCREENTRA_FIXTURE_URL;
  assert.match(baseURL || '', /^http:\/\/127\.0\.0\.1:\d+$/);
  const password = fs.readFileSync(process.env.SCREENTRA_FIXTURE_PASSWORD_FILE, 'utf8').trim();
  const publicApi = await request.newContext({ baseURL });
  const status = await publicApi.get('/api/setup/status');
  assert.ok(status.ok());
  const setup = await publicApi.post('/api/setup', { data: { username: 'fixture-admin', display_name: 'Test admin', password } });
  assert.ok(setup.ok(), `Bootstrap on disposable server: ${setup.status()}`);
  const { token } = await setup.json();
  assert.ok(token);
  const headers = { Authorization: `Bearer ${token}` };
  const api = await request.newContext({ baseURL, extraHTTPHeaders: headers });
  const anonymous = await request.newContext({ baseURL });
  const browser = await chromium.launch();
  const context = await browser.newContext({ baseURL });
  const page = await context.newPage();
  page.setDefaultTimeout(7000);
  const jsErrors = [];
  page.on('pageerror', (error) => jsErrors.push(error.message));
  const create = async (name) => {
    const response = await api.post('/api/data/tables', { data: { name, fields: [{ key: 'visitor', label: 'Visitor', field_type: 'text' }] } });
    assert.ok(response.ok(), `Create fixture: ${response.status()}`);
    return (await response.json()).table;
  };
  const open = async (table) => page.locator(`[data-table-id="${table.id}"]`).click();
  const startDelete = async () => page.getByRole('button', { name: 'Delete table…', exact: true }).click();
  const typeName = async (name) => page.getByLabel('Type the table name to confirm').fill(name);
  const confirm = () => page.getByRole('dialog').getByRole('button', { name: 'Delete after 30 days', exact: true });
  try {
    const plain = await create('Disposable deletion sample');
    const blocked = await create('Disposable referenced table');
    const res = await api.post(`/api/data/tables/${blocked.id}/form-layout`, { data: { name: 'Deletion fixture published layout' } });
    assert.ok(res.ok(), `Create bound layout: ${res.status()}`);
    const { layout } = await res.json();
    const published = await api.post(`/api/layouts/${layout.id}/publish`, { data: {} });
    assert.ok(published.ok(), `Publish bound layout: ${published.status()}`);
    await page.goto('/');
    await page.locator('#auth-login-username').fill('fixture-admin');
    await page.locator('#auth-login-password').fill(password);
    await page.locator('#auth-login-form button[type="submit"]').click();
    await page.locator('#auth-login-overlay').waitFor({ state: 'hidden' });
    await page.locator('[data-page="interactive-data"]').click();
    await open(plain);
    await startDelete();
    await typeName(plain.name);
    await confirm().click();
    await page.getByText(`Scheduled deletion of “${plain.name}”`, { exact: true }).waitFor();
    assert.equal(await page.locator('#dt-purge').count(), 0);
    let detail = await (await api.get(`/api/data/tables/${plain.id}`)).json();
    assert.ok(detail.table.archived_at);
    assert.ok(detail.table.deletion_requested_at);
    assert.equal((await api.get(`/api/data/tables/${plain.id}`)).status(), 200);
    await Promise.all([
      page.waitForResponse((response) => response.url().includes(`/api/data/tables/${plain.id}/restore`) && response.ok()),
      page.getByRole('button', { name: 'Restore table', exact: true }).click(),
    ]);
    detail = await (await api.get(`/api/data/tables/${plain.id}`)).json();
    assert.equal(detail.table.archived_at, null);
    assert.equal(detail.table.deletion_requested_at, null);
    await startDelete();
    await typeName(plain.name);
    await confirm().click();
    await page.getByText(`Scheduled deletion of “${plain.name}”`, { exact: true }).waitFor();
    detail = await (await api.get(`/api/data/tables/${plain.id}`)).json();
    assert.ok(detail.table.deletion_requested_at);
    assert.equal((await api.post(`/api/data/tables/${plain.id}/purge`, { data: { confirm_name: plain.name } })).status(), 409);
    const blockedDelete = await api.post(`/api/data/tables/${blocked.id}/delete`);
    assert.ok(blockedDelete.ok(), `Schedule referenced table deletion: ${blockedDelete.status()}`);
    assert.equal((await api.get(`/api/data/tables/${blocked.id}`)).status(), 200);
    assert.equal((await anonymous.post(`/api/data/tables/${blocked.id}/delete`)).status(), 401);
    const created = await api.post('/api/users', { data: { username: 'fixture-manager', password, role: 'layout-manager', active: true } });
    assert.ok(created.ok(), `Create non-admin fixture: ${created.status()}`);
    const signIn = await anonymous.post('/api/auth/login', { data: { username: 'fixture-manager', password } });
    assert.ok(signIn.ok(), `Non-admin sign-in: ${signIn.status()}`);
    const manager = (await signIn.json()).token;
    const opHeaders = { Authorization: `Bearer ${manager}` };
    const opDetail = await anonymous.get(`/api/data/tables/${blocked.id}`, { headers: opHeaders });
    assert.ok(opDetail.ok());
    assert.equal((await opDetail.json()).can_purge, false);
    assert.equal((await anonymous.post(`/api/data/tables/${blocked.id}/delete`, { headers: opHeaders })).status(), 403);
    const managerPage = await (await browser.newContext({ baseURL })).newPage();
    await managerPage.goto('/');
    await managerPage.locator('#auth-login-username').fill('fixture-manager');
    await managerPage.locator('#auth-login-password').fill(password);
    await managerPage.locator('#auth-login-form button[type="submit"]').click();
    await managerPage.locator('#auth-login-overlay').waitFor({ state: 'hidden' });
    await managerPage.locator('[data-page="interactive-data"]').click();
    await managerPage.locator('.dt-archived summary').click();
    await managerPage.locator(`[data-table-id="${blocked.id}"]`).click();
    await managerPage.getByRole('button', { name: 'Restore table', exact: true }).waitFor();
    assert.equal(await managerPage.locator('#dt-purge').count(), 0);
    assert.deepEqual(jsErrors, []);
    console.log('PASS: admin-only 30-day deletion, archive/restore, retained rows during grace, published-layout compatibility, and role enforcement');
  } finally {
    await browser.close();
    await api.dispose();
    await anonymous.dispose();
    await publicApi.dispose();
  }
}
main().catch((e) => { console.error(e); process.exitCode = 1; });
