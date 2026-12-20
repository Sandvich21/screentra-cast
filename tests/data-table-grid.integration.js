// Ghost rows and column sorting are a view over the records the server returned.
// A click edits the row id in that cell, and a blank ghost row is not a save.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const source = fs.readFileSync(path.join(__dirname, '..', 'static', 'js', 'data-tables.js'), 'utf8');
const sandbox = { window: {}, document: {}, console };
vm.runInNewContext(source, sandbox, { filename: 'data-tables.js' });
const DT = sandbox.window.DataTables;

function sameSort(actual, key, dir) {
  assert.strictEqual(actual && actual.key, key);
  assert.strictEqual(actual && actual.dir, dir);
}
sameSort(DT.nextSort(null, 'name'), 'name', 'asc');
sameSort(DT.nextSort({ key: 'name', dir: 'asc' }, 'name'), 'name', 'desc');
assert.strictEqual(DT.nextSort({ key: 'name', dir: 'desc' }, 'name'), null);
sameSort(DT.nextSort({ key: 'name', dir: 'asc' }, 'qty'), 'qty', 'asc');
assert.deepStrictEqual(Array.from(DT.sortLabels('integer')), ['Lowest first', 'Highest first']);
assert.deepStrictEqual(Array.from(DT.sortLabels('date')), ['Oldest first', 'Newest first']);
assert.deepStrictEqual(Array.from(DT.sortLabels('text')), ['Sort A–Z', 'Sort Z–A']);

assert.strictEqual(DT.draftIsBlank(null), true);
assert.strictEqual(DT.draftIsBlank({}), true);
assert.strictEqual(DT.draftIsBlank({ name: '', qty: '  ', ok: false }), true);
assert.strictEqual(DT.draftIsBlank({ name: 'Laptop 2' }), false);
assert.strictEqual(DT.draftIsBlank({ qty: '0' }), false, 'a typed zero is a value');

const laptop10 = { id: 'row-10', values: { name: 'Laptop 10', qty: 10 }, schema_version: 1, verified: true };
const laptop2 = { id: 'row-2', values: { name: 'Laptop 2', qty: 2 }, schema_version: 1, verified: true };
const sorted = [laptop2, laptop10];
const html = DT.buildGridHtml({
  fields: [
    { id: 'f-name', key: 'name', label: 'Name', type: 'text' },
    { id: 'f-qty', key: 'qty', label: 'Qty', type: 'integer' },
  ],
  records: sorted,
  directory: true,
  sort: { key: 'name', dir: 'asc' },
  showGhost: true,
  selected: new Set(),
  piiMasked: false,
  next: null,
});
const ids = [...html.matchAll(/data-record-id="([^"]+)"/g)].map((m) => m[1]);
assert.deepStrictEqual(ids, ['row-2', 'row-10'], 'the grid follows the sorted page, not insertion order');
assert.strictEqual(DT.recordById(sorted, ids[0]).values.name, 'Laptop 2');
assert.notStrictEqual(DT.recordById(sorted, ids[0]).values.name, 'Laptop 10');
assert.match(html, /data-field-key="name"[\s\S]*dt-sort-arrow[\s\S]*▲/);
assert.match(html, /Lowest first/);
assert.match(html, /data-ghost-row="1"/);
assert.match(html, /data-ghost-key="qty"/);

const submissions = DT.buildGridHtml({
  fields: [{ id: 'f-name', key: 'name', label: 'Name', type: 'text' }],
  records: [],
  directory: false,
  showGhost: false,
  selected: new Set(),
});
assert.doesNotMatch(submissions, /data-ghost-row/);
assert.match(submissions, /No rows yet/); // unified data tables (Dec 16) share one empty-state message

const draft = DT.buildGridHtml({
  fields: [{ id: 'f-name', key: 'name', label: 'Name', type: 'text' }],
  records: [laptop2],
  directory: true,
  draft: { values: { name: '' }, focus: 'name' },
  showGhost: true,
  selected: new Set(),
});
assert.match(draft, /data-draft-row="1"/);
assert.match(draft, /data-draft-focus="1"/);
assert.doesNotMatch(draft, /data-ghost-row/, 'the ghost comes back after the new row is saved, not while it is still empty');
assert.ok(DT.draftIsBlank({ name: '' }), 'leaving that row blank does not count as a row to save');

console.log('data-table-grid.integration.js: ok');
