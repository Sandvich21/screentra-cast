/* Shared central editing canvas for layouts and Templates (widget, page, label). */
(function (root) {
  'use strict';

  const HANDLES = ['nw', 'n', 'ne', 'e', 'se', 's', 'sw', 'w'];

  function clone(value) { return JSON.parse(JSON.stringify(value)); }
  function num(v, fallback) { const n = Number(v); return Number.isFinite(n) ? n : fallback; }

  function CanvasHost(options) {
    this.stage = options.stage;
    this.inspector = options.inspector || null;
    this.statusEl = options.statusEl || null;
    this.mode = options.mode || 'layout';
    this.unit = options.unit || 'percent';
    this.canvas = options.canvas || { width: 100, height: 100 };
    this.widgets = [];
    this.selectedId = null;
    this.history = { undo: [], redo: [], base: null };
    this.snap = options.snap !== false;
    this.safeArea = options.safeArea || null;
    this.renderWidget = options.renderWidget || null;
    this.onChange = options.onChange || function () {};
    this.onSelect = options.onSelect || function () {};
    this.minSize = options.minSize || 2;
    this.dotScale = 1;
    this._drag = null;
    this._bindKeys = this._onKey.bind(this);
    window.addEventListener('keydown', this._bindKeys);
  }

  CanvasHost.prototype.destroy = function () {
    window.removeEventListener('keydown', this._bindKeys);
  };

  CanvasHost.prototype._isCodeWidget = function (w) {
    const type = w && (w.widget_type || w.type);
    return !!(root.ScreentraCodeDraw && root.ScreentraCodeDraw.isCodeType(type));
  };

  CanvasHost.prototype._codePayload = function (w) {
    const p = (w && w.props) || {};
    if (root.ElementRegistry && root.ElementRegistry.displayText) return root.ElementRegistry.displayText(p) || p.text || '';
    return p.text || p.content || '';
  };

  CanvasHost.prototype._codeAspect = function (w) {
    if (!this._isCodeWidget(w)) return 1;
    return root.ScreentraCodeDraw.widgetAspect(w, this.canvas, this.unit === 'percent' ? 'percent' : 'canvas', this._codePayload(w));
  };

  CanvasHost.prototype._fitCodeWidget = function (w, mutate) {
    if (!this._isCodeWidget(w) || !root.ScreentraCodeDraw) return w;
    const fitted = root.ScreentraCodeDraw.fitBox(w, this._codeAspect(w), {
      canvas: this.canvas,
      unit: this.unit === 'percent' ? 'percent' : 'canvas',
      minW: this.minSize,
      minH: this.minSize,
    });
    if (mutate) {
      w.x = fitted.x; w.y = fitted.y; w.w = fitted.w; w.h = fitted.h;
    }
    return fitted;
  };

  CanvasHost.prototype.setDocument = function (doc) {
    this.mode = doc.mode || this.mode;
    this.unit = doc.unit || this.unit;
    this.canvas = doc.canvas || this.canvas;
    this.widgets = clone(doc.widgets || []);
    this.safeArea = doc.safeArea || this.safeArea;
    this.selectedId = this.widgets[0] ? this.widgets[0].id : null;
    this.history = { undo: [], redo: [], base: clone(this.widgets) };
    this.render();
    this.onSelect(this.selected());
    this._status('Saved');
  };

  CanvasHost.prototype._fitBoard = function (board) {
    const stage = this.stage;
    const cw = Math.max(1, num(this.canvas.width, 100));
    const ch = Math.max(1, num(this.canvas.height, 100));
    const aspect = cw / ch;
    const stageW = Math.max(120, (stage && stage.clientWidth) || 640);
    const stageH = Math.max(120, (stage && stage.clientHeight) || 480);
    let width;
    let height;
    if (this.mode === 'label') {
      // Match the earlier label maker: scale printable dots, prefer ~520px
      // width, and let the stage scroll for tall die-cut stock such as DK-1201.
      const scale = Math.min(2, Math.max(0.4, Math.min(520 / cw, Math.max(240, stageW - 16) / cw)));
      this.dotScale = scale;
      width = cw * scale;
      height = ch * scale;
    } else {
      const maxW = Math.max(120, stageW - 8);
      const maxH = Math.max(120, Math.min(stageH - 8, Math.min(window.innerHeight * 0.68, 760)));
      if (maxW / maxH > aspect) {
        height = maxH;
        width = height * aspect;
      } else {
        width = maxW;
        height = width / aspect;
      }
    }
    board.style.width = Math.round(width) + 'px';
    board.style.height = Math.round(height) + 'px';
    board.style.aspectRatio = String(aspect);
  };

  CanvasHost.prototype.getWidgets = function () { return clone(this.widgets); };

  CanvasHost.prototype.selected = function () {
    return this.widgets.find((w) => w.id === this.selectedId) || null;
  };

  CanvasHost.prototype._pushHistory = function () {
    if (this.history.base) this.history.undo.push(this.history.base);
    if (this.history.undo.length > 100) this.history.undo.shift();
    this.history.base = clone(this.widgets);
    this.history.redo = [];
    this._status('Unsaved changes');
  };

  CanvasHost.prototype.undo = function () {
    if (!this.history.undo.length) return;
    this.history.redo.push(clone(this.widgets));
    this.widgets = this.history.undo.pop();
    this.history.base = clone(this.widgets);
    this.render();
    this.onChange(this.getWidgets());
  };

  CanvasHost.prototype.redo = function () {
    if (!this.history.redo.length) return;
    this.history.undo.push(clone(this.widgets));
    this.widgets = this.history.redo.pop();
    this.history.base = clone(this.widgets);
    this.render();
    this.onChange(this.getWidgets());
  };

  CanvasHost.prototype._status = function (text) {
    if (this.statusEl) this.statusEl.textContent = text;
  };

  CanvasHost.prototype.markSaved = function () { this._status('Saved'); };

  CanvasHost.prototype.addWidget = function (widget) {
    this._pushHistory();
    this._fitCodeWidget(widget, true);
    this.widgets.push(widget);
    this.selectedId = widget.id;
    this.render();
    this.onChange(this.getWidgets());
    this.onSelect(this.selected());
  };

  CanvasHost.prototype.deleteSelected = function () {
    if (!this.selectedId) return;
    this._pushHistory();
    this.widgets = this.widgets.filter((w) => w.id !== this.selectedId);
    this.selectedId = this.widgets[0] ? this.widgets[0].id : null;
    this.render();
    this.onChange(this.getWidgets());
    this.onSelect(this.selected());
  };

  CanvasHost.prototype.duplicateSelected = function () {
    const src = this.selected();
    if (!src) return;
    const copy = clone(src);
    copy.id = 'w-' + Date.now().toString(36) + Math.random().toString(36).slice(2, 6);
    copy.x = Math.min(100 - copy.w, num(copy.x, 0) + 2);
    copy.y = Math.min(100 - copy.h, num(copy.y, 0) + 2);
    copy.z = Math.max(0, ...this.widgets.map((w) => num(w.z, 0))) + 1;
    this.addWidget(copy);
  };

  CanvasHost.prototype.bring = function (dir) {
    const w = this.selected();
    if (!w) return;
    this._pushHistory();
    const zs = this.widgets.map((item) => num(item.z, 0));
    w.z = dir === 'front' ? Math.max(...zs) + 1 : Math.min(...zs) - 1;
    this.render();
    this.onChange(this.getWidgets());
  };

  CanvasHost.prototype.align = function (edge) {
    const w = this.selected();
    if (!w) return;
    this._pushHistory();
    if (edge === 'left') w.x = 0;
    if (edge === 'right') w.x = 100 - w.w;
    if (edge === 'top') w.y = 0;
    if (edge === 'bottom') w.y = 100 - w.h;
    if (edge === 'hcenter') w.x = (100 - w.w) / 2;
    if (edge === 'vcenter') w.y = (100 - w.h) / 2;
    this.render();
    this.onChange(this.getWidgets());
  };

  CanvasHost.prototype.setGeometry = function (patch) {
    const w = this.selected();
    if (!w) return;
    this._pushHistory();
    ['x', 'y', 'w', 'h', 'z'].forEach((k) => { if (patch[k] != null) w[k] = Math.round(num(patch[k], w[k]) * 10) / 10; });
    if (this._isCodeWidget(w) && (patch.w != null || patch.h != null || patch.x != null || patch.y != null)) {
      const aspect = this._codeAspect(w);
      if (patch.w != null || patch.x != null) w.h = w.w / aspect;
      else if (patch.h != null) w.w = w.h * aspect;
      this._fitCodeWidget(w, true);
    }
    this._clamp(w);
    this.render();
    this.onChange(this.getWidgets());
  };

  CanvasHost.prototype._clamp = function (w) {
    w.w = Math.max(this.minSize, Math.min(100, num(w.w, 10)));
    w.h = Math.max(this.minSize, Math.min(100, num(w.h, 10)));
    const LM = root.LayoutModel;
    if (LM && LM.clampPosition) {
      const c = LM.clampPosition(w.x, w.y, w.w, w.h);
      w.x = c.x; w.y = c.y;
    } else {
      w.x = Math.max(0, Math.min(100 - w.w, num(w.x, 0)));
      w.y = Math.max(0, Math.min(100 - w.h, num(w.y, 0)));
    }
  };

  CanvasHost.prototype._snapMove = function (w, x, y) {
    if (!this.snap || !root.LayoutModel || !root.LayoutModel.snapPosition) return { x, y };
    const others = this.widgets.filter((o) => o.id !== w.id);
    return root.LayoutModel.snapPosition(x, y, w.w, w.h, others, 1.2, 1.2);
  };

  CanvasHost.prototype.render = function () {
    if (!this.stage) return;
    const self = this;
    this.stage.innerHTML = '';
    this.stage.classList.add('canvas-host-stage');
    this.stage.classList.toggle('canvas-host-stage-label', this.mode === 'label');
    const board = document.createElement('div');
    board.className = 'canvas-host-board' + (this.mode === 'hall_pass' ? ' canvas-host-board-panel' : '') + (this.mode === 'label' ? ' canvas-host-board-label' : '');
    this._fitBoard(board);
    if (this.safeArea) {
      const safe = document.createElement('div');
      safe.className = 'canvas-host-safe';
      safe.title = 'Safe printable area';
      board.appendChild(safe);
    }
    this.widgets.slice().sort((a, b) => num(a.z, 0) - num(b.z, 0)).forEach((widget) => {
      const node = document.createElement('div');
      node.className = 'canvas-host-widget' + (widget.id === self.selectedId ? ' selected' : '');
      node.dataset.id = widget.id;
      const shown = this._isCodeWidget(widget) ? this._fitCodeWidget(widget, false) : widget;
      node.style.left = shown.x + '%';
      node.style.top = shown.y + '%';
      node.style.width = shown.w + '%';
      node.style.height = shown.h + '%';
      node.style.zIndex = String(widget.z || 1);
      node.innerHTML = self.renderWidget ? self.renderWidget(widget) : ('<span>' + (widget.widget_type || widget.type || 'widget') + '</span>');
      if (widget.id === self.selectedId) {
        HANDLES.forEach((h) => {
          const handle = document.createElement('span');
          handle.className = 'canvas-host-handle ' + h;
          handle.dataset.handle = h;
          node.appendChild(handle);
        });
      }
      node.addEventListener('pointerdown', (e) => self._start(e, widget.id, e.target.dataset.handle || null));
      board.appendChild(node);
    });
    board.addEventListener('pointerdown', (e) => {
      if (e.target === board) { self.selectedId = null; self.render(); self.onSelect(null); }
    });
    this.stage.appendChild(board);
    this._renderInspector();
  };

  CanvasHost.prototype._renderInspector = function () {
    if (!this.inspector) return;
    const schema = root.InspectorSchema;
    const same = this._inspectorSel === this.selectedId;
    const snap = same && schema && schema.captureUi ? schema.captureUi(this.inspector) : null;
    const w = this.selected();
    const shownGeom = w && this._isCodeWidget(w) ? this._fitCodeWidget(w, false) : w;
    const geom = w ? `
      <div class="canvas-host-geom">
        <label>X <input data-geom="x" type="number" step="0.1" value="${Number(shownGeom.x).toFixed(1)}"></label>
        <label>Y <input data-geom="y" type="number" step="0.1" value="${Number(shownGeom.y).toFixed(1)}"></label>
        <label>W <input data-geom="w" type="number" step="0.1" value="${Number(shownGeom.w).toFixed(1)}"></label>
        <label>H <input data-geom="h" type="number" step="0.1" value="${Number(shownGeom.h).toFixed(1)}"></label>
        <label>Z <input data-geom="z" type="number" step="1" value="${w.z || 0}"></label>
        <div class="canvas-host-actions">
          <button type="button" data-align="left">Left</button>
          <button type="button" data-align="hcenter">Center</button>
          <button type="button" data-align="right">Right</button>
          <button type="button" data-align="top">Top</button>
          <button type="button" data-align="vcenter">Middle</button>
          <button type="button" data-align="bottom">Bottom</button>
          <button type="button" data-front>Front</button>
          <button type="button" data-back>Back</button>
          <button type="button" data-dup>Duplicate</button>
          <button type="button" data-del>Delete</button>
        </div>
      </div>` : '<p class="tpl-field-help">Select a widget on the canvas.</p>';
    const extra = this.inspector.querySelector('[data-mode-inspector]');
    const extraHtml = extra ? extra.outerHTML : '';
    this.inspector.innerHTML = geom + extraHtml;
    const self = this;
    this.inspector.querySelectorAll('[data-geom]').forEach((input) => {
      input.onchange = () => self.setGeometry({ [input.dataset.geom]: input.value });
    });
    this.inspector.querySelectorAll('[data-align]').forEach((btn) => { btn.onclick = () => self.align(btn.dataset.align); });
    const front = this.inspector.querySelector('[data-front]'); if (front) front.onclick = () => self.bring('front');
    const back = this.inspector.querySelector('[data-back]'); if (back) back.onclick = () => self.bring('back');
    const dup = this.inspector.querySelector('[data-dup]'); if (dup) dup.onclick = () => self.duplicateSelected();
    const del = this.inspector.querySelector('[data-del]'); if (del) del.onclick = () => self.deleteSelected();
    this._inspectorSel = this.selectedId;
    if (snap && schema && schema.restoreUi) schema.restoreUi(this.inspector, snap);
  };

  CanvasHost.prototype._start = function (e, id, handle) {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    const w = this.widgets.find((item) => item.id === id);
    if (!w) return;
    this.selectedId = id;
    this.onSelect(w);
    const board = this.stage.querySelector('.canvas-host-board');
    const rect = board.getBoundingClientRect();
    const shown = this._isCodeWidget(w) ? this._fitCodeWidget(w, false) : w;
    this._drag = { id, handle, ox: e.clientX, oy: e.clientY, sx: shown.x, sy: shown.y, sw: shown.w, sh: shown.h, rect, moved: false };
    const move = (ev) => this._move(ev);
    const up = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      if (this._drag && this._drag.moved) {
        this._pushHistory();
        this.onChange(this.getWidgets());
      }
      this._drag = null;
      this.render();
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
    this.render();
  };

  CanvasHost.prototype._move = function (ev) {
    const d = this._drag;
    if (!d) return;
    const w = this.widgets.find((item) => item.id === d.id);
    if (!w) return;
    const dx = ((ev.clientX - d.ox) / d.rect.width) * 100;
    const dy = ((ev.clientY - d.oy) / d.rect.height) * 100;
    if (Math.abs(dx) + Math.abs(dy) > 0.2) d.moved = true;
    if (d.moved && this._isCodeWidget(w)) this._fitCodeWidget(w, true);
    if (!d.handle) {
      const snapped = this._snapMove(w, d.sx + dx, d.sy + dy);
      w.x = snapped.x; w.y = snapped.y;
    } else if (this._isCodeWidget(w) && root.ScreentraCodeDraw) {
      const next = root.ScreentraCodeDraw.resizeLocked(
        { x: d.sx, y: d.sy, w: d.sw, h: d.sh },
        d.handle, dx, dy, this._codeAspect(w),
        { canvas: this.canvas, unit: this.unit === 'percent' ? 'percent' : 'canvas', minW: this.minSize, minH: this.minSize }
      );
      w.x = next.x; w.y = next.y; w.w = next.w; w.h = next.h;
    } else {
      let x = d.sx, y = d.sy, ww = d.sw, hh = d.sh;
      if (d.handle.includes('e')) ww = d.sw + dx;
      if (d.handle.includes('s')) hh = d.sh + dy;
      if (d.handle.includes('w')) { ww = d.sw - dx; x = d.sx + dx; }
      if (d.handle.includes('n')) { hh = d.sh - dy; y = d.sy + dy; }
      w.x = x; w.y = y; w.w = ww; w.h = hh;
    }
    this._clamp(w);
    if (this._isCodeWidget(w)) this._fitCodeWidget(w, true);
    const node = this.stage.querySelector('.canvas-host-widget[data-id="' + w.id + '"]');
    if (node) {
      node.style.left = w.x + '%'; node.style.top = w.y + '%';
      node.style.width = w.w + '%'; node.style.height = w.h + '%';
    }
  };

  CanvasHost.prototype._onKey = function (e) {
    if (!this.stage || !document.body.contains(this.stage)) return;
    const tag = (e.target && e.target.tagName) || '';
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'z') { e.preventDefault(); if (e.shiftKey) this.redo(); else this.undo(); return; }
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'y') { e.preventDefault(); this.redo(); return; }
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'd') { e.preventDefault(); this.duplicateSelected(); return; }
    if (e.key === 'Delete' || e.key === 'Backspace') { e.preventDefault(); this.deleteSelected(); return; }
    const w = this.selected();
    if (!w) return;
    const step = e.shiftKey ? 2 : 0.5;
    if (e.key === 'ArrowLeft') { e.preventDefault(); this.setGeometry({ x: w.x - step }); }
    if (e.key === 'ArrowRight') { e.preventDefault(); this.setGeometry({ x: w.x + step }); }
    if (e.key === 'ArrowUp') { e.preventDefault(); this.setGeometry({ y: w.y - step }); }
    if (e.key === 'ArrowDown') { e.preventDefault(); this.setGeometry({ y: w.y + step }); }
  };

  root.CanvasHost = CanvasHost;
})(window);
