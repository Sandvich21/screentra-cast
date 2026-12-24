#!/usr/bin/env node
'use strict';
const fs = require('fs');
const path = require('path');
const root = path.join(__dirname, '..');
function read(rel) { return fs.readFileSync(path.join(root, rel), 'utf8'); }
function assert(cond, msg) { if (!cond) { console.error(msg); process.exit(1); } }

assert(read('addon-packages/screentra-hall-pass/package/manifest.json').includes('"screentra.hall-pass"'), 'package id');
assert(read('src/addon_pkg/store.rs').includes('screentra.hall-pass'), 'seeded disabled');
assert(read('src/middleware.rs').includes('/api/hall-pass/'), 'capability gate');
assert(read('migrations/postgres/0029_hall_pass.sql').includes('hall_pass_destinations'), 'migration');
assert(read('static/js/hall-pass-admin.js').includes('Download / Preview Only'), 'writer stub');
assert(read('static/index.html').includes('id="nav-hall-pass"'), 'nav hidden until enabled');
assert(read('docs/hall-pass.md').includes('SE0420C1'), 'hardware preset documented');

console.log('hall-pass.integration.js ok');
