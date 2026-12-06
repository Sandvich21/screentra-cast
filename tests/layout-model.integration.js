const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const M = require('../static/js/layout-model.js');

const root = path.join(__dirname, '..');
const geometryCases = JSON.parse(fs.readFileSync(path.join(__dirname, 'fixtures/geometry_fraction_cases.json'), 'utf8'));
for (const [x, y, w, h, expected] of geometryCases) assert.strictEqual(M.isFractionGeometry(x, y, w, h), expected);
assert.strictEqual(M.isFractionGeometry(NaN, 0, 0.5, 0.5), false);
assert.strictEqual(M.isFractionGeometry(Infinity, 0, 0.5, 0.5), false);
assert.strictEqual(M.isFractionGeometry(undefined, 0, 0.5, 0.5), false);
const playerSource = fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8');
const fractionFunction = playerSource.match(/function ripleyGeometryIsFraction\(x, y, w, h\) \{[\s\S]*?\n\}/);
assert.ok(fractionFunction, 'player geometry helper is present');
const playerContext = { Number };
vm.runInNewContext(`${fractionFunction[0]}; this.check = ripleyGeometryIsFraction;`, playerContext);
for (const [x, y, w, h, expected] of geometryCases) assert.strictEqual(playerContext.check(x, y, w, h), expected);
for (const value of [NaN, Infinity, undefined]) assert.strictEqual(playerContext.check(value, 0, 0.5, 0.5), false);
const rendererSource = fs.readFileSync(path.join(root, 'player-client/scripts/screentra-player-renderer.py'), 'utf8');
assert.ok(rendererSource.includes('percentMode=![rx,ry,rw,rh].every(v=>Number.isFinite(v)&&v>=0&&v<=1)'));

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

// Parity with the player's shared geometry rule.
const playerPercent = w => playerContext.check(w.x, w.y, w.w, w.h) ? [w.x, w.y, w.w, w.h].map(v => v * 100) : [w.x, w.y, w.w, w.h];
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

// Horizontal snap must not glue widgets that share an edge: a 3% floor used to snap x=1 back to 3
// when a neighbour sat at x=3, so you could not drag to the canvas sides.
// Mid-canvas: a neighbour at x=40 must not glue a widget at x=38 when the threshold is 1%
// (the old 3% floor would pull it back, which is why widgets aligned at x=3 could not reach x=0).
const neighbour = { x: 40, y: 3, w: 20, h: 14 };
const unstuck = M.snapPosition(38, 3, 20, 14, [neighbour], 1, 1);
assert.strictEqual(unstuck.x, 38);
assert.strictEqual(unstuck.snappedX, false);
const stuckWithOldFloor = M.snapPosition(38, 3, 20, 14, [neighbour], 3, 3);
assert.strictEqual(stuckWithOldFloor.x, 40, 'a 3% threshold is what used to lock the widget');

// Canvas sides are snap targets, and the clamp lets a widget sit flush at x=0 and x+w=100.
const toLeft = M.snapPosition(0.4, 10, 20, 15, [], 1, 1);
assert.strictEqual(toLeft.x, 0);
assert.strictEqual(toLeft.snappedX, true);
const toRight = M.snapPosition(79.6, 10, 20, 15, [], 1, 1);
assert.strictEqual(toRight.x, 80);
assert.strictEqual(toRight.snappedX, true);
assert.deepStrictEqual(M.clampPosition(-4, 10, 20, 15), { x: 0, y: 10 });
assert.deepStrictEqual(M.clampPosition(90, 10, 20, 15), { x: 80, y: 10 });
assert.deepStrictEqual(M.clampPosition(10, -2, 20, 15), { x: 10, y: 0 });
assert.deepStrictEqual(M.clampPosition(10, 90, 20, 15), { x: 10, y: 85 });

// Group drag: the same clamp used for a group's bounding box must allow x=0 and x+w=100.
const group = [{ x: 3, y: 3, w: 20, h: 10 }, { x: 52, y: 22, w: 45, h: 70 }];
const minX = Math.min(...group.map(g => g.x)), maxX = Math.max(...group.map(g => g.x + g.w));
const leftDx = Math.max(-minX, Math.min(100 - maxX, -20));
assert.strictEqual(minX + leftDx, 0);
const rightDx = Math.max(-minX, Math.min(100 - maxX, 50));
assert.strictEqual(maxX + rightDx, 100);


assert.strictEqual(M.designWidth('landscape'), 960);
assert.strictEqual(M.designWidth('portrait'), 540);
assert.strictEqual(M.outputWidth('landscape'), 1920);
assert.notStrictEqual(M.designWidth('landscape'), M.outputWidth('landscape'), '100% (design) is not the same as 1:1 output');
assert.strictEqual(M.clampZoomWidth(0, 'landscape'), null);
assert.strictEqual(M.clampZoomWidth(Number.NaN, 'landscape'), null);
assert.strictEqual(M.clampZoomWidth(12, 'landscape'), null);
assert.strictEqual(M.clampZoomWidth('nope', 'landscape'), null);
assert.strictEqual(M.clampZoomWidth(960, 'landscape'), 960);
assert.strictEqual(M.clampZoomWidth(99999, 'landscape'), 3840);
assert.strictEqual(M.parseSavedZoom(null), 'fit');
assert.strictEqual(M.parseSavedZoom('0'), 'fit');
assert.strictEqual(M.parseSavedZoom('NaN'), 'fit');
assert.strictEqual(M.parseSavedZoom('{}'), 'fit');
assert.strictEqual(M.parseSavedZoom('fit'), 'fit');
assert.strictEqual(M.parseSavedZoom('100%'), 'design');
assert.strictEqual(M.parseSavedZoom('960'), 960);
assert.strictEqual(M.zoomPercent(0, 'landscape'), null);
assert.strictEqual(M.zoomPercent(Number.NaN, 'landscape'), null);
assert.strictEqual(M.zoomPercent(960, 'landscape'), 100);
assert.strictEqual(M.zoomPercent(1920, 'landscape'), 200);
assert.strictEqual(M.zoomPercent(540, 'portrait'), 100);


// Fit is the largest no-scroll size, not capped at 100% (960px landscape / 540px portrait).
const tall = M.fitCanvasSize(2000, 800, 'landscape', 8);
assert.ok(tall && tall.width > 960, 'Fit may exceed the design width');
assert.ok(tall.width <= 2000 - 16 && tall.height <= 800 - 16);
assert.ok(Math.abs(tall.width / tall.height - 16 / 9) < 0.02);
// Height-limited landscape: 784px box height → width 1393 at 16:9.
assert.strictEqual(tall.width, Math.floor((800 - 16) * 16 / 9) || tall.width);
const wide = M.fitCanvasSize(500, 800, 'landscape', 8);
assert.ok(wide.width <= 500 - 16);
assert.ok(wide.height <= 800 - 16);
// Portrait is limited by height when the window is wide and short.
const port = M.fitCanvasSize(1200, 800, 'portrait', 8);
assert.ok(port.width <= (800 - 16) * 9 / 16 + 1, 'portrait width comes from available height');
assert.ok(port.width < port.height);
assert.ok(Math.abs(port.width / port.height - 9 / 16) < 0.02);
assert.strictEqual(M.fitCanvasSize(50, 50, 'landscape', 8), null);
assert.ok(M.fitCanvasSize(1920, 1080, 'landscape', 8).width > 960);


assert.deepStrictEqual(M.ZOOM_STEPS.slice(0, 4), [25, 50, 75, 100]);
assert.strictEqual(M.stepZoomPercent(100, 'in'), 125);
assert.strictEqual(M.stepZoomPercent(100, 'out'), 75);
assert.strictEqual(M.stepZoomPercent(120, 'in'), 125, 'from Fit at 120%, plus goes to the next step');
assert.strictEqual(M.stepZoomPercent(120, 'out'), 100);
assert.strictEqual(M.stepZoomPercent(25, 'out'), 25);
assert.strictEqual(M.stepZoomPercent(400, 'in'), 400);
assert.strictEqual(M.widthForPercent(100, 'landscape'), 960);
assert.strictEqual(M.widthForPercent(200, 'landscape'), 1920);
assert.strictEqual(M.widthForPercent(50, 'landscape'), 480);
assert.strictEqual(M.zoomControlLabel('fit', 120), 'Fit (120%)');
assert.strictEqual(M.zoomControlLabel('fit', null), 'Fit');
assert.strictEqual(M.zoomControlLabel('actual', 200), '1:1 (200%)');
assert.strictEqual(M.zoomControlLabel('design', 100), '100%');
assert.strictEqual(M.zoomControlLabel(150, 150), '150%');

console.log('layout-model: ok');




