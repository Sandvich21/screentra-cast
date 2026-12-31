#!/usr/bin/env node
'use strict';

const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const index = fs.readFileSync(path.join(root, 'static/index.html'), 'utf8');
const app = fs.readFileSync(path.join(root, 'static/js/app.js'), 'utf8');
const editor = fs.readFileSync(path.join(root, 'static/js/editor.js'), 'utf8');
const player = fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8');
const heartbeat = fs.readFileSync(path.join(root, 'player-client/scripts/screentra-player-heartbeat.py'), 'utf8');

assert(index.includes('app.js?v=20261231-line-shape-safe-snap-label-code'), 'app.js cache bust');
assert(index.includes('main.css?v=20261230-emergency-page'), 'main.css cache bust');
assert(editor.includes('prop-layout-publish-at'), 'layout publish-at control');
assert(editor.includes('prop-layout-expires-at'), 'layout expires-at control');
assert(editor.includes('item-publish-at'), 'layout-set entry publish-at control');
assert(editor.includes('item-expires-at'), 'layout-set entry expires-at control');
assert(editor.includes('contentExpiryBadgeHtml'), 'layout badges');
assert(app.includes('Expiring soon'), 'expiring soon badge label');
assert(app.includes('Scheduled'), 'scheduled badge label');
assert(app.includes('Expired'), 'expired badge label');
assert(app.includes('window.esc(status)'), 'badge text is escaped');
assert(player.includes('next_change_at'), 'browser player reads next_change_at');
assert(heartbeat.includes('next_change_at'), 'heartbeat reads next_change_at');

const sandbox = { window: {}, console };
sandbox.window = sandbox;
vm.createContext(sandbox);
vm.runInContext(app.slice(app.indexOf('window.esc'), app.indexOf('function scheduleTimeToMinutes')), sandbox);

assert.strictEqual(sandbox.contentExpiryStatus(null, null), '');
const soon = new Date(Date.now() + 2 * 60 * 60 * 1000).toISOString();
assert.strictEqual(sandbox.contentExpiryStatus(null, soon), 'Expiring soon');
const future = new Date(Date.now() + 72 * 60 * 60 * 1000).toISOString();
assert.strictEqual(sandbox.contentExpiryStatus(future, null), 'Scheduled');
const past = new Date(Date.now() - 60 * 1000).toISOString();
assert.strictEqual(sandbox.contentExpiryStatus(null, past), 'Expired');
const badge = sandbox.contentExpiryBadgeHtml(null, soon);
assert(badge.includes('Expiring soon'));
assert(!badge.includes('<script'));
const xss = sandbox.contentExpiryBadgeHtml('<img src=x onerror=alert(1)>', null);
assert(!xss.includes('<img'));

const local = sandbox.utcIsoToLocalInput('2026-12-27T18:30:00Z');
assert(local.includes('T'), 'utc converts to datetime-local');
const roundTrip = sandbox.localInputToUtcIso(local);
assert(roundTrip && roundTrip.endsWith('Z'), 'local converts back to UTC ISO');

console.log('content-expiry.integration.js: ok');
