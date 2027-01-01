// Field lookup sits in the Interactive widgets palette. Legacy check-in lookup
// widgets still render, and the editor palette no longer offers Check-in lookup.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const read = (file) => fs.readFileSync(path.join(root, file), 'utf8');

const editorSrc = read('static/js/editor.js');
const dataSrc = read('static/js/editor-data.js');
assert.match(editorSrc, /\{ type: 'field-lookup', icon: '🔎', label: 'Field lookup' \}/);
const interactivePalette = editorSrc.slice(editorSrc.indexOf('const interactiveWidgets = ['), editorSrc.indexOf('const normalWidgets = ['));
const normalPalette = editorSrc.slice(editorSrc.indexOf('const normalWidgets = ['), editorSrc.indexOf('// Some legacy bundled add-ons'));
assert.doesNotMatch(interactivePalette, /checkin-lookup/);
assert.match(interactivePalette, /scanner-input/);
assert.match(interactivePalette, /field-lookup/);
assert.doesNotMatch(normalPalette, /field-lookup/);
assert.doesNotMatch(normalPalette, /scanner-input/);
assert.match(dataSrc, /isFieldLookupWidget/);
assert.match(read('static/js/player.js'), /\/api\/data\/display\/lookup/);
assert.match(read('src/interactive_data/lookup.rs'), /is_legacy_checkin_widget/);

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
vm.runInContext(read('static/js/interactive-widgets.js'), player, { filename: 'interactive-widgets.js' });
vm.runInContext(read('static/js/player.js'), player, { filename: 'player.js' });

const lookupHtml = player.buildWidgetHTML({
  id: 'who', widget_type: 'field-lookup', x: 8, y: 12, w: 40, h: 16,
  props: { label: 'Checked out to', empty_text: 'Enter a laptop number' },
});
assert.match(lookupHtml, /data-field-lookup="1"/);
assert.match(lookupHtml, /data-field-lookup-widget="who"/);
assert.match(lookupHtml, /Enter a laptop number/);
assert.doesNotMatch(lookupHtml, /data-interactive-widget-id="who"/, 'field lookup is a display widget');

const aliasHtml = player.buildWidgetHTML({
  id: 'alias', widget_type: 'checkin-lookup', x: 8, y: 12, w: 40, h: 16,
  props: { lookup_table_id: 'tbl', source_widget_id: 'scan', match_key: 'laptop', display_key: 'name' },
});
assert.match(aliasHtml, /data-field-lookup="1"/, 'checkin-lookup with field lookup props uses the new widget');

const legacyHtml = player.buildWidgetHTML({
  id: 'legacy', widget_type: 'checkin-lookup', x: 8, y: 12, w: 40, h: 16, props: { open_table_id: 'tbl' },
});
assert.match(legacyHtml, /data-checkin-lookup="1"/);
assert.match(legacyHtml, /data-interactive-widget-id="legacy"/);

const editorContext = {
  Date, Map, console,
  window: { matchMedia: () => ({ matches: false }) },
  document: {},
  fetch() { return Promise.resolve({ ok: true, json: () => Promise.resolve({ tables: [] }) }); },
};
vm.runInNewContext(`${read('static/js/editor.js')}; globalThis.__Editor = Editor;`, editorContext);
const Editor = editorContext.__Editor;
assert.strictEqual(Editor.getWidgetLabel('field-lookup'), 'Field lookup');
assert.strictEqual(Editor._isFieldLookup({ type: 'field-lookup', props: {} }), true);
assert.strictEqual(Editor._isLegacyCheckin({ type: 'checkin-lookup', props: { open_table_id: 'tbl' } }), true);
assert.strictEqual(Editor._isFieldLookup({ type: 'checkin-lookup', props: { lookup_table_id: 'tbl' } }), true);
const made = Editor.makeLayoutWidget('field-lookup', 'who', 10, 10);
assert.strictEqual(made.type, 'field-lookup');
assert.strictEqual(made.props.match_key, '');
assert.match(Editor._fieldLookupHtml({ id: 'who', type: 'field-lookup', props: made.props }), /Source widget/);

const dataSandbox = {
  Editor: { renderLayoutCanvasProperties() {}, _wirePaneSelector() {}, renderLayoutWidgetProps() {}, ixShowRevisions() {} },
  window: {},
  document: { readyState: 'complete', addEventListener() {}, body: { contains() { return false; } }, querySelector() { return null; }, getElementById() { return null; } },
  localStorage: { getItem() { return null; }, setItem() {} },
  fetch() { return Promise.resolve({ ok: true, text: async () => '{}' }); },
  console,
};
dataSandbox.window = dataSandbox;
dataSandbox.globalThis = dataSandbox;
vm.createContext(dataSandbox);
vm.runInContext(dataSrc, dataSandbox);
assert.strictEqual(dataSandbox.window.EditorData.isDataLinkWidget({ type: 'field-lookup' }), true);
assert.strictEqual(dataSandbox.window.EditorData.isFieldLookupWidget({ type: 'checkin-lookup', props: { lookup_table_id: 'tbl' } }), true);
assert.strictEqual(dataSandbox.window.EditorData.isLegacyCheckinWidget({ type: 'checkin-lookup', props: { open_table_id: 'tbl' } }), true);

console.log('field-lookup.integration.js: ok');
