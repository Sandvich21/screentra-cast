// Classic interactive markup stays byte-identical. Modern layouts share one
// renderer, and the editor preview matches the player at each display size.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const golden = JSON.parse(fs.readFileSync(path.join(__dirname, 'golden/interactive-widgets-legacy.json'), 'utf8'));
const playerSource = fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8');
const sharedSource = fs.readFileSync(path.join(root, 'static/js/interactive-widgets.js'), 'utf8');
const editorSource = fs.readFileSync(path.join(root, 'static/js/editor.js'), 'utf8');
const widgetCss = fs.readFileSync(path.join(root, 'static/css/interactive-widgets.css'), 'utf8');

const widgets = {
  btn: { id: 'btn', widget_type: 'button', type: 'button', x: 10, y: 70, w: 24, h: 10, z: 3, props: { label: 'Sign Out Laptop', action: 'submit_page' } },
  btn2: { id: 'btn2', widget_type: 'button', type: 'button', x: 10, y: 80, w: 20, h: 8, z: 3, props: { label: 'Submit', action: 'submit_page', appearance: 'color', background: '#112233' } },
  name: { id: 'name', widget_type: 'directory-person', type: 'directory-person', x: 8, y: 20, w: 40, h: 12, z: 2, props: { label: 'Name', placeholder: 'Type a name' } },
  text: { id: 'text', widget_type: 'textbox', type: 'textbox', x: 8, y: 36, w: 40, h: 12, z: 2, props: { label: 'Note', placeholder: 'Optional' } },
  drop: { id: 'drop', widget_type: 'dropdown', type: 'dropdown', x: 8, y: 50, w: 30, h: 12, z: 2, props: { label: 'Purpose', options: ['Meeting', 'Delivery'] } },
  box: { id: 'box', widget_type: 'checkbox', type: 'checkbox', x: 8, y: 64, w: 30, h: 8, z: 2, props: { label: 'I agree' } },
  list: { id: 'list', widget_type: 'checkbox-list', type: 'checkbox-list', x: 50, y: 20, w: 30, h: 20, z: 2, props: { label: 'Items', options: ['A', 'B'] } },
  rad: { id: 'rad', widget_type: 'radio', type: 'radio', x: 50, y: 44, w: 30, h: 16, z: 2, props: { label: 'Session', options: ['Morning', 'Afternoon'] } },
  keys: { id: 'keys', widget_type: 'keyboard', type: 'keyboard', x: 0, y: 72, w: 100, h: 26, z: 5, props: { label: 'Keyboard', visibility: 'on_focus', mode: 'full' } },
};

function playerContext(withShared) {
  const context = {
    console,
    URLSearchParams,
    window: { location: { pathname: '/preview.html', search: '', hash: '' } },
    location: { pathname: '/preview.html', search: '', hash: '' },
    document: { documentElement: { dataset: {} }, querySelector: () => null, getElementById: () => null, addEventListener() {} },
  };
  context.globalThis = context;
  vm.createContext(context);
  if (withShared) vm.runInContext(sharedSource, context, { filename: 'interactive-widgets.js' });
  vm.runInContext(playerSource, context, { filename: 'player.js' });
  return context;
}

function render(context, widget, layout) {
  return context.buildWidgetHTML(Object.assign({}, widget, { _interactiveLayout: layout || null }));
}

const classic = playerContext(false);
for (const [id, widget] of Object.entries(widgets)) {
  assert.strictEqual(render(classic, widget, null), golden[id], id + ' classic player markup changed');
}

const shared = playerContext(true);
for (const [id, widget] of Object.entries(widgets)) {
  assert.strictEqual(render(shared, widget, null), golden[id], id + ' shared classic markup changed');
  assert.doesNotMatch(render(shared, widget, { interactive_theme: null }), /ix-button|ix-field|ix-keys|ix-check/);
}

const modernLayout = { id: 'L', name: 'Modern', canvas_orientation: 'landscape', interactive: true, interactive_theme: shared.RipleyInteractive.defaultTheme('dark') };
assert.strictEqual(modernLayout.interactive_theme.version, 1);
for (const widget of Object.values(widgets)) {
  const html = render(shared, widget, modernLayout);
  assert.match(html, /overflow:hidden/);
  assert.match(html, /ix-shell/);
  assert.match(html, /ix-button|ix-field|ix-keys|ix-check|ix-choice/);
  assert.doesNotMatch(html, /clamp\([0-9.]+px,/);
}

const editorContext = {
  console,
  Date,
  window: {},
  document: { getElementById: () => null, addEventListener() {} },
  setTimeout,
  clearTimeout,
  requestAnimationFrame: (fn) => fn(),
};
editorContext.globalThis = editorContext;
vm.createContext(editorContext);
vm.runInContext(sharedSource, editorContext, { filename: 'interactive-widgets.js' });
vm.runInContext(editorSource + '\n;globalThis.Editor = Editor;', editorContext, { filename: 'editor.js' });
const editor = editorContext.Editor;
editor.layouts = [{ id: 'L', name: 'Classic', canvas_orientation: 'landscape', interactive: true, widgets: [] }];
editor.currentLayoutId = 'L';
editor._lookPreview = '';
editor.previewResolution = '1080p';

function playerInner(html) {
  const open = html.indexOf('>');
  const close = html.lastIndexOf('</div>');
  return html.slice(open + 1, close);
}

const viewports = [
  { id: '1080p', width: 1920, height: 1080 },
  { id: '4k', width: 3840, height: 2160 },
  { id: '2560x1600', width: 2560, height: 1600 },
  { id: 'portrait', width: 1080, height: 1920 },
];

function baked(html, layout, viewport) {
  const modern = /class="[^"]*\bix-(button|field|keys|check|choice)/.test(html);
  const u = editorContext.RipleyInteractive.unitScale(layout, viewport);
  const scale = modern && layout.interactive_theme ? Number(layout.interactive_theme.font_scale) || 1 : 1;
  const out = { modern, unit: Math.round(u * 1000) / 1000 };
  if (modern) {
    const buttonFont = /--ix-btn-font:([0-9.]+)/.exec(html);
    const px = buttonFont ? Number(buttonFont[1]) : (html.includes('ix-keys') ? 18 : 16);
    out.fontSize = Math.round(px * scale * u * 100) / 100;
    out.minTouch = Math.round(48 * u * 100) / 100;
  } else {
    const clamp = /font-size:clamp\(6px,calc\(([0-9.]+)cqw\),([0-9.]+)px\)/.exec(html);
    if (clamp) {
      const preferred = Number(clamp[1]) / 100 * viewport.width;
      out.fontSize = Math.round(Math.max(6, Math.min(Number(clamp[2]), preferred)) * 100) / 100;
    }
  }
  return out;
}

for (const viewport of viewports) {
  for (const widget of Object.values(widgets)) {
    const classicLayout = { id: 'L', canvas_orientation: 'landscape', interactive: true };
    const playerClassic = playerInner(render(shared, widget, classicLayout));
    editor.layouts[0].interactive_theme = null;
    editor._lookPreview = '';
    const editorClassic = editor.layoutWidgetInner(widget);
    assert.strictEqual(editorClassic, playerClassic, widget.id + ' classic editor/player HTML at ' + viewport.id);
    assert.deepStrictEqual(baked(editorClassic, classicLayout, viewport), baked(playerClassic, classicLayout, viewport));

    editor.layouts[0].interactive_theme = editorContext.RipleyInteractive.defaultTheme('dark');
    const playerModern = playerInner(render(shared, widget, editor.layouts[0]));
    const editorModern = editor.layoutWidgetInner(widget);
    assert.strictEqual(editorModern, playerModern, widget.id + ' modern editor/player HTML at ' + viewport.id);
    const fromEditor = baked(editorModern, editor.layouts[0], viewport);
    const fromPlayer = baked(playerModern, editor.layouts[0], viewport);
    assert.deepStrictEqual(fromEditor, fromPlayer, widget.id + ' styles at ' + viewport.id);
    const sharedStyle = editorContext.RipleyInteractive.computedStyle(widget, editor.layouts[0], viewport);
    if (fromEditor.fontSize != null) assert.strictEqual(fromEditor.fontSize + 'px', sharedStyle.fonts.label || sharedStyle.fonts.key);
  }
}

assert.strictEqual(editorContext.RipleyInteractive.unitScale(modernLayout, { width: 1920, height: 1080 }), 2);
assert.strictEqual(editorContext.RipleyInteractive.unitScale(modernLayout, { width: 3840, height: 2160 }), 4);
assert.ok(Math.abs(editorContext.RipleyInteractive.unitScale(modernLayout, { width: 2560, height: 1600 }) - 2560 / 960) < 1e-9);
assert.strictEqual(editorContext.RipleyInteractive.unitScale({ canvas_orientation: 'portrait' }, { width: 1080, height: 1920 }), 2);
assert.strictEqual(editorContext.RipleyInteractive.unitScale(modernLayout, { width: 2560, height: 1080 }), 2);

const light = baked(playerInner(render(shared, widgets.btn, modernLayout)), modernLayout, viewports[0]);
const fourk = baked(playerInner(render(shared, widgets.btn, modernLayout)), modernLayout, viewports[1]);
assert.strictEqual(light.fontSize * 2, fourk.fontSize);

assert.match(widgetCss, /--ix-accent/);
assert.match(widgetCss, /prefers-reduced-motion/);
assert.match(widgetCss, /appearance:\s*none/);
for (const file of ['static/index.html', 'static/player.html', 'static/preview.html']) {
  const html = fs.readFileSync(path.join(root, file), 'utf8');
  assert.match(html, /interactive-widgets\.js/);
  assert.match(html, /interactive-widgets\.css/);
}
assert.match(editorSource, /Modernize look/);
assert.match(editorSource, /data-preview-resolution/);
assert.match(editorSource, /defaultTheme\('dark'\)/);
assert.doesNotMatch(editorSource, /Directory person/);
assert.match(editorSource, /Directory search box/);
assert.match(editorSource, /Custom color/);
assert.doesNotMatch(editorSource, /Default blue/);

const historyLayout = editor.layouts[0];
historyLayout.interactive_theme = null;
editor.renderCanvas = () => {};
editor.renderProps = () => {};
editor.updateInfo = () => {};
editor._updateHistoryButtons = () => {};
editor.saveCurrent = function (options) {
  if (!options || !options.skipHistory) this._recordHistory();
  return Promise.resolve();
};
editor._historyBaseline(historyLayout);
editor._modernizeLook();
assert.strictEqual(historyLayout.interactive_theme.version, 1);
assert.strictEqual(editor.undo(), true);
assert.strictEqual(editor.currentLayout.interactive_theme || null, null);
