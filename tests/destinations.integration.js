// "Send data to": the Integrations entry is gone, the per-widget mapping rules, the saved payload and the
// player's per-widget values. Loads the real files with small stubs (no browser).
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const read = (f) => fs.readFileSync(path.join(__dirname, '..', 'static', f), 'utf8');

// ── Integrations is gone from the Properties drop-down ───────────────────────
const editor = read('js/editor.js');
const selector = editor.slice(editor.indexOf('_buildPaneSelectorHtml() {'), editor.indexOf('_wirePaneSelector() {'));
assert.ok(!/integrations/i.test(selector), 'the Properties drop-down has no Integrations entry');
assert.match(selector, /value="widget"[\s\S]*value="page"[\s\S]*value="slideshow"/);
assert.match(selector, /id="ix-dest-root"/, 'the Send data to menu sits directly under the Properties drop-down');
assert.ok(!/Integrations coming soon/.test(editor));
assert.match(editor, /saved !== 'integrations'/, 'a stored "integrations" choice falls back to widget properties');

// ── editor-data.js with stubs ────────────────────────────────────────────────
const Editor = { renderLayoutCanvasProperties() {}, _wirePaneSelector() {}, renderLayoutWidgetProps() {}, ixShowRevisions() {} };
const sandbox = { Editor, window: {}, document: { readyState: 'complete', addEventListener() {}, body: {} }, localStorage: { getItem() { return null; }, setItem() {} }, fetch() { throw new Error('no network'); }, console };
sandbox.window = sandbox;
vm.createContext(sandbox);
vm.runInContext(read('js/editor-data.js'), sandbox);
const IX = sandbox.window.EditorData;
assert.ok(IX && typeof IX.mapOf === 'function' && typeof IX.setMap === 'function' && typeof IX.bindingPayload === 'function');
['ixRenderDestMenu', 'ixPaintDestMenu', 'ixRenderDeliveries', 'ixRenderFieldBinding'].forEach((n) => assert.strictEqual(typeof Editor[n], 'function', n));
assert.strictEqual(Editor.ixRenderDataPanel, undefined, 'the old Data capture panel moved into the Send data to menu');

// A widget set up before destinations existed keeps its mapping on the matching destination.
const tableWidget = { id: 'a', type: 'textbox', props: { data_field_id: 'b6a7c0de-1111-4222-8333-444455556666' } };
assert.strictEqual(IX.mapOf(tableWidget, 'data'), 'b6a7c0de-1111-4222-8333-444455556666');
assert.strictEqual(IX.mapOf(tableWidget, 'esign'), '');
const formWidget = { id: 'b', type: 'textbox', props: { data_field_id: 'f.department' } };
assert.strictEqual(IX.mapOf(formWidget, 'esign'), 'f.department');
assert.strictEqual(IX.mapOf(formWidget, 'data'), '');

// Mapping to a second destination does not lose the first one, and the primary destination keeps data_field_id.
IX.setMap(formWidget, 'data', 'field-uuid', ['data', 'esign']);
assert.deepStrictEqual(JSON.parse(JSON.stringify(formWidget.props.dest_fields)), { esign: 'f.department', data: 'field-uuid' });
assert.strictEqual(formWidget.props.data_field_id, 'field-uuid', 'data is first, so it is the primary mapping');
IX.setMap(formWidget, 'data', '', ['data', 'esign']);
assert.strictEqual(formWidget.props.data_field_id, undefined);
assert.deepStrictEqual(JSON.parse(JSON.stringify(formWidget.props.dest_fields)), { esign: 'f.department' });
// A PIN box is masked as soon as it is mapped.
const pin = { id: 'p', type: 'textbox', props: {} };
IX.setMap(pin, 'esign', '$pin', ['esign']);
assert.strictEqual(pin.props.masked, true);
assert.strictEqual(pin.props.data_field_id, '$pin');
IX.setMap(pin, 'esign', '', ['esign']);
assert.strictEqual(pin.props.dest_fields, undefined);

// What "Save data settings" sends.
const payload = IX.bindingPayload({ destinations: ['google', 'data'], multi: true, table_id: 't1', esign: { template_id: 'x' }, google: { spreadsheet: 's' }, thank_you_message: ' Thanks ', thank_you_seconds: 0, idle_seconds: 30, consent_text: '' });
assert.deepStrictEqual(JSON.parse(JSON.stringify(payload.destinations)), ['data', 'google'], 'destinations are always listed in the fixed order');
assert.strictEqual(payload.multi, true);
assert.strictEqual(payload.table_id, 't1');
assert.strictEqual(payload.esign, null, 'settings of a destination that is not chosen are dropped');
assert.strictEqual(payload.google.spreadsheet, 's');
assert.strictEqual(payload.thank_you_message, 'Thanks');
assert.strictEqual(payload.thank_you_seconds, 4);
assert.strictEqual(payload.consent_text, null);
const single = IX.bindingPayload({ destinations: ['esign'], multi: false, table_id: 't1', esign: { template_id: 'x' }, google: null });
assert.strictEqual(single.table_id, null);
assert.strictEqual(single.multi, false);
assert.deepStrictEqual(JSON.parse(JSON.stringify(single.destinations)), ['esign']);

// The three destinations and the checkbox are in the menu's markup.
const dd = read('js/editor-data.js');
assert.match(dd, /Send data to/);
assert.match(dd, /Send to more than one destination/);
['Data collection', 'E-signature form', 'Google apps'].forEach((l) => assert.ok(dd.includes(l), l));
assert.match(dd, /Connect Google…/);
assert.match(dd, /id="ix-multi"/);

// ── The player sends each widget's value by widget id ────────────────────────
const player = read('js/player.js');
const grab = (name) => { const i = player.indexOf(`function ${name}(`); assert.ok(i >= 0, name); let depth = 0, j = player.indexOf('{', i); const start = i; for (; j < player.length; j++) { if (player[j] === '{') depth++; else if (player[j] === '}' && --depth === 0) break; } return player.slice(start, j + 1); };
const ctx = {
  INTERACTIVE_VALUE_TYPES: { textbox: 1, dropdown: 1 },
  CSS: { escape: (s) => s },
  interactiveWidgetValue: (w, node) => node.value,
};
vm.createContext(ctx);
vm.runInContext([grab('interactiveFallbackKey'), grab('interactiveFieldForWidget'), grab('interactiveCollectValues')].join('\n'), ctx);
const nodes = { w1: { value: ' Ada ' }, w2: { value: 'Front desk' } };
const root = { querySelector: (sel) => nodes[/"(.+)"/.exec(sel)[1]] || null };
const layout = { data_capture: { fields: [{ id: 'f.name', key: 'f.name' }] } };
const widgets = [{ id: 'w1', widget_type: 'textbox', props: { data_field_id: 'f.name', label: 'Name' } }, { id: 'w2', widget_type: 'textbox', props: { label: 'Department' } }, { id: 'w3', widget_type: 'button', props: {} }];
const got = ctx.interactiveCollectValues(layout, widgets, root);
assert.deepStrictEqual(JSON.parse(JSON.stringify(got.values)), { 'f.name': 'Ada', department: 'Front desk' }, 'values keep the primary destination keys');
assert.deepStrictEqual(JSON.parse(JSON.stringify(got.widgets)), { w1: 'Ada', w2: 'Front desk' });
assert.strictEqual(got.nodes['w:w1'], nodes.w1, 'errors for a widget come back as w:<id>');
assert.strictEqual(got.nodes['f.name'], nodes.w1);

// A directory search box is a form widget. Creating a column for it, or binding
// it to an existing table, stores the display name in a text field.
const directoryBox = { id: 'who', widget_type: 'directory-person', y: 4, x: 2, props: { label: 'Full name' } };
const emailBox = { id: 'mail', type: 'textbox', y: 20, x: 2, props: { label: 'Email', fill_from: 'email' } };
const form = IX.formWidgetsOf({ widgets: [directoryBox, emailBox, { id: 'keys', type: 'keyboard', y: 80, x: 0 }] });
assert.deepStrictEqual(Array.from(form.map((w) => w.id)), ['who', 'mail']);
const nameType = IX.fieldTypeFor(directoryBox);
assert.strictEqual(nameType.type, 'text');
assert.deepStrictEqual(Array.from(Object.keys(nameType.config)), []);
const collected = {
  INTERACTIVE_VALUE_TYPES: { textbox: 1, 'directory-person': 1 },
  CSS: { escape: (s) => s },
  interactiveWidgetValue: (w, node) => (w.widget_type === 'directory-person' ? { name: 'ignored', email: 'nope@example.com' } : node.value),
  interactiveFallbackKey: ctx.interactiveFallbackKey,
  interactiveFieldForWidget: ctx.interactiveFieldForWidget,
};
vm.createContext(collected);
vm.runInContext(grab('interactiveCollectValues'), collected);
const nameNode = { value: 'Ada Lovelace', dataset: { directoryEmail: 'ada@example.com' }, querySelector: () => nameNode };
const emailNode = { value: 'ada@example.com', querySelector: () => null };
const collectRoot = { querySelector: (sel) => (/who/.test(sel) ? nameNode : /mail/.test(sel) ? emailNode : null) };
const collectLayout = { data_capture: { fields: [{ id: 'f-name', key: 'full_name', type: 'text' }, { id: 'f-mail', key: 'email', type: 'email' }, { id: 'f-mail2', key: 'work_email', type: 'email' }] } };
const collectWidgets = [
  { id: 'who', widget_type: 'directory-person', props: { data_field_id: 'f-name', label: 'Full name', include_email: true, attribute_fields: { email: 'f-mail2' } } },
  { id: 'mail', widget_type: 'textbox', props: { data_field_id: 'f-mail', label: 'Email', fill_from: 'email' } },
];
const saved = collected.interactiveCollectValues(collectLayout, collectWidgets, collectRoot);
assert.strictEqual(saved.values.full_name, 'Ada Lovelace', 'the directory box submits the display name, not the lookup object');
assert.strictEqual(saved.values.email, 'ada@example.com');
assert.strictEqual(saved.values.work_email, 'ada@example.com', 'an email mapped on the directory box is saved to that column');
const typedNode = { value: 'ZZ typed', querySelector: () => typedNode };
const typedRoot = { querySelector: () => typedNode };
const typed = collected.interactiveCollectValues(collectLayout, [collectWidgets[0]], typedRoot);
assert.strictEqual(typed.values.full_name, 'ZZ typed', 'free-typed text is saved when no suggestion was picked');
assert.match(player, /if \(capture\.destinations && capture\.destinations\.length\) body\.widget_values = collected\.widgets/);
assert.doesNotMatch(player, /esign_test/, 'the built-in e-sign test page and its player test mode were removed in 0.1.20');

// ── The preview never saves, and Submit runs the test route ──────────────────
const preview = read('js/preview.js');
assert.match(preview, /async function previewTestSubmit/);
assert.match(preview, /\/test-submit/);
assert.ok(!/fetch\('\/api\/interactive\/submit'/.test(preview), 'no real writes from the preview');
assert.match(preview, /action==='submit_page'\)\{return previewTestSubmit/);

// Directory search box uses the same field picker as a text box once Send data to
// has a table, including a table chosen in the panel but not saved yet.
const fieldBody = { id: 'ix-field-body', innerHTML: '', querySelector() { return null; }, querySelectorAll() { return []; } };
sandbox.document.getElementById = (id) => (id === 'ix-field-body' ? fieldBody : id === 'ix-field-summary' ? { textContent: '' } : null);
sandbox.document.body.contains = () => true;
sandbox.fetch = async (url) => ({
  ok: true,
  status: 200,
  async text() {
    if (String(url).includes('/api/data/tables/t1')) {
      return JSON.stringify({
        table: { id: 't1', name: 'Visitors' },
        fields: [{ id: 'f-name', label: 'Full name', type: 'text' }, { id: 'f-mail', label: 'Email', type: 'email' }],
      });
    }
    return JSON.stringify({});
  },
});
IX.binding = async () => ({ table: null, destinations: ['data'], fields: [], data: { table: null, fields: [] } });
const lobby = { id: 'lobby', widgets: [] };
const directoryWidget = { id: 'who', type: 'directory-person', props: { label: 'Full name', include_email: true } };
const textWidget = { id: 'note', type: 'textbox', props: { label: 'Note' } };
Editor.selectedWidget = directoryWidget;
Editor._ixDraft = { layoutId: 'lobby', destinations: ['data'], table_id: 't1' };
Editor.saveCurrent = () => {};

(async () => {
  await Editor.ixRenderFieldBinding(lobby, directoryWidget);
  assert.match(fieldBody.innerHTML, /data-map="data"/, 'directory box gets the field dropdown');
  assert.match(fieldBody.innerHTML, /id="ix-add-field"/, 'directory box can add a field');
  assert.match(fieldBody.innerHTML, /data-attr="email"/, 'email is mapped when the box stores it');
  assert.doesNotMatch(fieldBody.innerHTML, /choose a table under/);
  Editor.selectedWidget = textWidget;
  await Editor.ixRenderFieldBinding(lobby, textWidget);
  assert.match(fieldBody.innerHTML, /data-map="data"/, 'text box still gets the field dropdown');
  assert.match(fieldBody.innerHTML, /id="ix-add-field"/);
  assert.doesNotMatch(fieldBody.innerHTML, /data-attr="email"/);
  Editor._ixDraft = { layoutId: 'lobby', destinations: ['data'], table_id: null };
  Editor.selectedWidget = directoryWidget;
  await Editor.ixRenderFieldBinding(lobby, directoryWidget);
  assert.match(fieldBody.innerHTML, /choose a table under/);
  console.log('destinations.integration.js: ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
