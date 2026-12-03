/*
 * screentra.weather widget frame (Phase 3).  Renders what the core's player rendered for a weather widget
 * before weather became an add-on:
 *   - a preset with `template_elements`  -> the template engine (template-sdk.js), as the player did inline;
 *   - otherwise a classic template        -> classic.js, as the /weather.html iframe did.
 * Data comes only from this add-on's `forecast` channel via the host shell; the frame has no network.
 * Refreshes every 15 minutes like the player's data-widget refresh (the gateway caches for 5 minutes).
 */
(function () {
  'use strict';
  var W = window.ScreentraWidget;
  var REFRESH_MS = 15 * 60 * 1000;
  var props = {};
  var timer = null;

  function isTemplate(p) { return Array.isArray(p.template_elements) && p.template_elements.length > 0; }

  function classicParams(p) {
    // Same query the player built for /weather.html (static/js/player.js before Phase 3).
    var q = new URLSearchParams();
    q.set('lat', String(ripleyNumber(p.lat, 0, -90, 90)));
    q.set('lon', String(ripleyNumber(p.lon, 0, -180, 180)));
    q.set('template', p.template || '3day');
    q.set('color', p.color || '#ffffff');
    q.set('accent', p.accent || p.accent_color || '#4a90d9');
    q.set('location', p.weather_location || p.location || '');
    q.set('unit', p.unit || 'F');
    q.set('morning_split', p.weather_morning_icon === 'split' ? 'true' : 'false');
    if (p.font_family || p.fontFamily) q.set('font_family', p.font_family || p.fontFamily);
    if (p.bg_color) q.set('bg_color', p.bg_color);
    if (p.bg_opacity !== undefined) q.set('bg_opacity', String(p.bg_opacity));
    if (p.text_outline_color) q.set('text_outline_color', p.text_outline_color);
    if (p.text_outline_width !== undefined) q.set('text_outline_width', String(p.text_outline_width));
    if (p.custom_icons) q.set('icons', JSON.stringify(p.custom_icons));
    return q;
  }

  // The player's ripleyLoadWeatherData, reading the add-on channel instead of /api/weather/forecast.
  function loadTemplateData(p) {
    var lat = Number(p.lat || 0), lon = Number(p.lon || 0);
    if (!lat || !lon) {
      p._weather_data = ripleySampleWeatherData();
      p._weather_data_source = 'sample';
      return Promise.resolve();
    }
    return W.getData('forecast', { lat: lat.toFixed(4), lon: lon.toFixed(4) }).then(function (result) {
      var data = result && result.payload;
      if (!data || !data.daily) throw new Error('weather payload is missing');
      if (result.stale && data.weather_meta) {
        data.weather_meta = Object.assign({}, data.weather_meta, { stale: true, stale_reason: 'NOAA/NWS provider unavailable; showing cached weather' });
      }
      p._weather_data = data;
      p._weather_data_source = 'live';
    }, function (e) {
      W.log('warn', 'weather provider unavailable: ' + (e && (e.code || e.message) || e));
      if (p._weather_data && p._weather_data_source !== 'sample' && p._weather_data_source !== 'unavailable') {
        p._weather_data = JSON.parse(JSON.stringify(p._weather_data));
        p._weather_data.weather_meta = Object.assign({}, p._weather_data.weather_meta, {
          stale: true,
          stale_reason: 'Weather provider unavailable; showing last successful reading'
        });
        p._weather_data_source = 'last_known_good';
      } else {
        p._weather_data = ripleyUnavailableWeatherData();
        p._weather_data_source = 'unavailable';
      }
    });
  }

  function renderTemplate() {
    var root = document.getElementById('tpl');
    root.innerHTML = ripleyTemplateElementsHTML(Object.assign({ _widget_type: 'weather' }, props));
    if (typeof ripleyFitTrafficTemplateText === 'function') ripleyFitTrafficTemplateText(root);
  }

  function show(templateMode) {
    // style.css gives #app `display:flex`, which would override the `hidden` attribute.
    document.getElementById('app').style.display = templateMode ? 'none' : '';
    document.getElementById('tpl').hidden = !templateMode;
  }

  function start(nextProps) {
    var previous = props;
    props = Object.assign({}, nextProps || {});
    // Keep the last reading across a props update so a provider outage does not blank the widget.
    if (previous._weather_data && previous.lat === props.lat && previous.lon === props.lon) {
      props._weather_data = previous._weather_data;
      props._weather_data_source = previous._weather_data_source;
    }
    if (Array.isArray(props._fonts) && typeof injectInstalledFonts === 'function') injectInstalledFonts(props._fonts);
    if (timer) clearInterval(timer);
    if (isTemplate(props)) {
      show(true);
      if (!props._weather_data) renderTemplate(); // first paint: the player also drew before the data arrived
      loadTemplateData(props).then(renderTemplate);
      timer = setInterval(function () { loadTemplateData(props).then(renderTemplate); }, REFRESH_MS);
    } else {
      show(false);
      window.ScreentraWeatherClassicParams = classicParams(props);
      window.ScreentraWeatherClassic.init();
      timer = setInterval(function () {
        if (!window.ScreentraWeatherClassic.isSample()) window.ScreentraWeatherClassic.refresh();
      }, REFRESH_MS);
    }
  }

  W.onInit(function (init) { start(init.props || {}); });
  W.onProps(function (p) { start(p || {}); });
  W.onKill(function () { if (timer) clearInterval(timer); timer = null; });
  W.start();
})();
