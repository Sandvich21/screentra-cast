const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const editorSource = fs.readFileSync(path.join(__dirname, '..', 'static', 'js', 'editor.js'), 'utf8');
const indexSource = fs.readFileSync(path.join(__dirname, '..', 'static', 'index.html'), 'utf8');

assert.match(indexSource, /editor\.js\?v=20270101-embed-rss-data-table-menu/);
assert.match(indexSource, /editor-data\.js\?v=20270101-data-table-menu/);

function memoryStore(initial = {}) {
  const data = { ...initial };
  return {
    getItem(key) { return Object.prototype.hasOwnProperty.call(data, key) ? data[key] : null; },
    setItem(key, value) { data[key] = String(value); },
    removeItem(key) { delete data[key]; },
  };
}

function makeSelect() {
  const options = [];
  return {
    _options: options,
    set innerHTML(_value) { options.length = 0; },
    get innerHTML() { return ''; },
    appendChild(opt) { options.push(opt); },
  };
}

function loadEditor({ layouts, search = '', hash = '', local = {}, session = {} }) {
  const select = makeSelect();
  const switched = [];
  const context = {
    console,
    URLSearchParams,
    location: { search, hash },
    localStorage: memoryStore(local),
    sessionStorage: memoryStore(session),
    window: {
      addEventListener() {},
      LayoutModel: null,
    },
    document: {
      getElementById() { return null; },
      createElement() {
        return { value: '', textContent: '', selected: false };
      },
    },
    Option: function Option(text, value) {
      this.textContent = text;
      this.value = value;
      this.selected = false;
    },
    API: {
      async getLayouts() { return layouts; },
      async getLayoutFolders() { return []; },
      async getLayoutSets() { return []; },
      async listWidgetPresets() { return []; },
      async listAddonWidgetTypes() { return []; },
      async getLayout(id) {
        return layouts.find(layout => layout.id === id) || null;
      },
    },
  };
  context.window.location = context.location;
  context.globalThis = context;
  vm.runInNewContext(`${editorSource}\n;globalThis.Editor = Editor;`, context, { filename: 'editor.js' });
  const editor = context.Editor;
  editor.el = { layoutSelect: select, palette: null, layoutBrowserList: null };
  editor.renderPalette = () => {};
  editor.renderCanvas = () => {};
  editor.renderProps = () => {};
  editor.updateInfo = () => {};
  editor.resetZoomToFit = () => {};
  editor._scheduleZoomSync = () => {};
  editor._historyBaseline = () => {};
  const originalSwitch = editor.switchToLayout.bind(editor);
  editor.switchToLayout = (id) => {
    switched.push(id);
    return originalSwitch(id);
  };
  return { editor, select, switched, context };
}

const catalog = [
  { id: 'label-ql800', name: 'QL-800 Test Label', kind: 'label', widgets: [], updated_at: '2026-12-30T17:00:00Z' },
  { id: 'layout-lobby', name: 'Lobby Board', kind: 'signage', widgets: [], updated_at: '2026-12-30T16:00:00Z' },
  { id: 'layout-cafe', name: 'Cafe Menu', kind: 'signage', widgets: [], updated_at: '2026-12-30T15:00:00Z' },
];

(async () => {
  {
    const { editor, select, switched } = loadEditor({ layouts: catalog });
    await editor.fetchAll();
    assert.deepStrictEqual(editor.layouts.map(layout => layout.id), ['layout-lobby', 'layout-cafe']);
    assert.strictEqual(editor.currentLayoutId, 'layout-lobby');
    assert.ok(!switched.includes('label-ql800'), 'auto-select must skip a recently saved label');
    const optionIds = select._options.map(opt => opt.value);
    assert.deepStrictEqual(optionIds, ['layout:layout-lobby', 'layout:layout-cafe']);
    assert.ok(!select._options.some(opt => String(opt.textContent).includes('QL-800 Test Label')));
  }

  {
    const { editor, switched } = loadEditor({
      layouts: catalog,
      search: '?layout=label-ql800',
    });
    await editor.fetchAll();
    assert.strictEqual(editor.currentLayoutId, 'layout-lobby');
    assert.ok(!switched.includes('label-ql800'), 'URL label ids must not open in the layout editor');
  }

  {
    const { editor, switched } = loadEditor({
      layouts: catalog,
      local: { 'signage.editorLayoutId': 'label-ql800' },
    });
    await editor.fetchAll();
    assert.strictEqual(editor.currentLayoutId, 'layout-lobby');
    assert.ok(!switched.includes('label-ql800'), 'stored label ids must not open in the layout editor');
  }

  {
    const { editor } = loadEditor({ layouts: catalog });
    editor.layouts = catalog.map(layout => ({ ...layout }));
    editor.currentLayoutId = 'layout-lobby';
    const countdown = editor._signageLayouts().filter(layout => layout.id !== editor.currentLayoutId);
    assert.deepStrictEqual(countdown.map(layout => layout.id), ['layout-cafe']);
    editor.switchToLayout('label-ql800');
    assert.strictEqual(editor.currentLayoutId, 'layout-lobby');
  }

  console.log('editor label layout integration: auto-select, dropdown, URL, and storage passed');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
