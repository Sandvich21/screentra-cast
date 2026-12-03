// Phase 3 parity test for the screentra.weather add-on frame.
//
// tests/golden/weather_addon_frame.json was recorded from the *core* renderers before weather moved out
// (static/js/player.js template engine and static/js/weather.js classic templates at addon-revamp/phase2c,
// tests/support/weather-addon-frame.record.js run on that tree / docs/ADDON_REVAMP.md Phase 3) with the Meteocons
// base path normalised.  This test renders the same inputs with the add-on's own copies
// (addon-packages/screentra-weather/package/web) and must produce byte-identical markup.
// GOLDEN_UPDATE=1 rewrites the golden from the add-on (only for an intentional change).
process.env.TZ = 'UTC';
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const lib = require('./support/weather-addon-frame.lib.js');

const web = path.join(__dirname, '..', 'addon-packages', 'screentra-weather', 'package', 'web');
const read = (f) => fs.readFileSync(path.join(web, f), 'utf8');
const goldenPath = path.join(__dirname, 'golden', 'weather_addon_frame.json');

const actual = lib.renderAll({
  templateSources: [read('weather-icons.js'), read('template-sdk.js')],
  classicSources: [read('weather-icons.js'), read('classic.js')],
  classicMode: 'addon',
});
(async () => {
  const resolved = await actual;
  const text = JSON.stringify(resolved, null, 2) + '\n';
  if (process.env.GOLDEN_UPDATE) { fs.writeFileSync(goldenPath, text); console.log('golden rewritten'); return; }
  assert.strictEqual(text, fs.readFileSync(goldenPath, 'utf8'), 'weather add-on frame markup differs from the pre-Phase-3 core');
  // The frame must not reach the network or the host: no fetch, no absolute host paths for its own assets.
  for (const f of ['widget.js', 'classic.js', 'template-sdk.js', 'weather-icons.js']) {
    assert(!/\bfetch\s*\(/.test(read(f).replace(/was `fetch\('\/api\/weather\/forecast'\)`/, '')), `${f} must not call fetch`);
    assert(!read(f).includes('/assets/weather/meteocons'), `${f} must use the packaged icons`);
  }
  console.log(`weather add-on frame: ${Object.keys(resolved.template).length} template + ${Object.keys(resolved.classic).length} classic cases match the pre-Phase-3 core`);
})().catch((e) => { console.error(e.stack || e); process.exitCode = 1; });
