#!/usr/bin/env node
// The dashboard's global fetch wrapper must attach the admin bearer token to
// same-origin requests only (audit finding 10).
const fs = require('fs');
const vm = require('vm');

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

const source = fs.readFileSync('static/js/api.js', 'utf8');
const seen = [];
const window = {
  location: new URL('https://signage.example:3000/index.html'),
  fetch: async (input, init) => {
    seen.push({ url: typeof input === 'string' ? input : input.url, auth: new Headers(init.headers).get('Authorization') });
    return new Response('{}', { status: 200 });
  },
};
const context = {
  window,
  localStorage: { getItem: () => 'secret-admin-token', setItem() {}, removeItem() {} },
  Headers, Response, Request, URL, TextDecoder, console,
  setTimeout, clearTimeout,
  document: { addEventListener() {}, getElementById: () => null, querySelector: () => null },
};
context.globalThis = context;
vm.createContext(context);
vm.runInContext(source, context, { filename: 'api.js' });

(async () => {
  const f = context.window.fetch;
  await f('/api/layouts');
  await f('https://signage.example:3000/api/clients');
  await f(new Request('https://signage.example:3000/api/schedules'));
  await f('https://evil.example/collect');
  await f('//evil.example/x');
  await f('https://signage.example:4000/api/other-port');
  await f('/api/explicit', { headers: { Authorization: 'Bearer other' } });
  const byUrl = Object.fromEntries(seen.map((entry) => [entry.url, entry.auth]));
  assert(byUrl['/api/layouts'] === 'Bearer secret-admin-token', 'relative URL should carry the token');
  assert(byUrl['https://signage.example:3000/api/clients'] === 'Bearer secret-admin-token', 'absolute same-origin URL should carry the token');
  assert(byUrl['https://signage.example:3000/api/schedules'] === 'Bearer secret-admin-token', 'same-origin Request should carry the token');
  assert(byUrl['https://evil.example/collect'] === null, 'cross-origin URL must not carry the token');
  assert(byUrl['//evil.example/x'] === null, 'protocol-relative cross-origin URL must not carry the token');
  assert(byUrl['https://signage.example:4000/api/other-port'] === null, 'another port is another origin');
  assert(byUrl['/api/explicit'] === 'Bearer other', 'an explicit Authorization header is kept');
  console.log('admin fetch same-origin token: ok');
})().catch((error) => { console.error(error); process.exit(1); });
