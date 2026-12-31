#!/usr/bin/env node
'use strict';
// Snap-to-safe-area math and per-template toggle persistence for the label editor.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const Snap = require('../static/js/label-safe-snap.js');

const root = path.join(__dirname, '..');
function read(rel) { return fs.readFileSync(path.join(root, rel), 'utf8'); }

const canvas = { width: 1000, height: 500 };
const guides = Snap.guides(canvas);
assert.deepStrictEqual(guides.x, [40, 960]);
assert.deepStrictEqual(guides.y, [20, 480]);

assert.strictEqual(Snap.thresholdCanvasUnits(6, 1), 6);
assert.strictEqual(Snap.thresholdCanvasUnits(6, 2), 3);
assert.strictEqual(Snap.thresholdCanvasUnits(6, 0.5), 12);
assert.ok(Math.abs(Snap.thresholdCanvasUnits(6, 1.7) - (6 / 1.7)) < 1e-9);

// Move: left edge within the zoom-scaled threshold snaps to the inset guide.
const nearLeft = Snap.snapMove({ x: 43, y: 80, width: 100, height: 40 }, canvas, { scale: 1 });
assert.strictEqual(nearLeft.x, 40);
assert.strictEqual(nearLeft.y, 80);
assert.strictEqual(nearLeft.width, 100);

// Same canvas-unit gap is outside the threshold when the canvas is zoomed in.
const zoomedOutOfRange = Snap.snapMove({ x: 44, y: 80, width: 100, height: 40 }, canvas, { scale: 2 });
assert.strictEqual(zoomedOutOfRange.x, 44, '4 canvas units is more than 3 units at 2x zoom');

const zoomedInRange = Snap.snapMove({ x: 42.5, y: 80, width: 100, height: 40 }, canvas, { scale: 2 });
assert.strictEqual(zoomedInRange.x, 40, '2.5 canvas units is within 3 units at 2x zoom');

// Right edge snaps without changing width.
const nearRight = Snap.snapMove({ x: 857, y: 80, width: 100, height: 40 }, canvas, { scale: 1 });
assert.strictEqual(nearRight.x, 860);
assert.strictEqual(nearRight.width, 100);

// Far from every guide: no snap.
const far = Snap.snapMove({ x: 200, y: 120, width: 80, height: 30 }, canvas, { scale: 1 });
assert.deepStrictEqual(far, { x: 200, y: 120, width: 80, height: 30 });

// Toggle off: no snap even when the edge is on the guide's doorstep.
const disabled = Snap.snapMove({ x: 41, y: 21, width: 80, height: 30 }, canvas, { enabled: false, scale: 1 });
assert.deepStrictEqual(disabled, { x: 41, y: 21, width: 80, height: 30 });

// Resize: moving edges snap; the opposite edge stays put.
const resizeE = Snap.snapResize({ x: 100, y: 80, width: 856, height: 40 }, 'e', canvas, { scale: 1 });
assert.strictEqual(resizeE.x, 100);
assert.strictEqual(resizeE.width, 860);

const resizeW = Snap.snapResize({ x: 43, y: 80, width: 100, height: 40 }, 'w', canvas, { scale: 1 });
assert.strictEqual(resizeW.x, 40);
assert.strictEqual(resizeW.width, 103);

const resizeS = Snap.snapResize({ x: 100, y: 80, width: 100, height: 397 }, 's', canvas, { scale: 1 });
assert.strictEqual(resizeS.y, 80);
assert.strictEqual(resizeS.height, 400);

const resizeOff = Snap.snapResize({ x: 43, y: 80, width: 100, height: 40 }, 'w', canvas, { enabled: false, scale: 1 });
assert.deepStrictEqual(resizeOff, { x: 43, y: 80, width: 100, height: 40 });

// Persistence: missing setting defaults on; explicit false stays off; other option keys survive.
assert.strictEqual(Snap.readSnapToSafeArea(undefined), true);
assert.strictEqual(Snap.readSnapToSafeArea({}), true);
assert.strictEqual(Snap.readSnapToSafeArea({ legacy_label_snapshot: { widgets: [] } }), true);
assert.strictEqual(Snap.readSnapToSafeArea({ snap_to_safe_area: true }), true);
assert.strictEqual(Snap.readSnapToSafeArea({ snap_to_safe_area: false }), false);
const savedOff = Snap.writeSnapToSafeArea({ legacy_label_snapshot: { widgets: [1] }, label_elements_version: 3 }, false);
assert.strictEqual(savedOff.snap_to_safe_area, false);
assert.deepStrictEqual(savedOff.legacy_label_snapshot, { widgets: [1] });
assert.strictEqual(savedOff.label_elements_version, 3);
const savedOn = Snap.writeSnapToSafeArea(savedOff, true);
assert.strictEqual(savedOn.snap_to_safe_area, true);
assert.strictEqual(Snap.readSnapToSafeArea(savedOn), true);

const index = read('static/index.html');
assert(index.includes('label-safe-snap.js?v=20261231-label-safe-snap'), 'snap helper cache bust');
assert(index.includes('app.js?v=20261231-line-shape-safe-snap-label-code'), 'app cache bust');
assert(index.includes('templates-page.js?v=20261231-line-shape-safe-snap-label-code'), 'templates page cache bust');

const templates = read('static/js/templates-page.js');
assert(templates.includes('templates-label-snap-safe'), 'label options bar has the snap toggle');
assert(templates.includes('Snap to safe area'), 'toggle label');
assert(templates.includes('snap_to_safe_area') || templates.includes('writeLabelSnapToSafeArea'), 'toggle is written into label options');

const app = read('static/js/app.js');
assert(app.includes('_applyLabelSafeAreaSnap'), 'label drag/resize applies safe-area snap');
assert(app.includes('_snapTemplateValue'), 'existing grid snap stays in the drag path');

const render = read('src/printing/render.rs');
assert(!render.includes('snap_to_safe_area'), 'print renderer ignores the editor snap toggle');
const jobs = read('src/printing/jobs.rs');
assert(!jobs.includes('snap_to_safe_area'), 'print jobs ignore the editor snap toggle');

console.log('label-safe-snap.integration.js ok');
