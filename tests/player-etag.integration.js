const assert = require('assert');
const fs = require('fs');
const path = require('path');

const source = fs.readFileSync(path.join(__dirname, '..', 'static', 'js', 'player.js'), 'utf8');
const playerHtml = fs.readFileSync(path.join(__dirname, '..', 'static', 'player.html'), 'utf8');
const previewHtml = fs.readFileSync(path.join(__dirname, '..', 'static', 'preview.html'), 'utf8');

assert.match(source, /var playerConditionalCache = Object.create\(null\);/);
assert.match(source, /If-None-Match/);
assert.match(source, /response\.status === 304/);
assert.match(source, /playerFetchJsonConditional/);
assert.match(source, /playerRememberConditional/);
assert.match(source, /\/displays\/' \+ index \+ '\/config'/);
assert.match(source, /\/player'/);
assert.match(source, /function fetchJson\(url\)/);
assert.match(source, /playerConditionalHeaders\(url\)/);
assert.match(source, /r\.status === 304 && cached/);
assert.match(source, /readPlayerJsonBounded/);
assert.doesNotMatch(source, /\.json\(\)/);
assert.match(playerHtml, /player\.js\?v=20270101-embed-rss-data-table-menu/);
assert.match(previewHtml, /player\.js\?v=20270101-embed-rss-data-table-menu/);

console.log('player etag conditional requests ok');
