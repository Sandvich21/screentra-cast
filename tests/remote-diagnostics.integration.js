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
const server = fs.readFileSync(path.join(root, 'src/api.rs'), 'utf8');
const actor = fs.readFileSync(path.join(root, 'player-client/scripts/screentra-player-actor.py'), 'utf8');
const heartbeat = fs.readFileSync(path.join(root, 'player-client/scripts/screentra-player-heartbeat.py'), 'utf8');
const diagnostics = fs.readFileSync(path.join(root, 'player-client/scripts/screentra-player-diagnostics.py'), 'utf8');
const middleware = fs.readFileSync(path.join(root, 'src/middleware.rs'), 'utf8');

assert.match(app, /Pull Logs/);
assert.match(app, /Clear Cache/);
assert.match(app, /client-pull-logs/);
assert.match(app, /client-clear-cache/);
assert.match(app, /client-diagnostics-bundles-panel/);
assert.match(app, /Diagnostics Bundles/);
assert.match(app, /client-diagbundle-download/);
assert.match(app, /API\.sendClientCommand\(clientObj\.id, 'pull_logs'\)/);
assert.match(app, /API\.sendClientCommand\(clientObj\.id, 'clear_cache'\)/);
assert.match(app, /App\.confirm\(`Clear cache on/);
assert.match(api, /async getClientDiagnosticsBundles\(clientId\)/);
assert.match(api, /async downloadClientDiagnosticsBundle\(clientId, bundleId\)/);
assert.match(api, /\/diagnostics-bundles\/\$\{encodeURIComponent\(bundleId\)\}\/download/);
assert.match(html, /app\.js\?v=20261231-line-shape-safe-snap-label-code/);
assert.match(html, /api\.js\?v=20261230-emergency-page/);
assert.match(css, /\.client-diagbundle-row/);
assert.match(server, /"pull_logs"/);
assert.match(server, /"clear_cache"/);
assert.match(server, /\/api\/clients\/\{id\}\/diagnostics-bundle/);
assert.match(server, /\/api\/clients\/\{id\}\/diagnostics-bundles/);
assert.match(server, /client_pull_logs/);
assert.match(server, /client_clear_cache/);
assert.match(server, /client_diagnostics_download/);
assert.match(middleware, /diagnostics-bundle/);
assert.match(actor, /'pull_logs'/);
assert.match(actor, /'clear_cache'/);
assert.match(heartbeat, /'pull_logs'/);
assert.match(heartbeat, /'clear_cache'/);
assert.match(diagnostics, /def redact_secrets/);
assert.match(diagnostics, /MAX_BUNDLE_BYTES = 5 \* 1024 \* 1024/);
assert.match(diagnostics, /PRESERVED_INSTALL_NAMES/);

console.log('remote diagnostics integration: Pull Logs, Clear Cache, and bundle download controls are wired');
