#!/usr/bin/env node
'use strict';
// Settings checkbox and Emergency nav visibility for the optional core Emergency page.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const index = fs.readFileSync(path.join(root, 'static/index.html'), 'utf8');
const app = fs.readFileSync(path.join(root, 'static/js/app.js'), 'utf8');
const api = fs.readFileSync(path.join(root, 'static/js/api.js'), 'utf8');
const auth = fs.readFileSync(path.join(root, 'static/js/auth.js'), 'utf8');
const permissions = fs.readFileSync(path.join(root, 'static/js/permissions.js'), 'utf8');
const css = fs.readFileSync(path.join(root, 'static/css/main.css'), 'utf8');

assert(index.includes('id="show-emergency-page-toggle"'), 'Settings checkbox exists');
assert(index.includes('Show Emergency page'), 'Settings checkbox label');
assert(index.includes('id="emergency-page-settings-card"'), 'Settings card exists');
assert(index.includes('id="emergency-page-settings-warning"'), 'hide warning exists');
assert(index.includes('id="nav-emergency"'), 'Emergency nav id');
assert(index.includes('id="emergency-page-disabled"'), 'admin disabled message');
assert(index.includes('disabled in Settings'), 'admin disabled copy');
assert(index.includes('id="page-not-found"'), 'not-found page for other roles');
assert(index.includes('id="auth-setup-show-emergency"'), 'first-run setup checkbox');
assert(index.includes('app.js?v=20261231-line-shape-safe-snap-label-code'), 'app.js cache bust');
assert(index.includes('api.js?v=20261230-emergency-page'), 'api.js cache bust');
assert(index.includes('permissions.js?v=20261230-emergency-page'), 'permissions.js cache bust');
assert(index.includes('auth.js?v=20261230-emergency-page'), 'auth.js cache bust');
assert(index.includes('main.css?v=20261230-emergency-page'), 'main.css cache bust');

assert.match(api, /\/api\/settings/);
assert.match(api, /getSettings/);
assert.match(api, /setSettings/);
assert.match(auth, /show_emergency_page/);
assert.match(app, /loadEmergencyPageSettings/);
assert.match(app, /applyEmergencyPageVisibility/);
assert.match(app, /openEmergencyRoute/);
assert.match(app, /ensureEmergencyRouteReady/);
assert.match(app, /toggle.dataset.dirty/);
assert(index.includes('emergency-disabled-header'), 'disabled message stacks under the heading');
assert.match(app, /disabled in Settings|Emergency page is hidden/);
assert.match(app, /hide_warning/);
assert.match(app, /window\.confirm/);
assert.match(app, /showNotFoundPage/);
assert.match(permissions, /EmergencyPageSettings/);
assert.match(css, /\.emergency-page-settings-warning/);

function navLink() {
  return {
    hidden: false,
    style: { display: '' },
    classList: { contains: () => false },
    dataset: { page: 'emergency' },
  };
}

const emergencyLink = navLink();
const sandbox = {
  window: {},
  document: {
    readyState: 'complete',
    querySelector(sel) {
      if (sel === '.nav-link[data-page="emergency"]') return emergencyLink;
      return { hidden: false, style: {}, disabled: false, textContent: '', title: '' };
    },
    querySelectorAll() { return []; },
    getElementById() { return null; },
    addEventListener() {},
  },
  fetch: async () => ({ ok: false }),
};
sandbox.window = sandbox;
sandbox.EmergencyPageSettings = { enabled: false, show_emergency_page: false };
vm.createContext(sandbox);
vm.runInContext(permissions, sandbox);
sandbox.ScreentraPermissions.state.role = 'admin';
sandbox.ScreentraPermissions.state.capabilities = [];
sandbox.ScreentraPermissions.applyNav(sandbox.document);
assert.strictEqual(emergencyLink.hidden, true, 'nav hidden when Emergency page setting is off');
assert.strictEqual(emergencyLink.style.display, 'none');

sandbox.EmergencyPageSettings = { enabled: true, show_emergency_page: true };
emergencyLink.hidden = true;
emergencyLink.style.display = 'none';
sandbox.ScreentraPermissions.applyNav(sandbox.document);
assert.strictEqual(emergencyLink.hidden, false, 'nav shown when Emergency page setting is on');

console.log('emergency page settings integration: checkbox, nav hide, warning, setup, and cache bust are wired');
