// Dropdown options from a directory column, including the empty-field filter.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const http = require('http');
const { spawn } = require('child_process');

const root = path.join(__dirname, '..');
const widgetsSrc = fs.readFileSync(path.join(root, 'static/js/interactive-widgets.js'), 'utf8');
const box = { window: {}, console };
box.globalThis = box;
vm.createContext(box);
vm.runInContext(widgetsSrc, box);
const api = box.RipleyInteractive;

const typed = api.legacyControlHTML({ id: 'd', type: 'dropdown', props: { label: 'Laptop', options: ['2', '3'] } }, null);
assert.ok(!typed.includes('data-options-from'), 'a typed list stays a normal drop-down');
assert.ok(typed.includes('>2<') && typed.includes('>3<'));

const live = api.controlHTML({
  id: 'laptops',
  type: 'dropdown',
  props: { label: 'Laptop', options_from: 'table', options: ['stale'] },
}, { interactive_theme: { version: 1 } });
assert.ok(live.includes('data-options-from="table"'), 'a table drop-down is marked for a live load');
assert.ok(live.includes('data-options-widget="laptops"'));
assert.ok(!live.includes('stale'), 'saved typed options are not shown once the list comes from the table');
assert.ok(live.includes('Loading'));

const classic = api.legacyControlHTML({
  id: 'laptops',
  type: 'dropdown',
  props: { label: 'Laptop', options_from: 'table' },
}, null);
assert.ok(classic.includes('data-options-from="table"'));

const editorSrc = fs.readFileSync(path.join(root, 'static/js/editor.js'), 'utf8');
const dataSrc = fs.readFileSync(path.join(root, 'static/js/editor-data.js'), 'utf8');
const playerSrc = fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8');
const previewSrc = fs.readFileSync(path.join(root, 'static/js/preview.js'), 'utf8');
assert.match(editorSrc, /Hide rows that already have a value/);
assert.match(editorSrc, /Hide choices whose field is filled/);
assert.match(dataSrc, /Update the matching row/);
assert.match(dataSrc, /already checked out/);
assert.match(playerSrc, /ripleyRefreshDropdowns/);
assert.match(playerSrc, /\/api\/data\/options/);
assert.match(playerSrc, /refreshDropdowns/);
assert.match(playerSrc, /\/api\/data\/options\/preview/);
assert.match(previewSrc, /refreshDropdowns/);

const pagePath = path.join(root, 'static/_dropdown-ui-test.html');
const page = `<!doctype html><html><body>
<div id="props"></div><pre id="result">pending</pre>
<script src="/js/inspector-schema.js"></script>
<script src="/js/editor.js"></script>
<script>
try {
  var widget = { id: 'laptops', type: 'dropdown', widget_type: 'dropdown', x: 8, y: 10, w: 30, h: 10, z: 1, props: { label: 'Laptop', options_from: 'table', options_table_id: 't1', options_value_key: 'laptop_number' } };
  var layout = { id: 'L', name: 'Checkout', interactive: true, widgets: [widget] };
  Editor.layouts = [layout];
  Editor.currentLayout = layout;
  Editor.currentLayoutId = 'L';
  Editor.selectedWidget = widget;
  Editor.selectedWidgetId = 'laptops';
  Editor.el = { props: document.getElementById('props'), canvas: document.createElement('div') };
  Editor.saveCurrent = function () { return Promise.resolve(); };
  Editor._populateFontFamilySelects = function () {};
  Editor.renderCanvas = function () {};
  Editor._dirCtx = { loading: false, tables: [{ id: 't1', name: 'LaptopNumber Directory', kind: 'directory' }], fields: { t1: { fields: [
    { key: 'laptop_number', label: 'Laptop number' },
    { key: 'checked_out_name', label: 'Checked-OUT Name' }
  ] } }, google: false };
  // Since the Data tab consolidation (Dec 16) the drop-down option settings live on the Data tab.
  var draw = function () {
    var props = document.getElementById('props');
    props.innerHTML = Editor._widgetDataSettingsHtml(widget);
    Editor._wireWidgetDataSettings(widget, props);
  };
  Editor.renderProps = draw;
  draw();
  var props = document.getElementById('props');
  var out = {};
  out.hideLabel = props.textContent.indexOf('Hide rows that already have a value') >= 0;
  out.fieldHidden = !props.querySelector('[data-prop="options_filled_key"]') || props.querySelector('[data-prop="options_filled_key"]').closest('.prop-group').hidden;
  var box = props.querySelector('[data-prop="options_hide_filled"]');
  box.checked = true;
  box.dispatchEvent(new Event('input', { bubbles: true }));
  box.dispatchEvent(new Event('change', { bubbles: true }));
  draw();
  props = document.getElementById('props');
  var picker = props.querySelector('[data-prop="options_filled_key"]');
  out.fieldShown = !!picker && !picker.closest('.prop-group').hidden;
  out.hasName = !!picker && !!picker.querySelector('option[value="checked_out_name"]');
  out.checked = widget.props.options_hide_filled === true;
  document.getElementById('result').textContent = JSON.stringify(out);
} catch (error) {
  document.getElementById('result').textContent = JSON.stringify({ error: String(error && error.stack || error) });
}
</script></body></html>`;
fs.writeFileSync(pagePath, page);

function serve() {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const url = new URL(req.url, 'http://127.0.0.1');
      const file = url.pathname === '/_dropdown-ui-test.html' ? pagePath : path.join(root, 'static', decodeURIComponent(url.pathname.replace(/^\//, '')));
      fs.readFile(file, (error, data) => {
        if (error) { res.writeHead(404); res.end(); return; }
        res.writeHead(200, { 'Content-Type': file.endsWith('.js') ? 'text/javascript' : 'text/html' });
        res.end(data);
      });
    });
    server.listen(0, '127.0.0.1', () => resolve(server));
  });
}

function chromeResult(url) {
  return new Promise((resolve, reject) => {
    const chrome = spawn('google-chrome', ['--headless=new', '--disable-gpu', '--no-sandbox', '--remote-debugging-port=0', '--user-data-dir=/tmp/dropdown-ui-' + process.pid, url], { stdio: ['ignore', 'ignore', 'pipe'] });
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
        const pageInfo = list.find((entry) => entry.type === 'page' && entry.url && entry.url.includes('dropdown')) || list.find((entry) => entry.type === 'page' && entry.webSocketDebuggerUrl);
        const ws = new WebSocket(pageInfo.webSocketDebuggerUrl);
        await new Promise((ok, bad) => { ws.addEventListener('open', ok); ws.addEventListener('error', bad); });
        const value = await new Promise((ok, bad) => {
          const fail = setTimeout(() => bad(new Error('page did not finish')), 15000);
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
  const url = 'http://127.0.0.1:' + server.address().port + '/_dropdown-ui-test.html';
  try {
    const raw = await chromeResult(url);
    if (typeof raw !== 'string') throw new Error('chrome returned ' + JSON.stringify(raw).slice(0, 800));
    const out = JSON.parse(raw);
    assert.ifError(out.error);
    assert.strictEqual(out.hideLabel, true);
    assert.strictEqual(out.fieldHidden, true, 'the field picker stays hidden until the checkbox is on');
    assert.strictEqual(out.fieldShown, true);
    assert.strictEqual(out.hasName, true);
    assert.strictEqual(out.checked, true);
    console.log('dropdown-options.integration.js: ok');
  } finally {
    server.close();
    fs.rmSync(pagePath, { force: true });
  }
})().catch((error) => {
  fs.rmSync(pagePath, { force: true });
  console.error(error);
  process.exit(1);
});
