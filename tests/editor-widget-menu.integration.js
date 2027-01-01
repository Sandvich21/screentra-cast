// Data table Display only, Data table only in Interactive widgets, Field lookup
// in Interactive widgets, and the Time submenu.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const read = (file) => fs.readFileSync(path.join(root, file), 'utf8');

const editorSrc = read('static/js/editor.js');
const dataSrc = read('static/js/editor-data.js');
const playerSrc = read('static/js/player.js');
const schemaSrc = read('static/js/inspector-schema.js');

const interactivePalette = editorSrc.slice(editorSrc.indexOf('const interactiveWidgets = ['), editorSrc.indexOf('const normalWidgets = ['));
const normalPalette = editorSrc.slice(editorSrc.indexOf('const normalWidgets = ['), editorSrc.indexOf('// Some legacy bundled add-ons'));
const timeWidgets = editorSrc.slice(editorSrc.indexOf('const timeWidgets = ['), editorSrc.indexOf('const interactiveWidgets = ['));

assert.match(editorSrc, /const dataTable = \{ type: 'data-table', icon: '▦', label: 'Data table' \}/);
assert.doesNotMatch(normalPalette, /dataTable/);
assert.doesNotMatch(normalPalette, /data-table/);
assert.doesNotMatch(normalPalette, /Data table/);
assert.doesNotMatch(normalPalette, /data-table-display/);
assert.doesNotMatch(normalPalette, /Data-table display/);
assert.doesNotMatch(normalPalette, /field-lookup/);
assert.match(normalPalette, /label: 'Time'/);
assert.match(normalPalette, /submenu: timeWidgets/);
assert.doesNotMatch(normalPalette, /type: 'clock'/);
assert.doesNotMatch(normalPalette, /type: 'date'/);
assert.doesNotMatch(normalPalette, /type: 'countdown'/);
assert.match(timeWidgets, /type: 'clock'/);
assert.match(timeWidgets, /type: 'date'/);
assert.match(timeWidgets, /type: 'countdown'/);
assert.match(interactivePalette, /dataTable/);
assert.match(interactivePalette, /type: 'field-lookup'/);
assert.match(editorSrc, /data-prop="display_only"/);
assert.match(editorSrc, /Display only/);
assert.match(editorSrc, /w\.type === 'data-table-display'/);
assert.match(editorSrc, /if \(w\.type === 'data-table-display'\)/);
assert.match(playerSrc, /data-table-display-only/);
assert.match(playerSrc, /p\.display_only/);
assert.match(schemaSrc, /display_only/);
assert.match(read('migrations/postgres/0051_data_table_display_only.sql'), /display_only/);
assert.match(read('src/postgres.rs'), /0051_data_table_display_only/);

const dataSandbox = {
  Editor: { renderLayoutCanvasProperties() {}, currentLayout: { interactive: false } },
  window: {},
  document: { readyState: 'loading', addEventListener() {} },
  fetch: async () => ({ ok: true, text: async () => JSON.stringify({ tables: [] }) }),
  console,
};
dataSandbox.globalThis = dataSandbox;
vm.createContext(dataSandbox);
vm.runInContext(dataSrc, dataSandbox);
const IX = dataSandbox.window.EditorData;
const displayWidget = JSON.parse(JSON.stringify(IX.widgetFromPaletteType('data-table')));
assert.strictEqual(displayWidget.type, 'data-table-display');
assert.strictEqual(displayWidget.props.display_only, true);
assert.strictEqual(displayWidget.props.editable, false);
dataSandbox.Editor.currentLayout = { interactive: true };
const editWidget = JSON.parse(JSON.stringify(IX.widgetFromPaletteType('data-table')));
assert.strictEqual(editWidget.props.display_only, false);
assert.strictEqual(editWidget.props.editable, true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'data-table-display', props: { display_only: true } }, { interactive: true }), false);
assert.strictEqual(IX.isDataLinkWidget({ type: 'data-table-display', props: { display_only: false, editable: true } }, { interactive: true }), true);
assert.strictEqual(IX.isDataLinkWidget({ type: 'data-table-display', props: {} }, { interactive: false }), false);

function playerSandbox() {
  const location = { pathname: '/preview.html', search: '', hash: '', href: '/preview.html' };
  const sandbox = {
    console, URLSearchParams, CustomEvent, setTimeout, clearTimeout, location,
    history: { replaceState() {} },
    document: {
      documentElement: { dataset: {} },
      querySelector: () => null,
      querySelectorAll: () => [],
      getElementById: () => null,
      addEventListener() {},
      removeEventListener() {},
    },
  };
  sandbox.window = { location, history: sandbox.history, matchMedia: () => ({ matches: false }) };
  vm.createContext(sandbox);
  return sandbox;
}

const player = playerSandbox();
vm.runInContext(playerSrc, player, { filename: 'player.js' });
const displayHtml = player.buildWidgetHTML({
  id: 'sheet-ro', widget_type: 'data-table-display', _layout_id: 'layout-1',
  props: { display_only: true, color: '#e2e8f0', font_size: 18, font_family: 'Georgia, serif' },
});
assert.match(displayHtml, /data-table-display-only="1"/);
assert.doesNotMatch(displayHtml, /data-table-display-editable="1"/);
assert.match(displayHtml, /Georgia, serif/);
const editHtml = player.buildWidgetHTML({
  id: 'sheet-rw', widget_type: 'data-table-display', _layout_id: 'layout-1',
  props: { display_only: false, editable: true },
});
assert.match(editHtml, /data-table-display-editable="1"/);
assert.doesNotMatch(editHtml, /data-table-display-only="1"/);
const legacyHtml = player.buildWidgetHTML({
  id: 'sheet-legacy', widget_type: 'data-table-display', _layout_id: 'layout-1',
  props: { editable: true },
});
assert.match(legacyHtml, /data-table-display-editable="1"/, 'older editable payloads still edit');

console.log('editor-widget-menu.integration.js: ok');
