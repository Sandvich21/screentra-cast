// Choice controls follow the label font, classic editor and kiosk share that
// size, and a failed choice image falls back to the standard control.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');
const http = require('http');

const root = path.join(__dirname, '..', 'static');
const pagePath = path.join(root, '_choice-scale-test.html');
const pngPath = path.join(root, '_choice-ok.png');
const png = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=', 'base64');

const page = `<!doctype html>
<html><head><meta charset="utf-8"><link rel="stylesheet" href="/css/interactive-widgets.css"></head>
<body>
<pre id="result">pending</pre>
<div id="images"></div>
<script>window.addEventListener('error', function (event) { var node = document.getElementById('result'); if (node && node.textContent === 'pending') node.textContent = JSON.stringify({ error: String(event.message) + ' @ ' + event.lineno }); });</script>
<script src="/js/interactive-widgets.js"></script>
<script src="/js/player.js"></script>
<script src="/js/editor.js"></script>
<script>
function px(el, prop) { return parseFloat(getComputedStyle(el).getPropertyValue(prop)); }
function waitImages(root) {
  var imgs = Array.from(root.querySelectorAll('img'));
  return Promise.all(imgs.map(function (img) {
    if (img.complete) return Promise.resolve();
    return new Promise(function (resolve) {
      img.addEventListener('load', resolve, { once: true });
      img.addEventListener('error', resolve, { once: true });
    });
  }));
}
function sheetsReady(root) {
  return Promise.all(Array.from(root.querySelectorAll('link[rel="stylesheet"]')).map(function (link) {
    if (link.sheet) return Promise.resolve();
    return new Promise(function (resolve) {
      link.addEventListener('load', resolve, { once: true });
      link.addEventListener('error', resolve, { once: true });
    });
  }));
}
var vp = { width: 1920, height: 1080 };
var classic = {
  id: 'L', name: 'Lobby', interactive: true, canvas_orientation: 'landscape',
  widgets: [{ id: 'styled', type: 'checkbox', widget_type: 'checkbox', x: 6, y: 10, w: 40, h: 30, z: 1, props: { label: 'I agree to the posted terms', control_style: 'toggle' } }]
};
var plain = { id: 'plain', type: 'checkbox', widget_type: 'checkbox', x: 6, y: 10, w: 40, h: 30, z: 1, props: { label: 'I agree' } };
var editorHost = document.createElement('div');
var playerHost = document.createElement('div');
document.body.appendChild(editorHost);
document.body.appendChild(playerHost);
var editorRoot = editorHost.attachShadow({ mode: 'open' });
var playerRoot = playerHost.attachShadow({ mode: 'open' });
editorRoot.innerHTML = '<link rel="stylesheet" href="/css/editor.css"><link rel="stylesheet" href="/css/interactive-widgets.css"><link rel="stylesheet" href="/css/interactive-editor.css"><div id="canvas" class="canvas"></div><div id="font"></div>';
playerRoot.innerHTML = '<link rel="stylesheet" href="/css/interactive-widgets.css"><div id="stage"></div>';
var canvas = editorRoot.getElementById('canvas');
var stage = playerRoot.getElementById('stage');
var fontHost = editorRoot.getElementById('font');
canvas.style.width = vp.width + 'px';
canvas.style.height = vp.height + 'px';
canvas.style.maxWidth = 'none';
canvas.style.maxHeight = 'none';
canvas.style.position = 'relative';
stage.style.width = vp.width + 'px';
stage.style.height = vp.height + 'px';
stage.style.maxWidth = 'none';
stage.style.maxHeight = 'none';
stage.style.position = 'relative';
var modern = { interactive_theme: RipleyInteractive.defaultTheme('dark') };
fontHost.innerHTML = RipleyInteractive.controlHTML({ id: 'auto', widget_type: 'checkbox', props: { label: 'Auto' } }, modern)
  + RipleyInteractive.controlHTML({ id: 'custom', widget_type: 'checkbox', props: { label: 'Custom', control_size: 2 } }, modern);
fontHost.style.setProperty('--u', '4px');
fontHost.querySelectorAll('.ix-check').forEach(function (node) { node.style.height = '400px'; node.style.width = '600px'; });
var images = document.getElementById('images');
function imageWidget(id, off, on) {
  return RipleyInteractive.controlHTML({ id: id, widget_type: 'checkbox', props: { label: id, control_style: 'image', control_image_off: off, control_image_on: on } }, modern);
}
images.innerHTML = imageWidget('both-bad', '/missing-choice-off.png', '/missing-choice-on.png')
  + imageWidget('off-bad', '/missing-choice-off.png', '/_choice-ok.png')
  + imageWidget('on-bad', '/_choice-ok.png', '/missing-choice-on.png');
RipleyInteractive.bindChoiceImages(images);
Editor.layouts = [classic];
Editor.currentLayout = classic;
Editor.currentLayoutId = 'L';
Editor.el = { canvas: canvas };
Editor.previewResolution = '1080p';
Editor.keyboardPreview = 'closed';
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
Editor.renderLayoutCanvas();
stage.innerHTML = buildWidgetHTML(Object.assign({}, classic.widgets[0], { _interactiveLayout: classic }));
RipleyInteractive.mount(stage, classic, vp, vp);
sheetsReady(editorRoot).then(function () { return sheetsReady(playerRoot); }).then(function () { return waitImages(images); }).then(function () {
  Editor._applyInteractivePreviewScale();
  RipleyInteractive.mount(stage, classic, vp, vp);
  RipleyInteractive.bindChoiceImages(images);
  var auto = fontHost.querySelectorAll('.ix-check')[0];
  var custom = fontHost.querySelectorAll('.ix-check')[1];
  var autoInput = auto.querySelector('input');
  var customInput = custom.querySelector('input');
  var editorLabel = canvas.querySelector('.ix-label');
  var playerLabel = stage.querySelector('.ix-label');
  var editorInput = canvas.querySelector('input');
  var playerInput = stage.querySelector('input');
  function state(id) {
    var host = images.querySelector('#' + id) || images.children[id === 'both-bad' ? 0 : id === 'off-bad' ? 1 : 2];
    return {
      offBad: host.classList.contains('ix-off-bad'),
      onBad: host.classList.contains('ix-on-bad'),
      offDisplay: getComputedStyle(host.querySelector('.ix-ctl-off')).display,
      onDisplay: getComputedStyle(host.querySelector('.ix-ctl-on')).display,
      background: getComputedStyle(host.querySelector('input')).backgroundColor
    };
  }
  var hosts = images.querySelectorAll('.ix-ctl-image');
  document.getElementById('result').textContent = JSON.stringify({
    plain: RipleyInteractive.controlHTML(plain, null).indexOf('ix-check') < 0,
    autoFont: px(auto, 'font-size'),
    autoInputFont: px(autoInput, 'font-size'),
    autoWidth: px(autoInput, 'width'),
    customFont: px(custom, 'font-size'),
    customInputFont: px(customInput, 'font-size'),
    customWidth: px(customInput, 'width'),
    editorFont: px(editorLabel, 'font-size'),
    playerFont: px(playerLabel, 'font-size'),
    editorControl: px(editorInput, 'width'),
    playerControl: px(playerInput, 'width'),
    editorUnit: getComputedStyle(canvas).getPropertyValue('--u').trim(),
    playerUnit: getComputedStyle(stage).getPropertyValue('--u').trim(),
    both: { offBad: hosts[0].classList.contains('ix-off-bad'), onBad: hosts[0].classList.contains('ix-on-bad'), background: getComputedStyle(hosts[0].querySelector('input')).backgroundColor, offDisplay: getComputedStyle(hosts[0].querySelector('.ix-ctl-off')).display },
    offOnly: { offBad: hosts[1].classList.contains('ix-off-bad'), onBad: hosts[1].classList.contains('ix-on-bad'), background: getComputedStyle(hosts[1].querySelector('input')).backgroundColor },
    onOnly: { offBad: hosts[2].classList.contains('ix-off-bad'), onBad: hosts[2].classList.contains('ix-on-bad'), offDisplay: getComputedStyle(hosts[2].querySelector('.ix-ctl-off')).display, onDisplay: getComputedStyle(hosts[2].querySelector('.ix-ctl-on')).display },
    offOnlyChecked: (function () { hosts[1].querySelector('input').checked = true; return { onDisplay: getComputedStyle(hosts[1].querySelector('.ix-ctl-on')).display, background: getComputedStyle(hosts[1].querySelector('input')).backgroundColor }; })(),
    onOnlyChecked: (function () { hosts[2].querySelector('input').checked = true; return { onDisplay: getComputedStyle(hosts[2].querySelector('.ix-ctl-on')).display, background: getComputedStyle(hosts[2].querySelector('input')).backgroundColor }; })()
  });
}).catch(function (error) {
  document.getElementById('result').textContent = JSON.stringify({ error: String(error && error.stack || error) });
});
</script>
</body></html>`;

function serve() {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const url = new URL(req.url, 'http://127.0.0.1');
      const file = url.pathname === '/_choice-scale-test.html' ? pagePath : path.join(root, decodeURIComponent(url.pathname));
      if (!file.startsWith(root)) { res.writeHead(403); res.end(); return; }
      fs.readFile(file, (error, data) => {
        if (error) { res.writeHead(404); res.end(); return; }
        const type = file.endsWith('.css') ? 'text/css' : file.endsWith('.js') ? 'text/javascript' : file.endsWith('.png') ? 'image/png' : 'text/html';
        res.writeHead(200, { 'Content-Type': type });
        res.end(data);
      });
    });
    server.listen(0, '127.0.0.1', () => resolve(server));
  });
}

function chromeResult(url) {
  return new Promise((resolve, reject) => {
    const profile = '/tmp/choice-scale-chrome-' + process.pid;
    const chrome = spawn('google-chrome', ['--headless=new', '--disable-gpu', '--no-sandbox', '--remote-debugging-port=0', '--user-data-dir=' + profile, url], { stdio: ['ignore', 'ignore', 'pipe'] });
    let stderr = '';
    let settled = false;
    const timer = setTimeout(() => finish(new Error('timed out\n' + stderr.slice(-800))), 25000);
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
            expression: `new Promise((resolve) => { const read = () => { const node = document.getElementById('result'); const text = node ? node.textContent : ''; if (text && text !== 'pending') resolve(text); else setTimeout(read, 30); }; read(); })`,
          },
        }));
      });
      ws.close();
      return value;
    }
  });
}

(async () => {
  fs.writeFileSync(pngPath, png);
  fs.writeFileSync(pagePath, page);
  const server = await serve();
  let raw = '';
  try {
    const url = `http://127.0.0.1:${server.address().port}/_choice-scale-test.html?preview=1`;
    try {
      raw = await chromeResult(url);
    } catch (error) {
      if (!/Execution context was destroyed|page did not finish|timed out/.test(String(error && error.message || error))) throw error;
      raw = await chromeResult(url);
    }
  } finally {
    server.close();
    fs.unlinkSync(pagePath);
    fs.unlinkSync(pngPath);
  }
  const report = JSON.parse(raw);
  if (report.error) throw new Error(report.error);
  assert.strictEqual(report.plain, true);
  assert.ok(report.autoFont > 40, 'label font ' + report.autoFont);
  assert.strictEqual(report.autoInputFont, report.autoFont);
  assert.ok(Math.abs(report.autoWidth - report.autoFont * 1.2) < 1.5, JSON.stringify(report));
  assert.strictEqual(report.customInputFont, report.customFont);
  assert.ok(Math.abs(report.customWidth - report.customFont * 2.4) < 1.5, JSON.stringify(report));
  assert.strictEqual(report.editorUnit, report.playerUnit);
  assert.ok(Math.abs(report.editorFont - report.playerFont) <= 1, 'classic fonts ' + report.editorFont + ' vs ' + report.playerFont);
  assert.ok(report.editorFont > 24, 'classic font stayed at the browser default: ' + report.editorFont);
  assert.ok(Math.abs(report.editorControl - report.playerControl) <= 2, JSON.stringify(report));
  assert.strictEqual(report.both.offBad, true);
  assert.strictEqual(report.both.onBad, true);
  assert.strictEqual(report.both.offDisplay, 'none');
  assert.notStrictEqual(report.both.background, 'rgba(0, 0, 0, 0)');
  assert.strictEqual(report.offOnly.offBad, true);
  assert.strictEqual(report.offOnly.onBad, false);
  assert.notStrictEqual(report.offOnly.background, 'rgba(0, 0, 0, 0)');
  assert.strictEqual(report.onOnly.offBad, false);
  assert.strictEqual(report.onOnly.onBad, true);
  assert.strictEqual(report.onOnly.offDisplay, 'block');
  assert.strictEqual(report.onOnly.onDisplay, 'none');
  assert.strictEqual(report.offOnlyChecked.onDisplay, 'block');
  assert.strictEqual(report.offOnlyChecked.background, 'rgba(0, 0, 0, 0)');
  assert.strictEqual(report.onOnlyChecked.onDisplay, 'none');
  assert.notStrictEqual(report.onOnlyChecked.background, 'rgba(0, 0, 0, 0)');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
