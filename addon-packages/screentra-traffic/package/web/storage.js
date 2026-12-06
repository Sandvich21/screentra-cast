/*
 * A synchronous localStorage look-alike for traffic-runtime.js inside the sandboxed frame (Phase 4).  Reads are
 * served from memory (filled from the host shell before the first render, see widget.js); writes update memory
 * and are forwarded to the host shell, which keeps them in the display's own localStorage.
 */
(function (global) {
  'use strict';
  var values = Object.create(null);
  var storage = {
    getItem: function (key) { return Object.prototype.hasOwnProperty.call(values, key) ? values[key] : null; },
    setItem: function (key, value) {
      values[key] = String(value);
      try { global.ScreentraWidget.storageSet(key, values[key]); } catch (_) { /* host gone: memory only */ }
    }
  };
  global.ScreentraTrafficStorage = {
    // The key traffic-runtime.js uses; the host maps it to the player's existing key for this add-on.
    KEY: 'screentra-cast.traffic-closure-tracking.v1',
    load: function () {
      return global.ScreentraWidget.storageGet(this.KEY).then(function (value) {
        if (typeof value === 'string') values[global.ScreentraTrafficStorage.KEY] = value;
      }, function () {});
    }
  };
  global.ScreentraTrafficRuntimeRoot = { localStorage: storage };
})(window);
