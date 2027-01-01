#!/usr/bin/env node
'use strict';
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');

const index = read('static/index.html');
const editor = read('static/js/editor.js');
const data = read('static/js/editor-data.js');
const schemaSrc = read('static/js/inspector-schema.js');
const player = read('static/js/player.js');
const widgets = read('static/js/interactive-widgets.js');

assert.match(index, /editor\.js\?v=20270101-embed-rss-data-table-menu/);
assert.match(index, /editor-data\.js\?v=20270101-data-table-menu/);
assert.match(index, /inspector-schema\.js\?v=20270101-embed-rss-data-table-menu/);
assert.match(read('static/player.html'), /player\.js\?v=20270101-embed-rss-data-table-menu/);

assert.match(data, /When submitted, print a label/);
assert.match(data, /\/print-triggers/);
assert.match(data, /\/api\/label-templates/);
assert.match(data, /\/api\/printers/);
assert.match(data, /This kiosk's printer/);
assert.match(data, /different table than this layout saves to/);
assert.match(data, /\+ Add another label/);
assert.match(data, /printPayload/);
assert.match(data, /copies: Math\.max\(1, Math\.min\(5/);

assert.match(editor, />Print label</);
assert.match(editor, /data-prop="print_template_id"/);
assert.match(editor, /data-prop="print_target"/);
assert.match(editor, /data-prop="print_printer_id"/);
assert.match(editor, /data-prop="print_copies"/);
assert.match(editor, /_fillPrintButtonOptions/);
assert.match(editor, /This kiosk's printer/);

const sandbox = { window: {}, console };
sandbox.globalThis = sandbox;
vm.createContext(sandbox);
vm.runInContext(schemaSrc, sandbox);
const schema = sandbox.window.InspectorSchema;
assert.ok(schema.reads.button.includes('print_template_id'));
assert.ok(schema.reads.button.includes('print_target'));
assert.ok(schema.reads.button.includes('print_printer_id'));
assert.ok(schema.reads.button.includes('print_copies'));
assert.strictEqual(schema.groupFor('print_template_id'), 'behavior');
assert.strictEqual(schema.showIf.print_template_id({ action: 'print_label' }), true);
assert.strictEqual(schema.showIf.print_printer_id({ action: 'print_label', print_target: 'same_client' }), false);
assert.strictEqual(schema.showIf.print_copies({ action: 'submit_page' }), false);

assert.match(player, /action === 'print_label'/);
assert.match(player, /\/api\/data\/print-label/);
assert.match(player, /interactivePrintContext/);
assert.match(player, /interactiveRememberPrintRecord/);
assert.match(player, /kiosk-status/);
assert.match(widgets, /print_label/);

const saveBlock = data.slice(data.indexOf('ix-save-binding'));
assert.match(saveBlock, /PUT.*print-triggers|print-triggers`, printPayload/);
assert.match(saveBlock, /enabled: !!t\.enabled/);
assert.match(saveBlock, /target: t\.target === 'printer' \? 'printer' : 'same_client'/);

console.log('print-label.integration.js ok');
