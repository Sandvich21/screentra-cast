/* 2D/3D code drawing for layouts, templates, labels, and the player.
 * Uses the vendored bwip-js encoder (MIT). Invalid payloads render an error
 * instead of a symbol. */
(function (root) {
  'use strict';

  const SYMS = {
    qr: { bcid: 'qrcode', label: 'QR' },
    datamatrix: { bcid: 'datamatrix', label: 'Data Matrix' },
    aztec: { bcid: 'azteccode', label: 'Aztec' },
    pdf417: { bcid: 'pdf417', label: 'PDF417' },
    code128: { bcid: 'code128', label: 'Code 128' },
    code39: { bcid: 'code39', label: 'Code 39' },
    ean13: { bcid: 'ean13', label: 'EAN-13' },
    upca: { bcid: 'upca', label: 'UPC-A' },
    itf14: { bcid: 'itf14', label: 'ITF-14' },
  };

  function hex(color, fallback) {
    const raw = String(color || fallback || '#000000').replace('#', '');
    if (/^[0-9a-fA-F]{6}$/.test(raw)) return raw.toUpperCase();
    if (/^[0-9a-fA-F]{3}$/.test(raw)) return raw.split('').map((c) => c + c).join('').toUpperCase();
    return String(fallback || '000000').replace('#', '').toUpperCase();
  }

  function parseRgb(color) {
    const h = hex(color, '#000000');
    return [parseInt(h.slice(0, 2), 16), parseInt(h.slice(2, 4), 16), parseInt(h.slice(4, 6), 16)];
  }

  function lin(c) {
    const s = c / 255;
    return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
  }

  function luminance(color) {
    const [r, g, b] = parseRgb(color);
    return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
  }

  function contrastRatio(a, b) {
    const l1 = luminance(a);
    const l2 = luminance(b);
    const hi = Math.max(l1, l2);
    const lo = Math.min(l1, l2);
    return (hi + 0.05) / (lo + 0.05);
  }

  // Same luma weights the server uses when it thresholds a center logo.
  function grayByte(color) {
    const [r, g, b] = parseRgb(color);
    return Math.round((r * 30 + g * 59 + b * 11) / 100);
  }

  function toGrayHex(color) {
    const y = grayByte(color);
    const h = y.toString(16).padStart(2, '0').toUpperCase();
    return '#' + h + h + h;
  }

  function paperColorOf(size) {
    return String((size && size.color) || '').trim().toLowerCase();
  }

  // Paper color comes from the label-size catalog (`color`). The QL-800
  // raster path is 1-bit today: `black` and unknown values are mono, and
  // `black_red` (DK-2251) stays mono until two-color printing is enabled.
  // `prints_color` on the size record wins when the API sends it.
  function labelPrintsColor(size) {
    if (!size) return false;
    if (size.prints_color === true) return true;
    if (size.prints_color === false) return false;
    const color = paperColorOf(size);
    if (!color || color === 'black' || color === 'mono' || color === 'monochrome') return false;
    if (color === 'black_red' || color === 'black-red') return false;
    return false;
  }

  function contrastColors(props, monochrome) {
    const p = props || {};
    let fg = p.color || '#000000';
    let bg = p.transparent_bg ? '#ffffff' : (p.background || '#ffffff');
    if (monochrome) {
      fg = toGrayHex(fg);
      bg = toGrayHex(bg);
    }
    return { fg, bg };
  }

  function gs1Check(digits) {
    let sum = 0;
    const rev = digits.split('').reverse();
    for (let i = 0; i < rev.length; i++) sum += Number(rev[i]) * (i % 2 === 0 ? 3 : 1);
    return String((10 - (sum % 10)) % 10);
  }

  function normalizeGs1(payload, bodyLen) {
    const digits = String(payload || '').replace(/\s+/g, '');
    if (!/^\d+$/.test(digits)) return { error: 'EAN/UPC/ITF codes accept digits only' };
    if (digits.length === bodyLen) return { text: digits + gs1Check(digits) };
    if (digits.length === bodyLen + 1) {
      const body = digits.slice(0, bodyLen);
      const expect = gs1Check(body);
      if (digits.slice(bodyLen) !== expect) return { error: 'Check digit should be ' + expect };
      return { text: digits };
    }
    return { error: 'Need ' + bodyLen + ' digits, or ' + (bodyLen + 1) + ' digits with a check digit' };
  }

  function symbologyOf(props, widgetType) {
    const raw = String((props && props.symbology) || '').toLowerCase();
    if (SYMS[raw]) return raw;
    if (widgetType === 'barcode' || raw === 'code-128') return 'code128';
    return 'qr';
  }

  function validatePayload(symbology, payload) {
    const text = String(payload || '').trim();
    if (!text) return { error: 'Enter a value to encode' };
    if (symbology === 'qr' && text.length > 1200) return { error: 'QR payload is too long' };
    if (symbology === 'datamatrix' && text.length > 1556) return { error: 'Data Matrix payload is too long' };
    if (symbology === 'aztec' && text.length > 1800) return { error: 'Aztec payload is too long' };
    if (symbology === 'pdf417' && text.length > 1100) return { error: 'PDF417 payload is too long' };
    if (symbology === 'code128') {
      if (text.length > 80) return { error: 'Code 128 payload is too long' };
      if (![...text].every((c) => c.charCodeAt(0) >= 32 && c.charCodeAt(0) <= 126)) return { error: 'Code 128 accepts printable ASCII' };
      return { text };
    }
    if (symbology === 'code39') {
      if (text.length > 48) return { error: 'Code 39 payload is too long' };
      const up = text.toUpperCase();
      if (!/^[0-9A-Z \-\.\$\/\+\%]+$/.test(up)) return { error: 'Code 39 accepts A–Z, 0–9, space, and - . $ / + %' };
      return { text: up };
    }
    if (symbology === 'ean13') return normalizeGs1(text, 12);
    if (symbology === 'upca') return normalizeGs1(text, 11);
    if (symbology === 'itf14') {
      const digits = text.replace(/\s+/g, '');
      if (digits.length === 13 || digits.length === 14) return normalizeGs1(digits, 13);
      return { error: 'ITF-14 needs 13 digits, or 14 digits with a check digit' };
    }
    return { text };
  }

  function validateProps(props, payload, widgetType, options) {
    const p = props || {};
    const opts = options || {};
    const symbology = symbologyOf(p, widgetType);
    const pair = contrastColors(p, !!opts.monochrome);
    const fg = pair.fg;
    const bg = pair.bg;
    if (!p.transparent_bg && hex(fg) === hex(bg)) return 'Foreground and background colors must be different';
    if (contrastRatio(fg, bg) + 1e-9 < 4) return 'Foreground and background contrast must be at least 4:1 for scanners';
    const logo = p.logo_url || p.logo || '';
    const oneD = ['code128', 'code39', 'ean13', 'upca', 'itf14'].indexOf(symbology) >= 0;
    if (logo && oneD) return '1D barcodes cannot include a center logo';
    if (logo && ['qr', 'aztec', 'datamatrix'].indexOf(symbology) < 0) return 'This symbology cannot include a center logo';
    if (logo && Number(p.logo_size || 0.18) > 0.22) return 'Logo is larger than the safe center area';
    const source = p.source || 'static';
    if ((source === 'static' || !source) && payload != null && String(payload).trim()) {
      const checked = validatePayload(symbology, payload);
      if (checked.error) return checked.error;
    }
    return '';
  }

  function logoFraction(logoSize) {
    const n = Number(logoSize);
    const frac = Number.isFinite(n) && n > 0 ? n : 0.18;
    return Math.max(0.08, Math.min(0.22, frac));
  }

  // Knock-out is logo_size of the symbol. The image fills that box, keeping
  // aspect ratio, with a small inner margin so the pad stays visible.
  function logoBox(side, logoSize) {
    const fraction = logoFraction(logoSize);
    const span = Math.max(1, Number(side) || 1);
    const knockout = Math.max(1, Math.round(span * fraction));
    const margin = Math.max(1, Math.round(knockout * 0.08));
    const inner = Math.max(1, knockout - margin * 2);
    return {
      fraction,
      knockout,
      margin,
      inner,
      knockoutPct: fraction * 100,
      marginPct: 8,
    };
  }

  function invertedWarning(props, widgetType, options) {
    const symbology = symbologyOf(props || {}, widgetType);
    if (symbology !== 'qr') return false;
    const pair = contrastColors(props || {}, !!(options && options.monochrome));
    return luminance(pair.fg) > luminance(pair.bg);
  }

  function encoder() {
    return root.bwipjs || (typeof bwipjs !== 'undefined' ? bwipjs : null);
  }

  function renderSvg(payload, props, options) {
    const opts = options || {};
    const p = props || {};
    const widgetType = opts.widgetType || 'code';
    const symbology = symbologyOf(p, widgetType);
    const checked = validatePayload(symbology, payload);
    if (checked.error) {
      return '<div class="code-error" style="color:#b91c1c;font-size:12px;padding:4px;">' + checked.error + '</div>';
    }
    const propError = validateProps(p, checked.text, widgetType, opts);
    if (propError) {
      return '<div class="code-error" style="color:#b91c1c;font-size:12px;padding:4px;">' + propError + '</div>';
    }
    const mono = !!opts.monochrome;
    const fg = mono ? '000000' : hex(p.color, '#000000');
    const bg = mono || p.transparent_bg ? (p.transparent_bg && !mono ? '' : 'FFFFFF') : hex(p.background, '#FFFFFF');
    const spec = SYMS[symbology];
    const bwip = encoder();
    if (!bwip || !bwip.toSVG) {
      return '<div class="code-error" style="color:#b91c1c;font-size:12px;">Code encoder is not loaded</div>';
    }
    const hints = {
      bcid: spec.bcid,
      text: checked.text,
      scale: 3,
      includetext: false,
      barcolor: fg,
    };
    if (bg) hints.backgroundcolor = bg;
    if (symbology === 'qr') {
      const logo = p.logo_url || p.logo;
      hints.eclevel = logo ? 'H' : (p.ecc || 'M');
    }
    if (p.quiet_zone === false) hints.padding = 0;
    else if (p.quiet_zone_size != null) hints.padding = Number(p.quiet_zone_size) || 0;
    let svg;
    try {
      svg = bwip.toSVG(hints);
    } catch (err) {
      return '<div class="code-error" style="color:#b91c1c;font-size:12px;padding:4px;">' + String(err && err.message || err) + '</div>';
    }
    const logo = (p.logo_url || p.logo) && ['qr', 'aztec', 'datamatrix'].indexOf(symbology) >= 0
      ? (p.logo_url || p.logo) : '';
    if (!logo) return svg;
    const box = logoBox(100, p.logo_size);
    const filterId = 'code-logo-bw-' + String(logo).replace(/[^a-zA-Z0-9]/g, '').slice(-24);
    const monoFilter = mono
      ? '<svg width="0" height="0" aria-hidden="true" style="position:absolute"><filter id="' + filterId + '">' +
        '<feColorMatrix type="matrix" values="0.30 0.59 0.11 0 0  0.30 0.59 0.11 0 0  0.30 0.59 0.11 0 0  0 0 0 1 0"/>' +
        '<feComponentTransfer><feFuncR type="linear" slope="255" intercept="-127.5"/>' +
        '<feFuncG type="linear" slope="255" intercept="-127.5"/>' +
        '<feFuncB type="linear" slope="255" intercept="-127.5"/></feComponentTransfer></filter></svg>'
      : '';
    return '<div style="position:relative;width:100%;height:100%;">' + svg + monoFilter +
      '<span data-code-logo-box="' + box.knockoutPct + '" style="position:absolute;left:50%;top:50%;width:' + box.knockoutPct +
      '%;height:' + box.knockoutPct +
      '%;transform:translate(-50%,-50%);background:#fff;display:flex;align-items:center;justify-content:center;">' +
      '<img src="' + String(logo).replace(/"/g, '') + '" alt="" style="width:84%;height:84%;object-fit:contain;' +
      (mono ? 'filter:url(#' + filterId + ');' : '') + '"></span></div>';
  }

  function qrSvg(text, color) {
    return renderSvg(text || 'SCREENTRA', { symbology: 'qr', color: color || '#000000', background: '#ffffff' });
  }
  function barcodeSvg(text, color) {
    return renderSvg(text || 'ABC-123', { symbology: 'code128', color: color || '#000000', background: '#ffffff' });
  }

  function isCodeType(type) {
    const t = String(type || '').toLowerCase();
    return t === 'code' || t === 'qr' || t === 'barcode' || t === 'qrcode';
  }

  function viewBoxSize(svg) {
    const m = String(svg || '').match(/viewBox\s*=\s*"0 0 ([0-9.]+) ([0-9.]+)"/);
    if (!m) return null;
    const width = Number(m[1]);
    const height = Number(m[2]);
    if (!(width > 0) || !(height > 0)) return null;
    return { width, height };
  }

  const SIZE_CACHE = new Map();
  const SIZE_CACHE_MAX = 80;

  function fallbackSize(symbology) {
    if (symbology === 'pdf417') return { width: 4.9, height: 1 };
    if (symbology === 'code128' || symbology === 'code39' || symbology === 'ean13' || symbology === 'upca') {
      return { width: 1.55, height: 1 };
    }
    if (symbology === 'itf14') return { width: 3.8, height: 1 };
    return { width: 1, height: 1 };
  }

  function naturalSize(payload, props, options) {
    const opts = options || {};
    const p = props || {};
    const widgetType = opts.widgetType || 'code';
    const symbology = symbologyOf(p, widgetType);
    const text = payload == null ? '' : String(payload);
    const key = [
      symbology, text, p.ecc || '', p.quiet_zone === false ? '0' : '1',
      p.quiet_zone_size == null ? '' : String(p.quiet_zone_size),
      p.logo_url || p.logo || '', p.logo_size == null ? '' : String(p.logo_size),
      widgetType,
    ].join('\u0001');
    if (SIZE_CACHE.has(key)) return SIZE_CACHE.get(key);
    const html = renderSvg(text || (symbology === 'code128' || symbology === 'code39' ? 'ABC-123' : 'SCREENTRA'), p, opts);
    const size = viewBoxSize(html) || fallbackSize(symbology);
    if (SIZE_CACHE.size >= SIZE_CACHE_MAX) SIZE_CACHE.delete(SIZE_CACHE.keys().next().value);
    SIZE_CACHE.set(key, size);
    return size;
  }

  function naturalAspect(payload, props, options) {
    const size = naturalSize(payload, props, options);
    return size.width / size.height;
  }

  function num(v, fallback) {
    const n = Number(v);
    return Number.isFinite(n) ? n : fallback;
  }

  // Percent geometry is relative to a canvas that may not be square, so a
  // visually square QR needs w/h = canvasHeight/canvasWidth. Canvas-unit
  // geometry (labels, widget templates) uses the symbol aspect directly.
  function boxAspect(symbolAspect, canvas, unit) {
    const aspect = Math.max(0.05, num(symbolAspect, 1));
    if (unit === 'percent') {
      const cw = Math.max(1, num(canvas && canvas.width, 1));
      const ch = Math.max(1, num(canvas && canvas.height, 1));
      return aspect * ch / cw;
    }
    return aspect;
  }

  function canvasBounds(canvas, unit) {
    if (unit === 'percent') return { width: 100, height: 100 };
    return {
      width: Math.max(1, num(canvas && canvas.width, 100)),
      height: Math.max(1, num(canvas && canvas.height, 100)),
    };
  }

  function readBox(box) {
    return {
      x: num(box && box.x, 0),
      y: num(box && box.y, 0),
      w: Math.max(0.01, num(box && (box.w != null ? box.w : box.width), 10)),
      h: Math.max(0.01, num(box && (box.h != null ? box.h : box.height), 10)),
    };
  }

  function writeBox(target, box) {
    if (!target) return box;
    target.x = box.x;
    target.y = box.y;
    if (target.w != null || target.width == null) target.w = box.w;
    if (target.h != null || target.height == null) target.h = box.h;
    if (target.width != null) target.width = box.w;
    if (target.height != null) target.height = box.h;
    return target;
  }

  function clampAspectBox(box, aspect, bounds, minW, minH) {
    const ratio = Math.max(0.05, num(aspect, 1));
    const maxW = Math.max(0.01, num(bounds && bounds.width, 100));
    const maxH = Math.max(0.01, num(bounds && bounds.height, 100));
    let w = Math.max(num(minW, 0.01), num(box.w, 1));
    let h = w / ratio;
    if (h < num(minH, 0.01)) {
      h = num(minH, 0.01);
      w = h * ratio;
    }
    if (w > maxW) {
      w = maxW;
      h = w / ratio;
    }
    if (h > maxH) {
      h = maxH;
      w = h * ratio;
    }
    if (w > maxW) {
      w = maxW;
      h = w / ratio;
    }
    let x = num(box.x, 0);
    let y = num(box.y, 0);
    if (x < 0) x = 0;
    if (y < 0) y = 0;
    if (x + w > maxW) x = Math.max(0, maxW - w);
    if (y + h > maxH) y = Math.max(0, maxH - h);
    return { x, y, w, h };
  }

  // Keep width and the top-left corner, then shrink only if the fitted box
  // would leave the canvas.
  function fitBox(box, aspect, options) {
    const opts = options || {};
    const src = readBox(box);
    const bounds = opts.bounds || canvasBounds(opts.canvas, opts.unit);
    const fitted = {
      x: src.x,
      y: src.y,
      w: src.w,
      h: src.w / Math.max(0.05, num(aspect, 1)),
    };
    return clampAspectBox(fitted, aspect, bounds, opts.minW, opts.minH);
  }

  function boxesDiffer(a, b, eps) {
    const left = readBox(a);
    const right = readBox(b);
    const tol = eps == null ? 0.05 : eps;
    return Math.abs(left.x - right.x) > tol || Math.abs(left.y - right.y) > tol
      || Math.abs(left.w - right.w) > tol || Math.abs(left.h - right.h) > tol;
  }

  function resizeLocked(start, handle, dx, dy, aspect, options) {
    const opts = options || {};
    const src = readBox(start);
    const ratio = Math.max(0.05, num(aspect, 1));
    const minW = num(opts.minW, 1);
    const minH = num(opts.minH, 1);
    const bounds = opts.bounds || canvasBounds(opts.canvas, opts.unit);
    const side = String(handle || 'se');
    const right = src.x + src.w;
    const bottom = src.y + src.h;
    const cx = src.x + src.w / 2;
    const cy = src.y + src.h / 2;
    let x = src.x;
    let y = src.y;
    let w = src.w;
    let h = src.h;

    if (side === 'e' || side === 'w') {
      w = side === 'e' ? src.w + dx : src.w - dx;
      w = Math.max(minW, w);
      h = w / ratio;
      if (h < minH) {
        h = minH;
        w = h * ratio;
      }
      y = cy - h / 2;
      x = side === 'w' ? right - w : src.x;
    } else if (side === 'n' || side === 's') {
      h = side === 's' ? src.h + dy : src.h - dy;
      h = Math.max(minH, h);
      w = h * ratio;
      if (w < minW) {
        w = minW;
        h = w / ratio;
      }
      x = cx - w / 2;
      y = side === 'n' ? bottom - h : src.y;
    } else {
      let nextW = src.w;
      let nextH = src.h;
      if (side.indexOf('e') >= 0) nextW = src.w + dx;
      if (side.indexOf('w') >= 0) nextW = src.w - dx;
      if (side.indexOf('s') >= 0) nextH = src.h + dy;
      if (side.indexOf('n') >= 0) nextH = src.h - dy;
      const scaleW = nextW / src.w;
      const scaleH = nextH / src.h;
      const scale = Math.abs(scaleW - 1) >= Math.abs(scaleH - 1) ? scaleW : scaleH;
      w = Math.max(minW, src.w * scale);
      h = w / ratio;
      if (h < minH) {
        h = minH;
        w = h * ratio;
      }
      x = side.indexOf('w') >= 0 ? right - w : src.x;
      y = side.indexOf('n') >= 0 ? bottom - h : src.y;
    }
    return clampAspectBox({ x, y, w, h }, ratio, bounds, minW, minH);
  }

  function snapValue(value, step) {
    const s = num(step, 0);
    if (!(s > 0)) return value;
    return Math.round(value / s) * s;
  }

  // Snap the driven edge or size, then restore the locked aspect.
  function snapLocked(box, handle, aspect, options) {
    const opts = options || {};
    const src = readBox(box);
    const ratio = Math.max(0.05, num(aspect, 1));
    const stepX = num(opts.stepX, 0);
    const stepY = num(opts.stepY, 0);
    const side = String(handle || '');
    const start = opts.start ? readBox(opts.start) : src;
    const minW = num(opts.minW, 0.01);
    const minH = num(opts.minH, 0.01);
    let next = { x: src.x, y: src.y, w: src.w, h: src.h };
    if (!side) {
      if (stepX > 0) next.x = snapValue(src.x, stepX);
      if (stepY > 0) next.y = snapValue(src.y, stepY);
      return next;
    }
    if (side === 'w' || side.indexOf('w') >= 0) {
      const right = start.x + start.w;
      if (stepX > 0) next.x = snapValue(src.x, stepX);
      next.w = Math.max(minW, right - next.x);
      next.h = next.w / ratio;
      next.x = right - next.w;
      next.y = side === 'w' ? (src.y + src.h / 2) - next.h / 2 : (side.indexOf('n') >= 0 ? (start.y + start.h) - next.h : start.y);
    } else if (side === 'e' || side.indexOf('e') >= 0) {
      if (stepX > 0) next.w = Math.max(minW, snapValue(src.x + src.w, stepX) - src.x);
      next.h = next.w / ratio;
      next.x = src.x;
      next.y = side === 'e' ? (src.y + src.h / 2) - next.h / 2 : (side.indexOf('n') >= 0 ? (start.y + start.h) - next.h : start.y);
    } else if (side === 'n') {
      const bottom = start.y + start.h;
      if (stepY > 0) next.y = snapValue(src.y, stepY);
      next.h = Math.max(minH, bottom - next.y);
      next.w = next.h * ratio;
      next.x = (src.x + src.w / 2) - next.w / 2;
      next.y = bottom - next.h;
    } else if (side === 's') {
      if (stepY > 0) next.h = Math.max(minH, snapValue(src.y + src.h, stepY) - src.y);
      next.w = next.h * ratio;
      next.y = src.y;
      next.x = (src.x + src.w / 2) - next.w / 2;
    }
    const bounds = opts.bounds || canvasBounds(opts.canvas, opts.unit);
    return clampAspectBox(next, ratio, bounds, minW, minH);
  }

  function widgetAspect(widget, canvas, unit, payload) {
    const w = widget || {};
    const props = w.props || {};
    const type = w.widget_type || w.type || 'code';
    const text = payload != null ? payload : (props.text || props.content || '');
    const symbol = naturalAspect(text, props, { widgetType: type });
    return boxAspect(symbol, canvas, unit || 'percent');
  }

  function fitWidgetBox(widget, canvas, unit, payload, options) {
    const aspect = widgetAspect(widget, canvas, unit, payload);
    return fitBox(widget, aspect, Object.assign({ canvas, unit: unit || 'percent' }, options || {}));
  }

  const api = {
    SYMS, symbologyOf, validatePayload, validateProps, invertedWarning, contrastRatio,
    grayByte, toGrayHex, labelPrintsColor, logoFraction, logoBox, renderSvg, qrSvg, barcodeSvg,
    isCodeType, viewBoxSize, naturalSize, naturalAspect, boxAspect, canvasBounds,
    fitBox, boxesDiffer, resizeLocked, snapLocked, widgetAspect, fitWidgetBox, writeBox, readBox,
  };
  root.ScreentraCodeDraw = api;
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
})(typeof window !== 'undefined' ? window : globalThis);
