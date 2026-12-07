// The browser player's short-lived capability is renewed before it expires, without interrupting someone using the
// screen, and a form submitted with an expired capability goes to the local renderer spool instead of being lost.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const source = fs.readFileSync(path.join(__dirname, '..', 'static', 'js', 'player.js'), 'utf8');
const start = source.indexOf('// BEGIN PLAYER CAPABILITY RENEWAL');
const end = source.indexOf('// END PLAYER CAPABILITY RENEWAL');
assert.ok(start >= 0 && end > start, 'renewal block markers');
const block = source.slice(start, end);

function b64url(value) {
  return Buffer.from(JSON.stringify(value)).toString('base64').replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

function load({ capability, rendererUrl, now }) {
  const clock = { now };
  const storage = new Map();
  const ctx = {
    PLAYER_CAPABILITY: capability,
    PLAYER_RENDERER_URL: rendererUrl,
    atob: (s) => Buffer.from(s, 'base64').toString('binary'),
    Date: { now: () => clock.now },
    Number, Math, JSON, String,
    listeners: [],
    document: { addEventListener(type, fn, opts) { ctx.listeners.push({ type, fn, opts }); } },
    window: {
      sessionStorage: {
        getItem: (k) => (storage.has(k) ? storage.get(k) : null),
        setItem: (k, v) => storage.set(k, String(v)),
        removeItem: (k) => storage.delete(k),
      },
      location: { replaced: [], replace(url) { this.replaced.push(url); } },
    },
  };
  vm.createContext(ctx);
  vm.runInContext(block.replace(/^const /gm, 'var ') + '\nthis.__renewAt = PLAYER_CAPABILITY_RENEW_AT;', ctx);
  return { ctx, clock, storage };
}

const loaded = 1_800_000_000_000;
const token = b64url({ typ: 'player', client_id: 'c1', display_index: 0, iat: 1_000, exp: 4_600 }) + '.sig';

// Renewal is scheduled 5 minutes before the 1 hour lifetime ends, measured on the player's own clock.
{
  const { ctx } = load({ capability: token, rendererUrl: 'http://127.0.0.1:3900/', now: loaded });
  assert.strictEqual(ctx.__renewAt, loaded + 3300 * 1000);
  assert.deepStrictEqual(ctx.listeners.map((l) => l.type).sort(), ['input', 'keydown', 'pointerdown', 'touchstart']);
  assert.ok(ctx.listeners.every((l) => l.opts.capture && l.opts.passive));
  assert.strictEqual(ctx.playerCapabilityRenewalDue(loaded + 3299 * 1000), false);
  assert.strictEqual(ctx.playerCapabilityRenewalDue(loaded + 3300 * 1000), true);
}

// Someone using the screen postpones the renewal until it has been idle for 30 seconds.
{
  const { ctx, clock } = load({ capability: token, rendererUrl: 'http://127.0.0.1:3900/', now: loaded });
  clock.now = loaded + 3310 * 1000;
  ctx.playerNoteInput();
  assert.strictEqual(ctx.playerCapabilityRenewalDue(clock.now + 10_000), false);
  assert.strictEqual(ctx.playerCapabilityRenewalDue(clock.now + 30_000), true);
}

// A 401 after expiry waits while the screen is in use, but only for a bounded grace period.
{
  const { ctx, clock } = load({ capability: token, rendererUrl: 'http://127.0.0.1:3900/', now: loaded });
  clock.now = loaded + 3601 * 1000;
  assert.strictEqual(ctx.playerDeferExpiredRedirect(clock.now), false, 'idle screen: redirect now');
  ctx.playerNoteInput();
  assert.strictEqual(ctx.playerDeferExpiredRedirect(clock.now), true, 'active screen: wait');
  for (let t = 10_000; t < 300_000; t += 10_000) {
    clock.now += 10_000;
    ctx.playerNoteInput();
    assert.strictEqual(ctx.playerDeferExpiredRedirect(clock.now), true);
  }
  clock.now += 10_000;
  ctx.playerNoteInput();
  assert.strictEqual(ctx.playerDeferExpiredRedirect(clock.now), false, 'grace period is bounded');
}

// Returning to the renderer is throttled so a failed exchange cannot loop.
{
  const { ctx, storage } = load({ capability: token, rendererUrl: 'http://127.0.0.1:3900/', now: loaded });
  assert.strictEqual(ctx.playerReturnToRendererForCapability(loaded), true);
  assert.strictEqual(ctx.playerReturnToRendererForCapability(loaded + 5_000), false);
  assert.strictEqual(ctx.playerReturnToRendererForCapability(loaded + 10_000), true);
  assert.deepStrictEqual(ctx.window.location.replaced, ['http://127.0.0.1:3900/', 'http://127.0.0.1:3900/']);
  assert.strictEqual(storage.get('screentra-capability-refresh-at'), String(loaded + 10_000));
}

// No renderer (preview, embedded offline renderer) or no/garbled capability: nothing is scheduled.
for (const [capability, rendererUrl] of [[token, ''], ['', 'http://127.0.0.1:3900/'], ['not-base64!.sig', 'http://127.0.0.1:3900/']]) {
  const { ctx } = load({ capability, rendererUrl, now: loaded });
  assert.strictEqual(ctx.__renewAt, 0);
  assert.strictEqual(ctx.listeners.length, 0);
  assert.strictEqual(ctx.playerCapabilityRenewalDue(loaded + 7200 * 1000), false);
}

// Wiring in the live player.
assert.match(source, /if \(!playerDeferExpiredRedirect\(now\)\) playerReturnToRendererForCapability\(now\);/);
assert.match(source, /if \(playerCapabilityRenewalDue\(now\)\) \{[\s\S]{0,200}playerReturnToRendererForCapability\(now\);/);
assert.match(source, /if \(res\.status === 401 && PLAYER_CAPABILITY\) \{[\s\S]{0,400}interactiveOfflineHandoff\(body, 'Player capability expired'\)/);

console.log('player capability renewal: ok');
