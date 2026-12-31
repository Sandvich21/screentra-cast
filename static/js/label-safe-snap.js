/* Editor-only snap of label elements to the 4% safe printable area. */
(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.LabelSafeSnap = api;
})(typeof window !== 'undefined' ? window : (typeof globalThis !== 'undefined' ? globalThis : this), function () {
  'use strict';

  const SAFE_INSET = 0.04;
  const DEFAULT_THRESHOLD_PX = 6;
  const MIN_WIDTH = 12;
  const MIN_HEIGHT = 8;

  function num(value, fallback) {
    const n = Number(value);
    return Number.isFinite(n) ? n : fallback;
  }

  function canvasSize(canvas) {
    return {
      width: Math.max(1, num(canvas && canvas.width, 306)),
      height: Math.max(1, num(canvas && canvas.height, 991)),
    };
  }

  function guides(canvas) {
    const size = canvasSize(canvas);
    return {
      x: [size.width * SAFE_INSET, size.width * (1 - SAFE_INSET)],
      y: [size.height * SAFE_INSET, size.height * (1 - SAFE_INSET)],
    };
  }

  function thresholdCanvasUnits(thresholdPx, scale) {
    const px = Math.max(0, num(thresholdPx, DEFAULT_THRESHOLD_PX));
    const zoom = num(scale, 1);
    return px / (zoom > 0 ? zoom : 1);
  }

  function nearestGuide(value, lines, threshold) {
    let best = null;
    let bestDist = Infinity;
    (lines || []).forEach((line) => {
      const dist = Math.abs(value - line);
      if (dist <= threshold && dist < bestDist) {
        best = line;
        bestDist = dist;
      }
    });
    return best;
  }

  function boxOf(el) {
    return {
      x: num(el && el.x, 0),
      y: num(el && el.y, 0),
      width: Math.max(0, num(el && (el.width != null ? el.width : el.w), 0)),
      height: Math.max(0, num(el && (el.height != null ? el.height : el.h), 0)),
    };
  }

  function optionsOf(opts) {
    const o = opts || {};
    return {
      enabled: o.enabled !== false,
      scale: o.scale,
      thresholdPx: o.thresholdPx,
      minWidth: num(o.minWidth, MIN_WIDTH),
      minHeight: num(o.minHeight, MIN_HEIGHT),
    };
  }

  function snapAxisMove(origin, size, lines, threshold) {
    const start = nearestGuide(origin, lines, threshold);
    const end = nearestGuide(origin + size, lines, threshold);
    if (start != null && end != null) {
      return Math.abs(origin - start) <= Math.abs((origin + size) - end) ? start : end - size;
    }
    if (start != null) return start;
    if (end != null) return end - size;
    return origin;
  }

  function snapMove(el, canvas, opts) {
    const box = boxOf(el);
    const o = optionsOf(opts);
    if (!o.enabled) return box;
    const g = guides(canvas);
    const threshold = thresholdCanvasUnits(o.thresholdPx, o.scale);
    box.x = snapAxisMove(box.x, box.width, g.x, threshold);
    box.y = snapAxisMove(box.y, box.height, g.y, threshold);
    return box;
  }

  function snapResize(el, handle, canvas, opts) {
    const box = boxOf(el);
    const o = optionsOf(opts);
    if (!o.enabled || !handle) return box;
    const g = guides(canvas);
    const threshold = thresholdCanvasUnits(o.thresholdPx, o.scale);
    const right = box.x + box.width;
    const bottom = box.y + box.height;
    if (String(handle).includes('w')) {
      const snapped = nearestGuide(box.x, g.x, threshold);
      if (snapped != null && right - snapped >= o.minWidth) {
        box.x = snapped;
        box.width = right - snapped;
      }
    }
    if (String(handle).includes('e')) {
      const snapped = nearestGuide(box.x + box.width, g.x, threshold);
      if (snapped != null && snapped - box.x >= o.minWidth) {
        box.width = snapped - box.x;
      }
    }
    if (String(handle).includes('n')) {
      const snapped = nearestGuide(box.y, g.y, threshold);
      if (snapped != null && bottom - snapped >= o.minHeight) {
        box.y = snapped;
        box.height = bottom - snapped;
      }
    }
    if (String(handle).includes('s')) {
      const snapped = nearestGuide(box.y + box.height, g.y, threshold);
      if (snapped != null && snapped - box.y >= o.minHeight) {
        box.height = snapped - box.y;
      }
    }
    return box;
  }

  function readSnapToSafeArea(options) {
    if (!options || options.snap_to_safe_area == null) return true;
    return options.snap_to_safe_area !== false && options.snap_to_safe_area !== 'false' && options.snap_to_safe_area !== 0;
  }

  function writeSnapToSafeArea(options, enabled) {
    return Object.assign({}, options && typeof options === 'object' ? options : {}, {
      snap_to_safe_area: !!enabled,
    });
  }

  return {
    SAFE_INSET,
    DEFAULT_THRESHOLD_PX,
    guides,
    thresholdCanvasUnits,
    nearestGuide,
    snapMove,
    snapResize,
    readSnapToSafeArea,
    writeSnapToSafeArea,
  };
});
