// Canvas data-link pill and popover: label states, mapping, match-key sync,
// dropdown table choices, and Data-tab handoff without opening Data first.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const http = require('http');
const { spawn } = require('child_process');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');
const editorSrc = read('static/js/editor.js');
const dataSrc = read('static/js/editor-data.js');
const html = read('static/index.html');
const css = read('static/css/editor.css');

assert.match(html, /editor\.css\?v=20261222-data-link-pill/);
assert.match(html, /editor\.js\?v=20261222-data-link-pill/);
assert.match(html, /editor-data\.js\?v=20261222-data-link-pill/);
assert.match(editorSrc, /ixDataLinkLabelHtml/);
assert.match(editorSrc, /ixAfterCanvasRender/);
assert.match(dataSrc, /Connect table/);
assert.match(dataSrc, /Saves to column/);
assert.match(dataSrc, /Match row with this field/);
assert.match(dataSrc, /Pull choices from table/);
assert.match(dataSrc, /Hide choices where a column is already filled/);
assert.match(dataSrc, /More data settings/);
assert.match(dataSrc, /Set up in Data tab/);
assert.match(css, /\.ix-data-pill/);
assert.match(css, /\.ix-data-popover/);

const saves = [];
const Editor = {
  renderLayoutCanvasProperties() {},
  _wirePaneSelector() {},
  renderLayoutWidgetProps() {},
  ixShowRevisions() {},
  saveCurrent() { saves.push('layout'); return Promise.resolve(); },
};
const sandbox = {
  Editor,
  window: {},
  document: { readyState: 'complete', addEventListener() {}, body: { contains() { return false; } }, querySelector() { return null; }, getElementById() { return null; } },
  localStorage: { getItem() { return null; }, setItem() {} },
  fetch(url, init) {
    saves.push({ url, method: (init && init.method) || 'GET' });
    return Promise.resolve({ ok: true, text: async () => JSON.stringify({ binding: { table_id: 'dir', row_update: { mode: 'update', match_key: 'laptop_number', match_widget_id: 'drop' } }, destinations: ['data'] }) });
  },
  console,
};
sandbox.window = sandbox;
sandbox.globalThis = sandbox;
vm.createContext(sandbox);
vm.runInContext(dataSrc, sandbox);
const IX = sandbox.window.EditorData;

assert.strictEqual(IX.isDataLinkWidget({ type: 'dropdown' }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'textbox' }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'checkbox' }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'clock' }), false);
assert.strictEqual(IX.isDataLinkWidget({ type: 'image' }), false);
assert.strictEqual(IX.isDataLinkWidget({ type: 'button' }), false);

const fields = [
  { id: 'f-num', key: 'laptop_number', label: 'Laptop Number' },
  { id: 'f-name', key: 'checked_out_name', label: 'Checked-OUT Name' },
];
const drop = { id: 'drop', type: 'dropdown', props: { label: 'Laptop', data_field_id: 'f-num' } };
const name = { id: 'name', type: 'textbox', props: { label: 'Name' } };
const editor = {
  currentLayout: { id: 'L1', widgets: [drop, name] },
  getWidgetLabel: (t) => (t === 'dropdown' ? 'Drop-down' : t === 'textbox' ? 'Text Box' : t),
  _ixDraft: {
    layoutId: 'L1',
    table_id: 'dir',
    destinations: ['data'],
    row_update: { mode: 'update', match_key: 'laptop_number', match_widget_id: 'drop' },
    _fields: { tableId: 'dir', fields },
  },
};
const linked = IX.pillModel(editor, drop);
assert.strictEqual(linked.state, 'linked');
assert.strictEqual(linked.linkText, 'Laptop Number');
assert.strictEqual(linked.match, true);
assert.match(IX.pillInnerHtml(linked), /Drop-down/);
assert.match(IX.pillInnerHtml(linked), /Laptop Number/);
assert.match(IX.pillInnerHtml(linked), /Match/);

const unlinked = IX.pillModel(editor, name);
assert.strictEqual(unlinked.state, 'unlinked');
assert.strictEqual(unlinked.linkText, 'Unlinked');
assert.strictEqual(unlinked.match, false);

editor._ixDraft.table_id = null;
const noTable = IX.pillModel(editor, drop);
assert.strictEqual(noTable.state, 'no-table');
assert.strictEqual(noTable.linkText, 'Connect table');

const pagePath = path.join(root, 'static/_data-pill-ui-test.html');
const page = `<!doctype html><html><head>
<link rel="stylesheet" href="/css/editor.css">
<link rel="stylesheet" href="/css/interactive-editor.css">
<style>
  #interactive-canvas-viewport { position:relative; width:900px; height:520px; overflow:auto; }
  #interactive-canvas { position:relative; width:860px; height:480px; background:#111; }
</style>
</head><body>
<div id="interactive-canvas-viewport"><div id="interactive-canvas" class="canvas"></div></div>
<div id="props"></div>
<pre id="result">pending</pre>
<script src="/js/inspector-schema.js"></script>
<script src="/js/editor.js"></script>
<script src="/js/editor-data.js"></script>
<script>
const fetches = [];
window.fetch = async function (url, init) {
  const method = (init && init.method) || 'GET';
  fetches.push({ url: String(url), method });
  const json = (data) => Promise.resolve({ ok: true, text: async () => JSON.stringify(data), json: async () => data });
  if (String(url).includes('/data-binding') && method === 'GET') {
    return json({ binding: window.__binding, destinations: ['data'] });
  }
  if (String(url).includes('/data-binding') && method === 'PUT') {
    window.__savedBinding = JSON.parse(init.body);
    return json({ binding: window.__savedBinding, destinations: ['data'] });
  }
  if (String(url) === '/api/data/tables' || String(url).startsWith('/api/data/tables?')) {
    return json({ tables: [{ id: 'dir', name: 'LaptopNumber Directory' }, { id: 'rooms', name: 'Rooms' }] });
  }
  if (String(url).includes('/api/data/tables/dir')) {
    return json({ table: { id: 'dir', name: 'LaptopNumber Directory' }, fields: [
      { id: 'f-num', key: 'laptop_number', label: 'Laptop Number' },
      { id: 'f-name', key: 'checked_out_name', label: 'Checked-OUT Name' }
    ] });
  }
  if (String(url).includes('/api/data/tables/rooms')) {
    return json({ table: { id: 'rooms', name: 'Rooms' }, fields: [{ id: 'f-room', key: 'room', label: 'Room' }] });
  }
  return json({});
};

const drop = { id: 'drop', type: 'dropdown', widget_type: 'dropdown', x: 8, y: 18, w: 28, h: 10, z: 1, props: { label: 'Laptop drop-down', options_from: 'typed' } };
const other = { id: 'other', type: 'dropdown', widget_type: 'dropdown', x: 40, y: 18, w: 28, h: 10, z: 2, props: { label: 'Backup drop-down', options_from: 'table', data_field_id: 'f-name' } };
const name = { id: 'name', type: 'textbox', widget_type: 'textbox', x: 8, y: 36, w: 28, h: 10, z: 3, props: { label: 'Name' } };
const clock = { id: 'clock', type: 'clock', widget_type: 'clock', x: 8, y: 54, w: 20, h: 10, z: 4, props: {} };
const layout = { id: 'L1', name: 'Checkout', interactive: true, widgets: [drop, other, name, clock] };
window.__binding = { table_id: null, row_update: { mode: 'update', match_key: '', match_widget_id: 'other' } };

Editor.layouts = [layout];
Editor.currentLayout = layout;
Editor.currentLayoutId = 'L1';
Editor.selectedWidget = drop;
Editor.selectedWidgetId = 'drop';
Editor.selectedWidgetIds = ['drop'];
Editor.paneMode = 'widget';
Editor._ixDraft = null;
Editor.el = {
  canvas: document.getElementById('interactive-canvas'),
  props: document.getElementById('props'),
  publishStatus: document.createElement('div'),
};
Editor.saveCurrent = function () { window.__layoutSaves = (window.__layoutSaves || 0) + 1; return Promise.resolve(); };
Editor.renderProps = function () { window.__pane = this.paneMode; window.__focus = this.ixFocusWidgetId; };
Editor._syncKeyboardPreviewForSelection = function () {};
Editor.displayBox = function (w) { return w; };

function paint() {
  const canvas = Editor.el.canvas;
  canvas.innerHTML = layout.widgets.map((w) => {
    const sel = Editor.selectedWidgetId === w.id ? ' selected' : '';
    const label = Editor.getWidgetLabel(w.type);
    return '<div class="interactive-widget' + sel + '" data-id="' + w.id + '" data-type="layout" style="left:' + w.x + '%;top:' + w.y + '%;width:' + w.w + '%;height:' + w.h + '%;">' + Editor.ixDataLinkLabelHtml(w, label) + '</div>';
  }).join('');
  Editor.bindLayoutWidgetNodes();
  Editor.ixAfterCanvasRender();
}

function wait(ms) { return new Promise((r) => setTimeout(r, ms)); }
function pill(id) { return document.querySelector('[data-data-pill="' + id + '"]'); }
function pop() { return document.querySelector('.ix-data-popover'); }

(async () => {
  const out = {};
  paint();
  await wait(80);
  out.clockPlain = !!document.querySelector('.interactive-widget[data-id="clock"] .interactive-widget-label-text') && !pill('clock');
  out.dropHasPill = !!pill('drop');
  out.noTable = pill('drop') && /Connect table/.test(pill('drop').textContent);
  out.dataTabNeverOpened = Editor.paneMode === 'widget' && !document.getElementById('ix-dest-root');

  pill('drop').click();
  await wait(120);
  out.popoverOpen = !!pop();
  out.hasTablePicker = !!(pop() && pop().querySelector('#ix-pill-table'));
  out.hasSetupLink = !!(pop() && pop().querySelector('[data-pill-setup]'));
  out.loadedWithoutDataTab = fetches.some((f) => f.url.includes('/data-binding')) && fetches.some((f) => f.url.includes('/api/data/tables'));

  const tableSel = pop().querySelector('#ix-pill-table');
  tableSel.value = 'dir';
  tableSel.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(120);
  out.tableChosen = Editor._ixDraft && Editor._ixDraft.table_id === 'dir';
  out.tableDirty = !!(Editor._ixDraft && Editor._ixDraft.dirty);
  out.noPrematureBindingSave = !fetches.some((f) => f.method === 'PUT' && f.url.includes('/data-binding'));
  out.pillAfterTable = pill('drop') && /Unlinked/.test(pill('drop').textContent);

  const col = pop().querySelector('#ix-pill-column');
  col.value = 'f-num';
  col.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  out.linked = pill('drop') && /Laptop Number/.test(pill('drop').textContent);
  out.mappedId = drop.props.data_field_id === 'f-num' || (drop.props.dest_fields && drop.props.dest_fields.data === 'f-num');

  pop().querySelector('[data-pill-role="match"]').click();
  await wait(40);
  out.matchOnDrop = Editor._ixDraft.row_update.match_widget_id === 'drop';
  out.previousMatchCleared = Editor._ixDraft.row_update.match_widget_id !== 'other';
  out.matchBadge = pill('drop') && /Match/.test(pill('drop').textContent);
  out.otherNoMatch = pill('other') && !/Match/.test(pill('other').textContent);
  out.matchKeyFilled = Editor._ixDraft.row_update.match_key === 'laptop_number';

  const pull = pop().querySelector('[data-pill-from-table]');
  pull.checked = true;
  pull.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(80);
  out.pullOn = drop.props.options_from === 'table';
  out.autoWiredTable = drop.props.options_table_id === 'dir';
  out.autoWiredValue = drop.props.options_value_key === 'laptop_number';
  out.hideToggle = !!(pop() && pop().querySelector('[data-pill-hide-filled]'));
  const hide = pop().querySelector('[data-pill-hide-filled]');
  hide.checked = true;
  hide.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  const filled = pop().querySelector('#ix-pill-filled');
  out.filledPicker = !!filled;
  filled.value = 'checked_out_name';
  filled.dispatchEvent(new Event('change', { bubbles: true }));
  out.hideFilled = drop.props.options_hide_filled === true && drop.props.options_filled_key === 'checked_out_name';

  col.value = '';
  // re-query because popover repainted
  const col2 = pop().querySelector('#ix-pill-column');
  col2.value = '';
  col2.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  out.unlinkedAgain = pill('drop') && /Unlinked/.test(pill('drop').textContent);

  pop().querySelector('[data-pill-save]').click();
  await wait(80);
  out.savedBinding = !!(window.__savedBinding && window.__savedBinding.table_id === 'dir' && window.__savedBinding.row_update.match_widget_id === 'drop');

  pill('drop').click();
  await wait(80);
  if (!pop()) pill('drop').click();
  await wait(80);
  pop().querySelector('[data-pill-more]').click();
  await wait(40);
  out.moreGoesToData = window.__pane === 'data' && window.__focus === 'drop' && !pop();

  document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  out.escapeClosed = !pop();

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
      const file = url.pathname === '/_data-pill-ui-test.html' ? pagePath : path.join(root, 'static', decodeURIComponent(url.pathname.replace(/^\//, '')));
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
    const chrome = spawn('google-chrome', ['--headless=new', '--disable-gpu', '--no-sandbox', '--remote-debugging-port=0', '--user-data-dir=/tmp/data-pill-ui-' + process.pid, url], { stdio: ['ignore', 'ignore', 'pipe'] });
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
        const pageInfo = list.find((entry) => entry.type === 'page' && entry.url && entry.url.includes('data-pill')) || list.find((entry) => entry.type === 'page' && entry.webSocketDebuggerUrl);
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
  const url = 'http://127.0.0.1:' + server.address().port + '/_data-pill-ui-test.html';
  try {
    const raw = await chromeResult(url);
    if (typeof raw !== 'string') throw new Error('chrome returned ' + JSON.stringify(raw).slice(0, 800));
    const out = JSON.parse(raw);
    assert.ifError(out.error);
    [
      'clockPlain', 'dropHasPill', 'noTable', 'dataTabNeverOpened', 'popoverOpen', 'hasTablePicker',
      'hasSetupLink', 'loadedWithoutDataTab', 'tableChosen', 'tableDirty', 'noPrematureBindingSave',
      'pillAfterTable', 'linked', 'mappedId', 'matchOnDrop', 'previousMatchCleared', 'matchBadge',
      'otherNoMatch', 'matchKeyFilled', 'pullOn', 'autoWiredTable', 'autoWiredValue', 'hideToggle',
      'filledPicker', 'hideFilled', 'unlinkedAgain', 'savedBinding', 'moreGoesToData',
    ].forEach((key) => assert.strictEqual(out[key], true, key + ' failed: ' + JSON.stringify(out)));
    console.log('editor-data-pill.integration.js: ok');
  } finally {
    server.close();
    fs.rmSync(pagePath, { force: true });
  }
})().catch((error) => {
  fs.rmSync(pagePath, { force: true });
  console.error(error);
  process.exit(1);
});
