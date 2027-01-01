#!/usr/bin/env node
'use strict';
// Center-logo knock-out is logo_size of the symbol; the image fills that box.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const src = fs.readFileSync(path.join(root, 'static/js/code-draw.js'), 'utf8');
const box = { window: {}, console, module: { exports: {} }, bwipjs: { toSVG: () => '<svg data-code="1"></svg>' } };
box.globalThis = box;
vm.createContext(box);
vm.runInContext(src, box);
const D = box.window.ScreentraCodeDraw;

assert.strictEqual(typeof D.logoBox, 'function', 'logoBox is exported');
const def = D.logoBox(200, 0.18);
assert.strictEqual(def.knockout, 36, 'default logo_size 0.18 is 18% of a 200px symbol');
assert.strictEqual(def.margin, 3);
assert.strictEqual(def.inner, 30);
assert.ok(def.inner / def.knockout > 0.8, 'image area fills most of the knock-out');

const cap = D.logoBox(200, 0.22);
assert.strictEqual(cap.knockout, 44);
assert.ok(cap.knockout <= 44);

const pct = D.logoBox(100, 0.18);
assert.strictEqual(pct.knockoutPct, 18);
assert.strictEqual(pct.marginPct, 8);

const html = D.renderSvg('HELLO', {
  symbology: 'qr',
  color: '#000000',
  background: '#ffffff',
  logo_url: '/uploads/images/logo.png',
  logo_size: 0.18,
});
assert.ok(html.includes('data-code-logo-box="18"'), 'preview knock-out uses logo_size, not a padded outer box');
assert.ok(html.includes('width:18%'), 'knock-out width is 18% of the symbol');
assert.ok(html.includes('width:84%;height:84%;object-fit:contain'), 'image fills the knock-out with a small margin');
assert.ok(!/img[^>]*width:18%/.test(html), 'image is not sized as a percent of the padded box');
assert.ok(!html.includes('width:22%'), 'old pad-inflated knock-out is gone');

const rust = fs.readFileSync(path.join(root, 'src/code_symbol.rs'), 'utf8');
assert.ok(rust.includes('pub fn logo_box'), 'server raster exposes the same logo box helper');
assert.ok(rust.includes('LOGO_MAX_FRACTION: f64 = 0.22'), '0.22 cap stays');

console.log('code-logo-box.integration.js ok');
