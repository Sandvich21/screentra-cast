// Offline interactive forms: the cached renderer uses the server's player runtime for forms, the live player hands a
// record to the local renderer when the server is unreachable, and the capability is read from the boot block.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const playerSource = fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8');

function cachedScript(file) {
  const source = fs.readFileSync(path.join(root, file), 'utf8');
  const html = source.match(/PLAYER_HTML = r'''([\s\S]*?)'''/)[1];
  assert.match(html, /<script src="\/assets\/runtime\/player-embed\.js"><\/script>/, `${file}: runtime embed missing`);
  return html.match(/<script>([\s\S]*?)<\/script>/)[1];
}

function cachedContext(runtime, dataset) {
  const context = {
    console, URLSearchParams, Date, Math, Number, String, JSON, Object, Array, encodeURIComponent,
    setInterval() {}, setTimeout() {}, fetch: async () => ({ ok: false }),
    window: { addEventListener() {}, RipleyPreviewRenderer: runtime },
    __SCREENTRA_SERVER_URL__: '',
    document: {
      documentElement: { contains: () => true, style: {}, dataset: dataset || {} },
      querySelectorAll: () => [],
      getElementById: () => ({ innerHTML: '' }),
    },
  };
  vm.createContext(context);
  return context;
}

async function checkCached(file) {
  const js = cachedScript(file);
  const calls = [];
  const runtime = { buildWidgetHTML: (w) => { calls.push(w.widget_type); return `<div data-interactive-widget-id="${w.id}">RUNTIME ${w.widget_type}</div>`; } };
  const ctx = cachedContext(runtime);
  vm.runInContext(js, ctx, { filename: file });
  for (const type of ['textbox', 'dropdown', 'checkbox', 'radio', 'checkbox_list', 'keyboard', 'button']) {
    const html = await ctx.renderWidget({ id: 'w-' + type, widget_type: type, x: 1, y: 1, w: 10, h: 10, props: {} });
    assert.match(html, /RUNTIME /, `${file}: ${type} not rendered by the server runtime`);
  }
  assert.deepStrictEqual(calls, ['textbox', 'dropdown', 'checkbox', 'radio', 'checkbox-list', 'keyboard', 'button']);
  const sound = await ctx.renderWidget({ id: 's1', widget_type: 'sound', props: { playlist: [{ url: '/uploads/a.mp3' }] } });
  assert.match(sound, /data-cached-audio-widget-id="s1"/);
  assert.match(sound, /display:none/);
  assert.strictEqual(typeof ctx.initCachedAudioWidgets, 'function');
  assert.strictEqual(typeof ctx.playCachedSound, 'function');

  // Clock formats match the live player's mapping: 12h is zero-padded.
  assert.strictEqual(ctx.cachedClockFormat({ format: '12h' }), 'hh:mm A');
  assert.strictEqual(ctx.cachedClockFormat({ format: '12h', show_seconds: true }), 'hh:mm:ss A');
  assert.strictEqual(ctx.cachedClockFormat({ format: '24h' }), 'HH:mm');
  assert.strictEqual(ctx.cachedClockFormat({ format: 'hh:mm A' }), 'hh:mm A');
  assert.strictEqual(ctx.cachedClockFormat({ format: 'bogus' }), 'HH:mm');
  assert.strictEqual(ctx.cachedClockText(new Date(2026, 0, 1, 9, 5, 7), 'hh:mm A'), '09:05 AM');
  assert.strictEqual(ctx.cachedClockText(new Date(2026, 0, 1, 21, 5, 7), 'hh:mm:ss A'), '09:05:07 PM');

  // Portrait canvases scale fonts against 540px like the live player; landscape against 960px.
  assert.match(ctx.cachedResponsiveFontSize(96), /calc\(10cqw\)/);
  const portrait = cachedContext(runtime, { ripleyOrientation: 'portrait' });
  vm.runInContext(js, portrait, { filename: file });
  assert.match(portrait.cachedResponsiveFontSize(54), /calc\(10cqw\)/);

  // Without a cached runtime the widget falls back to the placeholder instead of breaking the page.
  const bare = cachedContext(undefined);
  vm.runInContext(js, bare, { filename: file });
  assert.match(await bare.renderWidget({ widget_type: 'textbox', props: {} }), /textbox/);
}

function playerContext({ boot, hash, fetchImpl }) {
  const replaced = [];
  const nodes = {};
  const timers = [];
  const location = { search: '?display=DP-1&client_id=c1', hash: hash || '', pathname: '/player.html', replace: (u) => replaced.push(u) };
  const history = { replaceState: (_s, _t, url) => { location.hash = ''; location.replaced = url; } };
  const document = {
    addEventListener() {},
    getElementById: (id) => (id === 'screentra-player-boot' && boot ? { textContent: JSON.stringify(boot) } : null),
    querySelector: () => null,
    querySelectorAll: () => [],
    createElement: () => ({ style: {}, setAttribute() {}, appendChild() {}, addEventListener() {} }),
    documentElement: { dataset: {} },
  };
  const window = { location, history, document, SCREENTRA_PLAYER_EMBED: true, addEventListener() {}, fetch: fetchImpl, sessionStorage: { getItem() {}, setItem() {}, removeItem() {} } };
  const context = {
    window, document, location, history, console, URL, URLSearchParams, Headers: class { constructor() { this.m = {}; } set(k, v) { this.m[k] = v; } },
    TextDecoder, setTimeout: (fn) => { timers.push(fn); return 0; }, clearTimeout() {}, setInterval() {}, CSS: { escape: (s) => s },
    navigator: {}, crypto: require('crypto').webcrypto,
  };
  context.self = window;
  vm.createContext(context);
  vm.runInContext(playerSource, context, { filename: 'player.js' });
  return { context, window, replaced, timers, location };
}

async function checkPlayer() {
  // Boot block: capability read from the document, not the URL.
  const seen = [];
  const env = playerContext({
    boot: { player_capability: 'cap.sig', renderer_url: 'http://127.0.0.1:3900/' },
    fetchImpl: async (url, opts) => { seen.push([url, opts.headers.m]); throw new TypeError('Failed to fetch'); },
  });
  const R = env.window.RipleyPreviewRenderer;
  assert.ok(R && typeof R.runInteractiveSubmit === 'function', 'embed mode exports the form runtime');
  for (const fn of ['buildWidgetHTML', 'bindInteractiveKeyboardRuntime', 'bindInteractiveIdleReset', 'interactiveResetForm', 'interactiveThankYou', 'setRenderOrientation']) {
    assert.strictEqual(typeof R[fn], 'function', `embed export ${fn}`);
  }
  const textbox = R.buildWidgetHTML({ id: 't1', widget_type: 'textbox', x: 10, y: 10, w: 20, h: 10, props: { label: 'Name' } });
  assert.match(textbox, /data-interactive-widget-id="t1"/);
  assert.match(textbox, /data-interactive-value="value"/);

  // Server unreachable: the record is handed to the local renderer by navigation, with its pins and UUID.
  const layout = { id: 'L1', widgets: [], data_capture: { table_id: 'T1', layout_revision: 2, schema_version: 1, thank_you_message: 'Thanks' } };
  const formRoot = { querySelector: () => null, querySelectorAll: () => [], appendChild() {}, contains: () => false, isConnected: true };
  const result = await R.runInteractiveSubmit('c1', layout, [], formRoot);
  assert.strictEqual(result.ok, true);
  assert.strictEqual(result.handoff, true);
  assert.strictEqual(seen[0][0], '/api/data/submit');
  assert.strictEqual(seen[0][1]['X-SCREENTRA-PLAYER-CAPABILITY'], 'cap.sig');
  env.timers.forEach((fn) => fn());
  assert.strictEqual(env.replaced.length, 1);
  const target = new URL(env.replaced[0]);
  assert.strictEqual(target.origin + target.pathname, 'http://127.0.0.1:3900/offline-handoff');
  const record = JSON.parse(new URLSearchParams(target.hash.slice(1)).get('record'));
  assert.match(record.id, /^[0-9a-f-]{36}$/);
  assert.strictEqual(record.layout_revision, 2);
  assert.strictEqual(record.schema_version, 1);
  assert.strictEqual(record.client_id, 'c1');
  assert.ok(!env.replaced[0].includes('cap.sig'), 'the capability never travels with the hand-off');

  // 503 from the server also hands off; a 422 does not.
  const env503 = playerContext({ boot: { player_capability: 'c.s', renderer_url: 'http://127.0.0.1:3901/' }, fetchImpl: async () => ({ status: 503, ok: false }) });
  assert.strictEqual((await env503.window.RipleyPreviewRenderer.runInteractiveSubmit('c1', layout, [], formRoot)).handoff, true);
  const body = new TextEncoder().encode(JSON.stringify({ error: 'Please check', errors: [] }));
  const env422 = playerContext({ boot: { player_capability: 'c.s', renderer_url: 'http://127.0.0.1:3901/' }, fetchImpl: async () => ({ status: 422, ok: false, body: { getReader: () => { let done = false; return { read: async () => (done ? { done: true } : (done = true, { done: false, value: body })), releaseLock() {}, cancel() {} }; } } }) });
  const r422 = await env422.window.RipleyPreviewRenderer.runInteractiveSubmit('c1', layout, [], formRoot);
  assert.strictEqual(r422.ok, false);
  env422.timers.forEach((fn) => fn());
  assert.strictEqual(env422.replaced.length, 0);

  // No local renderer (or a non-loopback one): nothing is handed off.
  const envRemote = playerContext({ boot: { player_capability: 'c.s', renderer_url: 'http://evil.example:3900/' }, fetchImpl: async () => { throw new TypeError('x'); } });
  assert.strictEqual((await envRemote.window.RipleyPreviewRenderer.runInteractiveSubmit('c1', layout, [], formRoot)).ok, false);

  // Local validation mirrors the server: a spooled record is checked before the visitor walks away.
  const fields = [
    { key: 'full_name', label: 'Full name', type: 'text', required: true },
    { key: 'email', label: 'Email', type: 'email' },
    { key: 'phone', label: 'Phone', type: 'phone' },
    { key: 'purpose', label: 'Purpose', type: 'select', config: { options: ['Meeting', 'Delivery'] } },
    { key: 'qty', label: 'Qty', type: 'integer', config: { min: 1, max: 5 } },
    { key: 'agree', label: 'Agree', type: 'bool', required: true },
  ];
  const validate = (c, v) => JSON.parse(JSON.stringify(env.context.interactiveValidateLocally(c, v)));
  const keys = (errs) => errs.map((e) => e.key + ':' + e.message).sort();
  assert.deepStrictEqual(keys(validate({ fields }, { full_name: '  ', agree: false })), ['agree:Must be checked', 'full_name:Required']);
  assert.deepStrictEqual(keys(validate({ fields }, { full_name: 'A', agree: true, email: 'a@b', phone: '12', purpose: 'Other', qty: '9' })),
    ['email:Expected an email address', 'phone:Expected a phone number', 'purpose:Not one of the options', 'qty:Must be at most 5']);
  assert.deepStrictEqual(validate({ fields }, { full_name: 'Ann', agree: true, email: 'a@b.co', phone: '+1 (555) 010-0000', purpose: 'Delivery', qty: '2' }), []);
  assert.deepStrictEqual(keys(validate({ fields: [{ key: 'n', type: 'text', config: { max_len: 3 } }] }, { n: 'abcd' })), ['n:At most 3 characters']);
  // Embed mode (cached renderer): an invalid form never reaches the spool.
  let calls = 0;
  const envInvalid = playerContext({ boot: { player_capability: 'c.s', renderer_url: 'http://127.0.0.1:3901/' }, fetchImpl: async () => { calls++; throw new TypeError('x'); } });
  const invalidLayout = { id: 'L1', widgets: [], data_capture: { table_id: 'T1', layout_revision: 2, schema_version: 1, fields } };
  const rInvalid = await envInvalid.window.RipleyPreviewRenderer.runInteractiveSubmit('c1', invalidLayout, [], formRoot);
  assert.strictEqual(rInvalid.ok, false);
  assert.strictEqual(calls, 0, 'invalid offline record is not submitted');
  envInvalid.timers.forEach((fn) => fn());
  assert.strictEqual(envInvalid.replaced.length, 0, 'invalid record is not handed off');

  // Older renderers: the fragment still works once, then it is scrubbed from the address.
  const legacy = playerContext({ hash: '#player_capability=old.cap&renderer_url=http%3A%2F%2F127.0.0.1%3A3900%2F', fetchImpl: async () => { throw new TypeError('x'); } });
  assert.strictEqual(legacy.location.replaced, '/player.html?display=DP-1&client_id=c1');
  assert.match(playerSource, /PLAYER_BOOT\.player_capability \|\| PLAYER_HASH_PARAMS\.get\('player_capability'\)/);
}

(async () => {
  for (const file of ['player-client/scripts/screentra-player-renderer.py', 'player-client/static/install/player-client.sh', 'static/install/player-client.sh']) {
    await checkCached(file);
  }
  await checkPlayer();
  const html = fs.readFileSync(path.join(root, 'static/player.html'), 'utf8');
  assert.match(html, /<meta name="screentra-player-boot" content="post">/);
  console.log('offline forms: ok');
})().catch((e) => { console.error(e); process.exit(1); });
