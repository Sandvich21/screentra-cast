// Phase 4 parity test for the screentra.traffic add-on frame.
//
// tests/golden/traffic_addon_frame.json was recorded from the *core* player before traffic moved out
// (addon-revamp/phase3: ripleyLoadTrafficData, traffic-runtime.js closure rules, buildWidgetHTML's traffic card and
// the template engine; tests/support/traffic-addon-frame.record.js).  This test renders the same widgets with the
// add-on's frame (addon-packages/screentra-traffic/package/web) and must produce byte-identical markup, the same
// data request and the same closure-tracking state.  GOLDEN_UPDATE is deliberately not supported: re-record from
// phase3 instead.
process.env.TZ = 'UTC';
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const lib = require('./support/traffic-addon-frame.lib.js');

const web = path.join(__dirname, '..', 'addon-packages', 'screentra-traffic', 'package', 'web');
const read = (f) => fs.readFileSync(path.join(web, f), 'utf8');
const golden = JSON.parse(fs.readFileSync(path.join(__dirname, 'golden', 'traffic_addon_frame.json'), 'utf8'));
// Phase 6 (0.1.12): the only intended change: the event map image comes from the add-on's raw image channel instead
// of the removed core /api/traffic/map.png, and only crash/closure/delay travel as a category.
const phase6MapUrl = (html) => html.replace(/\/api\/traffic\/map\.png\?(lat=[^&"]+&amp;lon=[^&"]+)(?:&amp;category=([a-z_]+))?/g,
  (m, coords, cat) => `/api/addons/screentra.traffic/public/map/image?${coords}${['crash', 'closure', 'delay'].includes(cat) ? `&amp;category=${cat}` : ''}`);
for (const k of Object.keys(golden)) golden[k].html = phase6MapUrl(golden[k].html);

// index.html order after sdk.js (the host bridge, mocked here).
const order = [...read('index.html').matchAll(/<script src="([^"]+)"><\/script>/g)].map((m) => m[1]);
assert.deepStrictEqual(order, ['sdk.js', 'storage.js', 'traffic-runtime.js', 'template-sdk.js', 'card.js', 'widget.js']);

(async () => {
  const actual = await lib.renderFrame(order.slice(1).map(read));
  assert.deepStrictEqual(Object.keys(actual), Object.keys(golden));
  for (const name of Object.keys(golden)) {
    assert.strictEqual(actual[name].html, golden[name].html, `${name}: markup differs from the pre-Phase-4 player`);
    assert.deepStrictEqual(actual[name].requests, golden[name].requests, `${name}: data request differs`);
    assert.strictEqual(actual[name].storage, golden[name].storage, `${name}: closure tracking state differs`);
  }
  // The frame reaches nothing but its own channel: no fetch / XHR / direct storage.
  for (const f of order) {
    const src = read(f);
    assert(!/\bfetch\s*\(/.test(src) && !/XMLHttpRequest/.test(src), `${f} must not reach the network`);
    assert(!/window\.localStorage|\blocalStorage\.(get|set)Item/.test(src.replace(/root\.localStorage[^\n]*/g, '')), `${f} must not touch localStorage`);
  }
  console.log(`traffic add-on frame: ${Object.keys(golden).length} cases match the pre-Phase-4 player`);
})().catch((e) => { console.error(e.stack || e); process.exitCode = 1; });
