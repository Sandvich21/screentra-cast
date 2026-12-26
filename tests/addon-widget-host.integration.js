// Phase 2a: the add-on widget host shell (static/js/addon-widget-host.js) and the reference SDK.
// Plain node + assert, no DOM: a tiny fake DOM/window and a fake clock drive the real module.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const Host = require(path.join(root, 'static/js/addon-widget-host.js'));
const L = Host.LIMITS;

// ---- fakes ------------------------------------------------------------------
function makeClock() {
  const c = { t: 1000, timers: [], next: 1 };
  c.now = () => c.t;
  function add(fn, ms, every) { const id = c.next++; c.timers.push({ id, at: c.t + ms, fn, every }); return id; }
  c.setTimeout = (fn, ms) => add(fn, ms, 0);
  c.setInterval = (fn, ms) => add(fn, ms, ms);
  c.clear = (id) => { c.timers = c.timers.filter((x) => x.id !== id); };
  c.clearTimeout = c.clear; c.clearInterval = c.clear;
  c.advance = (ms) => {
    const end = c.t + ms;
    for (;;) {
      const due = c.timers.filter((x) => x.at <= end).sort((a, b) => a.at - b.at)[0];
      if (!due) break;
      c.t = due.at;
      if (due.every) due.at += due.every; else c.clear(due.id);
      due.fn();
    }
    c.t = end;
  };
  return c;
}

function makeDom() {
  const store = Object.create(null);
  const win = {
    listeners: [],
    localStorage: {
      get length() { return Object.keys(store).length; },
      key(i) { return Object.keys(store)[i] || null; },
      getItem(k) { return Object.prototype.hasOwnProperty.call(store, k) ? store[k] : null; },
      setItem(k, v) { store[k] = String(v); },
      removeItem(k) { delete store[k]; }
    },
    addEventListener(t, f) { if (t === 'message') this.listeners.push(f); },
    removeEventListener(t, f) { this.listeners = this.listeners.filter((x) => x !== f); },
    deliver(event) { this.listeners.slice().forEach((f) => f(event)); }
  };
  const frames = [];
  const doc = {
    createElement(tag) {
      const el = {
        tag, attrs: {}, children: [], listeners: {}, removed: false, textContent: '',
        setAttribute(k, v) { this.attrs[k] = String(v); },
        getAttribute(k) { return this.attrs[k]; },
        addEventListener(t, f) { (this.listeners[t] = this.listeners[t] || []).push(f); },
        appendChild(c) { this.children.push(c); },
        remove() { this.removed = true; },
        fire(t) { (this.listeners[t] || []).forEach((f) => f({})); }
      };
      if (tag === 'iframe') { el.posted = []; el.contentWindow = { postMessage(m, target) { el.posted.push({ m, target }); } }; frames.push(el); }
      return el;
    }
  };
  return { win, doc, frames, container: doc.createElement('div') };
}

const ID = 'acme.widget';
const DIGEST = 'a'.repeat(64);
function descriptor(extra) {
  return Object.assign({
    host_api: '1', id: ID, name: 'Widget', digest: DIGEST,
    components: [{ id: 'main', frame_url: `/addon-assets/${ID}/${DIGEST}/web/index.html` }],
    channels: [
      { name: 'weather', granted: true, params: ['city'], min_interval_s: 1 },
      { name: 'locked', granted: false, params: [] }
    ]
  }, extra || {});
}

function mount(opts) {
  opts = opts || {};
  const clock = makeClock(); const dom = makeDom();
  const events = []; const fetched = [];
  const fetchJson = opts.fetchJson || ((url) => { fetched.push(url); return Promise.resolve({ status: 200, json: { payload: { n: fetched.length }, stale: false, at: 'x' } }); });
  const m = Host.mountWidget(dom.container, opts.descriptor || descriptor(), 'main', opts.options || {}, {
    document: dom.doc, window: dom.win, now: clock.now, timers: clock, fetchJson, onEvent: (n, d) => events.push([n, d]), mediaTicket: opts.mediaTicket
  });
  const frame = dom.frames[dom.frames.length - 1];
  const send = (data, ev) => dom.win.deliver(Object.assign({ source: frame.contentWindow, origin: 'null', data }, ev));
  // advance time while behaving: a heartbeat every second so the watchdog stays quiet
  const run = (ms) => { for (let left = ms; left > 0; left -= 1000) { clock.advance(Math.min(1000, left)); dom.win.deliver({ source: frame.contentWindow, origin: 'null', data: { v: 1, type: 'heartbeat' } }); } };
  return { clock, dom, m, events, fetched, frame, send, run, lastFrame: () => dom.frames[dom.frames.length - 1] };
}
const tick = () => new Promise((r) => setImmediate(r));
const msg = (type, payload, id) => { const o = { v: 1, type }; if (id !== undefined) o.id = id; if (payload !== undefined) o.payload = payload; return o; };
const types = (frame) => frame.posted.map((p) => p.m.type);

(async () => {
  // ---- sandbox attributes -----------------------------------------------------
  {
    const t = mount();
    assert.strictEqual(Host.SANDBOX, 'allow-scripts');
    assert.strictEqual(t.frame.attrs.sandbox, 'allow-scripts', 'exactly allow-scripts');
    for (const bad of ['allow-same-origin', 'allow-top-navigation', 'allow-popups', 'allow-forms', 'allow-modals', 'allow-downloads', 'allow-pointer-lock', 'allow-presentation', 'allow-orientation-lock', 'allow-storage-access']) {
      assert(!t.frame.attrs.sandbox.includes(bad), bad);
    }
    assert.strictEqual(t.frame.attrs.allow, '', 'no feature policy delegation to the widget');
    assert.strictEqual(t.frame.attrs.referrerpolicy, 'no-referrer');
    assert.strictEqual(t.frame.attrs.src, `/addon-assets/${ID}/${DIGEST}/web/index.html`);
    assert(!('srcdoc' in t.frame.attrs), 'never srcdoc (it would inherit the host origin policy)');
  }

  // ---- descriptor / frame URL validation -------------------------------------
  {
    const bad = [
      'https://evil.example/x', '//evil.example/x', `/addon-assets/${ID}/${DIGEST}/../../api/x`, `/addon-assets/${ID}/${'b'.repeat(64)}/web/index.html`,
      `/addon-assets/other.addon/${DIGEST}/web/index.html`, 'javascript:alert(1)', `/addon-assets/${ID}/${DIGEST}//web/index.html`,
      `/addon-assets/${ID}/${DIGEST}/web/index.html?x=1`, `/addon-assets/${ID}/${DIGEST}/web/a b.html`, `/api/addons/${ID}/widget`
    ];
    for (const url of bad) {
      assert.throws(() => mount({ descriptor: descriptor({ components: [{ id: 'main', frame_url: url }] }) }), /invalid widget component/, url);
    }
    assert.throws(() => mount({ descriptor: descriptor({ host_api: '2' }) }), /unsupported host API/);
    assert.throws(() => Host.mountWidget(makeDom().container, null, 'main', {}, { document: makeDom().doc, window: makeDom().win }));
    assert.throws(() => Host.mountWidget(makeDom().container, descriptor(), 'nope', {}, { document: makeDom().doc, window: makeDom().win }), /invalid widget component/);
  }

  // ---- source / origin checks --------------------------------------------------
  {
    const t = mount();
    const other = { postMessage() {} };
    t.send(msg('ready'), { source: other });                  // another window (e.g. a sibling frame): ignored entirely
    t.send(msg('ready'), { source: null });
    assert.deepStrictEqual(types(t.frame), [], 'foreign sources are ignored, not answered');
    t.send(msg('ready'), { origin: 'https://evil.example' }); // right window, impossible origin for a sandboxed frame: kill
    assert(t.m.destroyed());
    assert(t.events.some((e) => e[0] === 'unloaded'));
    assert(t.dom.container.children.some((c) => c.attrs.class === 'addon-widget-fallback'));
    assert(t.frame.removed && t.frame.attrs.src === 'about:blank');
    assert.strictEqual(t.dom.win.listeners.length, 0, 'listener removed on destroy');
  }

  // ---- ready / init handshake ---------------------------------------------------
  {
    const t = mount({ options: { props: { a: 1 }, config: { b: 2 }, theme: 'light' } });
    t.send(msg('heartbeat'));                  // before ready: a strike, ignored
    assert.deepStrictEqual(types(t.frame), []);
    t.send(msg('ready'));
    assert.deepStrictEqual(types(t.frame), ['init']);
    const init = t.frame.posted[0];
    assert.strictEqual(init.target, '*');
    assert.deepStrictEqual(init.m.payload, { host_api: '1', component: 'main', props: { a: 1 }, config: { b: 2 }, size: { w: 0, h: 0 }, theme: 'light', locale: 'en' });
    assert(!JSON.stringify(init).includes('token') && !JSON.stringify(init).includes('secret'));
    t.send(msg('ready'));                      // duplicate ready is not another init
    assert.strictEqual(types(t.frame).filter((x) => x === 'init').length, 1);
    t.m.update({ x: 1 }); t.m.visibility(false);
    assert.deepStrictEqual(types(t.frame).slice(-2), ['props.update', 'visibility']);
  }

  // ---- data requests ------------------------------------------------------------
  {
    const t = mount();
    t.send(msg('ready'));
    t.send(msg('data.get', { channel: 'weather', params: { city: 'Oslo' } }, 'r1'));
    await tick();
    assert.deepStrictEqual(t.fetched, ['/api/addons/acme.widget/data/weather?city=Oslo']);
    const res = t.frame.posted.find((p) => p.m.type === 'data.result').m;
    assert.strictEqual(res.id, 'r1'); assert.strictEqual(res.payload.channel, 'weather'); assert.deepStrictEqual(res.payload.payload, { n: 1 });
    // undeclared channel / not granted / bad params / extra fields are refused locally, never fetched
    const before = t.fetched.length;
    const cases = [
      [{ channel: 'nope' }, 'unknown_channel'], [{ channel: '__proto__' }, 'unknown_channel'], [{ channel: 'constructor' }, 'unknown_channel'],
      [{ channel: 'locked' }, 'not_granted'], [{ channel: 'weather', params: { evil: 'x' } }, 'bad_params'],
      [{ channel: 'weather', params: { city: { a: 1 } } }, 'bad_params'], [{ channel: 'weather', params: { city: '' } }, 'bad_params'],
      [{ channel: 'weather', params: { city: 'x'.repeat(300) } }, 'bad_params'], [{ channel: 'weather', params: ['x'] }, 'bad_params'],
      [{ channel: 'weather', extra: 1 }, 'bad_request'], [{ channel: 5 }, 'bad_request'], [{}, 'bad_request'],
      [{ channel: 'weather', params: { 'Bad-Key': 'x' } }, 'bad_params']
    ];
    for (const [i, [payload, code]] of cases.entries()) {
      t.run(1000); // keep the flood limiter out of this test
      t.send(msg('data.get', payload, 'c' + i));
      const e = t.frame.posted.filter((p) => p.m.id === 'c' + i)[0];
      assert(e && e.m.type === 'data.error' && e.m.payload.code === code, `${JSON.stringify(payload)} -> ${e && JSON.stringify(e.m)}`);
    }
    assert.strictEqual(t.fetched.length, before, 'nothing invalid reached the network gateway');
    assert(!t.m.destroyed());
  }

  // ---- gateway errors: server codes are sanitised; 410/503 unload ----------------------
  {
    const t = mount({ fetchJson: () => Promise.resolve({ status: 429, json: { error: 'rate_limited' } }) });
    t.send(msg('ready'));
    t.send(msg('data.get', { channel: 'weather', params: { city: 'a' } }, 'x1'));
    await tick();
    assert.deepStrictEqual(t.frame.posted.find((p) => p.m.id === 'x1').m.payload, { channel: 'weather', code: 'rate_limited' });
    const t2 = mount({ fetchJson: () => Promise.resolve({ status: 410, json: { error: 'revoked' } }) });
    t2.send(msg('ready'));
    t2.send(msg('data.get', { channel: 'weather', params: { city: 'a' } }, 'x2'));
    await tick();
    assert(t2.m.destroyed(), 'a revoked add-on is unloaded');
    const t3 = mount({ fetchJson: () => Promise.resolve({ status: 502, json: { error: '<script>alert(1)</script>' } }) });
    t3.send(msg('ready'));
    t3.send(msg('data.get', { channel: 'weather', params: { city: 'a' } }, 'x3'));
    await tick();
    assert.strictEqual(t3.frame.posted.find((p) => p.m.id === 'x3').m.payload.code, 'scriptalertscript', 'only [a-z_] survives');
    const t4 = mount({ fetchJson: () => Promise.reject(new Error('offline')) });
    t4.send(msg('ready'));
    t4.send(msg('data.get', { channel: 'weather' }, 'x4'));
    await tick();
    assert.strictEqual(t4.frame.posted.find((p) => p.m.id === 'x4').m.type, 'data.error');
  }

  // ---- oversized host->widget payloads are not delivered ------------------------------
  {
    const big = { text: 'a'.repeat(L.maxPayloadBytes + 10) };
    const t = mount({ fetchJson: () => Promise.resolve({ status: 200, json: { payload: big } }) });
    t.send(msg('ready'));
    t.send(msg('data.get', { channel: 'weather' }, 'big'));
    await tick();
    assert.strictEqual(t.frame.posted.find((p) => p.m.id === 'big').m.payload.code, 'too_large');
  }

  // ---- in-flight and subscription caps --------------------------------------------------
  {
    const pending = [];
    const t = mount({ fetchJson: () => new Promise((r) => pending.push(r)) });
    t.send(msg('ready'));
    for (let i = 0; i < L.maxInflight + 2; i++) t.send(msg('data.get', { channel: 'weather' }, 'p' + i));
    assert.strictEqual(pending.length, L.maxInflight);
    assert.strictEqual(t.frame.posted.filter((p) => p.m.type === 'data.error' && p.m.payload.code === 'busy').length, 2);
    const s = mount();
    s.send(msg('ready'));
    s.send(msg('data.subscribe', { channel: 'weather', every_s: 1 }, 's0'));
    assert(s.frame.posted.some((p) => p.m.type === 'data.error' && p.m.payload.code === 'bad_interval'), 'faster than the minimum');
    s.send(msg('data.subscribe', { channel: 'weather', every_s: L.maxEveryS + 1 }, 's0b'));
    s.send(msg('data.subscribe', { channel: 'weather', every_s: 'fast' }, 's0c'));
    for (let i = 1; i <= L.maxSubscriptions + 1; i++) { s.clock.advance(100); s.send(msg('data.subscribe', { channel: 'weather', every_s: 10 }, 'sub' + i)); await tick(); }
    assert(s.frame.posted.some((p) => p.m.type === 'data.error' && p.m.payload.code === 'too_many_subscriptions'));
    s.send(msg('data.subscribe', { channel: 'weather', every_s: 10 }, 'sub1'));
    assert(s.frame.posted.some((p) => p.m.type === 'data.error' && p.m.payload.code === 'duplicate_id'));
    const fetchedAfterSubscribe = s.fetched.length;
    s.run(10000);
    await tick();
    assert(s.fetched.length > fetchedAfterSubscribe, 'subscriptions poll on their interval');
    s.send(msg('data.unsubscribe', {}, 'sub1'));
    s.send(msg('data.unsubscribe', {}, '__proto__'));   // must not corrupt the subscription table
    s.send(msg('data.unsubscribe', {}, 'constructor'));
    assert.strictEqual(s.m.bridge.state.subCount, L.maxSubscriptions - 1);
    s.send(msg('data.subscribe', { channel: 'weather', every_s: 10 }, '__proto__'));
    assert.strictEqual(Object.getPrototypeOf(s.m.bridge.state.subs), null, 'subscription table prototype untouched');
  }

  // ---- flooding, oversized and malformed messages ------------------------------------------
  {
    const t = mount();
    t.send(msg('ready'));
    let accepted = 0;
    for (let i = 0; i < 1000; i++) if (t.m.bridge && t.m.bridge.handle(msg('heartbeat'))) accepted++;
    assert(accepted <= L.messagesPerSecond * 2 + 1, 'burst cap: ' + accepted);
    assert(t.m.destroyed(), 'a flooding widget is unloaded');
    assert(t.events.some((e) => e[0] === 'unloaded' && /misbehaving/.test(e[1].reason)));
  }
  {
    const t = mount();
    t.send(msg('ready'));
    // Sustained legitimate rate stays below the limit.
    for (let i = 0; i < 100; i++) { t.clock.advance(100); t.send(msg('heartbeat')); }
    assert(!t.m.destroyed(), '10 msg/s is fine');
  }
  {
    const t = mount();
    t.send(msg('ready'));
    const hostile = [
      'string', 5, null, undefined, [], [msg('ready')], () => 1, Symbol && 1n,
      msg('log', { msg: 'x'.repeat(L.maxMessageBytes) }),
      Object.assign(msg('heartbeat'), { extra: 1 }), { v: 2, type: 'heartbeat' }, { type: 'heartbeat' }, msg('does.not.exist'),
      msg('__proto__'), msg('constructor'), msg('toString'), msg('kill'), msg('init'), msg('data.result', {}), msg('props.update', {}),
      msg('heartbeat', 'str'), msg('heartbeat', []), msg('heartbeat', null), Object.assign(msg('heartbeat'), { id: 7 }),
      Object.assign(msg('heartbeat'), { id: 'a b' }), Object.assign(msg('heartbeat'), { id: 'x'.repeat(65) }),
      JSON.parse('{"v":1,"type":"heartbeat","__proto__":{"x":1}}')
    ];
    let cyc = msg('log', { msg: 'x' }); cyc.payload.self = cyc.payload; hostile.push(cyc);
    for (const h of hostile) {
      t.run(1000);
      if (t.m.destroyed()) break;
      try { assert.strictEqual(t.m.bridge.handle(h), false, JSON.stringify(String(h)).slice(0, 40)); } catch (e) { if (e instanceof assert.AssertionError) throw e; throw new Error('bridge threw on hostile input: ' + e.message); }
    }
    assert.strictEqual(types(t.frame).filter((x) => x === 'data.result').length, 0);
  }
  {
    // Enough garbage in a short window unloads the widget.
    const t = mount();
    t.send(msg('ready'));
    for (let i = 0; i < 12 && !t.m.destroyed(); i++) { t.clock.advance(100); t.send({ v: 1, type: 'bogus' }); }
    assert(t.m.destroyed());
  }
  {
    const t = mount();
    t.send(msg('ready'));
    t.send(msg('log', { level: 'warn', msg: 'a\u0000b\nc' }));
    const log = t.events.find((e) => e[0] === 'log')[1];
    assert.deepStrictEqual(log, { level: 'warn', msg: 'a b c' });
    for (let i = 0; i < 30; i++) t.send(msg('log', { msg: 'spam' }));
    assert(t.events.filter((e) => e[0] === 'log').length <= 1 + L.logPerSecond, 'log rate limited');
    t.send(msg('resize', { height: 1e9 }));
    assert.strictEqual(t.events.find((e) => e[0] === 'resize')[1].height, L.maxHeight);
  }

  // ---- navigation attempt ---------------------------------------------------------------------
  {
    const t = mount();
    t.frame.fire('load');            // the document itself
    t.send(msg('ready'));
    assert(!t.m.destroyed());
    t.frame.fire('load');            // widget navigated its own frame
    assert(t.m.destroyed());
    assert(t.events.some((e) => e[1].reason === 'navigation attempt'));
  }

  // ---- watchdog: no ready -> reload x3 -> degraded; heartbeat loss -> reload ------------------------
  {
    const t = mount();
    t.clock.advance(L.readyTimeoutMs + 1);
    assert.strictEqual(t.dom.frames.length, 2, 'reloaded once');
    t.clock.advance(L.readyTimeoutMs + 1); t.clock.advance(L.readyTimeoutMs + 1);
    assert.strictEqual(t.dom.frames.length, 4);
    t.clock.advance(L.readyTimeoutMs + 1);
    assert(t.m.degraded() && t.m.destroyed(), 'after maxReloads the widget is replaced by the fallback');
    assert(t.dom.container.children.some((c) => c.attrs.class === 'addon-widget-fallback'));
    assert(t.dom.frames.slice(0, -0 || undefined).every((f) => f.removed), 'every frame is removed');
  }
  {
    const t = mount();
    t.send(msg('ready'));
    t.clock.advance(3000); t.send(msg('heartbeat'));
    t.clock.advance(3000);
    assert.strictEqual(t.dom.frames.length, 1, 'heartbeats keep it alive');
    t.clock.advance(L.heartbeatMs + 2000);
    assert.strictEqual(t.dom.frames.length, 2, 'silence reloads it');
    // A message from the OLD frame after reload is ignored (listener is bound to the new frame's window).
    const old = t.frame;
    t.dom.win.deliver({ source: old.contentWindow, origin: 'null', data: msg('ready') });
    assert.deepStrictEqual(types(t.lastFrame()), []);
  }

  // ---- diagnostics: `init` and the first heartbeat are surfaced; a silent widget is reloaded, then degraded ------
  {
    const t = mount();
    t.send(msg('ready'));
    assert.deepStrictEqual(t.events.map((e) => e[0]), ['ready', 'init'], 'init is host -> widget; the host reports that it sent it');
    assert.strictEqual(types(t.frame)[0], 'init', 'and the widget really received it');
    t.send(msg('heartbeat')); t.send(msg('heartbeat')); t.send(msg('heartbeat'));
    assert.deepStrictEqual(t.events.map((e) => e[0]), ['ready', 'init', 'heartbeat'], 'only the first heartbeat of a load is reported (no flooding)');
  }
  {
    // Never heartbeats: reloaded three times (reason 'no heartbeat'), then replaced by the fallback.
    const t = mount();
    for (let i = 0; i < 4; i++) { t.send(msg('ready')); t.clock.advance(L.heartbeatMs + 2000); t.send = (d) => t.dom.win.deliver({ source: t.lastFrame().contentWindow, origin: 'null', data: d }); }
    const names = t.events.map((e) => e[0]);
    assert.strictEqual(names.filter((n) => n === 'reload').length, 3);
    assert(!names.includes('heartbeat'), 'no heartbeat was ever received');
    const last = t.events.filter((e) => e[0] === 'degraded' || e[0] === 'reload');
    assert(last.every((e) => e[1].reason === 'no heartbeat'), JSON.stringify(last));
    assert(names.includes('degraded') && t.m.destroyed());
  }

  // ---- kill switch: status poll --------------------------------------------------------------------
  for (const [status, json, destroyed] of [[404, null, true], [410, null, true], [503, null, true], [200, { digest: 'c'.repeat(64) }, true], [200, { digest: DIGEST }, false]]) {
    const urls = [];
    const t = mount({ fetchJson: (u) => { urls.push(u); return Promise.resolve({ status, json }); } });
    t.clock.advance(L.statusPollMs + 1);
    await tick();
    assert.strictEqual(t.m.destroyed(), destroyed, `${status} ${JSON.stringify(json)}`);
    assert.strictEqual(urls[0], '/api/addons/acme.widget/widget');
  }
  {
    // Offline status checks keep the widget running.
    const t = mount({ fetchJson: () => Promise.reject(new Error('offline')) });
    t.clock.advance(L.statusPollMs + 1); await tick();
    assert(!t.m.destroyed());
    t.m.destroy('admin');
    assert(t.m.destroyed() && t.frame.removed);
    t.m.destroy('again');            // idempotent
  }

  // ---- Phase 3: public mode (players without a session, first-party add-ons) ------------------------
  {
    const t = mount({ options: { public: true } });
    t.send(msg('ready', { sdk: '1' }));
    t.send(msg('data.get', { channel: 'weather', params: { city: 'x y' } }, 'r1'));
    await tick();
    assert.strictEqual(t.fetched[0], '/api/addons/acme.widget/public/weather?city=x%20y');
    t.clock.advance(L.statusPollMs + 1); await tick();
    assert.strictEqual(t.fetched[t.fetched.length - 1], '/api/addons/acme.widget/public', 'status poll reads the public descriptor');
  }
  {
    const dom = makeDom(); const clock = makeClock(); const urls = [];
    const fetchJson = (u) => { urls.push(u); return Promise.resolve(u === '/api/addons/acme.widget/public' ? { status: 200, json: descriptor() } : { status: 200, json: { payload: {} } }); };
    const m = await Host.mountPublicWidget(dom.container, ID, 'main', { props: { a: 1 } }, { document: dom.doc, window: dom.win, now: clock.now, timers: clock, fetchJson });
    assert.strictEqual(urls[0], '/api/addons/acme.widget/public');
    assert(dom.frames.length === 1 && !m.destroyed());
    await assert.rejects(Host.mountPublicWidget(makeDom().container, ID, 'main', {}, { fetchJson: () => Promise.resolve({ status: 404, json: null }) }), /unavailable \(404\)/);
    await assert.rejects(Host.mountPublicWidget(makeDom().container, ID, 'main', {}, { fetchJson: () => Promise.resolve({ status: 200, json: descriptor({ id: 'evil.other' }) }) }), /unavailable/);
    await assert.rejects(Host.mountPublicWidget(makeDom().container, ID, 'main', {}, {}), /no transport/);
  }

  // ---- Phase 4: per-display storage for public (first-party) widgets -------------------------------------
  {
    const store = new Map();
    const ls = { getItem: (k) => (store.has(k) ? store.get(k) : null), setItem: (k, v) => store.set(k, String(v)) };
    const T = 'screentra.traffic';
    const KEY = 'screentra-cast.traffic-closure-tracking.v1';
    store.set(KEY, '{"w":{"id:c1":1}}');                          // what the built-in player left behind
    const t = mount({ descriptor: descriptor({ id: T, components: [{ id: 'main', frame_url: `/addon-assets/${T}/${DIGEST}/web/index.html` }] }), options: { public: true } });
    t.dom.win.localStorage = ls;
    t.send(msg('ready'));
    t.send(msg('storage.get', { key: KEY }, 's1'));
    const res = t.frame.posted.map((p) => p.m).find((m) => m.type === 'storage.result' && m.id === 's1');
    assert(res, 'storage.get is answered');
    assert.deepStrictEqual(res.payload, { key: KEY, value: '{"w":{"id:c1":1}}' }, 'the legacy key is read in place (no migration copy)');
    t.send(msg('storage.set', { key: KEY, value: '{"w":{}}' }));
    assert.strictEqual(store.get(KEY), '{"w":{}}', 'and written in place');
    t.send(msg('storage.set', { key: 'other', value: 'x' }));
    assert.strictEqual(store.get(`screentra-addon:${T}:other`), 'x', 'other keys are namespaced per add-on');
    for (let i = 0; i < L.maxStorageKeys + 4; i++) t.send(msg('storage.set', { key: 'k' + i, value: 'v' }));
    const own = [...store.keys()].filter((k) => k.startsWith(`screentra-addon:${T}:`) || k === KEY);
    assert.strictEqual(own.length, L.maxStorageKeys, 'at most maxStorageKeys keys per add-on and display');
    assert(!t.m.destroyed(), 'well-formed storage use is not a strike');
    // Bad keys / values are strikes; a non-public (session) mount gets no storage at all.
    t.send(msg('storage.set', { key: '../x', value: 'v' }));
    t.send(msg('storage.set', { key: 'ok', value: 5 }));
    assert(![...store.keys()].some((k) => k.includes('../x')));
    const priv = mount();
    priv.dom.win.localStorage = ls;
    priv.send(msg('ready'));
    priv.send(msg('storage.get', { key: 'other' }, 's2'));
    const pres = priv.frame.posted.map((p) => p.m).find((m) => m.type === 'storage.result' && m.id === 's2');
    assert(!pres || pres.payload.value === null, 'no display storage without a public first-party mount');
    // A different add-on cannot read the traffic keys.
    const w = mount({ options: { public: true } });
    w.dom.win.localStorage = ls;
    w.send(msg('ready'));
    w.send(msg('storage.get', { key: KEY }, 's3'));
    const wres = w.frame.posted.map((p) => p.m).find((m) => m.type === 'storage.result' && m.id === 's3');
    assert.strictEqual(wres.payload.value, null, 'the legacy alias belongs to screentra.traffic only');
  }

  // ---- Phase 5: camera media URLs (only screentra.camera, only through the host's ticket function) -----------
  {
    const C = 'screentra.camera';
    const asked = [];
    const mediaTicket = (addon, stream) => { asked.push([addon, stream]); return Promise.resolve(stream === 'front' ? { url: `/api/addons/${C}/media/front?ticket=T`, snapshot_url: `/api/addons/${C}/media/front?ticket=T&snapshot=1`, expires_in: 300, secret: 'never-forwarded' } : { code: 'forbidden' }); };
    const t = mount({ descriptor: descriptor({ id: C, components: [{ id: 'main', frame_url: `/addon-assets/${C}/${DIGEST}/web/index.html` }] }), options: { public: true }, mediaTicket });
    t.send(msg('ready'));
    t.send(msg('media.url', { stream: 'front' }, 'm1'));
    await tick(); await tick();
    const ok = t.frame.posted.map((p) => p.m).find((m) => m.id === 'm1');
    assert.strictEqual(ok.type, 'media.result');
    assert.deepStrictEqual(ok.payload, { url: `/api/addons/${C}/media/front?ticket=T`, snapshot_url: `/api/addons/${C}/media/front?ticket=T&snapshot=1`, expires_in: 300 }, 'only the URL fields are forwarded');
    t.send(msg('media.url', { stream: 'back' }, 'm2'));
    t.send(msg('media.url', { stream: '../x' }, 'm3'));
    t.send(msg('media.url', { stream: 5 }, 'm4'));
    await tick(); await tick();
    const posted = t.frame.posted.map((p) => p.m);
    for (const id of ['m2', 'm3', 'm4']) assert.strictEqual(posted.find((m) => m.id === id).type, 'media.error', id);
    assert.deepStrictEqual(asked, [[C, 'front'], [C, 'back']], 'bad stream names never reach the ticket function');
    // Any other add-on gets no media, even in a player that has the ticket function.
    const other = mount({ options: { public: true }, mediaTicket });
    other.send(msg('ready'));
    other.send(msg('media.url', { stream: 'front' }, 'o1'));
    await tick();
    assert.strictEqual(other.frame.posted.map((p) => p.m).find((m) => m.id === 'o1').type, 'media.error');
    assert.strictEqual(asked.length, 2);
  }

  // ---- player_cache: cacheable reuses localStorage; live-only never falls back silently -------------
  {
    assert.strictEqual(Host._resolvePlayerCache({ player_cache: 'cacheable', channels: [{ name: 'weather' }] }, 'weather'), 'cacheable');
    assert.strictEqual(Host._resolvePlayerCache({ player_cache: 'cacheable', channels: [{ name: 'weather', player_cache: 'live-only' }] }, 'weather'), 'live-only');
    assert.strictEqual(Host._resolvePlayerCache({ channels: [{ name: 'weather' }] }, 'weather'), '', 'older descriptors omit the field');

    const cacheableDesc = descriptor({
      player_cache: 'cacheable',
      channels: [{ name: 'weather', granted: true, params: ['city'], min_interval_s: 1, player_cache: 'cacheable' }]
    });
    let calls = 0;
    const cacheable = mount({
      descriptor: cacheableDesc,
      fetchJson: () => {
        calls++;
        if (calls === 1) return Promise.resolve({ status: 200, json: { payload: { temp: 12 }, stale: false, at: 't1' } });
        return Promise.reject(new Error('offline'));
      }
    });
    cacheable.send(msg('ready'));
    cacheable.send(msg('data.get', { channel: 'weather', params: { city: 'Oslo' } }, 'c1'));
    await tick();
    const first = cacheable.frame.posted.find((p) => p.m.id === 'c1').m;
    assert.strictEqual(first.type, 'data.result');
    assert.deepStrictEqual(first.payload.payload, { temp: 12 });
    cacheable.send(msg('data.get', { channel: 'weather', params: { city: 'Oslo' } }, 'c2'));
    await tick();
    const fallback = cacheable.frame.posted.find((p) => p.m.id === 'c2').m;
    assert.strictEqual(fallback.type, 'data.result', 'cacheable serves the last good answer while offline');
    assert.deepStrictEqual(fallback.payload.payload, { temp: 12 });
    assert.strictEqual(fallback.payload.stale, false, 'cacheable fallback has no stale warning');
    assert(!cacheable.dom.container.children.some((c) => c.attrs.class === 'addon-widget-stale'), 'cacheable shows no stale marker');

    const errFallback = mount({
      descriptor: cacheableDesc,
      fetchJson: (() => {
        let n = 0;
        return () => {
          n++;
          if (n === 1) return Promise.resolve({ status: 200, json: { payload: { temp: 9 }, stale: false, at: 't2' } });
          return Promise.resolve({ status: 502, json: { error: 'bad_gateway' } });
        };
      })()
    });
    errFallback.send(msg('ready'));
    errFallback.send(msg('data.get', { channel: 'weather', params: { city: 'Oslo' } }, 'e1'));
    await tick();
    errFallback.send(msg('data.get', { channel: 'weather', params: { city: 'Oslo' } }, 'e2'));
    await tick();
    const errCached = errFallback.frame.posted.find((p) => p.m.id === 'e2').m;
    assert.strictEqual(errCached.type, 'data.result');
    assert.deepStrictEqual(errCached.payload.payload, { temp: 9 });
    assert.strictEqual(errCached.payload.stale, false);

    const unchanged = mount({
      descriptor: cacheableDesc,
      fetchJson: (() => {
        let n = 0;
        return () => {
          n++;
          if (n === 1) return Promise.resolve({ status: 200, json: { payload: { temp: 4 }, stale: false, at: 't3' } });
          return Promise.resolve({ status: 304, json: null });
        };
      })()
    });
    unchanged.send(msg('ready'));
    unchanged.send(msg('data.get', { channel: 'weather', params: { city: 'Oslo' } }, 'u1'));
    await tick();
    unchanged.send(msg('data.get', { channel: 'weather', params: { city: 'Oslo' } }, 'u2'));
    await tick();
    const reused = unchanged.frame.posted.find((p) => p.m.id === 'u2').m;
    assert.strictEqual(reused.type, 'data.result', 'cacheable reuses localStorage on 304');
    assert.deepStrictEqual(reused.payload.payload, { temp: 4 });

    const liveDesc = descriptor({
      id: 'screentra.camera',
      player_cache: 'live-only',
      channels: [{ name: 'weather', granted: true, params: ['city'], min_interval_s: 1, player_cache: 'live-only' }],
      components: [{ id: 'main', frame_url: `/addon-assets/screentra.camera/${DIGEST}/web/index.html` }]
    });
    const live = mount({
      descriptor: liveDesc,
      fetchJson: (() => {
        let n = 0;
        return () => {
          n++;
          if (n === 1) return Promise.resolve({ status: 200, json: { payload: { frame: 1 }, stale: false, at: 'live' } });
          return Promise.reject(new Error('offline'));
        };
      })()
    });
    live.send(msg('ready'));
    live.send(msg('data.get', { channel: 'weather', params: { city: 'Oslo' } }, 'l1'));
    await tick();
    assert.strictEqual(live.frame.posted.find((p) => p.m.id === 'l1').m.type, 'data.result');
    live.send(msg('data.get', { channel: 'weather', params: { city: 'Oslo' } }, 'l2'));
    await tick();
    const liveMiss = live.frame.posted.find((p) => p.m.id === 'l2').m;
    assert.strictEqual(liveMiss.type, 'data.error', 'live-only never silently serves a cached answer');
    assert(live.dom.container.children.some((c) => c.attrs.class === 'addon-widget-stale' && /Live data unavailable/.test(c.textContent)), 'live-only shows a visible stale marker');
  }

  // ---- static files: valid JS, no inline scripts, no network primitives in the host ------------------
  for (const f of ['static/js/addon-widget-host.js', 'static/js/addon-widget-sdk.js', 'tests/fixtures/addon-widget-src/web/widget.js']) {
    new vm.Script(fs.readFileSync(path.join(root, f), 'utf8'), { filename: f });
  }
  const hostSrc = fs.readFileSync(path.join(root, 'static/js/addon-widget-host.js'), 'utf8');
  assert(!/allow-same-origin|allow-top-navigation|allow-popups|allow-forms|allow-modals/.test(hostSrc.replace(/\/\/.*|\/\*[\s\S]*?\*\//g, '')), 'host never asks for powerful sandbox tokens');
  assert(!/\beval\b|new Function|innerHTML|document\.write|srcdoc/.test(hostSrc), 'no dynamic code or markup injection in the host');
  const fixtureHtml = fs.readFileSync(path.join(root, 'tests/fixtures/addon-widget-src/web/index.html'), 'utf8');
  assert(!/<script(?![^>]*\bsrc=)[^>]*>/i.test(fixtureHtml) && !/\son\w+\s*=/i.test(fixtureHtml), 'widget HTML has no inline script/handlers');

  // ---- SDK talks the protocol and never touches the network ---------------------------------------------
  {
    const sdkSrc = fs.readFileSync(path.join(root, 'static/js/addon-widget-sdk.js'), 'utf8');
    const posted = []; const listeners = [];
    const parent = { postMessage(m, target) { posted.push({ m, target }); } };
    const window_ = { parent, addEventListener(t, f) { if (t === 'message') listeners.push(f); }, setInterval() { return 1; }, setTimeout() { return 1; } };
    window_.window = window_;
    const ctx = vm.createContext({ window: window_, self: window_, console, JSON, Promise, setTimeout: () => 1, setInterval: () => 1, clearTimeout() {}, clearInterval() {}, fetch() { throw new Error('network used'); }, XMLHttpRequest: function () { throw new Error('network used'); } });
    vm.runInContext(sdkSrc, ctx);
    const sdk = window_.ScreentraWidget || ctx.ScreentraWidget;
    assert(sdk, 'SDK exports ScreentraWidget');
    assert(posted.every((p) => p.target === '*' && p.m.v === 1), 'envelope v1, opaque-origin target');
  }

  console.log('addon-widget-host ok');
})().catch((e) => { console.error(e); process.exit(1); });
