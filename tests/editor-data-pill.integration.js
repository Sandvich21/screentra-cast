// Canvas data-link pill and popover: label states, mapping, match-key sync,
// dropdown table choices, and Data-tab handoff without opening Data first.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const http = require('http');
const { chromeResult } = require('./support/chrome-cdp');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');
const editorSrc = read('static/js/editor.js');
const dataSrc = read('static/js/editor-data.js');
const html = read('static/index.html');
const css = read('static/css/editor.css');

assert.match(html, /editor\.css\?v=20261222-widget-data-scope/);
assert.match(html, /editor\.js\?v=20270101-embed-rss-data-table-menu/);
assert.match(html, /editor-data\.js\?v=20270101-data-table-menu/);
assert.match(html, /interactive-editor\.css\?v=20270101-data-table-menu/);
assert.match(editorSrc, /ixDataLinkLabelHtml/);
assert.match(editorSrc, /ixAfterCanvasRender/);
assert.doesNotMatch(editorSrc, /modernShell \? ';overflow:hidden'/);
assert.match(editorSrc, /ix-shell-clip/);
assert.match(css, /\.interactive-widget\.ix-shell[\s\S]*overflow:\s*visible/);
assert.match(read('static/css/interactive-editor.css'), /\.interactive-widget\.ix-shell \{ overflow:visible;/);
assert.match(read('static/css/interactive-editor.css'), /\.interactive-widget-content\.ix-shell-clip \{ overflow:hidden; \}/);
assert.match(dataSrc, /Connect table/);
assert.match(dataSrc, /Saves to column/);
assert.match(dataSrc, /Match row with this field/);
assert.match(dataSrc, /Pull choices from table/);
assert.match(dataSrc, /Show all choices/);
assert.match(dataSrc, /Hide rows that are filled or checked \(Yes\)/);
assert.match(dataSrc, /Only show rows that are filled or checked \(Yes\)/);
assert.match(dataSrc, /Column to check/);
assert.match(dataSrc, /false counts as unchecked\/available/);
assert.match(dataSrc, /blank counts as empty/);
assert.doesNotMatch(dataSrc, /Hide choices where a column is already filled/);
assert.doesNotMatch(dataSrc, /Hide choices whose field is filled/);
assert.match(dataSrc, /More data settings/);
assert.match(dataSrc, /Set up in Data tab/);
assert.match(css, /\.ix-data-pill/);
assert.match(css, /\.ix-data-popover/);

const saves = [];
const Editor = {
  renderLayoutCanvasProperties() {},
  _wirePaneSelector() {},
  renderLayoutWidgetProps() {},
  ixShowRevisions() {},
  saveCurrent() { saves.push('layout'); return Promise.resolve(); },
};
const sandbox = {
  Editor,
  window: {},
  document: { readyState: 'complete', addEventListener() {}, body: { contains() { return false; } }, querySelector() { return null; }, getElementById() { return null; } },
  localStorage: { getItem() { return null; }, setItem() {} },
  fetch(url, init) {
    saves.push({ url, method: (init && init.method) || 'GET' });
    return Promise.resolve({ ok: true, text: async () => JSON.stringify({ binding: { table_id: 'dir', row_update: { mode: 'update', match_key: 'laptop_number', match_widget_id: 'drop' } }, destinations: ['data'] }) });
  },
  console,
};
sandbox.window = sandbox;
sandbox.globalThis = sandbox;
vm.createContext(sandbox);
vm.runInContext(dataSrc, sandbox);
const IX = sandbox.window.EditorData;

assert.strictEqual(IX.isDataLinkWidget({ type: 'dropdown' }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'textbox' }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'checkbox' }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'checkbox-list' }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'radio' }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'directory-person' }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'checkin-lookup' }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'field-lookup' }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'scanner-input' }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'button' }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'keyboard' }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'data-table-display', props: { editable: true } }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'data-table-display', props: { display_only: false, editable: true } }, { interactive: true }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'data-table-display', props: { display_only: true } }, { interactive: true }), false);
assert.strictEqual(IX.isDataLinkWidget({ type: 'data-table-display', props: {} }, { interactive: true }), false);
assert.strictEqual(IX.isDataLinkWidget({ type: 'data-table-display', props: {} }, { interactive: false }), false);
assert.strictEqual(IX.isDataLinkWidget({ type: 'clock' }), false);
assert.strictEqual(IX.isDataLinkWidget({ type: 'image' }), false);
assert.strictEqual(IX.isDataLinkWidget({ type: 'text' }), false);
assert.strictEqual(IX.isDataLinkWidget({ type: 'video' }), false);

const fields = [
  { id: 'f-num', key: 'laptop_number', label: 'Laptop Number' },
  { id: 'f-name', key: 'checked_out_name', label: 'Checked-OUT Name' },
];
const drop = { id: 'drop', type: 'dropdown', props: { label: 'Laptop', data_field_id: 'f-num' } };
const name = { id: 'name', type: 'textbox', props: { label: 'Name' } };
const editor = {
  currentLayout: { id: 'L1', widgets: [drop, name] },
  getWidgetLabel: (t) => (t === 'dropdown' ? 'Drop-down' : t === 'textbox' ? 'Text Box' : t),
  _ixDraft: {
    layoutId: 'L1',
    table_id: 'dir',
    destinations: ['data'],
    row_update: { mode: 'update', match_key: 'laptop_number', match_widget_id: 'drop' },
    _fields: { tableId: 'dir', fields },
  },
};
const linked = IX.pillModel(editor, drop);
assert.strictEqual(linked.state, 'linked');
assert.strictEqual(linked.linkText, 'Laptop Number');
assert.strictEqual(linked.match, true);
assert.match(IX.pillInnerHtml(linked), /Drop-down/);
assert.match(IX.pillInnerHtml(linked), /Laptop Number/);
assert.match(IX.pillInnerHtml(linked), /Match/);

const unlinked = IX.pillModel(editor, name);
assert.strictEqual(unlinked.state, 'unlinked');
assert.strictEqual(unlinked.linkText, 'Unlinked');
assert.strictEqual(unlinked.match, false);

editor._ixDraft.table_id = null;
const noTable = IX.pillModel(editor, drop);
assert.strictEqual(noTable.state, 'no-table');
assert.strictEqual(noTable.linkText, 'Connect table');

editor._ixDraft.table_id = 'dir';
editor._ixDataTables = [{ id: 'dir', name: 'LaptopNumber Directory' }];
editor.getWidgetLabel = (t) => ({ dropdown: 'Drop-down', textbox: 'Text Box', button: 'Button', 'checkin-lookup': 'Check-in lookup', keyboard: 'Keyboard', radio: 'Radio Buttons', checkbox: 'Checkbox' }[t] || t);
const submitBtn = { id: 'submit', type: 'button', props: { action: 'submit_page', label: 'Submit' } };
const submitModel = IX.pillModel(editor, submitBtn);
assert.strictEqual(submitModel.linkText, 'Submit → LaptopNumber Directory');
assert.match(IX.pillInnerHtml(submitModel), /Button/);
assert.match(IX.pillInnerHtml(submitModel), /Submit → LaptopNumber Directory/);
const lookup = { id: 'lookup', type: 'checkin-lookup', props: { open_table_id: 'dir' } };
assert.strictEqual(IX.pillModel(editor, lookup).linkText, 'LaptopNumber Directory');
const sheet = { id: 'sheet', type: 'data-table-display', props: { editable: true, display_table_id: 'dir', display_columns: ['asset', 'room', 'status'] } };
assert.strictEqual(IX.pillModel(editor, sheet).linkText, 'LaptopNumber Directory · 3 cols');

const pagePath = path.join(root, 'static/_data-pill-ui-test.html');
const page = `<!doctype html><html><head>
<link rel="stylesheet" href="/css/editor.css">
<link rel="stylesheet" href="/css/interactive-widgets.css">
<link rel="stylesheet" href="/css/interactive-editor.css">
<style>
  #interactive-canvas-viewport { position:relative; width:900px; height:620px; overflow:auto; }
  #interactive-canvas { position:relative; width:860px; height:580px; background:#111; }
</style>
</head><body>
<div id="interactive-canvas-viewport"><div id="interactive-canvas" class="canvas"></div></div>
<div id="props"></div>
<pre id="result">pending</pre>
<script src="/js/inspector-schema.js"></script>
<script src="/js/interactive-widgets.js"></script>
<script src="/js/editor.js"></script>
<script src="/js/editor-data.js"></script>
<script>
const fetches = [];
window.fetch = async function (url, init) {
  const method = (init && init.method) || 'GET';
  fetches.push({ url: String(url), method });
  const json = (data) => Promise.resolve({ ok: true, text: async () => JSON.stringify(data), json: async () => data });
  if (String(url).includes('/data-binding') && method === 'GET') {
    return json({ binding: window.__binding, destinations: ['data'] });
  }
  if (String(url).includes('/data-binding') && method === 'PUT') {
    window.__savedBinding = JSON.parse(init.body);
    return json({ binding: window.__savedBinding, destinations: ['data'] });
  }
  if (String(url) === '/api/data/tables' || String(url).startsWith('/api/data/tables?')) {
    return json({ tables: [{ id: 'dir', name: 'LaptopNumber Directory' }, { id: 'rooms', name: 'Rooms' }] });
  }
  if (String(url).includes('/api/google-directory')) {
    return json({ configured: false });
  }
  if (String(url).includes('/api/data/tables/dir')) {
    return json({ table: { id: 'dir', name: 'LaptopNumber Directory' }, fields: [
      { id: 'f-num', key: 'laptop_number', label: 'Laptop Number', type: 'text' },
      { id: 'f-name', key: 'checked_out_name', label: 'Checked-OUT Name', type: 'text' },
      { id: 'f-out', key: 'signed_out', label: 'Signed out', type: 'bool' }
    ] });
  }
  if (String(url).includes('/api/data/tables/rooms')) {
    return json({ table: { id: 'rooms', name: 'Rooms' }, fields: [{ id: 'f-room', key: 'room', label: 'Room' }] });
  }
  return json({});
};

const drop = { id: 'drop', type: 'dropdown', widget_type: 'dropdown', x: 8, y: 18, w: 28, h: 10, z: 1, props: { label: 'Laptop drop-down', options_from: 'typed' } };
const other = { id: 'other', type: 'dropdown', widget_type: 'dropdown', x: 40, y: 18, w: 28, h: 10, z: 2, props: { label: 'Backup drop-down', options_from: 'table', data_field_id: 'f-name' } };
const name = { id: 'name', type: 'textbox', widget_type: 'textbox', x: 8, y: 36, w: 28, h: 10, z: 3, props: { label: 'Name' } };
const clock = { id: 'clock', type: 'clock', widget_type: 'clock', x: 8, y: 54, w: 20, h: 10, z: 4, props: {} };
const layout = { id: 'L1', name: 'Checkout', interactive: true, widgets: [drop, other, name, clock] };
window.__binding = { table_id: null, row_update: { mode: 'update', match_key: '', match_widget_id: 'other' } };

Editor.layouts = [layout];
Editor.currentLayout = layout;
Editor.currentLayoutId = 'L1';
Editor.selectedWidget = drop;
Editor.selectedWidgetId = 'drop';
Editor.selectedWidgetIds = ['drop'];
Editor.paneMode = 'widget';
Editor._ixDraft = null;
Editor.el = {
  canvas: document.getElementById('interactive-canvas'),
  props: document.getElementById('props'),
  publishStatus: document.createElement('div'),
};
Editor.saveCurrent = function () { window.__layoutSaves = (window.__layoutSaves || 0) + 1; return Promise.resolve(); };
Editor.renderProps = function () { window.__pane = this.paneMode; window.__focus = this.ixFocusWidgetId; };
Editor._syncKeyboardPreviewForSelection = function () {};
Editor.keyboardPreview = 'open';
Editor.renderCanvas = function () { paint(); };

function paint() {
  const canvas = Editor.el.canvas;
  canvas.innerHTML = layout.widgets.map((w) => Editor.renderLayoutWidget(w)).join('');
  Editor.bindLayoutWidgetNodes();
  Editor.ixAfterCanvasRender();
}

function wait(ms) { return new Promise((r) => setTimeout(r, ms)); }
function pill(id) { return document.querySelector('[data-data-pill="' + id + '"]'); }
function pop() { return document.querySelector('.ix-data-popover'); }

(async () => {
  const out = {};
  paint();
  await wait(80);
  out.clockPlain = !!document.querySelector('.interactive-widget[data-id="clock"] .interactive-widget-label-text') && !pill('clock');
  out.dropHasPill = !!pill('drop');
  out.noTable = pill('drop') && /Connect table/.test(pill('drop').textContent);
  out.dataTabNeverOpened = Editor.paneMode === 'widget' && !document.getElementById('ix-dest-root');

  pill('drop').click();
  await wait(120);
  out.popoverOpen = !!pop();
  out.hasTablePicker = !!(pop() && pop().querySelector('#ix-pill-table'));
  out.hasSetupLink = !!(pop() && pop().querySelector('[data-pill-setup]'));
  out.loadedWithoutDataTab = fetches.some((f) => f.url.includes('/data-binding')) && fetches.some((f) => f.url.includes('/api/data/tables'));

  const tableSel = pop().querySelector('#ix-pill-table');
  tableSel.value = 'dir';
  tableSel.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(120);
  out.tableChosen = Editor._ixDraft && Editor._ixDraft.table_id === 'dir';
  out.tableDirty = !!(Editor._ixDraft && Editor._ixDraft.dirty);
  out.noPrematureBindingSave = !fetches.some((f) => f.method === 'PUT' && f.url.includes('/data-binding'));
  out.pillAfterTable = pill('drop') && /Unlinked/.test(pill('drop').textContent);

  const col = pop().querySelector('#ix-pill-column');
  col.value = 'f-num';
  col.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  out.linked = pill('drop') && /Laptop Number/.test(pill('drop').textContent);
  out.mappedId = drop.props.data_field_id === 'f-num' || (drop.props.dest_fields && drop.props.dest_fields.data === 'f-num');

  pop().querySelector('[data-pill-role="match"]').click();
  await wait(40);
  out.matchOnDrop = Editor._ixDraft.row_update.match_widget_id === 'drop';
  out.previousMatchCleared = Editor._ixDraft.row_update.match_widget_id !== 'other';
  out.matchBadge = pill('drop') && /Match/.test(pill('drop').textContent);
  out.otherNoMatch = pill('other') && !/Match/.test(pill('other').textContent);
  out.matchKeyFilled = Editor._ixDraft.row_update.match_key === 'laptop_number';

  const pull = pop().querySelector('[data-pill-from-table]');
  pull.checked = true;
  pull.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(80);
  out.pullOn = drop.props.options_from === 'table';
  out.autoWiredTable = drop.props.options_table_id === 'dir';
  out.autoWiredValue = drop.props.options_value_key === 'laptop_number';
  out.hideToggle = !!(pop() && pop().querySelector('#ix-pill-filter'));
  const hide = pop().querySelector('#ix-pill-filter');
  out.defaultMatch = !!hide && hide.value === 'match_value' && hide.options[0] && hide.options[0].value === 'match_value';
  out.defaultNoneOp = !!(pop() && pop().querySelector('#ix-pill-filter-op option[value="empty"]'));
  hide.value = 'hide_filled';
  hide.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  const filled = pop().querySelector('#ix-pill-filled');
  out.filledPicker = !!filled;
  out.hideChoiceLabel = pop().textContent.indexOf('Hide rows that are filled or checked (Yes)') >= 0;
  out.filledColumnLabel = pop().textContent.indexOf('Column to check') >= 0;
  out.genericHelp = pop().textContent.indexOf('false counts as unchecked/available') >= 0
    && pop().textContent.indexOf('blank counts as empty') >= 0;
  filled.value = 'signed_out';
  filled.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  out.boolHelp = pop() && pop().textContent.indexOf('This Yes/No column hides a choice when it is Yes (true)') >= 0
    && pop().textContent.indexOf('No (false) counts as unchecked/available') >= 0;
  const filledAgain = pop().querySelector('#ix-pill-filled');
  filledAgain.value = 'checked_out_name';
  filledAgain.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  out.textHelp = pop() && pop().textContent.indexOf('This column hides a choice when it has a value') >= 0
    && pop().textContent.indexOf('Blank counts as empty') >= 0;
  out.hideFilled = drop.props.options_hide_filled === true && drop.props.options_filter_mode === 'hide_filled' && drop.props.options_filled_key === 'checked_out_name';
  const only = pop().querySelector('#ix-pill-filter');
  only.value = 'only_filled';
  only.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  out.onlyFilled = drop.props.options_filter_mode === 'only_filled' && drop.props.options_hide_filled === false && !!pop().querySelector('#ix-pill-filled');
  const match = pop().querySelector('#ix-pill-filter');
  match.value = 'match_value';
  match.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  out.matchValue = drop.props.options_filter_mode === 'match_value' && drop.props.options_hide_filled === false && !!pop().querySelector('#ix-pill-filter-invert');

  col.value = '';
  // re-query because popover repainted
  const col2 = pop().querySelector('#ix-pill-column');
  col2.value = '';
  col2.dispatchEvent(new Event('change', { bubbles: true }));
  await wait(40);
  out.unlinkedAgain = pill('drop') && /Unlinked/.test(pill('drop').textContent);

  pop().querySelector('[data-pill-save]').click();
  await wait(80);
  out.savedBinding = !!(window.__savedBinding && window.__savedBinding.table_id === 'dir' && window.__savedBinding.row_update.match_widget_id === 'drop');

  pill('drop').click();
  await wait(80);
  if (!pop()) pill('drop').click();
  await wait(80);
  pop().querySelector('[data-pill-more]').click();
  await wait(40);
  out.moreGoesToData = window.__pane === 'data' && window.__focus === 'drop' && !pop();

  document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  out.escapeClosed = !pop();

  function pillHit(id) {
    const el = pill(id);
    if (!el) return false;
    const r = el.getBoundingClientRect();
    if (r.width < 4 || r.height < 4) return false;
    const hit = document.elementFromPoint(r.left + Math.min(12, r.width / 2), r.top + r.height / 2);
    return !!(hit && (hit === el || el.contains(hit)));
  }
  function widgetOverflowVisible(id) {
    const node = document.querySelector('.interactive-widget[data-id="' + id + '"]');
    if (!node) return false;
    const cs = getComputedStyle(node);
    return cs.overflow !== 'hidden' && cs.overflowY !== 'hidden' && cs.overflowX !== 'hidden';
  }
  const samples = [
    { id: 'w-drop', type: 'dropdown', props: { label: 'Drop', options_from: 'typed' } },
    { id: 'w-text', type: 'textbox', props: { label: 'Text' } },
    { id: 'w-check', type: 'checkbox', props: { label: 'Agree' } },
    { id: 'w-list', type: 'checkbox-list', props: { label: 'Items', options: ['A'] } },
    { id: 'w-radio', type: 'radio', props: { label: 'Pick', options: ['One'] } },
    { id: 'w-dir', type: 'directory-person', props: { label: 'Name' } },
    { id: 'w-look', type: 'checkin-lookup', props: { open_table_id: 'dir', scan_widget_id: 'w-text' } },
    { id: 'w-btn', type: 'button', props: { label: 'Submit', action: 'submit_page' } },
    { id: 'w-keys', type: 'keyboard', props: { label: 'Keyboard', mode: 'full', visibility: 'always', dock: { show: 'always' } } },
    { id: 'w-table', type: 'data-table-display', props: { editable: true, display_table_id: 'dir' } },
    { id: 'w-styled', type: 'checkbox', props: { label: 'Styled', control_style: 'toggle' } },
  ];
  const displayOnly = [
    { id: 'w-clock', type: 'clock', props: {} },
    { id: 'w-image', type: 'image', props: { url: '' } },
    { id: 'w-plain', type: 'text', props: { content: 'Hello' } },
  ];
  async function exercise(theme, styledClassic) {
    const key = (theme ? 'modern' : 'classic') + (styledClassic ? '-styled' : '');
    layout.interactive_theme = theme ? RipleyInteractive.defaultTheme('dark') : null;
    const allVisible = [];
    const allOpen = [];
    for (const sample of samples) {
      if (styledClassic && sample.id !== 'w-styled') continue;
      if (!styledClassic && sample.id === 'w-styled' && !theme) {
        // choice-styled checkbox still uses ix-shell on a classic layout
      }
      const widget = Object.assign({ x: 12, y: 22, w: 36, h: 14, z: 1, widget_type: sample.type }, sample);
      layout.widgets = [widget];
      Editor.currentLayout = layout;
      Editor.selectedWidget = widget;
      Editor.selectedWidgetId = widget.id;
      Editor.selectedWidgetIds = [widget.id];
      paint();
      await wait(50);
      const node = document.querySelector('.interactive-widget[data-id="' + widget.id + '"]');
      const needsShell = !!(theme && ['button', 'dropdown', 'radio', 'checkbox', 'checkbox-list', 'textbox', 'directory-person', 'keyboard'].includes(sample.type)) || sample.id === 'w-styled';
      allVisible.push(!!pill(widget.id) && pillHit(widget.id) && widgetOverflowVisible(widget.id) && (!needsShell || (node && node.classList.contains('ix-shell'))));
      pill(widget.id).click();
      await wait(90);
      const opened = !!pop();
      let controls = opened;
      if (opened && ['dropdown', 'textbox', 'checkbox', 'checkbox-list', 'radio', 'directory-person'].includes(sample.type)) {
        controls = !!(pop().querySelector('#ix-pill-column') || pop().querySelector('#ix-pill-table'));
      } else if (opened && sample.type === 'button') {
        controls = !!pop().querySelector('#ix-pill-action') && /Submit/.test(pill(widget.id).textContent);
      } else if (opened && sample.type === 'checkin-lookup') {
        controls = !!(pop().querySelector('#checkin-scan') || pop().querySelector('[data-pill-more]'));
      } else if (opened && sample.type === 'keyboard') {
        controls = !!pop().querySelector('#ix-pill-keys');
      } else if (opened && sample.type === 'data-table-display') {
        controls = !!pop().querySelector('#ix-pill-display-table');
      }
      allOpen.push(opened && controls);
      if (pop()) document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    }
    out[key + 'PillsVisible'] = allVisible.every(Boolean);
    out[key + 'PopoversOpen'] = allOpen.every(Boolean);
    if (!allVisible.every(Boolean) || !allOpen.every(Boolean)) {
      out[key + 'VisibleDetail'] = allVisible;
      out[key + 'OpenDetail'] = allOpen;
    }
  }
  await exercise(false, false);
  await exercise(true, false);
  layout.interactive_theme = null;
  await exercise(false, true);
  layout.widgets = displayOnly.map((sample, i) => Object.assign({ x: 8, y: 16 + i * 16, w: 24, h: 10, z: 1, widget_type: sample.type }, sample));
  Editor.selectedWidget = layout.widgets[0];
  Editor.selectedWidgetId = layout.widgets[0].id;
  Editor.selectedWidgetIds = [layout.widgets[0].id];
  paint();
  await wait(40);
  out.displayWidgetsPlain = displayOnly.every((sample) => !pill(sample.id) && document.querySelector('.interactive-widget[data-id="' + sample.id + '"] .interactive-widget-label-text'));

  document.getElementById('result').textContent = JSON.stringify(out);
})().catch((error) => {
  document.getElementById('result').textContent = JSON.stringify({ error: String(error && error.stack || error) });
});
</script></body></html>`;
fs.writeFileSync(pagePath, page);

function serve() {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const url = new URL(req.url, 'http://127.0.0.1');
      const file = url.pathname === '/_data-pill-ui-test.html' ? pagePath : path.join(root, 'static', decodeURIComponent(url.pathname.replace(/^\//, '')));
      fs.readFile(file, (error, data) => {
        if (error) { res.writeHead(404); res.end(); return; }
        const type = file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : 'text/html';
        res.writeHead(200, { 'Content-Type': type });
        res.end(data);
      });
    });
    server.listen(0, '127.0.0.1', () => resolve(server));
  });
}

function readChromeResult(url) {
  return chromeResult(url, {
    profile: '/tmp/data-pill-ui-' + process.pid,
    urlIncludes: 'data-pill',
    timeoutMs: 70000,
    pollTimeoutMs: 45000,
  });
}

(async () => {
  const server = await serve();
  const url = 'http://127.0.0.1:' + server.address().port + '/_data-pill-ui-test.html';
  try {
    const raw = await readChromeResult(url);
    if (typeof raw !== 'string') throw new Error('chrome returned ' + JSON.stringify(raw).slice(0, 800));
    const out = JSON.parse(raw);
    assert.ifError(out.error);
    [
      'clockPlain', 'dropHasPill', 'noTable', 'dataTabNeverOpened', 'popoverOpen', 'hasTablePicker',
      'hasSetupLink', 'loadedWithoutDataTab', 'tableChosen', 'tableDirty', 'noPrematureBindingSave',
      'pillAfterTable', 'linked', 'mappedId', 'matchOnDrop', 'previousMatchCleared', 'matchBadge',
      'otherNoMatch', 'matchKeyFilled', 'pullOn', 'autoWiredTable', 'autoWiredValue', 'hideToggle',
      'defaultMatch', 'defaultNoneOp',
      'filledPicker', 'hideChoiceLabel', 'filledColumnLabel', 'genericHelp', 'boolHelp', 'textHelp', 'hideFilled', 'onlyFilled', 'matchValue', 'unlinkedAgain', 'savedBinding', 'moreGoesToData',
      'classicPillsVisible', 'classicPopoversOpen', 'modernPillsVisible', 'modernPopoversOpen',
      'classic-styledPillsVisible', 'classic-styledPopoversOpen', 'displayWidgetsPlain',
    ].forEach((key) => assert.strictEqual(out[key], true, key + ' failed: ' + JSON.stringify(out)));
    console.log('editor-data-pill.integration.js: ok');
  } finally {
    server.close();
    fs.rmSync(pagePath, { force: true });
  }
})().catch((error) => {
  fs.rmSync(pagePath, { force: true });
  console.error(error);
  process.exit(1);
});
