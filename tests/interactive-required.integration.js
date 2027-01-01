// Required interactive widgets and per-column Data-table required settings:
// inspector toggles, player/preview markers, client submit blocking, and
// cache-busting for the files this feature changes.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');

const schemaSrc = read('static/js/inspector-schema.js');
const widgetsSrc = read('static/js/interactive-widgets.js');
const playerSrc = read('static/js/player.js');
const previewSrc = read('static/js/preview.js');
const editorSrc = read('static/js/editor.js');
const playerHtml = read('static/player.html');
const previewHtml = read('static/preview.html');
const indexHtml = read('static/index.html');

assert.match(playerHtml, /interactive-widgets\.js\?v=20261230-print-label/);
assert.match(playerHtml, /player\.js\?v=20270101-embed-rss-data-table-menu/);
assert.match(previewHtml, /preview\.js\?v=20270101-embed-rss/);
assert.match(indexHtml, /inspector-schema\.js\?v=20270101-embed-rss-data-table-menu/);
assert.match(indexHtml, /editor\.js\?v=20270101-embed-rss-data-table-menu/);

const sandbox = { window: {}, console };
sandbox.globalThis = sandbox;
vm.createContext(sandbox);
vm.runInContext(schemaSrc, sandbox);
const schema = sandbox.window.InspectorSchema;
assert.ok(schema, 'inspector schema loads');

['dropdown', 'checkbox', 'checkbox-list', 'radio', 'textbox', 'directory-person', 'scanner-input'].forEach((type) => {
  assert.ok(schema.reads[type].includes('required'), type + ' inspector reads required');
  const extras = schema.extras({ type, props: {} });
  const html = Object.keys(extras).map((key) => extras[key]).join('\n');
  assert.match(html, /data-prop="required"/, type + ' inspector shows Required');
  assert.match(html, /Off by default/, type + ' required help says the default is off');
  const on = schema.extras({ type, props: { required: true } });
  assert.match(Object.keys(on).map((key) => on[key]).join('\n'), /data-prop="required"[^>]*checked/, type + ' Required stays checked when saved');
});
assert.ok(!schema.reads.button.includes('required'), 'buttons do not get a Required toggle');
assert.ok(!schema.reads.keyboard.includes('required'), 'keyboards do not get a Required toggle');
assert.ok(schema.reads['data-table-display'].includes('display_required_columns'));
assert.strictEqual(schema.groupFor('required'), 'behavior');
assert.strictEqual(schema.groupFor('display_required_columns'), 'data');

assert.match(editorSrc, /data-display-required/);
assert.match(editorSrc, /Yes\/No columns always store Yes or No/);
assert.match(editorSrc, /display_required_columns/);

const widgetBox = { window: {}, console };
widgetBox.globalThis = widgetBox;
vm.createContext(widgetBox);
vm.runInContext(widgetsSrc, widgetBox);
const api = widgetBox.RipleyInteractive;
assert.ok(api.requiredWidgetErrors, 'shared required helpers are exported');

const optional = api.legacyControlHTML({ type: 'textbox', props: { label: 'Name' } }, null);
const required = api.legacyControlHTML({ type: 'textbox', props: { label: 'Name', required: true } }, null);
assert.ok(!optional.includes('ix-required'), 'optional widgets have no required mark');
assert.ok(required.includes('ix-required') && required.includes('*'), 'required widgets show a *');
const modern = api.controlHTML({ type: 'dropdown', props: { label: 'Pick', required: true, options: ['A'] } }, { interactive_theme: { version: 1 } });
assert.ok(modern.includes('ix-required'), 'modern required widgets show a *');

assert.strictEqual(api.widgetValueMissing('textbox', '  '), true);
assert.strictEqual(api.widgetValueMissing('textbox', 'Ada'), false);
assert.strictEqual(api.widgetValueMissing('dropdown', ''), true);
assert.strictEqual(api.widgetValueMissing('radio', ''), true);
assert.strictEqual(api.widgetValueMissing('checkbox', false), true);
assert.strictEqual(api.widgetValueMissing('checkbox', true), false);
assert.strictEqual(api.widgetValueMissing('checkbox-list', []), true);
assert.strictEqual(api.widgetValueMissing('checkbox-list', ['A']), false);
assert.strictEqual(api.widgetValueMissing('directory-person', { name: '  ' }), true);
assert.strictEqual(api.widgetValueMissing('directory-person', 'Ada'), false);

const errors = api.requiredWidgetErrors([
  { id: 'name', widget_type: 'textbox', props: { label: 'Name', required: true } },
  { id: 'note', widget_type: 'textbox', props: { label: 'Note' } },
  { id: 'agree', widget_type: 'checkbox', props: { label: 'Agree', required: true } },
], { name: '', note: '', agree: false });
assert.deepStrictEqual(Array.from(errors.map((err) => err.label)), ['Name', 'Agree']);
assert.strictEqual(api.requiredWidgetErrors([
  { id: 'name', widget_type: 'textbox', props: { label: 'Name' } },
], { name: '' }).length, 0, 'legacy widgets without required stay optional');

assert.match(playerSrc, /function interactiveRequiredErrors/);
assert.match(playerSrc, /Required: ' \+ names/);
assert.match(playerSrc, /interactiveFocusFirstError/);
assert.match(playerSrc, /res\.status === 400 \|\| res\.status === 422/);
assert.match(playerSrc, /required_columns/);
assert.match(playerSrc, /is required/);
assert.match(previewSrc, /requiredWidgetErrors/);
assert.match(previewSrc, /Required: '/);
