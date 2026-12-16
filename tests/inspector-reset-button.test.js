// Property decoration should not inject a per-control Reset button.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const source = fs.readFileSync(path.join(__dirname, '..', 'static/js/inspector-schema.js'), 'utf8');
const group = {
  children: [],
  querySelector(selector) { return selector === '[data-reset-prop]' ? this.children.find((node) => node.dataset.resetProp) || null : null; },
  appendChild(node) { this.children.push(node); },
};
const input = { dataset: { prop: 'font_size' }, closest() { return group; } };
const root = {
  querySelectorAll(selector) { return selector === '[data-prop]' ? [input] : []; },
  querySelector() { return null; },
};
const sandbox = {
  window: {},
  document: { createElement() { return { style: {}, dataset: {} }; } },
  localStorage: { getItem() { return null; }, setItem() {} },
  console,
};
sandbox.globalThis = sandbox;
vm.createContext(sandbox);
vm.runInContext(source, sandbox);

sandbox.window.InspectorSchema.decorate(root, {}, { type: 'text', props: { font_size: 32 } });
assert.strictEqual(group.children.length, 0, 'decorating a populated property must not add a Reset button');
console.log('inspector-reset-button.test.js: ok');
