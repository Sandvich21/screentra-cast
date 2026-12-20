// The interactive palette's Data-table must create an editable table widget.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const source = fs.readFileSync(path.join(__dirname, '..', 'static/js/editor-data.js'), 'utf8');
const sandbox = {
  Editor: { renderLayoutCanvasProperties() {} },
  window: {},
  document: { readyState: 'loading', addEventListener() {} },
  fetch: async () => ({ ok: true, text: async () => JSON.stringify({ tables: [] }) }),
  console,
};
sandbox.globalThis = sandbox;
vm.createContext(sandbox);
vm.runInContext(source, sandbox);
const data = sandbox.window.EditorData;
assert.strictEqual(typeof data.widgetFromPaletteType, 'function', 'palette widget creation must be a shared testable conversion');
const widget = JSON.parse(JSON.stringify(data.widgetFromPaletteType('data-table')));
assert.strictEqual(widget.type, 'data-table-display', 'persisted widget type must remain compatible with existing display widgets');
assert.strictEqual(widget.props.editable, true, 'interactive Data-table must opt into editing');
const display = JSON.parse(JSON.stringify(data.widgetFromPaletteType('data-table-display')));
assert.strictEqual(display.props.editable, undefined, 'normal Data-table display remains read-only');
console.log('editor-interactive-data-table.test.js: ok');
