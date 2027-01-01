// Cached/offline players load only player.js, so keep the Data-table date formatter here too.
if (typeof DataTableDateTime === 'undefined') {
/* Display-only date/time formatting for Data-table widgets.
 * Stored ISO-8601 values are never rewritten; this only formats cell text. */
(function (root) {
  'use strict';

  const SAMPLE_DATETIME = '2026-12-23T12:35:06.37+00:00';
  const SAMPLE_DATE = '2026-12-23';
  const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
  const PRESETS = [
    ['raw', 'As stored (ISO)'],
    ['short_datetime', 'Date & 12-hour time'],
    ['short_datetime_sec', 'Date & 12-hour time with seconds'],
    ['medium_datetime', 'Month name, date & 12-hour time'],
    ['month_day_time', 'Short date & time'],
    ['datetime_24', 'Date & 24-hour time'],
    ['date_only', 'Date only'],
    ['date_iso', 'ISO date only'],
    ['time_12', '12-hour time only'],
    ['time_12_sec', '12-hour time with seconds'],
    ['time_24', '24-hour time only'],
    ['custom', 'Custom pattern'],
  ];
  const PRESET_IDS = PRESETS.map((item) => item[0]);
  const TOKENS = ['YYYY', 'YY', 'MMM', 'MM', 'M', 'DD', 'D', 'HH', 'H', 'hh', 'h', 'mm', 'ss', 'A', 'a'];

  function pad(n, width) {
    const s = String(Math.abs(Number(n) || 0));
    return s.length >= width ? s : ('0000' + s).slice(-width);
  }

  function validYmd(y, m, d) {
    if (!(y >= 1 && m >= 1 && m <= 12 && d >= 1 && d <= 31)) return false;
    const dt = new Date(Date.UTC(y, m - 1, d));
    return dt.getUTCFullYear() === y && dt.getUTCMonth() === m - 1 && dt.getUTCDate() === d;
  }

  function parseStored(value) {
    if (value == null) return { empty: true, raw: '' };
    const raw = String(value);
    const s = raw.trim();
    if (!s) return { empty: true, raw: raw };
    const dateOnly = /^(\d{4})-(\d{2})-(\d{2})$/.exec(s);
    if (dateOnly) {
      const y = Number(dateOnly[1]);
      const m = Number(dateOnly[2]);
      const d = Number(dateOnly[3]);
      if (!validYmd(y, m, d)) return { invalid: true, raw: raw };
      return { kind: 'date', y: y, m: m, d: d, raw: raw };
    }
    if (!/^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?$/.test(s)) {
      return { invalid: true, raw: raw };
    }
    const normalized = s.indexOf(' ') === 10 ? s.replace(' ', 'T') : s;
    const ms = Date.parse(normalized);
    if (!Number.isFinite(ms)) return { invalid: true, raw: raw };
    return { kind: 'datetime', instant: new Date(ms), raw: raw };
  }

  function resolveTimeZone(tz, serverTimeZone) {
    const mode = String(tz || 'local').toLowerCase();
    if (mode === 'utc') return 'UTC';
    if (mode === 'server') {
      const candidate = String(serverTimeZone || '').trim();
      if (candidate) {
        try {
          new Intl.DateTimeFormat('en-US', { timeZone: candidate }).format();
          return candidate;
        } catch (_) {}
      }
    }
    return undefined;
  }

  function partsFromDate(parsed, timeZone) {
    if (!parsed || parsed.empty || parsed.invalid) return null;
    if (parsed.kind === 'date') {
      return {
        year: parsed.y, month: parsed.m, day: parsed.d,
        hour24: 0, minute: 0, second: 0, dateOnly: true,
      };
    }
    const opts = {
      year: 'numeric', month: '2-digit', day: '2-digit',
      hour: '2-digit', minute: '2-digit', second: '2-digit',
      hourCycle: 'h23',
    };
    if (timeZone) opts.timeZone = timeZone;
    let bag;
    try {
      bag = new Intl.DateTimeFormat('en-US', opts).formatToParts(parsed.instant)
        .reduce((out, part) => { out[part.type] = part.value; return out; }, {});
    } catch (_) {
      return null;
    }
    const year = Number(bag.year);
    const month = Number(bag.month);
    const day = Number(bag.day);
    let hour24 = Number(bag.hour);
    if (hour24 === 24) hour24 = 0;
    const minute = Number(bag.minute);
    const second = Number(bag.second);
    if (![year, month, day, hour24, minute, second].every(Number.isFinite)) return null;
    return { year: year, month: month, day: day, hour24: hour24, minute: minute, second: second, dateOnly: false };
  }

  function hour12(hour24) {
    const h = hour24 % 12;
    return h === 0 ? 12 : h;
  }

  function ampm(hour24, upper) {
    const text = hour24 < 12 ? 'am' : 'pm';
    return upper ? text.toUpperCase() : text;
  }

  function applyPreset(preset, parts) {
    const month = parts.month;
    const day = parts.day;
    const year = parts.year;
    const h12 = hour12(parts.hour24);
    const mm = pad(parts.minute, 2);
    const ss = pad(parts.second, 2);
    const ap = ampm(parts.hour24, true);
    switch (preset) {
      case 'short_datetime':
        return pad(month, 2) + '/' + pad(day, 2) + '/' + year + ' ' + h12 + ':' + mm + ' ' + ap;
      case 'short_datetime_sec':
        return pad(month, 2) + '/' + pad(day, 2) + '/' + year + ' ' + h12 + ':' + mm + ':' + ss + ' ' + ap;
      case 'medium_datetime':
        return MONTHS[month - 1] + ' ' + day + ', ' + year + ' ' + h12 + ':' + mm + ' ' + ap;
      case 'month_day_time':
        return MONTHS[month - 1] + ' ' + day + ', ' + h12 + ':' + mm + ' ' + ap;
      case 'datetime_24':
        return year + '-' + pad(month, 2) + '-' + pad(day, 2) + ' ' + pad(parts.hour24, 2) + ':' + mm;
      case 'date_only':
        return pad(month, 2) + '/' + pad(day, 2) + '/' + year;
      case 'date_iso':
        return year + '-' + pad(month, 2) + '-' + pad(day, 2);
      case 'time_12':
        return h12 + ':' + mm + ' ' + ap;
      case 'time_12_sec':
        return h12 + ':' + mm + ':' + ss + ' ' + ap;
      case 'time_24':
        return pad(parts.hour24, 2) + ':' + mm;
      default:
        return null;
    }
  }

  function applyCustom(pattern, parts) {
    const src = String(pattern || '');
    if (!src) return null;
    let out = '';
    for (let i = 0; i < src.length; ) {
      let matched = '';
      for (let t = 0; t < TOKENS.length; t++) {
        const token = TOKENS[t];
        if (src.slice(i, i + token.length) === token) { matched = token; break; }
      }
      if (!matched) {
        out += src.charAt(i);
        i += 1;
        continue;
      }
      switch (matched) {
        case 'YYYY': out += String(parts.year); break;
        case 'YY': out += pad(parts.year % 100, 2); break;
        case 'MMM': out += MONTHS[parts.month - 1]; break;
        case 'MM': out += pad(parts.month, 2); break;
        case 'M': out += String(parts.month); break;
        case 'DD': out += pad(parts.day, 2); break;
        case 'D': out += String(parts.day); break;
        case 'HH': out += pad(parts.hour24, 2); break;
        case 'H': out += String(parts.hour24); break;
        case 'hh': out += pad(hour12(parts.hour24), 2); break;
        case 'h': out += String(hour12(parts.hour24)); break;
        case 'mm': out += pad(parts.minute, 2); break;
        case 'ss': out += pad(parts.second, 2); break;
        case 'A': out += ampm(parts.hour24, true); break;
        case 'a': out += ampm(parts.hour24, false); break;
        default: out += matched;
      }
      i += matched.length;
    }
    return out;
  }

  function columnFormat(config, key) {
    const formats = config && config.formats && typeof config.formats === 'object' ? config.formats : {};
    const raw = key && formats[key] != null ? String(formats[key]) : 'raw';
    return PRESET_IDS.indexOf(raw) >= 0 ? raw : 'raw';
  }

  function columnCustom(config, key) {
    const custom = config && config.custom && typeof config.custom === 'object' ? config.custom : {};
    return key && custom[key] != null ? String(custom[key]) : '';
  }

  function formatValue(value, options) {
    const opts = options || {};
    const parsed = parseStored(value);
    if (parsed.empty) return '';
    const preset = PRESET_IDS.indexOf(opts.format) >= 0 ? opts.format : 'raw';
    if (preset === 'raw' || parsed.invalid) return parsed.raw;
    const timeZone = resolveTimeZone(opts.tz, opts.serverTimeZone);
    const parts = partsFromDate(parsed, timeZone);
    if (!parts) return parsed.raw;
    const formatted = preset === 'custom' ? applyCustom(opts.pattern, parts) : applyPreset(preset, parts);
    if (formatted == null || formatted === '' || /invalid date|nan/i.test(formatted)) return parsed.raw;
    return formatted;
  }

  function formatCell(value, config, key) {
    const format = columnFormat(config, key);
    return formatValue(value, {
      format: format,
      pattern: columnCustom(config, key),
      tz: config && config.tz,
      serverTimeZone: config && config.serverTimeZone,
    });
  }

  function previewSample(format, pattern, tz, serverTimeZone, fieldType) {
    const sample = fieldType === 'date' ? SAMPLE_DATE : SAMPLE_DATETIME;
    return formatValue(sample, { format: format || 'raw', pattern: pattern, tz: tz, serverTimeZone: serverTimeZone });
  }

  function configFromProps(props, extras) {
    const p = props || {};
    return {
      formats: p.display_datetime_formats && typeof p.display_datetime_formats === 'object' ? p.display_datetime_formats : {},
      custom: p.display_datetime_custom && typeof p.display_datetime_custom === 'object' ? p.display_datetime_custom : {},
      tz: p.display_datetime_tz || 'local',
      columns: Array.isArray(p.display_columns) ? p.display_columns : [],
      serverTimeZone: extras && extras.serverTimeZone,
    };
  }

  const api = {
    SAMPLE_DATETIME: SAMPLE_DATETIME,
    SAMPLE_DATE: SAMPLE_DATE,
    PRESETS: PRESETS,
    PRESET_IDS: PRESET_IDS,
    parseStored: parseStored,
    formatValue: formatValue,
    formatCell: formatCell,
    previewSample: previewSample,
    configFromProps: configFromProps,
    resolveTimeZone: resolveTimeZone,
  };

  root.DataTableDateTime = api;
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
})(typeof window !== 'undefined' ? window : (typeof globalThis !== 'undefined' ? globalThis : this));
}

var rendered = {};
const PLAYER_URL_PARAMS = new URLSearchParams(window.location.search);
const PLAYER_HASH_PARAMS = new URLSearchParams(window.location.hash.slice(1));
// The local renderer POSTs the short-lived player capability to /player.html, which hands it over in an inert JSON
// block (never in the address).  Older renderers still put it in the fragment; read that, then scrub it from the URL.
const PLAYER_BOOT = (function() {
  try {
    var node = typeof document !== 'undefined' && document.getElementById ? document.getElementById('screentra-player-boot') : null;
    var boot = node ? JSON.parse(node.textContent || '{}') : {};
    return boot && typeof boot === 'object' ? boot : {};
  } catch (_) { return {}; }
})();
const PLAYER_CAPABILITY = String(PLAYER_BOOT.player_capability || PLAYER_HASH_PARAMS.get('player_capability') || PLAYER_URL_PARAMS.get('player_capability') || '');
const PLAYER_RENDERER_URL = String(PLAYER_BOOT.renderer_url || PLAYER_HASH_PARAMS.get('renderer_url') || '');
(function scrubPlayerCapabilityFromUrl() {
  if (!PLAYER_HASH_PARAMS.has('player_capability') && !PLAYER_URL_PARAMS.has('player_capability')) return;
  try {
    var query = new URLSearchParams(window.location.search);
    query.delete('player_capability');
    var qs = query.toString();
    window.history.replaceState(null, '', window.location.pathname + (qs ? '?' + qs : ''));
  } catch (_) {}
})();
const PLAYER_CLIENT_ID = PLAYER_URL_PARAMS.get('client_id') || '';
// The layout editor stores clock format as '12h'/'24h' plus show_seconds (widget-schemas.js); clock.js only
// understands its four explicit patterns, so translate here (an unknown value used to fall back to 24h).
function ripleyClockFormat(p) {
  var raw = String((p && p.format) || '');
  if (raw === 'HH:mm' || raw === 'HH:mm:ss' || raw === 'hh:mm A' || raw === 'hh:mm:ss A') return raw;
  var secs = !!(p && (p.show_seconds === true || p.show_seconds === 'true'));
  if (raw === '12h') return secs ? 'hh:mm:ss A' : 'hh:mm A';
  return secs ? 'HH:mm:ss' : 'HH:mm';
}
// BEGIN PLAYER CAPABILITY RENEWAL
// The capability is short-lived (1 hour). Renew it a few minutes before it expires, at a moment when nobody is using
// the screen, by returning to the local renderer for a fresh exchange. Someone filling in a form is not interrupted:
// the redirect after an expired-capability 401 waits while the screen is in use (up to a bounded grace period), and a
// form submitted with an expired capability is handed to the local renderer spool, which sends it with a fresh one.
const PLAYER_CAPABILITY_RENEW_BEFORE_SECS = 300;
const PLAYER_IDLE_BEFORE_RENEW_MS = 30000;
const PLAYER_ACTIVE_EXPIRY_GRACE_MS = 300000;
const PLAYER_CAPABILITY_REFRESH_KEY = 'screentra-capability-refresh-at';
var playerLastInputAt = 0;
var playerExpiryDeferredSince = 0;
function playerCapabilityLifetimeSecs(token) {
  // `<payload>.<sig>`, payload is URL-safe base64 JSON with exp and iat (server clock). Only the lifetime is used, so
  // a skewed player clock does not matter.
  try {
    var body = String(token || '').split('.')[0];
    if (!body) return 0;
    var b64 = body.replace(/-/g, '+').replace(/_/g, '/');
    while (b64.length % 4) b64 += '=';
    var payload = JSON.parse(atob(b64));
    var lifetime = Number(payload && payload.exp) - Number(payload && payload.iat);
    return Number.isFinite(lifetime) && lifetime > 0 ? lifetime : 0;
  } catch (_) { return 0; }
}
function playerCapabilityRenewAt(token, loadedAt) {
  var lifetime = playerCapabilityLifetimeSecs(token);
  if (!lifetime) return 0;
  return loadedAt + Math.max(60, lifetime - PLAYER_CAPABILITY_RENEW_BEFORE_SECS) * 1000;
}
const PLAYER_CAPABILITY_RENEW_AT = PLAYER_CAPABILITY && PLAYER_RENDERER_URL ? playerCapabilityRenewAt(PLAYER_CAPABILITY, Date.now()) : 0;
function playerNoteInput() { playerLastInputAt = Date.now(); }
function playerScreenInUse(now) { return playerLastInputAt > 0 && now - playerLastInputAt < PLAYER_IDLE_BEFORE_RENEW_MS; }
function playerCapabilityRenewalDue(now) {
  return !!(PLAYER_CAPABILITY_RENEW_AT && now >= PLAYER_CAPABILITY_RENEW_AT && !playerScreenInUse(now));
}
function playerDeferExpiredRedirect(now) {
  if (!playerScreenInUse(now)) { playerExpiryDeferredSince = 0; return false; }
  if (!playerExpiryDeferredSince) playerExpiryDeferredSince = now;
  return now - playerExpiryDeferredSince < PLAYER_ACTIVE_EXPIRY_GRACE_MS;
}
function playerReturnToRendererForCapability(now) {
  if (!PLAYER_RENDERER_URL) return false;
  try {
    var previous = Number(window.sessionStorage.getItem(PLAYER_CAPABILITY_REFRESH_KEY) || '0');
    // Throttle refreshes briefly so a transient exchange failure cannot create a redirect loop, while still
    // allowing a second refresh if the first one did not work.
    if (Number.isFinite(previous) && now - previous < 10000) return false;
    window.sessionStorage.setItem(PLAYER_CAPABILITY_REFRESH_KEY, String(now));
    window.location.replace(PLAYER_RENDERER_URL);
    return true;
  } catch (_) { return false; }
}
if (PLAYER_CAPABILITY_RENEW_AT && typeof document !== 'undefined' && document.addEventListener) {
  ['pointerdown', 'keydown', 'touchstart', 'input'].forEach(function(type) {
    document.addEventListener(type, playerNoteInput, { capture: true, passive: true });
  });
}
// END PLAYER CAPABILITY RENEWAL
function playerFetch(url, options) {
  options = options || {};
  const headers = new Headers(options.headers || {});
  if (PLAYER_CAPABILITY) headers.set('X-SCREENTRA-PLAYER-CAPABILITY', PLAYER_CAPABILITY);
  options.headers = headers;
  return window.fetch(url, options).then(function(response) {
    // The capability is intentionally short-lived. If the browser tab has
    // outlived it, return to the local renderer for a fresh exchange instead
    // of falling back to the misleading "No layout assigned" screen.
    const path = String(url).split('?', 1)[0];
    if (response.status === 401 && PLAYER_RENDERER_URL && /\/api\/clients\/[^/]+\/displays$/.test(path)) {
      var now = Date.now();
      // While someone is using the screen, keep the current page (the next poll retries) for a bounded time.
      if (!playerDeferExpiredRedirect(now)) playerReturnToRendererForCapability(now);
    } else if (response.ok) {
      try { window.sessionStorage.removeItem(PLAYER_CAPABILITY_REFRESH_KEY); } catch (_) {}
    }
    return response;
  });
}
const MAX_PLAYER_RESPONSE_BYTES = 4 * 1024 * 1024;
async function readPlayerTextBounded(response, maximumBytes = MAX_PLAYER_RESPONSE_BYTES) {
  const reader = response.body && response.body.getReader ? response.body.getReader() : null;
  if (!reader) throw new Error('response body is unavailable');
  const decoder = new TextDecoder(); let total = 0, text = '';
  try {
    while (true) {
      const part = await reader.read();
      if (part.done) { text += decoder.decode(); return text; }
      const value = part.value || new Uint8Array();
      total += value.byteLength;
      if (total > maximumBytes) {
        try { await reader.cancel(); } catch (_) {}
        throw new Error('response exceeds its size limit');
      }
      text += decoder.decode(value, { stream: true });
    }
  } finally {
    reader.releaseLock();
  }
}
async function readPlayerJsonBounded(response, maximumBytes = MAX_PLAYER_RESPONSE_BYTES) {
  return JSON.parse(await readPlayerTextBounded(response, maximumBytes));
}
var playerConditionalCache = Object.create(null);
function playerConditionalHeaders(url, headers) {
  var next = new Headers(headers || {});
  var cached = playerConditionalCache[url];
  if (cached && cached.etag) next.set('If-None-Match', cached.etag);
  return next;
}
function playerRememberConditional(url, response, json) {
  var etag = response && response.headers && response.headers.get ? response.headers.get('ETag') : '';
  if (etag && json !== undefined) playerConditionalCache[url] = { etag: etag, json: json };
}
async function playerFetchJsonConditional(url, options, maximumBytes) {
  options = options || {};
  options.headers = playerConditionalHeaders(url, options.headers);
  var response = await playerFetch(url, options);
  var cached = playerConditionalCache[url];
  if (response.status === 304) {
    if (!cached) throw new Error('304 without cached body');
    return { response: response, json: cached.json, notModified: true };
  }
  if (!response.ok) return { response: response, json: null, notModified: false };
  var json = await readPlayerJsonBounded(response, maximumBytes);
  playerRememberConditional(url, response, json);
  return { response: response, json: json, notModified: false };
}

function ripleyEmbedFrame(src, ratio, allow) {
  var safe = ripleyTplEsc(ripleySafeUrl(src));
  var plain = '<iframe src="' + safe + '" style="width:100%;height:100%;border:none;"' + (allow || '') + '></iframe>';
  var raw = String(ratio || '').trim();
  var match = raw.match(/^(\d+(?:\.\d+)?)\s*:\s*(\d+(?:\.\d+)?)$/);
  if (!match || !Number(match[2])) return plain;
  return '<div style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;"><iframe src="' + safe + '" style="width:100%;max-height:100%;height:auto;aspect-ratio:' + match[1] + ' / ' + match[2] + ';border:none;"' + (allow || '') + '></iframe></div>';
}
function ripleySecretToggle() {
  return '<button type="button" data-secret-toggle aria-label="Show typed text" style="justify-self:end;border:0;background:transparent;color:#94a3b8;font:600 12px system-ui,sans-serif;cursor:pointer;">Show</button>';
}
function ripleyPreviewAuthHeaders() {
  var headers = {};
  try {
    var tok = localStorage.getItem('signage.adminToken');
    if (tok) headers.Authorization = tok.indexOf('Bearer ') === 0 ? tok : ('Bearer ' + tok);
  } catch (_e) {}
  return headers;
}
async function ripleyRefreshDropdowns(root, layout, clientId, mode) {
  if (!root || !root.querySelectorAll || !layout) return;
  var preview = mode === 'preview';
  var selects = root.querySelectorAll('select[data-options-from="table"]');
  for (var i = 0; i < selects.length; i++) {
    var select = selects[i];
    var widget = select.getAttribute('data-options-widget') || '';
    var current = select.value;
    var url = preview
      ? '/api/data/options/preview?layout_id=' + encodeURIComponent(layout.id || '') + '&widget=' + encodeURIComponent(widget)
      : '/api/data/options?client_id=' + encodeURIComponent(clientId || PLAYER_CLIENT_ID || '') + '&layout_id=' + encodeURIComponent(layout.id || '') + '&widget=' + encodeURIComponent(widget);
    try {
      var res = preview
        ? await window.fetch(url, { cache: 'no-store', headers: ripleyPreviewAuthHeaders() })
        : await playerFetch(url);
      if (!res.ok) continue;
      var data = JSON.parse(await readPlayerTextBounded(res));
      var options = (data && data.options) || [];
      select.innerHTML = '<option value="">— Select —</option>' + options.map(function (item) {
        var value = String(item && item.value || '');
        var label = String(item && item.label || value);
        return '<option value="' + ripleyTplEsc(value) + '">' + ripleyTplEsc(label) + '</option>';
      }).join('');
      if (current && Array.prototype.some.call(select.options, function (opt) { return opt.value === current; })) select.value = current;
    } catch (e) { /* the list stays on Loading or the previous options */ }
  }
}
function ripleyBindSecretToggles(root) {
  if (!root || !root.querySelectorAll) return;
  root.querySelectorAll('[data-secret-toggle]').forEach(function (btn) {
    if (btn.getAttribute('data-secret-bound')) return;
    btn.setAttribute('data-secret-bound', '1');
    btn.addEventListener('click', function (event) {
      event.preventDefault();
      var scope = btn.parentElement;
      var input = scope && scope.querySelector('[data-secret]');
      if (!input) return;
      var shown = input.getAttribute('data-revealed') === '1';
      if (input.tagName === 'TEXTAREA') input.style.webkitTextSecurity = shown ? 'disc' : 'none';
      else input.type = shown ? 'password' : 'text';
      if (shown) input.removeAttribute('data-revealed');
      else input.setAttribute('data-revealed', '1');
      btn.textContent = shown ? 'Show' : 'Hide';
      btn.setAttribute('aria-label', shown ? 'Show typed text' : 'Hide typed text');
    });
  });
}
function ripleyPaintLayoutBackground(node, layout) {
  if (!node || !layout || !node.style) return;
  var color = String(layout.background_color || '');
  var image = String(layout.background_image || '');
  node.style.backgroundColor = /^#[0-9a-fA-F]{3,8}$/.test(color) ? color : '';
  if (image && /^(\/|https?:)/.test(image)) {
    node.style.backgroundImage = 'url("' + image.replace(/"/g, '') + '")';
    node.style.backgroundSize = 'cover';
    node.style.backgroundPosition = 'center';
  } else {
    node.style.backgroundImage = '';
    node.style.backgroundSize = '';
    node.style.backgroundPosition = '';
  }
}
function ripleyTextShadowStyle(p) {
  if (!p || !p.text_shadow_enabled) return '';
  return 'text-shadow:' + (Number(p.text_shadow_x == null ? 2 : p.text_shadow_x)||0) + 'px ' + (Number(p.text_shadow_y == null ? 2 : p.text_shadow_y)||0) + 'px ' + (Number(p.text_shadow_blur == null ? 4 : p.text_shadow_blur)||0) + 'px ' + ripleyCssColor(p.text_shadow_color, '#000000') + ';';
}
function ripleyTextOutlineStyle(p) {
  if (!p || !p.text_outline_enabled) return '';
  return '-webkit-text-stroke:' + (Number(p.text_outline_width == null ? 1 : p.text_outline_width)||0) + 'px ' + ripleyCssColor(p.text_outline_color, '#000000') + ';';
}

function ripleyTplEsc(v) {
  return String(v == null ? '' : v).replace(/[&<>"']/g, function(c){ return {'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]; });
}
function ripleyCssColor(value, fallback) {
  var s = String(value == null ? '' : value).trim();
  if (/^#[0-9a-f]{3,8}$/i.test(s) || /^(?:rgb|hsl)a?\([0-9.% ,+-]+\)$/i.test(s)) return s;
  return fallback;
}
function ripleyCssAlign(value, fallback) {
  var s = String(value == null ? '' : value).trim().toLowerCase();
  return ['left', 'center', 'right', 'justify'].indexOf(s) >= 0 ? s : fallback;
}
function ripleyCssFontFamily(value) {
  var s = String(value == null ? '' : value).trim();
  return /^[A-Za-z0-9 _,'"-]{1,160}$/.test(s) ? s : '';
}
function ripleySafeUrl(value) {
  var s = String(value == null ? '' : value).trim();
  if (/^(?:https?:|blob:|\/(?!\/))/i.test(s) && !/^(?:javascript|data|vbscript):/i.test(s)) return s;
  return '';
}
function ripleyNumber(value, fallback, min, max) {
  var n = Number(value);
  if (!Number.isFinite(n)) n = fallback;
  if (min != null) n = Math.max(min, n);
  if (max != null) n = Math.min(max, n);
  return n;
}
if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
  document.addEventListener('error', function(event) {
    var image = event.target;
    if (!image || image.nodeName !== 'IMG' || !image.hasAttribute('data-ripley-fallback')) return;
    image.style.display = 'none';
    if (image.nextElementSibling) image.nextElementSibling.style.display = 'flex';
  }, true);
}
// Layout font sizes are authored against the editor's 960px landscape canvas
// (540px for portrait). Geometry is percentage-based, so text and other
// pixel-valued properties must use the same viewport-relative scale on the
// player and in Layout Preview. The compositor/browser CSS viewport is the
// source of truth; physical DRM pixels may be larger when devicePixelRatio > 1.
function ripleySetRenderOrientation(layout) {
  var orientation = layout && layout.canvas_orientation === 'portrait' ? 'portrait' : 'landscape';
  document.documentElement.dataset.ripleyOrientation = orientation;
  return orientation;
}
function ripleyRenderRoot() {
  return document.getElementById('stage') || document.querySelector('.region') || document.getElementById('player') || document.documentElement;
}
function ripleyRenderDesignWidth() {
  return document.documentElement.dataset.ripleyOrientation === 'portrait' ? 540 : 960;
}
function ripleyRenderScale() {
  var root = ripleyRenderRoot();
  var width = root && root.clientWidth || window.innerWidth || ripleyRenderDesignWidth();
  return Math.max(0.25, Math.min(8, width / ripleyRenderDesignWidth()));
}
function ripleyScaledPixels(value) {
  return Math.max(1, Math.round((Number(value) || 0) * ripleyRenderScale()));
}
function ripleyResponsiveFontCss(value) {
  var size = Math.max(1, Number(value) || 1);
  var designWidth = ripleyRenderDesignWidth();
  return 'clamp(6px,calc(' + (size / designWidth * 100) + 'cqw),' + (size * 4) + 'px)';
}
var RIPLEY_COUNTDOWN_MAX_FONT_SIZE = 160;
function ripleyCountdownFontSize(value) {
  var size = Number(value);
  if (!isFinite(size)) size = 48;
  return Math.max(8, Math.min(RIPLEY_COUNTDOWN_MAX_FONT_SIZE, Math.round(size)));
}
function pad2(n) { n = Number(n) || 0; return n < 10 ? '0' + n : '' + n; }

// Lightweight moment.js-style date formatter. Supports:
//   YYYY 4-digit year, YY 2-digit year
//   MMMM full month name, MMM 3-letter, MM 2-digit, M 1-2 digit
//   DDDD full weekday, DDD 3-letter, DD 2-digit, D 1-2 digit
// Anything else is passed through literally. This avoids the
// locale-dependent toLocaleDateString() in the date widget.
function formatDateLikeMoment(d, fmt) {
  fmt = fmt || 'dddd, MMMM D';
  var monthsFull = ['January','February','March','April','May','June','July','August','September','October','November','December'];
  var monthsShort = ['Jan','Feb','Mar','Apr','May','Jun','Jul','Aug','Sep','Oct','Nov','Dec'];
  var daysFull = ['Sunday','Monday','Tuesday','Wednesday','Thursday','Friday','Saturday'];
  var daysShort = ['Sun','Mon','Tue','Wed','Thu','Fri','Sat'];
  var Y = d.getFullYear();
  var M = d.getMonth();
  var D = d.getDate();
  // Tokenize by replacing longest first to avoid partial matches.
  var tokens = [
    ['YYYY', '' + Y],
    ['YY', ('' + Y).slice(-2)],
    ['MMMM', monthsFull[M]],
    ['MMM', monthsShort[M]],
    ['MM', pad2(M + 1)],
    ['M', '' + (M + 1)],
    ['dddd', daysFull[d.getDay()]],
    ['ddd', daysShort[d.getDay()]],
    ['DDDD', daysFull[d.getDay()]],
    ['DDD', daysShort[d.getDay()]],
    ['DD', pad2(D)],
    ['D', '' + D],
  ];
  for (var i = 0; i < tokens.length; i++) {
    var tk = tokens[i][0], tv = tokens[i][1];
    while (fmt.indexOf(tk) >= 0) fmt = fmt.replace(tk, tv);
  }
  return fmt;
}

// Inject @font-face declarations for every installed font so the
// browser can resolve font_family CSS like '"Roboto", sans-serif'.
// Called once at startup; idempotent because subsequent calls with
// the same family+weight are no-ops.
function injectInstalledFonts(fonts) {
  if (!Array.isArray(fonts) || !fonts.length) return;
  // Add-on frames (Phase 3) get the same list so their text uses the installed fonts.
  if (typeof window !== 'undefined') window.__ripleyInstalledFonts = fonts.slice(0, 200);
  var seen = (typeof window !== 'undefined' && window.__ripleyInjectedFontKeys) || {};
  if (typeof window !== 'undefined') window.__ripleyInjectedFontKeys = seen;
  for (var i = 0; i < fonts.length; i++) {
    var f = fonts[i];
    if (!f || !f.family || !f.weight || !f.url) continue;
    var key = f.family + ':' + f.weight;
    if (seen[key]) continue;
    seen[key] = true;
    var family = String(f.family).replace(/["']/g, '');
    var url = String(f.url).replace(/"/g, '%22');
    var css = '@font-face{font-family:"' + family + '";font-weight:' + f.weight + ';font-style:normal;src:url("' + url + '") format("woff2");font-display:swap;}';
    var style = document.createElement('style');
    style.textContent = css;
    document.head.appendChild(style);
  }
}
// 0.1.13: add-on widget frames are sandboxed (null origin, CSP font-src 'self' data:), so they cannot load
// /uploads/fonts/*.woff2 themselves.  The host page reads the installed fonts once and hands frames the ones
// their props name as data: URLs (bounded), which the frame's existing @font-face injection uses unchanged.
var ripleyAddonFontData = Object.create(null);
var RIPLEY_ADDON_FONT_MAX_BYTES = 2 * 1024 * 1024;
function ripleyPrepareAddonFonts(fonts) {
  if (!Array.isArray(fonts) || typeof FileReader === 'undefined') return Promise.resolve();
  return Promise.all(fonts.slice(0, 200).map(function(f) {
    if (!f || !f.url || !f.family || ripleyAddonFontData[f.url] || !/^\/uploads\/fonts\/[A-Za-z0-9_-]+\.woff2$/.test(String(f.url))) return null;
    if (Number(f.size_bytes) > RIPLEY_ADDON_FONT_MAX_BYTES) return null;
    return window.fetch(f.url, { cache: 'force-cache' }).then(function(r) { return r.ok ? r.blob() : null; }).then(function(b) {
      if (!b || b.size > RIPLEY_ADDON_FONT_MAX_BYTES) return;
      return new Promise(function(resolve) {
        var rd = new FileReader();
        rd.onload = function() { if (typeof rd.result === 'string') ripleyAddonFontData[f.url] = rd.result.replace(/^data:[^;,]*/, 'data:font/woff2'); resolve(); };
        rd.onerror = function() { resolve(); };
        rd.readAsDataURL(b);
      });
    }).catch(function() {});
  }));
}
function ripleyAddonFontsFor(p) {
  var all = (typeof window !== 'undefined' && Array.isArray(window.__ripleyInstalledFonts)) ? window.__ripleyInstalledFonts : [];
  var wanted = String((p && (p.font_family || p.fontFamily)) || '').toLowerCase();
  if (!wanted) return [];
  return all.filter(function(f) {
    return f && f.family && wanted.indexOf(String(f.family).toLowerCase()) >= 0 && ripleyAddonFontData[f.url];
  }).slice(0, 8).map(function(f) { return { family: f.family, weight: f.weight, url: ripleyAddonFontData[f.url] }; });
}
function ripleyShapeClipPath(mode) {
  var m = mode || 'rounded';
  if (m === 'triangle') return 'polygon(50% 0%, 0% 100%, 100% 100%)';
  if (m === 'diamond') return 'polygon(50% 0%, 100% 50%, 50% 100%, 0% 50%)';
  if (m === 'hexagon') return 'polygon(25% 0%, 75% 0%, 100% 50%, 75% 100%, 25% 100%, 0% 50%)';
  if (m === 'star') return 'polygon(50% 0%, 61% 35%, 98% 35%, 68% 57%, 79% 91%, 50% 70%, 21% 91%, 32% 57%, 2% 35%, 39% 35%)';
  if (m === 'parallelogram') return 'polygon(20% 0%, 100% 0%, 80% 100%, 0% 100%)';
  if (m === 'arrow') return 'polygon(0% 25%, 60% 25%, 60% 0%, 100% 50%, 60% 100%, 60% 75%, 0% 75%)';
  if (m === 'plus') return 'polygon(35% 0%, 65% 0%, 65% 35%, 100% 35%, 100% 65%, 65% 65%, 65% 100%, 35% 100%, 35% 65%, 0% 65%, 0% 35%, 35% 35%)';
  if (m === 'minus') return 'polygon(0% 35%, 100% 35%, 100% 65%, 0% 65%)';
  if (m === 'x') return 'polygon(20% 0%, 50% 30%, 80% 0%, 100% 20%, 70% 50%, 100% 80%, 80% 100%, 50% 70%, 20% 100%, 0% 80%, 30% 50%, 0% 20%)';
  return '';
}
function ripleyTrafficVariableText(widgetProps, key) {
  var events = Array.isArray(widgetProps && widgetProps._traffic_data && widgetProps._traffic_data.events)
    ? widgetProps._traffic_data.events
    : [];
  var normalizedKey = key || 'traffic_summary';
  if (normalizedKey === 'traffic_incidents') {
    return String(events.filter(function(e){ return e.category === 'crash'; }).length);
  }
  if (normalizedKey === 'traffic_crashes_closures') {
    var crashClosureEvents = events.filter(function(e){ return e.category === 'crash' || e.category === 'closure'; });
    return crashClosureEvents.length ? String(crashClosureEvents[0].description || '') : '';
  }
  if (normalizedKey === 'traffic_closures') {
    return String(events.filter(function(e){ return e.category === 'closure'; }).length);
  }
  if (normalizedKey === 'traffic_delays') {
    return String(events.filter(function(e){ return e.category === 'delay'; }).length);
  }
  return events.length + ' traffic event' + (events.length === 1 ? '' : 's');
}
function ripleyTrafficMapPlaceholderHtml() {
  return '<span aria-label="Traffic event map unavailable" style="display:flex;align-items:center;justify-content:center;width:100%;height:100%;font-size:42%;background:linear-gradient(135deg,#243447,#0f172a);color:#f8fafc;">🗺️</span>';
}
function ripleyTrafficMapImageHtml(event) {
  if (!event) return ripleyTrafficMapPlaceholderHtml();
  var lat = Number(event.latitude), lon = Number(event.longitude);
  if (!Number.isFinite(lat) || !Number.isFinite(lon) || lat < -90 || lat > 90 || lon < -180 || lon > 180) return ripleyTrafficMapPlaceholderHtml();
  var category = String(event.category || 'other');
  var label = [event.road || 'Traffic event', event.direction || '', event.description || ''].filter(Boolean).join(' · ');
  // Phase 6: the traffic add-on's raw image channel (was the core's /api/traffic/map.png); only the three styled
  // categories travel, everything else is drawn as "other" by the provider.
  var mapCategory = String(category).toLowerCase();
  var src = '/api/addons/screentra.traffic/public/map/image?lat=' + encodeURIComponent(lat.toFixed(6)) + '&lon=' + encodeURIComponent(lon.toFixed(6)) + (['crash', 'closure', 'delay'].indexOf(mapCategory) >= 0 ? '&category=' + mapCategory : '');
  return '<span style="display:block;position:relative;width:100%;height:100%;overflow:hidden;background:#0f172a;">' +
    '<img data-ripley-fallback="1" src="' + ripleyTplEsc(src) + '" alt="' + ripleyTplEsc(label) + '" loading="eager" style="display:block;width:100%;height:100%;object-fit:cover;">' +
    '<span aria-hidden="true" style="display:none;align-items:center;justify-content:center;width:100%;height:100%;font-size:42%;background:linear-gradient(135deg,#243447,#0f172a);color:#f8fafc;">🗺️</span>' +
    '</span>';
}

function ripleyTrafficEventsForRepeatGroup(widgetProps, el) {
  var events = Array.isArray(widgetProps && widgetProps._traffic_data && widgetProps._traffic_data.events)
    ? widgetProps._traffic_data.events.slice()
    : [];
  var group = el && el.repeat && el.repeat.group;
  var elements = Array.isArray(widgetProps && widgetProps.template_elements) ? widgetProps.template_elements : [];
  var keys = elements.filter(function(item) {
    return group && item.repeat && item.repeat.group === group && item.props && item.props.variable_source === 'traffic';
  }).map(function(item) { return item.props.variable_key || ''; });
  var key = keys.find(function(value) { return value; }) || (widgetProps && widgetProps.traffic_variable) || '';
  if (key === 'traffic_crashes_closures') return events.filter(function(event) { return event.category === 'crash' || event.category === 'closure'; });
  if (key === 'traffic_incidents') return events.filter(function(event) { return event.category === 'crash'; });
  if (key === 'traffic_closures') return events.filter(function(event) { return event.category === 'closure'; });
  if (key === 'traffic_delays') return events.filter(function(event) { return event.category === 'delay'; });
  return events;
}

function ripleyTplSample(el, widgetProps) {
  var p = el.props || {};
  var source = p.variable_source || (el.type === 'variable_icon' ? 'weather' : 'date');
  var key = p.variable_key || (el.type === 'variable_icon' ? 'weather_icon' : 'full_date');
  var weatherOffset = Math.max(0, Math.min(6, Number(p.day_offset ?? p.weather_day_offset) || 0));
  // Weather variables are rendered by the screentra.weather add-on's frame since Phase 3 (the player mounts
  // that frame for weather widgets, so they never reach this engine); anywhere else they stay empty.
  if (source === 'weather' || key === 'weather_icon' || key === 'weather-alert-code' || key === 'weather_alerts' || key === 'weather-alerts' || p.display_mode === 'weather_icon') {
    return {text: '', empty: true};
  }
  if (source === 'date') {
    if (key === 'event') return {text: String(weatherOffset + 1)};
    var d = new Date();
    d.setDate(d.getDate() + (Number(p.day_offset ?? p.weather_day_offset) || 0));
    if (key === 'day_name') return {text: d.toLocaleDateString(undefined, {weekday:'long'})};
    if (key === 'date_number') return {text: String(d.getDate())};
    if (key === 'month_day') return {text: d.toLocaleDateString(undefined, {month:'short', day:'numeric'})};
    return {text: d.toLocaleDateString(undefined, {weekday:'long', month:'short', day:'numeric'})};
  }
  if (source === 'calendar') {
    var calendarIndex = Math.max(0, Math.min(29, Number(p.calendar_event_index ?? p.day_offset ?? p.weather_day_offset) || 0));
    var event = Array.isArray(widgetProps._calendar_events) ? widgetProps._calendar_events[calendarIndex] : null;
    var n = calendarIndex + 1;
    if (event) {
      if (key === 'calendar_event_time') return {text: event.time || '', empty: !event.time};
      if (key === 'calendar_event_location') return {text: event.location || '', empty: !event.location};
      if (key === 'calendar_event_title') return {text: event.summary || '', empty: !event.summary};
      if (key === 'calendar_event_date') {
        var eventDate = new Date(String(event.date || '') + 'T00:00:00');
        var eventDateText = isNaN(eventDate.getTime()) ? '' : eventDate.toLocaleDateString(undefined, {month:'short', day:'numeric', year:'numeric'});
        return {text: eventDateText, empty: eventDateText === ''};
      }
    }
    return {text:'Calendar unavailable', empty: true};
  }
  if (source === 'traffic') {
    var trafficEvents = Array.isArray(widgetProps && widgetProps._traffic_data && widgetProps._traffic_data.events) ? widgetProps._traffic_data.events : [];
    var trafficIndex = Math.max(0, Math.min(29, Number(p.traffic_event_index ?? p.day_offset ?? p.weather_day_offset) || 0));
    var trafficVariableEvents = ripleyTrafficEventsForRepeatGroup(widgetProps, el);
    var trafficEvent = trafficVariableEvents[trafficIndex];
    var trafficCount = trafficVariableEvents.length;
    if (key === 'traffic_incidents') return {text: String(trafficVariableEvents.filter(function(e){ return e.category === 'crash'; }).length), empty: trafficCount === 0};
    if (key === 'traffic_crashes_closures') {
      return {text: trafficEvent && trafficEvent.description || '', empty: !trafficEvent || !trafficEvent.description};
    }
    if (key === 'traffic_closures') return {text: String(trafficVariableEvents.filter(function(e){ return e.category === 'closure'; }).length), empty: trafficCount === 0};
    if (key === 'traffic_delays') return {text: String(trafficVariableEvents.filter(function(e){ return e.category === 'delay'; }).length), empty: trafficCount === 0};
    if (!trafficEvent) {
      if (key === 'traffic_event_map' && !(widgetProps && widgetProps._traffic_data)) return {html: ripleyTrafficMapPlaceholderHtml(), empty: false};
      return {text: '', empty: true};
    }
    if (key === 'traffic_event_map') return {html: ripleyTrafficMapImageHtml(trafficEvent), empty: false};
    if (key === 'traffic_event_road') return {text: trafficEvent.road || '', empty: !trafficEvent.road};
    if (key === 'traffic_event_direction') return {text: trafficEvent.direction || '', empty: !trafficEvent.direction};
    if (key === 'traffic_event_description') return {text: trafficEvent.description || '', empty: !trafficEvent.description};
    if (key === 'traffic_event_category') return {text: trafficEvent.category || 'other', empty: false};
    if (key === 'traffic_event_distance') return {text: trafficEvent.distance_miles == null ? '' : Number(trafficEvent.distance_miles).toFixed(1) + ' mi', empty: trafficEvent.distance_miles == null};
    return {text: ripleyTrafficVariableText(widgetProps, 'traffic_summary'), empty: trafficCount === 0};
  }
  return {text: p.default_text || p.label || key};
}
function ripleyTemplateRepeatCount(widgetProps, el) {
  var rep = el.repeat || {};
  // The template editor uses one non-repeated Calendar row as the event-0
  // exemplar. max_events is the total visible event count, so the grouped
  // rows must consume the remaining slots rather than adding one blank row.
  if (rep.group) {
    var isCalendar = widgetProps && String(widgetProps._widget_type || widgetProps.widget_type || widgetProps.type || '').toLowerCase() === 'calendar';
    if (isCalendar) {
      var requested = Math.max(1, Math.min(30, Number(widgetProps.max_events) || Number(rep.count) || 5));
      var elements = Array.isArray(widgetProps.template_elements) ? widgetProps.template_elements : [];
      var hasCalendarExemplar = elements.some(function(item) {
        var p = item && item.props || {};
        var source = p.variable_source || (item && item.type === 'variable_icon' ? 'weather' : 'date');
        return source === 'calendar' && !(item.repeat && item.repeat.group);
      });
      return hasCalendarExemplar ? Math.max(1, requested - 1) : requested;
    }
    if (rep.hide_if_empty && isCalendar && Array.isArray(widgetProps._calendar_events)) {
      var requestedCalendarCount = Math.max(1, Math.min(30, Number(widgetProps.max_events) || Number(rep.count) || 5));
      return Math.min(requestedCalendarCount, widgetProps._calendar_events.length);
    }
    if (widgetProps && Array.isArray(widgetProps.template_elements)) {
      var wt = String(widgetProps._widget_type || widgetProps.widget_type || widgetProps.type || '').toLowerCase();
      if (wt === 'traffic') {
        var trafficEvents = ripleyTrafficEventsForRepeatGroup(widgetProps, el);
        var trafficCount = trafficEvents.length;
        var requestedTrafficCount = Math.max(1, Math.min(10, Number(widgetProps.max_events) || Number(rep.count) || 3));
        var hideTrafficGroup = ripleyRepeatFlag(rep.hide_if_empty) || ripleyRepeatFlag(widgetProps.hide_if_empty);
        if (hideTrafficGroup && trafficCount === 0) return 0;
        return hideTrafficGroup ? Math.min(requestedTrafficCount, trafficCount) : requestedTrafficCount;
      }
      if (wt === 'calendar') return Math.max(1, Math.min(30, Number(widgetProps.max_events) || Number(rep.count) || 5));
    }
    return Math.max(1, Math.min(30, Number((widgetProps || {}).shown_days) || Number(rep.count) || 4));
  }
  return Math.max(1, Math.min(30, Number(rep.count) || 1));
}
function ripleyTemplateRepeatSizingCount(widgetProps, el) {
  var actual = ripleyTemplateRepeatCount(widgetProps, el);
  var rep = el.repeat || {};
  if (!rep.group) return actual;
  // Repeat settings are stored on each element for backwards compatibility,
  // but preserve-size is a group-level behavior. Older templates can have it
  // enabled on the image/text members and omitted on a rectangle background.
  // Resolve the effective value across the whole group so the first background
  // row uses the same bottom-up anchor as its sibling elements.
  var groupPreservesSize = Array.isArray(widgetProps && widgetProps.template_elements) && widgetProps.template_elements.some(function(item) {
    return item && item.repeat && item.repeat.group === rep.group && ripleyRepeatFlag(item.repeat.preserve_size);
  });
  if (!groupPreservesSize) return actual;
  var wt = String(widgetProps && (widgetProps._widget_type || widgetProps.widget_type || widgetProps.type) || '').toLowerCase();
  var requested;
  if (wt === 'traffic') requested = Number(widgetProps.max_events) || Number(rep.count) || 3;
  else if (wt === 'calendar') requested = Number(widgetProps.max_events) || Number(rep.count) || 5;
  else requested = Number(widgetProps.shown_days) || Number(rep.count) || 4;
  return Math.max(actual, Math.min(30, requested));
}
function ripleyTemplateRepeatMode(el) {
  var rep = el.repeat || {};
  if (rep.group && (!rep.mode || rep.mode === 'none')) return 'rows';
  return rep.mode || 'none';
}
function ripleyRepeatFlag(value) {
  return value === true || value === 1 || /^(true|1|yes|on)$/i.test(String(value || ''));
}
function ripleyTemplateGroupMetrics(elements) {
  var groups = {};
  elements.forEach(function(el) {
    var group = el.repeat && el.repeat.group;
    if (!group) return;
    var r = el.repeat || {};
    var m = groups[group] || (groups[group] = {minX:Infinity,minY:Infinity,maxX:-Infinity,maxY:-Infinity,gapX:Number(r.gap_x)||0,gapY:Number(r.gap_y)||0});
    var x = Number(el.x)||0, y = Number(el.y)||0, w = Number(el.width)||120, h = Number(el.height)||80;
    m.minX = Math.min(m.minX, x); m.minY = Math.min(m.minY, y); m.maxX = Math.max(m.maxX, x+w); m.maxY = Math.max(m.maxY, y+h);
    m.gapX = Number(r.gap_x)||m.gapX; m.gapY = Number(r.gap_y)||m.gapY;
  });
  return groups;
}
function ripleyCornerRadiusCss(p) {
  p = p || {};
  var base = Number(p.radius == null ? 0 : p.radius) || 0;
  var tl = Number(p.radius_tl == null ? base : p.radius_tl) || 0;
  var tr = Number(p.radius_tr == null ? base : p.radius_tr) || 0;
  var br = Number(p.radius_br == null ? base : p.radius_br) || 0;
  var bl = Number(p.radius_bl == null ? base : p.radius_bl) || 0;
  return tl + 'px ' + tr + 'px ' + br + 'px ' + bl + 'px';
}
function ripleyCornerRadiusClipCss(p) {
  return 'inset(0 round ' + ripleyCornerRadiusCss(p) + ')';
}
function ripleyShapeOpacity(value) {
  var n = Number(value);
  if (!Number.isFinite(n)) return 1;
  if (n >= 0 && n <= 1) return n;
  return Math.max(0, Math.min(100, n)) / 100;
}
function ripleyTemplateRepeatPosition(widgetProps, el, index, groups) {
  var group = el.repeat && el.repeat.group, m = group && groups[group];
  var x = Number(el.x)||0, y = Number(el.y)||0;
  if (!m) return {x:x,y:y};
  var mode = ripleyTemplateRepeatMode(el);
  var rep = el.repeat || {};
  var order = String(rep.order || '').toLowerCase().replace(/_/g, '-') === 'bottom-up' ? 'bottom-up' : 'top-down';
  if (index <= 0 && order !== 'bottom-up') return {x:x,y:y};
  if (mode === 'columns') x += index * ((m.maxX-m.minX) + m.gapX);
  if (mode === 'rows') {
    var rowStep = (m.maxY-m.minY) + m.gapY;
    if (order === 'bottom-up') {
      var repeatCount = ripleyTemplateRepeatSizingCount(widgetProps, el);
      var requiredHeight = m.maxY + Math.max(0, repeatCount - 1) * rowStep;
      var canvasHeight = Math.max(Number(widgetProps && widgetProps.template_height) || 0, requiredHeight);
      y = canvasHeight - (m.maxY-m.minY) + (Number(el.y)||0) - m.minY - index * rowStep;
    } else {
      y += index * rowStep;
    }
  }
  return {x:x,y:y};
}

function ripleyTemplateCopyProps(el, repeatIndex) {
  var p = Object.assign({}, el.props || {});
  var source = p.variable_source || (el.type === 'variable_icon' ? 'weather' : 'date');
  if (source === 'calendar') {
    var baseEventIndex = Math.max(0, Math.min(29, Number(p.calendar_event_index) || 0));
    var isRepeatGroup = !!(el.repeat && el.repeat.group);
    p.calendar_event_index = baseEventIndex + (isRepeatGroup ? repeatIndex + 1 : 0);
  }
  if (repeatIndex <= 0) return p;
  if (source === 'weather' || p.display_mode === 'weather_icon' || p.variable_key === 'weather_icon') {
    var baseWeather = Math.max(0, Math.min(29, Number(p.weather_day_offset ?? p.day_offset) || 0));
    p.weather_day_offset = baseWeather + repeatIndex;
    p.day_offset = baseWeather + repeatIndex;
  }
  if (source === 'traffic') {
    var baseTrafficIndex = Math.max(0, Math.min(29, Number(p.traffic_event_index ?? p.day_offset ?? p.weather_day_offset) || 0));
    p.traffic_event_index = baseTrafficIndex + repeatIndex;
    p.day_offset = baseTrafficIndex + repeatIndex;
  }
  if (source === 'date' || source === 'calendar') {
    var baseDay = Math.max(0, Math.min(29, Number(p.day_offset ?? p.weather_day_offset) || 0));
    p.day_offset = baseDay + repeatIndex;
    p.weather_day_offset = baseDay + repeatIndex;
  }
  return p;
}

function ripleyTemplateExpandedBounds(widgetProps, elements) {
  var width = Number(widgetProps.template_width || 760) || 760;
  var height = Number(widgetProps.template_height || 427.5) || 427.5;
  var groups = ripleyTemplateGroupMetrics(elements);
  elements.forEach(function(el) {
    var rep = el.repeat || {mode:'none', count:1, gap_x:0, gap_y:0};
    var count = ripleyTemplateRepeatSizingCount(widgetProps, el);
    for (var i=0; i<count; i++) {
      var pos = ripleyTemplateRepeatPosition(widgetProps, el, i, groups);
      var x = pos.x, y = pos.y;
      var w = Number(el.width)||120;
      var h = Number(el.height)||80;
      width = Math.max(width, x + w);
      height = Math.max(height, y + h);
    }
  });
  return { width: width, height: height };
}
function ripleyTemplateElementsHTML(widgetProps) {
  var elements = Array.isArray(widgetProps.template_elements) ? widgetProps.template_elements : [];
  if (!elements.length) return '';
  var bounds = ripleyTemplateExpandedBounds(widgetProps, elements);
  var designW = Math.max(1, Number(bounds.width) || Number(widgetProps.template_width || 760) || 760);
  var designH = Math.max(1, Number(bounds.height) || Number(widgetProps.template_height || 427.5) || 427.5);
  var out = '<div class="ripley-template-elements-render" style="position:relative;width:100%;height:100%;overflow:hidden;container-type:size;">';
  var groups = ripleyTemplateGroupMetrics(elements);
  elements.slice().sort(function(a,b){ return (Number(a.z)||0) - (Number(b.z)||0); }).forEach(function(el){
    var rep = el.repeat || {mode:'none', count:1, gap_x:0, gap_y:0};
    var count = ripleyTemplateRepeatCount(widgetProps, el);
    for (var i=0; i<count; i++) {
      var pos = ripleyTemplateRepeatPosition(widgetProps, el, i, groups);
      var x = pos.x, y = pos.y;
      var w = Number(el.width)||120, h = Number(el.height)||80;
      var p = ripleyTemplateCopyProps(el, i);
      var renderEl = Object.assign({}, el, { props: p });
      var align = p.align || 'center';
      var justify = align === 'left' ? 'flex-start' : (align === 'right' ? 'flex-end' : 'center');
      var style = 'position:absolute;box-sizing:border-box;overflow:hidden;display:flex;align-items:center;justify-content:' + justify + ';text-align:' + ripleyTplEsc(align) + ';' +
        'left:' + (x/designW*100) + '%;top:' + (y/designH*100) + '%;width:' + (w/designW*100) + '%;height:' + (h/designH*100) + '%;z-index:' + (Number(el.z)||0) + ';';
      var inner = '';
      var fitAttrs = '';
      if (el.type === 'rectangle') {
        var shape = p.shape || 'rounded';
        var base = Number(p.radius == null ? 10 : p.radius) || 0;
        var rtl = Number(p.radius_tl == null ? base : p.radius_tl) || 0;
        var rtr = Number(p.radius_tr == null ? base : p.radius_tr) || 0;
        var rbr = Number(p.radius_br == null ? base : p.radius_br) || 0;
        var rbl = Number(p.radius_bl == null ? base : p.radius_bl) || 0;
        var radius = shape === 'circle' ? '50%' : (shape === 'pill' ? '999px' : (rtl+'px '+rtr+'px '+rbr+'px '+rbl+'px'));
        var opacity = ripleyShapeOpacity(p.opacity == null ? 100 : p.opacity);
        style += 'border-radius:' + radius + ';';
        if (typeof ripleyShapeClipPath === 'function') { var clip = ripleyShapeClipPath(shape); if (clip) style += 'clip-path:' + clip + ';-webkit-clip-path:' + clip + ';'; }
        if (shape === 'line') style += 'height:6px;';
        inner = '<span class="ripley-template-shape-fill" style="position:absolute;inset:0;background:' + ripleyTplEsc(p.color || '#1e293b') + ';border-radius:' + radius + ';opacity:' + opacity + ';' + (typeof ripleyShapeClipPath === 'function' && ripleyShapeClipPath(shape) ? 'clip-path:' + ripleyShapeClipPath(shape) + ';-webkit-clip-path:' + ripleyShapeClipPath(shape) + ';' : '') + '"></span>';
      } else if (el.type === 'image') {
         var imageRadius = ripleyCornerRadiusCss(p);
         var imageClip = ripleyCornerRadiusClipCss(p);
         var imageFit = ['contain', 'cover', 'fill', 'none', 'scale-down'].indexOf(p.fit) >= 0 ? p.fit : 'contain';
         style += 'border-radius:' + imageRadius + ';clip-path:' + imageClip + ';-webkit-clip-path:' + imageClip + ';';
         inner = p.url ? '<img src="' + ripleyTplEsc(p.url) + '" alt="' + ripleyTplEsc(p.alt || '') + '" style="width:100%;height:100%;object-fit:' + imageFit + ';border-radius:' + imageRadius + ';clip-path:' + imageClip + ';-webkit-clip-path:' + imageClip + ';">' : '';
      } else if (el.type === 'text') {
        var fs = Number(p.font_size)||24;
        style += 'color:' + ripleyTplEsc(p.color || '#fff') + ';font-size:clamp(6px,calc(' + (fs / designW * 100) + 'cqw),' + (fs * 4) + 'px);font-weight:' + ripleyTplEsc(p.font_weight || 700) + ';';
        inner = ripleyTplEsc(p.text || 'Text box');
      } else if (el.type === 'variable_text' || el.type === 'variable_icon' || el.type === 'variable' || el.type === 'date') {
        var sample = ripleyTplSample(renderEl, widgetProps);
        if (p.hide_if_empty && sample.empty) continue;
        var fs = Number(p.font_size)||26;
        style += 'color:' + ripleyTplEsc(p.color || '#fff') + ';font-size:clamp(4px,min(calc(' + (fs / designW * 100) + 'cqw),calc(' + (fs / designH * 100) + 'cqh)),' + (fs * 4) + 'px);font-weight:800;line-height:1.08;';
        inner = sample.html || ripleyTplEsc(sample.text || '');
        if (p.variable_source === 'traffic' && el.type !== 'variable_icon') {
          var fitGroup = el.repeat && el.repeat.group ? String(el.repeat.group) : 'traffic-' + String(el.type || 'variable') + '-' + String(i);
          inner = '<span class="ripley-template-variable-text" style="display:block;width:100%;max-width:100%;max-height:100%;overflow-wrap:anywhere;word-break:break-word;line-height:1.08;">' + inner + '</span>';
          style += 'white-space:normal;overflow-wrap:anywhere;word-break:break-word;';
          var fitAttrs = ' data-ripley-fit-text="1" data-ripley-fit-group="' + ripleyTplEsc(fitGroup) + '"';
        } else {
          var fitAttrs = '';
        }
      } else {
        inner = ripleyTplEsc(p.label || el.type || '');
      }
      out += '<div class="ripley-template-el ripley-template-el-' + ripleyTplEsc(el.type || 'unknown') + '"' + fitAttrs + ' style="' + style + '">' + inner + '</div>';
    }
  });
  out += '</div>';
  return out;
}
function ripleyFitTrafficTemplateText(root) {
  if (!root || !root.querySelectorAll) return;
  var nodes = Array.prototype.slice.call(root.querySelectorAll('[data-ripley-fit-text="1"]'));
  if (!nodes.length) return;
  var run = function() {
    var groups = {};
    nodes.forEach(function(node) {
      if (!node.isConnected) return;
      var width = node.clientWidth, height = node.clientHeight;
      if (width <= 0 || height <= 0) return;
      var base = Number(node.dataset.ripleyFitBaseFont);
      if (!Number.isFinite(base) || base <= 0) {
        base = parseFloat(getComputedStyle(node).fontSize) || 26;
        node.dataset.ripleyFitBaseFont = String(base);
      }
      var fits = function(size) {
        node.style.fontSize = size + 'px';
        return node.scrollWidth <= node.clientWidth + 1 && node.scrollHeight <= node.clientHeight + 1;
      };
      var low = 4, high = base;
      if (!fits(high)) {
        if (!fits(low)) high = low;
        else {
          for (var i = 0; i < 10; i++) {
            var mid = (low + high) / 2;
            if (fits(mid)) low = mid; else high = mid;
          }
        }
      } else low = high;
      var ratio = Math.max(0.1, Math.min(1, low / base));
      var group = node.dataset.ripleyFitGroup || node.dataset.ripleyFitBaseFont;
      if (!groups[group] || ratio < groups[group]) groups[group] = ratio;
    });
    nodes.forEach(function(node) {
      var base = Number(node.dataset.ripleyFitBaseFont);
      var ratio = groups[node.dataset.ripleyFitGroup || node.dataset.ripleyFitBaseFont];
      if (Number.isFinite(base) && Number.isFinite(ratio)) node.style.fontSize = Math.max(4, base * ratio) + 'px';
    });
  };
  if (!root.__ripleyTrafficFitObserver && typeof ResizeObserver !== 'undefined') {
    root.__ripleyTrafficFitObserver = new ResizeObserver(function() { requestAnimationFrame(run); });
    root.__ripleyTrafficFitObserver.observe(root);
  }
  requestAnimationFrame(run);
}
function lg(m){playerFetch('/api/log',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({msg:m})}).catch(function(){});}


function ripleyCalendarRequiredEventCount(widgetProps) {
  var baseCount = Math.max(1, Math.min(30, Number(widgetProps && widgetProps.max_events) || 7));
  var required = baseCount;
  var elements = widgetProps && Array.isArray(widgetProps.template_elements) ? widgetProps.template_elements : [];
  elements.forEach(function(el) {
    var p = el.props || {};
    var source = p.variable_source || (el.type === 'variable_icon' ? 'weather' : 'date');
    if (source !== 'calendar') return;
    var baseIndex = Math.max(0, Math.min(29, Number(p.calendar_event_index ?? p.day_offset ?? p.weather_day_offset) || 0));
    if (el.repeat && el.repeat.group) {
      var count = Math.max(1, Math.min(30, Number(widgetProps.max_events) || Number(el.repeat.count) || 5));
      // The first repeated row intentionally starts after the non-repeated event.
      required = Math.max(required, baseIndex + count + 1);
    } else {
      required = Math.max(required, baseIndex + 1);
    }
  });
  return Math.max(1, Math.min(30, required));
}

function ripleyCalendarOverrideMatches(event, override) {
  var type = String(override && (override.match_type || override.match) || (override && override.uid ? 'uid' : 'title')).toLowerCase();
  var value = String(override && (override.match_value || override.value || (type === 'uid' ? override.uid : override.title)) || '').trim();
  if (!value) return false;
  if (override.source_date && String(override.source_date) !== String(event.source_date || '')) return false;
  if (type === 'uid') return String(event.uid || '').trim() === value;
  return String(event.summary || '').trim().toLocaleLowerCase() === value.toLocaleLowerCase();
}
function ripleyApplyCalendarOverrides(events, overrides, timeFormat) {
  var list = Array.isArray(overrides) ? overrides : [];
  return (Array.isArray(events) ? events : []).map(function(event) {
    var override = list.find(function(item) { return ripleyCalendarOverrideMatches(event, item); });
    if (!override) return event;
    var date = /^\d{4}-\d{2}-\d{2}$/.test(String(override.date || '')) ? String(override.date) : event.date;
    var time = event.time;
    var corrected = String(override.time || '');
    var match = corrected.match(/^(\d{1,2}):(\d{2})$/);
    if (match) {
      var hour = Number(match[1]), minute = Number(match[2]);
      if (hour >= 0 && hour <= 23 && minute >= 0 && minute <= 59) {
        time = timeFormat === '24' ? String(hour).padStart(2, '0') + ':' + String(minute).padStart(2, '0') : (hour % 12 || 12) + ':' + String(minute).padStart(2, '0') + ' ' + (hour >= 12 ? 'PM' : 'AM');
      }
    }
    return Object.assign({}, event, {date: date, time: time, sort_time: match ? Number(match[1]) * 60 + Number(match[2]) : event.sort_time, override_applied: true});
  });
}
function ripleyCalendarTimeZone(raw) {
  var match = String(raw || '').match(/(?:^|\n)X-WR-TIMEZONE:([^\n]+)/i);
  var candidate = match && match[1] ? match[1].trim() : '';
  if (!candidate) candidate = (Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC');
  try { new Intl.DateTimeFormat('en-US', {timeZone: candidate}).format(); return candidate; } catch (_) { return 'UTC'; }
}
function ripleyCalendarParts(value, property, timeZone) {
  var text = String(value || '').replace(/\r$/, ''), dateOnly = text.match(/^(\d{4})(\d{2})(\d{2})$/);
  if (dateOnly) return {date: dateOnly[1] + '-' + dateOnly[2] + '-' + dateOnly[3], time: 'All day', sortTime: 0};
  var local = text.match(/^(\d{4})(\d{2})(\d{2})T(\d{2})(\d{2})/);
  if (!local) return null;
  var date = local[1] + '-' + local[2] + '-' + local[3], hh = Number(local[4]), mm = local[5], displayDate = date, displayHour = hh, displayMinute = mm;
  if (/Z$/i.test(text)) {
    var instant = new Date(Date.UTC(Number(local[1]), Number(local[2]) - 1, Number(local[3]), hh, Number(mm), 0));
    var parts = new Intl.DateTimeFormat('en-US', {timeZone: timeZone, year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hourCycle: 'h23'}).formatToParts(instant).reduce(function(out, part) { out[part.type] = part.value; return out; }, {});
    displayDate = parts.year + '-' + parts.month + '-' + parts.day; displayHour = Number(parts.hour); displayMinute = parts.minute;
  }
  var minuteNumber = Number(displayMinute), time = String(displayHour).padStart(2, '0') + ':' + String(displayMinute).padStart(2, '0');
  if (property && /TZID=/i.test(property)) {
    // DTSTART;TZID=... is already a wall-clock value in that calendar zone.
    // Google Calendar exports this form for events whose local time was edited.
    time = String(displayHour).padStart(2, '0') + ':' + String(displayMinute).padStart(2, '0');
  }
  return {date: displayDate, time: time, hour: displayHour, minute: minuteNumber, sortTime: displayHour * 60 + minuteNumber};
}
function ripleyCalendarTodayKey(timeZone) {
  var parts = new Intl.DateTimeFormat('en-US', {timeZone: timeZone, year: 'numeric', month: '2-digit', day: '2-digit'}).formatToParts(new Date()).reduce(function(out, part) { out[part.type] = part.value; return out; }, {});
  return parts.year + '-' + parts.month + '-' + parts.day;
}
function ripleyParseCalendarText(raw, maxEvents, timeFormat, overrides) {
  var unfolded = String(raw || '').replace(/\r?\n[ \t]/g, ''), out = [], timeZone = ripleyCalendarTimeZone(unfolded);
  var blocks = unfolded.match(/BEGIN:VEVENT[\s\S]*?END:VEVENT/g) || [];
  blocks.forEach(function(block) {
    var startMatch = block.match(/(?:^|\n)(DTSTART(?:;[^:]+)?):([^\n]+)/), start = startMatch && startMatch[2];
    if (start) start = start.replace(/\r$/, '');
    var uid = (block.match(/(?:^|\n)UID:(.*)/) || [,''])[1].trim();
    var summary = (block.match(/(?:^|\n)SUMMARY:(.*)/) || [,''])[1].trim();
    var location = (block.match(/(?:^|\n)LOCATION:(.*)/) || [,''])[1].trim();
    if (!start || !summary) return;
    var parsed = ripleyCalendarParts(start, startMatch && startMatch[1], timeZone);
    if (!parsed) return;
    out.push({uid: uid, source_start: start, source_date: parsed.date, summary: summary, location: location, time: timeFormat === '24' || parsed.time === 'All day' ? parsed.time : (parsed.hour % 12 || 12) + ':' + String(parsed.minute).padStart(2, '0') + ' ' + (parsed.hour >= 12 ? 'PM' : 'AM'), date: parsed.date, sort_time: parsed.sortTime});
  });
  out = ripleyApplyCalendarOverrides(out, overrides, timeFormat);
  var todayKey = ripleyCalendarTodayKey(timeZone);
  return out.filter(function(event){ return event.date >= todayKey; }).sort(function(a,b){return a.date.localeCompare(b.date) || (Number(a.sort_time) || 0) - (Number(b.sort_time) || 0) || a.summary.localeCompare(b.summary);}).slice(0, Math.max(1, Math.min(30, Number(maxEvents) || 7)));
}
async function ripleyLoadCalendarData(widgetProps, layoutId, widgetId) {
  if (!layoutId || !widgetId || widgetProps._calendar_source_configured !== true || !Array.isArray(widgetProps.template_elements) || !widgetProps.template_elements.length) return [];
  try {
    var response = await playerFetch('/api/ics-proxy?layout_id=' + encodeURIComponent(layoutId) + '&widget_id=' + encodeURIComponent(widgetId), {cache:'no-store'});
    if (!response.ok) throw new Error('calendar ' + response.status);
    widgetProps._calendar_events = ripleyParseCalendarText(await readPlayerTextBounded(response), ripleyCalendarRequiredEventCount(widgetProps), widgetProps.time_format === '24' ? '24' : '12', widgetProps.calendar_time_overrides);
  } catch (_) { widgetProps._calendar_events = []; }
  return widgetProps._calendar_events;
}

// Phase 4: ripleyLoadTrafficData moved into the screentra.traffic add-on frame (addon-packages/screentra-traffic).

async function ripleyHydrateTrafficTemplates(layout) {
  var widgets = layout && Array.isArray(layout.widgets) ? layout.widgets : [];
  await Promise.all(widgets.filter(function(widget) {
    return widget && String(widget.widget_type || widget.type || '').toLowerCase() === 'traffic' && widget.props && widget.props.preset;
  }).map(async function(widget) {
    try {
      var response = await playerFetch('/api/widget-presets/' + encodeURIComponent(widget.props.preset), {cache:'no-store'});
      if (!response.ok) return;
      var preset = await readPlayerJsonBounded(response);
      var presetProps = preset && preset.props_json;
      if (typeof presetProps === 'string') presetProps = JSON.parse(presetProps || '{}');
      if (!presetProps || !Array.isArray(presetProps.template_elements)) return;
      widget.props.template_elements = presetProps.template_elements;
      if (presetProps.template_width != null) widget.props.template_width = presetProps.template_width;
      if (presetProps.template_height != null) widget.props.template_height = presetProps.template_height;
      if (presetProps.snap_grid != null) widget.props.snap_grid = presetProps.snap_grid;
    } catch (_) { /* retain the layout's last embedded template during outages */ }
  }));
  return layout;
}

function injectInstalledFontsIntoIframes(root) {
  if (!root) return;
  root.querySelectorAll('iframe').forEach(function(frame) {
    frame.addEventListener('load', function() {
      try {
        playerFetch('/api/fonts/installed').then(function(r){ return r.ok ? readPlayerJsonBounded(r) : []; }).then(function(fonts) {
          if (!frame.contentDocument || !Array.isArray(fonts)) return;
          var style = frame.contentDocument.createElement('style');
          style.textContent = fonts.map(function(f) {
            var family = String(f.family || '').replace(/["\\]/g, '');
            var url = String(f.url || '').replace(/[\'"\\]/g, '');
            return family && url ? '@font-face{font-family:"' + family + '";font-weight:' + (f.weight || 400) + ';font-style:normal;src:url("' + url + '") format("woff2");font-display:swap;}' : '';
          }).join('');
          frame.contentDocument.head.appendChild(style);
        }).catch(function(){});
      } catch (_) {}
    }, { once: true });
  });
}

// Generic widget slot.  Add-ons register a renderer for a widget_type string
// (optionally aliasing a legacy type name); buildWidgetHTML falls through to it
// for any type it does not render itself.  Empty by default, so rendering of
// the built-in widget types is unchanged.
var ripleyWidgetRegistry = (function() {
  var renderers = Object.create(null);
  var aliases = Object.create(null);
  function resolve(type) { return aliases[type] || type; }
  return {
    register: function(type, render) {
      if (typeof type === 'string' && type && typeof render === 'function') renderers[type] = render;
    },
    alias: function(from, to) {
      if (typeof from === 'string' && typeof to === 'string' && from && to) aliases[from] = to;
    },
    has: function(type) { return !!renderers[resolve(type)]; },
    render: function(w, props) {
      var fn = renderers[resolve(w.widget_type)];
      if (!fn) return '';
      try { var out = fn(w, props); return out == null ? '' : String(out); } catch (e) { return ''; }
    }
  };
})();
if (typeof window !== 'undefined') window.ScreentraWidgetRegistry = ripleyWidgetRegistry;

// Phase 3: widgets that are first-party add-ons (weather) render as a slot that is filled with the add-on's
// sandboxed frame through the host shell (static/js/addon-widget-host.js), from the add-on's *public*
// descriptor and channels (players have no session).  A MutationObserver mounts slots wherever the player
// or Layout Preview puts the rendered HTML, and unmounts frames whose slot left the document.
var ripleyAddonSlots = (function() {
  var slotProps = Object.create(null), seq = 0, mounted = [];
  function props(p, type) {
    var out = { _widget_type: type };
    // Data the core used to attach (_weather*, _traffic_data*) is the frame's own business now.
    Object.keys(p || {}).forEach(function(k) { if (k.indexOf('_weather') !== 0 && k.indexOf('_traffic_data') !== 0) out[k] = p[k]; });
    var addonFonts = typeof ripleyAddonFontsFor === 'function' ? ripleyAddonFontsFor(p) : [];
    if (addonFonts.length) out._fonts = addonFonts;
    return out;
  }
  function slotHTML(addonId, componentId, p) {
    seq += 1;
    var key = 's' + seq;
    slotProps[key] = p || {};
    return '<div class="ripley-addon-slot" data-addon-slot="' + key + '" data-addon-id="' + ripleyTplEsc(addonId) + '" data-addon-component="' + ripleyTplEsc(componentId) + '" style="position:relative;width:100%;height:100%;"></div>';
  }
  function fetchJson(url) {
    var headers = playerConditionalHeaders(url);
    return window.fetch(url, { cache: 'no-store', credentials: 'omit', headers: headers }).then(function(r) {
      var cached = playerConditionalCache[url];
      if (r.status === 304 && cached) return { status: 200, json: cached.json };
      // Bounded like every other player read (descriptors and channel payloads are capped server-side too).
      return readPlayerTextBounded(r, 1536 * 1024).then(function(text) {
        var j = null;
        try { j = JSON.parse(text); } catch (_) {}
        if (r.status >= 200 && r.status < 300) playerRememberConditional(url, r, j);
        return { status: r.status, json: j };
      }, function() { return { status: r.status, json: null }; });
    });
  }
  // Phase 5: camera media tickets.  The page holds the player capability; the frame only gets the ticket URL.
  function mediaTicket(addonId, stream) {
    if (!PLAYER_CLIENT_ID || !PLAYER_CAPABILITY) return Promise.resolve({ code: 'unavailable' });
    var url = '/api/addons/' + encodeURIComponent(addonId) + '/media/' + encodeURIComponent(stream) + '/ticket?client_id=' + encodeURIComponent(PLAYER_CLIENT_ID);
    return window.fetch(url, { cache: 'no-store', credentials: 'omit', headers: { 'X-SCREENTRA-PLAYER-CAPABILITY': PLAYER_CAPABILITY } }).then(function(r) {
      if (r.status === 403) return { code: 'forbidden' };
      if (r.status !== 200) return { code: 'unavailable' };
      return readPlayerTextBounded(r, 4096).then(function(text) { try { return JSON.parse(text); } catch (_) { return { code: 'unavailable' }; } });
    });
  }
  function sweep() {
    mounted = mounted.filter(function(m) {
      if (m.node.isConnected) return true;
      delete slotProps[m.key];
      try { if (m.handle) m.handle.destroy('removed'); } catch (_) {}
      return false;
    });
  }
  function mountAll(root) {
    sweep();
    var Host = typeof window !== 'undefined' ? window.ScreentraAddonWidgetHost : null;
    if (!Host || !root || !root.querySelectorAll) return;
    Array.prototype.forEach.call(root.querySelectorAll('[data-addon-slot]:not([data-addon-mounted])'), function(node) {
      node.setAttribute('data-addon-mounted', '1');
      var key = node.getAttribute('data-addon-slot');
      var entry = { node: node, key: key, handle: null };
      mounted.push(entry);
      Host.mountPublicWidget(node, node.getAttribute('data-addon-id'), node.getAttribute('data-addon-component'),
        { props: slotProps[key] || {}, size: { w: node.clientWidth, h: node.clientHeight } }, { fetchJson: fetchJson, mediaTicket: mediaTicket })
        .then(function(handle) {
          if (!node.isConnected) { handle.destroy('removed'); return; }
          entry.handle = handle;
        }, function(e) {
          try { lg('add-on widget ' + node.getAttribute('data-addon-id') + ' unavailable: ' + (e && e.message ? e.message : e)); } catch (_) {}
        });
    });
  }
  if (typeof MutationObserver !== 'undefined' && typeof document !== 'undefined' && document.documentElement && document.documentElement.nodeType) {
    var queued = false;
    new MutationObserver(function() {
      if (queued) return;
      queued = true;
      setTimeout(function() { queued = false; mountAll(document); }, 0);
    }).observe(document.documentElement, { childList: true, subtree: true });
  }
  return { props: props, slotHTML: slotHTML, mountAll: mountAll };
})();

// Fractions iff all four finite values are in [0,1]; a tiny top-left 1%×1% is indistinguishable and accepted, 1 counts, any >1 or negative/missing/non-finite means percent. All-zero is fractional (callers retain the size guard).
function ripleyGeometryIsFraction(x, y, w, h) {
  return [x, y, w, h].every(function(v) { return Number.isFinite(v) && v >= 0 && v <= 1; });
}

function ripleyButtonContrast(color) {
  var m = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(String(color || '').trim());
  if (!m) return '#ffffff';
  var h = m[1];
  if (h.length === 3) h = h[0] + h[0] + h[1] + h[1] + h[2] + h[2];
  var r = parseInt(h.slice(0, 2), 16), g = parseInt(h.slice(2, 4), 16), b = parseInt(h.slice(4, 6), 16);
  var luminance = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255;
  return luminance > 0.58 ? '#0f172a' : '#ffffff';
}
function ripleyButtonImageUrl(value) {
  var s = ripleySafeUrl(value);
  if (!s || /[()"'\s]/.test(s)) return '';
  return s;
}
function ripleyButtonLabel(p) {
  return (p.action === 'page_switch' && /^go to page$/i.test(String(p.label || ''))) ? 'Go to layout' : (p.label || 'Button');
}
function ensureButtonStyles() {
  try {
    if (typeof document === 'undefined' || !document.getElementById || !document.createElement) return;
    if (document.getElementById('ripley-button-styles')) return;
    var style = document.createElement('style');
    if (!style) return;
    style.id = 'ripley-button-styles';
    style.textContent = '.interactive-live-button{cursor:pointer;position:relative;}'
      + '.interactive-live-button:active:not(:disabled){filter:brightness(.82);transform:translateY(1px);}'
      + '.interactive-live-button:disabled{opacity:.55;filter:grayscale(.35) brightness(.9);cursor:default;}'
      + '.interactive-button-label-hidden{position:absolute;width:1px;height:1px;padding:0;margin:-1px;overflow:hidden;clip:rect(0,0,0,0);white-space:nowrap;border:0;}';
    var parent = document.head || document.documentElement;
    if (parent && parent.appendChild) parent.appendChild(style);
  } catch (_) {}
}
function ripleyInteractiveButtonHTML(w) {
  ensureButtonStyles();
  var p = w.props || {};
  var label = ripleyButtonLabel(p);
  var appearance = p.appearance === 'color' || p.appearance === 'image' ? p.appearance : 'default';
  var action = p.action === 'submit_page' ? 'submit_page' : (p.action === 'play_sound' ? 'play_sound' : (p.action === 'print_label' ? 'print_label' : 'page_switch'));
  var attrs = ' data-interactive-action="' + action + '" data-interactive-target-page="' + ripleyTplEsc(p.targetPageId || p.targetLayoutId || '') + '" data-interactive-sound-id="' + ripleyTplEsc(p.targetSoundWidgetId || '') + '"';
  // Unstyled buttons match the 0.1.21-rc.1 markup: content-sized, centered by the
  // widget flex box, so a two-line label is not clipped by a stretched button.
  if (appearance === 'image') {
    var url = ripleyButtonImageUrl(p.image_url || p.imageUrl || '');
    if (!url) appearance = 'default';
  }
  if (appearance === 'default') {
    return '<button class="interactive-live-button"' + attrs + ' style="font-size:' + ripleyResponsiveFontCss(Number(p.fontSize||28)) + ';padding:.7em 1.1em;border:0;border-radius:.7em;background:#2563eb;color:white;font-weight:800;">' + ripleyTplEsc(label) + '</button>';
  }
  var style = 'font-size:' + ripleyResponsiveFontCss(Number(p.fontSize || 28)) + ';padding:.4em .6em;border:0;border-radius:.7em;font-weight:800;width:100%;box-sizing:border-box;display:flex;align-items:center;justify-content:center;text-align:center;white-space:normal;line-height:1.15;';
  var extra = '';
  if (appearance === 'image') {
    extra = ' interactive-button-image';
    style += 'background:#0f172a center/cover no-repeat url("' + ripleyTplEsc(ripleyButtonImageUrl(p.image_url || p.imageUrl || '')) + '");color:transparent;';
  } else {
    var bg = ripleyCssColor(p.background || p.background_color, '#2563eb');
    var fg = String(p.text_color || '').trim();
    if (!/^#[0-9a-f]{3,8}$/i.test(fg) || p.text_color_auto === true) fg = ripleyButtonContrast(bg);
    else fg = ripleyCssColor(fg, ripleyButtonContrast(bg));
    style += 'background:' + bg + ';color:' + fg + ';';
  }
  var hidden = appearance === 'image' ? ' interactive-button-label-hidden' : '';
  return '<button type="button" class="interactive-live-button' + extra + '" aria-label="' + ripleyTplEsc(label) + '"' + attrs + ' style="' + style + '"><span class="interactive-button-label' + hidden + '" style="white-space:normal;text-align:center;">' + ripleyTplEsc(label) + '</span></button>';
}
function ripleyButtonOpacity(value) {
  var n = typeof value === 'number' || (typeof value === 'string' && value.trim()) ? Number(value) : NaN;
  return Number.isFinite(n) ? Math.round(Math.max(0, Math.min(100, n))) / 100 : 1;
}
function ripleySheetHex(value) {
  var s = String(value == null ? '' : value).trim();
  return /^#[0-9a-f]{3,8}$/i.test(s) ? s : '';
}
function ripleySheetHasCustomColors(p) {
  p = p || {};
  return ['background', 'header_background', 'header_color', 'zebra_color', 'border_color', 'color'].some(function(key) {
    return !!ripleySheetHex(p[key]);
  });
}
function ripleySheetDefaults(p) {
  var dark = !ripleySheetHasCustomColors(p) && String((p && p.display_theme) || '').toLowerCase() === 'dark';
  return dark
    ? { background: '#0d1117', header_background: '#21262d', header_color: '#f0f6fc', zebra_color: '#161b22', border_color: '#30363d', color: '#e6edf3' }
    : { background: '#ffffff', header_background: '#e7e6e6', header_color: '#1f1f1f', zebra_color: '#f3f3f3', border_color: '#b1b1b1', color: '#1f1f1f' };
}
function ripleySheetOpacity(value) {
  var n = typeof value === 'number' || (typeof value === 'string' && String(value).trim()) ? Number(value) : NaN;
  return Number.isFinite(n) ? Math.round(Math.max(0, Math.min(100, n))) / 100 : 1;
}
function ripleySheetNamedRgb(name) {
  var table = {
    aliceblue: 'f0f8ff', antiquewhite: 'faebd7', aqua: '00ffff', aquamarine: '7fffd4', azure: 'f0ffff',
    beige: 'f5f5dc', bisque: 'ffe4c4', black: '000000', blanchedalmond: 'ffebcd', blue: '0000ff',
    blueviolet: '8a2be2', brown: 'a52a2a', burlywood: 'deb887', cadetblue: '5f9ea0', chartreuse: '7fff00',
    chocolate: 'd2691e', coral: 'ff7f50', cornflowerblue: '6495ed', cornsilk: 'fff8dc', crimson: 'dc143c',
    cyan: '00ffff', darkblue: '00008b', darkcyan: '008b8b', darkgoldenrod: 'b8860b', darkgray: 'a9a9a9',
    darkgreen: '006400', darkgrey: 'a9a9a9', darkkhaki: 'bdb76b', darkmagenta: '8b008b', darkolivegreen: '556b2f',
    darkorange: 'ff8c00', darkorchid: '9932cc', darkred: '8b0000', darksalmon: 'e9967a', darkseagreen: '8fbc8f',
    darkslateblue: '483d8b', darkslategray: '2f4f4f', darkslategrey: '2f4f4f', darkturquoise: '00ced1',
    darkviolet: '9400d3', deeppink: 'ff1493', deepskyblue: '00bfff', dimgray: '696969', dimgrey: '696969',
    dodgerblue: '1e90ff', firebrick: 'b22222', floralwhite: 'fffaf0', forestgreen: '228b22', fuchsia: 'ff00ff',
    gainsboro: 'dcdcdc', ghostwhite: 'f8f8ff', gold: 'ffd700', goldenrod: 'daa520', gray: '808080',
    green: '008000', greenyellow: 'adff2f', grey: '808080', honeydew: 'f0fff0', hotpink: 'ff69b4',
    indianred: 'cd5c5c', indigo: '4b0082', ivory: 'fffff0', khaki: 'f0e68c', lavender: 'e6e6fa',
    lavenderblush: 'fff0f5', lawngreen: '7cfc00', lemonchiffon: 'fffacd', lightblue: 'add8e6', lightcoral: 'f08080',
    lightcyan: 'e0ffff', lightgoldenrodyellow: 'fafad2', lightgray: 'd3d3d3', lightgreen: '90ee90',
    lightgrey: 'd3d3d3', lightpink: 'ffb6c1', lightsalmon: 'ffa07a', lightseagreen: '20b2aa', lightskyblue: '87cefa',
    lightslategray: '778899', lightslategrey: '778899', lightsteelblue: 'b0c4de', lightyellow: 'ffffe0',
    lime: '00ff00', limegreen: '32cd32', linen: 'faf0e6', magenta: 'ff00ff', maroon: '800000',
    mediumaquamarine: '66cdaa', mediumblue: '0000cd', mediumorchid: 'ba55d3', mediumpurple: '9370db',
    mediumseagreen: '3cb371', mediumslateblue: '7b68ee', mediumspringgreen: '00fa9a', mediumturquoise: '48d1cc',
    mediumvioletred: 'c71585', midnightblue: '191970', mintcream: 'f5fffa', mistyrose: 'ffe4e1', moccasin: 'ffe4b5',
    navajowhite: 'ffdead', navy: '000080', oldlace: 'fdf5e6', olive: '808000', olivedrab: '6b8e23',
    orange: 'ffa500', orangered: 'ff4500', orchid: 'da70d6', palegoldenrod: 'eee8aa', palegreen: '98fb98',
    paleturquoise: 'afeeee', palevioletred: 'db7093', papayawhip: 'ffefd5', peachpuff: 'ffdab9', peru: 'cd853f',
    pink: 'ffc0cb', plum: 'dda0dd', powderblue: 'b0e0e6', purple: '800080', rebeccapurple: '663399',
    red: 'ff0000', rosybrown: 'bc8f8f', royalblue: '4169e1', saddlebrown: '8b4513', salmon: 'fa8072',
    sandybrown: 'f4a460', seagreen: '2e8b57', seashell: 'fff5ee', sienna: 'a0522d', silver: 'c0c0c0',
    skyblue: '87ceeb', slateblue: '6a5acd', slategray: '708090', slategrey: '708090', snow: 'fffafa',
    springgreen: '00ff7f', steelblue: '4682b4', tan: 'd2b48c', teal: '008080', thistle: 'd8bfd8',
    tomato: 'ff6347', turquoise: '40e0d0', violet: 'ee82ee', wheat: 'f5deb3', white: 'ffffff',
    whitesmoke: 'f5f5f5', yellow: 'ffff00', yellowgreen: '9acd32'
  };
  var hex = table[String(name || '').toLowerCase()];
  return hex ? ripleySheetParseColor('#' + hex) : null;
}
function ripleySheetChannel(value, scale) {
  var raw = String(value == null ? '' : value).trim();
  if (!raw) return NaN;
  if (raw.charAt(raw.length - 1) === '%') return (Number(raw.slice(0, -1)) / 100) * scale;
  return Number(raw);
}
function ripleySheetHueRgb(h, s, l) {
  var hue = ((Number(h) % 360) + 360) % 360;
  var sat = Math.max(0, Math.min(1, s > 1 ? s / 100 : s));
  var lit = Math.max(0, Math.min(1, l > 1 ? l / 100 : l));
  var a = sat * Math.min(lit, 1 - lit);
  function f(n) {
    var k = (n + hue / 30) % 12;
    return lit - a * Math.max(Math.min(k - 3, 9 - k, 1), -1);
  }
  return { r: Math.round(f(0) * 255), g: Math.round(f(8) * 255), b: Math.round(f(4) * 255) };
}
function ripleySheetParseColor(value) {
  var s = String(value == null ? '' : value).trim();
  if (!s) return null;
  if (s.toLowerCase() === 'transparent') return { r: 0, g: 0, b: 0, a: 0 };
  var hex = s.match(/^#([0-9a-f]{3,8})$/i);
  if (hex) {
    var h = hex[1];
    if (h.length === 3 || h.length === 4) {
      return {
        r: parseInt(h.charAt(0) + h.charAt(0), 16),
        g: parseInt(h.charAt(1) + h.charAt(1), 16),
        b: parseInt(h.charAt(2) + h.charAt(2), 16),
        a: h.length === 4 ? parseInt(h.charAt(3) + h.charAt(3), 16) / 255 : 1
      };
    }
    if (h.length === 6 || h.length === 8) {
      return {
        r: parseInt(h.slice(0, 2), 16),
        g: parseInt(h.slice(2, 4), 16),
        b: parseInt(h.slice(4, 6), 16),
        a: h.length === 8 ? parseInt(h.slice(6, 8), 16) / 255 : 1
      };
    }
  }
  var rgb = s.match(/^rgba?\(\s*([^\s,)/]+)\s*[, ]\s*([^\s,)/]+)\s*[, ]\s*([^\s,)/]+)(?:\s*[,/]\s*([^\s,)/]+))?\s*\)$/i);
  if (rgb) {
    var r = ripleySheetChannel(rgb[1], 255);
    var g = ripleySheetChannel(rgb[2], 255);
    var b = ripleySheetChannel(rgb[3], 255);
    var a = rgb[4] == null ? 1 : ripleySheetChannel(rgb[4], 1);
    if (![r, g, b, a].every(Number.isFinite)) return null;
    if (String(rgb[4] || '').slice(-1) === '%') a = Number(String(rgb[4]).slice(0, -1)) / 100;
    return { r: Math.round(r), g: Math.round(g), b: Math.round(b), a: Math.max(0, Math.min(1, a)) };
  }
  var hsl = s.match(/^hsla?\(\s*([^\s,)/]+)\s*[, ]\s*([^\s,)/]+)\s*[, ]\s*([^\s,)/]+)(?:\s*[,/]\s*([^\s,)/]+))?\s*\)$/i);
  if (hsl) {
    var converted = ripleySheetHueRgb(parseFloat(hsl[1]), parseFloat(hsl[2]), parseFloat(hsl[3]));
    var ha = hsl[4] == null ? 1 : ripleySheetChannel(hsl[4], 1);
    if (String(hsl[4] || '').slice(-1) === '%') ha = Number(String(hsl[4]).slice(0, -1)) / 100;
    if (![converted.r, converted.g, converted.b, ha].every(Number.isFinite)) return null;
    return { r: converted.r, g: converted.g, b: converted.b, a: Math.max(0, Math.min(1, ha)) };
  }
  return ripleySheetNamedRgb(s);
}
function ripleySheetCssAlpha(value) {
  var n = Math.round(Math.max(0, Math.min(1, Number(value) || 0)) * 1000) / 1000;
  return String(n);
}
function ripleySheetFadeColor(value, opacity) {
  var parsed = ripleySheetParseColor(value);
  if (!parsed) return value;
  var factor = Number.isFinite(Number(opacity)) ? Math.max(0, Math.min(1, Number(opacity))) : 1;
  return 'rgba(' + parsed.r + ', ' + parsed.g + ', ' + parsed.b + ', ' + ripleySheetCssAlpha(parsed.a * factor) + ')';
}
function ripleySheetFontSize(value) {
  var n = Number(value);
  return Number.isFinite(n) && n > 0 ? Math.max(8, Math.min(72, Math.round(n))) : 0;
}
function ripleySheetStyleAttr(p) {
  p = p || {};
  var defaults = ripleySheetDefaults(p);
  var opacity = ripleySheetOpacity(p.opacity);
  var bg = ripleySheetFadeColor(ripleyCssColor(p.background, defaults.background), opacity);
  var headerBg = ripleySheetFadeColor(ripleyCssColor(p.header_background, defaults.header_background), opacity);
  var headerColor = ripleyCssColor(p.header_color, defaults.header_color);
  var zebra = ripleySheetFadeColor(ripleyCssColor(p.zebra_color, defaults.zebra_color), opacity);
  var border = ripleySheetFadeColor(ripleyCssColor(p.border_color, defaults.border_color), opacity);
  var color = ripleyCssColor(p.color, defaults.color);
  var fontSize = ripleySheetFontSize(p.font_size);
  var fontFamily = ripleyCssFontFamily(p.font_family || p.fontFamily);
  var style = '--sc-sheet-bg:' + bg + ';--sc-sheet-header-bg:' + headerBg + ';--sc-sheet-header-color:' + headerColor + ';--sc-sheet-zebra-bg:' + zebra + ';--sc-sheet-border:' + border + ';--sc-sheet-color:' + color + ';--sc-sheet-opacity:' + opacity + ';';
  if (fontSize) style += '--sc-sheet-font-size:' + ripleyResponsiveFontCss(fontSize) + ';';
  if (fontFamily) style += '--sc-sheet-font-family:' + fontFamily + ';';
  return style;
}
function ripleySheetClassName(extra) {
  return 'sc-sheet' + (extra ? ' ' + extra : '');
}
function ripleyBindSheetKeyboard(node) {
  var root = node && (node.closest('.ly') || node.closest('#stage') || node.closest('#player') || node.parentElement);
  while (root && typeof root.__keyboardBindValueInputs !== 'function') root = root.parentElement;
  if (root && typeof root.__keyboardBindValueInputs === 'function') root.__keyboardBindValueInputs();
}
function ripleySheetDisplayValue(value) {
  if (value == null) return '';
  if (Array.isArray(value)) return value.map(String).join(', ');
  if (typeof value === 'boolean') return value ? 'Yes' : 'No';
  return String(value);
}
var ripleyServerTimeZone = '';
var ripleyServerTimeZonePending = null;
function ripleySheetDateTimeApi() {
  if (typeof DataTableDateTime !== 'undefined' && DataTableDateTime) return DataTableDateTime;
  if (typeof window !== 'undefined' && window.DataTableDateTime) return window.DataTableDateTime;
  return null;
}
function ripleyEnsureServerTimeZone() {
  if (ripleyServerTimeZone) return Promise.resolve(ripleyServerTimeZone);
  if (ripleyServerTimeZonePending) return ripleyServerTimeZonePending;
  var fetcher = typeof playerFetch === 'function' ? playerFetch : (typeof fetch === 'function' ? fetch : null);
  if (!fetcher) return Promise.resolve('');
  ripleyServerTimeZonePending = fetcher('/api/system/time', { cache: 'no-store' }).then(function(response) {
    if (!response || !response.ok) return null;
    if (typeof readPlayerJsonBounded === 'function') return readPlayerJsonBounded(response);
    return null;
  }).then(function(info) {
    ripleyServerTimeZone = info && info.timezone ? String(info.timezone) : '';
    return ripleyServerTimeZone;
  }).catch(function() { return ''; }).then(function(tz) {
    ripleyServerTimeZonePending = null;
    return tz;
  });
  return ripleyServerTimeZonePending;
}
function ripleySheetDateTimeConfig(node) {
  var api = ripleySheetDateTimeApi();
  var raw = node && node.getAttribute ? node.getAttribute('data-sheet-datetime') : '';
  var parsed = {};
  if (raw) {
    try { parsed = JSON.parse(raw) || {}; } catch (_) { parsed = {}; }
  }
  var config = api ? api.configFromProps({
    display_datetime_formats: parsed.formats,
    display_datetime_custom: parsed.custom,
    display_datetime_tz: parsed.tz,
    display_columns: parsed.columns,
  }, { serverTimeZone: ripleyServerTimeZone }) : parsed;
  if (node) node.__sheetDatetime = config;
  return config;
}
function ripleySheetColumnKey(colIndex, data, node) {
  if (data && Array.isArray(data.column_keys) && data.column_keys[colIndex]) return String(data.column_keys[colIndex]);
  if (data && Array.isArray(data.edit_fields) && data.edit_fields[colIndex] && data.edit_fields[colIndex].key) return String(data.edit_fields[colIndex].key);
  var config = (node && node.__sheetDatetime) || {};
  if (Array.isArray(config.columns) && config.columns[colIndex]) return String(config.columns[colIndex]);
  return '';
}
function ripleyFormatSheetCell(value, colIndex, node, data) {
  var raw = ripleySheetDisplayValue(value);
  var api = ripleySheetDateTimeApi();
  if (!api) return raw;
  var config = (node && node.__sheetDatetime) || ripleySheetDateTimeConfig(node);
  config.serverTimeZone = ripleyServerTimeZone;
  return api.formatCell(value == null ? '' : value, config, ripleySheetColumnKey(colIndex, data, node));
}
function ripleySheetControlValue(control) {
  if (!control) return '';
  if (control.type === 'checkbox') return control.checked;
  if (control.multiple) return Array.from(control.selectedOptions).map(function(option) { return option.value; });
  if (control.type === 'number' && control.value !== '') return Number(control.value);
  return control.value;
}
function ripleySheetMakeEditor(field, rawValue, label) {
  var type = String((field && field.type) || 'text').toLowerCase();
  var control;
  if (type === 'bool' || type === 'boolean') {
    control = document.createElement('input');
    control.type = 'checkbox';
    control.checked = rawValue === true || rawValue === 'true' || rawValue === '1' || rawValue === 'Yes';
  } else if ((type === 'select' || type === 'multiselect') && Array.isArray(field.config && field.config.options)) {
    control = document.createElement('select');
    control.multiple = type === 'multiselect';
    field.config.options.forEach(function(option) {
      var value = typeof option === 'string' ? option : String(option.value ?? option.label ?? '');
      var optionLabel = typeof option === 'string' ? option : String(option.label ?? option.value ?? '');
      var item = document.createElement('option');
      item.value = value;
      item.textContent = optionLabel;
      control.appendChild(item);
    });
    if (type === 'multiselect') {
      var selected = Array.isArray(rawValue) ? rawValue.map(String) : [];
      Array.from(control.options).forEach(function(option) { option.selected = selected.includes(option.value); });
    } else control.value = rawValue == null ? '' : String(rawValue);
  } else if (type === 'long_text') {
    control = document.createElement('textarea');
    control.rows = 2;
    control.value = rawValue == null ? '' : String(rawValue);
    control.setAttribute('data-interactive-value', 'value');
  } else {
    control = document.createElement('input');
    control.type = type === 'date' ? 'date' : (type === 'number' || type === 'integer' ? 'number' : 'text');
    if (control.type === 'number') control.step = type === 'integer' ? '1' : 'any';
    // Date/time cells edit the stored ISO value, never the display-only formatted string.
    control.value = rawValue == null ? '' : String(rawValue);
    control.setAttribute('data-interactive-value', 'value');
  }
  control.className = 'sc-sheet-editor';
  control.setAttribute('data-table-edit-key', field.key);
  control.setAttribute('aria-label', String(label || field.key));
  return control;
}
function ripleyRenderDataTable(node, columns, rows, data, mode, clientId) {
  var editable = mode === 'player' && node.dataset.tableDisplayEditable === '1' && Array.isArray(data.record_ids) && Array.isArray(data.row_versions) && Array.isArray(data.edit_fields);
  var allowed = Array.isArray(data.editable_columns) ? data.editable_columns : (editable ? data.edit_fields.map(function(field) { return field && field.key; }).filter(Boolean) : []);
  ripleySheetDateTimeConfig(node);
  node.className = ripleySheetClassName();
  var table = document.createElement('table');
  table.className = 'sc-sheet-table';
  var head = table.createTHead().insertRow();
  var requiredCols = Array.isArray(data.required_columns) ? data.required_columns : [];
  columns.forEach(function(label, index) {
    var cell = document.createElement('th');
    cell.scope = 'col';
    cell.textContent = label;
    var key = ripleySheetColumnKey(index, data, node);
    if (key && requiredCols.indexOf(key) !== -1) {
      var mark = document.createElement('span');
      mark.className = 'sc-sheet-required';
      mark.title = 'Required';
      mark.textContent = '*';
      cell.appendChild(mark);
    }
    head.appendChild(cell);
  });
  var body = table.createTBody();
  var activeEdit = null;
  function columnEditable(index) {
    var field = editable ? data.edit_fields[index] : null;
    return !!(editable && field && typeof field.key === 'string' && allowed.indexOf(field.key) !== -1);
  }
  function paintCell(cell, rowIndex, colIndex) {
    var source = rows[rowIndex] && rows[rowIndex][colIndex] != null ? rows[rowIndex][colIndex] : '';
    var display = ripleyFormatSheetCell(source, colIndex, node, data);
    cell.replaceChildren();
    cell.textContent = display;
    cell.classList.remove('sc-sheet-cell-active', 'sc-sheet-cell-saving', 'sc-sheet-cell-error');
    cell.classList.toggle('sc-sheet-cell-editable', columnEditable(colIndex));
    cell.classList.toggle('sc-sheet-cell-locked', editable && !columnEditable(colIndex));
  }
  function finishEdit(commit) {
    if (!activeEdit) return Promise.resolve();
    var state = activeEdit;
    activeEdit = null;
    node.__dataTableDirty = false;
    var control = state.control;
    var nextValue = ripleySheetControlValue(control);
    var previousRaw = state.rawValue;
    var unchanged = control.type === 'checkbox' ? nextValue === (previousRaw === true || previousRaw === 'true' || previousRaw === '1' || previousRaw === 'Yes')
      : (control.multiple ? JSON.stringify(nextValue) === JSON.stringify(Array.isArray(previousRaw) ? previousRaw.map(String) : [])
        : String(nextValue == null ? '' : nextValue) === String(previousRaw == null ? '' : previousRaw));
    if (!commit || unchanged) {
      paintCell(state.cell, state.rowIndex, state.colIndex);
      return Promise.resolve();
    }
    var blankRequired = requiredCols.indexOf(state.field.key) !== -1 && (
      nextValue == null || nextValue === '' || (typeof nextValue === 'string' && nextValue.trim() === '') || (Array.isArray(nextValue) && nextValue.length === 0)
    );
    if (blankRequired) {
      paintCell(state.cell, state.rowIndex, state.colIndex);
      state.cell.classList.add('sc-sheet-cell-error');
      state.cell.title = (state.field.label || state.field.key) + ' is required';
      return Promise.resolve();
    }
    state.cell.classList.add('sc-sheet-cell-saving');
    state.cell.classList.remove('sc-sheet-cell-active');
    var values = {};
    values[state.field.key] = nextValue;
    var query = new URLSearchParams({layout_id: node.dataset.tableDisplayLayout, widget: node.dataset.tableDisplayWidget, client_id: clientId, display_index: String(playerDisplayIndex)});
    return playerFetch('/api/data/display/player/update?' + query, {
      method: 'POST', cache: 'no-store', headers: {'Content-Type': 'application/json'},
      body: JSON.stringify({record_id: data.record_ids[state.rowIndex], expected_received_at: data.row_versions[state.rowIndex], values: values}),
      signal: AbortSignal.timeout(10000),
    }).then(function(response) {
      if (!response.ok) {
        return readPlayerTextBounded(response).then(function(text) {
          var message = response.status === 409 ? 'This row changed elsewhere. Reload before retrying.' : 'Save failed. Try again.';
          try { var body = JSON.parse(text); if (body && body.error) message = body.error; } catch (_) {}
          throw new Error(message);
        });
      }
      return readPlayerJsonBounded(response);
    }).then(function(saved) {
      if (typeof saved.received_at === 'string') data.row_versions[state.rowIndex] = saved.received_at;
      if (Array.isArray(data.raw_rows) && Array.isArray(data.raw_rows[state.rowIndex])) data.raw_rows[state.rowIndex][state.colIndex] = nextValue;
      rows[state.rowIndex][state.colIndex] = nextValue;
      paintCell(state.cell, state.rowIndex, state.colIndex);
      state.cell.classList.add('sc-sheet-cell-saved');
      window.setTimeout(function() { state.cell.classList.remove('sc-sheet-cell-saved'); }, 900);
    }).catch(function(error) {
      paintCell(state.cell, state.rowIndex, state.colIndex);
      state.cell.classList.add('sc-sheet-cell-error');
      state.cell.title = (error && error.message) || 'Save failed. Tap to retry.';
    });
  }
  function startEdit(cell, rowIndex, colIndex) {
    if (!columnEditable(colIndex) || cell.classList.contains('sc-sheet-cell-saving')) return;
    var begin = function() {
      if (activeEdit && activeEdit.cell === cell) return;
      var field = data.edit_fields[colIndex];
      var rawValue = Array.isArray(data.raw_rows) && Array.isArray(data.raw_rows[rowIndex]) ? data.raw_rows[rowIndex][colIndex] : rows[rowIndex][colIndex];
      var control = ripleySheetMakeEditor(field, rawValue, columns[colIndex]);
      cell.replaceChildren(control);
      cell.classList.add('sc-sheet-cell-active');
      cell.classList.remove('sc-sheet-cell-error', 'sc-sheet-cell-saved');
      cell.removeAttribute('title');
      node.__dataTableDirty = true;
      activeEdit = { cell: cell, control: control, field: field, rowIndex: rowIndex, colIndex: colIndex, rawValue: rawValue };
      var cancelled = false;
      control.addEventListener('keydown', function(event) {
        if (event.key === 'Escape') {
          event.preventDefault();
          cancelled = true;
          finishEdit(false);
        } else if (event.key === 'Enter' && control.tagName !== 'TEXTAREA') {
          event.preventDefault();
          control.blur();
        }
      });
      control.addEventListener('blur', function() {
        window.setTimeout(function() {
          if (cancelled || !activeEdit || activeEdit.control !== control) return;
          if (document.activeElement === control) return;
          finishEdit(true);
        }, 0);
      });
      if (control.tagName === 'SELECT' || control.type === 'checkbox') {
        control.addEventListener('change', function() { finishEdit(true); });
      }
      try { control.focus(); if (control.select) control.select(); } catch (_) {}
      ripleyBindSheetKeyboard(node);
    };
    if (activeEdit && activeEdit.cell !== cell) finishEdit(true).then(begin);
    else begin();
  }
  var displayOnly = node.dataset.tableDisplayOnly === '1';
  rows.forEach(function(row, rowIndex) {
    var tr = body.insertRow();
    tr.addEventListener('click', function() {
      if (displayOnly) return;
      var recordId = Array.isArray(data.record_ids) ? data.record_ids[rowIndex] : '';
      if (!recordId) return;
      node.dataset.selectedRecord = recordId;
      Array.prototype.forEach.call(body.rows, function(other) { other.classList.remove('sc-sheet-row-selected'); });
      tr.classList.add('sc-sheet-row-selected');
      var host = node.closest('[data-interactive-widget-id]') || node.parentNode;
      var root = node.closest('.interactive-live-widget') ? node.parentNode : node.parentNode;
      while (root && root.parentNode && !root.__printContext && root.id !== 'stage' && root !== document.body) {
        if (root.querySelector && root.querySelector('.interactive-live-button')) break;
        root = root.parentNode;
      }
      interactiveRememberPrintRecord(node.parentNode, recordId, data.table_id || node.dataset.tableDisplayTable);
    });
    columns.forEach(function(_, i) {
      var cell = tr.insertCell();
      paintCell(cell, rowIndex, i);
      if (columnEditable(i)) {
        cell.tabIndex = 0;
        cell.setAttribute('role', 'gridcell');
        cell.addEventListener('click', function() { startEdit(cell, rowIndex, i); });
        cell.addEventListener('keydown', function(event) {
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault();
            startEdit(cell, rowIndex, i);
          }
        });
      }
    });
  });
  if (rows.length === 0) {
    var empty = body.insertRow().insertCell();
    empty.colSpan = Math.max(1, columns.length);
    empty.className = 'sc-sheet-empty';
    empty.textContent = 'No matching rows';
  }
  node.replaceChildren(table);
  if (editable) ripleyBindSheetKeyboard(node);
}

function ripleyRefreshDataTables(root, mode, clientId) {
  root.querySelectorAll('[data-table-display-widget][data-table-display-layout]').forEach(async function(node) {
    if (node.__dataTableLoading || node.__dataTableDirty) return;
    node.__dataTableLoading = true;
    if (!node.__dataTableFetched) node.textContent = 'Loading table…';
    try {
      var query = new URLSearchParams({layout_id: node.dataset.tableDisplayLayout, widget: node.dataset.tableDisplayWidget});
      if (mode === 'player') {
        if (!clientId || playerDisplayIndex == null) throw new Error('No display identity');
        query.set('client_id', clientId);
        query.set('display_index', playerDisplayIndex);
      }
      var options = {cache: 'no-store', signal: AbortSignal.timeout(8000)};
      var url = '/api/data/display/' + (mode === 'preview' ? 'preview' : 'player') + '?' + query;
      var r = mode === 'preview' ? await window.fetch(url, options) : await playerFetch(url, options);
      if (!r.ok) {
        node.textContent = r.status === 400 ? 'Check the data table, columns, and required filter' : 'Table data unavailable';
        return;
      }
      var data = await readPlayerJsonBounded(r);
      if (!Array.isArray(data.columns) || !data.columns.length || !Array.isArray(data.rows)) throw new Error('Invalid table response');
      var datetimeConfig = ripleySheetDateTimeConfig(node);
      if (datetimeConfig && datetimeConfig.tz === 'server') await ripleyEnsureServerTimeZone();
      node.__dataTablePayload = data;
      if (data.table_id) node.dataset.tableDisplayTable = data.table_id;
      ripleyRenderDataTable(node, data.columns, data.rows, data, mode, clientId);
    } catch (_) {
      node.textContent = 'Table data unavailable';
    } finally {
      node.__dataTableFetched = true;
      node.__dataTableLoading = false;
    }
  });
}

function buildWidgetHTML(w) {
  // Layout editor responses historically used `type`/`embed`, while the
  // server/player contract uses `widget_type`/`webpage`. Normalize both forms
  // here so Preview and the live player render the same embedded page.
  w = Object.assign({}, w, {widget_type: String(w.widget_type || w.type || '').toLowerCase()});
  if (w.widget_type === 'embed') w.widget_type = 'webpage';
  var p = Object.assign({}, w.props || {});
  if (w.widget_type === 'news') {
    w.widget_type = 'webpage';
    p.web_type = 'rss';
    if (!p.feedUrl && p.feed_url) p.feedUrl = p.feed_url;
    if (!p.speed) p.speed = 'normal';
    w.props = p;
  }
  if (w.widget_type === 'line' || w.widget_type === 'divider' || w.widget_type === 'rule' || w.widget_type === 'separator') {
    w.widget_type = 'rectangle';
    p.shape_mode = 'line';
    p.shape = p.shape || 'line';
    if (!p.line_orientation) p.line_orientation = 'horizontal';
    if (p.color == null || p.color === '') p.color = '#000000';
    if (p.line_thickness == null) p.line_thickness = 3;
    w.props = p;
  }
  // Interactive widgets get a wrapping class so wireInteractiveRuntime can
  // find them, plus the data-interactive-* attributes the runtime uses.
  var legacyCheckin = w.widget_type === 'checkin-lookup' && !(p.lookup_table_id || p.match_key || p.display_key || p.source_widget_id);
  var fieldLookup = w.widget_type === 'field-lookup' || (w.widget_type === 'checkin-lookup' && !legacyCheckin);
  var interactive = {button:1, dropdown:1, radio:1, checkbox:1, 'checkbox-list':1, textbox:1, 'directory-person':1, keyboard:1, 'scanner-input':1}[w.widget_type] || legacyCheckin;
  var choiceShell = interactive && typeof RipleyInteractive !== 'undefined' && RipleyInteractive.choiceStyled && RipleyInteractive.choiceStyled(w);
  var modernInteractive = interactive && ((w._interactiveLayout && typeof RipleyInteractive !== 'undefined' && RipleyInteractive.isModern(w._interactiveLayout)) || choiceShell);
  var wrapClass = interactive ? ' class="interactive-live-widget' + (modernInteractive ? ' ix-shell' : '') + '"' : '';
  var wrapAttrs = ' data-ripley-widget-id="' + ripleyTplEsc(w.id || '') + '" data-ripley-widget-type="' + ripleyTplEsc(w.widget_type || '') + '"';
  if (interactive) {
    wrapAttrs += ' data-interactive-widget-id="' + ripleyTplEsc(w.id) + '" data-interactive-widget-type="' + ripleyTplEsc(w.widget_type) + '"';
  }
  var x = Number(w.x) || 0, y = Number(w.y) || 0, width = Number(w.w) || 0, height = Number(w.h) || 0;
  // API layout payloads use percentages; tolerate fractional cached payloads too.
  if (!ripleyGeometryIsFraction(x, y, width, height)) {
    x /= 100; y /= 100; width /= 100; height /= 100;
  }
  var rotation = Number(p.rotation);
  if (!Number.isFinite(rotation)) rotation = 0;
  rotation = Math.max(-180, Math.min(180, rotation));
  // On-focus keyboards start below their box so the dock can slide them up.
  // Always-on keyboards stay where the layout put them.
  var keyboardStartsClosed = w.widget_type === 'keyboard' && (p.visibility || 'on_focus') === 'on_focus' && !(p.dock && p.dock.show === 'always');
  var transform = (keyboardStartsClosed ? 'translateY(110%) ' : '') + 'rotate(' + rotation + 'deg)';
  var imageWrapStyle = w.widget_type === 'image' ? 'border-radius:' + ripleyCornerRadiusCss(p) + ';clip-path:' + ripleyCornerRadiusClipCss(p) + ';-webkit-clip-path:' + ripleyCornerRadiusClipCss(p) + ';' : '';
  var fontFamily = ripleyCssFontFamily(p.font_family || p.fontFamily);
  var styleStr = 'position:absolute;left:' + (x*100) + '%;top:' + (y*100) + '%;width:' + (width*100) + '%;height:' + (height*100) + '%;z-index:' + Math.max(0, Number(w.z) || 0) + ';overflow:hidden;transform:' + transform + ';transform-origin:center center;' + (fontFamily ? 'font-family:' + ripleyTplEsc(fontFamily) + ';' : '') + imageWrapStyle + ((w.widget_type === 'countdown' && p.hide_on_layout) || w.widget_type === 'sound' ? 'display:none;' : '') + (keyboardStartsClosed ? 'opacity:0;pointer-events:none;' : '') + (interactive ? 'display:flex;align-items:' + (modernInteractive ? 'stretch' : 'center') + ';justify-content:' + (modernInteractive ? 'stretch' : 'center') + ';' : '');
  if (w.widget_type === 'button') {
    var buttonOpacity = ripleyButtonOpacity(p.opacity);
    if (buttonOpacity !== 1) {
      wrapAttrs += ' data-ripley-button-opacity="' + buttonOpacity + '"';
      styleStr += 'opacity:' + buttonOpacity + ';';
    }
  }
  var countdownFontSize = w.widget_type === 'countdown' ? ripleyCountdownFontSize(p.font_size) : 0;
  var runtimeAttrs = w.widget_type === 'countdown' ? ' data-countdown-widget="1" data-countdown-widget-id="' + ripleyTplEsc(w.id || '') + '" data-countdown-mode="' + ripleyTplEsc(p.countdown_mode || 'date') + '" data-countdown-target="' + ripleyTplEsc(p.targetDate || '') + '" data-countdown-duration-value="' + ripleyTplEsc(String(Math.max(1, Number(p.duration_value || 1)))) + '" data-countdown-duration-unit="' + ripleyTplEsc(p.duration_unit || 'minutes') + '" data-countdown-font-size="' + ripleyTplEsc(String(countdownFontSize)) + '" data-countdown-expiry-text="' + ripleyTplEsc(p.expiry_text || '') + '" data-countdown-action="' + ripleyTplEsc(p.expiry_action || 'none') + '" data-countdown-target-layout="' + ripleyTplEsc(p.expiry_target_layout || '') + '"' : '';
  var html = '<div' + wrapClass + wrapAttrs + runtimeAttrs + ' style="' + styleStr + '">';
  // Check-in lookup is interactive (so the runtime can find it) but it is not a
  // form control. controlHTML does not draw it, and the kiosk always loads that
  // helper, so this widget keeps its own markup.
  if (interactive && !legacyCheckin && typeof RipleyInteractive !== 'undefined' && RipleyInteractive.controlHTML) {
    html += RipleyInteractive.controlHTML(w, w._interactiveLayout || null);
  } else if (interactive) {
    if (w.widget_type === 'textbox' || w.widget_type === 'directory-person') {
      var directory = w.widget_type === 'directory-person';
      html += '<label style="width:100%;display:grid;gap:.35rem;color:#fff;font-family:system-ui,sans-serif;font-size:' + ripleyResponsiveFontCss(16) + ';"><span>' + ripleyTplEsc(p.label || (directory ? 'Name' : 'Text')) + '</span>' + (!directory && p.multiline ? '<textarea data-interactive-value="value" placeholder="' + ripleyTplEsc(p.placeholder||'') + '"' + (p.masked ? ' data-secret="1"' : '') + ' style="font:inherit;padding:.5em;border-radius:.5em;border:1px solid #64748b;' + (p.masked ? '-webkit-text-security:disc;' : '') + '">' + ripleyTplEsc(p.value||'') + '</textarea>' : '<input data-interactive-value="value" autocomplete="off"' + (p.scan_mode ? ' data-scan-mode="1"' : '') + (directory ? ' data-directory-lookup="1"' : '') + (p.masked ? ' type="password" data-secret="1" inputmode="numeric"' : '') + ' value="' + (p.masked ? '' : ripleyTplEsc(p.value||'')) + '" placeholder="' + ripleyTplEsc(p.placeholder || (directory ? 'Type a name' : '')) + '" style="font:inherit;padding:.5em;border-radius:.5em;border:1px solid #64748b;">') + ((!directory && p.masked) ? ripleySecretToggle() : '') + '</label>';
    } else if (w.widget_type === 'dropdown') {
      var tableOptions = p.options_from === 'table';
      html += '<label style="width:100%;display:grid;gap:.35rem;color:#fff;font-family:system-ui,sans-serif;font-size:' + ripleyResponsiveFontCss(16) + ';"><span>' + ripleyTplEsc(p.label || 'Choose') + '</span><select data-interactive-value="selected"' + (tableOptions ? ' data-options-from="table" data-options-widget="' + ripleyTplEsc(w.id || '') + '"' : '') + ' style="font:inherit;padding:.5em;border-radius:.5em;">' + (tableOptions ? '<option value="">Loading…</option>' : [''].concat(p.options||[]).map(function(o){return '<option value="'+ripleyTplEsc(o)+'" '+(o===(p.selected||'')?'selected':'')+'>'+ripleyTplEsc(o||'— Select —')+'</option>';}).join('')) + '</select></label>';
    } else if (w.widget_type === 'checkbox') {
      html += '<label style="color:#fff;font-family:system-ui,sans-serif;font-size:' + ripleyResponsiveFontCss(18) + ';"><input data-interactive-value="checked" type="checkbox" '+(p.checked?'checked':'')+'> ' + ripleyTplEsc(p.label || 'Checkbox') + '</label>';
    } else if (w.widget_type === 'checkbox-list') {
      html += '<fieldset style="width:100%;height:100%;color:#fff;font-family:system-ui,sans-serif;font-size:' + ripleyResponsiveFontCss(16) + ';border:0;"><legend>'+ripleyTplEsc(p.label||'Select')+'</legend>'+(p.options||[]).map(function(o){return '<label style="display:block"><input data-interactive-list="checkedValues" value="'+ripleyTplEsc(o)+'" type="checkbox" '+((p.checkedValues||[]).indexOf(o)>=0?'checked':'')+'> '+ripleyTplEsc(o)+'</label>';}).join('')+'</fieldset>';
    } else if (w.widget_type === 'radio') {
      html += '<fieldset style="width:100%;height:100%;color:#fff;font-family:system-ui,sans-serif;font-size:' + ripleyResponsiveFontCss(16) + ';border:0;"><legend>'+ripleyTplEsc(p.label||'Pick one')+'</legend>'+(p.options||[]).map(function(o){return '<label style="display:block"><input data-interactive-value="selected" name="'+ripleyTplEsc(w.id)+'" value="'+ripleyTplEsc(o)+'" type="radio" '+(o===(p.selected||'')?'checked':'')+'> '+ripleyTplEsc(o)+'</label>';}).join('')+'</fieldset>';
    } else if (w.widget_type === 'button') {
      html += ripleyInteractiveButtonHTML(w);
    } else if (w.widget_type === 'keyboard') {
      html += buildInteractiveKeyboardHTML(w);
    } else if (legacyCheckin) {
      html += '<div data-checkin-lookup="1" data-checkin-widget="' + ripleyTplEsc(w.id || '') + '" style="width:100%;height:100%;display:flex;flex-direction:column;justify-content:center;gap:.35em;padding:.4em .6em;box-sizing:border-box;color:#f8fafc;font-family:system-ui,sans-serif;"><div data-checkin-headline style="font-weight:800;font-size:clamp(28px,4.2vw,64px);line-height:1.15;">Scan a device</div><div data-checkin-detail style="font-weight:600;font-size:clamp(16px,2.2vw,32px);color:#cbd5e1;"></div></div>';
    } else if (w.widget_type === 'scanner-input') {
      html += (typeof RipleyInteractive !== 'undefined' && RipleyInteractive.controlHTML) ? RipleyInteractive.controlHTML(w, w._interactiveLayout || null) : '';
    }
  } else if (fieldLookup) {
    var emptyText = p.empty_text || 'Enter a value to look up';
    html += '<div data-field-lookup="1" data-field-lookup-widget="' + ripleyTplEsc(w.id || '') + '" data-field-lookup-layout="' + ripleyTplEsc(w._layout_id || '') + '" style="width:100%;height:100%;display:flex;flex-direction:column;justify-content:center;gap:.35em;padding:.4em .6em;box-sizing:border-box;color:#f8fafc;font-family:system-ui,sans-serif;"><div data-field-lookup-label style="font-weight:700;font-size:clamp(12px,1.4vw,20px);color:#94a3b8;">' + ripleyTplEsc(p.label || 'Field lookup') + '</div><div data-field-lookup-value style="font-weight:800;font-size:clamp(22px,3.4vw,52px);line-height:1.15;">' + ripleyTplEsc(emptyText) + '</div></div>';
  } else if (w.widget_type === 'data-table-display' || w.widget_type === 'data-table') {
    var sheetDatetime = ripleyTplEsc(JSON.stringify({
      formats: p.display_datetime_formats && typeof p.display_datetime_formats === 'object' ? p.display_datetime_formats : {},
      custom: p.display_datetime_custom && typeof p.display_datetime_custom === 'object' ? p.display_datetime_custom : {},
      tz: p.display_datetime_tz || 'local',
      columns: Array.isArray(p.display_columns) ? p.display_columns : [],
    }));
    var displayOnly = p.display_only === true || (p.display_only !== false && p.editable !== true);
    html += '<div class="' + ripleySheetClassName('sc-sheet-status') + '" data-table-display-widget="' + ripleyTplEsc(w.id || '') + '" data-table-display-layout="' + ripleyTplEsc(w._layout_id || '') + '"' + (p.editable === true && !displayOnly ? ' data-table-display-editable="1"' : '') + (displayOnly ? ' data-table-display-only="1"' : '') + ' data-sheet-datetime="' + sheetDatetime + '" style="' + ripleyTplEsc(ripleySheetStyleAttr(p)) + '">Table data requires a server connection</div>';
  } else if (w.widget_type === 'camera' && typeof p.addon_camera === 'string' && p.addon_camera) {
    // Phase 5: a camera of the screentra.camera add-on. Widget-level RTSP sources
    // also play through this path; the layout never carries the password.
    html += ripleyAddonSlots.slotHTML('screentra.camera', 'view', Object.assign(ripleyAddonSlots.props(p, 'camera'), { camera: p.addon_camera, muted: p.source_type === 'rtsp' ? p.rtsp_muted !== false : true, transport: p.rtsp_transport === 'udp' ? 'udp' : 'tcp' }));
  } else if (w.widget_type === 'camera' && p.source_type === 'rtsp') {
    html += '<div data-camera-rtsp-placeholder="' + ripleyTplEsc(w.id) + '" data-rtsp-transport="' + ripleyTplEsc(p.rtsp_transport === 'udp' ? 'udp' : 'tcp') + '" data-rtsp-muted="' + (p.rtsp_muted !== false ? '1' : '0') + '" style="width:100%;height:100%;box-sizing:border-box;display:flex;align-items:center;justify-content:center;padding:1em;text-align:center;background:#020617;border:1px dashed #334155;color:#94a3b8;font:600 clamp(12px,2cqmin,22px) system-ui,sans-serif;">Camera unavailable</div>';
  } else if (w.widget_type === 'weather') {
    // Phase 3: weather is the bundled first-party add-on screentra.weather.  Its sandboxed frame renders both
    // presets (template_elements) and the classic templates and reads its own data channel.
    html += ripleyAddonSlots.slotHTML('screentra.weather', 'forecast', ripleyAddonSlots.props(p, 'weather'));
  } else if (w.widget_type === 'traffic') {
    // Phase 4: traffic is the bundled first-party add-on screentra.traffic.  Its sandboxed frame renders presets
    // (template_elements) and the default card, reads its own `events` channel and applies the closure rules
    // with this display's tracking state (the widget id scopes it, as before).
    html += ripleyAddonSlots.slotHTML('screentra.traffic', 'events', Object.assign(ripleyAddonSlots.props(p, 'traffic'), { _traffic_widget_id: String(w.id || '') }));
  } else if (Array.isArray(p.template_elements) && p.template_elements.length) {
    html += ripleyTemplateElementsHTML(Object.assign({ _widget_type: w.widget_type }, p));
  } else if (w.widget_type === 'video' && (Array.isArray(p.playlist) && p.playlist.length ? /(?:youtube\.com|youtu\.be)/i.test(String(p.playlist[0].url || '')) : /(?:youtube\.com|youtu\.be)/i.test(String(p.url || '')))) {
    // YouTube URLs must use the iframe player. A YouTube watch/short URL is
    // an HTML page, not a media file that the <video> element can decode.
    var youtubeUrl = Array.isArray(p.playlist) && p.playlist.length ? p.playlist[0].url : p.url;
    var youtubeFit = ['cover', 'contain', 'fill', 'none', 'scale-down'].indexOf(p.fit) >= 0 ? p.fit : 'cover';
    html += '<iframe src="/youtube.html?url=' + encodeURIComponent(youtubeUrl) + '&priority=' + ripleyNumber(p.priority, 50, 0, 100) + '&mute=' + ((p.muted || p.mute) ? '1' : '0') + '&fit=' + encodeURIComponent(youtubeFit) + '&v=' + Date.now() + '" allow="autoplay; encrypted-media; picture-in-picture" allowfullscreen style="width:100%;height:100%;border:none;background:#000;overflow:hidden;"></iframe>';
  } else if (w.widget_type === 'video' && Array.isArray(p.playlist) && p.playlist.length) {
    var videoFit = ['cover', 'contain', 'fill', 'none', 'scale-down'].indexOf(p.fit) >= 0 ? p.fit : 'cover';
    html += '<video data-video-widget-id="' + ripleyTplEsc(w.id) + '" src="' + ripleyTplEsc(ripleySafeUrl(p.playlist[0].url)) + '" autoplay playsinline preload="auto" ' + (p.loop !== false && p.playlist.length === 1 ? 'loop ' : '') + (p.muted || p.mute ? 'muted' : '') + ' style="width:100%;height:100%;object-fit:' + videoFit + ';background:#000;"></video>';
  } else if (w.widget_type === 'video' && p.url) {
    // Direct video file. The mute prop sets the <video> muted attribute, so a lower-priority
    // music widget can take over the audio output. Honor fit prop (cover/contain/stretch).
    var fit = ['cover', 'contain', 'fill', 'none', 'scale-down'].indexOf(p.fit) >= 0 ? p.fit : 'cover';
    html += '<video src="' + ripleyTplEsc(ripleySafeUrl(p.url)) + '" autoplay ' + (p.loop !== false ? 'loop ' : '') + (p.muted || p.mute ? 'muted' : '') + ' style="width:100%;height:100%;object-fit:' + fit + ';"></video>';
  } else if (w.widget_type === 'music' || w.widget_type === 'sound') {
    // Audio widgets are intentionally invisible on the layout.
    // The audio element is created in the script block below and registered with
    // SoundManager. We render a zero-height marker so the layout doesn't break.
    html += '<div data-music-widget-id="' + ripleyTplEsc(w.id) + '" style="position:absolute;width:0;height:0;overflow:hidden;pointer-events:none;" aria-hidden="true"></div>';
  } else if (w.widget_type === 'news' || (w.widget_type === 'webpage' && ripleyIsRssEmbed(p))) {
    // RSS / Atom Embed (and leftover News Ticker widgets). Two render paths:
    //
    //   1. If the widget has a `preset` (UUID of a widget-template),
    //      render via the /news-template.html iframe. That page reads
    //      the template's template_elements, fetches the cached
    //      headlines, and composes a fully-custom layout.
    //
    //   2. Otherwise fall back to the basic horizontal scrolling
    //      marquee, reading cached headlines from the global
    //      __ripleyNewsHeadlines map (populated by the player's
    //      layout-load pre-fetch). The feed URL is never framed.
    var np = w.props || {};
    if (!np.feedUrl && np.feed_url) np.feedUrl = np.feed_url;
    if (np.preset) {
      var cache = Number(np.cache_seconds || 60);
      if (cache < 10) cache = 10;
      if (cache > 600) cache = 600;
      // Pass the feedUrl as a query param so /news-template.html can
      // resolve it even if the preset hasn't been fetched yet.
      var presetSrc = '/news-template.html?preset=' + encodeURIComponent(np.preset)
        + '&url=' + encodeURIComponent(np.feedUrl || '')
        + '&cache=' + cache
        + (np.font_family || np.fontFamily ? '&font_family=' + encodeURIComponent(np.font_family || np.fontFamily) : '');
      html += '<iframe src="' + presetSrc + '" style="width:100%;height:100%;border:none;background:transparent;" allowTransparency="true"></iframe>';
    } else {
      var dur = ({slow: '60s', normal: '30s', fast: '15s'})[np.speed] || '30s';
      var headlines = (window.__ripleyNewsHeadlines && window.__ripleyNewsHeadlines[w.id]) || [];
      var items;
      if (headlines.length) {
        items = headlines.map(function (h) {
          // Headlines are objects: {title, link, pub_date, source}.
          // Show the title only.
          var title = (h && h.title) ? h.title : String(h);
          return '<span style="padding:0 2rem;">' + (typeof ripleyTplEsc === 'function' ? ripleyTplEsc(title) : String(title).replace(/[<>&"]/g, function (c) { return ({'<':'&lt;','>':'&gt;','&':'&amp;','"':'&quot;'})[c]; })) + '</span>';
        }).join('');
      } else {
        items = '<span style="padding:0 2rem;color:#888;">📰 ' + (np.feedUrl ? 'Loading news…' : 'No feed URL set') + '</span>';
      }
      var newsFontFamily = ripleyCssFontFamily(np.font_family || np.fontFamily);
      html += '<div class="ripley-news-ticker" style="background:var(--bg-elev,#161b22);color:var(--text,#e6edf3);font-size:1.1em;' + (newsFontFamily ? 'font-family:' + ripleyTplEsc(newsFontFamily) + ';' : '') + '"><div style="display:inline-block;padding-left:100%;animation:ripleyNewsMarquee ' + dur + ' linear infinite;">' + items + '</div></div>';
    }
  } else if (w.widget_type === 'clock') {
    var clkFF = w.props && (w.props.font_family || w.props.fontFamily) ? '&font_family=' + encodeURIComponent(w.props.font_family || w.props.fontFamily) : '';
    var clkColor = w.props && /^#[0-9a-fA-F]{3,8}$/.test(String(w.props.color || '')) ? String(w.props.color) : '#fff';
    var clkColorParam = '&color=' + encodeURIComponent(clkColor);
    var clkBaseSize = Math.max(6, Math.min(400, Number(w.props && w.props.font_size) || 36));
    var clkFS = '&font_size=' + encodeURIComponent(ripleyScaledPixels(clkBaseSize));
    var clkVersion = '&v=20261009101500-clock-color-preview';
    html += '<iframe src="/clock.html?format=' + encodeURIComponent(ripleyClockFormat(w.props || {})) + clkFS + clkFF + clkColorParam + clkVersion + '" style="width:100%;height:100%;border:none;background:transparent;" allowTransparency="true"></iframe>';
  } else if (w.widget_type === 'text') {
    var ffEsc = ripleyTplEsc(ripleyCssFontFamily(p.font_family || p.fontFamily || ''));
    var ffStyle = ffEsc ? 'font-family:' + ffEsc + ';' : '';
    var textContent = ripleyDisplayBindText(p);
    var fitStyle = p.autofit ? 'overflow:hidden;' : '';
    html += '<div style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;color:' + ripleyCssColor(p.color, '#fff') + ';font-size:' + ripleyResponsiveFontCss(Number(p.font_size || 24)) + ';' + ffStyle + 'text-align:' + ripleyCssAlign(p.align, 'center') + ';' + fitStyle + ripleyTextShadowStyle(p) + ripleyTextOutlineStyle(p) + '">' + ripleyTplEsc(textContent) + '</div>';
  } else if (w.widget_type === 'line') {
    var legacyVertical = p.line_orientation === 'vertical';
    var legacyThickness = Number(p.line_thickness == null ? 3 : p.line_thickness) || 3;
    var legacyBar = legacyVertical
      ? 'width:' + legacyThickness + 'px;height:100%;'
      : 'width:100%;height:' + legacyThickness + 'px;';
    html += '<div style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;"><div style="' + legacyBar + 'background:' + ripleyCssColor(p.color, '#000000') + ';"></div></div>';
  } else if (w.widget_type === 'qr' || w.widget_type === 'barcode' || w.widget_type === 'code') {
    var codePayload = ripleyDisplayBindText(p) || (w.widget_type === 'barcode' ? 'ABC-123' : 'SCREENTRA');
    var codeProps = Object.assign({}, p);
    if (!codeProps.symbology) codeProps.symbology = w.widget_type === 'barcode' ? 'code128' : 'qr';
    html += (window.ScreentraCodeDraw ? ScreentraCodeDraw.renderSvg(codePayload, codeProps, { widgetType: w.widget_type }) : '<div>' + ripleyTplEsc(codePayload) + '</div>');
  } else if (w.widget_type === 'datetime') {
    var dtFFEsc = ripleyTplEsc(ripleyCssFontFamily(p.font_family || p.fontFamily || ''));
    var dtFFStyle = dtFFEsc ? 'font-family:' + dtFFEsc + ';' : '';
    var dtFmt = p.format || 'dddd, MMMM D';
    var dtText = formatDateLikeMoment(new Date(), dtFmt);
    html += '<div data-ripley-datetime="1" style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;color:' + ripleyCssColor(p.color, '#fff') + ';font-size:' + ripleyResponsiveFontCss(Number(p.font_size || 36)) + ';' + dtFFStyle + 'text-align:center;">' + ripleyTplEsc(dtText) + '</div>';
  } else if (w.widget_type === 'countdown') {
    var cdFFEsc = ripleyTplEsc(ripleyCssFontFamily(p.font_family || p.fontFamily || ''));
    var cdFFStyle = cdFFEsc ? 'font-family:' + cdFFEsc + ';' : '';
    var cdColor = ripleyCssColor(p.color, '#fff');
    var cdMode = p.countdown_mode || 'date';
    var cdDurationUnit = p.duration_unit || 'minutes';
    var cdDurationMs = Math.max(1, Number(p.duration_value || 1)) * ({seconds:1000, minutes:60000, hours:3600000, days:86400000}[cdDurationUnit] || 60000);
    var cdTargetStr = cdMode === 'duration' ? new Date(Date.now() + cdDurationMs).toISOString() : (p.targetDate || '');
    // Compute the target as a Date; bail to a placeholder if invalid.
    var cdTarget = cdTargetStr ? new Date(cdTargetStr) : null;
    var cdValid = cdTarget && !isNaN(cdTarget.getTime());
    var cdNow = new Date();
    var cdDiff = cdValid ? Math.max(0, cdTarget.getTime() - cdNow.getTime()) : 0;
    var cdText;
    if (!cdValid) {
      cdText = 'Choose a date and time';
    } else if (cdDiff === 0) {
      cdText = 'Time\u2019s up!';
    } else {
      var cdDays = Math.floor(cdDiff / 86400000);
      var cdH = Math.floor((cdDiff % 86400000) / 3600000);
      var cdM = Math.floor((cdDiff % 3600000) / 60000);
      var cdS = Math.floor((cdDiff % 60000) / 1000);
      if (cdDays > 0) cdText = cdDays + 'd ' + cdH + 'h';
      else if (cdH > 0) cdText = cdH + 'h ' + cdM + 'm';
      else if (cdM > 0) cdText = cdM + 'm ' + cdS + 's';
      else cdText = cdS + 's';
    }
    html += '<div style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;color:' + cdColor + ';' + cdFFStyle + 'text-align:center;overflow:hidden;"><div class="countdown-value" style="font-size:' + ripleyResponsiveFontCss(ripleyCountdownFontSize(p.font_size)) + ';font-weight:800;line-height:1;white-space:nowrap;">' + ripleyTplEsc(cdText) + '</div></div>';
  } else if (w.widget_type === 'rectangle') {
    var opVal = Math.max(0, Math.min(100, Number((p && p.opacity == null ? 100 : p.opacity)))) / 100;
    var shapeMode = p.shape_mode || 'rectangle';
    var baseR = Number(p.radius == null ? 0 : p.radius) || 0;
    var rtl = Number(p.radius_tl == null ? baseR : p.radius_tl) || 0;
    var rtr = Number(p.radius_tr == null ? baseR : p.radius_tr) || 0;
    var rbr = Number(p.radius_br == null ? baseR : p.radius_br) || 0;
    var rbl = Number(p.radius_bl == null ? baseR : p.radius_bl) || 0;
    var radiusCss = shapeMode === 'circle' ? '50%' : (shapeMode === 'pill' ? '999px' : (rtl + 'px ' + rtr + 'px ' + rbr + 'px ' + rbl + 'px'));
    var clip = ripleyShapeClipPath(shapeMode);
    var clipStyle = clip ? 'clip-path:' + clip + ';-webkit-clip-path:' + clip + ';' : '';
    if (shapeMode === 'line') {
      var lineThickness = Number(p.line_thickness == null ? 6 : p.line_thickness) || 6;
      var lineVertical = p.line_orientation === 'vertical';
      var lineBar = lineVertical
        ? 'width:' + lineThickness + 'px;height:100%;'
        : 'width:100%;height:' + lineThickness + 'px;';
      html += '<div style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;"><div style="' + lineBar + 'background:' + ripleyCssColor(p.color, '#000000') + ';opacity:' + opVal + ';"></div></div>';
    } else {
      html += '<div style="width:100%;height:100%;background:' + ripleyCssColor(p.color, '#e94560') + ';border-radius:' + radiusCss + ';opacity:' + opVal + ';' + clipStyle + '"></div>';
    }
  } else if (w.widget_type === 'image') {
    var imageFit = ['cover', 'contain', 'fill', 'none', 'scale-down'].indexOf(p.fit) >= 0 ? p.fit : 'cover';
    var imagePlaylist = Array.isArray(p.playlist) && p.playlist.length ? p.playlist : (p.url ? [{url:p.url}] : []);
    var imageSrc = imagePlaylist.length ? imagePlaylist[0].url : '';
    var imageRadius = ripleyCornerRadiusCss(p);
    var imageClip = ripleyCornerRadiusClipCss(p);
    if (imageSrc) {
      html += '<img data-image-widget-id="' + ripleyTplEsc(w.id) + '" src="' + ripleyTplEsc(ripleySafeUrl(imageSrc)) + '" alt="' + ripleyTplEsc(p.alt || '') + '" style="width:100%;height:100%;object-fit:' + imageFit + ';border-radius:' + imageRadius + ';clip-path:' + imageClip + ';-webkit-clip-path:' + imageClip + ';">';
    } else {
      html += '<div data-image-widget-id="' + ripleyTplEsc(w.id) + '" aria-hidden="true" style="width:100%;height:100%;"></div>';
    }
  } else if (w.widget_type === 'camera') {
    // Phase 6 (0.1.12): the legacy rtsp-stream path is gone; the layout migration turned those widgets into
    // screentra.camera cameras (props.addon_camera, rendered above) or marked them with addon_camera_error.
    var cameraLegacyError = typeof p.addon_camera_error === 'string' && p.addon_camera_error ? p.addon_camera_error
      : ((w._addon_type === 'rtsp-stream' || p._addon_type === 'rtsp-stream' || typeof p.stream_url === 'string') ? 'This camera must be set up again in the Camera add-on' : '');
    if (cameraLegacyError) {
      html += '<div data-camera-migration-error="' + ripleyTplEsc(w.id) + '" style="width:100%;height:100%;box-sizing:border-box;display:flex;align-items:center;justify-content:center;padding:1em;text-align:center;background:#020617;border:1px dashed #334155;color:#94a3b8;font:600 clamp(12px,2cqmin,22px) system-ui,sans-serif;">' + ripleyTplEsc(cameraLegacyError) + '</div>';
    } else {
      var cameraCaptureEnabled = p.capture_enabled === true;
      var cameraFilter = ripleyCameraFilterName(p.filter);
      var cameraFilterCss = ripleyCameraFilterCss(cameraFilter);
      var cameraFilterOverlay = ripleyCameraFilterOverlay(cameraFilter, w.id);
      if (cameraCaptureEnabled) {
        html += '<div style="width:100%;height:100%;position:relative;background:#111827;overflow:hidden;display:flex;align-items:center;justify-content:center;"><video data-camera-widget-id="' + ripleyTplEsc(w.id) + '" data-camera-filter="' + cameraFilter + '" autoplay playsinline muted style="width:100%;height:100%;object-fit:cover;background:#111827;filter:' + cameraFilterCss + ';"></video>' + cameraFilterOverlay + '<span data-camera-status="' + ripleyTplEsc(w.id) + '" style="position:absolute;left:.5rem;bottom:.5rem;padding:.25rem .45rem;border-radius:.35rem;background:rgba(15,23,42,.8);color:#cbd5e1;font:600 12px system-ui,sans-serif;">Starting local camera…</span></div>';
      } else {
        html += '<div data-camera-widget-id="' + ripleyTplEsc(w.id) + '" data-camera-placeholder="' + ripleyTplEsc(w.id) + '" style="width:100%;height:100%;box-sizing:border-box;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:.4rem;background:#111827;border:1px dashed #64748b;color:#cbd5e1;font:600 clamp(12px,2cqw,22px) system-ui,sans-serif;text-align:center;"><div>📷 Camera preview</div><small style="color:#94a3b8;font-size:.7em;">capture disabled</small></div>';
      }
    }
  } else if (w.widget_type === 'calendar') {
    var calRef = p._calendar_source_configured === true ? 'layout_id=' + encodeURIComponent(w._layout_id || '') + '&widget_id=' + encodeURIComponent(w.id || '') + '&' : '';
    var calSrc = '/calendar.html?' + calRef + 'template=' + encodeURIComponent(p.template || 'list') + '&color=' + encodeURIComponent(p.color || '#ffffff') + '&accent=' + encodeURIComponent(p.accent_color || '#e94560') + '&maxevents=' + ripleyNumber(p.max_events, 5, 1, 50) + '&time_format=' + encodeURIComponent(p.time_format === '24' ? '24' : '12') + '&incweather=' + (p.include_weather === 'true' ? 'true' : 'false') + '&lat=' + ripleyNumber(p.lat, 0, -90, 90) + '&lon=' + ripleyNumber(p.lon, 0, -180, 180) + (p.font_family || p.fontFamily ? '&font_family=' + encodeURIComponent(p.font_family || p.fontFamily) : '');
    html += '<iframe src="' + calSrc + '" style="width:100%;height:100%;border:none;background:transparent;" allowTransparency="true"></iframe>';
  } else if (w.widget_type === 'webpage') {
    if (ripleyIsRssEmbed(p)) {
      html += '<div style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;color:#888;">RSS / Atom feed</div>';
    } else if (p.web_type === 'google_slides' && p.url) {
      var embedUrl = p.url;
      var match = embedUrl.match(/(https:\/\/docs\.google\.com\/presentation\/d\/[a-zA-Z0-9_-]+)/);
      if (match) {
        var delayMs = (p.slide_duration || 5) * 1000;
        embedUrl = match[1] + '/embed?rm=minimal&loop=true&start=true&delayms=' + delayMs;
      } else {
        embedUrl = '';
      }
      html += ripleyEmbedFrame(embedUrl, p.aspect_ratio || p.aspectRatio, ' allow="fullscreen"');
    } else {
      html += ripleyEmbedFrame(p.url, p.aspect_ratio || p.aspectRatio, '');
    }
  } else if (ripleyWidgetRegistry.has(w.widget_type)) {
    // Generic widget slot (add-on revamp Phase 0.4): add-on provided widget
    // types render through the registry.  Nothing is registered yet.
    html += ripleyWidgetRegistry.render(w, p);
  }
  html += '</div>';
  return html;
}


function ripleyIsRssEmbed(p) {
  p = p || {};
  var webType = String(p.web_type || '').trim().toLowerCase();
  return webType === 'rss' || webType === 'atom' || webType === 'rss_atom' || webType === 'rss-atom' || webType === 'feed';
}
function ripleyWidgetNeedsNewsHeadlines(w) {
  if (!w) return false;
  var type = String(w.widget_type || w.type || '').toLowerCase();
  var props = w.props || {};
  return type === 'news' || ((type === 'webpage' || type === 'embed') && ripleyIsRssEmbed(props));
}
function ripleyDisplayBindText(p) {
  p = p || {};
  var source = p.source || 'static';
  var raw = '';
  if (source === 'field' || source === 'column' || source === 'record') raw = p._bound_value != null ? p._bound_value : (p.field_key || '');
  else if (source === 'builtin') raw = p._bound_value != null ? p._bound_value : (p.builtin_key || '');
  else raw = p.content != null ? p.content : (p.text != null ? p.text : '');
  if (p.format && source !== 'static') raw = String(raw);
  return String(p.prefix || '') + String(raw) + String(p.suffix || '');
}

function directoryFieldValue(input) {
  if (!input || input.dataset.directoryLookup !== '1') return null;
  var name = String(input.value || '').trim();
  if (input.dataset.directoryIncludeEmail === '1') {
    var email = input.dataset.directoryEmail || '';
    if (!name && !email) return '';
    return email ? { name: name, email: email } : name;
  }
  return name;
}
function interactiveWidgetValue(w, node) {
  var type = w.widget_type, p = w.props || {};
  if (type === 'textbox' || type === 'directory-person' || type === 'scanner-input') {
    var input = node.querySelector('[data-interactive-value="value"]');
    var looked = directoryFieldValue(input);
    if (looked !== null) return looked;
    return (input || {}).value || '';
  }
  if (type === 'dropdown') return (node.querySelector('[data-interactive-value="selected"]')||{}).value || '';
  if (type === 'radio') return (node.querySelector('[data-interactive-value="selected"]:checked')||{}).value || '';
  if (type === 'checkbox') return !!((node.querySelector('[data-interactive-value="checked"]')||{}).checked);
  if (type === 'checkbox-list') return Array.prototype.slice.call(node.querySelectorAll('[data-interactive-list="checkedValues"]:checked')).map(function(x){return x.value;});
  return p.value || '';
}

function interactiveKeyboardRows(mode, p) {
  if (mode === 'number') {
    var rows = [['1','2','3'],['4','5','6'],['7','8','9']];
    var last = [];
    if (p.allowNegative) last.push('-');
    last.push('0');
    if (p.allowDecimal !== false) last.push('.');
    rows.push(last);
    rows.push(['backspace','clear','enter']);
    return rows;
  }
  if (mode === 'full_keyboard') {
    return [['`','1','2','3','4','5','6','7','8','9','0','-','=','backspace'],['tab','q','w','e','r','t','y','u','i','o','p','[',']','\\'],['shift','a','s','d','f','g','h','j','k','l',';','\'','enter'],['symbols','z','x','c','v','b','n','m',',','.','/','arrowleft','arrowright'],['clear','space']];
  }
  return [['Q','W','E','R','T','Y','U','I','O','P'],['A','S','D','F','G','H','J','K','L'],['Z','X','C','V','B','N','M','backspace'],['space','clear','enter']];
}

// Dock settings live on the keyboard widget (props.dock) so older layouts keep
// their geometry. layout.keyboard is accepted too when a snapshot carries it.
function ripleyShadeHex(hex, amount) {
  var h = String(hex || '').replace('#', '');
  if (h.length === 3) h = h[0] + h[0] + h[1] + h[1] + h[2] + h[2];
  if (!/^[0-9a-fA-F]{6}$/.test(h)) return hex;
  function channel(index) {
    var value = parseInt(h.slice(index, index + 2), 16);
    var next = amount >= 0 ? value + (255 - value) * amount : value * (1 + amount);
    next = Math.max(0, Math.min(255, Math.round(next)));
    return (next < 16 ? '0' : '') + next.toString(16);
  }
  return '#' + channel(0) + channel(2) + channel(4);
}
function ripleyContrastHex(hex) {
  var h = String(hex || '').replace('#', '');
  if (h.length === 3) h = h[0] + h[0] + h[1] + h[1] + h[2] + h[2];
  if (!/^[0-9a-fA-F]{6}$/.test(h)) return '#ffffff';
  var r = parseInt(h.slice(0, 2), 16), g = parseInt(h.slice(2, 4), 16), b = parseInt(h.slice(4, 6), 16);
  return (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255 > 0.58 ? '#0f172a' : '#ffffff';
}
function ripleyHideDuplicateSymbolKey(key, symbols) {
  // The ?123 layer already prints these on letter keys (a s c v f h k).
  // Hide the punctuation keys that would show the same character again.
  return !!(symbols && (key === '-' || key === '=' || key === '[' || key === ']' || key === '\\' || key === ';' || key === "'"));
}
function ripleyKeyboardLatchColor(hex) {
  var h = String(hex || '').replace('#', '');
  if (h.length === 3) h = h[0] + h[0] + h[1] + h[1] + h[2] + h[2];
  var r = parseInt(h.slice(0, 2), 16) || 0, g = parseInt(h.slice(2, 4), 16) || 0, b = parseInt(h.slice(4, 6), 16) || 0;
  var light = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255 > 0.55;
  return ripleyShadeHex(hex, light ? -0.28 : 0.38);
}
function ripleyKeyboardConfig(layout) {
  var raw = (layout && layout.keyboard && typeof layout.keyboard === 'object') ? layout.keyboard : null;
  if (!raw) {
    var widgets = (layout && layout.widgets) || [];
    for (var i = 0; i < widgets.length; i++) {
      var t = widgets[i].widget_type || widgets[i].type;
      if (t === 'keyboard' && widgets[i].props && widgets[i].props.dock && typeof widgets[i].props.dock === 'object') {
        raw = widgets[i].props.dock;
        break;
      }
    }
  }
  raw = raw || {};
  var mode = raw.mode === 'overlay' || raw.mode === 'custom' ? raw.mode : 'shift';
  var idle = Number(raw.idle_seconds);
  if (!isFinite(idle)) idle = 30;
  idle = Math.max(5, Math.min(600, idle));
  var duration = Number(raw.duration_ms);
  if (!isFinite(duration)) duration = 250;
  duration = Math.max(0, Math.min(2000, Math.round(duration)));
  if (raw.animate === false) duration = 0;
  var scale = Number(raw.key_scale);
  if (!isFinite(scale)) scale = 1;
  scale = Math.max(0.6, Math.min(1.6, scale));
  function color(v) { return /^#[0-9a-fA-F]{3,8}$/.test(String(v || '')) ? String(v) : ''; }
  return {
    mode: mode,
    idle: idle,
    duration: duration,
    animate: raw.animate !== false,
    panel: raw.panel === 'centered' || raw.panel === 'full' ? raw.panel : 'placed',
    key_color: color(raw.key_color),
    key_text: color(raw.key_text),
    panel_color: color(raw.panel_color),
    key_scale: scale,
    // 'typing' (default) shows the dock on focus. 'always' keeps the Keyboard open arrangement from page load.
    show: raw.show === 'always' ? 'always' : 'typing'
  };
}

function ripleyKeyboardInk(dock) {
  var text = dock && dock.key_text;
  return /^#[0-9a-fA-F]{3,8}$/.test(String(text || '')) ? String(text) : '#fff';
}

function ripleyReducedMotion() {
  try { return !!(window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches); }
  catch (e) { return false; }
}

function ripleyPercentBox(w) {
  var x = Number(w && w.x) || 0, y = Number(w && w.y) || 0, width = Number(w && w.w) || 0, height = Number(w && w.h) || 0;
  if (typeof ripleyGeometryIsFraction === 'function' && ripleyGeometryIsFraction(x, y, width, height)) {
    x *= 100; y *= 100; width *= 100; height *= 100;
  }
  return { x: x, y: y, w: width, h: height };
}

function ripleyOpenBox(w, openState) {
  var closed = ripleyPercentBox(w);
  if (!openState || openState.hidden) return { x: closed.x, y: closed.y, w: closed.w, h: closed.h, hidden: !!(openState && openState.hidden) };
  var raw = {
    x: openState.x == null ? w.x : openState.x,
    y: openState.y == null ? w.y : openState.y,
    w: openState.w == null ? w.w : openState.w,
    h: openState.h == null ? w.h : openState.h
  };
  var box = ripleyPercentBox(raw);
  box.hidden = false;
  return box;
}

// Move/scale from the closed box to the open box around the widget center.
// The result is a transform only: the layout box stays put.
function ripleyKeyboardMotion(closed, open, rootW, rootH) {
  if (!open || open.hidden) return { hidden: true, opacity: 0, transform: '' };
  var cw = Math.max(0.05, Number(closed.w) || 0.05);
  var ch = Math.max(0.05, Number(closed.h) || 0.05);
  var ow = Number(open.w) || cw;
  var oh = Number(open.h) || ch;
  var sx = Math.max(0.05, ow / cw);
  var sy = Math.max(0.05, oh / ch);
  var rw = Number(rootW) || 1;
  var rh = Number(rootH) || 1;
  var dx = (((Number(open.x) || 0) + ow / 2) - ((Number(closed.x) || 0) + cw / 2)) / 100 * rw;
  var dy = (((Number(open.y) || 0) + oh / 2) - ((Number(closed.y) || 0) + ch / 2)) / 100 * rh;
  var transform = '';
  if (Math.abs(dx) > 0.5 || Math.abs(dy) > 0.5 || Math.abs(sx - 1) > 0.001 || Math.abs(sy - 1) > 0.001) {
    transform = 'translate(' + dx.toFixed(2) + 'px, ' + dy.toFixed(2) + 'px) scale(' + sx.toFixed(4) + ', ' + sy.toFixed(4) + ')';
  }
  return { hidden: false, opacity: 1, transform: transform };
}

function ripleyComposeTransform(rotation, extra) {
  var r = Number(rotation);
  if (!isFinite(r)) r = 0;
  return extra ? (extra + ' rotate(' + r + 'deg)') : ('rotate(' + r + 'deg)');
}

// How far content must move up so the focused field sits above the keyboard.
function ripleyShiftDistance(fieldBottom, keyboardTop, pad) {
  var gap = Number(pad);
  if (!isFinite(gap)) gap = 16;
  var overlap = Number(fieldBottom) - Number(keyboardTop) + gap;
  return overlap > 0 ? overlap : 0;
}

// Keep the typeahead above the keyboard. Returns a viewport top in pixels.
function ripleySuggestionTop(fieldBottom, panelHeight, keyboardTop, gap) {
  var pad = Number(gap);
  if (!isFinite(pad)) pad = 8;
  var below = Number(fieldBottom) + 4;
  var height = Math.max(0, Number(panelHeight) || 0);
  var limit = Number(keyboardTop) - height - pad;
  if (below + height > Number(keyboardTop) - pad) return Math.max(8, limit);
  return below;
}

function buildInteractiveKeyboardHTML(w) {
  var p = w.props || {};
  var dock = ripleyKeyboardConfig({ keyboard: (p.dock && typeof p.dock === 'object') ? p.dock : {} });
  var mode = p.mode === 'number' ? 'number' : (p.mode === 'full_keyboard' ? 'full_keyboard' : 'full');
  var alwaysOpen = dock.show === 'always';
  var hidden = !alwaysOpen && (p.visibility || 'on_focus') === 'on_focus';
  var rows = interactiveKeyboardRows(mode, p);
  function labelFor(k){ return ({backspace:'⌫', space:'Space', clear:'Clear', enter: mode === 'full_keyboard' ? 'Enter' : 'Done', shift:'Shift', symbols:'?123', tab:'Tab', arrowleft:'←', arrowright:'→'}[k] || k); }
  function flexFor(k){ return k === 'space' ? 5 : (k === 'backspace' || k === 'enter' || k === 'shift' || k === 'symbols' || k === 'clear' ? 1.7 : 1); }
  var title = p.label || (mode === 'number' ? 'Number Pad' : (mode === 'full_keyboard' ? 'Full Keyboard' : 'Keyboard'));
  var keyBg = dock.key_color || '#334155';
  var modifierBg = dock.key_color ? keyBg : '#475569';
  var keyFg = ripleyKeyboardInk(dock);
  var panelBg = dock.panel_color || 'rgba(15,23,42,.94)';
  var scale = dock.key_scale || 1;
  var keyFont = 'font:800 clamp(' + Math.round(12 * scale) + 'px,' + (1.65 * scale).toFixed(2) + 'vw,' + Math.round(24 * scale) + 'px) system-ui,sans-serif;';
  return '<div class="interactive-live-keyboard ' + (hidden ? 'keyboard-hidden-until-focus' : '') + '" data-interactive-keyboard="1" data-keyboard-mode="' + ripleyTplEsc(mode) + '" data-keyboard-visibility="' + ripleyTplEsc(alwaysOpen ? 'always' : (p.visibility || 'on_focus')) + '" data-keyboard-shift="0" data-keyboard-symbols="0" style="width:100%;height:100%;display:flex;flex-direction:column;gap:.35rem;padding:.45rem;box-sizing:border-box;background:' + panelBg + ';border:1px solid rgba(148,163,184,.45);border-radius:14px;box-shadow:0 12px 28px rgba(0,0,0,.32);">' +
    '<div style="color:#e2e8f0;font:700 clamp(12px,1.5vw,18px) system-ui,sans-serif;display:flex;justify-content:space-between;align-items:center;"><span>' + ripleyTplEsc(title) + '</span><small style="color:#94a3b8;font-weight:600;">' + (hidden ? 'tap input' : 'always on') + '</small></div>' +
    rows.map(function(row){ return '<div class="interactive-key-row" style="display:flex;gap:.35rem;flex:1;">' + row.map(function(k){ return '<button type="button" data-interactive-key="' + ripleyTplEsc(k) + '" style="flex:' + flexFor(k) + ';min-width:0;border:0;border-radius:10px;background:' + ((k === 'shift' || k === 'symbols') ? modifierBg : keyBg) + ';color:' + keyFg + ';' + keyFont + 'touch-action:manipulation;">' + ripleyTplEsc(labelFor(k)) + '</button>'; }).join('') + '</div>'; }).join('') +
    '</div>';
}

function bindInteractiveKeyboardRuntime(root, layout) {
  var cfg = ripleyKeyboardConfig(layout || {});
  var alwaysOpen = cfg.show === 'always';
  var active = root.querySelector('[data-interactive-value="value"]');
  var idleTimer = null;
  function motionMs() { return ripleyReducedMotion() ? 0 : cfg.duration; }
  function widgetRecord(id) {
    var list = (layout && layout.widgets) || [];
    for (var i = 0; i < list.length; i++) if (String(list[i].id) === String(id)) return list[i];
    return null;
  }
  function rotationOf(w) {
    var r = w && w.props ? Number(w.props.rotation) : 0;
    if (!isFinite(r)) r = 0;
    return Math.max(-180, Math.min(180, r));
  }
  function shells() { return Array.prototype.slice.call(root.querySelectorAll('[data-ripley-widget-id]')); }
  function keyboardShells() {
    return shells().filter(function(el) {
      return el.getAttribute('data-ripley-widget-type') === 'keyboard' && el.querySelector('[data-keyboard-visibility="on_focus"]');
    });
  }
  function layoutOffset(el) {
    var top = 0, n = el;
    while (n && n !== root) { top += n.offsetTop || 0; n = n.offsetParent; }
    return top;
  }
  function announce() {
    try { root.dispatchEvent(new CustomEvent('screentra-keyboard', { bubbles: true })); } catch (e) {}
  }
  function applyPanel(el, open) {
    if (cfg.mode === 'custom' || (cfg.panel !== 'full' && cfg.panel !== 'centered')) return;
    if (el.dataset.kbLeft == null) {
      el.dataset.kbLeft = el.style.left || '';
      el.dataset.kbWidth = el.style.width || '';
    }
    if (!open) {
      el.style.left = el.dataset.kbLeft;
      el.style.width = el.dataset.kbWidth;
      return;
    }
    if (cfg.panel === 'centered') { el.style.left = '10%'; el.style.width = '80%'; }
    else { el.style.left = '0%'; el.style.width = '100%'; }
  }
  function paint(open) {
    var duration = motionMs();
    var kb = keyboardShells()[0];
    var fieldBottom = active ? (layoutOffset(active) + (active.offsetHeight || 0)) : 0;
    var kbTop = kb ? layoutOffset(kb) : (root.clientHeight || 0);
    var shift = (open && cfg.mode === 'shift') ? ripleyShiftDistance(fieldBottom, kbTop, 16) : 0;
    var rw = root.clientWidth || 1, rh = root.clientHeight || 1;
    shells().forEach(function(el) {
      var id = el.getAttribute('data-ripley-widget-id');
      var w = widgetRecord(id);
      var rotation = rotationOf(w);
      var isKeyboard = el.getAttribute('data-ripley-widget-type') === 'keyboard';
      var onFocus = isKeyboard && !!el.querySelector('[data-keyboard-visibility="on_focus"]');
      if (isKeyboard && !onFocus) return;
      el.style.transition = 'transform ' + duration + 'ms ease-out, opacity ' + duration + 'ms ease-out';
      el.style.willChange = 'transform, opacity';
      var extra = '';
      // Keyboard motion temporarily hides widgets; restoring them must retain authored opacity.
      var opacity = el.getAttribute('data-ripley-button-opacity') || '1';
      var events = '';
      if (isKeyboard && onFocus) {
        applyPanel(el, open);
        if (open && cfg.mode === 'custom' && w && w.props && w.props.open_state && !w.props.open_state.hidden) {
          extra = ripleyKeyboardMotion(ripleyPercentBox(w), ripleyOpenBox(w, w.props.open_state), rw, rh).transform;
        }
        if (open) {
          el.__kbHide = null;
          el.style.visibility = 'visible';
          el.style.pointerEvents = 'auto';
          el.style.opacity = '1';
          el.style.transform = ripleyComposeTransform(rotation, extra);
        } else {
          el.style.opacity = '0';
          el.style.pointerEvents = 'none';
          el.style.transform = ripleyComposeTransform(rotation, 'translateY(110%)');
          el.style.visibility = 'visible';
          var token = {};
          el.__kbHide = token;
          var conceal = function() { if (el.__kbHide === token) el.style.visibility = 'hidden'; };
          if (duration) setTimeout(conceal, duration); else conceal();
        }
        return;
      }
      if (open && cfg.mode === 'shift') {
        if (shift) extra = 'translateY(' + (-shift) + 'px)';
      } else if (open && cfg.mode === 'custom' && w && w.props && w.props.open_state) {
        var motion = ripleyKeyboardMotion(ripleyPercentBox(w), ripleyOpenBox(w, w.props.open_state), rw, rh);
        if (motion.hidden) { opacity = '0'; events = 'none'; }
        else extra = motion.transform || '';
      }
      el.style.opacity = opacity;
      el.style.pointerEvents = events;
      el.style.transform = ripleyComposeTransform(rotation, extra);
    });
    if (duration) setTimeout(announce, duration + 30);
    else announce();
  }
  function armIdle() {
    clearTimeout(idleTimer);
    if (alwaysOpen || !root.__keyboardOpen) return;
    idleTimer = setTimeout(function() { hideDock(true); }, cfg.idle * 1000);
  }
  function showDock() {
    if (!keyboardShells().length) return;
    if (alwaysOpen && root.__keyboardOpen) return;
    root.__keyboardOpen = true;
    paint(true);
    armIdle();
  }
  function hideDock(blurField) {
    if (alwaysOpen) return;
    root.__keyboardOpen = false;
    clearTimeout(idleTimer);
    paint(false);
    if (blurField && active && active.blur) { try { active.blur(); } catch (e) {} }
  }
  // A scan box never becomes the keyboard target. While one is focused, on-screen
  // keys are ignored (they do not fall through to another field). This is the
  // same for Show when typing and Always open. With nothing focused, the first
  // ordinary text field receives the key.
  function focusedValue() {
    var el = document.activeElement;
    if (!el || !root.contains(el)) return null;
    if (el.getAttribute && el.getAttribute('data-interactive-value') === 'value') return el;
    return null;
  }
  function scanBlocksKeys() {
    var el = focusedValue();
    return !!(el && el.dataset && el.dataset.scanMode === '1');
  }
  function typingTarget() {
    var focused = focusedValue();
    if (focused) return focused.dataset.scanMode === '1' ? null : focused;
    if (active && active.dataset.scanMode !== '1' && root.contains(active)) return active;
    var inputs = root.querySelectorAll('[data-interactive-value="value"]');
    for (var i = 0; i < inputs.length; i++) {
      if (inputs[i].dataset.scanMode === '1') continue;
      return inputs[i];
    }
    return null;
  }
  function rememberCaret(input) {
    if (!input || input.selectionStart == null) return;
    var end = input.selectionEnd == null ? input.selectionStart : input.selectionEnd;
    input.__ripleyCaret = { start: input.selectionStart, end: end };
  }
  function placeCaret(input, start, end) {
    input.__ripleyCaret = { start: start, end: end };
    try { input.setSelectionRange(start, end); } catch (e) {}
  }
  // Chromium reports selectionStart 0 after the field blurs, which is what a
  // key tap does. Use the live caret only while the field is still focused.
  function caretRange(input) {
    if (document.activeElement === input && input.selectionStart != null) {
      var end = input.selectionEnd == null ? input.selectionStart : input.selectionEnd;
      return { start: input.selectionStart, end: end };
    }
    if (input.__ripleyCaret && isFinite(input.__ripleyCaret.start)) return input.__ripleyCaret;
    var n = String(input.value || '').length;
    return { start: n, end: n };
  }
  root.__hideOnScreenKeyboard = function() { hideDock(false); };
  function bindValueInput(input) {
    if (!input || input.__ripleyKeyboardBound) return;
    input.__ripleyKeyboardBound = true;
    input.setAttribute('autocomplete','off');
    input.addEventListener('focus', function(){
      if (input.dataset.scanMode === '1') return;
      active = input;
      showDock();
      if (input.__ripleyKeyFocus) return;
      // A tap that focuses the field puts the caret at the end. A later tap,
      // while it is already focused, leaves the browser's caret where it landed.
      var n = String(input.value || '').length;
      placeCaret(input, n, n);
      setTimeout(function() {
        if (input.__ripleyKeyFocus || active !== input) return;
        placeCaret(input, n, n);
      }, 0);
    });
    input.addEventListener('pointerdown', function(){
      if (input.dataset.scanMode === '1') return;
      var gaining = document.activeElement !== input;
      active = input;
      showDock();
      setTimeout(function() {
        if (active !== input) return;
        if (gaining) placeCaret(input, String(input.value || '').length, String(input.value || '').length);
        else rememberCaret(input);
      }, 0);
    });
    input.addEventListener('keydown', function(e){
      if (input.dataset.scannerField === '1') return;
      if (input.dataset.scanMode !== '1' || e.key !== 'Enter') return;
      e.preventDefault();
      e.stopPropagation();
      try { input.dispatchEvent(new CustomEvent('screentra-scan', { bubbles: true, detail: { value: String(input.value || '').trim(), widgetId: input.closest('[data-ripley-widget-id]') && input.closest('[data-ripley-widget-id]').getAttribute('data-ripley-widget-id') } })); } catch (err) {}
      // Leave the code visible for the lookup, but select it so the next scan
      // replaces it instead of typing onto the end.
      function selectScan() {
        try { input.focus(); input.setSelectionRange(0, String(input.value || '').length); } catch (err) {}
      }
      selectScan();
      setTimeout(selectScan, 0);
    });
    input.addEventListener('input', armIdle);
  }
  root.__keyboardBindValueInputs = function() {
    root.querySelectorAll('[data-interactive-value="value"]').forEach(bindValueInput);
  };
  root.__keyboardBindValueInputs();
  if (root.__keyboardDocDown && document.removeEventListener) document.removeEventListener('pointerdown', root.__keyboardDocDown, true);
  root.__keyboardDocDown = function(e) {
    if (!root.__keyboardOpen) return;
    var t = e.target;
    if (!t || !t.closest) return;
    if (t.closest('[data-interactive-keyboard]') || t.closest('[data-directory-panel]') || t.closest('[data-interactive-value="value"]')) return;
    hideDock(true);
  };
  if (document.addEventListener) document.addEventListener('pointerdown', root.__keyboardDocDown, true);
  root.querySelectorAll('[data-interactive-keyboard]').forEach(function(kbd){
    kbd.querySelectorAll('[data-interactive-key]').forEach(function(btn){
      btn.addEventListener('pointerdown', function(e){
        e.preventDefault();
        armIdle();
        // Capture this before the key's click blurs a scan box or text field.
        kbd.__ignoreKey = scanBlocksKeys();
        if (!kbd.__ignoreKey) {
          var held = focusedValue() || (active && document.activeElement === active ? active : null);
          if (held && held.dataset.scanMode !== '1') rememberCaret(held);
        }
      });
      btn.addEventListener('click', function(e){
        e.preventDefault();
        armIdle();
        if (kbd.__ignoreKey || scanBlocksKeys()) return;
        active = typingTarget();
        if (!active || active.dataset.scanMode === '1') return;
        var key = btn.dataset.interactiveKey;
        var range = caretRange(active);
        var start = range.start;
        var end = range.end;
        var before = active.value.slice(0,start), after = active.value.slice(end);
        var next = active.value, pos = start;
        function keyToChar(kbd, key) {
          var mode = kbd.dataset.keyboardMode || 'full';
          var shifted = kbd.dataset.keyboardShift === '1';
          var symbols = kbd.dataset.keyboardSymbols === '1';
          if (key === 'space') return ' ';
          if (key === 'tab') return '\t';
          if (mode !== 'full_keyboard') return key;
          var shiftMap = {'`':'~','1':'!','2':'@','3':'#','4':'$','5':'%','6':'^','7':'&','8':'*','9':'(','0':')','-':'_','=':'+','[':'{',']':'}','\\':'|',';':':','\'':'"',',':'<','.':'>','/':'?'};
          var symbolMap = {q:'@',w:'#',e:'$',r:'%',t:'&',y:'*',u:'(',i:')',o:'_',p:'+',a:'-',s:'=',d:'/',f:'\\',g:':',h:';',j:'"',k:'\'',l:'|',z:'<',x:'>',c:'[',v:']',b:'{',n:'}',m:'^',',':',','.':'.','/':'?', '`':'~'};
          if (symbols && symbolMap[key] != null) return symbolMap[key];
          if (shifted && shiftMap[key] != null) return shiftMap[key];
          if (/^[a-z]$/.test(key)) return shifted ? key.toUpperCase() : key;
          return key;
        }
        function paintKeyInk(button, ink) {
          button.style.color = ink;
          button.querySelectorAll('svg, svg *').forEach(function(node) {
            node.style.fill = ink;
            node.style.stroke = ink;
          });
        }
        function relabelKeys(kbd) {
          var shifted = kbd.dataset.keyboardShift === '1';
          var symbols = kbd.dataset.keyboardSymbols === '1';
          var shell = kbd.closest && kbd.closest('[data-ripley-widget-id]');
          var widget = shell && widgetRecord(shell.getAttribute('data-ripley-widget-id'));
          var dock = widget && widget.props && widget.props.dock;
          var ink = ripleyKeyboardInk(dock);
          var rawColor = dock && dock.key_color;
          var chosen = /^#[0-9a-fA-F]{3,8}$/.test(String(rawColor || '')) ? String(rawColor) : '';
          kbd.querySelectorAll('[data-interactive-key]').forEach(function(b){
            var k = b.dataset.interactiveKey;
            if (ripleyHideDuplicateSymbolKey(k, symbols)) { b.style.display = 'none'; return; }
            if (b.style.display === 'none') b.style.display = '';
            var staticLabels = {backspace:'⌫', space:'Space', clear:'Clear', enter: (kbd.dataset.keyboardMode === 'full_keyboard' ? 'Enter' : 'Done'), tab:'Tab', arrowleft:'←', arrowright:'→'};
            if (k === 'shift' || k === 'symbols') {
              var latched = k === 'shift' ? shifted : symbols;
              b.textContent = k === 'shift' ? (kbd.dataset.keyboardCaps === '1' ? 'Caps' : (latched ? 'Shift ✓' : 'Shift')) : (latched ? 'ABC' : '?123');
              var face = chosen || '#475569';
              var latchedBg = chosen ? ripleyKeyboardLatchColor(chosen) : '#2563eb';
              b.style.background = latched ? latchedBg : face;
              b.style.boxShadow = latched ? 'inset 0 0 0 3px ' + ink : '';
            } else {
              b.textContent = staticLabels[k] || keyToChar(kbd, k);
            }
            paintKeyInk(b, ink);
          });
        }
        // One tap of Shift capitalises the next character, then turns off.
        // A second tap before that character locks caps until Shift is tapped again.
        function releaseOneShotShift() {
          kbd.dataset.shiftArm = '0';
          if (kbd.dataset.keyboardCaps === '1' || kbd.dataset.keyboardShift !== '1') return;
          kbd.dataset.keyboardShift = '0';
          relabelKeys(kbd);
        }
        if (key === 'shift') {
          var now = Date.now();
          var last = Number(kbd.dataset.shiftAt || 0);
          if (kbd.dataset.keyboardCaps === '1') {
            kbd.dataset.keyboardCaps = '0';
            kbd.dataset.keyboardShift = '0';
            kbd.dataset.shiftArm = '0';
          } else if (kbd.dataset.keyboardShift === '1' && kbd.dataset.shiftArm === '1' && now - last <= 450) {
            kbd.dataset.keyboardCaps = '1';
            kbd.dataset.shiftArm = '0';
          } else if (kbd.dataset.keyboardShift === '1') {
            kbd.dataset.keyboardShift = '0';
            kbd.dataset.shiftArm = '0';
          } else {
            kbd.dataset.keyboardShift = '1';
            kbd.dataset.shiftArm = '1';
          }
          kbd.dataset.shiftAt = String(now);
          relabelKeys(kbd);
          return;
        }
        if (key === 'symbols') { kbd.dataset.shiftArm = '0'; kbd.dataset.keyboardSymbols = kbd.dataset.keyboardSymbols === '1' ? '0' : '1'; relabelKeys(kbd); return; }
        var typed = false;
        if (key === 'backspace') { next = (start === end && start > 0) ? active.value.slice(0,start-1) + after : before + after; pos = (start === end) ? Math.max(0,start-1) : start; }
        else if (key === 'clear') { next = ''; pos = 0; }
        else if (key === 'enter' && active.tagName === 'TEXTAREA') { next = before + '\n' + after; pos = start + 1; }
        else if (key === 'enter') { active.blur(); hideDock(false); return; }
        else if (key === 'arrowleft') { pos = Math.max(0, start - 1); placeCaret(active, pos, pos); return; }
        else if (key === 'arrowright') { pos = Math.min(active.value.length, end + 1); placeCaret(active, pos, pos); return; }
        else { var ch = keyToChar(kbd, key); next = before + ch + after; pos = start + ch.length; typed = true; }
        active.value = next;
        active.dispatchEvent(new Event('input', {bubbles:true}));
        active.__ripleyKeyFocus = true;
        try { active.focus(); } catch (err) {}
        active.__ripleyKeyFocus = false;
        placeCaret(active, pos, pos);
        if (typed) releaseOneShotShift();
      });
    });
  });
  if (alwaysOpen) {
    var held = cfg.duration;
    cfg.duration = 0;
    root.__keyboardOpen = true;
    paint(true);
    cfg.duration = held;
  }
}

// ── Interactive data capture (v2) ────────────────────────────────────────
// A layout published with a data table carries `data_capture` (table, schema
// version, fields, thank-you, idle reset). One submit = one atomic request
// with a client UUID that is kept for retries, so a retry can never create a
// second record. Layouts without it use the legacy per-widget endpoint.
var INTERACTIVE_VALUE_TYPES = {textbox:1, 'directory-person':1, dropdown:1, radio:1, checkbox:1, 'checkbox-list':1, 'scanner-input':1};

function interactiveUuid() {
  if (window.crypto && typeof window.crypto.randomUUID === 'function') return window.crypto.randomUUID();
  var b = new Uint8Array(16);
  if (window.crypto && window.crypto.getRandomValues) window.crypto.getRandomValues(b); else for (var i = 0; i < 16; i++) b[i] = Math.floor(Math.random() * 256);
  b[6] = (b[6] & 0x0f) | 0x40; b[8] = (b[8] & 0x3f) | 0x80;
  var h = Array.prototype.map.call(b, function(x){ return ('0' + x.toString(16)).slice(-2); }).join('');
  return h.slice(0,8) + '-' + h.slice(8,12) + '-' + h.slice(12,16) + '-' + h.slice(16,20) + '-' + h.slice(20);
}

function interactiveFallbackKey(w) {
  var p = w.props || {};
  var raw = String(p.dataField || p.label || ('w_' + w.id)).toLowerCase().replace(/[^a-z0-9]+/g, '_').replace(/^_+|_+$/g, '');
  if (!/^[a-z]/.test(raw)) raw = 'w_' + raw;
  return raw.slice(0, 63) || ('w_' + String(w.id).toLowerCase().replace(/[^a-z0-9]/g, '_')).slice(0, 63);
}

function interactiveFieldForWidget(capture, w) {
  var fid = (w.props || {}).data_field_id;
  if (!capture || !fid) return null;
  return (capture.fields || []).find(function(f){ return f.id === fid; }) || null;
}

function interactiveCollectValues(layout, widgets, root) {
  var capture = layout.data_capture, values = {}, byKey = {}, byWidget = {};
  widgets.forEach(function(w){
    if (!INTERACTIVE_VALUE_TYPES[w.widget_type]) return;
    var node = root.querySelector('[data-interactive-widget-id="' + CSS.escape(w.id) + '"]');
    if (!node) return;
    var field = interactiveFieldForWidget(capture, w);
    var key = field ? field.key : interactiveFallbackKey(w);
    var value = interactiveWidgetValue(w, node);
    // A directory search box saves its display name, the same way a text box
    // saves what was typed. A picked suggestion's email or other columns stay
    // on the fields they were mapped to. An older directory_person column still
    // receives the name/email object when that column asks for the email.
    if ((w.widget_type || w.type) === 'directory-person' && (!field || (field.type || field.field_type) !== 'directory_person')) {
      var nameBox = node.querySelector('[data-interactive-value="value"]');
      if (nameBox) value = String(nameBox.value || '');
      else if (value && typeof value === 'object' && value.name != null) value = String(value.name);
      var attrs = (w.props || {}).attribute_fields || {};
      var emailId = attrs.email;
      var emailText = nameBox && nameBox.dataset ? nameBox.dataset.directoryEmail : '';
      if (emailId && emailText) {
        var emailField = ((capture && capture.fields) || []).filter(function (f) { return f && f.id === emailId; })[0];
        if (emailField && emailField.key) values[emailField.key] = String(emailText).trim();
      }
    }
    if (typeof value === 'string') value = value.trim();
    values[key] = value;
    byKey[key] = node;
    // Layouts with several destinations send each widget's value by widget id; errors come back as "w:<id>".
    byWidget[w.id] = value;
    byKey['w:' + w.id] = node;
  });
  return {values: values, nodes: byKey, widgets: byWidget};
}

function interactiveClearErrors(root) {
  root.querySelectorAll('.interactive-field-error').forEach(function(n){ n.remove(); });
  root.querySelectorAll('[data-interactive-invalid]').forEach(function(n){ n.removeAttribute('data-interactive-invalid'); n.style.outline = ''; });
  var banner = root.querySelector('.interactive-submit-banner');
  if (banner) banner.remove();
}

function interactiveShowErrors(root, nodes, errors) {
  (errors || []).forEach(function(err){
    var node = nodes[err.key];
    if (!node) return;
    node.setAttribute('data-interactive-invalid', '1');
    var modernErrors = root.dataset && root.dataset.ixModern === '1';
    if (!modernErrors) node.style.outline = '3px solid #ef4444';
    else { node.classList.add('ix-invalid'); node.setAttribute('aria-invalid', 'true'); }
    var tip = document.createElement('div');
    tip.className = modernErrors ? 'interactive-field-error ix-error' : 'interactive-field-error';
    tip.textContent = err.message || 'Please check this field';
    tip.style.cssText = 'position:absolute;right:4px;bottom:4px;max-width:calc(100% - 8px);overflow:hidden;text-overflow:ellipsis;z-index:50;background:#ef4444;color:#fff;font:600 clamp(11px,1.2vw,16px) system-ui,sans-serif;padding:3px 8px;border-radius:6px;white-space:nowrap;pointer-events:none;';
    node.appendChild(tip);
  });
}

function interactiveBanner(root, text) {
  var banner = document.createElement('div');
  banner.className = 'interactive-submit-banner';
  banner.setAttribute('role', 'alert');
  banner.textContent = text;
  banner.style.cssText = 'position:absolute;left:50%;bottom:4%;transform:translateX(-50%);z-index:60;background:rgba(127,29,29,.95);color:#fff;font:700 clamp(13px,1.6vw,22px) system-ui,sans-serif;padding:.6em 1.2em;border-radius:12px;box-shadow:0 8px 24px rgba(0,0,0,.35);';
  root.appendChild(banner);
  setTimeout(function(){ if (banner.parentNode) banner.remove(); }, 6000);
}

// "Signing unavailable" (amber, distinct from a field error). With ms the notice goes away by itself; without, it
// stays until interactiveSigningUnavailable(root, null) removes it (the availability poll below).
function interactiveSigningUnavailable(root, text, ms) {
  var existing = root.querySelector('.interactive-signing-unavailable');
  if (!text) { if (existing) existing.remove(); return; }
  var box = existing || document.createElement('div');
  box.className = 'interactive-signing-unavailable';
  box.setAttribute('role', 'alert');
  box.textContent = '⚠ ' + text;
  box.style.cssText = 'position:absolute;left:50%;top:3%;transform:translateX(-50%);z-index:65;max-width:90%;background:rgba(146,64,14,.96);color:#fff;font:700 clamp(13px,1.6vw,22px) system-ui,sans-serif;padding:.6em 1.2em;border-radius:12px;box-shadow:0 8px 24px rgba(0,0,0,.35);text-align:center;';
  if (!existing) root.appendChild(box);
  clearTimeout(box.__hideTimer);
  if (ms) box.__hideTimer = setTimeout(function(){ if (box.parentNode && !box.__sticky) box.remove(); }, ms);
  box.__sticky = !ms;
}

// Layouts sent through the e-sign bridge whose entries need e-sign live (code + PIN, kiosk sign-in) show a standing
// "signing unavailable" notice while the server says e-sign cannot be reached (checked every 30 s; a bare boolean).
function interactiveNeedsLiveEsign(layout) {
  var c = layout && layout.data_capture;
  if (!c) return false;
  var list = Array.isArray(c.destinations) ? c.destinations : [c];
  return list.some(function(e){ return e && e.via === 'bridge' && e.requires_live_esign === true; });
}

function bindEsignAvailability(root, layout) {
  if (root.__esignAvailabilityCleanup) root.__esignAvailabilityCleanup();
  if (!interactiveNeedsLiveEsign(layout)) return;
  var stopped = false, timer = null;
  async function check() {
    if (stopped || !root.isConnected) return;
    try {
      var res = await playerFetch('/api/esign-bridge/available', {method:'GET'});
      if (res.ok) {
        var data = JSON.parse(await readPlayerTextBounded(res));
        if (data && data.available === false) interactiveSigningUnavailable(root, 'Signing is unavailable right now: the e-signature server cannot be reached. Please try again later.');
        else interactiveSigningUnavailable(root, null);
      }
    } catch (_e) { /* the signage server itself is unreachable: the offline spool handles that */ }
    if (!stopped) timer = setTimeout(check, 30000);
  }
  check();
  root.__esignAvailabilityCleanup = function(){ stopped = true; clearTimeout(timer); };
}

function interactiveResetForm(root) {
  interactiveClearErrors(root);
  root.querySelectorAll('[data-interactive-value="value"]').forEach(function(i){ i.value = ''; delete i.dataset.directoryEmail; delete i.dataset.directoryPicked; delete i.dataset.directoryCloseId; });
  document.querySelectorAll('[data-directory-panel]').forEach(function(n){ n.hidden = true; n.innerHTML = ''; });
  root.querySelectorAll('select[data-interactive-value="selected"]').forEach(function(s){ s.selectedIndex = 0; });
  root.querySelectorAll('input[data-interactive-value="selected"]').forEach(function(r){ r.checked = false; });
  root.querySelectorAll('[data-interactive-value="checked"]').forEach(function(c){ c.checked = false; });
  root.querySelectorAll('[data-interactive-list="checkedValues"]').forEach(function(c){ c.checked = false; });
  if (typeof root.__hideOnScreenKeyboard === 'function') root.__hideOnScreenKeyboard();
  else root.querySelectorAll('[data-interactive-keyboard][data-keyboard-visibility="on_focus"]').forEach(function(k){ k.style.visibility = 'hidden'; k.style.pointerEvents = 'none'; k.style.opacity = '0'; });
  root.querySelectorAll('[data-checkin-lookup]').forEach(function(node){
    var head = node.querySelector('[data-checkin-headline]');
    var detail = node.querySelector('[data-checkin-detail]');
    if (head) { head.textContent = 'Scan a device'; head.style.color = '#f8fafc'; }
    if (detail) detail.textContent = '';
    delete node.dataset.checkinRecord;
  });
  root.querySelectorAll('[data-scanner-input]').forEach(function(node){
    var input = node.querySelector('[data-scanner-field]');
    var status = node.querySelector('[data-scanner-status]');
    var shown = node.querySelector('[data-scanner-value]');
    if (input) input.value = '';
    if (shown) shown.textContent = '';
    if (status) { status.textContent = 'Ready to scan'; status.style.color = '#86efac'; }
    node.dataset.scannerState = 'ready';
  });
  root.querySelectorAll('[data-field-lookup]').forEach(function(node){
    var value = node.querySelector('[data-field-lookup-value]');
    if (value) value.textContent = node.getAttribute('data-empty-text') || 'Enter a value to look up';
  });
  if (document.activeElement && root.contains(document.activeElement)) { try { document.activeElement.blur(); } catch (_e) {} }
  root.__interactiveSubmitId = null;
  var scan = root.querySelector('[data-scanner-field]') || root.querySelector('[data-scan-mode="1"]');
  if (scan) setTimeout(function(){ try { scan.focus(); } catch (_e) {} }, 0);
}

function interactiveThankYou(root, capture, printInfo) {
  var message = (capture && capture.thank_you_message) || 'Thank you!';
  var seconds = Math.max(1, Math.min(60, Number(capture && capture.thank_you_seconds) || 4));
  if (printInfo && printInfo.job_id) {
    message = printInfo.message || 'Printing your badge...';
    seconds = Math.max(seconds, 20);
  }
  if (printInfo && printInfo.job_id === 'failed') {
    message = printInfo.message || 'Your badge could not be printed. Please see the front desk.';
  }
  var overlay = document.createElement('div');
  overlay.className = 'interactive-thank-you';
  overlay.setAttribute('role', 'status');
  overlay.style.cssText = 'position:absolute;inset:0;z-index:70;display:flex;align-items:center;justify-content:center;flex-direction:column;gap:.5em;background:rgba(15,23,42,.92);color:#fff;font:800 clamp(24px,4.5vw,72px) system-ui,sans-serif;text-align:center;padding:5%;box-sizing:border-box;';
  var check = document.createElement('div');
  check.textContent = '✓';
  check.style.cssText = 'font-size:1.6em;color:#4ade80;line-height:1;';
  var text = document.createElement('div');
  text.textContent = message;
  overlay.appendChild(check); overlay.appendChild(text);
  overlay.addEventListener('click', function(){ if (overlay.parentNode) overlay.remove(); });
  root.appendChild(overlay);
  if (printInfo && printInfo.job_id && printInfo.token) {
    var started = Date.now();
    (function poll() {
      playerFetch('/api/print-jobs/' + encodeURIComponent(printInfo.job_id) + '/kiosk-status?token=' + encodeURIComponent(printInfo.token))
        .then(function(res) { return readPlayerTextBounded(res); })
        .then(function(textBody) { var st = {}; try { st = JSON.parse(textBody); } catch (_e) {} return st; })
        .then(function(st) {
          if (!overlay.parentNode) return;
          if (st && st.status === 'printed') { text.textContent = 'Please take your badge'; return; }
          if (st && (st.status === 'failed' || st.status === 'expired' || st.status === 'held')) {
            text.textContent = 'Your badge could not be printed. Please see the front desk.';
            return;
          }
          if (Date.now() - started > 20000) {
            text.textContent = 'Your badge could not be printed. Please see the front desk.';
            return;
          }
          text.textContent = 'Printing your badge...';
          setTimeout(poll, 700);
        })
        .catch(function() {
          if (Date.now() - started > 20000 && overlay.parentNode) text.textContent = 'Your badge could not be printed. Please see the front desk.';
          else setTimeout(poll, 1000);
        });
    })();
  }
  setTimeout(function(){ if (overlay.parentNode) overlay.remove(); }, seconds * 1000);
}

// Mirrors the server's validate_record (src/interactive_data.rs) for the rules a kiosk form can break, so a record
// that will be spooled offline is checked before the visitor walks away.  The server stays authoritative online.
function interactiveValidateLocally(capture, values) {
  var errors = [];
  ((capture && capture.fields) || []).forEach(function(field) {
    if (!field || !field.key || field.hidden || field.hidden_in_version != null) return;
    var raw = values[field.key];
    var blank = raw == null || (typeof raw === 'string' && raw.trim() === '') || (Array.isArray(raw) && raw.length === 0);
    if (blank && field.default != null) { raw = field.default; blank = false; }
    function err(message) { errors.push({key: field.key, label: field.label || field.key, message: message}); }
    if (blank) { if (field.required) err('Required'); return; }
    var cfg = field.config || {}, type = field.type || field.field_type || 'text', text = typeof raw === 'string' ? raw.trim() : raw;
    function range(n) {
      if (typeof cfg.min === 'number' && n < cfg.min) return err('Must be at least ' + cfg.min);
      if (typeof cfg.max === 'number' && n > cfg.max) return err('Must be at most ' + cfg.max);
    }
    if (type === 'directory_person') {
      var person = (raw && typeof raw === 'object') ? raw.name : text;
      if (!person || String(person).trim() === '') err('Pick a name from the list');
      else if (Array.from(String(person)).length > 200) err('Name is too long');
    } else if (type === 'text' || type === 'long_text') {
      var hard = type === 'long_text' ? 4000 : 500, max = Math.min(Number(cfg.max_len) || hard, hard);
      var bad = type === 'long_text' ? /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/ : /[\u0000-\u001f\u007f]/;
      if (bad.test(String(raw))) err('Contains control characters');
      else if (Array.from(String(text)).length > max) err('At most ' + max + ' characters');
    } else if (type === 'integer' || type === 'number') {
      var n = Number(text);
      if (String(text).trim() === '' || !isFinite(n) || (type === 'integer' && Math.floor(n) !== n)) err(type === 'integer' ? 'Expected a whole number' : 'Expected a number');
      else range(n);
    } else if (type === 'bool') {
      var b = raw === true || raw === 1 || /^(true|yes|y|1|on|checked)$/i.test(String(raw).trim());
      if (!b && field.required) err('Must be checked');
    } else if (type === 'email') {
      var at = String(text).split('@'), domain = at[1] || '';
      if (String(text).length > 254 || /\s/.test(String(text)) || at.length !== 2 || !at[0] || domain.indexOf('.') < 0 || domain.charAt(0) === '.' || domain.charAt(domain.length - 1) === '.') err('Expected an email address');
    } else if (type === 'phone') {
      var digits = String(text).replace(/\D/g, '').length;
      if (digits < 5 || digits > 20 || !/^[0-9 +\-().]+$/.test(String(text))) err('Expected a phone number');
    } else if (type === 'select') {
      var opts = Array.isArray(cfg.options) ? cfg.options.map(String) : [];
      if (opts.length && opts.indexOf(String(text)) < 0) err('Not one of the options');
    } else if (type === 'date') {
      if (!/^\d{4}-\d{2}-\d{2}/.test(String(text))) err('Expected a date (YYYY-MM-DD)');
    }
  });
  return errors;
}

var playerDisplayIndex = null;
// Include the known display index in interactive data submissions.
// Returns {ok:true} on save, {ok:false, message, errors} otherwise.
async function submitInteractiveRecord(clientId, layout, widgets, root) {
  var capture = layout.data_capture;
  var collected = interactiveCollectValues(layout, widgets, root);
  if (!root.__interactiveSubmitId) root.__interactiveSubmitId = interactiveUuid();
  var body = {
    id: root.__interactiveSubmitId,
    client_id: clientId || PLAYER_CLIENT_ID || 'unknown',
    display_index: playerDisplayIndex != null ? playerDisplayIndex : undefined,
    layout_id: layout.id,
    layout_revision: capture.layout_revision != null ? capture.layout_revision : undefined,
    values: collected.values,
    collected_at: new Date().toISOString(),
    consent: capture.consent_text ? true : undefined,
  };
  if (capture.schema_version != null) body.schema_version = capture.schema_version;
  var closeEl = root.querySelector('[data-directory-lookup="1"]');
  if (closeEl && closeEl.dataset.directoryCloseId) body.close_record_id = closeEl.dataset.directoryCloseId;
  var checkinEl = root.querySelector('[data-checkin-record]');
  if (!body.close_record_id && checkinEl && checkinEl.dataset.checkinRecord) body.close_record_id = checkinEl.dataset.checkinRecord;
  // Several destinations map each widget by id. A single-table check-in still
  // needs that map so the server can match the scan and close the open checkout.
  if (capture.destinations && capture.destinations.length) body.widget_values = collected.widgets;
  if (capture.row_update) body.widget_values = collected.widgets;
  if (root.querySelector('[data-checkin-lookup]')) body.widget_values = collected.widgets;
  // Offline (the cached renderer, or a hand-off to it) nobody else validates the record before it is spooled.
  var localErrors = interactiveValidateLocally(capture, collected.values);
  function rejectLocally() {
    interactiveShowErrors(root, collected.nodes, localErrors);
    root.__interactiveSubmitId = null;
    return {ok:false, message:'Please check the highlighted fields'};
  }
  if (ripleyEmbedMode && localErrors.length) return rejectLocally();
  var res;
  try {
    res = await playerFetch('/api/data/submit', {method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify(body)});
  } catch (e) {
    if (localErrors.length && PLAYER_RENDERER_URL) return rejectLocally();
    if (interactiveOfflineHandoff(body)) return {ok:true, queued:true, handoff:true};
    return {ok:false, retry:true, message:'Could not reach the server. Please try again.'};
  }
  if (res.status === 502 || res.status === 503 || res.status === 504) {
    if (localErrors.length && PLAYER_RENDERER_URL) return rejectLocally();
    if (interactiveOfflineHandoff(body)) return {ok:true, queued:true, handoff:true};
  }
  if (res.status === 401 && PLAYER_CAPABILITY) {
    // The player capability expired while the form was open: the local renderer spool sends the record with a fresh
    // capability (the record id makes a retry idempotent), so the entry is not lost.
    if (localErrors.length && PLAYER_RENDERER_URL) return rejectLocally();
    if (interactiveOfflineHandoff(body, 'Player capability expired')) return {ok:true, queued:true, handoff:true};
  }
  var data = {};
  try { data = JSON.parse(await readPlayerTextBounded(res)); } catch (_e) {}
  if (res.ok) {
    if (data && data.id) interactiveRememberPrintRecord(root, data.id, data.table_id || (capture && capture.table_id));
    return {ok:true, data:data, queued: data && data.status === 'queued'};
  }
  if (res.status === 424 && data && data.code === 'signing_unavailable') {
    // E-sign bridge: this entry needs the e-signature server right now (code + PIN or kiosk sign-in) and it cannot be
    // reached. Nothing was stored (a PIN is never kept); the person keeps what they typed and can try again later.
    root.__interactiveSubmitId = null;
    return {ok:false, unavailable:true, message: data.error || 'Signing is unavailable right now. Please try again later.'};
  }
  if (res.status === 400 || res.status === 422 || res.status === 409) {
    interactiveShowErrors(root, collected.nodes, data.errors);
    // A rejected record was not stored: the next attempt is a new record.
    root.__interactiveSubmitId = null;
    return {ok:false, message: data.error || 'Please check the highlighted fields'};
  }
  return {ok:false, retry:true, message: (res.status >= 500 ? 'The server could not save this right now. Please try again.' : (data.error || 'This form cannot be submitted right now.'))};
}

// The live page cannot keep a record durably (the browser profile is on tmpfs, and the public page may not call the
// loopback renderer).  When the server is unreachable it hands the record to the local cached renderer by a top-level
// navigation: the renderer page reads it from the fragment (never sent over the network), spools it on disk, shows the
// thank-you and flushes the spool once the server is back.  Returns false when there is no local renderer.
function interactiveOfflineHandoff(body, reason) {
  if (!PLAYER_RENDERER_URL || !body || !body.id) return false;
  var target;
  try {
    target = new URL('offline-handoff', PLAYER_RENDERER_URL);
    if (target.protocol !== 'http:' || ['127.0.0.1', 'localhost', '[::1]'].indexOf(target.hostname) < 0) return false;
  } catch (_) { return false; }
  var record = JSON.stringify(body);
  if (record.length > 96 * 1024) return false;
  lg((reason || 'Server unreachable') + '; handing form record ' + body.id + ' to the local renderer spool');
  setTimeout(function() { window.location.replace(target.href + '#record=' + encodeURIComponent(record)); }, 0);
  return true;
}

async function postInteractivePageSubmissions(clientId, layout, widgets, root) {
  // Legacy path (layouts without a data table): one row per widget, all
  // sharing one link id so the server can group them back into one form.
  var baseAt = new Date().toISOString();
  var linkId = interactiveUuid();
  for (var i=0;i<widgets.length;i++) {
    var w = widgets[i];
    if (!INTERACTIVE_VALUE_TYPES[w.widget_type]) continue;
    var node = root.querySelector('[data-interactive-widget-id="' + CSS.escape(w.id) + '"]');
    if (!node) continue;
    var props = w.props || {};
    var payload = {
      client_id: clientId || undefined,
      layout_id: layout.id,
      layout_name: layout.name,
      widget_id: w.id,
      widget_type: w.widget_type,
      widget_label: props.label || w.widget_type,
      field: props.dataField || props.label || w.id,
      link_id: props.dataLinking || linkId,
      payload: interactiveWidgetValue(w, node),
      collected_at: baseAt,
    };
    var res = await playerFetch('/api/interactive/submit', {method:'POST', headers:{'Content-Type':'application/json'}, body:JSON.stringify(payload)});
    if (!res.ok) throw new Error(await readPlayerTextBounded(res));
  }
}

function interactiveRequiredErrors(layout, widgets, root) {
  var collected = interactiveCollectValues(layout, widgets, root);
  var api = typeof RipleyInteractive !== 'undefined' ? RipleyInteractive : null;
  if (api && typeof api.requiredWidgetErrors === 'function') {
    return { collected: collected, errors: api.requiredWidgetErrors(widgets, collected.widgets) };
  }
  var errors = [];
  (widgets || []).forEach(function(w) {
    if (!w || !w.props || !w.props.required || !INTERACTIVE_VALUE_TYPES[w.widget_type]) return;
    var value = collected.widgets[w.id];
    var missing = w.widget_type === 'checkbox' ? value !== true
      : (w.widget_type === 'checkbox-list' ? !(Array.isArray(value) && value.length) : (value == null || String(value).trim() === ''));
    if (missing) errors.push({ key: 'w:' + w.id, label: w.props.label || w.widget_type, message: 'Required' });
  });
  return { collected: collected, errors: errors };
}

function interactiveFocusFirstError(root, nodes, errors) {
  var first = (errors || [])[0];
  if (!first) return;
  var node = nodes[first.key];
  if (!node) return;
  var input = node.querySelector('input,select,textarea');
  try { (input || node).focus(); } catch (_) {}
}

function interactivePrintRoot(node) {
  var cur = node;
  while (cur && cur !== document.body) {
    if (cur.__printContext || (cur.querySelector && (cur.querySelector('.interactive-live-button') || cur.querySelector('[data-interactive-widget-id]')))) return cur;
    cur = cur.parentNode;
  }
  return node;
}

function interactiveRememberPrintRecord(node, recordId, tableId) {
  if (!recordId) return;
  var root = interactivePrintRoot(node);
  if (!root) return;
  root.__printContext = { record_id: String(recordId), table_id: tableId ? String(tableId) : '' };
}

function interactivePrintContext(root) {
  if (root && root.__printContext && root.__printContext.record_id) return root.__printContext;
  if (!root || !root.querySelector) return null;
  var lookup = root.querySelector('[data-lookup-record]');
  if (lookup && lookup.dataset.lookupRecord) return { record_id: lookup.dataset.lookupRecord, table_id: lookup.dataset.lookupTable || '' };
  var table = root.querySelector('[data-selected-record]');
  if (table && table.dataset.selectedRecord) return { record_id: table.dataset.selectedRecord, table_id: table.dataset.tableDisplayTable || '' };
  var directory = root.querySelector('[data-directory-record]');
  if (directory && directory.dataset.directoryRecord) return { record_id: directory.dataset.directoryRecord, table_id: '' };
  var checkin = root.querySelector('[data-checkin-record]');
  if (checkin && checkin.dataset.checkinRecord) return { record_id: checkin.dataset.checkinRecord, table_id: '' };
  return null;
}

async function runInteractivePrintLabel(clientId, layout, widget, root, btn) {
  if (!widget || !layout) return;
  var now = Date.now();
  if (btn && btn.__printBusyUntil && now < btn.__printBusyUntil) return;
  if (btn) btn.__printBusyUntil = now + 1500;
  var ctx = interactivePrintContext(root) || {};
  var body = {
    client_id: clientId || PLAYER_CLIENT_ID || 'unknown',
    display_index: playerDisplayIndex != null ? playerDisplayIndex : undefined,
    layout_id: layout.id,
    widget_id: widget.id,
    record_id: ctx.record_id || undefined,
    table_id: ctx.table_id || undefined,
  };
  try {
    var res = await playerFetch('/api/data/print-label', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
    var data = {};
    try { data = JSON.parse(await readPlayerTextBounded(res)); } catch (_e) {}
    if (res.ok && data && data.job_id) {
      interactiveThankYou(root, layout.data_capture, data);
      return;
    }
    interactiveThankYou(root, layout.data_capture, { job_id: 'failed', message: (data && data.error) || 'Your badge could not be printed. Please see the front desk.' });
  } catch (_e) {
    interactiveThankYou(root, layout.data_capture, { job_id: 'failed', message: 'Your badge could not be printed. Please see the front desk.' });
  }
}

// One entry point for submit buttons and countdown "submit page".
async function runInteractiveSubmit(clientId, layout, widgets, root) {
  interactiveClearErrors(root);
  var required = interactiveRequiredErrors(layout, widgets, root);
  if (required.errors.length) {
    interactiveShowErrors(root, required.collected.nodes, required.errors);
    interactiveFocusFirstError(root, required.collected.nodes, required.errors);
    var names = required.errors.map(function(err) { return err.label; }).join(', ');
    interactiveBanner(root, 'Required: ' + names);
    return {ok:false, message:'Required: ' + names};
  }
  if (layout && layout.data_capture && layout.data_capture.table_id) {
    var result = await submitInteractiveRecord(clientId, layout, widgets, root);
    if (result.ok && result.handoff) { interactiveResetForm(root); return result; }
    if (result.ok) {
      await ripleyRefreshDropdowns(root, layout, clientId);
      interactiveThankYou(root, layout.data_capture, result.data && result.data.print);
      interactiveResetForm(root);
    }
    else if (result.unavailable) interactiveSigningUnavailable(root, result.message, 10000);
    else interactiveBanner(root, result.message);
    return result;
  }
  try {
    await postInteractivePageSubmissions(clientId, layout, widgets, root);
    interactiveThankYou(root, null);
    interactiveResetForm(root);
    return {ok:true};
  } catch (e) {
    lg('Interactive submit failed: ' + (e && e.message ? e.message : e));
    interactiveBanner(root, 'Could not send. Please try again.');
    return {ok:false};
  }
}

// Clears a half-filled form after the configured idle time.
function bindInteractiveIdleReset(root, layout) {
  if (root.__interactiveIdleCleanup) root.__interactiveIdleCleanup();
  var seconds = Number(layout && layout.data_capture && layout.data_capture.idle_seconds) || 0;
  if (!(seconds > 0)) return;
  var timer = null;
  function arm() { clearTimeout(timer); timer = setTimeout(function(){ if (root.isConnected) interactiveResetForm(root); }, seconds * 1000); }
  var events = ['input', 'change', 'pointerdown', 'keydown'];
  events.forEach(function(ev){ root.addEventListener(ev, arm, true); });
  root.__interactiveIdleCleanup = function(){ clearTimeout(timer); events.forEach(function(ev){ root.removeEventListener(ev, arm, true); }); };
}


async function startCountdownRuntime(root, currentLayout, clientId, layoutCache, fetchAndCacheLayout, cacheLayout, wireInteractiveRuntime) {
  if (!root) return;
  if (root.__countdownTimer) clearInterval(root.__countdownTimer);
  var nodes = Array.prototype.slice.call(root.querySelectorAll('[data-countdown-widget]'));
  if (!nodes.length) return;
  function fitCountdownNode(node) {
    var value = node.querySelector('.countdown-value');
    if (!value || !node.clientWidth || !node.clientHeight) return;
    var requested = ripleyCountdownFontSize(node.dataset.countdownFontSize) * ripleyRenderScale();
    // Text Size is an explicit user setting. Do not auto-fit it back to a
    // shared width/height cap: that made different configured values render
    // at the same size. The widget remains overflow-hidden, so the user can
    // enlarge the text deliberately when the countdown string is long.
    value.style.fontSize = Math.floor(requested) + 'px';
    var label = value.previousElementSibling;
    if (label) label.style.fontSize = Math.max(8, Math.min(24, Math.floor(Math.min(node.clientWidth / Math.max(8, label.textContent.length * 0.55), node.clientHeight * 0.16)))) + 'px';
  }
  function formatRemaining(ms, expiryText) {
    if (ms <= 0) return expiryText || '';
    var days = Math.floor(ms / 86400000);
    var hours = Math.floor((ms % 86400000) / 3600000);
    var minutes = Math.floor((ms % 3600000) / 60000);
    var seconds = Math.floor((ms % 60000) / 1000);
    return days > 0 ? days + 'd ' + hours + 'h' : hours > 0 ? hours + 'h ' + minutes + 'm' : minutes > 0 ? minutes + 'm ' + seconds + 's' : seconds + 's';
  }
  async function expire(node) {
    if (node.dataset.countdownExpired === '1') return;
    node.dataset.countdownExpired = '1';
    var action = node.dataset.countdownAction || 'none';
    if (action === 'submit_page') {
      await runInteractiveSubmit(clientId, currentLayout, currentLayout.widgets || [], root);
      return;
    }
    if (action !== 'page_switch') return;
    var targetId = node.dataset.countdownTargetLayout;
    if (!targetId) return;
    // Revalidate the target before switching so an edited countdown destination
    // cannot display an older cached snapshot. Keep the cache as an offline
    // fallback if the fresh request fails.
    var target = await fetchAndCacheLayout(targetId, true) || layoutCache[targetId];
    if (!target) { lg('Countdown target layout missing: ' + targetId); return; }
    resetInteractiveRuntime(root);
    root.innerHTML = (target.widgets || []).slice().sort(function(a,b){ return a.z - b.z; }).map(function(widget){ return buildWidgetHTML(Object.assign({}, widget, {_layout_id: target.id, _interactiveLayout: target})); }).join('');
    ripleyRefreshDataTables(root, 'player', clientId);
    bindFieldLookup(root, target, clientId, 'player');
    ripleyFitTrafficTemplateText(root);
    injectInstalledFontsIntoIframes(root);
    initVideoWidgets(target.widgets || [], root);
    initCameraWidgets(target.widgets || [], root);
    initImageWidgets(target.widgets || [], root);
    cacheLayout(target);
    await startCountdownRuntime(root, target, clientId, layoutCache, fetchAndCacheLayout, cacheLayout, wireInteractiveRuntime);
    await wireInteractiveRuntime(root, target, clientId);
    lg('Switched to layout ' + targetId + ' after countdown expired');
  }
  function tick() {
    var now = Date.now();
    nodes.forEach(function(node) {
      if (!document.documentElement.contains(node)) return;
      var target;
      if ((node.dataset.countdownMode || 'date') === 'duration') {
        var units = {seconds:1000, minutes:60000, hours:3600000, days:86400000};
        var duration = Math.max(1, Number(node.dataset.countdownDurationValue || 1)) * (units[node.dataset.countdownDurationUnit || 'minutes'] || 60000);
        if (!node.dataset.countdownStartedAt) node.dataset.countdownStartedAt = String(now);
        target = new Date(Number(node.dataset.countdownStartedAt) + duration);
      } else {
        target = new Date(node.dataset.countdownTarget || '');
      }
      if (isNaN(target.getTime())) return;
      var diff = target.getTime() - now;
      var value = node.querySelector('.countdown-value');
      if (value) value.textContent = formatRemaining(diff, node.dataset.countdownExpiryText || '');
      fitCountdownNode(node);
      if (diff <= 0) expire(node);
    });
  }
  tick();
  root.__countdownTimer = setInterval(tick, 1000);
}


function initImageWidgets(widgets, root) {
  root = root || document;
  root.querySelectorAll('[data-image-widget-id]').forEach(function(node) {
    var w = (widgets || []).find(function(x){ return x.id === node.dataset.imageWidgetId; });
    if (!w) return;
    var p = w.props || {}, list = Array.isArray(p.playlist) && p.playlist.length ? p.playlist : (p.url ? [{url:p.url}] : []);
    if (list.length < 2) return;
    var ordered = p.shuffle ? shuffleImagePlaylist(list) : list.slice(), index = 0, timer = null, stopped = false;
    node.__imageStop && node.__imageStop();
    function show() { var item = ordered[index]; if (item && item.url) node.src = item.url; }
    function schedule() {
      if (stopped) return;
      var item = ordered[index], seconds = Math.max(1, Math.min(3600, Number(item && item.duration) || Number(p.slide_duration) || 10));
      timer = setTimeout(advance, seconds * 1000);
    }
    function advance() {
      index++;
      if (index >= ordered.length) {
        if (p.loop === false) { stopped = true; return; }
        ordered = p.shuffle ? shuffleImagePlaylist(list) : list.slice(); index = 0;
      }
      show(); schedule();
    }
    show(); schedule();
    node.__imageStop = function(){ stopped = true; if (timer) clearTimeout(timer); };
  });
}
function shuffleImagePlaylist(arr) { var a = arr.slice(); for (var i=a.length-1;i>0;i--) { var j=Math.floor(Math.random()*(i+1)), t=a[i]; a[i]=a[j]; a[j]=t; } return a; }

// Camera filters are a closed, renderer-owned vocabulary. The selected
// value never becomes CSS; it is mapped to one of these fixed effects.
function ripleyCameraFilterName(value) {
  return ['none', 'grayscale', 'sepia', 'halloween'].indexOf(value) >= 0 ? value : 'none';
}
function ripleyCameraFilterCss(value) {
  return ({
    none: 'none',
    grayscale: 'grayscale(1)',
    sepia: 'sepia(1)',
    halloween: 'saturate(1.35) contrast(1.15) hue-rotate(300deg)',
  })[ripleyCameraFilterName(value)];
}
function ripleyCameraFilterOverlay(value, id) {
  if (ripleyCameraFilterName(value) !== 'halloween') return '';
  return '<span data-camera-filter-overlay="halloween" data-camera-filter-overlay-id="' + ripleyTplEsc(id) + '" aria-hidden="true" style="position:absolute;inset:0;pointer-events:none;background:linear-gradient(135deg,rgba(249,115,22,.34),rgba(88,28,135,.42));mix-blend-mode:screen;opacity:.8;"></span>';
}

// Camera capture is deliberately browser-local and disabled unless the
// persisted widget explicitly opts in. No frame is serialized or uploaded.
function initCameraWidgets(widgets, root) {
  root = root || document;
  var nodes = root.querySelectorAll ? root.querySelectorAll('[data-camera-widget-id]') : [];
  (widgets || []).forEach(function(w) {
    if (w.widget_type !== 'camera' || (w.props || {}).capture_enabled !== true) return;
    var p = w.props || {}, node = null;
    for (var i = 0; i < nodes.length; i++) {
      if (nodes[i].getAttribute('data-camera-widget-id') === String(w.id)) { node = nodes[i]; break; }
    }
    if (!node && root.querySelector) node = root.querySelector('[data-camera-widget-id="' + ripleyTplEsc(w.id) + '"]');
    if (!node || !navigator.mediaDevices || typeof navigator.mediaDevices.getUserMedia !== 'function') return;
    var facing = ['user', 'environment', 'left', 'right'].indexOf(p.facing_mode) >= 0 ? p.facing_mode : 'environment';
    var constraints = {
      video: {
        facingMode: { ideal: facing },
        width: { ideal: 1280, max: 1280 },
        height: { ideal: 720, max: 720 },
        frameRate: { ideal: 30, max: 30 },
      },
      audio: false,
    };
    node.muted = true;
    node.autoplay = true;
    node.playsInline = true;
    navigator.mediaDevices.getUserMedia(constraints).then(function(stream) {
      node.srcObject = stream;
      var attempt = node.play();
      if (attempt && typeof attempt.catch === 'function') attempt.catch(function(){});
    }).catch(function() {
      var status = root.querySelector ? root.querySelector('[data-camera-status="' + ripleyTplEsc(w.id) + '"]') : null;
      if (status) status.textContent = 'Camera unavailable';
    });
  });
}

// Video playlist support is shared by the live player and standalone Layout Preview.
// Keep this initializer at top level so preview.js can invoke the canonical runtime.
var videoWidgets = {};
function parseVideoWaitAfter(value) {
  var text = String(value == null ? '' : value).trim().toLowerCase();
  text = text.replace(/\s*(?:seconds?|secs?|s)\s*$/, '').trim();
  var range = text.match(/^(\d+(?:\.\d+)?)\s*[-–—]\s*(\d+(?:\.\d+)?)$/);
  var min, max;
  if (range) {
    min = Number(range[1]);
    max = Number(range[2]);
  } else if (/^\d+(?:\.\d+)?$/.test(text)) {
    min = max = Number(text);
  } else {
    return {min: 0, max: 0};
  }
  if (!Number.isFinite(min) || !Number.isFinite(max)) return {min: 0, max: 0};
  min = Math.max(0, Math.min(86400, min));
  max = Math.max(0, Math.min(86400, max));
  if (max < min) { var swap = min; min = max; max = swap; }
  return {min: min, max: max};
}
function videoWaitAfterSeconds(value, randomFn) {
  var parsed = parseVideoWaitAfter(value);
  if (parsed.max <= parsed.min) return parsed.min;
  var random = typeof randomFn === 'function' ? Number(randomFn()) : Math.random();
  random = Number.isFinite(random) ? Math.max(0, Math.min(0.999999999, random)) : 0;
  if (Number.isInteger(parsed.min) && Number.isInteger(parsed.max)) {
    return parsed.min + Math.floor(random * (parsed.max - parsed.min + 1));
  }
  return parsed.min + (parsed.max - parsed.min) * random;
}
function videoWaitAfterHasDelay(value) {
  return parseVideoWaitAfter(value).max > 0;
}
function shuffleVideoPlaylist(arr) { var a = arr.slice(); for (var i=a.length-1;i>0;i--) { var j=Math.floor(Math.random()*(i+1)), t=a[i]; a[i]=a[j]; a[j]=t; } return a; }
function initVideoWidgets(widgets, root) {
  (widgets || []).forEach(function(w) {
    if (w.widget_type !== 'video') return;
    var p = w.props || {}, playlist = Array.isArray(p.playlist) && p.playlist.length ? p.playlist : (p.url ? [{name:'',url:p.url}] : []);
    var node = (root || document).querySelector('[data-video-widget-id="' + w.id + '"]');
    if (!node || !playlist.length) return;
    var ordered = p.shuffle ? shuffleVideoPlaylist(playlist) : playlist.slice(), state = videoWidgets[w.id];
    var key = ordered.map(function(x){return x.url + ':' + String(x.wait_after || '');}).join('|') + '|' + (p.loop ? '1' : '0') + '|' + (p.shuffle ? '1' : '0');
    if (state && state.node === node && state.key === key) return;
    if (state) { state.node.pause(); if (state.waitTimer) clearTimeout(state.waitTimer); if (state.endedHandler) state.node.removeEventListener('ended', state.endedHandler); if (state.endCheckHandler) state.node.removeEventListener('timeupdate', state.endCheckHandler); state.node.onended = null; state.node.onerror = null; }
    state = {node:node, list:ordered, index:0, loop:p.loop !== false, shuffle:!!p.shuffle, failed:{}, key:key, advancing:false, finished:false, waitTimer:null}; videoWidgets[w.id]=state;
    if (typeof ripleyPreviewMode !== 'undefined' && ripleyPreviewMode) {
      // Preview playback must be muted before the first play() call. Setting
      // muted only after play() races the browser autoplay policy.
      node.muted = true;
      node.defaultMuted = true;
      node.autoplay = true;
      node.playsInline = true;
      node.preload = 'auto';
      node.setAttribute('muted', '');
    }
    function play() {
      var item=state.list[state.index]; if (!item || !item.url) return;
      if (typeof ripleyPreviewMode !== 'undefined' && ripleyPreviewMode) {
        state.node.muted = true;
        state.node.defaultMuted = true;
      }
      var playbackUrl=item.url;
      if (/^(https?:|\/)/.test(playbackUrl)) playbackUrl += (playbackUrl.indexOf('?') >= 0 ? '&' : '?') + 'ripley_video=' + encodeURIComponent(w.id) + '-' + Date.now() + '-' + state.index;
      state.node.src=playbackUrl;
      state.node.load();
      var attempt=state.node.play();
      if (attempt && typeof attempt.catch === 'function') attempt.catch(function(){});
    }
    function advanceToNext() {
      state.index++;
      if (state.index >= state.list.length) {
        if (!state.loop) { state.finished=true; state.advancing=false; return; }
        state.list = state.shuffle ? shuffleVideoPlaylist(playlist) : playlist.slice();
        state.index=0;
        state.failed={};
      }
      try { play(); } finally { state.advancing=false; }
    }
    function advanceAfterEnd() {
      if (state.advancing || state.finished) return;
      state.advancing=true;
      var currentItem=state.list[state.index];
      var hasNext = state.index + 1 < state.list.length || state.loop;
      var waitSeconds = hasNext ? videoWaitAfterSeconds(currentItem && currentItem.wait_after) : 0;
      if (waitSeconds > 0) {
        state.waitTimer=setTimeout(function(){
          state.waitTimer=null;
          advanceToNext();
        }, Math.round(waitSeconds * 1000));
        return;
      }
      advanceToNext();
    }
    function checkVideoEnd() {
      if (state.advancing || state.finished) return;
      var duration=Number(state.node.duration), current=Number(state.node.currentTime);
      if (state.node.ended || (Number.isFinite(duration) && duration > 0 && current >= duration - 0.25)) advanceAfterEnd();
    }
    function skipFailedVideo() {
      var item=state.list[state.index], failedUrl=item && item.url;
      if (failedUrl) state.failed[failedUrl]=true;
      lg('Video source failed: ' + (failedUrl || '(empty)') + ' — skipping');
      var next=state.index+1;
      while (next < state.list.length && state.failed[state.list[next].url]) next++;
      if (next >= state.list.length) {
        if (!state.loop) return;
        state.list = state.shuffle ? shuffleVideoPlaylist(playlist) : playlist.slice();
        next=0;
        while (next < state.list.length && state.failed[state.list[next].url]) next++;
        if (next >= state.list.length) { lg('All video sources failed'); return; }
        state.failed={};
      }
      state.index=next;
      play();
    }
    state.endedHandler = advanceAfterEnd;
    state.endCheckHandler = checkVideoEnd;
    node.loop = state.list.length === 1 && state.loop && !videoWaitAfterHasDelay(state.list[0] && state.list[0].wait_after);
    node.addEventListener('ended', state.endedHandler);
    node.addEventListener('timeupdate', state.endCheckHandler);
    node.onerror = skipFailedVideo;
    if (typeof ripleyPreviewMode !== 'undefined' && ripleyPreviewMode) {
      node.addEventListener('canplay', function(){
        var attempt=node.play();
        if (attempt && typeof attempt.catch === 'function') attempt.catch(function(){});
      });
    }
    play();
  });
}

function scannerTerminator(widget) {
  var value = widget && widget.props && widget.props.terminator;
  return value === 'enter' || value === 'tab' ? value : 'both';
}

function paintScanner(node, scanned) {
  var status = node.querySelector('[data-scanner-status]');
  var shown = node.querySelector('[data-scanner-value]');
  var input = node.querySelector('[data-scanner-field]');
  if (scanned) {
    node.dataset.scannerState = 'scanned';
    if (status) { status.textContent = 'Scanned'; status.style.color = '#93c5fd'; }
    if (shown) shown.textContent = input ? String(input.value || '') : '';
  } else {
    node.dataset.scannerState = 'ready';
    if (status) { status.textContent = 'Ready to scan'; status.style.color = '#86efac'; }
  }
}

function resetInteractiveRuntime(root) {
  if (!root) return;
  if (root.__ixScaleObserver) { try { root.__ixScaleObserver.disconnect(); } catch (e) {} root.__ixScaleObserver = null; }
  if (root.__countdownTimer) { clearInterval(root.__countdownTimer); root.__countdownTimer = null; }
  if (typeof root.__interactiveIdleCleanup === 'function') root.__interactiveIdleCleanup();
  if (typeof root.__esignAvailabilityCleanup === 'function') root.__esignAvailabilityCleanup();
  if (typeof root.__fieldLookupCleanup === 'function') root.__fieldLookupCleanup();
  if (typeof root.__checkinLookupCleanup === 'function') root.__checkinLookupCleanup();
  if (typeof root.__directoryLookupCleanup === 'function') root.__directoryLookupCleanup();
  if (root.__keyboardDocDown && typeof document !== 'undefined' && document.removeEventListener) {
    document.removeEventListener('pointerdown', root.__keyboardDocDown, true);
    root.__keyboardDocDown = null;
  }
  if (root.__scannerFocusTimer) { clearTimeout(root.__scannerFocusTimer); root.__scannerFocusTimer = null; }
  if (root.__fieldLookupTimer) { clearTimeout(root.__fieldLookupTimer); root.__fieldLookupTimer = null; }
  root.__keyboardOpen = false;
  root.__fieldLookupBound = false;
  root.__interactiveIdleCleanup = null;
  root.__esignAvailabilityCleanup = null;
  if (typeof RipleyInteractive !== 'undefined' && RipleyInteractive.clearTheme) RipleyInteractive.clearTheme(root);
  else if (root.classList) {
    root.classList.remove('ix-root');
    if (root.dataset) delete root.dataset.ixModern;
    if (root.style && root.style.removeProperty) {
      ['--ix-accent', '--ix-accent-text', '--ix-surface', '--ix-surface-text', '--ix-border', '--ix-danger', '--ix-radius', '--ix-touch', '--ix-font', '--ix-fast', '--ix-med'].forEach(function(name) {
        root.style.removeProperty(name);
      });
    }
  }
  if (root.style) root.style.containerType = '';
}

function bindScannerInput(root, layout) {
  var nodes = Array.prototype.slice.call(root.querySelectorAll('[data-scanner-input]'));
  if (!nodes.length) return;
  function widgetById(id) {
    return ((layout && layout.widgets) || []).filter(function(w){ return String(w.id) === String(id); })[0] || null;
  }
  nodes.forEach(function(node) {
    if (node.__scannerBound) return;
    node.__scannerBound = true;
    var input = node.querySelector('[data-scanner-field]');
    if (!input) return;
    var host = node.closest('[data-ripley-widget-id]') || node;
    var widgetId = host.getAttribute('data-ripley-widget-id') || host.getAttribute('data-interactive-widget-id') || '';
    var spec = widgetById(widgetId);
    var terminator = node.getAttribute('data-scanner-terminator') || scannerTerminator(spec);
    function commit() {
      var value = String(input.value || '').trim();
      input.value = value;
      paintScanner(node, !!value);
      try { input.dispatchEvent(new Event('input', { bubbles: true })); } catch (_e) {}
      try { input.dispatchEvent(new Event('change', { bubbles: true })); } catch (_e) {}
      try { input.dispatchEvent(new CustomEvent('screentra-scan', { bubbles: true, detail: { value: value, widgetId: widgetId } })); } catch (_e) {}
      try { input.blur(); } catch (_e) {}
    }
    function arm() {
      paintScanner(node, false);
      try { input.focus(); input.setSelectionRange(0, String(input.value || '').length); } catch (_e) {}
    }
    input.addEventListener('keydown', function(e) {
      var enter = e.key === 'Enter' && (terminator === 'both' || terminator === 'enter');
      var tab = e.key === 'Tab' && (terminator === 'both' || terminator === 'tab');
      if (!enter && !tab) return;
      e.preventDefault();
      e.stopPropagation();
      commit();
    });
    node.addEventListener('click', function() { arm(); });
    input.addEventListener('focus', function() { paintScanner(node, false); });
    paintScanner(node, !!(input.value && String(input.value).trim()));
  });
  var first = root.querySelector('[data-scanner-field]');
  if (first) {
    if (root.__scannerFocusTimer) clearTimeout(root.__scannerFocusTimer);
    root.__scannerFocusTimer = setTimeout(function(){ try { first.focus(); first.setSelectionRange(0, String(first.value || '').length); } catch (_e) {} }, 0);
  }
}

function sourceWidgetValue(root, widgetId) {
  if (!widgetId) return '';
  var host = root.querySelector('[data-ripley-widget-id="' + CSS.escape(widgetId) + '"], [data-interactive-widget-id="' + CSS.escape(widgetId) + '"]');
  if (!host) return '';
  var valueEl = host.querySelector('[data-interactive-value="value"]');
  if (valueEl) return String(valueEl.value || '').trim();
  var selected = host.querySelector('[data-interactive-value="selected"]');
  if (selected) {
    if (selected.tagName === 'SELECT') return String(selected.value || '').trim();
    var checked = host.querySelector('[data-interactive-value="selected"]:checked');
    return checked ? String(checked.value || '').trim() : '';
  }
  return '';
}

function bindFieldLookup(root, layout, clientId, mode) {
  if (typeof root.__fieldLookupCleanup === 'function') root.__fieldLookupCleanup();
  var boxes = Array.prototype.slice.call(root.querySelectorAll('[data-field-lookup]'));
  if (!boxes.length) return;
  function widgetById(id) {
    return ((layout && layout.widgets) || []).filter(function(w){ return String(w.id) === String(id); })[0] || null;
  }
  function paint(node, text, tone) {
    var value = node.querySelector('[data-field-lookup-value]');
    if (!value) return;
    value.textContent = text || '';
    value.style.color = tone === 'missing' ? '#fca5a5' : '#f8fafc';
  }
  async function lookup(box, code) {
    var spec = widgetById(box.getAttribute('data-field-lookup-widget'));
    var props = (spec && spec.props) || {};
    var emptyText = props.empty_text || 'Enter a value to look up';
    var missingText = props.not_found_text || 'No match';
    box.setAttribute('data-empty-text', emptyText);
    if (!code) { paint(box, emptyText); return; }
    var layoutId = (layout && layout.id) || box.getAttribute('data-field-lookup-layout') || '';
    var widgetId = box.getAttribute('data-field-lookup-widget') || '';
    var query = new URLSearchParams({ layout_id: layoutId, widget: widgetId, q: code });
    var preview = mode === 'preview' || (typeof ripleyPreviewMode !== 'undefined' && ripleyPreviewMode);
    if (!preview) {
      var id = clientId || (typeof PLAYER_CLIENT_ID !== 'undefined' ? PLAYER_CLIENT_ID : '');
      if (!id || playerDisplayIndex == null) { paint(box, missingText, 'missing'); return; }
      query.set('client_id', id);
      query.set('display_index', String(playerDisplayIndex));
    }
    var url = '/api/data/display/lookup' + (preview ? '/preview' : '') + '?' + query;
    var res;
    try { res = preview ? await window.fetch(url, { cache: 'no-store' }) : await playerFetch(url); } catch (e) { paint(box, missingText, 'missing'); return; }
    if (!res.ok) { paint(box, missingText, 'missing'); return; }
    var data = {};
    try { data = JSON.parse(await readPlayerTextBounded(res)); } catch (e) { paint(box, missingText, 'missing'); return; }
    if (data && data.status === 'found' && data.value) {
      paint(box, String(data.value));
      if (data.record_id) {
        box.dataset.lookupRecord = data.record_id;
        if (data.table_id) box.dataset.lookupTable = data.table_id;
        interactiveRememberPrintRecord(root, data.record_id, data.table_id);
      }
    }
    else if (data && data.status === 'empty') { paint(box, emptyText); delete box.dataset.lookupRecord; }
    else { paint(box, missingText, 'missing'); delete box.dataset.lookupRecord; }
  }
  function refresh(box, immediate) {
    var spec = widgetById(box.getAttribute('data-field-lookup-widget'));
    var props = (spec && spec.props) || {};
    var sourceId = props.source_widget_id || props.scan_widget_id || '';
    var code = sourceWidgetValue(root, sourceId);
    clearTimeout(box.__fieldLookupTimer);
    if (!immediate) {
      box.__fieldLookupTimer = setTimeout(function(){ lookup(box, code); }, 280);
      return;
    }
    lookup(box, code);
  }
  boxes.forEach(function(box) { refresh(box, true); });
  function onSourceEvent(e, immediate) {
    var host = e.target && e.target.closest && (e.target.closest('[data-ripley-widget-id]') || e.target.closest('[data-interactive-widget-id]'));
    var from = host && (host.getAttribute('data-ripley-widget-id') || host.getAttribute('data-interactive-widget-id'));
    boxes.forEach(function(box) {
      var spec = widgetById(box.getAttribute('data-field-lookup-widget'));
      var watch = spec && spec.props && (spec.props.source_widget_id || spec.props.scan_widget_id);
      if (watch && from && String(watch) !== String(from)) return;
      refresh(box, immediate);
    });
  }
  function onInput(e) { onSourceEvent(e, false); }
  function onChange(e) { onSourceEvent(e, true); }
  function onScan(e) {
    var from = e.detail && e.detail.widgetId;
    boxes.forEach(function(box) {
      var spec = widgetById(box.getAttribute('data-field-lookup-widget'));
      var watch = spec && spec.props && (spec.props.source_widget_id || spec.props.scan_widget_id);
      if (watch && from && String(watch) !== String(from)) return;
      refresh(box, true);
    });
  }
  root.addEventListener('input', onInput);
  root.addEventListener('change', onChange);
  root.addEventListener('screentra-scan', onScan);
  root.__fieldLookupBound = true;
  root.__fieldLookupCleanup = function() {
    boxes.forEach(function(box) { clearTimeout(box.__fieldLookupTimer); });
    root.removeEventListener('input', onInput);
    root.removeEventListener('change', onChange);
    root.removeEventListener('screentra-scan', onScan);
    root.__fieldLookupBound = false;
    root.__fieldLookupCleanup = null;
  };
}


async function init() {
  var urlParams = new URLSearchParams(window.location.search);
  var targetDisplay = urlParams.get('display');
  var clientId = urlParams.get('client_id');
  if (clientId) document.documentElement.classList.add('virtual-player');
  lg('Player starting, target display: ' + targetDisplay + (clientId ? ' (client=' + clientId + ')' : ''));

  // Pre-load installed fonts so font_family CSS on any widget can
  // resolve. Failures here are non-fatal: a missing font just falls
  // back to the next family in the stack. Cached for the lifetime
  // of the page; admin installs won't take effect on a running
  // player until reload (acceptable — admin rarely installs fonts
  // on a live screen).
  try {
    var fontsResp = await playerFetch('/api/fonts/installed');
    if (fontsResp.ok) {
      var fontsList = await readPlayerJsonBounded(fontsResp);
      injectInstalledFonts(fontsList);
      await ripleyPrepareAddonFonts(fontsList);
    }
  } catch (_fe) { /* ignore — fonts are optional */ }
  // 0.1.13: pick up fonts installed while the player runs (new families only; no reload needed).
  setInterval(function() {
    playerFetch('/api/fonts/installed').then(function(r) { return r.ok ? readPlayerJsonBounded(r) : null; }).then(function(list) {
      if (!Array.isArray(list)) return;
      injectInstalledFonts(list);
      return ripleyPrepareAddonFonts(list);
    }).catch(function() {});
  }, 120000);

  // Prefer fetching THIS client's displays (DP-2/DP-4 etc. on the player box
  // rather than the server's own outputs). Fall back to /api/displays when
  // we don't know the client_id, or when the client-scoped endpoint fails.
  // Wake/startup race fix: the target display may be missing from the list
  // for a short while (e.g. right after a display wakes from sleep the server
  // still has it marked disconnected until the next client heartbeat), or the
  // list request may fail transiently. Keep polling every few seconds until
  // the display shows up instead of giving up; the normal initialisation and
  // renderLoop below then run exactly once (no timers are started in here).
  var displays = null;
  var activeDisplays = [];
  var myDisplay = null;
  var displayWaitAttempts = 0;
  while (!myDisplay) {
    displays = null;
    if (clientId) {
      try {
        var r = await playerFetch('/api/clients/' + encodeURIComponent(clientId) + '/displays', {cache:'no-store'});
        if (r.ok) displays = await readPlayerJsonBounded(r);
      } catch (_e) { /* fall through */ }
    }
    if (!Array.isArray(displays)) {
      try {
        displays = await playerFetch('/api/displays', {cache:'no-store'}).then(function(r){return readPlayerJsonBounded(r);});
      } catch (_e2) { displays = null; }
    }
    activeDisplays = (Array.isArray(displays) ? displays : []).filter(function(d){
      var status = String(d.status || 'connected').toLowerCase();
      var statusOk = (status === 'connected' || status === 'online' || status === 'active');
      return statusOk && (d.enabled===undefined || d.enabled);
    });

    if (targetDisplay) {
      myDisplay = activeDisplays.find(function(d){return d.connector === targetDisplay;});
    } else {
      myDisplay = activeDisplays[0];
    }
    if (myDisplay) break;

    displayWaitAttempts++;
    if (displayWaitAttempts === 1 || displayWaitAttempts % 15 === 0) {
      lg('Display not ready for target: ' + targetDisplay + ' (attempt ' + displayWaitAttempts + '); retrying every 4s');
    }
    if (displayWaitAttempts === 1) {
      document.getElementById('player').innerHTML = '<div style="color:white;padding:20px;font-size:32px;">Waiting for display: ' + (targetDisplay || 'none') + '</div>';
    }
    await new Promise(function(resolve){ setTimeout(resolve, 4000); });
  }
  if (displayWaitAttempts > 0) lg('Display ' + (targetDisplay || myDisplay.connector) + ' became ready after ' + displayWaitAttempts + ' retries');

  if (myDisplay.display_index != null && myDisplay.display_index !== '' && Number.isInteger(Number(myDisplay.display_index))) playerDisplayIndex = Number(myDisplay.display_index);

  lg('Using display: ' + myDisplay.connector);
  var player = document.getElementById('player');
  player.innerHTML = '';

  var r = document.createElement('div');
  r.className = 'region';
  r.id = 'r-' + myDisplay.connector;
  r.style.cssText = 'position:absolute;top:0;left:0;width:100vw;height:100vh;container-type:inline-size;';
  player.appendChild(r);

  var myConnector = myDisplay.connector;
  var currentContentKey = null;
  // A transient empty assignment must not replace a working layout with a
  // misleading no-layout screen. Keep the last successful display assignment
  // in memory until a later real assignment arrives.
  var lastKnownGoodDisplay = null;

  async function fetchClientDisplayAssignment() {
    if (!clientId) return null;
    try {
      var dr = await playerFetch('/api/clients/' + encodeURIComponent(clientId) + '/displays', {cache:'no-store'});
      if (!dr.ok) return null;
      var ds = await readPlayerJsonBounded(dr);
      var selected = ds.find(function(d){ return d.connector === myConnector || Number(d.display_index) === Number(myDisplay.display_index); });
      if (!selected) return null;
      // The display assignment keeps the layout ID stable across publishes.
      // Read the published revision as well so a new immutable revision causes
      // the already-running player page to rebuild its layer instead of
      // treating the display as unchanged forever.
      var index = Number(selected.display_index);
      if (selected.display_index != null && selected.display_index !== '' && Number.isInteger(index)) playerDisplayIndex = index;
      if (Number.isFinite(index)) {
        try {
          var configUrl = '/api/clients/' + encodeURIComponent(clientId) + '/displays/' + index + '/config';
          var cr = await playerFetchJsonConditional(configUrl, {cache:'no-store'});
          if (cr.response.ok || cr.notModified) {
            var config = cr.json;
            selected = Object.assign({}, selected, {
              active_layout_revision: config.active_layout_revision,
              next_change_at: config.next_change_at || selected.next_change_at || null,
              emergency: Object.prototype.hasOwnProperty.call(config, 'emergency') ? config.emergency : selected.emergency
            });
            applyEmergencyOverlay(selected.emergency, index);
          }
        } catch (_configError) { /* keep the assignment usable during a transient config failure */ }
      }
      return selected;
    } catch (_e) { return null; }
  }

  var lastEmergencyKey = '';
  function applyEmergencyOverlay(alert, displayIndex) {
    var existing = document.getElementById('screentra-emergency-overlay');
    if (!alert) {
      if (existing) existing.remove();
      if (lastEmergencyKey && clientId) {
        var parts = lastEmergencyKey.split(':');
        playerFetch('/api/clients/' + encodeURIComponent(clientId) + '/emergency-ack', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ alert_id: parts[0], version: Number(parts[1] || 1), display_index: displayIndex || 0, state: 'cleared' })
        }).catch(function(){});
        lastEmergencyKey = '';
        try { localStorage.removeItem('screentra.emergency'); } catch (_e) {}
      }
      return;
    }
    try { localStorage.setItem('screentra.emergency', JSON.stringify(alert)); } catch (_e) {}
    var colors = alert.colors || {};
    if (!existing) {
      existing = document.createElement('div');
      existing.id = 'screentra-emergency-overlay';
      document.body.appendChild(existing);
    }
    existing.setAttribute('role', 'alertdialog');
    existing.setAttribute('aria-modal', 'true');
    existing.style.cssText = 'position:fixed;inset:0;z-index:2147483647;display:flex;align-items:center;justify-content:center;background:' + (colors.background || '#7f1d1d') + ';color:' + (colors.foreground || '#fff') + ';font-family:system-ui,sans-serif;text-align:center;padding:6vw;pointer-events:auto;';
    existing.innerHTML = '<div><div style="letter-spacing:.2em;font-size:1rem"></div><h1 style="font-size:clamp(2.4rem,8vw,6rem);margin:.4em 0;"></h1><p style="font-size:clamp(1.2rem,3vw,2rem);max-width:40rem;margin:0 auto;"></p></div>';
    existing.querySelector('div div').textContent = String(alert.severity || 'critical').toUpperCase();
    existing.querySelector('h1').textContent = alert.title || 'EMERGENCY';
    existing.querySelector('p').textContent = alert.message || '';
    var key = String(alert.id) + ':' + String(alert.version || 1);
    if (lastEmergencyKey !== key && clientId) {
      lastEmergencyKey = key;
      var ack = function(state) {
        playerFetch('/api/clients/' + encodeURIComponent(clientId) + '/emergency-ack', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ alert_id: alert.id, version: alert.version || 1, display_index: displayIndex || 0, state: state })
        }).catch(function(){});
      };
      ack('received');
      requestAnimationFrame(function() { ack('displayed'); });
    }
  }
  ['pointerdown','click','touchstart','keydown'].forEach(function(name) {
    window.addEventListener(name, function(ev) {
      if (!document.getElementById('screentra-emergency-overlay')) return;
      ev.stopPropagation();
      if (ev.cancelable) ev.preventDefault();
    }, true);
  });
  try {
    var cachedEmergency = JSON.parse(localStorage.getItem('screentra.emergency') || 'null');
    if (cachedEmergency && cachedEmergency.id) applyEmergencyOverlay(cachedEmergency, 0);
  } catch (_e) {}

  // ── Layout cache for offline button navigation ─────────────────────────
  // Holds the most-recently-rendered layouts keyed by id. Button widgets in
  // an interactive layout can switch to any of these without a server
  // round-trip. Updated by sxLoadLayout and prefetched for slideshow sets.
  var layoutCache = {};
  function cacheLayout(ly) {
    if (ly && ly.id) layoutCache[ly.id] = ly;
  }
  async function fetchAndCacheLayout(layoutId, forceFetch) {
    if (!forceFetch && layoutCache[layoutId]) return layoutCache[layoutId];
    try {
      var layoutUrl = '/api/layouts/' + encodeURIComponent(layoutId) + '/player';
      var lyResult = await playerFetchJsonConditional(layoutUrl, {cache:'no-store'});
      if (!(lyResult.response.ok || lyResult.notModified) || !lyResult.json) throw new Error('layout HTTP ' + lyResult.response.status);
      var ly = lyResult.json;
      cacheLayout(ly);
      return ly;
    } catch (e) {
      lg('fetchAndCacheLayout failed for ' + layoutId + ': ' + e.message);
      return null;
    }
  }
  async function prefetchLayouts(ids) {
    var unique = Array.from(new Set((ids || []).filter(Boolean)));
    await Promise.all(unique.map(function(id){ return fetchAndCacheLayout(id); }));
  }

  // ── Interactive runtime wiring ─────────────────────────────────────────
  // Called after every layout render. If the layout is interactive, bind
  // button click handlers (using the cached layouts) and form submission
  // for the interactive_submissions endpoint.
  function directorySpec(layout, w) {
    var field = interactiveFieldForWidget(layout && layout.data_capture, w);
    var props = w.props || {};
    var fromField = field && (field.type || field.field_type) === 'directory_person';
    if (!fromField && w.widget_type !== 'directory-person') return null;
    var cfg = fromField && field.config ? field.config : {};
    var propsKind = String(props.source_kind || '');
    var cfgKind = String(cfg.source_kind || '');
    var sourceKind = (propsKind === 'directory_table' || propsKind === 'signins') ? propsKind : ((cfgKind === 'directory_table' || cfgKind === 'signins') ? cfgKind : 'google');
    var min = Number(fromField && sourceKind === 'google' ? cfg.min_chars : props.min_chars);
    if (!(min === 2 || min === 3)) min = Number(cfg.min_chars);
    if (!(min === 2 || min === 3)) min = 2;
    var sources = String((fromField ? cfg.sources : props.sources) || 'directory');
    if (sources !== 'open' && sources !== 'both') sources = 'directory';
    return {
      includeEmail: !!(fromField ? cfg.include_email : props.include_email),
      sources: sources,
      sourceKind: sourceKind,
      closeOpen: (fromField ? cfg.close_open : props.close_open) !== false,
      fieldKey: fromField ? field.key : '',
      lookupTableId: String((fromField ? cfg.lookup_table_id : props.lookup_table_id) || props.open_table_id || ''),
      min: min
    };
  }
  function directoryFills(layout) {
    var email = false, department = false;
    (layout.widgets || []).forEach(function(w) {
      var props = w.props || {};
      var field = interactiveFieldForWidget(layout.data_capture, w);
      var from = (field && field.config && field.config.fill_from) || props.fill_from || 'none';
      if (from === 'email') email = true;
      if (from === 'department') department = true;
      if ((field && field.config && field.config.include_email) || props.include_email) email = true;
    });
    (layout.data_capture && layout.data_capture.fields || []).forEach(function(field) {
      var from = field && field.config && field.config.fill_from;
      if (from === 'email') email = true;
      if (from === 'department') department = true;
    });
    return { email: email, department: department };
  }
  function applyDirectoryFill(root, layout, item) {
    (layout.widgets || []).forEach(function(w) {
      var props = w.props || {};
      var field = interactiveFieldForWidget(layout.data_capture, w);
      var from = (field && field.config && field.config.fill_from) || props.fill_from || 'none';
      if (from !== 'email' && from !== 'department') return;
      if (!item[from]) return;
      var node = root.querySelector('[data-interactive-widget-id="' + CSS.escape(w.id) + '"]');
      if (!node) return;
      var el = node.querySelector('[data-interactive-value="value"], textarea, input');
      if (el) el.value = item[from];
    });
  }
  function bindDirectoryLookup(root, layout, clientId) {
    if (typeof root.__directoryLookupCleanup === 'function') root.__directoryLookupCleanup();
    document.querySelectorAll('[data-directory-panel]').forEach(function(n){ n.remove(); });
    var panel = document.createElement('div');
    panel.setAttribute('data-directory-panel', '1');
    panel.hidden = true;
    var modernSuggestions = typeof RipleyInteractive !== 'undefined' && RipleyInteractive.isModern(layout);
    if (modernSuggestions) {
      panel.className = 'ix-suggest';
      panel.setAttribute('role', 'listbox');
      panel.setAttribute('aria-live', 'polite');
    } else {
      panel.style.cssText = 'position:fixed;z-index:80;max-height:240px;overflow:auto;background:#0f172a;border:1px solid #64748b;border-radius:10px;box-shadow:0 12px 28px rgba(0,0,0,.35);';
    }
    document.body.appendChild(panel);
    var timer = null, aborter = null;
    function hide(){ panel.hidden = true; panel.innerHTML = ''; }
    function place(input) {
      var r = input.getBoundingClientRect();
      panel.style.left = Math.max(8, r.left) + 'px';
      panel.style.width = (modernSuggestions ? Math.max(r.width, 120) : Math.max(r.width, 280)) + 'px';
      var top = r.bottom + 4;
      var unit = 1;
      if (modernSuggestions && window.getComputedStyle) {
        var parsed = parseFloat(window.getComputedStyle(root).getPropertyValue('--u'));
        if (isFinite(parsed) && parsed > 0) unit = parsed;
      }
      panel.style.maxHeight = (modernSuggestions ? Math.round(48 * unit * 6) : 240) + 'px';
      if (root.__keyboardOpen) {
        var kb = root.querySelector('[data-ripley-widget-type="keyboard"]');
        if (kb) {
          var kbTop = kb.getBoundingClientRect().top;
          var height = panel.offsetHeight || 48;
          top = ripleySuggestionTop(r.bottom, height, kbTop, 8);
          panel.style.maxHeight = Math.max(48, kbTop - top - 8) + 'px';
        }
      }
      panel.style.top = top + 'px';
    }
    function onKeyboardPlace() {
      var input = document.activeElement;
      if (input && input.dataset && input.dataset.directoryLookup === '1' && !panel.hidden) place(input);
    }
    root.addEventListener('screentra-keyboard', onKeyboardPlace);
    root.__directoryLookupCleanup = function() {
      root.removeEventListener('screentra-keyboard', onKeyboardPlace);
      clearTimeout(timer);
      if (aborter) try { aborter.abort(); } catch (e) {}
      if (panel && panel.parentNode) panel.parentNode.removeChild(panel);
      root.__directoryLookupCleanup = null;
    };
    (layout.widgets || []).forEach(function(w) {
      var spec = directorySpec(layout, w);
      if (!spec) return;
      var node = root.querySelector('[data-interactive-widget-id="' + CSS.escape(w.id) + '"]');
      if (!node) return;
      var input = node.querySelector('[data-interactive-value="value"]');
      if (!input || input.dataset.scanMode === '1') return;
      input.dataset.directoryLookup = '1';
      input.dataset.directoryIncludeEmail = spec.includeEmail ? '1' : '0';
      input.setAttribute('autocomplete', 'off');
      input.addEventListener('input', function() {
        if (input.dataset.directoryPicked !== input.value) delete input.dataset.directoryEmail;
        else { hide(); return; }
        clearTimeout(timer);
        var q = String(input.value || '').trim();
        if (Array.from(q).length < spec.min) { hide(); return; }
        timer = setTimeout(function(){ lookup(input, spec, q); }, 250);
      });
      input.addEventListener('blur', function(){ setTimeout(hide, 200); });
      input.addEventListener('keydown', function(e){ if (e.key === 'Escape') hide(); });
    });
    async function lookup(input, spec, q) {
      if (aborter) { try { aborter.abort(); } catch (_) {} }
      aborter = typeof AbortController === 'function' ? new AbortController() : null;
      var id = clientId || (typeof PLAYER_CLIENT_ID !== 'undefined' ? PLAYER_CLIENT_ID : '');
      var limit = spec.sourceKind && spec.sourceKind !== 'google' ? 10 : 8;
      var url = '/api/directory/search?client_id=' + encodeURIComponent(id) + '&q=' + encodeURIComponent(q) + '&limit=' + limit;
      if (layout && layout.id) url += '&layout_id=' + encodeURIComponent(layout.id);
      if (spec.fieldKey) url += '&field=' + encodeURIComponent(spec.fieldKey);
      var res;
      try {
        res = await playerFetch(url, aborter ? { signal: aborter.signal } : {});
      } catch (_) { return; }
      if (!res.ok || document.activeElement !== input) { hide(); return; }
      var data = {};
      try { data = JSON.parse(await readPlayerTextBounded(res)); } catch (_) { hide(); return; }
      var matches = (data && data.matches) || [];
      place(input);
      panel.innerHTML = '';
      if (!matches.length) {
        var empty = document.createElement('div');
        empty.textContent = 'No matches';
        if (!modernSuggestions) empty.style.cssText = 'padding:.55rem .7rem;color:#94a3b8;font:600 16px system-ui,sans-serif;';
        else empty.className = 'ix-empty';
        panel.appendChild(empty);
        panel.hidden = false;
        place(input);
        return;
      }
      matches.forEach(function(item, index) {
        var btn = document.createElement('button');
        btn.type = 'button';
        if (!modernSuggestions) btn.style.cssText = 'display:block;width:100%;text-align:left;border:0;border-bottom:1px solid #1e293b;background:transparent;color:#f8fafc;padding:.55rem .7rem;font:600 18px system-ui,sans-serif;cursor:pointer;';
        else {
          btn.setAttribute('role', 'option');
          btn.id = 'ix-suggest-' + index;
          if (index === 0) panel.setAttribute('aria-activedescendant', btn.id);
        }
        var title = document.createElement('div');
        title.textContent = item.name || '';
        btn.appendChild(title);
        var sub = document.createElement(modernSuggestions ? 'small' : 'div');
        var bits = [];
        if (item.source === 'table' || item.source === 'signins') {
          if (item.source === 'signins') bits.push('Signed in today');
          var cols = item.columns || {};
          Object.keys(cols).forEach(function (key) {
            if (cols[key] != null && String(cols[key]) !== '') bits.push(String(cols[key]));
          });
        } else {
          bits.push(item.source === 'open' ? 'Signed in today' : 'Directory');
          if (item.email) bits.push(item.email);
          if (item.department) bits.push(item.department);
        }
        sub.textContent = bits.join(' · ');
        if (!modernSuggestions) sub.style.cssText = 'color:#94a3b8;font-size:.8em;font-weight:500;';
        btn.appendChild(sub);
        btn.addEventListener('mousedown', function(e) {
          e.preventDefault();
          input.value = item.name || '';
          input.dataset.directoryPicked = input.value;
          if (spec.includeEmail && item.email) input.dataset.directoryEmail = item.email;
          else delete input.dataset.directoryEmail;
          if (item.source === 'open' && spec.closeOpen && item.record_id) input.dataset.directoryCloseId = item.record_id;
          else delete input.dataset.directoryCloseId;
          if (item.record_id) {
            input.dataset.directoryRecord = item.record_id;
            interactiveRememberPrintRecord(root, item.record_id, spec.lookupTableId);
          }
          if (item.fills && typeof item.fills === 'object') {
            Object.keys(item.fills).forEach(function (widgetId) {
              var node = root.querySelector('[data-interactive-widget-id="' + CSS.escape(widgetId) + '"]');
              if (!node) return;
              var el = node.querySelector('[data-interactive-value="value"], textarea, input, select');
              if (!el || el === input || item.fills[widgetId] == null) return;
              el.value = String(item.fills[widgetId]);
            });
          }
          applyDirectoryFill(root, layout, item);
          input.dispatchEvent(new Event('input', { bubbles: true }));
          hide();
          input.focus();
        });
        panel.appendChild(btn);
      });
      panel.hidden = false;
      place(input);
    }
  }

  function bindCheckinLookup(root, layout, clientId) {
    if (typeof root.__checkinLookupCleanup === 'function') root.__checkinLookupCleanup();
    var boxes = Array.prototype.slice.call(root.querySelectorAll('[data-checkin-lookup]'));
    if (!boxes.length) return;
    function widgetById(id) {
      return ((layout && layout.widgets) || []).filter(function(w){ return String(w.id) === String(id); })[0] || null;
    }
    function paint(node, data) {
      var head = node.querySelector('[data-checkin-headline]');
      var detail = node.querySelector('[data-checkin-detail]');
      delete node.dataset.checkinRecord;
      var status = data && data.status;
      if (!status) {
        if (head) { head.textContent = 'Scan a device'; head.style.color = '#f8fafc'; }
        if (detail) detail.textContent = '';
        return;
      }
      if (status === 'checked_out') {
        if (head) { head.textContent = 'Checked out to ' + (data.name || 'someone'); head.style.color = '#f8fafc'; }
        var since = '';
        if (data.since) {
          var when = new Date(data.since);
          since = isNaN(when.getTime()) ? data.since : when.toLocaleString(undefined, { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' });
        }
        var bits = [];
        if (since) bits.push('since ' + since);
        if (data.device) bits.push(data.device);
        var cols = data.columns || {};
        Object.keys(cols).forEach(function(key){ if (cols[key] && bits.indexOf(String(cols[key])) < 0 && String(cols[key]) !== data.device) bits.push(String(cols[key])); });
        if (detail) { detail.textContent = bits.join(' · '); detail.style.color = '#cbd5e1'; }
        if (data.record_id) {
          node.dataset.checkinRecord = data.record_id;
          interactiveRememberPrintRecord(root, data.record_id, '');
        }
      } else if (status === 'not_checked_out') {
        if (head) { head.textContent = 'Not checked out'; head.style.color = '#fbbf24'; }
        if (detail) { detail.textContent = data.device || ''; detail.style.color = '#fde68a'; }
      } else {
        if (head) { head.textContent = 'Unknown device'; head.style.color = '#fca5a5'; }
        if (detail) detail.textContent = '';
      }
    }
    async function lookup(box, code) {
      var spec = widgetById(box.getAttribute('data-checkin-widget'));
      var props = (spec && spec.props) || {};
      if (props.scan_widget_id) {
        var scanNode = root.querySelector('[data-ripley-widget-id="' + CSS.escape(props.scan_widget_id) + '"] [data-scan-mode="1"]');
        if (scanNode && document.activeElement && document.activeElement !== scanNode && scanNode !== document.activeElement) {
          /* still look up; the scanner may have moved focus */
        }
      }
      var id = clientId || (typeof PLAYER_CLIENT_ID !== 'undefined' ? PLAYER_CLIENT_ID : '');
      var url = '/api/checkin/lookup?client_id=' + encodeURIComponent(id) + '&q=' + encodeURIComponent(code) + '&widget=' + encodeURIComponent(box.getAttribute('data-checkin-widget') || '');
      if (layout && layout.id) url += '&layout_id=' + encodeURIComponent(layout.id);
      var res;
      try { res = await playerFetch(url); } catch (e) { paint(box, { status: 'unknown' }); return; }
      if (!res.ok) { paint(box, { status: 'unknown' }); return; }
      var data = {};
      try { data = JSON.parse(await readPlayerTextBounded(res)); } catch (e) { paint(box, { status: 'unknown' }); return; }
      paint(box, data);
    }
    function onCheckinScan(e) {
      var code = e.detail && e.detail.value ? String(e.detail.value).trim() : '';
      var from = e.detail && e.detail.widgetId;
      boxes.forEach(function(box) {
        var spec = widgetById(box.getAttribute('data-checkin-widget'));
        var watch = spec && spec.props && spec.props.scan_widget_id;
        if (watch && from && String(watch) !== String(from)) return;
        if (!code) { paint(box, {}); return; }
        lookup(box, code);
      });
    }
    root.addEventListener('screentra-scan', onCheckinScan);
    root.__checkinLookupCleanup = function() {
      root.removeEventListener('screentra-scan', onCheckinScan);
      root.__checkinLookupCleanup = null;
    };
  }

  async function wireInteractiveRuntime(root, currentLayout, clientId) {
    if (!currentLayout || !(currentLayout.interactive || currentLayout.data_capture)) {
      resetInteractiveRuntime(root);
      return;
    }
    ripleyBindSecretToggles(root);
    ripleyRefreshDropdowns(root, currentLayout, clientId);
    if (typeof RipleyInteractive !== 'undefined' && RipleyInteractive.bindSecretToggles) RipleyInteractive.bindSecretToggles(root);
    if (root.__ixScaleObserver) { root.__ixScaleObserver.disconnect(); root.__ixScaleObserver = null; }
    if (typeof RipleyInteractive !== 'undefined') {
      // Classic markup does not read --u. Styled choice controls do, so the
      // kiosk publishes the same unit the editor preview uses.
      if (RipleyInteractive.isModern(currentLayout)) root.style.containerType = 'size';
      else {
        if (RipleyInteractive.clearTheme) RipleyInteractive.clearTheme(root);
        root.style.containerType = '';
      }
      var applyScale = function () {
        var display = { width: root.clientWidth || 0, height: root.clientHeight || 0 };
        RipleyInteractive.mount(root, currentLayout, display, display);
      };
      applyScale();
      if (typeof ResizeObserver === 'function') {
        var scaleObserver = new ResizeObserver(applyScale);
        scaleObserver.observe(root);
        root.__ixScaleObserver = scaleObserver;
      } else {
        window.addEventListener('resize', applyScale);
      }
      if (RipleyInteractive.bindChoiceImages) RipleyInteractive.bindChoiceImages(root);
    }
    var widgets = currentLayout.widgets || [];
    bindInteractiveKeyboardRuntime(root, currentLayout);
    bindDirectoryLookup(root, currentLayout, clientId);
    bindCheckinLookup(root, currentLayout, clientId);
    bindScannerInput(root, currentLayout);
    bindFieldLookup(root, currentLayout, clientId, 'player');
    var scanField = root.querySelector('[data-scanner-field]') || root.querySelector('[data-scan-mode="1"]');
    if (scanField) {
      if (root.__scannerFocusTimer) clearTimeout(root.__scannerFocusTimer);
      root.__scannerFocusTimer = setTimeout(function(){ try { scanField.focus(); } catch (e) {} }, 0);
    }
    bindInteractiveIdleReset(root, currentLayout);
    bindEsignAvailability(root, currentLayout);

    // Buttons: switch to a target layout, or submit the form.
    root.querySelectorAll('.interactive-live-button').forEach(function(btn){
      btn.onclick = async function() {
        if (btn.dataset.interactiveAction === 'play_sound') {
          playSoundWidget(btn.dataset.interactiveSoundId);
          return;
        }
        if (btn.dataset.interactiveAction === 'print_label') {
          if (btn.disabled) return;
          var printHost = btn.closest('[data-interactive-widget-id]');
          var printWidget = printHost && widgets.find(function(w){ return w.id === printHost.getAttribute('data-interactive-widget-id'); });
          btn.disabled = true;
          try { await runInteractivePrintLabel(clientId, currentLayout, printWidget, root, btn); }
          finally { setTimeout(function(){ btn.disabled = false; }, 1500); }
          return;
        }
        if (btn.dataset.interactiveAction === 'submit_page') {
          if (btn.disabled) return;
          var labelEl = btn.querySelector('.interactive-button-label');
          var imageButton = btn.classList.contains('interactive-button-image');
          var previousLabel = labelEl ? labelEl.textContent : btn.textContent;
          btn.disabled = true;
          btn.setAttribute('aria-busy', 'true');
          if (!imageButton) {
            if (labelEl) labelEl.textContent = 'Sending…';
            else btn.textContent = 'Sending…';
          }
          try { await runInteractiveSubmit(clientId, currentLayout, widgets, root); }
          finally {
            btn.disabled = false;
            btn.removeAttribute('aria-busy');
            if (!imageButton) {
              if (labelEl) labelEl.textContent = previousLabel;
              else btn.textContent = previousLabel;
            }
          }
          return;
        }
        var targetId = btn.dataset.interactiveTargetPage;
        if (!targetId) return;
        // Revalidate explicit page switches as well; use the cached copy only
        // when the fresh request is unavailable.
        var target = await fetchAndCacheLayout(targetId, true) || layoutCache[targetId];
        if (!target) {
          lg('Button target layout missing: ' + targetId);
          return;
        }
        // Find a free layer to render into. Both layers may be in use by the
        // slideshow; for interactive layouts we just render straight into the
        // single region (the slideshow is paused while interactive is up).
        var rg = root;
        var targetWidgets = widgetsFilter(target.widgets).sort(function(a,b){ return a.z - b.z; });
        // Defer the swap so any error above doesn't strand the user.
        setTimeout(function(){
          resetInteractiveRuntime(rg);
          rg.innerHTML = targetWidgets.map(function(widget){ return buildWidgetHTML(Object.assign({}, widget, {_layout_id: target.id, _interactiveLayout: target})); }).join('');
          ripleyRefreshDataTables(rg, 'player', clientId);
          bindFieldLookup(rg, target, clientId, 'player');
          ripleyFitTrafficTemplateText(rg);
          injectInstalledFontsIntoIframes(rg);
          initVideoWidgets(target.widgets || [], rg);
          initCameraWidgets(target.widgets || [], rg);
          initImageWidgets(target.widgets || [], rg);
          cacheLayout(target);
          wireInteractiveRuntime(rg, target, clientId);
          startCountdownRuntime(rg, target, clientId, layoutCache, fetchAndCacheLayout, cacheLayout, wireInteractiveRuntime);
          lg('Switched to layout ' + targetId + ' from button on ' + (target.name || targetId));
        }, 50);
      };
    });
  }
  function widgetsFilter(ws) { return Array.isArray(ws) ? ws.slice() : []; }


  // ── Layout Set / Slideshow Engine ──────────────────────────────────────────
  var _sx = { active: 0, itemIndex: 0, timer: null, items: [], dwell: 15000, shuffle: false, pos: 0, runToken: 0 };
  function sxLayers(connector) {
    var region = document.getElementById('r-' + connector);
    if (!region) return { 0: null, 1: null };
    var layers = region.querySelectorAll(':scope > .ly');
    while (layers.length < 2) {
      var layer = document.createElement('div');
      layer.className = 'ly';
      region.appendChild(layer);
      layers = region.querySelectorAll(':scope > .ly');
    }
    return { 0: layers[0], 1: layers[1] };
  }
  function sxOther(n) { return n === 0 ? 1 : 0; }

  async function sxLoadLayout(layer, layoutId, connector, forceFetch) {
    try {
      var ly = await fetchAndCacheLayout(layoutId, forceFetch);
      if (!ly) throw new Error('layout not in cache and fetch failed');
      resetInteractiveRuntime(layer);
      await ripleyHydrateTrafficTemplates(ly);
      ripleySetRenderOrientation(ly);
      var ws = (ly.widgets || []).slice().sort(function(a,b){ return a.z - b.z; });
      for (var j = 0; j < ws.length; j++) {
        var wp = ws[j].props || {};
        if (ws[j].widget_type === 'calendar' && Array.isArray(wp.template_elements) && wp.template_elements.length) {
          await ripleyLoadCalendarData(wp, ly.id, ws[j].id);
        }
        // Pre-fetch headlines for News widgets that don't use a template
        // (template-driven news widgets fetch inside the /news-template.html
        // iframe instead, so they don't need a pre-fetch here). The result
        // is stored in window.__ripleyNewsHeadlines[<widget.id>] and the
        // basic marquee picks it up at render time.
        if (ripleyWidgetNeedsNewsHeadlines(ws[j]) && !wp.preset && (wp.feedUrl || wp.feed_url)) {
          try {
            var resp = await playerFetch('/api/news/headlines?url=' + encodeURIComponent(wp.feedUrl || wp.feed_url));
            if (resp.ok) {
              var data = await readPlayerJsonBounded(resp);
              (window.__ripleyNewsHeadlines = window.__ripleyNewsHeadlines || {})[ws[j].id] = data.headlines || [];
            }
          } catch (e) { /* ignore: render will show "Loading news..." */ }
        }
      }
      var html = '';
      for (var j = 0; j < ws.length; j++) { html += buildWidgetHTML(Object.assign({}, ws[j], {_layout_id: ly.id, _interactiveLayout: ly})); }
      layer.innerHTML = html;
      if (window.ShowOnTrigger) window.ShowOnTrigger.applyToRoot(layer, ly, window.__screentraTriggerSnapshot || null, ly.timezone || '');
      ripleyRefreshDataTables(layer, 'player', clientId);
      bindFieldLookup(layer, ly, clientId, 'player');
      ripleyPaintLayoutBackground(layer.parentElement || layer, ly);
      ripleyFitTrafficTemplateText(layer);
      injectInstalledFontsIntoIframes(layer);
      initMusicWidgets(ws);
      initVideoWidgets(ws, layer);
      initCameraWidgets(ws, layer);
      initImageWidgets(ws, layer);
      // Wire interactive runtime if this layer is the active one and the
      // layout is interactive (the slideshow engine for non-interactive
      // layouts doesn't need to wire anything).
      if (layer.classList.contains('active') && ly.interactive) {
        await wireInteractiveRuntime(layer, ly, clientId);
      }
    } catch(e) {
      layer.textContent = '';
      var error = document.createElement('div');
      error.style.cssText = 'position:absolute;inset:0;display:grid;place-items:center;color:#f87171;font-family:system-ui,sans-serif;text-align:center;';
      error.textContent = 'Slideshow error: ' + (e && e.message ? e.message : 'unknown error');
      layer.appendChild(error);
    }
  }

  function sxCurrentDwell() {
    var item = _sx.items[_sx.itemIndex];
    return Math.max(1000, (Number(item && item.interval_secs) || _sx.dwell / 1000) * 1000);
  }

  async function sxAdvance(connector) {
    if (_sx.items.length < 2) return;
    var token = _sx.runToken;
    var nextIndex = (_sx.itemIndex + 1) % _sx.items.length;
    var layers = sxLayers(connector);
    var next = sxOther(_sx.active);
    await sxLoadLayout(layers[next], _sx.items[nextIndex].layout_id, connector);
    if (token !== _sx.runToken) return;
    layers[next].classList.add('active');
    var nextLayout = layoutCache[_sx.items[nextIndex].layout_id];
    if (nextLayout && nextLayout.interactive) await wireInteractiveRuntime(layers[next], nextLayout, clientId);
    await startCountdownRuntime(layers[next], nextLayout, clientId, layoutCache, fetchAndCacheLayout, cacheLayout, wireInteractiveRuntime);
    setTimeout(function() {
      if (token !== _sx.runToken) return;
      layers[_sx.active].classList.remove('active');
      layers[_sx.active].innerHTML = '';
      _sx.active = next;
      _sx.itemIndex = nextIndex;
      sxSchedule(connector);
    }, 900);
  }

  function sxSchedule(connector) {
    if (_sx.timer != null) clearTimeout(_sx.timer);
    _sx.timer = setTimeout(function() {
      sxAdvance(connector).catch(function(error) { lg('Slideshow advance error: ' + error.message); sxSchedule(connector); });
    }, sxCurrentDwell());
  }

  function sxStart(connector) {
    sxSchedule(connector);
  }

  function sxStop() {
    if (_sx.timer != null) { clearTimeout(_sx.timer); _sx.timer = null; }
    _sx.runToken += 1;
  }

  // Refresh data-bearing template widgets in place. The outer layout and all
  // unrelated widgets remain visible while network-backed weather/calendar
  // data is fetched; only the completed widget contents are replaced.
  async function refreshCurrentDataWidgets(connector, layout) {
    if (!layout || !Array.isArray(layout.widgets)) return;
    var layers = sxLayers(connector);
    var layer = layers[_sx.active];
    if (!layer || !layer.classList.contains('active')) return;
    function findWidgetNode(widget) {
      return Array.prototype.slice.call(layer.querySelectorAll('[data-ripley-widget-id]')).find(function(el) {
        return el.getAttribute('data-ripley-widget-id') === String(widget.id);
      });
    }
    // Keep inline date widgets current without rebuilding their parent layout.
    layout.widgets.filter(function(w) { return w.widget_type === 'datetime'; }).forEach(function(w) {
      var node = findWidgetNode(w);
      var dateNode = node && node.querySelector('[data-ripley-datetime]');
      if (dateNode) dateNode.textContent = formatDateLikeMoment(new Date(), (w.props || {}).format || 'dddd, MMMM D');
    });
    var widgets = layout.widgets.filter(function(w) {
      // Weather (Phase 3) and traffic (Phase 4) refresh inside their add-on frames.
      return w.widget_type === 'calendar' &&
        w.props && Array.isArray(w.props.template_elements) && w.props.template_elements.length;
    });
    await Promise.all(widgets.map(async function(w) {
      var props = w.props || {};
      try {
        await ripleyLoadCalendarData(props);
        // A layout change may have completed while the request was in flight.
        if (!layer.classList.contains('active')) return;
        var node = findWidgetNode(w);
        if (node) {
          node.innerHTML = ripleyTemplateElementsHTML(Object.assign({_widget_type: w.widget_type}, props));
          ripleyFitTrafficTemplateText(node);
        }
      } catch (e) {
        lg('Data widget refresh failed: ' + (e && e.message ? e.message : e));
      }
    }));
  }

  function sxShuffleItems() {
    for (var i = _sx.items.length - 1; i > 0; i--) {
      var j = Math.floor(Math.random() * (i + 1));
      var tmp = _sx.items[i]; _sx.items[i] = _sx.items[j]; _sx.items[j] = tmp;
    }
  }

  async function sxRenderSingle(layoutId, connector, forceFetch) {
    sxStop();
    var layers = sxLayers(connector);
    layers[0].innerHTML = '';
    layers[1].innerHTML = '';
    layers[0].classList.remove('active');
    layers[1].classList.remove('active');
    _sx.items = [];
    await sxLoadLayout(layers[0], layoutId, connector, forceFetch);
    layers[0].classList.add('active');
    _sx.active = 0;
    // Also wire interactive runtime on the single layout (sxLoadLayout only
    // wires if the layer is already active, which it is by the time the
    // above finishes — but if the active class hasn't been added yet when
    // sxLoadLayout runs, we wire here).
    var ly = layoutCache[layoutId];
    if (ly && ly.interactive) {
      await wireInteractiveRuntime(layers[0], ly, clientId);
    }
    await startCountdownRuntime(layers[0], ly, clientId, layoutCache, fetchAndCacheLayout, cacheLayout, wireInteractiveRuntime);
  }

  async function sxRun(clientDisplay, connector) {
    var set = clientDisplay.layout_set;
    if (!set || !set.items || set.items.length === 0) return false;
    sxStop();
    var layers = sxLayers(connector);
    _sx.dwell = (Number(set.dwell_secs) || 15) * 1000;
    _sx.shuffle = !!set.shuffle;
    _sx.items = set.items.slice().sort(function(a,b){ return a.position - b.position; });
    if (_sx.shuffle) sxShuffleItems();
    _sx.active = 0;
    _sx.itemIndex = 0;
    layers[0].innerHTML = '';
    layers[1].innerHTML = '';
    layers[0].classList.remove('active');
    layers[1].classList.remove('active');
    // Prefetch the whole set (the user can stay on the display if the server
    // goes away for a few seconds).
    await prefetchLayouts(_sx.items.map(function(it){ return it.layout_id; }));
    await sxLoadLayout(layers[0], _sx.items[0].layout_id, connector);
    layers[0].classList.add('active');
    var firstLayout = layoutCache[_sx.items[0].layout_id];
    if (firstLayout && firstLayout.interactive) {
      await wireInteractiveRuntime(layers[0], firstLayout, clientId);
    }
    await startCountdownRuntime(layers[0], firstLayout, clientId, layoutCache, fetchAndCacheLayout, cacheLayout, wireInteractiveRuntime);
    if (_sx.items.length > 1) sxLoadLayout(layers[1], _sx.items[1].layout_id, connector).catch(function(){});
    sxStart(connector);
    return true;
  }

  async function renderLoop() {
    try {
      var rg = document.getElementById('r-' + myConnector);
      if (!rg) return;
      var clientDisplay = await fetchClientDisplayAssignment();
      if (clientDisplay && clientDisplay.next_change_at) {
        lastKnownGoodDisplay = Object.assign({}, lastKnownGoodDisplay || {}, { next_change_at: clientDisplay.next_change_at });
      }
      // (Legacy kiosk_page branch removed in Phase 5. Old clients that had
      // a `kiosk_page_id` assignment were migrated to `interactive_layout_id`
      // and will now fall through to the normal layout rendering path. If
      // their layout_id doesn't resolve, they hit the "no layout assigned"
      // fallback below.)
      var layoutId = clientDisplay && clientDisplay.assigned_layout_id;
      if (!layoutId) {
        var state = await playerFetch('/api/display-state').then(function(r){return readPlayerJsonBounded(r);});
        var a = state.assignments.find(function(x){return x.display === myConnector;});
        layoutId = a && a.layout_id;
      }
      if (!layoutId) {
        if (lastKnownGoodDisplay && lastKnownGoodDisplay.assigned_layout_id) {
          clientDisplay = lastKnownGoodDisplay;
          layoutId = clientDisplay.assigned_layout_id;
          lg('No current layout assignment; retaining last rendered layout ' + layoutId);
        } else {
          // Leave the current DOM untouched. On a fresh/unconfigured client
          // this is an empty background; after playback it preserves the last
          // rendered frame instead of showing a disruptive status page.
          sxStop();
          lg('No current layout assignment; retaining current rendered content');
          return;
        }
      }

      // If the server sent a layout_set, run the slideshow engine
      if (clientDisplay && clientDisplay.layout_set && clientDisplay.layout_set.items && clientDisplay.layout_set.items.length) {
        await sxRun(clientDisplay, myConnector);
        lastKnownGoodDisplay = clientDisplay;
        currentContentKey = 'slideshow:' + clientDisplay.layout_set.id;
        return;
      }

      var layoutKey = 'layout:' + layoutId + ':revision:' + String(clientDisplay && clientDisplay.active_layout_revision != null ? clientDisplay.active_layout_revision : 'unknown');
      if (currentContentKey === layoutKey) return;

      lg('Loading layout ' + layoutId + ' for ' + myConnector);
      currentContentKey = layoutKey;
      await sxRenderSingle(layoutId, myConnector, true);
      lastKnownGoodDisplay = clientDisplay;
    } catch(e) {
      lg('Render error: ' + e.message);
      console.error(e);
    }
  }

  // ── Music widget support ──
  // Track each music widget by id so we can update the audio element when the
  // playlist/priority changes (e.g. user reorders tracks in the editor).
  // Map: widgetId → { audio: HTMLAudioElement, ownerId: string, state: 'paused'|'playing'|'ended',
  //                    currentIndex: number, registered: boolean, configHash: string }
  var musicWidgets = {};
  // Pool of audio elements for preloading. Each music widget has its own <audio>.
  // We don't share a single <audio> across widgets because that would conflict with
  // SoundManager's per-source volume control.

  // Simple non-cryptographic string hash for change detection
  function musicConfigHash(w) {
      var p = w.props || {};
      var pl = Array.isArray(p.playlist) ? p.playlist.map(function(t){ return t.name + ':' + t.url; }).join('|') : '';
      return [p.priority||10, p.volume!==undefined?p.volume:0.7, p.shuffle?'1':'0', p.replay===false?'0':'1', p.trigger_mode||'auto', pl].join(';');
  }

  function shuffleArray(arr) {
      var a = arr.slice();
      for (var i = a.length - 1; i > 0; i--) {
          var j = Math.floor(Math.random() * (i + 1));
          var tmp = a[i]; a[i] = a[j]; a[j] = tmp;
      }
      return a;
  }

  function initMusicWidgets(widgets) {
      widgets.forEach(function (w) {
          if (w.widget_type !== 'music' && w.widget_type !== 'sound') return;
          var p = w.props || {};
          var playlist = Array.isArray(p.playlist) ? p.playlist : [];
          if (playlist.length === 0) return; // no tracks — nothing to play

          var hash = musicConfigHash(w);
          var existing = musicWidgets[w.id];
          if (existing && existing.configHash === hash) return; // no change

          // Tear down the old audio element if config changed
          if (existing) {
              if (window.SoundManager && existing.ownerId) {
                  window.SoundManager.release(existing.ownerId);
                  window.SoundManager.unregister(existing.ownerId);
              }
              if (existing.audio) {
                  existing.audio.pause();
                  existing.audio.src = '';
              }
          }

          // Apply shuffle if enabled
          var orderedPlaylist = p.shuffle ? shuffleArray(playlist) : playlist.slice();

          // Create the audio element
          var audio = new Audio();
          audio.preload = 'auto';
          audio.loop = false;
          audio.volume = (p.volume !== undefined ? p.volume : 0.7);
          audio.crossOrigin = 'anonymous';

          var ownerId = (w.widget_type === 'sound' ? 'sound-' : 'music-') + w.id;
          var state = {
              audio: audio,
              ownerId: ownerId,
              playlist: orderedPlaylist,
              originalPlaylist: playlist.slice(),
              props: p,
              currentIndex: 0,
              registered: false,
              configHash: hash,
              volume: audio.volume,
              priority: p.priority !== undefined ? p.priority : 10,
          };

          // When a track ends, advance to the next
          audio.addEventListener('ended', function () {
              state.currentIndex++;
              if (state.currentIndex >= state.playlist.length) {
                  if (p.replay === false) {
                      state.audio.pause();
                      if (state.registered && window.SoundManager) window.SoundManager.release(state.ownerId);
                      state.finished = true;
                      return;
                  }
                  // End of playlist — loop back to start (unless shuffle, then reshuffle)
                  if (p.shuffle) {
                      state.playlist = shuffleArray(playlist);
                  }
                  state.currentIndex = 0;
              }
              playCurrentTrack(state);
          });

          // Error handler: skip to next track on error
          audio.addEventListener('error', function (e) {
              lg('Music track error: ' + state.playlist[state.currentIndex].url + ' — skipping');
              state.currentIndex++;
              if (state.currentIndex < state.playlist.length) {
                  playCurrentTrack(state);
              }
          });

          // Register with SoundManager. We register once, then acquire() to start playing.
          if (window.SoundManager) {
              window.SoundManager.register({
                  id: ownerId,
                  priority: state.priority,
                  type: 'html5-audio',
                  ref: audio,
              });
              state.registered = true;
          }

          musicWidgets[w.id] = state;
          if (p.trigger_mode !== 'button') playCurrentTrack(state);
      });
  }

  function playCurrentTrack(state) {
      if (state.playlist.length === 0) return;
      var track = state.playlist[state.currentIndex];
      state.audio.src = track.url;
      // Acquire audio output from SoundManager (no-op if already acquired)
      if (state.registered && window.SoundManager) {
          window.SoundManager.acquire(state.ownerId);
      }
      // Play (may be blocked by autoplay policy if no user interaction has occurred)
      state.audio.play().catch(function (e) {
          lg('Music autoplay blocked: ' + e.message + ' — will retry on next user interaction');
      });
  }

  function playSoundWidget(widgetId) {
      var state = musicWidgets[widgetId];
      if (!state) { lg('Sound widget not ready: ' + widgetId); return; }
      state.currentIndex = 0;
      state.finished = false;
      if (state.props && state.props.shuffle) state.playlist = shuffleArray(state.originalPlaylist);
      playCurrentTrack(state);
  }

  var RENDER_LOOP_MS = 10000;
  var RENDER_LOOP_FLOOR_MS = 1000;
  var renderLoopTimer = null;
  function scheduleRenderLoop(nextChangeAt) {
    var delay = RENDER_LOOP_MS;
    if (nextChangeAt) {
      var target = Date.parse(nextChangeAt);
      if (Number.isFinite(target)) {
        var until = target - Date.now() + 250;
        delay = Math.max(RENDER_LOOP_FLOOR_MS, Math.min(RENDER_LOOP_MS, until > 0 ? until : RENDER_LOOP_FLOOR_MS));
      }
    }
    if (renderLoopTimer) clearTimeout(renderLoopTimer);
    renderLoopTimer = setTimeout(function() {
      renderLoop().finally(function() {
        scheduleRenderLoop(lastKnownGoodDisplay && lastKnownGoodDisplay.next_change_at);
      });
    }, delay);
  }
  await renderLoop();
  scheduleRenderLoop(lastKnownGoodDisplay && lastKnownGoodDisplay.next_change_at);
  // Renew the short-lived player capability before it expires, while the screen is idle (see PLAYER CAPABILITY RENEWAL).
  if (PLAYER_CAPABILITY_RENEW_AT) {
    setInterval(function() {
      var now = Date.now();
      if (playerCapabilityRenewalDue(now)) {
        lg('Player capability expires soon; renewing it through the local renderer');
        playerReturnToRendererForCapability(now);
      }
    }, 15000);
  }
  // Offline-first (0.1.13): if the server stops answering for about a minute, hand the display back to the
  // local cached renderer, which keeps showing the last layout, media, fonts and data from the client's own cache
  // (and returns here by itself once the server is reachable again).  The current frame stays up meanwhile.
  if (PLAYER_RENDERER_URL) {
    var serverMisses = 0;
    setInterval(function() {
      var ctl = typeof AbortController === 'function' ? new AbortController() : null;
      var timer = ctl ? setTimeout(function() { ctl.abort(); }, 8000) : null;
      window.fetch('/api/system/liveness?ts=' + Date.now(), { cache: 'no-store', signal: ctl ? ctl.signal : undefined })
        .then(function(r) { serverMisses = r.status >= 500 ? serverMisses + 1 : 0; })
        .catch(function() { serverMisses++; })
        .then(function() {
          if (timer) clearTimeout(timer);
          if (serverMisses >= 3) {
            lg('Server unreachable for ~1 minute; switching to the local cached renderer');
            window.location.replace(PLAYER_RENDERER_URL);
          }
        });
    }, 20000);
  }
  setInterval(function() { ripleyRefreshDataTables(document, 'player', clientId); }, 30000);
  async function refreshShowOnTrigger() {
    var prefix = 'layout:';
    var layoutId = currentContentKey && currentContentKey.indexOf(prefix) === 0 ? currentContentKey.slice(prefix.length).split(':revision:')[0] : '';
    var layout = layoutId ? layoutCache[layoutId] : null;
    if (!layout || !window.ShowOnTrigger || !window.ShowOnTrigger.layoutHasTrigger(layout)) return;
    if (window.ShowOnTrigger.layoutHasDataTrigger(layout) && clientId && playerDisplayIndex != null) {
      try {
        var query = new URLSearchParams({ layout_id: layout.id, client_id: clientId, display_index: String(playerDisplayIndex) });
        var resp = await playerFetch('/api/data/display/triggers?' + query.toString());
        if (resp.ok) window.__screentraTriggerSnapshot = await readPlayerJsonBounded(resp);
      } catch (e) { /* keep last snapshot when the player is offline */ }
    }
    var layers = document.querySelectorAll('#player .ly, #stage');
    for (var i = 0; i < layers.length; i++) {
      window.ShowOnTrigger.applyToRoot(layers[i], layout, window.__screentraTriggerSnapshot || null, (window.__screentraTriggerSnapshot && window.__screentraTriggerSnapshot.timezone) || layout.timezone || '');
    }
  }
  refreshShowOnTrigger();
  setInterval(function() { refreshShowOnTrigger(); }, 5000);
  // Refresh only weather/calendar template contents. Do not clear the active
  // layer or rebuild the whole layout: a slow external feed must never turn
  // the physical display black.
  setInterval(function() {
    var prefix = 'layout:';
    var layoutId = currentContentKey && currentContentKey.indexOf(prefix) === 0 ? currentContentKey.slice(prefix.length).split(':revision:')[0] : '';
    var layout = layoutId ? layoutCache[layoutId] : null;
    if (layout) refreshCurrentDataWidgets(myConnector, layout).catch(function(e) {
      lg('Periodic data refresh failed: ' + (e && e.message ? e.message : e));
    });
  }, 15 * 60 * 1000);
}

const ripleyPreviewMode = window.location.pathname.endsWith('/preview.html') || new URLSearchParams(window.location.search).get('preview') === '1';
// SCREENTRA_PLAYER_EMBED: the client's cached offline renderer loads this file (cached from the server) inside its
// own page to render and run interactive forms exactly like the live player, without starting the live runtime.
const ripleyEmbedMode = typeof window !== 'undefined' && window.SCREENTRA_PLAYER_EMBED === true;
if (ripleyPreviewMode || ripleyEmbedMode) {
  window.RipleyPreviewRenderer = {
    buildWidgetHTML: buildWidgetHTML,
    refreshDataTables: ripleyRefreshDataTables,
    refreshDropdowns: function (root, layout) {
      return ripleyRefreshDropdowns(root, layout, '', 'preview');
    },
    bindInteractiveKeyboardRuntime: bindInteractiveKeyboardRuntime,
    bindScannerInput: bindScannerInput,
    bindFieldLookup: function (root, layout) { return bindFieldLookup(root, layout, '', 'preview'); },
    resetInteractiveRuntime: resetInteractiveRuntime,
  };
  if (ripleyEmbedMode) {
    Object.assign(window.RipleyPreviewRenderer, {
      embedVersion: 1,
      embedRss: 1,
      runInteractiveSubmit: runInteractiveSubmit,
      bindInteractiveIdleReset: bindInteractiveIdleReset,
      interactiveResetForm: interactiveResetForm,
      interactiveThankYou: interactiveThankYou,
      setRenderOrientation: ripleySetRenderOrientation,
    });
  }
} else {
  init();
}

