/*
 * Screentra add-on widget host shell (host_api "1").
 *
 * Mounts a widget from a verified v2 add-on package in a
 *   <iframe sandbox="allow-scripts">            (opaque origin: no cookies, no DOM or
 *                                                storage access to this page, no top
 *                                                navigation, no popups, no forms)
 * and speaks to it only through a versioned, strictly validated postMessage bridge.
 * The widget has no network: data comes from the channels its signed manifest
 * declares, fetched by the server gateway, never by the widget.
 *
 * Everything the widget can send is untrusted input.  The bridge ignores messages
 * from any other window or a non-null origin, accepts only a fixed set of message
 * types with fixed shapes, caps size and rate, and unloads a widget that floods,
 * sends garbage, navigates its frame or goes silent.  The server re-validates every
 * request; nothing here is a security boundary on its own.
 *
 * Works in a browser (window.ScreentraAddonWidgetHost) and under node (module.exports)
 * with injected dependencies so it can be tested without a DOM.
 */
(function (root, factory) {
  if (typeof module === 'object' && module.exports) module.exports = factory();
  else root.ScreentraAddonWidgetHost = factory();
})(typeof self !== 'undefined' ? self : this, function () {
  'use strict';

  var HOST_API = '1';
  var LIMITS = {
    maxMessageBytes: 16 * 1024,       // widget -> host
    maxPayloadBytes: 1024 * 1024,     // host -> widget data payload (Phase 4: = the largest provider output_kb)
    messagesPerSecond: 20,            // sustained; burst = 2x
    logPerSecond: 5,
    maxLogChars: 512,
    maxParams: 8,
    maxParamChars: 256,
    maxInflight: 4,
    maxSubscriptions: 4,
    minEveryS: 5,
    maxEveryS: 3600,
    strikeLimit: 20,                  // strikes within strikeWindowMs unload the widget
    strikeWindowMs: 10000,
    readyTimeoutMs: 10000,
    heartbeatMs: 5000,
    maxReloads: 3,
    statusPollMs: 30000,
    maxHeight: 4096,
    maxStorageKeys: 16,               // Phase 4: per-display storage of first-party public widgets
    maxStorageValueChars: 12 * 1024
  };
  var WIDGET_TYPES = { 'ready': 1, 'heartbeat': 1, 'data.get': 1, 'data.subscribe': 1, 'data.unsubscribe': 1, 'resize': 1, 'log': 1, 'storage.get': 1, 'storage.set': 1, 'media.url': 1 };
  var ENVELOPE_KEYS = { v: 1, type: 1, id: 1, payload: 1 };
  var ID_RE = /^[A-Za-z0-9_.:-]{1,64}$/;
  var NAME_RE = /^[a-z][a-z0-9_-]{0,31}$/;
  var PARAM_RE = /^[a-z][a-z0-9_]{0,31}$/;
  var STORAGE_KEY_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/;
  // Keys the built-in widgets used before they became add-ons, so a display keeps its state (Phase 4).
  var LEGACY_STORAGE = { 'screentra.traffic': { 'screentra-cast.traffic-closure-tracking.v1': 'screentra-cast.traffic-closure-tracking.v1' } };
  var FRAME_URL_RE = /^\/addon-assets\/[a-z0-9][a-z0-9.-]{0,63}\/[0-9a-f]{64}\/[A-Za-z0-9._\/-]{1,200}$/;
  // The only sandbox tokens ever used.  There is deliberately no allow-same-origin,
  // allow-top-navigation, allow-popups, allow-forms, allow-modals or allow-downloads.
  var SANDBOX = 'allow-scripts';

  function isPlainObject(v) {
    if (v === null || typeof v !== 'object' || Array.isArray(v)) return false;
    var proto = Object.getPrototypeOf(v);
    return proto === Object.prototype || proto === null;
  }

  function jsonSize(v) {
    // Throws on cycles / BigInt; the caller treats a throw as malformed.
    return JSON.stringify(v).length;
  }

  function cleanText(s, max) {
    s = String(s);
    var out = '';
    for (var i = 0; i < s.length && out.length < max; i++) {
      var c = s.charCodeAt(i);
      out += (c < 32 || c === 127) ? ' ' : s.charAt(i);
    }
    return out;
  }

  /* ---------------------------------------------------------------- bridge -- */

  /**
   * Pure message validation + limits + dispatch for one widget.
   *   opts.channels  [{name, granted, params:[...], min_interval_s}]  (from the descriptor)
   *   opts.now()     ms clock
   *   opts.postToWidget(msg)   deliver a host -> widget message
   *   opts.requestData(channel, params) -> Promise<{payload, stale, at}>   (server gateway)
   *   opts.onLog(level, msg), opts.onKill(reason), opts.onReady(), opts.onHeartbeat(), opts.onResize(h)
   *   opts.timers {setTimeout, clearTimeout}
   *   opts.storage {get(key) -> string|null, set(key, value)}   (Phase 4; absent = storage.* answers nothing)
   */
  function createBridge(opts) {
    var now = opts.now || Date.now;
    var timers = opts.timers || { setTimeout: setTimeout, clearTimeout: clearTimeout };
    var channels = Object.create(null);
    (opts.channels || []).forEach(function (c) {
      if (c && NAME_RE.test(String(c.name))) channels[c.name] = c;
    });
    var state = {
      killed: false, ready: false,
      tokens: LIMITS.messagesPerSecond * 2, tokenAt: now(),
      logTokens: LIMITS.logPerSecond, logAt: now(),
      strikes: [], inflight: 0, subs: Object.create(null), subCount: 0, stats: { accepted: 0, dropped: 0, strikes: 0 }
    };
    var instance = {};

    function strike(weight, why) {
      state.stats.strikes += weight;
      var t = now();
      for (var i = 0; i < weight; i++) state.strikes.push(t);
      state.strikes = state.strikes.filter(function (s) { return t - s <= LIMITS.strikeWindowMs; });
      if (state.strikes.length >= LIMITS.strikeLimit) kill('misbehaving: ' + why);
    }

    function kill(reason) {
      if (state.killed) return;
      state.killed = true;
      Object.keys(state.subs).forEach(function (k) { timers.clearTimeout(state.subs[k].timer); });
      state.subs = Object.create(null);
      try { opts.postToWidget({ v: 1, type: 'kill', payload: { reason: 'unloaded' } }); } catch (e) { /* frame may be gone */ }
      if (opts.onKill) opts.onKill(reason);
    }

    function refill() {
      var t = now();
      var perMs = LIMITS.messagesPerSecond / 1000;
      state.tokens = Math.min(LIMITS.messagesPerSecond * 2, state.tokens + (t - state.tokenAt) * perMs);
      state.tokenAt = t;
      state.logTokens = Math.min(LIMITS.logPerSecond, state.logTokens + (t - state.logAt) * (LIMITS.logPerSecond / 1000));
      state.logAt = t;
    }

    function send(type, id, payload) {
      if (state.killed) return;
      var msg = { v: 1, type: type };
      if (id !== undefined) msg.id = id;
      if (payload !== undefined) msg.payload = payload;
      opts.postToWidget(msg);
    }

    function reply(id, channel, promise) {
      state.inflight++;
      var done = false;
      function finish() { if (!done) { done = true; state.inflight--; } }
      Promise.resolve(promise).then(function (result) {
        finish();
        if (state.killed) return;
        var size;
        try { size = jsonSize(result && result.payload); } catch (e) { size = Infinity; }
        if (!(size <= LIMITS.maxPayloadBytes)) {
          send('data.error', id, { channel: channel, code: 'too_large' });
          return;
        }
        send('data.result', id, { channel: channel, payload: result.payload, stale: !!result.stale, at: String(result.at || '') });
      }, function (err) {
        finish();
        if (state.killed) return;
        var status = err && err.status;
        // A gone / killed add-on unloads the widget instead of leaving a dead frame.
        if (status === 410 || status === 503) { kill('disabled'); return; }
        send('data.error', id, { channel: channel, code: String((err && err.code) || 'error').replace(/[^a-z_]/g, '').slice(0, 32) || 'error' });
      });
    }

    function checkParams(channel, params) {
      if (params === undefined) return {};
      if (!isPlainObject(params)) return null;
      var keys = Object.keys(params);
      if (keys.length > LIMITS.maxParams) return null;
      var out = {};
      for (var i = 0; i < keys.length; i++) {
        var k = keys[i], v = params[k];
        if (!PARAM_RE.test(k)) return null;
        if (channel.params && channel.params.indexOf(k) < 0) return null;
        if (typeof v === 'number') { if (!isFinite(v)) return null; v = String(v); }
        if (typeof v !== 'string' || v.length === 0 || v.length > LIMITS.maxParamChars) return null;
        out[k] = v;
      }
      return out;
    }

    function dataRequest(id, payload, subscribe) {
      if (!isPlainObject(payload) || typeof payload.channel !== 'string') return reject(id, 'bad_request');
      var extra = Object.keys(payload).filter(function (k) { return k !== 'channel' && k !== 'params' && k !== 'every_s'; });
      if (extra.length) return reject(id, 'bad_request');
      var channel = Object.prototype.hasOwnProperty.call(channels, payload.channel) ? channels[payload.channel] : null;
      if (!channel) { strike(2, 'undeclared channel'); return reject(id, 'unknown_channel'); }
      if (!channel.granted) return reject(id, 'not_granted');
      var params = checkParams(channel, payload.params);
      if (params === null) return reject(id, 'bad_params');
      if (state.inflight >= LIMITS.maxInflight) { strike(1, 'too many requests in flight'); return reject(id, 'busy'); }
      if (!subscribe) { reply(id, channel.name, opts.requestData(channel.name, params)); return; }
      var every = payload.every_s;
      var minEvery = Math.max(LIMITS.minEveryS, Number(channel.min_interval_s) || 0);
      if (typeof every !== 'number' || !isFinite(every) || every < minEvery || every > LIMITS.maxEveryS) return reject(id, 'bad_interval');
      if (Object.prototype.hasOwnProperty.call(state.subs, id)) return reject(id, 'duplicate_id');
      if (state.subCount >= LIMITS.maxSubscriptions) { strike(1, 'too many subscriptions'); return reject(id, 'too_many_subscriptions'); }
      var sub = { channel: channel.name, params: params, every: every, timer: null };
      state.subs[id] = sub; state.subCount++;
      var tick = function () {
        if (state.killed || state.subs[id] !== sub) return;
        reply(id, sub.channel, opts.requestData(sub.channel, sub.params));
        sub.timer = timers.setTimeout(tick, sub.every * 1000);
      };
      tick();
    }

    function reject(id, code) {
      send('data.error', id, { code: code });
    }

    /** Entry point for a `message` event from the widget's window. */
    function handle(data) {
      if (state.killed) return false;
      refill();
      if (state.tokens < 1) { state.stats.dropped++; strike(1, 'flooding'); return false; }
      state.tokens -= 1;
      var size;
      try {
        if (!isPlainObject(data)) throw new Error('shape');
        size = jsonSize(data);
      } catch (e) { state.stats.dropped++; strike(3, 'malformed'); return false; }
      if (size > LIMITS.maxMessageBytes) { state.stats.dropped++; strike(5, 'oversized'); return false; }
      var keys = Object.keys(data);
      for (var i = 0; i < keys.length; i++) if (!ENVELOPE_KEYS[keys[i]]) { state.stats.dropped++; strike(3, 'unknown field'); return false; }
      if (data.v !== 1 || typeof data.type !== 'string' || !Object.prototype.hasOwnProperty.call(WIDGET_TYPES, data.type)) {
        state.stats.dropped++; strike(3, 'unknown type'); return false;
      }
      if (data.id !== undefined && (typeof data.id !== 'string' || !ID_RE.test(data.id))) { state.stats.dropped++; strike(3, 'bad id'); return false; }
      if (data.payload !== undefined && !isPlainObject(data.payload)) { state.stats.dropped++; strike(3, 'bad payload'); return false; }
      var type = data.type, payload = data.payload;
      if (type !== 'ready' && !state.ready) { state.stats.dropped++; strike(2, 'message before ready'); return false; }
      state.stats.accepted++;
      switch (type) {
        case 'ready':
          if (state.ready) { strike(2, 'duplicate ready'); return false; }
          state.ready = true;
          if (opts.onReady) opts.onReady();
          return true;
        case 'heartbeat':
          if (opts.onHeartbeat) opts.onHeartbeat();
          return true;
        case 'log':
          if (!payload || typeof payload.msg !== 'string') { strike(1, 'bad log'); return false; }
          if (state.logTokens < 1) { state.stats.dropped++; return false; }
          state.logTokens -= 1;
          var level = ['debug', 'info', 'warn', 'error'].indexOf(payload.level) >= 0 ? payload.level : 'info';
          if (opts.onLog) opts.onLog(level, cleanText(payload.msg, LIMITS.maxLogChars));
          return true;
        case 'resize':
          var h = payload && payload.height;
          if (typeof h !== 'number' || !isFinite(h)) { strike(1, 'bad resize'); return false; }
          if (opts.onResize) opts.onResize(Math.max(0, Math.min(LIMITS.maxHeight, Math.round(h))));
          return true;
        case 'data.get':
        case 'data.subscribe':
          if (typeof data.id !== 'string') { strike(1, 'missing id'); return false; }
          dataRequest(data.id, payload, type === 'data.subscribe');
          return true;
        case 'media.url':
          // Phase 5: only a host that wired `opts.mediaUrl` (the camera add-on in a player) answers; the URL is a
          // ticket bound to this client and camera, so the frame never holds the capability or a credential.
          var stream = typeof payload.stream === 'string' && /^[a-z0-9][a-z0-9-]{0,39}$/.test(payload.stream) ? payload.stream : '';
          if (!opts.mediaUrl || !stream) { send('media.error', data.id, { code: 'unavailable' }); break; }
          Promise.resolve(opts.mediaUrl(stream)).then(function (r) {
            if (r && typeof r.url === 'string') send('media.result', data.id, { url: r.url, snapshot_url: r.snapshot_url, expires_in: r.expires_in });
            else send('media.error', data.id, { code: (r && r.code) || 'unavailable' });
          }, function () { send('media.error', data.id, { code: 'unavailable' }); });
          break;
        case 'storage.get':
          if (typeof data.id !== 'string' || !payload || typeof payload.key !== 'string' || !STORAGE_KEY_RE.test(payload.key)) { strike(1, 'bad storage request'); return false; }
          send('storage.result', data.id, { key: payload.key, value: opts.storage ? opts.storage.get(payload.key) : null });
          return true;
        case 'storage.set':
          if (!payload || typeof payload.key !== 'string' || !STORAGE_KEY_RE.test(payload.key) || typeof payload.value !== 'string') { strike(1, 'bad storage request'); return false; }
          if (!opts.storage || payload.value.length > LIMITS.maxStorageValueChars) return false;
          opts.storage.set(payload.key, payload.value);
          return true;
        case 'data.unsubscribe':
          if (typeof data.id === 'string' && Object.prototype.hasOwnProperty.call(state.subs, data.id)) {
            timers.clearTimeout(state.subs[data.id].timer);
            delete state.subs[data.id]; state.subCount--;
          }
          return true;
      }
      return false;
    }

    instance.handle = handle;
    instance.kill = kill;
    instance.send = send;
    instance.state = state;
    instance.isReady = function () { return state.ready; };
    return instance;
  }

  /* ----------------------------------------------------------------- mount -- */

  function validFrameUrl(url, descriptor) {
    if (typeof url !== 'string' || !FRAME_URL_RE.test(url) || url.indexOf('..') >= 0 || url.indexOf('//') >= 0) return false;
    var prefix = '/addon-assets/' + descriptor.id + '/' + descriptor.digest + '/';
    return url.indexOf(prefix) === 0;
  }

  /**
   * Phase 4: a first-party public widget's per-display storage, kept in the host page's localStorage under
   * `screentra-addon:<id>:<key>` (or the legacy key the built-in widget used).  At most maxStorageKeys keys.
   */
  function displayStorage(win, addonId) {
    var legacy = LEGACY_STORAGE[addonId] || {};
    var used = Object.create(null), count = 0;
    function storageKey(key) { return Object.prototype.hasOwnProperty.call(legacy, key) ? legacy[key] : 'screentra-addon:' + addonId + ':' + key; }
    function ls() { try { return win.localStorage || null; } catch (e) { return null; } }
    return {
      get: function (key) { var s = ls(); try { return s ? s.getItem(storageKey(key)) : null; } catch (e) { return null; } },
      set: function (key, value) {
        if (!used[key]) { if (count >= LIMITS.maxStorageKeys) return; used[key] = true; count++; }
        var s = ls();
        try { if (s) s.setItem(storageKey(key), value); } catch (e) { /* full or private mode: the widget keeps memory state */ }
      }
    };
  }

  /** Channel override, then add-on default.  Empty string = older server omitted the field. */
  function resolvePlayerCache(descriptor, channelName) {
    var channels = (descriptor && descriptor.channels) || [];
    var channel = null;
    for (var i = 0; i < channels.length; i++) {
      if (channels[i] && channels[i].name === channelName) { channel = channels[i]; break; }
    }
    var value = (channel && channel.player_cache) || (descriptor && descriptor.player_cache) || '';
    return value === 'cacheable' || value === 'live-only' ? value : '';
  }

  function localStorageOf(win) {
    try { return win.localStorage || null; } catch (e) { return null; }
  }

  function readDataCache(win, key) {
    try {
      var st = localStorageOf(win);
      var cached = st && JSON.parse(st.getItem(key) || 'null');
      return cached && cached.payload !== undefined ? cached : null;
    } catch (e) { return null; }
  }

  /** Persist a successful answer.  Bounded, and quota errors drop older add-on data keys then retry once. */
  function writeDataCache(win, key, payload, at) {
    var st = localStorageOf(win);
    if (!st) return;
    var text;
    try { text = JSON.stringify({ payload: payload, at: at || new Date().toISOString(), saved: Date.now() }); }
    catch (e) { return; }
    if (text.length > 512 * 1024) return;
    try { st.setItem(key, text); return; } catch (e) { /* quota or private mode */ }
    try {
      var doomed = [];
      for (var i = 0; i < st.length; i++) {
        var k = st.key(i);
        if (k && k.indexOf('screentra-addon-data:') === 0 && k !== key) doomed.push(k);
      }
      for (var j = 0; j < doomed.length; j++) { try { st.removeItem(doomed[j]); } catch (e2) { /* ignore */ } }
      st.setItem(key, text);
    } catch (e3) { /* still full: keep going without a cache */ }
  }

  function clearDataCache(win, key) {
    try { var st = localStorageOf(win); if (st) st.removeItem(key); } catch (e) { /* ignore */ }
  }

  function isTransientFailure(err) {
    if (!err || !err.status) return true;
    var s = err.status;
    return s === 304 || s === 408 || s === 425 || s === 429 || (s >= 500 && s !== 503);
  }

  function isConnectivityLoss(err) {
    return !err || !err.status || err.status === 502 || err.status === 504;
  }

  /**
   * Mount one widget component.  deps (all optional in a browser):
   *   document, window, fetchJson(url) -> Promise<{status, json}>, now, timers, onEvent(name, detail)
   * Returns {bridge, iframe, destroy(reason), degraded()}.
   */
  function mountWidget(container, descriptor, componentId, options, deps) {
    options = options || {}; deps = deps || {};
    var doc = deps.document || document;
    var win = deps.window || window;
    var now = deps.now || Date.now;
    var timers = deps.timers || { setTimeout: setTimeout.bind(null), clearTimeout: clearTimeout.bind(null), setInterval: setInterval.bind(null), clearInterval: clearInterval.bind(null) };
    var emit = deps.onEvent || function () {};
    var fetchJson = deps.fetchJson;

    if (!descriptor || descriptor.host_api !== HOST_API) throw new Error('unsupported host API');
    var component = (descriptor.components || []).filter(function (c) { return c && c.id === componentId; })[0];
    if (!component || !validFrameUrl(component.frame_url, descriptor)) throw new Error('invalid widget component');

    var iframe = null, bridge = null, listener = null;
    var loads = 0, reloads = 0, destroyed = false, degraded = false;
    var readyTimer = null, beatTimer = null, pollTimer = null, lastBeat = 0, beatSeen = false;

    function placeholder(text) {
      var el = doc.createElement('div');
      el.setAttribute('class', 'addon-widget-fallback');
      el.setAttribute('data-addon-id', descriptor.id);
      el.textContent = text;
      container.appendChild(el);
    }

    var staleMarker = null;
    function setStaleMarker(visible) {
      if (!visible) {
        if (staleMarker && staleMarker.remove) staleMarker.remove();
        staleMarker = null;
        return;
      }
      if (staleMarker) return;
      staleMarker = doc.createElement('div');
      staleMarker.setAttribute('class', 'addon-widget-stale');
      staleMarker.setAttribute('data-addon-id', descriptor.id);
      staleMarker.setAttribute('data-addon-stale', '1');
      staleMarker.setAttribute('role', 'status');
      staleMarker.textContent = 'Live data unavailable';
      container.appendChild(staleMarker);
    }

    function clearWatch() {
      if (readyTimer) timers.clearTimeout(readyTimer);
      if (beatTimer) timers.clearInterval(beatTimer);
      readyTimer = beatTimer = null;
    }

    function teardownFrame() {
      clearWatch();
      if (listener) { win.removeEventListener('message', listener, false); listener = null; }
      if (iframe) {
        try { iframe.setAttribute('src', 'about:blank'); } catch (e) { /* ignore */ }
        if (iframe.remove) iframe.remove();
        iframe = null;
      }
      bridge = null;
    }

    function destroy(reason, fallbackText) {
      if (destroyed) return;
      destroyed = true;
      if (pollTimer) timers.clearInterval(pollTimer);
      var b = bridge;
      if (b && !b.state.killed) { try { b.kill(reason); } catch (e) { /* ignore */ } }
      teardownFrame();
      setStaleMarker(false);
      placeholder(fallbackText || 'Widget unavailable');
      emit('unloaded', { reason: reason });
    }

    function watchdogFail(why) {
      clearWatch();
      if (destroyed) return;
      if (reloads >= LIMITS.maxReloads) { degraded = true; emit('degraded', { reason: why }); destroy('degraded: ' + why, 'Widget unavailable'); return; }
      reloads++;
      emit('reload', { reason: why, count: reloads });
      start();
    }

    function start() {
      teardownFrame();
      beatSeen = false;
      var nextBridge = createBridge({
        channels: descriptor.channels,
        now: now,
        timers: timers,
        postToWidget: function (msg) {
          if (iframe && iframe.contentWindow) iframe.contentWindow.postMessage(msg, '*'); // opaque origin: '*' is the only target
        },
        requestData: function (channel, params) {
          if (!fetchJson) return Promise.reject({ code: 'no_transport' });
          var q = Object.keys(params).map(function (k) { return encodeURIComponent(k) + '=' + encodeURIComponent(params[k]); }).join('&');
          // `options.public` (Phase 3): players without a session read a first-party add-on's public channels.
          var url = '/api/addons/' + encodeURIComponent(descriptor.id) + (options.public ? '/public/' : '/data/') + encodeURIComponent(channel) + (q ? '?' + q : '');
          // 0.1.13 offline-first: remember the last good answer per channel+params in the host page's storage.
          // `player_cache` (Phase 2): cacheable answers may be reused offline, on a transient error, or on 304;
          // live-only answers are never served from that cache.  Older descriptors omit the field and keep the
          // previous offline fallback (cached answer marked stale).
          var cacheKey = 'screentra-addon-data:' + descriptor.id + ':' + channel + '?' + q;
          var policy = resolvePlayerCache(descriptor, channel);
          var liveOnly = policy === 'live-only';
          var cacheable = policy === 'cacheable';
          function serveCached(markStale) {
            var cached = readDataCache(win, cacheKey);
            if (!cached) return null;
            return { payload: cached.payload, stale: !!markStale, offline: !!markStale, at: String(cached.at || '') };
          }
          return fetchJson(url).then(function (res) {
            if (res.status === 304) {
              if (liveOnly) {
                setStaleMarker(true);
                var unchanged = new Error('gateway'); unchanged.status = 304; unchanged.code = 'not_modified'; throw unchanged;
              }
              var reused = serveCached(!cacheable);
              if (reused) { setStaleMarker(false); return reused; }
              var miss = new Error('gateway'); miss.status = 304; miss.code = 'not_modified'; throw miss;
            }
            if (res.status >= 200 && res.status < 300 && res.json) {
              if (liveOnly) clearDataCache(win, cacheKey);
              else writeDataCache(win, cacheKey, res.json.payload, res.json.at);
              setStaleMarker(false);
              return res.json;
            }
            var e = new Error('gateway'); e.status = res.status; e.code = res.json && res.json.error; throw e;
          }).catch(function (err) {
            if (liveOnly) {
              if (isConnectivityLoss(err) || (err && err.status === 304)) setStaleMarker(true);
              throw err;
            }
            var allowCache = cacheable ? isTransientFailure(err) : isConnectivityLoss(err);
            var cached = allowCache ? serveCached(cacheable ? false : true) : null;
            if (cached) { setStaleMarker(false); return cached; }
            throw err;
          });
        },
        onLog: function (level, msg) { emit('log', { level: level, msg: msg }); },
        onResize: function (h) { if (iframe && options.autoHeight) iframe.setAttribute('style', frameStyle(h)); emit('resize', { height: h }); },
        // Heartbeats only feed the watchdog; surfacing every one would flood the event log, so the host reports just the
        // first heartbeat of each load (proof the widget's SDK loop is running).  A widget that never beats is reloaded
        // by the watchdog ('reload' / 'degraded' events carry reason 'no heartbeat').
        onHeartbeat: function () {
          lastBeat = now();
          if (!beatSeen) { beatSeen = true; emit('heartbeat', { first: true }); }
        },
        onReady: function () {
          if (readyTimer) { timers.clearTimeout(readyTimer); readyTimer = null; }
          lastBeat = now();
          beatTimer = timers.setInterval(function () {
            if (now() - lastBeat > LIMITS.heartbeatMs) watchdogFail('no heartbeat');
          }, 1000);
          nextBridge.send('init', undefined, {
            host_api: HOST_API, component: componentId, props: options.props || {}, config: options.config || {},
            size: options.size || { w: 0, h: 0 }, theme: options.theme || 'dark', locale: options.locale || 'en'
          });
          emit('ready', {});
          emit('init', { component: componentId });   // `init` is host -> widget (never a widget message): report that it was sent
        },
        onKill: function (reason) { destroy(reason, 'Widget unavailable'); },
        storage: options.public ? displayStorage(win, descriptor.id) : null,
        mediaUrl: descriptor.id === 'screentra.camera' && deps.mediaTicket ? function (stream) { return deps.mediaTicket(descriptor.id, stream); } : null
      });
      bridge = nextBridge;
      iframe = doc.createElement('iframe');
      iframe.setAttribute('sandbox', SANDBOX);
      iframe.setAttribute('referrerpolicy', 'no-referrer');
      iframe.setAttribute('allow', '');                 // no camera/microphone/geolocation/... ever
      iframe.setAttribute('loading', 'eager');
      iframe.setAttribute('title', String(descriptor.name || descriptor.id).slice(0, 80));
      iframe.setAttribute('style', frameStyle());
      iframe.setAttribute('data-addon-id', descriptor.id);
      loads = 0;
      iframe.addEventListener('load', function () {
        loads++;
        // The frame loaded once for its document.  Any further load means the widget
        // navigated its own frame (location=, meta refresh, link click): unload it.
        if (loads > 1) destroy('navigation attempt', 'Widget unavailable');
      });
      listener = function (event) {
        if (!iframe || !iframe.contentWindow || event.source !== iframe.contentWindow) return; // someone else's message
        if (event.origin !== 'null') { bridge && bridge.kill('unexpected origin'); return; }  // a sandboxed frame is always "null"
        bridge && bridge.handle(event.data);
      };
      win.addEventListener('message', listener, false);
      iframe.setAttribute('src', component.frame_url);
      container.appendChild(iframe);
      readyTimer = timers.setTimeout(function () { watchdogFail('no ready'); }, LIMITS.readyTimeoutMs);
    }

    function frameStyle(h) {
      return 'border:0;width:100%;height:' + (h ? Math.min(h, LIMITS.maxHeight) + 'px' : '100%') + ';display:block;background:transparent;';
    }

    // Kill switch: re-read the descriptor; gone, disabled, revoked or globally switched off => unload.
    if (fetchJson && options.pollStatus !== false) {
      pollTimer = timers.setInterval(function () {
        fetchJson('/api/addons/' + encodeURIComponent(descriptor.id) + (options.public ? '/public' : '/widget')).then(function (res) {
          if (destroyed) return;
          if (res.status === 404 || res.status === 410 || res.status === 503) destroy('disabled', 'Widget unavailable');
          else if (res.status === 200 && res.json && res.json.digest !== descriptor.digest) destroy('updated', 'Widget updated');
        }, function () { /* offline: keep running on what is cached */ });
      }, options.statusPollMs || LIMITS.statusPollMs);
    }

    start();
    return {
      get bridge() { return bridge; },
      get iframe() { return iframe; },
      destroy: function (reason) { destroy(reason || 'unmounted', 'Widget unavailable'); },
      degraded: function () { return degraded; },
      destroyed: function () { return destroyed; },
      update: function (props) { if (bridge && bridge.isReady()) bridge.send('props.update', undefined, { props: props || {} }); },
      visibility: function (visible) { if (bridge && bridge.isReady()) bridge.send('visibility', undefined, { visible: !!visible }); }
    };
  }

  /**
   * Phase 3: mount a first-party add-on's widget from its *public* descriptor (`/api/addons/{id}/public`), for
   * players and previews that have no session.  Resolves to the mountWidget handle; rejects when the add-on is
   * not installed, not first-party or has no public channels.  `deps.fetchJson` is required.
   */
  function mountPublicWidget(container, addonId, componentId, options, deps) {
    deps = deps || {};
    if (!deps.fetchJson) return Promise.reject(new Error('no transport'));
    return deps.fetchJson('/api/addons/' + encodeURIComponent(addonId) + '/public').then(function (res) {
      if (res.status !== 200 || !isPlainObject(res.json) || res.json.id !== addonId) throw new Error('add-on unavailable (' + res.status + ')');
      var opts = {};
      Object.keys(options || {}).forEach(function (k) { opts[k] = options[k]; });
      opts.public = true;
      return mountWidget(container, res.json, componentId, opts, deps);
    });
  }

  return {
    HOST_API: HOST_API, LIMITS: LIMITS, SANDBOX: SANDBOX,
    createBridge: createBridge, mountWidget: mountWidget, mountPublicWidget: mountPublicWidget,
    _validFrameUrl: validFrameUrl, _isPlainObject: isPlainObject, _resolvePlayerCache: resolvePlayerCache
  };
});
