#!/usr/bin/env node
'use strict';
// Editing an inspector field must keep open accordion sections, scroll, and focus.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const http = require('http');
const vm = require('vm');
const { attachPage, launchChrome } = require('./support/chrome-cdp');

const root = path.join(__dirname, '..');
const staticRoot = path.join(root, 'static');

const layout = {
  id: 'lay-line',
  name: 'Lobby divider',
  width: 1920,
  height: 1080,
  widgets: [
    {
      id: 'shape-line',
      type: 'rectangle',
      widget_type: 'rectangle',
      x: 10,
      y: 40,
      w: 80,
      h: 6,
      z: 1,
      props: { color: '#ffffff', shape_mode: 'line', shape: 'line', line_thickness: 3, line_orientation: 'horizontal', opacity: 100 },
    },
  ],
};

const labelTemplate = {
  layout_id: 'label-line',
  name: 'Line badge',
  size_id: 'dk-1201',
  rotation: 0,
  table_id: '',
  widgets: [
    {
      id: 'line-1',
      widget_type: 'rectangle',
      x: 10,
      y: 40,
      w: 80,
      h: 8,
      z: 1,
      props: { shape_mode: 'line', shape: 'line', line_orientation: 'horizontal', line_thickness: 3, color: '#000000' },
    },
  ],
  bindings: [],
};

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
      if (p === '/api/label-templates/' + labelTemplate.layout_id) return send(res, 200, labelTemplate);
      if (p === '/api/label-sizes') {
        return send(res, 200, { sizes: [
          { id: 'dk-1201', name: 'Standard address', dk_code: 'DK-1201', printable_w: 306, printable_l: 991, width_mm: 29, length_mm: 90.3, color: 'black', prints_color: false },
        ] });
      }
      if (p === '/api/layouts') return send(res, 200, [layout]);
      if (p === '/api/layouts/' + layout.id + '/edit' || p === '/api/layouts/' + layout.id) return send(res, 200, layout);
      if (p === '/api/layouts/' + layout.id && req.method === 'PUT') return send(res, 200, layout);
      if (p === '/api/layout-folders' || p === '/api/layout-sets' || p === '/api/templates' || p === '/api/data/tables') {
        return send(res, 200, p === '/api/data/tables' ? { tables: [] } : []);
      }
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
      const ready = await session.evaluate(`!!(window.App && window.Editor && window.TemplatesPage && document.getElementById('auth-login-overlay') && document.getElementById('auth-login-overlay').hidden)`);
      if (ready) break;
      await new Promise((r) => setTimeout(r, 100));
    }
    return await fn(session);
  } finally {
    launched.kill();
  }
}

(async () => {
  const schemaSrc = fs.readFileSync(path.join(root, 'static/js/inspector-schema.js'), 'utf8');
  const schemaBox = { window: {}, console, localStorage: { getItem() { return null; }, setItem() {} } };
  schemaBox.globalThis = schemaBox;
  vm.createContext(schemaBox);
  vm.runInContext(schemaSrc, schemaBox);
  assert.strictEqual(typeof schemaBox.window.InspectorSchema.captureUi, 'function');
  assert.strictEqual(typeof schemaBox.window.InspectorSchema.restoreUi, 'function');

  const editorSrc = fs.readFileSync(path.join(root, 'static/js/editor.js'), 'utf8');
  const appSrc = fs.readFileSync(path.join(root, 'static/js/app.js'), 'utf8');
  const hostSrc = fs.readFileSync(path.join(root, 'static/js/canvas-host.js'), 'utf8');
  const templatesSrc = fs.readFileSync(path.join(root, 'static/js/templates-page.js'), 'utf8');
  assert.ok(editorSrc.includes('InspectorSchema.captureUi'), 'layout editor snapshots inspector UI');
  assert.ok(editorSrc.includes('InspectorSchema.restoreUi'), 'layout editor restores inspector UI');
  assert.ok(appSrc.includes('captureUi'), 'visual builder snapshots inspector UI');
  assert.ok(appSrc.includes('_tplInspectorSame'), 'visual builder keeps sections on property edits');
  assert.ok(hostSrc.includes('captureUi'), 'canvas host snapshots inspector UI');
  assert.ok(templatesSrc.includes('captureUi'), 'templates inspector snapshots UI');

  const server = await serve();
  const origin = 'http://127.0.0.1:' + server.address().port;
  try {
    await withPage(origin, async (session) => {
      await session.evaluate(`document.querySelector('.nav-link[data-page="editor"]').click()`);
      const waitEditor = Date.now();
      while (Date.now() - waitEditor < 8000) {
        const ready = await session.evaluate(`!!(window.Editor && Editor.currentLayout && Editor.currentLayout.id === 'lay-line')`);
        if (ready) break;
        await new Promise((r) => setTimeout(r, 100));
      }
      const layoutReady = await session.evaluate(`!!(Editor.currentLayout && Editor.currentLayout.id === 'lay-line')`);
      assert.ok(layoutReady, 'layout editor opened the fixture layout');
      await new Promise((r) => setTimeout(r, 250));

      await session.evaluate(`(() => {
        const w = Editor.currentLayout.widgets.find((item) => item.id === 'shape-line');
        Editor.selectedWidget = w;
        Editor.selectedWidgetId = w.id;
        Editor.selectedWidgetIds = [w.id];
        Editor.paneMode = 'widget';
        Editor.renderCanvas();
        Editor.renderProps();
      })()`);

      const afterThickness = await session.evaluate(`(() => {
        const props = document.getElementById('interactive-props-content');
        const position = props.querySelector('[data-section="position"]');
        const content = props.querySelector('[data-section="content"]');
        const data = props.querySelector('[data-section="data"]');
        if (content) content.open = true;
        if (data) data.open = false;
        if (position) position.open = true;
        const input = props.querySelector('[data-prop="line_thickness"]');
        input.focus();
        input.value = '9';
        input.dispatchEvent(new Event('input', { bubbles: true }));
        props.scrollTop = 40;
        Editor.renderProps();
        const again = document.getElementById('interactive-props-content');
        const thickness = again.querySelector('[data-prop="line_thickness"]');
        return {
          positionOpen: !!(again.querySelector('[data-section="position"]') || {}).open,
          contentOpen: !!(again.querySelector('[data-section="content"]') || {}).open,
          dataOpen: !!(again.querySelector('[data-section="data"]') || {}).open,
          thickness: thickness && thickness.value,
          focused: document.activeElement === thickness,
          stored: Editor.currentLayout.widgets[0].props.line_thickness,
        };
      })()`);
      assert.strictEqual(String(afterThickness.stored), '9', 'thickness change applies');
      assert.strictEqual(afterThickness.contentOpen, true, 'layout editor keeps Content open after re-render');
      assert.strictEqual(afterThickness.positionOpen, true, 'layout editor keeps Position open after re-render');
      assert.strictEqual(afterThickness.dataOpen, false, 'layout editor keeps Data closed after re-render');
      assert.strictEqual(afterThickness.focused, true, 'layout editor restores thickness focus');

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

      const labelState = await session.evaluate(`(() => {
        const node = document.querySelector('#tpl-preview .tpl-visual-element');
        if (node) node.click();
        const shape = document.getElementById('tpl-shape-section');
        const position = document.getElementById('tpl-position-section');
        if (position) position.open = false;
        if (shape) shape.open = true;
        const input = document.querySelector('#tpl-shape-props [data-tpl-prop="line_thickness"]');
        if (!input) return { missing: true };
        input.focus();
        input.value = '11';
        input.dispatchEvent(new Event('change', { bubbles: true }));
        const again = document.querySelector('#tpl-shape-props [data-tpl-prop="line_thickness"]');
        return {
          missing: false,
          shapeOpen: !!document.getElementById('tpl-shape-section').open,
          positionOpen: !!document.getElementById('tpl-position-section').open,
          thickness: again && again.value,
          focused: document.activeElement === again,
          stored: App._selectedTemplateElement() && App._selectedTemplateElement().props.line_thickness,
        };
      })()`);
      assert.ok(!labelState.missing, 'label inspector shows line thickness');
      assert.strictEqual(Number(labelState.stored), 11, 'label thickness change applies');
      assert.strictEqual(labelState.shapeOpen, true, 'label editor keeps Shape open after thickness edit');
      assert.strictEqual(labelState.positionOpen, false, 'label editor does not jump back to Position & Size');
      assert.strictEqual(labelState.focused, true, 'label editor restores thickness focus');
    });
  } finally {
    server.close();
  }
  console.log('inspector-section-preserve.integration.js ok');
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
