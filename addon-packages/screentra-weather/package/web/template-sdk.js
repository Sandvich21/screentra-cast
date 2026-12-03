/*
 * Template-engine SDK of the screentra.weather add-on (Phase 3).
 *
 * A verbatim copy of the template renderer the browser player used for weather presets before weather moved
 * out of the core (static/js/player.js @ addon-revamp/phase2c, the `ripleyTpl*` / `ripleyTemplate*` functions
 * plus the weather variable helpers), so a preset renders the same inside this sandboxed frame.  The engine is
 * pure string building; positions are percentages and font sizes are container-query units, so the result does
 * not depend on the host page.  Calendar/traffic branches are inert here (no data of theirs is ever present).
 */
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
  var seen = {};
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
function ripleyWmoEmoji(code) {
  var map = {'0':'☀️','1':'🌤️','2':'⛅','3':'☁️','45':'🌫️','48':'🌫️','51':'🌦️','53':'🌦️','55':'🌦️','61':'🌧️','63':'🌧️','65':'🌧️','71':'❄️','73':'❄️','75':'❄️','80':'🌦️','81':'🌧️','82':'🌧️','95':'⛈️','96':'⛈️','99':'⛈️'};
  return map[String(code)] || '🌤️';
}
function ripleyWmoDescription(code) {
  return ripleyWeatherIconDescription(code);
}
function ripleySampleWeatherData() {
  return {
    current_weather: { temperature: 22, weathercode: 2, windspeed: 8, winddirection: 180, is_daytime: true },
    daily: {
      weathercode: [2, 3, 61, 80, 95, 71, 1],
      weather_code_day: [2, 3, 61, 80, 95, 71, 1],
      weather_code_night: [3, 3, 63, 3, 95, 73, 3],
      weather_code_morning: [45, null, null, null, null, null, null],
      weather_morning_until: ['2026-09-29T08:00:00-04:00', null, null, null, null, null, null],
      temperature_2m_max: [24, 22, 18, 19, 16, 5, 8],
      temperature_2m_min: [15, 14, 12, 11, 10, -2, 0],
      precipitation_probability_max: [20, 35, 70, 55, 85, 60, 10]
    }
  };
}
function ripleyConvertTemp(c, unit) {
  if (c == null || Number.isNaN(Number(c))) return '';
  var n = Number(c);
  return Math.round(String(unit || 'F').toUpperCase() === 'F' ? (n * 9 / 5 + 32) : n);
}
function ripleyWeatherForOffset(widgetProps, offset) {
  var data = widgetProps._weather_data || widgetProps.weather_data || ripleySampleWeatherData();
  var daily = data.daily || {};
  var idx = Math.max(0, Math.min(6, Number(offset) || 0));
  var dayCodes = daily.weather_code_day || daily.weathercode_day || daily.weather_code || daily.weathercode;
  var nightCodes = daily.weather_code_night || daily.weathercode_night || dayCodes;
  var dayCode = dayCodes && dayCodes[idx] != null ? dayCodes[idx] : 2;
  var nightCode = nightCodes && nightCodes[idx] != null ? nightCodes[idx] : dayCode;
  var morningCodes = daily.weather_code_morning || daily.weathercode_morning || [];
  var morningUntilSeries = daily.weather_morning_until || daily.morning_weather_until || [];
  var morningCode = morningCodes[idx] != null ? morningCodes[idx] : null;
  var morningUntil = morningUntilSeries[idx] || '';
  var isNight = idx === 0 && data.current_weather && data.current_weather.is_daytime === false;
  var code = idx === 0 && data.current_weather && data.current_weather.weathercode != null
    ? data.current_weather.weathercode
    : (isNight ? nightCode : dayCode);
  var high = daily.temperature_2m_max && daily.temperature_2m_max[idx] != null ? daily.temperature_2m_max[idx] : (data.current_weather && data.current_weather.temperature);
  var low = daily.temperature_2m_min && daily.temperature_2m_min[idx] != null ? daily.temperature_2m_min[idx] : high;
  var precip = daily.precipitation_probability_max && daily.precipitation_probability_max[idx] != null ? daily.precipitation_probability_max[idx] : null;
  var alertSeries = daily.weather_alerts || daily.weather_alert || [];
  var alertValue = alertSeries[idx];
  var alerts = Array.isArray(alertValue) ? alertValue.filter(Boolean).map(String) : (alertValue ? [String(alertValue)] : []);
  var current = data.current_weather && data.current_weather.temperature != null ? data.current_weather.temperature : high;
  var windSeries = daily.wind_speed || daily.windspeed || [];
  var wind = windSeries[idx] != null ? windSeries[idx] : (data.current_weather && data.current_weather.windspeed != null ? data.current_weather.windspeed : null);
  var windMetric = String(widgetProps.unit || (widgetProps.units === 'metric' ? 'C' : 'F')).toUpperCase() !== 'F';
  function displayTemp(value) { if (value == null || Number.isNaN(Number(value))) return ''; var n = Number(value); var sourceF = data.source === 'noaa_nws'; var wantF = !windMetric; if (sourceF) return Math.round(wantF ? n : (n - 32) * 5 / 9); return ripleyConvertTemp(n, widgetProps.unit || 'F'); }
  var morningUntilText = '';
  if (morningUntil) {
    var untilDate = new Date(morningUntil);
    if (!Number.isNaN(untilDate.getTime())) {
      try { morningUntilText = new Intl.DateTimeFormat(undefined, {hour: 'numeric', minute: '2-digit', timeZone: data.timezone || undefined}).format(untilDate); }
      catch (_) { morningUntilText = untilDate.toLocaleTimeString(undefined, {hour: 'numeric', minute: '2-digit'}); }
    }
  }
  var morningDesc = morningCode == null ? '' : ripleyWmoDescription(morningCode);
  var morningSummary = morningDesc ? (morningUntilText ? morningDesc + ' until ' + morningUntilText : morningDesc) : '';
  var weatherAvailable = data.source !== 'unavailable';
  return { code: String(code), day_code: String(dayCode), night_code: String(nightCode), morning_code: morningCode == null ? '' : String(morningCode), morning_until: morningUntil, morning_until_text: morningUntilText ? 'until ' + morningUntilText : '', morning_desc: morningDesc, morning_summary: morningSummary, has_morning_transition: morningCode != null && String(morningCode) !== String(dayCode), is_night: !!isNight, weather_available: weatherAvailable, high: displayTemp(high), low: displayTemp(low), current: displayTemp(current), precip: precip == null ? '' : Math.round(Number(precip) || 0), alerts: alerts, alerts_text: alerts.join(' / '), desc: weatherAvailable ? ripleyWmoDescription(code) : '', wind: wind == null ? '' : Math.round((Number(wind) || 0) * (windMetric ? 1.60934 : 1)), windUnit: windMetric ? 'km/h' : 'mph' };
}
function ripleyWmoSvg(code, isNight) {
  return ripleyWeatherIconSvg(code, isNight);
}
function ripleyWmoSplitHtml(morningCode, dayCode, untilText, icons) {
  var morningKey = String(morningCode), dayKey = String(dayCode);
  var leftUrl = icons[morningKey] || '';
  var rightUrl = icons[dayKey] || '';
  var left = leftUrl ? '<img src="' + ripleyTplEsc(leftUrl) + '" alt="' + ripleyTplEsc(ripleyWmoDescription(morningCode)) + '" style="width:100%;height:100%;object-fit:contain;">' : ripleyWmoSvg(morningCode, false);
  var right = rightUrl ? '<img src="' + ripleyTplEsc(rightUrl) + '" alt="' + ripleyTplEsc(ripleyWmoDescription(dayCode)) + '" style="width:100%;height:100%;object-fit:contain;">' : ripleyWmoSvg(dayCode, false);
  var label = untilText ? ' title="' + ripleyTplEsc(ripleyWmoDescription(morningCode) + ' ' + untilText + '; then ' + ripleyWmoDescription(dayCode)) + '"' : '';
  return '<div class="ripley-weather-morning-split"' + label + ' style="display:flex;align-items:center;justify-content:center;width:100%;height:100%;gap:1%;">' +
    '<div style="width:48%;height:100%;overflow:hidden;">' + left + '</div>' +
    '<div aria-hidden="true" style="width:4%;font-size:18%;line-height:1;text-align:center;color:#64748b;">→</div>' +
    '<div style="width:48%;height:100%;overflow:hidden;">' + right + '</div></div>';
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
  var wx = ripleyWeatherForOffset(widgetProps || {}, weatherOffset);
  var severeWeatherIcon = key === 'weather_icon' && p.weather_icon_alerts && weatherOffset === 0 && wx.alerts.length
    ? ripleyWeatherAlertConditionIconSvg(wx.alerts)
    : '';
  if (severeWeatherIcon) return {html: severeWeatherIcon, empty: false};
  if (key === 'weather-alert-code' && (el.type === 'variable_icon' || p.display_mode === 'weather_icon')) {
    return {html: ripleyWeatherAlertColorCodeIconSvg(wx.alerts), empty: wx.alerts.length === 0};
  }
  if ((key === 'weather_alerts' || key === 'weather-alerts') && (el.type === 'variable_icon' || p.display_mode === 'weather_icon')) {
    var alertConditionIcon = ripleyWeatherAlertConditionIconSvg(wx.alerts);
    return {html: alertConditionIcon, empty: alertConditionIcon === ''};
  }
  if (source === 'weather' && (key === 'weather_icon' || el.type === 'variable_icon' || p.display_mode === 'weather_icon')) {
    if (!wx.weather_available) return {html: '', empty: true};
    var icons = (widgetProps && widgetProps.custom_icons) || {};
    var autoNight = p.weather_auto_night !== false;
    var night = autoNight && !!wx.is_night;
    if (p.weather_icon_mode === 'morning_split' && !night && wx.has_morning_transition) {
      return {html: ripleyWmoSplitHtml(wx.morning_code, wx.day_code, wx.morning_until_text, icons)};
    }
    var iconCode = weatherOffset === 0 ? wx.code : (night ? wx.night_code : wx.day_code);
    var iconKey = String(iconCode) + (night ? '_night' : '');
    var iconUrl = icons[iconKey] || icons[String(iconCode)] || '';
    return {html: iconUrl ? '<img src="' + ripleyTplEsc(iconUrl) + '" style="max-width:100%;max-height:100%;object-fit:contain;">' : ripleyWmoSvg(iconCode, night)};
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
  if (source === 'weather') {
    var unit = String((widgetProps && (widgetProps.unit || (widgetProps.units === 'metric' ? 'C' : 'F'))) || 'F').toUpperCase() === 'F' ? '°F' : '°C';
    if (key === 'current_temp') return {text: wx.current === '' ? '' : wx.current + unit, empty: wx.current === ''};
    if (key === 'high_temp') return {text: wx.high === '' ? '' : 'High ' + wx.high + unit, empty: wx.high === ''};
    if (key === 'low_temp') return {text: wx.low === '' ? '' : 'Low ' + wx.low + unit, empty: wx.low === ''};
    if (key === 'weather_description') return {text: wx.desc, empty: wx.desc === ''};
    if (key === 'weather_alerts' || key === 'weather-alerts' || key === 'weather-alert-code') return {text: wx.alerts_text, empty: wx.alerts.length === 0};
    if (key === 'morning_weather_condition') return {text: wx.morning_desc, empty: wx.morning_desc === ''};
    if (key === 'morning_weather_until') return {text: wx.morning_until_text, empty: wx.morning_until_text === ''};
    if (key === 'morning_weather_summary' || key === 'morning_weather') return {text: wx.morning_summary, empty: wx.morning_summary === ''};
    if (key === 'precip_chance') return {text: wx.precip === '' ? '' : wx.precip + '%', empty: wx.precip === ''};
    if (key === 'wind_speed') return {text: wx.wind === '' ? '' : 'Wind ' + wx.wind + ' ' + wx.windUnit, empty: wx.wind === ''};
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

function ripleyUnavailableWeatherData() {
  return {
    source: 'unavailable',
    weather_meta: {stale: true, stale_reason: 'Weather provider unavailable and no previous reading exists'},
    current_weather: {temperature: null, weathercode: null, windspeed: null, is_daytime: true},
    daily: {
      weather_code_day: [null, null, null, null, null, null, null],
      weather_code_night: [null, null, null, null, null, null, null],
      weather_code_morning: [null, null, null, null, null, null, null],
      weather_morning_until: [null, null, null, null, null, null, null],
      temperature_2m_max: [null, null, null, null, null, null, null],
      temperature_2m_min: [null, null, null, null, null, null, null],
      precipitation_probability_max: [null, null, null, null, null, null, null],
      wind_speed: [null, null, null, null, null, null, null]
    }
  };
}
