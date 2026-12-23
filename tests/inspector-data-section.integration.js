// Database and data-source settings must live in the Properties Data section
// (or the Data tab), not in Content/Behavior, and must not be duplicated.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');
const editorSrc = read('static/js/editor.js');
const dataSrc = read('static/js/editor-data.js');
const schemaSrc = read('static/js/inspector-schema.js');

const sandbox = { window: {}, console };
sandbox.globalThis = sandbox;
vm.createContext(sandbox);
vm.runInContext(schemaSrc, sandbox);
const schema = sandbox.window.InspectorSchema;

const dataKeys = [
  'fill_from', 'include_email', 'source_kind', 'sources', 'open_table_id', 'open_name_key',
  'close_open', 'department', 'org_unit', 'min_chars', 'lookup_table_id', 'search_keys',
  'label_key', 'display_keys', 'fill_map', 'attribute_fields',
  'options_from', 'options_table_id', 'options_value_key', 'options_label_key',
  'options_sort', 'options_dedupe', 'options_filter_mode', 'options_hide_filled', 'options_filled_key',
  'options_filter_op', 'options_filter_value', 'options_filter_invert',
  'lookup_filter_key', 'lookup_filter_op', 'lookup_filter_value', 'lookup_filter_invert',
  'scan_widget_id', 'device_key', 'name_key', 'directory_table_id', 'device_name_key', 'show_keys',
  'source_widget_id', 'match_key', 'display_key', 'empty_text', 'not_found_text',
  'display_table_id', 'display_columns', 'display_editable_columns', 'display_required_columns', 'display_filter_key', 'display_filter_op', 'display_filter_value', 'display_filter_invert',
  'display_datetime_formats', 'display_datetime_custom', 'display_datetime_tz',
  'data_field_id', 'dest_fields',
];
dataKeys.forEach((key) => {
  assert.strictEqual(schema.groupFor(key), 'data', key + ' must be grouped under Data');
});

// Form-widget data mapping and source settings stay on the Data tab.
assert.match(dataSrc, /Widget mapping/);
assert.match(dataSrc, /_widgetDataSettingsHtml/);
assert.match(editorSrc, /_widgetDataSettingsHtml\(w\)/);
const widgetDefaults = editorSrc.slice(editorSrc.indexOf('renderLayoutWidgetProps(w)'), editorSrc.indexOf('const schema = window.InspectorSchema'));
assert.doesNotMatch(widgetDefaults, /data-prop="fill_from"/);
assert.doesNotMatch(widgetDefaults, /id="dir-source-kind"/);
assert.doesNotMatch(widgetDefaults, /data-prop="options_from"/);
assert.match(editorSrc, /_widgetDataSettingsHtml[\s\S]*data-prop="fill_from"/);
assert.match(editorSrc, /_widgetDataSettingsHtml[\s\S]*id="dir-source-kind"/);

// Check-in lookup controls are not also rendered in Widget Content.
assert.doesNotMatch(editorSrc, /w\.type === 'checkin-lookup'\) \{\s*defaultsHtml = this\._checkinLookupHtml\(w\);/);
assert.match(dataSrc, /data-checkin-row/);
assert.match(dataSrc, /Check-in lookup settings<\/b> are in the Data tab/);
assert.match(dataSrc, /Field lookup settings<\/b> are in the Data tab/);

// Data-table display controls render in the Widget Data section.
assert.match(editorSrc, /w\.type === 'data-table-display' \? this\._dataTableDisplayHtml\(w\)/);
assert.doesNotMatch(editorSrc, /w\.type === 'data-table-display'\) \{\s*defaultsHtml = this\._dataTableDisplayHtml\(w\);/);

// Scan mode and button submit stay behavior; destinations stay on the Data tab.
assert.strictEqual(schema.groupFor('scan_mode'), 'behavior');
assert.strictEqual(schema.groupFor('action'), 'behavior');
assert.match(dataSrc, /Send data to/);
assert.match(editorSrc, /id="prop-layout-interactive"/);

console.log('inspector-data-section.integration.js: ok');
