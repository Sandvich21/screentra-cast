#!/usr/bin/env node
'use strict';
// Label mode of the shared widget visual builder: palette, locked canvas,
// clamp to the printable area, and the percent/dot save payload.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const http = require('http');
const { attachPage, launchChrome } = require('./support/chrome-cdp');

const root = path.join(__dirname, '..');
const staticRoot = path.join(root, 'static');

const labelTemplate = {
  layout_id: 'label-visitor',
  name: 'Visitor badge',
  size_id: 'dk-1201',
  rotation: 0,
  table_id: 'visitors',
  monochrome_preview: true,
  widgets: [
    { id: 'title', widget_type: 'text', x: 5, y: 5, w: 90, h: 12, z: 1, props: { text: 'VISITOR', font_size: 22, align: 'center' } },
    { id: 'name', widget_type: 'text', x: 8, y: 22, w: 84, h: 14, z: 2, props: { text: 'Guest name', font_size: 18 } },
  ],
  bindings: [],
};

let lastPatch = null;

function send(res, status, body, type) {
  res.writeHead(status, { 'Content-Type': type || 'application/json' });
  res.end(typeof body === 'string' ? body : JSON.stringify(body));
}

function serve() {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const url = new URL(req.url, 'http://127.0.0.1');
      const p = url.pathname;
      if (p === '/api/setup/status') return send(res, 200, { setup_required: false });
      if (p === '/api/auth/status') return send(res, 200, { authenticated: true, role: 'admin', username: 'fixture-admin', ttl_seconds: 900 });
      if (p === '/api/me') return send(res, 200, { username: 'fixture-admin', role: 'admin', capabilities: [], scopes: [], unrestricted: true });
      if (p === '/api/hall-pass/status') return send(res, 200, { addon_active: false, presets: [] });
      if (p === '/api/template-library') {
        return send(res, 200, { templates: [{ type: 'label', id: labelTemplate.layout_id, name: labelTemplate.name, subtype: 'dk-1201' }] });
      }
      if (p === '/api/widget-presets') return send(res, 200, []);
      if (p === '/api/label-templates/' + labelTemplate.layout_id && req.method === 'PATCH') {
        let raw = '';
        req.on('data', (chunk) => { raw += chunk; });
        req.on('end', () => {
          lastPatch = raw ? JSON.parse(raw) : {};
          send(res, 200, Object.assign({}, labelTemplate, lastPatch));
        });
        return;
      }
      if (p === '/api/label-templates/' + labelTemplate.layout_id) return send(res, 200, labelTemplate);
      if (p === '/api/label-sizes') {
        return send(res, 200, { sizes: [
          { id: 'dk-1201', name: 'Standard address', dk_code: 'DK-1201', printable_w: 306, printable_l: 991, width_mm: 29, length_mm: 90.3 },
          { id: 'dk-1202', name: 'Shipping', dk_code: 'DK-1202', printable_w: 696, printable_l: 1109, width_mm: 62, length_mm: 100 },
        ] });
      }
      if (p === '/api/data/tables') return send(res, 200, { tables: [{ id: 'visitors', name: 'Visitor sign-in' }] });
      if (p === '/api/data/tables/visitors') {
        return send(res, 200, { fields: [{ id: 'f-name', key: 'full_name', label: 'Full name' }] });
      }
      if (p === '/api/layouts' || p === '/api/layout-folders' || p === '/api/layout-sets' || p === '/api/templates') return send(res, 200, []);
      if (p.startsWith('/api/')) return send(res, 200, {});
      let file = path.join(staticRoot, decodeURIComponent(p === '/' ? '/index.html' : p));
      if (!file.startsWith(staticRoot)) { res.writeHead(403); res.end(); return; }
      fs.readFile(file, (error, data) => {
        if (error) { res.writeHead(404); res.end(); return; }
        const type = file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : file.endsWith('.html') ? 'text/html' : 'application/octet-stream';
        res.writeHead(200, { 'Content-Type': type });
        res.end(data);
      });
    });
    server.listen(0, '127.0.0.1', () => resolve(server));
  });
}

async function withPage(origin, fn) {
  const launched = await launchChrome(origin + '/', { timeoutMs: 20000 });
  try {
    const session = await attachPage(launched.port, { urlIncludes: '127.0.0.1', timeoutMs: 15000 });
    await session.send('Runtime.enable');
    await session.send('Page.enable');
    await session.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await session.waitForDocument({ urlIncludes: '127.0.0.1', timeoutMs: 15000 });
    await session.evaluate("localStorage.setItem('signage.adminToken', 'templates-token')");
    await session.navigate(origin + '/', 15000);
    await session.waitForDocument({ urlIncludes: '127.0.0.1', timeoutMs: 15000 });
    const started = Date.now();
    while (Date.now() - started < 15000) {
      const ready = await session.evaluate(`!!(window.App && window.TemplatesPage && document.querySelector('.nav-link[data-page="widget-templates"]') && document.getElementById('auth-login-overlay') && document.getElementById('auth-login-overlay').hidden)`);
      if (ready) break;
      await new Promise((r) => setTimeout(r, 100));
    }
    return await fn(session);
  } finally {
    launched.kill();
  }
}

(async () => {
  const server = await serve();
  const origin = 'http://127.0.0.1:' + server.address().port;
  try {
    await withPage(origin, async (session) => {
      await session.evaluate(`document.querySelector('.nav-link[data-page="widget-templates"]').click()`);
      const waitList = Date.now();
      while (Date.now() - waitList < 8000) {
        const n = await session.evaluate(`document.querySelectorAll('#tpl-page-list .templates-item').length`);
        if (n >= 1) break;
        await new Promise((r) => setTimeout(r, 100));
      }
      await session.evaluate(`document.querySelector('#templates-tabs [data-tab="label"]').click()`);
      await session.evaluate(`document.querySelector('#tpl-page-list .templates-item[data-type="label"]').click()`);
      const waitLabel = Date.now();
      while (Date.now() - waitLabel < 8000) {
        const ready = await session.evaluate(`!!document.querySelector('#tpl-preview .tpl-visual-canvas.tpl-label-canvas')`);
        if (ready) break;
        await new Promise((r) => setTimeout(r, 100));
      }

      const opened = await session.evaluate(`(() => ({
        palette: [...document.querySelectorAll('#tpl-element-palette [data-tpl-add]')].map((b) => b.dataset.tplAdd),
        live: [...document.querySelectorAll('#tpl-element-palette [data-tpl-add]')].some((b) => ['video', 'camera', 'clock', 'button'].includes(b.dataset.tplAdd)),
        canvas: App._normalTemplateCanvasSize(),
        locked: App._tplLockedCanvas,
        resize: !!document.querySelector('#tpl-preview .tpl-canvas-resize-handle'),
        safe: !!document.querySelector('.tpl-label-safe'),
        snapToggle: document.getElementById('templates-label-snap-safe'),
        snapOn: !!(document.getElementById('templates-label-snap-safe') && document.getElementById('templates-label-snap-safe').checked),
        handles: document.querySelectorAll('.tpl-resize-handle').length,
        widgets: App.collectLabelVisualWidgets(),
        scale: App._tplDotScale,
      }))()`);

      assert.deepStrictEqual(opened.palette, ['text', 'image', 'rectangle', 'line', 'code', 'datetime']);
      assert.strictEqual(opened.live, false, 'live and interactive elements stay hidden');
      assert.deepStrictEqual(opened.canvas, { width: 306, height: 991 });
      assert.deepStrictEqual(opened.locked, { width: 306, height: 991 });
      assert.strictEqual(opened.resize, false, 'label canvas has no free resize handle');
      assert.ok(opened.safe, 'printable safe area is shown');
      assert.ok(opened.snapToggle, 'snap to safe area toggle is on the label options bar');
      assert.strictEqual(opened.snapOn, true, 'templates without the setting default snap-to-safe-area on');
      assert.ok(opened.handles >= 8, 'visual builder handles are present');
      assert.ok(opened.scale > 0, 'printable-dot scale is recorded');
      assert.ok(Math.abs(opened.widgets[0].x - 5) < 0.05, 'loaded x stays a percent of the printable canvas');
      assert.strictEqual(opened.widgets[0].props.font_size, 22, 'font_size stays in printer dots');

      await session.evaluate(`(() => { const size = document.getElementById('templates-label-size'); size.value = 'dk-1202'; size.dispatchEvent(new Event('change')); })()`);
      await new Promise((r) => setTimeout(r, 150));
      const resized = await session.evaluate(`(() => ({
        canvas: App._normalTemplateCanvasSize(),
        widgets: App.collectLabelVisualWidgets(),
      }))()`);
      assert.deepStrictEqual(resized.canvas, { width: 696, height: 1109 });
      assert.ok(Math.abs(resized.widgets[0].x - 5) < 0.05 && Math.abs(resized.widgets[0].w - 90) < 0.05, 'size change keeps proportional placement');

      await session.evaluate(`(() => { const rot = document.getElementById('templates-label-rot'); rot.value = '90'; rot.dispatchEvent(new Event('change')); })()`);
      await new Promise((r) => setTimeout(r, 150));
      const rotated = await session.evaluate(`App._normalTemplateCanvasSize()`);
      assert.deepStrictEqual(rotated, { width: 1109, height: 696 });

      await session.evaluate(`(() => {
        const node = document.querySelector('#tpl-preview .tpl-visual-element.selected') || document.querySelector('#tpl-preview .tpl-visual-element');
        const box = node.getBoundingClientRect();
        node.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0, clientX: box.left + 8, clientY: box.top + 8 }));
        document.dispatchEvent(new MouseEvent('mousemove', { bubbles: true, clientX: box.left + 800, clientY: box.top + 800 }));
        document.dispatchEvent(new MouseEvent('mouseup', { bubbles: true }));
      })()`);
      await new Promise((r) => setTimeout(r, 100));
      const clamped = await session.evaluate(`(() => {
        const canvas = App._normalTemplateCanvasSize();
        const el = App._selectedTemplateElement();
        return { canvas, el: el && { x: el.x, y: el.y, width: el.width, height: el.height } };
      })()`);
      assert.ok(clamped.el.x >= 0 && clamped.el.y >= 0, 'drag stays inside the printable origin');
      assert.ok(clamped.el.x + clamped.el.width <= clamped.canvas.width + 0.01, 'drag is clamped to printable width');
      assert.ok(clamped.el.y + clamped.el.height <= clamped.canvas.height + 0.01, 'drag is clamped to printable height');

      await session.evaluate(`(() => {
        const handle = document.querySelector('#tpl-preview .tpl-resize-handle.se');
        const box = handle.getBoundingClientRect();
        handle.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0, clientX: box.left + 2, clientY: box.top + 2 }));
        document.dispatchEvent(new MouseEvent('mousemove', { bubbles: true, clientX: box.left + 900, clientY: box.top + 900 }));
        document.dispatchEvent(new MouseEvent('mouseup', { bubbles: true }));
      })()`);
      await new Promise((r) => setTimeout(r, 100));
      const resizedEl = await session.evaluate(`(() => {
        const canvas = App._normalTemplateCanvasSize();
        const el = App._selectedTemplateElement();
        return { canvas, el: el && { x: el.x, y: el.y, width: el.width, height: el.height } };
      })()`);
      assert.ok(resizedEl.el.x + resizedEl.el.width <= resizedEl.canvas.width + 0.01, 'resize is clamped to printable width');
      assert.ok(resizedEl.el.y + resizedEl.el.height <= resizedEl.canvas.height + 0.01, 'resize is clamped to printable height');

      await session.evaluate(`(() => { const snap = document.getElementById('templates-label-snap-safe'); snap.checked = false; snap.dispatchEvent(new Event('change')); })()`);
      await session.evaluate(`document.getElementById('tpl-page-save').click()`);
      const waitSave = Date.now();
      while (Date.now() - waitSave < 4000 && !lastPatch) {
        await new Promise((r) => setTimeout(r, 50));
      }
      assert.ok(lastPatch, 'save sends a PATCH payload');
      assert.strictEqual(lastPatch.size_id, 'dk-1202');
      assert.strictEqual(Number(lastPatch.rotation), 90);
      assert.strictEqual(lastPatch.options && lastPatch.options.snap_to_safe_area, false, 'toggle persists on the label template options');
      assert.ok(Array.isArray(lastPatch.widgets) && lastPatch.widgets.length >= 1);
      const saved = lastPatch.widgets[0];
      assert.ok(saved.w > 0 && saved.w <= 100 && saved.h > 0 && saved.h <= 100, 'saved geometry is percent of the printable canvas');
      assert.ok(saved.x >= 0 && saved.y >= 0, 'saved origin stays on the printable canvas');
      assert.strictEqual(typeof saved.props.font_size, 'number');
      assert.ok(saved.props.font_size >= 8, 'saved font_size stays in printer dots');
    });
  } finally {
    server.close();
  }
  console.log('label-visual-editor.integration.js ok');
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
