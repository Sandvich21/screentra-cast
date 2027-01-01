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
assert(index.includes('id="emergency-cap-card"'), 'CAP feeds section');
assert(index.includes('id="emergency-cap-form"'), 'CAP feed form');
assert(index.includes('OKC109'), 'NWS county helper example');
assert(index.includes('id="emergency-cap-test-result"'), 'CAP test fetch result');
assert(index.includes('Weather / CAP feeds'), 'CAP feeds heading');
assert(index.includes('app.js?v=20270101-embed-rss'), 'app.js cache bust');
assert(index.includes('emergency-admin.js?v=20261228-cap'), 'emergency admin script');
assert(index.includes('api.js?v=20270101-embed-inspector-palette'), 'api cache bust');
assert.match(api, /listEmergencyAlerts/);
assert.match(api, /triggerEmergencyAlert/);
assert.match(api, /clearEmergencyAlert/);
assert.match(api, /listEmergencyWebhooks/);
assert.match(api, /createEmergencyWebhook/);
assert.match(api, /rotateEmergencyWebhook/);
assert.match(api, /\/api\/emergency\/alerts/);
assert.match(api, /\/api\/emergency\/webhooks/);
assert.match(api, /listEmergencyCapFeeds/);
assert.match(api, /testEmergencyCapFeed/);
assert.match(api, /\/api\/emergency\/cap-feeds/);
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
assert.match(playerHtml, /player.js\?v=20270101-embed-rss-data-table-menu/);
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
assert.strictEqual(sandbox.emergencyAlertSourceLabel({ source: 'cap', triggered_by: 'OK County CAP' }), 'CAP: OK County CAP');

const host = { innerHTML: '' };
sandbox.document.getElementById = (id) => (id === 'emergency-alerts-list' ? host : (id === 'emergency-webhooks-list' ? { innerHTML: '', querySelectorAll: () => [] } : null));
sandbox.EmergencyAdmin.alerts = {
  active: [{ title: 'LOCKDOWN', source: 'webhook', triggered_by: 'Lobby panel', severity: 'critical', active: true, triggered_at: '2026-12-28T00:00:00Z' }],
  recent: [
    { title: 'ALL CLEAR', source: 'manual', triggered_by: 'ada.admin', severity: 'info', active: false, triggered_at: '2026-12-27T00:00:00Z' },
    { title: 'Tornado Warning', source: 'cap', triggered_by: 'OK County CAP', severity: 'critical', active: false, triggered_at: '2026-12-28T12:00:00Z' },
  ],
};
sandbox.EmergencyAdmin.renderAlerts();
assert.match(host.innerHTML, /Lobby panel/);
assert.match(host.innerHTML, /manual/);
assert.match(host.innerHTML, /LOCKDOWN/);
assert.match(host.innerHTML, /CAP: OK County CAP/);

const capHost = { innerHTML: '', querySelectorAll: () => [] };
sandbox.document.getElementById = (id) => {
  if (id === 'emergency-cap-feeds-list') return capHost;
  if (id === 'emergency-cap-lock') return { textContent: '' };
  if (id === 'account-menu-role') return { textContent: 'admin' };
  return null;
};
sandbox.EmergencyAdmin.capFeeds = [{
  id: 'cap-1',
  name: 'OK County CAP',
  kind: 'nws',
  enabled: true,
  last_status: 'ok',
  last_polled_at: '2026-12-28T12:00:00Z',
  mappings: [{ area_type: 'ugc_county', area_value: 'OKC109', target_scope: 'site', target_value: 'HQ' }],
}];
sandbox.EmergencyAdmin.renderCapFeeds({ lock: { lock_holder: 'node-a:1' }, user_agent: 'ScreentraCast-test' });
assert.match(capHost.innerHTML, /OK County CAP/);
assert.match(capHost.innerHTML, /OKC109/);
assert.match(capHost.innerHTML, /Test fetch/);

console.log('emergency alerts UI integration: page, banner, status pills, webhook admin, CAP feeds, and source labels are wired');
