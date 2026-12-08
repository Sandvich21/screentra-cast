// The E-sign bridge has no page of its own: it is a "Manage" button on System > Add-ons > Signed add-on packages that
// opens a modal. Loads the real files with small stubs (no browser).
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const read = (f) => fs.readFileSync(path.join(__dirname, '..', 'static', f), 'utf8');

// ── no page, no sidebar entry ────────────────────────────────────────────────
const html = read('index.html');
assert.ok(!/page-esign-bridge|esign-bridge-root|data-page="esign-bridge"/.test(html), 'no E-sign bridge page or nav entry');
assert.ok(!/E-sign bridge<\/span>/.test(html), 'no sidebar label');
const scripts = [...html.matchAll(/<script[^>]* src="\/js\/([^"?]+)/g)].map((m) => m[1]);
assert.ok(scripts.indexOf('addon-manage.js') >= 0 && scripts.indexOf('addon-manage.js') < scripts.indexOf('esign-bridge-admin.js'), 'the Manage module loads before the bridge panel');
assert.ok(scripts.indexOf('esign-bridge-admin.js') < scripts.indexOf('app.js'));
const app = read('js/app.js');
assert.ok(!/page === 'esign-bridge'/.test(app), 'app.js no longer opens a bridge page');
assert.match(app, /addon-v2-manage/, 'the signed package card has a Manage button');
assert.match(app, /a\.manage && a\.manage\.panel && a\.active/, 'Manage shows for active packages that declare a panel');
assert.match(app, /AddonManage\.open\(btn\.dataset\.panel/);

// ── the generic modal hook ───────────────────────────────────────────────────
function el(tag) {
  const e = { tag, children: [], style: {}, listeners: {}, textContent: '', className: '', removed: false, _html: '',
    appendChild(c) { this.children.push(c); c.parent = this; return c; },
    remove() { this.removed = true; },
    querySelectorAll() { return []; },
    addEventListener(t, f) { (this.listeners[t] = this.listeners[t] || []).push(f); },
    querySelector(sel) { return (this._q = this._q || {})[sel] || ((this._q[sel] = el('div'))); } };
  Object.defineProperty(e, 'innerHTML', { get() { return this._html; }, set(v) { this._html = v; } });
  return e;
}
const doc = { listeners: {}, body: el('body'), createElement: el, addEventListener(t, f) { (this.listeners[t] = this.listeners[t] || []).push(f); }, removeEventListener(t, f) { this.listeners[t] = (this.listeners[t] || []).filter((x) => x !== f); } };
const sb = { document: doc, console }; sb.window = sb; vm.createContext(sb);
vm.runInContext(read('js/addon-manage.js'), sb);
const M = sb.window.AddonManage;
let mounted = 0, unmounted = 0;
M.register('demo', { mount(body, api) { mounted++; assert.strictEqual(typeof api.close, 'function'); body.textContent = 'hi'; }, unmount() { unmounted++; } });
assert.ok(M.has('demo') && !M.has('nope'));
M.open('demo', 'Demo add-on');
assert.strictEqual(mounted, 1); assert.ok(M.isOpen());
assert.strictEqual(doc.body.children.length, 1, 'one modal on the same page');
assert.ok(/aria-modal="true"/.test(doc.body.children[0].innerHTML));
// Escape closes it and unmounts the panel (stops its timers)
doc.listeners.keydown[0]({ key: 'Escape', stopPropagation() {} });
assert.ok(!M.isOpen()); assert.strictEqual(unmounted, 1); assert.ok(doc.body.children[0].removed);
assert.strictEqual((doc.listeners.keydown || []).length, 0, 'the key handler is removed');
// opening another panel closes the first; an unknown panel shows a message instead of throwing
M.open('demo', 'a'); M.open('demo', 'b'); assert.strictEqual(unmounted, 2);
M.close(); M.open('missing', 'x'); assert.ok(M.isOpen()); M.close();
// a panel that throws does not break the modal
M.register('bad', { mount() { throw new Error('boom'); } }); M.open('bad', 'Bad'); assert.ok(M.isOpen()); M.close();

// ── the bridge panel registers itself and cleans up ──────────────────────────
const bridgeSrc = read('js/esign-bridge-admin.js');
assert.ok(!/getElementById\('page-esign-bridge'\)/.test(bridgeSrc));
const calls = [];
const body = el('div'); const panelEl = el('div'); body._q = { '#eb-panel': panelEl };
const doc2 = { ...doc, getElementById(id) { return id === 'eb-panel' ? panelEl : null; } };
const sb2 = { document: doc2, console, fetch: async (url) => { calls.push(url); return { ok: true, status: 200, text: async () => JSON.stringify({ paired: false, config: null, health: null, queue: {} }) }; }, setInterval: () => 7, clearInterval() {} };
sb2.window = sb2; vm.createContext(sb2);
vm.runInContext(read('js/addon-manage.js'), sb2);
vm.runInContext(bridgeSrc, sb2);
assert.ok(sb2.window.AddonManage.has('esign-bridge'), 'the bridge registers its panel');
(async () => {
  body.isConnected = true;
  await sb2.window.AddonManage.open('esign-bridge', 'E-sign bridge');
  await new Promise((r) => setTimeout(r, 20));
  assert.ok(calls.includes('/api/esign-bridge/status'), 'opening Manage loads the bridge status: ' + calls);
  sb2.window.AddonManage.close();
  console.log('addon manage integration: ok');
})().catch((e) => { console.error(e); process.exit(1); });
