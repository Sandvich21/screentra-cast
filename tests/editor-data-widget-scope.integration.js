// Data tab scopes to the selected widget: only that widget's data properties,
// layout settings when nothing is selected or Layout data settings is opened,
// and saving from the widget panel keeps other mappings and layout settings.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const http = require('http');
const { spawn } = require('child_process');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');
const html = read('static/index.html');
const dataSrc = read('static/js/editor-data.js');
const editorSrc = read('static/js/editor.js');

assert.match(html, /editor-data\.js\?v=20261222-widget-data-scope/);
assert.match(html, /editor\.js\?v=20261222-widget-data-scope/);
assert.match(html, /editor\.css\?v=20261222-widget-data-scope/);
assert.match(dataSrc, /Layout data settings/);
assert.match(dataSrc, /This widget has no data properties/);
assert.match(dataSrc, /Choose a data table in Layout data settings to map this widget's field/);
assert.match(dataSrc, /ixPaintWidgetDestMenu/);
assert.match(dataSrc, /paneMode !== 'layout'/);
assert.match(editorSrc, /_ixDataPaneOpen/);
assert.match(editorSrc, /paneMode === 'layout'/);

const pagePath = path.join(root, 'static/_data-widget-scope-ui-test.html');
const page = `<!doctype html><html><head>
<link rel="stylesheet" href="/css/editor.css">
</head><body>
<div id="props"></div>
<pre id="result">pending</pre>
<script src="/js/inspector-schema.js"></script>
<script src="/js/editor.js"></script>
<script src="/js/editor-data.js"></script>
<script>
window.confirm = () => true;
window.fetch = async function (url, init) {
  const method = (init && init.method) || 'GET';
  const json = (data) => Promise.resolve({ ok: true, text: async () => JSON.stringify(data), json: async () => data });
  window.__fetches = window.__fetches || [];
  window.__fetches.push({ url: String(url), method, body: init && init.body });
  if (String(url).includes('/data-binding') && method === 'GET') {
    return json({ binding: window.__binding, destinations: ['data'], data: { table: { id: 'dir', name: 'LaptopNumber Directory', schema_version: 1 }, fields: window.__fields } });
  }
  if (String(url).includes('/data-binding') && method === 'PUT') {
    window.__savedBinding = JSON.parse(init.body);
    return json({ binding: window.__savedBinding, destinations: ['data'] });
  }
  if (String(url) === '/api/data/tables' || String(url).startsWith('/api/data/tables?')) {
    return json({ tables: [{ id: 'dir', name: 'LaptopNumber Directory' }] });
  }
  if (String(url).includes('/api/data/tables/dir')) {
    return json({ table: { id: 'dir', name: 'LaptopNumber Directory' }, fields: window.__fields });
  }
  if (String(url).includes('/api/google-directory')) return json({ configured: false });
  if (String(url).includes('/deliveries')) return json({ summary: {}, items: [] });
  return json({});
};

const drop = { id: 'drop', type: 'dropdown', widget_type: 'dropdown', props: { label: 'Laptop', options_from: 'typed', options: ['1', '2'], data_field_id: 'f-num' } };
const name = { id: 'name', type: 'textbox', widget_type: 'textbox', props: { label: 'Name', data_field_id: 'f-name' } };
const clock = { id: 'clock', type: 'clock', widget_type: 'clock', props: {} };
const look = { id: 'look', type: 'checkin-lookup', widget_type: 'checkin-lookup', props: { label: 'Who has it', open_table_id: 'dir' } };
const btn = { id: 'btn', type: 'button', widget_type: 'button', props: { label: 'Submit', action: 'submit_page' } };
const layout = { id: 'L1', name: 'Checkout', interactive: true, widgets: [drop, name, clock, look, btn] };
window.__fields = [
  { id: 'f-num', key: 'laptop_number', label: 'Laptop Number', type: 'text' },
  { id: 'f-name', key: 'checked_out_name', label: 'Checked-OUT Name', type: 'text' },
  { id: 'f-out', key: 'checked_out', label: 'Checked Out', type: 'bool' }
];
window.__binding = {
  table_id: 'dir',
  thank_you_message: 'Thanks for checking out',
  thank_you_seconds: 4,
  idle_seconds: 30,
  consent_text: 'Keep for 30 days',
  row_update: { mode: 'update', match_key: 'laptop_number', match_widget_id: 'drop', on_occupied: 'refuse', guard_key: 'checked_out_name', clear_keys: [], stamp_key: '', set_values: { checked_out: true } }
};

Editor.layouts = [layout];
Editor.currentLayout = layout;
Editor.currentLayoutId = 'L1';
Editor.el = { props: document.getElementById('props'), publishStatus: document.createElement('div'), canvas: document.createElement('div') };
Editor.saveCurrent = function () {
  window.__savedLayout = JSON.parse(JSON.stringify(this.currentLayout));
  return Promise.resolve();
};
Editor.renderCanvas = function () {};
Editor._syncSelectionClasses = function () {};
Editor._syncKeyboardPreviewForSelection = function () {};

function wait(ms) { return new Promise((r) => setTimeout(r, ms)); }
function root() { return document.getElementById('ix-dest-root'); }
function text() { return (root() && root().textContent) || ''; }
function selectWidget(widget) {
  Editor.selectedWidget = widget;
  Editor.selectedWidgetId = widget ? widget.id : null;
  Editor.selectedWidgetIds = widget ? [widget.id] : [];
}
function makeDraft() {
  return {
    layoutId: 'L1', destinations: ['data'], multi: false, table_id: 'dir',
    thank_you_message: 'Thanks for checking out', thank_you_seconds: 4, idle_seconds: 30, consent_text: 'Keep for 30 days', dirty: false,
    esign: { template_id: '', mode: 'entry', identity: 'pin', signature_required: true, period: 'week', period_anchor: 'start' },
    google: { spreadsheet: '', sheet: 'Sheet1', include_meta: true, columns: [] },
    row_update: { mode: 'update', match_key: 'laptop_number', match_widget_id: 'drop', on_occupied: 'refuse', guard_key: 'checked_out_name', clear_keys: [], log_table_id: '', stamp_key: '', set_values: { checked_out: true } },
    _fields: { tableId: 'dir', table: { id: 'dir', name: 'LaptopNumber Directory' }, fields: window.__fields }
  };
}
function paintInfo() {
  return { destinations: ['data'], binding: window.__binding, data: { table: { id: 'dir', name: 'LaptopNumber Directory', schema_version: 1 }, fields: window.__fields } };
}
function paint() {
  Editor.currentLayout = layout;
  Editor.el.props = document.getElementById('props');
  Editor.renderProps();
  Editor._ixDraft = Editor._ixDraft || makeDraft();
  Editor._ixDraft._fields = { tableId: 'dir', table: { id: 'dir', name: 'LaptopNumber Directory' }, fields: window.__fields };
  if (root()) Editor.ixPaintDestMenu(root(), layout, paintInfo(), [{ id: 'dir', name: 'LaptopNumber Directory' }], [], Editor._ixDraft);
}

(async () => {
  const out = {};
  await wait(40);
  Editor.paneMode = 'data';
  Editor._ixDraft = makeDraft();
  selectWidget(drop);
  paint();
  await wait(40);
  const widgetText = text();
  out.widgetHeader = /Laptop/.test(widgetText) && /Drop-down|dropdown/i.test(widgetText);
  out.widgetOnlyDrop = /Save to field/.test(widgetText) && !!root().querySelector('.ix-map-field[data-widget="drop"]');
  out.noOtherMapping = !root().querySelector('.ix-map-field[data-widget="name"]') && !root().querySelector('[data-map-row="name"]');
  out.noLayoutClutter = !/Send data to/.test(widgetText) && !/Laptop sign-out/.test(widgetText) && !/Also set these columns on submit/.test(widgetText) && !/When submitted,/.test(widgetText) && !/Thank-you message/.test(widgetText) && !/More options/.test(widgetText);
  out.hasLayoutLink = !!root().querySelector('[data-layout-data]');
  out.hasSave = !!root().querySelector('#ix-save-widget-data');
  out.dropdownSource = /Options from/.test(widgetText);

  const field = root().querySelector('.ix-map-field[data-widget="drop"]');
  field.value = 'f-out';
  field.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  out.dropRemapped = drop.props.data_field_id === 'f-out' || (drop.props.dest_fields && drop.props.dest_fields.data === 'f-out');
  out.nameKept = name.props.data_field_id === 'f-name';

  root().querySelector('#ix-save-widget-data').click();
  await wait(80);
  const saved = window.__savedLayout || {};
  const savedDrop = (saved.widgets || []).find((w) => w.id === 'drop');
  const savedName = (saved.widgets || []).find((w) => w.id === 'name');
  out.saveKeepsOtherMap = !!(savedName && savedName.props && savedName.props.data_field_id === 'f-name');
  out.saveKeepsDropMap = !!(savedDrop && (savedDrop.props.data_field_id === 'f-out' || (savedDrop.props.dest_fields && savedDrop.props.dest_fields.data === 'f-out')));
  out.saveKeepsLayoutDraft = Editor._ixDraft && Editor._ixDraft.table_id === 'dir' && Editor._ixDraft.thank_you_message === 'Thanks for checking out' && Editor._ixDraft.row_update.set_values.checked_out === true && Editor._ixDraft.consent_text === 'Keep for 30 days';

  selectWidget(name);
  Editor.paneMode = 'data';
  paint();
  await wait(40);
  const nameText = text();
  out.switchedToName = /Name/.test(nameText) && !!root().querySelector('.ix-map-field[data-widget="name"]');
  out.nameHidesDrop = !root().querySelector('.ix-map-field[data-widget="drop"]') && !/Options from/.test(nameText);
  out.nameNoLayout = !/Send data to/.test(nameText) && !/Also set these columns on submit/.test(nameText);

  selectWidget(clock);
  paint();
  await wait(40);
  out.clockEmpty = /This widget has no data properties/.test(text());
  out.clockNoMapping = !root().querySelector('.ix-map-field');
  out.clockLayoutLink = !!root().querySelector('[data-layout-data]');
  out.clockNoSaveLayout = !/Send data to/.test(text());

  selectWidget(look);
  paint();
  await wait(40);
  out.lookupOnly = !!(root().querySelector('#checkin-open') || root().querySelector('#checkin-scan'));
  out.lookupNoOther = !root().querySelector('.ix-map-field') && !/Send data to/.test(text());

  selectWidget(btn);
  paint();
  await wait(40);
  out.buttonOnly = !!root().querySelector('#ix-widget-action') && /On submit/.test(text());
  out.buttonNoLayoutForm = !/Laptop sign-out/.test(text()) && !root().querySelector('.ix-map-field');

  selectWidget(null);
  Editor.paneMode = 'data';
  paint();
  await wait(40);
  const layoutText = text();
  out.deselectShowsLayout = /Send data to/.test(layoutText) && /Also set these columns on submit/.test(layoutText) && /Widget mapping/.test(layoutText);
  out.deselectShowsBothMaps = !!root().querySelector('.ix-map-field[data-widget="drop"]') && !!root().querySelector('.ix-map-field[data-widget="name"]');
  out.deselectKeepsThankYou = /Thank-you message/.test(layoutText);

  selectWidget(drop);
  Editor.paneMode = 'data';
  paint();
  await wait(20);
  root().querySelector('[data-layout-data]').click();
  await wait(40);
  out.layoutLinkSetsMode = Editor.paneMode === 'layout';
  out.layoutLinkShowsFull = /Send data to/.test(text()) && /Also set these columns on submit/.test(text()) && !!root().querySelector('.ix-map-field[data-widget="name"]');

  Editor._ixDraft.table_id = null;
  Editor._ixDraft._fields = { tableId: null, fields: [] };
  Editor.paneMode = 'data';
  selectWidget(drop);
  paint();
  await wait(20);
  out.noTablePrompt = /Choose a data table in Layout data settings to map this widget's field/.test(text());
  out.noTableStillSource = /Options from/.test(text());

  document.getElementById('result').textContent = JSON.stringify(out);
})().catch((error) => {
  document.getElementById('result').textContent = JSON.stringify({ error: String(error && error.stack || error) });
});
</script></body></html>`;
fs.writeFileSync(pagePath, page);

function serve() {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const url = new URL(req.url, 'http://127.0.0.1');
      const file = url.pathname === '/_data-widget-scope-ui-test.html' ? pagePath : path.join(root, 'static', decodeURIComponent(url.pathname.replace(/^\//, '')));
      fs.readFile(file, (error, data) => {
        if (error) { res.writeHead(404); res.end(); return; }
        const type = file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : 'text/html';
        res.writeHead(200, { 'Content-Type': type });
        res.end(data);
      });
    });
    server.listen(0, '127.0.0.1', () => resolve(server));
  });
}

function chromeResult(url) {
  return new Promise((resolve, reject) => {
    const chrome = spawn('google-chrome', ['--headless=new', '--disable-gpu', '--no-sandbox', '--remote-debugging-port=0', '--user-data-dir=/tmp/data-widget-scope-ui-' + process.pid, url], { stdio: ['ignore', 'ignore', 'pipe'] });
    let stderr = '';
    const timer = setTimeout(() => { chrome.kill('SIGKILL'); reject(new Error('timed out\n' + stderr.slice(-400))); }, 40000);
    chrome.stderr.on('data', async (chunk) => {
      stderr += chunk;
      const found = stderr.match(/DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)/);
      if (!found || chrome.connected) return;
      chrome.connected = true;
      try {
        await new Promise((r) => setTimeout(r, 400));
        const list = await (await fetch('http://127.0.0.1:' + found[1] + '/json/list')).json();
        const pageInfo = list.find((entry) => entry.type === 'page' && entry.url && entry.url.includes('widget-scope')) || list.find((entry) => entry.type === 'page' && entry.webSocketDebuggerUrl);
        const ws = new WebSocket(pageInfo.webSocketDebuggerUrl);
        await new Promise((ok, bad) => { ws.addEventListener('open', ok); ws.addEventListener('error', bad); });
        const value = await new Promise((ok, bad) => {
          const fail = setTimeout(() => bad(new Error('page did not finish')), 20000);
          ws.addEventListener('message', (event) => {
            const message = JSON.parse(event.data);
            if (message.id !== 1) return;
            clearTimeout(fail);
            const value = message.result && message.result.result && message.result.result.value;
            ok(typeof value === 'string' ? value : (message.result || message));
          });
          ws.send(JSON.stringify({ id: 1, method: 'Runtime.evaluate', params: { awaitPromise: true, returnByValue: true, expression: "new Promise((resolve) => { const read = () => { const text = document.getElementById('result').textContent; if (text && text !== 'pending') resolve(text); else requestAnimationFrame(read); }; read(); })" } }));
        });
        ws.close();
        clearTimeout(timer);
        chrome.kill('SIGKILL');
        resolve(value);
      } catch (error) {
        clearTimeout(timer);
        chrome.kill('SIGKILL');
        reject(error);
      }
    });
  });
}

(async () => {
  const server = await serve();
  const url = 'http://127.0.0.1:' + server.address().port + '/_data-widget-scope-ui-test.html';
  try {
    const raw = await chromeResult(url);
    if (typeof raw !== 'string') throw new Error('chrome returned ' + JSON.stringify(raw).slice(0, 800));
    const out = JSON.parse(raw);
    assert.ifError(out.error);
    [
      'widgetHeader', 'widgetOnlyDrop', 'noOtherMapping', 'noLayoutClutter', 'hasLayoutLink', 'hasSave', 'dropdownSource',
      'dropRemapped', 'nameKept', 'saveKeepsOtherMap', 'saveKeepsDropMap', 'saveKeepsLayoutDraft',
      'switchedToName', 'nameHidesDrop', 'nameNoLayout',
      'clockEmpty', 'clockNoMapping', 'clockLayoutLink', 'clockNoSaveLayout',
      'lookupOnly', 'lookupNoOther', 'buttonOnly', 'buttonNoLayoutForm',
      'deselectShowsLayout', 'deselectShowsBothMaps', 'deselectKeepsThankYou',
      'layoutLinkSetsMode', 'layoutLinkShowsFull',
      'noTablePrompt', 'noTableStillSource',
    ].forEach((key) => assert.strictEqual(out[key], true, key + ' failed: ' + JSON.stringify(out)));
    console.log('editor-data-widget-scope.integration.js: ok');
  } finally {
    server.close();
    fs.rmSync(pagePath, { force: true });
  }
})().catch((error) => {
  fs.rmSync(pagePath, { force: true });
  console.error(error);
  process.exit(1);
});
