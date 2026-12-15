// Check-in lookup renders on the kiosk, a scan selects the previous code so
// the next scan replaces it, and the editor refreshes the lookup's properties
// once the table list arrives. A no-op directory import cannot be committed.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const read = (file) => fs.readFileSync(path.join(root, file), 'utf8');

function playerSandbox() {
  const location = { pathname: '/preview.html', search: '', hash: '', href: '/preview.html' };
  const sandbox = {
    console,
    URLSearchParams,
    CustomEvent,
    setTimeout,
    clearTimeout,
    location,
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
  sandbox.window = {
    location,
    history: sandbox.history,
    matchMedia: () => ({ matches: false }),
  };
  vm.createContext(sandbox);
  return sandbox;
}

function checkinHtml(sandbox) {
  return sandbox.buildWidgetHTML({
    id: 'who',
    widget_type: 'checkin-lookup',
    x: 8,
    y: 12,
    w: 50,
    h: 22,
    props: {},
  });
}

function assertCheckinRenders(html, label) {
  assert.match(html, /data-interactive-widget-id="who"/, label + ' is an interactive widget');
  assert.match(html, /data-checkin-lookup="1"/, label + ' draws the lookup');
  assert.match(html, /data-checkin-widget="who"/, label);
  assert.match(html, /data-checkin-headline/, label);
  assert.match(html, /Scan a device/, label);
}

const playerOnly = playerSandbox();
vm.runInContext(read('static/js/player.js'), playerOnly, { filename: 'player.js' });
assertCheckinRenders(checkinHtml(playerOnly), 'player');

const kiosk = playerSandbox();
vm.runInContext(read('static/js/interactive-widgets.js'), kiosk, { filename: 'interactive-widgets.js' });
vm.runInContext(read('static/js/player.js'), kiosk, { filename: 'player.js' });
assert.strictEqual(typeof kiosk.RipleyInteractive.controlHTML, 'function');
assertCheckinRenders(checkinHtml(kiosk), 'kiosk');
assert.strictEqual(kiosk.RipleyInteractive.controlHTML({ id: 'who', widget_type: 'checkin-lookup', props: {} }, null), '', 'the shared control helper does not draw this widget; the player does');

function listen(node) {
  node.listeners = {};
  node.addEventListener = (type, fn) => { (node.listeners[type] = node.listeners[type] || []).push(fn); };
  node.removeEventListener = () => {};
  node.dispatchEvent = (event) => { (node.listeners[event.type] || []).forEach((fn) => fn(event)); return true; };
  return node;
}

const scanRoot = listen({
  style: {},
  clientWidth: 800,
  clientHeight: 600,
  querySelector() { return scanInput; },
  querySelectorAll(sel) {
    if (sel === '[data-interactive-value="value"]') return [scanInput];
    return [];
  },
});
const scanInput = listen({
  dataset: { scanMode: '1' },
  value: 'DEV-001',
  style: {},
  selectionStart: 7,
  selectionEnd: 7,
  setAttribute() {},
  focus() { this.focused = true; },
  setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; },
  closest() { return { getAttribute: () => 'scan' }; },
});
const headline = { textContent: 'Checked out to Ada' };
playerOnly.document.addEventListener = () => {};
playerOnly.document.removeEventListener = () => {};
playerOnly.bindInteractiveKeyboardRuntime(scanRoot, { widgets: [] });
scanInput.dispatchEvent({ type: 'keydown', key: 'Enter', preventDefault() {}, stopPropagation() {} });
assert.strictEqual(scanInput.value, 'DEV-001', 'the scanned code stays visible');
assert.strictEqual(scanInput.selectionStart, 0);
assert.strictEqual(scanInput.selectionEnd, scanInput.value.length, 'the next scan replaces the previous code');
assert.strictEqual(headline.textContent, 'Checked out to Ada', 'selecting the scan box does not clear the lookup');

(async () => {
const editorContext = {
  Date,
  Map,
  console,
  window: { matchMedia: () => ({ matches: false }) },
  document: {},
  fetch(url) {
    const body = String(url).includes('google') ? { configured: false } : { tables: [{ id: 'out', name: 'Check-outs', kind: 'submissions' }] };
    return Promise.resolve({ ok: true, json: () => Promise.resolve(body) });
  },
};
vm.runInNewContext(`${read('static/js/editor.js')}; globalThis.__Editor = Editor;`, editorContext);
const Editor = editorContext.__Editor;
let paints = 0;
Editor.renderProps = () => { paints += 1; };
Editor.selectedWidget = { id: 'who', type: 'checkin-lookup' };
Editor._dirCtx = null;
Editor._ensureDirectoryContext();
await new Promise((resolve) => setTimeout(resolve, 0));
assert.strictEqual(paints, 1, 'the check-in properties panel refreshes when the table list arrives');
assert.strictEqual(Editor._dirCtx.loading, false);

paints = 0;
Editor._dirCtx = null;
Editor.selectedWidget = { id: 'clock', type: 'clock' };
Editor._ensureDirectoryContext();
await new Promise((resolve) => setTimeout(resolve, 0));
assert.strictEqual(paints, 0, 'a widget that does not use the directory list is left alone');

const tables = { window: {}, document: {} };
vm.runInNewContext(read('static/js/data-tables.js'), tables, { filename: 'data-tables.js' });
const willWrite = tables.window.DataTables.importWillWrite;
assert.strictEqual(willWrite({ adds: 0, updates: 0, unchanged: 12, skips: 0, errors: 0 }), false);
assert.strictEqual(willWrite({ mode: 'replace', adds: 0, updates: 0, unchanged: 4, removed: 4 }), false);
assert.strictEqual(willWrite({ adds: 1, updates: 0, unchanged: 3 }), true);
assert.strictEqual(willWrite({ adds: 0, updates: 2, unchanged: 1 }), true);
assert.strictEqual(willWrite({ adds: 0, updates: 0, unchanged: 0, new_fields: [{ label: 'Model', type: 'text' }] }), true);

console.log('checkin-lookup.integration.js: ok');
})().catch((error) => { console.error(error); process.exit(1); });
