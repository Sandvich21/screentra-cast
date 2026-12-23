// Display-only date/time formatting for Data-table widgets: presets, custom
// patterns, time zones, invalid values, inspector markup, and player rendering
// that leaves the stored ISO-8601 value untouched.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');
const SAMPLE = '2026-12-23T12:35:06.37+00:00';

const formatterSrc = read('static/js/data-table-datetime.js');
const playerSrc = read('static/js/player.js');
const editorSrc = read('static/js/editor.js');
const schemaSrc = read('static/js/inspector-schema.js');
const playerHtml = read('static/player.html');
const previewHtml = read('static/preview.html');
const indexHtml = read('static/index.html');

assert.match(playerHtml, /data-table-datetime\.js\?v=20261223-datetime-format/);
assert.match(previewHtml, /data-table-datetime\.js\?v=20261223-datetime-format/);
assert.match(indexHtml, /data-table-datetime\.js\?v=20261223-datetime-format/);
assert.match(editorSrc, /Date &amp; time format/);
assert.match(editorSrc, /data-datetime-format/);
assert.match(editorSrc, /data-datetime-custom/);
assert.match(editorSrc, /display-datetime-tz/);
assert.match(editorSrc, /As stored \(ISO\)/);
assert.match(editorSrc, /Display only\. Stored values stay ISO-8601/);
assert.match(playerSrc, /data-sheet-datetime/);
assert.match(playerSrc, /ripleyFormatSheetCell/);
assert.match(playerSrc, /Date\/time cells edit the stored ISO value/);
assert.match(playerSrc, /if \(typeof DataTableDateTime === 'undefined'\)/);
assert.match(playerSrc, /SAMPLE_DATETIME = '2026-12-23T12:35:06.37\+00:00'/);
assert.match(schemaSrc, /display_datetime_formats/);
assert.match(schemaSrc, /display_datetime_tz/);

const formatBox = { window: {}, console, Intl, Date };
formatBox.globalThis = formatBox;
vm.createContext(formatBox);
vm.runInContext(formatterSrc, formatBox);
const DT = formatBox.window.DataTableDateTime;
assert.ok(DT, 'formatter loads');

assert.strictEqual(DT.formatValue(SAMPLE, { format: 'raw', tz: 'utc' }), SAMPLE);
assert.strictEqual(DT.formatValue(SAMPLE, { format: 'short_datetime', tz: 'utc' }), '12/23/2026 12:35 PM');
assert.strictEqual(DT.formatValue(SAMPLE, { format: 'short_datetime_sec', tz: 'utc' }), '12/23/2026 12:35:06 PM');
assert.strictEqual(DT.formatValue(SAMPLE, { format: 'medium_datetime', tz: 'utc' }), 'Dec 23, 2026 12:35 PM');
assert.strictEqual(DT.formatValue(SAMPLE, { format: 'month_day_time', tz: 'utc' }), 'Dec 23, 12:35 PM');
assert.strictEqual(DT.formatValue(SAMPLE, { format: 'datetime_24', tz: 'utc' }), '2026-12-23 12:35');
assert.strictEqual(DT.formatValue(SAMPLE, { format: 'date_only', tz: 'utc' }), '12/23/2026');
assert.strictEqual(DT.formatValue(SAMPLE, { format: 'date_iso', tz: 'utc' }), '2026-12-23');
assert.strictEqual(DT.formatValue(SAMPLE, { format: 'time_12', tz: 'utc' }), '12:35 PM');
assert.strictEqual(DT.formatValue(SAMPLE, { format: 'time_12_sec', tz: 'utc' }), '12:35:06 PM');
assert.strictEqual(DT.formatValue(SAMPLE, { format: 'time_24', tz: 'utc' }), '12:35');
assert.strictEqual(DT.formatValue(SAMPLE, { format: 'custom', pattern: 'MMM D, YYYY h:mm A', tz: 'utc' }), 'Dec 23, 2026 12:35 PM');
assert.strictEqual(DT.formatValue(SAMPLE, { format: 'custom', pattern: 'YYYY-MM-DD HH:mm:ss', tz: 'utc' }), '2026-12-23 12:35:06');

assert.strictEqual(DT.formatValue(SAMPLE, { format: 'short_datetime', tz: 'server', serverTimeZone: 'America/New_York' }), '12/23/2026 7:35 AM');
assert.strictEqual(DT.formatValue(SAMPLE, { format: 'time_12', tz: 'server', serverTimeZone: 'America/New_York' }), '7:35 AM');
assert.notStrictEqual(
  DT.formatValue(SAMPLE, { format: 'time_12', tz: 'utc' }),
  DT.formatValue(SAMPLE, { format: 'time_12', tz: 'server', serverTimeZone: 'America/New_York' }),
  'UTC and a named server zone must be able to differ'
);

assert.strictEqual(DT.formatValue('2026-12-23', { format: 'date_only', tz: 'utc' }), '12/23/2026');
assert.strictEqual(DT.formatValue('2026-12-23', { format: 'date_iso', tz: 'utc' }), '2026-12-23');
assert.strictEqual(DT.formatValue('2026-12-23', { format: 'raw' }), '2026-12-23');

assert.strictEqual(DT.formatValue('', { format: 'time_12', tz: 'utc' }), '');
assert.strictEqual(DT.formatValue(null, { format: 'time_12', tz: 'utc' }), '');
assert.strictEqual(DT.formatValue('not a date', { format: 'short_datetime', tz: 'utc' }), 'not a date');
assert.strictEqual(DT.formatValue('Lab 1', { format: 'time_12', tz: 'utc' }), 'Lab 1');
assert.doesNotMatch(DT.formatValue('bogus', { format: 'medium_datetime', tz: 'utc' }), /Invalid Date|NaN/i);

assert.strictEqual(DT.previewSample('time_12', '', 'utc', '', 'datetime'), '12:35 PM');
assert.strictEqual(DT.formatCell(SAMPLE, { formats: { signout_time: 'time_12' }, tz: 'utc' }, 'signout_time'), '12:35 PM');
assert.strictEqual(DT.formatCell(SAMPLE, { formats: {}, tz: 'utc' }, 'signout_time'), SAMPLE, 'unconfigured columns stay raw ISO');

function makeEl(tag) {
  const el = {
    tagName: String(tag || 'div').toUpperCase(),
    children: [],
    attrs: {},
    dataset: {},
    className: '',
    classList: {
      add(...names) { names.forEach((n) => { if (!el.className.split(/\s+/).includes(n)) el.className = (el.className + ' ' + n).trim(); }); },
      remove(...names) { el.className = el.className.split(/\s+/).filter((n) => n && !names.includes(n)).join(' '); },
      toggle(name, on) { if (on) this.add(name); else this.remove(name); },
      contains(name) { return el.className.split(/\s+/).includes(name); },
    },
    style: {},
    textContent: '',
    value: '',
    checked: false,
    type: '',
    tabIndex: 0,
    listeners: {},
    parentElement: null,
    setAttribute(name, value) {
      this.attrs[name] = String(value);
      if (name.startsWith('data-')) {
        const key = name.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase());
        this.dataset[key] = String(value);
      }
    },
    getAttribute(name) { return this.attrs[name] == null ? null : this.attrs[name]; },
    removeAttribute(name) { delete this.attrs[name]; },
    appendChild(child) { child.parentElement = this; this.children.push(child); return child; },
    replaceChildren(...nodes) { this.children = []; this.textContent = ''; nodes.forEach((n) => this.appendChild(n)); },
    addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); },
    querySelectorAll(sel) {
      const out = [];
      const walk = (node) => {
        node.children.forEach((child) => {
          if (sel === '[data-interactive-value="value"]' && child.getAttribute('data-interactive-value') === 'value') out.push(child);
          walk(child);
        });
      };
      walk(this);
      return out;
    },
    querySelector(sel) { return this.querySelectorAll(sel)[0] || null; },
    closest() { return this.parentElement; },
    focus() { sandbox.document.activeElement = this; (this.listeners.focus || []).forEach((fn) => fn({})); },
    blur() { sandbox.document.activeElement = null; (this.listeners.blur || []).forEach((fn) => fn({})); },
    select() {},
    insertRow() {
      const row = makeEl('tr');
      this.appendChild(row);
      row.insertCell = () => { const cell = makeEl('td'); row.appendChild(cell); return cell; };
      return row;
    },
    insertCell() { const cell = makeEl(this.tagName === 'TR' && this.parentElement && this.parentElement.tagName === 'THEAD' ? 'th' : 'td'); this.appendChild(cell); return cell; },
    createTHead() { const head = makeEl('thead'); this.appendChild(head); return head; },
    createTBody() { const body = makeEl('tbody'); this.appendChild(body); return body; },
  };
  return el;
}

const sandbox = {
  console, URLSearchParams, AbortSignal, Date, Math, Number, String, JSON, Promise, Intl,
  setTimeout, clearTimeout, setInterval() {},
  playerDisplayIndex: 0,
  Headers: class Headers { constructor(init) { this.map = Object.assign({}, init || {}); } set(k, v) { this.map[k] = v; } },
  playerFetch: async () => ({ ok: true, json: async () => ({ received_at: 't2' }) }),
  readPlayerJsonBounded: async (r) => r.json(),
  window: { setTimeout, fetch: async () => ({ ok: true, status: 200, json: async () => ({ received_at: 't2' }) }), location: { pathname: '/preview.html', search: '?preview=1', hash: '' }, history: { replaceState() {} } },
  document: {
    activeElement: null,
    createElement: makeEl,
    getElementById: () => null,
    querySelectorAll: () => [],
    addEventListener() {},
    documentElement: { contains: () => true, style: {}, dataset: {}, clientWidth: 960 },
  },
};
sandbox.globalThis = sandbox;
sandbox.window.document = sandbox.document;
vm.createContext(sandbox);
vm.runInContext(formatterSrc, sandbox);
sandbox.window.DataTableDateTime = sandbox.DataTableDateTime || sandbox.window.DataTableDateTime;
vm.runInContext(playerSrc + '\nthis.ripleyRenderDataTable = ripleyRenderDataTable; this.buildWidgetHTML = buildWidgetHTML;', sandbox);

const html = sandbox.buildWidgetHTML({
  id: 'sheet-dt', widget_type: 'data-table-display', _layout_id: 'layout-1',
  props: {
    display_columns: ['asset', 'signout_time'],
    display_datetime_formats: { signout_time: 'time_12' },
    display_datetime_tz: 'utc',
  },
});
assert.match(html, /data-sheet-datetime=/);
assert.match(html, /signout_time/);
assert.match(html, /time_12/);

const preview = makeEl('div');
preview.dataset.tableDisplayEditable = '';
preview.setAttribute('data-sheet-datetime', JSON.stringify({
  formats: { signout_time: 'time_12' },
  custom: {},
  tz: 'utc',
  columns: ['asset', 'signout_time'],
}));
const previewData = {
  columns: ['Asset', 'Sign-out'],
  column_keys: ['asset', 'signout_time'],
  column_types: ['text', 'datetime'],
  rows: [['Projector A', SAMPLE]],
};
sandbox.ripleyRenderDataTable(preview, previewData.columns, previewData.rows, previewData, 'preview', '');
const previewCell = preview.children[0].children[1].children[0].children[1];
assert.strictEqual(previewCell.textContent, '12:35 PM', 'preview formats the datetime cell');
assert.strictEqual(previewData.rows[0][1], SAMPLE, 'preview leaves the API/ISO row value untouched');

const kiosk = makeEl('div');
kiosk.dataset.tableDisplayEditable = '1';
kiosk.dataset.tableDisplayLayout = 'layout-1';
kiosk.dataset.tableDisplayWidget = 'sheet-dt';
kiosk.setAttribute('data-sheet-datetime', JSON.stringify({
  formats: { signout_time: 'short_datetime' },
  custom: {},
  tz: 'server',
  columns: ['asset', 'signout_time'],
}));
sandbox.ripleyServerTimeZone = 'America/New_York';
vm.runInContext('ripleyServerTimeZone = "America/New_York";', sandbox);
const kioskData = {
  columns: ['Asset', 'Sign-out'],
  column_keys: ['asset', 'signout_time'],
  column_types: ['text', 'datetime'],
  rows: [['Projector A', SAMPLE]],
  raw_rows: [['Projector A', SAMPLE]],
  record_ids: ['rec-1'],
  row_versions: ['t1'],
  edit_fields: [
    { key: 'asset', label: 'Asset', type: 'text' },
    { key: 'signout_time', label: 'Sign-out', type: 'datetime' },
  ],
  editable_columns: ['signout_time'],
};
sandbox.ripleyRenderDataTable(kiosk, kioskData.columns, kioskData.rows, kioskData, 'player', 'client-1');
const kioskRow = kiosk.children[0].children[1].children[0];
assert.strictEqual(kioskRow.children[1].textContent, '12/23/2026 7:35 AM', 'kiosk formats with the server time zone');
assert.strictEqual(kioskData.rows[0][1], SAMPLE, 'kiosk leaves the displayed row source as ISO');
assert.strictEqual(kioskData.raw_rows[0][1], SAMPLE, 'kiosk leaves the raw record value as ISO');
kioskRow.children[1].listeners.click[0]();
const editor = kioskRow.children[1].children[0];
assert.ok(editor, 'tap opens an inline editor');
assert.strictEqual(editor.value, SAMPLE, 'datetime editor uses the stored ISO value, not the formatted display string');
assert.strictEqual(editor.getAttribute('data-table-edit-key'), 'signout_time');

const rawDefault = makeEl('div');
rawDefault.setAttribute('data-sheet-datetime', JSON.stringify({ formats: {}, custom: {}, tz: 'local', columns: ['signout_time'] }));
const rawData = { columns: ['Sign-out'], column_keys: ['signout_time'], rows: [[SAMPLE]] };
sandbox.ripleyRenderDataTable(rawDefault, rawData.columns, rawData.rows, rawData, 'preview', '');
assert.strictEqual(rawDefault.children[0].children[1].children[0].children[0].textContent, SAMPLE, 'default format stays As stored (ISO)');

console.log('data-table-datetime.integration.js: ok');
