// interactive_theme must survive the editor's save whitelist.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const source = fs.readFileSync(path.join(__dirname, '..', 'static/js/api.js'), 'utf8');
const sent = [];
const window = {
  location: new URL('http://127.0.0.1/index.html'),
  fetch: async (input, init) => {
    const body = init && init.body ? JSON.parse(init.body) : null;
    sent.push({ url: String(input), method: init && init.method, body });
    const stored = Object.assign({ id: (body && body.id) || 'created-layout' }, body || {});
    return new Response(JSON.stringify(stored), { status: 200, headers: { 'Content-Type': 'application/json' } });
  },
};
const context = {
  window,
  localStorage: { getItem: () => null, setItem() {}, removeItem() {} },
  Headers, Response, Request, URL, TextDecoder, console,
  setTimeout, clearTimeout,
  document: { addEventListener() {}, getElementById: () => null, querySelector: () => null },
};
context.fetch = window.fetch;
context.globalThis = context;
vm.createContext(context);
vm.runInContext(source + '\nglobalThis.normalizeLayoutForApi = normalizeLayoutForApi;', context, { filename: 'api.js' });
context.API = context.window.API;

const theme = { version: 1, preset: 'dark', accent: '#2563eb', surface: '#0f172a', surface_text: '#f8fafc' };

(async () => {
  const created = context.normalizeLayoutForApi({
    name: 'New lobby', interactive: true, widgets: [], interactive_theme: theme,
  });
  assert.strictEqual(created.interactive_theme.version, 1);
  assert.strictEqual(created.interactive_theme.preset, 'dark');

  const savedNew = await context.API.saveLayout({
    name: 'New lobby', interactive: true, widgets: [], interactive_theme: theme,
  });
  assert.strictEqual(sent[0].method, 'POST');
  assert.strictEqual(sent[0].body.interactive_theme.version, 1);
  assert.strictEqual(savedNew.interactive_theme.accent, '#2563eb');

  await context.API.saveLayout({
    id: 'layout-1', name: 'Copied form', interactive: true, widgets: [{ id: 'b', type: 'button', widget_type: 'button', x: 0, y: 0, w: 10, h: 10, z: 1, props: {} }],
    interactive_theme: theme,
  });
  assert.strictEqual(sent[1].method, 'PUT');
  assert.strictEqual(sent[1].body.interactive_theme.version, 1);
  assert.strictEqual(sent[1].body.widgets[0].widget_type, 'button');
  assert.strictEqual(sent[1].body.widgets[0].type, undefined);

  await context.API.saveLayout({
    id: 'layout-1', name: 'Copied form', interactive: true, widgets: [], interactive_theme: null,
  });
  assert.strictEqual(sent[2].body.interactive_theme, null);
  const classic = context.normalizeLayoutForApi({ name: 'Old', widgets: [] });
  assert.strictEqual(Object.prototype.hasOwnProperty.call(classic, 'interactive_theme'), false);

  const choiceProps = {
    label: 'I agree',
    control_style: 'toggle',
    control_size: 1.5,
    control_checked_color: '#112233',
    control_unchecked_color: '#445566',
    control_image_off: '/uploads/images/off.png',
    control_image_on: '/uploads/images/on.png',
  };
  const styled = context.normalizeLayoutForApi({
    name: 'Choices',
    widgets: [{ id: 'box', type: 'checkbox', x: 0, y: 0, w: 10, h: 10, z: 1, props: choiceProps }],
  });
  assert.deepStrictEqual(styled.widgets[0].props, choiceProps);
  assert.strictEqual(styled.widgets[0].widget_type, 'checkbox');
  assert.strictEqual(styled.widgets[0].type, undefined);
  await context.API.saveLayout({
    id: 'layout-1', name: 'Choices', interactive: true, widgets: styled.widgets,
  });
  assert.deepStrictEqual(sent[3].body.widgets[0].props, choiceProps);
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
