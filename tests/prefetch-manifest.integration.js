#!/usr/bin/env node
'use strict';

const assert = require('assert');
const fs = require('fs');
const path = require('path');

const root = path.resolve(__dirname, '..');
const html = fs.readFileSync(path.join(root, 'static/index.html'), 'utf8');
const app = fs.readFileSync(path.join(root, 'static/js/app.js'), 'utf8');
const api = fs.readFileSync(path.join(root, 'static/js/api.js'), 'utf8');
const server = fs.readFileSync(path.join(root, 'src/prefetch.rs'), 'utf8');
const routes = fs.readFileSync(path.join(root, 'src/api.rs'), 'utf8');

assert.match(html, /app\.js\?v=20261231-line-shape-safe-snap-label-code/);
assert.match(html, /id="prefetch-settings-card"/);
assert.match(html, /prefetch-lookahead-hours/);
assert.match(html, /prefetch-quiet-start/);
assert.match(app, /loadPrefetchSettings/);
assert.match(app, /Prefetch manifest:/);
assert.match(app, /not reported yet/);
assert.match(app, /staged/);
assert.match(app, /cache_bytes/);
assert.match(api, /\/api\/system\/prefetch-settings/);
assert.match(api, /\/prefetch/);
assert.match(server, /prefetch_assets/);
assert.match(server, /\/media\/by-hash\//);
assert.match(server, /ingest_client_status/);
assert.match(routes, /\/media\/by-hash\/\{sha256\}/);
assert.match(routes, /insert_prefetch_fields/);
assert.match(routes, /persist_register_prefetch/);

console.log('prefetch manifest integration: settings UI, client summary, and by-hash route are wired');
