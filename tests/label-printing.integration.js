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
assert(index.includes('printers-admin.js?v=20270101-printer-settings'), 'printers cache bust');
assert(index.includes('templates-page.js?v=20270101-sheet-workflow'), 'templates page cache bust');
assert(index.includes('element-registry.js?v=20270101-embed-rss-data-table-menu'), 'element registry cache bust');
assert(index.includes('label-editor.js?v=20261230-label-elements'), 'retired labels editor cache bust');
assert(index.includes('canvas-host.js?v=20270101-code-aspect'), 'canvas host cache bust');
assert(index.includes('templates.css?v=20270101-code-aspect'), 'templates css cache bust');
assert(index.includes('app.js?v=20270101-embed-rss'), 'app cache bust');

const player = read('static/player.html');
assert(player.includes('player.js?v=20270101-embed-rss-data-table-menu'), 'player cache bust');
const preview = read('static/preview.html');
assert(preview.includes('player.js?v=20270101-embed-rss-data-table-menu'), 'preview player cache bust');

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
assert(printers.includes('Brother QL-800 label printers on kiosk clients. Scan first, then add a discovered printer.'), 'QL printers copy stays');
assert(printers.includes('Add by IP'), 'office printers can be added by IP');
assert(printers.includes('/api/printers/probe'), 'add-by-IP asks a player to probe');
assert(read('migrations/postgres/0054_printer_capabilities.sql').includes('capabilities_json'), 'printer capability migration');
assert(read('migrations/postgres/0055_standard_print_jobs.sql').includes('standard_job_ttl_seconds'), 'standard job TTL migration');
assert(printers.includes('id="pr-test"') || printers.includes("id=\"pr-test\""), 'standard printers can test print');
assert(read('migrations/postgres/0052_printer_kind.sql').includes("DEFAULT 'ql'"), 'printer kind migration defaults to ql');
assert(read('src/postgres.rs').includes('0052_printer_kind'), 'printer kind migration is registered');

const templates = read('static/js/templates-page.js');
assert(templates.includes('optgroup label='), 'label size list is grouped');
assert(templates.includes("'DK rolls'") && templates.includes("'Pages'") && templates.includes("'Sheets'"), 'size groups are DK rolls, pages, and sheets');
assert(templates.includes("'page-letter': 0") && templates.includes("'avery-5160': 0"), 'Letter and Avery 5160 sort first');
assert(templates.includes('templates-sheet-preview'), 'sheet preview shows the grid and start cell');
assert(templates.includes('Reset cursor'), 'sheet cursor can be reset');
assert(printers.includes('Print in color'), 'standard printers can toggle color when supported');
assert(printers.includes('Tied player'), 'standard printer settings show the tied player');
assert(printers.includes('Reset cursor'), 'printer settings can reset the sheet cursor');
assert(read('migrations/postgres/0056_printer_color_toggle.sql').includes('print_color'), 'color toggle migration');
assert(read('migrations/postgres/0053_page_sheet_sizes.sql').includes('sheet_rows'), 'page and sheet geometry migration');
assert(read('src/printing/catalog.rs').includes('avery-5160') && read('src/printing/catalog.rs').includes('avery-l7160'), 'first Avery set is seeded');
assert(read('src/printing/catalog.rs').includes('page-letter') && read('src/printing/catalog.rs').includes('page-a4'), 'Letter and A4 pages are seeded');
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

const docs = read('docs/label-printing.md');
assert(docs.includes('Add by IP'), 'docs cover add by IP');
assert(docs.includes('tied to that player'), 'docs cover tying a printer to a player');
assert(docs.includes('sheet cursor'), 'docs cover the sheet cursor');
assert(docs.includes('Scale to fit on mismatch'), 'docs cover paper mismatch');
assert(docs.includes('cups_ready'), 'docs cover cups_ready troubleshooting');
assert(docs.includes('removed in 0.1.23'), 'docs name the PDF gate removal release');
assert(read('AGENTS.md').includes('Remove\nthat gate in 0.1.23'), 'AGENTS.md keeps the PDF gate until 0.1.23');
assert(read('src/printing/jobs.rs').includes('office_print'), 'PDF gate stays in this release');

console.log('label-printing.integration.js ok');
