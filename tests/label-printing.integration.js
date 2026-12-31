#!/usr/bin/env node
'use strict';
const fs = require('fs');
const path = require('path');
const root = path.join(__dirname, '..');
function read(rel) { return fs.readFileSync(path.join(root, rel), 'utf8'); }
function assert(cond, msg) { if (!cond) { console.error(msg); process.exit(1); } }

const index = read('static/index.html');
assert(index.includes('data-page="printers"'), 'Printers nav missing');
assert(!index.includes('data-page="labels"'), 'Labels sidebar item should be removed');
assert(index.includes('>Templates<'), 'Templates nav rename');
assert(index.includes('data-page="widget-templates"'), 'Templates keeps widget-templates routing key');
assert(index.includes('printers-admin.js?v=20261230-printer-template-autosave'), 'printers cache bust');
assert(index.includes('templates-page.js?v=20261231-line-shape-safe-snap-label-code'), 'templates page cache bust');
assert(index.includes('element-registry.js?v=20261231-line-shape'), 'element registry cache bust');
assert(index.includes('label-editor.js?v=20261230-label-elements'), 'retired labels editor cache bust');
assert(index.includes('canvas-host.js?v=20261230-label-print-match'), 'canvas host cache bust');
assert(index.includes('templates.css?v=20261231-label-code'), 'templates css cache bust');
assert(index.includes('app.js?v=20261231-line-shape-safe-snap-label-code'), 'app cache bust');

const player = read('static/player.html');
assert(player.includes('player.js?v=20261231-line-shape'), 'player cache bust');
const preview = read('static/preview.html');
assert(preview.includes('player.js?v=20261231-line-shape'), 'preview player cache bust');

const printers = read('static/js/printers-admin.js');
assert(printers.includes('Scan for printers'), 'scan button');
assert(printers.includes('/api/printers/scan'), 'scan API');
assert(printers.includes('Test print'), 'test print');
assert(printers.includes('Edit label templates in Templates'), 'printers shortcut to Templates');
assert(printers.includes('id="pr-edit-labels"'), 'printers shortcut is a button');
assert(printers.includes('id="pr-sizes"'), 'label sizes collapsible menu');
assert(printers.includes('class="sys-collapsible" id="pr-sizes"'), 'label sizes uses the admin collapsible pattern');
assert(printers.includes('sizesOpen: false'), 'label sizes start collapsed');
assert(printers.includes('Add custom size'), 'custom size controls remain in the sizes menu');
assert(printers.includes('pr-template-status'), 'default template save status');
assert(printers.includes("{ default_template_id: next || null }"), 'default template auto-saves on change');

const templates = read('static/js/templates-page.js');
assert(templates.includes('Layout Page'), 'layout page tab');
assert(!templates.includes('Auto-generate label'), 'auto-generate is gone from the Templates UI');
assert(!templates.includes('label-auto'), 'auto-generate menu action is gone');
assert(templates.includes('Data source'), 'label table selector is the data source');
assert(templates.includes('Preview with sample'), 'server preview');
assert(read('static/js/app.js').includes("ElementRegistry.forMode('label')"), 'label palette comes from the registry');

const legacy = read('static/js/label-editor.js');
assert(!legacy.includes('data-auto-field'), 'legacy field checklist is gone');
assert(!legacy.includes('lb-auto-fields'), 'legacy auto-generate field list is gone');
assert(!legacy.includes('Auto-generate label'), 'legacy auto-generate card is gone');
assert(legacy.includes('TemplatesPage.openLabelTab'), 'legacy Labels page redirects to Templates Label');
assert(!index.includes('id="labels-root"'), 'legacy labels editor mount is gone');
assert(!index.includes('labels.css'), 'legacy labels stylesheet is gone');
assert(templates.includes('CanvasHost'), 'shared canvas');
assert(templates.includes('openLabelVisualEditor'), 'labels reuse the widget visual builder');
assert(templates.includes('templates-label-mono'), 'monochrome toggle');
assert(templates.includes('Create layout from template'), 'create layout from template');

const canvas = read('static/js/canvas-host.js');
assert(canvas.includes('canvas-host-handle'), 'resize handles');
assert(canvas.includes('undo'), 'undo');
assert(canvas.includes('ArrowLeft'), 'nudge');

const app = read('static/js/app.js');
assert(app.includes("hash === 'labels'"), 'legacy labels hash redirect');
assert(app.includes("page === 'labels'"), 'legacy labels page redirect');

const editor = read('static/js/editor.js');
assert(editor.includes('saveCurrentAsTemplate'), 'save layout as template');
assert(editor.includes('/save-as-template'), 'save as template API');

const playerJs = read('static/js/player.js');
assert(playerJs.includes('Printing your badge'), 'kiosk printing status');
assert(playerJs.includes('/api/data/print-label'), 'kiosk button print endpoint');
assert(read('static/js/editor-data.js').includes('When submitted, print a label'), 'print on submit settings');
assert(read('static/js/editor.js').includes('Print label'), 'button print action');
assert(playerJs.includes('Please take your badge'), 'kiosk success');
assert(playerJs.includes('Please see the front desk'), 'kiosk failure');

const tables = read('static/js/data-tables.js');
assert(tables.includes('Print label'), 'dashboard print action');

console.log('label-printing.integration.js ok');
