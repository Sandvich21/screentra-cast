// On-screen keyboard dock: closed layouts stay put, open state is an override,
// and the player keeps suggestions above the keyboard.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const player = fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8');
const editor = fs.readFileSync(path.join(root, 'static/js/editor.js'), 'utf8');

const playerContext = {
  console,
  Date,
  Event,
  URLSearchParams,
  window: { location: { pathname: '/preview.html', search: '', hash: '' }, matchMedia: () => ({ matches: false }) },
  location: { pathname: '/preview.html', search: '', hash: '' },
  document: { documentElement: { dataset: {} }, querySelector: () => null, getElementById: () => null, activeElement: null },
};
vm.runInNewContext(player, playerContext, { filename: 'player.js' });
const sharedContext = {
  console,
  URLSearchParams,
  window: { location: { pathname: '/preview.html', search: '', hash: '' }, matchMedia: () => ({ matches: false }) },
  location: { pathname: '/preview.html', search: '', hash: '' },
  document: { documentElement: { dataset: {} }, querySelector: () => null, getElementById: () => null, addEventListener() {} },
};
sharedContext.globalThis = sharedContext;
vm.createContext(sharedContext);
vm.runInContext(fs.readFileSync(path.join(root, 'static/js/interactive-widgets.js'), 'utf8'), sharedContext, { filename: 'interactive-widgets.js' });
vm.runInContext(player, sharedContext, { filename: 'player.js' });
const sharedColored = sharedContext.buildWidgetHTML({
  id: 'keys', widget_type: 'keyboard', x: 0, y: 0, w: 100, h: 40, z: 1,
  props: { mode: 'full_keyboard', visibility: 'always', dock: { key_color: '#112233' } },
});
assert.match(sharedColored, /data-interactive-key="shift" style="[^"]*background:#112233/);
assert.match(sharedColored, /data-interactive-key="enter" style="[^"]*background:#112233[^"]*">Enter</);
assert.strictEqual((sharedColored.match(/data-interactive-key="enter"/g) || []).length, 1);
assert.doesNotMatch(sharedColored, /#475569/);
const sharedPlain = sharedContext.buildWidgetHTML({
  id: 'keys', widget_type: 'keyboard', x: 0, y: 0, w: 100, h: 40, z: 1,
  props: { mode: 'full_keyboard', visibility: 'always' },
});
assert.match(sharedPlain, /data-interactive-key="shift" style="[^"]*background:#475569/);
const modernKeys = sharedContext.RipleyInteractive.controlHTML({
  id: 'keys', widget_type: 'keyboard', props: { mode: 'full_keyboard', visibility: 'always', dock: { key_color: '#112233' } },
}, { interactive_theme: sharedContext.RipleyInteractive.defaultTheme('dark') });
assert.match(modernKeys, /--ix-key:#112233/);
assert.match(modernKeys, /data-interactive-key="shift"/);
assert.doesNotMatch(modernKeys, /#475569/);

const defaults = playerContext.ripleyKeyboardConfig(undefined);
assert.strictEqual(defaults.mode, 'shift');
assert.strictEqual(defaults.idle, 30);
assert.strictEqual(defaults.duration, 250);
assert.strictEqual(defaults.animate, true);
assert.strictEqual(defaults.panel, 'placed');
assert.strictEqual(defaults.key_scale, 1);
assert.strictEqual(defaults.show, 'typing');
assert.strictEqual(playerContext.ripleyKeyboardConfig({ keyboard: { show: 'always' } }).show, 'always');
assert.strictEqual(playerContext.ripleyKeyboardInk({ key_text: '#abcdef' }), '#abcdef');
assert.strictEqual(playerContext.ripleyKeyboardInk({}), '#fff');

const off = playerContext.ripleyKeyboardConfig({ keyboard: { animate: false, idle_seconds: 45, mode: 'nope', key_color: 'red', key_scale: 9 } });
assert.strictEqual(off.duration, 0);
assert.strictEqual(off.idle, 45);
assert.strictEqual(off.mode, 'shift');
assert.strictEqual(off.key_color, '');
assert.strictEqual(off.key_scale, 1.6);

const fromWidget = playerContext.ripleyKeyboardConfig({
  widgets: [{ widget_type: 'keyboard', props: { dock: { mode: 'overlay', idle_seconds: 12, panel: 'centered', key_color: '#abc', duration_ms: 400 } } }],
});
assert.strictEqual(fromWidget.mode, 'overlay');
assert.strictEqual(fromWidget.idle, 12);
assert.strictEqual(fromWidget.panel, 'centered');
assert.strictEqual(playerContext.ripleyKeyboardConfig({ keyboard: { panel: 'full' } }).panel, 'full');
assert.strictEqual(fromWidget.key_color, '#abc');
assert.strictEqual(fromWidget.duration, 400);

const motion = playerContext.ripleyKeyboardMotion({ x: 10, y: 60, w: 40, h: 10 }, { x: 10, y: 20, w: 80, h: 10 }, 1920, 1080);
assert.strictEqual(motion.hidden, false);
assert.strictEqual(motion.opacity, 1);
assert.ok(motion.transform.includes('translate(384.00px, -432.00px)'));
assert.ok(motion.transform.includes('scale(2.0000, 1.0000)'));
assert.strictEqual(playerContext.ripleyKeyboardMotion({ x: 0, y: 0, w: 10, h: 10 }, { hidden: true }, 100, 100).opacity, 0);
assert.strictEqual(playerContext.ripleyShiftDistance(800, 700, 16), 116);
assert.strictEqual(playerContext.ripleyShiftDistance(400, 700, 16), 0);
const suggestion = playerContext.ripleySuggestionTop(900, 80, 820, 8);
assert.ok(suggestion + 80 <= 820 - 8, 'suggestions stay above the keyboard');
assert.strictEqual(playerContext.ripleySuggestionTop(100, 40, 800, 8), 104);

const closed = { id: 'name', widget_type: 'textbox', x: 10, y: 64, w: 40, h: 8, props: {} };
const openBox = playerContext.ripleyOpenBox(closed, { y: 20 });
assert.strictEqual(openBox.y, 20);
assert.strictEqual(closed.y, 64);
assert.strictEqual(playerContext.ripleyOpenBox(closed, { hidden: true }).hidden, true);
assert.ok(playerContext.ripleyComposeTransform(0, 'translateY(-40px)').startsWith('translateY(-40px) rotate('));

const html = playerContext.buildWidgetHTML({
  id: 'keys', widget_type: 'keyboard', x: 0, y: 70, w: 100, h: 28, z: 4,
  props: { label: 'Keyboard', mode: 'full', visibility: 'on_focus', dock: { key_color: '#112233', key_text: '#f8fafc', panel_color: '#0b1220', key_scale: 1.2 } },
});
assert.match(html, /translateY\(110%\)/);
assert.match(html, /opacity:0/);
assert.match(html, /data-keyboard-visibility="on_focus"/);
assert.match(html, /background:#112233/);
assert.match(html, /#0b1220/);
const fullColored = playerContext.buildWidgetHTML({
  id: 'keys', widget_type: 'keyboard', x: 0, y: 70, w: 100, h: 28, z: 4,
  props: { mode: 'full_keyboard', visibility: 'always', dock: { key_color: '#112233' } },
});
assert.match(fullColored, /data-interactive-key="shift" style="[^"]*background:#112233/);
assert.match(fullColored, /data-interactive-key="symbols" style="[^"]*background:#112233/);
assert.match(fullColored, /data-interactive-key="q" style="[^"]*background:#112233/);
assert.match(fullColored, /data-interactive-key="enter" style="[^"]*background:#112233[^"]*">Enter</);
assert.strictEqual((fullColored.match(/data-interactive-key="enter"/g) || []).length, 1);
assert.doesNotMatch(fullColored, />Done</);
assert.doesNotMatch(fullColored, /data-interactive-key="shift" style="[^"]*background:#475569/);
const fullPlain = playerContext.buildWidgetHTML({
  id: 'keys', widget_type: 'keyboard', x: 0, y: 70, w: 100, h: 28, z: 4,
  props: { mode: 'full_keyboard', visibility: 'always' },
});
assert.match(fullPlain, /data-interactive-key="shift" style="[^"]*background:#475569/);
assert.match(fullPlain, /data-interactive-key="symbols" style="[^"]*background:#475569/);
assert.match(fullPlain, /data-interactive-key="q" style="[^"]*background:#334155/);
assert.notStrictEqual(playerContext.ripleyKeyboardLatchColor('#112233'), '#112233');
assert.strictEqual(playerContext.ripleyContrastHex('#112233'), '#ffffff');
assert.strictEqual(playerContext.ripleyContrastHex('#f8fafc'), '#0f172a');
const always = playerContext.buildWidgetHTML({
  id: 'keys2', widget_type: 'keyboard', x: 0, y: 70, w: 100, h: 28, z: 4,
  props: { visibility: 'always' },
});
assert.doesNotMatch(always, /translateY\(110%\)/);

assert.match(player, /function bindInteractiveKeyboardRuntime\(root, layout\)/);
assert.match(player, /__hideOnScreenKeyboard/);
assert.match(player, /screentra-keyboard/);
assert.match(player, /ripleyShiftDistance/);
assert.match(player, /ripleySuggestionTop/);
assert.strictEqual(playerContext.ripleyReducedMotion(), false);
playerContext.window.matchMedia = () => ({ matches: true });
assert.strictEqual(playerContext.ripleyReducedMotion(), true);
assert.match(player, /prefers-reduced-motion/);
assert.match(player, /ease-out/);
assert.match(player, /willChange/);

const editorContext = { Date, Map, window: { matchMedia: () => ({ matches: true }) }, document: {}, console };
vm.runInNewContext(`${editor}; globalThis.__Editor = Editor;`, editorContext);
const Editor = editorContext.__Editor;
const editorDock = Editor.normalizeKeyboardDock({ mode: 'custom', idle_seconds: 12, animate: false, panel: 'centered', key_scale: 1.25, key_color: '#abc' });
assert.strictEqual(editorDock.mode, 'custom');
assert.strictEqual(editorDock.idle, 12);
assert.strictEqual(editorDock.duration, 0);
assert.strictEqual(editorDock.panel, 'centered');
assert.strictEqual(editorDock.key_color, '#abc');
assert.strictEqual(editorDock.key_scale, 1.25);
const editorDefaults = Editor.normalizeKeyboardDock({});
assert.strictEqual(editorDefaults.mode, defaults.mode);
assert.strictEqual(editorDefaults.idle, defaults.idle);
assert.strictEqual(editorDefaults.duration, defaults.duration);
assert.strictEqual(editorDefaults.panel, defaults.panel);
assert.strictEqual(editorDefaults.animate, defaults.animate);
assert.strictEqual(editorDefaults.show, 'typing');
assert.strictEqual(Editor.normalizeKeyboardDock({ show: 'always' }).show, 'always');
assert.match(editor, /Preview keyboard \(K\)/);
assert.match(editor, /⌨ Add keyboard/);
assert.match(editor, /_keyboardPreviewAuto/);
assert.match(editor, /_keyboardPreviewManual/);
assert.match(fs.readFileSync(path.join(root, 'static/index.html'), 'utf8'), /id="keyboard-preview-toggle"/);
assert.match(fs.readFileSync(path.join(root, 'static/index.html'), 'utf8'), /id="canvas-preview-resolution"/);
const shiftPreview = Editor.layoutWidgetInner({ id: 'k', type: 'keyboard', props: { mode: 'full_keyboard', dock: { key_color: '#112233' } } });
assert.match(shiftPreview, /background:#112233/);
assert.match(shiftPreview, />Enter</);
assert.strictEqual((shiftPreview.match(/>Enter</g) || []).length, 1);
const plainShift = Editor.layoutWidgetInner({ id: 'k', type: 'keyboard', props: { mode: 'full_keyboard' } });
assert.match(plainShift, /background:#475569/);
assert.match(player, /tagName === 'TEXTAREA'/);

Editor.keyboardPreview = 'closed';
Editor.layouts = [{ id: 'lobby', widgets: [{ id: 'keys', type: 'keyboard', props: { dock: { mode: 'custom' } } }] }];
Editor.currentLayoutId = 'lobby';
const field = { id: 'name', type: 'textbox', x: 10, y: 64, w: 40, h: 8, props: { open_state: { x: 12, y: 18, w: 36, h: 8, hidden: false } } };
assert.strictEqual(Editor.displayBox(field).y, 64);
Editor.keyboardPreview = 'open';
assert.strictEqual(Editor.displayBox(field).y, 18);
assert.strictEqual(Editor.displayBox(field).x, 12);
const untouched = { id: 'logo', type: 'image', x: 4, y: 6, w: 20, h: 10, props: {} };
assert.strictEqual(Editor.displayBox(untouched).y, 6);
assert.strictEqual(Editor.displayBox(untouched).hidden, false);

const created = { id: 'note', type: 'text', x: 8, y: 50, w: 30, h: 10, props: {} };
const box = Editor._keyboardEditBox(created);
box.y = 22;
box.hidden = false;
assert.strictEqual(created.y, 50, 'closed geometry stays on the widget');
assert.strictEqual(created.props.open_state.y, 22);
Editor.keyboardPreview = 'closed';
const closedBox = Editor._keyboardEditBox(created);
closedBox.x = 9;
assert.strictEqual(created.x, 9);
assert.strictEqual(created.props.open_state.y, 22);

const hidden = { id: 'banner', type: 'text', x: 1, y: 2, w: 3, h: 4, props: { open_state: { hidden: true } } };
Editor.keyboardPreview = 'open';
assert.strictEqual(Editor.displayBox(hidden).hidden, true);
assert.strictEqual(Editor.displayBox(hidden).y, 2);

assert.strictEqual(Editor._keyboardMotionMs(), 0, 'reduced motion skips the preview animation');
editorContext.window.matchMedia = () => ({ matches: false });
Editor.currentLayout.widgets[0].props.dock.animate = false;
assert.strictEqual(Editor._keyboardMotionMs(), 0);
Editor.currentLayout.widgets[0].props.dock = { mode: 'custom', duration_ms: 250, animate: true };
assert.strictEqual(Editor._keyboardMotionMs(), 250);

Editor.selectedWidgetId = null;
const huge = {
  id: 'huge', type: 'text', x: -50, y: 400, w: 10000, h: 0,
  props: { text: 'Hi', open_state: { x: 10, y: 20, w: 5000, h: -4, hidden: false } },
};
Editor.keyboardPreview = 'closed';
const closedHtml = Editor.renderLayoutWidget(huge);
assert.match(closedHtml, /width:100%/);
assert.match(closedHtml, /height:1%/);
assert.match(closedHtml, /left:0%/);
assert.match(closedHtml, /top:100%/);
assert.doesNotMatch(closedHtml, /10000/);
Editor.keyboardPreview = 'open';
const openHtml = Editor.renderLayoutWidget(huge);
assert.match(openHtml, /width:100%/);
assert.match(openHtml, /height:0\.1%/);
assert.match(openHtml, /left:10%/);
assert.match(openHtml, /top:20%/);
assert.doesNotMatch(openHtml, /5000/);

assert.match(editor, /data-keyboard-preview="closed"/);
assert.match(editor, /data-keyboard-preview="open"/);
assert.match(editor, /Keyboard closed/);
assert.match(editor, /Keyboard open/);
assert.match(editor, /open_state/);
assert.match(editor, /prefers-reduced-motion/);
assert.match(editor, /ease-out/);

for (const key of ['-', '=', '[', ']', '\\', ';', "'"]) {
  assert.strictEqual(playerContext.ripleyHideDuplicateSymbolKey(key, true), true, key);
  assert.strictEqual(playerContext.ripleyHideDuplicateSymbolKey(key, false), false, key + ' stays on the letter layer');
}
for (const key of ['a', 's', 'd', 'c', 'v', 'f', 'h', 'k', 'q', '1']) {
  assert.strictEqual(playerContext.ripleyHideDuplicateSymbolKey(key, true), false, key + ' is the copy that stays');
}
const symbolRow = ['shift', 'a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l', ';', "'", 'enter'];
const visibleSymbols = symbolRow.filter(key => !playerContext.ripleyHideDuplicateSymbolKey(key, true));
assert.deepStrictEqual(visibleSymbols, ['shift', 'a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l', 'enter']);
assert.match(sharedPlain, /data-interactive-key=";"/);
assert.match(sharedPlain, /data-interactive-key="&#39;"/);
assert.doesNotMatch(sharedPlain, /data-interactive-key=";"[^>]*display:\s*none/);

const ink = '#abcdef';
const coloredKeys = playerContext.buildWidgetHTML({
  id: 'keys', widget_type: 'keyboard', x: 0, y: 0, w: 100, h: 40, z: 1,
  props: { mode: 'full_keyboard', visibility: 'always', dock: { key_color: '#112233', key_text: ink } },
});
function keyStyle(html, key) {
  const found = html.match(new RegExp('data-interactive-key="' + key + '" style="([^"]*)"'));
  assert.ok(found, key + ' is drawn');
  return found[1];
}
for (const key of ['shift', 'symbols', 'backspace', 'enter', 'space', 'clear', 'tab', 'q']) {
  assert.ok(keyStyle(coloredKeys, key).includes('color:' + ink), key + ' uses the text color');
}
const modernInk = sharedContext.RipleyInteractive.controlHTML({
  id: 'keys', widget_type: 'keyboard', props: { mode: 'full_keyboard', visibility: 'always', dock: { key_text: ink, key_color: '#112233' } },
}, { interactive_theme: sharedContext.RipleyInteractive.defaultTheme('dark') });
assert.match(modernInk, new RegExp('--ix-key-text:' + ink));
for (const key of ['shift', 'symbols', 'backspace', 'enter', 'space', 'clear']) {
  const at = modernInk.indexOf('data-interactive-key="' + key + '"');
  assert.ok(at > 0, key);
  assert.match(modernInk.slice(Math.max(0, at - 120), at), /class="ix-key/, key + ' uses the key text color');
}
const previewInk = Editor.layoutWidgetInner({ id: 'k', type: 'keyboard', props: { mode: 'full_keyboard', dock: { key_text: ink, key_color: '#112233' } } });
for (const label of ['Shift', '?123', 'Enter', 'Space']) {
  assert.match(previewInk, new RegExp('color:' + ink + ';">' + label.replace('?', '\\?') + '<'), label + ' in the editor preview');
}

const alwaysHtml = playerContext.buildWidgetHTML({
  id: 'keys', widget_type: 'keyboard', x: 0, y: 70, w: 100, h: 28, z: 4,
  props: { visibility: 'on_focus', dock: { show: 'always' } },
});
assert.doesNotMatch(alwaysHtml, /translateY\(110%\)/);
assert.match(alwaysHtml, /data-keyboard-visibility="always"/);
assert.match(player, /if \(alwaysOpen\) return/);
assert.match(editor, /Always open/);
assert.match(editor, /Show when typing/);

Editor.keyboardPreview = 'closed';
Editor.layouts = [{ id: 'lobby', widgets: [{ id: 'keys', type: 'keyboard', props: { dock: { mode: 'custom', show: 'always' } } }] }];
Editor.currentLayoutId = 'lobby';
const pinned = { id: 'name', type: 'textbox', x: 10, y: 64, w: 40, h: 8, props: { open_state: { x: 12, y: 18, w: 36, h: 8, hidden: false } } };
assert.strictEqual(Editor.displayBox(pinned).y, 18, 'Always open uses the Keyboard open arrangement');
const pinnedKeyboard = Editor.renderLayoutWidget({ id: 'keys', type: 'keyboard', x: 0, y: 70, w: 100, h: 28, z: 1, props: { visibility: 'on_focus', dock: { show: 'always', mode: 'custom' } } });
assert.doesNotMatch(pinnedKeyboard, /translateY\(110%\)/);

function keyButton(key) {
  return {
    dataset: { interactiveKey: key },
    style: { color: ink, background: '#112233', display: '', boxShadow: '' },
    textContent: key,
    listeners: {},
    querySelectorAll() { return []; },
    addEventListener(type, fn) { (this.listeners[type] = this.listeners[type] || []).push(fn); },
    click() { (this.listeners.click || []).forEach((fn) => fn({ preventDefault() {} })); },
  };
}
const shiftKey = keyButton('shift');
const symbolKey = keyButton('symbols');
const letterKey = keyButton('q');
const textField = { dataset: { scanMode: '0' }, value: '', style: {}, setAttribute() {}, addEventListener() {}, focus() {}, setSelectionRange() {}, dispatchEvent() {} };
const shell = { getAttribute: () => 'keys' };
const keyboard = {
  dataset: { keyboardMode: 'full_keyboard', keyboardShift: '0', keyboardSymbols: '0' },
  style: {},
  closest: () => shell,
  querySelector() { return null; },
  querySelectorAll(sel) { return sel === '[data-interactive-key]' ? [shiftKey, symbolKey, letterKey] : []; },
};
const dockRoot = {
  style: {},
  clientWidth: 800,
  clientHeight: 600,
  contains: () => true,
  querySelector: () => textField,
  querySelectorAll(sel) {
    if (sel === '[data-interactive-value="value"]') return [textField];
    if (sel === '[data-interactive-keyboard]') return [keyboard];
    if (sel === '[data-ripley-widget-id]') return [];
    return [];
  },
};
playerContext.clearTimeout = () => {};
playerContext.setTimeout = () => 0;
playerContext.document.addEventListener = () => {};
playerContext.document.removeEventListener = () => {};
playerContext.bindInteractiveKeyboardRuntime(dockRoot, {
  widgets: [{ id: 'keys', widget_type: 'keyboard', props: { mode: 'full_keyboard', dock: { key_color: '#112233', key_text: ink } } }],
});
shiftKey.click();
assert.strictEqual(keyboard.dataset.keyboardShift, '1');
assert.strictEqual(shiftKey.textContent, 'Shift ✓');
assert.strictEqual(shiftKey.style.color, ink, 'toggled Shift keeps the text color');
assert.notStrictEqual(shiftKey.style.background, '#112233', 'the active Shift key is still visibly latched');
assert.ok(shiftKey.style.boxShadow.includes(ink));
symbolKey.click();
assert.strictEqual(keyboard.dataset.keyboardSymbols, '1');
assert.strictEqual(symbolKey.textContent, 'ABC');
assert.strictEqual(symbolKey.style.color, ink, 'toggled ?123 keeps the text color');
assert.strictEqual(letterKey.style.color, ink);
shiftKey.click();
assert.strictEqual(keyboard.dataset.keyboardShift, '0');
assert.strictEqual(shiftKey.style.color, ink, 'Shift keeps the text color after it is turned off');
assert.match(fs.readFileSync(path.join(root, 'static/css/interactive-widgets.css'), 'utf8'), /\[data-interactive-key\]:active[\s\S]*color: var\(--kb-key-text/);

// Shift releases after one letter. A double-tap locks caps. Keys insert at the
// caret, and a scan box that has focus does not send taps into another field.
function typingField(value, scan) {
  const field = {
    dataset: { scanMode: scan ? '1' : '0' },
    value,
    selectionStart: 0,
    selectionEnd: 0,
    style: {},
    listeners: {},
    setAttribute() {},
    getAttribute(name) { return name === 'data-interactive-value' ? 'value' : null; },
    addEventListener(type, fn) { (this.listeners[type] = this.listeners[type] || []).push(fn); },
    focus() { playerContext.document.activeElement = this; },
    blur() { if (playerContext.document.activeElement === this) playerContext.document.activeElement = null; },
    setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; },
    dispatchEvent() {},
  };
  return field;
}
function wireKeyboard(fields, show) {
  const keys = {
    shift: keyButton('shift'),
    q: keyButton('q'),
    symbols: keyButton('symbols'),
  };
  const keyboard = {
    dataset: { keyboardMode: 'full_keyboard', keyboardShift: '0', keyboardSymbols: '0', keyboardCaps: '0' },
    style: {},
    closest: () => ({ getAttribute: () => 'keys' }),
    querySelector() { return null; },
    querySelectorAll(sel) { return sel === '[data-interactive-key]' ? [keys.shift, keys.q, keys.symbols] : []; },
  };
  const host = {
    style: {},
    clientWidth: 800,
    clientHeight: 600,
    contains(node) { return fields.includes(node); },
    querySelector(sel) { return sel === '[data-interactive-value="value"]' ? fields.find((f) => f.dataset.scanMode !== '1') || null : null; },
    querySelectorAll(sel) {
      if (sel === '[data-interactive-value="value"]') return fields;
      if (sel === '[data-interactive-keyboard]') return [keyboard];
      if (sel === '[data-ripley-widget-id]') return [];
      return [];
    },
  };
  playerContext.document.activeElement = null;
  playerContext.bindInteractiveKeyboardRuntime(host, {
    keyboard: { show: show || 'typing' },
    widgets: [{ id: 'keys', widget_type: 'keyboard', props: { mode: 'full_keyboard', dock: { key_text: ink, show: show || 'typing' } } }],
  });
  return { keys, keyboard };
}
const nameField = typingField('Kiosk Tester', false);
const endKeys = wireKeyboard([nameField]).keys;
endKeys.q.click();
assert.strictEqual(nameField.value, 'Kiosk Testerq', 'a key appends when the field is not reporting a live caret');
nameField.value = 'Kiosk Tester';
nameField.selectionStart = 5;
nameField.selectionEnd = 5;
playerContext.document.activeElement = nameField;
endKeys.q.click();
assert.strictEqual(nameField.value, 'Kioskq Tester', 'a key inserts at the focused caret');

const shiftField = typingField('', false);
const shiftBoard = wireKeyboard([shiftField]);
playerContext.document.activeElement = shiftField;
shiftBoard.keys.shift.click();
assert.strictEqual(shiftBoard.keys.shift.textContent, 'Shift ✓');
shiftBoard.keys.q.click();
assert.strictEqual(shiftField.value, 'Q');
assert.strictEqual(shiftBoard.keyboard.dataset.keyboardShift, '0');
assert.strictEqual(shiftBoard.keys.shift.textContent, 'Shift', 'one letter turns Shift off');
shiftBoard.keys.shift.click();
shiftBoard.keys.shift.click();
assert.strictEqual(shiftBoard.keyboard.dataset.keyboardCaps, '1');
assert.strictEqual(shiftBoard.keys.shift.textContent, 'Caps');
shiftBoard.keys.q.click();
shiftBoard.keys.q.click();
assert.strictEqual(shiftField.value, 'QQQ', 'a double-tap keeps Shift on for the following letters');
assert.strictEqual(shiftBoard.keyboard.dataset.keyboardShift, '1');

function scanCase(show) {
  const scan = typingField('SCAN', true);
  const fullName = typingField('Full name', false);
  const keys = wireKeyboard([scan, fullName], show).keys;
  playerContext.document.activeElement = scan;
  keys.q.click();
  assert.strictEqual(scan.value, 'SCAN', show + ' scan box is unchanged');
  assert.strictEqual(fullName.value, 'Full name', show + ' does not type into another field while scan mode is focused');
}
scanCase('typing');
scanCase('always');
