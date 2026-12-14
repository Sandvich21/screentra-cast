// Checkbox, checkbox list, and radio share one renderer. Classic markup with
// no new props stays byte-identical; Auto size is the modern default.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const css = fs.readFileSync(path.join(root, 'static/css/interactive-widgets.css'), 'utf8');
const editor = fs.readFileSync(path.join(root, 'static/js/editor.js'), 'utf8');
const context = {
  console,
  URLSearchParams,
  window: { location: { pathname: '/preview.html', search: '', hash: '' } },
  location: { pathname: '/preview.html', search: '', hash: '' },
  document: { documentElement: { dataset: {} }, querySelector: () => null, getElementById: () => null, addEventListener() {} },
};
context.globalThis = context;
vm.createContext(context);
vm.runInContext(fs.readFileSync(path.join(root, 'static/js/interactive-widgets.js'), 'utf8'), context, { filename: 'interactive-widgets.js' });
vm.runInContext(fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8'), context, { filename: 'player.js' });

const modern = { interactive_theme: context.RipleyInteractive.defaultTheme('dark') };
const box = { id: 'box', widget_type: 'checkbox', type: 'checkbox', x: 1, y: 2, w: 30, h: 8, z: 1, props: { label: 'I agree' } };

function html(widget, layout) {
  return context.buildWidgetHTML(Object.assign({}, widget, { _interactiveLayout: layout || null }));
}
function inner(widget, layout) {
  return context.RipleyInteractive.controlHTML(widget, layout || null);
}

const classic = html(box, null);
const classicShared = inner(box, null);
assert.ok(classic.includes(classicShared));
assert.doesNotMatch(classic, /ix-check|ix-ctl|--ix-ctl/);
assert.match(classic, /type="checkbox"/);
assert.strictEqual(classicShared, '<label style="color:#fff;font-family:system-ui,sans-serif;font-size:clamp(6px,calc(1.875cqw),72px);"><input data-interactive-value="checked" type="checkbox" > I agree</label>');

const modernDefault = inner(box, modern);
assert.match(modernDefault, /class="ix-check"/);
assert.doesNotMatch(modernDefault, /ix-ctl|--ix-ctl|aria-label/);
assert.strictEqual(html(box, modern).includes(modernDefault), true);

const styled = {
  id: 'box', widget_type: 'checkbox', type: 'checkbox', x: 1, y: 2, w: 30, h: 8, z: 1,
  props: { label: 'I agree', control_style: 'toggle', control_size: 1.5, control_checked_color: '#112233', control_unchecked_color: '#445566' },
};
const styledHtml = inner(styled, modern);
assert.match(styledHtml, /ix-ctl-toggle/);
assert.match(styledHtml, /--ix-ctl:1\.5;/);
assert.match(styledHtml, /--ix-ctl-on:#112233;/);
assert.match(styledHtml, /--ix-ctl-off:#445566;/);
assert.strictEqual(html(styled, modern).includes(styledHtml), true);
assert.strictEqual(context.RipleyInteractive.choiceStyled(styled), true);
assert.strictEqual(context.RipleyInteractive.choiceStyled(box), false);
assert.match(html(styled, null), /ix-shell/);
assert.match(html(styled, null), /ix-ctl-toggle/);
assert.doesNotMatch(html(box, null), /ix-shell/);

const list = {
  id: 'list', widget_type: 'checkbox-list', type: 'checkbox-list', x: 0, y: 0, w: 40, h: 20, z: 1,
  props: { label: 'Items', options: ['A', 'B'], control_style: 'tile' },
};
const listHtml = inner(list, modern);
assert.strictEqual((listHtml.match(/ix-ctl-tile/g) || []).length, 2);
assert.doesNotMatch(listHtml, /--ix-ctl:/);
assert.strictEqual(inner({ id: 'list', widget_type: 'checkbox-list', props: { label: 'Items', options: ['A', 'B'] } }, null).includes('ix-check'), false);

const radio = {
  id: 'rad', widget_type: 'radio', type: 'radio', x: 0, y: 0, w: 30, h: 16, z: 1,
  props: { label: 'Session', options: ['Morning', 'Afternoon'], selected: 'Morning', control_style: 'ring' },
};
const radioHtml = inner(radio, modern);
assert.strictEqual((radioHtml.match(/ix-ctl-ring/g) || []).length, 2);
assert.doesNotMatch(inner(Object.assign({}, radio, { props: Object.assign({}, radio.props, { control_style: 'circle' }) }), modern), /ix-ctl-circle/);

const images = {
  id: 'box', widget_type: 'checkbox', props: {
    label: 'Badge', control_style: 'image',
    control_image_off: '/uploads/images/off.png', control_image_on: '/uploads/images/on.png',
  },
};
const imageHtml = inner(images, modern);
assert.match(imageHtml, /ix-ctl-image/);
assert.match(imageHtml, /aria-label="Badge"/);
assert.match(imageHtml, /<img class="ix-ctl-off" alt="" src="\/uploads\/images\/off\.png">/);
assert.match(imageHtml, /<img class="ix-ctl-on" alt="" src="\/uploads\/images\/on\.png">/);
assert.doesNotMatch(inner({ id: 'box', widget_type: 'checkbox', props: { label: 'Badge', control_style: 'image', control_image_on: '/uploads/images/on.png' } }, modern), /ix-ctl-image/);
assert.doesNotMatch(inner({ id: 'box', widget_type: 'checkbox', props: { label: 'Badge', control_style: 'image', control_image_off: 'javascript:alert(1)', control_image_on: '/uploads/images/on.png' } }, modern), /ix-ctl-image|javascript:/);

assert.match(css, /calc\(1\.2em \* var\(--ix-ctl, 1\)\)/);
assert.match(css, /font-size:\s*inherit/);
assert.match(css, /calc\(22 \* var\(--u, 1px\)\)/);
assert.match(css, /object-fit:\s*contain/);
assert.match(css, /\.ix-off-bad/);
assert.match(css, /\.ix-on-bad/);
assert.match(css, /\.ix-ctl-toggle/);
assert.match(css, /\.ix-ctl-tile:has\(:checked\)/);
assert.match(editor, /Control size/);
assert.match(editor, /Auto \(match text\)/);
assert.match(editor, /data-choice-style/);
assert.match(editor, /browse-control-image/);
assert.match(editor, /control_image_off/);
assert.match(editor, /One setting covers every option/);
assert.match(editor, /bindChoiceImages/);

const playerSource = fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8');
const wireAt = playerSource.indexOf('async function wireInteractiveRuntime');
const wire = playerSource.slice(wireAt, wireAt + 1800);
assert.match(wire, /mount\(root, currentLayout, display, display\)/);
assert.match(wire, /isModern\(currentLayout\)\) root\.style\.containerType/);
assert.match(wire, /bindChoiceImages\(root\)/);

const set = [];
context.RipleyInteractive.mount({
  style: { setProperty: (name, value) => set.push([name, value]) },
  dataset: {},
  classList: { add() {}, remove() {} },
  querySelectorAll: () => [],
}, { canvas_orientation: 'landscape' }, { width: 1920, height: 1080 }, { width: 1920, height: 1080 });
assert.deepStrictEqual(set, [['--u', '2px']]);
