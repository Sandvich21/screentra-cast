#!/usr/bin/env node
'use strict';

const assert = require('assert');
const fs = require('fs');
const path = require('path');

const root = path.resolve(__dirname, '..');
const app = fs.readFileSync(path.join(root, 'static/js/app.js'), 'utf8');
const api = fs.readFileSync(path.join(root, 'static/js/api.js'), 'utf8');
const html = fs.readFileSync(path.join(root, 'static/index.html'), 'utf8');
const css = fs.readFileSync(path.join(root, 'static/css/main.css'), 'utf8');
const server = fs.readFileSync(path.join(root, 'src/client_updates.rs'), 'utf8');
const migration = fs.readFileSync(path.join(root, 'migrations/postgres/0037_client_update_rings.sql'), 'utf8');

assert.match(html, /id="client-releases-panel"/);
assert.match(html, /Releases \/ Rollouts/);
assert.match(html, /id="btn-start-client-rollout"/);
assert.match(html, /id="btn-apply-bulk-ring"/);
assert.match(html, /app\.js\?v=20261231-line-shape-safe-snap-label-code/);
assert.match(html, /api\.js\?v=20261230-emergency-page/);
assert.match(app, /clientUpdateRingHtml/);
assert.match(app, /client-ring-select/);
assert.match(app, /client-detail-save-update-ring/);
assert.match(app, /loadClientReleasesPanel/);
assert.match(app, /client-rollout-promote/);
assert.match(api, /setClientUpdateRing/);
assert.match(api, /\/update-ring/);
assert.match(api, /\/api\/client-releases/);
assert.match(api, /\/api\/client-rollouts/);
assert.match(css, /\.client-releases-panel/);
assert.match(css, /\.client-update-ring/);
assert.match(server, /pause_rollout/);
assert.match(server, /client_batch_bucket/);
assert.match(migration, /update_ring/);
assert.match(migration, /client_releases/);
assert.match(migration, /client_rollouts/);

console.log('client update rings integration: ring controls and Releases/Rollouts panel are wired');
