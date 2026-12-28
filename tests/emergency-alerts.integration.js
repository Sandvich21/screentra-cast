#!/usr/bin/env node
'use strict';

const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const index = fs.readFileSync(path.join(root, 'static/index.html'), 'utf8');
const app = fs.readFileSync(path.join(root, 'static/js/app.js'), 'utf8');
const api = fs.readFileSync(path.join(root, 'static/js/api.js'), 'utf8');
const admin = fs.readFileSync(path.join(root, 'static/js/emergency-admin.js'), 'utf8');
const css = fs.readFileSync(path.join(root, 'static/css/main.css'), 'utf8');
const player = fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8');
const playerHtml = fs.readFileSync(path.join(root, 'static/player.html'), 'utf8');

assert(index.includes('data-page="emergency"'), 'Emergency nav item');
assert(index.includes('id="page-emergency"'), 'Emergency page');
assert(index.includes('id="emergency-trigger-form"'), 'trigger form');
assert(index.includes('id="emergency-status-table"'), 'status table');
assert(index.includes('id="emergency-active-banner"'), 'admin banner');
assert(index.includes('id="emergency-clear-btn"'), 'clear button');
assert(index.includes('app.js?v=20261228-emergency'), 'app.js cache bust');
assert(index.includes('emergency-admin.js?v=20261228-emergency'), 'emergency admin script');
assert.match(api, /listEmergencyAlerts/);
assert.match(api, /triggerEmergencyAlert/);
assert.match(api, /clearEmergencyAlert/);
assert.match(api, /\/api\/emergency\/alerts/);
assert.match(admin, /window.confirm/);
assert.match(index, /Selected clients/);
assert.match(css, /\.emergency-active-banner/);
assert.match(css, /\.emergency-status-displayed/);
assert.match(player, /applyEmergencyOverlay/);
assert.match(player, /emergency-ack/);
assert.match(playerHtml, /player.js\?v=20261228-emergency/);
assert.match(app, /EmergencyAdmin\.load/);
assert.match(app, /refreshEmergencyBanner/);

const sandbox = {
  window: {},
  document: {
    getElementById: () => null,
    querySelectorAll: () => [],
  },
  console,
};
sandbox.window = sandbox;
vm.createContext(sandbox);
vm.runInContext(admin, sandbox);
assert.strictEqual(typeof sandbox.EmergencyAdmin.renderStatus, 'function');
assert.match(sandbox.emergencyStatusPill('displayed'), /displayed/);
assert.match(sandbox.emergencyStatusPill('unsupported'), /unsupported/);

console.log('emergency alerts UI integration: page, banner, status pills, and player overlay hooks are wired');
