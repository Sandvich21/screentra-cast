// Editor preview and the player must occupy the same boxes at a real display size.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');
const http = require('http');

const root = path.join(__dirname, '..', 'static');
const pagePath = path.join(root, '_ix-box-test.html');
const viewports = [
  { id: '2560x1600', width: 2560, height: 1600 },
  { id: '1080p', width: 1920, height: 1080 },
  { id: '4k', width: 3840, height: 2160 },
  { id: 'portrait', width: 1080, height: 1920 },
];

const page = `<!doctype html>
<html><head><meta charset="utf-8"><title>box parity</title></head>
<body>
<pre id="ix-box-result">pending</pre>
<script>window.addEventListener('error', function (event) { var node = document.getElementById('ix-box-result'); if (node && node.textContent === 'pending') node.textContent = JSON.stringify({ error: String(event.message) + ' @ ' + event.filename + ':' + event.lineno }); });</script>
<script src="/js/interactive-widgets.js"></script>
<script src="/js/player.js"></script>
<script src="/js/editor.js"></script>
<script>
var widgets = [
  { id: 'name', type: 'directory-person', widget_type: 'directory-person', x: 6, y: 8, w: 42, h: 14, z: 2, props: { label: 'Name', placeholder: 'Type a name' } },
  { id: 'drop', type: 'dropdown', widget_type: 'dropdown', x: 52, y: 8, w: 42, h: 14, z: 2, props: { label: 'Purpose', options: ['Meeting with a very long purpose name', 'Delivery'] } },
  { id: 'box', type: 'checkbox', widget_type: 'checkbox', x: 6, y: 26, w: 36, h: 8, z: 2, props: { label: 'With charger' } },
  { id: 'btn', type: 'button', widget_type: 'button', x: 52, y: 26, w: 42, h: 10, z: 3, props: { label: 'Sign Out Laptop', action: 'submit_page', appearance: 'color', background: '#2563eb' } },
  { id: 'keys', type: 'keyboard', widget_type: 'keyboard', x: 4, y: 44, w: 92, h: 50, z: 4, props: { label: 'Keyboard', visibility: 'always', mode: 'full' } }
];
var viewports = ${JSON.stringify(viewports)};
var editorHost = document.createElement('div');
var playerHost = document.createElement('div');
document.body.appendChild(editorHost);
document.body.appendChild(playerHost);
var editorRoot = editorHost.attachShadow({ mode: 'open' });
var playerRoot = playerHost.attachShadow({ mode: 'open' });
editorRoot.innerHTML = '<link rel="stylesheet" href="/css/editor.css"><link rel="stylesheet" href="/css/interactive-widgets.css"><link rel="stylesheet" href="/css/interactive-editor.css"><div id="canvas" class="canvas"></div>';
playerRoot.innerHTML = '<link rel="stylesheet" href="/css/interactive-widgets.css"><div id="stage"></div>';
var canvas = editorRoot.getElementById('canvas');
var stage = playerRoot.getElementById('stage');
function boxStyle(el, vp) {
  el.style.position = 'relative';
  el.style.width = vp.width + 'px';
  el.style.height = vp.height + 'px';
  el.style.maxWidth = 'none';
  el.style.maxHeight = 'none';
  el.style.boxSizing = 'border-box';
  el.style.overflow = 'hidden';
}
var layout = {
  id: 'L', name: 'Lobby', interactive: true, canvas_orientation: 'landscape', widgets: widgets,
  interactive_theme: RipleyInteractive.defaultTheme('dark')
};
Editor.layouts = [layout];
Editor.currentLayoutId = 'L';
Editor.el = { canvas: canvas };
Editor.keyboardPreview = 'open';
Editor._lookPreview = '';
Editor._tplSnapGrid = { enabled: false, visible: false, size: 10, snap_size: 10 };
Editor._bindCanvasZoom = function () {};
Editor.syncCanvasZoom = function () {};
Editor._fitTrafficTemplateText = function () {};
Editor.bindLayoutWidgetNodes = function () {};
Editor._refreshWeatherEditorPreviews = function () {};
Editor._refreshTrafficEditorPreviews = function () {};
Editor._refreshCalendarEditorPreviews = function () {};
Editor._fetchInstalledFonts = function () { return Promise.resolve(); };
function rectOf(el, origin) {
  var r = el.getBoundingClientRect();
  return {
    x: Math.round((r.left - origin.left) * 100) / 100,
    y: Math.round((r.top - origin.top) * 100) / 100,
    w: Math.round(r.width * 100) / 100,
    h: Math.round(r.height * 100) / 100
  };
}
function shell(root, id, attr) {
  return root.querySelector('[' + attr + '="' + id + '"]');
}
function pieces(root, widget) {
  var host = shell(root, widget.id, root === editorRoot ? 'data-id' : 'data-interactive-widget-id');
  if (!host) return null;
  var origin = root === editorRoot ? canvas.getBoundingClientRect() : stage.getBoundingClientRect();
  var pick = function (sel) { var n = host.querySelector(sel); return n ? rectOf(n, origin) : null; };
  return {
    shell: rectOf(host, origin),
    field: pick('.ix-field, .ix-check, .ix-button, .ix-keys'),
    label: pick('.ix-label, .interactive-button-label, .ix-keys-title'),
    control: pick('.ix-input, .ix-select, .ix-check-input, .ix-button, .ix-key')
  };
}
function sheetsReady(root) {
  var links = Array.from(root.querySelectorAll('link[rel="stylesheet"]'));
  return Promise.all(links.map(function (link) {
    if (link.sheet) return Promise.resolve();
    return new Promise(function (resolve) {
      link.addEventListener('load', resolve, { once: true });
      link.addEventListener('error', function () { resolve(); }, { once: true });
    });
  }));
}
function measure(vp) {
  return new Promise(function (resolve) {
    layout.canvas_orientation = vp.id === 'portrait' ? 'portrait' : 'landscape';
    Editor.previewResolution = vp.id;
    boxStyle(canvas, vp);
    boxStyle(stage, vp);
    Editor.renderLayoutCanvas();
    stage.innerHTML = widgets.map(function (w) {
      return buildWidgetHTML(Object.assign({}, w, { _interactiveLayout: layout }));
    }).join('');
    RipleyInteractive.mount(stage, layout, vp, vp);
    sheetsReady(editorRoot).then(function () { return sheetsReady(playerRoot); }).then(function () {
    requestAnimationFrame(function () {
      Editor._applyInteractivePreviewScale();
      RipleyInteractive.fitAll(stage);
      requestAnimationFrame(function () {
        var editorUnit = getComputedStyle(canvas).getPropertyValue('--u').trim();
        var playerUnit = getComputedStyle(stage).getPropertyValue('--u').trim();
        var rows = widgets.map(function (w) {
          return { id: w.id, editor: pieces(editorRoot, w), player: pieces(playerRoot, w) };
        });
        var sample = editorRoot.querySelector('.interactive-widget');
        var positioned = sample ? getComputedStyle(sample).position : '';
        resolve({ id: vp.id, width: vp.width, height: vp.height, editorPosition: positioned, editorBox: { w: canvas.clientWidth, h: canvas.clientHeight }, playerBox: { w: stage.clientWidth, h: stage.clientHeight }, editorUnit: editorUnit, playerUnit: playerUnit, rows: rows });
      });
    });
    });
  });
}
(async function () {
  var out = [];
  for (var i = 0; i < viewports.length; i++) out.push(await measure(viewports[i]));
  document.getElementById('ix-box-result').textContent = JSON.stringify(out);
})().catch(function (error) {
  document.getElementById('ix-box-result').textContent = JSON.stringify({ error: String(error && error.stack || error) });
});
</script>
</body></html>`;

function serve() {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const url = new URL(req.url, 'http://127.0.0.1');
      const file = url.pathname === '/_ix-box-test.html' ? pagePath : path.join(root, decodeURIComponent(url.pathname));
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
    const profile = '/tmp/ix-box-chrome-' + process.pid;
    const chrome = spawn('google-chrome', ['--headless=new', '--disable-gpu', '--no-sandbox', '--remote-debugging-port=0', '--user-data-dir=' + profile, url], { stdio: ['ignore', 'ignore', 'pipe'] });
    let stderr = '';
    let settled = false;
    const timer = setTimeout(() => finish(new Error('timed out waiting for box measurements\n' + stderr.slice(-500))), 25000);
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
      const port = found[1];
      setTimeout(() => connect(port).then((value) => finish(null, value)).catch(finish), 200);
    });
    chrome.on('error', finish);
    async function connect(port) {
      const list = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
      const page = list.find((entry) => entry.type === 'page' && entry.webSocketDebuggerUrl);
      if (!page) throw new Error('no debuggable page\n' + JSON.stringify(list));
      const ws = new WebSocket(page.webSocketDebuggerUrl);
      await new Promise((resolveOpen, rejectOpen) => {
        ws.addEventListener('open', resolveOpen);
        ws.addEventListener('error', () => rejectOpen(new Error('devtools websocket failed')));
      });
      const value = await new Promise((resolveEval, rejectEval) => {
        const fail = setTimeout(() => rejectEval(new Error('page did not finish measuring')), 20000);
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
            expression: `new Promise((resolve) => { const read = () => { const node = document.getElementById('ix-box-result'); const text = node ? node.textContent : ''; if (text && text !== 'pending') resolve(text); else requestAnimationFrame(read); }; read(); })`,
          },
        }));
      });
      ws.close();
      return value;
    }
  });
}

function inside(inner, outer, slack) {
  if (!inner || !outer) return false;
  return inner.x >= outer.x - slack && inner.y >= outer.y - slack
    && inner.x + inner.w <= outer.x + outer.w + slack
    && inner.y + inner.h <= outer.y + outer.h + slack;
}

(async () => {
  fs.writeFileSync(pagePath, page);
  const server = await serve();
  const port = server.address().port;
  const url = `http://127.0.0.1:${port}/_ix-box-test.html?preview=1`;
  let raw = '';
  try {
    raw = await chromeResult(url);
  } finally {
    server.close();
    fs.unlinkSync(pagePath);
  }
  const report = JSON.parse(raw);
  if (report.error) throw new Error(report.error);
  const slack = 2;
  for (const vp of report) {
    assert.strictEqual(vp.editorPosition, 'absolute', vp.id + ' editor widgets were measured before their stylesheet applied');
    assert.strictEqual(vp.editorUnit, vp.playerUnit, vp.id + ' scale unit ' + vp.editorUnit + ' vs ' + vp.playerUnit);
    assert.ok(vp.editorUnit.endsWith('px') && parseFloat(vp.editorUnit) > 0, vp.id + ' missing --u');
    for (const row of vp.rows) {
      assert.ok(row.editor && row.player, vp.id + ' ' + row.id + ' missing from one side');
      for (const key of ['shell', 'field', 'label', 'control']) {
        const a = row.editor[key];
        const b = row.player[key];
        if (!a && !b) continue;
        assert.ok(a && b, vp.id + ' ' + row.id + ' ' + key + ' present on only one side');
        for (const part of ['x', 'y', 'w', 'h']) {
          assert.ok(Math.abs(a[part] - b[part]) <= slack, vp.id + ' ' + row.id + ' ' + key + ' ' + part + ' editor ' + a[part] + ' player ' + b[part] + ' canvas ' + JSON.stringify(vp.editorBox) + ' stage ' + JSON.stringify(vp.playerBox) + ' unit ' + vp.editorUnit + '/' + vp.playerUnit);
        }
      }
      for (const side of ['editor', 'player']) {
        const host = row[side].shell;
        for (const key of ['field', 'label', 'control']) {
          if (!row[side][key]) continue;
          assert.ok(inside(row[side][key], host, slack), vp.id + ' ' + row.id + ' ' + side + ' ' + key + ' overflows its widget ' + JSON.stringify(row[side][key]) + ' box ' + JSON.stringify(host));
        }
      }
    }
  }
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
