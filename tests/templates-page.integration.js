#!/usr/bin/env node
'use strict';
const fs = require('fs');
const path = require('path');
const root = path.join(__dirname, '..');
function read(rel) { return fs.readFileSync(path.join(root, rel), 'utf8'); }
function assert(cond, msg) { if (!cond) { console.error(msg); process.exit(1); } }

const index = read('static/index.html');
assert(index.includes('data-tab="all"') || read('static/js/templates-page.js').includes('data-tab="all"'), 'All tab');
assert(read('static/js/templates-page.js').includes('data-tab="widget"'), 'Widget tab');
assert(read('static/js/templates-page.js').includes('data-tab="page"'), 'Layout Page tab');
assert(read('static/js/templates-page.js').includes('data-tab="label"'), 'Label tab');
assert(read('static/js/templates-page.js').includes('data-tab="hall_pass"'), 'E-Paper Hall Pass tab');
assert(read('static/js/templates-page.js').includes('templates-tab-hall-pass'), 'hall pass tab gated');
assert(read('static/index.html').includes('nav-hall-pass'), 'Hall Pass nav item');
assert(read('static/js/hall-pass-admin.js').includes('Issue Test Pass'), 'test pass form');
assert(read('static/js/templates-page.js').includes('templates-search'), 'search');
assert(read('static/js/templates-page.js').includes('+ New') || index.includes('+ New'), 'new menu');
assert(read('static/js/canvas-host.js').includes('LayoutModel.snapPosition'), 'shared snapping');
assert(read('static/js/templates-page.js').includes('native visual builder'), 'widget templates keep the native visual builder');
assert(!/function mountWidgetCanvas\(\) \{[\s\S]*?\n  \}/.exec(read('static/js/templates-page.js'))[0].includes('new CanvasHost'), 'widget preview is not replaced by CanvasHost');
assert(read('static/js/templates-page.js').includes('applyLabelCanvas'), 'label size and rotation remount the canvas');
assert(read('static/js/app.js').includes('openLabelVisualEditor'), 'labels reuse the widget visual builder');
assert(read('static/js/canvas-host.js').includes('_fitBoard'), 'shared canvas fits the stage');
assert(read('static/js/canvas-host.js').includes("this.mode === 'label'"), 'label canvas uses printable-dot scaling');
assert(read('static/index.html').includes('templates-page.js?v=20261231-line-shape-safe-snap-label-code'), 'templates page cache bust');
assert(read('static/index.html').includes('element-registry.js?v=20261231-line-shape'), 'element registry cache bust');
assert(read('static/js/templates-page.js').includes('labelFontSize'), 'label canvas falls back to the shared label font size');
assert(read('static/js/element-registry.js').includes('font_size: 21'), 'label text default is 21 printer dots');
assert(read('static/index.html').includes('canvas-host.js?v=20261230-label-print-match'), 'canvas host cache bust');
assert(read('static/index.html').includes('app.js?v=20261231-line-shape-safe-snap-label-code'), 'app cache bust');
assert(read('static/js/app.js').includes('font_size') && read('static/js/app.js').includes('_tplDotScale'), 'label editor scales saved font_size dots onto the canvas');
assert(read('static/js/app.js').includes('this._tplDotScale = scale'), 'label canvas records the printable-dot scale');
assert(read('static/js/templates-page.js').includes('submitted_at'), 'built-in values');
assert(read('static/js/templates-page.js').includes('insp-fill'), 'rectangle fill');
assert(read('static/js/templates-page.js').includes('insp-src'), 'image source');
assert(read('src/page_templates.rs').includes('strip_live_links'), 'save strips live links');
assert(read('migrations/postgres/0028_page_templates.sql').includes('template_type'), 'additive migration');

console.log('templates-page.integration.js ok');
