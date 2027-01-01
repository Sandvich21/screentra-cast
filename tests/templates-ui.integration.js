#!/usr/bin/env node
'use strict';
// Templates page: widget visual builder, layout-page canvas, and label maker
// must render without console errors and keep key controls working.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const http = require('http');
const { attachPage, launchChrome } = require('./support/chrome-cdp');

const root = path.join(__dirname, '..');
const staticRoot = path.join(root, 'static');

const widgetPreset = {
  id: 'default-weather-simple-rows',
  name: 'Weather Simple Rows',
  widget_type: 'weather',
  is_builtin: true,
  props_json: JSON.stringify({
    template_width: 500,
    template_height: 250,
    template_elements: [
      { id: 'bg', type: 'rectangle', x: 10, y: 10, width: 480, height: 230, z: 0, props: { color: '#1e293b' } },
      { id: 'icon', type: 'variable_icon', x: 20, y: 40, width: 80, height: 80, z: 1, props: { label: 'Weather Icon' } },
      { id: 'temp', type: 'variable_text', x: 120, y: 50, width: 200, height: 60, z: 2, props: { default_text: '72°', label: 'Temp' } },
    ],
  }),
  assets: [],
};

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

const pageTemplate = {
  id: 'lobby-welcome',
  name: 'Lobby welcome',
  canvas_orientation: 'landscape',
  interactive: false,
  widgets: [
    { id: 'title', type: 'text', widget_type: 'text', x: 8, y: 10, w: 80, h: 16, z: 1, props: { text: 'Welcome' } },
    { id: 'clock', type: 'clock', widget_type: 'clock', x: 70, y: 8, w: 22, h: 10, z: 2, props: {} },
  ],
};

function send(res, status, body, type) {
  res.writeHead(status, { 'Content-Type': type || 'application/json' });
  res.end(typeof body === 'string' ? body : JSON.stringify(body));
}

function serve(hallPassOn) {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const url = new URL(req.url, 'http://127.0.0.1');
      const p = url.pathname;
      if (p === '/api/setup/status') return send(res, 200, { setup_required: false });
      if (p === '/api/auth/status') return send(res, 200, { authenticated: true, role: 'admin', username: 'fixture-admin', ttl_seconds: 900 });
      if (p === '/api/me') return send(res, 200, { username: 'fixture-admin', role: 'admin', capabilities: [], scopes: [], unrestricted: true });
      if (p === '/api/hall-pass/status') return send(res, 200, { addon_active: !!hallPassOn, presets: [{ id: 'santek_se0420c1', label: 'Santek EZ Sign 4.2" B/W (SE0420C1)', width: 400, height: 300, color_mode: 'bw' }] });
      if (p === '/api/template-library') {
        const templates = [
          { type: 'widget', id: widgetPreset.id, name: widgetPreset.name, subtype: 'weather' },
          { type: 'page', id: pageTemplate.id, name: pageTemplate.name, subtype: 'page' },
          { type: 'label', id: labelTemplate.layout_id, name: labelTemplate.name, subtype: 'dk-1201' },
        ];
        if (hallPassOn) templates.push({ type: 'hall_pass', id: 'hp-1', name: 'Hall badge', subtype: 'santek_se0420c1' });
        return send(res, 200, { templates });
      }
      if (p === '/api/widget-presets') return send(res, 200, [{ id: widgetPreset.id, name: widgetPreset.name, widget_type: 'weather' }]);
      if (p === '/api/widget-presets/' + widgetPreset.id) return send(res, 200, widgetPreset);
      if (p === '/api/templates') return send(res, 200, [{ id: pageTemplate.id, name: pageTemplate.name }]);
      if (p === '/api/templates/' + pageTemplate.id) return send(res, 200, pageTemplate);
      if (p === '/api/label-templates' && req.method === 'POST') {
        return send(res, 201, { layout_id: 'label-new', name: 'New label', size_id: 'dk-1201', widgets: [{ id: 'title-new', widget_type: 'text', x: 5, y: 5, w: 90, h: 12, z: 1, props: { text: 'VISITOR', font_size: 22, align: 'center' } }], bindings: [] });
      }
      if (p === '/api/label-templates') return send(res, 200, { templates: [{ layout_id: labelTemplate.layout_id, name: labelTemplate.name, size_id: 'dk-1201' }] });
      if (p === '/api/label-templates/' + labelTemplate.layout_id) return send(res, 200, labelTemplate);
      if (p === '/api/label-sizes') {
        return send(res, 200, { sizes: [
          { id: 'dk-1201', name: 'Standard address', dk_code: 'DK-1201', printable_w: 306, printable_l: 991, width_mm: 29, length_mm: 90.3 },
          { id: 'dk-1202', name: 'Shipping', dk_code: 'DK-1202', printable_w: 696, printable_l: 1109, width_mm: 62, length_mm: 100 },
        ] });
      }
      if (p === '/api/data/tables') return send(res, 200, { tables: [{ id: 'visitors', name: 'Visitor sign-in' }] });
      if (p === '/api/data/tables/visitors') {
        return send(res, 200, { fields: [
          { id: 'f-name', key: 'full_name', label: 'Full name' },
          { id: 'f-company', key: 'company', label: 'Company' },
        ] });
      }
      if (p === '/api/label-templates/label-new') {
        return send(res, 200, { layout_id: 'label-new', name: 'New label', size_id: 'dk-1201', rotation: 0, table_id: null, widgets: [{ id: 'title-new', widget_type: 'text', x: 5, y: 5, w: 90, h: 12, z: 1, props: { text: 'VISITOR', font_size: 22, align: 'center' } }], bindings: [] });
      }
      if (p === '/api/layouts' || p === '/api/layout-folders' || p === '/api/layout-sets' || p === '/api/templates') {
        if (p === '/api/templates') return send(res, 200, [{ id: pageTemplate.id, name: pageTemplate.name }]);
        return send(res, 200, []);
      }
      if (p === '/api/hall-pass/templates/hp-1') {
        return send(res, 200, { id: 'hp-1', name: 'Hall badge', preset: 'santek_se0420c1', width: 400, height: 300, color_mode: 'bw', widgets: [{ id: 'who', widget_type: 'text', x: 8, y: 10, w: 80, h: 16, z: 1, props: { text: 'Student' } }], idle_widgets: [] });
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
  const errors = [];
  try {
    const session = await attachPage(launched.port, { urlIncludes: '127.0.0.1', timeoutMs: 15000 });
    await session.send('Runtime.enable');
    await session.send('Page.enable');
    let collectErrors = false;
    session.onMessage((msg) => {
      if (!collectErrors) return;
      if (msg.method === 'Runtime.exceptionThrown') {
        const d = msg.params.exceptionDetails || {};
        errors.push((d.exception && d.exception.description) || d.text || 'exception');
      }
      if (msg.method === 'Runtime.consoleAPICalled' && msg.params.type === 'error') {
        errors.push((msg.params.args || []).map((a) => a.value || a.description || '').join(' '));
      }
    });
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
    const readyEditor = Date.now();
    while (Date.now() - readyEditor < 10000) {
      const ready = await session.evaluate(`!!(window.Editor && Editor.el && Editor.el.approvalStatus)`);
      if (ready) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    collectErrors = true;
    const result = await fn(session);
    return { result, errors };
  } finally {
    launched.kill();
  }
}

(async () => {
  const server = await serve(false);
  const origin = 'http://127.0.0.1:' + server.address().port;
  try {
    const { result, errors } = await withPage(origin, async (session) => {
      await session.evaluate(`document.querySelector('.nav-link[data-page="widget-templates"]').click()`);
      const waitList = Date.now();
      while (Date.now() - waitList < 8000) {
        const n = await session.evaluate(`document.querySelectorAll('#tpl-page-list .templates-item').length`);
        if (n >= 3) break;
        await new Promise((r) => setTimeout(r, 100));
      }
      const list = await session.evaluate(`(() => ({
        tabs: [...document.querySelectorAll('#templates-tabs [data-tab]')].map(b => b.dataset.tab),
        hallHidden: document.getElementById('templates-tab-hall-pass') ? document.getElementById('templates-tab-hall-pass').hidden : null,
        items: [...document.querySelectorAll('#tpl-page-list .templates-item')].map(el => el.dataset.type),
        overlayHidden: document.getElementById('auth-login-overlay').hidden,
      }))()`);

      await session.evaluate(`document.querySelector('#tpl-page-list .templates-item[data-type="widget"]').click()`);
      const waitWidget = Date.now();
      while (Date.now() - waitWidget < 8000) {
        const ready = await session.evaluate(`!!document.querySelector('#tpl-preview .tpl-visual-canvas')`);
        if (ready) break;
        await new Promise((r) => setTimeout(r, 100));
      }
      const widget = await session.evaluate(`(() => ({
        visual: !!document.querySelector('#tpl-preview .tpl-visual-canvas'),
        host: !!document.querySelector('#tpl-preview .canvas-host-board'),
        elements: document.querySelectorAll('#tpl-preview .tpl-visual-element').length,
        form: getComputedStyle(document.getElementById('tpl-page-form')).display,
        canvasWidth: document.querySelector('#tpl-preview .tpl-visual-canvas') && document.querySelector('#tpl-preview .tpl-visual-canvas').style.width,
        palette: [...document.querySelectorAll('#tpl-element-palette [data-tpl-add]')].map((b) => b.dataset.tplAdd),
      }))()`);

      await session.evaluate(`document.querySelector('#templates-tabs [data-tab="page"]').click()`);
      await session.evaluate(`document.querySelector('#tpl-page-list .templates-item[data-type="page"]').click()`);
      const waitPage = Date.now();
      while (Date.now() - waitPage < 8000) {
        const ready = await session.evaluate(`!!document.querySelector('#templates-canvas .canvas-host-board')`);
        if (ready) break;
        await new Promise((r) => setTimeout(r, 100));
      }
      const page = await session.evaluate(`(() => {
        const board = document.querySelector('#templates-canvas .canvas-host-board');
        const box = board && board.getBoundingClientRect();
        return {
          widgets: document.querySelectorAll('#templates-canvas .canvas-host-widget').length,
          aspect: box ? box.width / box.height : 0,
          inspector: !!document.querySelector('#templates-inspector [data-geom="x"]'),
          text: !!document.getElementById('insp-text'),
        };
      })()`);

      await session.evaluate(`document.querySelector('#templates-tabs [data-tab="label"]').click()`);
      await session.evaluate(`document.querySelector('#tpl-page-list .templates-item[data-type="label"]').click()`);
      const waitLabel = Date.now();
      while (Date.now() - waitLabel < 8000) {
        const ready = await session.evaluate(`!!document.querySelector('#tpl-preview .tpl-visual-canvas.tpl-label-canvas')`);
        if (ready) break;
        await new Promise((r) => setTimeout(r, 100));
      }
      const label = await session.evaluate(`(() => {
        const board = document.querySelector('#tpl-preview .tpl-visual-canvas');
        const box = board && board.getBoundingClientRect();
        const size = document.getElementById('templates-label-size');
        const table = document.getElementById('templates-label-table');
        const widgetPalette = document.getElementById('tpl-element-palette');
        return {
          size: size && size.value,
          sizeLabel: size && size.options[size.selectedIndex] && size.options[size.selectedIndex].textContent,
          rulers: document.getElementById('templates-rulers') && document.getElementById('templates-rulers').textContent,
          aspect: box ? box.width / box.height : 0,
          width: box && box.width,
          text: !!document.getElementById('insp-text'),
          tools: document.getElementById('templates-label-tools') && !document.getElementById('templates-label-tools').hidden,
          fieldMenu: !!document.getElementById('templates-label-fields'),
          autoFields: document.querySelectorAll('[data-auto-field], #lb-auto-fields, #lb-auto-go').length,
          bind: !!document.querySelector('[data-bind-inspector]'),
          source: !!document.getElementById('insp-source'),
          fieldSelect: !!document.getElementById('insp-field'),
          dataSourceLabel: table && table.closest('label') && table.closest('label').textContent,
          tableValue: table && table.value,
          widgetPaletteHidden: !widgetPalette || widgetPalette.hidden || widgetPalette.style.display === 'none',
          palette: [...document.querySelectorAll('#tpl-element-palette [data-tpl-add]')].map((b) => b.dataset.tplAdd),
          paletteText: widgetPalette && widgetPalette.textContent,
          visual: !!document.querySelector('#tpl-preview .tpl-visual-canvas.tpl-label-canvas'),
          handles: document.querySelectorAll('#tpl-preview .tpl-resize-handle').length,
          canvasResize: !!document.querySelector('#tpl-preview .tpl-canvas-resize-handle'),
          safe: !!document.querySelector('#tpl-preview .tpl-label-safe'),
        };
      })()`);

      await session.evaluate(`(() => { const src = document.getElementById('insp-source'); src.value = 'field'; src.dispatchEvent(new Event('change')); })()`);
      await new Promise((r) => setTimeout(r, 150));
      const bound = await session.evaluate(`(() => ({
        fieldSelect: !!document.getElementById('insp-field'),
        fieldLabels: [...(document.getElementById('insp-field') ? document.getElementById('insp-field').options : [])].map((o) => o.textContent),
      }))()`);

      await session.evaluate(`(() => { const rot = document.getElementById('templates-label-rot'); rot.value = '90'; rot.dispatchEvent(new Event('change')); })()`);
      await new Promise((r) => setTimeout(r, 200));
      const rotated = await session.evaluate(`(() => {
        const board = document.querySelector('#tpl-preview .tpl-visual-canvas');
        const box = board && board.getBoundingClientRect();
        return {
          rot: document.getElementById('templates-label-rot').value,
          rulers: document.getElementById('templates-rulers').textContent,
          aspect: box ? box.width / box.height : 0,
        };
      })()`);

      await session.evaluate(`document.getElementById('tpl-new-toggle').click()`);
      const newMenu = await session.evaluate(`([...document.querySelectorAll('#tpl-new-menu [data-new]')].map((b) => b.dataset.new + ':' + b.textContent.trim()))`);
      await session.evaluate(`document.querySelector('#tpl-new-menu [data-new="label"]').click()`);
      const waitNew = Date.now();
      while (Date.now() - waitNew < 8000) {
        const name = await session.evaluate(`document.getElementById('templates-doc-name') && document.getElementById('templates-doc-name').value`);
        if (name === 'New label') break;
        await new Promise((r) => setTimeout(r, 100));
      }
      const created = await session.evaluate(`(() => ({
        name: document.getElementById('templates-doc-name') && document.getElementById('templates-doc-name').value,
        palette: [...document.querySelectorAll('#tpl-element-palette [data-tpl-add]')].map((b) => b.dataset.tplAdd),
        autoFields: document.querySelectorAll('[data-auto-field], #lb-auto-fields').length,
        fieldSelect: !!document.getElementById('insp-field'),
      }))()`);

      await session.evaluate(`document.querySelector('#templates-tabs [data-tab="widget"]').click()`);
      await session.evaluate(`document.querySelector('#tpl-page-list .templates-item[data-type="widget"]').click()`);
      const waitWidgetAgain = Date.now();
      while (Date.now() - waitWidgetAgain < 8000) {
        const ready = await session.evaluate(`!!document.querySelector('#tpl-preview .tpl-visual-canvas') && !!document.querySelector('#tpl-element-palette [data-tpl-add="variable_text"]')`);
        if (ready) break;
        await new Promise((r) => setTimeout(r, 100));
      }
      const widgetAgain = await session.evaluate(`([...document.querySelectorAll('#tpl-element-palette [data-tpl-add]')].map((b) => b.dataset.tplAdd))`);

      await session.evaluate(`location.hash = 'labels'`);
      const waitLegacy = Date.now();
      while (Date.now() - waitLegacy < 10000) {
        const ready = await session.evaluate(`!!(document.getElementById('auth-login-overlay') && document.getElementById('auth-login-overlay').hidden && document.querySelector('#templates-tabs [data-tab="label"]') && document.querySelector('#templates-tabs [data-tab="label"]').classList.contains('active'))`);
        if (ready) break;
        await new Promise((r) => setTimeout(r, 100));
      }
      const legacy = await session.evaluate(`(() => ({
        labelsRoot: !!document.getElementById('labels-root'),
        autoFields: document.querySelectorAll('[data-auto-field], #lb-auto-fields, #lb-auto-go').length,
        labelTab: document.querySelector('#templates-tabs [data-tab="label"]') && document.querySelector('#templates-tabs [data-tab="label"]').classList.contains('active'),
        pageLabels: !!document.getElementById('page-labels') && document.getElementById('page-labels').classList.contains('active'),
      }))()`);

      return { list, widget, page, label, bound, newMenu, created, widgetAgain, legacy, rotated };
    });

    assert.strictEqual(result.list.overlayHidden, true, 'signed-in dashboard');
    assert.deepStrictEqual(result.list.tabs.slice(0, 4), ['all', 'widget', 'page', 'label']);
    assert.strictEqual(result.list.hallHidden, true, 'hall-pass tab hidden while add-on is disabled');
    assert.ok(result.list.items.includes('widget') && result.list.items.includes('page') && result.list.items.includes('label'), 'library lists widget, page, and label templates');
    assert.strictEqual(result.widget.visual, true, 'widget template uses native visual canvas');
    assert.strictEqual(result.widget.host, false, 'widget template is not replaced by CanvasHost');
    assert.ok(result.widget.elements >= 3, 'widget template elements render');
    assert.ok(result.widget.palette.includes('code'), 'widget templates can add 2D/3D code');
    assert.ok(!result.widget.palette.includes('qr') && !result.widget.palette.includes('barcode'), 'QR and Barcode left the widget palette');
    assert.ok(result.widgetAgain.includes('code') && result.widgetAgain.includes('variable_text'), 'reopening a widget restores the widget palette');
    assert.ok(!result.widgetAgain.includes('qr') && !result.widgetAgain.includes('barcode'), 'widget palette restore does not bring back QR or Barcode');
    assert.strictEqual(result.widget.form, 'flex');
    assert.ok(result.page.widgets >= 2, 'layout page widgets render');
    assert.ok(result.page.aspect > 1.5 && result.page.aspect < 2.0, 'layout page canvas stays landscape 16:9, got ' + result.page.aspect);
    assert.ok(result.page.inspector, 'layout page inspector geometry');
    assert.strictEqual(result.label.size, 'dk-1201');
    assert.match(result.label.sizeLabel, /DK-1201/);
    assert.match(result.label.rulers, /306 × 991 dots/);
    assert.ok(result.label.aspect > 0.25 && result.label.aspect < 0.4, 'DK-1201 canvas stays portrait, got ' + result.label.aspect);
    assert.ok(result.label.width >= 280, 'label canvas is wide enough to edit, got ' + result.label.width);
    assert.ok(result.label.text, 'label inspector shows text controls');
    assert.ok(result.label.tools, 'label tools visible');
    assert.strictEqual(result.label.fieldMenu, false, 'label editor has no separate field menu');
    assert.strictEqual(result.label.autoFields, 0, 'label editor has no auto-generate field checklist');
    assert.ok(result.label.bind && result.label.source, 'data binding is an inspector property');
    assert.strictEqual(result.label.fieldSelect, false, 'static text does not list data-table fields');
    assert.match(result.label.dataSourceLabel || '', /Data source/);
    assert.strictEqual(result.label.tableValue, 'visitors');
    assert.ok(!result.label.widgetPaletteHidden, 'label editor uses the visual-builder sidebar palette');
    assert.deepStrictEqual(result.label.palette, ['text', 'image', 'rectangle', 'code', 'datetime']);
    assert.match(result.label.paletteText || '', /Label Elements/);
    assert.ok(result.label.visual, 'label editor uses the widget visual canvas');
    assert.ok(result.label.handles >= 8, 'selected label element shows visual-builder resize handles');
    assert.strictEqual(result.label.canvasResize, false, 'label canvas cannot be freely resized');
    assert.ok(result.label.safe, 'printable safe area is shown');
    assert.ok(result.label.palette.includes('text') && result.label.palette.includes('code'), 'label palette uses shared printable elements');
    assert.ok(!result.label.palette.includes('qr') && !result.label.palette.includes('barcode'), 'QR and Barcode are replaced by 2D/3D code');
    assert.ok(!result.label.palette.includes('video') && !result.label.palette.includes('camera'), 'live widgets stay off the label palette');
    assert.ok(result.bound.fieldSelect, 'choosing Data table field shows the field picker');
    assert.ok(result.bound.fieldLabels.includes('Full name') && result.bound.fieldLabels.includes('Company'), 'field picker lists the data source fields');
    assert.ok(result.newMenu.some((item) => item.startsWith('label:')), 'new label template remains available');
    assert.ok(!result.newMenu.some((item) => item.includes('label-auto') || /Auto-generate/.test(item)), 'auto-generate is not in the New menu');
    assert.strictEqual(result.created.name, 'New label');
    assert.deepStrictEqual(result.created.palette, ['text', 'image', 'rectangle', 'code', 'datetime']);
    assert.strictEqual(result.created.autoFields, 0, 'new labels have no field checklist');
    assert.strictEqual(result.created.fieldSelect, false, 'new label static text does not list fields');
    assert.strictEqual(result.legacy.labelsRoot, false, 'legacy labels editor mount is gone');
    assert.strictEqual(result.legacy.autoFields, 0, 'legacy labels field checklist is gone');
    assert.strictEqual(result.legacy.labelTab, true, '#labels opens Templates Label');
    assert.strictEqual(result.legacy.pageLabels, false, 'legacy Labels page is not shown');
    assert.strictEqual(result.rotated.rot, '90', 'rotation control sticks');
    assert.match(result.rotated.rulers, /991 × 306 dots/);
    assert.ok(result.rotated.aspect > 2.5, 'rotated DK-1201 canvas is landscape, got ' + result.rotated.aspect);
    assert.deepStrictEqual(errors, [], 'no console errors: ' + errors.join(' | '));
  } finally {
    server.close();
  }

  const hallServer = await serve(true);
  const hallOrigin = 'http://127.0.0.1:' + hallServer.address().port;
  try {
    const { result, errors } = await withPage(hallOrigin, async (session) => {
      await session.evaluate(`document.querySelector('.nav-link[data-page="widget-templates"]').click()`);
      const started = Date.now();
      while (Date.now() - started < 8000) {
        const hidden = await session.evaluate(`document.getElementById('templates-tab-hall-pass') && document.getElementById('templates-tab-hall-pass').hidden`);
        if (hidden === false) break;
        await new Promise((r) => setTimeout(r, 100));
      }
      await session.evaluate(`document.querySelector('#templates-tabs [data-tab="hall_pass"]').click()`);
      const hallItem = Date.now();
      while (Date.now() - hallItem < 8000) {
        const ready = await session.evaluate(`!!document.querySelector('#tpl-page-list .templates-item[data-type="hall_pass"]')`);
        if (ready) break;
        await new Promise((r) => setTimeout(r, 100));
      }
      await session.evaluate(`document.querySelector('#tpl-page-list .templates-item[data-type="hall_pass"]').click()`);
      const wait = Date.now();
      while (Date.now() - wait < 8000) {
        const ready = await session.evaluate(`!!document.querySelector('#templates-canvas .canvas-host-board-panel')`);
        if (ready) break;
        await new Promise((r) => setTimeout(r, 100));
      }
      return session.evaluate(`(() => {
        const board = document.querySelector('#templates-canvas .canvas-host-board');
        const box = board && board.getBoundingClientRect();
        return {
          hallHidden: document.getElementById('templates-tab-hall-pass').hidden,
          tools: document.getElementById('templates-hall-tools') && !document.getElementById('templates-hall-tools').hidden,
          aspect: box ? box.width / box.height : 0,
          widgets: document.querySelectorAll('#templates-canvas .canvas-host-widget').length,
        };
      })()`);
    });
    assert.strictEqual(result.hallHidden, false, 'hall-pass tab visible when add-on is enabled');
    assert.ok(result.tools, 'hall-pass tools visible');
    assert.ok(result.widgets >= 1, 'hall-pass widgets render');
    assert.ok(result.aspect > 1.2 && result.aspect < 1.5, 'hall-pass canvas stays 400x300, got ' + result.aspect);
    assert.deepStrictEqual(errors, [], 'no console errors with hall-pass enabled: ' + errors.join(' | '));
  } finally {
    hallServer.close();
  }

  console.log('templates-ui.integration.js ok');
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
