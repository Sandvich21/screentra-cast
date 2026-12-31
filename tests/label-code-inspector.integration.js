#!/usr/bin/env node
'use strict';
// Live label editor inspector: code options, grayscale mono mode, logo picker value.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const http = require('http');
const vm = require('vm');
const { attachPage, launchChrome } = require('./support/chrome-cdp');

const root = path.join(__dirname, '..');
const staticRoot = path.join(root, 'static');

const labelTemplate = {
  layout_id: 'label-code',
  name: 'Code badge',
  size_id: 'dk-1201',
  rotation: 0,
  table_id: '',
  monochrome_preview: true,
  widgets: [
    { id: 'code-1', widget_type: 'code', x: 20, y: 20, w: 50, h: 40, z: 1, props: { text: 'SCREENTRA', source: 'static', symbology: 'qr', color: '#000000', background: '#ffffff', ecc: 'M' } },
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
          { id: 'dk-2251', name: 'Continuous black/red 62 mm', dk_code: 'DK-2251', printable_w: 696, printable_l: 1063, width_mm: 62, length_mm: 90, color: 'black_red', prints_color: false },
        ] });
      }
      if (p === '/api/files/images') {
        return send(res, 200, [{ name: 'logo.png', url: '/uploads/images/logo.png', size: 120 }]);
      }
      if (p === '/api/layouts' || p === '/api/layout-folders' || p === '/api/layout-sets' || p === '/api/templates' || p === '/api/data/tables') return send(res, 200, p === '/api/data/tables' ? { tables: [] } : []);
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
  const drawSrc = fs.readFileSync(path.join(root, 'static/js/code-draw.js'), 'utf8');
  const drawBox = { window: {}, console, module: { exports: {} }, bwipjs: { toSVG: (opts) => '<svg data-bcid="' + opts.bcid + '"></svg>' } };
  drawBox.globalThis = drawBox;
  vm.createContext(drawBox);
  vm.runInContext(drawSrc, drawBox);
  const D = drawBox.window.ScreentraCodeDraw;
  assert.ok(!D.labelPrintsColor({ color: 'black', prints_color: false }), 'DK-1201 is monochrome');
  assert.ok(!D.labelPrintsColor({ color: '' }), 'unknown paper color is monochrome');
  assert.ok(D.validateProps({ symbology: 'qr', color: '#000000', background: '#0066ff' }, 'HELLO', 'code', { monochrome: true }), 'mono contrast uses grayscale values');
  const monoSvg = D.renderSvg('HELLO', { symbology: 'qr', color: '#112233', background: '#ffffff', logo_url: '/uploads/images/logo.png', logo_size: 0.18 }, { monochrome: true });
  assert.ok(monoSvg.includes('/uploads/images/logo.png'), 'mono preview keeps the center logo');
  assert.ok(monoSvg.includes('feColorMatrix'), 'mono preview thresholds the logo');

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
        const ready = await session.evaluate(`!!document.querySelector('#tpl-preview .tpl-visual-canvas.tpl-label-canvas') && !!document.querySelector('#tpl-text-props [data-tpl-prop="symbology"]')`);
        if (ready) break;
        await new Promise((r) => setTimeout(r, 100));
      }

      const inspector = await session.evaluate(`(() => {
        const box = document.getElementById('tpl-text-props');
        const html = box ? box.innerHTML : '';
        const color = box && box.querySelector('[data-tpl-prop="color"]');
        const bg = box && box.querySelector('[data-tpl-prop="background"]');
        return {
          html,
          symbology: !!box.querySelector('[data-tpl-prop="symbology"]'),
          color: !!color,
          background: !!bg,
          transparent: !!box.querySelector('[data-tpl-prop="transparent_bg"]'),
          ecc: !!box.querySelector('[data-tpl-prop="ecc"]'),
          quiet: !!box.querySelector('[data-tpl-prop="quiet_zone"]'),
          logo: !!box.querySelector('[data-tpl-prop="logo_url"]'),
          choose: !!box.querySelector('[data-action="browse-code-logo"]'),
          note: (box.querySelector('[data-label-mono-note]') || {}).textContent || '',
          colorGray: !!(color && color.classList.contains('tpl-mono-color')),
          bgGray: !!(bg && bg.classList.contains('tpl-mono-color')),
          canvasFilter: (document.querySelector('#tpl-preview .tpl-visual-canvas') || {}).style.filter || '',
        };
      })()`);

      assert.ok(inspector.symbology, 'label inspector shows Code type');
      assert.ok(inspector.color, 'label inspector shows Color');
      assert.ok(inspector.background, 'label inspector shows Background');
      assert.ok(inspector.transparent, 'label inspector shows Transparent background');
      assert.ok(inspector.ecc, 'label inspector shows Error correction');
      assert.ok(inspector.quiet, 'label inspector shows Quiet zone');
      assert.ok(inspector.logo, 'label inspector shows Center logo');
      assert.ok(inspector.choose, 'label inspector has a Choose button');
      assert.ok(inspector.note.includes('This label prints in black and white'), 'mono note is shown');
      assert.ok(inspector.colorGray && inspector.bgGray, 'mono color pickers are desaturated');
      assert.ok(String(inspector.canvasFilter).includes('grayscale'), 'editor preview is grayscale');

      await session.evaluate(`(() => {
        const logo = document.querySelector('#tpl-text-props [data-tpl-prop="logo_url"]');
        logo.value = '/uploads/images/logo.png';
        logo.dispatchEvent(new Event('input', { bubbles: true }));
        logo.dispatchEvent(new Event('change', { bubbles: true }));
      })()`);
      await new Promise((r) => setTimeout(r, 150));
      const picked = await session.evaluate(`(() => {
        const widgets = App.collectLabelVisualWidgets();
        const logoSize = document.querySelector('#tpl-text-props [data-tpl-prop="logo_size"]');
        const preview = document.querySelector('#tpl-preview .tpl-visual-content img');
        return {
          logo: widgets[0] && widgets[0].props.logo_url,
          ecc: widgets[0] && widgets[0].props.ecc,
          logoSize: !!logoSize,
          preview: preview && preview.getAttribute('src'),
        };
      })()`);
      assert.strictEqual(picked.logo, '/uploads/images/logo.png', 'logo picker stores the media library URL');
      assert.strictEqual(picked.ecc, 'H', 'a center logo forces ECC H');
      assert.ok(picked.logoSize, 'Logo size appears after a logo is chosen');
      assert.strictEqual(picked.preview, '/uploads/images/logo.png', 'mono preview still draws the logo');
    });
  } finally {
    server.close();
  }
  console.log('label-code-inspector.integration.js ok');
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
