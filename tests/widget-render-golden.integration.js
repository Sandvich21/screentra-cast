// Characterization (golden) test for the cached player's rendering of the
// built-in weather, traffic and RTSP camera widgets.  Fetch is stubbed with
// canned server responses; Date is frozen.  Set GOLDEN_UPDATE=1 to rewrite
// tests/golden/cached_player_widget_html.json.
process.env.TZ = 'UTC';
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const files = ['static/install/player-client.sh', 'player-client/static/install/player-client.sh'];
const goldenPath = path.join(__dirname, 'golden', 'cached_player_widget_html.json');
const FROZEN = Date.parse('2020-03-02T12:00:00Z');

class FrozenDate extends Date {
  constructor(...args) { if (args.length === 0) super(FROZEN); else super(...args); }
  static now() { return FROZEN; }
}

const weatherBody = {
  source: 'noaa_nws', timezone: 'America/Chicago',
  daily: {
    time: ['2020-03-02', '2020-03-03', '2020-03-04'],
    temperature_2m_max: [61, 66, 58], temperature_2m_min: [44, 48, 40],
    precipitation_probability_max: [40, 0, 70],
    weather_code: [2, 1, 71], weather_code_day: [2, 1, 71], weather_code_night: [63, 0, 3],
    weather_code_morning: [45, null, null], weather_morning_until: ['2020-03-02T11:00:00-06:00', null, null],
    wind_speed: [15, 15, 25], weather_alerts: [['Dense Fog Advisory'], ['Flood Watch'], ['Flood Watch']],
  },
  current_weather: { temperature: 61, weathercode: 2, windspeed: 15, is_daytime: true },
  weather_meta: { fetched_at: '2020-03-02T12:00:00+00:00', stale: false },
};
const trafficBody = {
  source: 'penndot_rcrs', configured: true, available: true, delayed_or_incomplete: false,
  fetched_at: '2020-03-02T12:00:00+00:00', center: { lat: 40, lon: -75 }, radius_miles: 25,
  events: [
    { id: '2', category: 'closure', event_type: 'Closure', road: 'Near Road', direction: 'North', description: 'Closed for bridge repair', lane_status: 'closed', county: 'A', distance_miles: 0, latitude: 40, longitude: -75, last_update: '2020-03-02T10:00:00', detour: 'Yes' },
    { id: '3', category: 'crash', event_type: 'Accident', road: 'I-76', direction: '', description: 'Crash on shoulder', lane_status: 'open', county: 'B', distance_miles: 0.4, latitude: 40.004, longitude: -75.004, last_update: '', detour: '' },
  ],
  message: '',
};

function loadPlayer(file) {
  const source = fs.readFileSync(path.join(__dirname, '..', file), 'utf8');
  const match = source.match(/PLAYER_HTML = r'''([\s\S]*?)'''/);
  assert(match, `${file}: PLAYER_HTML not found`);
  const scriptMatch = match[1].match(/<script>([\s\S]*?)<\/script>/);
  assert(scriptMatch, `${file}: cached player script not found`);
  const storage = new Map();
  const requested = [];
  const respond = (body) => {
    const bytes = new TextEncoder().encode(JSON.stringify(body));
    let sent = false;
    return {
      ok: true, status: 200, headers: { get: () => null },
      text: async () => JSON.stringify(body), json: async () => body,
      body: { getReader: () => ({
        read: async () => { if (sent) return { done: true }; sent = true; return { done: false, value: bytes }; },
        cancel: async () => {}, releaseLock() {},
      }) },
    };
  };
  const context = {
    console, URLSearchParams, Date: FrozenDate, Math, Number, String, JSON, encodeURIComponent, TextDecoder, TextEncoder, Uint8Array,
    setInterval() {}, setTimeout() {},
    fetch: async (url) => {
      requested.push(String(url).replace(/(lat|lon)=[^&]*/g, '$1=_'));
      if (String(url).includes('/api/weather/forecast')) return respond(weatherBody);
      if (String(url).includes('/api/traffic/events')) return respond(trafficBody);
      return { ok: false, status: 404, headers: { get: () => null }, text: async () => '' };
    },
    window: { addEventListener() {}, localStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null), setItem: (k, v) => storage.set(k, String(v)) } },
    __SCREENTRA_SERVER_URL__: '',
    document: { documentElement: { contains: () => true, style: {} }, querySelectorAll: () => [], getElementById: () => ({ innerHTML: '' }) },
  };
  vm.createContext(context);
  vm.runInContext(scriptMatch[1], context, { filename: file });
  return { context, requested };
}

const weatherEls = (offset) => ['current_temp', 'high_temp', 'low_temp', 'weather_description', 'weather_alerts', 'precip_chance', 'wind_speed', 'weather_icon']
  .map((key, index) => ({ type: 'variable_text', x: 0, y: index * 20, width: 200, height: 20, z: index, props: { variable_source: 'weather', variable_key: key, day_offset: offset, font_size: 14 } }));
const trafficEls = ['traffic_crashes_closures', 'traffic_all'].map((key, index) => ({ type: 'variable_text', x: 0, y: index * 20, width: 300, height: 20, z: index, props: { variable_source: 'traffic', variable_key: key } }));
const widgets = {
  weather_template_today_imperial: { id: 'w2', widget_type: 'weather', x: 0, y: 0, w: 0.5, h: 0.5, z: 1, props: { lat: 40, lon: -75, units: 'imperial', template_width: 200, template_height: 160, template_elements: weatherEls(0) } },
  weather_template_tomorrow_metric: { id: 'w3', widget_type: 'weather', x: 0, y: 0, w: 0.5, h: 0.5, z: 1, props: { lat: 40, lon: -75, units: 'metric', template_width: 200, template_height: 160, template_elements: weatherEls(1) } },
  weather_template_day_three: { id: 'w4', widget_type: 'weather', x: 0, y: 0, w: 0.5, h: 0.5, z: 1, props: { lat: 40, lon: -75, template_width: 200, template_height: 160, template_elements: weatherEls(2) } },
  traffic_template: { id: 't3', widget_type: 'traffic', x: 0, y: 0, w: 0.5, h: 0.5, z: 1, props: { lat: 40, lon: -75, template_width: 300, template_height: 40, template_elements: trafficEls } },
  weather_default: { id: 'w1', widget_type: 'weather', x: 0, y: 0, w: 0.5, h: 0.5, z: 1, props: { lat: 40, lon: -75, units: 'imperial' } },
  traffic_default: { id: 't1', widget_type: 'traffic', x: 0, y: 0, w: 0.5, h: 0.5, z: 1, props: { lat: 40, lon: -75, radius_miles: 25 } },
  traffic_no_location: { id: 't2', widget_type: 'traffic', x: 0, y: 0, w: 0.5, h: 0.5, z: 1, props: {} },
  camera_rtsp: { id: 'c1', widget_type: 'camera', x: 0, y: 0, w: 0.5, h: 0.5, z: 1, props: { _addon_type: 'rtsp-stream', fit: 'contain' } },
  camera_local: { id: 'c2', widget_type: 'camera', x: 0, y: 0, w: 0.5, h: 0.5, z: 1, props: { facing: 'user' } },
};

(async () => {
  const actual = {};
  for (const file of files) {
    const { context, requested } = loadPlayer(file);
    assert.strictEqual(typeof context.renderWidget, 'function', `${file}: renderWidget missing`);
    const out = { markup: {}, fetches: {} };
    for (const [name, widget] of Object.entries(widgets)) {
      requested.length = 0;
      out.markup[name] = String(await context.renderWidget(JSON.parse(JSON.stringify(widget))));
      out.fetches[name] = requested.slice();
    }
    actual[file] = out;
  }
  assert.deepStrictEqual(actual[files[0]], actual[files[1]], 'the two installer copies must render identically');
  const rendered = JSON.stringify(actual, null, 2) + '\n';
  if (process.env.GOLDEN_UPDATE) { fs.writeFileSync(goldenPath, rendered); return; }
  assert.strictEqual(rendered, fs.readFileSync(goldenPath, 'utf8'), 'cached player widget markup changed');
  console.log('widget render golden: weather/traffic/camera markup unchanged');
})().catch((error) => { console.error(error.stack || error); process.exitCode = 1; });
