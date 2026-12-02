// The generic widget slot in static/js/player.js is empty by default and only
// renders widget types an add-on registered.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const source = fs.readFileSync(path.join(__dirname, '..', 'static/js/player.js'), 'utf8');
const start = source.indexOf('var ripleyWidgetRegistry = (function()');
const end = source.indexOf('if (typeof window', start);
assert(start > 0 && end > start, 'registry block not found');
const ctx = vm.createContext({});
vm.runInContext(source.slice(start, end) + '\nthis.reg = ripleyWidgetRegistry;', ctx);
const reg = ctx.reg;

assert.strictEqual(reg.has('weather'), false, 'built-in types are not registered');
assert.strictEqual(reg.render({ widget_type: 'x' }, {}), '');
reg.register('acme-gauge', (w, p) => '<b>' + p.v + '</b>');
reg.alias('gauge', 'acme-gauge');
assert.strictEqual(reg.has('acme-gauge'), true);
assert.strictEqual(reg.has('gauge'), true);
assert.strictEqual(reg.render({ widget_type: 'gauge' }, { v: 7 }), '<b>7</b>');
reg.register('boom', () => { throw new Error('x'); });
assert.strictEqual(reg.render({ widget_type: 'boom' }, {}), '');
reg.register('', () => 'no');
assert.strictEqual(reg.has(''), false);
console.log('widget-registry-slot ok');
