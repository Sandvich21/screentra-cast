// Player layout switches must clear modern-theme markers and rebind per-layout
// field-lookup listeners instead of leaving the previous layout's state behind.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const read = (file) => fs.readFileSync(path.join(root, file), 'utf8');

const playerHtml = read('static/player.html');
const previewHtml = read('static/preview.html');
const indexHtml = read('static/index.html');
assert.match(playerHtml, /interactive-widgets\.js\?v=20261230-print-label/);
assert.match(playerHtml, /player\.js\?v=20270101-embed-rss-data-table-menu/);
assert.match(previewHtml, /interactive-widgets\.js\?v=20261230-print-label/);
assert.match(previewHtml, /player\.js\?v=20270101-embed-rss-data-table-menu/);
assert.match(indexHtml, /interactive-widgets\.js\?v=20261230-print-label/);

const playerSrc = read('static/js/player.js');
assert.match(playerSrc, /function resetInteractiveRuntime/);
assert.match(playerSrc, /resetInteractiveRuntime\(rg\)/);
assert.match(playerSrc, /resetInteractiveRuntime\(root\)/);
assert.match(playerSrc, /resetInteractiveRuntime\(layer\)/);
assert.match(playerSrc, /RipleyInteractive\.clearTheme/);
assert.match(read('static/js/interactive-widgets.js'), /function clearTheme/);
assert.match(read('src/interactive_data/access.rs'), /display_allows_layout/);
assert.match(read('src/interactive_data/display.rs'), /access::display_allows_layout/);
assert.match(read('src/interactive_data/lookup.rs'), /access::display_allows_layout/);

const props = {};
const classes = new Set(['ix-root']);
const rootEl = {
  style: {
    containerType: 'size',
    setProperty(name, value) { props[name] = value; },
    removeProperty(name) { delete props[name]; },
  },
  dataset: { ixModern: '1' },
  classList: {
    add(name) { classes.add(name); },
    remove(name) { classes.delete(name); },
  },
  removeAttribute(name) { if (name === 'data-ix-modern') delete this.dataset.ixModern; },
  clientWidth: 1920,
  clientHeight: 1080,
  querySelectorAll: () => [],
};

const context = {
  console,
  URLSearchParams,
  window: { location: { pathname: '/preview.html', search: '', hash: '' } },
  location: { pathname: '/preview.html', search: '', hash: '' },
  document: { documentElement: { dataset: {} }, querySelector: () => null, getElementById: () => null, addEventListener() {}, removeEventListener() {} },
};
context.globalThis = context;
vm.createContext(context);
vm.runInContext(read('static/js/interactive-widgets.js'), context, { filename: 'interactive-widgets.js' });

const modern = { canvas_orientation: 'landscape', interactive_theme: context.RipleyInteractive.defaultTheme('dark') };
context.RipleyInteractive.mount(rootEl, modern, { width: 1920, height: 1080 }, { width: 1920, height: 1080 });
assert.equal(rootEl.dataset.ixModern, '1');
assert.ok(classes.has('ix-root'));
assert.ok(props['--ix-accent']);
assert.ok(props['--ix-surface']);

context.RipleyInteractive.mount(rootEl, { canvas_orientation: 'landscape' }, { width: 1920, height: 1080 }, { width: 1920, height: 1080 });
assert.equal(rootEl.dataset.ixModern, undefined);
assert.equal(classes.has('ix-root'), false);
assert.equal(props['--ix-accent'], undefined);
assert.equal(props['--ix-surface'], undefined);
assert.equal(props['--ix-font'], undefined);
assert.equal(rootEl.style.containerType, '');
assert.ok(props['--u']);

console.log('layout-switch.integration.js: ok');
