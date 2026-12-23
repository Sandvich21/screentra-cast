// Data-table Appearance opacity fades backgrounds, headers, rows, and borders
// while header, cell, status, and editor text stay fully opaque in the editor
// preview and the kiosk player.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const http = require('http');
const { chromeResult } = require('./support/chrome-cdp');

const staticRoot = path.join(__dirname, '..', 'static');
const page = `<!doctype html>
<html><head><meta charset="utf-8">
<link rel="stylesheet" href="/css/interactive-widgets.css">
<style>
  html, body { margin: 0; background: #111; }
  #editor-host, #player-host, #status-host { width: 420px; height: 220px; margin: 8px; }
</style>
</head>
<body>
<pre id="result">pending</pre>
<div id="editor-host"></div>
<div id="player-host"></div>
<div id="status-host"></div>
<script>window.addEventListener('error', function (event) { var node = document.getElementById('result'); if (node && node.textContent === 'pending') node.textContent = JSON.stringify({ error: String(event.message) + ' @ ' + event.lineno }); });</script>
<script src="/js/player.js"></script>
<script src="/js/editor.js"></script>
<script>
(function () {
  function parseColor(value) {
    var raw = String(value || '').trim();
    var m = raw.match(/^rgba?\\(\\s*([\\d.]+)\\s*,\\s*([\\d.]+)\\s*,\\s*([\\d.]+)(?:\\s*,\\s*([\\d.]+))?\\s*\\)$/i);
    if (!m) return { raw: raw, a: raw === 'transparent' ? 0 : 1 };
    return { raw: raw, r: Number(m[1]), g: Number(m[2]), b: Number(m[3]), a: m[4] == null ? 1 : Number(m[4]) };
  }
  function opacityChain(el) {
    var opacity = 1;
    var node = el;
    while (node && node.nodeType === 1) {
      opacity *= Number(getComputedStyle(node).opacity);
      if (node.classList && node.classList.contains('sc-sheet')) break;
      node = node.parentElement;
    }
    return opacity;
  }
  function sample(root) {
    var sheet = root.classList && root.classList.contains('sc-sheet') ? root : root.querySelector('.sc-sheet');
    var header = sheet.querySelector('th');
    var odd = sheet.querySelector('tbody tr:nth-child(odd) td');
    var even = sheet.querySelector('tbody tr:nth-child(even) td');
    var empty = sheet.querySelector('.sc-sheet-empty');
    var editor = sheet.querySelector('.sc-sheet-editor');
    var sheetStyle = getComputedStyle(sheet);
    var headerStyle = header ? getComputedStyle(header) : null;
    var oddStyle = odd ? getComputedStyle(odd) : null;
    var evenStyle = even ? getComputedStyle(even) : null;
    var textNode = editor || odd || header || sheet;
    var textStyle = getComputedStyle(textNode);
    return {
      sheetOpacity: Number(sheetStyle.opacity),
      textOpacity: opacityChain(textNode),
      headerOpacity: header ? opacityChain(header) : 1,
      editorOpacity: editor ? opacityChain(editor) : 1,
      emptyOpacity: empty ? opacityChain(empty) : 1,
      textAlpha: parseColor(textStyle.color).a,
      headerTextAlpha: headerStyle ? parseColor(headerStyle.color).a : 1,
      sheetBg: parseColor(sheetStyle.backgroundColor),
      headerBg: headerStyle ? parseColor(headerStyle.backgroundColor) : null,
      oddBg: oddStyle ? parseColor(oddStyle.backgroundColor) : null,
      evenBg: evenStyle ? parseColor(evenStyle.backgroundColor) : null,
      border: parseColor(sheetStyle.borderTopColor),
      headerBorder: headerStyle ? parseColor(headerStyle.borderTopColor) : null,
      editorBg: editor ? parseColor(getComputedStyle(editor).backgroundColor) : null,
      statusText: sheet.classList.contains('sc-sheet-status') ? sheet.textContent : '',
    };
  }
  try {
    var props = {
      background: '#112233',
      header_background: '#445566',
      header_color: '#f8fafc',
      zebra_color: '#1e293b',
      border_color: '#94a3b8',
      color: '#e2e8f0',
      opacity: 40,
      editable: true,
    };
    document.getElementById('editor-host').innerHTML = Editor.layoutWidgetInner({
      id: 'sheet-editor', type: 'data-table-display', props: props,
    });

    var playerWrap = document.createElement('div');
    playerWrap.innerHTML = buildWidgetHTML({
      id: 'sheet-player', widget_type: 'data-table-display', _layout_id: 'layout-1', props: props,
    });
    document.getElementById('player-host').appendChild(playerWrap.firstElementChild);
    var playerNode = document.querySelector('#player-host [data-table-display-widget]');
    var data = {
      columns: ['Asset', 'Room'],
      rows: [['Projector A', 'Lab 1'], ['Camera B', 'Lab 2']],
      raw_rows: [['Projector A', 'Lab 1'], ['Camera B', 'Lab 2']],
      record_ids: ['rec-1', 'rec-2'],
      row_versions: ['t1', 't2'],
      edit_fields: [
        { key: 'asset', label: 'Asset', type: 'text' },
        { key: 'room', label: 'Room', type: 'text' },
      ],
      editable_columns: ['room'],
    };
    playerNode.dataset.tableDisplayEditable = '1';
    playerNode.dataset.tableDisplayLayout = 'layout-1';
    playerNode.dataset.tableDisplayWidget = 'sheet-player';
    ripleyRenderDataTable(playerNode, data.columns, data.rows, data, 'player', 'client-1');
    var editable = playerNode.querySelector('.sc-sheet-cell-editable');
    if (editable) editable.click();
    var editorControl = playerNode.querySelector('.sc-sheet-editor');
    if (editorControl) {
      editorControl.dispatchEvent(new Event('focus'));
      editorControl.focus();
    }

    var statusWrap = document.createElement('div');
    statusWrap.innerHTML = buildWidgetHTML({
      id: 'sheet-status', widget_type: 'data-table-display', _layout_id: 'layout-1', props: props,
    });
    document.getElementById('status-host').appendChild(statusWrap.firstElementChild);
    var statusNode = document.querySelector('#status-host [data-table-display-widget]');

    var emptyWrap = document.createElement('div');
    emptyWrap.innerHTML = buildWidgetHTML({
      id: 'sheet-empty', widget_type: 'data-table-display', _layout_id: 'layout-1',
      props: Object.assign({}, props, { editable: false }),
    });
    document.body.appendChild(emptyWrap.firstElementChild);
    var emptyNode = document.querySelector('[data-table-display-widget="sheet-empty"]');
    ripleyRenderDataTable(emptyNode, ['Asset'], [], { columns: ['Asset'], rows: [] }, 'preview', '');

    document.getElementById('result').textContent = JSON.stringify({
      editor: sample(document.getElementById('editor-host')),
      player: sample(playerNode),
      status: sample(statusNode),
      empty: sample(emptyNode),
    });
  } catch (error) {
    document.getElementById('result').textContent = JSON.stringify({ error: String(error && error.message || error) });
  }
})();
</script>
</body></html>`;

function serve() {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const url = new URL(req.url, 'http://127.0.0.1');
      if (url.pathname === '/opacity-test.html') {
        res.writeHead(200, { 'Content-Type': 'text/html' });
        res.end(page);
        return;
      }
      const file = path.join(staticRoot, decodeURIComponent(url.pathname));
      if (!file.startsWith(staticRoot)) { res.writeHead(403); res.end(); return; }
      fs.readFile(file, (error, data) => {
        if (error) { res.writeHead(404); res.end(); return; }
        const ext = path.extname(file);
        const type = ext === '.css' ? 'text/css' : 'text/javascript';
        res.writeHead(200, { 'Content-Type': type });
        res.end(data);
      });
    });
    server.listen(0, '127.0.0.1', () => resolve(server));
  });
}

function near(actual, expected, label) {
  assert.ok(Math.abs(Number(actual) - expected) < 0.03, label + ' expected ~' + expected + ' got ' + actual);
}

function assertFadedSheet(report, label, options) {
  const opts = options || {};
  assert.ok(report, label + ' missing sample');
  near(report.sheetOpacity, 1, label + ' sheet opacity');
  near(report.textOpacity, 1, label + ' text opacity');
  near(report.headerOpacity, 1, label + ' header opacity');
  near(report.editorOpacity, 1, label + ' editor opacity');
  near(report.emptyOpacity, 1, label + ' empty opacity');
  near(report.textAlpha, 1, label + ' text alpha');
  near(report.headerTextAlpha, 1, label + ' header text alpha');
  near(report.sheetBg.a, 0.4, label + ' sheet background alpha');
  near(report.border.a, 0.4, label + ' outer border alpha');
  if (opts.table) {
    near(report.headerBg.a, 0.4, label + ' header background alpha');
    near(report.oddBg.a, 0.4, label + ' odd row background alpha');
    near(report.evenBg.a, 0.4, label + ' even row background alpha');
    near(report.headerBorder.a, 0.4, label + ' gridline alpha');
  }
  if (opts.editor) {
    assert.ok(report.editorBg, label + ' editor background missing');
    near(report.editorBg.a, 0.4, label + ' focused editor background alpha');
  }
}

(async () => {
  const server = await serve();
  let raw = '';
  try {
    raw = await chromeResult(`http://127.0.0.1:${server.address().port}/opacity-test.html?preview=1`, {
      profile: '/tmp/data-table-opacity-chrome-' + process.pid,
      urlIncludes: 'opacity-test.html',
      timeoutMs: 25000,
    });
  } finally {
    server.close();
  }
  const report = JSON.parse(raw);
  if (report.error) throw new Error(report.error);
  assertFadedSheet(report.editor, 'editor preview', { table: true });
  assertFadedSheet(report.player, 'player', { table: true, editor: true });
  assertFadedSheet(report.status, 'status', { table: false });
  assert.match(report.status.statusText, /Table data requires a server connection/);
  assertFadedSheet(report.empty, 'empty', { table: false });
  near(report.empty.oddBg.a, 0.4, 'empty row background alpha');
  console.log('data-table-opacity.integration.js: ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
