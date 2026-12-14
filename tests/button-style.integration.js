// Interactive buttons keep the blue default, and can take a color or a library image.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const source = fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8');
const editor = fs.readFileSync(path.join(root, 'static/js/editor.js'), 'utf8');
const css = fs.readFileSync(path.join(root, 'static/css/interactive-editor.css'), 'utf8');

const context = {
  console,
  URLSearchParams,
  window: { location: { pathname: '/preview.html', search: '', hash: '' } },
  location: { pathname: '/preview.html', search: '', hash: '' },
  document: { documentElement: { dataset: {} }, querySelector: () => null, getElementById: () => null },
};
vm.runInNewContext(source, context, { filename: 'player.js' });

function button(props) {
  return context.buildWidgetHTML({
    id: 'submit', widget_type: 'button', x: 0, y: 0, w: 20, h: 10, z: 1,
    props: Object.assign({ label: 'Submit', action: 'submit_page' }, props || {}),
  });
}

const plain = button();
assert.match(plain, /background:#2563eb/);
assert.match(plain, /color:white/);
assert.match(plain, /aria-label="Submit"/);
assert.doesNotMatch(plain, /background-image|url\(/);
assert.doesNotMatch(plain, /interactive-button-image/);

const dark = button({ appearance: 'color', background: '#112233' });
assert.match(dark, /background:#112233/);
assert.match(dark, /color:#ffffff/);
assert.doesNotMatch(dark, /#2563eb/);

const light = button({ appearance: 'color', background: '#f8fafc' });
assert.match(light, /color:#0f172a/);

const chosen = button({ appearance: 'color', background: '#112233', text_color: '#fde68a', text_color_auto: false });
assert.match(chosen, /color:#fde68a/);

const autoWins = button({ appearance: 'color', background: '#f8fafc', text_color: '#111111', text_color_auto: true });
assert.match(autoWins, /color:#0f172a/);

const image = button({ appearance: 'image', image_url: '/uploads/images/submit.png' });
assert.match(image, /interactive-button-image/);
assert.match(image, /url\("\/uploads\/images\/submit\.png"\)/);
assert.match(image, /aria-label="Submit"/);
assert.match(image, /interactive-button-label-hidden/);
assert.match(image, />Submit</);

const hostile = button({ appearance: 'image', image_url: 'javascript:alert(1)' });
assert.match(hostile, /background:#2563eb/);
assert.doesNotMatch(hostile, /javascript:/);

const legacy = button({ style: 'primary' });
assert.match(legacy, /background:#2563eb/);
assert.doesNotMatch(legacy, /appearance/);

assert.match(source, /interactive-live-button:active:not\(:disabled\)/);
assert.match(source, /interactive-live-button:disabled/);
assert.match(source, /aria-busy/);
assert.match(editor, /data-button-appearance/);
assert.match(editor, /browse-button-image/);
assert.match(editor, /FileBrowser\.open\('images'/);
assert.match(css, /\.interactive-preview-button:active/);
assert.match(css, /\.interactive-preview-button:disabled/);

const editorContext = { Date, window: {}, document: {} };
vm.runInNewContext(`${editor}; globalThis.__Editor = Editor;`, editorContext);
const preview = editorContext.__Editor.layoutWidgetInner({
  id: 'b', type: 'button', props: { label: 'Sign out', action: 'submit_page', appearance: 'color', background: '#14532d' },
});
assert.match(preview, /background:#14532d/);
assert.match(preview, /aria-label="Sign out"/);
assert.match(preview, /color:#ffffff/);
