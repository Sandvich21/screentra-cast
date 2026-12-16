// The editor must refresh table choices after tables are created elsewhere in the SPA.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const source = fs.readFileSync(path.join(__dirname, '..', 'static/js/editor-data.js'), 'utf8');
let tables = [{ id: 'existing', name: 'Existing table', archived_at: null }];
let requests = 0;
const sandbox = {
  Editor: { renderLayoutCanvasProperties() {} },
  window: {},
  document: { readyState: 'loading', addEventListener() {} },
  fetch: async () => ({ ok: true, text: async () => { requests += 1; return JSON.stringify({ tables }); } }),
  console,
};
sandbox.globalThis = sandbox;
vm.createContext(sandbox);
vm.runInContext(source, sandbox);

(async () => {
  const data = sandbox.window.EditorData;
  await data.tableList();
  tables = [...tables, { id: 'new-table', name: 'New table', archived_at: null }];
  const refreshed = await data.tableList();
  const ids = JSON.parse(JSON.stringify(refreshed.map((table) => table.id)));
  assert.deepStrictEqual(ids, ['existing', 'new-table'], 'newly created tables must appear in the editor selector');
  assert.strictEqual(requests, 2, 'opening the selector again must fetch the current table list');
  console.log('editor-data-table-list.test.js: ok');
})().catch((error) => { console.error(error); process.exitCode = 1; });
