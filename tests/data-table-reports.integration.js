// Column reporting toggle and Reports tab rendering stay on the Data Tables page.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const source = fs.readFileSync(path.join(__dirname, '..', 'static', 'js', 'data-tables.js'), 'utf8');
const sandbox = { window: {}, document: {}, console };
vm.runInNewContext(source, sandbox, { filename: 'data-tables.js' });
const DT = sandbox.window.DataTables;

assert.match(source, /Include this column in Reports/);
assert.match(source, /data-tab="reports">Reports/);
assert.match(source, /config\.reporting = reporting/);
assert.match(source, /Clear reporting data/);
assert.match(source, /Table records stay unchanged/);

const grid = DT.buildGridHtml({
  fields: [
    { id: 'f-name', key: 'name', label: 'Name', type: 'text', config: { reporting: true } },
    { id: 'f-note', key: 'note', label: 'Note', type: 'text', config: {} },
  ],
  records: [],
  directory: true,
  showGhost: false,
  selected: new Set(),
});
assert.match(grid, /dt-flag-report/);
assert.match(grid, /Included in Reports/);
assert.doesNotMatch(grid.split('Note')[1] || '', /dt-flag-report/);

const empty = DT.buildReportsHtml({ columns: [], fields: [], summary: {} }, { query: { preset: '30', bucket: 'day' }, canDelete: false });
assert.match(empty, /Include this column in Reports/);
assert.match(empty, /No columns in Reports yet/);

const html = DT.buildReportsHtml({
  report_retention_days: 90,
  report_include_admin: false,
  columns: [{ field_id: 'f-name', label: 'Name', reporting: true }],
  summary: { total_events: 4, set_count: 3, changed_count: 0, cleared_count: 1, unique_values: 2 },
  fields: [{
    field_id: 'f-name',
    label: 'Name',
    reporting: true,
    cleared_count: 1,
    frequent: [
      { label: 'Jane', count: 2, percent: 66.7, returning: true, last_seen: '2026-12-22T12:00:00Z' },
      { label: 'Ada', count: 1, percent: 33.3, returning: false, last_seen: '2026-12-21T12:00:00Z' },
    ],
    trend: [{ bucket: '2026-12-22', total: 4, sets: 3, changes: 0, clears: 1, sum: null }],
    numeric: { count: 3, sum: 10, avg: 3.3, min: 2, max: 5 },
  }],
}, { query: { preset: '30', from: '2026-11-23', to: '2026-12-22', bucket: 'day', field_id: '' }, canDelete: true });

assert.match(html, /Last 30 days/);
assert.match(html, /Export CSV/);
assert.match(html, /Frequent & returning values/);
assert.match(html, /Jane/);
assert.match(html, /dt-badge-return/);
assert.match(html, /2\+/);
assert.match(html, /Activity trend/);
assert.match(html, /Average 3.3/);
assert.doesNotMatch(html, /3\.333333/);
assert.match(html, /Count admin edits/);
assert.match(html, /Keep until cleared/);
assert.match(html, /Clear reporting data/);
assert.match(html, /id="dt-report-clear"/);

const hiddenClear = DT.buildReportsHtml({
  columns: [{ field_id: 'f-name', label: 'Name', reporting: true }],
  summary: {},
  fields: [],
}, { query: { preset: '7', bucket: 'week' }, canDelete: false });
assert.doesNotMatch(hiddenClear, /Clear reporting data/);

const range = DT.reportRange('7', '', '');
assert.ok(range.from && range.to);
assert.ok(range.from <= range.to);

console.log('data-table-reports.integration.js: ok');
