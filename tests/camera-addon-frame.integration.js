// Player -> frame path of the camera add-on (Phase 5): the frame only ever sets <img src> to a ticket URL that the
// host bridge handed it (ScreentraWidget.mediaUrl), never builds a URL, and falls back to retry messages.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const root = path.join(__dirname, '..');
const web = path.join(root, 'addon-packages', 'screentra-camera', 'package', 'web');
const widgetSrc = fs.readFileSync(path.join(web, 'widget.js'), 'utf8');
const html = fs.readFileSync(path.join(web, 'index.html'), 'utf8');
assert(!/<script(?![^>]*\bsrc=)[^>]*>/i.test(html) && !/\son\w+\s*=/i.test(html), 'no inline script / handlers');
assert.deepStrictEqual([...html.matchAll(/<script src="([^"]+)"/g)].map((m) => m[1]), ['sdk.js', 'widget.js']);
assert(/#cam\[hidden\][^}]*display:\s*none/.test(fs.readFileSync(path.join(web, 'frame.css'), 'utf8')), 'hidden <img> must stay hidden (an author display rule overrides the attribute)');
for (const f of ['widget.js', 'sdk.js']) {
  const s = fs.readFileSync(path.join(web, f), 'utf8');
  assert(!/\bfetch\s*\(|XMLHttpRequest|localStorage|\beval\b|new Function|innerHTML/.test(s), f + ' reaches nothing but the bridge');
}

function run(props, mediaUrl) {
  const img = { hidden: true, className: '', attrs: {}, setAttribute() {}, removeAttribute(k) { delete this.attrs[k]; delete this[k]; }, set src(v) { this.attrs.src = v; }, get src() { return this.attrs.src; } };
  const msg = { hidden: false, textContent: '' };
  const timers = [];
  let initCb, propsCb;
  let started = 0;
  const W = { start() { started++; }, onInit(cb) { initCb = cb; }, onProps(cb) { propsCb = cb; }, onVisibility() {}, mediaUrl };
  const ctx = { window: null, ScreentraWidget: W, Date, Math, Number, String, isFinite, Promise, clearTimeout() {}, setTimeout(fn, ms) { timers.push({ fn, ms }); return timers.length; },
    document: { getElementById: (id) => (id === 'cam' ? img : id === 'msg' ? msg : null) } };
  ctx.window = ctx; vm.createContext(ctx); vm.runInContext(widgetSrc, ctx);
  initCb({ props });
  return { started: () => started, img, msg, timers, propsCb, tick: () => new Promise((r) => setImmediate(r)) };
}
const T = (id) => ({ url: `/api/addons/screentra.camera/media/${id}?ticket=T`, snapshot_url: `/api/addons/screentra.camera/media/${id}?ticket=T&snapshot=1`, expires_in: 300 });

(async () => {
  // stream mode: asks the host for the camera named in props, sets <img src> to the ticket URL, renews before expiry
  const asked = [];
  let r = run({ camera: 'front', fit: 'contain' }, (c) => { asked.push(c); return Promise.resolve(T(c)); });
  await r.tick();
  assert.strictEqual(r.started(), 1, 'the frame calls ScreentraWidget.start() (the SDK sends ready/heartbeats only then)');
  assert.deepStrictEqual(asked, ['front']);
  assert.strictEqual(r.img.src, '/api/addons/screentra.camera/media/front?ticket=T');
  assert.strictEqual(r.img.className, 'fit-contain');
  r.img.onload(); assert(!r.img.hidden && r.msg.hidden, 'shown after the first frame');
  assert.strictEqual(r.timers[r.timers.length - 1].ms, 270000, 'a new ticket is requested 30 s before expiry');
  // snapshot mode uses the snapshot URL, cache-busted
  r = run({ camera: 'front', mode: 'snapshot', refresh_s: 5 }, (c) => Promise.resolve(T(c)));
  await r.tick();
  assert(/^\/api\/addons\/screentra\.camera\/media\/front\?ticket=T&snapshot=1&_=\d+$/.test(r.img.src), r.img.src);
  assert.strictEqual(r.timers[r.timers.length - 1].ms, 5000);
  // hostile props / host answers never reach <img>
  for (const props of [{}, { camera: '' }, { camera: '../x' }, { camera: 'A B' }, { camera: {} }, { camera: 'x'.repeat(41) }]) {
    r = run(props, () => { throw new Error('must not ask'); });
    await r.tick();
    assert(!r.img.src && /No camera/.test(r.msg.textContent), JSON.stringify(props));
  }
  for (const evil of ['https://evil.example/x', '//evil.example/x', 'javascript:alert(1)', '/api/other/media/front', 5, null]) {
    r = run({ camera: 'front' }, () => Promise.resolve({ url: evil, snapshot_url: evil, expires_in: 300 }));
    await r.tick();
    assert(!r.img.src && /unavailable/.test(r.msg.textContent), 'foreign URL refused: ' + evil);
  }
  // forbidden / unavailable answers: message and a slow retry, no img
  r = run({ camera: 'front' }, () => Promise.reject({ code: 'forbidden' }));
  await r.tick();
  assert(!r.img.src && /may not show/.test(r.msg.textContent) && r.timers.some((t) => t.ms >= 15000));
  // props.update re-asks for the new camera
  const asked2 = [];
  r = run({ camera: 'front' }, (c) => { asked2.push(c); return Promise.resolve(T(c)); });
  await r.tick(); r.propsCb({ camera: 'back' }); await r.tick();
  assert.deepStrictEqual(asked2, ['front', 'back']);
  assert(r.img.src.includes('/media/back?'));
  console.log('camera add-on frame ok');
})().catch((e) => { console.error(e.stack || e); process.exitCode = 1; });
