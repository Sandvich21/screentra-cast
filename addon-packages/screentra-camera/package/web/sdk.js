/*
 * Reference client SDK for add-on widgets (host_api "1").  Package authors copy
 * this file into their widget (it is part of the signed package, not served by
 * the host).  The widget runs in a sandboxed null-origin iframe: it has no network,
 * no cookies or storage and no access to the parent page.  It can only exchange the
 * messages below with the host shell.
 *
 *   ScreentraWidget.onInit(function (init) { ... init.props, init.config, init.size ... });
 *   ScreentraWidget.getData('channel', {param: 'value'}).then(function (r) { r.payload, r.stale, r.at });
 *   var stop = ScreentraWidget.subscribe('channel', {param: 'value'}, 30, function (r) { ... });
 *   ScreentraWidget.onProps(fn); ScreentraWidget.onVisibility(fn); ScreentraWidget.onResize(fn);
 *   ScreentraWidget.log('info', 'text'); ScreentraWidget.resize(heightPx);
 *   ScreentraWidget.storageGet('key').then(function (value) { ... string or null ... });   (Phase 4)
 *   ScreentraWidget.storageSet('key', 'string value');      first-party public widgets only; per display
 *   ScreentraWidget.mediaUrl('camera-id').then(function (r) { r.url, r.snapshot_url, r.expires_in });   (Phase 5)
 *
 * Only channels declared in the package manifest (and granted) answer.
 */
(function (global) {
  'use strict';
  var parentWindow = global.parent;
  var seq = 0, pending = {}, subs = {};
  var handlers = { init: [], props: [], visibility: [], resize: [], kill: [] };
  var started = false;

  function post(type, id, payload) {
    var msg = { v: 1, type: type };
    if (id !== undefined) msg.id = id;
    if (payload !== undefined) msg.payload = payload;
    // The host's origin is unknown to a null-origin frame; '*' is the only possible target.
    parentWindow.postMessage(msg, '*');
  }

  function nextId() { seq += 1; return 'r' + seq; }

  function fire(list, arg) { list.slice().forEach(function (fn) { try { fn(arg); } catch (e) { /* widget bug: keep the bridge alive */ } }); }

  global.addEventListener('message', function (event) {
    if (event.source !== parentWindow) return;
    var m = event.data;
    if (!m || m.v !== 1 || typeof m.type !== 'string') return;
    var p = m.payload || {};
    if (m.type === 'init') fire(handlers.init, p);
    else if (m.type === 'props.update') fire(handlers.props, p.props || {});
    else if (m.type === 'visibility') fire(handlers.visibility, !!p.visible);
    else if (m.type === 'resize') fire(handlers.resize, p);
    else if (m.type === 'kill') fire(handlers.kill, p);
    else if (m.type === 'data.result' || m.type === 'data.error') {
      var waiter = pending[m.id];
      if (waiter) {
        if (m.type === 'data.result') { delete pending[m.id]; waiter.resolve(p); }
        else { delete pending[m.id]; waiter.reject(p); }
      }
      var sub = subs[m.id];
      if (sub && m.type === 'data.result') sub(p);
    } else if (m.type === 'media.result' || m.type === 'media.error') {
      var mw = pending[m.id];
      if (mw) { delete pending[m.id]; if (m.type === 'media.result') mw.resolve(p); else mw.reject(p); }
    } else if (m.type === 'storage.result') {
      var w = pending[m.id];
      if (w) { delete pending[m.id]; w.resolve(typeof p.value === 'string' ? p.value : null); }
    }
  });

  var api = {
    onInit: function (fn) { handlers.init.push(fn); },
    onProps: function (fn) { handlers.props.push(fn); },
    onVisibility: function (fn) { handlers.visibility.push(fn); },
    onResize: function (fn) { handlers.resize.push(fn); },
    onKill: function (fn) { handlers.kill.push(fn); },
    getData: function (channel, params) {
      return new Promise(function (resolve, reject) {
        var id = nextId();
        pending[id] = { resolve: resolve, reject: reject };
        post('data.get', id, { channel: channel, params: params || {} });
      });
    },
    subscribe: function (channel, params, everySeconds, fn) {
      var id = nextId();
      subs[id] = fn;
      post('data.subscribe', id, { channel: channel, params: params || {}, every_s: everySeconds });
      return function stop() { delete subs[id]; post('data.unsubscribe', id); };
    },
    storageGet: function (key) {
      return new Promise(function (resolve) {
        var id = nextId();
        pending[id] = { resolve: resolve, reject: function () { resolve(null); } };
        post('storage.get', id, { key: String(key) });
      });
    },
    // Phase 5 (screentra.camera only): a short-lived same-origin media URL for one camera; never a credential.
    mediaUrl: function (stream) {
      var id = nextId();
      return new Promise(function (resolve, reject) { pending[id] = { resolve: resolve, reject: reject }; post('media.url', id, { stream: String(stream) }); });
    },
    storageSet: function (key, value) { post('storage.set', undefined, { key: String(key), value: String(value) }); },
    log: function (level, msg) { post('log', undefined, { level: level, msg: String(msg).slice(0, 512) }); },
    resize: function (height) { post('resize', undefined, { height: height }); },
    start: function () {
      if (started) return;
      started = true;
      post('ready', undefined, { sdk: '1' });
      setInterval(function () { post('heartbeat'); }, 2000);
    }
  };
  global.ScreentraWidget = api;
})(window);
