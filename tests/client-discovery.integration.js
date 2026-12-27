const assert = require('assert');
const fs = require('fs');
const path = require('path');

const app = fs.readFileSync(path.join(__dirname, '..', 'static', 'js', 'app.js'), 'utf8');
const api = fs.readFileSync(path.join(__dirname, '..', 'static', 'js', 'api.js'), 'utf8');
const html = fs.readFileSync(path.join(__dirname, '..', 'static', 'index.html'), 'utf8');
const css = fs.readFileSync(path.join(__dirname, '..', 'static', 'css', 'main.css'), 'utf8');
const middleware = fs.readFileSync(path.join(__dirname, '..', 'src', 'middleware.rs'), 'utf8');

assert.match(html, /id="discovered-clients-panel"/);
assert.match(html, /id="discovered-clients-list"/);
assert.match(html, /Discovered clients/);
assert.match(html, /id="btn-client-search"/);
assert.doesNotMatch(html, /discovered-client-adopt/);
assert.match(api, /\/api\/clients\/discovered/);
assert.match(api, /dismissDiscoveredClient/);
assert.match(api, /\/dismiss/);
assert.doesNotMatch(api, /\/api\/clients\/discovered\/\$\{encodeURIComponent\(clientId\)\}\/adopt/);
assert.match(app, /startDiscoveredClientsRefresh/);
assert.match(app, /stopDiscoveredClientsRefresh/);
assert.match(app, /refreshDiscoveredClients/);
assert.match(app, /discovered-client-dismiss/);
assert.match(app, /replace\(\/\[&<>"'\]\/g/);
assert.match(app, /session\.role !== 'admin'/);
assert.match(css, /\.discovered-clients-panel/);
assert.match(css, /\.discovered-client-row/);
assert.match(middleware, /\/api\/clients\/discovered/);
assert.match(middleware, /manage_clients/);

console.log('client discovery integration: Clients page lists discovered players and wires Dismiss');
