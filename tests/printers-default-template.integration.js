#!/usr/bin/env node
// Default template on Printers → Settings auto-saves without closing the panel.
'use strict';

const assert = require('assert');
const fs = require('fs');
const path = require('path');
const http = require('http');
const { chromeResult } = require('./support/chrome-cdp');

const staticRoot = path.join(__dirname, '..', 'static');
const page = `<!doctype html>
<html><head><meta charset="utf-8"></head>
<body>
<div id="printers-root"></div>
<pre id="result">pending</pre>
<script>window.addEventListener('error', function (event) { var node = document.getElementById('result'); if (node && node.textContent === 'pending') node.textContent = JSON.stringify({ error: String(event.message) + ' @ ' + event.filename + ':' + event.lineno }); });</script>
<script src="/js/printers-admin.js"></script>
<script>
(async function () {
  const patches = [];
  let failNext = false;
  let delayMs = 0;
  const printer = {
    id: 'printer-1', client_id: 'kiosk-1', client_name: 'Front desk', model: 'QL-800', serial: 'SER1',
    connection: 'usb', status: 'ready', detected_size_id: 'dk-1201', effective_size_id: 'dk-1201',
    override_size_id: null, auto_cut: true, cut_every: 1, default_template_id: null, scale_to_fit: false,
    enabled: true, last_seen: '2026-12-30T19:00:00Z', last_print_result: null, editor_lite_hint: false,
    recent_jobs: []
  };
  window.fetch = async function (url, init) {
    const method = (init && init.method) || 'GET';
    const href = String(url);
    if (method === 'GET' && href.indexOf('/api/printers/discovered') === 0) {
      return new Response(JSON.stringify({ clients: {} }), { status: 200, headers: { 'Content-Type': 'application/json' } });
    }
    if (method === 'GET' && href.indexOf('/api/printers/printer-1') === 0) {
      return new Response(JSON.stringify(printer), { status: 200, headers: { 'Content-Type': 'application/json' } });
    }
    if (method === 'GET' && href.indexOf('/api/printers') === 0) {
      return new Response(JSON.stringify({ printers: [printer] }), { status: 200, headers: { 'Content-Type': 'application/json' } });
    }
    if (method === 'GET' && href.indexOf('/api/label-sizes') === 0) {
      return new Response(JSON.stringify({ sizes: [{ id: 'dk-1201', name: 'Standard address', dk_code: 'DK-1201', verified: true }] }), { status: 200, headers: { 'Content-Type': 'application/json' } });
    }
    if (method === 'GET' && href.indexOf('/api/print-settings') === 0) {
      return new Response(JSON.stringify({ image_retain_hours: 0, history_retain_days: 30 }), { status: 200, headers: { 'Content-Type': 'application/json' } });
    }
    if (method === 'GET' && href.indexOf('/api/label-templates') === 0) {
      return new Response(JSON.stringify({ templates: [
        { layout_id: 'tpl-a', name: 'Visitor badge' },
        { layout_id: 'tpl-b', name: 'QL-800 Test Label' }
      ] }), { status: 200, headers: { 'Content-Type': 'application/json' } });
    }
    if (method === 'PATCH' && href.indexOf('/api/printers/printer-1') === 0) {
      const body = JSON.parse(init.body);
      patches.push(body);
      const wait = delayMs;
      const shouldFail = failNext;
      failNext = false;
      if (wait) await new Promise((resolve) => setTimeout(resolve, wait));
      if (shouldFail) {
        return new Response(JSON.stringify({ error: 'save failed' }), { status: 500, headers: { 'Content-Type': 'application/json' } });
      }
      if (Object.prototype.hasOwnProperty.call(body, 'default_template_id') && Object.keys(body).length === 1) {
        printer.default_template_id = body.default_template_id;
      }
      return new Response(JSON.stringify(printer), { status: 200, headers: { 'Content-Type': 'application/json' } });
    }
    return new Response(JSON.stringify({ error: 'unexpected ' + method + ' ' + href }), { status: 404, headers: { 'Content-Type': 'application/json' } });
  };

  function waitFor(pred, label) {
    const start = Date.now();
    return new Promise(function (resolve, reject) {
      (function tick() {
        if (pred()) resolve();
        else if (Date.now() - start > 4000) reject(new Error('timed out ' + label));
        else setTimeout(tick, 15);
      })();
    });
  }

  try {
    await window.PrintersAdmin.load();
    await waitFor(() => document.querySelector('[data-open="printer-1"]'), 'printer row');
    document.querySelector('[data-open="printer-1"]').click();
    await waitFor(() => document.getElementById('pr-template'), 'settings panel');

    document.getElementById('pr-enabled').checked = false;
    document.getElementById('pr-cut-every').value = '3';
    const panelBefore = document.getElementById('pr-detail').innerHTML;
    const select = document.getElementById('pr-template');
    select.value = 'tpl-a';
    select.dispatchEvent(new Event('change'));
    await waitFor(() => document.getElementById('pr-template-status').textContent === 'Saved', 'saved status');

    const afterSave = {
      panelOpen: !!document.getElementById('pr-save'),
      enabledUnsaved: document.getElementById('pr-enabled').checked === false,
      cutEveryUnsaved: document.getElementById('pr-cut-every').value === '3',
      selected: document.getElementById('pr-template').value,
      status: document.getElementById('pr-template-status').textContent,
      patch: patches[patches.length - 1],
      patchCount: patches.length,
      panelRewritten: document.getElementById('pr-detail').innerHTML !== panelBefore && !document.getElementById('pr-template')
    };

    failNext = true;
    select.value = 'tpl-b';
    select.dispatchEvent(new Event('change'));
    await waitFor(() => document.getElementById('pr-template-status').textContent === 'save failed', 'error status');
    const afterError = {
      selected: document.getElementById('pr-template').value,
      status: document.getElementById('pr-template-status').textContent,
      panelOpen: !!document.getElementById('pr-template'),
      enabledUnsaved: document.getElementById('pr-enabled').checked === false
    };

    delayMs = 180;
    select.value = 'tpl-b';
    select.dispatchEvent(new Event('change'));
    await waitFor(() => patches.length >= 3, 'slow patch started');
    delayMs = 0;
    select.value = '';
    select.dispatchEvent(new Event('change'));
    await waitFor(() => document.getElementById('pr-template-status').textContent === 'Saved' && document.getElementById('pr-template').value === '', 'latest save');
    await new Promise((resolve) => setTimeout(resolve, 250));
    const afterStale = {
      selected: document.getElementById('pr-template').value,
      status: document.getElementById('pr-template-status').textContent,
      lastPatch: patches[patches.length - 1],
      panelOpen: !!document.getElementById('pr-save')
    };

    document.getElementById('result').textContent = JSON.stringify({ afterSave, afterError, afterStale, patches });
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
      if (url.pathname === '/printers-default-template.html') {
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

(async () => {
  const printers = fs.readFileSync(path.join(staticRoot, 'js/printers-admin.js'), 'utf8');
  assert(printers.includes('pr-template-status'), 'status indicator');
  assert(printers.includes('default_template_id: next || null'), 'PATCH only default_template_id');

  const server = await serve();
  let raw = '';
  try {
    raw = await chromeResult(`http://127.0.0.1:${server.address().port}/printers-default-template.html`, {
      profile: '/tmp/printers-default-template-chrome-' + process.pid,
      urlIncludes: 'printers-default-template.html',
      timeoutMs: 25000,
    });
  } finally {
    server.close();
  }
  const report = JSON.parse(raw);
  if (report.error) throw new Error(report.error);

  assert.strictEqual(report.afterSave.panelOpen, true, 'settings panel stays open after auto-save');
  assert.strictEqual(report.afterSave.enabledUnsaved, true, 'unsaved Enabled edit is kept');
  assert.strictEqual(report.afterSave.cutEveryUnsaved, true, 'unsaved Cut every edit is kept');
  assert.strictEqual(report.afterSave.selected, 'tpl-a');
  assert.strictEqual(report.afterSave.status, 'Saved');
  assert.deepStrictEqual(report.afterSave.patch, { default_template_id: 'tpl-a' });
  assert.strictEqual(report.afterSave.patchCount, 1);

  assert.strictEqual(report.afterError.selected, 'tpl-a', 'failed save reverts the select');
  assert.strictEqual(report.afterError.status, 'save failed');
  assert.strictEqual(report.afterError.panelOpen, true);
  assert.strictEqual(report.afterError.enabledUnsaved, true);

  assert.strictEqual(report.afterStale.selected, '', 'stale response must not overwrite the later choice');
  assert.strictEqual(report.afterStale.status, 'Saved');
  assert.deepStrictEqual(report.afterStale.lastPatch, { default_template_id: null });
  assert.strictEqual(report.afterStale.panelOpen, true);

  console.log('printers-default-template.integration.js ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
