#!/usr/bin/env node
'use strict';

// Form builder checks (static/js/esign-builder.js): key generation, the
// formula reference rules (which mirror Definition::validate on the server),
// and tidy-up before save. Runs the browser files in a vm with a tiny window.

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const root = path.resolve(__dirname, '..');
const ctx = { console, setTimeout, clearTimeout };
ctx.window = ctx;
ctx.globalThis = ctx;
vm.createContext(ctx);
for (const f of ['static/js/esign-expr.js', 'static/js/esign-form.js', 'static/js/esign-builder.js']) {
  vm.runInContext(fs.readFileSync(path.join(root, f), 'utf8'), ctx, { filename: f });
}
const B = ctx.EsignBuilder._internals;
const X = ctx.EsignExpr;

// Keys: lowercase, start with a letter, unique.
assert.equal(B.keyFrom('Hours worked', []), 'hours_worked');
assert.equal(B.keyFrom('Hours worked', ['hours_worked']), 'hours_worked_2');
assert.equal(B.keyFrom('2nd shift', []), 'f_2nd_shift');
assert.equal(B.keyFrom('!!!', []), 'field');

// A blank form is valid as is.
assert.deepEqual(Array.from(B.problems(B.blankDef())), []);

const def = {
  kind: 'form', name: 'Jobs', consent_text: 'I agree to sign this electronically and it is true.',
  fields: [
    { key: 'rate', label: 'Rate', type: 'number' },
    { key: 'bonus', label: 'Bonus', type: 'calc', expr: 'rate * 2' },
    { key: 'sig', label: 'Employee signature', type: 'signature' },
  ],
  sections: [{ key: 'lines', label: 'Lines', min_rows: 0, max_rows: 10, columns: [
    { key: 'hours', label: 'Hours', type: 'number' },
    { key: 'pay', label: 'Pay', type: 'calc', expr: 'hours * rate' },
  ] }],
  totals: [{ key: 'total', label: 'Total', type: 'calc', expr: 'SUM(lines.pay) + bonus' }],
  checks: [], summary: {}, signer_roles: [{ key: 'signer', label: 'Signed by', groups: ['Maintenance'] }],
};
assert.deepEqual(Array.from(B.problems(def)), []);

// Names offered by the formula picker follow the server's order rules.
const names = (where) => Array.from(B.namesFor(def, where)).map((n) => n.name);
assert.deepEqual(names({ kind: 'field', item: def.fields[1] }), ['rate'], 'a header formula sees fields above it, not the signature');
assert.deepEqual(names({ kind: 'column', item: def.sections[0].columns[1], section: def.sections[0] }), ['hours', 'rate', 'bonus']);
assert.ok(names({ kind: 'total', item: def.totals[0] }).includes('lines.pay'));

// Formula errors: later fields, unknown names, syntax.
const bad = JSON.parse(JSON.stringify(def));
bad.fields[1].expr = 'rate + later';
assert.match(B.problems(bad).join(' '), /Unknown or later field: later/);
bad.fields[1].expr = 'rate +';
assert.ok(B.problems(bad).length > 0);
const sigs = JSON.parse(JSON.stringify(def));
sigs.fields.push({ key: 'sig2', label: 'Again', type: 'signature' });
assert.match(B.problems(sigs).join(' '), /only one signature/);
const grp = JSON.parse(JSON.stringify(def));
grp.signer_roles[0].groups = ['Bad/Group'];
assert.match(B.problems(grp).join(' '), /Signer group/);
const choice = JSON.parse(JSON.stringify(def));
choice.fields.push({ key: 'shift', label: 'Shift', type: 'select', config: { options: [] } });
assert.match(B.problems(choice).join(' '), /needs at least one choice/);

// tidy() drops builder leftovers before the definition goes to the server.
const messy = JSON.parse(JSON.stringify(def));
messy.fields[0].expr = 'leftover'; messy.fields[0].help = ''; messy.fields[0].required = false;
messy.signer_roles[0].groups = [];
const t = B.tidy(messy);
assert.equal(t.fields[0].expr, undefined);
assert.equal(t.fields[0].help, undefined);
assert.equal(t.fields[0].required, undefined);
assert.equal(t.signer_roles[0].groups, undefined);

// The signature field holds no value and is skipped by the calculator.
const c = X.computeAll(def, { fields: { rate: 10 }, sections: { lines: [{ hours: 2 }, { hours: 1.5 }] } });
assert.equal(c.fields.total, 55);
assert.equal(Object.prototype.hasOwnProperty.call(c.fields, 'sig'), false);
assert.deepEqual(Array.from(c.errors), []);

// Who signs: people (by code) are kept, empty lists are dropped.
const who = JSON.parse(JSON.stringify(def));
who.signer_roles[0].groups = []; who.signer_roles[0].people = ['E100'];
const tw = B.tidy(who);
assert.equal(tw.signer_roles[0].groups, undefined);
assert.deepEqual(Array.from(tw.signer_roles[0].people), ['E100']);
who.signer_roles[0].people = [];
assert.equal(B.tidy(who).signer_roles[0].people, undefined);

// The builder source exposes Save and Publish, not the old single "Save new version" button.
const src = require('fs').readFileSync(require('path').join(__dirname, '..', 'static/js/esign-builder.js'), 'utf8');
assert.ok(/id="esb-save"[^>]*>Save</.test(src) && /id="esb-publish"[^>]*>Publish</.test(src), 'Save and Publish buttons');
assert.ok(!/Save new version/.test(src), 'old button label is gone');

console.log('esign-builder: ok');
