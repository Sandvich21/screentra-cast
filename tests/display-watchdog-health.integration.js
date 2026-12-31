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
const css = fs.readFileSync(path.join(root, 'static/css/main.css'), 'utf8');
const watchdog = fs.readFileSync(path.join(root, 'player-client/scripts/screentra-player-watchdog.py'), 'utf8');

assert(index.includes('app.js?v=20261231-line-shape-safe-snap-label-code'), 'app.js cache bust');
assert(index.includes('main.css?v=20261230-emergency-page'), 'main.css cache bust');
assert.match(app, /client-display-health-pill/);
assert.match(app, /client-display-unhealthy-badge/);
assert.match(app, /client-display-static-toggle/);
assert.match(app, /Static sign/);
assert.match(api, /setDisplayWatchdogStatic/);
assert.match(api, /\/watchdog-static/);
assert.match(css, /\.client-display-tile-title > span:first-child/);
assert.match(css, /\.client-display-health-ok/);
assert.match(css, /\.client-display-health-blank/);
assert.match(css, /\.client-display-health-frozen/);
assert.match(css, /\.client-display-health-sleeping/);
assert.match(watchdog, /config\.get\('dynamic'\) is True/);
assert.match(watchdog, /config\.get\('watchdog_static'\) is True/);

const sandbox = { window: {}, console, Date };
sandbox.window = sandbox;
sandbox.esc = (v) => String(v == null ? '' : v).replace(/[&<>"'`]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;', '`': '&#96;' }[c]));
vm.createContext(sandbox);
vm.runInContext(
  app.slice(app.indexOf('function displayHealthValue'), app.indexOf('function tileHtml')),
  sandbox,
);

assert.strictEqual(sandbox.displayHealthValue({ health: 'blank' }), 'blank');
assert.strictEqual(sandbox.displayHealthValue({ health: null }), '');
assert.strictEqual(sandbox.displayHealthPillHtml({ health: null }), '');
assert.match(sandbox.displayHealthPillHtml({ health: 'ok' }), /Healthy/);
assert.match(sandbox.displayHealthPillHtml({ health: 'frozen', watchdog_reason: 'identical frames' }), /Frozen/);
assert.match(sandbox.displayHealthMeta({
  health: 'blank',
  health_since: '2026-12-27T06:00:00Z',
  watchdog_last_recovery: '2026-12-27T06:03:00Z',
  watchdog_reason: 'near-uniform frame',
}), /last recovery/);
assert.strictEqual(sandbox.clientHasUnhealthyDisplay([{ health: 'ok' }, { health: 'sleeping' }]), false);
assert.strictEqual(sandbox.clientHasUnhealthyDisplay([{ health: 'ok' }, { health: 'blank' }]), true);

console.log('display watchdog health integration: pills, unhealthy badge, and static-sign toggle are wired');
