// Every property a renderer reads needs an inspector control, and every
// control key needs a reader, unless it is on the allowlist.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');
const schemaSrc = read('static/js/inspector-schema.js');
const editorSrc = read('static/js/editor.js');
const dataSrc = read('static/js/editor-data.js');
const playerSrc = read('static/js/player.js');
const widgetsSrc = read('static/js/interactive-widgets.js');

const sandbox = { window: {}, console };
sandbox.globalThis = sandbox;
vm.createContext(sandbox);
vm.runInContext(schemaSrc, sandbox);
const schema = sandbox.window.InspectorSchema;
assert.ok(schema, 'inspector schema loads');

const gaps = schema.gaps();
assert.deepStrictEqual(Array.from(gaps.missing), [], 'renderer-read keys with no control: ' + Array.from(gaps.missing).join(', '));
assert.deepStrictEqual(Array.from(gaps.dead), [], 'controls nothing reads: ' + Array.from(gaps.dead).join(', '));

assert.deepStrictEqual(Array.from(schema.SECTIONS).map((s) => s.id), ['content', 'data', 'behavior', 'trigger', 'appearance', 'text', 'border', 'position', 'advanced']);
assert.deepStrictEqual(Array.from(schema.SECTIONS).filter((s) => s.open).map((s) => s.id), ['content', 'data', 'behavior', 'trigger']);

const readKeys = new Set();
Object.keys(schema.reads).forEach((type) => schema.reads[type].forEach((key) => readKeys.add(key)));
['background_color', 'background_image'].forEach((key) => readKeys.add(key));

function extrasText(type) {
  const html = schema.extras({ type, props: { web_type: 'google_slides', mode: 'number', text_shadow_enabled: true, text_outline_enabled: true } });
  return Object.keys(html).map((key) => html[key]).join('\n');
}

const missingMarkup = [];
Object.keys(schema.reads).forEach((type) => {
  const text = editorSrc + '\n' + dataSrc + '\n' + extrasText(type);
  schema.reads[type].forEach((key) => {
    if (schema.allowUncontrolled[key]) return;
    // The drop-down typed options moved to the Data tab (Dec 16); its textarea is marked data-prop-options,
    // the same marker checkbox-list and radio use. The schema no longer records that marker for dropdown.
    const marker = (schema.markers[type] && schema.markers[type][key]) || (type === 'dropdown' && key === 'options' ? 'data-prop-options' : undefined);
    if (marker === 'preset') return;
    const found = text.includes('data-prop="' + key + '"') || text.includes('data-field="' + key + '"') || (marker && text.includes(marker));
    if (!found) missingMarkup.push(type + '.' + key);
  });
});
assert.deepStrictEqual(missingMarkup, [], 'read keys with no markup: ' + missingMarkup.join(', '));

const dead = [];
const seen = new Set();
function scan(text) {
  const re = /data-prop="([^"]+)"/g;
  let match;
  while ((match = re.exec(text))) {
    const key = match[1];
    if (seen.has(key)) continue;
    seen.add(key);
    if (!readKeys.has(key) && !schema.allowUnread[key] && !schema.allowUncontrolled[key]) dead.push(key);
  }
}
scan(editorSrc);
scan(dataSrc);
Object.keys(schema.reads).forEach((type) => scan(extrasText(type)));
assert.deepStrictEqual(dead, [], 'control keys nothing reads: ' + dead.join(', '));

assert.match(editorSrc, /data-inspector-tab="widget"[\s\S]*data-inspector-tab="page"[\s\S]*data-inspector-tab="data"/);
assert.match(editorSrc, /id="ix-dest-root"/);
assert.match(editorSrc, /id="ix-data-slot"/);
// The Widget tab "Saves to" summary moved into the Data tab consolidation (Dec 16): it now renders in ix-field-body.
assert.match(editorSrc + '\n' + dataSrc, /id="ix-field-body"/);
assert.match(dataSrc, /ix-summary-lines/);

// Database and data-source keys belong in the Data section, not Content/Behavior.
[
  'fill_from', 'include_email', 'source_kind', 'options_from', 'options_table_id', 'options_value_key',
  'lookup_table_id', 'lookup_filter_key', 'scan_widget_id', 'source_widget_id', 'match_key', 'display_key', 'display_table_id', 'display_columns', 'display_filter_key',
  'data_field_id', 'dest_fields', 'display_datetime_formats', 'display_datetime_custom', 'display_datetime_tz',
].forEach((key) => assert.strictEqual(schema.groupFor(key), 'data', key + ' belongs in the Data section'));
assert.strictEqual(schema.groupFor('scan_mode'), 'behavior');
assert.strictEqual(schema.groupFor('action'), 'behavior');

// Field lookup and legacy check-in lookup mapping are edited on the Data tab, not in Widget Content.
assert.doesNotMatch(editorSrc, /w\.type === 'checkin-lookup'\) \{\s*defaultsHtml = this\._checkinLookupHtml\(w\);/);
assert.match(dataSrc, /Field lookups/);
assert.match(dataSrc, /_checkinLookupHtml/);
assert.match(dataSrc, /_fieldLookupHtml/);
assert.match(editorSrc, /type: 'field-lookup'/);
assert.match(editorSrc, /type: 'scanner-input'/);
// Data-table display table/column/filter controls render in the Widget Data section.
assert.match(editorSrc, /data: '<div id="ix-data-slot"><\/div>' \+ \(w\.type === 'data-table-display' \? this\._dataTableDisplayHtml\(w\)/);
assert.doesNotMatch(editorSrc, /w\.type === 'data-table-display'\) \{\s*defaultsHtml = this\._dataTableDisplayHtml\(w\);/);
assert.match(playerSrc, /p\.aspect_ratio \|\| p\.aspectRatio/);
assert.match(playerSrc, /layout\.background_color/);
assert.match(playerSrc, /data-secret-toggle/);
assert.match(widgetsSrc, /data-secret-toggle/);
assert.doesNotMatch(editorSrc, /data-prop="aspectRatio"/);

const widgetBox = { window: {}, console };
widgetBox.globalThis = widgetBox;
vm.createContext(widgetBox);
vm.runInContext(widgetsSrc, widgetBox);
const api = widgetBox.RipleyInteractive;
const plain = api.legacyControlHTML({ type: 'textbox', props: { label: 'Name', placeholder: 'Type' } }, null);
const hidden = api.legacyControlHTML({ type: 'textbox', props: { label: 'PIN', masked: true } }, null);
const modern = api.controlHTML({ type: 'textbox', props: { label: 'PIN', masked: true } }, { interactive_theme: { version: 1 } });
assert.ok(!plain.includes('data-secret'), 'an ordinary text box does not hide its text');
assert.ok(hidden.includes('data-secret-toggle') && hidden.includes('type="password"'), 'classic masked boxes offer the eye toggle');
assert.ok(modern.includes('data-secret-toggle'), 'modern masked boxes offer the eye toggle');

const shown = schema.showIf;
assert.strictEqual(shown.targetPageId({ action: 'submit_page' }), false);
assert.strictEqual(shown.targetPageId({ action: 'page_switch' }), true);
assert.strictEqual(shown.targetSoundWidgetId({ action: 'play_sound' }), true);
assert.strictEqual(shown.print_template_id({ action: 'print_label' }), true);
assert.strictEqual(shown.print_template_id({ action: 'submit_page' }), false);
assert.strictEqual(shown.print_printer_id({ action: 'print_label', print_target: 'printer' }), true);
assert.strictEqual(shown.line_thickness({ shape_mode: 'circle' }), false);
assert.strictEqual(shown.line_thickness({ shape_mode: 'line' }), true);
assert.strictEqual(shown.line_orientation({ shape_mode: 'line' }), true);
assert.strictEqual(shown.line_orientation({ shape_mode: 'rectangle' }), false);
assert.strictEqual(shown.allowDecimal({ mode: 'full' }), false);
assert.strictEqual(shown.slide_duration({ web_type: 'page' }), false);
