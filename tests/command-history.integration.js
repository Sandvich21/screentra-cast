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

assert.match(app, /Command History/);
assert.match(app, /client-command-history-panel/);
assert.match(app, /API\.getClientCommandHistory/);
assert.match(app, /API\.cancelClientCommand/);
assert.match(app, /client-cmdhist-cancel/);
assert.match(app, /function esc\(v\)\{return String\(v\?\?''\)\.replace\(\/\[&<>"'\]\/g/);
assert.match(api, /async getClientCommandHistory\(clientId/);
assert.match(api, /async cancelClientCommand\(clientId, commandId\)/);
assert.match(api, /\/commands\/\$\{encodeURIComponent\(commandId\)\}/);
assert.match(html, /app\.js\?v=20261231-line-shape-safe-snap-label-code/);
assert.match(css, /\.client-cmdhist-badge/);
assert.match(server, /\/api\/clients\/\{id\}\/commands/);
assert.match(server, /client_command_cancel/);
assert.match(server, /command_id/);

console.log('command history integration: Clients panel exposes escaped command history and cancel');
