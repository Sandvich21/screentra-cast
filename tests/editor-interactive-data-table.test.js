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
sandbox.Editor.currentLayout = { interactive: true };
const widget = JSON.parse(JSON.stringify(data.widgetFromPaletteType('data-table')));
assert.strictEqual(widget.type, 'data-table-display', 'persisted widget type must remain compatible with existing display widgets');
assert.strictEqual(widget.props.editable, true, 'interactive Data-table must opt into editing');
assert.strictEqual(widget.props.display_only, false, 'interactive Data table is not display-only');
sandbox.Editor.currentLayout = { interactive: false };
const display = JSON.parse(JSON.stringify(data.widgetFromPaletteType('data-table')));
assert.strictEqual(display.props.display_only, true, 'normal Data table defaults to Display only');
assert.strictEqual(display.props.editable, false, 'Display only tables stay read-only');
console.log('editor-interactive-data-table.test.js: ok');
