// The editor property panel writes the same control props the kiosk renders.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');
const http = require('http');

const root = path.join(__dirname, '..', 'static');
const pagePath = path.join(root, '_choice-ui-test.html');
const page = `<!doctype html>
<html><head><meta charset="utf-8"><link rel="stylesheet" href="/css/interactive-widgets.css"></head>
<body>
<div id="props"></div>
<div id="canvas"></div>
<div id="stage"></div>
<pre id="result">pending</pre>
<script>window.addEventListener('error', function (event) { var node = document.getElementById('result'); if (node && node.textContent === 'pending') node.textContent = JSON.stringify({ error: String(event.message) + ' @ ' + event.lineno }); });</script>
<script src="/js/interactive-widgets.js"></script>
<script src="/js/player.js"></script>
<script src="/js/inspector-schema.js"></script>
<script src="/js/editor.js"></script>
<script>
try {
  var widget = { id: 'box', type: 'checkbox', widget_type: 'checkbox', x: 6, y: 26, w: 36, h: 8, z: 1, props: { label: 'I agree' } };
  var list = { id: 'list', type: 'checkbox-list', widget_type: 'checkbox-list', x: 6, y: 40, w: 40, h: 18, z: 1, props: { label: 'Items', options: ['A', 'B'] } };
  var radio = { id: 'rad', type: 'radio', widget_type: 'radio', x: 50, y: 40, w: 30, h: 16, z: 1, props: { label: 'Session', options: ['Morning', 'Afternoon'], selected: 'Morning' } };
  var layout = { id: 'L', name: 'Lobby', interactive: true, canvas_orientation: 'landscape', widgets: [widget, list, radio], interactive_theme: RipleyInteractive.defaultTheme('dark') };
  Editor.layouts = [layout];
  Editor.currentLayout = layout;
  Editor.currentLayoutId = 'L';
  Editor.selectedWidget = widget;
  Editor.selectedWidgetId = 'box';
  Editor.el = { props: document.getElementById('props'), canvas: document.getElementById('canvas') };
  Editor.saveCurrent = function () { return Promise.resolve(); };
  Editor._populateFontFamilySelects = function () {};
  Editor.renderCanvas = function () {
    document.getElementById('stage').innerHTML = layout.widgets.map(function (w) {
      return RipleyInteractive.controlHTML(w, layout);
    }).join('');
  };
  function fire(node, type) { node.dispatchEvent(new Event(type, { bubbles: true })); }
  Editor.renderLayoutWidgetProps(widget);
  Editor.renderCanvas();
  var props = document.getElementById('props');
  var stage = document.getElementById('stage');
  var out = {};
  out.hasSize = props.textContent.indexOf('Control size') >= 0;
  out.autoSelected = props.querySelector('[data-choice-size-mode]').value === 'auto';
  out.imageHidden = props.querySelector('[data-choice-images]').hidden;
  out.defaultPlain = stage.innerHTML.indexOf('ix-ctl-') < 0;
  var style = props.querySelector('[data-choice-style]');
  style.value = 'toggle';
  fire(style, 'change');
  out.style = widget.props.control_style;
  out.canvasToggle = stage.innerHTML.indexOf('ix-ctl-toggle') >= 0;
  var sizeMode = props.querySelector('[data-choice-size-mode]');
  sizeMode.value = 'custom';
  fire(sizeMode, 'change');
  var range = props.querySelector('[data-prop="control_size"]');
  range.value = '2';
  fire(range, 'input');
  out.size = widget.props.control_size;
  out.customVisible = !props.querySelector('[data-choice-size-custom]').hidden;
  out.scaled = stage.innerHTML.indexOf('--ix-ctl:2;') >= 0;
  style.value = 'image';
  fire(style, 'change');
  out.imageShown = !props.querySelector('[data-choice-images]').hidden;
  out.imageFallback = stage.innerHTML.indexOf('ix-ctl-image') < 0;
  widget.props.control_image_off = '/uploads/images/off.png';
  widget.props.control_image_on = '/uploads/images/on.png';
  Editor.renderCanvas();
  out.imageOn = stage.innerHTML.indexOf('ix-ctl-image') >= 0 && stage.innerHTML.indexOf('aria-label="I agree"') >= 0;
  props.innerHTML = '';
  Editor.renderLayoutWidgetProps(list);
  out.listNote = document.getElementById('props').textContent.indexOf('every option') >= 0;
  var listStyle = document.getElementById('props').querySelector('[data-choice-style]');
  listStyle.value = 'tile';
  fire(listStyle, 'change');
  out.listTiles = (stage.innerHTML.match(/ix-ctl-tile/g) || []).length;
  props.innerHTML = '';
  Editor.renderLayoutWidgetProps(radio);
  var radioStyle = document.getElementById('props').querySelector('[data-choice-style]');
  out.radioRing = !!radioStyle.querySelector('option[value="ring"]');
  out.radioNoCircle = !radioStyle.querySelector('option[value="circle"]');
  radioStyle.value = 'ring';
  fire(radioStyle, 'change');
  out.radioMarks = (stage.innerHTML.match(/ix-ctl-ring/g) || []).length;
  var classic = { id: 'c', type: 'checkbox', widget_type: 'checkbox', props: { label: 'I agree' } };
  out.classic = RipleyInteractive.controlHTML(classic, null).indexOf('ix-check') < 0;
  document.getElementById('result').textContent = JSON.stringify(out);
} catch (error) {
  document.getElementById('result').textContent = JSON.stringify({ error: String(error && error.stack || error) });
}
</script>
</body></html>`;

function serve() {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const url = new URL(req.url, 'http://127.0.0.1');
      const file = url.pathname === '/_choice-ui-test.html' ? pagePath : path.join(root, decodeURIComponent(url.pathname));
      if (!file.startsWith(root)) { res.writeHead(403); res.end(); return; }
      fs.readFile(file, (error, data) => {
        if (error) { res.writeHead(404); res.end(); return; }
        const type = file.endsWith('.css') ? 'text/css' : file.endsWith('.js') ? 'text/javascript' : 'text/html';
        res.writeHead(200, { 'Content-Type': type });
        res.end(data);
      });
    });
    server.listen(0, '127.0.0.1', () => resolve(server));
  });
}

function chromeResult(url) {
  return new Promise((resolve, reject) => {
    const profile = '/tmp/choice-ui-chrome-' + process.pid;
    const chrome = spawn('google-chrome', ['--headless=new', '--disable-gpu', '--no-sandbox', '--remote-debugging-port=0', '--user-data-dir=' + profile, url], { stdio: ['ignore', 'ignore', 'pipe'] });
    let stderr = '';
    let settled = false;
    const timer = setTimeout(() => finish(new Error('timed out\n' + stderr.slice(-500))), 25000);
    function finish(error, value) {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      chrome.kill('SIGKILL');
      if (error) reject(error);
      else resolve(value);
    }
    chrome.stderr.on('data', (chunk) => {
      stderr += chunk;
      const found = stderr.match(/DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)/);
      if (!found || chrome.connected) return;
      chrome.connected = true;
      setTimeout(() => connect(found[1]).then((value) => finish(null, value)).catch(finish), 200);
    });
    chrome.on('error', finish);
    async function connect(port) {
      const list = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
      const pageInfo = list.find((entry) => entry.type === 'page' && entry.webSocketDebuggerUrl);
      if (!pageInfo) throw new Error('no debuggable page');
      const ws = new WebSocket(pageInfo.webSocketDebuggerUrl);
      await new Promise((resolveOpen, rejectOpen) => {
        ws.addEventListener('open', resolveOpen);
        ws.addEventListener('error', () => rejectOpen(new Error('devtools websocket failed')));
      });
      const value = await new Promise((resolveEval, rejectEval) => {
        const fail = setTimeout(() => rejectEval(new Error('page did not finish')), 20000);
        ws.addEventListener('message', (event) => {
          const message = JSON.parse(event.data);
          if (message.id !== 1) return;
          clearTimeout(fail);
          if (message.error) rejectEval(new Error(JSON.stringify(message.error)));
          else resolveEval(message.result && message.result.result && message.result.result.value);
        });
        ws.send(JSON.stringify({
          id: 1,
          method: 'Runtime.evaluate',
          params: {
            awaitPromise: true,
            returnByValue: true,
            expression: `new Promise((resolve) => { const read = () => { const node = document.getElementById('result'); const text = node ? node.textContent : ''; if (text && text !== 'pending') resolve(text); else requestAnimationFrame(read); }; read(); })`,
          },
        }));
      });
      ws.close();
      return value;
    }
  });
}

(async () => {
  fs.writeFileSync(pagePath, page);
  const server = await serve();
  let raw = '';
  try {
    const url = `http://127.0.0.1:${server.address().port}/_choice-ui-test.html?preview=1`;
    try {
      raw = await chromeResult(url);
    } catch (error) {
      if (!/Execution context was destroyed|page did not finish|timed out/.test(String(error && error.message || error))) throw error;
      raw = await chromeResult(url);
    }
  } finally {
    server.close();
    fs.unlinkSync(pagePath);
  }
  const report = JSON.parse(raw);
  if (report.error) throw new Error(report.error);
  assert.strictEqual(report.hasSize, true);
  assert.strictEqual(report.autoSelected, true);
  assert.strictEqual(report.imageHidden, true);
  assert.strictEqual(report.defaultPlain, true);
  assert.strictEqual(report.style, 'toggle');
  assert.strictEqual(report.canvasToggle, true);
  assert.strictEqual(report.size, 2);
  assert.strictEqual(report.customVisible, true);
  assert.strictEqual(report.scaled, true);
  assert.strictEqual(report.imageShown, true);
  assert.strictEqual(report.imageFallback, true);
  assert.strictEqual(report.imageOn, true);
  assert.strictEqual(report.listNote, true);
  assert.strictEqual(report.listTiles, 2);
  assert.strictEqual(report.radioRing, true);
  assert.strictEqual(report.radioNoCircle, true);
  assert.strictEqual(report.radioMarks, 2);
  assert.strictEqual(report.classic, true);
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
