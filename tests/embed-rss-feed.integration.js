#!/usr/bin/env node
'use strict';
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');

const registrySrc = read('static/js/element-registry.js');
const sandbox = { window: {}, console, module: { exports: {} } };
sandbox.globalThis = sandbox;
vm.createContext(sandbox);
vm.runInContext(registrySrc, sandbox);
const R = sandbox.window.ElementRegistry;
assert.ok(R.convertNewsWidget, 'news conversion helper is exported');
assert.ok(!R.forMode('layout').some((el) => el.widgetType === 'news' || el.id === 'news'), 'News Ticker left the layout registry');
assert.ok(R.forMode('layout').some((el) => el.id === 'embed'), 'Embed stays on the layout registry');

const converted = R.convertNewsWidget({
  id: 'ticker',
  widget_type: 'news',
  type: 'news',
  x: 4,
  y: 88,
  w: 92,
  h: 10,
  z: 3,
  props: { feedUrl: 'https://example.com/news.xml', speed: 'fast', font_family: 'serif', rotation: 2, preset: 'tpl-1', cache_seconds: 30 },
});
assert.strictEqual(converted.widget_type, 'webpage');
assert.strictEqual(converted.type, 'webpage');
assert.strictEqual(converted.props.web_type, 'rss');
assert.strictEqual(converted.props.feedUrl, 'https://example.com/news.xml');
assert.strictEqual(converted.props.speed, 'fast');
assert.strictEqual(converted.props.preset, 'tpl-1');
assert.strictEqual(converted.props.cache_seconds, 30);
assert.strictEqual(converted.x, 4);
assert.ok(!converted.props.url, 'conversion keeps the feed URL off props.url');

const editor = read('static/js/editor.js');
assert.ok(!editor.includes("{ type: 'news', icon: '📰', label: 'News Ticker' }"), 'layout palette no longer lists News Ticker');
assert.ok(editor.includes("ElementRegistry.convertNewsWidget"), 'editor converts leftover news widgets on load');

const index = read('static/index.html');
assert.ok(!index.includes('value="news"'), 'Widget Templates dropdown no longer offers News Ticker');
assert.ok(index.includes('Embed RSS/Atom feed'), 'Widget Templates dropdown offers Embed RSS/Atom feed');

const inspector = read('static/js/inspector-schema.js');
assert.ok(inspector.includes("['rss', 'RSS / Atom feed']"), 'Embed type selector includes RSS / Atom feed');

const player = read('static/js/player.js');
assert.ok(player.includes('ripleyIsRssEmbed'), 'player recognizes the RSS embed type');
assert.ok(player.includes("/news-template.html?preset="), 'RSS embeds can still use a custom template');
assert.ok(player.includes("/api/news/headlines?url="), 'RSS embeds still fetch cached headlines');
assert.ok(!/widget_type === 'webpage'[\s\S]{0,400}ripleyEmbedFrame\(p\.feedUrl/.test(player), 'player must not iframe the feed URL');

const playerBox = {
  console,
  Date,
  URLSearchParams,
  window: { location: { pathname: '/preview.html', search: '?preview=1', hash: '' }, matchMedia: () => ({ matches: false }) },
  location: { pathname: '/preview.html', search: '?preview=1', hash: '' },
  document: { documentElement: { dataset: {} }, querySelector: () => null, querySelectorAll: () => [], getElementById: () => null, addEventListener() {} },
};
vm.runInNewContext(player, playerBox, { filename: 'player.js' });
const renderer = playerBox.window.RipleyPreviewRenderer || { buildWidgetHTML: playerBox.buildWidgetHTML };
assert.ok(renderer && typeof renderer.buildWidgetHTML === 'function', 'preview renderer exports buildWidgetHTML');

const rssHtml = renderer.buildWidgetHTML({
  id: 'rss-1',
  widget_type: 'webpage',
  x: 0, y: 80, w: 100, h: 12, z: 1,
  props: { web_type: 'rss', feedUrl: 'https://feeds.example/rss.xml', speed: 'slow' },
});
assert.ok(rssHtml.includes('ripley-news-ticker'), 'RSS embed renders the ticker');
assert.ok(!rssHtml.includes('https://feeds.example/rss.xml'), 'RSS embed HTML does not iframe or print the feed URL');
assert.ok(!/<iframe[^>]+feeds\.example/.test(rssHtml), 'RSS embed does not frame the feed');

const leftoverNews = renderer.buildWidgetHTML({
  id: 'news-1',
  widget_type: 'news',
  x: 0, y: 80, w: 100, h: 12, z: 1,
  props: { feedUrl: 'https://feeds.example/legacy.xml', speed: 'normal' },
});
assert.ok(leftoverNews.includes('ripley-news-ticker'), 'leftover news widgets still render as a ticker');
assert.ok(!leftoverNews.includes('https://feeds.example/legacy.xml'), 'leftover news widgets do not iframe the feed');

const templated = renderer.buildWidgetHTML({
  id: 'rss-tpl',
  widget_type: 'webpage',
  x: 0, y: 70, w: 100, h: 20, z: 1,
  props: { web_type: 'rss', feedUrl: 'https://feeds.example/rss.xml', preset: 'preset-1', cache_seconds: 45 },
});
assert.ok(templated.includes('/news-template.html?preset=preset-1'), 'templated RSS embed uses news-template.html');
assert.ok(templated.includes('cache=45'), 'templated RSS embed keeps cache seconds');

const pageHtml = renderer.buildWidgetHTML({
  id: 'page-1',
  widget_type: 'webpage',
  x: 0, y: 0, w: 40, h: 30, z: 1,
  props: { web_type: 'page', url: 'https://example.com/page' },
});
assert.ok(pageHtml.includes('https://example.com/page'), 'ordinary web page embeds still iframe the page URL');

const cached = read('player-client/scripts/screentra-player-renderer.py');
assert.ok(cached.includes("t==='news'||(t==='webpage'&&/^(rss|atom|rss_atom|rss-atom|feed)$/i.test(String(p.web_type||'')))"), 'cached renderer handles RSS embeds');
assert.ok(cached.includes('RSS / Atom feed'), 'cached renderer does not iframe an RSS feed URL');

const migration = read('migrations/postgres/0050_news_widget_to_embed_rss.sql');
assert.ok(migration.includes("web_type', 'rss'"));
assert.ok(migration.includes("widget_type = 'webpage'"));
assert.ok(migration.includes("WHERE lower(widget_type) = 'news'"));
assert.ok(!migration.includes("jsonb_build_object('url'"), 'migration does not copy the feed onto url');

console.log('embed-rss-feed.integration.js ok');
