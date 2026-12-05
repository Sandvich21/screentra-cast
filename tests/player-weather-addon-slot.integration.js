// Phase 3: the browser player renders weather widgets as a slot for the screentra.weather add-on frame
// and mounts it through the host shell's public mode; no core weather code or /api/weather call remains.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const source = fs.readFileSync(path.join(__dirname, '..', 'static/js/player.js'), 'utf8');
assert(!/\/api\/weather\//.test(source), 'player.js must not call the weather compatibility routes');
assert(!/weather\.html/.test(source), 'player.js must not embed the old weather iframe');
assert(!/ripleyWeatherForOffset|ripleyLoadWeatherData/.test(source), 'core weather helpers are gone');

const start = source.indexOf('var ripleyAddonSlots = (function()');
const end = source.indexOf('\n})();', start) + 6;
assert(start > 0 && end > start, 'slot block not found');
const calls = [];
const ctx = vm.createContext({
  ripleyTplEsc: (v) => String(v).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])),
  lg: () => {},
  window: {
    __ripleyInstalledFonts: [{ family: 'Inter', weight: 400, url: '/fonts/inter.woff2' }],
    ScreentraAddonWidgetHost: { mountPublicWidget: (node, id, comp, options, deps) => { calls.push({ id, comp, options, hasFetch: typeof deps.fetchJson === 'function' }); return Promise.resolve({ destroy() {} }); } },
  },
});
vm.runInContext(source.slice(start, end) + '\nthis.slots = ripleyAddonSlots;', ctx);
const slots = ctx.slots;

const props = slots.props({ lat: 40, lon: -75, template: '3day', _weather_data: { stale: 1 }, template_elements: [{ type: 'text' }] }, 'weather');
// 0.1.12-rc.2: frames get only the fonts their props name, as data: URLs prepared by the player page (a sandboxed
// frame cannot fetch /uploads/fonts itself); a widget without font_family gets none.
assert.deepStrictEqual(Object.keys(props).sort(), ['_widget_type', 'lat', 'lon', 'template', 'template_elements']);
// Zero-copy migration: a weather widget's stored configuration (layout/preset props, custom icon map) reaches the
// add-on frame unchanged; only the core's private runtime keys (_weather*) are dropped.
const stored = { location: 'Norman, OK', lat: '35.1234', lon: '-97.4321', units: 'fahrenheit', template: 'standard', days: '5',
  show_alerts: 'true', font_family: 'Inter', bg_color: '#000000', bg_opacity: '0.3', custom_icons: { '2': '/uploads/icons/two.png', '1_night': '/uploads/b.png' },
  template_elements: [{ type: 'variable', variable_key: 'weather_temp' }], _weather_data: { x: 1 }, _weather_loaded_at: 5 };
const mapped = slots.props(JSON.parse(JSON.stringify(stored)), 'weather');
for (const k of Object.keys(stored)) {
  if (k.indexOf('_weather') === 0) assert(!(k in mapped), k);
  else assert.strictEqual(JSON.stringify(mapped[k]), JSON.stringify(stored[k]), k);
}
const html = slots.slotHTML('screentra.weather', 'forecast', props);
assert.match(html, /^<div class="ripley-addon-slot" data-addon-slot="s1" data-addon-id="screentra\.weather" data-addon-component="forecast"/);

// mountAll finds unmounted slots once and hands the props to the host shell's public mount.
const node = { attrs: { 'data-addon-slot': 's1', 'data-addon-id': 'screentra.weather', 'data-addon-component': 'forecast' }, isConnected: true, clientWidth: 400, clientHeight: 300,
  getAttribute(k) { return this.attrs[k]; }, setAttribute(k, v) { this.attrs[k] = v; } };
const root = { querySelectorAll: () => (node.attrs['data-addon-mounted'] ? [] : [node]) };
slots.mountAll(root);
slots.mountAll(root);
assert.strictEqual(calls.length, 1, 'each slot mounts once');
assert.strictEqual(calls[0].id, 'screentra.weather');
assert.strictEqual(calls[0].comp, 'forecast');
assert.strictEqual(calls[0].options.props.lat, 40);
assert.strictEqual(JSON.stringify(calls[0].options.size), '{"w":400,"h":300}');
assert(calls[0].hasFetch);
// The weather branch of buildWidgetHTML uses the slot.
assert.match(source, /widget_type === 'weather'\) \{[\s\S]{0,400}ripleyAddonSlots\.slotHTML\('screentra\.weather', 'forecast'/);
console.log('player weather add-on slot ok');
