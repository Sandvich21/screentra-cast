// Scanner input renders as an interactive control, commits on Enter or Tab,
// and exposes its value through the standard form collection path.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const read = (file) => fs.readFileSync(path.join(root, file), 'utf8');

assert.match(read('static/js/editor.js'), /\{ type: 'scanner-input', icon: '📷', label: 'Scanner input' \}/);
assert.match(read('static/js/interactive-widgets.js'), /data-scanner-input="1"/);
assert.match(read('static/js/player.js'), /bindScannerInput/);
assert.match(read('static/js/editor-data.js'), /'scanner-input': 1/);

function playerSandbox() {
  const location = { pathname: '/preview.html', search: '', hash: '', href: '/preview.html' };
  const sandbox = {
    console, URLSearchParams, CustomEvent, Event, setTimeout, clearTimeout, location,
    history: { replaceState() {} },
    document: {
      documentElement: { dataset: {} },
      querySelector: () => null,
      querySelectorAll: () => [],
      getElementById: () => null,
      addEventListener() {},
      removeEventListener() {},
      activeElement: null,
    },
  };
  sandbox.window = { location, history: sandbox.history, matchMedia: () => ({ matches: false }) };
  vm.createContext(sandbox);
  return sandbox;
}

const player = playerSandbox();
vm.runInContext(read('static/js/interactive-widgets.js'), player, { filename: 'interactive-widgets.js' });
vm.runInContext(read('static/js/player.js'), player, { filename: 'player.js' });

const html = player.buildWidgetHTML({
  id: 'scan', widget_type: 'scanner-input', x: 8, y: 12, w: 36, h: 14,
  props: { label: 'Laptop', placeholder: 'Scan a code', terminator: 'both' },
});
assert.match(html, /data-interactive-widget-id="scan"/);
assert.match(html, /data-scanner-input="1"/);
assert.match(html, /data-scanner-field="1"/);
assert.match(html, /data-interactive-value="value"/);
assert.match(html, /Ready to scan/);
assert.match(html, /data-scanner-terminator="both"/);

const onlyTab = player.RipleyInteractive.controlHTML({ id: 'scan', widget_type: 'scanner-input', props: { terminator: 'tab' } }, null);
assert.match(onlyTab, /data-scanner-terminator="tab"/);

assert.strictEqual(player.interactiveWidgetValue({ widget_type: 'scanner-input' }, {
  querySelector: () => ({ value: ' LT-14 ', dataset: {} }),
}), ' LT-14 ');

function listen(node) {
  node.listeners = {};
  node.addEventListener = (type, fn) => { (node.listeners[type] = node.listeners[type] || []).push(fn); };
  node.dispatchEvent = (event) => { (node.listeners[event.type] || []).forEach((fn) => fn(event)); return true; };
  return node;
}

const status = { textContent: 'Ready to scan', style: {} };
const shown = { textContent: '' };
const input = listen({
  value: 'LT-14',
  dataset: { scannerField: '1', scanMode: '1' },
  focus() { this.focused = true; player.document.activeElement = this; },
  blur() { this.focused = false; if (player.document.activeElement === this) player.document.activeElement = null; },
  setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; },
  dispatchEvent(event) {
    (this.listeners[event.type] || []).forEach((fn) => fn(event));
    return true;
  },
});
listen(input);
const node = listen({
  dataset: {},
  querySelector(sel) {
    if (sel === '[data-scanner-field]') return input;
    if (sel === '[data-scanner-status]') return status;
    if (sel === '[data-scanner-value]') return shown;
    return null;
  },
  closest() { return { getAttribute: () => 'scan' }; },
  getAttribute() { return 'both'; },
});
const rootNode = {
  querySelectorAll(sel) { return sel === '[data-scanner-input]' ? [node] : []; },
  querySelector(sel) { return sel === '[data-scanner-field]' ? input : null; },
};
const bindScannerInput = player.bindScannerInput || (player.window.RipleyPreviewRenderer && player.window.RipleyPreviewRenderer.bindScannerInput);
assert.strictEqual(typeof bindScannerInput, 'function');
bindScannerInput(rootNode, { widgets: [{ id: 'scan', widget_type: 'scanner-input', props: { terminator: 'both' } }] });
setTimeout(() => {
  assert.strictEqual(input.focused, true, 'scanner input focuses when the layout opens');

  let prevented = 0;
  input.dispatchEvent({ type: 'keydown', key: 'Enter', preventDefault() { prevented += 1; }, stopPropagation() {} });
  assert.strictEqual(prevented, 1);
  assert.strictEqual(input.value, 'LT-14');
  assert.strictEqual(shown.textContent, 'LT-14');
  assert.strictEqual(status.textContent, 'Scanned');
  assert.strictEqual(input.focused, false, 'the scanner blurs after a commit');

  input.value = 'LT-99';
  input.dispatchEvent({ type: 'keydown', key: 'Tab', preventDefault() { prevented += 1; }, stopPropagation() {} });
  assert.strictEqual(prevented, 2, 'Tab commits without moving focus');
  assert.strictEqual(shown.textContent, 'LT-99');
  assert.strictEqual(input.focused, false);

  node.dispatchEvent({ type: 'click' });
  assert.strictEqual(input.focused, true, 'tapping the widget arms it again');
  assert.strictEqual(input.selectionStart, 0);
  assert.strictEqual(input.selectionEnd, input.value.length);

  console.log('scanner-input.integration.js: ok');
}, 0);
