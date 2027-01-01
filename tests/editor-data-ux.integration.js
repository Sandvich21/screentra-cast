// Data-tab UX helpers: match-key sync, field-by-field auto-wire without saving,
// presets, insert-mode payload preservation, and mismatch warnings.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const read = (f) => fs.readFileSync(path.join(__dirname, '..', 'static', f), 'utf8');
const dataSrc = read('js/editor-data.js');
const editorSrc = read('js/editor.js');
const html = read('index.html');

assert.match(dataSrc, /When submitted,/);
assert.match(dataSrc, /Laptop sign-out/);
assert.match(dataSrc, /Laptop return/);
assert.match(dataSrc, /New submission/);
assert.match(dataSrc, /More options \(optional\)/);
assert.match(dataSrc, /Block checkout when this field is filled/);
assert.match(dataSrc, /Choose a widget\.\.\./);
assert.match(editorSrc, /Column to check/);
assert.match(editorSrc, /Hide rows that are filled or checked \(Yes\)/);
assert.match(editorSrc, /Only show rows that are filled or checked \(Yes\)/);
assert.match(editorSrc, /false counts as unchecked\/available/);
assert.match(editorSrc, /blank counts as empty/);
assert.match(editorSrc, /More list options/);
assert.match(editorSrc, /Using the layout's table/);
assert.doesNotMatch(editorSrc, /Field to check/);
assert.match(html, /editor\.css\?v=20261222-widget-data-scope/);
assert.match(html, /editor\.js\?v=20270101-embed-rss-data-table-menu/);
assert.match(html, /editor-data\.js\?v=20270101-data-table-menu/);
assert.match(dataSrc, /Also set these columns on submit/);
assert.match(dataSrc, /\+ Add column to set/);
assert.match(dataSrc, /liveLayout/);
assert.match(dataSrc, /liveWidget/);

const saves = [];
const Editor = {
  renderLayoutCanvasProperties() {},
  _wirePaneSelector() {},
  renderLayoutWidgetProps() {},
  ixShowRevisions() {},
  deleteSelectedWidget() { this.currentLayout.widgets = (this.currentLayout.widgets || []).filter((w) => w.id !== this.selectedWidgetId); },
  saveCurrent() { saves.push('layout'); return Promise.resolve(); },
};
const sandbox = {
  Editor,
  window: {},
  document: { readyState: 'complete', addEventListener() {}, body: { contains() { return false; } } },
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

const fields = [
  { id: 'f-num', key: 'laptop_number', label: 'Laptop Number' },
  { id: 'f-name', key: 'checked_out_name', label: 'Checked-OUT Name' },
  { id: 'f-out', key: 'checked_out_at', label: 'Checked-OUT Time' },
  { id: 'f-in', key: 'checked_in_at', label: 'Checked-IN Time' },
];
const tables = [
  { id: 'dir', name: 'LaptopNumber Directory' },
  { id: 'rooms', name: 'Rooms' },
];
const layout = {
  id: 'L1',
  widgets: [
    { id: 'drop', type: 'dropdown', props: { label: 'Laptop drop-down', options_from: 'table', options_table_id: 'dir', options_value_key: 'laptop_number', data_field_id: 'f-num' } },
    { id: 'name', type: 'textbox', props: { label: 'Name', data_field_id: 'f-name' } },
  ],
};
const draft = () => ({
  layoutId: 'L1',
  table_id: 'dir',
  destinations: ['data'],
  row_update: { mode: 'update', match_key: 'laptop_number', match_widget_id: 'drop', on_occupied: 'refuse', guard_key: 'checked_out_name', clear_keys: [], log_table_id: '', stamp_key: 'checked_out_at' },
});

// Match-key sync: only one widget, sentence and role share the same id.
const D = draft();
IX.setMatchWidget(D, 'name');
assert.strictEqual(D.row_update.match_widget_id, 'name');
IX.setMatchWidget(D, 'drop');
assert.strictEqual(D.row_update.match_widget_id, 'drop');
IX.setMatchWidget(D, '');
assert.strictEqual(D.row_update.match_widget_id, '');

// Opening a layout with a missing match widget must not clear it.
const missing = draft();
missing.row_update.match_widget_id = 'gone';
assert.strictEqual(IX.matchWidgetMissing(missing, layout), true);
assert.strictEqual(missing.row_update.match_widget_id, 'gone', 'opening a layout must not clear a missing match widget');
assert.ok(IX.clientWarnings(layout, missing, tables, fields).some((w) => /Choose a widget|match widget was removed/i.test(w.text)));

// Deleting the match widget clears the in-memory id.
const doomed = draft();
assert.strictEqual(IX.clearDeletedMatchWidget(doomed, ['name']), true);
assert.strictEqual(doomed.row_update.match_widget_id, '');

// Auto-wire table and value column independently, and never save.
saves.length = 0;
const follow = { id: 'drop', type: 'dropdown', props: { options_from: 'table', options_table_id: 'old', options_value_key: 'old_key' } };
const custom = { id: 'other', type: 'dropdown', props: { options_from: 'table', options_table_id: 'rooms', options_value_key: 'room' } };
const empty = { id: 'fresh', type: 'dropdown', props: { options_from: 'table' } };
const wiredLayout = { id: 'L1', widgets: [follow, custom, empty] };
const wiredDraft = { table_id: 'dir', row_update: { mode: 'update', match_key: 'laptop_number' } };
IX.autoWireDropdowns(wiredLayout, wiredDraft, { tableChanged: true, prevTableId: 'old', prevMatchKey: 'old_key' });
assert.strictEqual(follow.props.options_table_id, 'dir');
assert.strictEqual(follow.props.options_value_key, 'laptop_number');
assert.strictEqual(custom.props.options_table_id, 'rooms', 'a custom table override is kept');
assert.strictEqual(custom.props.options_value_key, 'room', 'a custom value column is kept');
assert.strictEqual(empty.props.options_table_id, 'dir');
assert.strictEqual(empty.props.options_value_key, 'laptop_number');
assert.deepStrictEqual(saves, [], 'auto-wire must not persist widgets or bindings');

follow.props.options_value_key = 'laptop_number';
wiredDraft.row_update.match_key = 'asset_tag';
IX.autoWireDropdowns(wiredLayout, wiredDraft, { matchKeyChanged: true, prevMatchKey: 'laptop_number' });
assert.strictEqual(follow.props.options_value_key, 'asset_tag');
assert.strictEqual(custom.props.options_value_key, 'room');
assert.deepStrictEqual(saves, []);

// Auto-fill a newly table-backed dropdown from the layout, even before the Data tab painted.
const fresh = { id: 'new', type: 'dropdown', props: { options_from: 'table' } };
assert.strictEqual(IX.autoFillDropdown(fresh, wiredDraft), true);
assert.strictEqual(fresh.props.options_table_id, 'dir');
assert.strictEqual(fresh.props.options_value_key, 'asset_tag');
assert.strictEqual(fresh.props.options_filter_mode, 'match_value');
assert.deepStrictEqual(saves, []);

(async () => {
  const editor = { currentLayout: { id: 'L2', widgets: [] }, _ixDraft: null };
  const loaded = await IX.ensureLayoutDraft(editor);
  assert.strictEqual(loaded.table_id, 'dir');
  assert.strictEqual(loaded.row_update.match_key, 'laptop_number');
  const late = { id: 'late', type: 'dropdown', props: { options_from: 'table' } };
  IX.autoFillDropdown(late, loaded);
  assert.strictEqual(late.props.options_table_id, 'dir');
  assert.ok(!saves.some((item) => item && item.method === 'PUT'), 'loading the draft for auto-fill must not save');
})().then(() => {
  // Mismatch warning and one-click fix stay in memory.
  custom.props.options_table_id = 'rooms';
  const mismatches = IX.dropdownMismatches(wiredLayout, { table_id: 'dir', row_update: { mode: 'update', match_key: 'asset_tag' } }, tables);
  assert.ok(mismatches.some((item) => item.widgetId === 'other' && /Rooms/.test(item.text) && /Use LaptopNumber Directory/.test(item.fix)));
  IX.applyDropdownFix(wiredLayout, mismatches.find((item) => item.widgetId === 'other'));
  assert.strictEqual(custom.props.options_table_id, 'dir');

  // Presets: empty setup applies without treating it as an overwrite; guessed columns are marked suggested.
  const emptyDraft = { table_id: 'dir', row_update: { mode: 'insert', match_key: '', match_widget_id: '', on_occupied: 'refuse', guard_key: '', clear_keys: [], log_table_id: '', stamp_key: '' } };
  assert.strictEqual(IX.updateSettingsAreDefault(emptyDraft), true);
  const presetLayout = JSON.parse(JSON.stringify(layout));
  IX.applyPreset('signout', emptyDraft, presetLayout, fields);
  assert.strictEqual(emptyDraft.row_update.mode, 'update');
  assert.strictEqual(emptyDraft.row_update.on_occupied, 'refuse');
  assert.strictEqual(emptyDraft.row_update.guard_key, 'checked_out_name');
  assert.strictEqual(emptyDraft.row_update.stamp_key, 'checked_out_at');
  assert.strictEqual(emptyDraft._suggested.guard_key, true);
  assert.strictEqual(emptyDraft._suggested.stamp_key, true);
  assert.strictEqual(IX.updateSettingsAreDefault(emptyDraft), false);

  const returnDraft = { table_id: 'dir', row_update: { mode: 'insert', match_key: '', match_widget_id: '', on_occupied: 'refuse', guard_key: '', clear_keys: [], log_table_id: '', stamp_key: '' } };
  const returnLayout = JSON.parse(JSON.stringify(layout));
  const returnResult = IX.applyPreset('return', returnDraft, returnLayout, fields);
  assert.strictEqual(returnDraft.row_update.on_occupied, 'overwrite');
  assert.ok(returnDraft.row_update.clear_keys.includes('checked_out_name'));
  assert.ok(!returnDraft.row_update.clear_keys.includes('laptop_number'), 'Laptop return must not clear the match column');
  assert.strictEqual(returnDraft.row_update.stamp_key, 'checked_in_at');
  assert.strictEqual(returnResult.note, '');
  assert.strictEqual(returnLayout.widgets[0].props.options_filter_mode, 'only_filled');
  assert.strictEqual(returnLayout.widgets[0].props.options_hide_filled, false);
  assert.strictEqual(returnLayout.widgets[0].props.options_filled_key, 'checked_out_name');

  // New submission hides update controls in the UI by switching mode, without clearing values.
  const keep = draft();
  IX.applyPreset('insert', keep, layout, fields);
  assert.strictEqual(keep.row_update.mode, 'insert');
  assert.strictEqual(keep.row_update.match_key, 'laptop_number');
  assert.strictEqual(keep.row_update.guard_key, 'checked_out_name');
  assert.strictEqual(keep.row_update.stamp_key, 'checked_out_at');
  const payload = IX.bindingPayload({ destinations: ['data'], table_id: 'dir', row_update: keep.row_update, thank_you_message: 'Thanks', thank_you_seconds: 4, idle_seconds: 0 });
  assert.strictEqual(payload.row_update.mode, 'insert');
  assert.strictEqual(payload.row_update.match_key, 'laptop_number');
  assert.strictEqual(payload.row_update.guard_key, 'checked_out_name');
  assert.strictEqual(payload.row_update.stamp_key, 'checked_out_at');

  const summary = IX.summaryText(layout, draft(), tables, fields);
  assert.match(summary, /updates 1 row/);
  assert.match(summary, /LaptopNumber Directory/);
  assert.ok(IX.moreOptionsShouldOpen(draft(), []));
  assert.match(IX.moreOptionsSummary(draft(), tables, fields), /Refuses if already out/);

  const boolFields = fields.concat([{ id: 'f-out-bool', key: 'checked_out', label: 'Checked Out', type: 'bool' }]);
  const signoutBool = { table_id: 'dir', row_update: { mode: 'insert', match_key: '', match_widget_id: '', on_occupied: 'refuse', guard_key: '', clear_keys: [], log_table_id: '', stamp_key: '', set_values: {} } };
  IX.applyPreset('signout', signoutBool, JSON.parse(JSON.stringify(layout)), boolFields);
  assert.strictEqual(signoutBool.row_update.guard_key, 'checked_out');
  assert.strictEqual(signoutBool.row_update.set_values.checked_out, true);
  assert.strictEqual(signoutBool._suggested.set_values, true);
  assert.strictEqual(signoutBool._suggested.guard_key, true);

  const returnBool = { table_id: 'dir', row_update: { mode: 'insert', match_key: '', match_widget_id: '', on_occupied: 'refuse', guard_key: '', clear_keys: [], log_table_id: '', stamp_key: '', set_values: {} } };
  IX.applyPreset('return', returnBool, JSON.parse(JSON.stringify(layout)), boolFields);
  assert.strictEqual(returnBool.row_update.set_values.checked_out, false);
  assert.ok(!(returnBool.row_update.clear_keys || []).includes('checked_out_name'), 'Laptop return with Checked Out keeps the last borrower name');

  const fallbackSignout = { table_id: 'dir', row_update: { mode: 'insert', match_key: '', match_widget_id: '', on_occupied: 'refuse', guard_key: '', clear_keys: [], log_table_id: '', stamp_key: '', set_values: {} } };
  IX.applyPreset('signout', fallbackSignout, JSON.parse(JSON.stringify(layout)), fields);
  assert.strictEqual(fallbackSignout.row_update.guard_key, 'checked_out_name');
  assert.ok(!fallbackSignout.row_update.set_values || !fallbackSignout.row_update.set_values.checked_out);

  const setDraft = draft();
  setDraft.row_update.set_values = { checked_out: true };
  assert.match(IX.summaryText(layout, setDraft, tables, boolFields), /Sets Checked Out to Yes/);
  assert.match(IX.moreOptionsSummary(setDraft, tables, boolFields), /Sets 1 column/);
  setDraft.row_update.clear_keys = ['checked_out'];
  assert.ok(IX.clientWarnings(layout, setDraft, tables, boolFields).some((w) => /cleared and set/.test(w.text)));
  setDraft.row_update.clear_keys = [];
  setDraft.row_update.set_values = { laptop_number: '3' };
  assert.ok(IX.clientWarnings(layout, setDraft, tables, boolFields).some((w) => /match column/.test(w.text)));
  setDraft.row_update.set_values = { checked_out_name: 'Desk' };
  assert.ok(IX.clientWarnings(layout, setDraft, tables, boolFields).some((w) => /widget writes a column/.test(w.text)));
  const hideLayout = JSON.parse(JSON.stringify(layout));
  hideLayout.widgets[0].props.options_hide_filled = true;
  hideLayout.widgets[0].props.options_filled_key = 'laptop_number';
  assert.ok(IX.clientWarnings(hideLayout, draft(), tables, fields).some((w) => /hides rows by/.test(w.text)));
  const onlyLayout = JSON.parse(JSON.stringify(layout));
  onlyLayout.widgets[0].props.options_filter_mode = 'only_filled';
  onlyLayout.widgets[0].props.options_hide_filled = false;
  onlyLayout.widgets[0].props.options_filled_key = 'laptop_number';
  assert.ok(!IX.clientWarnings(onlyLayout, draft(), tables, fields).some((w) => /hides rows by/.test(w.text)));
  const setPayload = IX.bindingPayload({ destinations: ['data'], table_id: 'dir', row_update: { mode: 'update', match_key: 'laptop_number', match_widget_id: 'drop', set_values: { checked_out: false } }, thank_you_message: 'Thanks', thank_you_seconds: 4, idle_seconds: 0 });
  assert.strictEqual(setPayload.row_update.set_values.checked_out, false);

  console.log('editor-data-ux.integration.js: ok');
}).catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
