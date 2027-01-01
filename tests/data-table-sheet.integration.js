// Excel-style Data-table widgets: spreadsheet CSS, read-only vs tap-to-edit
// player rendering, admin column order/locks/custom styles, and cache-busting.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');
const css = read('static/css/interactive-widgets.css');
const playerSrc = read('static/js/player.js');
const editorSrc = read('static/js/editor.js');
const dataSrc = read('static/js/editor-data.js');
const playerHtml = read('static/player.html');
const previewHtml = read('static/preview.html');
const indexHtml = read('static/index.html');

assert.match(css, /\.sc-sheet-table\s*\{[^}]*border-collapse:\s*collapse/);
assert.match(css, /\.sc-sheet-table th,\s*\n\.sc-sheet-table td\s*\{[^}]*border:\s*1px solid/);
assert.match(css, /\.sc-sheet-table th\s*\{[^}]*position:\s*sticky/);
assert.match(css, /nth-child\(even\)/);
assert.match(css, /--sc-sheet-bg/);
assert.match(css, /--sc-sheet-header-bg/);
assert.match(css, /--sc-sheet-zebra-bg/);
assert.match(css, /--sc-sheet-border/);
assert.match(css, /--sc-sheet-font-size/);
assert.match(css, /--sc-sheet-font-family/);
assert.match(css, /--sc-sheet-opacity/);
assert.match(css, /\.sc-sheet\s*\{[^}]*opacity:\s*1/);
assert.doesNotMatch(css, /\.sc-sheet\s*\{[^}]*opacity:\s*var\(--sc-sheet-opacity\)/);
assert.doesNotMatch(css, /\.sc-sheet-light/);
assert.doesNotMatch(css, /\.sc-sheet-dark/);
assert.doesNotMatch(css, /\.sc-sheet-auto/);
assert.match(css, /\.sc-sheet-cell-active/);
assert.match(css, /overflow:\s*auto/);

assert.match(playerSrc, /function ripleyRenderDataTable/);
assert.match(playerSrc, /sc-sheet-table/);
assert.match(playerSrc, /data-interactive-value/);
assert.match(playerSrc, /editable_columns/);
assert.match(playerSrc, /event\.key === 'Escape'/);
assert.match(playerSrc, /__keyboardBindValueInputs/);
assert.doesNotMatch(playerSrc, /actionHead\.textContent = 'Save'/);
assert.doesNotMatch(playerSrc, /data-table-display[\s\S]{0,400}style="width:100%;height:100%;overflow:auto/);

assert.match(editorSrc, /sc-sheet-preview/);
assert.match(editorSrc, /data-display-column-up/);
assert.match(editorSrc, /data-display-column-down/);
assert.match(editorSrc, /data-display-editable/);
assert.doesNotMatch(editorSrc, /id="display-theme"/);
assert.doesNotMatch(editorSrc, /Grid style/);
assert.match(editorSrc, /data-prop="background"/);
assert.match(editorSrc, /data-prop="header_background"/);
assert.match(editorSrc, /data-prop="header_color"/);
assert.match(editorSrc, /data-prop="zebra_color"/);
assert.match(editorSrc, /data-prop="border_color"/);
assert.match(editorSrc, /data-prop="opacity"/);
assert.match(editorSrc, /data-prop="font_size"/);
assert.match(editorSrc, /data-table-display/);
assert.match(editorSrc, /display_editable_columns/);
assert.match(editorSrc, /current\.push\(input\.value\)/);
assert.match(dataSrc, /cols \+ \(cols === 1 \? ' col' : ' cols'\)/);

assert.match(playerHtml, /interactive-widgets\.css\?v=20261223-required-fields/);
assert.match(playerHtml, /data-table-datetime\.js\?v=20261223-datetime-format/);
assert.match(playerHtml, /player\.js\?v=20270101-embed-rss-data-table-menu/);
assert.match(previewHtml, /interactive-widgets\.css\?v=20261223-required-fields/);
assert.match(previewHtml, /data-table-datetime\.js\?v=20261223-datetime-format/);
assert.match(previewHtml, /player\.js\?v=20270101-embed-rss-data-table-menu/);
assert.match(indexHtml, /interactive-widgets\.css\?v=20261223-required-fields/);
assert.match(indexHtml, /data-table-datetime\.js\?v=20261223-datetime-format/);
assert.match(indexHtml, /editor\.js\?v=20270101-embed-rss-data-table-menu/);
assert.match(indexHtml, /inspector-schema\.js\?v=20270101-embed-rss-data-table-menu/);
assert.match(indexHtml, /editor-data\.js\?v=20270101-data-table-menu/);
assert.match(editorSrc, /display-filter-invert/);
assert.match(editorSrc, /Is filled or checked \(Yes\)/);
assert.match(editorSrc, /Invert \(hide matching rows instead\)/);

function makeEl(tag) {
  const el = {
    tagName: String(tag || 'div').toUpperCase(),
    children: [],
    attrs: {},
    dataset: {},
    className: '',
    classList: {
      _owner: null,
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
          if (sel === 'tbody tr' && child.tagName === 'TR' && node.tagName === 'TBODY') out.push(child);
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
  Object.defineProperty(el, 'cells', { get() { return el.children.filter((c) => c.tagName === 'TD' || c.tagName === 'TH'); } });
  return el;
}

const sandbox = {
  console, URLSearchParams, AbortSignal, Date, Math, Number, String, JSON, Promise,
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
vm.runInContext(playerSrc + '\nthis.ripleyRenderDataTable = ripleyRenderDataTable; this.buildWidgetHTML = buildWidgetHTML;', sandbox);

const readOnly = makeEl('div');
readOnly.dataset.tableDisplayEditable = '';
sandbox.ripleyRenderDataTable(readOnly, ['Asset', 'Room'], [['Projector A', 'Lab 1']], { columns: ['Asset', 'Room'], rows: [['Projector A', 'Lab 1']] }, 'player', 'client-1');
assert.ok(readOnly.className.includes('sc-sheet'));
assert.ok(!readOnly.className.includes('sc-sheet-light'));
const readTable = readOnly.children[0];
assert.strictEqual(readTable.className, 'sc-sheet-table');
assert.deepStrictEqual(readTable.children[0].children[0].children.map((th) => th.textContent), ['Asset', 'Room']);
assert.strictEqual(readOnly.querySelectorAll('[data-interactive-value="value"]').length, 0);
const readCell = readTable.children[1].children[0].children[1];
assert.strictEqual(readCell.textContent, 'Lab 1');
assert.strictEqual((readCell.listeners.click || []).length, 0);
assert.ok(!readCell.classList.contains('sc-sheet-cell-editable'));

const html = sandbox.buildWidgetHTML({
  id: 'sheet-1', widget_type: 'data-table-display', _layout_id: 'layout-1',
  props: { display_theme: 'dark', editable: true },
});
assert.match(html, /class="sc-sheet sc-sheet-status"/);
assert.match(html, /--sc-sheet-bg:rgba\(13, 17, 23, 1\)/);
assert.match(html, /data-table-display-editable="1"/);
assert.doesNotMatch(html, /sc-sheet-dark/);
assert.doesNotMatch(html, /data-table-display-theme/);

const styled = sandbox.buildWidgetHTML({
  id: 'sheet-2', widget_type: 'data-table-display', _layout_id: 'layout-1',
  props: {
    background: '#112233', header_background: '#445566', header_color: '#f8fafc',
    zebra_color: '#1e293b', border_color: '#94a3b8', color: '#e2e8f0',
    opacity: 80, font_size: 18, font_family: 'Georgia, serif', editable: true,
  },
});
assert.match(styled, /--sc-sheet-bg:rgba\(17, 34, 51, 0\.8\)/);
assert.match(styled, /--sc-sheet-header-bg:rgba\(68, 85, 102, 0\.8\)/);
assert.match(styled, /--sc-sheet-header-color:#f8fafc/);
assert.match(styled, /--sc-sheet-zebra-bg:rgba\(30, 41, 59, 0\.8\)/);
assert.match(styled, /--sc-sheet-border:rgba\(148, 163, 184, 0\.8\)/);
assert.match(styled, /--sc-sheet-color:#e2e8f0/);
assert.match(styled, /--sc-sheet-opacity:0.8/);
assert.match(styled, /--sc-sheet-font-family:Georgia, serif/);
assert.match(styled, /--sc-sheet-font-size:/);

const interactive = makeEl('div');
interactive.dataset.tableDisplayEditable = '1';
interactive.dataset.tableDisplayLayout = 'layout-1';
interactive.dataset.tableDisplayWidget = 'sheet-1';
const data = {
  columns: ['Asset', 'Room', 'Status'],
  rows: [['Projector A', 'Lab 1', 'Ready']],
  raw_rows: [['Projector A', 'Lab 1', 'Ready']],
  record_ids: ['rec-1'],
  row_versions: ['t1'],
  edit_fields: [
    { key: 'asset', label: 'Asset', type: 'text' },
    { key: 'room', label: 'Room', type: 'text' },
    { key: 'status', label: 'Status', type: 'text' },
  ],
  editable_columns: ['room'],
};
sandbox.ripleyRenderDataTable(interactive, data.columns, data.rows, data, 'player', 'client-1');
assert.strictEqual(interactive.querySelectorAll('[data-interactive-value="value"]').length, 0, 'interactive grid is text at rest');
const bodyRow = interactive.children[0].children[1].children[0];
assert.strictEqual((bodyRow.children[0].listeners.click || []).length, 0, 'locked Asset cell has no tap-to-edit');
assert.ok(bodyRow.children[0].classList.contains('sc-sheet-cell-locked'));
assert.ok((bodyRow.children[1].listeners.click || []).length > 0, 'editable Room cell is tappable');
bodyRow.children[1].listeners.click[0]();
const editor = bodyRow.children[1].children[0];
assert.ok(editor, 'tap opens an inline editor');
assert.strictEqual(editor.getAttribute('data-interactive-value'), 'value');
assert.strictEqual(editor.getAttribute('data-table-edit-key'), 'room');
editor.value = 'Lab 9';
editor.listeners.keydown[0]({ key: 'Escape', preventDefault() {} });
assert.strictEqual(bodyRow.children[1].textContent, 'Lab 1', 'Escape restores the previous value');
assert.strictEqual(bodyRow.children[1].children.length, 0);

bodyRow.children[1].listeners.click[0]();
const editor2 = bodyRow.children[1].children[0];
assert.strictEqual(editor2.getAttribute('data-interactive-value'), 'value');
assert.ok(editor2.listeners.keydown && editor2.listeners.blur, 'inline editor saves on Enter or blur');

console.log('data-table-sheet.integration.js: ok');
