// Records tests/golden/weather_addon_frame.json from the pre-Phase-3 core renderers.  Run on a phase2c tree
// (static/js/player.js + weather.js still present):  node tests/support/weather-addon-frame.record.js <repo root>
const fs = require('fs'); const path = require('path');
const root = process.argv[2];
const lib = require(path.join(root, 'tests', 'support', 'weather-addon-frame.lib.js'));
const player = fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8').split('\n');
const engine = player.slice(72, 732).join('\n');
const icons = fs.readFileSync(path.join(root, 'static/js/weather-icons.js'), 'utf8');
const weatherJs = fs.readFileSync(path.join(root, 'static/js/weather.js'), 'utf8');
(async () => {
  const out = await lib.renderAll({ templateSources: [icons, engine], classicSources: [icons, weatherJs], classicMode: 'core' });
  fs.writeFileSync(path.join(root, 'tests', 'golden', 'weather_addon_frame.json'), JSON.stringify(out, null, 2) + '\n');
  console.log('recorded', Object.keys(out.template).length, Object.keys(out.classic).length);
})();
