const assert = require('assert');
const fs = require('fs');
const path = require('path');

const app = fs.readFileSync(path.join(__dirname, '..', 'static', 'js', 'app.js'), 'utf8');
const html = fs.readFileSync(path.join(__dirname, '..', 'static', 'index.html'), 'utf8');
const css = fs.readFileSync(path.join(__dirname, '..', 'static', 'css', 'main.css'), 'utf8');

assert.match(html, /id="client-filter-site"/);
assert.match(html, /id="client-filter-building"/);
assert.match(html, /id="btn-clear-site-filters"/);
assert.match(app, /API\.setClientSiteTags/);
assert.match(app, /\/site-tags/);
assert.match(app, /params\.set\('site'/);
assert.match(app, /params\.set\('building'/);
assert.match(app, /clientSiteTagsHtml/);
assert.match(app, /client-site-save/);
assert.match(app, /client-detail-save-site-tags/);
assert.match(app, /f\.site && String\(client\.site/);
assert.match(app, /f\.building && String\(client\.building/);
assert.match(css, /\.client-site-tags/);
assert.match(css, /\.client-site-filters/);

console.log('client site tags integration: Clients page shows, edits, and filters site/building tags');
