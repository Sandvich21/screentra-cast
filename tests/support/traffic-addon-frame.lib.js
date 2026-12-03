// Shared harness for the traffic add-on frame parity test (Phase 4): renders a traffic widget the way the core
// player did (ripleyLoadTrafficData + closure rules + buildWidgetHTML's traffic card / the template engine) and
// the way the add-on frame does, in a vm context with a frozen clock and a tiny fake DOM.  Not a test file itself.
'use strict';
const vm = require('vm');

const FROZEN = Date.parse('2026-03-02T12:00:00Z');
class FrozenDate extends Date {
  constructor(...args) { if (args.length === 0) super(FROZEN); else super(...args); }
  static now() { return FROZEN; }
}
const DAY = 24 * 60 * 60 * 1000;
const TRACK_KEY = 'screentra-cast.traffic-closure-tracking.v1';

const events = [
  { id: 'x1', category: 'crash', road: 'I-81', direction: 'NB', description: 'Crash <b>blocking</b> right lane', latitude: 40.27, longitude: -76.88, distance_miles: 1.234 },
  { id: 'c1', category: 'closure', road: 'PA-581', direction: 'EB', description: 'Bridge closed & detour', latitude: 40.25, longitude: -76.9, distance_miles: 3 },
  { id: 'c2', category: 'closure', road: 'US-322', direction: '', description: 'Long-running closure', latitude: 40.3, longitude: -76.8 },
  { id: 'r1', category: 'roadwork', road: 'I-83', direction: 'SB', description: 'Lane restriction', latitude: 40.2, longitude: -76.85, distance_miles: 7.5 },
  { id: 'd1', category: 'delay', road: '', direction: '', description: '' },
];
const body = (list) => ({ source: 'penndot_rcrs', configured: true, delayed_or_incomplete: false, fetched_at: '2026-03-02T12:00:00+00:00',
  center: { lat: 40.2732, lon: -76.8867 }, radius_miles: 25, events: list });

const KEYS = ['traffic_summary', 'traffic_incidents', 'traffic_closures', 'traffic_delays', 'traffic_crashes_closures',
  'traffic_event_road', 'traffic_event_direction', 'traffic_event_description', 'traffic_event_category', 'traffic_event_distance', 'traffic_event_map'];
const vars = (index, extra) => KEYS.map((key, i) => ({ type: 'variable_text', x: 0, y: i * 20, width: 300, height: 20, z: i,
  props: Object.assign({ variable_source: 'traffic', variable_key: key, traffic_event_index: index, font_size: 14 }, extra || {}) }));
const repeated = (key) => [
  { type: 'variable_text', x: 0, y: 0, width: 200, height: 20, z: 1, repeat: { mode: 'vertical', count: 3, gap_x: 0, gap_y: 4, group: 'g' }, props: { variable_source: 'traffic', variable_key: key } },
  { type: 'variable_text', x: 210, y: 0, width: 200, height: 20, z: 2, repeat: { mode: 'vertical', count: 3, gap_x: 0, gap_y: 4, group: 'g' }, props: { variable_source: 'traffic', variable_key: 'traffic_event_description' } },
  { type: 'text', x: 0, y: 100, width: 200, height: 20, z: 3, props: { text: 'Traffic', font_size: 18 } },
];

/** name -> { props, widgetId, response: body | {status} , storage: initial tracking JSON | undefined } */
function cases() {
  const base = { lat: 40.2732, lon: -76.8867 };
  const c = (props, extra) => Object.assign({ widgetId: 'w-' + Object.keys(props).length, response: body(events) }, extra, { props: Object.assign({}, base, props) });
  return {
    card_summary: c({}),
    card_crashes_closures_max1: c({ traffic_variable: 'traffic_crashes_closures', max_events: 1, area_label: 'Harrisburg <Downtown>' }),
    card_max10_radius: c({ max_events: 50, radius_miles: 60 }),
    card_empty_hidden: c({}, { response: body([]) }),
    card_empty_shown: c({ hide_if_empty: false }, { response: body([]) }),
    card_unconfigured: c({ lat: 0, lon: 0, hide_if_empty: false }),
    card_provider_error: c({ hide_if_empty: false }, { response: { status: 502 } }),
    card_not_configured_ny: c({ hide_if_empty: false }, { response: Object.assign(body([]), { source: '511ny', configured: false, available: false }) }),
    card_manual_block: c({ manual_closure_blocking: true, blocked_closures: [{ key: 'id:c1' }] }, { widgetId: 'w-block' }),
    card_long_term_aging: c({ hide_long_term_closures: true, long_term_closure_days: 5 }, { widgetId: 'w-age',
      storage: JSON.stringify({ 'w-age': { 'id:c2': FROZEN - 10 * DAY, 'id:c1': FROZEN - DAY }, 'other': { 'id:zz': 1 } }) }),
    card_aging_first_seen: c({ hide_long_term_closures: true, long_term_closure_days: 5 }, { widgetId: 'w-new' }),
    tpl_event0: c({ template_width: 320, template_height: 240, template_elements: vars(0) }),
    tpl_event1_hide_empty: c({ template_width: 320, template_height: 240, template_elements: vars(4, { hide_if_empty: true }) }),
    tpl_repeat_crashes_closures: c({ max_events: 3, template_elements: repeated('traffic_crashes_closures') }),
    tpl_repeat_all: c({ template_elements: repeated('traffic_event_road') }),
    tpl_unconfigured_map_placeholder: c({ lat: 0, template_elements: vars(0) }),
    tpl_provider_error: c({ template_elements: vars(0) }, { response: { status: 503 } }),
  };
}

function baseContext(extra) {
  const ctx = Object.assign({ console: { log() {}, warn() {}, error() {} }, Date: FrozenDate, Math, Number, String, JSON, Object, Array, Intl,
    URLSearchParams, encodeURIComponent, isFinite, parseFloat, parseInt, Promise, Error, setTimeout() {}, setInterval() { return 1; }, clearInterval() {} }, extra);
  ctx.window = ctx;
  vm.createContext(ctx);
  return ctx;
}

const ticks = async () => { for (let i = 0; i < 30; i++) await new Promise((r) => setImmediate(r)); };
const clone = (v) => JSON.parse(JSON.stringify(v));
const query = (p) => '/api/traffic/events?lat=' + encodeURIComponent(p.lat) + '&lon=' + encodeURIComponent(p.lon) + '&radius_miles=' + encodeURIComponent(p.radius_miles);

/** The core player @ addon-revamp/phase3.  sources: { engine, runtime, load, card } (card = buildWidgetHTML's traffic branch body). */
async function renderCore(sources) {
  const out = {};
  for (const [name, k] of Object.entries(cases())) {
    const store = new Map(); if (k.storage) store.set(TRACK_KEY, k.storage);
    const requests = [];
    const ctx = baseContext({
      document: { getElementById: () => null, querySelector: () => null, documentElement: { dataset: {}, clientWidth: 960 } }, innerWidth: 960,
      localStorage: { getItem: (key) => (store.has(key) ? store.get(key) : null), setItem: (key, v) => store.set(key, String(v)) },
      playerFetch: async (url) => { requests.push(url); const r = k.response; return r.status ? { ok: false, status: r.status } : { ok: true, status: 200, json: async () => clone(r) }; },
      readPlayerJsonBounded: (r) => r.json(),
    });
    for (const s of [sources.engine, sources.runtime, sources.load]) vm.runInContext(s, ctx);
    vm.runInContext('function __coreTrafficCard(p) { var html = "";\n' + sources.card + '\nreturn html; }', ctx);
    const p = clone(k.props);
    await ctx.ripleyLoadTrafficData(p, k.widgetId);
    const html = Array.isArray(p.template_elements) && p.template_elements.length
      ? ctx.ripleyTemplateElementsHTML(Object.assign({ _widget_type: 'traffic' }, p))
      : ctx.__coreTrafficCard(p);
    out[name] = { html, requests, storage: store.has(TRACK_KEY) ? store.get(TRACK_KEY) : null };
  }
  return out;
}

function fakeEl() {
  return { _html: '', hidden: false, set innerHTML(v) { this._html = String(v); }, get innerHTML() { return this._html; }, querySelectorAll: () => [] };
}

/** The add-on frame.  sources: the frame's scripts after sdk.js, in index.html order. */
async function renderFrame(sources) {
  const out = {};
  for (const [name, k] of Object.entries(cases())) {
    const requests = []; const writes = [];
    let stored = k.storage;
    let initCb = null;
    const app = fakeEl(); const tpl = fakeEl(); tpl.hidden = true;
    const W = {
      onInit(cb) { initCb = cb; }, onProps() {}, onKill() {}, start() {}, log() {},
      getData: async (channel, params) => {
        if (channel !== 'events') throw new Error('unexpected channel ' + channel);
        requests.push(query(params));
        const r = k.response;
        if (r.status) { const e = new Error('provider_unavailable'); e.code = 'provider_unavailable'; throw e; }
        return { payload: clone(r), stale: false, at: 'x' };
      },
      storageGet: async (key) => (key === TRACK_KEY ? stored : undefined),
      storageSet: (key, value) => { writes.push(key); stored = value; },
    };
    const ctx = baseContext({
      ScreentraWidget: W,
      document: { getElementById: (id) => (id === 'app' ? app : id === 'tpl' ? tpl : null), querySelector: () => null, documentElement: { dataset: {}, clientWidth: 960 } }, innerWidth: 960,
    });
    for (const s of sources) vm.runInContext(s, ctx);
    initCb({ props: Object.assign(clone(k.props), { _traffic_widget_id: k.widgetId }) });
    await ticks();
    if (writes.some((key) => key !== TRACK_KEY)) throw new Error('frame wrote an unexpected storage key');
    out[name] = { html: tpl.hidden ? app.innerHTML : tpl.innerHTML, requests, storage: stored === undefined ? null : stored };
  }
  return out;
}

module.exports = { cases, renderCore, renderFrame, TRACK_KEY };
