/*
 * screentra.traffic widget frame (Phase 4).  Renders what the core's player rendered for a traffic widget before
 * traffic became an add-on:
 *   - a preset with `template_elements` -> the template engine (template-sdk.js), as the player did inline;
 *   - otherwise                         -> the default traffic card (card.js), as buildWidgetHTML did.
 * Data comes only from this add-on's `events` channel via the host shell (the player's ripleyLoadTrafficData read
 * /api/traffic/events); closure aging / manual blocking run here (traffic-runtime.js) with the display's state.
 * Template widgets refresh every 15 minutes like the player's data-widget refresh.
 */
(function () {
  'use strict';
  var W = window.ScreentraWidget;
  var REFRESH_MS = 15 * 60 * 1000;
  var props = {};
  var timer = null;
  var storageReady = null;
  var generation = 0;

  function isTemplate(p) { return Array.isArray(p.template_elements) && p.template_elements.length > 0; }

  // The player's ripleyLoadTrafficData (static/js/player.js @ phase3), reading the add-on channel.
  function load(p) {
    var lat = Number(p.lat || 0);
    var lon = Number(p.lon || 0);
    if (!lat || !lon) {
      p._traffic_data = { configured: false, events: [] };
      p._traffic_data_source = 'unavailable';
      return Promise.resolve(p._traffic_data);
    }
    var params = { lat: String(lat), lon: String(lon), radius_miles: String(p.radius_miles || 25) };
    return W.getData('events', params).then(function (result) {
      var data = result && result.payload;
      if (!data || typeof data !== 'object') throw new Error('traffic payload is missing');
      p._traffic_data = data;
      // traffic-runtime.js installs its helpers on its storage-backed root (storage.js), not on window.
      var R = window.ScreentraTrafficRuntimeRoot || window;
      if (typeof R.ripleyFilterTrafficEvents === 'function' && p._traffic_data.configured !== false && p._traffic_data.available !== false) {
        p._traffic_data.events = R.ripleyFilterTrafficEvents(p._traffic_data.events, p, p._traffic_widget_id);
      }
      p._traffic_data_source = p._traffic_data.configured ? 'live' : 'unconfigured';
    }, function (e) {
      W.log('warn', 'traffic provider unavailable: ' + (e && (e.code || e.message) || e));
      p._traffic_data = { configured: false, events: [], message: 'Traffic provider unavailable' };
      p._traffic_data_source = 'unavailable';
    }).then(function () { return p._traffic_data; });
  }

  function render() {
    if (isTemplate(props)) {
      var root = document.getElementById('tpl');
      root.innerHTML = ripleyTemplateElementsHTML(Object.assign({ _widget_type: 'traffic' }, props));
      ripleyFitTrafficTemplateText(root);
    } else {
      document.getElementById('app').innerHTML = ripleyTrafficCardHTML(props);
    }
  }

  function show(templateMode) {
    document.getElementById('app').hidden = templateMode;
    document.getElementById('tpl').hidden = !templateMode;
  }

  function start(nextProps) {
    props = Object.assign({}, nextProps || {});
    var mine = ++generation;
    if (Array.isArray(props._fonts) && typeof injectInstalledFonts === 'function') injectInstalledFonts(props._fonts);
    if (timer) clearInterval(timer);
    timer = null;
    show(isTemplate(props));
    // The player rendered only after the data arrived; so does the frame.
    var cycle = function () {
      return storageReady.then(function () { return load(props); }).then(function () { if (mine === generation) render(); });
    };
    cycle();
    if (isTemplate(props)) timer = setInterval(cycle, REFRESH_MS);
  }

  W.onInit(function (init) { start(init.props || {}); });
  W.onProps(function (p) { start(p || {}); });
  W.onKill(function () { if (timer) clearInterval(timer); timer = null; });
  W.start();
  // After `ready` (the host ignores anything earlier); `init` arrives asynchronously, after this.
  storageReady = window.ScreentraTrafficStorage.load();
})();
