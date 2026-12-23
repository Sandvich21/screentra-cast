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
