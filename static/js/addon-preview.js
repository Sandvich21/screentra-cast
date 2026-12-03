// Phase 6: /addon-preview.html?addon=<id>&widget=<component>&props=<JSON> (the editor's widget previews; replaces the
// weather-only /weather.html compatibility page).  Only first-party add-ons answer a public descriptor.
(function () {
  'use strict';
  var q = new URLSearchParams(window.location.search);
  var addon = q.get('addon') || '';
  var widget = q.get('widget') || '';
  var slot = document.getElementById('addon-slot');
  function fail(text) {
    slot.replaceChildren(Object.assign(document.createElement('div'), { className: 'addon-widget-fallback', textContent: text }));
  }
  if (!/^[a-z0-9][a-z0-9._-]{0,63}$/.test(addon) || !/^[a-z0-9][a-z0-9_-]{0,63}$/.test(widget)) { fail('Unknown add-on widget'); return; }
  var props = {};
  try {
    var raw = q.get('props');
    if (raw && raw.length <= 65536) { var parsed = JSON.parse(raw); if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) props = parsed; }
  } catch (_) { /* default props */ }
  function fetchJson(url) {
    return fetch(url, { cache: 'no-store', credentials: 'omit' }).then(function (r) {
      return r.json().then(function (j) { return { status: r.status, json: j }; }, function () { return { status: r.status, json: null }; });
    });
  }
  window.ScreentraAddonWidgetHost.mountPublicWidget(slot, addon, widget, { props: props }, { fetchJson: fetchJson })
    .catch(function () { fail('Add-on widget unavailable'); });
})();
