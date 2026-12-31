#!/usr/bin/env node
'use strict';

const assert = require('assert');
const fs = require('fs');
const path = require('path');

const root = path.resolve(__dirname, '..');
const app = fs.readFileSync(path.join(root, 'static/js/app.js'), 'utf8');
const html = fs.readFileSync(path.join(root, 'static/index.html'), 'utf8');
const server = fs.readFileSync(path.join(root, 'src/client_updates.rs'), 'utf8');
const api = fs.readFileSync(path.join(root, 'src/api.rs'), 'utf8');
const heartbeat = fs.readFileSync(path.join(root, 'player-client/scripts/screentra-player-heartbeat.py'), 'utf8');
const updater = fs.readFileSync(path.join(root, 'player-client/scripts/screentra-cast-client-updater.py'), 'utf8');
const installer = fs.readFileSync(path.join(root, 'player-client/install/player-client.sh'), 'utf8');
const migration = fs.readFileSync(path.join(root, 'migrations/postgres/0038_client_update_results.sql'), 'utf8');

assert.match(html, /app\.js\?v=20261231-line-shape-safe-snap-label-code/);
assert.match(app, /clientUpdateResultSummary/);
assert.match(app, /last_update_result/);
assert.match(app, /rolled back/);
assert.match(app, /client-rollout-pause-reason/);
assert.match(app, /rolled_back/);
assert.match(server, /ingest_client_update_result/);
assert.match(server, /pause_rollout/);
assert.match(server, /auto-paused after client/);
assert.match(api, /last_update_result/);
assert.match(heartbeat, /last_update_result/);
assert.match(heartbeat, /mark_update_heartbeat_ok/);
assert.match(updater, /rolled_back/);
assert.match(updater, /previous/);
assert.match(updater, /--verify/);
assert.match(installer, /screentra-client-update-verify\.timer/);
assert.match(migration, /last_update_result/);
assert.match(migration, /client_update_attempts/);

console.log('client update rollback integration: last result and auto-pause reason are wired');
