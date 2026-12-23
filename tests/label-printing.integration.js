#!/usr/bin/env node
'use strict';
const fs = require('fs');
const path = require('path');
const root = path.join(__dirname, '..');
function read(rel) { return fs.readFileSync(path.join(root, rel), 'utf8'); }
function assert(cond, msg) { if (!cond) { console.error(msg); process.exit(1); } }

const index = read('static/index.html');
assert(index.includes('data-page="printers"'), 'Printers nav missing');
assert(index.includes('data-page="labels"'), 'Labels nav missing');
assert(index.includes('printers-admin.js?v=20261223-label-print'), 'printers cache bust');
assert(index.includes('label-editor.js?v=20261223-label-print'), 'label editor cache bust');
assert(index.includes('labels.css?v=20261223-label-print'), 'labels css cache bust');

const player = read('static/player.html');
assert(player.includes('player.js?v=20261223-label-print'), 'player cache bust');
const preview = read('static/preview.html');
assert(preview.includes('player.js?v=20261223-label-print'), 'preview player cache bust');

const printers = read('static/js/printers-admin.js');
assert(printers.includes('Scan for printers'), 'scan button');
assert(printers.includes('/api/printers/scan'), 'scan API');
assert(printers.includes('Test print'), 'test print');

const editor = read('static/js/label-editor.js');
assert(editor.includes('Auto-generate label'), 'auto generate');
assert(editor.includes('Data table fields'), 'field picker');
assert(editor.includes('/preview'), 'server preview');
assert(editor.includes('LayoutModel'), 'reuses layout model');

const playerJs = read('static/js/player.js');
assert(playerJs.includes('Printing your badge'), 'kiosk printing status');
assert(playerJs.includes('Please take your badge'), 'kiosk success');
assert(playerJs.includes('Please see the front desk'), 'kiosk failure');

const tables = read('static/js/data-tables.js');
assert(tables.includes('Print label'), 'dashboard print action');

console.log('label-printing.integration.js ok');
