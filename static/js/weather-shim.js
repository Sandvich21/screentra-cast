// Phase 3 compatibility for /weather.html?lat=..&lon=..&template=.. (the editor's template preview and any
// old bookmark): the classic weather templates now live in the screentra.weather add-on's frame.  Maps the
// old query parameters to that widget's props and mounts it from the add-on's public descriptor.
(function () {
  'use strict';
  var q = new URLSearchParams(window.location.search);
  var props = { _widget_type: 'weather' };
  function num(name) { var v = parseFloat(q.get(name)); return Number.isFinite(v) ? v : 0; }
  props.lat = num('lat');
  props.lon = num('lon');
  ['template', 'color', 'accent', 'location', 'unit', 'font_family', 'bg_color', 'text_outline_color'].forEach(function (k) {
    if (q.has(k)) props[k] = q.get(k);
  });
  if (q.has('bg_opacity')) props.bg_opacity = q.get('bg_opacity');
  if (q.has('text_outline_width')) props.text_outline_width = q.get('text_outline_width');
  props.weather_morning_icon = q.get('morning_split') === 'true' ? 'split' : 'off';
  try { if (q.get('icons')) props.custom_icons = JSON.parse(q.get('icons')) || {}; } catch (_) { /* ignore */ }
  function fetchJson(url) {
    return fetch(url, { cache: 'no-store', credentials: 'omit' }).then(function (r) {
      return r.json().then(function (j) { return { status: r.status, json: j }; }, function () { return { status: r.status, json: null }; });
    });
  }
  var slot = document.getElementById('weather-slot');
  window.ScreentraAddonWidgetHost.mountPublicWidget(slot, 'screentra.weather', 'forecast', { props: props }, { fetchJson: fetchJson })
    .catch(function () {
      slot.replaceChildren(Object.assign(document.createElement('div'), { className: 'addon-widget-fallback', textContent: 'Weather add-on unavailable' }));
    });
})();
