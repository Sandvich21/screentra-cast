/*
 * Camera widget frame (Phase 5).  It never sees a camera URL, a credential or the player capability: the host page
 * hands it a short-lived media URL (`ScreentraWidget.mediaUrl(camera)`), bound to this client and camera.  The
 * frame only sets <img src> to that same-origin URL (MJPEG stream, or snapshots every `refresh_s` with mode=snapshot).
 */
(function () {
  'use strict';
  var W = window.ScreentraWidget;
  var img = document.getElementById('cam'), msg = document.getElementById('msg');
  var props = {}, timer = null, gen = 0, backoffMs = 0;

  function say(text) { msg.textContent = text; msg.hidden = false; img.hidden = true; }
  function clamp(v, lo, hi, d) { v = Number(v); return isFinite(v) ? Math.max(lo, Math.min(hi, Math.round(v))) : d; }
  function cameraId() { var c = String(props.camera || ''); return /^[a-z0-9][a-z0-9-]{0,39}$/.test(c) ? c : ''; }

  function connect() {
    var my = ++gen;
    if (timer) { clearTimeout(timer); timer = null; }
    var cam = cameraId();
    if (!cam) { say('No camera selected'); return; }
    var fit = ['cover', 'contain', 'fill'].indexOf(props.fit) >= 0 ? props.fit : 'cover';
    img.className = 'fit-' + fit;
    var retryBase = clamp(props.reconnect_seconds, 1, 60, 5) * 1000;
    function nextRetry() {
      backoffMs = backoffMs ? Math.min(backoffMs * 2, 60000) : retryBase;
      return backoffMs;
    }
    W.mediaUrl(cam).then(function (r) {
      if (my !== gen) return;
      var snapshot = props.mode === 'snapshot';
      var url = snapshot ? r.snapshot_url : r.url;
      if (typeof url !== 'string' || url.indexOf('/api/addons/screentra.camera/media/') !== 0) { say('Camera unavailable'); return; }
      img.onload = function () { if (my === gen) { backoffMs = 0; msg.hidden = true; img.hidden = false; } };
      img.onerror = function () { if (my === gen) { say('Camera offline, retrying…'); timer = setTimeout(connect, nextRetry()); } };
      img.src = url + (snapshot ? '&_=' + Date.now() : '');
      // Tickets are short-lived: renew before expiry (a new ticket = a new connection) and, in snapshot mode, refresh.
      var every = snapshot ? clamp(props.refresh_s, 1, 300, 10) * 1000 : Math.max(30, (Number(r.expires_in) || 300) - 30) * 1000;
      timer = setTimeout(connect, snapshot ? Math.min(every, (Number(r.expires_in) || 300) * 1000 - 5000) : every);
    }, function (e) {
      if (my !== gen) return;
      say(e && e.code === 'forbidden' ? 'This screen may not show this camera' : 'Camera unavailable');
      timer = setTimeout(connect, Math.max(nextRetry(), 15000));
    });
  }

  W.onInit(function (init) { props = init.props || {}; connect(); });
  W.onProps(function (p) { props = p || {}; connect(); });
  // The SDK only reports `ready` (and starts heartbeating) once the widget calls start(): without it the host's
  // watchdog reloads the frame forever and nothing is shown.
  W.onVisibility(function (visible) { if (!visible) { gen++; if (timer) clearTimeout(timer); img.removeAttribute('src'); } else connect(); });
  W.start();
})();
