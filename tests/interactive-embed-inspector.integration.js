#!/usr/bin/env node
'use strict';
// Interactive (and normal) layouts store Embed as widget_type webpage and Date
// as datetime. After load/save the editor must keep the embed/date aliases so
// the inspector shows the full Embed and Date settings. Saving still persists
// webpage/datetime.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');

function extrasHtml(schema, widget) {
  const html = schema.extras(widget);
  return Object.keys(html).map((key) => html[key]).join('\n');
}

const editorContext = {
  Date,
  Map,
  console,
  window: { matchMedia: () => ({ matches: false }) },
  document: { getElementById: () => null, addEventListener() {} },
};
editorContext.globalThis = editorContext;
editorContext.window = editorContext;
vm.createContext(editorContext);
vm.runInContext(read('static/js/element-registry.js'), editorContext, { filename: 'element-registry.js' });
vm.runInContext(read('static/js/layout-model.js'), editorContext, { filename: 'layout-model.js' });
vm.runInContext(read('static/js/inspector-schema.js'), editorContext, { filename: 'inspector-schema.js' });
vm.runInContext(read('static/js/editor.js') + '\n;globalThis.__Editor = Editor;', editorContext, { filename: 'editor.js' });

const Editor = editorContext.__Editor;
const schema = editorContext.InspectorSchema;
const editorSrcEarly = read('static/js/editor.js');
assert.ok(Editor && typeof Editor._normalizeLayout === 'function', 'editor normalize is available');
assert.ok(schema && typeof schema.extras === 'function', 'inspector schema is available');

function loadLayout(interactive, widgets) {
  return Editor._normalizeLayout({
    id: interactive ? 'ix-layout' : 'normal-layout',
    name: interactive ? 'Room Layout' : 'Lobby',
    interactive: !!interactive,
    widgets: widgets.map((widget) => Object.assign({ x: 10, y: 10, w: 30, h: 20, z: 1, props: {} }, widget)),
  });
}

function assertEmbedInspector(widget, label) {
  assert.strictEqual(widget.type, 'embed', label + ' editor type stays embed');
  assert.strictEqual(widget.widget_type, 'webpage', label + ' stored type stays webpage');
  assert.strictEqual(Editor.getWidgetLabel(widget.type), 'Embed', label + ' selection label is Embed');
  const pageHtml = extrasHtml(schema, widget);
  assert.match(pageHtml, /data-prop="web_type"/, label + ' shows Embed type');
  assert.match(pageHtml, />Web page</, label + ' lists Web page');
  assert.match(pageHtml, />Google Slides</, label + ' lists Google Slides');
  assert.match(pageHtml, />RSS \/ Atom feed</, label + ' lists RSS / Atom feed');
  assert.match(pageHtml, /data-prop="slide_duration"/, label + ' shows slide timing');
  assert.match(editorSrcEarly, /\} else if \(w\.type === 'embed'\) \{\s*defaultsHtml = `\s*<div class="prop-group"><label>URL<\/label><input data-prop="url"/, label + ' editor still renders the Embed URL field');
  assert.match(pageHtml, /data-prop="aspect_ratio"/, label + ' shows aspect ratio');
  const rssHtml = extrasHtml(schema, Object.assign({}, widget, { props: Object.assign({}, widget.props, { web_type: 'rss', feedUrl: 'https://feeds.example/rss.xml' }) }));
  assert.match(rssHtml, /data-prop="feedUrl"/, label + ' RSS shows Feed URL');
  assert.match(rssHtml, /data-prop="speed"/, label + ' RSS shows scroll speed');
  assert.match(rssHtml, /data-prop="cache_seconds"/, label + ' RSS shows template cache');
  const storedOnly = extrasHtml(schema, { widget_type: 'webpage', props: { web_type: 'google_slides', url: 'https://docs.google.com/presentation/d/abc' } });
  assert.match(storedOnly, /data-prop="web_type"/, label + ' stored webpage widgets still get Embed controls');
}

function assertDateInspector(widget, label) {
  assert.strictEqual(widget.type, 'date', label + ' editor type stays date');
  assert.strictEqual(widget.widget_type, 'datetime', label + ' stored type stays datetime');
  assert.strictEqual(Editor.getWidgetLabel(widget.type), 'Date', label + ' selection label is Date');
  assert.strictEqual(Editor._editorWidgetType({ widget_type: 'datetime' }), 'date');
  assert.match(editorSrcEarly, /\} else if \(w\.type === 'date'\) \{/, label + ' editor still renders Date settings');
  const preview = Editor.layoutWidgetInner(widget);
  assert.match(preview, /data-editor-date-id/, label + ' canvas still draws the Date widget');
}

['interactive', 'normal'].forEach((kind) => {
  const interactive = kind === 'interactive';
  const layout = loadLayout(interactive, [
    { id: 'embed-1', widget_type: 'webpage', props: { url: 'https://example.com', web_type: 'page', aspect_ratio: '16:9' } },
    { id: 'date-1', widget_type: 'datetime', props: { format: 'dddd, MMMM D', font_size: 24 } },
    { id: 'qr-1', widget_type: 'qr', props: { text: 'SCREENTRA' } },
    { id: 'line-1', widget_type: 'line', props: { color: '#000000' } },
    { id: 'sheet-1', widget_type: 'data-table-display', props: { display_only: true, display_table_id: 'tbl' } },
  ]);
  const embed = layout.widgets.find((w) => w.id === 'embed-1');
  const date = layout.widgets.find((w) => w.id === 'date-1');
  const qr = layout.widgets.find((w) => w.id === 'qr-1');
  const line = layout.widgets.find((w) => w.id === 'line-1');
  const sheet = layout.widgets.find((w) => w.id === 'sheet-1');
  assertEmbedInspector(embed, kind + ' layout');
  assert.match(Editor.layoutWidgetInner(embed), /Embed/, kind + ' layout canvas still draws the Embed widget');
  assertDateInspector(date, kind + ' layout');
  assert.strictEqual(qr.type, 'code', kind + ' layout still converts QR widgets to code');
  assert.strictEqual(line.type, 'rectangle', kind + ' layout still converts Line widgets to Shape');
  assert.strictEqual(line.props.shape_mode, 'line');
  assert.strictEqual(sheet.type, 'data-table-display', kind + ' layout keeps existing Data table widgets');
  const preview = Editor.layoutWidgetInner(sheet);
  assert.match(preview, /sc-sheet/, kind + ' layout still renders an existing Data table');
});

const apiContext = {
  console,
  Headers,
  URL,
  fetch: async () => ({ ok: true, body: null }),
  window: null,
};
apiContext.window = {
  fetch: apiContext.fetch,
  location: { href: 'http://127.0.0.1/' },
};
apiContext.globalThis = apiContext;
vm.createContext(apiContext);
vm.runInContext(read('static/js/api.js'), apiContext, { filename: 'api.js' });
assert.strictEqual(typeof apiContext.normalizeLayoutForApi, 'function', 'save mapping is available');
const saved = apiContext.normalizeLayoutForApi({
  id: 'ix-layout',
  name: 'Room Layout',
  interactive: true,
  widgets: [
    { id: 'embed-1', type: 'embed', widget_type: 'webpage', x: 10, y: 10, w: 30, h: 20, props: { url: 'https://example.com', web_type: 'rss', feedUrl: 'https://feeds.example/rss.xml', speed: 'fast', font_family: 'serif' } },
    { id: 'date-1', type: 'date', widget_type: 'datetime', x: 10, y: 40, w: 20, h: 10, props: { format: 'dddd, MMMM D' } },
  ],
});
assert.strictEqual(saved.widgets[0].widget_type, 'webpage', 'saving an Embed still persists webpage');
assert.strictEqual(saved.widgets[0].type, undefined, 'save payload does not send the editor alias');
assert.strictEqual(saved.widgets[0].props.web_type, 'rss');
assert.strictEqual(saved.widgets[0].props.feedUrl, 'https://feeds.example/rss.xml');
assert.strictEqual(saved.widgets[1].widget_type, 'datetime', 'saving a Date still persists datetime');

const reloaded = apiContext.normalizeLayoutFromApi({
  id: 'ix-layout',
  interactive: true,
  widgets: saved.widgets,
});
assert.strictEqual(reloaded.widgets[0].type, 'embed');
assert.strictEqual(reloaded.widgets[1].type, 'date');

const editorSrc = read('static/js/editor.js');
assert.match(editorSrc, /w\.type === 'embed'/);
assert.match(editorSrc, /RSS \/ Atom feed/);
assert.match(editorSrc, /fontCapableTypes\.push\('embed'\)/);
assert.match(editorSrc, /w\.type === 'date'/);

console.log('interactive-embed-inspector.integration.js: ok');
