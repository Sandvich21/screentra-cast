// Saving a ghost row with Tab or Enter, then leaving the fresh blank row,
// must create one record. A removed row's change/blur must not copy its
// values into the next draft.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');
const http = require('http');

const staticRoot = path.join(__dirname, '..', 'static');
const page = `<!doctype html>
<html><head><meta charset="utf-8"></head>
<body>
<pre id="result">pending</pre>
<div id="dt-grid-wrap"></div>
<button id="elsewhere" type="button">elsewhere</button>
<script>window.addEventListener('error', function (event) { var node = document.getElementById('result'); if (node && node.textContent === 'pending') node.textContent = JSON.stringify({ error: String(event.message) + ' @ ' + event.lineno }); });</script>
<script src="/js/data-tables.js"></script>
<script>
(async function () {
  const posts = [];
  let saved = [];
  window.fetch = async function (url, init) {
    const method = (init && init.method) || 'GET';
    if (method === 'POST') {
      const body = JSON.parse(init.body);
      posts.push(body.values);
      saved.unshift({ id: 'rec-' + posts.length, values: body.values, schema_version: 1, verified: true, collected_at: '2026-12-15T14:00:00Z' });
      return new Response(JSON.stringify({ id: 'rec-' + posts.length }), { status: 200, headers: { 'Content-Type': 'application/json' } });
    }
    return new Response(JSON.stringify({ records: saved.slice(), next: null, pii_masked: false }), { status: 200, headers: { 'Content-Type': 'application/json' } });
  };
  const DT = window.DataTables;
  DT.state.current = {
    table: { id: 'people', name: 'People', kind: 'directory', schema_version: 1 },
    fields: [
      { id: 'f-name', key: 'name', label: 'Name', type: 'text', position: 0 },
      { id: 'f-note', key: 'note', label: 'Note', type: 'text', position: 1 },
    ],
  };
  DT.state.selected = new Set();
  function waitFor(pred) {
    const start = Date.now();
    return new Promise(function (resolve, reject) {
      (function tick() {
        if (pred()) resolve();
        else if (Date.now() - start > 4000) reject(new Error('timed out posts=' + posts.length));
        else setTimeout(tick, 15);
      })();
    });
  }
  async function saveThenBlur(key, typeLast) {
    posts.length = 0;
    saved = [];
    DT.state.records = [];
    DT.state.draft = null;
    DT.state.next = null;
    DT._draftBusy = false;
    DT.renderGrid();
    document.querySelector('[data-ghost-key="name"]').click();
    const name = document.querySelector('[data-draft-key="name"]');
    name.focus();
    document.execCommand('insertText', false, key === 'Tab' ? 'ZZ tab row' : 'ZZ enter row');
    const note = document.querySelector('[data-draft-key="note"]');
    note.focus();
    if (typeLast) document.execCommand('insertText', false, 'last');
    note.dispatchEvent(new KeyboardEvent('keydown', { key: key, bubbles: true, cancelable: true }));
    await waitFor(function () {
      return posts.length >= 1 && document.querySelector('[data-record-id]') && document.querySelector('[data-draft-row]');
    });
    const shown = document.querySelector('[data-draft-key="name"]').value;
    document.getElementById('elsewhere').focus();
    await new Promise(function (resolve) { setTimeout(resolve, 250); });
    return {
      key: key,
      typeLast: typeLast,
      count: posts.length,
      values: posts.map(function (row) { return row.name + '|' + (row.note || ''); }),
      shown: shown,
      records: document.querySelectorAll('[data-record-id]').length,
    };
  }
  try {
    const tab = await saveThenBlur('Tab', true);
    const enter = await saveThenBlur('Enter', true);
    const enterBlankLast = await saveThenBlur('Enter', false);
    document.getElementById('result').textContent = JSON.stringify({ tab: tab, enter: enter, enterBlankLast: enterBlankLast });
  } catch (error) {
    document.getElementById('result').textContent = JSON.stringify({ error: String(error && error.stack || error) });
  }
})();
</script>
</body></html>`;

function serve() {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const url = new URL(req.url, 'http://127.0.0.1');
      if (url.pathname === '/draft-test.html') {
        res.writeHead(200, { 'Content-Type': 'text/html' });
        res.end(page);
        return;
      }
      const file = path.join(staticRoot, decodeURIComponent(url.pathname));
      if (!file.startsWith(staticRoot)) { res.writeHead(403); res.end(); return; }
      fs.readFile(file, (error, data) => {
        if (error) { res.writeHead(404); res.end(); return; }
        res.writeHead(200, { 'Content-Type': 'text/javascript' });
        res.end(data);
      });
    });
    server.listen(0, '127.0.0.1', () => resolve(server));
  });
}

function chromeResult(url) {
  return new Promise((resolve, reject) => {
    const profile = '/tmp/data-table-draft-chrome-' + process.pid;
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

function oneRecord(report, label) {
  assert.strictEqual(report.count, 1, label + ' created ' + report.count + ' records: ' + JSON.stringify(report));
  assert.strictEqual(report.records, 1, label + ' grid rows ' + JSON.stringify(report));
  assert.strictEqual(report.shown, '', label + ' fresh draft showed ' + JSON.stringify(report.shown));
}

(async () => {
  const server = await serve();
  let raw = '';
  try {
    raw = await chromeResult(`http://127.0.0.1:${server.address().port}/draft-test.html`);
  } finally {
    server.close();
  }
  const report = JSON.parse(raw);
  if (report.error) throw new Error(report.error);
  oneRecord(report.tab, 'Tab');
  assert.deepStrictEqual(report.tab.values, ['ZZ tab row|last']);
  oneRecord(report.enter, 'Enter');
  assert.deepStrictEqual(report.enter.values, ['ZZ enter row|last']);
  oneRecord(report.enterBlankLast, 'Enter on an untouched last cell');
  assert.deepStrictEqual(report.enterBlankLast.values, ['ZZ enter row|']);
  console.log('data-table-draft.integration.js: ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
