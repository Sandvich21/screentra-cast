// Dropdown options from a directory column, including the empty-field filter.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const http = require('http');
const { chromeResult } = require('./support/chrome-cdp');

const root = path.join(__dirname, '..');
const widgetsSrc = fs.readFileSync(path.join(root, 'static/js/interactive-widgets.js'), 'utf8');
const box = { window: {}, console };
box.globalThis = box;
vm.createContext(box);
vm.runInContext(widgetsSrc, box);
const api = box.RipleyInteractive;

const typed = api.legacyControlHTML({ id: 'd', type: 'dropdown', props: { label: 'Laptop', options: ['2', '3'] } }, null);
assert.ok(!typed.includes('data-options-from'), 'a typed list stays a normal drop-down');
assert.ok(typed.includes('>2<') && typed.includes('>3<'));

const live = api.controlHTML({
  id: 'laptops',
  type: 'dropdown',
  props: { label: 'Laptop', options_from: 'table', options: ['stale'] },
}, { interactive_theme: { version: 1 } });
assert.ok(live.includes('data-options-from="table"'), 'a table drop-down is marked for a live load');
assert.ok(live.includes('data-options-widget="laptops"'));
assert.ok(!live.includes('stale'), 'saved typed options are not shown once the list comes from the table');
assert.ok(live.includes('Loading'));

const classic = api.legacyControlHTML({
  id: 'laptops',
  type: 'dropdown',
  props: { label: 'Laptop', options_from: 'table' },
}, null);
assert.ok(classic.includes('data-options-from="table"'));

const editorSrc = fs.readFileSync(path.join(root, 'static/js/editor.js'), 'utf8');
const dataSrc = fs.readFileSync(path.join(root, 'static/js/editor-data.js'), 'utf8');
const playerSrc = fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8');
const previewSrc = fs.readFileSync(path.join(root, 'static/js/preview.js'), 'utf8');
assert.match(editorSrc, /Show all rows/);
assert.match(editorSrc, /Hide rows that are filled or checked \(Yes\)/);
assert.match(editorSrc, /Only show rows that are filled or checked \(Yes\)/);
assert.match(editorSrc, /Match a specific value/);
assert.match(editorSrc, /Invert \(hide matching rows instead\)/);
assert.match(editorSrc, /Column to check/);
assert.match(editorSrc, /options_filter_mode/);
assert.match(editorSrc, /options_filter_invert/);
assert.match(editorSrc, /false counts as unchecked\/available/);
assert.match(editorSrc, /blank counts as empty/);
assert.doesNotMatch(editorSrc, /Hide rows that already have a value/);
assert.doesNotMatch(editorSrc, /Hide choices whose field is filled/);
assert.match(dataSrc, /Show all choices/);
assert.match(dataSrc, /Only show rows that are filled or checked \(Yes\)/);
assert.match(dataSrc, /Match a specific value/);
assert.match(dataSrc, /Invert \(hide matching rows instead\)/);
assert.match(dataSrc, /Update the matching row/);
assert.match(dataSrc, /already checked out/);
assert.match(playerSrc, /ripleyRefreshDropdowns/);
assert.match(playerSrc, /\/api\/data\/options/);
assert.match(playerSrc, /refreshDropdowns/);
assert.match(playerSrc, /\/api\/data\/options\/preview/);
assert.match(previewSrc, /refreshDropdowns/);

const pagePath = path.join(root, 'static/_dropdown-ui-test.html');
const page = `<!doctype html><html><body>
<div id="props"></div><pre id="result">pending</pre>
<script src="/js/inspector-schema.js"></script>
<script src="/js/editor.js"></script>
<script>
try {
  var widget = { id: 'laptops', type: 'dropdown', widget_type: 'dropdown', x: 8, y: 10, w: 30, h: 10, z: 1, props: { label: 'Laptop', options_from: 'table', options_table_id: 't1', options_value_key: 'laptop_number' } };
  var layout = { id: 'L', name: 'Checkout', interactive: true, widgets: [widget] };
  Editor.layouts = [layout];
  Editor.currentLayout = layout;
  Editor.currentLayoutId = 'L';
  Editor.selectedWidget = widget;
  Editor.selectedWidgetId = 'laptops';
  Editor.el = { props: document.getElementById('props'), canvas: document.createElement('div') };
  Editor.saveCurrent = function () { return Promise.resolve(); };
  Editor._populateFontFamilySelects = function () {};
  Editor.renderCanvas = function () {};
  Editor._dirCtx = { loading: false, tables: [{ id: 't1', name: 'LaptopNumber Directory', kind: 'directory' }], fields: { t1: { fields: [
    { key: 'laptop_number', label: 'Laptop number', type: 'text' },
    { key: 'checked_out_name', label: 'Checked-OUT Name', type: 'text' },
    { key: 'signed_out', label: 'Signed out', type: 'bool' }
  ] } }, google: false };
  // Since the Data tab consolidation (Dec 16) the drop-down option settings live on the Data tab.
  var draw = function () {
    var props = document.getElementById('props');
    props.innerHTML = Editor._widgetDataSettingsHtml(widget);
    Editor._wireWidgetDataSettings(widget, props);
  };
  Editor.renderProps = draw;
  draw();
  var props = document.getElementById('props');
  var out = {};
  out.hideLabel = props.textContent.indexOf('Hide rows that are filled or checked (Yes)') >= 0
    && props.textContent.indexOf('Only show rows that are filled or checked (Yes)') >= 0;
  out.fieldHidden = !props.querySelector('[data-prop="options_filled_key"]') || props.querySelector('[data-prop="options_filled_key"]').closest('.prop-group').hidden;
  var mode = props.querySelector('[data-prop="options_filter_mode"]');
  mode.value = 'hide_filled';
  mode.dispatchEvent(new Event('change', { bubbles: true }));
  draw();
  props = document.getElementById('props');
  var picker = props.querySelector('[data-prop="options_filled_key"]');
  out.fieldShown = !!picker && !picker.closest('.prop-group').hidden;
  out.hasName = !!picker && !!picker.querySelector('option[value="checked_out_name"]');
  out.hasBool = !!picker && !!picker.querySelector('option[value="signed_out"]');
  out.genericHelp = props.textContent.indexOf('false counts as unchecked/available') >= 0
    && props.textContent.indexOf('blank counts as empty') >= 0;
  out.checked = widget.props.options_hide_filled === true && widget.props.options_filter_mode === 'hide_filled';
  picker.value = 'signed_out';
  picker.dispatchEvent(new Event('change', { bubbles: true }));
  draw();
  props = document.getElementById('props');
  out.boolHelp = props.textContent.indexOf('This Yes/No column hides a row when it is Yes (true)') >= 0
    && props.textContent.indexOf('No (false) counts as unchecked/available') >= 0;
  picker = props.querySelector('[data-prop="options_filled_key"]');
  picker.value = 'checked_out_name';
  picker.dispatchEvent(new Event('change', { bubbles: true }));
  draw();
  props = document.getElementById('props');
  out.textHelp = props.textContent.indexOf('This column hides a row when it has a value') >= 0
    && props.textContent.indexOf('Blank counts as empty') >= 0;
  mode = props.querySelector('[data-prop="options_filter_mode"]');
  mode.value = 'only_filled';
  mode.dispatchEvent(new Event('change', { bubbles: true }));
  draw();
  props = document.getElementById('props');
  picker = props.querySelector('[data-prop="options_filled_key"]');
  out.onlyFilledShown = !!picker && !picker.closest('.prop-group').hidden;
  out.onlyFilled = widget.props.options_filter_mode === 'only_filled' && widget.props.options_hide_filled === false;
  out.help = props.textContent.indexOf('This column keeps a row when it has a value') >= 0
    && props.textContent.indexOf('Blank counts as empty') >= 0;
  mode = props.querySelector('[data-prop="options_filter_mode"]');
  mode.value = 'match_value';
  mode.dispatchEvent(new Event('change', { bubbles: true }));
  draw();
  props = document.getElementById('props');
  picker = props.querySelector('[data-prop="options_filled_key"]');
  picker.value = 'signed_out';
  picker.dispatchEvent(new Event('change', { bubbles: true }));
  draw();
  props = document.getElementById('props');
  out.matchValue = widget.props.options_filter_mode === 'match_value' && widget.props.options_hide_filled === false;
  out.boolSelect = !!props.querySelector('[data-prop="options_filter_value"]') && props.querySelector('[data-prop="options_filter_value"]').tagName === 'SELECT';
  out.invertBox = !!props.querySelector('[data-prop="options_filter_invert"]');
  out.containsHidden = !props.querySelector('[data-prop="options_filter_op"] option[value="contains"]');
  document.getElementById('result').textContent = JSON.stringify(out);
} catch (error) {
  document.getElementById('result').textContent = JSON.stringify({ error: String(error && error.stack || error) });
}
</script></body></html>`;
fs.writeFileSync(pagePath, page);

function serve() {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const url = new URL(req.url, 'http://127.0.0.1');
      const file = url.pathname === '/_dropdown-ui-test.html' ? pagePath : path.join(root, 'static', decodeURIComponent(url.pathname.replace(/^\//, '')));
      fs.readFile(file, (error, data) => {
        if (error) { res.writeHead(404); res.end(); return; }
        res.writeHead(200, { 'Content-Type': file.endsWith('.js') ? 'text/javascript' : 'text/html' });
        res.end(data);
      });
    });
    server.listen(0, '127.0.0.1', () => resolve(server));
  });
}

function readChromeResult(url) {
  return chromeResult(url, {
    profile: '/tmp/dropdown-ui-' + process.pid,
    urlIncludes: 'dropdown',
    timeoutMs: 40000,
    pollTimeoutMs: 15000,
  });
}

(async () => {
  const server = await serve();
  const url = 'http://127.0.0.1:' + server.address().port + '/_dropdown-ui-test.html';
  try {
    const raw = await readChromeResult(url);
    if (typeof raw !== 'string') throw new Error('chrome returned ' + JSON.stringify(raw).slice(0, 800));
    const out = JSON.parse(raw);
    assert.ifError(out.error);
    assert.strictEqual(out.hideLabel, true);
    assert.strictEqual(out.fieldHidden, true, 'the field picker stays hidden until a filter mode is on');
    assert.strictEqual(out.fieldShown, true);
    assert.strictEqual(out.hasName, true);
    assert.strictEqual(out.hasBool, true);
    assert.strictEqual(out.genericHelp, true);
    assert.strictEqual(out.checked, true);
    assert.strictEqual(out.boolHelp, true);
    assert.strictEqual(out.textHelp, true);
    assert.strictEqual(out.onlyFilledShown, true);
    assert.strictEqual(out.onlyFilled, true);
    assert.strictEqual(out.help, true);
    assert.strictEqual(out.matchValue, true);
    assert.strictEqual(out.boolSelect, true);
    assert.strictEqual(out.invertBox, true);
    assert.strictEqual(out.containsHidden, true);
    console.log('dropdown-options.integration.js: ok');
  } finally {
    server.close();
    fs.rmSync(pagePath, { force: true });
  }
})().catch((error) => {
  fs.rmSync(pagePath, { force: true });
  console.error(error);
  process.exit(1);
});
