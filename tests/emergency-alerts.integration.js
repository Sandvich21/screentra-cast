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
assert(index.includes('id="emergency-webhooks-card"'), 'webhooks section');
assert(index.includes('id="emergency-webhook-form"'), 'webhook create form');
assert(index.includes('id="emergency-webhook-secret-dialog"'), 'one-time secret dialog');
assert(index.includes('id="emergency-webhook-secret-copy"'), 'copy secret button');
assert(index.includes('id="emergency-alerts-list"'), 'alerts list');
assert(index.includes('id="emergency-webhook-copy-curl"'), 'copy curl example');
assert(index.includes('id="emergency-webhook-copy-python"'), 'copy python example');
assert(index.includes('app.js?v=20261228-emergency'), 'app.js cache bust');
assert(index.includes('emergency-admin.js?v=20261228-webhook'), 'emergency admin script');
assert(index.includes('api.js?v=20261228-webhook'), 'api cache bust');
assert.match(api, /listEmergencyAlerts/);
assert.match(api, /triggerEmergencyAlert/);
assert.match(api, /clearEmergencyAlert/);
assert.match(api, /listEmergencyWebhooks/);
assert.match(api, /createEmergencyWebhook/);
assert.match(api, /rotateEmergencyWebhook/);
assert.match(api, /\/api\/emergency\/alerts/);
assert.match(api, /\/api\/emergency\/webhooks/);
assert.match(admin, /window.confirm/);
assert.match(admin, /alertSourceLabel/);
assert.match(admin, /API\.getAccount/);
assert.match(admin, /resolveRole/);
assert.match(admin, /X-Screentra-Signature/);
assert.match(index, /Selected clients/);
assert.match(css, /\.emergency-active-banner/);
assert.match(css, /\.emergency-status-displayed/);
assert.match(css, /\.emergency-webhook-secret-dialog/);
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
    createElement: () => ({ select() {}, remove() {} }),
    body: { appendChild() {} },
  },
  navigator: {},
  console,
};
sandbox.window = sandbox;
vm.createContext(sandbox);
vm.runInContext(admin, sandbox);
assert.strictEqual(typeof sandbox.EmergencyAdmin.renderStatus, 'function');
assert.strictEqual(typeof sandbox.EmergencyAdmin.renderWebhooks, 'function');
assert.strictEqual(typeof sandbox.EmergencyAdmin.renderAlerts, 'function');
assert.match(sandbox.emergencyStatusPill('displayed'), /displayed/);
assert.match(sandbox.emergencyStatusPill('unsupported'), /unsupported/);
assert.strictEqual(sandbox.emergencyAlertSourceLabel({ source: 'manual' }), 'manual');
assert.strictEqual(sandbox.emergencyAlertSourceLabel({ source: 'webhook', triggered_by: 'Lobby panel' }), 'Lobby panel');

const host = { innerHTML: '' };
sandbox.document.getElementById = (id) => (id === 'emergency-alerts-list' ? host : (id === 'emergency-webhooks-list' ? { innerHTML: '', querySelectorAll: () => [] } : null));
sandbox.EmergencyAdmin.alerts = {
  active: [{ title: 'LOCKDOWN', source: 'webhook', triggered_by: 'Lobby panel', severity: 'critical', active: true, triggered_at: '2026-12-28T00:00:00Z' }],
  recent: [{ title: 'ALL CLEAR', source: 'manual', triggered_by: 'ada.admin', severity: 'info', active: false, triggered_at: '2026-12-27T00:00:00Z' }],
};
sandbox.EmergencyAdmin.renderAlerts();
assert.match(host.innerHTML, /Lobby panel/);
assert.match(host.innerHTML, /manual/);
assert.match(host.innerHTML, /LOCKDOWN/);

console.log('emergency alerts UI integration: page, banner, status pills, webhook admin, and source labels are wired');
