// Show on Trigger: editor section, player evaluation, midnight windows,
// duration expiry, multi-table AND/OR, and backward-compatible payloads.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');

const editor = read('static/js/editor-trigger.js');
const schema = read('static/js/inspector-schema.js');
const player = read('static/js/player.js');
const indexHtml = read('static/index.html');
const playerHtml = read('static/player.html');
const actor = read('player-client/scripts/screentra-player-actor.py');

assert.match(schema, /Show on Trigger/);
assert.match(editor, /data-show-on-trigger/);
assert.match(editor, /Enable Show on Trigger/);
assert.match(indexHtml, /editor-trigger\.js/);
assert.match(playerHtml, /show-on-trigger\.js/);
assert.match(player, /ShowOnTrigger/);
assert.match(player, /\/api\/data\/display\/triggers/);
assert.match(actor, /_ALLOWED_PENDING_COMMAND_FIELDS/);
assert.doesNotMatch(actor, /show_on_trigger/);

const sandbox = { window: {}, console, Date, Intl, localStorage: { store: {}, getItem(k) { return this.store[k] || null; }, setItem(k, v) { this.store[k] = String(v); } } };
sandbox.globalThis = sandbox;
vm.createContext(sandbox);
vm.runInContext(read('static/js/show-on-trigger.js'), sandbox);
const api = sandbox.window.ShowOnTrigger;
assert.ok(api, 'ShowOnTrigger loads');

assert.strictEqual(api.evaluate({ content: 'Hello' }, {}), true, 'missing trigger stays visible');
assert.strictEqual(api.evaluate({ show_on_trigger: { enabled: false } }, {}), true, 'disabled trigger stays visible');

const daily = {
  show_on_trigger: {
    enabled: true,
    time: { enabled: true, action: 'show', mode: 'daily', start_time: '22:00', end_time: '06:00', days: [1, 2, 3, 4, 5] }
  }
};
// Monday 2026-12-28 22:30 UTC, evaluated without a timezone so local getters are used.
const mondayNight = Date.parse('2026-12-28T22:30:00');
const tuesdayDawn = Date.parse('2026-12-29T05:30:00');
const tuesdayMorning = Date.parse('2026-12-29T07:00:00');
assert.strictEqual(api.evaluate(daily, { nowMs: mondayNight, timezone: '' }), true, 'overnight window is active after start');
assert.strictEqual(api.evaluate(daily, { nowMs: tuesdayDawn, timezone: '' }), true, 'overnight window continues after midnight');
assert.strictEqual(api.evaluate(daily, { nowMs: tuesdayMorning, timezone: '' }), false, 'overnight window ends after the off time');

const duration = {
  show_on_trigger: {
    enabled: true,
    time: { enabled: true, action: 'show', mode: 'duration', duration_start: '2026-12-29T10:00:00', duration_hours: 1, duration_minutes: 30 }
  }
};
assert.strictEqual(api.evaluate(duration, { nowMs: Date.parse('2026-12-29T10:15:00') }), true);
assert.strictEqual(api.evaluate(duration, { nowMs: Date.parse('2026-12-29T11:30:00') }), false, 'duration expires and reverts');

const snapshot = {
  tables: {
    status: { missing: false, columns: ['state', 'count'], rows: [{ id: 'r1', values: { state: 'open', count: 3 } }] },
    stock: { missing: false, columns: ['qty'], rows: [{ id: 'r2', values: { qty: 4 } }] }
  }
};
const multi = {
  show_on_trigger: {
    enabled: true,
    data: {
      enabled: true,
      action: 'show',
      root: {
        type: 'group', op: 'and', rules: [
          { type: 'compare', left: { kind: 'field', table_id: 'status', column: 'state', row: { mode: 'latest' } }, op: 'eq', right: { kind: 'const', value: 'open' } },
          { type: 'group', op: 'or', rules: [
            { type: 'compare', left: { kind: 'field', table_id: 'stock', column: 'qty', row: { mode: 'latest' } }, op: 'gte', right: { kind: 'const', value: 4 } },
            { type: 'compare', left: { kind: 'calc', op: 'sum', args: [
              { table_id: 'status', column: 'count', row: { mode: 'latest' } },
              { table_id: 'stock', column: 'qty', row: { mode: 'latest' } }
            ] }, op: 'gt', right: { kind: 'const', value: 10 } }
          ] }
        ]
      }
    }
  }
};
assert.strictEqual(api.evaluate(multi, { snapshot }), true, 'multi-table AND/OR with sum');

const missing = {
  show_on_trigger: {
    enabled: true,
    data: {
      enabled: true,
      action: 'show',
      root: { type: 'compare', left: { kind: 'field', table_id: 'gone', column: 'state' }, op: 'eq', right: { kind: 'const', value: 'open' } }
    }
  }
};
assert.strictEqual(api.evaluate(missing, { snapshot: { tables: {} } }), true, 'missing table defaults to shown');
assert.strictEqual(api.evaluate(missing, { snapshot: { tables: {} }, lastKnown: false }), false, 'missing table keeps last known hidden');

const both = {
  show_on_trigger: {
    enabled: true,
    time: { enabled: true, action: 'show', mode: 'daily', start_time: '08:00', end_time: '17:00', days: [] },
    data: { enabled: true, action: 'show', root: { type: 'compare', left: { kind: 'field', table_id: 'status', column: 'state' }, op: 'eq', right: { kind: 'const', value: 'open' } } }
  }
};
assert.strictEqual(api.evaluate(both, { snapshot, nowMs: Date.parse('2026-12-29T12:00:00'), timezone: '' }), true);
assert.strictEqual(api.evaluate(both, { snapshot, nowMs: Date.parse('2026-12-29T18:00:00'), timezone: '' }), false, 'time and data combine with AND');

const oldLayout = { id: 'layout-1', name: 'Old', widgets: [{ id: 'w1', widget_type: 'text', x: 3, y: 3, w: 60, h: 14, z: 1, props: { content: 'Hi' } }] };
assert.strictEqual(api.layoutHasTrigger(oldLayout), false, 'older layouts have no trigger');
assert.doesNotThrow(() => JSON.parse(JSON.stringify(oldLayout)));

console.log('show-on-trigger.integration.js: ok');
