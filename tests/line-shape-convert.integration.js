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
assert.ok(R && R.convertLineWidget, 'line conversion helper is exported');

const converted = R.convertLineWidget({
  id: 'rule',
  widget_type: 'line',
  x: 8,
  y: 20,
  w: 84,
  h: 4,
  z: 2,
  props: { color: '#112233' },
});
assert.strictEqual(converted.widget_type, 'rectangle');
assert.strictEqual(converted.props.shape_mode, 'line');
assert.strictEqual(converted.props.color, '#112233');
assert.strictEqual(converted.x, 8);
assert.strictEqual(converted.y, 20);
assert.strictEqual(converted.w, 84);
assert.strictEqual(converted.h, 4);
assert.strictEqual(converted.props.line_orientation, 'horizontal');

const alias = R.convertLineWidget({ id: 'd', type: 'separator', widget_type: 'separator', props: {} });
assert.strictEqual(alias.widget_type, 'rectangle');
assert.strictEqual(alias.type, 'rectangle');
assert.strictEqual(alias.props.shape_mode, 'line');
assert.strictEqual(alias.props.color, '#000000');

const rect = R.convertLineWidget({ widget_type: 'rectangle', props: { shape_mode: 'rectangle', color: '#000000' } });
assert.strictEqual(rect.widget_type, 'rectangle');
assert.strictEqual(rect.props.shape_mode, 'rectangle');

const twice = R.convertLineWidget(converted);
assert.deepStrictEqual(twice, converted);

const label = R.convertLegacyLabel({
  widgets: [
    { id: 'div', widget_type: 'divider', x: 8, y: 22, w: 84, h: 2, z: 1, props: { color: '#000000' } },
    { id: 'ln', widget_type: 'line', x: 8, y: 40, w: 84, h: 2, z: 2, props: {} },
  ],
  bindings: [],
  options: {},
}, []);
assert.strictEqual(label.widgets[0].widget_type, 'rectangle');
assert.strictEqual(label.widgets[0].props.shape_mode, 'line');
assert.strictEqual(label.widgets[0].props.color, '#000000');
assert.strictEqual(label.widgets[1].widget_type, 'rectangle');
assert.strictEqual(label.widgets[1].props.shape_mode, 'line');
assert.strictEqual(label.widgets[1].props.color, '#000000', 'missing line color becomes black');

assert.strictEqual(R.defaultProps('line').shape_mode, 'line');
assert.strictEqual(R.defaultProps('divider', 'label').color, '#000000');
assert.ok(R.isLabelSafe('line') && R.isLabelSafe('divider'));
assert.ok(!R.forMode('label').some((el) => el.widgetType === 'line'));
assert.ok(!R.forMode('hall_pass').some((el) => el.widgetType === 'line'));
assert.ok(R.forMode('hall_pass').some((el) => el.widgetType === 'rectangle'));

const player = fs.readFileSync(path.join(root, 'static/js/player.js'), 'utf8');
assert.ok(player.includes("w.widget_type === 'line'"), 'player still renders leftover line widgets');
assert.ok(player.includes("p.line_orientation === 'vertical'"), 'player reads line orientation');
assert.ok(player.includes('p.line_thickness'), 'player reads line thickness');

const editor = fs.readFileSync(path.join(root, 'static/js/editor.js'), 'utf8');
assert.ok(!editor.includes("{ type: 'line', icon: '―', label: 'Line' }"), 'layout palette no longer lists Line');
assert.ok(editor.includes('data-prop="line_orientation"'), 'shape inspector exposes orientation');

const migration = fs.readFileSync(path.join(root, 'migrations/postgres/0048_line_widget_to_shape.sql'), 'utf8');
assert.ok(migration.includes("shape_mode', 'line'"));
assert.ok(migration.includes("widget_type = 'rectangle'"));
const repair = fs.readFileSync(path.join(root, 'migrations/postgres/0049_repair_converted_line_color.sql'), 'utf8');
assert.ok(repair.includes('legacy_label_snapshot'), '0049 discriminator is the unre-written label snapshot');
assert.ok(repair.includes("#000000"));

console.log('line-shape-convert.integration.js ok');
