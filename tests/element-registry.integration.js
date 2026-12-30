#!/usr/bin/env node
'use strict';
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const src = fs.readFileSync(path.join(root, 'static/js/element-registry.js'), 'utf8');
const sandbox = { window: {}, console, module: { exports: {} } };
sandbox.globalThis = sandbox;
vm.createContext(sandbox);
vm.runInContext(src, sandbox);
const R = sandbox.window.ElementRegistry;
assert.ok(R, 'registry loads');

const label = R.forMode('label').map((e) => e.widgetType);
assert.ok(label.includes('text') && label.includes('line') && label.includes('rectangle') && label.includes('image'));
assert.ok(label.includes('qr') && label.includes('barcode') && label.includes('datetime'));
assert.ok(!label.includes('video') && !label.includes('camera') && !label.includes('webpage') && !label.includes('clock'));
assert.ok(!label.includes('button') && !label.includes('textbox'));

const widget = R.forMode('widget').map((e) => e.widgetType);
assert.ok(widget.includes('text') && widget.includes('image') && widget.includes('rectangle'));
assert.ok(widget.includes('qr') && widget.includes('barcode'), 'new generic elements appear in widget templates');
assert.ok(widget.includes('variable_text') && widget.includes('variable_icon'));
assert.ok(!widget.includes('video') && !widget.includes('camera'));

const page = R.forMode('page').map((e) => e.widgetType);
assert.ok(page.includes('text') && page.includes('clock') && page.includes('button') && page.includes('dropdown'));
assert.ok(page.includes('qr') && page.includes('barcode') && page.includes('line'));
assert.ok(!page.includes('video') && !page.includes('camera'));

const layout = R.forMode('layout').map((e) => e.widgetType);
assert.ok(layout.includes('video') && layout.includes('camera') && layout.includes('clock'));
assert.ok(layout.includes('qr') && layout.includes('barcode') && layout.includes('line'));

assert.strictEqual(R.canonical('border'), 'rectangle');
assert.strictEqual(R.canonical('divider'), 'line');
assert.strictEqual(R.canonical('qrcode'), 'qr');
assert.ok(R.supportsDataBind('text') && R.supportsDataBind('qr') && R.supportsDataBind('barcode'));
assert.ok(!R.supportsDataBind('rectangle') && !R.supportsDataBind('video'));
assert.ok(R.isLabelSafe('text') && !R.isLabelSafe('camera'));

assert.strictEqual(R.defaultProps('text').font_size, 18, 'layout/page text default stays 18');
assert.strictEqual(R.defaultProps('datetime').font_size, 16, 'layout/page date/time default stays 16');
assert.strictEqual(R.defaultProps('text', 'label').font_size, 21, 'label text default is 21 dots');
assert.strictEqual(R.defaultProps('text', 'label').bold, true, 'label text default is bold');
assert.strictEqual(R.defaultProps('datetime', 'label').font_size, 19, 'label date/time default is 19 dots');
assert.strictEqual(R.defaultProps('datetime', 'label').bold, true, 'label date/time default is bold');
assert.strictEqual(R.defaultProps('qr', 'label').font_size, 21);
assert.strictEqual(R.defaultProps('barcode', 'label').bold, true);
assert.strictEqual(R.labelFontSize('text'), 21);
assert.strictEqual(R.labelFontSize('datetime'), 19);
assert.strictEqual(R.labelBold({}), true, 'missing weight defaults to bold');
assert.strictEqual(R.labelBold({ bold: false }), false, 'explicit bold:false wins');
assert.strictEqual(R.labelBold({ font_weight: 'normal' }), false, 'explicit normal weight wins');
assert.strictEqual(R.labelBold({ font_size: 14, bold: false }), false);

const converted = R.convertLegacyLabel({
  widgets: [
    { id: 'b', widget_type: 'border', props: { fill: false } },
    { id: 'h', widget_type: 'header', props: { text: 'VISITOR' } },
    { id: 'd', widget_type: 'divider', props: {} },
    { id: 'q', widget_type: 'qrcode', props: {} },
    { id: 'n', widget_type: 'text', props: {} },
  ],
  bindings: [
    { widget_id: 'n', source: 'field', field_id: 'f1', prefix: 'Name: ' },
    { widget_id: 'q', source: 'builtin', builtin_key: 'record_id' },
  ],
}, [{ id: 'f1', key: 'guest_name', label: 'Guest' }]);
assert.strictEqual(converted.widgets[0].widget_type, 'rectangle');
assert.strictEqual(converted.widgets[1].widget_type, 'text');
assert.strictEqual(converted.widgets[2].widget_type, 'line');
assert.strictEqual(converted.widgets[3].widget_type, 'qr');
assert.strictEqual(converted.widgets[4].props.source, 'field');
assert.strictEqual(converted.widgets[4].props.field_key, 'guest_name');
assert.strictEqual(converted.widgets[3].props.builtin_key, 'record_id');

const edited = R.convertLegacyLabel({
  widgets: [{ id: 'n', widget_type: 'text', props: { source: 'builtin', builtin_key: 'client_name', prefix: 'At ' } }],
  bindings: [{ widget_id: 'n', source: 'field', field_id: 'f1', prefix: 'Name: ' }],
}, [{ id: 'f1', key: 'guest_name' }]);
assert.strictEqual(edited.widgets[0].props.builtin_key, 'client_name');
assert.strictEqual(edited.widgets[0].props.prefix, 'At ');

const twice = R.convertLegacyLabel(converted, [{ id: 'f1', key: 'guest_name' }]);
assert.deepStrictEqual(twice.widgets.map((w) => w.widget_type), converted.widgets.map((w) => w.widget_type));

const templates = fs.readFileSync(path.join(root, 'static/js/templates-page.js'), 'utf8');
assert.ok(!templates.includes('templates-label-fields'), 'separate label field menu is gone');
assert.ok(!templates.includes('Data table fields'), 'label palette no longer lists a field menu');
assert.ok(!templates.includes('Auto-generate label'), 'auto-generate is not a label add path');
assert.ok(!templates.includes('data-auto-field'), 'no per-field auto-generate checkboxes');
assert.ok(templates.includes('data-bind-inspector'), 'data binding lives on the inspector');
assert.ok(templates.includes('insp-source'), 'content source control');
assert.ok(templates.includes("source === 'field'"), 'field picker appears only for field binding');
assert.ok(templates.includes("ElementRegistry.paletteHtml('label')"), 'label palette comes from the registry');
assert.ok(templates.includes('Label elements'), 'label palette is labeled as elements');
assert.ok(templates.includes('Data source'), 'table selector is the data source');

const legacy = fs.readFileSync(path.join(root, 'static/js/label-editor.js'), 'utf8');
assert.ok(!legacy.includes('data-auto-field'), 'legacy labels editor no longer lists fields');
assert.ok(legacy.includes('openLabelTab'), 'legacy labels editor redirects to Templates');

const index = fs.readFileSync(path.join(root, 'static/index.html'), 'utf8');
assert.ok(index.includes('element-registry.js?v=20261230-label-text-defaults'));
assert.ok(index.includes('code-draw.js?v=20261230-shared-elements'));
assert.ok(index.includes('templates-page.js?v=20261230-label-text-defaults'));
assert.ok(templates.includes('ElementRegistry.labelFontSize'), 'label editor uses shared label font defaults');
assert.ok(templates.includes('ElementRegistry.labelBold'), 'label editor uses shared label weight defaults');
assert.ok(templates.includes('insp-bold'), 'label inspector exposes bold');
assert.ok(index.includes('data-tpl-add="qr"') && index.includes('data-tpl-add="barcode"'));
assert.ok(!index.includes('id="labels-root"'), 'legacy labels editor mount is gone');

console.log('element-registry.integration.js ok');
