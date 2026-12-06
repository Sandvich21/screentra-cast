/*
 * Screentra Cast layout model (0.1.13): one representation for layout widgets, shared by the editor and tests.
 * Mirrors src/layout_normalize.rs:
 *   - geometry x/y/w/h is percent of the canvas (0-100); a widget whose four values all lie in 0..1 is legacy
 *     fractions and is scaled by 100;
 *   - text widgets keep their text in props.content (props.text is read and moved);
 *   - clocks use one of HH:mm, HH:mm:ss, hh:mm A, hh:mm:ss A (12h/24h + show_seconds are translated).
 */
(function (root) {
  'use strict';
  const CLOCK_FORMATS = ['HH:mm', 'HH:mm:ss', 'hh:mm A', 'hh:mm:ss A'];
  /**
   * Fractions iff all four finite values are in [0,1]. A 1%×1% top-left widget is indistinguishable from a full-canvas
   * fraction and reads as fractions; accepted because editor minimum size is larger than 1%. Exactly 1 is fractional;
   * any value above 1 makes all geometry percent; negatives, missing and non-finite values are percent. All-zero geometry is
   * fractional here, but callers retain their existing positive-size rescale guard. Mirrors src/layout_normalize.rs
   * geometry_is_fraction, player.js ripleyGeometryIsFraction, and renderer _geometry_is_fraction/styleFor.
   */
  function isFractionGeometry(x, y, w, h) {
    return [x, y, w, h].every(v => Number.isFinite(v) && v >= 0 && v <= 1);
  }
  const truthy = v => v === true || v === 1 || (typeof v === 'string' && ['true', '1', 'yes', 'on'].includes(v.trim().toLowerCase()));

  function clockFormat(format, showSeconds) {
    const raw = String(format == null ? '' : format).trim();
    if (CLOCK_FORMATS.includes(raw)) return raw;
    const lower = raw.toLowerCase();
    const twelve = ['12h', '12', '12-hour', 'h:mm a', 'h:mm:ss a'].includes(lower) || (raw.includes('A') && raw.includes('h'));
    const seconds = truthy(showSeconds) || raw.includes('ss');
    return twelve ? (seconds ? 'hh:mm:ss A' : 'hh:mm A') : (seconds ? 'HH:mm:ss' : 'HH:mm');
  }

  function usesFractions(w) {
    const x = Number(w.x), y = Number(w.y), ww = Number(w.w), h = Number(w.h);
    return isFractionGeometry(x, y, ww, h) && (ww > 0 || h > 0);
  }

  /** Normalize one widget in place; returns true when something changed. */
  function normalizeWidget(w) {
    if (!w || typeof w !== 'object') return false;
    let changed = false;
    if (usesFractions(w)) {
      for (const k of ['x', 'y', 'w', 'h']) w[k] = Math.round(Number(w[k]) * 100 * 10000) / 10000;
      changed = true;
    }
    const type = String(w.type || w.widget_type || '').toLowerCase();
    const p = w.props && typeof w.props === 'object' ? w.props : null;
    if (!p) return changed;
    if (type === 'text' && Object.prototype.hasOwnProperty.call(p, 'text')) {
      if (p.content == null) p.content = p.text;
      delete p.text;
      changed = true;
    }
    if (type === 'clock') {
      const canonical = clockFormat(p.format, p.show_seconds);
      if (p.format !== canonical) { p.format = canonical; changed = true; }
      if (Object.prototype.hasOwnProperty.call(p, 'show_seconds')) { delete p.show_seconds; changed = true; }
    }
    return changed;
  }

  function normalizeLayout(layout) {
    let changed = false;
    for (const w of (layout && Array.isArray(layout.widgets) ? layout.widgets : [])) changed = normalizeWidget(w) || changed;
    return changed;
  }

  /** Text of a text widget, whichever key it was stored under. */
  function textOf(props) {
    const p = props || {};
    return p.content != null ? String(p.content) : (p.text != null ? String(p.text) : '');
  }

  /** Format a Date with a canonical (or legacy) clock format. */
  function formatClock(format, showSeconds, date) {
    const now = date || new Date();
    const pad = v => String(v).padStart(2, '0');
    const h24 = now.getHours();
    const map = { HH: pad(h24), hh: pad(h24 % 12 || 12), mm: pad(now.getMinutes()), ss: pad(now.getSeconds()), A: h24 >= 12 ? 'PM' : 'AM' };
    return clockFormat(format, showSeconds).replace(/HH|hh|mm|ss|A/g, t => map[t]);
  }

  /**
   * Turn imported JSON (one exported layout, `{layouts:[…]}` from Export All, or an array) into new-layout payloads:
   * no id (the server assigns one), no folder or timestamps, unique names, fresh widget ids, normalized widgets.
   * Throws an Error with a readable message when the file is not a layout export.
   */
  function prepareImport(data, existingNames) {
    const list = Array.isArray(data) ? data : (data && Array.isArray(data.layouts) ? data.layouts : [data]);
    if (!list.length) throw new Error('The file contains no layouts.');
    if (list.length > 50) throw new Error('At most 50 layouts can be imported at once.');
    const taken = new Set((existingNames || []).map(n => String(n).toLowerCase()));
    return list.map((src, index) => {
      if (!src || typeof src !== 'object' || Array.isArray(src) || !Array.isArray(src.widgets)) {
        throw new Error(`Item ${index + 1} is not a layout (it needs a "widgets" list).`);
      }
      if (src.widgets.length > 4096) throw new Error(`Layout ${index + 1} has too many widgets.`);
      const baseName = String(src.name || 'Imported layout').trim().slice(0, 200) || 'Imported layout';
      let name = baseName, n = 1;
      while (taken.has(name.toLowerCase())) name = `${baseName} (imported${n++ > 1 ? ' ' + (n - 1) : ''})`;
      taken.add(name.toLowerCase());
      const ids = new Set();
      const widgets = src.widgets.map((w, wi) => {
        if (!w || typeof w !== 'object' || typeof (w.type || w.widget_type) !== 'string') {
          throw new Error(`Widget ${wi + 1} of "${baseName}" has no type.`);
        }
        const copy = JSON.parse(JSON.stringify(w));
        // Widget ids are unique across all layouts on the server, so an imported copy always gets fresh ids.
        let id;
        do { id = `w-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}-${wi}`; } while (ids.has(id));
        ids.add(id);
        copy.id = id;
        for (const k of ['x', 'y', 'w', 'h', 'z']) copy[k] = Number.isFinite(Number(copy[k])) ? Number(copy[k]) : (k === 'w' || k === 'h' ? 20 : 0);
        copy.props = copy.props && typeof copy.props === 'object' && !Array.isArray(copy.props) ? copy.props : {};
        return copy;
      });
      const layout = {
        id: '', name, widgets,
        interactive: !!src.interactive,
        canvas_orientation: src.canvas_orientation === 'portrait' ? 'portrait' : 'landscape',
        page_type: ['single', 'interactive'].includes(src.page_type) ? src.page_type : 'single',
        timing_mode: 'global', duration: Number(src.duration) >= 1 ? Math.min(86400, Math.round(Number(src.duration))) : 15,
        shuffle: false, items: [], folder_id: null,
      };
      normalizeLayout(layout);
      return layout;
    });
  }

  /** Clamp a widget so it stays fully on the 0–100 canvas. */
  function clampPosition(x, y, w, h) {
    const width = Number(w) || 0, height = Number(h) || 0;
    return {
      x: Math.max(0, Math.min(100 - width, Number(x) || 0)),
      y: Math.max(0, Math.min(100 - height, Number(y) || 0)),
    };
  }

  /**
   * Snap a proposed position to other widgets' edges/centers and to the canvas sides (0 and 100).
   * thresholds are in percent of the canvas (from the snap-size in pixels); there is no extra floor —
   * a 3 % floor used to glue widgets that already share an edge, so they could not be dragged to the sides.
   */
  function snapPosition(candidateX, candidateY, w, h, others, thresholdX, thresholdY) {
    const width = Number(w) || 0, height = Number(h) || 0;
    const clamped = clampPosition(candidateX, candidateY, width, height);
    let nx = clamped.x, ny = clamped.y;
    const threshX = Math.max(0, Number(thresholdX) || 0);
    const threshY = Math.max(0, Number(thresholdY) || 0);
    const xTargets = [0, 100];
    const yTargets = [0, 100];
    for (const other of others || []) {
      const ox = Number(other.x) || 0, oy = Number(other.y) || 0;
      const ow = Number(other.w) || 0, oh = Number(other.h) || 0;
      xTargets.push(ox, ox + ow, ox + ow / 2);
      yTargets.push(oy, oy + oh, oy + oh / 2);
    }
    let bestX = nx, bestY = ny, bestDistanceX = Infinity, bestDistanceY = Infinity;
    if (threshX > 0) {
      for (const edge of xTargets) {
        const left = Math.abs(nx - edge);
        if (left <= threshX && left < bestDistanceX) { bestDistanceX = left; bestX = edge; }
        const right = Math.abs(nx + width - edge);
        if (right <= threshX && right < bestDistanceX) { bestDistanceX = right; bestX = edge - width; }
      }
    }
    if (threshY > 0) {
      for (const edge of yTargets) {
        const top = Math.abs(ny - edge);
        if (top <= threshY && top < bestDistanceY) { bestDistanceY = top; bestY = edge; }
        const bottom = Math.abs(ny + height - edge);
        if (bottom <= threshY && bottom < bestDistanceY) { bestDistanceY = bottom; bestY = edge - height; }
      }
    }
    const snappedX = Number.isFinite(bestDistanceX) && bestDistanceX !== Infinity;
    const snappedY = Number.isFinite(bestDistanceY) && bestDistanceY !== Infinity;
    const out = clampPosition(snappedX ? bestX : nx, snappedY ? bestY : ny, width, height);
    return { x: out.x, y: out.y, snappedX, snappedY, snapped: snappedX || snappedY };
  }

  /** Canvas size the editor authors against (fonts, 100% zoom). */
  function designWidth(orientation) { return orientation === 'portrait' ? 540 : 960; }
  /** Real player output size (1:1 output zoom). */
  function outputWidth(orientation) { return orientation === 'portrait' ? 1080 : 1920; }

  /** A usable CSS pixel width, or null when the value is 0, NaN, or otherwise not a zoom. */
  function clampZoomWidth(width, orientation) {
    const n = typeof width === 'number' ? width : Number(width);
    if (!Number.isFinite(n) || n < 160) return null;
    return Math.max(160, Math.min(outputWidth(orientation) * 2, n));
  }

  /** Restore a zoom mode from localStorage; anything invalid or tiny becomes 'fit'. */
  function parseSavedZoom(raw) {
    if (raw == null || raw === '') return 'fit';
    let value = raw;
    if (typeof raw === 'string') {
      const trimmed = raw.trim();
      if (trimmed === 'fit' || trimmed === 'design' || trimmed === 'actual') return trimmed;
      if (trimmed === '100' || trimmed === '100%') return 'design';
      if (trimmed === '1:1' || trimmed === 'actual') return 'actual';
      try { value = JSON.parse(trimmed); } catch { return 'fit'; }
    }
    if (value === 'fit' || value === 'design' || value === 'actual') return value;
    const n = clampZoomWidth(value, 'landscape');
    return n == null ? 'fit' : n;
  }

  /** Integer percent of the design size, or null when the canvas has no measurable width. */
  function zoomPercent(canvasWidth, orientation) {
    const w = Number(canvasWidth), d = designWidth(orientation);
    if (!Number.isFinite(w) || w <= 0 || !d) return null;
    return Math.round(w / d * 100);
  }

  /** Inset on each side so the canvas outline and subpixels do not create a scrollbar. */
  const FIT_MARGIN = 8;

  /**
   * Largest canvas size (CSS px) that fits in availW×availH at the layout aspect ratio, with a margin.
   * Not capped at the design size (960/540): Fit may be 100%+ when the window is large.
   * Returns null when the area is too small to measure.
   */
  function fitCanvasSize(availW, availH, orientation, margin) {
    const inset = Number.isFinite(Number(margin)) ? Math.max(0, Number(margin)) : FIT_MARGIN;
    const boxW = Math.max(0, Number(availW) || 0) - inset * 2;
    const boxH = Math.max(0, Number(availH) || 0) - inset * 2;
    if (boxW < 160 || boxH < 90) return null;
    const ratio = orientation === 'portrait' ? 9 / 16 : 16 / 9;
    let width = Math.floor(Math.min(boxW, boxH * ratio));
    while (width > 160 && width / ratio > boxH) width -= 1;
    const height = width / ratio;
    if (width < 160 || height < 90) return null;
    return { width, height };
  }

  /** Fixed zoom steps (percent of the design size), used by +/− and Ctrl+wheel. */
  const ZOOM_STEPS = [25, 50, 75, 100, 125, 150, 175, 200, 250, 300, 400];

  function stepZoomPercent(current, direction) {
    const p = Number(current);
    const steps = ZOOM_STEPS;
    if (!Number.isFinite(p)) return direction === 'out' ? 50 : 100;
    if (direction === 'in') {
      const next = steps.find(step => step > p + 0.5);
      return next == null ? steps[steps.length - 1] : next;
    }
    const below = steps.filter(step => step < p - 0.5);
    return below.length ? below[below.length - 1] : steps[0];
  }

  function widthForPercent(percent, orientation) {
    const p = Math.max(25, Math.min(400, Number(percent) || 0));
    return Math.max(80, Math.round(designWidth(orientation) * p / 100));
  }

  /** Visible label for the zoom control: "Fit (120%)", "150%", "1:1 (200%)". */
  function zoomControlLabel(mode, percent) {
    if (mode === 'fit') return Number.isFinite(percent) ? `Fit (${percent}%)` : 'Fit';
    if (mode === 'actual') return Number.isFinite(percent) ? `1:1 (${percent}%)` : '1:1 output';
    return Number.isFinite(percent) ? `${percent}%` : 'Zoom';
  }

  const api = { CLOCK_FORMATS, clockFormat, isFractionGeometry, usesFractions, normalizeWidget, normalizeLayout, textOf, formatClock, prepareImport, clampPosition, snapPosition, designWidth, outputWidth, clampZoomWidth, parseSavedZoom, zoomPercent, FIT_MARGIN, fitCanvasSize, ZOOM_STEPS, stepZoomPercent, widthForPercent, zoomControlLabel };
  if (typeof module === 'object' && module.exports) module.exports = api;
  root.LayoutModel = api;
})(typeof window !== 'undefined' ? window : globalThis);
