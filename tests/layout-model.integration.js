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
console.log('layout-model: ok');
