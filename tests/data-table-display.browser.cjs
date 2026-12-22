// Run with Playwright against a disposable loopback Screentra server and DB.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { chromium, request } = require('playwright');

async function main() {
  const baseURL = process.env.SCREENTRA_FIXTURE_URL;
  const cachedURL = process.env.SCREENTRA_CACHED_FIXTURE_URL;
  for (const url of [baseURL, cachedURL]) assert.match(url || '', /^http:\/\/127\.0\.0\.1:\d+$/);
  const password = fs.readFileSync(process.env.SCREENTRA_FIXTURE_PASSWORD_FILE, 'utf8').trim();
  const anon = await request.newContext({ baseURL });
  async function json(resp) {
    assert.ok(resp.ok(), `${resp.url()} returned ${resp.status()}: ${await resp.text()}`);
    return resp.json();
  }
  const { token } = await json(await anon.post('/api/setup', { data: { username: 'fixture-admin', display_name: 'Test admin', password } }));
  const api = await request.newContext({ baseURL, extraHTTPHeaders: { Authorization: `Bearer ${token}` } });
  const browser = await chromium.launch();
  const ctx = await browser.newContext({ baseURL, viewport: { width: 1400, height: 900 }, reducedMotion: 'reduce' });
  const errors = [];
  async function page(context = ctx) {
    const p = await context.newPage();
    p.setDefaultTimeout(12000);
    p.on('pageerror', e => errors.push(e.message));
    return p;
  }
  const id = 'data-display-fixture';
  const layoutUrl = `/api/layouts/${id}`;
  const selector = '[data-ripley-widget-type="data-table-display"]';
  async function open(editor) {
    await editor.goto('/');
    await editor.locator('#auth-login-username').fill('fixture-admin');
    await editor.locator('#auth-login-password').fill(password);
    await editor.locator('#auth-login-form button[type="submit"]').click();
    await editor.locator('#auth-login-overlay').waitFor({ state: 'hidden' });
    await editor.locator('#layout-browser-button').click();
    await editor.locator(`[data-layout-open="${id}"]`).click();
  }
  async function saved(condition) {
    for (let i = 0; i < 60; i++) {
      const layout = await json(await api.get(layoutUrl + '/edit'));
      if (condition(layout.widgets[0]?.props)) return layout;
      await new Promise(r => setTimeout(r, 100));
    }
    assert.fail('Widget configuration was not persisted');
  }
  async function verifyTable(p, expected, editable = false) {
    const table = p.locator(selector).locator('table');
    try { await table.locator('tbody tr').first().waitFor(); }
    catch (e) { throw new Error(`${new URL(p.url()).pathname} did not render table: ${await p.locator(selector).allTextContents()}; page errors: ${errors.join('; ')}`, { cause: e }); }
    assert.deepEqual(await table.locator('thead th').allTextContents(), ['Asset', 'Room']);
    const actual = await table.locator('tbody tr').evaluateAll(rows => rows.flatMap(tr => Array.from(tr.cells).slice(0, 2).map(cell => {
      const control = cell.querySelector('input,textarea,select');
      return control ? (control.type === 'checkbox' ? String(control.checked) : control.value) : cell.textContent;
    })));
    assert.deepEqual(actual, expected);
    assert.equal(await table.locator('tbody button').count(), 0);
    assert.equal(await table.locator('input,textarea,select').count(), 0, 'cells stay text until an editable cell is tapped');
    assert.equal(await table.evaluate((el) => getComputedStyle(el).borderCollapse), 'collapse');
    assert.equal(await table.locator('thead th').first().evaluate((el) => getComputedStyle(el).position), 'sticky');
    assert.equal(await table.locator('img').count(), 0);
    if (editable) {
      assert.equal(await table.locator('td.sc-sheet-cell-editable').count(), await table.locator('tbody tr').count() * 2);
    } else {
      assert.equal(await table.locator('td.sc-sheet-cell-editable').count(), 0);
    }
  }
  try {
    const field = (key, label, extra = {}) => ({ key, label, type: 'text', ...extra });
    const { table, fields } = await json(await api.post('/api/data/tables', { data: {
      name: 'Fixture inventory', kind: 'directory', key_field: 'asset', fields: [
        field('asset', 'Asset', { required: true, unique: true }), field('room', 'Room'), field('status', 'Status'),
        field('private_note', 'Private note', { pii: true }), field('hidden_note', 'Hidden note'),
      ],
    } }));
    const tableUrl = `/api/data/tables/${table.id}`;
    const add = async (asset, room, status) => (await json(await api.post(tableUrl + '/records', { data: {
      values: { asset, room, status, private_note: 'Not for display', hidden_note: 'Hidden content' },
    } }))).record;
    const htmlLike = '<img src="/fixture-placeholder.png">';
    const firstRow = await add('Projector A', htmlLike, 'Ready');
    await add('Projector B', 'Lab 2', 'Not ready');
    const deleted = await add('Deleted projector', 'Lab 3', 'Ready');
    await json(await api.delete(tableUrl + '/records', { data: { ids: [deleted.id] } }));
    await json(await api.post(`${tableUrl}/fields/${fields.find(f => f.key === 'hidden_note').id}/hide`, { data: {} }));
    await json(await api.post('/api/layouts', { data: { id, name: 'Data display fixture', interactive: true, page_type: 'interactive', widgets: [] } }));

    const editor = await page();
    await open(editor);
    await editor.locator('#interactive-widget-mode').selectOption('interactive');
    assert.equal(await editor.locator('.interactive-palette-item[data-type="data-table"]').count(), 1);
    await editor.locator('.interactive-palette-item[data-type="data-table"]').click();
    const initial = await saved(p => Array.isArray(p?.display_columns));
    assert.equal(initial.widgets[0].props.editable, true);
    const wid = initial.widgets[0].id;
    const select = value => editor.locator('#display-' + value + ' >> visible=true');
    const openWidget = () => editor.locator(`[data-id="${wid}"]`).click();
    if (!(await select('table').isVisible())) await openWidget();
    await select('table').selectOption(table.id);
    const columns = editor.locator('[data-display-column] >> visible=true');
    await columns.first().waitFor();
    assert.deepEqual(await columns.evaluateAll(nodes => nodes.map(el => el.value)), ['asset', 'room', 'status']);
    await editor.locator('[data-display-column][value="asset"] >> visible=true').check();
    await editor.locator('[data-display-column][value="room"] >> visible=true').check();
    await editor.locator('[data-display-column-down="asset"] >> visible=true').click();
    await saved(p => p?.display_columns.join(',') === 'room,asset');
    await editor.locator('[data-display-column-up="asset"] >> visible=true').click();
    await saved(p => p?.display_columns.join(',') === 'asset,room');
    assert.equal(await editor.locator('#display-theme').count(), 0);
    assert.equal(await editor.getByText('Grid style', { exact: true }).count(), 0);
    await editor.locator('[data-inspector-tab="widget"]').click();
    const appearance = editor.locator('[data-section="appearance"]');
    await appearance.waitFor();
    if (!(await appearance.evaluate((el) => el.open))) await appearance.locator('summary').click();
    const textSection = editor.locator('[data-section="text"]');
    await textSection.waitFor();
    if (!(await textSection.evaluate((el) => el.open))) await textSection.locator('summary').click();
    await editor.locator('[data-prop="background"] >> visible=true').fill('#fff7ed');
    await editor.locator('[data-prop="header_background"] >> visible=true').fill('#fdba74');
    await editor.locator('[data-prop="header_color"] >> visible=true').fill('#7c2d12');
    await editor.locator('[data-prop="zebra_color"] >> visible=true').fill('#ffedd5');
    await editor.locator('[data-prop="border_color"] >> visible=true').fill('#fb923c');
    await editor.locator('[data-prop="color"] >> visible=true').fill('#9a3412');
    await editor.locator('[data-prop="opacity"] >> visible=true').fill('90');
    await editor.locator('[data-prop="font_size"] >> visible=true').fill('18');
    await editor.locator('[data-prop="font_size"] >> visible=true').press('Tab');
    const fontSelect = editor.locator('select[data-prop="font_family"] >> visible=true');
    await fontSelect.waitFor();
    await editor.waitForFunction(() => {
      const select = document.querySelector('select[data-prop="font_family"]');
      return select && select.options.length > 1;
    });
    const chosenFont = await fontSelect.evaluate((select) => {
      const georgia = Array.from(select.options).find((option) => /georgia/i.test(option.value) || /georgia/i.test(option.textContent));
      const named = Array.from(select.options).find((option) => option.value && option.value !== 'sans-serif' && !/custom/i.test(option.value) && !/custom/i.test(option.textContent));
      return (georgia || named || select.options[0]).value;
    });
    await fontSelect.selectOption(chosenFont);
    await saved(p => String(p?.background || '').toLowerCase() === '#fff7ed' && String(p.header_background || '').toLowerCase() === '#fdba74' && Number(p.opacity) === 90 && Number(p.font_size) === 18 && !!p.font_family);
    const previewSheet = editor.locator('.sc-sheet-preview');
    await previewSheet.waitFor();
    assert.equal(await previewSheet.evaluate((el) => getComputedStyle(el).getPropertyValue('--sc-sheet-bg').trim()), '#fff7ed');
    assert.equal(await previewSheet.evaluate((el) => getComputedStyle(el).backgroundColor), 'rgb(255, 247, 237)');
    const shotDir = process.env.SCREENTRA_SCREENSHOT_DIR;
    if (shotDir) {
      fs.mkdirSync(shotDir, { recursive: true });
      await appearance.scrollIntoViewIfNeeded();
      await editor.locator('[data-prop="background"]').scrollIntoViewIfNeeded();
      await editor.screenshot({ path: require('node:path').join(shotDir, 'data_table_editor_style_controls_final.png'), fullPage: false });
      await editor.locator('select[data-prop="font_family"]').scrollIntoViewIfNeeded();
      await editor.screenshot({ path: require('node:path').join(shotDir, 'data_table_editor_font_controls.png'), fullPage: false });
      await previewSheet.screenshot({ path: require('node:path').join(shotDir, 'data_table_canvas_custom_grid_final.png') });
    }
    await select('filter-key').selectOption('status');
    await saved(p => p?.display_columns.join(',') === 'asset,room' && p.display_filter_key === 'status');
    assert.equal(await select('filter-op').locator('option[value="none"]').textContent(), 'No filter');
    await select('filter-op').selectOption('none');
    const clearedFilter = await saved(p => p?.display_filter_key === '' && p.display_filter_value === '');
    assert.equal(await select('filter-op').inputValue(), 'none');
    assert.equal(clearedFilter.widgets[0].props.display_filter_key, '');
    await select('filter-op').selectOption('equals');
    await select('filter-key').selectOption('status');
    await saved(p => p?.display_filter_key === 'status' && p.display_filter_value === '');
    const publish = () => api.post(layoutUrl + '/publish', { data: {} });
    const rejected = await publish();
    assert.equal(rejected.status(), 400);
    assert.match((await rejected.json()).error, /filter/);
    await select('filter-value').fill('READY');
    await select('filter-value').press('Tab');
    const layout = await saved(p => p?.display_filter_value === 'READY');
    await open(editor);
    await openWidget();
    await editor.locator('[data-display-column]:checked >> visible=true').first().waitFor();
    assert.deepEqual(await editor.locator('[data-display-column]:checked >> visible=true').evaluateAll(nodes => nodes.map(el => el.value)), ['asset', 'room']);
    assert.equal(await select('filter-key').inputValue(), 'status');
    assert.equal(await select('filter-value').inputValue(), 'READY');
    await json(await publish());

    const query = new URLSearchParams({ layout_id: id, widget: wid });
    const previewPath = '/api/data/display/preview?' + query;
    assert.equal((await anon.get(previewPath)).status(), 401);
    const previewData = await json(await api.get(previewPath));
    assert.deepEqual(previewData.columns, ['Asset', 'Room']);
    assert.deepEqual(previewData.rows, [['Projector A', htmlLike]]);
    const preview = await page();
    // The loopback fixture is HTTP; use the setup token instead of the Secure session cookie.
    await preview.route((url) => url.origin === baseURL && url.pathname.startsWith('/api/'), (route) =>
      route.continue({ headers: { ...route.request().headers(), authorization: `Bearer ${token}` } }));
    await preview.goto('/preview.html?layout=' + id);
    await verifyTable(preview, ['Projector A', htmlLike], false);
    assert.equal(await preview.locator(selector).locator('input,textarea,select,button').count(), 0);
    assert.equal(await preview.locator(selector + ' .sc-sheet').evaluate((el) => getComputedStyle(el).getPropertyValue('--sc-sheet-bg').trim()), '#fff7ed');
    if (shotDir) await preview.locator(selector).screenshot({ path: require('node:path').join(shotDir, 'data_table_preview_custom_grid_final.png') });

    const primary = await json(await api.post('/api/clients/virtual', { data: { name: 'Inventory display' } }));
    const unassigned = await json(await api.post('/api/clients/virtual', { data: { name: 'Unassigned fixture display' } }));
    await json(await api.put(`/api/clients/${primary.id}/virtual`, { data: { layout_id: id } }));
    async function capability(client) { return (await json(await api.get(`/api/clients/${client}/player-capability/0`))).capability; }
    const cap = await capability(primary.id);
    const otherCap = await capability(unassigned.id);
    function playerPath(client, index = 0, layoutId = id) {
      return '/api/data/display/player?' + new URLSearchParams({ layout_id: layoutId, widget: wid, client_id: client, display_index: index });
    }
    const auth = cap => ({ headers: { 'X-SCREENTRA-PLAYER-CAPABILITY': cap } });
    assert.equal((await anon.get(playerPath(primary.id))).status(), 401);
    assert.equal((await anon.get(playerPath(primary.id, 1), auth(cap))).status(), 401);
    assert.equal((await anon.get(playerPath(primary.id), auth(otherCap))).status(), 401);
    assert.equal((await anon.get(playerPath(unassigned.id), auth(otherCap))).status(), 403);
    assert.equal((await anon.get(playerPath(primary.id, 0, 'other-layout'), auth(cap))).status(), 403);
    const body = await json(await anon.get(playerPath(primary.id) + '&display_columns=private_note', auth(cap)));
    assert.deepEqual(body.columns, ['Asset', 'Room']);
    assert.deepEqual(body.rows, [['Projector A', htmlLike]]);
    assert.deepEqual(body.edit_fields.map(field => field.key), ['asset', 'room']);
    assert.deepEqual(body.editable_columns, ['asset', 'room']);
    assert.equal(body.raw_rows[0][1], htmlLike);
    assert.equal(body.record_ids[0], firstRow.id);
    assert.equal(typeof body.row_versions[0], 'string');
    assert.equal(body.edit_fields.some(field => field.key.includes('private')), false);
    const shell = (await json(await anon.get(layoutUrl + '/player', auth(cap)))).widgets.find(w => w.id === wid);
    assert.ok(shell);
    assert.equal(shell.props.display_filter_value, undefined);
    const playerCtx = await browser.newContext({ baseURL, viewport: { width: 1400, height: 900 } });
    const live = await page(playerCtx);
    await live.clock.install();
    await live.goto(primary.url + '&player_capability=' + encodeURIComponent(cap));
    await verifyTable(live, ['Projector A', htmlLike], true);
    assert.equal(await live.locator(selector + ' .sc-sheet').evaluate((el) => getComputedStyle(el).getPropertyValue('--sc-sheet-bg').trim()), '#fff7ed');
    assert.equal(await live.locator(selector + ' .sc-sheet').evaluate((el) => getComputedStyle(el).opacity), '0.9');
    const editableRow = live.locator(selector + ' tbody tr').first();
    await editableRow.locator('td').nth(1).click();
    const roomEditor = editableRow.locator('[data-table-edit-key="room"]');
    await roomEditor.waitFor();
    assert.equal(await roomEditor.getAttribute('data-interactive-value'), 'value');
    const editorFont = await roomEditor.evaluate((el) => getComputedStyle(el).fontFamily);
    const cellFont = await editableRow.locator('td').nth(1).evaluate((el) => getComputedStyle(el).fontFamily);
    assert.equal(editorFont, cellFont);
    if (shotDir) await live.locator(selector).screenshot({ path: require('node:path').join(shotDir, 'data_table_player_custom_grid_final.png') });
    await roomEditor.fill('Lab 9');
    await roomEditor.press('Enter');
    await live.locator(selector + ' tbody tr').first().locator('td').nth(1).filter({ hasText: 'Lab 9' }).waitFor();
    await live.locator(selector + ' [data-table-edit-key="room"]').waitFor({ state: 'detached' });
    const afterPlayerSave = await json(await anon.get(playerPath(primary.id), auth(cap)));
    assert.deepEqual(afterPlayerSave.rows, [['Projector A', 'Lab 9']]);
    await verifyTable(live, ['Projector A', 'Lab 9'], true);
    await editableRow.locator('td').nth(1).click();
    await editableRow.locator('[data-table-edit-key="room"]').fill('Lab cancelled');
    await editableRow.locator('[data-table-edit-key="room"]').press('Escape');
    await verifyTable(live, ['Projector A', 'Lab 9'], true);
    await json(await api.patch(`${tableUrl}/records/${firstRow.id}`, { data: { values: { ...firstRow.values, room: 'Lab 1' } } }));
    await live.clock.fastForward(31000);
    await live.locator(selector + ' tbody td').filter({ hasText: 'Lab 1' }).waitFor();
    await verifyTable(live, ['Projector A', 'Lab 1'], true);

    await select('filter-op').selectOption('contains');
    await saved(p => p?.display_filter_op === 'contains');
    assert.equal((await json(await api.get(previewPath))).rows.length, 2);
    assert.equal((await json(await anon.get(playerPath(primary.id), auth(cap)))).rows.length, 1, 'Unpublished edit must not change the player');
    await json(await publish());
    assert.equal((await json(await anon.get(playerPath(primary.id), auth(cap)))).rows.length, 2);
    await select('filter-value').fill('%');
    await select('filter-value').press('Tab');
    await saved(p => p?.display_filter_value === '%');
    assert.deepEqual((await json(await api.get(previewPath))).rows, [], 'Contains uses literal text, not wildcard matching');
    await preview.reload();
    await preview.getByText('No matching rows', { exact: true }).waitFor();

    await select('filter-key').selectOption('');
    const unfilteredLayout = await saved(p => p?.display_filter_key === '' && p.display_filter_value === '');
    assert.equal(await select('filter-value').isDisabled(), true);
    const unfilteredPublish = await publish();
    assert.equal(unfilteredPublish.status(), 200, await unfilteredPublish.text());
    const unfilteredPreview = await json(await api.get(previewPath));
    assert.deepEqual(unfilteredPreview.rows, [['Projector A', 'Lab 1'], ['Projector B', 'Lab 2']]);
    assert.deepEqual((await json(await anon.get(playerPath(primary.id), auth(cap)))).rows, [['Projector A', 'Lab 1'], ['Projector B', 'Lab 2']]);
    await live.goto(primary.url + '&player_capability=' + encodeURIComponent(cap));
    await verifyTable(live, ['Projector A', 'Lab 1', 'Projector B', 'Lab 2'], true);

    const offline = await page();
    await offline.goto('/preview.html?preview=1');
    await offline.waitForFunction(() => !!window.RipleyPreviewRenderer?.buildWidgetHTML);
    const offlineHtml = await offline.evaluate(widget => window.RipleyPreviewRenderer.buildWidgetHTML(widget), shell);
    await offline.setContent('<div id="cached-render">' + offlineHtml + '</div>');
    await offline.getByText('Table data requires a server connection', { exact: true }).waitFor();
    assert.equal(await offline.locator('#cached-render table').count(), 0);
    assert.deepEqual(errors, []);
    const locked = await json(await api.get(layoutUrl + '/edit'));
    locked.widgets[0].props.display_editable_columns = ['room'];
    locked.widgets[0].props.display_theme = 'dark';
    await json(await api.put(layoutUrl, { data: locked }));
    await json(await publish());
    const lockedBody = await json(await anon.get(playerPath(primary.id), auth(cap)));
    assert.deepEqual(lockedBody.editable_columns, ['room']);
    const lockedEdit = await anon.post('/api/data/display/player/update?' + new URLSearchParams({ layout_id: id, widget: wid, client_id: primary.id, display_index: '0' }), {
      ...auth(cap), data: { record_id: firstRow.id, expected_received_at: lockedBody.row_versions[0], values: { asset: 'Hacked' } },
    });
    assert.equal(lockedEdit.status(), 403);
    await live.goto(primary.url + '&player_capability=' + encodeURIComponent(cap));
    await live.locator(selector + ' table').waitFor();
    assert.equal(await live.locator(selector + ' .sc-sheet-dark').count(), 0);
    assert.equal(await live.locator(selector + ' .sc-sheet').evaluate((el) => getComputedStyle(el).getPropertyValue('--sc-sheet-color').trim()), '#9a3412');
    await live.locator(selector + ' tbody tr').first().locator('td').nth(0).click();
    assert.equal(await live.locator(selector + ' [data-table-edit-key="asset"]').count(), 0);
    await live.locator(selector + ' tbody tr').first().locator('td').nth(1).click();
    await live.locator(selector + ' [data-table-edit-key="room"]').waitFor();

    const displayId = 'data-display-readonly';
    await json(await api.post('/api/layouts', { data: { id: displayId, name: 'Read-only data display', interactive: false, page_type: 'single', widgets: [] } }));
    const readonlyLayout = await json(await api.get(`/api/layouts/${displayId}/edit`));
    readonlyLayout.widgets = [{
      id: 'readonly-sheet', widget_type: 'data-table-display', x: 8, y: 10, w: 70, h: 50, z: 1,
      props: {
        display_table_id: table.id, display_columns: ['asset', 'room'],
        display_filter_key: '', display_filter_op: 'equals', display_filter_value: '',
        background: '#ecfeff', header_background: '#67e8f9', header_color: '#164e63',
        zebra_color: '#cffafe', border_color: '#06b6d4', color: '#155e75',
        opacity: 100, font_size: 16, font_family: 'Georgia, serif',
      },
    }];
    await json(await api.put(`/api/layouts/${displayId}`, { data: readonlyLayout }));
    await json(await api.post(`/api/layouts/${displayId}/publish`, { data: {} }));
    const readonlyPreview = await page();
    await readonlyPreview.route((url) => url.origin === baseURL && url.pathname.startsWith('/api/'), (route) =>
      route.continue({ headers: { ...route.request().headers(), authorization: `Bearer ${token}` } }));
    await readonlyPreview.goto('/preview.html?layout=' + displayId);
    await verifyTable(readonlyPreview, ['Projector A', 'Lab 1', 'Projector B', 'Lab 2'], false);
    assert.equal(await readonlyPreview.locator(selector + ' .sc-sheet').evaluate((el) => getComputedStyle(el).getPropertyValue('--sc-sheet-bg').trim()), '#ecfeff');
    assert.match(await readonlyPreview.locator(selector + ' .sc-sheet').evaluate((el) => getComputedStyle(el).fontFamily), /Georgia/i);
    if (shotDir) await readonlyPreview.locator(selector).screenshot({ path: require('node:path').join(shotDir, 'data_table_display_readonly_custom_grid.png') });

    console.log('PASS: palette, custom sheet styles, optional filter settings, literal matching, read-only projection, deleted/hidden/personal exclusion, authenticated preview, published live player with tap-to-edit, locked columns, periodic refresh, display scope, and offline placeholder');
  } finally {
    await browser.close(); await api.dispose(); await anon.dispose();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
