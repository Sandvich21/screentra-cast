const assert = require('assert');
const M = require('../static/js/layout-model.js');

// Mixed layout like the RC test layout: fractions and percent side by side.
const layout = { widgets: [
  { id: 'w-clock', type: 'clock', x: 42.15, y: 0.03, w: 35.9, h: 32.9, props: { format: '12h', show_seconds: true } },
  { id: 'w-title', type: 'text', x: 0.03, y: 0.03, w: 0.6, h: 0.14, props: { text: 'Hello', font_family: 'Lobster' } },
  { id: 'w-weather', type: 'weather', x: 0.63, y: 0.83, w: 41.52, h: 99.17, props: {} },
] };
assert.strictEqual(M.normalizeLayout(layout), true);
const [clock, title, weather] = layout.widgets;
assert.deepStrictEqual([title.x, title.y, title.w, title.h], [3, 3, 60, 14]);
assert.deepStrictEqual(title.props, { content: 'Hello', font_family: 'Lobster' });
assert.deepStrictEqual(clock.props, { format: 'hh:mm:ss A' });
assert.deepStrictEqual([weather.x, weather.y, weather.w], [0.63, 0.83, 41.52]);
assert.strictEqual(M.normalizeLayout(layout), false, 'idempotent');

assert.strictEqual(M.clockFormat('24h'), 'HH:mm');
assert.strictEqual(M.clockFormat('24h', 'true'), 'HH:mm:ss');
assert.strictEqual(M.clockFormat('12h'), 'hh:mm A');
assert.strictEqual(M.clockFormat('HH:mm:ss'), 'HH:mm:ss');
assert.strictEqual(M.clockFormat('<b>'), 'HH:mm');
assert.strictEqual(M.formatClock('12h', true, new Date(2026, 0, 1, 13, 5, 9)), '01:05:09 PM');
assert.strictEqual(M.formatClock('HH:mm', false, new Date(2026, 0, 1, 13, 5, 9)), '13:05');
assert.strictEqual(M.textOf({ text: 'old' }), 'old');
assert.strictEqual(M.textOf({ content: 'new', text: 'old' }), 'new');
// Existing content wins over a stray text key.
const t = { type: 'text', x: 10, y: 10, w: 20, h: 10, props: { content: 'new', text: 'old' } };
M.normalizeWidget(t);
assert.deepStrictEqual(t.props, { content: 'new' });

const singleImport = M.prepareImport({ name: 'Single', widgets: [] }, []);
assert.strictEqual(singleImport.length, 1);
assert.strictEqual(singleImport[0].id, '');
assert.strictEqual(singleImport[0].folder_id, null);

const namedImports = M.prepareImport({ layouts: [
  { name: 'Existing', widgets: [] },
  { name: 'EXISTING', widgets: [] },
] }, ['existing']);
assert.deepStrictEqual(namedImports.map(item => item.name), [
  'Existing (imported)', 'EXISTING (imported 2)',
]);

const duplicateIds = M.prepareImport({ widgets: [
  { id: 'same', type: 'text' },
  { id: 'same', type: 'text' },
] }, []);
assert.notStrictEqual(duplicateIds[0].widgets[0].id, duplicateIds[0].widgets[1].id);

const normalizedImport = M.prepareImport({ widgets: [
  { id: 'fraction', type: 'weather', x: 0.5, y: 0.25, w: 0.4, h: 0.3 },
  { id: 'copy', type: 'text', x: 0.1, y: 0.2, w: 0.5, h: 0.6, props: { text: 'Imported' } },
] }, []);
assert.deepStrictEqual(
  [normalizedImport[0].widgets[0].x, normalizedImport[0].widgets[0].y,
    normalizedImport[0].widgets[0].w, normalizedImport[0].widgets[0].h],
  [50, 25, 40, 30],
);
assert.deepStrictEqual(normalizedImport[0].widgets[1].props, { content: 'Imported' });

assert.throws(() => M.prepareImport({ foo: 1 }, []), Error);
assert.throws(() => M.prepareImport([], []), Error);
assert.throws(() => M.prepareImport(Array.from({ length: 51 }, () => ({ widgets: [] })), []), Error);
assert.throws(() => M.prepareImport({ widgets: [{ id: 'missing-type' }] }, []), Error);

// Widget ids are global on the server: imports never reuse the file's ids.
const fresh = M.prepareImport({ widgets: [{ id: 'keep-me', type: 'text' }] }, []);
assert.notStrictEqual(fresh[0].widgets[0].id, 'keep-me');
assert.ok(/^w-/.test(fresh[0].widgets[0].id));

// Parity with player.js buildWidgetHTML: 0-1 unless any of x/y/w/h > 1 (then percent as-is).
const playerPercent = w => [w.x, w.y, w.w, w.h].some(v => Math.abs(v) > 1) ? [w.x, w.y, w.w, w.h] : [w.x, w.y, w.w, w.h].map(v => v * 100);
const publishedRc = [ // RC test revision 3, as displayed on test-client2
  ['clock', [0.66, 0.03, 0.31, 0.14]], ['text', [0.03, 0.03, 0.6, 0.14]],
  ['traffic', [0.52, 0.22, 0.45, 0.7]], ['weather', [0.03, 0.22, 0.45, 0.7]],
];
for (const [type, [x, y, w, h]] of publishedRc.concat([['weather', [0.63, 0.83, 41.52, 99.17]], ['text', [42.15, 0.03, 0.6, 14]]])) {
  const widget = { type, x, y, w, h, props: {} };
  const expected = playerPercent(widget).map(v => Math.round(v * 1e4) / 1e4);
  M.normalizeWidget(widget);
  assert.deepStrictEqual([widget.x, widget.y, widget.w, widget.h].map(v => Math.round(v * 1e4) / 1e4), expected, type);
}
console.log('layout-model: ok');
