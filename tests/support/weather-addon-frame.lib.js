// Shared harness for the weather add-on frame parity test: runs a renderer in a vm context with a frozen
// clock and a tiny fake DOM, over a fixed set of inputs.  Not a test file itself.
'use strict';
const vm = require('vm');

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
    wind_speed: [15, 15, 25], weather_alerts: [['Dense Fog Advisory'], ['Flood Watch'], ['Severe Thunderstorm Warning']],
  },
  current_weather: { temperature: 61, weathercode: 2, windspeed: 15, is_daytime: true },
  weather_meta: { fetched_at: '2020-03-02T12:00:00+00:00', stale: false },
};
const nightBody = JSON.parse(JSON.stringify(weatherBody));
nightBody.current_weather.is_daytime = false;

const KEYS = ['current_temp', 'high_temp', 'low_temp', 'weather_description', 'weather_alerts', 'precip_chance', 'wind_speed',
  'weather_icon', 'morning_weather_condition', 'morning_weather_until', 'morning_weather_summary', 'weather-alert-code'];
const els = (offset, extra) => KEYS.map((key, i) => ({ type: 'variable_text', x: 0, y: i * 20, width: 200, height: 20, z: i,
  props: Object.assign({ variable_source: 'weather', variable_key: key, day_offset: offset, font_size: 14 }, extra || {}) }));
const icons = (extra) => [
  { type: 'variable_icon', x: 0, y: 0, width: 64, height: 64, z: 1, props: Object.assign({ variable_key: 'weather_icon', day_offset: 0 }, extra || {}) },
  { type: 'variable_icon', x: 70, y: 0, width: 64, height: 64, z: 2, props: Object.assign({ variable_key: 'weather_icon', day_offset: 1 }, extra || {}) },
  { type: 'variable_icon', x: 140, y: 0, width: 64, height: 64, z: 3, props: { variable_key: 'weather-alert-code', day_offset: 2 } },
  { type: 'text', x: 0, y: 70, width: 200, height: 20, z: 4, props: { text: 'Forecast', font_size: 18 } },
  { type: 'rectangle', x: 0, y: 90, width: 200, height: 4, z: 0, props: { color: '#334155', shape: 'line' } },
];
const repeated = [{ type: 'variable_text', x: 0, y: 0, width: 60, height: 20, z: 1, repeat: { mode: 'horizontal', count: 3, gap_x: 5, gap_y: 0 },
  props: { variable_source: 'weather', variable_key: 'high_temp', day_offset: 0 } }];

function templateCases() {
  const base = { lat: 40, lon: -75, template_width: 200, template_height: 240 };
  const w = (extra, data) => Object.assign({ _widget_type: 'weather', _weather_data: data === undefined ? weatherBody : data }, base, extra);
  return {
    today_imperial: w({ units: 'imperial', template_elements: els(0) }),
    tomorrow_metric: w({ units: 'metric', template_elements: els(1) }),
    day_three_unit_c: w({ unit: 'C', template_elements: els(2) }),
    hide_if_empty: w({ template_elements: els(1, { hide_if_empty: true }) }),
    icons_default: w({ template_elements: icons() }),
    icons_night: w({ template_elements: icons() }, nightBody),
    icons_morning_split: w({ template_elements: icons({ weather_icon_mode: 'morning_split' }) }),
    icons_alert_condition: w({ template_elements: icons({ weather_icon_alerts: true }) }),
    icons_custom: w({ custom_icons: { '2': '/uploads/icons/two.png', '1': '/uploads/icons/one.png', '45': '/uploads/icons/fog.png' }, template_elements: icons({ weather_icon_mode: 'morning_split' }) }),
    repeat_group: w({ template_elements: repeated }),
    sample_data: w({ lat: 0, lon: 0, template_elements: els(0) }, null),
  };
}

function classicCases() {
  const q = (o) => Object.assign({ lat: '40', lon: '-75', template: '3day', color: '#ffffff', accent: '#4a90d9', location: 'Testville', unit: 'F', morning_split: 'false' }, o);
  return {
    default_3day_f: q({}),
    celsius_split: q({ unit: 'C', morning_split: 'true' }),
    custom_icons: q({ icons: JSON.stringify({ '2': '/uploads/a.png', '1_night': '/uploads/b.png' }), bg_color: '#000000', bg_opacity: '0.3', text_outline_width: '2' }),
    sample_zero: q({ lat: '0', lon: '0', location: '' }),
  };
}

// ---------------------------------------------------------------- fake DOM --
function fakeDocument() {
  class El {
    constructor(tag) { this.tagName = tag; this.children = []; this.className = ''; this._html = null; this._text = null; this.style = { setProperty() {} };
      const self = this; this.classList = { add(c) { if (!self.className.split(' ').includes(c)) self.className = (self.className + ' ' + c).trim(); }, remove(c) { self.className = self.className.split(' ').filter((x) => x !== c).join(' '); } }; }
    appendChild(c) { this.children.push(c); this._html = null; this._text = null; return c; }
    replaceChildren(...c) { this.children = c; this._html = null; this._text = null; }
    set innerHTML(v) { this._html = String(v); this.children = []; this._text = null; }
    get innerHTML() { return this.serializeChildren(); }
    set textContent(v) { this._text = String(v); this.children = []; this._html = null; }
    serializeChildren() { if (this._html !== null) return this._html; if (this._text !== null) return this._text.replace(/[&<>]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;' }[c])); return this.children.map((c) => c.serialize()).join(''); }
    serialize() { return `<${this.tagName}${this.className ? ` class="${this.className}"` : ''}>${this.serializeChildren()}</${this.tagName}>`; }
  }
  const app = new El('div'); app.className = '';
  const documentElement = { style: { fontFamily: '', setProperty(k, v) { (this._props = this._props || {})[k] = v; } } };
  return { app, document: { documentElement, getElementById: (id) => (id === 'app' ? app : null), createElement: (t) => new El(t) } };
}

function context(extra) {
  const ctx = Object.assign({ console: { log() {}, warn() {}, error() {} }, Date: FrozenDate, Math, Number, String, JSON, Object, Array, Intl,
    URLSearchParams, encodeURIComponent, isFinite, parseFloat, parseInt, Promise, setTimeout() {}, setInterval() {} }, extra);
  ctx.window = ctx;
  vm.createContext(ctx);
  return ctx;
}

const normalise = (s) => String(s).split('/assets/weather/meteocons/').join('meteocons/');

/**
 * opts.templateSources: scripts defining ripleyTemplateElementsHTML (+ icon helpers).
 * opts.classicSources: scripts defining the classic renderer; classicMode 'core' (old weather.js: reads
 * window.location.search, fetches /api/weather/forecast) or 'addon' (classic.js: ScreentraWeatherClassicParams +
 * ScreentraWidget.getData).
 */
async function renderAll(opts) {
  const out = { template: {}, classic: {} };
  for (const [name, props] of Object.entries(templateCases())) {
    const ctx = context({ document: { getElementById: () => null, querySelector: () => null, documentElement: { dataset: {}, clientWidth: 960 } }, innerWidth: 960 });
    for (const s of opts.templateSources) vm.runInContext(s, ctx);
    const p = JSON.parse(JSON.stringify(props));
    if (p._weather_data === null) { p._weather_data = ctx.ripleySampleWeatherData(); }
    out.template[name] = normalise(ctx.ripleyTemplateElementsHTML(p));
  }
  for (const [name, params] of Object.entries(classicCases())) {
    const dom = fakeDocument();
    const search = '?' + new URLSearchParams(params).toString();
    const ctx = context({ document: dom.document, location: { search } });
    if (opts.classicMode === 'core') {
      ctx.fetch = async () => ({ ok: true, body: { getReader() { let sent = false; const bytes = new TextEncoder().encode(JSON.stringify(weatherBody)); return { read: async () => (sent ? { done: true } : (sent = true, { done: false, value: bytes })), cancel: async () => {}, releaseLock() {} }; } } });
      ctx.TextDecoder = TextDecoder; ctx.TextEncoder = TextEncoder; ctx.Uint8Array = Uint8Array;
    } else {
      ctx.ScreentraWidget = { getData: async () => ({ payload: JSON.parse(JSON.stringify(weatherBody)), stale: false, at: 'x' }) };
      ctx.ScreentraWeatherClassicParams = new URLSearchParams(search);
    }
    for (const s of opts.classicSources) vm.runInContext(s, ctx);
    if (opts.classicMode !== 'core') await ctx.ScreentraWeatherClassic.init();
    for (let i = 0; i < 20; i++) await new Promise((r) => setImmediate(r));
    out.classic[name] = normalise(dom.app.serializeChildren()) + ' | vars=' + JSON.stringify(dom.document.documentElement.style._props || {}) + ' font=' + dom.document.documentElement.style.fontFamily;
  }
  return out;
}

module.exports = { renderAll, templateCases, classicCases, weatherBody };
