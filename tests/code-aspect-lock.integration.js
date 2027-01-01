#!/usr/bin/env node
'use strict';
// Aspect-lock math for 2D/3D code widgets, and refit when the symbology changes.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
function read(rel) { return fs.readFileSync(path.join(root, rel), 'utf8'); }

const ctx = {
  console,
  atob: (s) => Buffer.from(s, 'base64').toString('binary'),
  btoa: (s) => Buffer.from(s, 'binary').toString('base64'),
  module: { exports: {} },
};
ctx.window = ctx;
ctx.self = ctx;
ctx.globalThis = ctx;
vm.createContext(ctx);
vm.runInContext(read('static/js/vendor/bwip-js-min.js'), ctx);
if (!ctx.bwipjs && ctx.module.exports && ctx.module.exports.toSVG) ctx.bwipjs = ctx.module.exports;
ctx.module = { exports: {} };
vm.runInContext(read('static/js/code-draw.js'), ctx);
const D = ctx.ScreentraCodeDraw || ctx.module.exports;
assert.ok(ctx.bwipjs && ctx.bwipjs.toSVG, 'bwip-js encoder is loaded');

assert.strictEqual(typeof D.naturalAspect, 'function');
assert.strictEqual(typeof D.resizeLocked, 'function');
assert.strictEqual(typeof D.fitBox, 'function');

const qr = D.naturalAspect('SCREENTRA', { symbology: 'qr', quiet_zone: true, quiet_zone_size: 4 });
const qrQuietOff = D.naturalAspect('SCREENTRA', { symbology: 'qr', quiet_zone: false });
const aztec = D.naturalAspect('SCREENTRA', { symbology: 'aztec' });
assert.ok(Math.abs(qr - 1) < 1e-6, 'QR stays square with a quiet zone');
assert.ok(Math.abs(qrQuietOff - 1) < 1e-6, 'QR stays square without a quiet zone');
assert.ok(Math.abs(aztec - 1) < 1e-6, 'Aztec stays square');

const dm = D.naturalSize('SCREENTRA', { symbology: 'datamatrix' });
assert.ok(dm.width > 0 && dm.height > 0, 'Data Matrix reports a rendered size');
assert.ok(Math.abs(dm.width / dm.height - D.naturalAspect('SCREENTRA', { symbology: 'datamatrix' })) < 1e-9);

const code128 = D.naturalAspect('ABC-123', { symbology: 'code128' });
const code128Long = D.naturalAspect('HELLO-WORLD-1234567890', { symbology: 'code128' });
const pdf417 = D.naturalAspect('SCREENTRA', { symbology: 'pdf417' });
assert.ok(code128 > 1.2, 'Code 128 is wider than it is tall');
assert.ok(code128Long > code128, 'longer Code 128 payload widens the symbol');
assert.ok(pdf417 > 2, 'PDF417 uses the rendered stacked aspect');

['code39', 'ean13', 'upca', 'itf14'].forEach((symbology) => {
  const payload = symbology === 'ean13' ? '5901234123457' : (symbology === 'upca' ? '036000291452' : (symbology === 'itf14' ? '12345678901231' : 'ABC-123'));
  const aspect = D.naturalAspect(payload, { symbology });
  assert.ok(aspect > 1, symbology + ' locks to a wide rendered aspect');
});

// Canvas-unit resize keeps the rendered aspect from every handle.
const start = { x: 20, y: 20, w: 80, h: 80 };
const canvas = { width: 400, height: 300 };
['se', 'nw', 'e', 's', 'ne', 'sw', 'n', 'w'].forEach((handle) => {
  const next = D.resizeLocked(start, handle, handle.includes('w') || handle === 'w' ? -10 : 10, handle.includes('n') || handle === 'n' ? -10 : 10, 1, {
    canvas, unit: 'canvas', minW: 8, minH: 8,
  });
  assert.ok(Math.abs(next.w / next.h - 1) < 1e-6, handle + ' keeps a square lock');
});

const wide = D.resizeLocked({ x: 10, y: 10, w: 120, h: 40 }, 'e', 30, 0, 3, {
  canvas, unit: 'canvas', minW: 8, minH: 8,
});
assert.ok(Math.abs(wide.w / wide.h - 3) < 1e-6, 'east handle keeps a 3:1 lock');
assert.strictEqual(wide.x, 10);

// Percent geometry on a 16:9 canvas: a square symbol is taller in percent than it is wide.
const landscape = { width: 1920, height: 1080 };
const percentAspect = D.boxAspect(1, landscape, 'percent');
assert.ok(Math.abs(percentAspect - (1080 / 1920)) < 1e-9);
const fittedQr = D.fitBox({ x: 10, y: 8, w: 16, h: 16 }, percentAspect, { canvas: landscape, unit: 'percent', minW: 6, minH: 5 });
assert.strictEqual(fittedQr.x, 10);
assert.strictEqual(fittedQr.y, 8);
assert.ok(Math.abs(fittedQr.w / fittedQr.h - percentAspect) < 1e-6, 'load fit keeps width and top-left');
assert.ok(fittedQr.h > fittedQr.w, '16:9 canvas needs a taller percent box for a square QR');

// Saved mismatched box is only a display fit; the helper does not require mutation.
const saved = { x: 12, y: 14, w: 28, h: 10 };
const display = D.fitWidgetBox({ x: 12, y: 14, w: 28, h: 10, type: 'code', props: { symbology: 'qr', text: 'SCREENTRA' } }, landscape, 'percent', 'SCREENTRA');
assert.deepStrictEqual(saved, { x: 12, y: 14, w: 28, h: 10 });
assert.ok(D.boxesDiffer(saved, display), 'mismatched saved box fits on display');

// Symbology change refits immediately, keeping width and the top-left corner.
const qrBox = { x: 16, y: 18, width: 140, height: 140 };
const afterPdf = D.fitBox(qrBox, D.naturalAspect('SCREENTRA', { symbology: 'pdf417' }), {
  canvas: { width: 800, height: 600 }, unit: 'canvas', minW: 12, minH: 8,
});
assert.strictEqual(afterPdf.x, 16);
assert.strictEqual(afterPdf.y, 18);
assert.strictEqual(afterPdf.w, 140);
assert.ok(afterPdf.h < 140, 'PDF417 refit shortens the box');
assert.ok(Math.abs(afterPdf.w / afterPdf.h - pdf417) < 1e-6);

const after128 = D.fitBox(qrBox, code128, { canvas: { width: 800, height: 600 }, unit: 'canvas', minW: 12, minH: 8 });
assert.ok(Math.abs(after128.w / after128.h - code128) < 1e-6, 'Code 128 refit uses the rendered aspect');

const quietQr = D.naturalSize('SCREENTRA', { symbology: 'qr', quiet_zone_size: 8 });
const tightQr = D.naturalSize('SCREENTRA', { symbology: 'qr', quiet_zone: false });
assert.ok(quietQr.width > tightQr.width, 'quiet zone is part of the rendered size');
assert.ok(Math.abs(quietQr.width / quietQr.height - 1) < 1e-6);

const snapped = D.snapLocked({ x: 20, y: 20, w: 83, h: 83 }, 'se', 1, {
  start: { x: 20, y: 20, w: 80, h: 80 }, stepX: 10, stepY: 10, canvas, unit: 'canvas', minW: 8, minH: 8,
});
assert.ok(Math.abs(snapped.w / snapped.h - 1) < 1e-6, 'grid snap keeps the aspect lock');
assert.strictEqual(snapped.w, 80);

const index = read('static/index.html');
assert(index.includes('code-draw.js?v=20270101-code-aspect'), 'code-draw cache bust');
assert(index.includes('editor.js?v=20270101-approvals-nav-code-aspect'), 'editor cache bust');
assert(index.includes('canvas-host.js?v=20270101-code-aspect'), 'canvas host cache bust');
assert(index.includes('app.js?v=20270101-approvals-nav-code-aspect'), 'app cache bust');
assert(index.includes('templates-page.js?v=20270101-code-aspect'), 'templates page cache bust');
assert(read('static/js/editor.js').includes('resizeLocked'), 'layout editor locks code resize');
assert(read('static/js/canvas-host.js').includes('resizeLocked'), 'Templates canvas locks code resize');
assert(read('static/js/app.js').includes('resizeLocked'), 'label/template builder locks code resize');
assert(read('static/js/app.js').includes('_fitCodeElement'), 'builder refits code boxes');
assert(read('static/player.html').includes('code-draw.js?v=20270101-code-aspect'), 'player cache bust');
assert(!read('static/js/player.js').includes('resizeLocked'), 'player output path stays aspect-preserved without editor lock');

console.log('code-aspect-lock.integration.js ok');
