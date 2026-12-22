// Data tab "Also set these columns on submit": add/edit/remove rows, Yes/No
// for bool columns, live summary, conflict warnings, and laptop presets.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const http = require('http');
const { spawn } = require('child_process');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');
const html = read('static/index.html');
const dataSrc = read('static/js/editor-data.js');
assert.match(html, /editor-data\.js\?v=20261222-field-lookup/);
assert.match(dataSrc, /Also set these columns on submit/);

const pagePath = path.join(root, 'static/_data-set-values-ui-test.html');
const page = `<!doctype html><html><head>
<link rel="stylesheet" href="/css/editor.css">
</head><body>
<div id="props"><div id="ix-dest-root"></div></div>
<pre id="result">pending</pre>
<script src="/js/inspector-schema.js"></script>
<script src="/js/editor.js"></script>
<script src="/js/editor-data.js"></script>
<script>
window.confirm = () => true;
window.fetch = async function (url, init) {
  const method = (init && init.method) || 'GET';
  const json = (data) => Promise.resolve({ ok: true, text: async () => JSON.stringify(data), json: async () => data });
  if (String(url).includes('/data-binding') && method === 'GET') {
    return json({ binding: window.__binding, destinations: ['data'] });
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
  return json({});
};

const drop = { id: 'drop', type: 'dropdown', widget_type: 'dropdown', props: { label: 'Laptop', options_from: 'table', options_table_id: 'dir', options_value_key: 'laptop_number', data_field_id: 'f-num' } };
const name = { id: 'name', type: 'textbox', widget_type: 'textbox', props: { label: 'Name', data_field_id: 'f-name' } };
const layout = { id: 'L1', name: 'Checkout', interactive: true, widgets: [drop, name] };
window.__fields = [
  { id: 'f-num', key: 'laptop_number', label: 'Laptop Number', type: 'text' },
  { id: 'f-name', key: 'checked_out_name', label: 'Checked-OUT Name', type: 'text' },
  { id: 'f-out', key: 'checked_out', label: 'Checked Out', type: 'bool' },
  { id: 'f-status', key: 'status', label: 'Status', type: 'select', config: { options: ['Ready', 'Repair'] } },
  { id: 'f-bay', key: 'bay', label: 'Bay', type: 'integer' }
];
window.__binding = { table_id: 'dir', row_update: { mode: 'update', match_key: 'laptop_number', match_widget_id: 'drop', on_occupied: 'refuse', guard_key: 'checked_out_name', clear_keys: [], stamp_key: '' } };

Editor.currentLayout = layout;
Editor.currentLayoutId = 'L1';
Editor.paneMode = 'widget';
Editor._ixDraft = null;
Editor.el = { props: document.getElementById('props'), publishStatus: document.createElement('div') };
Editor.saveCurrent = function () { return Promise.resolve(); };
Editor.renderProps = function () {};
Editor.renderCanvas = function () {};

function wait(ms) { return new Promise((r) => setTimeout(r, ms)); }
function root() { return document.getElementById('ix-dest-root'); }
function makeDraft(mode) {
  return {
    layoutId: 'L1', destinations: ['data'], multi: false, table_id: 'dir',
    thank_you_message: 'Thanks', thank_you_seconds: 4, idle_seconds: 0, consent_text: '', dirty: false,
    esign: { template_id: '', mode: 'entry', identity: 'pin', signature_required: true, period: 'week', period_anchor: 'start' },
    google: { spreadsheet: '', sheet: 'Sheet1', include_meta: true, columns: [] },
    row_update: { mode: mode || 'update', match_key: mode === 'insert' ? '' : 'laptop_number', match_widget_id: mode === 'insert' ? '' : 'drop', on_occupied: 'refuse', guard_key: mode === 'insert' ? '' : 'checked_out_name', clear_keys: [], log_table_id: '', stamp_key: '', set_values: {} },
    _fields: { tableId: 'dir', fields: window.__fields }
  };
}
function paint() {
  Editor.currentLayout = layout;
  Editor.el = { props: document.getElementById('props'), publishStatus: document.createElement('div') };
  if (!root()) document.getElementById('props').innerHTML = '<div id="ix-dest-root"></div>';
  Editor._ixDraft = Editor._ixDraft || makeDraft('update');
  Editor._ixDraft._fields = { tableId: 'dir', fields: window.__fields };
  Editor.ixPaintDestMenu(root(), layout, { destinations: ['data'], binding: window.__binding, data: { table: { id: 'dir', schema_version: 1 } } }, [{ id: 'dir', name: 'LaptopNumber Directory' }], [], Editor._ixDraft);
}

(async () => {
  const out = {};
  await wait(40);
  paint();
  await wait(40);
  out.hasControl = /Also set these columns on submit/.test(root().textContent);
  out.hasAdd = !!root().querySelector('#ix-add-set-value');
  if (!out.hasAdd) {
    out.rootSnippet = (root().innerHTML || '').slice(0, 500);
    document.getElementById('result').textContent = JSON.stringify(out);
    return;
  }

  root().querySelector('#ix-add-set-value').click();
  await wait(40);
  out.added = !!(Editor._ixDraft.row_update.set_values && Object.keys(Editor._ixDraft.row_update.set_values).length === 1);
  const firstKey = Object.keys(Editor._ixDraft.row_update.set_values)[0];
  out.skippedMatch = firstKey !== 'laptop_number';

  const col = root().querySelector('[data-set-key]');
  col.value = 'checked_out';
  col.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  const yesNo = root().querySelector('[data-set-value="checked_out"]');
  out.yesNo = !!(yesNo && yesNo.tagName === 'SELECT' && /Yes/.test(yesNo.innerHTML) && /No/.test(yesNo.innerHTML));
  yesNo.value = 'false';
  yesNo.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  out.setNo = Editor._ixDraft.row_update.set_values.checked_out === false;
  out.summaryNo = /Sets Checked Out to No/.test(root().querySelector('.ix-summary-ok').textContent);

  root().querySelector('#ix-add-set-value').click();
  await wait(40);
  const statusSel = root().querySelector('[data-set-key="status"], [data-set-value="status"]');
  const keys = Object.keys(Editor._ixDraft.row_update.set_values);
  const addedKey = keys.find((key) => key !== 'checked_out');
  const addedCol = Array.from(root().querySelectorAll('[data-set-key]')).find((el) => el.getAttribute('data-set-key') === addedKey);
  addedCol.value = 'status';
  addedCol.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  const statusValue = root().querySelector('[data-set-value="status"]');
  out.choiceControl = !!(statusValue && statusValue.tagName === 'SELECT' && /Ready/.test(statusValue.innerHTML));
  statusValue.value = 'Repair';
  statusValue.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  out.choiceSet = Editor._ixDraft.row_update.set_values.status === 'Repair';

  root().querySelector('[data-set-remove="status"]').click();
  await wait(40);
  out.removed = Editor._ixDraft.row_update.set_values.status == null && Editor._ixDraft.row_update.set_values.checked_out === false;

  Editor._ixDraft.row_update.clear_keys = ['checked_out'];
  Editor._ixMoreOptionsOpen = true;
  paint();
  await wait(20);
  out.conflictWarn = /cleared and set/.test(root().textContent);

  window.__fields = window.__fields.filter((f) => f.key !== 'checked_out');
  Editor._ixDraft = makeDraft('insert');
  paint();
  await wait(40);
  root().querySelector('[data-preset="signout"]').click();
  await wait(40);
  out.fallbackGuard = Editor._ixDraft.row_update.guard_key === 'checked_out_name';
  out.fallbackNoBoolSet = !(Editor._ixDraft.row_update.set_values && Editor._ixDraft.row_update.set_values.checked_out);

  window.__fields = window.__fields.concat([{ id: 'f-out', key: 'checked_out', label: 'Checked Out', type: 'bool' }]);
  Editor._ixDraft = makeDraft('insert');
  paint();
  await wait(40);
  root().querySelector('[data-preset="signout"]').click();
  await wait(40);
  out.signoutSetsYes = Editor._ixDraft.row_update.set_values.checked_out === true;
  out.signoutGuardsBool = Editor._ixDraft.row_update.guard_key === 'checked_out';
  out.suggested = /Suggested/.test(root().textContent);
  root().querySelector('[data-preset="return"]').click();
  await wait(40);
  out.returnSetsNo = Editor._ixDraft.row_update.set_values.checked_out === false;
  out.returnKeepsName = !(Editor._ixDraft.row_update.clear_keys || []).includes('checked_out_name');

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
      const file = url.pathname === '/_data-set-values-ui-test.html' ? pagePath : path.join(root, 'static', decodeURIComponent(url.pathname.replace(/^\//, '')));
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
    const chrome = spawn('google-chrome', ['--headless=new', '--disable-gpu', '--no-sandbox', '--remote-debugging-port=0', '--user-data-dir=/tmp/data-set-values-ui-' + process.pid, url], { stdio: ['ignore', 'ignore', 'pipe'] });
    let stderr = '';
    const timer = setTimeout(() => { chrome.kill('SIGKILL'); reject(new Error('timed out\n' + stderr.slice(-400))); }, 40000);
    chrome.stderr.on('data', async (chunk) => {
      stderr += chunk;
      const found = stderr.match(/DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)/);
      if (!found || chrome.connected) return;
      chrome.connected = true;
      try {
        let pageInfo = null;
        for (let i = 0; i < 40 && !pageInfo; i++) {
          await new Promise((r) => setTimeout(r, 100));
          const list = await (await fetch('http://127.0.0.1:' + found[1] + '/json/list')).json();
          pageInfo = list.find((entry) => entry.type === 'page' && entry.url && entry.url.includes('set-values') && entry.webSocketDebuggerUrl) || null;
        }
        if (!pageInfo) throw new Error('set-values test page did not open');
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
          ws.send(JSON.stringify({ id: 1, method: 'Runtime.evaluate', params: { awaitPromise: true, returnByValue: true, expression: "new Promise((resolve) => { const read = () => { const node = document.getElementById('result'); const text = node && node.textContent; if (text && text !== 'pending') resolve(text); else requestAnimationFrame(read); }; read(); })" } }));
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
  const url = 'http://127.0.0.1:' + server.address().port + '/_data-set-values-ui-test.html';
  try {
    const raw = await chromeResult(url);
    if (typeof raw !== 'string') throw new Error('chrome returned ' + JSON.stringify(raw).slice(0, 800));
    const out = JSON.parse(raw);
    assert.ifError(out.error);
    [
      'hasControl', 'hasAdd', 'added', 'skippedMatch', 'yesNo', 'setNo', 'summaryNo',
      'choiceControl', 'choiceSet', 'removed', 'conflictWarn', 'fallbackGuard', 'fallbackNoBoolSet',
      'signoutSetsYes', 'signoutGuardsBool', 'suggested', 'returnSetsNo', 'returnKeepsName',
    ].forEach((key) => assert.strictEqual(out[key], true, key + ' failed: ' + JSON.stringify(out)));
    console.log('editor-data-set-values.integration.js: ok');
  } finally {
    server.close();
    fs.rmSync(pagePath, { force: true });
  }
})().catch((error) => {
  fs.rmSync(pagePath, { force: true });
  console.error(error);
  process.exit(1);
});
