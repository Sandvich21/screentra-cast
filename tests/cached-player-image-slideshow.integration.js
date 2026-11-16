const assert = require('assert');
const fs = require('fs');
const vm = require('vm');

const file = 'player-client/static/install/player-client.sh';
const source = fs.readFileSync(file, 'utf8');
const match = source.match(/PLAYER_HTML = r'''([\s\S]*?)'''/);
assert(match, `${file}: PLAYER_HTML not found`);
const scriptMatch = match[1].match(/<script>([\s\S]*?)<\/script>/);
assert(scriptMatch, `${file}: cached player script not found`);

const timers = [];
const context = {
  console,
  URLSearchParams,
  Date,
  Math,
  Number,
  String,
  JSON,
  encodeURIComponent,
  setInterval() {},
  setTimeout(fn, ms) {
    const timer = { fn, ms, cleared: false };
    timers.push(timer);
    return timer;
  },
  clearTimeout(timer) {
    if (timer) timer.cleared = true;
  },
  fetch: async () => ({ ok: false }),
  window: { addEventListener() {}, localStorage: { getItem() { return null; }, setItem() {} } },
  __SCREENTRA_SERVER_URL__: '',
  document: {
    documentElement: { contains: () => true, style: {} },
    querySelectorAll: () => [],
    getElementById: () => ({ innerHTML: '' }),
  },
};
vm.createContext(context);
vm.runInContext(scriptMatch[1], context, { filename: file });

assert.strictEqual(typeof context.initCachedImageWidgets, 'function', `${file}: image slideshow initializer missing`);
assert.strictEqual(typeof context.shuffleCachedImagePlaylist, 'function', `${file}: image playlist shuffle helper missing`);

const node = {
  src: '',
  attrs: { 'data-image-widget-id': 'image-1' },
  getAttribute(name) { return this.attrs[name] || null; },
};
context.document.querySelectorAll = (selector) => selector === '[data-image-widget-id]' ? [node] : [];
const widget = {
  id: 'image-1',
  widget_type: 'image',
  props: {
    playlist: [
      { url: '/uploads/images/first.png', duration: 2 },
      { url: '/uploads/images/second.png', duration: 3 },
    ],
    slide_duration: 10,
    loop: true,
    shuffle: false,
  },
};

context.initCachedImageWidgets([widget]);
assert.strictEqual(node.src, '/uploads/images/first.png', `${file}: slideshow did not render its first image`);
assert.strictEqual(timers.length, 1);
assert.strictEqual(timers[0].ms, 2000, `${file}: per-image duration was not used`);
timers.shift().fn();
assert.strictEqual(node.src, '/uploads/images/second.png', `${file}: slideshow did not advance to its second image`);
assert.strictEqual(timers.length, 1);
timers.shift().fn();
assert.strictEqual(node.src, '/uploads/images/first.png', `${file}: looping slideshow did not wrap to its first image`);

(async () => {
  const html = await context.renderWidget(widget);
  assert.match(html, /data-image-widget-id="image-1"/);
  assert.match(html, /src="\/uploads\/images\/first\.png"/);
  console.log('cached player image slideshow integration: advances, honors per-item duration, and loops');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
