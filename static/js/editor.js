// Unified Editor: all layouts in one UI.
// A layout with `interactive: true` collects widget submissions on the player runtime.
// The editor is identical for both — the flag is the only difference.

const MAX_EDITOR_CALENDAR_BYTES = 4 * 1024 * 1024;

async function readEditorResponseTextBounded(response, maximumBytes) {
  if (!response.body || typeof response.body.getReader !== 'function') {
    throw new Error('response body streaming is unavailable');
  }
  const reader = response.body.getReader();
  const chunks = [];
  let total = 0;
  try {
    while (true) {
      const result = await reader.read();
      if (result.done) break;
      total += result.value.byteLength;
      if (total > maximumBytes) {
        await reader.cancel();
        throw new Error('response exceeds its size limit');
      }
      chunks.push(result.value);
    }
    const bytes = new Uint8Array(total);
    let offset = 0;
    for (const chunk of chunks) {
      bytes.set(chunk, offset);
      offset += chunk.byteLength;
    }
    return new TextDecoder().decode(bytes);
  } finally {
    reader.releaseLock();
  }
}

async function readEditorJsonBounded(response, maximumBytes = MAX_EDITOR_CALENDAR_BYTES) {
  return JSON.parse(await readEditorResponseTextBounded(response, maximumBytes));
}

const Editor = {
  // State
  layouts: [],
  layoutSets: [],
  folders: [],
  browserFolderId: null,
  browserSearch: '',
  currentLayoutId: null,
  selectedWidgetId: null,
  presetCache: {},          // widget_type -> [{id, name, props_json, is_builtin}]
  addonWidgetTypes: [],      // enabled declarative addon registrations
  presetCacheAt: 0,
  dragState: null,
  resizeState: null,
  rotationState: null,
  keyboardPreview: 'closed',
  previewResolution: '1080p',
  _lookPreview: '',

  // Simple widget types: use hardcoded defaults from makeLayoutWidget().
  // Widget Templates (presets) are not allowed for these — the API rejects
  // them and the editor ignores any preset rows that may have been written
  // before this restriction was added. Keep in sync with RESTRICTED_PRESET_TYPES
  // in src/api.rs.
  // Simple widget types: use hardcoded defaults from makeLayoutWidget().
  // Widget Templates (presets) are not allowed for these - the API rejects
  // them and the editor ignores any preset rows that may have been written
  // before this restriction was added. Keep in sync with
  // RESTRICTED_PRESET_TYPES in src/api.rs.
  //
  // Note: "embed" is NOT in this list. The editor used to expose the
  // Embed widget under the type "embed" but persists it to the server
  // as "webpage" (see renderLayoutWidgetProps: apiType = w.type === 'embed' ? 'webpage' : w.type).
  // Templates therefore use "webpage" as their widget_type, and the
  // Widget Templates editor's dropdown offers "webpage" (not "embed").
  // RSS / Atom feeds are an Embed type (`webpage` + `web_type: rss`),
  // so converted News templates stay available as webpage presets.
  RESTRICTED_PRESET_TYPES: new Set([
    'text', 'image', 'video', 'clock', 'date', 'datetime',
    'countdown',
  ]),
  paneMode: null,  // restored from localStorage in init()

  _ixDataPaneOpen() {
    return this.paneMode === 'data' || this.paneMode === 'layout';
  },
  _savePromise: Promise.resolve(),
  _publishBusy: false,
  _fetchEpoch: 0,
  _layoutLoadEpoch: 0,
  _layoutLoadId: null,
  _layoutLoadPromise: null,
  _layoutLoadReadyId: null,

  init() {
    this.cacheEls();
    if (!this.el.page) return;
    // Restore the previously selected Properties-panel pane from localStorage.
    try {
      const saved = localStorage.getItem('signage.editorPaneMode');
      // The old "Integrations" entry is gone; send-to settings live under "Send data to".
      if (saved && saved !== 'integrations') this.paneMode = saved;
    } catch (e) {}

    this.bind();
    if (!this._keyboardShortcutsBound) {
      this._keyboardShortcutsBound = true;
      document.addEventListener('keydown', e => this.handleKeyboardShortcut(e));
      document.getElementById('btn-editor-undo')?.addEventListener('click', () => this.undo());
      document.getElementById('btn-editor-redo')?.addEventListener('click', () => this.redo());
    }

    // Snap & Grid options — runs after bind() so Editor._tplSnapGrid is initialized
    (() => {
        const btn = document.getElementById('btn-snap-options');
        const panel = document.getElementById('snap-options-panel');
        if (!btn || !panel) return;

        let snapSettings = { enabled: true, visible: true, size: 10, snap_size: 10 };
        try { snapSettings = Object.assign(snapSettings, JSON.parse(localStorage.getItem('signage.snapSettings') || 'null')); } catch(e) {}

        if (window.Editor && !Editor._tplSnapGrid) {
            Editor._tplSnapGrid = Object.assign({ enabled: true, visible: true, size: 10, snap_size: 10 }, snapSettings);
        }

        const snapEnabled = document.getElementById('snap-enabled');
        const snapVisible = document.getElementById('snap-visible');
        const snapGridSize = document.getElementById('snap-grid-size');
        const snapSnapSize = document.getElementById('snap-snap-size');
        if (snapEnabled) snapEnabled.checked = snapSettings.enabled !== false;
        if (snapVisible) snapVisible.checked = snapSettings.visible !== false;
        if (snapGridSize) snapGridSize.value = snapSettings.size || 10;
        if (snapSnapSize) snapSnapSize.value = snapSettings.snap_size || snapSettings.size || 10;

        const applySettings = () => {
            const enabled = snapEnabled ? snapEnabled.checked : true;
            const visible = snapVisible ? snapVisible.checked : true;
            const size = Math.max(2, Math.min(100, parseInt(snapGridSize?.value) || 10));
            const snap_size = Math.max(1, Math.min(100, parseInt(snapSnapSize?.value) || size));
            const settings = { enabled, visible, size, snap_size };
            try { localStorage.setItem('signage.snapSettings', JSON.stringify(settings)); } catch(e) {}
            if (window.Editor && Editor._tplSnapGrid) {
                Object.assign(Editor._tplSnapGrid, settings);
                Editor.renderCanvas();
            }
        };

        if (snapEnabled) snapEnabled.addEventListener('change', applySettings);
        if (snapVisible) snapVisible.addEventListener('change', applySettings);
        if (snapGridSize) snapGridSize.addEventListener('input', applySettings);
        if (snapSnapSize) snapSnapSize.addEventListener('input', applySettings);

        btn.addEventListener('click', (e) => {
            e.stopPropagation();
            const isOpen = panel.style.display !== 'none';
            panel.style.display = isOpen ? 'none' : 'block';
            if (!isOpen) applySettings();
        });

        document.addEventListener('click', (e) => {
            if (!panel.contains(e.target) && !btn.contains(e.target)) {
                panel.style.display = 'none';
            }
        });
    })();

    window.addEventListener('pagehide', () => {
      if (this._previewWindow && !this._previewWindow.closed) this._previewWindow.close();
      this._previewWindow = null;
    }, { once: true });
    this.renderPalette();
    if (this._clockTimer) clearInterval(this._clockTimer);
    this._clockTimer = setInterval(() => this._refreshEditorClocks(), 1000);
    this.fetchAll();
  },

  cacheEls() {
    this.el = {
      page: document.getElementById('page-editor'),
      // Sidebar
      layoutSelect: document.getElementById('layout-select'),
      layoutBrowser: document.getElementById('layout-browser'),
      layoutBrowserButton: document.getElementById('layout-browser-button'),
      layoutBrowserPanel: document.getElementById('layout-browser-panel'),
      layoutBrowserCurrent: document.getElementById('layout-browser-current'),
      layoutBrowserSearch: document.getElementById('layout-browser-search'),
      layoutBrowserBreadcrumb: document.getElementById('layout-browser-breadcrumb'),
      layoutBrowserList: document.getElementById('layout-browser-list'),
      layoutBrowserNew: document.getElementById('layout-browser-new'),
      layoutBrowserNewFolder: document.getElementById('layout-browser-new-folder'),
      // Buttons
      assignLayoutBtn: document.getElementById('btn-assign-layout'),
      saveBtn: document.getElementById('btn-editor-save'),
      publishBtn: document.getElementById('btn-editor-publish'),
      withdrawApprovalBtn: document.getElementById('btn-editor-withdraw-approval'),
      publishStatus: document.getElementById('editor-publish-status'),
      approvalStatus: document.getElementById('editor-approval-status'),
      deleteBtn: document.getElementById('btn-editor-delete'),
      previewBtn: document.getElementById('btn-editor-preview'),
      exportBtn: document.getElementById('btn-editor-export'),
      // Canvas
      canvas: document.getElementById('interactive-canvas'),
      canvasInfo: document.getElementById('interactive-canvas-info'),
      // Props
      props: document.getElementById('interactive-props-content'),
      // Palette
      palette: document.getElementById('interactive-widget-palette'),
      // widgetMode is rendered dynamically inside palette; read from DOM each time
    };
  },

  bind() {
    const E = this.el;
    if (!E.layoutSelect) return;

    if (E.layoutBrowserButton) {
      E.layoutBrowserButton.onclick = (e) => {
        e.stopPropagation();
        const open = E.layoutBrowserPanel.style.display !== 'none';
        E.layoutBrowserPanel.style.display = open ? 'none' : 'block';
        if (!open) this.renderLayoutBrowser();
      };
      E.layoutBrowserNew.onclick = () => this.createLayout();
      E.layoutBrowserNewFolder.onclick = () => this.createLayoutFolder();
      E.layoutBrowserSearch.oninput = e => {
        this.browserSearch = e.target.value || '';
        this.renderLayoutBrowser();
      };
      // Enter opens the first match; the sort choice is remembered.
      E.layoutBrowserSearch.onkeydown = e => {
        if (e.key !== 'Enter') return;
        const first = E.layoutBrowserList?.querySelector('[data-layout-open]');
        if (first) { e.preventDefault(); first.click(); }
      };
      const sortSel = document.getElementById('layout-browser-sort');
      if (sortSel) {
        try { this.browserSort = localStorage.getItem('signage.layoutBrowserSort') || 'updated'; } catch (_e) { this.browserSort = 'updated'; }
        sortSel.value = this.browserSort === 'name' ? 'name' : 'updated';
        sortSel.onchange = () => {
          this.browserSort = sortSel.value;
          try { localStorage.setItem('signage.layoutBrowserSort', sortSel.value); } catch (_e) {}
          this.renderLayoutBrowser();
        };
      }
      const importBtn = document.getElementById('layout-browser-import');
      const importFile = document.getElementById('layout-browser-import-file');
      if (importBtn && importFile) {
        importBtn.onclick = e => { e.stopPropagation(); importFile.value = ''; importFile.click(); };
        importFile.onchange = () => { const file = importFile.files?.[0]; if (file) this.importLayoutsFromFile(file); };
      }
      document.addEventListener('click', e => {
        const insideBrowser = e.composedPath
          ? e.composedPath().includes(E.layoutBrowser)
          : E.layoutBrowser.contains(e.target);
        if (E.layoutBrowserPanel.style.display !== 'none' && !insideBrowser) {
          E.layoutBrowserPanel.style.display = 'none';
        }
      });
    }

    E.layoutSelect.onchange = () => {
      const v = E.layoutSelect.value || '';
      if (v.startsWith('layout:')) this.switchToLayout(v.slice(7));
      else if (v) this.switchToLayout(v);
    };
    E.saveBtn.onclick = () => this.saveCurrent({ silent: false }).catch(error => alert(error.message));
    const saveAsTpl = document.getElementById('btn-editor-save-as-template');
    if (saveAsTpl) saveAsTpl.onclick = () => this.saveCurrentAsTemplate();
    if (E.publishBtn) E.publishBtn.onclick = () => this.publishCurrent();
    if (E.withdrawApprovalBtn) E.withdrawApprovalBtn.onclick = () => this.withdrawCurrentApproval();
    E.previewBtn.onclick = () => this.openPreview();
    E.exportBtn.onclick = () => this.exportAll();

    if (E.assignLayoutBtn) {
        E.assignLayoutBtn.onclick = (e) => {
            e.stopPropagation();
            const panel = document.getElementById('assign-dropdown-panel');
            document.querySelectorAll('.assign-dropdown-visible').forEach(p => { if (p !== panel) { p.style.display = 'none'; p.classList.remove('assign-dropdown-visible'); } });
            if (!panel) return;
            const isOpen = panel.style.display !== 'none';
            panel.style.display = isOpen ? 'none' : 'block';
            if (!isOpen) panel.classList.add('assign-dropdown-visible');
            if (!isOpen) {
                const layoutId = document.getElementById('layout-select')?.value;
                const layoutNameVal = document.getElementById('layout-browser-current')?.textContent?.trim();
                const nameEl = document.getElementById('assign-layout-name');
                if (nameEl) nameEl.textContent = layoutNameVal || layoutId || '—';
                const clientSel = document.getElementById('assign-client');
                const displaySel = document.getElementById('assign-display');
                const assignDo = document.getElementById('assign-do');
                const displayHint = document.getElementById('assign-display-hint');
                if (clientSel) {
                    if (!clientSel.dataset.handlersBound) {
                        clientSel.dataset.handlersBound = '1';
                    clientSel.onchange = async () => {
                        displaySel.disabled = true;
                        displaySel.innerHTML = '<option value="">— Select a display —</option>';
                        if (assignDo) assignDo.disabled = true;
                        const hint = document.getElementById('assign-display-hint');
                        if (hint) { hint.textContent = 'Loading...'; hint.style.color = ''; }
                        const clientId = clientSel.value;
                        if (!clientId) { if (hint) hint.textContent = 'Choose a device first'; return; }
                        try {
                            const displays = await API.getClientDisplays(clientId);
                            displaySel.replaceChildren(new Option('— Select a display —', ''));
                            displays.forEach((d, i) => {
                                const active = d.status === 'active' || d.status === 'online' || d.assigned_layout_id;
                                const label = d.label || d.name || `Display ${i}`;
                                const option = new Option(`${active ? '●' : '●'} ${label} — ${d.status || 'unknown'}`, String(d.display_index == null ? i : d.display_index));
                                option.dataset.active = String(!!active);
                                displaySel.appendChild(option);
                            });
                            displaySel.disabled = false;
                            if (hint) { hint.textContent = `${displays.length} display(s) found`; hint.style.color = displays.length ? '#3fb950' : '#f85149'; }
                        } catch(e) { if (hint) { hint.textContent = 'Failed to load'; hint.style.color = '#f85149'; } }
                    };
                    displaySel.onchange = () => { if (assignDo) assignDo.disabled = !displaySel.value; };
                    }
                    const selectedClientId = clientSel.value;
                    ;(async () => {
                        try {
                            const clients = await API.getClients();
                            clientSel.replaceChildren(new Option('— Select a device —', ''));
                            for (const client of clients) {
                                const option = new Option(`${client.name || client.id} (${client.status || 'unknown'})`, client.id);
                                clientSel.appendChild(option);
                            }
                            if (clients.length === 0) clientSel.replaceChildren(new Option('No devices', ''));
                            if (selectedClientId && clients.some(client => String(client.id) === selectedClientId)) {
                                clientSel.value = selectedClientId;
                            } else {
                                displaySel.replaceChildren(new Option('— Select a display —', ''));
                                displaySel.disabled = true;
                                if (assignDo) assignDo.disabled = true;
                                if (displayHint) displayHint.textContent = 'Choose a device first';
                            }
                        } catch(e) { clientSel.innerHTML = '<option value="">Failed to load</option>'; }
                    })();
                }
            }
        };
    }

    document.addEventListener('click', (e) => {
        const panel = document.getElementById('assign-dropdown-panel');
        const btn = document.getElementById('btn-assign-layout');
        if (panel && !panel.contains(e.target) && !btn.contains(e.target)) {
            panel.style.display = 'none';
            panel.classList.remove('assign-dropdown-visible');
        }
    });

    document.getElementById('assign-do')?.addEventListener('click', async () => {
        const layoutSelectValue = document.getElementById('layout-select')?.value || '';
        const layoutId = layoutSelectValue.startsWith('layout:') ? layoutSelectValue.slice(7) : layoutSelectValue;
        const clientId = document.getElementById('assign-client')?.value;
        const displayIdx = parseInt(document.getElementById('assign-display')?.value);
        const assignDo = document.getElementById('assign-do');
        const statusDiv = document.getElementById('assign-status');
        if (!clientId || isNaN(displayIdx)) return;
        if (assignDo) { assignDo.disabled = true; assignDo.textContent = 'Assigning...'; }
        if (statusDiv) statusDiv.style.display = 'none';
        try {
            await API.assignClientDisplayLayout(clientId, displayIdx, layoutId);
            if (statusDiv) {
                statusDiv.textContent = '✓ Layout assigned';
                statusDiv.style.color = '#3fb950';
                statusDiv.style.background = 'rgba(63,185,80,0.1)';
                statusDiv.style.display = 'block';
            }
            if (assignDo) assignDo.textContent = 'Assigned!';
            setTimeout(() => {
                const panel = document.getElementById('assign-dropdown-panel');
                if (panel) { panel.style.display = 'none'; panel.classList.remove('assign-dropdown-visible'); }
                if (assignDo) { assignDo.disabled = false; assignDo.textContent = 'Assign'; }
            }, 1500);
        } catch(e) {
            if (statusDiv) {
                statusDiv.textContent = '✗ ' + e.message;
                statusDiv.style.color = '#f85149';
                statusDiv.style.background = 'rgba(248,81,73,0.1)';
                statusDiv.style.display = 'block';
            }
            if (assignDo) { assignDo.disabled = false; assignDo.textContent = 'Assign'; }
        }
    });

    document.getElementById('assign-cancel')?.addEventListener('click', () => {
        const panel = document.getElementById('assign-dropdown-panel');
        if (panel) { panel.style.display = 'none'; panel.classList.remove('assign-dropdown-visible'); }
    });

    E.canvas.onclick = e => {
      if (e.target === E.canvas) {
        this.selectedWidgetId = null;
        this.selectedWidgetIds = [];
        this.selectedWidget = null;
        if (this.ixCloseDataLinkPopover) this.ixCloseDataLinkPopover();
        this._syncSelectionClasses();
        this._syncKeyboardPreviewForSelection();
        this.renderProps();
      }
    };
    E.canvas.ondragover = e => { e.preventDefault(); E.canvas.classList.add('drop-target'); };
    E.canvas.ondragleave = () => E.canvas.classList.remove('drop-target');
    E.canvas.ondrop = e => {
      e.preventDefault();
      E.canvas.classList.remove('drop-target');
      const t = e.dataTransfer.getData('interactive-widget-type');
      if (t) this.addWidget(t, e.offsetX, e.offsetY);
    };

    // Global handlers: click outside the context menu closes it, Escape closes it.
    this._onDocClickForMenu = e => {
      const menu = document.querySelector('.interactive-context-menu');
      if (!menu) return;
      if (menu.contains(e.target)) return;
      this.closeContextMenu();
    };
    this._onDocKeyForMenu = e => {
      if (e.key === 'Escape') this.closeContextMenu();
    };
    document.addEventListener('mousedown', this._onDocClickForMenu);
    document.addEventListener('keydown', this._onDocKeyForMenu);

    // Palette drag
    E.palette.querySelectorAll('.interactive-palette-item').forEach(i => {
      i.draggable = true;
      i.ondragstart = e => e.dataTransfer.setData('interactive-widget-type', i.dataset.type);
      i.onclick = () => this.addWidget(i.dataset.type);
    });

    // Normal/Interactive mode switcher (delegated via palette -- widgetMode is dynamic)
    document.addEventListener('change', e => {
      if (e.target && e.target.id === 'interactive-widget-mode') this.renderPalette();
    });
  },

  handleKeyboardShortcut(e) {
    const canvas = this.el.canvas;
    if (!canvas || canvas.offsetParent === null || !canvas.getClientRects().length) return;
    if (e.key === 'Escape' && this.ixCloseDataLinkPopover && document.querySelector('.ix-data-popover')) {
      e.preventDefault();
      this.ixCloseDataLinkPopover();
      return;
    }
    const target = e.target;
    if (this._ixDataPopover && target?.closest?.('.ix-data-popover')) return;
    if (target?.isContentEditable || target?.closest?.('input, textarea, select, [contenteditable="true"]')) return;
    if ([...document.querySelectorAll('dialog[open], .modal-overlay, .account-popup-overlay')].some(overlay => !overlay.hidden && (overlay.offsetParent !== null || getComputedStyle(overlay).display !== 'none'))) return;
    const command = e.ctrlKey || e.metaKey;
    const key = String(e.key || '').toLowerCase();
    if (command && !e.altKey && (key === '0' || e.code === 'Numpad0' || e.code === 'Digit0')) {
      e.preventDefault();
      this.resetZoomToFit();
      return;
    }
    if (command && !e.altKey && (key === '=' || key === '+' || e.code === 'NumpadAdd' || e.code === 'Equal')) {
      e.preventDefault();
      this.setCanvasZoom('in', { anchor: 'center' });
      return;
    }
    if (command && !e.altKey && (key === '-' || key === '_' || e.code === 'NumpadSubtract' || e.code === 'Minus')) {
      e.preventDefault();
      this.setCanvasZoom('out', { anchor: 'center' });
      return;
    }
    if (command && !e.altKey && ((key === 'z' && e.shiftKey) || (key === 'y' && !e.shiftKey))) {
      e.preventDefault();
      this.redo();
      return;
    }
    if (command && !e.altKey && key === 'z') {
      e.preventDefault();
      this.undo();
      return;
    }
    if (command && e.key.toLowerCase() === 's') {
      e.preventDefault();
      this.saveCurrent({ silent: false }).catch(error => alert(error.message));
      return;
    }
    if (command && e.key.toLowerCase() === 'd') {
      e.preventDefault();
      this.duplicateSelectedWidget();
      return;
    }
    if (e.key === 'Delete') {
      if (this.selectedWidgetId) this.deleteSelectedWidget();
      return;
    }
    if (command && key === 'a' && this.currentLayout?.widgets?.length) {
      e.preventDefault();
      this.selectedWidgetIds = this.currentLayout.widgets.map(w => w.id);
      this.selectedWidgetId = this.selectedWidgetIds[this.selectedWidgetIds.length - 1];
      this.selectedWidget = this.currentLayout.widgets.find(w => w.id === this.selectedWidgetId) || null;
      this.paneMode = 'widget';
      this.renderCanvas();
      this.renderProps();
      return;
    }
    if (!command && !e.altKey && key === 'k' && this._keyboardWidgets().length) {
      e.preventDefault();
      this._toggleKeyboardPreviewManual();
      return;
    }
    if (e.key === 'Escape' && this.selectedWidgetId && !document.querySelector('.interactive-context-menu')) {
      this.selectedWidgetId = null;
      this.selectedWidgetIds = [];
      this.selectedWidget = null;
      this._syncKeyboardPreviewForSelection();
      this.renderCanvas();
      this.renderProps();
      return;
    }
    const directions = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] };
    const direction = directions[e.key];
    if (!direction || !this.selectedWidgetId || command || e.altKey) return;
    const selected = this._selectionIds().map(id => this.currentLayout?.widgets?.find(item => item.id === id)).filter(Boolean);
    const rect = this.el.canvas?.getBoundingClientRect();
    if (!selected.length || !rect?.width || !rect?.height) return;
    e.preventDefault();
    const step = e.shiftKey ? 10 : 1;
    let ddx = direction[0] * step / rect.width * 100;
    let ddy = direction[1] * step / rect.height * 100;
    ddx = Math.max(-Math.min(...selected.map(w => w.x)), Math.min(100 - Math.max(...selected.map(w => w.x + w.w)), ddx));
    ddy = Math.max(-Math.min(...selected.map(w => w.y)), Math.min(100 - Math.max(...selected.map(w => w.y + w.h)), ddy));
    for (const widget of selected) { widget.x += ddx; widget.y += ddy; }
    this.saveCurrent();
    this.renderCanvas();
    this.renderProps();
  },

  refresh() {
    // Authentication can complete after Editor.init() has already attempted
    // its first API load. Re-run the complete load after sign-in so the layout
    // selector is not left with the unauthenticated empty result.
    return this.fetchAll();
  },

  async fetchAll() {
    const epoch = ++this._fetchEpoch;
    await Promise.all([this.fetchLayouts(epoch), this.fetchFolders(epoch), this.fetchLayoutSets(epoch), this.fetchPresets(false, epoch), this.fetchAddonWidgetTypes(epoch)]);
    if (epoch !== this._fetchEpoch) return;
    // Refresh palette so the per-type preset selectors show up.
    if (this.el && this.el.palette) this.renderPalette();
    // Listen for template changes from the Widget Templates page so cache stays fresh.
    if (!this._presetChangeWired) {
      this._presetChangeWired = true;
      window.addEventListener('widget-templates-changed', () => {
        this.presetCache = {};
        this.presetCacheAt = 0;
        this.fetchPresets(true).then(() => this.renderPalette());
      });
    }
    // Auto-select a signage layout if nothing usable is selected. Label
    // templates live in the same table and must never open in this editor.
    this._restoreEditorLayoutSelection();
    this.renderSidebar();
    this.renderCanvas();
    this.renderProps();
    this._scheduleZoomSync();
  },

  async fetchLayouts(epoch = this._fetchEpoch) {
    try {
      const layouts = await API.getLayouts();
      if (epoch !== this._fetchEpoch) return;
      this.layouts = (Array.isArray(layouts) ? layouts : [])
        .map(l => this._normalizeLayout(l))
        .filter(l => !this._isLabelLayout(l));
      if (typeof this.refreshApprovalUi === 'function') this.refreshApprovalUi();
    } catch (e) { console.warn(e); this.layouts = []; }
  },

  async fetchFolders(epoch = this._fetchEpoch) {
    try {
      const folders = await API.getLayoutFolders();
      if (epoch !== this._fetchEpoch) return;
      this.folders = Array.isArray(folders) ? folders : [];
    } catch (e) {
      console.warn('fetchFolders error', e);
      this.folders = [];
    }
  },

  async fetchLayoutSets(epoch = this._fetchEpoch) {
    try {
      const summaries = await API.getLayoutSets();
      if (epoch !== this._fetchEpoch) return;
      const fullSets = await Promise.all((Array.isArray(summaries) ? summaries : []).map(set => API.getLayoutSet(set.id).catch(() => null)));
      if (epoch !== this._fetchEpoch) return;
      this.layoutSets = fullSets.filter(Boolean);
    } catch (e) {
      console.warn('fetchLayoutSets error', e);
      this.layoutSets = [];
    }
  },

  _layoutRotationSet(layout) {
    if (!layout) return null;
    return (this.layoutSets || []).find(set => Array.isArray(set.items) && set.items.some(item => item.layout_id === layout.id)) || null;
  },

  _layoutRotationState(layout) {
    const set = this._layoutRotationSet(layout);
    if (set && Array.isArray(set.items) && set.items.length) {
      const entries = set.items.slice().sort((a, b) => Number(a.position || 0) - Number(b.position || 0));
      const containerId = entries[0].layout_id;
      return {
        set,
        containerId,
        entries,
        items: entries.slice(1).map(entry => ({ layout_id: entry.layout_id, duration: entry.interval_secs ?? null, publish_at: entry.publish_at || null, expires_at: entry.expires_at || null })),
      };
    }
    const legacyItems = Array.isArray(layout?.items) ? layout.items : [];
    return {
      set: null,
      containerId: layout?.id || null,
      entries: layout ? [{ layout_id: layout.id, position: 0, interval_secs: layout.duration || 15 }, ...legacyItems.map((item, index) => ({ layout_id: item.layout_id, position: index + 1, interval_secs: item.duration ?? null }))] : [],
      items: legacyItems.map(item => ({ layout_id: item.layout_id, duration: item.duration ?? null, publish_at: item.publish_at || null, expires_at: item.expires_at || null })),
    };
  },

  async _saveLayoutRotation(layout, state, settings = {}) {
    if (!layout) return null;
    const itemEntries = (state?.items || []).map((item, index) => ({
      layout_id: item.layout_id,
      position: index + 1,
      interval_secs: settings.timingMode === 'per_layout' && item.duration != null ? Math.max(1, Number(item.duration) || 1) : null,
      publish_at: item.publish_at || null,
      expires_at: item.expires_at || null,
    }));
    const containerEntry = (state?.entries || []).find(entry => entry.layout_id === (state?.containerId || layout.id)) || {};
    const entries = [{
      layout_id: state?.containerId || layout.id,
      position: 0,
      interval_secs: Math.max(1, Number(settings.duration || layout.duration || 15) || 15),
      publish_at: containerEntry.publish_at || layout.publish_at || null,
      expires_at: containerEntry.expires_at || layout.expires_at || null,
    }, ...itemEntries];
    const existingSet = state?.set || this._layoutRotationSet(layout);
    if (entries.length === 1) {
      if (existingSet) {
        await API.deleteLayoutSet(existingSet.id);
        this.layoutSets = (this.layoutSets || []).filter(set => set.id !== existingSet.id);
      }
      layout.page_type = 'single';
      layout.items = [];
      await this.saveCurrent({ silent: false });
      return null;
    }
    layout.page_type = 'set';
    layout.duration = Math.max(1, Number(settings.duration || layout.duration || 15) || 15);
    layout.shuffle = settings.shuffle == null ? !!layout.shuffle : !!settings.shuffle;
    layout.timing_mode = settings.timingMode || layout.timing_mode || 'global';
    layout.items = itemEntries.map(item => ({ layout_id: item.layout_id, duration: item.interval_secs, publish_at: item.publish_at || null, expires_at: item.expires_at || null }));
    await this.saveCurrent({ silent: false });
    let savedSet;
    if (!existingSet) {
      savedSet = await API.saveLayoutSet({
        id: '',
        name: `${layout.name || 'Layout'} rotation`,
        shuffle: !!layout.shuffle,
        dwell_secs: layout.duration,
        items: entries,
      });
    } else {
      await API.saveLayoutSet({ id: existingSet.id, name: existingSet.name, shuffle: !!layout.shuffle, dwell_secs: layout.duration });
      savedSet = await API.replaceLayoutSetEntries(existingSet.id, entries);
    }
    this.layoutSets = [...(this.layoutSets || []).filter(set => set.id !== savedSet.id), savedSet];
    return savedSet;
  },

  // Normalize a layout from the API. The backend serializes WidgetType as
  // `widget_type`, but the editor code historically reads `w.type` — alias
  // them so the type-keyed branches in renderLayoutWidget/Inner work.
  _normalizeLayout(l) {
    if (!l) return l;
    const widgets = Array.isArray(l.widgets) ? l.widgets : [];
    l.widgets = widgets.map(w => {
      if (w) {
        const serverType = w.type || w.widget_type;
        if (serverType) {
          const normalizedType = String(serverType).trim().toLowerCase();
          w.type = normalizedType === 'datetime' ? 'date' : (normalizedType === 'webpage' ? 'embed' : normalizedType);
        }
        if (window.ElementRegistry && ElementRegistry.convertNewsWidget) {
          const converted = ElementRegistry.convertNewsWidget(w);
          if ((converted.widget_type || converted.type) === 'webpage' && String(w.type || w.widget_type || '').toLowerCase() === 'news') {
            w.type = 'embed';
            w.widget_type = 'webpage';
            w.props = converted.props || w.props;
          }
        }
        if (w.type === 'data-table' || w.widget_type === 'data-table') {
          w.type = 'data-table-display';
          w.widget_type = 'data-table-display';
        }
        if (w.type === 'data-table-display') {
          w.props = w.props || {};
          if (w.props.display_only == null) w.props.display_only = w.props.editable !== true;
          if (w.props.display_only) w.props.editable = false;
        }
        if (window.ElementRegistry && ElementRegistry.convertCodeWidget) {
          const converted = ElementRegistry.convertCodeWidget(w);
          // convertCodeWidget copies every widget. Only QR/barcode/code
          // conversions may replace the editor type; otherwise a stored
          // widget_type such as webpage or datetime would clobber the
          // embed/date aliases the inspector and canvas read.
          if ((converted.widget_type || converted.type) === 'code') {
            w.type = 'code';
            w.widget_type = 'code';
            w.props = converted.props || w.props;
          }
        }
        if (window.ElementRegistry && ElementRegistry.convertLineWidget) {
          const rawLineType = w.widget_type || w.type;
          const converted = ElementRegistry.convertLineWidget(w);
          if (ElementRegistry.isLineType && ElementRegistry.isLineType(rawLineType)) {
            w.type = 'rectangle';
            w.widget_type = converted.widget_type || 'rectangle';
            w.props = converted.props || w.props;
          }
        }
        const editorType = this._editorWidgetType(w);
        if (editorType) w.type = editorType;
      }
      return w;
    });
    // One representation (percent geometry, props.content, explicit clock formats); see js/layout-model.js.
    if (window.LayoutModel) window.LayoutModel.normalizeLayout(l);
    return l;
  },

  async fetchPresets(force = false, epoch = this._fetchEpoch) {
    const now = Date.now();
    if (!force && this.presetCacheAt && (now - this.presetCacheAt) < 30000 && Object.keys(this.presetCache).length) {
      return this.presetCache;
    }
    // Two-pass load: listWidgetPresets returns metadata only (no props_json).
    // For each preset we fetch the full record so the palette has props to apply.
    try {
      const meta = await API.listWidgetPresets();
      if (epoch !== this._fetchEpoch) return this.presetCache;
      const full = [];
      for (const p of (meta || [])) {
        try {
          const f = await API.getWidgetPresetFull(p.id);
          full.push(f);
        } catch (e) {
          // Fall back to the metadata row so the selector still appears.
          full.push({ id: p.id, name: p.name, widget_type: p.widget_type, props_json: '{}', is_builtin: false });
        }
      }
      const byType = {};
      for (const p of full) {
        const t = (p.widget_type || '').toLowerCase();
        if (!t) continue;
        (byType[t] = byType[t] || []).push(p);
      }
      for (const t of Object.keys(byType)) {
        byType[t].sort((a, b) => {
          if (!!a.is_builtin !== !!b.is_builtin) return a.is_builtin ? -1 : 1;
          return String(a.name).localeCompare(String(b.name));
        });
      }
      if (epoch !== this._fetchEpoch) return this.presetCache;
      this.presetCache = byType;
      this.presetCacheAt = now;
    } catch (e) {
      console.warn('fetchPresets error', e);
      this.presetCache = this.presetCache || {};
      // Keep the bundled Weather default available if the metadata list
      // request is temporarily unauthorized or unavailable.
      try {
        const response = await fetch('/api/widget-presets/default-weather-simple-rows');
        if (response.ok) {
          const preset = await readEditorJsonBounded(response);
          if (epoch !== this._fetchEpoch) return this.presetCache;
          this.presetCache.weather = [preset];
          this.presetCacheAt = now;
        }
      } catch (_) {}
    }
    return this.presetCache;
  },

  async fetchAddonWidgetTypes(epoch = this._fetchEpoch) {
    try {
      const registrations = await API.listAddonWidgetTypes();
      if (epoch !== this._fetchEpoch) return;
      this.addonWidgetTypes = Array.isArray(registrations) ? registrations : [];
    } catch (e) {
      console.warn('fetchAddonWidgetTypes error', e);
      this.addonWidgetTypes = [];
    }
  },

  // Selected default preset per widget_type (persistent in localStorage).
  getDefaultPresetId(widgetType) {
    try { return localStorage.getItem('ripley.defaultPreset.' + widgetType) || ''; } catch (e) { return ''; }
  },
  setDefaultPresetId(widgetType, presetId) {
    try {
      if (presetId) localStorage.setItem('ripley.defaultPreset.' + widgetType, presetId);
      else localStorage.removeItem('ripley.defaultPreset.' + widgetType);
    } catch (e) {}
  },

  // Resolve preset props for a widget type, honoring user selection then built-in default.
  resolvePresetProps(widgetType) {
    // Simple widget types use hardcoded defaults only — presets are intentionally ignored.
    if (this.RESTRICTED_PRESET_TYPES.has(widgetType)) return null;
    const presetKey = widgetType === 'embed' ? 'webpage' : widgetType;
    const presets = (this.presetCache || {})[presetKey] || [];
    if (!presets.length) return null;
    const wanted = this.getDefaultPresetId(widgetType);
    let chosen = presets.find(p => p.id === wanted);
    if (!chosen) chosen = presets.find(p => p.is_builtin) || presets[0];
    let props = {};
    try { props = JSON.parse(chosen.props_json || '{}') || {}; } catch (e) { props = {}; }
    return { preset: chosen, props };
  },

  _isLabelLayout(layout) {
    return !!(layout && String(layout.kind || '').toLowerCase() === 'label');
  },

  _signageLayouts() {
    return (this.layouts || []).filter(l => l && !this._isLabelLayout(l));
  },

  _requestedEditorLayoutId() {
    try {
      const params = new URLSearchParams((typeof location !== 'undefined' && location.search) || '');
      const fromQuery = params.get('layout') || params.get('layout_id');
      if (fromQuery) return fromQuery;
    } catch (_e) {}
    try {
      const hash = String((typeof location !== 'undefined' && location.hash) || '').replace(/^#/, '');
      if (hash) {
        const hashParams = new URLSearchParams(hash.includes('=') ? hash : '');
        const fromHash = hashParams.get('layout') || hashParams.get('layout_id');
        if (fromHash) return fromHash;
      }
    } catch (_e) {}
    for (const store of [
      typeof localStorage !== 'undefined' ? localStorage : null,
      typeof sessionStorage !== 'undefined' ? sessionStorage : null,
    ]) {
      if (!store) continue;
      try {
        const stored = store.getItem('signage.editorLayoutId') || store.getItem('signage.currentLayoutId');
        if (stored) return stored;
      } catch (_e) {}
    }
    return '';
  },

  _restoreEditorLayoutSelection() {
    const signage = this._signageLayouts();
    if (this.currentLayoutId) {
      const current = (this.layouts || []).find(l => l.id === this.currentLayoutId);
      if (!current || this._isLabelLayout(current)) this.currentLayoutId = null;
    }
    if (!this.currentLayoutId) {
      const requestedId = this._requestedEditorLayoutId();
      if (requestedId) {
        const requested = (this.layouts || []).find(l => l.id === requestedId);
        if (requested && !this._isLabelLayout(requested)) {
          this.switchToLayout(requestedId);
          return;
        }
      }
    }
    if (!this.currentLayoutId && signage.length) {
      this.switchToLayout(signage[0].id);
    }
  },

  switchToLayout(id) {
    const listed = (this.layouts || []).find(l => l.id === id);
    if (listed && this._isLabelLayout(listed)) return;
    this.currentLayoutId = id;
    this._historyBaseline(this.currentLayout);
    this.selectedWidgetId = null;
    this.selectedWidget = null;
    this.renderSidebar();
    this.renderCanvas();
    this.renderProps();
    this.updateInfo();
    this.resetZoomToFit();

    // GET /api/layouts intentionally redacts protected RTSP sources. Load the
    // authenticated edit representation before the next save, otherwise any
    // unrelated layout edit serializes the redacted widget and clears the URL.
    const loadEpoch = ++this._layoutLoadEpoch;
    this._layoutLoadId = id;
    this._layoutLoadReadyId = null;
    const loadPromise = API.getLayout(id);
    this._layoutLoadPromise = loadPromise;
    loadPromise.then(fullLayout => {
      if (loadEpoch !== this._layoutLoadEpoch || this.currentLayoutId !== id || !fullLayout) return;
      if (this._isLabelLayout(fullLayout)) {
        this.currentLayoutId = null;
        this._restoreEditorLayoutSelection();
        this.renderSidebar();
        this.renderCanvas();
        this.renderProps();
        return;
      }
      const index = this.layouts.findIndex(layout => layout.id === id);
      if (index < 0) return;
      this.layouts[index] = this._normalizeLayout(fullLayout);
      this._layoutLoadReadyId = id;
      this._historyBaseline(this.layouts[index]);
      this.renderSidebar();
      this.renderCanvas();
      this.renderProps();
      this.updateInfo();
      if (typeof this.refreshApprovalUi === 'function') this.refreshApprovalUi();
    }).catch(error => {
      if (loadEpoch === this._layoutLoadEpoch) console.warn('Failed to load editable layout:', error);
    });
  },

  get currentLayout() {
    return this.layouts.find(l => l.id === this.currentLayoutId) || null;
  },

  updateInfo() {
    const E = this.el;
    const l = this.currentLayout;
    if (E.canvasInfo) E.canvasInfo.textContent = l ? `${l.name}${l.interactive ? ' · interactive' : ''} · ${(l.widgets || []).length} widget(s)` : '';
    if (E.publishBtn) {
      const perms = window.ScreentraPermissions;
      const contributor = perms && perms.state && perms.state.role === 'contributor';
      const canPublish = !perms || typeof perms.can !== 'function' || perms.can('publish_layout') || perms.can('submit_layout_approval');
      E.publishBtn.hidden = !canPublish;
      E.publishBtn.disabled = !l || !l.id || this._publishBusy || !canPublish;
      E.publishBtn.textContent = contributor ? 'Submit for approval' : 'Publish';
    }
  },

  async refreshApprovalUi() {
    const layout = this.currentLayout;
    const pendingMap = window.ScreentraApprovals ? await ScreentraApprovals.pendingByLayout() : {};
    this._pendingApprovals = pendingMap;
    const pending = layout && pendingMap[layout.id];
    if (this.el.approvalStatus) {
      this.el.approvalStatus.textContent = pending ? `Pending approval · submitted by ${pending.submitted_by}` : '';
    }
    if (this.el.withdrawApprovalBtn) {
      const mine = pending && window.ScreentraPermissions && pending.submitted_by === ScreentraPermissions.state.username;
      this.el.withdrawApprovalBtn.hidden = !mine;
    }
    this.renderLayoutBrowser();
  },

  async withdrawCurrentApproval() {
    const layout = this.currentLayout;
    const pending = layout && this._pendingApprovals && this._pendingApprovals[layout.id];
    if (!pending) return;
    try {
      const res = await fetch(`/api/layouts/approvals/${encodeURIComponent(pending.id)}/withdraw`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}' });
      if (!res.ok) throw new Error(await res.text() || 'Withdraw failed');
      if (this.el.publishStatus) this.el.publishStatus.textContent = 'Approval request withdrawn';
      await this.refreshApprovalUi();
      if (window.ScreentraApprovals) ScreentraApprovals.refreshBadge();
    } catch (error) {
      if (this.el.publishStatus) this.el.publishStatus.textContent = `Withdraw failed: ${error.message}`;
    }
  },

  renderLayoutBrowser() {
    const E = this.el;
    if (!E.layoutBrowserList) return;
    const search = String(this.browserSearch || '').trim().toLowerCase();
    const currentFolder = this.folders.find(f => f.id === this.browserFolderId);
    if (E.layoutBrowserCurrent) {
      const current = this.currentLayout;
      E.layoutBrowserCurrent.textContent = current ? `${current.interactive ? '🕹️' : '📐'} ${current.name}` : 'Select Layout';
    }
    if (E.layoutBrowserBreadcrumb) {
      if (this.browserFolderId) {
        const parentFolder = currentFolder?.parent_id
          ? this.folders.find(f => f.id === currentFolder.parent_id)
          : null;
        E.layoutBrowserBreadcrumb.innerHTML = `<div style="display:flex;align-items:center;gap:.55rem;"><button type="button" data-browser-back title="Go back to the parent folder" style="border:1px solid var(--border);border-radius:4px;background:var(--bg-card);color:var(--text);cursor:pointer;padding:.2rem .45rem;">← ${parentFolder ? this.esc(parentFolder.name) : 'Back to Layouts'}</button><span style="color:var(--text-muted);">Layouts / ${this.esc(currentFolder?.name || '')}</span></div>`;
        E.layoutBrowserBreadcrumb.querySelector('[data-browser-back]')?.addEventListener('click', (e) => {
          e.stopPropagation();
          this.browserFolderId = parentFolder?.id || null;
          this.renderLayoutBrowser();
        });
      } else {
        E.layoutBrowserBreadcrumb.innerHTML = '<span>Layouts <small style="color:var(--text-muted);">(main directory)</small></span>';
      }
    }

    const byName = (a, b) => String(a.name || '').localeCompare(String(b.name || ''), undefined, { numeric: true, sensitivity: 'base' });
    const byUpdated = (a, b) => String(b.updated_at || '').localeCompare(String(a.updated_at || '')) || byName(a, b);
    const visibleLayouts = (search
      ? this.layouts.filter(l => l.kind !== 'label' && String(l.name || '').toLowerCase().includes(search))
      : this.layouts.filter(l => (l.folder_id || null) === (this.browserFolderId || null) && l.kind !== 'label')
    ).slice().sort(this.browserSort === 'name' ? byName : byUpdated);
    const ago = iso => {
      const t = Date.parse(iso || '');
      if (!Number.isFinite(t)) return '';
      const m = Math.round((Date.now() - t) / 60000);
      if (m < 1) return 'just now';
      if (m < 60) return `${m} min ago`;
      if (m < 1440) return `${Math.round(m / 60)} h ago`;
      return new Date(t).toLocaleDateString();
    };
    const visibleFolders = search ? [] : this.folders.filter(f => (f.parent_id || null) === (this.browserFolderId || null));

    E.layoutBrowserList.innerHTML = [
      ...visibleFolders.map(folder => `<div style="display:flex;align-items:center;gap:.25rem;padding:.35rem;border-radius:5px;" data-folder-row="${this.esc(folder.id)}"><button type="button" data-folder-open="${this.esc(folder.id)}" style="flex:1;text-align:left;border:0;background:none;color:var(--text);cursor:pointer;padding:.3rem;">📁 ${this.esc(folder.name)}</button><button type="button" data-folder-rename="${this.esc(folder.id)}" title="Rename folder" style="border:0;background:none;color:var(--text-muted);cursor:pointer;">✎</button><button type="button" data-folder-delete="${this.esc(folder.id)}" title="Delete empty folder" style="border:0;background:none;color:var(--danger);cursor:pointer;">🗑</button></div>`),
      ...visibleLayouts.map(layout => `<div style="display:flex;align-items:center;gap:.35rem;padding:.35rem;border-radius:5px;${layout.id === this.currentLayoutId ? 'background:rgba(167,139,250,.16);' : ''}" data-layout-row="${this.esc(layout.id)}"><button type="button" data-layout-open="${this.esc(layout.id)}" style="flex:1;min-width:0;text-align:left;border:0;background:none;color:var(--text);cursor:pointer;padding:.25rem;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${layout.interactive ? '🕹️' : '📐'} ${this.esc(layout.name)} <small style="color:var(--text-muted);">· ${layout.canvas_orientation === 'portrait' ? 'portrait' : 'landscape'} · ${(layout.widgets || []).length} widget(s)${layout.updated_at ? ' · ' + this.esc(ago(layout.updated_at)) : ''}</small></button>${this._pendingApprovals && this._pendingApprovals[layout.id] ? '<span class="layout-approval-pill">Pending approval</span>' : ''}${typeof window.contentExpiryBadgeHtml === 'function' ? window.contentExpiryBadgeHtml(layout.publish_at, layout.expires_at) : ''}<button type="button" data-layout-rename="${this.esc(layout.id)}" title="Rename layout" style="border:0;background:none;color:var(--text-muted);cursor:pointer;">✎</button><button type="button" data-layout-delete="${this.esc(layout.id)}" title="Delete layout" style="border:0;background:none;color:var(--danger);cursor:pointer;">🗑</button><select data-layout-move="${this.esc(layout.id)}" title="Move layout" style="max-width:92px;font-size:.7rem;background:var(--bg);color:var(--text);border:1px solid var(--border);"><option value="">Root</option>${this.folders.map(f => `<option value="${this.esc(f.id)}" ${layout.folder_id === f.id ? 'selected' : ''}>${this.esc(f.name)}</option>`).join('')}</select></div>`),
    ].join('') || `<div style="padding:1rem;text-align:center;color:var(--text-muted);">${search ? 'No matching layouts' : 'This folder is empty'}</div>`;

    E.layoutBrowserList.querySelectorAll('[data-folder-open]').forEach(btn => btn.onclick = (e) => {
      e.stopPropagation();
      this.browserFolderId = btn.dataset.folderOpen;
      this.renderLayoutBrowser();
    });
    E.layoutBrowserList.querySelectorAll('[data-layout-open]').forEach(btn => btn.onclick = () => {
      this.switchToLayout(btn.dataset.layoutOpen);
      E.layoutBrowserPanel.style.display = 'none';
    });
    E.layoutBrowserList.querySelectorAll('[data-layout-rename]').forEach(btn => btn.onclick = () => this.renameLayoutFromBrowser(btn.dataset.layoutRename));
    E.layoutBrowserList.querySelectorAll('[data-layout-delete]').forEach(btn => btn.onclick = (e) => {
      e.stopPropagation();
      this.showDeleteConfirmation('layout', btn.dataset.layoutDelete);
    });
    E.layoutBrowserList.querySelectorAll('[data-folder-rename]').forEach(btn => btn.onclick = () => this.renameFolderFromBrowser(btn.dataset.folderRename));
    E.layoutBrowserList.querySelectorAll('[data-folder-delete]').forEach(btn => btn.onclick = (e) => {
      e.stopPropagation();
      this.showDeleteConfirmation('folder', btn.dataset.folderDelete);
    });
    E.layoutBrowserList.querySelectorAll('[data-layout-move]').forEach(select => select.onchange = () => this.moveLayoutFromBrowser(select.dataset.layoutMove, select.value || null));
  },

  showDeleteConfirmation(type, id) {
    const E = this.el;
    if (!E.layoutBrowserList) return;
    E.layoutBrowserList.querySelectorAll('[data-delete-confirm]').forEach(panel => panel.remove());
    const item = type === 'folder'
      ? this.folders.find(f => f.id === id)
      : this.layouts.find(l => l.id === id);
    if (!item) return;
    const row = E.layoutBrowserList.querySelector(`[data-${type}-row="${CSS.escape(id)}"]`);
    if (!row) return;

    row.style.flexWrap = 'wrap';
    const panel = document.createElement('div');
    panel.dataset.deleteConfirm = '1';
    panel.style.cssText = 'flex:1 0 100%;display:flex;align-items:center;justify-content:space-between;gap:.5rem;margin-top:.25rem;padding:.35rem .45rem;border:1px solid var(--danger);border-radius:4px;background:rgba(220,38,38,.1);font-size:.75rem;';
    const message = document.createElement('span');
    message.textContent = type === 'folder'
      ? `Delete folder “${item.name}”? It must be empty.`
      : `Delete layout “${item.name}”? This cannot be undone.`;
    const actions = document.createElement('span');
    actions.style.cssText = 'display:flex;gap:.3rem;flex-shrink:0;';
    const cancel = document.createElement('button');
    cancel.type = 'button';
    cancel.textContent = 'Cancel';
    cancel.className = 'btn btn-secondary btn-sm';
    const remove = document.createElement('button');
    remove.type = 'button';
    remove.textContent = 'Delete';
    remove.className = 'btn btn-danger btn-sm';
    actions.append(cancel, remove);
    panel.append(message, actions);
    row.appendChild(panel);
    cancel.onclick = () => this.renderLayoutBrowser();
    remove.onclick = async () => {
      remove.disabled = true;
      cancel.disabled = true;
      if (type === 'folder') await this.deleteFolderFromBrowser(id, true);
      else await this.deleteLayout(id, true);
    };
  },

  requestDeleteLayout(id) {
    const layout = this.layouts.find(l => l.id === id);
    if (!layout || !this.el.layoutBrowserPanel) return;
    this.browserSearch = '';
    this.browserFolderId = layout.folder_id || null;
    this.el.layoutBrowserPanel.style.display = 'block';
    this.renderLayoutBrowser();
    this.showDeleteConfirmation('layout', id);
  },

  requestDeleteFolder(id) {
    const folder = this.folders.find(f => f.id === id);
    if (!folder || !this.el.layoutBrowserPanel) return;
    this.browserSearch = '';
    this.browserFolderId = folder.parent_id || null;
    this.el.layoutBrowserPanel.style.display = 'block';
    this.renderLayoutBrowser();
    this.showDeleteConfirmation('folder', id);
  },

  async createLayoutFolder() {
    const name = prompt('Folder name:', 'New Folder');
    if (!name?.trim()) return;
    try {
      const folder = await API.saveLayoutFolder({ id: '', name: name.trim(), parent_id: this.browserFolderId || null });
      this.folders.push(folder);
      this.renderLayoutBrowser();
    } catch (e) { alert('Failed to create folder: ' + e.message); }
  },

  async renameFolderFromBrowser(id) {
    const folder = this.folders.find(f => f.id === id);
    if (!folder) return;
    const name = prompt('Rename folder:', folder.name);
    if (!name?.trim() || name.trim() === folder.name) return;
    try {
      const saved = await API.saveLayoutFolder({ ...folder, name: name.trim() });
      this.folders = this.folders.map(f => f.id === saved.id ? saved : f);
      this.renderLayoutBrowser();
    } catch (e) { alert('Failed to rename folder: ' + e.message); }
  },

  async deleteFolderFromBrowser(id, confirmed = false) {
    const folder = this.folders.find(f => f.id === id);
    if (!folder) return;
    if (!confirmed) {
      this.requestDeleteFolder(id);
      return;
    }
    try {
      await API.deleteLayoutFolder(id);
      this.folders = this.folders.filter(f => f.id !== id);
      if (this.browserFolderId === id) this.browserFolderId = null;
      this.renderLayoutBrowser();
    } catch (e) { alert(e.message); }
  },

  async renameLayoutFromBrowser(id) {
    const layout = this.layouts.find(l => l.id === id);
    const E = this.el;
    if (!layout || !E.layoutBrowserList) return;
    const row = E.layoutBrowserList.querySelector(`[data-layout-row="${CSS.escape(id)}"]`);
    const openButton = row?.querySelector('[data-layout-open]');
    const renameButton = row?.querySelector('[data-layout-rename]');
    if (!row || !openButton || !renameButton) return;

    // Replace the row label with an inline editor; no popup is needed.
    const input = document.createElement('input');
    input.type = 'text';
    input.value = layout.name || '';
    input.maxLength = 160;
    input.setAttribute('aria-label', 'Layout name');
    input.style.cssText = 'flex:1;min-width:0;padding:.25rem .4rem;border:1px solid var(--accent);border-radius:4px;background:var(--bg);color:var(--text);';
    openButton.replaceWith(input);
    renameButton.textContent = '✓';
    renameButton.title = 'Save layout name';
    input.focus();
    input.select();

    let finished = false;
    const finish = async (save) => {
      if (finished) return;
      finished = true;
      const nextName = input.value.trim();
      if (!save || !nextName || nextName === layout.name) {
        this.renderLayoutBrowser();
        return;
      }
      const previousName = layout.name;
      layout.name = nextName;
      try {
        const saved = await API.saveLayout(layout);
        this._normalizeLayout(saved);
        this.layouts = this.layouts.map(l => l.id === saved.id ? saved : l);
        this.renderSidebar();
      } catch (e) {
        layout.name = previousName;
        alert('Failed to rename layout: ' + e.message);
        this.renderLayoutBrowser();
      }
    };
    input.onkeydown = e => {
      if (e.key === 'Enter') { e.preventDefault(); finish(true); }
      if (e.key === 'Escape') { e.preventDefault(); finish(false); }
    };
    input.onblur = () => finish(true);
    renameButton.onclick = () => finish(true);
  },

  async moveLayoutFromBrowser(id, folderId) {
    const layout = this.layouts.find(l => l.id === id);
    if (!layout) return;
    layout.folder_id = folderId;
    try {
      const saved = await API.saveLayout(layout);
      this._normalizeLayout(saved);
      this.layouts = this.layouts.map(l => l.id === saved.id ? saved : l);
      this.renderSidebar();
      this.renderLayoutBrowser();
    } catch (e) { alert('Failed to move layout: ' + e.message); }
  },

  renderSidebar() {
    const E = this.el;
    if (!E.layoutSelect) return;

    E.layoutSelect.innerHTML = '<option value="">— Select Layout —</option>';
    const seenLayouts = new Set();
    this._signageLayouts().forEach(l => {
      if (seenLayouts.has(l.id)) return;
      seenLayouts.add(l.id);
      const opt = document.createElement('option');
      opt.value = `layout:${l.id}`;
      opt.textContent = `${l.interactive ? '🕹️' : '📐'} ${l.name}`;
      if (l.id === this.currentLayoutId) opt.selected = true;
      E.layoutSelect.appendChild(opt);
    });
    this.renderLayoutBrowser();
  },

  renderPalette() {
    const E = this.el;
    if (!E.palette) return;
    const modeEl = document.getElementById('interactive-widget-mode');
    const mode = modeEl ? modeEl.value : 'normal';
    const dataTable = { type: 'data-table', icon: '▦', label: 'Data table' };
    const timeWidgets = [
      { type: 'clock', icon: '🕐', label: 'Clock' },
      { type: 'date', icon: '📅', label: 'Date' },
      { type: 'countdown', icon: '⏱️', label: 'Countdown' },
    ];
    const interactiveWidgets = [
      { type: 'button', icon: '🔘', label: 'Button' },
      { type: 'dropdown', icon: '▾', label: 'Drop-down' },
      { type: 'checkbox', icon: '☑️', label: 'Checkbox' },
      { type: 'checkbox-list', icon: '☑', label: 'Checkbox List' },
      { type: 'radio', icon: '◉', label: 'Radio Buttons' },
      { type: 'textbox', icon: '⌨️', label: 'Text Box' },
      { type: 'directory-person', icon: '👤', label: 'Directory search box' },
      { type: 'scanner-input', icon: '📷', label: 'Scanner input' },
      dataTable,
      { type: 'field-lookup', icon: '🔎', label: 'Field lookup' },
      { type: 'keyboard', icon: '🗝', label: 'On-screen Keyboard' },
    ];
    const normalWidgets = [
      { type: 'text', icon: '📝', label: 'Text' },
      { type: 'image', icon: '🖼️', label: 'Image' },
      { type: 'video', icon: '🎬', label: 'Video' },
      { type: 'camera', icon: '📷', label: 'Camera' },
      { type: 'time', icon: '🕐', label: 'Time', submenu: timeWidgets },
      { type: 'sound', icon: '🔊', label: 'Sound' },
      { type: 'embed', icon: '🔗', label: 'Embed' },
      { type: 'calendar', icon: '📆', label: 'Calendar' },
      { type: 'rectangle', icon: '🟦', label: 'Shape' },
      { type: 'code', icon: '▦', label: '2D/3D code' },
    ];
    // Some legacy bundled add-ons expose the same widget type as a built-in
    // widget (currently magic-mirror-camera/camera). Do not render that
    // registration twice; distinct add-on types remain.
    const builtinLabels = new Map();
    normalWidgets.forEach((widget) => {
      if (widget.submenu) widget.submenu.forEach((item) => builtinLabels.set(item.type, item.label));
      else builtinLabels.set(widget.type, widget.label);
    });
    const addonWidgets = (this.addonWidgetTypes || [])
      .filter(addon => builtinLabels.get(addon.id) !== addon.name)
      .map(addon => ({
        type: `addon:${addon.addon_id}:${addon.id}`,
        icon: addon.icon || '🧩',
        label: addon.name,
        addon,
      }));
    const widgets = mode === 'normal' ? normalWidgets.concat(addonWidgets) : interactiveWidgets;
    const note = mode === 'normal'
      ? 'Display/media widgets for normal layouts.'
      : 'Interactive touch widgets. Switch to Widgets for display/media widgets.';
    const timeOpen = !!this._paletteTimeOpen;
    const paletteItem = (w, extraClass) => `
          <div class="interactive-palette-item${extraClass ? ' ' + extraClass : ''}" data-type="${this.esc(w.type)}">
            <span class="palette-icon">${this.esc(w.icon)}</span>
            <span class="palette-label">${this.esc(w.label)}</span>
          </div>`;
    E.palette.innerHTML = `
      <h3>Widget Palette</h3>
      <select id="interactive-widget-mode" class="select interactive-widget-mode">
        <option value="normal" ${mode === 'normal' ? 'selected' : ''}>Widgets</option>
        <option value="interactive" ${mode === 'interactive' ? 'selected' : ''}>Interactive Widgets</option>
      </select>
      <p class="interactive-palette-note">${this.esc(note)}</p>
      <div class="palette-items">
        ${widgets.map(w => w.submenu ? `
          <div class="interactive-palette-item palette-submenu-toggle${timeOpen ? ' open' : ''}" data-submenu="time" aria-expanded="${timeOpen ? 'true' : 'false'}">
            <span class="palette-icon">${this.esc(w.icon)}</span>
            <span class="palette-label">${this.esc(w.label)}</span>
            <span class="palette-submenu-caret" aria-hidden="true">${timeOpen ? '▾' : '▸'}</span>
          </div>
          ${timeOpen ? `<div class="palette-submenu" role="group" aria-label="Time widgets">${w.submenu.map((item) => paletteItem(item, 'palette-submenu-item')).join('')}</div>` : ''}` : paletteItem(w)).join('')}
      </div>
    `;
    // Rebind palette events
    E.palette.querySelectorAll('.interactive-palette-item').forEach(i => {
      if (i.dataset.submenu === 'time') {
        i.draggable = false;
        i.onclick = () => {
          this._paletteTimeOpen = !this._paletteTimeOpen;
          this.renderPalette();
        };
        return;
      }
      i.draggable = true;
      i.ondragstart = e => e.dataTransfer.setData('interactive-widget-type', i.dataset.type);
      i.onclick = () => this.addWidget(i.dataset.type);
    });
    // Presets are selected after a widget is added, in Widget Properties.
  },

  renderCanvas() {
    this.renderLayoutCanvas();
  },

  _previewViewport() {
    const list = (typeof RipleyInteractive !== 'undefined' && RipleyInteractive.RESOLUTIONS) || [{ id: '1080p', label: '1080p', width: 1920, height: 1080 }];
    return list.find(r => r.id === this.previewResolution) || list[0];
  },

  _previewLayout() {
    const layout = this.currentLayout;
    if (!layout) return null;
    if (this._lookPreview === 'before') return Object.assign({}, layout, { interactive_theme: null });
    const modern = layout.interactive_theme && Number(layout.interactive_theme.version) >= 1;
    if (this._lookPreview === 'after' && !modern && typeof RipleyInteractive !== 'undefined') {
      return Object.assign({}, layout, { interactive_theme: RipleyInteractive.defaultTheme('dark') });
    }
    return layout;
  },

  _modernizeLook() {
    const layout = this.currentLayout;
    if (!layout || typeof RipleyInteractive === 'undefined') return;
    this._recordHistory();
    layout.interactive_theme = RipleyInteractive.defaultTheme('dark');
    this._lookPreview = '';
    this.saveCurrent();
    this.renderCanvas();
    this.renderProps();
  },

  _revertLook() {
    const layout = this.currentLayout;
    if (!layout) return;
    this._recordHistory();
    layout.interactive_theme = null;
    this._lookPreview = '';
    this.saveCurrent();
    this.renderCanvas();
    this.renderProps();
  },

  _writeTheme(patch, options = {}) {
    const layout = this.currentLayout;
    if (!layout || typeof RipleyInteractive === 'undefined') return;
    const current = RipleyInteractive.normalizeTheme({ interactive_theme: Object.assign({ version: 1, preset: 'dark' }, layout.interactive_theme || {}) });
    layout.interactive_theme = Object.assign({}, current, patch, { version: 1 });
    this._lookPreview = '';
    this.saveCurrent();
    this.renderCanvas();
    if (options.rerenderProps !== false) this.renderProps();
  },

  _choiceAppearanceFields(p, kind, coversAll) {
    const field = 'width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);';
    const styles = kind === 'radio'
      ? [['standard', 'Standard dot'], ['ring', 'Filled ring'], ['tile', 'Large tile'], ['toggle', 'Toggle switch'], ['image', 'Image']]
      : [['standard', 'Standard'], ['rounded', 'Rounded'], ['circle', 'Circle'], ['toggle', 'Toggle switch'], ['tile', 'Large tile'], ['mark', 'Check mark only'], ['image', 'Image']];
    const current = styles.some(pair => pair[0] === p.control_style) ? p.control_style : 'standard';
    const sizeNum = Number(p.control_size);
    const customSize = p.control_size != null && p.control_size !== '' && p.control_size !== 'auto' && Number.isFinite(sizeNum);
    const scale = customSize ? Math.max(0.5, Math.min(3, sizeNum)) : 1;
    const colorsOn = !!(p.control_checked_color || p.control_unchecked_color);
    const on = /^#[0-9a-f]{6}$/i.test(String(p.control_checked_color || '')) ? p.control_checked_color : '#2563eb';
    const off = /^#[0-9a-f]{6}$/i.test(String(p.control_unchecked_color || '')) ? p.control_unchecked_color : '#64748b';
    const styleOpts = styles.map(([value, label]) => `<option value="${value}" ${current === value ? 'selected' : ''}>${label}</option>`).join('');
    const shared = coversAll ? '<small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">One setting covers every option.</small>' : '';
    return `
      <div class="prop-group"><label>Control size</label>
        <select data-prop="control_size_mode" data-choice-size-mode class="select" style="${field}">
          <option value="auto" ${customSize ? '' : 'selected'}>Auto (match text)</option>
          <option value="custom" ${customSize ? 'selected' : ''}>Custom</option>
        </select>
        <div data-choice-size-custom ${customSize ? '' : 'hidden'}>
          <input type="range" data-prop="control_size" min="0.5" max="3" step="0.1" value="${scale}" style="width:100%;margin-top:.4rem;">
          <small data-choice-size-readout class="tpl-field-help" style="display:block;color:#888;">${scale.toFixed(1)}× the text size (0.5×–3×).</small>
        </div>
        <small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">Auto follows the label text. The row stays at least 44px on the kiosk when the widget is tall enough.</small>
      </div>
      <div class="prop-group"><label>Style</label>
        <select data-prop="control_style" data-choice-style class="select" style="${field}">${styleOpts}</select>
        ${shared}
      </div>
      <div class="prop-group"><label><input type="checkbox" data-prop="control_colors" data-choice-color-toggle ${colorsOn ? 'checked' : ''}> Custom colors</label>
        <small class="tpl-field-help" style="display:block;color:#888;">Custom colors apply when this is checked. Leave it off to keep the theme accent.</small>
      </div>
      <div data-choice-colors ${colorsOn ? '' : 'hidden'}>
        <div class="prop-group"><label>Checked color</label><input type="color" data-prop="control_checked_color" data-choice-on value="${this.esc(on)}" style="width:100%;height:36px;"></div>
        <div class="prop-group"><label>Unchecked color</label><input type="color" data-prop="control_unchecked_color" data-choice-off value="${this.esc(off)}" style="width:100%;height:36px;"></div>
      </div>
      <div data-choice-images ${current === 'image' ? '' : 'hidden'}>
        <div class="prop-group"><label>Unchecked image</label>
          <div style="display:flex;gap:.4rem;flex-wrap:wrap;">
            <button type="button" class="btn btn-secondary btn-sm" data-action="browse-control-image" data-which="off">Choose or upload…</button>
            <button type="button" class="btn btn-secondary btn-sm" data-action="clear-control-image" data-which="off">Clear</button>
          </div>
          <small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">${p.control_image_off ? this.esc(p.control_image_off) : 'No image yet.'}</small>
        </div>
        <div class="prop-group"><label>Checked image</label>
          <div style="display:flex;gap:.4rem;flex-wrap:wrap;">
            <button type="button" class="btn btn-secondary btn-sm" data-action="browse-control-image" data-which="on">Choose or upload…</button>
            <button type="button" class="btn btn-secondary btn-sm" data-action="clear-control-image" data-which="on">Clear</button>
          </div>
          <small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">${p.control_image_on ? this.esc(p.control_image_on) : 'No image yet. If either image is missing, the control stays Standard.'}</small>
        </div>
      </div>`;
  },

  _fitTextControl(p) {
    if (typeof RipleyInteractive === 'undefined' || !RipleyInteractive.isModern(this._previewLayout())) {
      return '<div class="prop-group"><small class="tpl-field-help" style="display:block;color:#888;">Fit text needs the modern look. Modernize look is on the Layout tab.</small></div>';
    }
    const fit = p.fit === 'none' ? 'none' : 'shrink';
    return `<div class="prop-group"><label>Fit text</label><select data-prop="fit" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="shrink" ${fit === 'shrink' ? 'selected' : ''}>Shrink to fit</option><option value="none" ${fit === 'none' ? 'selected' : ''}>Fixed size</option></select></div>`;
  },

  _interactiveThemeSection(layout) {
    if (!layout || !layout.interactive || typeof RipleyInteractive === 'undefined') return '';
    const preview = this._previewViewport();
    const resolutions = RipleyInteractive.RESOLUTIONS.map(r => `<option value="${r.id}" ${r.id === preview.id ? 'selected' : ''}>${this.esc(r.label)} (${r.width}×${r.height})</option>`).join('');
    const storedModern = RipleyInteractive.isModern(layout);
    const shown = RipleyInteractive.isModern(this._previewLayout());
    const theme = shown ? RipleyInteractive.normalizeTheme(this._previewLayout()) : null;
    const field = 'width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);';
    const ratio = theme ? RipleyInteractive.contrastRatio(theme.surface, theme.surface_text) : 0;
    const warn = theme && ratio < 4.5 ? `<small style="display:block;color:#facc15;margin-top:.35rem;">Surface text contrast is ${ratio.toFixed(1)}:1. Aim for 4.5:1.</small><button type="button" data-theme-fix class="btn btn-secondary" style="margin-top:.4rem;">Fix automatically</button>` : '';
    const pickers = storedModern && theme ? `
      <div class="prop-group"><label>Preset</label>
        <select data-theme="preset" class="select" style="${field}">
          <option value="dark" ${theme.preset === 'dark' ? 'selected' : ''}>Dark</option>
          <option value="light" ${theme.preset === 'light' ? 'selected' : ''}>Light</option>
          <option value="brand" ${theme.preset === 'brand' ? 'selected' : ''}>Brand</option>
        </select>
      </div>
      <div class="prop-row" style="display:flex;gap:8px;flex-wrap:wrap;">
        ${[['accent', 'Accent'], ['surface', 'Surface'], ['surface_text', 'Text'], ['border', 'Border'], ['danger', 'Danger']].map(([key, label]) => `<div class="prop-group" style="flex:1;min-width:90px;"><label>${label}</label><input type="color" data-theme="${key}" value="${this.esc(theme[key])}" style="width:100%;height:36px;padding:0;border:0;background:transparent;"></div>`).join('')}
      </div>
      <div class="prop-group"><label>Label background</label>
        <select data-theme="label_scrim" class="select" style="${field}">
          <option value="none" ${theme.label_scrim === 'none' ? 'selected' : ''}>None</option>
          <option value="subtle" ${theme.label_scrim === 'subtle' ? 'selected' : ''}>Subtle</option>
          <option value="solid" ${theme.label_scrim === 'solid' ? 'selected' : ''}>Solid</option>
        </select>
      </div>
      <div class="prop-group"><label>Font scale <span data-theme-scale-readout>${theme.font_scale.toFixed(2)}</span></label><input type="range" min="0.8" max="1.6" step="0.05" data-theme="font_scale" value="${theme.font_scale}" style="width:100%;"></div>
      ${warn}
      <button type="button" data-look-revert class="btn btn-secondary" style="margin-top:.5rem;">Use classic look</button>
    ` : `
      <p style="color:#888;margin:.2rem 0 .6rem;">This layout keeps the classic widget look until you modernize it. Before and After preview the change without saving.</p>
      <div class="prop-group" style="display:flex;gap:.5rem;">
        <button type="button" data-look-preview="before" class="btn ${this._lookPreview === 'after' ? 'btn-secondary' : 'btn-primary'}" style="flex:1;">Before</button>
        <button type="button" data-look-preview="after" class="btn ${this._lookPreview === 'after' ? 'btn-primary' : 'btn-secondary'}" style="flex:1;">After</button>
      </div>
      <button type="button" data-look-modernize class="btn btn-primary" style="margin-top:.4rem;">Modernize look</button>
    `;
    return `
      <details class="tpl-prop-section" open>
        <summary><span>Interactive theme</span><small>${storedModern ? 'Modern' : 'Classic'}</small></summary>
        <div class="tpl-prop-section-body">
          <div class="prop-group"><label>Preview resolution</label>
            <select data-preview-resolution class="select" style="${field}">${resolutions}</select>
            <small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">1080p, 4K, 2560×1600, and portrait. The canvas matches that screen shape, and widgets use the player’s drawing code.</small>
          </div>
          ${pickers}
        </div>
      </details>`;
  },

  _applyInteractivePreviewScale() {
    const canvas = this.el?.canvas;
    const preview = (typeof RipleyInteractive !== 'undefined') ? this._previewViewport() : null;
    const layout = this._previewLayout ? this._previewLayout() : this.currentLayout;
    if (!canvas || !preview || typeof RipleyInteractive === 'undefined') return;
    const frame = { width: canvas.clientWidth, height: canvas.clientHeight };
    if (!RipleyInteractive.isModern(layout)) {
      ['--ix-accent', '--ix-accent-text', '--ix-surface', '--ix-surface-text', '--ix-border', '--ix-danger', '--ix-radius', '--ix-touch', '--ix-font', '--ix-fast', '--ix-med'].forEach(name => canvas.style.removeProperty(name));
      if (frame.width && frame.height && preview) canvas.style.setProperty('--u', RipleyInteractive.displayUnit(layout, preview, frame) + 'px');
      if (RipleyInteractive.fitAll) RipleyInteractive.fitAll(canvas);
      return;
    }
    if (!frame.width || !frame.height) return;
    RipleyInteractive.cssVars(layout, preview, frame).split(';').forEach(part => {
      const cut = part.indexOf(':');
      if (cut > 0) canvas.style.setProperty(part.slice(0, cut).trim(), part.slice(cut + 1).trim());
    });
    if (RipleyInteractive.fitAll) RipleyInteractive.fitAll(canvas);
  },

  renderLayoutCanvas() {
    const E = this.el;
    const snapFromSettings = this._tplSnapGrid || { enabled: true, visible: true, size: 10, snap_size: 10 };
    const layout = this.currentLayout;
    if (!layout) {
      E.canvas.innerHTML = '<div class="canvas-empty">Select or create a Layout to begin</div>';
      E.canvas.classList.remove('interactive-grid-visible');
      if (this.ixCloseDataLinkPopover) this.ixCloseDataLinkPopover();
      return;
    }
    const orientation = layout.canvas_orientation === 'portrait' ? 'portrait' : 'landscape';
    E.canvas.classList.toggle('orientation-portrait', orientation === 'portrait');
    E.canvas.classList.toggle('orientation-landscape', orientation === 'landscape');
    const previewFrame = (typeof RipleyInteractive !== 'undefined') ? this._previewViewport() : null;
    const previewLayout = this._previewLayout();
    E.canvas.classList.toggle('ix-preview-resolution', !!previewFrame);
    if (previewFrame) E.canvas.style.setProperty('--ix-frame-aspect', previewFrame.width + ' / ' + previewFrame.height);
    E.canvas.style.aspectRatio = previewFrame ? (previewFrame.width + ' / ' + previewFrame.height) : (orientation === 'portrait' ? '9 / 16' : '16 / 9');
    const bgColor = /^#[0-9a-fA-F]{3,8}$/.test(String(layout.background_color || '')) ? layout.background_color : '';
    const bgImage = String(layout.background_image || '');
    E.canvas.style.backgroundColor = bgColor;
    E.canvas.style.backgroundImage = bgImage && /^(\/|https?:)/.test(bgImage) ? `url("${bgImage.replace(/"/g, '')}")` : '';
    E.canvas.style.backgroundSize = bgImage ? 'cover' : '';
    E.canvas.style.backgroundPosition = bgImage ? 'center' : '';
    E.canvas.style.containerType = 'size';
    const modernPreview = !!(previewFrame && typeof RipleyInteractive !== 'undefined' && RipleyInteractive.isModern(previewLayout));
    E.canvas.classList.toggle('ix-root', modernPreview);
    this._applyInteractivePreviewScale();
    requestAnimationFrame(() => this._applyInteractivePreviewScale());
    const widgets = layout.widgets || [];
    if (!widgets.length) {
      E.canvas.innerHTML = '<div class="canvas-empty">Drag or click a Widget to add it</div>';
      E.canvas.classList.remove('interactive-grid-visible');
      if (this.ixCloseDataLinkPopover) this.ixCloseDataLinkPopover();
      return;
    }

    // Apply snap/grid settings to canvas
    if (snapFromSettings.visible) {
      E.canvas.style.setProperty('--interactive-grid-size', snapFromSettings.size + 'px');
      E.canvas.classList.add('interactive-grid-visible');
    } else {
      E.canvas.classList.remove('interactive-grid-visible');
    }
    this._bindCanvasZoom();
    this.syncCanvasZoom();
    // Installed fonts (e.g. Lobster) must be loaded in the editor document for the canvas to look like the player.
    if (typeof this._fetchInstalledFonts === 'function' && !this._installedFontsPromise) this._fetchInstalledFonts().catch?.(() => {});
    E.canvas.innerHTML = widgets.slice().sort((a, b) => a.z - b.z).map(w => this.renderLayoutWidget(w)).join('');
    if (typeof RipleyInteractive !== 'undefined' && RipleyInteractive.bindChoiceImages) RipleyInteractive.bindChoiceImages(E.canvas);
    this._fitTrafficTemplateText();
    this.bindLayoutWidgetNodes();
    this._refreshWeatherEditorPreviews();
    this._refreshTrafficEditorPreviews();
    this._refreshCalendarEditorPreviews();
    this._updateKeyboardToolbar();
    if (this.ixAfterCanvasRender) this.ixAfterCanvasRender();
  },

  _weatherIconHtml(code, isNight, props = {}) {
    const icons = props.custom_icons || {};
    const iconKey = String(code) + (isNight ? '_night' : '');
    const customUrl = icons[iconKey] || icons[String(code)] || '';
    if (customUrl) return `<img src="${this.esc(customUrl)}" alt="${this.esc(typeof ripleyWeatherIconDescription === 'function' ? ripleyWeatherIconDescription(code) : 'Weather')}" style="width:100%;height:100%;object-fit:contain;">`;
    return typeof ripleyWeatherIconSvg === 'function' ? ripleyWeatherIconSvg(code, isNight, {staticOnly: true}) : '';
  },

  _weatherPreviewCode(data, offset = 0) {
    const daily = data?.daily || {};
    const dayCodes = daily.weather_code_day || daily.weathercode_day || daily.weather_code || daily.weathercode || [];
    const nightCodes = daily.weather_code_night || daily.weathercode_night || dayCodes;
    const isNight = offset === 0 && data?.current_weather?.is_daytime === false;
    const series = isNight ? nightCodes : dayCodes;
    return { code: series?.[offset] ?? 2, isNight };
  },

  async _refreshWeatherEditorPreviews() {
    const widgets = (this.currentLayout?.widgets || []).filter(w => w.type === 'weather' && w.props?.lat && w.props?.lon);
    for (const w of widgets) {
      const root = document.querySelector(`[data-weather-preview-id="${CSS.escape(w.id)}"]`);
      if (!root) continue;
      const p = w.props || {};
      const unit = String(p.units || 'metric') === 'imperial' ? 'fahrenheit' : 'celsius';
      const days = Math.max(1, Math.min(5, Number(p.shown_days) || 4));
      try {
        // Phase 6: the weather add-on's public channel (the core's /api/weather/forecast was removed in 0.1.12).
        const response = await fetch('/api/addons/screentra.weather/public/forecast?lat=' + encodeURIComponent(Number(p.lat).toFixed(4)) + '&lon=' + encodeURIComponent(Number(p.lon).toFixed(4)), {cache: 'no-store'});
        if (!response.ok) throw new Error('Weather request failed');
        const data = ((await readEditorJsonBounded(response)) || {}).payload || {};
        const toDisplayTemp = value => { let n = Number(value); if (unit === 'celsius' && data.source === 'noaa_nws') n = (n - 32) * 5 / 9; return Math.round(n); };
        const toDisplayWind = value => { let n = Number(value) || 0; if (unit === 'celsius') n *= 1.60934; return Math.round(n); };
        const windSuffix = unit === 'fahrenheit' ? 'mph' : 'km/h';
        const current = root.querySelector('.editor-weather-temp');
        if (current) {
          let currentTemp = Number(data.current_weather?.temperature ?? data.current?.temperature_2m);
          current.textContent = toDisplayTemp(currentTemp) + (unit === 'fahrenheit' ? '°F' : '°C');
        }
        const rows = root.querySelectorAll('.editor-weather-forecast > div');
        rows.forEach((row, index) => {
          const hi = toDisplayTemp(data.daily?.temperature_2m_max?.[index]);
          const lo = toDisplayTemp(data.daily?.temperature_2m_min?.[index]);
          const span = row.querySelector('span');
          if (span) span.textContent = `${hi}° / ${lo}°${unit === 'fahrenheit' ? 'F' : 'C'}`;
        });
        const currentIcon = root.querySelector('.editor-weather-icon');
        if (currentIcon) {
          const currentWeather = this._weatherPreviewCode(data, 0);
          currentIcon.innerHTML = this._weatherIconHtml(currentWeather.code, currentWeather.isNight, p);
        }
        const weatherNames = {0:'Clear',1:'Mainly clear',2:'Partly cloudy',3:'Overcast',45:'Fog',48:'Rime fog',51:'Light drizzle',53:'Moderate drizzle',55:'Dense drizzle',61:'Slight rain',63:'Moderate rain',65:'Heavy rain',71:'Slight snow',73:'Moderate snow',75:'Heavy snow',80:'Rain showers',81:'Heavy rain showers',82:'Violent rain showers',95:'Thunderstorm',96:'Thunderstorm with hail',99:'Severe thunderstorm'};
        root.querySelectorAll('[data-weather-template-value="1"]').forEach(node => {
          const key = node.dataset.weatherKey || '';
          const source = node.dataset.weatherSource || 'weather';
          const offset = Math.max(0, Number(node.dataset.weatherDayOffset) || 0);
          const date = data.daily?.time?.[offset];
          let value = node.textContent;
          if (source === 'date' || key === 'full_date') {
            const parsed = date ? new Date(date + 'T12:00:00') : new Date();
            value = parsed.toLocaleDateString(undefined, { weekday: 'long', month: 'short', day: 'numeric' });
          } else if (key === 'high_temp') value = `High ${toDisplayTemp(data.daily?.temperature_2m_max?.[offset])}°${unit === 'fahrenheit' ? 'F' : 'C'}`;
 else if (key === 'low_temp') value = `Low ${toDisplayTemp(data.daily?.temperature_2m_min?.[offset])}°${unit === 'fahrenheit' ? 'F' : 'C'}`;
          else if (key === 'weather_description') value = weatherNames[data.daily?.weather_code?.[offset]] || 'Unknown';
          else if (key === 'weather_icon') {
            const weather = this._weatherPreviewCode(data, offset);
            node.innerHTML = this._weatherIconHtml(weather.code, weather.isNight, p);
            return;
          }
          else if (key === 'precip_chance') value = `${Math.round(Number(data.daily?.precipitation_probability_max?.[offset]) || 0)}%`;
          else if (key === 'wind_speed') value = `Wind ${toDisplayWind(data.daily?.wind_speed?.[offset])} ${windSuffix}`;
          else if (key === 'current_temp') { let t = Number(data.current_weather?.temperature ?? data.current?.temperature_2m); value = `${toDisplayTemp(t)}°${unit === 'fahrenheit' ? 'F' : 'C'}`; }
          if (value != null && value !== 'NaN' && !String(value).includes('NaN')) node.textContent = value;
        });
        const status = root.querySelector('.editor-weather-status');
        if (status) status.textContent = 'Live preview';
      } catch (_) {
        const status = root.querySelector('.editor-weather-status');
        if (status) status.textContent = 'Location selected · live preview unavailable';
      }
    }
  },

  async _refreshTrafficEditorPreviews() {
    const widgets = (this.currentLayout?.widgets || []).filter(w => w.type === 'traffic' && w.props?.lat && w.props?.lon);
    for (const w of widgets) {
      const root = document.querySelector(`[data-traffic-preview-id="${CSS.escape(w.id)}"]`);
      if (!root) continue;
      const p = w.props || {};
      try {
        const url = '/api/addons/screentra.traffic/public/events?lat=' + encodeURIComponent(Number(p.lat)) + '&lon=' + encodeURIComponent(Number(p.lon)) + '&radius_miles=' + encodeURIComponent(Math.min(100, Math.max(1, Number(p.radius_miles) || 25)));
        const response = await fetch(url, {cache: 'no-store'});
        if (!response.ok) throw new Error('Traffic request failed');
        const data = ((await readEditorJsonBounded(response)) || {}).payload || {};
        const rawEvents = Array.isArray(data.events) ? data.events : [];
        const events = (data.configured !== false && data.available !== false && typeof window.ripleyFilterTrafficEvents === 'function')
          ? window.ripleyFilterTrafficEvents(rawEvents, p, w.id)
          : rawEvents;
        data.events = events;
        p._traffic_data = data;
        const status = root.querySelector('.editor-traffic-status');
        const list = root.querySelector('.editor-traffic-list');
        const defaultNode = root.querySelector('.editor-traffic-default-variable');
        const trafficKey = p.traffic_variable || 'traffic_summary';
        const displayEvents = trafficKey === 'traffic_crashes_closures'
          ? events.filter(event => event.category === 'crash' || event.category === 'closure')
          : events;
        const trafficDefaultValue = trafficKey === 'traffic_incidents'
          ? String(events.filter(event => event.category === 'crash').length)
          : trafficKey === 'traffic_crashes_closures'
            ? (displayEvents[0]?.description || '')
          : trafficKey === 'traffic_closures'
            ? String(events.filter(event => event.category === 'closure').length)
            : trafficKey === 'traffic_delays'
              ? String(events.filter(event => event.category === 'delay').length)
              : `${events.length} traffic event${events.length === 1 ? '' : 's'}`;
        if (defaultNode) defaultNode.textContent = displayEvents.length || p.hide_if_empty === false ? trafficDefaultValue : '';
        if (!data.configured && !displayEvents.length) {
          if (status) status.textContent = 'Traffic feed credentials are not configured';
          if (list) list.innerHTML = '<div>🚧 Feed not configured</div>';
          continue;
        }
        if (status) status.textContent = data.fetched_at ? 'Live preview' : 'Traffic feed unavailable';
        if (list) list.innerHTML = displayEvents.length ? displayEvents.slice(0, Math.max(1, Number(p.max_events) || 3)).map(event => `<div><b>${this.esc(event.category || 'Event')}</b> · ${this.esc(event.road || 'Road')} ${this.esc(event.direction || '')}</div>`).join('') : '<div>No active crashes or road closures in this area</div>';
      } catch (_) {
        const status = root.querySelector('.editor-traffic-status');
        if (status) status.textContent = 'Area selected · live preview unavailable';
      }
    }
  },

  // Same rules as player.js ripleyKeyboardConfig. Kept here because the editor
  // page does not load the player script.
  normalizeKeyboardDock(raw) {
    raw = raw && typeof raw === 'object' ? raw : {};
    const mode = raw.mode === 'overlay' || raw.mode === 'custom' ? raw.mode : 'shift';
    let idle = Number(raw.idle_seconds);
    if (!Number.isFinite(idle)) idle = 30;
    idle = Math.max(5, Math.min(600, idle));
    let duration = Number(raw.duration_ms);
    if (!Number.isFinite(duration)) duration = 250;
    duration = Math.max(0, Math.min(2000, Math.round(duration)));
    if (raw.animate === false) duration = 0;
    let scale = Number(raw.key_scale);
    if (!Number.isFinite(scale)) scale = 1;
    scale = Math.max(0.6, Math.min(1.6, scale));
    const color = v => /^#[0-9a-fA-F]{3,8}$/.test(String(v || '')) ? String(v) : '';
    return {
      mode, idle, duration, animate: raw.animate !== false,
      panel: raw.panel === 'centered' || raw.panel === 'full' ? raw.panel : 'placed',
      key_color: color(raw.key_color), key_text: color(raw.key_text), panel_color: color(raw.panel_color),
      key_scale: scale,
      show: raw.show === 'always' ? 'always' : 'typing',
    };
  },

  _keyboardWidgets() {
    return (this.currentLayout?.widgets || []).filter(w => (w.type || w.widget_type) === 'keyboard');
  },

  _keyboardMode() {
    const kb = this._keyboardWidgets()[0];
    return this.normalizeKeyboardDock(kb?.props?.dock).mode;
  },

  _keyboardDock() {
    const kb = this._keyboardWidgets()[0];
    return this.normalizeKeyboardDock(kb?.props?.dock);
  },

  _keyboardShownOpen() {
    return this.keyboardPreview === 'open' || this._keyboardDock().show === 'always';
  },

  _keyboardEditingOpen() {
    return this._keyboardShownOpen() && this._keyboardMode() === 'custom';
  },

  // Closed geometry stays on the widget. Custom open edits go to props.open_state.
  _keyboardEditBox(w) {
    if (!w) return w;
    if (!this._keyboardEditingOpen()) return w;
    w.props = w.props || {};
    const o = w.props.open_state;
    if (!o || typeof o !== 'object' || Array.isArray(o)) {
      w.props.open_state = { x: Number(w.x) || 0, y: Number(w.y) || 0, w: Number(w.w) || 0, h: Number(w.h) || 0, hidden: false };
    }
    return w.props.open_state;
  },

  displayBox(w) {
    const custom = this._keyboardEditingOpen();
    const o = w && w.props && w.props.open_state;
    const num = (v, fallback) => {
      const n = Number(v);
      return Number.isFinite(n) ? n : fallback;
    };
    if (custom && o && !o.hidden && typeof o === 'object') {
      return {
        x: num(o.x, Number(w.x) || 0), y: num(o.y, Number(w.y) || 0),
        w: num(o.w, Number(w.w) || 1), h: num(o.h, Number(w.h) || 1),
        hidden: false,
      };
    }
    return {
      x: Number(w?.x) || 0, y: Number(w?.y) || 0,
      w: Number(w?.w) || 1, h: Number(w?.h) || 1,
      hidden: !!(custom && o && o.hidden),
    };
  },

  _codeCanvasSize() {
    const previewFrame = (typeof RipleyInteractive !== 'undefined') ? this._previewViewport() : null;
    if (previewFrame) return { width: previewFrame.width, height: previewFrame.height };
    const portrait = this.currentLayout && this.currentLayout.canvas_orientation === 'portrait';
    return portrait ? { width: 1080, height: 1920 } : { width: 1920, height: 1080 };
  },

  _isCodeWidget(w) {
    const type = w && (w.type || w.widget_type);
    return !!(window.ScreentraCodeDraw && ScreentraCodeDraw.isCodeType(type));
  },

  _codePayload(w) {
    const p = (w && w.props) || {};
    if (window.ElementRegistry && ElementRegistry.displayText) return ElementRegistry.displayText(p) || p.text || '';
    return p.text || p.content || '';
  },

  _codeBoxAspect(w) {
    if (!this._isCodeWidget(w) || !window.ScreentraCodeDraw) return 1;
    return ScreentraCodeDraw.widgetAspect(w, this._codeCanvasSize(), 'percent', this._codePayload(w));
  },

  _fitCodeBox(box, w) {
    if (!this._isCodeWidget(w) || !window.ScreentraCodeDraw) return box;
    return ScreentraCodeDraw.fitBox(box, this._codeBoxAspect(w), {
      canvas: this._codeCanvasSize(),
      unit: 'percent',
      minW: 6,
      minH: 5,
    });
  },

  _commitCodeFit(w) {
    if (!this._isCodeWidget(w)) return false;
    const box = this._keyboardEditBox(w);
    const fitted = this._fitCodeBox(box, w);
    if (!ScreentraCodeDraw.boxesDiffer(box, fitted)) return false;
    box.x = fitted.x;
    box.y = fitted.y;
    box.w = fitted.w;
    box.h = fitted.h;
    return true;
  },

  _keyboardMotionMs() {
    const dock = this._keyboardDock();
    if (dock.animate === false) return 0;
    try {
      if (window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches) return 0;
    } catch (e) {}
    return dock.duration;
  },

  _writeKeyboardDock(patch) {
    this._keyboardWidgets().forEach(w => {
      w.props = w.props || {};
      w.props.dock = Object.assign({}, w.props.dock || {}, patch);
    });
    this.saveCurrent();
  },

  _textEntryWidget(w) {
    const type = w && (w.type || w.widget_type);
    return type === 'textbox' || type === 'directory-person' || type === 'keyboard';
  },

  _layoutHasTextInput() {
    return (this.currentLayout?.widgets || []).some(w => {
      const type = w.type || w.widget_type;
      return type === 'textbox' || type === 'directory-person';
    });
  },

  _markKeyboardPreviewManual() {
    this._keyboardPreviewManual = true;
    this._keyboardPreviewAuto = false;
  },

  _syncKeyboardPreviewForSelection() {
    const wantsOpen = this._textEntryWidget(this.selectedWidget) && this._keyboardWidgets().length > 0;
    if (wantsOpen) {
      this._scrollKeyboardSection = true;
      if (this.keyboardPreview !== 'open') {
        this._keyboardPreviewAuto = true;
        this._setKeyboardPreview('open');
        return;
      }
      this.renderProps();
      return;
    }
    if (this._keyboardPreviewAuto && !this._keyboardPreviewManual && this.keyboardPreview === 'open') {
      this._keyboardPreviewAuto = false;
      this._setKeyboardPreview('closed');
    }
  },

  _toggleKeyboardPreviewManual() {
    if (!this._keyboardWidgets().length) return;
    this._markKeyboardPreviewManual();
    this._setKeyboardPreview(this.keyboardPreview === 'open' ? 'closed' : 'open');
  },

  _addKeyboardWidget() {
    if (!this.currentLayout || this._keyboardWidgets().length) return;
    const id = this.uid();
    const widget = this.makeLayoutWidget('keyboard', id, 4, 64);
    widget.w = 92;
    widget.h = 32;
    widget.y = 66;
    const existingZ = (this.currentLayout.widgets || []).reduce((max, item) => Math.max(max, Number(item.z) || 0), -1);
    widget.z = existingZ + 1;
    (this.currentLayout.widgets = this.currentLayout.widgets || []).push(widget);
    this.selectedWidgetId = id;
    this.selectedWidgetIds = [id];
    this.selectedWidget = widget;
    this.paneMode = 'widget';
    this._keyboardPreviewAuto = true;
    this._keyboardPreviewManual = false;
    this.keyboardPreview = 'open';
    this._scrollKeyboardSection = true;
    this.saveCurrent();
    this.renderCanvas();
    this.renderProps();
  },

  _keyboardSectionHtml() {
    const widgets = this.currentLayout?.widgets || [];
    const hasKeyboard = widgets.some(w => (w.type || w.widget_type) === 'keyboard');
    if (!hasKeyboard) return '';
    const rawDock = (widgets.find(w => (w.type || w.widget_type) === 'keyboard')?.props?.dock) || {};
    const dock = this.normalizeKeyboardDock(rawDock);
    const preview = this._keyboardShownOpen() ? 'open' : 'closed';
    const fieldStyle = 'width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);';
    const idleShown = Number.isFinite(Number(rawDock.idle_seconds)) ? Number(rawDock.idle_seconds) : 30;
    const durationShown = Number.isFinite(Number(rawDock.duration_ms)) ? Number(rawDock.duration_ms) : 250;
    const scaleShown = Number.isFinite(Number(rawDock.key_scale)) ? Number(rawDock.key_scale) : 1;
    return `
      <details class="tpl-prop-section" open data-keyboard-section>
        <summary><span>On-screen keyboard</span><small>${preview === 'open' ? 'Keyboard open' : 'Keyboard closed'}</small></summary>
        <div class="tpl-prop-section-body">
          <div class="prop-group" style="display:flex;gap:.5rem;">
            <button type="button" data-keyboard-preview="closed" class="btn ${preview === 'closed' ? 'btn-primary' : 'btn-secondary'}" style="flex:1;">Keyboard closed</button>
            <button type="button" data-keyboard-preview="open" class="btn ${preview === 'open' ? 'btn-primary' : 'btn-secondary'}" style="flex:1;">Keyboard open</button>
          </div>
          <div class="prop-group"><label>Show the keyboard</label>
            <select data-keyboard-dock="show" class="select" style="${fieldStyle}">
              <option value="typing" ${dock.show !== 'always' ? 'selected' : ''}>Show when typing</option>
              <option value="always" ${dock.show === 'always' ? 'selected' : ''}>Always open</option>
            </select>
            <small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">${dock.show === 'always' ? 'The kiosk keeps the keyboard docked from page load, in this Keyboard open arrangement, and does not hide it. A scan box still ignores the keyboard.' : 'The keyboard stays hidden until someone taps a text field, then slides away after they stop typing.'}</small>
          </div>
          <div class="prop-group"><label>When a text field is focused</label>
            <select data-keyboard-dock="mode" class="select" style="${fieldStyle}">
              <option value="shift" ${dock.mode === 'shift' ? 'selected' : ''}>Shift content up</option>
              <option value="overlay" ${dock.mode === 'overlay' ? 'selected' : ''}>Cover the bottom</option>
              <option value="custom" ${dock.mode === 'custom' ? 'selected' : ''}>Custom arrangement</option>
            </select>
            <small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">${dock.mode === 'custom' ? 'In Keyboard open, drag, resize, or hide widgets. Anything you leave alone keeps its closed place.' : 'Shift slides the focused field above the keyboard. Overlay leaves the layout where it is and covers the bottom.'}</small>
          </div>
          <div class="prop-row" style="display:flex;gap:8px;">
            <div class="prop-group" style="flex:1;"><label>Idle close (seconds)</label><input type="number" min="5" max="600" step="1" data-keyboard-dock="idle_seconds" value="${idleShown}" class="text-input" style="${fieldStyle}"></div>
            <div class="prop-group" style="flex:1;"><label>Slide (ms)</label><input type="number" min="0" max="2000" step="10" data-keyboard-dock="duration_ms" value="${durationShown}" class="text-input" style="${fieldStyle}"></div>
          </div>
          <div class="prop-group"><label style="display:flex;align-items:center;gap:.5rem;cursor:pointer;"><input type="checkbox" data-keyboard-dock="animate" ${rawDock.animate === false ? '' : 'checked'}> <span>Animate between closed and open</span></label><small class="tpl-field-help" style="display:block;color:#888;">About 250ms ease-out. Turning this off, or a reduced-motion setting, snaps instead. Toggling the preview plays the same animation.</small></div>
          <div class="prop-group"><label>Panel</label>
            <select data-keyboard-dock="panel" class="select" style="${fieldStyle}">
              <option value="placed" ${dock.panel === 'placed' ? 'selected' : ''}>As placed</option>
              <option value="full" ${dock.panel === 'full' ? 'selected' : ''}>Full width</option>
              <option value="centered" ${dock.panel === 'centered' ? 'selected' : ''}>Centered</option>
            </select>
            <small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">Used while the keyboard is open in shift and overlay. Custom uses the keyboard's place on the canvas.</small>
          </div>
          <div class="prop-row" style="display:flex;gap:8px;">
            <div class="prop-group" style="flex:1;"><label>Key color</label><input type="color" data-keyboard-dock="key_color" value="${this.esc(/^#[0-9a-fA-F]{6}$/.test(String(dock.key_color || '')) ? dock.key_color : '#334155')}" style="width:100%;height:36px;padding:0;border:0;background:transparent;"></div>
            <div class="prop-group" style="flex:1;"><label>Key text</label><input type="color" data-keyboard-dock="key_text" value="${this.esc(/^#[0-9a-fA-F]{6}$/.test(String(dock.key_text || '')) ? dock.key_text : '#ffffff')}" style="width:100%;height:36px;padding:0;border:0;background:transparent;"></div>
            <div class="prop-group" style="flex:1;"><label>Panel</label><input type="color" data-keyboard-dock="panel_color" value="${this.esc(/^#[0-9a-fA-F]{6}$/.test(String(dock.panel_color || '')) ? dock.panel_color : '#0f172a')}" style="width:100%;height:36px;padding:0;border:0;background:transparent;"></div>
          </div>
          <div class="prop-group"><label>Key size <span data-keyboard-scale-readout>${scaleShown.toFixed(2)}</span></label><input type="range" min="0.6" max="1.6" step="0.05" data-keyboard-dock="key_scale" value="${scaleShown}" style="width:100%;"></div>
        </div>
      </details>`;
  },

  _keyboardPopoverHtml() {
    const widgets = this.currentLayout?.widgets || [];
    const rawDock = (widgets.find(w => (w.type || w.widget_type) === 'keyboard')?.props?.dock) || {};
    const dock = this.normalizeKeyboardDock(rawDock);
    const field = 'width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);';
    const idle = Number.isFinite(Number(rawDock.idle_seconds)) ? Number(rawDock.idle_seconds) : 30;
    const duration = Number.isFinite(Number(rawDock.duration_ms)) ? Number(rawDock.duration_ms) : 250;
    const scale = Number.isFinite(Number(rawDock.key_scale)) ? Number(rawDock.key_scale) : 1;
    const color = value => /^#[0-9a-fA-F]{6}$/.test(String(value || '')) ? value : '';
    return `
      <div class="prop-group"><label>Show the keyboard</label>
        <select data-keyboard-dock="show" class="select" style="${field}">
          <option value="typing" ${dock.show !== 'always' ? 'selected' : ''}>Show when typing</option>
          <option value="always" ${dock.show === 'always' ? 'selected' : ''}>Always open</option>
        </select>
      </div>
      <div class="prop-group"><label>When a text field is focused</label>
        <select data-keyboard-dock="mode" class="select" style="${field}">
          <option value="shift" ${dock.mode === 'shift' ? 'selected' : ''}>Shift content up</option>
          <option value="overlay" ${dock.mode === 'overlay' ? 'selected' : ''}>Cover the bottom</option>
          <option value="custom" ${dock.mode === 'custom' ? 'selected' : ''}>Custom arrangement</option>
        </select>
      </div>
      <div class="prop-row" style="display:flex;gap:8px;">
        <div class="prop-group" style="flex:1;"><label>Idle close (seconds)</label><input type="number" min="5" max="600" step="1" data-keyboard-dock="idle_seconds" value="${idle}" class="text-input" style="${field}"></div>
        <div class="prop-group" style="flex:1;"><label>Slide (ms)</label><input type="number" min="0" max="2000" step="10" data-keyboard-dock="duration_ms" value="${duration}" class="text-input" style="${field}"></div>
      </div>
      <div class="prop-group"><label>Key size <span data-keyboard-scale-readout>${scale.toFixed(2)}</span></label><input type="range" min="0.6" max="1.6" step="0.05" data-keyboard-dock="key_scale" value="${scale}" style="width:100%;"></div>
      <div class="prop-row" style="display:flex;gap:8px;">
        <div class="prop-group" style="flex:1;"><label>Key color</label><input type="color" data-keyboard-dock="key_color" value="${this.esc(color(dock.key_color) || '#334155')}" style="width:100%;height:36px;padding:0;border:0;background:transparent;"></div>
        <div class="prop-group" style="flex:1;"><label>Key text</label><input type="color" data-keyboard-dock="key_text" value="${this.esc(color(dock.key_text) || '#ffffff')}" style="width:100%;height:36px;padding:0;border:0;background:transparent;"></div>
        <div class="prop-group" style="flex:1;"><label>Panel</label><input type="color" data-keyboard-dock="panel_color" value="${this.esc(color(dock.panel_color) || '#0f172a')}" style="width:100%;height:36px;padding:0;border:0;background:transparent;"></div>
      </div>`;
  },

  _wireKeyboardDockControls(root) {
    if (!root) return;
    root.querySelectorAll('[data-keyboard-dock]').forEach(el => {
      if (el.dataset.keyboardWired === '1') return;
      el.dataset.keyboardWired = '1';
      const write = () => {
        const key = el.getAttribute('data-keyboard-dock');
        const patch = {};
        if (el.type === 'checkbox') patch[key] = !!el.checked;
        else if (key === 'idle_seconds' || key === 'duration_ms' || key === 'key_scale') patch[key] = Number(el.value);
        else patch[key] = el.value;
        this._writeKeyboardDock(patch);
        const readout = root.querySelector('[data-keyboard-scale-readout]');
        if (readout && key === 'key_scale') readout.textContent = Number(el.value).toFixed(2);
        this.renderCanvas();
        if (key === 'show' && el.value === 'always') this.keyboardPreview = 'open';
        if (key === 'mode' || key === 'show' || key === 'key_color' || key === 'key_text' || key === 'panel_color') this.renderProps();
        this._updateKeyboardToolbar();
      };
      el.onchange = write;
      if (el.type === 'range') el.oninput = write;
    });
  },

  _bindKeyboardToolbar() {
    if (this._keyboardToolbarBound || !document.getElementById) return;
    const toggle = document.getElementById('keyboard-preview-toggle');
    const arrow = document.getElementById('keyboard-settings-toggle');
    const pop = document.getElementById('keyboard-settings-popover');
    const resolution = document.getElementById('canvas-preview-resolution');
    if (!toggle || !arrow || !pop) return;
    this._keyboardToolbarBound = true;
    toggle.addEventListener('click', () => {
      if (toggle.dataset.mode === 'add') this._addKeyboardWidget();
      else this._toggleKeyboardPreviewManual();
    });
    arrow.addEventListener('click', (event) => {
      event.stopPropagation();
      const open = pop.hidden;
      pop.hidden = !open;
      arrow.setAttribute('aria-expanded', open ? 'true' : 'false');
      if (open) {
        pop.innerHTML = this._keyboardPopoverHtml();
        this._wireKeyboardDockControls(pop);
      }
    });
    document.addEventListener('click', (event) => {
      const bar = document.getElementById('keyboard-toolbar');
      if (!bar || bar.contains(event.target)) return;
      pop.hidden = true;
      arrow.setAttribute('aria-expanded', 'false');
    });
    if (resolution) resolution.addEventListener('change', () => {
      this.previewResolution = resolution.value;
      this.renderCanvas();
      this.renderProps();
    });
  },

  _updateKeyboardToolbar() {
    if (!document.getElementById) return;
    this._bindKeyboardToolbar();
    const bar = document.getElementById('keyboard-toolbar');
    const toggle = document.getElementById('keyboard-preview-toggle');
    const arrow = document.getElementById('keyboard-settings-toggle');
    const resolution = document.getElementById('canvas-preview-resolution');
    if (resolution && typeof RipleyInteractive !== 'undefined') {
      const current = this.previewResolution || '1080p';
      const options = RipleyInteractive.RESOLUTIONS.map(item => `<option value="${item.id}" ${item.id === current ? 'selected' : ''}>${item.label}</option>`).join('');
      if (resolution.dataset.options !== options) {
        resolution.innerHTML = options;
        resolution.dataset.options = options;
      }
      resolution.value = current;
    }
    if (!bar || !toggle) return;
    const hasKeyboard = this._keyboardWidgets().length > 0;
    const hasText = this._layoutHasTextInput();
    bar.hidden = !(hasKeyboard || hasText);
    if (!hasKeyboard) {
      toggle.dataset.mode = 'add';
      toggle.textContent = '⌨ Add keyboard';
      toggle.title = 'Add an on-screen keyboard';
      if (arrow) arrow.hidden = true;
      return;
    }
    toggle.dataset.mode = 'preview';
    const always = this._keyboardDock().show === 'always';
    const open = always || this.keyboardPreview === 'open';
    toggle.textContent = always ? '⌨ Keyboard: Always open' : (open ? '⌨ Keyboard: Open' : '⌨ Keyboard: Closed');
    toggle.title = 'Preview keyboard (K)';
    toggle.setAttribute('aria-pressed', open ? 'true' : 'false');
    if (arrow) arrow.hidden = false;
  },

  _setKeyboardPreview(next) {
    const canvas = this.el && this.el.canvas;
    const first = new Map();
    if (canvas) {
      canvas.querySelectorAll('.interactive-widget').forEach(n => {
        let opacity = '1';
        try { opacity = getComputedStyle(n).opacity; } catch (e) {}
        first.set(n.dataset.id, { rect: n.getBoundingClientRect(), opacity });
      });
    }
    this.keyboardPreview = (next === 'open' || this._keyboardDock().show === 'always') ? 'open' : 'closed';
    this._updateKeyboardToolbar();
    this.renderCanvas();
    this.renderProps();
    const ms = this._keyboardMotionMs();
    if (!canvas || !ms || !first.size) return;
    const nodes = Array.from(canvas.querySelectorAll('.interactive-widget'));
    const base = new Map();
    nodes.forEach(n => {
      const prev = first.get(n.dataset.id);
      if (!prev) return;
      const b = n.getBoundingClientRect();
      const dx = prev.rect.left - b.left;
      const dy = prev.rect.top - b.top;
      base.set(n, { transform: n.style.transform || '', opacity: n.style.opacity });
      n.style.transition = 'none';
      n.style.opacity = prev.opacity;
      if (dx || dy) n.style.transform = `translate(${dx}px, ${dy}px) ${n.style.transform || ''}`;
    });
    requestAnimationFrame(() => requestAnimationFrame(() => {
      nodes.forEach(n => {
        const home = base.get(n);
        if (!home) return;
        n.style.transition = `transform ${ms}ms ease-out, opacity ${ms}ms ease-out`;
        n.style.transform = home.transform;
        n.style.opacity = home.opacity;
      });
    }));
  },

  renderLayoutWidget(w) {
    const selectedIds = this._selectionIds();
    const sel = selectedIds.includes(w.id) ? (selectedIds.length > 1 ? (w.id === this.selectedWidgetId ? 'selected multi-selected primary-selected' : 'selected multi-selected') : 'selected') : '';
    const editorType = this._editorWidgetType(w);
    const label = w.props?._addon_label || (editorType === 'data-table-display' ? 'Data table' : (this.getWidgetLabel ? this.getWidgetLabel(editorType) : editorType));
    const rotation = Math.max(-180, Math.min(180, Number.isFinite(Number(w.props?.rotation)) ? Number(w.props.rotation) : 0));
    const shown = this.displayBox(w);
    // Closed geometry and the keyboard-open override are both clamped before they become CSS.
    const width = Math.max(0.1, Math.min(100, Number(w.w) || 1));
    const height = Math.max(0.1, Math.min(100, Number(w.h) || 1));
    const openWidth = Math.max(0.1, Math.min(100, Number(w.props?.open_state?.w ?? w.w) || 1));
    const openHeight = Math.max(0.1, Math.min(100, Number(w.props?.open_state?.h ?? w.h) || 1));
    const useOpen = this._keyboardEditingOpen() && w.props?.open_state && !w.props.open_state.hidden;
    let x = Math.max(0, Math.min(100, Number(useOpen ? (w.props.open_state.x ?? w.x) : w.x) || 0));
    let y = Math.max(0, Math.min(100, Number(useOpen ? (w.props.open_state.y ?? w.y) : w.y) || 0));
    let drawWidth = useOpen ? openWidth : width;
    let drawHeight = useOpen ? openHeight : height;
    if (this._isCodeWidget(w)) {
      const fitted = this._fitCodeBox({ x, y, w: drawWidth, h: drawHeight }, w);
      x = fitted.x;
      y = fitted.y;
      drawWidth = fitted.w;
      drawHeight = fitted.h;
    }
    const previewOpen = this._keyboardShownOpen();
    const isKeyboard = (w.type || w.widget_type) === 'keyboard';
    const sharedInteractive = typeof RipleyInteractive !== 'undefined' && ['button', 'dropdown', 'radio', 'checkbox', 'checkbox-list', 'textbox', 'directory-person', 'keyboard', 'scanner-input'].includes(w.type);
    const previewFrame = sharedInteractive ? this._previewViewport() : null;
    const previewLayout = sharedInteractive ? this._previewLayout() : null;
    let touchBadge = '';
    if (sharedInteractive && previewFrame && RipleyInteractive.isModern(previewLayout)) {
      const theme = RipleyInteractive.normalizeTheme(previewLayout);
      const unit = RipleyInteractive.unitScale(previewLayout, previewFrame);
      const cssHeight = (drawHeight / 100) * previewFrame.height;
      if (theme.touch && cssHeight + 0.5 < theme.min_touch * unit) touchBadge += '<span class="ix-touch-warn">Below touch size</span>';
      const labelText = String(w.props?.label || '');
      if (labelText.length > 28 && cssHeight < theme.min_touch * unit * 1.4) touchBadge += '<span class="ix-touch-warn" style="top:18px;background:#fb923c;">Text shrinks</span>';
    }
    if (isKeyboard && previewOpen && this._keyboardMode() !== 'custom') {
      const panel = this._keyboardDock().panel;
      if (panel === 'full') { x = 0; drawWidth = 100; }
      else if (panel === 'centered') { x = 10; drawWidth = 80; }
    }
    const dockClosed = isKeyboard && !previewOpen;
    const z = Math.max(0, Math.min(100000, Number(w.z) || 0));
    const transform = dockClosed ? `translateY(110%) rotate(${rotation}deg)` : `rotate(${rotation}deg)`;
    const opacity = dockClosed ? 0 : (shown.hidden ? 0.2 : 1);
    const events = dockClosed ? 'none' : 'auto';
    const choiceShell = sharedInteractive && RipleyInteractive.choiceStyled && RipleyInteractive.choiceStyled(w);
    const modernShell = choiceShell || (sharedInteractive && previewLayout && RipleyInteractive.isModern(previewLayout));
    return `<div class="interactive-widget${modernShell ? ' ix-shell' : ''} ${this.esc(sel)}" data-id="${this.esc(w.id)}" data-type="layout" data-wtype="${this.esc(w.type || w.widget_type || '')}" style="left:${x}%;top:${y}%;width:${drawWidth}%;height:${drawHeight}%;z-index:${z};transform:${transform};transform-origin:center center;opacity:${opacity};pointer-events:${events};will-change:transform,opacity">
      <div class="interactive-widget-content${sharedInteractive ? ' ix-shared' : ''}${modernShell ? ' ix-shell-clip' : ''}"${w.type === 'button' ? ` style="opacity:${this._buttonOpacityPercent(w.props?.opacity) / 100};"` : ''}>${this.layoutWidgetInner(w)}</div>
      ${touchBadge}
      <div class="rotation-handle" title="Drag to rotate" aria-label="Drag to rotate">↻</div>
      ${this.ixDataLinkLabelHtml ? this.ixDataLinkLabelHtml(w, label) : `<div class="interactive-widget-label"><span class="interactive-widget-label-text">${this.esc(label)}</span><span class="interactive-widget-label-arrow interactive-widget-label-arrow-ne"></span><span class="interactive-widget-label-arrow interactive-widget-label-arrow-sw"></span></div>`}
      <div class="resize-handle nw"></div>
      <div class="resize-handle n"></div>
      <div class="resize-handle ne"></div>
      <div class="resize-handle e"></div>
      <div class="resize-handle se"></div>
      <div class="resize-handle s"></div>
      <div class="resize-handle sw"></div>
      <div class="resize-handle w"></div>
    </div>`;
  },

  _trafficTemplatePreviewHtml(w) {
    const p = w.props || {};
    const elements = Array.isArray(p.template_elements) ? p.template_elements : [];
    if (!elements.length) return null;
    let designW = Math.max(1, Number(p.template_width) || 760);
    let designH = Math.max(1, Number(p.template_height) || 428);
    const labels = { traffic_summary: '3 traffic events', traffic_incidents: '1', traffic_crashes_closures: 'Crash on I-80 eastbound', traffic_closures: '1', traffic_delays: '1', traffic_event_road: 'US-22', traffic_event_direction: 'eastbound', traffic_event_description: 'Traffic event', traffic_event_category: 'delay', traffic_event_distance: '4.2 mi', traffic_event_map: 'Event map' };
    const repeatGroupFor = el => el.repeat?.group || el.repeat?.group_id || el.repeat_group || el.repeatGroup || null;
    const liveEvents = Array.isArray(p._traffic_data?.events) ? p._traffic_data.events : null;
    const availableEvents = liveEvents ? liveEvents.length : 3;
    const repeatModeFor = el => repeatGroupFor(el) && (!el.repeat?.mode || el.repeat.mode === 'none') ? 'rows' : (el.repeat?.mode || 'none');
    const repeatOrderFor = el => String(el.repeat?.order || '').toLowerCase().replace(/_/g, '-') === 'bottom-up' ? 'bottom-up' : 'top-down';
    const countFor = el => {
      const group = repeatGroupFor(el);
      if (!group) return 1;
      const rep = el.repeat || {};
      const requested = Math.max(1, Math.min(10, Number(p.max_events) || Number(rep.count) || 3));
      const hide = rep.hide_if_empty === true || String(rep.hide_if_empty).toLowerCase() === 'true' || p.hide_if_empty === true;
      if (liveEvents && hide && availableEvents === 0) return 0;
      return liveEvents ? Math.min(requested, availableEvents) : requested;
    };
    const sizingCountFor = el => {
      const actual = countFor(el);
      const rep = el.repeat || {};
      const group = repeatGroupFor(el);
      if (!group) return actual;
      const groupPreservesSize = elements.some(item => repeatGroupFor(item) === group && (item.repeat?.preserve_size === true || String(item.repeat?.preserve_size).toLowerCase() === 'true'));
      if (!groupPreservesSize) return actual;
      const requested = Math.max(1, Math.min(10, Number(p.max_events) || Number(rep.count) || 3));
      return Math.max(actual, requested);
    };
    const groups = {};
    elements.forEach(el => {
      const group = repeatGroupFor(el);
      if (!group) return;
      const rep = el.repeat || {};
      const m = groups[group] || (groups[group] = { minX: Infinity, minY: Infinity, maxX: -Infinity, maxY: -Infinity, gapX: Number(rep.gap_x) || 0, gapY: Number(rep.gap_y) || 0 });
      const x = Number(el.x) || 0, y = Number(el.y) || 0, width = Number(el.width) || 120, height = Number(el.height) || 60;
      m.minX = Math.min(m.minX, x); m.minY = Math.min(m.minY, y); m.maxX = Math.max(m.maxX, x + width); m.maxY = Math.max(m.maxY, y + height);
      m.gapX = Number(rep.gap_x) || m.gapX; m.gapY = Number(rep.gap_y) || m.gapY;
    });
    const positionFor = (el, index) => {
      const group = repeatGroupFor(el), m = group && groups[group];
      const x = Number(el.x) || 0, y = Number(el.y) || 0;
      if (!m) return { x, y };
      const mode = repeatModeFor(el);
      const order = repeatOrderFor(el);
      if (index === 0 && order !== 'bottom-up') return { x, y };
      if (mode === 'columns') return { x: x + index * ((m.maxX - m.minX) + m.gapX), y };
      const step = (m.maxY - m.minY) + m.gapY;
      if (order === 'bottom-up') {
        const requiredHeight = m.maxY + Math.max(0, sizingCountFor(el) - 1) * step;
        const canvasHeight = Math.max(Number(p.template_height) || 0, requiredHeight);
        return { x, y: canvasHeight - (m.maxY - m.minY) + y - m.minY - index * step };
      }
      return { x, y: y + index * step };
    };
    elements.forEach(el => {
      for (let index = 0; index < sizingCountFor(el); index++) {
        const pos = positionFor(el, index);
        designW = Math.max(designW, pos.x + (Number(el.width) || 120));
        designH = Math.max(designH, pos.y + (Number(el.height) || 60));
      }
    });
        const html = elements.slice().sort((a, b) => (Number(a.z) || 0) - (Number(b.z) || 0)).flatMap(el => {
      const ep = el.props || {};
      const count = countFor(el);
      return Array.from({ length: count }, (_, index) => {
        const pos = positionFor(el, index);
        const width = Number(el.width) || 120, height = Number(el.height) || 60;
        const key = ep.variable_key || '';
        const fs = Number(ep.font_size) || 26;
        const text = key && labels[key] != null ? labels[key] : (ep.text || ep.default_text || 'Traffic');
        const align = ep.align === 'left' ? 'flex-start' : (ep.align === 'right' ? 'flex-end' : 'center');
        let elementStyle = `position:absolute;left:${pos.x / designW * 100}%;top:${pos.y / designH * 100}%;width:${width / designW * 100}%;height:${height / designH * 100}%;display:flex;align-items:center;justify-content:${align};overflow:hidden;color:${this.esc(ep.color || '#fff')};font-size:${this.templateEditorFontCss(fs, designW, designH)};font-weight:800;line-height:1.08;text-align:${this.esc(ep.align || 'center')};`;
        let content = this.esc(text);
        let fitAttrs = '';
        if (['variable_text', 'variable_icon', 'variable', 'date'].includes(el.type) && ep.variable_source === 'traffic' && key === 'traffic_event_map') {
          elementStyle += 'padding:0;background:#0f172a;';
          content = '<span style="display:block;position:relative;width:100%;height:100%;overflow:hidden;background:#0f172a;"><img src="/api/addons/screentra.traffic/public/map/image?lat=40.4406&lon=-79.9959&category=crash" alt="Sample traffic event map" style="display:block;width:100%;height:100%;object-fit:cover;" onerror="this.style.display=\'none\';this.nextElementSibling.style.display=\'flex\';"><span style="display:none;align-items:center;justify-content:center;width:100%;height:100%;font-size:42%;background:linear-gradient(135deg,#243447,#0f172a);color:#f8fafc;">🗺️</span></span>';
        } else if (['variable_text', 'variable', 'date'].includes(el.type) && ep.variable_source === 'traffic') {
          const fitGroup = repeatGroupFor(el) || `traffic-${el.type || 'variable'}-${index}`;
          content = `<span class="ripley-template-variable-text" style="display:block;width:100%;max-width:100%;max-height:100%;overflow-wrap:anywhere;word-break:break-word;line-height:1.08;">${content}</span>`;
          elementStyle += 'white-space:normal;overflow-wrap:anywhere;word-break:break-word;';
          fitAttrs = ` data-ripley-fit-text="1" data-ripley-fit-group="${this.esc(fitGroup)}"`;
        }
        if (el.type === 'image') {
          const imageBaseRadius = Number(ep.radius ?? 0) || 0;
          const imageRadius = `${Number(ep.radius_tl ?? imageBaseRadius)||0}px ${Number(ep.radius_tr ?? imageBaseRadius)||0}px ${Number(ep.radius_br ?? imageBaseRadius)||0}px ${Number(ep.radius_bl ?? imageBaseRadius)||0}px`;
          const imageFit = ['contain', 'cover', 'fill', 'none', 'scale-down'].includes(ep.fit) ? ep.fit : 'contain';
          elementStyle += `border-radius:${imageRadius};clip-path:inset(0 round ${imageRadius});-webkit-clip-path:inset(0 round ${imageRadius});`;
          content = ep.url ? `<img src="${this.esc(ep.url)}" alt="${this.esc(ep.alt || '')}" style="display:block;width:100%;height:100%;object-fit:${imageFit};border-radius:${imageRadius};clip-path:inset(0 round ${imageRadius});-webkit-clip-path:inset(0 round ${imageRadius});">` : '🖼️ Image';
        } else if (el.type === 'rectangle') {
          const shape = ep.shape || 'rectangle';
          const opacity = Math.max(0, Math.min(100, Number(ep.opacity == null ? 100 : ep.opacity))) / 100;
          const baseRadius = Number(ep.radius ?? 0) || 0;
          const radius = shape === 'circle' ? '50%' : (shape === 'pill' ? '999px' : `${Number(ep.radius_tl ?? baseRadius)||0}px ${Number(ep.radius_tr ?? baseRadius)||0}px ${Number(ep.radius_br ?? baseRadius)||0}px ${Number(ep.radius_bl ?? baseRadius)||0}px`);
          const clipMap = { triangle: 'polygon(50% 0%, 0% 100%, 100% 100%)', diamond: 'polygon(50% 0%, 100% 50%, 50% 100%, 0% 50%)', hexagon: 'polygon(25% 0%, 75% 0%, 100% 50%, 75% 100%, 25% 100%, 0% 50%)', star: 'polygon(50% 0%, 61% 35%, 98% 35%, 68% 57%, 79% 91%, 50% 70%, 21% 91%, 32% 57%, 2% 35%, 39% 35%)', parallelogram: 'polygon(20% 0%, 100% 0%, 80% 100%, 0% 100%)', arrow: 'polygon(0% 25%, 60% 25%, 60% 0%, 100% 50%, 60% 100%, 60% 75%, 0% 75%)', plus: 'polygon(35% 0%, 65% 0%, 65% 35%, 100% 35%, 100% 65%, 65% 65%, 65% 100%, 35% 100%, 35% 65%, 0% 65%, 0% 35%, 35% 35%)', minus: 'polygon(0% 35%, 100% 35%, 100% 65%, 0% 65%)', x: 'polygon(20% 0%, 50% 30%, 80% 0%, 100% 20%, 70% 50%, 100% 80%, 80% 100%, 50% 70%, 20% 100%, 0% 80%, 30% 50%, 0% 20%)' };
          const clip = clipMap[shape] || '';
          const lineStyle = shape === 'line' ? 'height:6px;' : '';
          elementStyle += `border-radius:${radius};${clip ? `clip-path:${clip};-webkit-clip-path:${clip};` : ''}`;
          content = `<span style="position:absolute;inset:0;background:${this.esc(ep.color || '#1e293b')};opacity:${opacity};border-radius:${radius};${lineStyle}${clip ? `clip-path:${clip};-webkit-clip-path:${clip};` : ''}"></span>`;
        }
        return `<div${fitAttrs} style="${elementStyle}">${content}</div>`;
      });
    }).join('');
    return `<div class="editor-traffic-template-preview" style="position:relative;width:100%;height:100%;overflow:hidden;container-type:size;background:rgba(30,41,59,.55);">${html}</div>`;
  },

  _weatherTemplatePreviewHtml(w) {
    const p = w.props || {};
    const elements = Array.isArray(p.template_elements) ? p.template_elements : [];
    if (!elements.length) return null;
    let designW = Math.max(1, Number(p.template_width) || 760);
    let designH = Math.max(1, Number(p.template_height) || 428);
    const units = String(p.units || 'metric') === 'imperial' ? '°F' : '°C';
    const repeatGroupFor = el => el.repeat?.group || el.repeat?.group_id || el.repeat_group || el.repeatGroup || null;
    const countFor = el => repeatGroupFor(el) ? Math.max(1, Math.min(30, Number(p.shown_days) || Number(el.repeat?.count) || 4)) : Math.max(1, Math.min(30, Number(el.repeat?.count) || 1));
    const modeFor = el => repeatGroupFor(el) && (!el.repeat?.mode || el.repeat.mode === 'none') ? 'rows' : (el.repeat?.mode || 'none');
    const groupMetrics = {};
    elements.forEach(el => {
      const group = repeatGroupFor(el);
      if (!group) return;
      const m = groupMetrics[group] || (groupMetrics[group] = { minX: Infinity, minY: Infinity, maxX: -Infinity, maxY: -Infinity, gapX: Number(el.repeat?.gap_x) || 0, gapY: Number(el.repeat?.gap_y) || 0 });
      m.minX = Math.min(m.minX, Number(el.x) || 0); m.minY = Math.min(m.minY, Number(el.y) || 0);
      m.maxX = Math.max(m.maxX, (Number(el.x) || 0) + (Number(el.width) || 120)); m.maxY = Math.max(m.maxY, (Number(el.y) || 0) + (Number(el.height) || 80));
      m.gapX = Number(el.repeat?.gap_x) || m.gapX; m.gapY = Number(el.repeat?.gap_y) || m.gapY;
    });
    const repeatPosition = (el, index) => {
      const group = repeatGroupFor(el); const m = group && groupMetrics[group];
      if (!m || index === 0) return { x: Number(el.x) || 0, y: Number(el.y) || 0 };
      const mode = modeFor(el);
      return { x: (Number(el.x) || 0) + (mode === 'columns' ? index * ((m.maxX - m.minX) + m.gapX) : 0), y: (Number(el.y) || 0) + (mode === 'rows' ? index * ((m.maxY - m.minY) + m.gapY) : 0) };
    };
    elements.forEach(el => {
      const rep = el.repeat || {};
      const mode = modeFor(el);
      const count = countFor(el);
      for (let index = 0; index < count; index++) {
        const pos = repeatPosition(el, index);
        const x = pos.x;
        const y = pos.y;
        designW = Math.max(designW, x + (Number(el.width) || 120));
        designH = Math.max(designH, y + (Number(el.height) || 80));
      }
    });
    const variableText = (el, index) => {
      const props = el.props || {};
      const key = props.variable_key || 'current_temp';
      const source = props.variable_source || 'weather';
      if (source === 'date' || key === 'full_date') {
        const d = new Date(); d.setDate(d.getDate() + index);
        return d.toLocaleDateString(undefined, { weekday: 'long', month: 'short', day: 'numeric' });
      }
      if (key === 'current_temp') return index === 0 ? (units === '°F' ? '72°F' : '22°C') : (units === '°F' ? `${72 - index}°F` : `${22 - index}°C`);
      if (key === 'high_temp') return `High ${units === '°F' ? 76 - index : 24 - index}${units}`;
      if (key === 'low_temp') return `Low ${units === '°F' ? 58 - index : 14 - index}${units}`;
      if (key === 'weather_description') return ['Clear', 'Partly cloudy', 'Cloudy', 'Rain'][index % 4];
      if (key === 'weather_icon') return '';
      if (key === 'wind_speed') return `Wind ${5 + index} mph`;
      if (key === 'precip_chance') return `${index * 10}%`;
      return props.default_text || props.label || key;
    };
    const html = elements.slice().sort((a, b) => (Number(a.z) || 0) - (Number(b.z) || 0)).flatMap(el => {
      const rep = el.repeat || {};
      const mode = modeFor(el);
      const count = countFor(el);
      return Array.from({ length: count }, (_, index) => {
        const props = el.props || {};
        const pos = repeatPosition(el, index);
        const x = pos.x;
        const y = pos.y;
        const style = `position:absolute;left:${x / designW * 100}%;top:${y / designH * 100}%;width:${(Number(el.width) || 120) / designW * 100}%;height:${(Number(el.height) || 80) / designH * 100}%;z-index:${Number(el.z) || 0};display:flex;align-items:center;justify-content:${props.align === 'left' ? 'flex-start' : props.align === 'right' ? 'flex-end' : 'center'};overflow:hidden;box-sizing:border-box;color:${this.esc(props.color || '#fff')};font-size:${this.templateEditorFontCss(Number(props.font_size) || 24, designW)};`;
        let content = '';
        if (el.type === 'text') content = this.esc(props.text || 'Text box');
        else if (['variable_text', 'variable_icon', 'variable', 'date'].includes(el.type)) {
          const variableProps = props;
          const variableKey = variableProps.variable_key || '';
          const variableSource = variableProps.variable_source || 'weather';
          const baseOffset = Number(variableProps.weather_day_offset ?? variableProps.day_offset) || 0;
          const marker = ` data-weather-template-value="1" data-weather-key="${this.esc(variableKey)}" data-weather-source="${this.esc(variableSource)}" data-weather-day-offset="${baseOffset + index}"`;
          const sampleCode = [2, 3, 61, 80][index % 4];
          const iconMarkerStyle = variableKey === 'weather_icon' ? ' style="display:block;width:100%;height:100%;"' : '';
          content = `<span${marker}${iconMarkerStyle}>${variableKey === 'weather_icon' ? this._weatherIconHtml(sampleCode, false, p) : this.esc(variableText(el, index))}</span>`;
        }
        else if (el.type === 'image') {
          const imageBaseRadius = Number(props.radius ?? 0) || 0;
          const imageRadius = `${Number(props.radius_tl ?? imageBaseRadius)||0}px ${Number(props.radius_tr ?? imageBaseRadius)||0}px ${Number(props.radius_br ?? imageBaseRadius)||0}px ${Number(props.radius_bl ?? imageBaseRadius)||0}px`;
          const imageFit = ['contain', 'cover', 'fill', 'none', 'scale-down'].includes(props.fit) ? props.fit : 'contain';
          content = props.url ? `<img src="${this.esc(props.url)}" style="width:100%;height:100%;object-fit:${imageFit};border-radius:${imageRadius};">` : '🖼️';
        }
        else if (el.type === 'rectangle') content = `<span style="position:absolute;inset:0;background:${this.esc(props.color || '#1e293b')};opacity:${Math.max(0, Math.min(100, Number(props.opacity ?? 100))) / 100};border-radius:${Number(props.radius) || 0}px;"></span>`;
        else content = this.esc(props.label || el.type || '');
        return `<div class="editor-weather-template-element" style="${style}">${content}</div>`;
      }).join('');
    }).join('');
    return `<div class="editor-weather-template-preview" data-weather-preview-id="${this.esc(w.id)}" style="position:relative;display:block;flex:1 1 auto;align-self:stretch;min-height:100%;width:100%;overflow:visible;container-type:inline-size;background:rgba(15,23,42,.35);">${html}</div>`;
  },

  _calendarOverrideMatches(event, override) {
    const type = String(override?.match_type || override?.match || (override?.uid ? 'uid' : 'title')).toLowerCase();
    const value = String(override?.match_value || override?.value || (type === 'uid' ? override?.uid : override?.title) || '').trim();
    if (!value) return false;
    if (override?.source_date && String(override.source_date) !== String(event.source_date || '')) return false;
    if (type === 'uid') return String(event.uid || '').trim() === value;
    return String(event.summary || '').trim().toLocaleLowerCase() === value.toLocaleLowerCase();
  },

  _applyCalendarEditorOverrides(events, overrides, timeFormat) {
    const list = Array.isArray(overrides) ? overrides : [];
    return events.map(event => {
      const override = list.find(item => this._calendarOverrideMatches(event, item));
      if (!override) return event;
      const date = /^\d{4}-\d{2}-\d{2}$/.test(String(override.date || '')) ? String(override.date) : event.date;
      const corrected = String(override.time || '');
      const match = corrected.match(/^(\d{1,2}):(\d{2})$/);
      let time = event.time;
      if (match) {
        const hour = Number(match[1]);
        const minute = Number(match[2]);
        if (hour >= 0 && hour <= 23 && minute >= 0 && minute <= 59) {
          time = timeFormat === '24' ? `${String(hour).padStart(2, '0')}:${String(minute).padStart(2, '0')}` : `${hour % 12 || 12}:${String(minute).padStart(2, '0')} ${hour >= 12 ? 'PM' : 'AM'}`;
        }
      }
      return { ...event, date, time, override_applied: true };
    });
  },

  async _refreshCalendarEditorPreviews() {
    const layoutId = this.currentLayout?.id || '';
    const calendarTimeZone = raw => {
      const match = String(raw || '').match(/(?:^|\n)X-WR-TIMEZONE:([^\n]+)/i);
      const candidate = (match && match[1] ? match[1].trim() : '') || Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
      try { new Intl.DateTimeFormat('en-US', { timeZone: candidate }).format(); return candidate; } catch (_) { return 'UTC'; }
    };
    const calendarParts = (value, timeZone) => {
      const text = String(value || '').replace(/\r$/, '');
      const dateOnly = text.match(/^(\d{4})(\d{2})(\d{2})$/);
      if (dateOnly) return { date: `${dateOnly[1]}-${dateOnly[2]}-${dateOnly[3]}`, time: 'All day', sortTime: 0 };
      const local = text.match(/^(\d{4})(\d{2})(\d{2})T(\d{2})(\d{2})/);
      if (!local) return null;
      let date = `${local[1]}-${local[2]}-${local[3]}`, hour = Number(local[4]), minute = Number(local[5]);
      if (/Z$/i.test(text)) {
        const instant = new Date(Date.UTC(Number(local[1]), Number(local[2]) - 1, Number(local[3]), hour, minute, 0));
        const parts = new Intl.DateTimeFormat('en-US', { timeZone, year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }).formatToParts(instant).reduce((out, part) => { out[part.type] = part.value; return out; }, {});
        date = `${parts.year}-${parts.month}-${parts.day}`; hour = Number(parts.hour); minute = Number(parts.minute);
      }
      return { date, hour, minute, time: `${String(hour).padStart(2, '0')}:${String(minute).padStart(2, '0')}`, sortTime: hour * 60 + minute };
    };
    const calendarTodayKey = timeZone => { const parts = new Intl.DateTimeFormat('en-US', { timeZone, year: 'numeric', month: '2-digit', day: '2-digit' }).formatToParts(new Date()).reduce((out, part) => { out[part.type] = part.value; return out; }, {}); return `${parts.year}-${parts.month}-${parts.day}`; };
    const widgets = (this.currentLayout?.widgets || []).filter(w => w.type === 'calendar' && (w.props?.ical_url || w.props?.ical || w.props?.calendar_url || w.props?._calendar_source_configured === true));
    for (const w of widgets) {
      const selectorId = CSS.escape(w.id);
      const root = document.querySelector(`[data-calendar-preview-id="${selectorId}"]`);
      const templateRoot = document.querySelector(`[data-calendar-template-preview-id="${selectorId}"]`);
      if (!root && !templateRoot) continue;
      try {
        if (!layoutId) throw new Error('Layout must be saved before its calendar can be loaded');
        // Resolve the protected source through the server proxy. The editor
        // must not fetch the stored iCal URL directly: that is unreliable
        // across CORS boundaries and needlessly exposes the source to the UI.
        const response = await fetch(`/api/ics-proxy?layout_id=${encodeURIComponent(layoutId)}&widget_id=${encodeURIComponent(w.id)}`, { cache: 'no-store' });
        if (!response.ok) throw new Error('iCal request failed');
        const raw = (await readEditorResponseTextBounded(response, MAX_EDITOR_CALENDAR_BYTES)).replace(/\r?\n[ \t]/g, '');
        const timeZone = calendarTimeZone(raw);
        const events = [...raw.matchAll(/BEGIN:VEVENT([\s\S]*?)END:VEVENT/g)].map(m => {
          const block = m[1];
          const startMatch = block.match(/(DTSTART(?:;[^:]+)?):([^\n]+)/);
          const start = startMatch ? startMatch[2] : '';
          const uid = (block.match(/UID:(.*)/) || [,''])[1].trim();
          const summary = (block.match(/SUMMARY:(.*)/) || [,'iCal event'])[1].trim();
          const location = (block.match(/LOCATION:(.*)/) || [,''])[1].trim();
          const parsed = calendarParts(start, timeZone);
          if (!start || !parsed || !summary) return null;
          const time = parsed.time === 'All day' || w.props.time_format === '24' ? parsed.time : `${parsed.hour % 12 || 12}:${String(parsed.minute).padStart(2, '0')} ${parsed.hour >= 12 ? 'PM' : 'AM'}`;
          return { uid, source_start: start, source_date: parsed.date, date: parsed.date, sort_time: parsed.sortTime, time, summary, location };
        }).filter(Boolean);
        const timeFormat = w.props.time_format === '24' ? '24' : '12';
        const adjustedEvents = this._applyCalendarEditorOverrides(events, w.props.calendar_time_overrides, timeFormat).filter(event => event.date >= calendarTodayKey(timeZone)).sort((a, b) => a.date.localeCompare(b.date) || (Number(a.sort_time) || 0) - (Number(b.sort_time) || 0) || a.summary.localeCompare(b.summary)).slice(0, Math.max(1, Math.min(30, Number(w.props.max_events) || 5)));
        if (root) {
          root.querySelectorAll('.editor-calendar-row,.editor-calendar-empty').forEach(x => x.remove());
          const status = root.querySelector('.editor-calendar-status');
          const html = adjustedEvents.length ? adjustedEvents.map(e => `<div class="editor-calendar-row"><b>${this.esc(new Date(`${e.date}T00:00:00`).toLocaleDateString(undefined,{month:'short',day:'numeric'}))}</b><span>${this.esc(e.time)} · ${this.esc(e.summary)}${e.override_applied ? ' · corrected' : ''}</span></div>`).join('') : '<div class="editor-calendar-empty">No upcoming iCal events</div>';
          if (status) status.insertAdjacentHTML('beforebegin', html);
          if (status) status.textContent = adjustedEvents.length ? 'Live iCal preview' : 'No upcoming iCal events';
        }
        if (templateRoot) {
          templateRoot.querySelectorAll('[data-calendar-template-value]').forEach(node => {
            const event = adjustedEvents[Number(node.dataset.calendarTemplateIndex) || 0];
            const key = node.dataset.calendarTemplateValue || 'calendar_event_title';
            let value = '';
            if (event) {
              if (key === 'calendar_event_time') value = event.time || '';
              else if (key === 'calendar_event_location') value = event.location || '';
              else if (key === 'calendar_event_date') value = new Date(`${event.date}T00:00:00`).toLocaleDateString(undefined, {month:'short', day:'numeric', year:'numeric'});
              else value = event.summary || '';
            }
            node.textContent = value || 'Calendar unavailable';
          });
          const status = templateRoot.querySelector('.editor-calendar-template-status');
          if (status) status.textContent = adjustedEvents.length ? 'Live iCal preview' : 'No upcoming iCal events';
        }
      } catch (_) {
        if (root) {
          const status = root.querySelector('.editor-calendar-status');
          root.querySelectorAll('.editor-calendar-row,.editor-calendar-empty').forEach(x => x.remove());
          if (status) {
            status.insertAdjacentHTML('beforebegin', '<div class="editor-calendar-empty">iCal unavailable</div>');
            status.textContent = 'iCal unavailable · check the URL or server access';
          }
        }
        if (templateRoot) {
          templateRoot.querySelectorAll('[data-calendar-template-value]').forEach(node => { node.textContent = 'Calendar unavailable'; });
          const status = templateRoot.querySelector('.editor-calendar-template-status');
          if (status) status.textContent = 'iCal unavailable · check the calendar source';
        }
      }
    }
  },

  _calendarTemplatePreviewHtml(w) {
    const p = w.props || {};
    const elements = Array.isArray(p.template_elements) ? p.template_elements : [];
    if (!elements.length) return null;
    let designW = Math.max(1, Number(p.template_width) || 760), designH = Math.max(1, Number(p.template_height) || 428);
    const groupFor = el => el.repeat?.group || el.repeat?.group_id || el.repeat_group || el.repeatGroup || null;
    const modeFor = el => groupFor(el) && (!el.repeat?.mode || el.repeat.mode === 'none') ? 'rows' : (el.repeat?.mode || 'none');
    const hasCalendarExemplar = elements.some(el => {
      const q = el.props || {};
      const source = q.variable_source || (el.type === 'variable_icon' ? 'weather' : 'date');
      return source === 'calendar' && !groupFor(el);
    });
    const countFor = el => groupFor(el)
      ? Math.max(1, Math.min(30, (Number(p.max_events) || Number(el.repeat?.count) || 5) - (hasCalendarExemplar ? 1 : 0)))
      : Math.max(1, Math.min(30, Number(el.repeat?.count) || 1));
    const groups = {};
    elements.forEach(el => { const g = groupFor(el); if (!g) return; const r = el.repeat || {}; const m = groups[g] || (groups[g] = {minX:Infinity,minY:Infinity,maxX:-Infinity,maxY:-Infinity,gapX:Number(r.gap_x)||0,gapY:Number(r.gap_y)||0}); const x=Number(el.x)||0,y=Number(el.y)||0,wid=Number(el.width)||120,hei=Number(el.height)||80; m.minX=Math.min(m.minX,x);m.minY=Math.min(m.minY,y);m.maxX=Math.max(m.maxX,x+wid);m.maxY=Math.max(m.maxY,y+hei);m.gapX=Number(r.gap_x)||m.gapX;m.gapY=Number(r.gap_y)||m.gapY; });
    const posFor = (el, i) => { const m = groups[groupFor(el)]; if (!m || !i) return {x:Number(el.x)||0,y:Number(el.y)||0}; const mode=modeFor(el); return {x:(Number(el.x)||0)+(mode==='columns'?i*((m.maxX-m.minX)+m.gapX):0), y:(Number(el.y)||0)+(mode==='rows'?i*((m.maxY-m.minY)+m.gapY):0)}; };
    elements.forEach(el => { for (let i=0;i<countFor(el);i++){const q=posFor(el,i);designW=Math.max(designW,q.x+(Number(el.width)||120));designH=Math.max(designH,q.y+(Number(el.height)||80));} });
    const sample = (el, i) => { const q=el.props||{}, key=q.variable_key||''; if (q.variable_source==='date'||key==='full_date') { const d=new Date();d.setDate(d.getDate()+i);return d.toLocaleDateString(undefined,{weekday:'long',month:'short',day:'numeric'}); } if(key==='calendar_event_time')return 'Loading calendar…'; if(key==='calendar_event_location')return 'Loading calendar…'; if(key==='calendar_event_title')return 'Loading calendar…'; if(key==='calendar_event_date')return 'Loading calendar…'; return q.default_text||q.label||key; };
    const html=elements.slice().sort((a,b)=>(Number(a.z)||0)-(Number(b.z)||0)).map(el=>Array.from({length:countFor(el)},(_,i)=>{const q=el.props||{},sampleIndex=groupFor(el)?i+1:i,pos=posFor(el,i),align=q.align||'center',justify=align==='left'?'flex-start':align==='right'?'flex-end':'center',style=`position:absolute;left:${pos.x/designW*100}%;top:${pos.y/designH*100}%;width:${(Number(el.width)||120)/designW*100}%;height:${(Number(el.height)||80)/designH*100}%;z-index:${Number(el.z)||0};display:flex;align-items:center;justify-content:${justify};overflow:hidden;box-sizing:border-box;color:${this.esc(q.color||'#fff')};font-size:${this.templateEditorFontCss(Number(q.font_size)||24, designW)};`;let content='';if(el.type==='text')content=this.esc(q.text||'Text box');else if(['variable_text','variable_icon','variable','date'].includes(el.type)){const value=this.esc(sample(el,sampleIndex));const isCalendar=q.variable_source==='calendar'&&['calendar_event_title','calendar_event_time','calendar_event_date','calendar_event_location'].includes(q.variable_key||'');content=isCalendar?`<span data-calendar-template-value="${this.esc(q.variable_key)}" data-calendar-template-index="${sampleIndex}">${value}</span>`:value;}else if(el.type==='image')content=q.url?`<img src="${this.esc(q.url)}" style="max-width:100%;max-height:100%;object-fit:contain;">`:'🖼️';else if(el.type==='rectangle')content=`<span style="position:absolute;inset:0;background:${this.esc(q.color||'#1e293b')};opacity:${Math.max(0,Math.min(100,Number(q.opacity??100)))/100};border-radius:${Number(q.radius)||0}px;"></span>`;else content=this.esc(q.label||el.type||'');return `<div style="${style}">${content}</div>`;}).join('')).join('');
    return `<div class="editor-calendar-template-preview" data-calendar-template-preview-id="${this.esc(w.id)}" style="position:relative;width:100%;height:100%;overflow:hidden;container-type:inline-size;background:rgba(15,23,42,.35);">${html}<small class="editor-calendar-template-status" style="position:absolute;left:4px;right:4px;bottom:3px;color:#94a3b8;font-size:10px;pointer-events:none;">Loading calendar…</small></div>`;
  },

  _calendarEditorPreviewHtml(w) {
    const p = w.props || {};
    const max = Math.max(1, Math.min(10, Number(p.max_events) || 5));
    const year = new Date().getFullYear();
    const nthMonday = (month, nth) => { const d = new Date(year, month, 1); d.setDate(1 + ((8 - d.getDay()) % 7) + (nth - 1) * 7); return d; };
    const lastMonday = month => { const d = new Date(year, month + 1, 0); d.setDate(d.getDate() - ((d.getDay() + 6) % 7)); return d; };
    const nthThursday = (month, nth) => { const d = new Date(year, month, 1); d.setDate(1 + ((11 - d.getDay()) % 7) + (nth - 1) * 7); return d; };
    const holidays = [
      ['New Year’s Day', new Date(year, 0, 1)], ['Martin Luther King Jr. Day', nthMonday(0, 3)], ['Presidents’ Day', nthMonday(1, 3)],
      ['Memorial Day', lastMonday(4)], ['Juneteenth', new Date(year, 5, 19)], ['Independence Day', new Date(year, 6, 4)],
      ['Labor Day', nthMonday(8, 1)], ['Columbus Day', nthMonday(9, 2)], ['Veterans Day', new Date(year, 10, 11)],
      ['Thanksgiving Day', nthThursday(10, 4)], ['Christmas Day', new Date(year, 11, 25)]
    ].filter(x => x[1] >= new Date(new Date().setHours(0, 0, 0, 0))).sort((a, b) => a[1] - b[1]).slice(0, max);
    const source = p.ical_url || p.ical || p.calendar_url;
    const rows = holidays.map(([name, date]) => `<div class="editor-calendar-row"><b>${this.esc(date.toLocaleDateString(undefined, { month: 'short', day: 'numeric' }))}</b><span>${this.esc(name)}</span></div>`).join('');
    return `<div class="editor-calendar-preview" data-calendar-preview-id="${this.esc(w.id)}"><div class="editor-calendar-title">📆 ${this.esc(source ? 'iCal Calendar' : 'US Holidays')}</div>${rows || '<div class="editor-calendar-empty">No upcoming events</div>'}${source ? `<small class="editor-calendar-status">Source configured: ${this.esc(source)}</small>` : '<small class="editor-calendar-status">Editor preview uses US holidays</small>'}</div>`;
  },

  _formatEditorClock(format, showSeconds) {
    if (window.LayoutModel) return window.LayoutModel.formatClock(format, showSeconds);
    const now = new Date();
    const pad = value => String(value).padStart(2, '0');
    const h24 = now.getHours();
    const h12 = h24 % 12 || 12;
    const replacements = {
      HH: pad(h24), hh: pad(h12), mm: pad(now.getMinutes()), ss: pad(now.getSeconds()),
      A: h24 >= 12 ? 'PM' : 'AM'
    };
    return String(format || 'HH:mm').replace(/HH|hh|mm|ss|A/g, token => replacements[token]);
  },

  _formatEditorCountdown(widget) {
    const p = widget?.props || {};
    const mode = p.countdown_mode || 'date';
    if (mode === 'duration') {
      const value = Math.max(1, Number(p.duration_value) || 1);
      const unit = p.duration_unit || 'minutes';
      const seconds = Math.round(value * ({ seconds: 1, minutes: 60, hours: 3600, days: 86400 }[unit] || 60));
      return this._formatCountdownRemaining(seconds * 1000);
    }
    const target = new Date(p.targetDate || '').getTime();
    if (!Number.isFinite(target) || target <= 0) return 'Set date & time';
    const remaining = target - Date.now();
    if (remaining <= 0) return p.expiry_text || 'Expired';
    return this._formatCountdownRemaining(remaining);
  },

  _formatCountdownRemaining(milliseconds) {
    const seconds = Math.max(0, Math.floor(milliseconds / 1000));
    const days = Math.floor(seconds / 86400);
    const hours = Math.floor((seconds % 86400) / 3600);
    const minutes = Math.floor((seconds % 3600) / 60);
    const secs = seconds % 60;
    if (days) return `${days}d ${hours}h`;
    if (hours) return `${hours}h ${minutes}m`;
    if (minutes) return `${minutes}m ${secs}s`;
    return `${secs}s`;
  },

  _formatEditorDate(format) {
    const now = new Date();
    const days = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
    const months = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];
    const day = String(now.getDate()).padStart(2, '0');
    const month = String(now.getMonth() + 1).padStart(2, '0');
    const year = now.getFullYear();
    switch (format || 'dddd, MMMM D') {
      case 'MMMM D, YYYY': return `${months[now.getMonth()]} ${now.getDate()}, ${year}`;
      case 'MM/DD/YYYY': return `${month}/${day}/${year}`;
      default: return `${days[now.getDay()]}, ${months[now.getMonth()]} ${now.getDate()}`;
    }
  },

  _refreshEditorClocks() {
    if (!this.el?.canvas) return;
    this.el.canvas.querySelectorAll('[data-editor-clock-id]').forEach(node => {
      const widget = (this.currentLayout?.widgets || []).find(item => item.id === node.dataset.editorClockId);
      if (widget) node.textContent = this._formatEditorClock(widget.props?.format, widget.props?.show_seconds);
    });
    this.el.canvas.querySelectorAll('[data-editor-date-id]').forEach(node => {
      const widget = (this.currentLayout?.widgets || []).find(item => item.id === node.dataset.editorDateId);
      if (widget) node.textContent = this._formatEditorDate(widget.props?.format);
    });
    this.el.canvas.querySelectorAll('[data-editor-countdown-id]').forEach(node => {
      const widget = (this.currentLayout?.widgets || []).find(item => item.id === node.dataset.editorCountdownId);
      if (widget) node.textContent = this._formatEditorCountdown(widget);
    });
  },

  editorFontCss(size) {
    const value = Math.max(1, Number(size) || 1);
    const designWidth = this.currentLayout?.canvas_orientation === 'portrait' ? 540 : 960;
    return `clamp(6px,calc(${value / designWidth * 100}cqw),${value * 4}px)`;
  },

  templateEditorFontCss(size, templateWidth, templateHeight) {
    const value = Math.max(1, Number(size) || 1);
    const width = Math.max(1, Number(templateWidth) || 760);
    const height = Math.max(1, Number(templateHeight) || width * 9 / 16);
    return `clamp(4px,min(calc(${value / width * 100}cqw),calc(${value / height * 100}cqh)),${value * 4}px)`;
  },

  _fitTrafficTemplateText() {
    const roots = Array.from(this.el.canvas.querySelectorAll('.editor-traffic-template-preview'));
    roots.forEach(root => {
      const nodes = Array.from(root.querySelectorAll('[data-ripley-fit-text="1"]'));
      if (!nodes.length) return;
      const run = () => {
        const groups = {};
        nodes.forEach(node => {
          if (!node.isConnected || node.clientWidth <= 0 || node.clientHeight <= 0) return;
          let base = Number(node.dataset.ripleyFitBaseFont);
          if (!Number.isFinite(base) || base <= 0) {
            base = parseFloat(getComputedStyle(node).fontSize) || 26;
            node.dataset.ripleyFitBaseFont = String(base);
          }
          const fits = size => {
            node.style.fontSize = `${size}px`;
            return node.scrollWidth <= node.clientWidth + 1 && node.scrollHeight <= node.clientHeight + 1;
          };
          let low = 4, high = base;
          if (!fits(high)) {
            if (!fits(low)) high = low;
            else for (let i = 0; i < 10; i++) {
              const mid = (low + high) / 2;
              if (fits(mid)) low = mid; else high = mid;
            }
          } else low = high;
          const ratio = Math.max(0.1, Math.min(1, low / base));
          const group = node.dataset.ripleyFitGroup || node.dataset.ripleyFitBaseFont;
          groups[group] = groups[group] == null ? ratio : Math.min(groups[group], ratio);
        });
        nodes.forEach(node => {
          const base = Number(node.dataset.ripleyFitBaseFont);
          const ratio = groups[node.dataset.ripleyFitGroup || node.dataset.ripleyFitBaseFont];
          if (Number.isFinite(base) && Number.isFinite(ratio)) node.style.fontSize = `${Math.max(4, base * ratio)}px`;
        });
      };
      if (!root.__ripleyTrafficFitObserver && typeof ResizeObserver !== 'undefined') {
        root.__ripleyTrafficFitObserver = new ResizeObserver(() => requestAnimationFrame(run));
        root.__ripleyTrafficFitObserver.observe(root);
      }
      requestAnimationFrame(run);
    });
  },

  _keyboardPreviewHtml(w) {
    const p = w.props || {};
    const dock = this.normalizeKeyboardDock(p.dock);
    const keyBg = dock.key_color || '#334155';
    const keyFg = dock.key_text || '#fff';
    const panelBg = dock.panel_color || 'rgba(15,23,42,.94)';
    const scale = dock.key_scale || 1;
    const mode = p.mode === 'number' ? 'number' : (p.mode === 'full_keyboard' ? 'full_keyboard' : 'full');
    const rows = mode === 'number'
      ? [['1', '2', '3'], ['4', '5', '6'], ['7', '8', '9'], ['−', '0', '.', '⌫'], ['Clear', 'Enter']]
      : mode === 'full_keyboard'
        ? [['`', '1', '2', '3', '4', '5', '6', '7', '8', '9', '0', '-', '='], ['Q', 'W', 'E', 'R', 'T', 'Y', 'U', 'I', 'O', 'P'], ['Shift', 'A', 'S', 'D', 'F', 'G', 'H', 'J', 'K', 'L', 'Enter'], ['?123', 'Z', 'X', 'C', 'V', 'B', 'N', 'M'], ['Clear', 'Space']]
        : [['Q', 'W', 'E', 'R', 'T', 'Y', 'U', 'I', 'O', 'P'], ['A', 'S', 'D', 'F', 'G', 'H', 'J', 'K', 'L'], ['Z', 'X', 'C', 'V', 'B', 'N', 'M', '⌫'], ['Space', 'Clear', 'Enter']];
    const label = this.esc(p.label || 'Keyboard');
    const keyHtml = key => {
      const modifier = !dock.key_color && (key === 'Shift' || key === '?123');
      const bg = modifier ? '#475569' : keyBg;
      return `<span style="flex:1;min-width:0;display:flex;align-items:center;justify-content:center;border-radius:6px;background:${this.esc(bg)};font:700 clamp(${Math.round(8 * scale)}px,${(1.6 * scale).toFixed(2)}cqw,${Math.round(18 * scale)}px) system-ui,sans-serif;color:${this.esc(keyFg)};">${this.esc(key)}</span>`;
    };
    return `<div style="width:100%;height:100%;display:flex;flex-direction:column;gap:.25rem;padding:.35rem;box-sizing:border-box;background:${this.esc(panelBg)};border:1px solid rgba(148,163,184,.45);border-radius:8px;pointer-events:none;overflow:hidden;">
      <div style="color:#e2e8f0;font:700 clamp(9px,1.8cqw,16px) system-ui,sans-serif;display:flex;justify-content:space-between;align-items:center;flex:0 0 auto;"><span>${label}</span><small style="color:#94a3b8;font-weight:600;">${mode === 'number' ? 'number pad' : 'input keys'}</small></div>
      <div style="display:flex;flex-direction:column;gap:.25rem;flex:1;min-height:0;">${rows.map(row => `<div style="display:flex;gap:.25rem;flex:1;min-height:0;">${row.map(keyHtml).join('')}</div>`).join('')}</div>
    </div>`;
  },

  /** font-family declaration for a preview, from the widget's font_family (same sanitizing as player.js). */
  _previewFontFamilyCss(p) {
    const family = String((p && (p.font_family || p.fontFamily)) || '').trim();
    return /^[A-Za-z0-9 _,'"-]{1,160}$/.test(family) ? `font-family:${family.replace(/"/g, "'")};` : '';
  },

  _sheetHex(value) {
    const s = String(value == null ? '' : value).trim();
    return /^#[0-9a-fA-F]{3,8}$/.test(s) ? s : '';
  },

  _sheetHasCustomColors(p) {
    return ['background', 'header_background', 'header_color', 'zebra_color', 'border_color', 'color'].some((key) => !!this._sheetHex(p && p[key]));
  },

  _sheetDefaults(p) {
    const dark = !this._sheetHasCustomColors(p) && String((p && p.display_theme) || '').toLowerCase() === 'dark';
    return dark
      ? { background: '#0d1117', header_background: '#21262d', header_color: '#f0f6fc', zebra_color: '#161b22', border_color: '#30363d', color: '#e6edf3' }
      : { background: '#ffffff', header_background: '#e7e6e6', header_color: '#1f1f1f', zebra_color: '#f3f3f3', border_color: '#b1b1b1', color: '#1f1f1f' };
  },

  _sheetPickerColor(value, fallback) {
    const hex = this._sheetHex(value) || fallback;
    if (/^#[0-9a-fA-F]{6}$/.test(hex)) return hex.toLowerCase();
    if (/^#[0-9a-fA-F]{3}$/.test(hex)) return ('#' + hex[1] + hex[1] + hex[2] + hex[2] + hex[3] + hex[3]).toLowerCase();
    return fallback;
  },

  _sheetOpacity(value) {
    const n = typeof value === 'number' || (typeof value === 'string' && String(value).trim()) ? Number(value) : NaN;
    return Number.isFinite(n) ? Math.round(Math.max(0, Math.min(100, n))) / 100 : 1;
  },

  _sheetNamedRgb(name) {
    const table = {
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
      whitesmoke: 'f5f5f5', yellow: 'ffff00', yellowgreen: '9acd32',
    };
    const hex = table[String(name || '').toLowerCase()];
    return hex ? this._sheetParseColor('#' + hex) : null;
  },

  _sheetChannel(value, scale) {
    const raw = String(value == null ? '' : value).trim();
    if (!raw) return NaN;
    if (raw.endsWith('%')) return (Number(raw.slice(0, -1)) / 100) * scale;
    return Number(raw);
  },

  _sheetHueRgb(h, s, l) {
    const hue = ((Number(h) % 360) + 360) % 360;
    const sat = Math.max(0, Math.min(1, s > 1 ? s / 100 : s));
    const lit = Math.max(0, Math.min(1, l > 1 ? l / 100 : l));
    const a = sat * Math.min(lit, 1 - lit);
    const f = (n) => {
      const k = (n + hue / 30) % 12;
      return lit - a * Math.max(Math.min(k - 3, 9 - k, 1), -1);
    };
    return { r: Math.round(f(0) * 255), g: Math.round(f(8) * 255), b: Math.round(f(4) * 255) };
  },

  _sheetParseColor(value) {
    const s = String(value == null ? '' : value).trim();
    if (!s) return null;
    if (s.toLowerCase() === 'transparent') return { r: 0, g: 0, b: 0, a: 0 };
    const hex = s.match(/^#([0-9a-f]{3,8})$/i);
    if (hex) {
      const h = hex[1];
      if (h.length === 3 || h.length === 4) {
        const r = parseInt(h[0] + h[0], 16);
        const g = parseInt(h[1] + h[1], 16);
        const b = parseInt(h[2] + h[2], 16);
        const a = h.length === 4 ? parseInt(h[3] + h[3], 16) / 255 : 1;
        return { r, g, b, a };
      }
      if (h.length === 6 || h.length === 8) {
        return {
          r: parseInt(h.slice(0, 2), 16),
          g: parseInt(h.slice(2, 4), 16),
          b: parseInt(h.slice(4, 6), 16),
          a: h.length === 8 ? parseInt(h.slice(6, 8), 16) / 255 : 1,
        };
      }
    }
    const rgb = s.match(/^rgba?\(\s*([^\s,)/]+)\s*[, ]\s*([^\s,)/]+)\s*[, ]\s*([^\s,)/]+)(?:\s*[,/]\s*([^\s,)/]+))?\s*\)$/i);
    if (rgb) {
      const r = this._sheetChannel(rgb[1], 255);
      const g = this._sheetChannel(rgb[2], 255);
      const b = this._sheetChannel(rgb[3], 255);
      let a = rgb[4] == null ? 1 : this._sheetChannel(rgb[4], 1);
      if (![r, g, b, a].every(Number.isFinite)) return null;
      if (String(rgb[4] || '').endsWith('%')) a = Number(String(rgb[4]).slice(0, -1)) / 100;
      return { r: Math.round(r), g: Math.round(g), b: Math.round(b), a: Math.max(0, Math.min(1, a)) };
    }
    const hsl = s.match(/^hsla?\(\s*([^\s,)/]+)\s*[, ]\s*([^\s,)/]+)\s*[, ]\s*([^\s,)/]+)(?:\s*[,/]\s*([^\s,)/]+))?\s*\)$/i);
    if (hsl) {
      const rgbHsl = this._sheetHueRgb(parseFloat(hsl[1]), parseFloat(hsl[2]), parseFloat(hsl[3]));
      let a = hsl[4] == null ? 1 : this._sheetChannel(hsl[4], 1);
      if (String(hsl[4] || '').endsWith('%')) a = Number(String(hsl[4]).slice(0, -1)) / 100;
      if (![rgbHsl.r, rgbHsl.g, rgbHsl.b, a].every(Number.isFinite)) return null;
      return { r: rgbHsl.r, g: rgbHsl.g, b: rgbHsl.b, a: Math.max(0, Math.min(1, a)) };
    }
    return this._sheetNamedRgb(s);
  },

  _sheetCssAlpha(value) {
    const n = Math.round(Math.max(0, Math.min(1, Number(value) || 0)) * 1000) / 1000;
    return String(n);
  },

  _sheetFadeColor(value, opacity) {
    const parsed = this._sheetParseColor(value);
    if (!parsed) return value;
    const factor = Number.isFinite(Number(opacity)) ? Math.max(0, Math.min(1, Number(opacity))) : 1;
    return `rgba(${parsed.r}, ${parsed.g}, ${parsed.b}, ${this._sheetCssAlpha(parsed.a * factor)})`;
  },

  _sheetFontSize(value) {
    const n = Number(value);
    return Number.isFinite(n) && n > 0 ? Math.max(8, Math.min(72, Math.round(n))) : 0;
  },

  _sheetStyleAttr(p) {
    p = p || {};
    const defaults = this._sheetDefaults(p);
    const color = (key) => this._sheetHex(p[key]) || defaults[key];
    const opacity = this._sheetOpacity(p.opacity);
    const fade = (key) => this._sheetFadeColor(color(key), opacity);
    const fontSize = this._sheetFontSize(p.font_size);
    const family = String(p.font_family || p.fontFamily || '').trim();
    const safeFamily = /^[A-Za-z0-9 _,'"-]{1,160}$/.test(family) ? family.replace(/"/g, "'") : '';
    let style = `--sc-sheet-bg:${fade('background')};--sc-sheet-header-bg:${fade('header_background')};--sc-sheet-header-color:${color('header_color')};--sc-sheet-zebra-bg:${fade('zebra_color')};--sc-sheet-border:${fade('border_color')};--sc-sheet-color:${color('color')};--sc-sheet-opacity:${opacity};`;
    if (fontSize) style += `--sc-sheet-font-size:${this.editorFontCss(fontSize)};`;
    if (safeFamily) style += `--sc-sheet-font-family:${safeFamily};`;
    return style;
  },

  layoutWidgetInner(w) {
    if (w) {
      const resolved = this._editorWidgetType(w);
      if (resolved) w.type = resolved;
    }
    const p = w.props || {};
    // Normal (display) widgets
    if (w.type === 'line' || w.type === 'divider' || w.type === 'rule' || w.type === 'separator') {
      const thickness = Number(p.line_thickness == null ? 3 : p.line_thickness) || 3;
      const vertical = p.line_orientation === 'vertical';
      const bar = vertical ? `width:${thickness}px;height:100%;` : `width:100%;height:${thickness}px;`;
      return `<div style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;"><div style="${bar}background:${this.esc(p.color || '#000000')};"></div></div>`;
    }
    if (w.type === 'text') {
      // Rendered like player.js: centred flex box, player default size 24, align, shadow and outline.
      const fontFamily = this.esc(p.font_family || p.fontFamily || 'sans-serif');
      const align = ['left', 'center', 'right', 'justify'].includes(String(p.align || '').toLowerCase()) ? String(p.align).toLowerCase() : 'center';
      const justify = align === 'left' ? 'flex-start' : align === 'right' ? 'flex-end' : 'center';
      const cssColor = value => /^#[0-9a-fA-F]{3,8}$/.test(String(value || '')) ? String(value) : '#000000';
      const shadow = p.text_shadow_enabled ? `text-shadow:${Number(p.text_shadow_x ?? 2) || 0}px ${Number(p.text_shadow_y ?? 2) || 0}px ${Number(p.text_shadow_blur ?? 4) || 0}px ${cssColor(p.text_shadow_color)};` : '';
      const outline = p.text_outline_enabled ? `-webkit-text-stroke:${Number(p.text_outline_width ?? 1) || 0}px ${cssColor(p.text_outline_color)};` : '';
      return `<div class="editor-text-preview" style="width:100%;height:100%;display:flex;align-items:center;justify-content:${justify};overflow:hidden;font-size:${this.editorFontCss(p.font_size || p.fontSize || 24)};color:${this.esc(p.color || '#fff')};font-family:${fontFamily};text-align:${align};${shadow}${outline}">${this.esc(window.LayoutModel ? window.LayoutModel.textOf(p) : (p.content ?? p.text ?? ''))}</div>`;
    }
    if (w.type === 'image') {
      const fit = ['cover', 'contain', 'fill', 'none', 'scale-down'].includes(p.fit) ? p.fit : 'cover';
      const baseRadius = Number(p.radius == null ? 0 : p.radius) || 0;
      const radius = `${Number(p.radius_tl == null ? baseRadius : p.radius_tl)||0}px ${Number(p.radius_tr == null ? baseRadius : p.radius_tr)||0}px ${Number(p.radius_br == null ? baseRadius : p.radius_br)||0}px ${Number(p.radius_bl == null ? baseRadius : p.radius_bl)||0}px`;
      const hasImage = Boolean(p.url);
      return `<div style="width:100%;height:100%;background:${hasImage ? 'transparent' : '#222'};display:flex;align-items:center;justify-content:center;font-size:12px;color:#888;overflow:hidden;border-radius:${radius};">${hasImage ? `<img src="${this.esc(p.url)}" style="display:block;width:100%;height:100%;object-fit:${fit};border-radius:${radius};">` : '📷 Image'}</div>`;
    }
    if (w.type === 'video') return `<div style="width:100%;height:100%;background:#111;display:flex;align-items:center;justify-content:center;font-size:12px;color:#666;">▶ Video</div>`;
    if (w.type === 'camera') {
      // Phase 6: add-on cameras (screentra.camera); legacy rtsp-stream widgets were migrated at server start.
      if (p.source_type === 'rtsp') {
        const label = p.rtsp_url ? '📹 RTSP: ' + p.rtsp_url : '📹 RTSP stream';
        return `<div style="width:100%;height:100%;box-sizing:border-box;display:flex;align-items:center;justify-content:center;padding:.5rem;background:#020617;border:1px dashed #334155;color:#94a3b8;font-size:12px;text-align:center;">${this.esc(label)}</div>`;
      }
      if (p.addon_camera || p.addon_camera_error || typeof p.stream_url === 'string' || p._addon_type === 'rtsp-stream') {
        const label = p.addon_camera ? '📹 Camera: ' + p.addon_camera : (p.addon_camera_error || 'Camera must be set up again in the Camera add-on');
        return `<div style="width:100%;height:100%;box-sizing:border-box;display:flex;align-items:center;justify-content:center;padding:.5rem;background:#020617;border:1px dashed #334155;color:#94a3b8;font-size:12px;text-align:center;">${this.esc(label)}</div>`;
      }
      return `<div style="width:100%;height:100%;box-sizing:border-box;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:.4rem;background:#111827;border:1px dashed #64748b;color:#cbd5e1;font-size:12px;text-align:center;"><div>📷 Camera preview</div><small style="color:#94a3b8;">capture disabled</small></div>`;
    }
    if (w.type === 'clock') {
      const fontFamily = this.esc(p.font_family || p.fontFamily || 'sans-serif');
      const color = this.esc(p.color || '#ffffff');
      return `<div style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;overflow:hidden;"><div data-editor-clock-id="${this.esc(w.id)}" style="white-space:nowrap;font-size:${this.editorFontCss(Math.max(6, Math.min(400, Number(p.font_size) || 36)))};font-weight:bold;color:${color};font-family:${fontFamily};text-align:center;line-height:1;">${this.esc(this._formatEditorClock(p.format, p.show_seconds))}</div></div>`;
    }
    if (w.type === 'date') {
      const fontFamily = this.esc(p.font_family || p.fontFamily || 'sans-serif');
      const color = this.esc(p.color || '#cccccc');
      return `<div data-editor-date-id="${this.esc(w.id)}" style="font-size:${this.editorFontCss(Math.max(6, Math.min(400, Number(p.font_size) || 24)))};color:${color};font-family:${fontFamily};text-align:center;line-height:1.2;">${this.esc(this._formatEditorDate(p.format))}</div>`;
    }
    if (w.type === 'weather') {
      const templatePreview = this._weatherTemplatePreviewHtml(w);
      if (templatePreview) return templatePreview;
      const units = String(p.units || 'metric') === 'imperial' ? '°F' : '°C';
      const city = p.city || p.location || 'Choose a location';
      const days = Math.max(1, Math.min(5, Number(p.shown_days) || 4));
      return `<div class="editor-weather-preview" data-weather-preview-id="${this.esc(w.id)}" style="${this._previewFontFamilyCss(p)}font-size:${this.editorFontCss(Math.max(6, Math.min(200, Number(p.font_size) || 16)))};"><div class="editor-weather-location">${this.esc(city)}</div><div class="editor-weather-current"><span class="editor-weather-icon" style="display:inline-flex;width:1.4em;height:1.4em;flex:0 0 1.4em;">${this._weatherIconHtml(2, false, p)}</span><span class="editor-weather-temp">—${units}</span></div><div class="editor-weather-forecast">${Array.from({length: days}, (_, i) => `<div><b>${i === 0 ? 'Today' : 'Day ' + (i + 1)}</b><span>— / —${units}</span></div>`).join('')}</div><small class="editor-weather-status">Loading weather…</small></div>`;
    }
    if (w.type === 'traffic') {
      const templatePreview = this._trafficTemplatePreviewHtml(w);
      if (templatePreview) return templatePreview;
      const area = p.area_label || 'Choose a traffic area';
      const defaultTrafficKey = p.traffic_variable || 'traffic_summary';
      const defaultTrafficValues = { traffic_summary: '3 traffic events', traffic_incidents: '1', traffic_crashes_closures: 'Crash on I-80 eastbound', traffic_closures: '1', traffic_delays: '1' };
      const defaultTrafficValue = defaultTrafficValues[defaultTrafficKey] || defaultTrafficValues.traffic_summary;
      return `<div class="editor-traffic-preview" data-traffic-preview-id="${this.esc(w.id)}" style="${this._previewFontFamilyCss(p)}font-size:${this.editorFontCss(Math.max(6, Math.min(200, Number(p.font_size) || 16)))};width:100%;height:100%;padding:.5em;box-sizing:border-box;overflow:hidden;color:#fff;background:rgba(30,41,59,.55);"><div style="font-weight:700;">🚧 ${this.esc(area)}</div><div class="editor-traffic-default-variable" style="font-size:1.15em;font-weight:700;margin-top:.35rem;">${this.esc(defaultTrafficValue)}</div><div class="editor-traffic-list" style="margin-top:.4rem;font-size:.8em;"><div>Select an area to load road events</div></div><small class="editor-traffic-status" style="display:block;margin-top:.35rem;color:#94a3b8;">Traffic preview</small></div>`;
    }
    if (w.type === 'countdown') {
      const fontSize = this.editorFontCss(Math.max(8, Math.min(160, Number(p.font_size) || 48)));
      const fontFamily = this.esc(p.font_family || p.fontFamily || 'sans-serif');
      const color = this.esc(p.color || '#ffffff');
      const countdownText = this.esc(this._formatEditorCountdown(w));
      return `<div style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;overflow:hidden;color:${color};font-family:${fontFamily};text-align:center;"><div data-editor-countdown-id="${this.esc(w.id)}" style="font-size:${fontSize};font-weight:800;line-height:1;white-space:nowrap;">${countdownText}</div></div>`;
    }
    if (w.type === 'sound') return `<div style="font-size:18px;font-weight:bold;color:#8ab4f8;text-align:center;">🔊 Sound</div>`;
    if (w.type === 'embed') {
      if (window.ElementRegistry && ElementRegistry.isRssWebType && ElementRegistry.isRssWebType(w.props && w.props.web_type)) {
        return `<div style="font-size:12px;color:#888;text-align:center;padding:4px;overflow:hidden;">📰 RSS / Atom feed</div>`;
      }
      const ratio = String((w.props && (w.props.aspect_ratio || w.props.aspectRatio)) || '');
      const match = ratio.match(/^(\d+(?:\.\d+)?)\s*:\s*(\d+(?:\.\d+)?)$/);
      if (!match) return `<div style="font-size:12px;color:#888;text-align:center;padding:4px;">🔗 Embed</div>`;
      return `<div style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;"><div style="width:100%;max-height:100%;aspect-ratio:${match[1]} / ${match[2]};font-size:12px;color:#888;text-align:center;padding:4px;">🔗 Embed</div></div>`;
    }
    if (w.type === 'calendar') {
      const templatePreview = this._calendarTemplatePreviewHtml(w);
      if (templatePreview) return templatePreview;
      return this._calendarEditorPreviewHtml(w);
    }
    if (w.type === 'code' || w.type === 'qr' || w.type === 'barcode') {
      const payload = window.ElementRegistry ? ElementRegistry.displayText(p) : (p.text || 'SCREENTRA');
      const html = window.ScreentraCodeDraw ? ScreentraCodeDraw.renderSvg(payload || p.text || 'SCREENTRA', p, { widgetType: w.type }) : this.esc(payload);
      return `<div style="width:100%;height:100%;background:${p.transparent_bg ? 'transparent' : this.esc(p.background || '#ffffff')};">${html}</div>`;
    }
    if (w.type === 'rectangle') {
      // Mirror the player's `w.widget_type === 'rectangle'` branch so the
      // editor canvas shows a faithful preview of what the runtime
      // renders. Shape mode drives both the border-radius and an
      // optional CSS clip-path for the geometric shapes the player
      // supports (triangle / diamond / hexagon / star / parallelogram /
      // arrow / plus / minus / x — see ripleyShapeClipPath in player.js).
      const sm = p.shape_mode || 'rounded';
      const op = Math.max(0, Math.min(100, Number(p.opacity == null ? 100 : p.opacity))) / 100;
      let radiusCss;
      if (sm === 'circle') radiusCss = '50%';
      else if (sm === 'pill') radiusCss = '999px';
      else {
        const base = Number(p.radius == null ? 0 : p.radius) || 0;
        const rtl = Number(p.radius_tl == null ? base : p.radius_tl) || 0;
        const rtr = Number(p.radius_tr == null ? base : p.radius_tr) || 0;
        const rbr = Number(p.radius_br == null ? base : p.radius_br) || 0;
        const rbl = Number(p.radius_bl == null ? base : p.radius_bl) || 0;
        radiusCss = rtl+'px '+rtr+'px '+rbr+'px '+rbl+'px';
      }
      const clipMap = {
        triangle: 'polygon(50% 0%, 0% 100%, 100% 100%)',
        diamond: 'polygon(50% 0%, 100% 50%, 50% 100%, 0% 50%)',
        hexagon: 'polygon(25% 0%, 75% 0%, 100% 50%, 75% 100%, 25% 100%, 0% 50%)',
        star: 'polygon(50% 0%, 61% 35%, 98% 35%, 68% 57%, 79% 91%, 50% 70%, 21% 91%, 32% 57%, 2% 35%, 39% 35%)',
        parallelogram: 'polygon(20% 0%, 100% 0%, 80% 100%, 0% 100%)',
        arrow: 'polygon(0% 25%, 60% 25%, 60% 0%, 100% 50%, 60% 100%, 60% 75%, 0% 75%)',
        plus: 'polygon(35% 0%, 65% 0%, 65% 35%, 100% 35%, 100% 65%, 65% 65%, 65% 100%, 35% 100%, 35% 65%, 0% 65%, 0% 35%, 35% 35%)',
        minus: 'polygon(0% 35%, 100% 35%, 100% 65%, 0% 65%)',
        x: 'polygon(20% 0%, 50% 30%, 80% 0%, 100% 20%, 70% 50%, 100% 80%, 80% 100%, 50% 70%, 20% 100%, 0% 80%, 30% 50%, 0% 20%)',
      };
      const clip = clipMap[sm] || '';
      if (sm === 'line') {
        const thickness = Number(p.line_thickness == null ? 6 : p.line_thickness) || 6;
        const vertical = p.line_orientation === 'vertical';
        const bar = vertical
          ? `width:${thickness}px;height:100%;`
          : `width:100%;height:${thickness}px;`;
        return `<div style="width:100%;height:100%;display:flex;align-items:center;justify-content:center;"><div style="${bar}background:${this.esc(p.color || '#000000')};opacity:${op};"></div></div>`;
      }
      return `<div style="width:100%;height:100%;background:${this.esc(p.color || '#e94560')};border-radius:${this.esc(radiusCss)};opacity:${op};${clip ? 'clip-path:'+this.esc(clip)+';-webkit-clip-path:'+this.esc(clip)+';' : ''}"></div>`;
    }
    if (typeof RipleyInteractive !== 'undefined' && RipleyInteractive.controlHTML && ['button', 'dropdown', 'radio', 'checkbox', 'checkbox-list', 'textbox', 'directory-person', 'keyboard', 'scanner-input'].includes(w.type)) {
      return RipleyInteractive.controlHTML(w, this._previewLayout ? this._previewLayout() : this.currentLayout);
    }
    // Interactive widgets
    if (w.type === 'button') {
      const buttonLabel = p.action === 'page_switch' && /^go to page$/i.test(String(p.label || '')) ? 'Go to layout' : (p.label || 'Button');
      const appearance = p.appearance === 'color' || p.appearance === 'image' ? p.appearance : 'default';
      let style = '';
      let cls = 'interactive-preview-button';
      if (appearance === 'image' && p.image_url && /^(\/|https?:)/i.test(String(p.image_url)) && !/^(javascript|data):/i.test(String(p.image_url))) {
        cls += ' image-button';
        style = `background:#0f172a center/cover no-repeat url('${this.esc(p.image_url)}');color:transparent;`;
      } else if (appearance === 'color') {
        const bg = /^#[0-9a-f]{3,8}$/i.test(String(p.background || '')) ? p.background : '#2563eb';
        const explicit = p.text_color_auto !== true && /^#[0-9a-f]{3,8}$/i.test(String(p.text_color || ''));
        const fg = explicit ? p.text_color : this._buttonContrast(bg);
        style = `background:${this.esc(bg)};color:${this.esc(fg)};`;
      }
      const hidden = appearance === 'image' && style ? ' style="position:absolute;width:1px;height:1px;overflow:hidden;"' : '';
      return `<button type="button" class="${cls}" aria-label="${this.esc(buttonLabel)}" style="${style}">${hidden ? `<span${hidden}>${this.esc(buttonLabel)}</span>` : this.esc(buttonLabel)}</button>`;
    }
    if (w.type === 'dropdown' && p.options_from === 'table') return `<label>${this.esc(p.label || 'Drop-down')}<select><option>Loads from the table on the kiosk</option></select></label>`;
    if (w.type === 'dropdown') return `<label>${this.esc(p.label || 'Drop-down')}<select>${(p.options || []).map(o => `<option>${this.esc(o)}</option>`).join('')}</select></label>`;
    if (w.type === 'checkbox') return `<label class="interactive-check"><input type="checkbox" ${p.checked ? 'checked' : ''}> ${this.esc(p.label || 'Checkbox')}</label>`;
    if (w.type === 'checkbox-list') return `<fieldset><legend>${this.esc(p.label || 'Checkbox List')}</legend>${(p.options || []).map(o => `<label class="interactive-check"><input type="checkbox"> ${this.esc(o)}</label>`).join('')}</fieldset>`;
    if (w.type === 'radio') return `<fieldset><legend>${this.esc(p.label || 'Radio')}</legend>${(p.options || []).map(o => `<label class="interactive-check"><input name="${this.esc(w.id)}" type="radio" ${o === p.selected ? 'checked' : ''}> ${this.esc(o)}</label>`).join('')}</fieldset>`;
    if (w.type === 'textbox') return `<label>${this.esc(p.label || 'Text Box')}<input type="text" placeholder="${this.esc(p.placeholder || '')}" value="${this.esc(p.value || '')}"></label>`;
    if (w.type === 'directory-person') return `<label>${this.esc(p.label || 'Name')}<input type="text" placeholder="${this.esc(p.placeholder || 'Type a name')}" value=""></label>`;
    if (this._isLegacyCheckin(w)) return `<div style="width:100%;height:100%;display:flex;flex-direction:column;justify-content:center;padding:.35rem .5rem;box-sizing:border-box;color:#f8fafc;font-family:system-ui,sans-serif;"><div style="font-weight:800;font-size:1.15rem;line-height:1.2;">Checked out to Alex Rivera</div><div style="font-weight:600;color:#cbd5e1;margin-top:.25rem;">since 2:15 PM · ThinkPad T14</div><div style="color:#94a3b8;font-size:.75rem;margin-top:.35rem;">Sample preview. The kiosk fills this in after a scan.</div></div>`;
    if (this._isFieldLookup(w)) {
      const empty = (p.empty_text || 'Enter a value to look up');
      const sample = p.display_key ? 'Alex Rivera' : empty;
      return `<div style="width:100%;height:100%;display:flex;flex-direction:column;justify-content:center;padding:.35rem .5rem;box-sizing:border-box;color:#f8fafc;font-family:system-ui,sans-serif;"><div style="font-weight:700;font-size:.8rem;color:#94a3b8;">${this.esc(p.label || 'Field lookup')}</div><div style="font-weight:800;font-size:1.15rem;line-height:1.2;margin-top:.2rem;">${this.esc(sample)}</div><div style="color:#94a3b8;font-size:.75rem;margin-top:.35rem;">Sample preview. The kiosk fills this in from the matching row.</div></div>`;
    }
    if (w.type === 'scanner-input') return `<div style="width:100%;height:100%;display:flex;flex-direction:column;justify-content:center;gap:.3rem;padding:.35rem .5rem;box-sizing:border-box;color:#f8fafc;font-family:system-ui,sans-serif;"><div style="font-weight:700;font-size:.8rem;color:#86efac;">Ready to scan</div><div style="font-weight:800;font-size:1.05rem;">${this.esc(p.label || 'Scan')}</div><div style="border:1px solid #64748b;border-radius:.4rem;padding:.35rem .5rem;color:#94a3b8;">${this.esc(p.placeholder || 'Scan a code')}</div></div>`;
    if (w.type === 'data-table-display') {
      const detail = this._tableDisplayContext?.details[p.display_table_id];
      const keys = Array.isArray(p.display_columns) ? p.display_columns : [];
      const fieldFor = (key) => detail?.fields?.find((f) => f.key === key);
      const columns = keys.map((key) => fieldFor(key)?.label || key);
      const headers = columns.length ? columns : ['Column A', 'Column B', 'Column C'];
      const dt = typeof DataTableDateTime !== 'undefined' ? DataTableDateTime : (typeof window !== 'undefined' ? window.DataTableDateTime : null);
      const config = dt ? dt.configFromProps(p, { serverTimeZone: this._serverTimeZone || '' }) : null;
      const sampleCell = (key, index, fallback) => {
        const type = fieldFor(key)?.type;
        if (dt && (type === 'datetime' || type === 'date')) {
          return dt.formatCell(type === 'date' ? dt.SAMPLE_DATE : dt.SAMPLE_DATETIME, config, key);
        }
        return fallback;
      };
      const sample = headers.map((_, i) => sampleCell(keys[i], i, i === 0 ? 'Sample' : (i === 1 ? 'A12' : 'Ready')));
      const sample2 = headers.map((_, i) => sampleCell(keys[i], i, i === 0 ? 'Example' : (i === 1 ? 'B07' : 'Hold')));
      const row = (values) => `<tr>${values.map((value) => `<td>${this.esc(value)}</td>`).join('')}</tr>`;
      return `<div class="sc-sheet sc-sheet-preview" style="${this.esc(this._sheetStyleAttr(p))}"><table class="sc-sheet-table"><thead><tr>${headers.map((label) => `<th scope="col">${this.esc(label)}</th>`).join('')}</tr></thead><tbody>${row(sample)}${row(sample2)}</tbody></table></div>`;
    }
    if (w.type === 'keyboard') return this._keyboardPreviewHtml(w);
    return `<div style="font-size:12px;color:#888;">${this.esc(w.type)}</div>`;
  },

  // Snap a value to the nearest grid line if within threshold of that line.
  // v: the value (in %)
  // gridCell: grid cell size in %
  // threshold: snap threshold in % (how close to a grid line before snapping)
  // Returns snapped value
  snapToGrid(v, gridCell, threshold) {
    const nearest = Math.round(v / gridCell) * gridCell;
    if (Math.abs(v - nearest) <= threshold) return nearest;
    return v;
  },

  // Snap a proposed widget position to matching edges/centers of widgets at the same z-index.
  // candidateX/candidateY and thresholds are percentages of the canvas.
  snapToWidgetEdges(candidateX, candidateY, w, thresholdX, thresholdY) {
    const shown = this.displayBox ? this.displayBox(w) : w;
    const wW = Number(shown.w) || 0;
    const wH = Number(shown.h) || 0;
    const snap = this._tplSnapGrid || { enabled: true, visible: true, size: 10, snap_size: 10 };
    if (!snap.enabled || typeof window.LayoutModel === 'undefined') {
      const nx = Math.max(0, Math.min(100 - wW, candidateX));
      const ny = Math.max(0, Math.min(100 - wH, candidateY));
      return { nx, ny, snapped: false };
    }
    const myZ = Number(w.z) || 0;
    const others = (this.currentLayout?.widgets || []).filter(other => other.id !== w.id && other.id != null && Math.abs((Number(other.z) || 0) - myZ) < 0.5).map(other => {
      const b = this.displayBox ? this.displayBox(other) : other;
      return Object.assign({}, other, { x: b.x, y: b.y, w: b.w, h: b.h });
    });
    const result = window.LayoutModel.snapPosition(candidateX, candidateY, wW, wH, others, thresholdX, thresholdY);
    return { nx: result.x, ny: result.y, snapped: result.snapped, snappedX: result.snappedX, snappedY: result.snappedY };
  },

  bindLayoutWidgetNodes() {
    // Same as the interactive-widget rendering path, but for layout preview thumbnails
    const E = this.el;
    E.canvas.querySelectorAll('.interactive-widget[data-type="layout"]').forEach(node => {
      const id = node.dataset.id;
      node.onpointerdown = e => {
        if (e.button !== 0) return;
        if (e.target.closest && e.target.closest('.ix-data-pill, .ix-data-popover')) {
          e.stopPropagation();
          return;
        }
        e.stopPropagation();
        // Shift/Ctrl/Cmd+click adds or removes a widget from the selection; a plain click on a widget that is
        // already part of a multi-selection keeps the group so it can be dragged together.
        const additive = e.shiftKey || e.ctrlKey || e.metaKey;
        let ids = this._selectionIds();
        if (additive && ids.includes(id) && ids.length > 1) {
          ids = ids.filter(x => x !== id);
          this.selectedWidgetIds = ids;
          this.selectedWidgetId = ids[ids.length - 1];
          this.selectedWidget = this.currentLayout?.widgets?.find(x => x.id === this.selectedWidgetId) || null;
          this._syncSelectionClasses();
          this.renderProps();
          return;
        }
        this._pendingCollapse = (!additive && ids.length > 1 && ids.includes(id)) ? id : null;
        if (additive) ids = [...ids.filter(x => x !== id), id];
        else if (!ids.includes(id)) ids = [id];
        this.selectedWidgetIds = ids;
        this.selectedWidgetId = id;
        const w = this.currentLayout?.widgets?.find(x => x.id === id);
        this.selectedWidget = w || null;
        if (this._ixDataPaneOpen()) {
          this.ixFocusWidgetId = id;
          this.paneMode = 'data';
        } else {
          this.paneMode = 'widget';
        }
        this._syncSelectionClasses();
        const rect = E.canvas.getBoundingClientRect();
        this.dragState = null;
        this.resizeState = null;
        this.rotationState = null;
        if (e.target.classList.contains('rotation-handle')) {
          const widgetRect = node.getBoundingClientRect();
          const centerX = widgetRect.left + widgetRect.width / 2;
          const centerY = widgetRect.top + widgetRect.height / 2;
          this.rotationState = {
            id,
            startAngle: Math.atan2(e.clientY - centerY, e.clientX - centerX) * 180 / Math.PI,
            rotation: Math.max(-180, Math.min(180, Number(w?.props?.rotation) || 0)),
          };
        } else if (e.target.classList.contains('resize-handle') || e.target.classList.contains('interactive-widget-label-arrow')) {
          const resizeHandles = ['nw','ne','sw','se','n','e','s','w'];
          const side = [...e.target.classList].find(c => resizeHandles.includes(c)) || 'se';
          const raw = this.displayBox(w);
          const g = this._isCodeWidget(w) ? this._fitCodeBox(raw, w) : raw;
          this.resizeState = {
            id, side,
            startX: e.clientX, startY: e.clientY,
            x: g.x || 0, y: g.y || 0,
            w: g.w || 20, h: g.h || 10,
            rect,
            codeOrig: this._isCodeWidget(w) ? { x: raw.x, y: raw.y, w: raw.w, h: raw.h } : null,
          };
        } else {
          const group = ids.length > 1
            ? ids.map(gid => this.currentLayout?.widgets?.find(x => x.id === gid)).filter(Boolean).map(g => {
                const raw = this.displayBox(g);
                const b = this._isCodeWidget(g) ? this._fitCodeBox(raw, g) : raw;
                return { id: g.id, x: Number(b.x) || 0, y: Number(b.y) || 0, w: Number(b.w) || 0, h: Number(b.h) || 0 };
              })
            : null;
          const raw = this.displayBox(w);
          const g = this._isCodeWidget(w) ? this._fitCodeBox(raw, w) : raw;
          this.dragState = {
            id, startX: e.clientX, startY: e.clientY, x: g.x || 0, y: g.y || 0, rect, group,
            codeOrig: this._isCodeWidget(w) ? { x: raw.x, y: raw.y, w: raw.w, h: raw.h } : null,
          };
        }
        node.setPointerCapture(e.pointerId);
        this.renderProps();
      };
      node.onpointermove = e => {
        const w = this.currentLayout?.widgets?.find(x => x.id === id);
        if (!w) return;
        if (this.rotationState?.id === id) {
          const widgetRect = node.getBoundingClientRect();
          const centerX = widgetRect.left + widgetRect.width / 2;
          const centerY = widgetRect.top + widgetRect.height / 2;
          const angle = Math.atan2(e.clientY - centerY, e.clientX - centerX) * 180 / Math.PI;
          let rotation = this.rotationState.rotation + (angle - this.rotationState.startAngle);
          while (rotation > 180) rotation -= 360;
          while (rotation < -180) rotation += 360;
          w.props = w.props || {};
          w.props.rotation = Math.max(-180, Math.min(180, rotation));
          this.rotationState.moved = true;
          node.style.transform = `rotate(${w.props.rotation}deg)`;
          const input = this.el.props?.querySelector('[data-prop="rotation"]');
          if (input) input.value = String(Math.round(w.props.rotation));
          return;
        }
        const s = this.dragState?.id === id ? this.dragState : this.resizeState?.id === id ? this.resizeState : null;
        if (!s) return;
        let dx = ((e.clientX - s.startX) / s.rect.width) * 100;
        let dy = ((e.clientY - s.startY) / s.rect.height) * 100;
        if (!s.moved && Math.abs(e.clientX - s.startX) < 2 && Math.abs(e.clientY - s.startY) < 2) return;
        s.moved = true;
        if (this._isCodeWidget(w)) this._commitCodeFit(w);
        const box = this._keyboardEditBox(w);
        if (box !== w && box.hidden) box.hidden = false;
        const snap = this._tplSnapGrid || { enabled: true, visible: true, size: 10, snap_size: 10 };
        if (this.dragState?.id === id && s.group) {
          // Group drag: move every selected widget by the same offset, kept inside the canvas as a block.
          const minX = Math.min(...s.group.map(g => g.x)), minY = Math.min(...s.group.map(g => g.y));
          const maxX = Math.max(...s.group.map(g => g.x + g.w)), maxY = Math.max(...s.group.map(g => g.y + g.h));
          dx = Math.max(-minX, Math.min(100 - maxX, dx));
          dy = Math.max(-minY, Math.min(100 - maxY, dy));
          for (const g of s.group) {
            const gw = this.currentLayout?.widgets?.find(x => x.id === g.id);
            if (!gw) continue;
            const gbox = this._keyboardEditBox(gw);
            if (gbox !== gw) gbox.hidden = false;
            gbox.x = g.x + dx;
            gbox.y = g.y + dy;
            const gnode = this._widgetNode(g.id);
            if (gnode) { gnode.style.left = gbox.x + '%'; gnode.style.top = gbox.y + '%'; }
          }
          return;
        }
        if (this.dragState?.id === id) {
          let nx = Math.max(0, Math.min(100 - box.w, s.x + dx));
          let ny = Math.max(0, Math.min(100 - box.h, s.y + dy));
          if (snap.enabled) {
            // Convert pixel snap settings to %: size/snap_size are in px, rect in px
            const gridCellX = (snap.size / s.rect.width) * 100;
            const gridCellY = (snap.size / s.rect.height) * 100;
            const threshX = (snap.snap_size / s.rect.width) * 100;
            const threshY = (snap.snap_size / s.rect.height) * 100;
            // Snap to widget edges first (higher priority), then snap to grid
            const edgeSnap = this.snapToWidgetEdges(nx, ny, w, threshX, threshY);
            nx = edgeSnap.snappedX ? edgeSnap.nx : this.snapToGrid(nx, gridCellX, threshX);
            ny = edgeSnap.snappedY ? edgeSnap.ny : this.snapToGrid(ny, gridCellY, threshY);
          }
          box.x = nx;
          box.y = ny;
        } else if (this.resizeState?.id === id) {
          const c = s.side || 'se';
          if (this._isCodeWidget(w) && window.ScreentraCodeDraw) {
            const aspect = this._codeBoxAspect(w);
            let next = ScreentraCodeDraw.resizeLocked(s, c, dx, dy, aspect, {
              canvas: this._codeCanvasSize(), unit: 'percent', minW: 6, minH: 5,
            });
            if (snap.enabled) {
              const gridCellX = (snap.size / s.rect.width) * 100;
              const gridCellY = (snap.size / s.rect.height) * 100;
              const threshX = (snap.snap_size / s.rect.width) * 100;
              const threshY = (snap.snap_size / s.rect.height) * 100;
              if (c.includes('w') || c === 'w') next.x = this.snapToGrid(next.x, gridCellX, threshX);
              if (c.includes('e') || c === 'e') next.w = Math.max(6, this.snapToGrid(next.x + next.w, gridCellX, threshX) - next.x);
              if (c.includes('n') || c === 'n') next.y = this.snapToGrid(next.y, gridCellY, threshY);
              if (c.includes('s') || c === 's') next.h = Math.max(5, this.snapToGrid(next.y + next.h, gridCellY, threshY) - next.y);
              next = ScreentraCodeDraw.snapLocked(next, c, aspect, {
                start: s, canvas: this._codeCanvasSize(), unit: 'percent', minW: 6, minH: 5,
              });
            }
            box.x = next.x; box.y = next.y; box.w = next.w; box.h = next.h;
          } else if (c === 'nw') {
            const nx0 = Math.max(0, Math.min(s.x + s.w - 6, s.x + dx));
            const ny0 = Math.max(0, Math.min(s.y + s.h - 5, s.y + dy));
            const gridCellX = snap.enabled ? (snap.size / s.rect.width) * 100 : 0;
            const gridCellY = snap.enabled ? (snap.size / s.rect.height) * 100 : 0;
            const threshX = snap.enabled ? (snap.snap_size / s.rect.width) * 100 : 0;
            const threshY = snap.enabled ? (snap.snap_size / s.rect.height) * 100 : 0;
            box.w = Math.max(6, s.w + (s.x - nx0));
            box.h = Math.max(5, s.h + (s.y - ny0));
            box.x = snap.enabled ? this.snapToGrid(nx0, gridCellX, threshX) : nx0;
            box.y = snap.enabled ? this.snapToGrid(ny0, gridCellY, threshY) : ny0;
          } else if (c === 'ne') {
            const ny0 = Math.max(0, Math.min(s.y + s.h - 5, s.y + dy));
            const gridCellY = snap.enabled ? (snap.size / s.rect.height) * 100 : 0;
            const threshY = snap.enabled ? (snap.snap_size / s.rect.height) * 100 : 0;
            box.w = Math.max(6, Math.min(100 - s.x, s.w + dx));
            box.h = Math.max(5, s.h + (s.y - ny0));
            box.y = snap.enabled ? this.snapToGrid(ny0, gridCellY, threshY) : ny0;
          } else if (c === 'sw') {
            const nx0 = Math.max(0, Math.min(s.x + s.w - 6, s.x + dx));
            const gridCellX = snap.enabled ? (snap.size / s.rect.width) * 100 : 0;
            const threshX = snap.enabled ? (snap.snap_size / s.rect.width) * 100 : 0;
            box.w = Math.max(6, s.w + (s.x - nx0));
            box.h = Math.max(5, Math.min(100 - s.y, s.h + dy));
            box.x = snap.enabled ? this.snapToGrid(nx0, gridCellX, threshX) : nx0;
          } else if (c === 'w') {
            const nx0 = Math.max(0, Math.min(s.x + s.w - 6, s.x + dx));
            const gridCellX = snap.enabled ? (snap.size / s.rect.width) * 100 : 0;
            const threshX = snap.enabled ? (snap.snap_size / s.rect.width) * 100 : 0;
            box.w = Math.max(6, s.w + (s.x - nx0));
            box.x = snap.enabled ? this.snapToGrid(nx0, gridCellX, threshX) : nx0;
          } else if (c === 'n') {
            const ny0 = Math.max(0, Math.min(s.y + s.h - 5, s.y + dy));
            const gridCellY = snap.enabled ? (snap.size / s.rect.height) * 100 : 0;
            const threshY = snap.enabled ? (snap.snap_size / s.rect.height) * 100 : 0;
            box.h = Math.max(5, s.h + (s.y - ny0));
            box.y = snap.enabled ? this.snapToGrid(ny0, gridCellY, threshY) : ny0;
          } else if (c === 'e') {
            box.w = Math.max(6, Math.min(100 - s.x, s.w + dx));
          } else if (c === 's') {
            box.h = Math.max(5, Math.min(100 - s.y, s.h + dy));
          } else {
            box.w = Math.max(6, Math.min(100 - s.x, s.w + dx));
            box.h = Math.max(5, Math.min(100 - s.y, s.h + dy));
          }
        }
        node.style.left = box.x + '%';
        node.style.top = box.y + '%';
        node.style.width = box.w + '%';
        node.style.height = box.h + '%';
      };
      node.onpointerup = () => {
        const changed = !!(this.dragState?.moved || this.resizeState?.moved || this.rotationState?.moved);
        this.dragState = null;
        this.resizeState = null;
        this.rotationState = null;
        // A plain click selects; only a real move/resize/rotate is saved (and becomes an undo step).
        if (changed) {
          this.saveCurrent();
          this.renderCanvas();
        } else if (this._pendingCollapse === id) {
          // A plain click (no drag) on one widget of a group selects just that widget.
          this.selectedWidgetIds = [id];
          this._syncSelectionClasses();
        }
        this._pendingCollapse = null;
        this.renderProps();
        this._syncKeyboardPreviewForSelection();
      };
      node.oncontextmenu = e => {
        e.preventDefault();
        e.stopPropagation();
        this.closeContextMenu();
        this.showContextMenu(e.clientX, e.clientY, id);
      };
    });
  },

  // Make sure there's an active layout. If the user clicks a widget
  // before creating or selecting one, auto-create a default layout
  // instead of failing silently. Returns true if a layout is ready
  // (either pre-existing or just created); false if the create failed.
  async ensureCurrentLayout() {
    if (this.currentLayout) return true;
    const name = 'Untitled Layout ' + new Date().toLocaleString();
    const layout = { id: '', name, interactive: false, page_type: 'single', timing_mode: 'global', duration: 15, shuffle: false, items: [], widgets: [] };
    try {
      const saved = await API.saveLayout(layout);
      this.layouts.unshift(saved);
      this.switchToLayout(saved.id);
      this.renderSidebar();
      return true;
    } catch (e) {
      alert('Failed to create layout: ' + e.message);
      return false;
    }
  },

  _addonWidgetForType(type) {
    const key = String(type || '');
    return (this.addonWidgetTypes || []).find(addon => `addon:${addon.addon_id}:${addon.id}` === key) || null;
  },

  _addonRegistration(type) {
    return this._addonWidgetForType(type);
  },

  _dropdownFilterMode(p) {
    const mode = String((p && p.options_filter_mode) || '').trim();
    if (mode === 'hide_filled' || mode === 'only_filled' || mode === 'match_value' || mode === 'all') return mode;
    return p && p.options_hide_filled ? 'hide_filled' : 'match_value';
  },

  _filterFieldType(cols, key) {
    const field = (cols || []).find((f) => f.key === key);
    return field && (field.type || field.field_type);
  },

  _filterOp(raw, opts) {
    const op = String(raw || '').trim();
    const allowFilled = !opts || opts.filled !== false;
    const allowContains = !opts || opts.contains !== false;
    if (op === 'contains' && allowContains) return 'contains';
    if (op === 'filled' && allowFilled) return 'filled';
    if (op === 'empty' || op === 'none' || op === 'blank') return 'empty';
    return 'equals';
  },

  _filterOpNeedsValue(op) {
    return op !== 'filled' && op !== 'empty';
  },

  _boolFilterChoice(value) {
    const text = String(value == null ? '' : value).trim().toLowerCase();
    if (!text || text === '__none__') return '';
    if (['false', 'no', 'n', '0', 'off'].includes(text)) return 'No';
    if (['true', 'yes', 'y', '1', 'on', 'checked'].includes(text)) return 'Yes';
    return '';
  },

  _filterValueControlHtml(opts) {
    const idAttr = opts.id ? ` id="${this.esc(opts.id)}"` : '';
    const propAttr = opts.prop === 'options_filter_value' ? ' data-prop="options_filter_value"'
      : opts.prop === 'lookup_filter_value' ? ' data-prop="lookup_filter_value"'
      : '';
    const disabled = opts.disabled ? ' disabled' : '';
    if (opts.bool) {
      const none = opts.op === 'empty';
      const selected = none ? '__none__' : this._boolFilterChoice(opts.value);
      return `<select${idAttr}${propAttr} class="select" style="${opts.style || 'width:100%'}"${disabled}><option value="" ${!none && !selected ? 'selected' : ''}>Choose a value</option><option value="__none__" ${none ? 'selected' : ''}>None (empty / not set)</option><option value="No" ${selected === 'No' ? 'selected' : ''}>False (No)</option><option value="Yes" ${selected === 'Yes' ? 'selected' : ''}>True (Yes)</option></select>`;
    }
    return `<input${idAttr}${propAttr} class="text-input" style="${opts.style || 'width:100%'}" maxlength="200" value="${this.esc(opts.value || '')}"${disabled}>`;
  },

  _dropdownFilterHelp(cols, filledKey, mode) {
    const field = (cols || []).find((f) => f.key === filledKey);
    const type = field && (field.type || field.field_type);
    if (mode === 'only_filled') {
      if (type === 'bool') return 'This Yes/No column keeps a row when it is Yes (true). No (false) counts as unchecked/available and is hidden.';
      if (filledKey && field) return 'This column keeps a row when it has a value. Blank counts as empty and is hidden.';
      return 'Yes/No: false counts as unchecked/available; true counts as checked/out. Text/other: blank counts as empty; any value counts as filled.';
    }
    if (mode === 'match_value') {
      if (type === 'bool') return 'True (Yes) matches true. False (No) matches false, not blank. None matches empty / not set. Invert keeps rows that do not match. Leave the column empty to show every row.';
      return 'Matching ignores case and surrounding spaces. None matches blank, missing, or whitespace-only cells. Invert keeps rows that do not match. Leave the column empty to show every row.';
    }
    if (type === 'bool') return 'This Yes/No column hides a row when it is Yes (true). No (false) counts as unchecked/available and stays on the list.';
    if (filledKey && field) return 'This column hides a row when it has a value. Blank counts as empty and stays on the list.';
    return 'Yes/No: false counts as unchecked/available; true counts as checked/out. Text/other: blank counts as empty; any value counts as filled.';
  },

  _ensureDropdownMatchMode(props) {
    if (!props) return;
    const mode = String(props.options_filter_mode || '').trim();
    if (!mode && !props.options_hide_filled) props.options_filter_mode = 'match_value';
    if (this._dropdownFilterMode(props) === 'match_value' && !props.options_filter_op) props.options_filter_op = 'equals';
  },

  _dropdownTableOptionsHtml(p, widget) {
    this._ensureDirectoryContext();
    const ctx = this._dirCtx || { loading: true, tables: [], fields: {} };
    const style = 'width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);';
    const tableId = p.options_table_id || '';
    if (ctx.loading) {
      return `<div class="prop-group"><label>Table</label><select data-prop="options_table_id" class="select" style="${style}"><option value="${this.esc(tableId)}">Loading tables…</option></select></div>`;
    }
    const tables = (ctx.tables || []).filter((t) => !t.archived_at);
    let tableOpts = '<option value="">Choose a table</option>' + tables.map((t) => `<option value="${this.esc(t.id)}" ${t.id === tableId ? 'selected' : ''}>${this.esc(t.name)}</option>`).join('');
    if (tableId && !tables.some((t) => t.id === tableId)) tableOpts += `<option value="${this.esc(tableId)}" selected>${this.esc(tableId)}</option>`;
    const detail = tableId && ctx.fields ? ctx.fields[tableId] : null;
    const cols = ((detail && detail.fields) || []).filter((f) => f.hidden_in_version == null);
    const colOpts = (selected, blank) => [blank].concat(cols.map((f) => `<option value="${this.esc(f.key)}" ${selected === f.key ? 'selected' : ''}>${this.esc(f.label || f.key)}</option>`)).join('') + ((selected && !cols.some((f) => f.key === selected)) ? `<option value="${this.esc(selected)}" selected>${this.esc(selected)}</option>` : '');
    const filterMode = this._dropdownFilterMode(p);
    const filterOn = filterMode === 'hide_filled' || filterMode === 'only_filled' || filterMode === 'match_value';
    const matchValue = filterMode === 'match_value';
    const filledType = this._filterFieldType(cols, p.options_filled_key || '');
    const boolMatch = filledType === 'bool';
    const matchOp = this._filterOp(p.options_filter_op, { filled: false, contains: !boolMatch });
    const matchNeedsValue = matchValue && this._filterOpNeedsValue(matchOp);
    const sort = p.options_sort || 'natural';
    const draft = this._ixDraft && this.currentLayout && this._ixDraft.layoutId === this.currentLayout.id ? this._ixDraft : null;
    const layoutTable = draft && draft.table_id;
    const layoutMatch = draft && draft.row_update && draft.row_update.match_key;
    const followingTable = !!(layoutTable && tableId === layoutTable);
    const followingValue = !!(layoutMatch && (p.options_value_key || '') === layoutMatch);
    const widgetId = widget && widget.id;
    const reveal = widgetId && this._ixDropdownReveal && this._ixDropdownReveal[widgetId];
    const layoutTableName = ((tables.find((t) => t.id === layoutTable) || {}).name) || layoutTable || '';
    const tableName = ((tables.find((t) => t.id === tableId) || {}).name) || tableId;
    const mismatch = window.EditorData && draft && widget ? (EditorData.dropdownMismatches(this.currentLayout, draft, tables) || []).find((item) => item.widgetId === widgetId) : null;
    const compact = followingTable && !reveal;
    const sortLabel = sort === 'value' ? 'Value sort' : sort === 'label' ? 'Label sort' : 'Natural sort';
    const listSummary = [sortLabel, p.options_dedupe === false ? 'keeps duplicates' : 'hides duplicates', p.options_label_key ? 'custom label' : ''].filter(Boolean).join(' · ');
    const listOpen = widgetId && this._ixListMoreOpen && this._ixListMoreOpen[widgetId];
    const labelDefault = !p.options_label_key;
    return `
      ${compact ? `<div class="prop-group ix-follow-table"><small class="tpl-field-help" style="display:block;color:#888;">Using the layout's table: ${this.esc(layoutTableName)} <button type="button" class="btn btn-secondary btn-sm" data-dd-reveal="${this.esc(widgetId || '')}">change</button></small>
        <div hidden><select data-prop="options_table_id" class="select" style="${style}">${tableOpts}</select></div></div>` : `<div class="prop-group"><label>Table</label><select data-prop="options_table_id" class="select" style="${style}">${tableOpts}</select></div>`}
      ${compact && followingValue ? `<div class="prop-group"><small class="tpl-field-help" style="display:block;color:#888;">Value column: ${this.esc(layoutMatch)} (same)</small><div hidden><select data-prop="options_value_key" class="select" style="${style}">${colOpts(p.options_value_key || '', '<option value="">Choose a column</option>')}</select></div></div>` : `<div class="prop-group"><label>Value column</label><select data-prop="options_value_key" class="select" style="${style}">${colOpts(p.options_value_key || '', '<option value="">Choose a column</option>')}</select>${tableId && !detail ? '<small class="tpl-field-help" style="display:block;color:#888;">Loading columns…</small>' : ''}</div>`}
      ${mismatch ? `<div class="ix-warn">⚠ ${this.esc(mismatch.text)} <button type="button" class="btn btn-secondary btn-sm" data-dd-fix="${this.esc(mismatch.widgetId)}" data-dd-table="${this.esc(mismatch.tableId || '')}" data-dd-value="${this.esc(mismatch.valueKey || '')}">${this.esc(mismatch.fix)}</button></div>` : ''}
      ${labelDefault ? '' : `<div class="prop-group"><label>Label column</label><select data-prop="options_label_key" class="select" style="${style}">${colOpts(p.options_label_key || '', '<option value="">Same as the value</option>')}</select><small class="tpl-field-help" style="display:block;color:#888;">Optional. The kiosk can show a name while saving the value column.</small></div>`}
      <div class="prop-group"><label>Row filter</label><select data-prop="options_filter_mode" class="select" style="${style}"><option value="match_value" ${filterMode === 'match_value' ? 'selected' : ''}>Match a specific value</option><option value="all" ${filterMode === 'all' ? 'selected' : ''}>Show all rows</option><option value="hide_filled" ${filterMode === 'hide_filled' ? 'selected' : ''}>Hide rows that are filled or checked (Yes)</option><option value="only_filled" ${filterMode === 'only_filled' ? 'selected' : ''}>Only show rows that are filled or checked (Yes)</option></select><small class="tpl-field-help" style="display:block;color:#888;">Match a specific value is the default. Leave the column empty to show every row. Check-out hides filled rows; check-in shows only filled rows.</small></div>
      <div class="prop-group" ${filterOn ? '' : 'hidden'}><label>Column to check</label><select data-prop="options_filled_key" class="select" style="${style}">${colOpts(p.options_filled_key || '', '<option value="">Choose a column</option>')}</select><small class="tpl-field-help" style="display:block;color:#888;">${this.esc(this._dropdownFilterHelp(cols, p.options_filled_key || '', filterMode))}</small></div>
      <div class="prop-group" ${matchValue ? '' : 'hidden'}><label>Match</label><select data-prop="options_filter_op" class="select" style="${style}"><option value="equals" ${matchOp === 'equals' ? 'selected' : ''}>Equals</option>${boolMatch ? '' : `<option value="contains" ${matchOp === 'contains' ? 'selected' : ''}>Contains</option>`}<option value="empty" ${matchOp === 'empty' ? 'selected' : ''}>None (empty / not set)</option></select></div>
      <div class="prop-group" ${matchNeedsValue ? '' : 'hidden'}><label>Value</label>${this._filterValueControlHtml({ prop: 'options_filter_value', value: p.options_filter_value || '', bool: boolMatch, op: matchOp, style })}</div>
      <div class="prop-group" ${matchValue ? '' : 'hidden'}><label><input type="checkbox" data-prop="options_filter_invert" ${p.options_filter_invert ? 'checked' : ''}> Invert (hide matching rows instead)</label></div>
      <details class="ix-list-more" data-list-more="${this.esc(widgetId || '')}" ${listOpen ? 'open' : ''}><summary>More list options · ${this.esc(listSummary)}</summary>
        ${labelDefault ? `<div class="prop-group"><label>Label column</label><select data-prop="options_label_key" class="select" style="${style}">${colOpts(p.options_label_key || '', '<option value="">Same as the value</option>')}</select><small class="tpl-field-help" style="display:block;color:#888;">Optional. The kiosk can show a name while saving the value column.</small></div>` : ''}
        <div class="prop-group"><label>Sort</label><select data-prop="options_sort" class="select" style="${style}"><option value="natural" ${sort === 'natural' ? 'selected' : ''}>Natural (Laptop 2 before Laptop 10)</option><option value="value" ${sort === 'value' ? 'selected' : ''}>Value</option><option value="label" ${sort === 'label' ? 'selected' : ''}>Label</option></select></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="options_dedupe" ${p.options_dedupe === false ? '' : 'checked'}> Hide duplicate values</label></div>
      </details>
    `;
  },

  _directoryOpenEntryHtml(p) {
    this._ensureDirectoryContext();
    const ctx = this._dirCtx || { loading: true, tables: [], fields: {} };
    const style = 'width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);';
    const currentId = p.open_table_id || '';
    const currentKey = p.open_name_key || '';
    if (ctx.loading) {
      return `<div class="prop-group"><label>Sign-in table</label><select id="dir-open-table" data-prop="open_table_id" class="select" style="${style}"><option value="${this.esc(currentId)}">${currentId ? this.esc(currentId) : 'Loading tables…'}</option></select></div>
        <div class="prop-group"><label>Name column</label><select id="dir-open-name" data-prop="open_name_key" class="select" style="${style}"><option value="${this.esc(currentKey)}">${currentKey ? this.esc(currentKey) : 'Loading columns…'}</option></select></div>`;
    }
    const tables = (ctx.tables || []).filter((t) => !t.archived_at);
    let opts = '<option value="">This form\'s table</option>' + tables.map((t) => `<option value="${this.esc(t.id)}" ${t.id === currentId ? 'selected' : ''}>${this.esc(t.name)}</option>`).join('');
    if (currentId && !tables.some((t) => t.id === currentId)) opts += `<option value="${this.esc(currentId)}" selected>${this.esc(currentId)}</option>`;
    const detail = currentId && ctx.fields ? ctx.fields[currentId] : null;
    const cols = ((detail && detail.fields) || []).filter((f) => f.hidden_in_version == null);
    let nameOpts = '<option value="">Choose a column</option>' + cols.map((f) => `<option value="${this.esc(f.key)}" ${f.key === currentKey ? 'selected' : ''}>${this.esc(f.label || f.key)}</option>`).join('');
    if (currentKey && !cols.some((f) => f.key === currentKey)) nameOpts += `<option value="${this.esc(currentKey)}" selected>${this.esc(currentKey)}</option>`;
    return `<div class="prop-group"><label>Sign-in table</label><select id="dir-open-table" data-prop="open_table_id" class="select" style="${style}">${opts}</select><small class="tpl-field-help" style="display:block;color:#888;">Open entries are people who submitted that form today and have not been signed out.</small></div>
      <div class="prop-group"><label>Name column</label><select id="dir-open-name" data-prop="open_name_key" class="select" style="${style}">${nameOpts}</select>${currentId && !detail ? '<small class="tpl-field-help" style="display:block;color:#888;">Loading columns…</small>' : ''}</div>`;
  },

  addWidget(type, px, py) {
    // No current layout? Make one instead of failing silently.
    if (!this.currentLayout) {
      this.ensureCurrentLayout().then(ok => {
        if (ok) this.addWidget(type, px, py);
      });
      return;
    }
    const canvas = this.el.canvas;
    const rect = canvas.getBoundingClientRect();
    let x, y;
    if (typeof px === 'number') {
      x = Math.max(0, Math.min(80, ((px / rect.width) * 100) - 8));
      y = Math.max(0, Math.min(80, ((py / rect.height) * 100) - 5));
    } else {
      const widgets = this.currentLayout?.widgets || [];
      y = 12 + (widgets.length % 5) * 8;
      x = 12;
    }
    const palette = window.EditorData?.widgetFromPaletteType(type);
    const widgetType = palette ? palette.type : type;
    const id = this.uid();
    const w = this.makeLayoutWidget(widgetType, id, x, y);
    if (palette && palette.props) w.props = { ...w.props, ...palette.props };
    if (this._isCodeWidget(w)) this._commitCodeFit(w);
    const existingZ = (this.currentLayout.widgets || []).reduce((max, item) => Math.max(max, Number(item.z) || 0), -1);
    w.z = existingZ + 1;
    (this.currentLayout.widgets = this.currentLayout.widgets || []).push(w);
    this.selectedWidgetId = id;
    this.selectedWidget = w;
    this.paneMode = 'widget';
    this.saveCurrent();
    this.renderCanvas();
    this.renderProps();
  },

  // Make a new widget for a layout. Both display and interactive widget
  // types use this factory — an interactive layout is one with
  // `interactive: true`, and the runtime client decides whether to wire
  // up input handlers based on that flag.
  makeLayoutWidget(type, id, x, y) {
    const addon = this._addonWidgetForType(type);
    if (addon) {
      const widget = this.makeLayoutWidget(addon.host_renderer, id, x, y);
      const defaultProps = addon.default_props && typeof addon.default_props === 'object' && !Array.isArray(addon.default_props) ? addon.default_props : {};
      widget.props = {
        ...widget.props,
        ...defaultProps,
        _addon_id: addon.addon_id,
        _addon_type: addon.id,
        _addon_version: addon.addon_version,
        _addon_label: addon.name,
      };
      return widget;
    }
    const base = { id, type, x, y, w: 30, h: 20, z: 1, props: {} };
    if (type === 'text') return { ...base, w: 40, h: 15, props: { content: 'text widget', font_size: 18, color: '#ffffff', font_family: 'sans-serif' } };
    if (type === 'image') return { ...base, w: 40, h: 30, props: { url: '', playlist: [], loop: true, shuffle: false, slide_duration: 10, alt: 'Image', fit: 'cover', radius: 0, radius_tl: 0, radius_tr: 0, radius_br: 0, radius_bl: 0 } };
    if (type === 'video') return { ...base, w: 50, h: 30, props: { url: '', playlist: [], loop: true, shuffle: false, muted: false, fit: 'cover' } };
    if (type === 'camera') return { ...base, w: 40, h: 30, props: { source_type: 'usb', capture_enabled: false, facing_mode: 'environment', filter: 'none' } };
    if (type === 'clock') return { ...base, w: 20, h: 12, props: { format: 'HH:mm', font_size: 36, color: '#ffffff' } };
    if (type === 'date') return { ...base, w: 25, h: 10, props: { format: 'dddd, MMMM D', font_size: 24 } };
    if (type === 'weather') {
      const baseProps = { city: '', units: 'metric', shown_days: 4, weather_morning_icon: 'off' };
      const weatherPresets = (this.presetCache || {}).weather || [];
      const defaultPreset = weatherPresets.find(item => item.is_builtin) || weatherPresets.find(item => item.name === 'Weather Simple Rows');
      let presetProps = {};
      try { presetProps = typeof defaultPreset?.props_json === 'string' ? JSON.parse(defaultPreset.props_json) : (defaultPreset?.props_json || {}); } catch (_) { presetProps = {}; }
      return { ...base, w: 30, h: 20, props: { ...baseProps, ...presetProps, shown_days: 4, ...(defaultPreset ? { preset: defaultPreset.id } : {}) } };
    }
    if (type === 'traffic') {
      const baseProps = { area_label: '', lat: null, lon: null, radius_miles: 25, max_events: 3, hide_if_empty: true, traffic_variable: 'traffic_summary', hide_long_term_closures: false, long_term_closure_days: 5, manual_closure_blocking: false, blocked_closures: [] };
      const trafficPresets = (this.presetCache || {}).traffic || [];
      const defaultPreset = trafficPresets.find(item => item.is_builtin);
      let presetProps = {};
      try { presetProps = typeof defaultPreset?.props_json === 'string' ? JSON.parse(defaultPreset.props_json) : (defaultPreset?.props_json || {}); } catch (_) { presetProps = {}; }
      return { ...base, w: 42, h: 28, props: { ...baseProps, ...presetProps, area_label: '', lat: null, lon: null, radius_miles: 25, max_events: 3, hide_if_empty: true, traffic_variable: 'traffic_summary', hide_long_term_closures: false, long_term_closure_days: 5, manual_closure_blocking: false, blocked_closures: [], ...(defaultPreset ? { preset: defaultPreset.id } : {}) } };
    }
    if (type === 'countdown') return { ...base, w: 30, h: 12, props: { targetDate: '', countdown_mode: 'date', duration_value: 5, duration_unit: 'minutes', expiry_text: '', font_size: 48, hide_on_layout: false, expiry_action: 'none', expiry_target_layout: '' } };
    if (type === 'sound') return { ...base, w: 10, h: 8, props: { playlist: [], replay: true, shuffle: false, trigger_mode: 'auto', volume: 0.7, priority: 10 } };
    if (type === 'embed') return { ...base, w: 40, h: 30, props: { url: '', aspectRatio: '16:9', web_type: 'page' } };
    if (type === 'calendar') return { ...base, w: 40, h: 35, props: { max_events: 5, ical_url: '', time_format: '12', calendar_time_overrides: [] } };
    // Shape widget. Matches the player runtime's props (player.js
    // `w.widget_type === 'rectangle'` branch): color, shape_mode,
    // radius, radius_tl/tr/br/bl, opacity, line_thickness.
    if (type === 'rectangle') return { ...base, w: 30, h: 20, props: { color: '#e94560', shape_mode: 'rectangle', radius: 0, radius_tl: 0, radius_tr: 0, radius_br: 0, radius_bl: 0, opacity: 100, line_thickness: 6, line_orientation: 'horizontal' } };
    if (type === 'line' || type === 'divider' || type === 'rule' || type === 'separator') return { ...base, type: 'rectangle', w: 40, h: 4, props: { color: '#000000', shape_mode: 'line', shape: 'line', line_thickness: 3, line_orientation: 'horizontal', opacity: 100 } };
    if (type === 'code' || type === 'qr' || type === 'barcode') return { ...base, w: 16, h: 16, props: { text: 'SCREENTRA', source: 'static', symbology: type === 'barcode' ? 'code128' : 'qr', color: '#000000', background: '#ffffff', ecc: 'M' } };
    // Interactive widgets
    if (type === 'button') return { ...base, w: 24, h: 10, props: { label: 'Go to layout', targetPageId: '', style: 'primary', action: 'page_switch', opacity: 100 } };
    if (type === 'dropdown') return { ...base, w: 28, h: 9, props: { label: 'Choose option', options: ['Option A', 'Option B', 'Option C'] } };
    if (type === 'checkbox') return { ...base, w: 24, h: 8, props: { label: 'I agree', checked: false } };
    if (type === 'checkbox-list') return { ...base, w: 30, h: 18, props: { label: 'Select items', options: ['First', 'Second', 'Third'] } };
    if (type === 'radio') return { ...base, w: 30, h: 18, props: { label: 'Pick one', options: ['One', 'Two', 'Three'], selected: 'One' } };
    if (type === 'textbox') return { ...base, w: 30, h: 9, props: { label: 'Text Input', placeholder: 'Type here...', value: '' } };
    if (type === 'directory-person') return { ...base, w: 36, h: 12, props: { label: 'Name', placeholder: 'Type a name', include_email: false, department: '', org_unit: '', min_chars: 2, sources: 'directory', open_table_id: '', open_name_key: '', close_open: true } };
    if (type === 'checkin-lookup') return { ...base, w: 52, h: 22, props: { scan_widget_id: '', open_table_id: '', device_key: '', name_key: '', directory_table_id: '', device_name_key: '', show_keys: [] } };
    if (type === 'field-lookup') return { ...base, w: 42, h: 16, props: { label: 'Field lookup', lookup_table_id: '', source_widget_id: '', match_key: '', display_key: '', empty_text: 'Enter a value to look up', not_found_text: 'No match' } };
    if (type === 'scanner-input') return { ...base, w: 36, h: 14, props: { label: 'Scan', placeholder: 'Scan a code', terminator: 'both', value: '' } };
    if (type === 'data-table' || type === 'data-table-display') return { ...base, type: 'data-table-display', w: 50, h: 33, props: { display_table_id: '', display_columns: [], display_filter_key: '', display_filter_op: 'equals', display_filter_value: '', display_filter_invert: false, opacity: 100, display_only: true, editable: false } };
    if (type === 'keyboard') return { ...base, w: 60, h: 30, props: { label: 'Keyboard', mode: 'full', visibility: 'on_focus' } };
    return base;
  },

  uid() {
    return Math.random().toString(36).slice(2, 8) + '-' + Date.now().toString(36);
  },

  _directoryKind(p) {
    return p && (p.source_kind === 'directory_table' || p.source_kind === 'signins') ? p.source_kind : 'google';
  },

  _ensureDirectoryContext() {
    if (this._dirCtx) return;
    this._dirCtx = { loading: true, tables: [], google: false, fields: {} };
    Promise.all([
      fetch('/api/data/tables').then((r) => r.ok ? r.json() : { tables: [] }).catch(() => ({ tables: [] })),
      fetch('/api/google-directory').then((r) => r.ok ? r.json() : { configured: false }).catch(() => ({ configured: false })),
    ]).then(([list, google]) => {
      const fields = (this._dirCtx && this._dirCtx.fields) || {};
      this._dirCtx = { loading: false, tables: (list && list.tables) || [], google: !!(google && google.configured), fields };
      const selected = this.selectedWidget;
      const selectedType = selected && (selected.type || selected.widget_type);
      if (this._ixDataPaneOpen() || selectedType === 'directory-person' || selectedType === 'checkin-lookup' || selectedType === 'field-lookup' || selectedType === 'dropdown') this.renderProps();
      if (this._ixDataPopover && this.ixPaintDataLinkPopover) this.ixPaintDataLinkPopover();
    });
  },

  _directorySourceOptions(p) {
    this._ensureDirectoryContext();
    const kind = this._directoryKind(p);
    const ctx = this._dirCtx;
    const googleOn = !!(ctx && ctx.google);
    const showGoogle = !ctx || ctx.loading || googleOn || kind === 'google';
    let html = '';
    if (showGoogle) {
      const note = ctx && !ctx.loading && !googleOn ? ' (not set up)' : '';
      html += `<option value="google" ${kind === 'google' ? 'selected' : ''}>Google directory${note}</option>`;
    }
    html += `<option value="directory_table" ${kind === 'directory_table' ? 'selected' : ''}>Table lookup</option>`;
    html += `<option value="signins" ${kind === 'signins' ? 'selected' : ''}>Today's sign-ins</option>`;
    return html;
  },

  _directoryTableSourceHtml(w) {
    this._ensureDirectoryContext();
    const p = w.props || {};
    const kind = this._directoryKind(p);
    const ctx = this._dirCtx || { loading: true, tables: [], fields: {} };
    if (ctx.loading) return '<p class="tpl-field-help" style="color:#888;">Loading tables…</p>';
    const tables = (ctx.tables || []).filter((t) => !t.archived_at);
    const options = ['<option value="">Choose a table</option>'].concat(tables.map((t) => `<option value="${this.esc(t.id)}" ${p.lookup_table_id === t.id ? 'selected' : ''}>${this.esc(t.name)}</option>`)).join('');
    const detail = p.lookup_table_id && ctx.fields ? ctx.fields[p.lookup_table_id] : null;
    let columns = '';
    if (p.lookup_table_id && !detail) {
      columns = '<p class="tpl-field-help" style="color:#888;">Loading columns…</p>';
    } else if (detail) {
      const fields = (detail.fields || []).filter((f) => f.hidden_in_version == null);
      const search = new Set(p.search_keys || []);
      const display = new Set(p.display_keys || []);
      const checks = (name, selected) => fields.map((f) => `<label style="display:flex;gap:.4rem;align-items:center;margin:.15rem 0;"><input type="checkbox" data-dir-${name} value="${this.esc(f.key)}" ${selected.has(f.key) ? 'checked' : ''}> ${this.esc(f.label)}${f.pii ? ' <span style="color:#fbbf24;">PII</span>' : ''}</label>`).join('');
      const labelOpts = fields.map((f) => `<option value="${this.esc(f.key)}" ${p.label_key === f.key ? 'selected' : ''}>${this.esc(f.label)}</option>`).join('');
      const targets = ((this.currentLayout && this.currentLayout.widgets) || []).filter((x) => x.id !== w.id && ['textbox', 'dropdown', 'radio', 'checkbox', 'checkbox-list'].includes(x.type || x.widget_type));
      const map = p.fill_map || {};
      const fills = targets.map((t) => {
        const col = map[t.id] || '';
        const opts = ['<option value="">Do not fill</option>'].concat(fields.map((f) => `<option value="${this.esc(f.key)}" ${col === f.key ? 'selected' : ''}>${this.esc(f.label)}${f.pii ? ' (personal)' : ''}</option>`)).join('');
        const label = (t.props && t.props.label) || t.type || 'Field';
        return `<label style="display:block;margin:.35rem 0;">${this.esc(label)}<select data-dir-fill="${this.esc(t.id)}" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">${opts}</select></label>`;
      }).join('') || '<p class="tpl-field-help" style="color:#888;">Add another form field to this layout to fill it from a column.</p>';
      columns = `
        <div class="prop-group"><label>Columns to search</label>${checks('search', search) || '<p class="tpl-field-help">This table has no columns yet.</p>'}</div>
        <div class="prop-group"><label>Main label</label><select id="dir-label-key" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="">Choose a column</option>${labelOpts}</select><small class="tpl-field-help" style="display:block;color:#888;">This is the name that fills the search box.</small></div>
        <div class="prop-group"><label>Also show in suggestions</label>${checks('display', display)}<small class="tpl-field-help" style="display:block;color:#888;">Personal columns are sent to the screen only when they are shown here, or chosen as the main label.</small></div>
        <div class="prop-group"><label>Fill form fields</label>${fills}<small class="tpl-field-help" style="display:block;color:#888;">A personal column is copied into the form only when it is also shown in the suggestion.</small></div>
      `;
      if (kind === 'directory_table') {
        const filterKey = p.lookup_filter_key || '';
        const filterType = this._filterFieldType(fields, filterKey);
        const boolFilter = filterType === 'bool';
        const filterOp = this._filterOp(p.lookup_filter_op, { filled: true, contains: !boolFilter });
        const filterNeedsValue = !!filterKey && this._filterOpNeedsValue(filterOp);
        const filterStyle = 'width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);';
        const keyOpts = ['<option value="">No filter</option>'].concat(fields.map((f) => `<option value="${this.esc(f.key)}" ${filterKey === f.key ? 'selected' : ''}>${this.esc(f.label)}</option>`)).join('');
        columns += `
        <div class="prop-group"><label>Row filter column</label><select id="dir-lookup-filter-key" data-prop="lookup_filter_key" class="select" style="${filterStyle}">${keyOpts}</select><small class="tpl-field-help" style="display:block;color:#888;">Optional. Limit suggestions to rows that match this column. Matching ignores case. None matches empty / not set. For Yes/No columns, False (No) is not the same as None. Invert keeps rows that do not match. Leave the column empty to show every row.</small></div>
        <div class="prop-group" ${filterKey ? '' : 'hidden'}><label>Match</label><select id="dir-lookup-filter-op" data-prop="lookup_filter_op" class="select" style="${filterStyle}"><option value="equals" ${filterOp === 'equals' ? 'selected' : ''}>Equals</option>${boolFilter ? '' : `<option value="contains" ${filterOp === 'contains' ? 'selected' : ''}>Contains</option>`}<option value="empty" ${filterOp === 'empty' ? 'selected' : ''}>None (empty / not set)</option><option value="filled" ${filterOp === 'filled' ? 'selected' : ''}>Is filled or checked (Yes)</option></select></div>
        <div class="prop-group" ${filterNeedsValue ? '' : 'hidden'}><label>Value</label>${this._filterValueControlHtml({ id: 'dir-lookup-filter-value', prop: 'lookup_filter_value', value: p.lookup_filter_value || '', bool: boolFilter, op: filterOp, style: filterStyle })}</div>
        <div class="prop-group" ${filterKey ? '' : 'hidden'}><label><input type="checkbox" id="dir-lookup-filter-invert" data-prop="lookup_filter_invert" ${p.lookup_filter_invert ? 'checked' : ''}> Invert (hide matching rows instead)</label></div>`;
      }
    }
    const noun = kind === 'signins' ? 'sign-in table' : 'table';
    return `
      <div class="prop-group"><label>${kind === 'signins' ? "Today's sign-ins" : 'Table lookup'}</label><select id="dir-lookup-table" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">${options}</select><small class="tpl-field-help" style="display:block;color:#888;">${tables.length ? `Search matches the columns you tick on this ${noun}.` : `No ${noun} yet. Create one on the Data tables page.`}</small></div>
      ${columns}
    `;
  },

  _isDataTableDisplayOnly(w) {
    const p = (w && w.props) || {};
    if (p.display_only === true) return true;
    if (p.display_only === false) return false;
    return p.editable !== true;
  },

  _dataTableDisplayHtml(w) {
    const p = w.props || {};
    const displayOnly = this._isDataTableDisplayOnly(w);
    const displayOnlyHtml = `<div class="prop-group"><label style="display:flex;gap:.4rem;align-items:center;white-space:nowrap"><input type="checkbox" id="display-only" data-prop="display_only" ${displayOnly ? 'checked' : ''}> Display only</label><small class="tpl-field-help" style="display:block;color:#888;">When checked, the table only displays. Viewers cannot edit cells, select rows, or use interactive links. Styling and column options stay available.</small></div>`;
    const ctx = this._tableDisplayContext;
    if (!ctx || ctx.tables === undefined) return displayOnlyHtml + '<p>Loading data tables…</p>';
    if (!ctx.tables) return displayOnlyHtml + '<p>Data tables unavailable. Check your data-view permission.</p>';
    const opt = (value, label, selected) => `<option value="${this.esc(value)}" ${value === selected ? 'selected' : ''}>${this.esc(label)}</option>`;
    const table = displayOnlyHtml + `<div class="prop-group"><label for="display-table">Data table</label><select id="display-table" class="select" style="width:100%">${opt('', 'Choose a table', p.display_table_id)}${ctx.tables.map((t) => opt(t.id, t.name, p.display_table_id)).join('')}</select></div>`;
    if (!p.display_table_id) return table + '<p class="tpl-field-help">Choose an active table and columns to show. A row filter is optional.</p>';
    const detail = ctx.details[p.display_table_id];
    if (detail === undefined) return table + '<p>Loading columns…</p>';
    if (!detail) return table + '<p>Columns unavailable. Check that the table still exists.</p>';
    const fields = (detail.fields || []).filter((f) => f.hidden_in_version == null && !f.pii && !['email', 'phone', 'directory_person'].includes(f.type));
    const selectedKeys = Array.isArray(p.display_columns) ? p.display_columns.filter((key) => fields.some((f) => f.key === key)) : [];
    const selected = new Set(selectedKeys);
    const editableListed = Array.isArray(p.display_editable_columns) ? p.display_editable_columns : [];
    const editableAll = !editableListed.length;
    const requiredListed = Array.isArray(p.display_required_columns) ? p.display_required_columns : [];
    const fieldLabel = (key) => fields.find((f) => f.key === key)?.label || key;
    const hasFilter = !!p.display_filter_key;
    const filterField = fields.find((f) => f.key === p.display_filter_key);
    const filterBool = !!(filterField && filterField.type === 'bool');
    const filterOp = this._filterOp(p.display_filter_op, { filled: true, contains: !filterBool });
    const valueNeeded = hasFilter && this._filterOpNeedsValue(filterOp);
    const orderHtml = selectedKeys.length ? `<div class="prop-group"><label>Displayed column order</label>${selectedKeys.map((key, index) => {
      const canEdit = !!(!this._isDataTableDisplayOnly(w) && p.editable && (editableAll || editableListed.includes(key)));
      return `<div style="display:flex;gap:.35rem;align-items:center;margin:.2rem 0;flex-wrap:wrap"><span style="flex:1">${this.esc(fieldLabel(key))}</span><button type="button" class="btn btn-secondary btn-sm" data-display-column-up="${this.esc(key)}" ${index === 0 ? 'disabled' : ''} aria-label="Move ${this.esc(fieldLabel(key))} up">▲</button><button type="button" class="btn btn-secondary btn-sm" data-display-column-down="${this.esc(key)}" ${index === selectedKeys.length - 1 ? 'disabled' : ''} aria-label="Move ${this.esc(fieldLabel(key))} down">▼</button>${p.editable ? `<label style="display:flex;gap:.3rem;align-items:center;white-space:nowrap"><input type="checkbox" data-display-editable value="${this.esc(key)}" ${canEdit ? 'checked' : ''}> Editable on kiosk</label>` : ''}${canEdit ? `<label style="display:flex;gap:.3rem;align-items:center;white-space:nowrap"><input type="checkbox" data-display-required value="${this.esc(key)}" ${requiredListed.includes(key) ? 'checked' : ''}> Required</label>` : ''}</div>`;
    }).join('')}<small class="tpl-field-help" style="display:block;color:#888;">Required is off for every column until you tick it. A required column cannot be saved blank. Yes/No columns always store Yes or No once edited; Required only refuses a blank cell, and No is allowed.</small></div>` : '';
    const dateFields = selectedKeys.map((key) => fields.find((f) => f.key === key)).filter((f) => f && (f.type === 'datetime' || f.type === 'date'));
    const formats = p.display_datetime_formats && typeof p.display_datetime_formats === 'object' ? p.display_datetime_formats : {};
    const customs = p.display_datetime_custom && typeof p.display_datetime_custom === 'object' ? p.display_datetime_custom : {};
    const tz = p.display_datetime_tz || 'local';
    const dtApi = typeof DataTableDateTime !== 'undefined' ? DataTableDateTime : (typeof window !== 'undefined' ? window.DataTableDateTime : null);
    const presetOptions = (selected) => (dtApi ? dtApi.PRESETS : [['raw', 'As stored (ISO)']]).map(([value, label]) => opt(value, label, selected)).join('');
    const datetimeHtml = dateFields.length ? `<div class="prop-group" data-inspector-key="display_datetime_tz"><label>Date &amp; time format</label>
      <small class="tpl-field-help" style="display:block;color:#888;">Display only. Stored values stay ISO-8601. Default is As stored (ISO) so existing layouts keep the raw timestamp.</small>
      <label for="display-datetime-tz" style="display:block;margin-top:.45rem;">Time zone</label>
      <select id="display-datetime-tz" class="select" style="width:100%">${opt('local', 'Display local time', tz)}${opt('server', 'Server time zone', tz)}${opt('utc', 'UTC', tz)}</select>
      ${dateFields.map((field) => {
        const format = formats[field.key] || 'raw';
        const pattern = customs[field.key] || 'MM/DD/YYYY h:mm A';
        const preview = dtApi ? dtApi.previewSample(format, pattern, tz, this._serverTimeZone || '', field.type) : '';
        return `<div style="margin:.65rem 0 0;padding:.45rem 0 0;border-top:1px solid var(--border,#30363d);">
          <label for="display-datetime-format-${this.esc(field.key)}">${this.esc(field.label)}</label>
          <select id="display-datetime-format-${this.esc(field.key)}" class="select" style="width:100%" data-datetime-format="${this.esc(field.key)}">${presetOptions(format)}</select>
          <div data-datetime-custom-wrap="${this.esc(field.key)}" ${format === 'custom' ? '' : 'hidden'}>
            <label for="display-datetime-custom-${this.esc(field.key)}" style="display:block;margin-top:.35rem;">Custom pattern</label>
            <input id="display-datetime-custom-${this.esc(field.key)}" class="text-input" style="width:100%" maxlength="80" data-datetime-custom="${this.esc(field.key)}" value="${this.esc(pattern)}" placeholder="MM/DD/YYYY h:mm A">
            <small class="tpl-field-help" style="display:block;color:#888;">Tokens: YYYY YY MMM MM M DD D HH H hh h mm ss A a. Other characters stay as typed.</small>
          </div>
          <small class="tpl-field-help" data-datetime-preview="${this.esc(field.key)}" style="display:block;color:#888;margin-top:.25rem;">Example: ${this.esc(preview)}</small>
        </div>`;
      }).join('')}
    </div>` : '';
    return `${table}${!displayOnly && p.editable ? '<p class="tpl-field-help">On an interactive layout, tap a cell to edit it. Locked columns stay read-only. Leave every Editable on kiosk box ticked to keep all displayed columns editable.</p>' : '<p class="tpl-field-help">This widget is a read-only spreadsheet. Viewers cannot edit cells, select rows, or use interactive links.</p>'}
      <div class="prop-group"><label>Columns to show</label>${fields.map((f) => `<label style="display:flex;gap:.4rem;align-items:center;margin:.15rem 0"><input type="checkbox" data-display-column value="${this.esc(f.key)}" ${selected.has(f.key) ? 'checked' : (selected.size >= 12 ? 'disabled' : '')}>${this.esc(f.label)}</label>`).join('') || '<p>No eligible columns.</p>'}
      <small class="tpl-field-help">Choose 1–12 columns. Newly ticked columns are added at the end. Hidden and personal columns are not available.</small></div>
      ${orderHtml}
      ${datetimeHtml}
      <div class="prop-group"><label for="display-filter-key">Filter column (optional)</label><select id="display-filter-key" class="select" style="width:100%">${opt('', 'No filter', p.display_filter_key)}${fields.map((f) => opt(f.key, f.label, p.display_filter_key)).join('')}</select></div>
      <div class="prop-group"><label for="display-filter-op">Match</label><select id="display-filter-op" class="select" style="width:100%">${opt('none', 'No filter', hasFilter ? '' : 'none')}${opt('equals', 'Equals', hasFilter ? filterOp : '')}${filterBool ? '' : opt('contains', 'Contains', hasFilter ? filterOp : '')}${opt('empty', 'None (empty / not set)', hasFilter ? filterOp : '')}${opt('filled', 'Is filled or checked (Yes)', hasFilter ? filterOp : '')}</select></div>
      <div class="prop-group"><label for="display-filter-value">Filter value${valueNeeded ? '' : ' (optional)'}</label>${this._filterValueControlHtml({ id: 'display-filter-value', value: p.display_filter_value || '', bool: filterBool && valueNeeded, op: filterOp, disabled: !valueNeeded, style: 'width:100%' })}<small class="tpl-field-help">Choose a filter column and value to limit rows. Otherwise the latest 25 rows are shown. Matching ignores case. None matches empty / not set, including whitespace-only text. For Yes/No columns, False (No) is not the same as None. Invert keeps rows that do not match.</small></div>
      <div class="prop-group"><label><input type="checkbox" id="display-filter-invert" ${p.display_filter_invert ? 'checked' : ''} ${hasFilter ? '' : 'disabled'}> Invert (hide matching rows instead)</label></div>`;
  },

  _wireDataTableDisplay(w) {
    const root = this.el.props;
    const refresh = () => { if (this.selectedWidget?.id === w.id) { this.renderProps(); this.renderCanvas(); } };
    const getJson = (url) => fetch(url).then((r) => r.ok ? r.json() : null).catch(() => null);
    if (!this._tableDisplayContext) {
      const ctx = this._tableDisplayContext = { details: Object.create(null), pending: new Set() };
      getJson('/api/data/tables').then((data) => {
        ctx.tables = data ? (data.tables || []).filter((t) => !t.archived_at && t.pii_level !== 'sensitive') : null;
        if (this.selectedWidget?.type === 'data-table-display') { this.renderProps(); this.renderCanvas(); }
      });
      return;
    }
    const ctx = this._tableDisplayContext;
    // Autosave replaces the draft widget object on success; don't close over a stale props object.
    const live = () => (this.currentLayout?.widgets || []).find((widget) => widget.id === w.id);
    const id = live()?.props?.display_table_id;
    if (ctx.tables && id && ctx.details[id] === undefined && !ctx.pending.has(id)) {
      ctx.pending.add(id);
      getJson('/api/data/tables/' + encodeURIComponent(id)).then((data) => {
        ctx.details[id] = data;
        ctx.pending.delete(id);
        if (this.selectedWidget?.props?.display_table_id === id) { this.renderProps(); this.renderCanvas(); }
      });
    }
    const bind = (selector, fn, rerender = false) => {
      root.querySelectorAll(selector).forEach((el) => {
        el.onchange = () => {
          const widget = live();
          if (!widget) return;
          fn(widget.props || (widget.props = {}), el.value);
          this.selectedWidget = widget;
          this.saveCurrent();
          if (rerender) refresh(); else this.renderCanvas();
        };
      });
    };
    const displayOnlyBox = root.querySelector('#display-only');
    if (displayOnlyBox) {
      displayOnlyBox.onchange = () => {
        const widget = live();
        if (!widget) return;
        const p = widget.props || (widget.props = {});
        p.display_only = !!displayOnlyBox.checked;
        p.editable = !p.display_only;
        this.selectedWidget = widget;
        this.saveCurrent();
        refresh();
      };
    }
    bind('#display-table', (p, value) => Object.assign(p, { display_table_id: value, display_columns: [], display_editable_columns: [], display_required_columns: [], display_filter_key: '', display_filter_op: 'equals', display_filter_value: '', display_filter_invert: false, display_datetime_formats: {}, display_datetime_custom: {}, display_datetime_tz: 'local' }), true);
    if (!this._serverTimeZone && !this._serverTimeZonePending) {
      this._serverTimeZonePending = fetch('/api/system/time').then((r) => r.ok ? r.json() : null).then((info) => {
        this._serverTimeZone = info && info.timezone ? String(info.timezone) : '';
        this._serverTimeZonePending = null;
        if (this.selectedWidget?.type === 'data-table-display' && (this.selectedWidget.props?.display_datetime_tz === 'server')) refresh();
      }).catch(() => { this._serverTimeZonePending = null; });
    }
    const pruneDatetime = (p) => {
      const shown = new Set(Array.isArray(p.display_columns) ? p.display_columns : []);
      ['display_datetime_formats', 'display_datetime_custom'].forEach((key) => {
        if (!p[key] || typeof p[key] !== 'object') return;
        Object.keys(p[key]).forEach((col) => { if (!shown.has(col)) delete p[key][col]; });
        if (!Object.keys(p[key]).length) delete p[key];
      });
    };
    const paintDatetimePreview = (key) => {
      const widget = live();
      const api = typeof DataTableDateTime !== 'undefined' ? DataTableDateTime : window.DataTableDateTime;
      if (!widget || !api) return;
      const field = ((this._tableDisplayContext?.details[widget.props?.display_table_id] || {}).fields || []).find((f) => f.key === key);
      const formatEl = root.querySelector('[data-datetime-format="' + key + '"]');
      const customEl = root.querySelector('[data-datetime-custom="' + key + '"]');
      const previewEl = root.querySelector('[data-datetime-preview="' + key + '"]');
      const wrap = root.querySelector('[data-datetime-custom-wrap="' + key + '"]');
      const format = formatEl ? formatEl.value : 'raw';
      if (wrap) wrap.hidden = format !== 'custom';
      if (previewEl) previewEl.textContent = 'Example: ' + api.previewSample(format, customEl ? customEl.value : '', widget.props?.display_datetime_tz || 'local', this._serverTimeZone || '', field && field.type);
    };
    bind('#display-filter-key', (p, value) => {
      p.display_filter_key = value;
      if (!value) {
        p.display_filter_value = '';
        p.display_filter_invert = false;
        p.display_filter_op = 'equals';
      } else {
        const field = (((this._tableDisplayContext || {}).details[p.display_table_id] || {}).fields || []).find((f) => f.key === value);
        if (field && field.type === 'bool') {
          p.display_filter_op = this._filterOp(p.display_filter_op, { filled: true, contains: false });
          if (p.display_filter_op === 'equals') p.display_filter_value = this._boolFilterChoice(p.display_filter_value);
          else p.display_filter_value = '';
        }
      }
    }, true);
    bind('#display-filter-op', (p, value) => {
      if (value === 'none') {
        p.display_filter_key = '';
        p.display_filter_value = '';
        p.display_filter_op = 'equals';
        p.display_filter_invert = false;
      } else {
        p.display_filter_op = this._filterOp(value, { filled: true, contains: true });
        if (!this._filterOpNeedsValue(p.display_filter_op)) p.display_filter_value = '';
      }
    }, true);
    bind('#display-filter-value', (p, value) => {
      if (String(value || '') === '__none__') {
        p.display_filter_op = 'empty';
        p.display_filter_value = '';
      } else {
        if (p.display_filter_op === 'empty') p.display_filter_op = 'equals';
        p.display_filter_value = String(value || '').trim();
      }
    }, true);
    const invertBox = root.querySelector('#display-filter-invert');
    if (invertBox) invertBox.onchange = () => {
      const widget = live();
      if (!widget) return;
      widget.props = widget.props || {};
      widget.props.display_filter_invert = !!invertBox.checked;
      this.selectedWidget = widget;
      this.saveCurrent();
      this.renderCanvas();
    };
    const syncEditable = (p, scope) => {
      const shown = Array.isArray(p.display_columns) ? p.display_columns : [];
      const boxes = Array.from((scope || root).querySelectorAll('[data-display-editable]'));
      if (!boxes.length) return;
      const checked = boxes.filter((el) => el.checked).map((el) => el.value).filter((key) => shown.includes(key));
      if (!checked.length || checked.length === shown.length) delete p.display_editable_columns;
      else p.display_editable_columns = checked;
    };
    root.querySelectorAll('[data-display-column]').forEach((input) => {
      input.onchange = () => {
        const widget = live();
        if (!widget) return;
        const p = widget.props || (widget.props = {});
        const current = Array.isArray(p.display_columns) ? p.display_columns.slice() : [];
        if (input.checked) {
          if (!current.includes(input.value) && current.length < 12) current.push(input.value);
        } else {
          p.display_columns = current.filter((key) => key !== input.value);
          if (Array.isArray(p.display_editable_columns)) p.display_editable_columns = p.display_editable_columns.filter((key) => key !== input.value);
          if (Array.isArray(p.display_required_columns)) p.display_required_columns = p.display_required_columns.filter((key) => key !== input.value);
          pruneDatetime(p);
          this.selectedWidget = widget;
          this.saveCurrent(); refresh();
          return;
        }
        p.display_columns = current;
        if (Array.isArray(p.display_editable_columns) && p.display_editable_columns.length && !p.display_editable_columns.includes(input.value)) {
          p.display_editable_columns = p.display_editable_columns.concat([input.value]);
        }
        this.selectedWidget = widget;
        this.saveCurrent(); refresh();
      };
    });
    const moveColumn = (key, delta) => {
      const widget = live();
      if (!widget) return;
      const p = widget.props || (widget.props = {});
      const cols = Array.isArray(p.display_columns) ? p.display_columns.slice() : [];
      const index = cols.indexOf(key);
      const next = index + delta;
      if (index < 0 || next < 0 || next >= cols.length) return;
      [cols[index], cols[next]] = [cols[next], cols[index]];
      p.display_columns = cols;
      this.selectedWidget = widget;
      this.saveCurrent(); refresh();
    };
    root.querySelectorAll('[data-display-column-up]').forEach((btn) => { btn.onclick = () => moveColumn(btn.getAttribute('data-display-column-up'), -1); });
    root.querySelectorAll('[data-display-column-down]').forEach((btn) => { btn.onclick = () => moveColumn(btn.getAttribute('data-display-column-down'), 1); });
    root.querySelectorAll('[data-display-editable]').forEach((input) => {
      input.onchange = () => {
        const widget = live();
        if (!widget) return;
        const p = widget.props || (widget.props = {});
        syncEditable(p, input.closest('#ix-dest-body') || input.closest('#interactive-props-content') || root);
        if (!input.checked && Array.isArray(p.display_required_columns)) {
          p.display_required_columns = p.display_required_columns.filter((key) => key !== input.value);
          if (!p.display_required_columns.length) delete p.display_required_columns;
        }
        this.selectedWidget = widget;
        this.saveCurrent(); this.renderCanvas();
      };
    });
    root.querySelectorAll('[data-display-required]').forEach((input) => {
      input.onchange = () => {
        const widget = live();
        if (!widget) return;
        const p = widget.props || (widget.props = {});
        const current = Array.isArray(p.display_required_columns) ? p.display_required_columns.filter((key) => key !== input.value) : [];
        if (input.checked) current.push(input.value);
        if (current.length) p.display_required_columns = current; else delete p.display_required_columns;
        this.selectedWidget = widget;
        this.saveCurrent(); this.renderCanvas();
      };
    });
    bind('#display-datetime-tz', (p, value) => {
      if (value === 'utc' || value === 'server') p.display_datetime_tz = value;
      else delete p.display_datetime_tz;
    }, true);
    root.querySelectorAll('[data-datetime-format]').forEach((select) => {
      select.onchange = () => {
        const widget = live();
        if (!widget) return;
        const p = widget.props || (widget.props = {});
        const key = select.getAttribute('data-datetime-format');
        const formats = Object.assign({}, p.display_datetime_formats || {});
        if (!select.value || select.value === 'raw') delete formats[key];
        else formats[key] = select.value;
        if (Object.keys(formats).length) p.display_datetime_formats = formats; else delete p.display_datetime_formats;
        if (select.value === 'custom') {
          const custom = Object.assign({}, p.display_datetime_custom || {});
          if (!custom[key]) custom[key] = 'MM/DD/YYYY h:mm A';
          p.display_datetime_custom = custom;
        }
        this.selectedWidget = widget;
        this.saveCurrent(); refresh();
      };
    });
    root.querySelectorAll('[data-datetime-custom]').forEach((input) => {
      const key = input.getAttribute('data-datetime-custom');
      input.oninput = () => paintDatetimePreview(key);
      input.onchange = () => {
        const widget = live();
        if (!widget) return;
        const p = widget.props || (widget.props = {});
        const custom = Object.assign({}, p.display_datetime_custom || {});
        const pattern = String(input.value || '').trim().slice(0, 80);
        if (pattern) custom[key] = pattern; else delete custom[key];
        if (Object.keys(custom).length) p.display_datetime_custom = custom; else delete p.display_datetime_custom;
        this.selectedWidget = widget;
        this.saveCurrent(); this.renderCanvas();
        paintDatetimePreview(key);
      };
    });
  },

  _widgetTypeOf(w) {
    return (w && (w.type || w.widget_type)) || '';
  },

  _usesFieldLookupConfig(w) {
    const p = (w && w.props) || {};
    return !!(p.lookup_table_id || p.match_key || p.display_key || p.source_widget_id);
  },

  _isFieldLookup(w) {
    const type = this._widgetTypeOf(w);
    return type === 'field-lookup' || (type === 'checkin-lookup' && this._usesFieldLookupConfig(w));
  },

  _isLegacyCheckin(w) {
    return this._widgetTypeOf(w) === 'checkin-lookup' && !this._isFieldLookup(w);
  },

  _fieldLookupHtml(w) {
    this._ensureDirectoryContext();
    const p = w.props || {};
    const ctx = this._dirCtx || { loading: true, tables: [], fields: {} };
    const sources = ((this.currentLayout && this.currentLayout.widgets) || []).filter((x) => x.id !== w.id && ['textbox', 'directory-person', 'dropdown', 'scanner-input', 'radio'].includes(x.type || x.widget_type));
    const sourceId = p.source_widget_id || p.scan_widget_id || '';
    const sourceOpts = ['<option value="">Choose the source widget</option>'].concat(sources.map((s) => `<option value="${this.esc(s.id)}" ${sourceId === s.id ? 'selected' : ''}>${this.esc((s.props && s.props.label) || s.type || 'Field')}</option>`)).join('');
    const field = 'width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);';
    if (ctx.loading) {
      return `<div class="prop-group"><label>Source widget</label><select id="field-lookup-source" class="select" style="${field}">${sourceOpts}</select></div><p class="tpl-field-help" style="color:#888;">Loading tables…</p>`;
    }
    const tables = (ctx.tables || []).filter((t) => !t.archived_at);
    const tableOpts = ['<option value="">Choose a data table</option>'].concat(tables.map((t) => `<option value="${this.esc(t.id)}" ${p.lookup_table_id === t.id ? 'selected' : ''}>${this.esc(t.name)}</option>`)).join('');
    const detail = p.lookup_table_id && ctx.fields ? ctx.fields[p.lookup_table_id] : null;
    const cols = ((detail && detail.fields) || []).filter((f) => f.hidden_in_version == null);
    const keyOpts = (selected, blank) => [blank].concat(cols.map((f) => `<option value="${this.esc(f.key)}" ${selected === f.key ? 'selected' : ''}>${this.esc(f.label)}</option>`)).join('');
    return `
      <p class="tpl-field-help" style="color:#888;margin:0 0 .5rem;">Shows a column from the row whose match column equals the source widget. The canvas preview uses sample text.</p>
      <div class="prop-group"><label>Label</label><input id="field-lookup-label" value="${this.esc(p.label || '')}" class="text-input" style="${field}"></div>
      <div class="prop-group"><label>Source widget</label><select id="field-lookup-source" class="select" style="${field}">${sourceOpts}</select><small class="tpl-field-help" style="display:block;color:#888;">Any input the user fills: text box, drop-down, or scanner input.</small></div>
      <div class="prop-group"><label>Data table</label><select id="field-lookup-table" class="select" style="${field}">${tableOpts}</select></div>
      <div class="prop-group"><label>Match column</label><select id="field-lookup-match" class="select" style="${field}">${keyOpts(p.match_key, '<option value="">Choose a column</option>')}</select></div>
      <div class="prop-group"><label>Display column</label><select id="field-lookup-display" class="select" style="${field}">${keyOpts(p.display_key, '<option value="">Choose a column</option>')}</select></div>
      <div class="prop-group"><label>Empty state</label><input id="field-lookup-empty" value="${this.esc(p.empty_text || '')}" placeholder="Enter a value to look up" class="text-input" style="${field}"></div>
      <div class="prop-group"><label>Not found</label><input id="field-lookup-missing" value="${this.esc(p.not_found_text || '')}" placeholder="No match" class="text-input" style="${field}"></div>
    `;
  },

  _wireFieldLookup(w, rootOverride) {
    const root = rootOverride || (this.el && this.el.props);
    if (!root) return;
    const live = () => (this.currentLayout?.widgets || []).find((x) => x.id === w.id) || w;
    const save = (render) => { this.selectedWidget = live(); this.saveCurrent(); if (render) this.renderProps(); this.renderCanvas(); };
    const bind = (id, key, render) => {
      const el = root.querySelector(id);
      if (!el) return;
      el.onchange = () => { const widget = live(); widget.props = widget.props || {}; widget.props[key] = el.value; save(render); };
      if (el.tagName === 'INPUT') el.oninput = () => { const widget = live(); widget.props = widget.props || {}; widget.props[key] = el.value; this.selectedWidget = widget; this.saveCurrent(); this.renderCanvas(); };
    };
    bind('#field-lookup-source', 'source_widget_id', false);
    bind('#field-lookup-table', 'lookup_table_id', true);
    bind('#field-lookup-match', 'match_key', false);
    bind('#field-lookup-display', 'display_key', false);
    bind('#field-lookup-label', 'label', false);
    bind('#field-lookup-empty', 'empty_text', false);
    bind('#field-lookup-missing', 'not_found_text', false);
    const tableId = live().props && live().props.lookup_table_id;
    if (tableId && this._dirCtx && !this._dirCtx.loading && !this._dirCtx.fields[tableId] && this._dirCtx.loadingField !== tableId) {
      this._dirCtx.loadingField = tableId;
      fetch('/api/data/tables/' + encodeURIComponent(tableId)).then((r) => r.ok ? r.json() : null).then((detail) => {
        if (!this._dirCtx) return;
        this._dirCtx.loadingField = null;
        this._dirCtx.fields[tableId] = detail || { fields: [] };
        if (this._ixDataPaneOpen() || (this.selectedWidget && this.selectedWidget.id === w.id)) this.renderProps();
        if (this._ixDataPopover && this._ixDataPopover.widgetId === w.id && this.ixPaintDataLinkPopover) this.ixPaintDataLinkPopover();
      }).catch(() => { if (this._dirCtx) this._dirCtx.loadingField = null; });
    }
  },

  _checkinLookupHtml(w) {
    this._ensureDirectoryContext();
    const p = w.props || {};
    const ctx = this._dirCtx || { loading: true, tables: [], fields: {} };
    const scans = ((this.currentLayout && this.currentLayout.widgets) || []).filter((x) => x.id !== w.id && (x.type === 'textbox' || x.type === 'directory-person' || x.widget_type === 'textbox' || x.widget_type === 'directory-person'));
    const scanOpts = ['<option value="">Choose the scan box</option>'].concat(scans.map((s) => `<option value="${this.esc(s.id)}" ${p.scan_widget_id === s.id ? 'selected' : ''}>${this.esc((s.props && s.props.label) || s.type || 'Field')}</option>`)).join('');
    const field = 'width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);';
    if (ctx.loading) {
      return `<div class="prop-group"><label>Scan field</label><select id="checkin-scan" class="select" style="${field}">${scanOpts}</select></div><p class="tpl-field-help" style="color:#888;">Loading tables…</p>`;
    }
    const tables = (ctx.tables || []).filter((t) => !t.archived_at);
    const subOpts = ['<option value="">Choose the check-out table</option>'].concat(tables.map((t) => `<option value="${this.esc(t.id)}" ${p.open_table_id === t.id ? 'selected' : ''}>${this.esc(t.name)}</option>`)).join('');
    const dirOpts = ['<option value="">None</option>'].concat(tables.map((t) => `<option value="${this.esc(t.id)}" ${p.directory_table_id === t.id ? 'selected' : ''}>${this.esc(t.name)}</option>`)).join('');
    const checkout = p.open_table_id && ctx.fields ? ctx.fields[p.open_table_id] : null;
    const deviceTable = p.directory_table_id && ctx.fields ? ctx.fields[p.directory_table_id] : null;
    const cols = (detail) => ((detail && detail.fields) || []).filter((f) => f.hidden_in_version == null);
    const keyOpts = (list, selected, blank) => [blank].concat(list.map((f) => `<option value="${this.esc(f.key)}" ${selected === f.key ? 'selected' : ''}>${this.esc(f.label)}</option>`)).join('');
    const show = new Set(p.show_keys || []);
    const showFields = cols(deviceTable).length ? cols(deviceTable) : cols(checkout);
    const checks = showFields.map((f) => `<label style="display:flex;gap:.4rem;align-items:center;margin:.15rem 0;"><input type="checkbox" data-checkin-show value="${this.esc(f.key)}" ${show.has(f.key) ? 'checked' : ''}> ${this.esc(f.label)}</label>`).join('');
    return `
      <p class="tpl-field-help" style="color:#888;margin:0 0 .5rem;">After a scan, the kiosk shows who has that device. The canvas preview uses sample text.</p>
      <div class="prop-group"><label>Scan field</label><select id="checkin-scan" class="select" style="${field}">${scanOpts}</select><small class="tpl-field-help" style="display:block;color:#888;">Turn on Scan mode on that text box or directory search box.</small></div>
      <div class="prop-group"><label>Check-out table</label><select id="checkin-open" class="select" style="${field}">${subOpts}</select><small class="tpl-field-help" style="display:block;color:#888;">The table the check-out form writes. The latest open row whose device column matches the scan is shown.</small></div>
      <div class="prop-group"><label>Device column on that form</label><select id="checkin-device" class="select" style="${field}">${keyOpts(cols(checkout), p.device_key, '<option value="">Choose a column</option>')}</select></div>
      <div class="prop-group"><label>Person column</label><select id="checkin-name" class="select" style="${field}">${keyOpts(cols(checkout), p.name_key, '<option value="">Choose a column</option>')}</select></div>
      <div class="prop-group"><label>Device lookup table</label><select id="checkin-directory" class="select" style="${field}">${dirOpts}</select><small class="tpl-field-help" style="display:block;color:#888;">Optional. Matches the scan to a key column and can supply the device name and model.</small></div>
      <div class="prop-group"><label>Device name column</label><select id="checkin-device-name" class="select" style="${field}">${keyOpts(showFields, p.device_name_key, '<option value="">Choose a column</option>')}</select></div>
      <div class="prop-group"><label>Also show</label>${checks || '<p class="tpl-field-help">Pick a table to choose columns.</p>'}</div>
    `;
  },

  // Data-source controls are rendered in the Data tab's per-widget rows.
  // Keep their markup beside the table/directory helpers so the Widget tab
  // can remain read-only without changing the persisted property names.
  _widgetDataSettingsHtml(w) {
    const p = w.props || {};
    const style = 'width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);';
    const type = w.type || w.widget_type;
    if (type === 'dropdown') {
      const fromTable = p.options_from === 'table';
      const optionsVal = Array.isArray(p.options) ? p.options.join('\n') : (p.options || '');
      return `
        <div class="prop-group"><label>Options from</label><select data-prop="options_from" class="select" style="${style}"><option value="typed" ${fromTable ? '' : 'selected'}>Typed list</option><option value="table" ${fromTable ? 'selected' : ''}>Data table column</option></select></div>
        <div id="dd-typed-only" ${fromTable ? 'hidden' : ''}><div class="prop-group"><label>Options (one per line)</label><textarea data-prop-options rows="4" class="text-input" style="${style}">${this.esc(optionsVal)}</textarea><small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">One option per line. The first option is blank so the user always picks intentionally.</small></div></div>
        <div id="dd-table-only" ${fromTable ? '' : 'hidden'}>${this._dropdownTableOptionsHtml(p, w)}</div>`;
    }
    if (type === 'radio' || type === 'checkbox-list') {
      const optionsVal = Array.isArray(p.options) ? p.options.join('\n') : (p.options || '');
      return `<div class="prop-group"><label>Choices (one per line)</label><textarea data-prop-options rows="4" class="text-input" style="${style}">${this.esc(optionsVal)}</textarea></div>`;
    }
    if (type === 'textbox') {
      return `<div class="prop-group"><label>Fill from directory</label><select data-prop="fill_from" class="select" style="${style}"><option value="none" ${(p.fill_from || 'none') === 'none' ? 'selected' : ''}>None</option><option value="email" ${p.fill_from === 'email' ? 'selected' : ''}>Email</option><option value="department" ${p.fill_from === 'department' ? 'selected' : ''}>Department</option></select><small class="tpl-field-help" style="display:block;color:#888;">When someone picks a directory name, this box is filled only if you choose an attribute here.</small></div>`;
    }
    if (type === 'directory-person') {
      const sourceKind = this._directoryKind(p);
      return `
        <div class="prop-group"><label>Source</label><select id="dir-source-kind" data-prop="source_kind" class="select" style="${style}">${this._directorySourceOptions(p)}</select><small class="tpl-field-help" style="display:block;color:#888;">Google directory is offered when that add-on is set up. Table lookup and today's sign-ins search data you keep on this server.</small></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="include_email" ${p.include_email ? 'checked' : ''}> Store email on this name</label><small class="tpl-field-help" style="display:block;color:#888;">Suggestions appear after 2–3 characters. Email and department are sent to the screen only when this box, or another field, asks for them.</small></div>
        <div id="dir-google-only" style="${sourceKind === 'google' ? '' : 'display:none'}">
          <div class="prop-group"><label>Suggestions from</label><select data-prop="sources" class="select" style="${style}"><option value="directory" ${(p.sources || 'directory') === 'directory' ? 'selected' : ''}>Google directory</option><option value="open" ${p.sources === 'open' ? 'selected' : ''}>Today's open entries</option><option value="both" ${p.sources === 'both' ? 'selected' : ''}>Directory and open entries</option></select></div>
          ${this._directoryOpenEntryHtml(p)}
          <div class="prop-group"><label><input type="checkbox" data-prop="close_open" ${p.close_open !== false ? 'checked' : ''}> Close the open entry when this form is submitted</label></div>
          <div class="prop-group"><label>Department filter</label><input data-prop="department" value="${this.esc(p.department || '')}" placeholder="Optional" class="text-input" style="${style}"></div>
          <div class="prop-group"><label>Org unit filter</label><input data-prop="org_unit" value="${this.esc(p.org_unit || '')}" placeholder="/Engineering" class="text-input" style="${style}"></div>
        </div>
        <div class="prop-group"><label>Characters before suggestions</label><select data-prop="min_chars" class="select" style="${style}"><option value="2" ${String(p.min_chars || 2) === '2' ? 'selected' : ''}>2</option><option value="3" ${String(p.min_chars) === '3' ? 'selected' : ''}>3</option></select></div>
        <div id="dir-table-only" style="${sourceKind === 'google' ? 'display:none' : ''}">${this._directoryTableSourceHtml(w)}</div>`;
    }
    return '';
  },

  _wireWidgetDataSettings(w, root) {
    if (!root) return;
    const live = () => (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
    const rerenderKeys = { options_from: 1, options_table_id: 1, options_filter_mode: 1, options_filled_key: 1, options_hide_filled: 1, options_filter_op: 1, options_filter_value: 1, options_filter_invert: 1, include_email: 1, source_kind: 1, lookup_table_id: 1, lookup_filter_key: 1, lookup_filter_op: 1, lookup_filter_value: 1, lookup_filter_invert: 1, open_table_id: 1 };
    root.querySelectorAll('[data-prop]').forEach(input => {
      const handler = () => {
        const widget = live();
        widget.props = widget.props || {};
        widget.props[input.dataset.prop] = input.type === 'checkbox' ? !!input.checked : input.value;
        if (input.dataset.prop === 'options_from' && input.value === 'table') this._ensureDropdownMatchMode(widget.props);
        if (input.dataset.prop === 'options_filter_mode') {
          widget.props.options_hide_filled = input.value === 'hide_filled';
          if (input.value === 'match_value' && !widget.props.options_filter_op) widget.props.options_filter_op = 'equals';
        }
        if (input.dataset.prop === 'options_filled_key' || input.dataset.prop === 'options_filter_op' || input.dataset.prop === 'options_filter_value' || input.dataset.prop === 'options_filter_invert') {
          this._ensureDropdownMatchMode(widget.props);
        }
        if (input.dataset.prop === 'options_filter_op') {
          widget.props.options_filter_op = this._filterOp(input.value, { filled: false, contains: true });
          if (!this._filterOpNeedsValue(widget.props.options_filter_op)) widget.props.options_filter_value = '';
        }
        if (input.dataset.prop === 'options_filled_key' && this._dropdownFilterMode(widget.props) === 'match_value') {
          const tableId = widget.props.options_table_id;
          const cols = ((((this._dirCtx || {}).fields || {})[tableId] || {}).fields) || [];
          if (this._filterFieldType(cols, input.value) === 'bool') {
            widget.props.options_filter_op = this._filterOp(widget.props.options_filter_op, { filled: false, contains: false });
            if (widget.props.options_filter_op === 'equals') widget.props.options_filter_value = this._boolFilterChoice(widget.props.options_filter_value);
            else widget.props.options_filter_value = '';
          }
        }
        if (input.dataset.prop === 'options_filter_value' || input.dataset.prop === 'lookup_filter_value') {
          const raw = String(input.value || '').trim();
          if (raw === '__none__') {
            if (input.dataset.prop === 'options_filter_value') {
              widget.props.options_filter_op = 'empty';
              widget.props.options_filter_value = '';
            } else {
              widget.props.lookup_filter_op = 'empty';
              widget.props.lookup_filter_value = '';
            }
          } else {
            if (input.dataset.prop === 'options_filter_value' && widget.props.options_filter_op === 'empty') widget.props.options_filter_op = 'equals';
            if (input.dataset.prop === 'lookup_filter_value' && widget.props.lookup_filter_op === 'empty') widget.props.lookup_filter_op = 'equals';
            widget.props[input.dataset.prop] = raw;
          }
        }
        if (input.dataset.prop === 'lookup_filter_op') {
          widget.props.lookup_filter_op = this._filterOp(input.value, { filled: true, contains: true });
          if (!this._filterOpNeedsValue(widget.props.lookup_filter_op)) widget.props.lookup_filter_value = '';
        }
        if (input.dataset.prop === 'lookup_filter_key' && !input.value) {
          widget.props.lookup_filter_value = '';
          widget.props.lookup_filter_invert = false;
          widget.props.lookup_filter_op = 'equals';
        }
        if (input.dataset.prop === 'lookup_filter_key' && input.value) {
          const tableId = widget.props.lookup_table_id;
          const cols = ((((this._dirCtx || {}).fields || {})[tableId] || {}).fields) || [];
          if (this._filterFieldType(cols, input.value) === 'bool') {
            widget.props.lookup_filter_op = this._filterOp(widget.props.lookup_filter_op, { filled: true, contains: false });
            if (widget.props.lookup_filter_op === 'equals') widget.props.lookup_filter_value = this._boolFilterChoice(widget.props.lookup_filter_value);
            else widget.props.lookup_filter_value = '';
          }
        }
        this.selectedWidget = widget;
        const autoFill = input.dataset.prop === 'options_from' && input.value === 'table' && window.EditorData && EditorData.autoFillDropdown;
        if (autoFill) {
          const finish = () => {
            EditorData.autoFillDropdown(widget, this._ixDraft);
            this.renderCanvas();
            if (this._ixDataPaneOpen() && this.ixRenderDestMenu) this.ixRenderDestMenu();
            else this.renderProps();
          };
          if (EditorData.ensureLayoutDraft) EditorData.ensureLayoutDraft(this).then(finish).catch(finish);
          else finish();
          return;
        }
        this.saveCurrent();
        this.renderCanvas();
        if (rerenderKeys[input.dataset.prop]) {
          if (this._ixDataPaneOpen() && this.ixRenderDestMenu) this.ixRenderDestMenu();
          else this.renderProps();
        }
      };
      if (input.tagName === 'SELECT' || input.type === 'checkbox' || input.type === 'radio') input.onchange = handler;
      else input.oninput = handler;
    });
    root.querySelectorAll('[data-dd-reveal]').forEach((btn) => {
      btn.onclick = (e) => {
        e.preventDefault();
        this._ixDropdownReveal = this._ixDropdownReveal || {};
        this._ixDropdownReveal[btn.dataset.ddReveal] = true;
        if (this._ixDataPaneOpen() && this.ixRenderDestMenu) this.ixRenderDestMenu();
        else this.renderProps();
      };
    });
    root.querySelectorAll('[data-dd-fix]').forEach((btn) => {
      btn.onclick = () => {
        if (!window.EditorData || !EditorData.applyDropdownFix) return;
        EditorData.applyDropdownFix(this.currentLayout, { widgetId: btn.dataset.ddFix, tableId: btn.dataset.ddTable, valueKey: btn.dataset.ddValue });
        if (this._ixDataPaneOpen() && this.ixRenderDestMenu) this.ixRenderDestMenu();
        else this.renderProps();
      };
    });
    root.querySelectorAll('[data-list-more]').forEach((details) => {
      details.addEventListener('toggle', () => {
        this._ixListMoreOpen = this._ixListMoreOpen || {};
        this._ixListMoreOpen[details.dataset.listMore] = details.open;
      });
    });
    root.querySelectorAll('[data-prop-options]').forEach(input => {
      input.oninput = () => {
        const widget = live();
        widget.props = widget.props || {};
        widget.props.options = String(input.value || '').split('\n').map(value => value.trim()).filter(Boolean);
        this.selectedWidget = widget;
        this.saveCurrent();
        this.renderCanvas();
      };
    });
    if ((w.type || w.widget_type) === 'directory-person') this._wireDirectorySource(w, root);
    if ((w.type || w.widget_type) === 'dropdown' && w.props?.options_from === 'table' && w.props.options_table_id) {
      const id = w.props.options_table_id;
      this._ensureDirectoryContext();
      if (this._dirCtx && !this._dirCtx.loading && !this._dirCtx.fields[id] && this._dirCtx.loadingField !== id) {
        this._dirCtx.loadingField = id;
        fetch('/api/data/tables/' + encodeURIComponent(id)).then(response => response.ok ? response.json() : null).then(detail => {
          if (!this._dirCtx) return;
          this._dirCtx.loadingField = null;
          this._dirCtx.fields[id] = detail || { fields: [] };
          if (this._ixDataPaneOpen() || (this.selectedWidget && this.selectedWidget.id === w.id)) this.renderProps();
        }).catch(() => { if (this._dirCtx) this._dirCtx.loadingField = null; });
      }
    }
  },

  _wireCheckinLookup(w, rootOverride) {
    const root = rootOverride || (this.el && this.el.props);
    if (!root) return;
    const live = () => (this.currentLayout?.widgets || []).find((x) => x.id === w.id) || w;
    const save = (render) => { this.selectedWidget = live(); this.saveCurrent(); if (render) this.renderProps(); this.renderCanvas(); };
    const bind = (id, key, render) => {
      const el = root.querySelector(id);
      if (!el) return;
      el.onchange = () => { const widget = live(); widget.props = widget.props || {}; widget.props[key] = el.value; save(render); };
    };
    bind('#checkin-scan', 'scan_widget_id', false);
    bind('#checkin-open', 'open_table_id', true);
    bind('#checkin-device', 'device_key', false);
    bind('#checkin-name', 'name_key', false);
    bind('#checkin-directory', 'directory_table_id', true);
    bind('#checkin-device-name', 'device_name_key', false);
    root.querySelectorAll('[data-checkin-show]').forEach((input) => {
      input.onchange = () => {
        const widget = live();
        widget.props = widget.props || {};
        widget.props.show_keys = Array.from(root.querySelectorAll('[data-checkin-show]:checked')).map((el) => el.value);
        save(false);
      };
    });
    const need = [live().props && live().props.open_table_id, live().props && live().props.directory_table_id].filter(Boolean);
    need.forEach((id) => {
      if (!this._dirCtx || this._dirCtx.loading || this._dirCtx.fields[id] || this._dirCtx.loadingField === id) return;
      this._dirCtx.loadingField = id;
      fetch('/api/data/tables/' + encodeURIComponent(id)).then((r) => r.ok ? r.json() : null).then((detail) => {
        if (!this._dirCtx) return;
        this._dirCtx.loadingField = null;
        this._dirCtx.fields[id] = detail || { fields: [] };
        if (this._ixDataPaneOpen() || (this.selectedWidget && this.selectedWidget.id === w.id)) this.renderProps();
        if (this._ixDataPopover && this._ixDataPopover.widgetId === w.id && this.ixPaintDataLinkPopover) this.ixPaintDataLinkPopover();
      }).catch(() => { if (this._dirCtx) this._dirCtx.loadingField = null; });
    });
  },

  _wireDirectorySource(w, rootOverride) {
    const root = rootOverride || (this.el && this.el.props);
    if (!root) return;
    const live = () => (this.currentLayout?.widgets || []).find((x) => x.id === w.id) || w;
    const save = (render) => {
      this.selectedWidget = live();
      this.saveCurrent();
      if (render) this.renderProps();
      this.renderCanvas();
    };
    const source = root.querySelector('#dir-source-kind');
    if (source) source.onchange = () => {
      const widget = live();
      widget.props = widget.props || {};
      widget.props.source_kind = source.value;
      save(true);
    };
    const table = root.querySelector('#dir-lookup-table');
    if (table) table.onchange = () => {
      const widget = live();
      widget.props = widget.props || {};
      widget.props.lookup_table_id = table.value;
      widget.props.search_keys = [];
      widget.props.display_keys = [];
      widget.props.label_key = '';
      widget.props.fill_map = {};
      widget.props.lookup_filter_key = '';
      widget.props.lookup_filter_op = 'equals';
      widget.props.lookup_filter_value = '';
      widget.props.lookup_filter_invert = false;
      save(true);
    };
    const read = (name) => Array.from(root.querySelectorAll('[data-dir-' + name + ']:checked')).map((input) => input.value);
    root.querySelectorAll('[data-dir-search], [data-dir-display]').forEach((input) => {
      input.onchange = () => {
        const widget = live();
        widget.props = widget.props || {};
        widget.props.search_keys = read('search');
        widget.props.display_keys = read('display');
        save(false);
      };
    });
    const label = root.querySelector('#dir-label-key');
    if (label) label.onchange = () => {
      const widget = live();
      widget.props = widget.props || {};
      widget.props.label_key = label.value;
      const keys = widget.props.search_keys || [];
      if (label.value && keys.indexOf(label.value) < 0) widget.props.search_keys = keys.concat([label.value]);
      save(true);
    };
    root.querySelectorAll('[data-dir-fill]').forEach((sel) => {
      sel.onchange = () => {
        const widget = live();
        widget.props = widget.props || {};
        const map = Object.assign({}, widget.props.fill_map || {});
        if (sel.value) map[sel.dataset.dirFill] = sel.value;
        else delete map[sel.dataset.dirFill];
        widget.props.fill_map = map;
        save(false);
      };
    });
    const needed = [(live().props || {}).lookup_table_id, (live().props || {}).open_table_id, (live().props || {}).options_table_id].filter(Boolean);
    needed.forEach((id) => {
      if (!this._dirCtx || this._dirCtx.loading || this._dirCtx.fields[id] || this._dirCtx.loadingField === id) return;
      this._dirCtx.loadingField = id;
      fetch('/api/data/tables/' + encodeURIComponent(id)).then((r) => r.ok ? r.json() : null).then((detail) => {
        if (!this._dirCtx) return;
        this._dirCtx.loadingField = null;
        this._dirCtx.fields[id] = detail || { fields: [] };
        if (this._ixDataPaneOpen() || (this.selectedWidget && this.selectedWidget.id === w.id)) this.renderProps();
      }).catch(() => { if (this._dirCtx) this._dirCtx.loadingField = null; });
    });
  },

  renderProps() {
    const E = this.el;
    if (!E.props) return;
    const widgetId = this.selectedWidget && this.selectedWidget.id;
    const pane = this.paneMode || 'widget';
    const sameView = this._inspectorUiWidgetId === widgetId && this._inspectorUiPane === pane;
    this._inspectorUiSnap = sameView && window.InspectorSchema && InspectorSchema.captureUi
      ? InspectorSchema.captureUi(E.props)
      : null;
    this._inspectorUiWidgetId = widgetId || null;
    this._inspectorUiPane = pane;
    // Clear the panel and write the mode selector as the first child.
    E.props.innerHTML = this._buildPaneSelectorHtml();
    this._wirePaneSelector();
    const mode = this.paneMode === 'slideshow' ? 'page' : (this._ixDataPaneOpen() ? 'data' : (this.paneMode || 'widget'));
    if (mode === 'data') {
      this._finishProps();
      return;
    }
    if (mode === 'page') {
      this.renderLayoutCanvasProperties();
      this.renderLayoutSlideshowProperties();
      this._finishProps();
      return;
    }
    if (mode === 'widget') {
      if (!this.selectedWidget) {
        E.props.insertAdjacentHTML('beforeend', '<p class="props-empty" style="margin-top:10px;">Click a widget on the canvas to edit its properties.</p>');
        this.renderLayoutCanvasProperties();
        // Rotation / set settings live in the Slideshow pane (own ids and handlers); link to it from here.
        E.props.insertAdjacentHTML('beforeend', '<div class="prop-group" style="margin-top:10px;"><button type="button" class="btn btn-secondary btn-sm" data-open-rotation style="width:100%;">🔁 Rotation &amp; set settings…</button></div>');
        E.props.querySelector('[data-open-rotation]')?.addEventListener('click', () => { this.paneMode = 'slideshow'; this.renderProps(); });
        this._finishProps();
        return;
      }
      const multi = this._selectionIds();
      if (multi.length > 1) {
        this.renderMultiSelectionProps(multi);
        this._finishProps();
        return;
      }
      this.renderLayoutWidgetProps(this.selectedWidget);
      if (this._textEntryWidget(this.selectedWidget)) {
        const section = this._keyboardSectionHtml();
        if (section) {
          this.el.props.insertAdjacentHTML('beforeend', section);
          const node = this.el.props.querySelector('[data-keyboard-section]');
          node?.querySelectorAll('[data-keyboard-preview]').forEach(btn => {
            btn.onclick = () => {
              this._markKeyboardPreviewManual();
              this._setKeyboardPreview(btn.getAttribute('data-keyboard-preview'));
            };
          });
          this._wireKeyboardDockControls(node);
          const behavior = this.el.props.querySelector('[data-section-body="behavior"]');
          if (behavior && node) behavior.appendChild(node);
        }
      }
      this._finishProps();
    }
  },

  _finishProps() {
    this._updateKeyboardToolbar();
    if (this._scrollKeyboardSection) {
      this._scrollKeyboardSection = false;
      const section = this.el?.props?.querySelector('[data-keyboard-section]');
      if (section && section.scrollIntoView) section.scrollIntoView({ block: 'nearest' });
    }
    const snap = this._inspectorUiSnap;
    this._inspectorUiSnap = null;
    if (snap && window.InspectorSchema && InspectorSchema.restoreUi && this.el && this.el.props) {
      InspectorSchema.restoreUi(this.el.props, snap);
    }
  },

  renderLayoutSlideshowProperties() {
    const E = this.el;
    const layout = this.currentLayout;
    const rotation = this._layoutRotationState(layout);
    const isSet = !!layout && (layout.page_type === 'set' || !!rotation.set);
    const containerLayout = (this.layouts || []).find(item => item.id === rotation.containerId) || layout;
    const duration = rotation.set?.dwell_secs || layout?.duration || 15;
    const shuffle = rotation.set ? !!rotation.set.shuffle : !!layout?.shuffle;
    const timingMode = layout?.timing_mode || 'global';
    const items = rotation.items;
    const rotationIds = new Set(rotation.entries.map(item => item.layout_id));
    const otherLayouts = this._signageLayouts().filter(l => !rotationIds.has(l.id));
    const itemRows = items.map((it, idx) => {
      const linked = (this.layouts || []).find(l => l.id === it.layout_id);
      const linkedName = linked ? linked.name : '(missing layout)';
      const perItemDur = (timingMode === 'per_layout' && it.duration != null) ? it.duration : '';
      const linkedMode = linked && linked.interactive ? 'interactive' : 'display';
      return `
        <div class="slideshow-item-row layout-slideshow-item-row" draggable="true" data-idx="${idx}" style="display:flex;flex-direction:column;gap:.35rem;padding:.35rem .45rem;background:rgba(255,255,255,.04);border:1px solid var(--border,#30363d);border-radius:6px;">
          <div style="display:flex;align-items:center;gap:.4rem;">
          <span class="layout-slideshow-drag" title="Drag to reorder" aria-hidden="true">☰</span>
          <span style="flex:1;min-width:0;font-size:.85rem;overflow:hidden;text-overflow:ellipsis;white-space:normal;" title="${this.esc(linkedName)}">${idx + 1}. ${this.esc(linkedName)} <small style="color:#888;">· ${linkedMode}</small>${typeof window.contentExpiryBadgeHtml === 'function' ? window.contentExpiryBadgeHtml(it.publish_at || linked?.publish_at, it.expires_at || linked?.expires_at) : ''}</span>
          ${timingMode === 'per_layout' ? `<input type="number" class="text-input item-duration" placeholder="${duration}" value="${this.esc(String(perItemDur))}" min="1" max="3600" style="width:64px;padding:.3rem .4rem;border-radius:4px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);" title="Per-item duration (sec)">` : ''}
          <button type="button" class="btn btn-secondary btn-sm item-up" style="padding:.2rem .45rem;" title="Move up">↑</button>
          <button type="button" class="btn btn-secondary btn-sm item-down" style="padding:.2rem .45rem;" title="Move down">↓</button>
          <button type="button" class="btn btn-danger btn-sm item-remove" style="padding:.2rem .55rem;" title="Remove">✕</button>
          </div>
          <div style="display:flex;flex-wrap:wrap;gap:.35rem;">
          <label style="display:flex;flex-direction:column;gap:.15rem;font-size:.7rem;color:#888;flex:1 1 100%;min-width:0;">Publish at<input type="datetime-local" class="text-input item-publish-at" value="${this.esc((window.utcIsoToLocalInput || (() => ''))(it.publish_at || ''))}" title="Publish at" style="width:100%;min-width:0;box-sizing:border-box;padding:.25rem .3rem;"></label>
          <label style="display:flex;flex-direction:column;gap:.15rem;font-size:.7rem;color:#888;flex:1 1 100%;min-width:0;">Expires at<input type="datetime-local" class="text-input item-expires-at" value="${this.esc((window.utcIsoToLocalInput || (() => ''))(it.expires_at || ''))}" title="Expires at" style="width:100%;min-width:0;box-sizing:border-box;padding:.25rem .3rem;"></label>
          </div>
        </div>
      `;
    }).join('');
    const selectedLayoutIds = new Set(items.map(item => item.layout_id));
    const availableLayoutCount = otherLayouts.filter(l => !selectedLayoutIds.has(l.id)).length;
    const pickerRows = otherLayouts.map(l => {
      const alreadyAdded = selectedLayoutIds.has(l.id);
      const modeLabel = l.interactive ? 'interactive' : 'display';
      return `<label class="layout-slideshow-picker-row${alreadyAdded ? ' is-added' : ''}" data-picker-row data-layout-name="${this.esc(String(l.name || '').toLowerCase())}">
        <input type="checkbox" data-picker-layout-id="${this.esc(l.id)}" ${alreadyAdded ? 'disabled' : ''}>
        <span class="layout-slideshow-picker-name">${this.esc(l.name || 'Untitled layout')}</span>
        <small>${alreadyAdded ? 'already in rotation' : modeLabel}</small>
      </label>`;
    }).join('');
    E.props.insertAdjacentHTML('beforeend', `
      <div class="layout-rotation-summary">
        <div><strong>Layout rotation</strong><small>${containerLayout ? `Container: ${this.esc(containerLayout.name || 'Untitled layout')}` : 'Select a layout to configure its rotation'}</small></div>
        <span class="layout-rotation-badge">${isSet ? `${items.length} slide${items.length === 1 ? '' : 's'}` : 'single layout'}</span>
      </div>
      <details class="tpl-prop-section" open>
        <summary><span>Layouts in this rotation</span><small>${!layout ? 'select a layout first' : `${items.length} slide${items.length === 1 ? '' : 's'}`}</small></summary>
        <div class="tpl-prop-section-body">
          ${containerLayout ? `<div class="layout-rotation-container"><span>Assigned container</span><strong>${this.esc(containerLayout.name || 'Untitled layout')}</strong></div>` : '<div class="layout-rotation-empty">Select a layout from the Layouts list to begin.</div>'}
          <button type="button" class="btn btn-primary" id="prop-layout-add-btn" ${!layout || !availableLayoutCount ? 'disabled' : ''}>+ Add layouts</button>
          <small id="prop-layout-add-status" class="tpl-field-help">${!layout ? 'Select a layout first, then add the layouts that should rotate on its display.' : (availableLayoutCount ? 'Add one or more layouts, then drag them into the order they should play.' : (otherLayouts.length ? 'All other layouts are already in this rotation.' : 'Create another layout before adding it to this rotation.'))}</small>
          <div id="prop-layout-items" class="layout-slideshow-list" style="display:flex;flex-direction:column;gap:.35rem;">${itemRows || '<p style="font-size:.85rem;color:#888;margin:.25rem 0;">No layouts in this rotation yet.</p>'}</div>
        </div>
      </details>
      <details class="tpl-prop-section" open>
        <summary><span>Rotation settings</span><small>${isSet ? (shuffle ? 'shuffle' : 'ordered') : 'single layout'}</small></summary>
        <div class="tpl-prop-section-body">
          <p class="tpl-field-help layout-slideshow-help">${containerLayout ? `The client starts at ${this.esc(containerLayout.name || 'the container')} and follows the ordered layouts above. Save and assign the container to a physical display.` : 'Select a layout in the Layouts list first.'}</p>
          <div class="prop-group"><label>Mode</label>
            <select id="prop-layout-type" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
            <option value="single" ${!isSet ? 'selected' : ''}>Single layout</option>
              <option value="set" ${isSet ? 'selected' : ''}>Layout rotation</option>
            </select>
          </div>
          <div class="prop-group"><label>Timing</label>
            <select id="prop-layout-timing" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
              <option value="global" ${timingMode === 'global' ? 'selected' : ''}>Global duration</option>
              <option value="per_layout" ${timingMode === 'per_layout' ? 'selected' : ''}>Per-layout duration</option>
            </select>
          </div>
          <div class="prop-group"><label>Default Duration (s)</label><input type="number" id="prop-layout-duration" value="${duration}" min="1" max="3600" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
          <div class="prop-group"><label><input type="checkbox" id="prop-layout-shuffle" ${shuffle ? 'checked' : ''}> Shuffle</label></div>
        </div>
      </details>
    `);
    const typeSel = E.props.querySelector('#prop-layout-type');
    const timingSel = E.props.querySelector('#prop-layout-timing');
    const durInput = E.props.querySelector('#prop-layout-duration');
    const shuffleInput = E.props.querySelector('#prop-layout-shuffle');
    const addBtn = E.props.querySelector('#prop-layout-add-btn');
    const addStatus = E.props.querySelector('#prop-layout-add-status');
    const commitRotation = async (nextItems, overrides = {}) => {
      if (!layout) return;
      try {
        await this._saveLayoutRotation(layout, { set: rotation.set, containerId: rotation.containerId, items: nextItems }, {
          duration: overrides.duration ?? duration,
          shuffle: overrides.shuffle ?? shuffle,
          timingMode: overrides.timingMode ?? timingMode,
        });
        this.renderProps();
      } catch (error) {
        if (addStatus) addStatus.textContent = `Could not save the rotation: ${error.message || 'server error'}`;
      }
    };
    if (typeSel) typeSel.onchange = async e => {
      if (!layout) return;
      if (e.target.value === 'single') {
        await commitRotation([]);
      } else if (!items.length) {
        layout.page_type = 'set';
        try { await this.saveCurrent({ silent: false }); this.renderProps(); } catch (error) { if (addStatus) addStatus.textContent = `Could not save the rotation: ${error.message || 'server error'}`; }
      } else {
        await commitRotation(items.slice());
      }
    };
    if (timingSel) timingSel.onchange = e => commitRotation(items.slice(), { timingMode: e.target.value });
    if (durInput) durInput.onchange = e => commitRotation(items.slice(), { duration: Math.max(1, parseInt(e.target.value || '15', 10)) });
    if (shuffleInput) shuffleInput.onchange = e => commitRotation(items.slice(), { shuffle: e.target.checked });
    if (addBtn) addBtn.onclick = () => {
      if (!layout) {
        if (addStatus) addStatus.textContent = 'Select a layout first, then choose layouts to add.';
        return;
      }
      const existing = document.getElementById('layout-slideshow-picker');
      if (existing) existing.remove();
      const picker = document.createElement('div');
      picker.id = 'layout-slideshow-picker';
      picker.className = 'layout-slideshow-picker-backdrop';
      picker.innerHTML = `
        <div class="layout-slideshow-picker" role="dialog" aria-modal="true" aria-labelledby="layout-slideshow-picker-title">
          <div class="layout-slideshow-picker-header">
            <div><h3 id="layout-slideshow-picker-title">Add layouts to rotation</h3><p>Select one or more layouts to rotate after <strong>${this.esc(containerLayout?.name || 'the container')}</strong>.</p></div>
            <button type="button" class="btn btn-secondary btn-sm" data-picker-cancel aria-label="Close">×</button>
          </div>
          <input type="search" class="text-input layout-slideshow-picker-search" data-picker-search placeholder="Search layouts…" aria-label="Search layouts">
          <div class="layout-slideshow-picker-list" data-picker-list>${pickerRows || '<div class="layout-rotation-empty">There are no other layouts available yet.</div>'}</div>
          <div class="layout-slideshow-picker-footer">
            <small data-picker-count>${availableLayoutCount ? '0 layouts selected' : 'All other layouts are already in this rotation.'}</small>
            <div><button type="button" class="btn btn-secondary" data-picker-cancel>Cancel</button><button type="button" class="btn btn-primary" data-picker-add>Add selected layouts</button></div>
          </div>
        </div>`;
      document.body.appendChild(picker);
      const editor = this;
      const searchInput = picker.querySelector('[data-picker-search]');
      const addSelected = picker.querySelector('[data-picker-add]');
      const countLabel = picker.querySelector('[data-picker-count]');
      const closePicker = () => {
        document.removeEventListener('keydown', onKeyDown);
        picker.remove();
      };
      const onKeyDown = event => { if (event.key === 'Escape') closePicker(); };
      const updatePicker = () => {
        const term = String(searchInput?.value || '').trim().toLowerCase();
        picker.querySelectorAll('[data-picker-row]').forEach(row => {
          row.style.display = !term || String(row.dataset.layoutName || '').includes(term) ? '' : 'none';
        });
        const selected = picker.querySelectorAll('[data-picker-layout-id]:checked').length;
        if (countLabel) countLabel.textContent = `${selected} layout${selected === 1 ? '' : 's'} selected`;
        if (addSelected) addSelected.disabled = false;
      };
      searchInput?.addEventListener('input', updatePicker);
      picker.querySelectorAll('[data-picker-layout-id]').forEach(input => input.addEventListener('change', updatePicker));
      picker.querySelectorAll('[data-picker-cancel]').forEach(button => button.addEventListener('click', closePicker));
      picker.addEventListener('click', event => { if (event.target === picker) closePicker(); });
      addSelected?.addEventListener('click', async () => {
        const ids = Array.from(picker.querySelectorAll('[data-picker-layout-id]:checked')).map(input => input.dataset.pickerLayoutId);
        if (!ids.length) {
          if (countLabel) countLabel.textContent = 'Select at least one layout first.';
          return;
        }
        addSelected.disabled = true;
        addSelected.textContent = 'Adding…';
        try {
          const nextItems = rotation.items.slice();
          ids.forEach(id => {
            if (!nextItems.some(item => item.layout_id === id)) nextItems.push({ layout_id: id, duration: null });
          });
          await editor._saveLayoutRotation(layout, { set: rotation.set, containerId: rotation.containerId, items: nextItems }, { duration, shuffle, timingMode });
        } catch (error) {
          closePicker();
          editor.renderProps();
          const saveStatus = editor.el?.props?.querySelector('#prop-layout-add-status');
          if (saveStatus) saveStatus.textContent = `Could not save the rotation: ${error.message || 'server error'}`;
          return;
        }
        closePicker();
        editor.renderProps();
      });
      document.addEventListener('keydown', onKeyDown);
      searchInput?.focus();
    };

    E.props.querySelectorAll('.slideshow-item-row').forEach(row => {
      const idx = parseInt(row.dataset.idx, 10);
      const upBtn = row.querySelector('.item-up');
      const downBtn = row.querySelector('.item-down');
      const rmBtn = row.querySelector('.item-remove');
      const durInput2 = row.querySelector('.item-duration');
      if (upBtn) upBtn.onclick = () => {
        if (idx <= 0) return;
        const arr = items.slice();
        [arr[idx - 1], arr[idx]] = [arr[idx], arr[idx - 1]];
        commitRotation(arr);
      };
      if (downBtn) downBtn.onclick = () => {
        const arr = items.slice();
        if (idx >= arr.length - 1) return;
        [arr[idx + 1], arr[idx]] = [arr[idx], arr[idx + 1]];
        commitRotation(arr);
      };
      if (rmBtn) rmBtn.onclick = () => {
        const arr = items.slice();
        arr.splice(idx, 1);
        commitRotation(arr);
      };
      if (durInput2) durInput2.onchange = () => {
        const v = durInput2.value.trim();
        const arr = items.slice();
        arr[idx] = Object.assign({}, arr[idx], { duration: v ? Math.max(1, parseInt(v, 10)) : null });
        commitRotation(arr);
      };
      const publishInput = row.querySelector('.item-publish-at');
      const expiresInput = row.querySelector('.item-expires-at');
      const commitEntryWindow = () => {
        const arr = items.slice();
        arr[idx] = Object.assign({}, arr[idx], {
          publish_at: typeof window.localInputToUtcIso === 'function' ? window.localInputToUtcIso(publishInput?.value || '') : (publishInput?.value || null),
          expires_at: typeof window.localInputToUtcIso === 'function' ? window.localInputToUtcIso(expiresInput?.value || '') : (expiresInput?.value || null),
        });
        commitRotation(arr);
      };
      if (publishInput) publishInput.onchange = commitEntryWindow;
      if (expiresInput) expiresInput.onchange = commitEntryWindow;
    });
    let draggedIndex = null;
    E.props.querySelectorAll('.layout-slideshow-item-row').forEach(row => {
      row.addEventListener('dragstart', event => {
        draggedIndex = Number(row.dataset.idx);
        if (event.dataTransfer) {
          event.dataTransfer.effectAllowed = 'move';
          event.dataTransfer.setData('text/plain', String(draggedIndex));
        }
      });
      row.addEventListener('dragover', event => event.preventDefault());
      row.addEventListener('drop', event => {
        event.preventDefault();
        const targetIndex = Number(row.dataset.idx);
        if (draggedIndex == null || draggedIndex === targetIndex) return;
        const arr = items.slice();
        if (draggedIndex < 0 || targetIndex < 0 || draggedIndex >= arr.length || targetIndex >= arr.length) return;
        const [item] = arr.splice(draggedIndex, 1);
        arr.splice(targetIndex, 0, item);
        draggedIndex = null;
        commitRotation(arr);
      });
    });
  },

  // Build the mode selector markup. Returns an HTML string.
  _buildPaneSelectorHtml() {
    const mode = this.paneMode === 'slideshow' ? 'page' : (this._ixDataPaneOpen() ? 'data' : (this.paneMode || 'widget'));
    const on = (id) => mode === id ? ' active' : '';
    return `
      <div class="inspector-tabs" style="display:flex;gap:4px;margin-bottom:10px;">
        <button type="button" class="inspector-tab${on('widget')}" data-inspector-tab="widget" value="widget">Widget</button>
        <button type="button" class="inspector-tab${on('page')}" data-inspector-tab="page" value="page">Layout</button>
        <button type="button" class="inspector-tab${on('slideshow')}" data-inspector-tab="page" value="slideshow" hidden>Slideshow</button>
        <button type="button" class="inspector-tab${on('data')}" data-inspector-tab="data" value="data">Data</button>
      </div>
      <div id="ix-dest-root" ${mode === 'data' ? '' : 'hidden'}></div>
    `;
  },

  _wirePaneSelector() {
    const root = this.el?.props;
    if (!root) return;
    root.querySelectorAll('[data-inspector-tab]').forEach((btn) => {
      btn.onclick = () => {
        this.paneMode = btn.getAttribute('data-inspector-tab') || 'widget';
        try { localStorage.setItem('signage.editorPaneMode', this.paneMode); } catch (e) {}
        this.renderProps();
      };
    });
  },

  // Canvas Properties pane: shows the current layout's name, mode,
  // interactive flag, and a clickable list of widgets on the canvas.
  renderLayoutCanvasProperties() {
    const E = this.el;
    const layout = this.currentLayout;
    if (!layout) {
      E.props.insertAdjacentHTML('beforeend', '<p class="props-empty">Select a layout to edit its canvas properties</p>');
      return;
    }
    const widgets = layout.widgets || [];
    const widgetList = widgets.length ? `
      <details class="tpl-prop-section" open>
        <summary><span>Widgets</span><small>${widgets.length} on canvas</small></summary>
        <div class="tpl-prop-section-body">
          <div class="interactive-widget-list" style="display:flex;flex-direction:column;gap:4px;">
            ${widgets.map(w => {
              const isSel = w.id === this.selectedWidgetId;
              const label = w.type === 'data-table-display' ? 'Data table' : (this.getWidgetLabel ? this.getWidgetLabel(w.type) : w.type);
              return `<button type="button" class="interactive-widget-list-item${isSel ? ' selected' : ''}" data-widget-id="${this.esc(w.id)}" style="text-align:left;background:${isSel ? 'rgba(167,139,250,.18)' : 'transparent'};border:1px solid var(--border);color:var(--text);padding:.4rem .55rem;border-radius:6px;cursor:pointer;font-size:.85rem;">${this.esc(w.props?.label || label)} <span style="color:#888;font-size:.75rem;">· ${this.esc(w.type)}</span></button>`;
            }).join('')}
          </div>
        </div>
      </details>
    ` : '';
    const keyboardSection = this._keyboardSectionHtml();
    E.props.insertAdjacentHTML('beforeend', `
      <details class="tpl-prop-section" open>
        <summary><span>Canvas</span><small>${widgets.length} widget${widgets.length === 1 ? '' : 's'}</small></summary>
        <div class="tpl-prop-section-body">
          <div class="prop-group"><label>Mode</label>
            <select id="prop-canvas-layout-type" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
              <option value="single" ${widgets.length <= 1 && (layout.page_type || 'single') !== 'set' ? 'selected' : ''}>Single layout</option>
              <option value="set" ${layout.page_type === 'set' ? 'selected' : ''}>Slideshow (multiple layouts)</option>
            </select>
          </div>
          <div class="prop-group"><label>Canvas Orientation</label>
            <select id="prop-layout-orientation" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
              <option value="landscape" ${(layout.canvas_orientation || 'landscape') === 'landscape' ? 'selected' : ''}>Landscape (16:9)</option>
              <option value="portrait" ${layout.canvas_orientation === 'portrait' ? 'selected' : ''}>Portrait (9:16)</option>
            </select>
            <small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">Changes this layout's design canvas only. Display rotation correction is configured separately per display.</small>
          </div>
          <div class="prop-group"><label>Background color</label><input type="color" data-layout="background_color" value="${this.esc(/^#[0-9a-fA-F]{6}$/.test(String(layout.background_color || '')) ? layout.background_color : '#000000')}" style="width:60px;height:32px;border:0;background:transparent;"><label style="display:flex;gap:.4rem;align-items:center;margin-top:.35rem;"><input type="checkbox" data-layout-clear="background_color" ${layout.background_color ? '' : 'checked'}> No background color</label><small class="tpl-field-help" style="display:block;color:#888;">Shapes and images already on the layout stay where they are.</small></div>
          <div class="prop-group"><label>Background image URL</label><input data-layout="background_image" value="${this.esc(layout.background_image || '')}" placeholder="/uploads/images/…" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
          <div class="prop-group">
            <label style="display:flex;align-items:center;gap:.5rem;cursor:pointer;">
              <input type="checkbox" id="prop-layout-interactive" ${layout.interactive ? 'checked' : ''}>
              <span>Interactive layout?</span>
            </label>
            <small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">When enabled, the client will look for input on widgets and capture/temp-store submissions. Use this for layouts that collect data via interactive widgets.</small>
          </div>
          <div class="prop-group"><label>Publish at</label><input type="datetime-local" id="prop-layout-publish-at" class="text-input" value="${this.esc((window.utcIsoToLocalInput || (() => ''))(layout.publish_at || ''))}" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><small class="tpl-field-help">Optional. Players hide this layout until this local time.</small></div>
          <div class="prop-group"><label>Expires at</label><input type="datetime-local" id="prop-layout-expires-at" class="text-input" value="${this.esc((window.utcIsoToLocalInput || (() => ''))(layout.expires_at || ''))}" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><small class="tpl-field-help">Optional. After this local time the display falls back to its scheduled or default layout.</small>${typeof window.contentExpiryBadgeHtml === 'function' ? window.contentExpiryBadgeHtml(layout.publish_at, layout.expires_at) : ''}</div>
        </div>
      </details>
      ${this._interactiveThemeSection(layout)}
      ${keyboardSection}
      ${widgetList}
    `);
    const resolutionSel = E.props.querySelector('[data-preview-resolution]');
    if (resolutionSel) resolutionSel.onchange = () => {
      this.previewResolution = resolutionSel.value;
      this.renderCanvas();
      this.renderProps();
    };
    E.props.querySelectorAll('[data-look-preview]').forEach(btn => {
      btn.onclick = () => {
        this._lookPreview = btn.getAttribute('data-look-preview') === 'after' ? 'after' : 'before';
        this.renderCanvas();
        this.renderProps();
      };
    });
    const modernize = E.props.querySelector('[data-look-modernize]');
    if (modernize) modernize.onclick = () => this._modernizeLook();
    const revert = E.props.querySelector('[data-look-revert]');
    if (revert) revert.onclick = () => this._revertLook();
    const fixContrast = E.props.querySelector('[data-theme-fix]');
    if (fixContrast) fixContrast.onclick = () => {
      const theme = RipleyInteractive.normalizeTheme(layout);
      this._writeTheme({ surface_text: RipleyInteractive.contrastText(theme.surface) });
    };
    E.props.querySelectorAll('[data-theme]').forEach(el => {
      const write = () => {
        const key = el.getAttribute('data-theme');
        if (key === 'preset') {
          layout.interactive_theme = RipleyInteractive.defaultTheme(el.value);
          this._lookPreview = '';
          this.saveCurrent();
          this.renderCanvas();
          this.renderProps();
          return;
        }
        if (key === 'font_scale') {
          const readout = E.props.querySelector('[data-theme-scale-readout]');
          if (readout) readout.textContent = Number(el.value).toFixed(2);
          this._writeTheme({ font_scale: Number(el.value) }, { rerenderProps: false });
          return;
        }
        if (key === 'accent') this._writeTheme({ accent: el.value, accent_text: RipleyInteractive.contrastText(el.value) });
        else this._writeTheme({ [key]: el.value });
      };
      el.onchange = write;
      if (el.type === 'range') el.oninput = write;
    });
    E.props.querySelectorAll('[data-keyboard-preview]').forEach(btn => {
      btn.onclick = () => {
        this._markKeyboardPreviewManual();
        this._setKeyboardPreview(btn.getAttribute('data-keyboard-preview'));
      };
    });
    E.props.querySelectorAll('[data-keyboard-dock]').forEach(el => {
      const write = () => {
        const key = el.getAttribute('data-keyboard-dock');
        const patch = {};
        if (el.type === 'checkbox') patch[key] = !!el.checked;
        else if (key === 'idle_seconds' || key === 'duration_ms' || key === 'key_scale') patch[key] = Number(el.value);
        else patch[key] = el.value;
        this._writeKeyboardDock(patch);
        const readout = E.props.querySelector('[data-keyboard-scale-readout]');
        if (readout && key === 'key_scale') readout.textContent = Number(el.value).toFixed(2);
        this.renderCanvas();
        if (key === 'show' && el.value === 'always') this.keyboardPreview = 'open';
        if (key === 'mode' || key === 'show' || key === 'key_color' || key === 'key_text' || key === 'panel_color') this.renderProps();
      };
      el.onchange = write;
      if (el.type === 'range') el.oninput = write;
    });
    const typeSel = E.props.querySelector('#prop-canvas-layout-type');
    if (typeSel) typeSel.onchange = e => { layout.page_type = e.target.value; this.saveCurrent(); };
    const orientationSel = document.getElementById('prop-layout-orientation');
    if (orientationSel) orientationSel.onchange = e => {
      layout.canvas_orientation = e.target.value === 'portrait' ? 'portrait' : 'landscape';
      this.saveCurrent();
      this.renderCanvas();
      this.renderProps();
    };
    E.props.querySelectorAll('[data-layout]').forEach((input) => {
      input.oninput = input.onchange = () => {
        const key = input.dataset.layout;
        if (key === 'background_color') {
          const box = E.props.querySelector('[data-layout-clear="background_color"]');
          if (box) box.checked = false;
        }
        if (input.value === '') delete layout[key];
        else layout[key] = input.value;
        this.saveCurrent();
        this.renderCanvas();
      };
    });
    const clearBg = E.props.querySelector('[data-layout-clear="background_color"]');
    if (clearBg) clearBg.onchange = () => {
      if (clearBg.checked) delete layout.background_color;
      else layout.background_color = E.props.querySelector('[data-layout="background_color"]')?.value || '#000000';
      this.saveCurrent();
      this.renderCanvas();
    };
    const interactiveCb = document.getElementById('prop-layout-interactive');
    if (interactiveCb) interactiveCb.onchange = e => {
      layout.interactive = !!e.target.checked;
      this.saveCurrent();
      this.renderSidebar();
      this.renderProps();
    };
    const publishAtInput = document.getElementById('prop-layout-publish-at');
    const expiresAtInput = document.getElementById('prop-layout-expires-at');
    const commitLayoutWindow = () => {
      layout.publish_at = typeof window.localInputToUtcIso === 'function' ? window.localInputToUtcIso(publishAtInput?.value || '') : (publishAtInput?.value || null);
      layout.expires_at = typeof window.localInputToUtcIso === 'function' ? window.localInputToUtcIso(expiresAtInput?.value || '') : (expiresAtInput?.value || null);
      this.saveCurrent();
      this.renderLayoutBrowser();
      this.renderProps();
    };
    if (publishAtInput) publishAtInput.onchange = commitLayoutWindow;
    if (expiresAtInput) expiresAtInput.onchange = commitLayoutWindow;
    E.props.querySelectorAll('.interactive-widget-list-item').forEach(btn => {
      btn.onclick = () => {
        const id = btn.dataset.widgetId;
        const w = (layout.widgets || []).find(x => x.id === id);
        if (!w) return;
        this.selectedWidgetId = id;
        this.selectedWidgetIds = [id];
        this.selectedWidget = w;
        this.paneMode = 'widget';
        this.renderProps();
        this._syncKeyboardPreviewForSelection();
      };
    });
  },

  _imagePlaylistMarkup(p) {
    const items = Array.isArray(p.playlist) ? p.playlist : [];
    const defaultDuration = Math.max(1, Math.min(3600, Number(p.slide_duration) || 10));
    const rows = items.map((item, index) => {
      const url = item?.url || '';
      const name = item?.name || url || `Image ${index + 1}`;
      const duration = Math.max(1, Math.min(3600, Number(item?.duration) || defaultDuration));
      return `<div class="media-playlist-row" draggable="true" data-image-playlist-row="${index}">
        <span class="media-playlist-drag" title="Drag to reorder" aria-hidden="true">☰</span>
        <img src="${this.esc(url)}" alt="" loading="lazy" class="media-playlist-thumb">
        <span class="media-playlist-name" title="${this.esc(name)}">${index + 1}. ${this.esc(name)}</span>
        <label class="media-playlist-duration">Seconds<input type="number" data-image-duration-index="${index}" value="${duration}" min="1" max="3600" step="1"></label>
        <button type="button" data-image-move-up="${index}" class="btn btn-secondary btn-sm" ${index === 0 ? 'disabled' : ''} title="Move up">↑</button>
        <button type="button" data-image-move-down="${index}" class="btn btn-secondary btn-sm" ${index === items.length - 1 ? 'disabled' : ''} title="Move down">↓</button>
        <button type="button" data-image-remove-index="${index}" class="btn btn-danger btn-sm" title="Remove image">×</button>
      </div>`;
    }).join('');
    return `<div class="media-playlist-panel">
      <div class="media-playlist-heading"><strong>Slideshow Options</strong><small data-image-playlist-summary>${items.length} image${items.length === 1 ? '' : 's'} · ${defaultDuration}s default</small></div>
      <div class="media-playlist-list" data-image-playlist-list>${rows || '<div class="media-playlist-empty">No images selected. Choose images or upload one to begin.</div>'}</div>
      <div class="media-playlist-actions">
        <button type="button" data-action="browse-image-playlist" class="btn btn-secondary btn-sm">Choose images…</button>
        <button type="button" data-image-upload-button class="btn btn-secondary btn-sm">Upload…</button>
        <input type="file" data-image-upload accept="image/png,image/jpeg,image/webp,image/gif" style="display:none;">
        <button type="button" data-action="clear-image-playlist" class="btn btn-danger btn-sm" ${items.length ? '' : 'disabled'}>Clear playlist</button>
      </div>
      <div class="media-playlist-defaults">
        <label>Default time per image<input type="number" data-image-default-duration value="${defaultDuration}" min="1" max="3600" step="1"></label>
        <button type="button" data-action="apply-image-duration" class="btn btn-secondary btn-sm" ${items.length ? '' : 'disabled'}>Apply to all</button>
      </div>
      <small data-image-status class="tpl-field-help">Per-image durations override the default.</small>
    </div>`;
  },

  _videoPlaylistMarkup(p) {
    const items = Array.isArray(p.playlist) ? p.playlist : [];
    const rows = items.map((item, index) => {
      const url = item?.url || '';
      const name = item?.name || url || `Video ${index + 1}`;
      const waitAfter = item?.wait_after == null ? '' : String(item.wait_after);
      return `<div class="media-playlist-row" draggable="true" data-video-playlist-row="${index}">
        <span class="media-playlist-drag" title="Drag to reorder" aria-hidden="true">☰</span>
        <div class="media-playlist-thumb media-playlist-video-thumb" aria-hidden="true">▶</div>
        <span class="media-playlist-name" title="${this.esc(name)}">${index + 1}. ${this.esc(name)}</span>
        <label class="media-playlist-wait">Wait after<input type="text" data-video-wait-index="${index}" value="${this.esc(waitAfter)}" placeholder="0 or 1-10secs" title="Seconds, or a range such as 1-10secs"></label>
        <button type="button" data-video-move-up="${index}" class="btn btn-secondary btn-sm" ${index === 0 ? 'disabled' : ''} title="Move up">↑</button>
        <button type="button" data-video-move-down="${index}" class="btn btn-secondary btn-sm" ${index === items.length - 1 ? 'disabled' : ''} title="Move down">↓</button>
        <button type="button" data-video-remove-index="${index}" class="btn btn-danger btn-sm" title="Remove video">×</button>
      </div>`;
    }).join('');
    return `<div class="media-playlist-panel">
      <div class="media-playlist-heading"><strong>Video Playlist</strong><small data-video-playlist-summary>${items.length} video${items.length === 1 ? '' : 's'}</small></div>
      <div class="media-playlist-list" data-video-playlist-list>${rows || '<div class="media-playlist-empty">No videos selected. Choose videos or upload one to begin.</div>'}</div>
      <div class="media-playlist-actions">
        <button type="button" data-action="browse-video-playlist" class="btn btn-secondary btn-sm">Choose videos…</button>
        <button type="button" data-video-upload-button class="btn btn-secondary btn-sm">Upload…</button>
        <input type="file" data-video-upload accept="video/mp4,video/webm,video/ogg,video/quicktime" style="display:none;">
        <button type="button" data-action="clear-video-playlist" class="btn btn-danger btn-sm" ${items.length ? '' : 'disabled'}>Clear playlist</button>
      </div>
      <small data-video-status class="tpl-field-help">Videos play in the order shown. Wait after each video: enter seconds or a range such as 1-10secs.</small>
    </div>`;
  },

  renderLayoutWidgetProps(w) {
    if (w) {
      const resolved = this._editorWidgetType(w);
      if (resolved) w.type = resolved;
    }
    const E = this.el;
    const p = w.props || {};
    const rotation = Math.max(-180, Math.min(180, Number.isFinite(Number(p.rotation)) ? Number(p.rotation) : 0));
    // Map 'date' editor type back to 'datetime' for display.
    const apiType = w.type === 'date' ? 'datetime' : (w.type === 'embed' ? 'webpage' : w.type);
    // Defaults content per type for layout widgets.
    let defaultsHtml = '';
    let appearanceHtml = '';
    if (w.type === 'text') {
      defaultsHtml = `
        <div class="prop-group"><label>Content</label><textarea data-prop="content" rows="2" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">${this.esc(window.LayoutModel ? window.LayoutModel.textOf(p) : (p.content ?? p.text ?? ''))}</textarea></div>
        <div class="prop-group"><label>Color</label><input type="color" data-prop="color" value="${this.esc(p.color || '#ffffff')}" style="width:60px;height:32px;border-radius:6px;border:1px solid var(--border,#30363d);background:transparent;"></div>
        <div class="prop-group"><label>Font size (px)</label><input type="number" data-prop="font_size" value="${this.esc(String(p.font_size || 24))}" min="6" max="400" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Font Family</label><div style="display:flex;gap:6px;"><select data-prop="font_family" class="font-family-select select" data-select-id="${this.esc(w.id)}" style="flex:1;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="sans-serif" selected>Loading…</option></select><input data-prop="font_family_custom" value="${this.esc(p.font_family || p.fontFamily || '')}" placeholder="CSS font-family, e.g. Arial, Helvetica, sans-serif" class="text-input font-family-custom-input" style="${'display:none;'}flex:1;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><button type="button" data-action="browse-font" class="text-input" style="padding:6px 10px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg-elev,#21262d);color:var(--text,#e6edf3);cursor:pointer;">Browse…</button></div></div>
        <div class="prop-group"><label>Display binding</label><select data-prop="source" class="select" style="width:100%;"><option value="static" ${!p.source || p.source === 'static' ? 'selected' : ''}>Static text</option><option value="field" ${p.source === 'field' ? 'selected' : ''}>Data table field</option><option value="builtin" ${p.source === 'builtin' ? 'selected' : ''}>Built-in</option></select><small class="tpl-field-help">This is display/print binding. Kiosk “Saves to field” stays on the Data tab.</small></div>
        <div class="prop-group"><label>Field key</label><input data-prop="field_key" value="${this.esc(p.field_key || '')}" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label>Field id</label><input data-prop="field_id" value="${this.esc(p.field_id || '')}" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label>Built-in key</label><input data-prop="builtin_key" value="${this.esc(p.builtin_key || '')}" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label>Prefix</label><input data-prop="prefix" value="${this.esc(p.prefix || '')}" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label>Suffix</label><input data-prop="suffix" value="${this.esc(p.suffix || '')}" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label>Format</label><input data-prop="format" value="${this.esc(p.format || '')}" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="autofit" ${p.autofit ? 'checked' : ''}> Shrink text to fit</label></div>
      `;
    } else if (w.type === 'image') {
      defaultsHtml = `
        ${this._imagePlaylistMarkup(p)}
        <div class="prop-group"><label><input type="checkbox" data-prop="loop" ${p.loop !== false ? 'checked' : ''}> Loop slideshow</label></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="shuffle" ${p.shuffle ? 'checked' : ''}> Shuffle slideshow</label></div>
        <div class="prop-group"><label>Scaling</label><select data-prop="fit" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="cover" ${(p.fit || 'cover') === 'cover' ? 'selected' : ''}>Cover (crop to fill)</option><option value="contain" ${p.fit === 'contain' ? 'selected' : ''}>Contain</option><option value="fill" ${p.fit === 'fill' ? 'selected' : ''}>Fill</option><option value="none" ${p.fit === 'none' ? 'selected' : ''}>None</option><option value="scale-down" ${p.fit === 'scale-down' ? 'selected' : ''}>Scale down</option></select></div>
        <div class="prop-group"><label>Corner Radius (px)</label><input type="number" data-prop="radius" value="${this.esc(String(p.radius == null ? 0 : p.radius))}" min="0" max="999" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Per-corner radius (px)</label><div style="display:grid;grid-template-columns:1fr 1fr;gap:6px;"><label style="font-size:.8em;">Top left<input type="number" data-prop="radius_tl" value="${this.esc(String(p.radius_tl == null ? (p.radius == null ? 0 : p.radius) : p.radius_tl))}" min="0" max="999" class="text-input" style="width:100%;padding:6px;"></label><label style="font-size:.8em;">Top right<input type="number" data-prop="radius_tr" value="${this.esc(String(p.radius_tr == null ? (p.radius == null ? 0 : p.radius) : p.radius_tr))}" min="0" max="999" class="text-input" style="width:100%;padding:6px;"></label><label style="font-size:.8em;">Bottom right<input type="number" data-prop="radius_br" value="${this.esc(String(p.radius_br == null ? (p.radius == null ? 0 : p.radius) : p.radius_br))}" min="0" max="999" class="text-input" style="width:100%;padding:6px;"></label><label style="font-size:.8em;">Bottom left<input type="number" data-prop="radius_bl" value="${this.esc(String(p.radius_bl == null ? (p.radius == null ? 0 : p.radius) : p.radius_bl))}" min="0" max="999" class="text-input" style="width:100%;padding:6px;"></label></div><small class="tpl-field-help">Changing Corner Radius sets all four corners to the same value.</small></div>
        <div class="prop-group"><label>Image URL</label><input data-prop="url" value="${this.esc(p.url || '')}" placeholder="/uploads/images/example.png" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Alt Text</label><input data-prop="alt" value="${this.esc(p.alt || '')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
      `;
    } else if (w.type === 'video') {
      defaultsHtml = `
        ${this._videoPlaylistMarkup(p)}
        <div class="prop-group"><label><input type="checkbox" data-prop="loop" ${p.loop !== false ? 'checked' : ''}> Loop playlist</label></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="shuffle" ${p.shuffle ? 'checked' : ''}> Shuffle playlist</label></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="muted" ${p.muted ? 'checked' : ''}> Muted</label></div>
        <div class="prop-group"><label>Scaling</label><select data-prop="fit" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="cover" ${(p.fit || 'cover') === 'cover' ? 'selected' : ''}>Cover</option><option value="contain" ${p.fit === 'contain' ? 'selected' : ''}>Contain</option><option value="fill" ${p.fit === 'fill' ? 'selected' : ''}>Fill</option></select></div>
        <div class="prop-group"><label>Video URL</label><input data-prop="url" value="${this.esc(p.url || '')}" placeholder="YouTube or direct .mp4" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
      `;
    } else if (w.type === 'camera') {
      const streamCamera = !!(p.addon_camera || p.addon_camera_error) || typeof p.stream_url === 'string' || p._addon_type === 'rtsp-stream';
      const sourceType = p.source_type === 'rtsp' ? 'rtsp' : 'usb';
      const sourceSelect = `<div class="prop-group"><label>Source</label><select data-prop="source_type" class="select" style="width:100%;"><option value="usb" ${sourceType === 'usb' ? 'selected' : ''}>USB camera</option><option value="rtsp" ${sourceType === 'rtsp' ? 'selected' : ''}>RTSP stream</option></select><small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">USB camera keeps the existing local capture behaviour. Existing widgets stay on USB until you change the source.</small></div>`;
      const passwordPlaceholder = p.rtsp_password_set ? 'saved' : '';
      defaultsHtml = sourceType === 'rtsp' ? `
        ${sourceSelect}
        <div class="prop-group"><label>RTSP URL</label><input type="text" data-prop="rtsp_url" value="${this.esc(p.rtsp_url || '')}" placeholder="rtsp://camera.local:554/stream" autocomplete="off" spellcheck="false" class="text-input" style="width:100%;"><small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">Use rtsp:// or rtsps://. Put credentials in the fields below, not in the URL.</small></div>
        <div class="prop-group"><label>Username</label><input type="text" data-prop="rtsp_username" value="${this.esc(p.rtsp_username || '')}" autocomplete="off" spellcheck="false" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label>Password</label><input type="password" data-prop="rtsp_password" value="" placeholder="${this.esc(passwordPlaceholder)}" autocomplete="new-password" class="text-input" style="width:100%;"><small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">Leave blank to keep the saved password. The password is never shown again after save.</small></div>
        <div class="prop-group"><label>Transport</label><select data-prop="rtsp_transport" class="select" style="width:100%;"><option value="tcp" ${(p.rtsp_transport || 'tcp') === 'tcp' ? 'selected' : ''}>TCP</option><option value="udp" ${p.rtsp_transport === 'udp' ? 'selected' : ''}>UDP</option></select></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="rtsp_muted" ${p.rtsp_muted !== false ? 'checked' : ''}> Muted / no audio</label></div>
        <div class="prop-group"><label>Scaling</label><select data-prop="fit" class="select" style="width:100%;"><option value="cover" ${(p.fit || 'cover') === 'cover' ? 'selected' : ''}>Cover</option><option value="contain" ${p.fit === 'contain' ? 'selected' : ''}>Contain</option><option value="fill" ${p.fit === 'fill' ? 'selected' : ''}>Fill</option></select></div>
      ` : streamCamera && sourceType !== 'rtsp' && p.source_type !== 'usb' ? `
        ${p.addon_camera_error ? `<div class="prop-group"><small class="tpl-field-help" style="display:block;color:#f59e0b;">${this.esc(p.addon_camera_error)}</small></div>` : ''}
        <div class="prop-group"><label>Camera (Camera add-on id)</label><input type="text" data-prop="addon_camera" value="${this.esc(p.addon_camera || '')}" placeholder="front-door" autocomplete="off" spellcheck="false" class="text-input" style="width:100%;"><small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">Cameras, their credentials and which screens may show them are managed in the Camera add-on (screentra.camera). Camera URLs are no longer stored in layouts.</small></div>
        <div class="prop-group"><label>Scaling</label><select data-prop="fit" class="select" style="width:100%;"><option value="cover" ${(p.fit || 'cover') === 'cover' ? 'selected' : ''}>Cover</option><option value="contain" ${p.fit === 'contain' ? 'selected' : ''}>Contain</option><option value="fill" ${p.fit === 'fill' ? 'selected' : ''}>Fill</option></select></div>
        <div class="prop-group"><label>Reconnect every (seconds)</label><input type="number" data-prop="reconnect_seconds" value="${this.esc(String(Math.max(1, Math.min(60, Number(p.reconnect_seconds) || 5))))}" min="1" max="60" step="1" class="text-input" style="width:100%;"></div>
      ` : `
        ${sourceSelect}
        <div class="prop-group"><label><input type="checkbox" data-prop="capture_enabled" ${p.capture_enabled === true ? 'checked' : ''}> Enable local browser camera</label><small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">Off by default. When enabled, the browser requests local camera access; frames stay in this browser and are never uploaded.</small></div>
        <div class="prop-group"><label>Facing</label><select data-prop="facing_mode" class="select" style="width:100%;"><option value="environment" ${(p.facing_mode || 'environment') === 'environment' ? 'selected' : ''}>Back / environment</option><option value="user" ${p.facing_mode === 'user' ? 'selected' : ''}>Front / user</option></select></div>
        <div class="prop-group"><label>Camera filter</label><select data-prop="filter" class="select" style="width:100%;"><option value="none" ${(p.filter || 'none') === 'none' ? 'selected' : ''}>None</option><option value="grayscale" ${p.filter === 'grayscale' ? 'selected' : ''}>Grayscale</option><option value="sepia" ${p.filter === 'sepia' ? 'selected' : ''}>Sepia</option><option value="halloween" ${p.filter === 'halloween' ? 'selected' : ''}>Halloween</option></select><small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">Fixed local effect only; no custom CSS.</small></div>
      `;
    } else if (w.type === 'clock') {
      defaultsHtml = `
        <div class="prop-group"><label>Format</label>
          <select data-prop="format" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
            <option value="HH:mm" ${p.format === 'HH:mm' ? 'selected' : ''}>HH:mm (24h)</option>
            <option value="HH:mm:ss" ${p.format === 'HH:mm:ss' ? 'selected' : ''}>HH:mm:ss (24h)</option>
            <option value="hh:mm A" ${p.format === 'hh:mm A' ? 'selected' : ''}>hh:mm A (12h)</option>
            <option value="hh:mm:ss A" ${p.format === 'hh:mm:ss A' ? 'selected' : ''}>hh:mm:ss A (12h)</option>
          </select>
        </div>
        <div class="prop-group"><label>Font size (px)</label><input type="number" data-prop="font_size" value="${this.esc(String(p.font_size || 36))}" min="6" max="400" step="1" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Font Family</label><div style="display:flex;gap:6px;"><select data-prop="font_family" class="font-family-select select" data-select-id="${this.esc(w.id)}" style="flex:1;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="sans-serif" selected>Loading…</option></select><input data-prop="font_family_custom" value="${this.esc(p.font_family || p.fontFamily || '')}" placeholder="CSS font-family, e.g. Arial, Helvetica, sans-serif" class="text-input font-family-custom-input" style="${'display:none;'}flex:1;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><button type="button" data-action="browse-font" class="text-input" style="padding:6px 10px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg-elev,#21262d);color:var(--text,#e6edf3);cursor:pointer;">Browse…</button></div></div>
        <div class="prop-group"><label>Text Color</label><input type="color" data-prop="color" value="${this.esc(p.color || '#ffffff')}" style="width:60px;height:32px;border-radius:6px;border:1px solid var(--border,#30363d);background:transparent;"></div>
      `;
    } else if (w.type === 'date') {
      defaultsHtml = `
        <div class="prop-group"><label>Format</label>
          <select data-prop="format" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
            <option value="dddd, MMMM D" ${(p.format || 'dddd, MMMM D') === 'dddd, MMMM D' ? 'selected' : ''}>Monday, January 1</option>
            <option value="MMMM D, YYYY" ${p.format === 'MMMM D, YYYY' ? 'selected' : ''}>January 1, 2026</option>
            <option value="MM/DD/YYYY" ${p.format === 'MM/DD/YYYY' ? 'selected' : ''}>01/01/2026</option>
          </select>
        </div>
        <div class="prop-group"><label>Font size (px)</label><input type="number" data-prop="font_size" value="${this.esc(String(p.font_size || 24))}" min="6" max="400" step="1" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Font Family</label><div style="display:flex;gap:6px;"><select data-prop="font_family" class="font-family-select select" data-select-id="${this.esc(w.id)}" style="flex:1;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="sans-serif" selected>Loading…</option></select><input data-prop="font_family_custom" value="${this.esc(p.font_family || p.fontFamily || '')}" placeholder="CSS font-family, e.g. Arial, Helvetica, sans-serif" class="text-input font-family-custom-input" style="${'display:none;'}flex:1;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><button type="button" data-action="browse-font" class="text-input" style="padding:6px 10px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg-elev,#21262d);color:var(--text,#e6edf3);cursor:pointer;">Browse…</button></div></div>
        <div class="prop-group"><label>Text Color</label><input type="color" data-prop="color" value="${this.esc(p.color || '#ffffff')}" style="width:60px;height:32px;border-radius:6px;border:1px solid var(--border,#30363d);background:transparent;"></div>
      `;
    } else if (w.type === 'weather') {
      defaultsHtml = `
        <div class="prop-group"><label>Location Label</label><input data-prop="city" value="${this.esc(p.city || p.location || '')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Location Lookup</label><div style="display:flex;gap:6px;"><input id="weather-location-search" class="text-input" placeholder="City, region, or country" style="flex:1;"><button type="button" id="weather-location-lookup" class="btn btn-secondary btn-sm">Search</button></div><select id="weather-location-results" class="select" style="width:100%;margin-top:6px;display:none;"><option value="">Select a location</option></select><small id="weather-location-status" class="tpl-field-help" style="display:block;margin-top:4px;color:#888;"></small></div>
        <div class="prop-group"><label>Units</label>
          <select data-prop="units" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
            <option value="metric" ${(p.units || 'metric') === 'metric' ? 'selected' : ''}>Metric (°C)</option>
            <option value="imperial" ${p.units === 'imperial' ? 'selected' : ''}>Imperial (°F)</option>
          </select>
        </div>
        <div class="prop-group"><label>Days to show</label><input type="number" data-prop="shown_days" value="${this.esc(String(p.shown_days || 4))}" min="1" max="30" step="1" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Morning forecast icon</label><select data-prop="weather_morning_icon" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="off" ${(p.weather_morning_icon || 'off') !== 'split' ? 'selected' : ''}>Day icon only</option><option value="split" ${p.weather_morning_icon === 'split' ? 'selected' : ''}>Split morning → day icon</option></select><small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">When NOAA reports a morning transition, show the morning condition on the left and later daytime condition on the right.</small></div>
      `;
    } else if (w.type === 'traffic') {
      defaultsHtml = `
        <div class="prop-group"><label>Area Label</label><input data-prop="area_label" value="${this.esc(p.area_label || p.city || '')}" placeholder="Selected traffic area" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label>Area Lookup</label><div style="display:flex;gap:6px;"><input id="traffic-area-search" class="text-input" placeholder="City, county, or road area" style="flex:1;"><button type="button" id="traffic-area-lookup" class="btn btn-secondary btn-sm">Search</button></div><select id="traffic-area-results" class="select" style="width:100%;margin-top:6px;display:none;"><option value="">Select an area</option></select><small id="traffic-area-status" class="tpl-field-help" style="display:block;margin-top:4px;color:#888;">Choose the center point used to filter traffic events.</small></div>
        <div class="prop-group"><label>Search Radius (miles)</label><input type="number" data-prop="radius_miles" value="${this.esc(String(p.radius_miles == null ? 25 : p.radius_miles))}" min="1" max="100" step="1" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label>Maximum Events</label><input type="number" data-prop="max_events" value="${this.esc(String(p.max_events == null ? 3 : p.max_events))}" min="1" max="10" step="1" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label>Default Traffic Variable</label><select data-prop="traffic_variable" class="select" style="width:100%;"><option value="traffic_summary" ${(p.traffic_variable || 'traffic_summary') === 'traffic_summary' ? 'selected' : ''}>Summary</option><option value="traffic_incidents" ${p.traffic_variable === 'traffic_incidents' ? 'selected' : ''}>Crash / Incident Count</option><option value="traffic_crashes_closures" ${p.traffic_variable === 'traffic_crashes_closures' ? 'selected' : ''}>Crash / Road Closure Description</option><option value="traffic_closures" ${p.traffic_variable === 'traffic_closures' ? 'selected' : ''}>Closure Count</option><option value="traffic_delays" ${p.traffic_variable === 'traffic_delays' ? 'selected' : ''}>Delay Count</option></select></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="hide_if_empty" ${p.hide_if_empty !== false ? 'checked' : ''}> Hide when there are no events</label></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="hide_long_term_closures" ${p.hide_long_term_closures === true ? 'checked' : ''}> Ignore long-term road closures</label><small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">A closure is hidden after the selected number of days while it remains active. If the feed stops reporting it, its timer resets when it returns.</small></div>
        <div class="prop-group"><label>Hide closure after (days)</label><input type="number" data-prop="long_term_closure_days" value="${this.esc(String(Math.max(1, Math.min(3650, Number(p.long_term_closure_days) || 5))))}" min="1" max="3650" step="1" class="text-input" style="width:100%;"><small class="tpl-field-help">Used only when Ignore long-term road closures is enabled.</small></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="manual_closure_blocking" ${p.manual_closure_blocking === true ? 'checked' : ''}> Enable manual road-closure blocking</label><small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">Check the live closure list below and block individual closures. A block is automatically removed when the feed no longer reports that closure.</small><button type="button" id="traffic-closure-manager" class="btn btn-secondary btn-sm" style="margin-top:.45rem;">Check active road closures</button><div id="traffic-closure-manager-status" class="tpl-field-help" style="margin-top:.35rem;color:#888;"></div><div id="traffic-closure-manager-list" style="display:flex;flex-direction:column;gap:.35rem;margin-top:.45rem;"></div></div>
      `;
    } else if (w.type === 'sound') {
      const playlistText = (Array.isArray(p.playlist) ? p.playlist : []).map(t => `${t.name || ''}|${t.url || ''}`).join('\n');
      defaultsHtml = `
        <div class="prop-group"><label>Playlist</label><textarea data-prop-playlist rows="5" class="text-input" placeholder="Name | https://example.com/audio.mp3\nOne URL per line" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">${this.esc(playlistText)}</textarea><small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">Use one track per line as Name | URL. The player is hidden and only produces sound.</small></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="replay" ${p.replay !== false ? 'checked' : ''}> Replay playlist</label></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="shuffle" ${p.shuffle ? 'checked' : ''}> Shuffle playlist</label></div>
        <div class="prop-group"><label>Playback</label><select data-prop="trigger_mode" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="auto" ${(p.trigger_mode || 'auto') === 'auto' ? 'selected' : ''}>Start when layout loads</option><option value="button" ${p.trigger_mode === 'button' ? 'selected' : ''}>Start from a Button widget</option></select></div>
        <div class="prop-group"><label>Volume (0–1)</label><input type="number" data-prop="volume" value="${this.esc(String(p.volume == null ? 0.7 : p.volume))}" min="0" max="1" step="0.05" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Sound Priority</label><input type="number" data-prop="priority" value="${this.esc(String(p.priority == null ? 10 : p.priority))}" min="0" max="100" step="1" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
      `;
    } else if (w.type === 'countdown') {
      const countdownLayouts = this._signageLayouts().filter(l => l.id !== this.currentLayoutId);
      const countdownTargetOpts = ['<option value="">— Select layout —</option>'].concat(countdownLayouts.map(l => `<option value="${this.esc(l.id)}" ${(p.expiry_target_layout || '') === l.id ? 'selected' : ''}>${this.esc(l.interactive ? '🕹️ ' : '📐 ') + this.esc(l.name)}</option>`)).join('');
      defaultsHtml = `
        <div class="prop-group"><label>Countdown mode</label><select data-countdown-mode class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="date" ${(p.countdown_mode || 'date') === 'date' ? 'selected' : ''}>Count down to a date and time</option><option value="duration" ${p.countdown_mode === 'duration' ? 'selected' : ''}>Count down for a set duration</option></select></div><div data-countdown-date-settings style="display:${(p.countdown_mode || 'date') === 'date' ? 'block' : 'none'};"><div class="prop-group"><label>Target date</label><input type="date" data-countdown-date value="${this.esc(String(p.targetDate || '').slice(0,10))}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#303d3d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div><div class="prop-group"><label>Target time</label><input type="time" data-countdown-time value="${this.esc(String(p.targetDate || '').slice(11,16))}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div></div><div data-countdown-duration-settings style="display:${p.countdown_mode === 'duration' ? 'block' : 'none'};"><div class="prop-group"><label>Duration</label><div style="display:flex;gap:8px;"><input type="number" data-countdown-duration-value value="${this.esc(String(p.duration_value == null ? 5 : p.duration_value))}" min="1" max="999999" step="1" class="text-input" style="flex:1;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><select data-countdown-duration-unit class="select" style="flex:1;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="seconds" ${p.duration_unit === 'seconds' ? 'selected' : ''}>Seconds</option><option value="minutes" ${(p.duration_unit || 'minutes') === 'minutes' ? 'selected' : ''}>Minutes</option><option value="hours" ${p.duration_unit === 'hours' ? 'selected' : ''}>Hours</option><option value="days" ${p.duration_unit === 'days' ? 'selected' : ''}>Days</option></select></div></div></div><input type="hidden" data-prop="targetDate" value="${this.esc(String(p.targetDate || '').slice(0,16))}"><small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">The countdown starts when this layout loads.</small></div>
        <div class="prop-group"><label>Text when timer runs out</label><input data-prop="expiry_text" value="${this.esc(p.expiry_text || '')}" placeholder="Leave blank for no text" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Font size (px)</label><input type="number" data-prop="font_size" value="${this.esc(String(Math.max(8, Math.min(160, Number(p.font_size) || 48))))}" min="8" max="160" step="1" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><small class="tpl-field-help">Maximum: 160 px.</small></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="hide_on_layout" ${p.hide_on_layout ? 'checked' : ''}> Hide on live layout</label><small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">The countdown remains visible in the editor.</small></div>
        <div class="prop-group"><label>When countdown reaches zero</label><select data-prop="expiry_action" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="none" ${(p.expiry_action || 'none') === 'none' ? 'selected' : ''}>Do nothing</option><option value="submit_page" ${p.expiry_action === 'submit_page' ? 'selected' : ''}>Submit data</option><option value="page_switch" ${p.expiry_action === 'page_switch' ? 'selected' : ''}>Change layout</option></select></div>
        <div class="prop-group"><label>Target Layout</label><select data-prop="expiry_target_layout" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">${countdownTargetOpts}</select></div>
        <div class="prop-group"><label>Font Family</label><div style="display:flex;gap:6px;"><select data-prop="font_family" class="font-family-select select" data-select-id="${this.esc(w.id)}" style="flex:1;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="sans-serif" selected>Loading…</option></select><input data-prop="font_family_custom" value="${this.esc(p.font_family || p.fontFamily || '')}" placeholder="CSS font-family, e.g. Arial, Helvetica, sans-serif" class="text-input font-family-custom-input" style="${'display:none;'}flex:1;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><button type="button" data-action="browse-font" class="text-input" style="padding:6px 10px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg-elev,#212529);color:var(--text,#e6edf3);cursor:pointer;">Browse…</button></div></div>
        <div class="prop-group"><label>Text Color</label><input type="color" data-prop="color" value="${this.esc(p.color || '#ffffff')}" style="width:60px;height:32px;border-radius:6px;border:1px solid var(--border,#30363d);background:transparent;"></div>
      `;
    } else if (w.type === 'embed') {
      defaultsHtml = `
        <div class="prop-group"><label>URL</label><input data-prop="url" value="${this.esc(p.url || '')}" placeholder="https://..." class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
      `;
    } else if (w.type === 'calendar') {
      const calendarOverrides = Array.isArray(p.calendar_time_overrides) ? p.calendar_time_overrides : [];
      const overrideRows = calendarOverrides.map((item, index) => `<div data-calendar-override-row="${index}" style="display:grid;grid-template-columns:96px minmax(120px,1fr) 115px 100px auto;gap:5px;align-items:center;margin-top:6px;"><select data-calendar-override-field="match_type" data-calendar-override-index="${index}" class="select" title="How to find the source event"><option value="title" ${String(item.match_type || 'title') === 'title' ? 'selected' : ''}>Title</option><option value="uid" ${String(item.match_type || '') === 'uid' ? 'selected' : ''}>UID</option></select><input data-calendar-override-field="match_value" data-calendar-override-index="${index}" value="${this.esc(item.match_value || item.value || item.title || item.uid || '')}" placeholder="Event title or UID" class="text-input"><input type="date" data-calendar-override-field="source_date" data-calendar-override-index="${index}" value="${this.esc(item.source_date || '')}" title="Optional original event date; useful for recurring events" class="text-input"><input type="time" data-calendar-override-field="time" data-calendar-override-index="${index}" value="${this.esc(item.time || '')}" title="Corrected time" class="text-input"><button type="button" data-calendar-override-remove="${index}" class="btn btn-secondary btn-sm">Remove</button><div style="grid-column:2 / -1;display:flex;gap:5px;align-items:center;"><input type="date" data-calendar-override-field="date" data-calendar-override-index="${index}" value="${this.esc(item.date || '')}" title="Optional corrected date" class="text-input"><small style="color:#888;">Corrected date (optional; leave blank to keep the source date)</small></div></div>`).join('');
      defaultsHtml = `<div class="prop-group"><label>Events to show</label><input type="number" data-prop="max_events" value="${this.esc(String(p.max_events || 5))}" min="1" max="30" step="1" class="text-input" style="width:100%;"><small class="tpl-field-help">Leave iCal URL blank to preview US holidays in the editor.</small></div><div class="prop-group"><label>Event time format</label><select data-prop="time_format" class="select" style="width:100%;"><option value="12" ${(p.time_format || '12') === '12' ? 'selected' : ''}>12-hour (AM/PM)</option><option value="24" ${p.time_format === '24' ? 'selected' : ''}>24-hour</option></select></div><div class="prop-group"><label>iCal URL</label><input type="url" data-prop="ical_url" value="${this.esc(p.ical_url || p.ical || p.calendar_url || '')}" placeholder="https://example.com/calendar.ics" class="text-input" style="width:100%;"><small class="tpl-field-help">Optional .ics calendar source used by the player.</small></div><div class="prop-group"><label>Incorrect event time corrections</label><small class="tpl-field-help" style="display:block;margin-bottom:5px;">Match by exact event title or stable iCal UID. Add the original date when correcting one occurrence of a recurring event. Corrections are applied after the feed is read and do not change Google Calendar.</small><div data-calendar-overrides>${overrideRows || '<small style="color:#888;">No corrections configured.</small>'}</div><button type="button" id="calendar-add-override" class="btn btn-secondary btn-sm" style="margin-top:7px;">Add time correction</button></div><p style="font-size:.8rem;color:#888;">Calendar events repeat using the selected template group.</p>`;
    } else if (w.type === 'line') {
      defaultsHtml = `
        <div class="prop-group"><label>Color</label><input type="color" data-prop="color" value="${this.esc(p.color || '#ffffff')}" style="width:60px;height:32px;"></div>
      `;
    } else if (w.type === 'code' || w.type === 'qr' || w.type === 'barcode') {
      const payload = p.text || p.content || '';
      const err = window.ScreentraCodeDraw ? ScreentraCodeDraw.validateProps(p, payload, w.type) : '';
      const invert = window.ScreentraCodeDraw && ScreentraCodeDraw.invertedWarning(p, w.type);
      defaultsHtml = `
        <div class="prop-group"><label>Payload</label><input data-prop="text" value="${this.esc(payload)}" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label>Foreground</label><input type="color" data-prop="color" value="${this.esc(p.color || '#000000')}" style="width:60px;height:32px;"></div>
        <div class="prop-group"><label>Display binding</label><select data-prop="source" class="select" style="width:100%;"><option value="static" ${!p.source || p.source === 'static' ? 'selected' : ''}>Static text</option><option value="field" ${p.source === 'field' ? 'selected' : ''}>Data table field</option><option value="builtin" ${p.source === 'builtin' ? 'selected' : ''}>Built-in</option></select></div>
        <div class="prop-group"><label>Field key</label><input data-prop="field_key" value="${this.esc(p.field_key || '')}" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label>Field id</label><input data-prop="field_id" value="${this.esc(p.field_id || '')}" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label>Built-in key</label><input data-prop="builtin_key" value="${this.esc(p.builtin_key || '')}" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label>Prefix</label><input data-prop="prefix" value="${this.esc(p.prefix || '')}" class="text-input" style="width:100%;"></div>
        <div class="prop-group"><label>Suffix</label><input data-prop="suffix" value="${this.esc(p.suffix || '')}" class="text-input" style="width:100%;"></div>
        ${err ? `<p class="tpl-field-help" data-code-error style="color:#b91c1c;">${this.esc(err)}</p>` : ''}
        ${invert ? '<p class="tpl-field-help" data-code-invert-warn style="color:#b45309;">Light-on-dark QR can fail on some scanners.</p>' : ''}
      `;
    } else if (w.type === 'rectangle') {
      // Shape widget editor. Mirrors the player runtime's
      // `w.widget_type === 'rectangle'` branch (player.js around
      // line 285) — shape_mode drives both the border-radius CSS and
      // an optional clip-path; radius is the base corner radius and
      // the per-corner overrides fall back to it; opacity is 0..100;
      // line_thickness only matters for the 'line' shape mode.
      const shapeMode = ['rounded', 'rectangle'].includes(p.shape_mode) ? 'rectangle' : (p.shape_mode || 'rectangle');
      defaultsHtml = `
        <div class="prop-group"><label>Color</label><input type="color" data-prop="color" value="${this.esc(p.color || (shapeMode === 'line' ? '#000000' : '#e94560'))}" style="width:60px;height:32px;border-radius:6px;border:1px solid var(--border,#30363d);background:transparent;"></div>
        <div class="prop-group"><label>Shape Mode</label>
          <select data-prop="shape_mode" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
            <option value="rectangle" ${shapeMode === 'rectangle' ? 'selected' : ''}>Rectangle</option>
            <option value="circle" ${shapeMode === 'circle' ? 'selected' : ''}>Circle / Ellipse</option>
            <option value="pill" ${shapeMode === 'pill' ? 'selected' : ''}>Pill</option>
            <option value="line" ${shapeMode === 'line' ? 'selected' : ''}>Line / Divider</option>
            <option value="triangle" ${shapeMode === 'triangle' ? 'selected' : ''}>Triangle</option>
            <option value="diamond" ${shapeMode === 'diamond' ? 'selected' : ''}>Diamond</option>
            <option value="hexagon" ${shapeMode === 'hexagon' ? 'selected' : ''}>Hexagon</option>
            <option value="star" ${shapeMode === 'star' ? 'selected' : ''}>Star</option>
            <option value="parallelogram" ${shapeMode === 'parallelogram' ? 'selected' : ''}>Parallelogram</option>
            <option value="arrow" ${shapeMode === 'arrow' ? 'selected' : ''}>Arrow</option>
            <option value="plus" ${shapeMode === 'plus' ? 'selected' : ''}>Plus</option>
            <option value="minus" ${shapeMode === 'minus' ? 'selected' : ''}>Minus</option>
            <option value="x" ${shapeMode === 'x' ? 'selected' : ''}>X</option>
          </select>
        </div>
        <div class="prop-group"><label>Corner Radius (px)</label><input type="number" data-prop="radius" value="${this.esc(String(p.radius == null ? 0 : p.radius))}" min="0" max="999" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Per-corner radius (px)</label><div style="display:grid;grid-template-columns:1fr 1fr;gap:6px;"><label style="font-size:.8em;">Top left<input type="number" data-prop="radius_tl" value="${this.esc(String(p.radius_tl == null ? (p.radius == null ? 0 : p.radius) : p.radius_tl))}" min="0" max="999" class="text-input" style="width:100%;padding:6px;"></label><label style="font-size:.8em;">Top right<input type="number" data-prop="radius_tr" value="${this.esc(String(p.radius_tr == null ? (p.radius == null ? 0 : p.radius) : p.radius_tr))}" min="0" max="999" class="text-input" style="width:100%;padding:6px;"></label><label style="font-size:.8em;">Bottom right<input type="number" data-prop="radius_br" value="${this.esc(String(p.radius_br == null ? (p.radius == null ? 0 : p.radius) : p.radius_br))}" min="0" max="999" class="text-input" style="width:100%;padding:6px;"></label><label style="font-size:.8em;">Bottom left<input type="number" data-prop="radius_bl" value="${this.esc(String(p.radius_bl == null ? (p.radius == null ? 0 : p.radius) : p.radius_bl))}" min="0" max="999" class="text-input" style="width:100%;padding:6px;"></label></div><small class="tpl-field-help">Changing Corner Radius sets all four corners to the same value.</small></div>
        <div class="prop-group"><label>Opacity (%)</label><input type="number" data-prop="opacity" value="${this.esc(String(p.opacity == null ? 100 : p.opacity))}" min="0" max="100" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Line Thickness (px, line mode only)</label><input type="number" data-prop="line_thickness" value="${this.esc(String(p.line_thickness == null ? 6 : p.line_thickness))}" min="1" max="100" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Line orientation</label><select data-prop="line_orientation" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="horizontal" ${(p.line_orientation || 'horizontal') === 'horizontal' ? 'selected' : ''}>Horizontal</option><option value="vertical" ${p.line_orientation === 'vertical' ? 'selected' : ''}>Vertical</option></select></div>
      `;
    } else if (w.type === 'button') {
      // Build the layout-target dropdown from this.layouts (every layout
      // except the one this button lives on, since buttons shouldn't point
      // at their own layout).
      const otherLayouts = this._signageLayouts().filter(l => l.id !== this.currentLayoutId);
      const soundWidgets = (this.currentLayout?.widgets || []).filter(x => x.type === 'sound' || x.widget_type === 'sound');
      const targetOpts = ['<option value="">— No layout switch —</option>'].concat(otherLayouts.map(l => {
        const sel = (p.targetPageId || '') === l.id ? ' selected' : '';
        return `<option value="${this.esc(l.id)}"${sel}>${this.esc(l.interactive ? '🕹️ ' : '📐 ') + this.esc(l.name)}</option>`;
      })).join('');
      appearanceHtml = `<div class="prop-group"><label>Opacity (%)<input type="number" data-prop="opacity" value="${this._buttonOpacityPercent(p.opacity)}" min="0" max="100" step="1" class="text-input" style="width:100%;padding:6px;"></label><small class="tpl-field-help">At 0%, the button is invisible but still responds to taps.</small></div>`;
      defaultsHtml = `
        <div class="prop-group"><label>Label</label><input data-prop="label" value="${this.esc(p.label || 'Button')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Action</label>
          <select data-prop="action" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
            <option value="page_switch" ${(p.action || 'page_switch') === 'page_switch' ? 'selected' : ''}>Switch to another layout</option>
            <option value="submit_page" ${p.action === 'submit_page' ? 'selected' : ''}>Submit form values</option>
            <option value="play_sound" ${p.action === 'play_sound' ? 'selected' : ''}>Play sound</option>
            <option value="print_label" ${p.action === 'print_label' ? 'selected' : ''}>Print label</option>
          </select>
        </div>
        <div class="prop-group" data-print-label-fields ${p.action === 'print_label' ? '' : 'hidden'}>
          <label>Label template</label>
          <select data-prop="print_template_id" class="select" data-print-template-select style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
            <option value="">— Choose a label template —</option>
            ${p.print_template_id ? `<option value="${this.esc(p.print_template_id)}" selected>${this.esc(p.print_template_id)}</option>` : ''}
          </select>
          <small class="tpl-field-help" data-print-template-warn style="display:block;margin-top:.35rem;color:#888;">Prints the record currently on this page. Static labels can print with no record.</small>
        </div>
        <div class="prop-group" data-print-label-fields ${p.action === 'print_label' ? '' : 'hidden'}>
          <label>Printer</label>
          <select data-prop="print_target" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
            <option value="same_client" ${(p.print_target || 'same_client') === 'same_client' ? 'selected' : ''}>This kiosk's printer</option>
            <option value="printer" ${p.print_target === 'printer' ? 'selected' : ''}>A specific printer</option>
          </select>
        </div>
        <div class="prop-group" data-print-label-fields ${p.action === 'print_label' && p.print_target === 'printer' ? '' : 'hidden'}>
          <label>Specific printer</label>
          <select data-prop="print_printer_id" class="select" data-print-printer-select style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
            <option value="">— Choose a printer —</option>
            ${p.print_printer_id ? `<option value="${this.esc(p.print_printer_id)}" selected>${this.esc(p.print_printer_id)}</option>` : ''}
          </select>
        </div>
        <div class="prop-group" data-print-label-fields ${p.action === 'print_label' ? '' : 'hidden'}>
          <label>Copies</label>
          <input type="number" data-prop="print_copies" min="1" max="5" value="${this.esc(String(Math.max(1, Math.min(5, Number(p.print_copies) || 1))))}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
        </div>
        <div class="prop-group"><label>Target Layout</label>
          <select data-prop="targetPageId" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
            ${targetOpts}
          </select>
          <small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">When the user taps the button, the player switches to this layout (using the cached set — works offline for a few seconds).</small>
        </div>
        <div class="prop-group"><label>Sound Widget</label>
          <select data-prop="targetSoundWidgetId" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
            <option value="">— Select sound widget —</option>
            ${soundWidgets.map(sw => `<option value="${this.esc(sw.id)}" ${(p.targetSoundWidgetId || '') === sw.id ? 'selected' : ''}>${this.esc((sw.props && sw.props.label) || sw.id)}</option>`).join('')}
          </select>
          <small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">Used when the button action is Play sound.</small>
        </div>
        <div class="prop-group"><label>Font size (px)</label><input type="number" data-prop="fontSize" value="${this.esc(String(p.fontSize || 28))}" min="8" max="200" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        ${this._fitTextControl(p)}
        <div class="prop-group"><label>Look</label>
          <select data-prop="appearance" data-button-appearance class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
            <option value="color" ${p.appearance === 'image' ? '' : 'selected'}>Custom color</option>
            <option value="image" ${p.appearance === 'image' ? 'selected' : ''}>Image</option>
          </select>
          <small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">Choose a color or an image. The label stays the button’s name.</small>
        </div>
        <div data-button-color ${p.appearance === 'image' ? 'hidden' : ''}>
          <div class="prop-group"><label>Background</label><input type="color" data-prop="background" value="${this.esc(/^#[0-9a-f]{6}$/i.test(String(p.background || '')) ? p.background : '#2563eb')}" style="width:100%;height:36px;"></div>
          <div class="prop-group"><label><input type="checkbox" data-prop="text_color_auto" ${p.text_color_auto !== false && !p.text_color ? 'checked' : ''}> Auto text color</label></div>
          <div class="prop-group"><label>Text color</label><input type="color" data-prop="text_color" value="${this.esc(/^#[0-9a-f]{6}$/i.test(String(p.text_color || '')) ? p.text_color : '#ffffff')}" style="width:100%;height:36px;"></div>
        </div>
        <div data-button-image ${p.appearance === 'image' ? '' : 'hidden'}>
          <div class="prop-group"><label>Button image</label>
            <div style="display:flex;gap:.4rem;flex-wrap:wrap;">
              <button type="button" class="btn btn-secondary btn-sm" data-action="browse-button-image">Choose or upload…</button>
              <button type="button" class="btn btn-secondary btn-sm" data-action="clear-button-image">Clear</button>
            </div>
            <small class="tpl-field-help" style="display:block;margin-top:.35rem;color:#888;">${p.image_url ? this.esc(p.image_url) : 'No image yet. The library is the same one used by image widgets.'}</small>
          </div>
          <small class="tpl-field-help" style="display:block;color:#888;">The label above stays the button name when the image is shown.</small>
        </div>
      `;
    } else if (w.type === 'dropdown') {
      defaultsHtml = `
        <div class="prop-group"><label>Label</label><input data-prop="label" value="${this.esc(p.label || 'Drop-down')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
      `;
    } else if (w.type === 'checkbox') {
      defaultsHtml = `
        <div class="prop-group"><label>Label</label><input data-prop="label" value="${this.esc(p.label || 'I agree')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="checked" ${p.checked ? 'checked' : ''}> Checked by default</label></div>
        ${this._choiceAppearanceFields(p, 'checkbox', false)}
      `;
    } else if (w.type === 'checkbox-list') {
      const optionsVal = Array.isArray(p.options) ? p.options.join('\n') : (p.options || '');
      defaultsHtml = `
        <div class="prop-group"><label>Label</label><input data-prop="label" value="${this.esc(p.label || 'Select items')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Options (one per line)</label><textarea data-prop-options rows="4" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">${this.esc(optionsVal)}</textarea></div>
        <div class="prop-group"><label>Checked by default (one per line)</label><textarea data-prop-checked rows="3" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">${this.esc(Array.isArray(p.checkedValues) ? p.checkedValues.join('\n') : '')}</textarea></div>
        ${this._choiceAppearanceFields(p, 'checkbox', true)}
      `;
    } else if (w.type === 'radio') {
      const optionsVal = Array.isArray(p.options) ? p.options.join('\n') : (p.options || '');
      defaultsHtml = `
        <div class="prop-group"><label>Label</label><input data-prop="label" value="${this.esc(p.label || 'Pick one')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Options (one per line)</label><textarea data-prop-options rows="4" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">${this.esc(optionsVal)}</textarea></div>
        <div class="prop-group"><label>Default selected</label><input data-prop="selected" value="${this.esc(p.selected || '')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        ${this._choiceAppearanceFields(p, 'radio', true)}
      `;
    } else if (w.type === 'textbox') {
      defaultsHtml = `
        <div class="prop-group"><label>Label</label><input data-prop="label" value="${this.esc(p.label || 'Text Input')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Placeholder</label><input data-prop="placeholder" value="${this.esc(p.placeholder || '')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        ${this._fitTextControl(p)}
        <div class="prop-group"><label>Default value</label><input data-prop="value" value="${this.esc(p.value || '')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="multiline" ${p.multiline ? 'checked' : ''}> Multi-line</label></div>
        <div class="prop-group"><label><input type="checkbox" data-prop="scan_mode" ${p.scan_mode ? 'checked' : ''}> Scan mode</label><small class="tpl-field-help" style="display:block;color:#888;">A barcode or asset-tag scanner types here. The on-screen keyboard stays hidden, the box keeps focus, and Enter looks the device up instead of submitting the form.</small></div>
        ${((this.currentLayout && this.currentLayout.widgets) || []).filter((x) => this._isLegacyCheckin(x) && x.props && x.props.scan_widget_id === w.id).map((x) => `<div class="prop-group"><button type="button" class="btn btn-secondary btn-sm" data-goto-widget="${this.esc(x.id)}">Used by check-in lookup${x.props.label ? ': ' + this.esc(x.props.label) : ''}</button></div>`).join('')}
        ${((this.currentLayout && this.currentLayout.widgets) || []).filter((x) => this._isFieldLookup(x) && x.props && (x.props.source_widget_id === w.id || x.props.scan_widget_id === w.id)).map((x) => `<div class="prop-group"><button type="button" class="btn btn-secondary btn-sm" data-goto-widget="${this.esc(x.id)}">Used by field lookup${x.props.label ? ': ' + this.esc(x.props.label) : ''}</button></div>`).join('')}
      `;
    } else if (w.type === 'directory-person') {
      defaultsHtml = `
        <div class="prop-group"><label>Label</label><input data-prop="label" value="${this.esc(p.label || 'Name')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Placeholder</label><input data-prop="placeholder" value="${this.esc(p.placeholder || 'Type a name')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        ${this._fitTextControl(p)}
        <div class="prop-group"><label><input type="checkbox" data-prop="scan_mode" ${p.scan_mode ? 'checked' : ''}> Scan mode</label><small class="tpl-field-help" style="display:block;color:#888;">A barcode or asset-tag scanner types here. The on-screen keyboard stays hidden, the box keeps focus, and Enter looks the device up instead of submitting the form.</small></div>
      `;
    } else if (w.type === 'checkin-lookup' || w.type === 'field-lookup') {
      // Table and column mapping lives on the Data tab; the Widget Data section
      // only shows a summary so these controls are not duplicated in Content.
      defaultsHtml = '';
    } else if (w.type === 'scanner-input') {
      defaultsHtml = `
        <div class="prop-group"><label>Label</label><input data-prop="label" value="${this.esc(p.label || 'Scan')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Placeholder</label><input data-prop="placeholder" value="${this.esc(p.placeholder || '')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Scan ends with</label>
          <select data-prop="terminator" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
            <option value="both" ${(p.terminator || 'both') === 'both' ? 'selected' : ''}>Enter or Tab</option>
            <option value="enter" ${p.terminator === 'enter' ? 'selected' : ''}>Enter only</option>
            <option value="tab" ${p.terminator === 'tab' ? 'selected' : ''}>Tab only</option>
          </select>
          <small class="tpl-field-help" style="display:block;color:#888;">Most scanners send Enter or Tab after the code. Tab does not move focus to another widget.</small>
        </div>
      `;
    } else if (w.type === 'data-table-display') {
      // Table, columns, and filter are database settings and belong in Data.
      // Colors, opacity, type size, and font are edited here so both Data-table
      // widgets share the same native inspector controls.
      const sheet = this._sheetDefaults(p);
      const picker = (key) => this._sheetPickerColor(p[key], sheet[key]);
      const opacity = Math.round(this._sheetOpacity(p.opacity) * 100);
      defaultsHtml = `
        <div class="prop-group"><label>Text color</label><input type="color" data-prop="color" value="${picker('color')}" style="width:60px;height:32px;border-radius:6px;border:1px solid var(--border,#30363d);background:transparent;"></div>
        <div class="prop-group"><label>Font size (px)</label><input type="number" data-prop="font_size" value="${this.esc(p.font_size == null || p.font_size === '' ? '' : String(p.font_size))}" min="8" max="72" placeholder="Auto" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><small class="tpl-field-help" style="display:block;color:#888;">Leave blank to scale with the widget.</small></div>
      `;
      appearanceHtml = `
        <div class="prop-group"><label>Background color</label><input type="color" data-prop="background" value="${picker('background')}" style="width:60px;height:32px;border-radius:6px;border:1px solid var(--border,#30363d);background:transparent;"></div>
        <div class="prop-group"><label>Header background</label><input type="color" data-prop="header_background" value="${picker('header_background')}" style="width:60px;height:32px;border-radius:6px;border:1px solid var(--border,#30363d);background:transparent;"></div>
        <div class="prop-group"><label>Header text color</label><input type="color" data-prop="header_color" value="${picker('header_color')}" style="width:60px;height:32px;border-radius:6px;border:1px solid var(--border,#30363d);background:transparent;"></div>
        <div class="prop-group"><label>Alternating row color</label><input type="color" data-prop="zebra_color" value="${picker('zebra_color')}" style="width:60px;height:32px;border-radius:6px;border:1px solid var(--border,#30363d);background:transparent;"></div>
        <div class="prop-group"><label>Gridline color</label><input type="color" data-prop="border_color" value="${picker('border_color')}" style="width:60px;height:32px;border-radius:6px;border:1px solid var(--border,#30363d);background:transparent;"></div>
        <div class="prop-group"><label>Opacity (%)</label><input type="number" data-prop="opacity" value="${this.esc(String(opacity))}" min="0" max="100" step="1" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
      `;
    } else if (w.type === 'keyboard') {
      defaultsHtml = `
        <div class="prop-group"><label>Label</label><input data-prop="label" value="${this.esc(p.label || 'Keyboard')}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
        <div class="prop-group"><label>Keys</label>
          <select data-prop="mode" class="select" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">
            <option value="full" ${(p.mode || 'full') === 'full' ? 'selected' : ''}>Letters</option>
            <option value="number" ${p.mode === 'number' ? 'selected' : ''}>Number pad</option>
            <option value="full_keyboard" ${p.mode === 'full_keyboard' ? 'selected' : ''}>Letters and symbols</option>
          </select>
        </div>
        <p class="tpl-field-help" style="color:#888;margin:.25rem 0 0;">Slide, colors, and the Keyboard open preview are in Behavior on this widget, and also under the Layout tab.</p>
      `;
    }
    // Preset metadata is normalized to lowercase when it is fetched. Layouts
    // created by older editor versions can still carry a capitalized or
    // widget_type-only value, so normalize the lookup key as well. Without
    // this, Calendar widgets render correctly but their template selector is
    // silently omitted because the cache is indexed by "calendar".
    const rawPresetType = String(w.type || w.widget_type || '').trim().toLowerCase();
    const presetType = rawPresetType === 'embed' || rawPresetType === 'webpage' ? 'webpage' : rawPresetType;
    const rssEmbed = presetType === 'webpage' && window.ElementRegistry && ElementRegistry.isRssWebType && ElementRegistry.isRssWebType(p.web_type);
    const presets = ((this.presetCache || {})[presetType] || []).filter((preset) => {
      if (presetType !== 'webpage') return true;
      let presetProps = {};
      try { presetProps = typeof preset.props_json === 'string' ? JSON.parse(preset.props_json) : (preset.props_json || preset.props || {}); } catch (_) { presetProps = {}; }
      const presetRss = window.ElementRegistry && ElementRegistry.isRssWebType && ElementRegistry.isRssWebType(presetProps.web_type || preset.web_type);
      return rssEmbed ? presetRss : !presetRss;
    });
    const noPresetLabel = w.type === 'weather' ? 'No template preset (uses Weather Simple Rows)' : 'No template preset';
    const presetOptions = [`<option value="">${this.esc(noPresetLabel)}</option>`].concat(
      presets.map(preset => `<option value="${this.esc(preset.id)}" ${p.preset === preset.id ? 'selected' : ''}>${this.esc(preset.name)}${preset.is_builtin ? ' · built-in' : ''}</option>`)
    ).join('');
    const presetHtml = presets.length ? `<details class="tpl-prop-section" open><summary><span>Widget Template</span><small>Reusable template</small></summary><div class="tpl-prop-section-body"><div class="prop-group"><label>Preset</label><select id="widget-preset-select" class="select" style="width:100%;">${presetOptions}</select><small class="tpl-field-help">Choose a template for this widget. Template repeat groups and their layout are applied here.</small></div></div></details>` : '';
    const fontCapableTypes = ['clock', 'date', 'datetime', 'weather', 'traffic', 'countdown', 'calendar', 'button', 'dropdown', 'checkbox', 'checkbox-list', 'radio', 'textbox', 'keyboard', 'data-table-display'];
    if (w.type === 'embed' && window.ElementRegistry && ElementRegistry.isRssWebType && ElementRegistry.isRssWebType(p.web_type)) fontCapableTypes.push('embed');
    if (fontCapableTypes.includes(w.type) && !defaultsHtml.includes('data-prop="font_family"')) {
      defaultsHtml += `<div class="prop-group"><label>Font Family</label><div style="display:flex;gap:6px;"><select data-prop="font_family" class="font-family-select select" data-select-id="${this.esc(w.id)}" style="flex:1;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><option value="sans-serif" selected>Loading…</option></select><input data-prop="font_family_custom" value="${this.esc(p.font_family || p.fontFamily || '')}" placeholder="CSS font-family, e.g. Arial, Helvetica, sans-serif" class="text-input font-family-custom-input" style="${'display:none;'}flex:1;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><button type="button" data-action="browse-font" class="text-input" style="padding:6px 10px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg-elev,#21262d);color:var(--text,#e6edf3);cursor:pointer;">Browse…</button></div></div>`;
    }
    // Top toolbar for the selected widget: Duplicate + Delete. Delete is
    // immediate (no confirm) per the editor UI; Duplicate offsets by +2
    // in both axes so the copy is visibly distinct from the source.
    const wTypeLabel = w.type === 'data-table-display' ? 'Data table' : (this.getWidgetLabel ? this.getWidgetLabel(w.type) : w.type);
    const geom = this._isCodeWidget(w) ? Object.assign({}, this.displayBox(w), this._fitCodeBox(this.displayBox(w), w)) : this.displayBox(w);
    const openHide = this._keyboardEditingOpen()
      ? `<div class="prop-group"><label style="display:flex;align-items:center;gap:.5rem;cursor:pointer;"><input type="checkbox" data-open-hidden ${geom.hidden ? 'checked' : ''}> <span>Hide while the keyboard is open</span></label><small class="tpl-field-help" style="display:block;color:#888;">This applies only to the keyboard-open arrangement. The closed layout is unchanged.</small></div>`
      : '';
    const positionHtml = `
          <div class="prop-row" style="display:flex;gap:8px;">
            <div class="prop-group" style="flex:1;"><label>X %</label><input type="number" data-field="x" value="${geom.x.toFixed(1)}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
            <div class="prop-group" style="flex:1;"><label>Y %</label><input type="number" data-field="y" value="${geom.y.toFixed(1)}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
          </div>
          <div class="prop-row" style="display:flex;gap:8px;">
            <div class="prop-group" style="flex:1;"><label>W %</label><input type="number" data-field="w" value="${geom.w.toFixed(1)}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
            <div class="prop-group" style="flex:1;"><label>H %</label><input type="number" data-field="h" value="${geom.h.toFixed(1)}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
          </div>
          <div class="prop-group"><label>Z index</label><input type="number" min="0" step="1" data-field="z" value="${Math.max(0, Number(w.z ?? 0))}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>
          <div class="prop-group"><label>Rotation (degrees)</label><input type="number" min="-180" max="180" step="1" data-prop="rotation" value="${rotation}" class="text-input" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"><small class="tpl-field-help">Rotate this widget around its center. Range: −180° to 180°.</small></div>
          ${openHide}`;
    const schema = window.InspectorSchema;
    const extras = schema ? schema.extras(w) : {};
    const addonHtml = schema && String(w.type || '').startsWith('addon:') ? schema.addonFields(this, w) : '';
    const sections = schema ? schema.shell({
      content: defaultsHtml + (extras.content || '') + addonHtml,
      data: '<div id="ix-data-slot"></div>' + (w.type === 'data-table-display' ? this._dataTableDisplayHtml(w) : '') + (this._isFieldLookup(w) ? this._fieldLookupHtml(w) : '') + (this._isLegacyCheckin(w) ? '' : '') + (extras.data || ''),
      behavior: extras.behavior || '',
      appearance: appearanceHtml + (extras.appearance || ''),
      text: extras.text || '',
      border: extras.border || '',
      position: positionHtml,
      advanced: presetHtml + `<div class="prop-group"><label>Widget id</label><input class="text-input" value="${this.esc(w.id || '')}" readonly style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div>`,
    }) : `${defaultsHtml}${appearanceHtml}<div id="ix-data-slot"></div>${w.type === 'data-table-display' ? this._dataTableDisplayHtml(w) : ''}${this._isFieldLookup(w) ? this._fieldLookupHtml(w) : ''}${positionHtml}`;
    E.props.insertAdjacentHTML('beforeend', `
      <div class="tpl-widget-actions" style="display:flex;gap:.5rem;margin:0 0 .75rem 0;">
        <button type="button" id="btn-duplicate-widget" class="btn btn-secondary" style="flex:1;">\u2398 Duplicate</button>
        <button type="button" id="btn-delete-widget" class="btn btn-danger" style="flex:1;">\u2398 Delete</button>
      </div>
      <div style="font-size:.75rem;color:var(--text-dim);margin:0 0 .5rem 0;">Selected: <strong style="color:var(--text);">${this.esc(wTypeLabel)}</strong></div>
      ${sections}
    `);
    if (schema) {
      schema.organize(E.props, w);
      schema.decorate(E.props, this, w);
    }
    // Wire the widget-actions toolbar (Duplicate / Delete).
    const btnDup = E.props.querySelector('#btn-duplicate-widget');
    if (btnDup) btnDup.onclick = () => this.duplicateSelectedWidget();
    const btnDel = E.props.querySelector('#btn-delete-widget');
    if (btnDel) btnDel.onclick = () => this.deleteSelectedWidget();
    const presetSelect = E.props.querySelector('#widget-preset-select');
    if (presetSelect) presetSelect.onchange = () => {
      const live = (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
      live.props = live.props || {};
      const keepCounts = { shown_days: live.props.shown_days, max_events: live.props.max_events };
      if (!presetSelect.value) {
        if (live.type === 'weather') {
          const defaultPreset = presets.find(item => item.is_builtin) || presets.find(item => item.name === 'Weather Simple Rows');
          let defaultProps = {};
          try { defaultProps = typeof defaultPreset?.props_json === 'string' ? JSON.parse(defaultPreset.props_json) : (defaultPreset?.props_json || {}); } catch (_) { defaultProps = {}; }
          live.props = Object.assign({}, live.props, defaultProps, { preset: defaultPreset?.id || live.props.preset });
          if (keepCounts.shown_days != null) live.props.shown_days = keepCounts.shown_days;
          if (live.props.shown_days == null) live.props.shown_days = 4;
        } else {
          delete live.props.preset;
          delete live.props.template_elements;
          delete live.props.template_width;
          delete live.props.template_height;
          delete live.props.snap_grid;
        }
      } else {
        const preset = presets.find(item => item.id === presetSelect.value);
        let presetProps = {};
        try { presetProps = typeof preset?.props_json === 'string' ? JSON.parse(preset.props_json) : (preset?.props_json || {}); } catch (_) { presetProps = {}; }
        live.props = Object.assign({}, live.props, presetProps, { preset: presetSelect.value });
        if (keepCounts.shown_days != null) live.props.shown_days = keepCounts.shown_days;
        if (keepCounts.max_events != null) live.props.max_events = keepCounts.max_events;
        if (live.type === 'weather' && live.props.shown_days == null) live.props.shown_days = 4;
      }
      this.selectedWidget = live;
      this.saveCurrent();
      this.renderCanvas();
      this.renderProps();
    };
    const locationLookup = E.props.querySelector('#weather-location-lookup');
    const locationSearch = E.props.querySelector('#weather-location-search');
    const locationResults = E.props.querySelector('#weather-location-results');
    const locationStatus = E.props.querySelector('#weather-location-status');
    let locationMatches = [];
    if (locationLookup && locationSearch && locationResults) {
      locationLookup.onclick = async () => {
        const query = locationSearch.value.trim();
        if (!query) { if (locationStatus) locationStatus.textContent = 'Enter a city or place first.'; return; }
        locationLookup.disabled = true;
        if (locationStatus) locationStatus.textContent = 'Searching…';
        try {
          const response = await fetch('/api/addons/screentra.weather/public/lookup?q=' + encodeURIComponent(query.slice(0, 100)) + '&count=5');
          if (!response.ok) throw new Error('Lookup failed');
          const data = ((await readEditorJsonBounded(response)) || {}).payload || {};
          locationMatches = Array.isArray(data.results) ? data.results : [];
          locationResults.innerHTML = '<option value="">Select a location</option>' + locationMatches.map((place, index) => {
            const label = [place.name, place.admin1, place.country].filter(Boolean).join(', ');
            return `<option value="${index}">${this.esc(label)}</option>`;
          }).join('');
          locationResults.style.display = locationMatches.length ? '' : 'none';
          if (locationStatus) locationStatus.textContent = locationMatches.length ? 'Select the matching location.' : 'No locations found.';
        } catch (error) {
          if (locationStatus) locationStatus.textContent = 'Location lookup failed. Check the connection and try again.';
        } finally { locationLookup.disabled = false; }
      };
      locationResults.onchange = () => {
        const place = locationMatches[Number(locationResults.value)];
        if (!place) return;
        const live = (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
        const label = [place.name, place.admin1, place.country].filter(Boolean).join(', ');
        live.props.city = label;
        live.props.location = label;
        live.props.lat = Number(place.latitude);
        live.props.lon = Number(place.longitude);
        this.selectedWidget = live;
        this.saveCurrent();
        this.renderCanvas();
        this.renderProps();
      };
    }
    const trafficLookup = E.props.querySelector('#traffic-area-lookup');
    const trafficSearch = E.props.querySelector('#traffic-area-search');
    const trafficResults = E.props.querySelector('#traffic-area-results');
    const trafficStatus = E.props.querySelector('#traffic-area-status');
    let trafficMatches = [];
    if (trafficLookup && trafficSearch && trafficResults) {
      trafficLookup.onclick = async () => {
        const query = trafficSearch.value.trim();
        if (!query) { if (trafficStatus) trafficStatus.textContent = 'Enter an area first.'; return; }
        trafficLookup.disabled = true;
        if (trafficStatus) trafficStatus.textContent = 'Searching…';
        try {
          const response = await fetch('/api/addons/screentra.weather/public/lookup?q=' + encodeURIComponent(query.slice(0, 100)) + '&count=5');
          if (!response.ok) throw new Error('Lookup failed');
          const data = ((await readEditorJsonBounded(response)) || {}).payload || {};
          trafficMatches = Array.isArray(data.results) ? data.results : [];
          trafficResults.innerHTML = '<option value="">Select an area</option>' + trafficMatches.map((place, index) => {
            const label = [place.name, place.admin1, place.country].filter(Boolean).join(', ');
            return `<option value="${index}">${this.esc(label)}</option>`;
          }).join('');
          trafficResults.style.display = trafficMatches.length ? '' : 'none';
          if (trafficStatus) trafficStatus.textContent = trafficMatches.length ? 'Select the matching area.' : 'No areas found.';
        } catch (_) {
          if (trafficStatus) trafficStatus.textContent = 'Area lookup failed. Check the connection and try again.';
        } finally { trafficLookup.disabled = false; }
      };
      trafficResults.onchange = () => {
        const place = trafficMatches[Number(trafficResults.value)];
        if (!place) return;
        const live = (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
        live.props.area_label = [place.name, place.admin1, place.country].filter(Boolean).join(', ');
        live.props.lat = Number(place.latitude);
        live.props.lon = Number(place.longitude);
        this.selectedWidget = live;
        this.saveCurrent();
        this.renderCanvas();
        this.renderProps();
      };
    }
    const closureManager = E.props.querySelector('#traffic-closure-manager');
    const closureManagerStatus = E.props.querySelector('#traffic-closure-manager-status');
    const closureManagerList = E.props.querySelector('#traffic-closure-manager-list');
    if (closureManager && closureManagerStatus && closureManagerList) {
      closureManager.onclick = async () => {
        const live = (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
        const p = live.props || {};
        if (!Number(p.lat) || !Number(p.lon)) {
          closureManagerStatus.textContent = 'Choose a traffic area first.';
          return;
        }
        closureManager.disabled = true;
        closureManagerStatus.textContent = 'Checking the live traffic feed…';
        try {
          const url = '/api/addons/screentra.traffic/public/events?lat=' + encodeURIComponent(Number(p.lat)) + '&lon=' + encodeURIComponent(Number(p.lon)) + '&radius_miles=' + encodeURIComponent(Math.min(100, Math.max(1, Number(p.radius_miles) || 25)));
          const response = await fetch(url, { cache: 'no-store' });
          if (!response.ok) throw new Error('Traffic request failed');
          const data = ((await readEditorJsonBounded(response)) || {}).payload || {};
          if (data.available === false || data.configured === false) {
            closureManagerList.innerHTML = '';
            closureManagerStatus.textContent = data.message || 'Traffic feed is unavailable.';
            return;
          }
          const closures = (Array.isArray(data.events) ? data.events : []).filter(event => typeof window.ripleyTrafficIsClosure === 'function' ? window.ripleyTrafficIsClosure(event) : event.category === 'closure');
          const existing = Array.isArray(p.blocked_closures) ? p.blocked_closures : [];
          const activeKeys = new Set(closures.map(event => typeof window.ripleyTrafficEventKey === 'function' ? window.ripleyTrafficEventKey(event) : String(event.id || '')));
          const pruned = existing.filter(record => activeKeys.has(String(record.key || '')));
          if (pruned.length !== existing.length) {
            p.blocked_closures = pruned;
            this.selectedWidget = live;
            this.saveCurrent();
          }
          if (!closures.length) {
            closureManagerList.innerHTML = '<div style="font-size:.82rem;color:#888;">No active road closures are being reported.</div>';
            closureManagerStatus.textContent = 'The feed is current; previously blocked closures were cleared if they reopened.';
            return;
          }
          closureManagerList.innerHTML = closures.map((event, index) => {
            const key = typeof window.ripleyTrafficEventKey === 'function' ? window.ripleyTrafficEventKey(event) : String(event.id || index);
            const label = [event.road || 'Road closure', event.direction || '', event.description || ''].filter(Boolean).join(' · ');
            const checked = pruned.some(record => String(record.key || '') === key) ? ' checked' : '';
            return `<label style="display:flex;align-items:flex-start;gap:.45rem;padding:.4rem .5rem;border:1px solid var(--border,#30363d);border-radius:6px;background:rgba(255,255,255,.03);font-size:.82rem;"><input type="checkbox" data-traffic-block-key="${this.esc(key)}"${checked} style="margin-top:.15rem;"><span>${this.esc(label)}</span></label>`;
          }).join('') + '<button type="button" id="traffic-closure-save-blocks" class="btn btn-primary btn-sm" style="align-self:flex-start;margin-top:.25rem;">Save blocked closures</button>';
          closureManagerStatus.textContent = `${closures.length} active road closure${closures.length === 1 ? '' : 's'} found.`;
          const saveBlocks = closureManagerList.querySelector('#traffic-closure-save-blocks');
          if (saveBlocks) saveBlocks.onclick = () => {
            const selectedKeys = new Set(Array.from(closureManagerList.querySelectorAll('[data-traffic-block-key]:checked')).map(input => input.dataset.trafficBlockKey));
            live.props.manual_closure_blocking = true;
            live.props.blocked_closures = closures.filter(event => {
              const key = typeof window.ripleyTrafficEventKey === 'function' ? window.ripleyTrafficEventKey(event) : String(event.id || '');
              return selectedKeys.has(key);
            }).map(event => ({
              key: typeof window.ripleyTrafficEventKey === 'function' ? window.ripleyTrafficEventKey(event) : String(event.id || ''),
              id: event.id || '', category: event.category || 'closure', road: event.road || '', direction: event.direction || '', description: event.description || '', latitude: event.latitude, longitude: event.longitude
            }));
            this.selectedWidget = live;
            this.saveCurrent();
            closureManagerStatus.textContent = `${live.props.blocked_closures.length} closure${live.props.blocked_closures.length === 1 ? '' : 's'} blocked. The block clears automatically when the feed reports the road open.`;
            this.renderCanvas();
          };
        } catch (error) {
          closureManagerList.innerHTML = '';
          closureManagerStatus.textContent = 'Traffic feed check failed. Try again later.';
        } finally { closureManager.disabled = false; }
      };
    }
    const calendarAddOverride = E.props.querySelector('#calendar-add-override');
    const calendarOverrideRows = E.props.querySelectorAll('[data-calendar-override-field]');
    const calendarOverrideRemove = E.props.querySelectorAll('[data-calendar-override-remove]');
    const liveCalendar = () => {
      const live = (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
      live.props = live.props || {};
      if (!Array.isArray(live.props.calendar_time_overrides)) live.props.calendar_time_overrides = [];
      return live;
    };
    if (calendarAddOverride) calendarAddOverride.onclick = () => {
      const live = liveCalendar();
      live.props.calendar_time_overrides.push({ match_type: 'title', match_value: '', source_date: '', date: '', time: '' });
      this.selectedWidget = live;
      this.saveCurrent();
      this.renderProps();
    };
    calendarOverrideRows.forEach(input => {
      input.oninput = input.onchange = () => {
        const live = liveCalendar();
        const index = Number(input.dataset.calendarOverrideIndex);
        const field = input.dataset.calendarOverrideField;
        const item = live.props.calendar_time_overrides[index];
        if (!item || !field) return;
        item[field] = String(input.value || '');
        this.selectedWidget = live;
        this.saveCurrent();
        this.renderCanvas();
      };
    });
    calendarOverrideRemove.forEach(button => {
      button.onclick = () => {
        const live = liveCalendar();
        const index = Number(button.dataset.calendarOverrideRemove);
        live.props.calendar_time_overrides.splice(index, 1);
        this.selectedWidget = live;
        this.saveCurrent();
        this.renderProps();
        this.renderCanvas();
      };
    });
    E.props.querySelectorAll('[data-prop]').forEach(i => {
      i.oninput = i.onchange = (event) => {
        const k = i.dataset.prop;
        // Re-resolve `w` from the live layout each event so prop edits
        // keep hitting the object the canvas is actually rendering, even
        // if a previous save round-trip swapped the array contents.
        const live = (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
        const choiceType = live.type || live.widget_type;
        const choiceStyles = choiceType === 'radio'
          ? { ring: 1, tile: 1, toggle: 1, image: 1 }
          : { rounded: 1, circle: 1, toggle: 1, tile: 1, mark: 1, image: 1 };
        if (k === 'control_size_mode') {
          if (i.value === 'custom') {
            const range = this.el.props.querySelector('[data-prop="control_size"]');
            const n = Number(range && range.value);
            live.props.control_size = Number.isFinite(n) ? Math.max(0.5, Math.min(3, Math.round(n * 100) / 100)) : 1;
          } else delete live.props.control_size;
        } else if (k === 'control_size') {
          const n = Number(i.value);
          live.props.control_size = Number.isFinite(n) ? Math.max(0.5, Math.min(3, Math.round(n * 100) / 100)) : 1;
          const readout = this.el.props.querySelector('[data-choice-size-readout]');
          if (readout) readout.textContent = Number(live.props.control_size).toFixed(1) + '× the text size (0.5×–3×).';
        } else if (k === 'control_style') {
          if (choiceStyles[i.value]) live.props.control_style = i.value;
          else delete live.props.control_style;
        } else if (k === 'control_colors') {
          if (!i.checked) {
            delete live.props.control_checked_color;
            delete live.props.control_unchecked_color;
          } else {
            const on = this.el.props.querySelector('[data-choice-on]');
            const off = this.el.props.querySelector('[data-choice-off]');
            if (on && /^#[0-9a-fA-F]{6}$/.test(on.value)) live.props.control_checked_color = on.value;
            if (off && /^#[0-9a-fA-F]{6}$/.test(off.value)) live.props.control_unchecked_color = off.value;
          }
        } else if (k === 'control_checked_color' || k === 'control_unchecked_color') {
          if (/^#[0-9a-fA-F]{6}$/.test(i.value)) live.props[k] = i.value;
        } else if ((choiceType === 'button' || choiceType === 'data-table-display') && k === 'opacity') {
          if (event?.type === 'input' && i.value === '') return;
          live.props.opacity = this._buttonOpacityPercent(i.value);
          if (event?.type !== 'input') i.value = String(live.props.opacity);
        } else if (i.type === 'checkbox') live.props[k] = i.checked;
        else if (k === 'output_fps') {
          const parsed = Number(i.value);
          live.props[k] = Number.isFinite(parsed) ? Math.max(1, Math.min(30, Math.round(parsed))) : 5;
          i.value = String(live.props[k]);
        } else if (k === 'output_width') {
          const parsed = Number(i.value);
          live.props[k] = Number.isFinite(parsed) ? Math.max(320, Math.min(1920, Math.round(parsed))) : 960;
          i.value = String(live.props[k]);
        } else if (k === 'rotation') {
          const parsed = Number(i.value);
          live.props[k] = Number.isFinite(parsed) ? Math.max(-180, Math.min(180, parsed)) : 0;
          i.value = String(live.props[k]);
        } else if (k === 'print_copies') {
          live.props.print_copies = Math.max(1, Math.min(5, Number(i.value) || 1));
          i.value = String(live.props.print_copies);
        } else if (k === 'font_size') {
          if (live.type === 'data-table-display' && String(i.value).trim() === '') {
            delete live.props.font_size;
          } else {
            const parsed = Number(i.value);
            const fallback = Number(live.props[k]) || (live.type === 'countdown' ? 48 : 24);
            const maximum = live.type === 'countdown' ? 160 : 400;
            const clamped = Number.isFinite(parsed) ? Math.max(6, Math.min(maximum, parsed)) : fallback;
            live.props[k] = live.type === 'data-table-display' ? Math.max(8, Math.min(72, clamped)) : clamped;
            if (live.type === 'countdown' || live.type === 'data-table-display') i.value = String(live.props[k]);
          }
        } else if (/^radius(?:_(?:tl|tr|br|bl))?$/.test(k)) {
          const radius = Number.isFinite(Number(i.value)) ? Math.max(0, Math.min(999, Number(i.value))) : 0;
          live.props[k] = radius;
          i.value = String(radius);
        } else live.props[k] = i.value;
        if (k === 'options_filter_mode') live.props.options_hide_filled = i.value === 'hide_filled';
        if (k === 'options_filter_value' || k === 'lookup_filter_value') {
          const raw = String(i.value || '').trim();
          if (raw === '__none__') {
            live.props[k] = '';
            if (k === 'options_filter_value') live.props.options_filter_op = 'empty';
            else live.props.lookup_filter_op = 'empty';
          } else live.props[k] = raw;
        }
        // A color edit on a button that has never stored a look is the moment it becomes a custom color.
        // Opening the panel shows Custom color and #2563eb without writing appearance.
        if (live.type === 'button' && (k === 'background' || k === 'text_color' || k === 'text_color_auto') && live.props.appearance !== 'image' && live.props.appearance !== 'color') {
          live.props.appearance = 'color';
        }
        if ((w.type === 'rectangle' || w.type === 'image') && k === 'radius') {
          const radius = Math.max(0, Math.min(999, Number(i.value) || 0));
          live.props.radius = radius;
          live.props.radius_tl = radius;
          live.props.radius_tr = radius;
          live.props.radius_br = radius;
          live.props.radius_bl = radius;
        }
        this.selectedWidget = live;
        if (this._isCodeWidget(live) && { symbology: 1, text: 1, quiet_zone: 1, quiet_zone_size: 1, logo_url: 1, logo_size: 1, ecc: 1, source: 1, field_key: 1, prefix: 1, suffix: 1 }[k]) {
          this._commitCodeFit(live);
        }
        this.saveCurrent();
        this.renderCanvas();
        if ({ action: 1, print_target: 1, print_template_id: 1, expiry_action: 1, shape_mode: 1, text_shadow_enabled: 1, text_outline_enabled: 1, web_type: 1, mode: 1, appearance: 1, open_table_id: 1, options_from: 1, options_table_id: 1, options_filter_mode: 1, options_filled_key: 1, options_hide_filled: 1, options_filter_op: 1, options_filter_value: 1, options_filter_invert: 1, lookup_filter_key: 1, lookup_filter_op: 1, lookup_filter_value: 1, lookup_filter_invert: 1, source_type: 1, symbology: 1 }[k]) this.renderProps();
      };
    });
    E.props.querySelectorAll('[data-goto-widget]').forEach((btn) => {
      btn.onclick = () => {
        const target = (this.currentLayout?.widgets || []).find((x) => x.id === btn.dataset.gotoWidget);
        if (!target) return;
        this.selectedWidget = target;
        this.selectedWidgetId = target.id;
        this.selectedWidgetIds = [target.id];
        this.paneMode = 'widget';
        this.renderProps();
        this.renderCanvas();
      };
    });
    if (w.type === 'directory-person') this._wireDirectorySource(w);
    if (w.type === 'dropdown' && w.props && w.props.options_from === 'table' && w.props.options_table_id) {
      const id = w.props.options_table_id;
      this._ensureDirectoryContext();
      if (this._dirCtx && !this._dirCtx.loading && !this._dirCtx.fields[id] && this._dirCtx.loadingField !== id) {
        this._dirCtx.loadingField = id;
        fetch('/api/data/tables/' + encodeURIComponent(id)).then((r) => r.ok ? r.json() : null).then((detail) => {
          if (!this._dirCtx) return;
          this._dirCtx.loadingField = null;
          this._dirCtx.fields[id] = detail || { fields: [] };
          if (this.selectedWidget && this.selectedWidget.id === w.id) this.renderProps();
        }).catch(() => { if (this._dirCtx) this._dirCtx.loadingField = null; });
      }
    }
    if (this._isLegacyCheckin(w)) this._wireCheckinLookup(w);
    if (this._isFieldLookup(w)) this._wireFieldLookup(w);
    if (w.type === 'data-table-display') this._wireDataTableDisplay(w);
    if (w.type === 'image') {
      const liveImage = () => (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
      const library = E.props.querySelector('[data-image-library]');
      const upload = E.props.querySelector('[data-image-upload]');
      const uploadButton = E.props.querySelector('[data-image-upload-button]');
      const status = E.props.querySelector('[data-image-status]');
      const browseButton = E.props.querySelector('[data-action="browse-image-playlist"]');
      const clampSeconds = value => Math.max(1, Math.min(3600, Number(value) || 10));
      const refreshImageEditor = () => {
        const live = liveImage();
        this.selectedWidget = live;
        this.saveCurrent();
        this.renderCanvas();
        this.renderProps();
      };
      const moveImage = (from, to) => {
        const live = liveImage();
        const items = Array.isArray(live.props.playlist) ? live.props.playlist.slice() : [];
        if (from < 0 || from >= items.length || to < 0 || to >= items.length) return;
        const [item] = items.splice(from, 1);
        items.splice(to, 0, item);
        live.props.playlist = items;
        refreshImageEditor();
      };
      if (browseButton) browseButton.onclick = () => this.openImagePlaylistPicker();
      E.props.querySelectorAll('[data-image-move-up]').forEach(button => {
        button.onclick = () => moveImage(Number(button.dataset.imageMoveUp), Number(button.dataset.imageMoveUp) - 1);
      });
      E.props.querySelectorAll('[data-image-move-down]').forEach(button => {
        button.onclick = () => moveImage(Number(button.dataset.imageMoveDown), Number(button.dataset.imageMoveDown) + 1);
      });
      E.props.querySelectorAll('[data-image-remove-index]').forEach(button => {
        button.onclick = () => {
          const live = liveImage();
          const items = Array.isArray(live.props.playlist) ? live.props.playlist.slice() : [];
          const index = Number(button.dataset.imageRemoveIndex);
          if (!items[index]) return;
          items.splice(index, 1);
          live.props.playlist = items;
          live.props.url = items[0]?.url || '';
          refreshImageEditor();
        };
      });
      E.props.querySelectorAll('[data-image-duration-index]').forEach(input => {
        input.onchange = () => {
          const live = liveImage();
          const items = Array.isArray(live.props.playlist) ? live.props.playlist.slice() : [];
          const index = Number(input.dataset.imageDurationIndex);
          if (!items[index]) return;
          items[index] = { ...items[index], duration: clampSeconds(input.value) };
          live.props.playlist = items;
          refreshImageEditor();
        };
      });
      let draggedIndex = null;
      E.props.querySelectorAll('[data-image-playlist-row]').forEach(row => {
        row.addEventListener('dragstart', event => {
          draggedIndex = Number(row.dataset.imagePlaylistRow);
          if (event.dataTransfer) {
            event.dataTransfer.effectAllowed = 'move';
            event.dataTransfer.setData('text/plain', String(draggedIndex));
          }
        });
        row.addEventListener('dragover', event => event.preventDefault());
        row.addEventListener('drop', event => {
          event.preventDefault();
          const targetIndex = Number(row.dataset.imagePlaylistRow);
          if (draggedIndex == null || draggedIndex === targetIndex) return;
          moveImage(draggedIndex, targetIndex);
          draggedIndex = null;
        });
      });
      const defaultDuration = E.props.querySelector('[data-image-default-duration]');
      if (defaultDuration) defaultDuration.onchange = () => {
        const live = liveImage();
        live.props.slide_duration = clampSeconds(defaultDuration.value);
        refreshImageEditor();
      };
      const applyDuration = E.props.querySelector('[data-action="apply-image-duration"]');
      if (applyDuration) applyDuration.onclick = () => {
        const live = liveImage();
        const seconds = clampSeconds(defaultDuration?.value);
        live.props.slide_duration = seconds;
        live.props.playlist = (Array.isArray(live.props.playlist) ? live.props.playlist : []).map(item => ({ ...item, duration: seconds }));
        refreshImageEditor();
      };
      const clearPlaylist = E.props.querySelector('[data-action="clear-image-playlist"]');
      if (clearPlaylist) clearPlaylist.onclick = () => {
        const live = liveImage();
        if (!Array.isArray(live.props.playlist) || !live.props.playlist.length) return;
        if (!window.confirm('Clear all images from this slideshow?')) return;
        live.props.playlist = [];
        live.props.url = '';
        refreshImageEditor();
      };
      const applyImage = url => {
        const live = liveImage();
        live.props.url = url;
        this.selectedWidget = live;
        this.saveCurrent();
        this.renderCanvas();
      };
      if (library) {
        library.onchange = () => { if (library.value) applyImage(library.value); };
        API.listFiles('images').then(files => {
          const rows = Array.isArray(files) ? files : [];
          library.innerHTML = '<option value="">Choose a saved image…</option>' + rows.map(file => {
            const url = file.url || ('/uploads/images/' + file.name);
            return `<option value="${this.esc(url)}" ${url === (p.url || '') ? 'selected' : ''}>${this.esc(file.name || url)}</option>`;
          }).join('');
        }).catch(() => { library.innerHTML = '<option value="">No saved images found</option>'; });
      }
      if (uploadButton && upload) {
        uploadButton.onclick = () => upload.click();
        upload.onchange = async () => {
          const file = upload.files && upload.files[0];
          upload.value = '';
          if (!file) return;
          try {
            uploadButton.disabled = true;
            const uploaded = await API.uploadFile('images', file);
            const live = liveImage();
            live.props.playlist = Array.isArray(live.props.playlist) ? live.props.playlist.slice() : [];
            if (!live.props.playlist.some(item => item.url === uploaded.url)) {
              live.props.playlist.push({ name: file.name, url: uploaded.url, duration: clampSeconds(live.props.slide_duration) });
            }
            live.props.url = uploaded.url;
            this.selectedWidget = live;
            this.saveCurrent();
            this.renderCanvas();
            this.renderProps();
          } catch (error) {
            const detail = error && error.message ? error.message : 'unknown error';
            if (status) status.textContent = 'Image upload failed: ' + detail;
          } finally { uploadButton.disabled = false; }
        };
      }
    }
    if (w.type === 'video') {
      const liveVideo = () => (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
      const upload = E.props.querySelector('[data-video-upload]');
      const uploadButton = E.props.querySelector('[data-video-upload-button]');
      const browseButton = E.props.querySelector('[data-action="browse-video-playlist"]');
      const status = E.props.querySelector('[data-video-status]');
      const refreshVideoEditor = () => {
        const live = liveVideo();
        this.selectedWidget = live;
        this.saveCurrent();
        this.renderCanvas();
        this.renderProps();
      };
      const moveVideo = (from, to) => {
        const live = liveVideo();
        const items = Array.isArray(live.props.playlist) ? live.props.playlist.slice() : [];
        if (from < 0 || from >= items.length || to < 0 || to >= items.length) return;
        const [item] = items.splice(from, 1);
        items.splice(to, 0, item);
        live.props.playlist = items;
        refreshVideoEditor();
      };
      if (browseButton) browseButton.onclick = () => this.openVideoPlaylistPicker();
      E.props.querySelectorAll('[data-video-move-up]').forEach(button => {
        button.onclick = () => moveVideo(Number(button.dataset.videoMoveUp), Number(button.dataset.videoMoveUp) - 1);
      });
      E.props.querySelectorAll('[data-video-move-down]').forEach(button => {
        button.onclick = () => moveVideo(Number(button.dataset.videoMoveDown), Number(button.dataset.videoMoveDown) + 1);
      });
      E.props.querySelectorAll('[data-video-wait-index]').forEach(input => {
        input.onchange = () => {
          const live = liveVideo();
          const items = Array.isArray(live.props.playlist) ? live.props.playlist.slice() : [];
          const index = Number(input.dataset.videoWaitIndex);
          if (!items[index]) return;
          const value = String(input.value || '').trim();
          if (value) items[index] = { ...items[index], wait_after: value };
          else {
            items[index] = { ...items[index] };
            delete items[index].wait_after;
          }
          live.props.playlist = items;
          refreshVideoEditor();
        };
      });
      E.props.querySelectorAll('[data-video-remove-index]').forEach(button => {
        button.onclick = () => {
          const live = liveVideo();
          const items = Array.isArray(live.props.playlist) ? live.props.playlist.slice() : [];
          const index = Number(button.dataset.videoRemoveIndex);
          if (!items[index]) return;
          items.splice(index, 1);
          live.props.playlist = items;
          live.props.url = items[0]?.url || '';
          refreshVideoEditor();
        };
      });
      let draggedIndex = null;
      E.props.querySelectorAll('[data-video-playlist-row]').forEach(row => {
        row.addEventListener('dragstart', event => {
          draggedIndex = Number(row.dataset.videoPlaylistRow);
          if (event.dataTransfer) {
            event.dataTransfer.effectAllowed = 'move';
            event.dataTransfer.setData('text/plain', String(draggedIndex));
          }
        });
        row.addEventListener('dragover', event => event.preventDefault());
        row.addEventListener('drop', event => {
          event.preventDefault();
          const targetIndex = Number(row.dataset.videoPlaylistRow);
          if (draggedIndex == null || draggedIndex === targetIndex) return;
          moveVideo(draggedIndex, targetIndex);
          draggedIndex = null;
        });
      });
      const clearPlaylist = E.props.querySelector('[data-action="clear-video-playlist"]');
      if (clearPlaylist) clearPlaylist.onclick = () => {
        const live = liveVideo();
        if (!Array.isArray(live.props.playlist) || !live.props.playlist.length) return;
        if (!window.confirm('Clear all videos from this playlist?')) return;
        live.props.playlist = [];
        live.props.url = '';
        refreshVideoEditor();
      };
      if (uploadButton && upload) { uploadButton.onclick = () => upload.click(); upload.onchange = async () => { const file = upload.files && upload.files[0]; upload.value = ''; if (!file) return; try { uploadButton.disabled = true; const uploaded = await API.uploadFile('videos', file); const live = liveVideo(); live.props.playlist = Array.isArray(live.props.playlist) ? live.props.playlist.slice() : []; live.props.playlist.push({ name: file.name, url: uploaded.url }); live.props.url = live.props.playlist[0].url; this.selectedWidget = live; this.saveCurrent(); this.renderCanvas(); this.renderProps(); } catch (err) { if (status) status.textContent = 'Video upload failed: ' + (err?.message || 'unknown error'); } finally { uploadButton.disabled = false; } }; }
    }
    // Special handler for textarea-backed multi-line option lists. Stores
    // the value as a string[] on the widget's props, splitting on newlines.
    E.props.querySelectorAll('[data-prop-options]').forEach(t => {
      t.oninput = () => {
        const live = (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
        live.props.options = String(t.value || '').split('\n').map(s => s.trim()).filter(Boolean);
        this.selectedWidget = live;
        this.saveCurrent();
        this.renderCanvas();
      };
    });
    E.props.querySelectorAll('[data-prop-checked]').forEach(t => {
      t.oninput = () => {
        const live = (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
        live.props.checkedValues = String(t.value || '').split('\n').map(s => s.trim()).filter(Boolean);
        this.selectedWidget = live;
        this.saveCurrent();
        this.renderCanvas();
      };
    });
    E.props.querySelectorAll('[data-prop-playlist]').forEach(t => {
      t.oninput = () => {
        const live = (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
        live.props.playlist = String(t.value || '').split('\n').map(line => line.trim()).filter(Boolean).map(line => {
          const cut = line.indexOf('|');
          return cut >= 0 ? { name: line.slice(0, cut).trim(), url: line.slice(cut + 1).trim() } : { name: '', url: line };
        }).filter(track => track.url);
        this.selectedWidget = live;
        this.saveCurrent();
        this.renderCanvas();
      };
    });
    // Font picker "Browse…" buttons live in the props panel next to
    // the font_family input. We delegate the click here (rather than
    // inline onclick) so the handler survives prop-panel re-renders.
    if (w.type === 'button') {
      const liveButton = () => (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
      const appearance = E.props.querySelector('[data-button-appearance]');
      const colorBox = E.props.querySelector('[data-button-color]');
      const imageBox = E.props.querySelector('[data-button-image]');
      const syncLook = () => {
        const mode = appearance && appearance.value === 'image' ? 'image' : 'color';
        if (colorBox) colorBox.hidden = mode !== 'color';
        if (imageBox) imageBox.hidden = mode !== 'image';
      };
      if (appearance) appearance.addEventListener('change', () => { syncLook(); this.renderCanvas(); });
      syncLook();
      const browse = E.props.querySelector('[data-action="browse-button-image"]');
      if (browse) browse.onclick = () => {
        if (typeof FileBrowser === 'undefined') return;
        FileBrowser.open('images', (url) => {
          const live = liveButton();
          live.props.image_url = url;
          live.props.appearance = 'image';
          this.selectedWidget = live;
          this.saveCurrent();
          this.renderCanvas();
          this.renderProps();
        });
      };
      const clear = E.props.querySelector('[data-action="clear-button-image"]');
      if (clear) clear.onclick = () => {
        const live = liveButton();
        delete live.props.image_url;
        this.selectedWidget = live;
        this.saveCurrent();
        this.renderCanvas();
        this.renderProps();
      };
    }
    if (w.type === 'checkbox' || w.type === 'checkbox-list' || w.type === 'radio') {
      const liveChoice = () => (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
      const styleSel = E.props.querySelector('[data-choice-style]');
      const sizeSel = E.props.querySelector('[data-choice-size-mode]');
      const customSize = E.props.querySelector('[data-choice-size-custom]');
      const images = E.props.querySelector('[data-choice-images]');
      const colors = E.props.querySelector('[data-choice-colors]');
      const colorToggle = E.props.querySelector('[data-choice-color-toggle]');
      const syncChoice = () => {
        if (customSize) customSize.hidden = !sizeSel || sizeSel.value !== 'custom';
        if (images) images.hidden = !styleSel || styleSel.value !== 'image';
        if (colors) colors.hidden = !colorToggle || !colorToggle.checked;
      };
      if (styleSel) styleSel.addEventListener('change', syncChoice);
      if (sizeSel) sizeSel.addEventListener('change', syncChoice);
      if (colorToggle) colorToggle.addEventListener('change', syncChoice);
      syncChoice();
      E.props.querySelectorAll('[data-action="browse-control-image"]').forEach(button => {
        button.onclick = () => {
          if (typeof FileBrowser === 'undefined') return;
          const which = button.dataset.which === 'on' ? 'control_image_on' : 'control_image_off';
          FileBrowser.open('images', (url) => {
            const live = liveChoice();
            live.props[which] = url;
            live.props.control_style = 'image';
            this.selectedWidget = live;
            this.saveCurrent();
            this.renderCanvas();
            this.renderProps();
          });
        };
      });
      E.props.querySelectorAll('[data-action="clear-control-image"]').forEach(button => {
        button.onclick = () => {
          const live = liveChoice();
          delete live.props[button.dataset.which === 'on' ? 'control_image_on' : 'control_image_off'];
          this.selectedWidget = live;
          this.saveCurrent();
          this.renderCanvas();
          this.renderProps();
        };
      });
    }
    const browseLogo = E.props.querySelector('[data-action="browse-code-logo"]');
    if (browseLogo) browseLogo.onclick = () => {
      if (typeof FileBrowser === 'undefined') return;
      FileBrowser.open('images', (url) => {
        const live = (this.currentLayout?.widgets || []).find((x) => x.id === w.id) || w;
        live.props = live.props || {};
        live.props.logo_url = url;
        if ((live.props.symbology || 'qr') === 'qr') live.props.ecc = 'H';
        this._commitCodeFit(live);
        this.selectedWidget = live;
        this.saveCurrent();
        this.renderCanvas();
        this.renderProps();
      });
    };
    E.props.querySelectorAll('button[data-action="browse-font"]').forEach(b => {
      b.onclick = (ev) => {
        ev.preventDefault();
        this.openFontPicker();
      };
    });
    E.props.querySelectorAll('button[data-action="pick-countdown-date"]').forEach(b => {
      b.onclick = (ev) => {
        ev.preventDefault();
        const input = E.props.querySelector('input[data-prop="targetDate"]');
        if (!input) return;
        if (typeof input.showPicker === 'function') input.showPicker();
        else input.focus();
      };
    });
    const syncCountdownDateTime = () => {
      const dateInput = E.props.querySelector('input[data-countdown-date]');
      const timeInput = E.props.querySelector('input[data-countdown-time]');
      const targetInput = E.props.querySelector('input[data-prop="targetDate"]');
      if (!dateInput || !timeInput || !targetInput || !dateInput.value || !timeInput.value) return;
      targetInput.value = dateInput.value + 'T' + timeInput.value;
      targetInput.dispatchEvent(new Event('change', { bubbles: true }));
    };
    E.props.querySelectorAll('input[data-countdown-date], input[data-countdown-time]').forEach(i => {
      i.oninput = i.onchange = syncCountdownDateTime;
    });
    const countdownLive = () => (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
    const saveCountdownProp = (key, value, rerenderProps = false) => {
      const live = countdownLive();
      live.props[key] = value;
      this.selectedWidget = live;
      this.saveCurrent();
      this.renderCanvas();
      if (rerenderProps) this.renderProps();
    };
    const modeSelect = E.props.querySelector('select[data-countdown-mode]');
    if (modeSelect) modeSelect.onchange = () => saveCountdownProp('countdown_mode', modeSelect.value, true);
    const durationValue = E.props.querySelector('[data-countdown-duration-value]');
    if (durationValue) durationValue.oninput = durationValue.onchange = () => saveCountdownProp('duration_value', Math.max(1, Number(durationValue.value || 1)));
    const durationUnit = E.props.querySelector('[data-countdown-duration-unit]');
    if (durationUnit) durationUnit.onchange = () => saveCountdownProp('duration_unit', durationUnit.value);
    // Populate every font-family <select> in this panel. The selects
    // are rendered with a placeholder __FONT_FAMILY_OPTIONS__ marker
    // string that we swap out for real <option>s here. We do this
    // after the rest of the panel is set up so the change handler
    // wired by the [data-prop] loop above picks up our real options.
    this._populateFontFamilySelects(E, w);
    this._fillPrintButtonOptions(w);
    // Custom font input: when the user types into the custom field,
    // copy its value to font_family (the select keeps its current
    // "Custom…" selection).
    E.props.querySelectorAll('input[data-prop="font_family_custom"]').forEach(inp => {
      inp.oninput = () => {
        const live = (this.currentLayout?.widgets || []).find(x => x.id === w.id) || w;
        live.props.font_family = inp.value;
        this.selectedWidget = live;
        this.saveCurrent();
        this.renderCanvas();
      };
    });
    E.props.querySelectorAll('[data-field]').forEach(i => {
      i.oninput = () => {
        const k = i.dataset.field;
        const live = (this.currentLayout?.widgets)?.find(x => x.id === w.id) || w;
        const value = k === 'z' ? Math.max(0, parseInt(i.value || '1', 10)) : parseFloat(i.value || '0');
        if (k === 'z' || !this._keyboardEditingOpen()) live[k] = value;
        else {
          const box = this._keyboardEditBox(live);
          box[k] = value;
          if (box !== live) box.hidden = false;
        }
        if (this._isCodeWidget(live) && (k === 'w' || k === 'h' || k === 'x' || k === 'y')) {
          const box = this._keyboardEditBox(live);
          const aspect = this._codeBoxAspect(live);
          if (k === 'w' || k === 'x') box.h = box.w / aspect;
          else if (k === 'h') box.w = box.h * aspect;
          const fitted = ScreentraCodeDraw.fitBox(box, aspect, { canvas: this._codeCanvasSize(), unit: 'percent', minW: 6, minH: 5 });
          box.x = fitted.x; box.y = fitted.y; box.w = fitted.w; box.h = fitted.h;
        }
        this.selectedWidget = live;
        this.saveCurrent();
        this.renderCanvas();
      };
    });
    const openHidden = E.props.querySelector('[data-open-hidden]');
    if (openHidden) openHidden.onchange = () => {
      const live = (this.currentLayout?.widgets)?.find(x => x.id === w.id) || w;
      const box = this._keyboardEditBox(live);
      if (box !== live) box.hidden = !!openHidden.checked;
      this.selectedWidget = live;
      this.saveCurrent();
      this.renderCanvas();
    };
  },

  _buttonOpacityPercent(value) {
    const n = typeof value === 'number' || (typeof value === 'string' && value.trim()) ? Number(value) : NaN;
    return Number.isFinite(n) ? Math.round(Math.max(0, Math.min(100, n))) : 100;
  },

  _buttonContrast(color) {
    const m = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(String(color || '').trim());
    if (!m) return '#ffffff';
    let h = m[1];
    if (h.length === 3) h = h[0] + h[0] + h[1] + h[1] + h[2] + h[2];
    const r = parseInt(h.slice(0, 2), 16), g = parseInt(h.slice(2, 4), 16), b = parseInt(h.slice(4, 6), 16);
    return (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255 > 0.58 ? '#0f172a' : '#ffffff';
  },

  // Stored widget_type values stay on the player contract (webpage, datetime).
  // The layout editor, inspector, and canvas use embed and date.
  _editorWidgetType(w) {
    const raw = String((w && (w.type || w.widget_type)) || '').trim().toLowerCase();
    if (raw === 'webpage' || raw === 'news') return 'embed';
    if (raw === 'datetime') return 'date';
    if (raw === 'data-table') return 'data-table-display';
    return raw;
  },

  getWidgetLabel(t) {
    const type = t === 'webpage' || t === 'news' ? 'embed' : (t === 'datetime' ? 'date' : t);
    const labels = {
      text: 'Text', image: 'Image', video: 'Video', clock: 'Clock', date: 'Date',
      datetime: 'Date & Time', weather: 'Weather', countdown: 'Countdown', sound: 'Sound', embed: 'Embed',
      webpage: 'Web Page', calendar: 'Calendar', music: 'Music',
      rectangle: 'Shape', button: 'Button', dropdown: 'Drop-down',
      checkbox: 'Checkbox', 'checkbox-list': 'Checkbox List', radio: 'Radio Buttons',
      textbox: 'Text Box', 'directory-person': 'Directory search box', 'checkin-lookup': 'Check-in lookup', 'field-lookup': 'Field lookup', 'scanner-input': 'Scanner input', 'data-table-display': 'Data table', 'data-table': 'Data table', keyboard: 'Keyboard',
    };
    return labels[type] || type;
  },

  // CRUD
  async createLayout() {
    const name = prompt('Layout name:', 'Untitled Layout');
    if (!name) return;
    // `layouts` columns: id, name, interactive, page_type, timing_mode, duration, shuffle, items, created_at, updated_at
    const layout = { id: '', name: name.trim(), interactive: false, page_type: 'single', timing_mode: 'global', duration: 15, shuffle: false, folder_id: this.browserFolderId || null, items: [], widgets: [], interactive_theme: (typeof RipleyInteractive !== 'undefined' ? RipleyInteractive.defaultTheme('dark') : { version: 1, preset: 'dark' }) };
    try {
      const saved = await API.saveLayout(layout);
      this.layouts.unshift(saved);
      this.switchToLayout(saved.id);
      this.renderSidebar();
    } catch (e) { alert('Failed to create layout: ' + e.message); }
  },

  async saveCurrentAsTemplate() {
    if (!this.currentLayoutId) { alert('Open a layout first.'); return; }
    try {
      await this.saveCurrent({ silent: false });
      const name = (this.currentLayout && this.currentLayout.name) || 'Layout page';
      const res = await fetch('/api/layouts/' + encodeURIComponent(this.currentLayoutId) + '/save-as-template', {
        method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ name }),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) throw new Error(data.error || 'Could not save template');
      alert('Saved Layout Page template “' + (data.name || name) + '”. Table, print, and e-sign links were cleared.');
    } catch (e) { alert(e.message); }
  },

  async saveCurrent(options = {}) {
    const silent = options.silent !== false;
    if (window.ScreentraCodeDraw && this.currentLayout && Array.isArray(this.currentLayout.widgets)) {
      for (const widget of this.currentLayout.widgets) {
        const type = widget.type || widget.widget_type;
        if (type !== 'code' && type !== 'qr' && type !== 'barcode') continue;
        const props = widget.props || {};
        const payload = window.ElementRegistry ? ElementRegistry.displayText(props) : (props.text || '');
        const err = ScreentraCodeDraw.validateProps(props, payload, type);
        if (err && (!silent || options.silent === false)) {
          if (!silent) alert(err);
          throw new Error(err);
        }
        if (err) throw new Error(err);
      }
    }
    // Every edit path (drag, resize, props, delete, nudge, duplicate…) ends in saveCurrent, so the undo history is
    // recorded here, before the autosave: an autosaved slip stays one Ctrl+Z away.
    if (!options.skipHistory) this._recordHistory();
    const pendingLayoutLoad = this._layoutLoadPromise;
    if (pendingLayoutLoad && this._layoutLoadId === this.currentLayoutId) {
      try {
        await pendingLayoutLoad;
      } catch (e) {
        // A layout can be opened while auth is still settling. Retry the
        // protected representation at save time instead of permanently
        // poisoning this layout with the first 401/403/transport failure.
        this._layoutLoadPromise = null;
        let protectedLayout = null;
        try {
          protectedLayout = await API.getLayout(this.currentLayoutId);
          this._layoutLoadReadyId = this.currentLayoutId;
        } catch (retryError) {
          // (Phase 6: layouts no longer hold RTSP sources, so there is nothing to protect here.)
          this._layoutLoadReadyId = this.currentLayoutId;
        }
      }
      if (this._layoutLoadReadyId !== this.currentLayoutId) {
        throw new Error('The editable layout is not ready; save was blocked to protect the RTSP source.');
      }
    }
    const layout = this.currentLayout;
    if (!layout) return null;
    for (const widget of layout.widgets || []) {
      if ((widget.type || widget.widget_type) !== 'camera') continue;
      const props = widget.props || {};
      if (props.source_type !== 'rtsp') continue;
      const url = String(props.rtsp_url || '').trim();
      if (!/^rtsps?:\/\//i.test(url) || url.includes('@')) {
        const message = 'RTSP camera widgets need an rtsp:// or rtsps:// URL without credentials in the URL.';
        if (!silent) throw new Error(message);
        console.warn(message);
        return null;
      }
      if (props.rtsp_transport && props.rtsp_transport !== 'tcp' && props.rtsp_transport !== 'udp') {
        const message = 'RTSP transport must be TCP or UDP.';
        if (!silent) throw new Error(message);
        console.warn(message);
        return null;
      }
    }
    // Queue writes so a fast drag/input sequence cannot let an older request
    // finish after a newer one and overwrite the latest draft.
    const snapshot = JSON.parse(JSON.stringify(layout));
    const saveSeq = this._saveSeq = (this._saveSeq || 0) + 1;
    const sentKey = this._historySnapshot(snapshot);
    const operation = this._savePromise.then(async () => {
      const saved = await API.saveLayout(snapshot);
      this._normalizeLayout(saved);
      // A newer queued save (another edit, an undo) owns the in-memory layout; only the latest answer replaces it.
      if (saveSeq !== this._saveSeq) return saved;
      const idx = this.layouts.findIndex(l => l.id === saved.id);
      if (idx >= 0) this.layouts[idx] = saved;
      // The server's copy can differ cosmetically (f32 rounding, defaults); it is the same history step.
      const historyEntry = this._history?.[saved.id];
      if (historyEntry && historyEntry.base === sentKey) historyEntry.base = this._historySnapshot(saved);
      if (this.selectedWidgetId && saved.widgets) {
        const live = saved.widgets.find(x => x.id === this.selectedWidgetId);
        if (live) this.selectedWidget = live;
      }
      this.updateInfo();
      return saved;
    });
    this._savePromise = operation.catch(() => {});
    try {
      const saved = await operation;
      if (!silent && !this._publishBusy && this.el.publishStatus) {
        this.el.publishStatus.textContent = 'Saved, not on screens yet';
      }
      return saved;
    } catch (e) {
      if (!silent) throw e;
      console.warn(e);
      return null;
    }
  },

  async publishCurrent() {
    const layout = this.currentLayout;
    if (!layout || this._publishBusy) return;
    this._publishBusy = true;
    const E = this.el;
    if (E.publishStatus) E.publishStatus.textContent = 'Saving and publishing…';
    this.updateInfo();
    try {
      await this.saveCurrent({ silent: false });
      const result = await API.publishLayout(layout.id);
      if (result && (result.queued || result.http_status === 202)) {
        if (E.publishStatus) E.publishStatus.textContent = 'Submitted for approval';
        await this.refreshApprovalUi();
        if (window.ScreentraApprovals) ScreentraApprovals.refreshBadge();
        return;
      }
      if (E.publishStatus) {
        const epoch = result?.refresh_epoch;
        E.publishStatus.textContent = epoch == null ? 'Published · checking players…' : `Published · refresh ${epoch} · checking players…`;
      }
      let propagation = null;
      for (let attempt = 0; attempt < 15; attempt += 1) {
        propagation = await API.getLayoutPropagationStatus(layout.id);
        const total = Number(propagation?.target_count || 0);
        const ack = Number(propagation?.acknowledged_count || 0);
        const offline = Number(propagation?.offline_count || 0);
        const pending = Number(propagation?.pending_count || 0);
        if (E.publishStatus) {
          if (total === 0) {
            E.publishStatus.textContent = 'Published · no assigned displays';
          } else if (ack >= total) {
            E.publishStatus.textContent = `Published · ${ack}/${total} displays acknowledged`;
          } else {
            const suffix = offline ? ` · ${offline} offline` : (pending ? ` · ${pending} pending` : '');
            E.publishStatus.textContent = `Published · ${ack}/${total} displays acknowledged${suffix}`;
          }
        }
        if (total === 0 || ack >= total) break;
        await new Promise(resolve => setTimeout(resolve, 3000));
      }

    } catch (e) {
      if (E.publishStatus) E.publishStatus.textContent = `Publish failed: ${e.message}`;
    } finally {
      this._publishBusy = false;
      this.updateInfo();
    }
  },



  // ── Zoom / pan ───────────────────────────────────────────────────────────
  // Zoom changes the canvas element's CSS width (never a transform), so pointer maths (percent of the canvas rect)
  // and the cqw-based font sizes stay exact at every zoom level.
  //   fit     = stylesheet's responsive size (window)
  //   design  = 100% of the authored design size (960×540 / 540×960)
  //   actual  = 1:1 real output size (1920×1080 / 1080×1920) — 200% of the design size
  _zoomOrientation() { return this.currentLayout?.canvas_orientation === 'portrait' ? 'portrait' : 'landscape'; },
  _designWidth() { return window.LayoutModel ? window.LayoutModel.designWidth(this._zoomOrientation()) : (this._zoomOrientation() === 'portrait' ? 540 : 960); },
  _outputWidth() { return window.LayoutModel ? window.LayoutModel.outputWidth(this._zoomOrientation()) : (this._zoomOrientation() === 'portrait' ? 1080 : 1920); },

  resetZoomToFit() {
    this._canvasZoom = 'fit';
    try { localStorage.removeItem('signage.editorZoom'); } catch (_e) {}
    this.setCanvasZoom('fit');
  },

  _canvasViewport() { return document.getElementById('interactive-canvas-viewport'); },

  /** True when the editor page is visible and the viewport has a real size (not a hidden tab or an unsized flex child). */
  _canvasIsMeasurable() {
    const page = this.el?.page || document.getElementById('page-editor');
    const viewport = this._canvasViewport();
    if (!page || !viewport || !page.classList.contains('active')) return false;
    const style = getComputedStyle(page);
    if (style.display === 'none' || style.visibility === 'hidden') return false;
    const r = viewport.getBoundingClientRect();
    return r.width >= 160 && r.height >= 80;
  },

  _currentZoomPercent() {
    const width = this.el.canvas?.getBoundingClientRect().width;
    return window.LayoutModel ? window.LayoutModel.zoomPercent(width, this._zoomOrientation()) : null;
  },

  _updateZoomLabel() {
    const toggle = document.getElementById('canvas-zoom-toggle');
    const mode = this._canvasZoom || 'fit';
    const percent = this._currentZoomPercent();
    const text = window.LayoutModel ? window.LayoutModel.zoomControlLabel(mode, percent) : (mode === 'fit' ? 'Fit' : `${percent || ''}%`);
    if (toggle) {
      toggle.textContent = text;
      toggle.title = percent != null
        ? `${text} — percent of the design size (100% = ${this._designWidth()}px)`
        : 'Canvas size is not ready yet; Fit will be measured once the editor is visible';
    }
    const menu = document.getElementById('canvas-zoom-dropdown');
    if (menu) {
      const selected = mode === 'fit' ? 'fit'
        : mode === 'actual' ? 'actual'
        : mode === 'design' ? '100'
        : (percent != null && [50, 75, 100, 150, 200].includes(percent) ? String(percent) : '');
      menu.querySelectorAll('[data-zoom]').forEach(item => {
        item.setAttribute('aria-selected', item.dataset.zoom === selected ? 'true' : 'false');
      });
    }
    const bar = document.getElementById('canvas-zoom-bar');
    bar?.querySelectorAll('button[data-zoom="fit"]').forEach(button => {
      button.setAttribute('aria-pressed', mode === 'fit' ? 'true' : 'false');
    });
  },

  _setZoomMenuOpen(open) {
    const menu = document.getElementById('canvas-zoom-dropdown');
    const toggle = document.getElementById('canvas-zoom-toggle');
    if (!menu || !toggle) return;
    menu.hidden = !open;
    toggle.setAttribute('aria-expanded', open ? 'true' : 'false');
  },

  syncCanvasZoom() {
    const mode = this._canvasZoom || 'fit';
    const orientation = this._zoomOrientation();
    if (mode === 'fit') this.setCanvasZoom('fit');
    else if (this._lastSyncedOrientation && this._lastSyncedOrientation !== orientation) {
      this.setCanvasZoom(mode, { anchor: 'center' });
    } else {
      this._updateZoomLabel();
    }
    this._lastSyncedOrientation = orientation;
  },

  /** Called when the Layout Editor section becomes visible (nav, login, tab). */
  onEditorShown() {
    this._scheduleZoomSync();
  },

  _scheduleZoomSync() {
    if (this._zoomSyncTimer) cancelAnimationFrame(this._zoomSyncTimer);
    this._zoomSyncTimer = requestAnimationFrame(() => {
      this._zoomSyncTimer = requestAnimationFrame(() => {
        this._zoomSyncTimer = 0;
        this.syncCanvasZoom();
      });
    });
  },

  _measureFitSize() {
    const viewport = this._canvasViewport();
    if (!viewport || !this._canvasIsMeasurable()) return null;
    const Model = window.LayoutModel;
    const margin = Model && Model.FIT_MARGIN != null ? Model.FIT_MARGIN : 8;
    if (Model && typeof Model.fitCanvasSize === 'function') {
      return Model.fitCanvasSize(viewport.clientWidth, viewport.clientHeight, this._zoomOrientation(), margin);
    }
    const boxW = viewport.clientWidth - margin * 2, boxH = viewport.clientHeight - margin * 2;
    if (boxW < 160 || boxH < 90) return null;
    const ratio = this._zoomOrientation() === 'portrait' ? 9 / 16 : 16 / 9;
    const width = Math.floor(Math.min(boxW, boxH * ratio));
    return width >= 160 ? { width, height: width / ratio } : null;
  },

  _applyFitSize() {
    const canvas = this.el?.canvas;
    const viewport = this._canvasViewport();
    if (!canvas || !viewport) return;
    viewport.classList.remove('zoomed');
    viewport.classList.add('fitting');
    if (!this._canvasIsMeasurable()) {
      canvas.style.width = '';
      this._updateZoomLabel();
      return;
    }
    const size = this._measureFitSize();
    if (!size) {
      canvas.style.width = '';
      this._updateZoomLabel();
      return;
    }
    canvas.style.width = size.width + 'px';
    this._fitCanvasWidth = size.width;
    for (let i = 0; i < 8 && (viewport.scrollWidth > viewport.clientWidth || viewport.scrollHeight > viewport.clientHeight); i++) {
      const next = Math.max(160, size.width - (i + 1));
      canvas.style.width = next + 'px';
      this._fitCanvasWidth = next;
    }
    viewport.scrollLeft = 0;
    viewport.scrollTop = 0;
  },

  _zoomAnchorFromEvent(anchor) {
    const canvas = this.el?.canvas;
    const viewport = this._canvasViewport();
    if (!canvas || !viewport) return null;
    const rect = canvas.getBoundingClientRect();
    if (!rect.width || !rect.height) return null;
    let cx, cy;
    if (anchor && Number.isFinite(anchor.x) && Number.isFinite(anchor.y)) {
      cx = anchor.x;
      cy = anchor.y;
    } else {
      const box = viewport.getBoundingClientRect();
      cx = box.left + box.width / 2;
      cy = box.top + box.height / 2;
    }
    return { fracX: (cx - rect.left) / rect.width, fracY: (cy - rect.top) / rect.height, cx, cy };
  },

  _restoreZoomAnchor(anchor) {
    const canvas = this.el?.canvas;
    const viewport = this._canvasViewport();
    if (!canvas || !viewport || !anchor) return;
    const rect = canvas.getBoundingClientRect();
    viewport.scrollLeft += (rect.left + anchor.fracX * rect.width) - anchor.cx;
    viewport.scrollTop += (rect.top + anchor.fracY * rect.height) - anchor.cy;
  },

  setCanvasZoom(mode, options = {}) {
    const canvas = this.el?.canvas;
    const viewport = this._canvasViewport();
    if (!canvas) return;
    const Model = window.LayoutModel;
    const currentPercent = this._currentZoomPercent();
    let next = mode;
    if (mode === 'in' || mode === 'out') {
      const from = currentPercent != null ? currentPercent : 100;
      const stepped = Model ? Model.stepZoomPercent(from, mode) : (mode === 'in' ? from + 25 : from - 25);
      next = `${stepped}%`;
    }
    if (next === '100' || next === '100%' || next === 'design') next = 'design';
    else if (next === 'actual' || next === '1:1') next = 'actual';
    else if (next !== 'fit' && next != null) {
      const raw = typeof next === 'string' && next.endsWith('%') ? next.slice(0, -1) : next;
      if (typeof raw === 'string' && /^\d+(\.\d+)?$/.test(raw)) {
        const width = Model ? Model.widthForPercent(raw, this._zoomOrientation()) : this._designWidth() * Number(raw) / 100;
        next = width;
        this._zoomPercentMode = Number(raw);
      } else if (typeof raw === 'number' && raw > 0 && raw <= 400) {
        const width = Model ? Model.widthForPercent(raw, this._zoomOrientation()) : this._designWidth() * raw / 100;
        next = width;
        this._zoomPercentMode = raw;
      }
    }

    const anchor = (next !== 'fit') ? this._zoomAnchorFromEvent(options.anchor) : null;
    this._canvasZoom = (next === 'fit' || next === 'design' || next === 'actual') ? next : (this._zoomPercentMode || next);
    if (next === 'fit') {
      this._zoomPercentMode = null;
      this._applyFitSize();
    } else if (next === 'design') {
      this._zoomPercentMode = 100;
      viewport?.classList.remove('fitting');
      viewport?.classList.add('zoomed');
      canvas.style.width = this._designWidth() + 'px';
    } else if (next === 'actual') {
      this._zoomPercentMode = null;
      viewport?.classList.remove('fitting');
      viewport?.classList.add('zoomed');
      canvas.style.width = this._outputWidth() + 'px';
    } else {
      viewport?.classList.remove('fitting');
      viewport?.classList.add('zoomed');
      canvas.style.width = Math.round(next) + 'px';
    }
    if (next === 'fit') {
      if (viewport) { viewport.scrollLeft = 0; viewport.scrollTop = 0; }
    } else {
      this._restoreZoomAnchor(anchor);
    }
    this._updateZoomLabel();
    this._fitTrafficTemplateText?.();
    this._applyInteractivePreviewScale?.();
    this._setZoomMenuOpen(false);
  },

  _bindCanvasZoom() {
    const viewport = this._canvasViewport();
    const bar = document.getElementById('canvas-zoom-bar');
    if (!viewport || !bar) return;
    if (!this._zoomReady) {
      this._zoomReady = true;
      this._canvasZoom = 'fit';
      try { localStorage.removeItem('signage.editorZoom'); } catch (_e) {}
    }
    if (this._canvasZoomBound) return;
    this._canvasZoomBound = true;
    const toggle = document.getElementById('canvas-zoom-toggle');
    const menu = document.getElementById('canvas-zoom-dropdown');
    toggle?.addEventListener('click', e => {
      e.stopPropagation();
      this._setZoomMenuOpen(!!menu?.hidden);
    });
    bar.querySelectorAll('[data-zoom]').forEach(button => button.addEventListener('click', e => {
      e.stopPropagation();
      this.setCanvasZoom(button.dataset.zoom, { anchor: 'center' });
    }));
    document.addEventListener('click', e => {
      if (!bar.contains(e.target)) this._setZoomMenuOpen(false);
    });
    document.addEventListener('keydown', e => {
      if (e.key === 'Escape') this._setZoomMenuOpen(false);
    });
    viewport.addEventListener('wheel', e => {
      if (!(e.ctrlKey || e.metaKey)) return;
      e.preventDefault();
      this.setCanvasZoom(e.deltaY < 0 ? 'in' : 'out', { anchor: { x: e.clientX, y: e.clientY } });
    }, { passive: false });
    // Pan: hold Space and drag, or drag with the middle mouse button, when the canvas can scroll.
    let pan = null;
    document.addEventListener('keydown', e => {
      if (e.code !== 'Space' || e.repeat || e.target?.closest?.('input, textarea, select, button, [contenteditable="true"]')) return;
      if (!this.el.canvas || this.el.canvas.offsetParent === null || !viewport.classList.contains('zoomed')) return;
      this._spacePan = true;
      viewport.classList.add('pan-ready');
      e.preventDefault();
    });
    document.addEventListener('keyup', e => { if (e.code === 'Space') { this._spacePan = false; viewport.classList.remove('pan-ready'); } });
    viewport.addEventListener('pointerdown', e => {
      if (!(e.button === 1 || (e.button === 0 && this._spacePan))) return;
      e.preventDefault();
      e.stopPropagation();
      pan = { x: e.clientX, y: e.clientY, left: viewport.scrollLeft, top: viewport.scrollTop, id: e.pointerId };
      viewport.classList.add('panning');
      viewport.setPointerCapture(e.pointerId);
    }, true);
    viewport.addEventListener('pointermove', e => {
      if (!pan || e.pointerId !== pan.id) return;
      viewport.scrollLeft = pan.left - (e.clientX - pan.x);
      viewport.scrollTop = pan.top - (e.clientY - pan.y);
    });
    const end = e => { if (pan && e.pointerId === pan.id) { pan = null; viewport.classList.remove('panning'); } };
    viewport.addEventListener('pointerup', end);
    viewport.addEventListener('pointercancel', end);
    window.addEventListener('resize', () => this._scheduleZoomSync());
    if (typeof ResizeObserver === 'function' && !this._zoomResizeObserver) {
      this._zoomResizeObserver = new ResizeObserver(() => this._scheduleZoomSync());
      this._zoomResizeObserver.observe(viewport);
      const page = this.el?.page || document.getElementById('page-editor');
      if (page) this._zoomResizeObserver.observe(page);
    }
  },

  // ── Multi-select, align, distribute ─────────────────────────────────────
  _selectionIds() {
    if (!this.selectedWidgetId) return [];
    const ids = Array.isArray(this.selectedWidgetIds) ? this.selectedWidgetIds : [];
    return ids.includes(this.selectedWidgetId) ? ids.slice() : [this.selectedWidgetId];
  },

  _widgetNode(id) {
    return this.el.canvas?.querySelector(`.interactive-widget[data-id="${CSS.escape(String(id))}"]`) || null;
  },

  _syncSelectionClasses() {
    const ids = this._selectionIds();
    this.el.canvas?.querySelectorAll('.interactive-widget[data-type="layout"]').forEach(node => {
      const on = ids.includes(node.dataset.id);
      node.classList.toggle('selected', on);
      node.classList.toggle('multi-selected', on && ids.length > 1);
      node.classList.toggle('primary-selected', on && ids.length > 1 && node.dataset.id === this.selectedWidgetId);
    });
    if (this.ixOnSelectionChanged) this.ixOnSelectionChanged();
  },

  /** Align the selection: to its own bounding box, or to the canvas when one widget is selected. */
  alignSelection(mode) {
    const widgets = this._selectionIds().map(id => this.currentLayout?.widgets?.find(w => w.id === id)).filter(Boolean);
    if (!widgets.length) return;
    const box = widgets.length > 1
      ? { x0: Math.min(...widgets.map(w => w.x)), y0: Math.min(...widgets.map(w => w.y)), x1: Math.max(...widgets.map(w => w.x + w.w)), y1: Math.max(...widgets.map(w => w.y + w.h)) }
      : { x0: 0, y0: 0, x1: 100, y1: 100 };
    for (const w of widgets) {
      if (mode === 'left') w.x = box.x0;
      else if (mode === 'right') w.x = box.x1 - w.w;
      else if (mode === 'hcenter') w.x = (box.x0 + box.x1) / 2 - w.w / 2;
      else if (mode === 'top') w.y = box.y0;
      else if (mode === 'bottom') w.y = box.y1 - w.h;
      else if (mode === 'vmiddle') w.y = (box.y0 + box.y1) / 2 - w.h / 2;
      w.x = Math.max(0, Math.min(100 - w.w, w.x));
      w.y = Math.max(0, Math.min(100 - w.h, w.y));
    }
    this.saveCurrent();
    this.renderCanvas();
    this.renderProps();
  },

  /** Equal gaps between three or more selected widgets, horizontally or vertically. */
  distributeSelection(axis) {
    const widgets = this._selectionIds().map(id => this.currentLayout?.widgets?.find(w => w.id === id)).filter(Boolean);
    if (widgets.length < 3) return;
    const pos = axis === 'v' ? 'y' : 'x', size = axis === 'v' ? 'h' : 'w';
    const sorted = widgets.slice().sort((a, b) => a[pos] - b[pos]);
    const start = sorted[0][pos];
    const end = Math.max(...sorted.map(w => w[pos] + w[size]));
    const total = sorted.reduce((sum, w) => sum + w[size], 0);
    const gap = (end - start - total) / (sorted.length - 1);
    let cursor = start;
    for (const w of sorted) { w[pos] = cursor; cursor += w[size] + gap; }
    this.saveCurrent();
    this.renderCanvas();
    this.renderProps();
  },

  _sharedSelectionFields(ids) {
    const widgets = (this.currentLayout?.widgets || []).filter((w) => ids.includes(w.id));
    if (widgets.length < 2) return '';
    const types = widgets.map((w) => w.type || w.widget_type);
    const fontTypes = { text: 1, clock: 1, date: 1, countdown: 1, button: 1, dropdown: 1, checkbox: 1, 'checkbox-list': 1, radio: 1, textbox: 1, 'directory-person': 1, keyboard: 1, weather: 1, calendar: 1, embed: 1 };
    const colorKey = { text: 'color', clock: 'color', date: 'color', countdown: 'color', button: 'text_color', calendar: 'color' };
    const specs = [
      { id: 'w', label: 'Width %', geom: true },
      { id: 'h', label: 'Height %', geom: true },
      { id: 'z', label: 'Z index', geom: true },
    ];
    if (types.every((t) => t === 'rectangle')) specs.push({ id: 'opacity', label: 'Opacity (%)' });
    if (types.every((t) => fontTypes[t])) specs.push({ id: 'font_family', label: 'Font family' });
    if (types.every((t) => colorKey[t] && colorKey[t] === colorKey[types[0]])) specs.push({ id: colorKey[types[0]], label: 'Text color', color: true });
    const read = (w, spec) => spec.geom ? w[spec.id] : (w.props || {})[spec.id];
    return specs.map((spec) => {
      const values = widgets.map((w) => read(w, spec));
      const mixed = values.some((v) => String(v ?? '') !== String(values[0] ?? ''));
      const shown = mixed ? '' : (values[0] == null ? '' : values[0]);
      const input = spec.color
        ? `<input type="color" data-multi-prop="${spec.id}" value="${this.esc(/^#[0-9a-fA-F]{6}$/.test(String(shown)) ? shown : '#ffffff')}" style="width:60px;height:32px;border:0;background:transparent;">`
        : `<input class="text-input" data-multi-prop="${spec.id}" ${spec.id === 'font_family' ? '' : 'type="number"'} value="${this.esc(shown)}" placeholder="${mixed ? 'Mixed' : ''}" style="width:100%;padding:6px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);">`;
      return `<div class="prop-group"><label>${spec.label}</label>${input}${mixed ? '<small class="tpl-field-help" style="display:block;color:#888;">Mixed</small>' : ''}</div>`;
    }).join('');
  },

  renderMultiSelectionProps(ids) {
    const E = this.el;
    const btn = (action, label, title) => `<button type="button" class="btn btn-secondary btn-sm" data-multi-action="${action}" title="${title}" style="padding:.3rem .45rem;min-width:2.1rem;">${label}</button>`;
    E.props.insertAdjacentHTML('beforeend', `
      <div class="multi-select-panel" style="margin-top:10px;display:flex;flex-direction:column;gap:.6rem;">
        <div style="font-weight:600;">${ids.length} widgets selected</div>
        <small style="color:var(--text-muted,#888);">Shift/Ctrl+click adds or removes widgets. Drag any of them to move the group; arrow keys nudge.</small>
        <div class="prop-group"><label>Align</label><div style="display:flex;flex-wrap:wrap;gap:.3rem;">
          ${btn('align:left', '⇤', 'Align left edges')}${btn('align:hcenter', '↔', 'Align horizontal centers')}${btn('align:right', '⇥', 'Align right edges')}
          ${btn('align:top', '⤒', 'Align top edges')}${btn('align:vmiddle', '↕', 'Align vertical middles')}${btn('align:bottom', '⤓', 'Align bottom edges')}
        </div></div>
        <div class="prop-group"><label>Distribute</label><div style="display:flex;gap:.3rem;">
          ${btn('distribute:h', '⋯ Horizontally', 'Equal horizontal gaps (3+ widgets)')}${btn('distribute:v', '⋮ Vertically', 'Equal vertical gaps (3+ widgets)')}
        </div></div>
        <div style="display:flex;gap:.3rem;">${btn('delete', '🗑 Delete selected', 'Delete the selected widgets (Ctrl+Z to undo)')}</div>
        ${this._sharedSelectionFields(ids)}
      </div>`);
    E.props.querySelectorAll('[data-multi-action]').forEach(button => {
      const [action, arg] = button.dataset.multiAction.split(':');
      if (action === 'distribute' && ids.length < 3) button.disabled = true;
      button.onclick = () => {
        if (action === 'align') this.alignSelection(arg);
        else if (action === 'distribute') this.distributeSelection(arg);
        else if (action === 'delete') this.deleteSelectedWidget();
      };
    });
    const widgets = (this.currentLayout?.widgets || []).filter((w) => ids.includes(w.id));
    E.props.querySelectorAll('[data-multi-prop]').forEach((input) => {
      input.onchange = () => {
        const key = input.dataset.multiProp;
        const geom = key === 'w' || key === 'h' || key === 'z';
        const value = input.type === 'number' || geom ? Number(input.value) : input.value;
        if ((input.type === 'number' || geom) && !Number.isFinite(value)) return;
        widgets.forEach((w) => {
          if (geom) w[key] = value;
          else { w.props = w.props || {}; w.props[key] = value; }
        });
        this.saveCurrent();
        this.renderCanvas();
      };
    });
  },

  // ── Undo / redo ──────────────────────────────────────────────────────────
  // Per-layout snapshot history. `base` is the last recorded state; an edit pushes the previous base onto `undo`.
  // Edits less than HISTORY_COALESCE_MS apart (typing in a field, holding an arrow key) form one step.
  _historySnapshot(layout) {
    if (!layout) return null;
    const stable = value => {
      if (Array.isArray(value)) return value.map(stable);
      if (value && typeof value === 'object') {
        const out = {};
        for (const key of Object.keys(value).sort()) if (value[key] !== undefined) out[key] = stable(value[key]);
        return out;
      }
      return value;
    };
    const { updated_at, created_at, ...rest } = layout;
    return JSON.stringify(stable(rest));
  },

  _historyEntry(id) {
    this._history = this._history || {};
    if (!id) return null;
    if (!this._history[id]) this._history[id] = { undo: [], redo: [], base: null, at: 0 };
    return this._history[id];
  },

  _historyBaseline(layout) {
    const entry = this._historyEntry(layout?.id);
    if (!entry) return;
    entry.base = this._historySnapshot(layout);
    entry.at = 0;
    this._updateHistoryButtons();
  },

  _recordHistory() {
    const layout = this.currentLayout;
    const entry = this._historyEntry(layout?.id);
    if (!entry) return;
    const current = this._historySnapshot(layout);
    if (entry.base == null) { entry.base = current; this._updateHistoryButtons(); return; }
    if (current === entry.base) return;
    const now = Date.now();
    if (!(entry.undo.length && now - entry.at < 600)) {
      entry.undo.push(entry.base);
      if (entry.undo.length > 100) entry.undo.shift();
    }
    entry.redo = [];
    entry.base = current;
    entry.at = now;
    this._updateHistoryButtons();
  },

  _applyHistorySnapshot(snapshot) {
    const layout = this.currentLayout;
    if (!layout || !snapshot) return;
    const restored = { ...JSON.parse(snapshot), id: layout.id, created_at: layout.created_at, updated_at: layout.updated_at };
    const index = this.layouts.findIndex(l => l.id === layout.id);
    if (index >= 0) this.layouts[index] = restored;
    const ids = new Set((restored.widgets || []).map(w => w.id));
    this.selectedWidgetIds = (this.selectedWidgetIds || []).filter(id => ids.has(id));
    if (this.selectedWidgetId && !ids.has(this.selectedWidgetId)) this.selectedWidgetId = null;
    this.selectedWidget = this.selectedWidgetId ? restored.widgets.find(w => w.id === this.selectedWidgetId) : null;
    this.renderCanvas();
    this.renderProps();
    this.updateInfo();
    this.saveCurrent({ skipHistory: true }).catch(error => console.warn(error));
  },

  undo() {
    this._recordHistory();
    const entry = this._historyEntry(this.currentLayoutId);
    if (!entry || !entry.undo.length) return false;
    entry.redo.push(entry.base);
    entry.base = entry.undo.pop();
    entry.at = 0;
    this._applyHistorySnapshot(entry.base);
    this._updateHistoryButtons();
    return true;
  },

  redo() {
    this._recordHistory();
    const entry = this._historyEntry(this.currentLayoutId);
    if (!entry || !entry.redo.length) return false;
    entry.undo.push(entry.base);
    entry.base = entry.redo.pop();
    entry.at = 0;
    this._applyHistorySnapshot(entry.base);
    this._updateHistoryButtons();
    return true;
  },

  _updateHistoryButtons() {
    const entry = this._history?.[this.currentLayoutId];
    const undo = document.getElementById('btn-editor-undo');
    const redo = document.getElementById('btn-editor-redo');
    if (undo) undo.disabled = !entry?.undo?.length;
    if (redo) redo.disabled = !entry?.redo?.length;
  },

  deleteSelectedWidget() {
    // Immediate delete (no confirm) per the editor toolbar buttons.
    if (!this.selectedWidgetId) return;
    const layout = this.currentLayout;
    if (!layout) return;
    const doomed = new Set(this._selectionIds());
    layout.widgets = (layout.widgets || []).filter(w => !doomed.has(w.id));
    this.selectedWidgetIds = [];
    this.selectedWidgetId = null;
    this.selectedWidget = null;
    this.saveCurrent();
    if (this.el.publishStatus) this.el.publishStatus.textContent = `${doomed.size > 1 ? doomed.size + ' widgets' : 'Widget'} deleted — Ctrl+Z to undo`;
    this.renderCanvas();
    this.renderProps();
  },

  duplicateSelectedWidget() {
    if (!this.selectedWidgetId) return;
    const layout = this.currentLayout;
    if (!layout) return;
    const src = (layout.widgets || []).find(w => w.id === this.selectedWidgetId);
    if (!src) return;
    const id = (crypto && crypto.randomUUID) ? crypto.randomUUID() : ('w-' + Date.now() + '-' + Math.random().toString(36).slice(2, 8));
    const copy = JSON.parse(JSON.stringify(src));
    copy.id = id;
    copy.x = (src.x ?? 0) + 2;
    copy.y = (src.y ?? 0) + 2;
    layout.widgets = layout.widgets || [];
    layout.widgets.push(copy);
    this.selectedWidgetId = id;
    this.selectedWidget = copy;
    this.saveCurrent();
    this.renderCanvas();
    this.renderProps();
  },

  bringToFront() {
    if (!this.selectedWidgetId) return;
    const layout = this.currentLayout;
    if (!layout) return;
    const widgets = layout.widgets || [];
    const maxZ = widgets.reduce((m, w) => Math.max(m, w.z || 0), 0);
    const w = widgets.find(x => x.id === this.selectedWidgetId);
    if (!w) return;
    w.z = maxZ + 1;
    this.saveCurrent();
    this.renderCanvas();
  },

  sendToBack() {
    if (!this.selectedWidgetId) return;
    const layout = this.currentLayout;
    if (!layout) return;
    const widgets = layout.widgets || [];
    const target = widgets.find(x => x.id === this.selectedWidgetId);
    if (!target) return;
    // Send to back = drop the target to z=0 and bump every other
    // widget up by 1. The relative stacking order between the
    // remaining widgets is preserved; the target becomes the new
    // bottom of the stack. All z values stay >= 0 because we
    // started at 0 and only incremented.
    for (const w of widgets) {
      if (w.id === target.id) w.z = 0;
      else w.z = (Number(w.z) || 0) + 1;
    }
    this.saveCurrent();
    this.renderCanvas();
  },

  resetWidgetRotation() {
    if (!this.selectedWidgetId) return;
    const layout = this.currentLayout;
    if (!layout) return;
    const widget = (layout.widgets || []).find(w => w.id === this.selectedWidgetId);
    if (!widget) return;
    widget.props = widget.props || {};
    widget.props.rotation = 0;
    this.selectedWidget = widget;
    this.saveCurrent();
    this.renderCanvas();
    this.renderProps();
  },

  showContextMenu(x, y, widgetId) {
    // Auto-select the right-clicked widget so the user can act on it.
    const layout = this.currentLayout;
    if (layout) {
      const w = (layout.widgets || []).find(x => x.id === widgetId);
      if (w) {
        this.selectedWidgetId = widgetId;
        this.selectedWidget = w;
        this.paneMode = 'widget';
        this.renderProps();
      }
    }
    this.closeContextMenu();
    const menu = document.createElement('div');
    menu.className = 'interactive-context-menu';
    menu.dataset.ownWidget = widgetId;
    menu.innerHTML = `
      <button type="button" data-action="bring-front">⤴ Send to Front</button>
      <button type="button" data-action="send-back">⤵ Send to Back</button>
      <button type="button" data-action="reset-rotation">↻ Reset Rotation</button>
      <hr style="border:none;border-top:1px solid #444;margin:4px 0;">
      <button type="button" data-action="duplicate">⎘ Duplicate</button>
      <hr style="border:none;border-top:1px solid #444;margin:4px 0;">
      <button type="button" data-action="delete" class="interactive-context-danger">🗑 Delete</button>
    `;
    // Clamp position so menu doesn't overflow viewport.
    menu.style.left = `${x}px`;
    menu.style.top = `${y}px`;
    document.body.appendChild(menu);
    const r = menu.getBoundingClientRect();
    if (r.right > window.innerWidth) menu.style.left = `${Math.max(4, x - r.width)}px`;
    if (r.bottom > window.innerHeight) menu.style.top = `${Math.max(4, y - r.height)}px`;
    menu.addEventListener('click', e => {
      const btn = e.target.closest('button[data-action]');
      if (!btn) return;
      const action = btn.dataset.action;
      this.closeContextMenu();
      if (action === 'duplicate') this.duplicateSelectedWidget();
      else if (action === 'bring-front') this.bringToFront();
      else if (action === 'send-back') this.sendToBack();
      else if (action === 'reset-rotation') this.resetWidgetRotation();
      else if (action === 'delete') this.deleteSelectedWidget();
    });
  },

  closeContextMenu() {
    document.querySelectorAll('.interactive-context-menu').forEach(m => m.remove());
  },

  exportJSON() {
    const data = JSON.stringify(this.currentLayout, null, 2);
    const blob = new Blob([data], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `layout-${this.currentLayout?.name || 'export'}.json`;
    a.click();
    URL.revokeObjectURL(url);
  },
  async deleteCurrent() {
    if (!this.currentLayout || !this.currentLayout.id) return;
    this.requestDeleteLayout(this.currentLayout.id);
  },
  async deleteLayout(id, confirmed = false) {
    const layout = this.layouts.find(l => l.id === id);
    if (!layout) return;
    if (!confirmed) {
      this.requestDeleteLayout(id);
      return;
    }
    try {
      await API.deleteLayout(id);
      this.layouts = this.layouts.filter(l => l.id !== id);
      if (this.currentLayoutId === id) {
        this.currentLayoutId = null;
        this.currentLayout = null;
        const next = this._signageLayouts()[0];
        if (next) this.switchToLayout(next.id);
        else this.renderCanvas();
      }
      this.renderSidebar();
    } catch (e) { alert('Failed to delete: ' + e.message); }
  },

  openPreview() {
    if (!this.currentLayoutId) return;
    const url = `/preview.html?layout=${encodeURIComponent(this.currentLayoutId)}&preview=1&t=${Date.now()}`;
    if (this._previewWindow && !this._previewWindow.closed) {
      this._previewWindow.close();
    }
    this._previewWindow = window.open(url, 'screentra-cast-layout-preview');
    if (this._previewWindow) this._previewWindow.focus();
  },

  /** Import layouts from an Export JSON / Export All file. Each becomes a new layout (never overwrites one). */
  async importLayoutsFromFile(file) {
    const status = this.el.publishStatus;
    try {
      if (file.size > 20 * 1024 * 1024) throw new Error('The file is larger than 20 MB.');
      let data;
      try { data = JSON.parse(await file.text()); } catch (_e) { throw new Error('The file is not valid JSON.'); }
      const layouts = window.LayoutModel.prepareImport(data, this.layouts.map(l => l.name));
      const created = [];
      for (const layout of layouts) {
        const saved = await API.saveLayout(layout);
        this._normalizeLayout(saved);
        this.layouts.unshift(saved);
        created.push(saved);
      }
      this.renderSidebar();
      this.renderLayoutBrowser();
      if (created.length) this.switchToLayout(created[0].id);
      if (status) status.textContent = `Imported ${created.length} layout${created.length === 1 ? '' : 's'}`;
    } catch (e) {
      alert('Import failed: ' + (e?.message || e));
    }
  },

  exportAll() {
    const data = { layouts: this.layouts };
    const blob = new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `signage-export-${Date.now()}.json`;
    a.click();
    URL.revokeObjectURL(url);
  },

  esc(s) { return s == null ? '' : String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]); },

  // ================== Font Picker (text / clock / date / countdown) ==================
  // The font-picker.html iframe posts a { type: 'font-picked', cssValue }
  // message when the user clicks "Use This Font". We listen once on
  // the window and route the value into the active widget's
  // font_family prop. The iframe is opened by openFontPicker() below,
  // which is wired to the "Browse…" button next to the font_family
  // input in the props panel.
  _fontPickerMessageHandler: null,
  _fontPickerIframe: null,
  _fontPickerOverlay: null,
  _installedFonts: null,           // cached installed-fonts list
  _installedFontsAt: 0,           // ms timestamp
  _installedFontsCacheMs: 30000,  // refresh every 30s
  _installedFontsPromise: null,   // dedupe concurrent fetches

  // System-font shortcuts: always available, no install required.
  // Match the ids used by font-picker.html so the dropdown and the
  // picker show identical entries.
  _systemFontOptions: [
    { value: 'sans-serif', label: 'Sans Serif (browser default)', cssValue: 'sans-serif' },
    { value: 'serif', label: 'Serif (browser default)', cssValue: 'serif' },
    { value: 'monospace', label: 'Monospace (browser default)', cssValue: 'monospace' },
    { value: 'system-ui', label: 'System UI', cssValue: 'system-ui, -apple-system, "Segoe UI", Roboto, sans-serif' },
    { value: 'system-serif', label: 'System Serif', cssValue: 'Georgia, "Times New Roman", serif' },
    { value: 'system-mono', label: 'System Monospace', cssValue: '"SF Mono", Consolas, "Liberation Mono", monospace' },
  ],

  async _fetchInstalledFonts() {
    // Cache-bust after a font install: if the picker closed within
    // the last 5s, force a fresh fetch.
    var now = Date.now();
    if (this._installedFonts && this._installedFontsPromise == null &&
        (now - this._installedFontsAt) < this._installedFontsCacheMs) {
      return this._installedFonts;
    }
    if (this._installedFontsPromise) return this._installedFontsPromise;
    var self = this;
    this._installedFontsPromise = (async () => {
      try {
        var headers = {};
        try {
          var tok = localStorage.getItem('signage.adminToken');
          if (tok) headers['Authorization'] = 'Bearer ' + tok;
        } catch (_e) {}
        var r = await fetch('/api/fonts/installed', { headers: headers });
        if (!r.ok) throw new Error('HTTP ' + r.status);
        var list = await readEditorJsonBounded(r);
        // Make installed Google Fonts available to the editor canvas itself.
        // The picker iframe has its own @font-face rules, but those do not
        // cross the iframe boundary into the parent editor document.
        var faceStyle = document.getElementById('installed-font-faces');
        if (!faceStyle) {
          faceStyle = document.createElement('style');
          faceStyle.id = 'installed-font-faces';
          document.head.appendChild(faceStyle);
        }
        faceStyle.textContent = list.filter(function (f) {
          return f && f.family && f.weight && f.url;
        }).map(function (f) {
          var family = String(f.family).replace(/\\/g, '\\\\').replace(/"/g, '\\\\"');
          var url = String(f.url).replace(/"/g, '%22');
          return '@font-face{font-family:"' + family + '";font-style:normal;font-weight:' + Number(f.weight) + ';src:url("' + url + '") format("woff2");font-display:swap;}';
        }).join('\n');
        // Dedupe by family: the API returns one row per weight, but
        // the dropdown shows one row per family. Pick the first entry.
        var byFamily = {};
        for (var i = 0; i < list.length; i++) {
          var f = list[i];
          if (!byFamily[f.family]) byFamily[f.family] = f;
        }
        self._installedFonts = Object.keys(byFamily)
          .sort()
          .map(function (family) {
            var f = byFamily[family];
            return {
              value: '"' + family + '", sans-serif',
              label: family,
              cssValue: '"' + family + '", sans-serif',
              family: family,
            };
          });
        self._installedFontsAt = Date.now();
        return self._installedFonts;
      } catch (_e) {
        // Network failure: return whatever we had, or empty.
        return self._installedFonts || [];
      } finally {
        self._installedFontsPromise = null;
      }
    })();
    return this._installedFontsPromise;
  },

  // Render the <option> list for the font-family <select>. The
  // current value (whether it's a system, installed, or custom
  // CSS string) is preserved so the user sees their existing
  // choice highlighted.
  async _buildFontFamilyOptions(currentValue) {
    var opts = [];
    // Group header for system fonts.
    opts.push('<optgroup label="System">');
    for (var i = 0; i < this._systemFontOptions.length; i++) {
      var s = this._systemFontOptions[i];
      opts.push('<option value="' + this.esc(s.value) + '"' +
        (currentValue === s.value || currentValue === s.cssValue ? ' selected' : '') +
        '>' + this.esc(s.label) + '</option>');
    }
    opts.push('</optgroup>');
    // Installed fonts.
    var installed = await this._fetchInstalledFonts();
    if (installed && installed.length) {
      opts.push('<optgroup label="Installed (' + installed.length + ')">');
      var currentInInstalled = false;
      for (var j = 0; j < installed.length; j++) {
        var f = installed[j];
        var sel = currentValue === f.value ? ' selected' : '';
        if (sel) currentInInstalled = true;
        opts.push('<option value="' + this.esc(f.value) + '"' + sel + '>' + this.esc(f.label) + '</option>');
      }
      opts.push('</optgroup>');
    } else {
      opts.push('<optgroup label="Installed (none — click Browse to add fonts)"></optgroup>');
    }
    // Custom option for arbitrary CSS strings. Preserves the value
    // if it's not in any of the above groups so the user's existing
    // choice isn't lost.
    var isStandard = this._systemFontOptions.some(function (s) {
      return s.value === currentValue || s.cssValue === currentValue;
    }) || (installed && installed.some(function (f) { return f.value === currentValue; }));
    var customSel = (currentValue && !isStandard && !currentInInstalled) ? ' selected' : '';
    opts.push('<option value="__custom__"' + customSel + '>Custom…</option>');
    return opts.join('');
  },

  // Walk the props panel and populate every font-family select.
  // Called by renderLayoutWidgetProps after the panel HTML is in
  // place. Async because installed fonts are fetched.
  async _fillPrintButtonOptions(w) {
    if (!w || (w.type || w.widget_type) !== 'button') return;
    if ((w.props && w.props.action) !== 'print_label') return;
    const templateSelect = this.el.props && this.el.props.querySelector('[data-print-template-select]');
    const printerSelect = this.el.props && this.el.props.querySelector('[data-print-printer-select]');
    const warn = this.el.props && this.el.props.querySelector('[data-print-template-warn]');
    const captureTable = (this._ixDraft && this._ixDraft.table_id) || (this.currentLayout && this.currentLayout.data_capture && this.currentLayout.data_capture.table_id) || '';
    try {
      const [templatesRes, printersRes] = await Promise.all([
        fetch('/api/label-templates').then((r) => r.ok ? r.json() : { templates: [] }),
        fetch('/api/printers').then((r) => r.ok ? r.json() : { printers: [] }),
      ]);
      const templates = templatesRes.templates || [];
      const printers = printersRes.printers || [];
      if (templateSelect) {
        const current = (w.props && w.props.print_template_id) || '';
        templateSelect.innerHTML = '<option value="">— Choose a label template —</option>' + templates.map((t) => {
          const id = t.layout_id || t.id;
          return `<option value="${this.esc(id)}" ${id === current ? 'selected' : ''}>${this.esc(t.name || id)}</option>`;
        }).join('');
        const chosen = templates.find((t) => (t.layout_id || t.id) === current);
        if (warn) {
          if (chosen && chosen.table_id && captureTable && chosen.table_id !== captureTable) {
            warn.style.color = '#fde68a';
            warn.textContent = 'This template reads a different table than this layout saves to. The printed fields may be blank.';
          } else {
            warn.style.color = '#888';
            warn.textContent = 'Prints the record currently on this page. Static labels can print with no record.';
          }
        }
      }
      if (printerSelect) {
        const current = (w.props && w.props.print_printer_id) || '';
        printerSelect.innerHTML = '<option value="">— Choose a printer —</option>' + printers.map((p) => {
          const label = [p.client_name, p.model, p.serial].filter(Boolean).join(' · ');
          return `<option value="${this.esc(p.id)}" ${p.id === current ? 'selected' : ''}>${this.esc(label || p.id)}</option>`;
        }).join('');
      }
    } catch (_) {}
  },

  async _populateFontFamilySelects(E, w) {
    if (!E || !E.props) return;
    var selects = E.props.querySelectorAll('select.font-family-select');
    if (!selects.length) return;
    var live = (this.currentLayout?.widgets || []).find(function (x) { return x.id === w.id; }) || w;
    var currentValue = (live.props && (live.props.font_family || live.props.fontFamily)) || 'sans-serif';
    // Fetch options once; reuse for every select (the widget prop
    // forms only have one font-family select, but if there were
    // more they would share the same options).
    var optsHtml = await this._buildFontFamilyOptions(currentValue);
    for (var i = 0; i < selects.length; i++) {
      var sel = selects[i];
      // The select was rendered with __FONT_FAMILY_OPTIONS__ as
      // a placeholder text node; replace it with the real options.
      sel.innerHTML = optsHtml;
      // The existing [data-prop] change handler reads .value on
      // change and writes to live.props.font_family. We just need
      // to add a special case for "Custom…" — when the user picks
      // that, show the custom input.
      var customInput = E.props.querySelector('input[data-prop="font_family_custom"]');
      var customSelectId = sel.getAttribute('data-select-id');
      // The widget's font_family_custom input is unique per widget
      // (only one custom input per prop form), but if there were
      // multiple selects in the same form we'd need scoping.
      // Filter by data-select-id to be safe.
      var scopedCustom = E.props.querySelector('input[data-prop="font_family_custom"]');
      sel.addEventListener('change', (function (selectEl, customEl) {
        return function () {
          if (selectEl.value === '__custom__') {
            if (customEl) customEl.style.display = '';
            if (customEl) customEl.focus();
          } else {
            if (customEl) customEl.style.display = 'none';
          }
        };
      })(sel, scopedCustom));
      // If the current value is custom (not in any optgroup),
      // show the custom input on first render.
      if (sel.value === '__custom__' && customInput) {
        customInput.style.display = '';
      }
    }
  },

  // Called by openFontPicker() after the iframe closes (whether
  // the user picked a font or not). Refreshes every font-family
  // select in the open props panel so a newly-installed font
  // shows up immediately.
  async _refreshOpenFontFamilySelects() {
    var E = this.el;
    if (!E || !E.props) return;
    if (!this.selectedWidget) return;
    var w = this.selectedWidget;
    // Invalidate the installed-font cache so we re-fetch.
    this._installedFonts = null;
    this._installedFontsAt = 0;
    await this._populateFontFamilySelects(E, w);
  },

  openImagePlaylistPicker() {
    if (this._imagePickerOverlay) return;
    const widget = (this.currentLayout?.widgets || []).find(x => x.id === this.selectedWidgetId) || this.selectedWidget;
    if (!widget) return;
    const overlay = document.createElement('div');
    overlay.style.cssText = 'position:fixed;inset:0;background:rgba(0,0,0,.72);z-index:9999;display:flex;align-items:center;justify-content:center;';
    const box = document.createElement('div');
    box.style.cssText = 'width:min(760px,94vw);height:min(680px,90vh);background:var(--bg,#0d1117);border:1px solid var(--border,#30363d);border-radius:8px;overflow:hidden;display:flex;flex-direction:column;color:var(--text,#e6edf3);';
    box.innerHTML = '<div style="padding:10px 16px;border-bottom:1px solid var(--border,#30363d);display:flex;align-items:center;justify-content:space-between;background:var(--bg-card,#161b22);"><strong>Image Slideshow</strong><button type="button" data-image-picker-close style="padding:4px 10px;">×</button></div><div style="padding:12px 16px;border-bottom:1px solid var(--border,#30363d);"><input type="search" data-image-picker-search placeholder="Search saved images…" style="width:100%;box-sizing:border-box;padding:8px;border-radius:6px;background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div><div style="display:grid;grid-template-columns:1fr 1fr;gap:16px;min-height:0;flex:1;overflow:hidden;padding:14px 16px;"><section style="min-width:0;min-height:0;overflow:hidden;display:flex;flex-direction:column;"><h3 style="margin:0 0 8px;font-size:14px;">Saved images</h3><div data-image-picker-library style="overflow-y:auto;min-height:0;flex:1;"><small>Loading saved images…</small></div></section><section style="min-width:0;min-height:0;overflow:hidden;display:flex;flex-direction:column;"><h3 style="margin:0 0 8px;font-size:14px;">Slideshow</h3><div data-image-picker-playlist style="overflow-y:auto;min-height:0;flex:1;"></div></section></div>';
    overlay.appendChild(box); document.body.appendChild(overlay); this._imagePickerOverlay = overlay;
    const libraryBox = box.querySelector('[data-image-picker-library]'), playlistBox = box.querySelector('[data-image-picker-playlist]'), search = box.querySelector('[data-image-picker-search]');
    let files = [];
    const live = () => (this.currentLayout?.widgets || []).find(x => x.id === widget.id) || widget;
    const current = () => Array.isArray(live().props?.playlist) ? live().props.playlist : [];
    const commit = images => { const w = live(); w.props.playlist = images; w.props.url = images[0]?.url || ''; this.selectedWidget = w; this.saveCurrent(); this.renderCanvas(); this.renderProps(); render(); };
    const render = () => {
      const images = current(), query = String(search?.value || '').toLowerCase();
      const allDuration = Math.max(1, Number(live().props?.slide_duration) || 10);
      libraryBox.innerHTML = files.filter(f => String(f.name || '').toLowerCase().includes(query)).map(f => { const url = f.url || ('/uploads/images/' + f.name); const added = images.some(x => x.url === url); return `<div style="display:flex;align-items:center;gap:8px;padding:8px 0;border-bottom:1px solid rgba(148,163,184,.12);"><img src="${this.esc(url)}" style="width:72px;height:48px;object-fit:cover;background:#000;border-radius:4px;"><span style="flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;" title="${this.esc(f.name || url)}">${this.esc(f.name || url)}</span><button type="button" data-image-add-url="${this.esc(url)}" ${added ? 'disabled' : ''} style="padding:4px 8px;">${added ? 'Added' : 'Add'}</button><button type="button" data-image-delete-name="${this.esc(f.name || '')}" style="padding:4px 8px;">Delete</button></div>`; }).join('') || '<small style="color:#888;">No matching saved images.</small>';
      playlistBox.innerHTML = '<div style="display:flex;align-items:center;gap:8px;padding:6px 0 10px;"><label style="flex:1;">All images default (seconds)<input type="number" data-image-all-duration value="' + allDuration + '" min="1" max="3600" step="1" style="width:100%;padding:5px;margin-top:3px;"></label><button type="button" data-image-apply-all style="padding:5px 8px;align-self:end;">Apply to all</button></div>' + images.map((x, i) => `<div style="display:flex;align-items:center;gap:8px;padding:8px 0;border-bottom:1px solid rgba(148,163,184,.12);"><img src="${this.esc(x.url || '')}" style="width:72px;height:48px;object-fit:cover;background:#000;border-radius:4px;"><span style="flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${i + 1}. ${this.esc(x.name || x.url)}</span><label style="font-size:11px;white-space:nowrap;">Seconds<input type="number" data-image-duration-index="${i}" value="${Math.max(1, Number(x.duration) || allDuration)}" min="1" max="3600" step="1" style="display:block;width:68px;padding:4px;"></label><button type="button" data-image-remove-index="${i}" style="padding:4px 8px;">Remove</button></div>`).join('') || '<small style="color:#888;">Slideshow is empty.</small>';
    };
    playlistBox.onclick = e => {
      const apply = e.target.closest('[data-image-apply-all]');
      if (apply) { const value = Math.max(1, Math.min(3600, Number(playlistBox.querySelector('[data-image-all-duration]').value) || 10)); const images = current().slice().map(x => ({ ...x, duration: value })); const w = live(); w.props.slide_duration = value; commit(images); return; }
      const b = e.target.closest('[data-image-remove-index]');
      if (!b) return;
      const images = current().slice(); images.splice(Number(b.dataset.imageRemoveIndex), 1); commit(images);
    };
    playlistBox.onchange = e => {
      const input = e.target.closest('[data-image-duration-index]');
      if (!input) return;
      const images = current().slice(), index = Number(input.dataset.imageDurationIndex);
      if (!images[index]) return;
      images[index].duration = Math.max(1, Math.min(3600, Number(input.value) || 10));
      commit(images);
    };
    libraryBox.onclick = async e => {
      const add = e.target.closest('[data-image-add-url]');
      if (add) { const url = add.dataset.imageAddUrl, f = files.find(x => (x.url || ('/uploads/images/' + x.name)) === url); const images = current().slice(); if (!images.some(x => x.url === url)) images.push({ name: f?.name || url, url, duration: Math.max(1, Number(live().props?.slide_duration) || 10) }); commit(images); return; }
      const del = e.target.closest('[data-image-delete-name]');
      if (!del) return;
      const name = del.dataset.imageDeleteName;
      if (!name || !window.confirm('Delete this saved image?')) return;
      try { await API.deleteFile('images', name); files = files.filter(f => f.name !== name); const url = '/uploads/images/' + name; commit(current().slice().filter(x => x.url !== url)); } catch (_) { window.alert('Unable to delete the saved image.'); }
    };
    if (search) search.oninput = render;
    const close = () => { overlay.remove(); this._imagePickerOverlay = null; };
    box.querySelector('[data-image-picker-close]').onclick = close; overlay.onclick = e => { if (e.target === overlay) close(); };
    API.listFiles('images').then(rows => { files = Array.isArray(rows) ? rows : []; render(); }).catch(() => { files = []; render(); });
  },

  openVideoPlaylistPicker() {
    if (this._videoPickerOverlay) return;
    const widget = (this.currentLayout?.widgets || []).find(x => x.id === this.selectedWidgetId) || this.selectedWidget;
    if (!widget) return;
    const overlay = document.createElement('div');
    overlay.style.cssText = 'position:fixed;inset:0;background:rgba(0,0,0,.72);z-index:9999;display:flex;align-items:center;justify-content:center;';
    const box = document.createElement('div');
    box.style.cssText = 'width:min(760px,94vw);height:min(680px,90vh);background:var(--bg,#0d1117);border:1px solid var(--border,#30363d);border-radius:8px;overflow:hidden;display:flex;flex-direction:column;color:var(--text,#e6edf3);';
    box.innerHTML = '<div style="padding:10px 16px;border-bottom:1px solid var(--border,#30363d);display:flex;align-items:center;justify-content:space-between;background:var(--bg-card,#161b22);"><strong>Video Playlist</strong><button type="button" data-video-picker-close style="padding:4px 10px;border-radius:4px;border:1px solid var(--border,#30363d);background:var(--bg-elev,#21262d);color:var(--text,#e6edf3);cursor:pointer;">×</button></div><div style="padding:12px 16px;border-bottom:1px solid var(--border,#30363d);"><input type="search" data-video-picker-search placeholder="Search saved videos…" style="width:100%;box-sizing:border-box;padding:8px;border-radius:6px;border:1px solid var(--border,#30363d);background:var(--bg,#0d1117);color:var(--text,#e6edf3);"></div><div style="display:grid;grid-template-columns:1fr 1fr;gap:16px;min-height:0;flex:1;overflow:hidden;padding:14px 16px;"><section style="min-width:0;min-height:0;overflow:hidden;display:flex;flex-direction:column;"><h3 style="margin:0 0 8px;font-size:14px;">Saved videos</h3><div data-video-picker-library style="overflow-y:auto;min-height:0;flex:1;"><small>Loading saved videos…</small></div></section><section style="min-width:0;min-height:0;overflow:hidden;display:flex;flex-direction:column;"><h3 style="margin:0 0 8px;font-size:14px;">Playlist</h3><div data-video-picker-playlist style="overflow-y:auto;min-height:0;flex:1;"></div></section></div>';
    overlay.appendChild(box); document.body.appendChild(overlay); this._videoPickerOverlay = overlay;
    const libraryBox = box.querySelector('[data-video-picker-library]'), playlistBox = box.querySelector('[data-video-picker-playlist]'), search = box.querySelector('[data-video-picker-search]');
    let files = [];
    const live = () => (this.currentLayout?.widgets || []).find(x => x.id === widget.id) || widget;
    const current = () => Array.isArray(live().props?.playlist) ? live().props.playlist : [];
    const commit = tracks => { const w = live(); w.props.playlist = tracks; w.props.url = tracks[0]?.url || ''; this.selectedWidget = w; this.saveCurrent(); this.renderCanvas(); this.renderProps(); render(); };
    const hydrateVideoThumbs = root => {
      root.querySelectorAll('[data-video-thumb-url]').forEach(holder => {
        if (holder.dataset.thumbReady) return;
        holder.dataset.thumbReady = '1';
        const video = document.createElement('video');
        video.src = holder.dataset.videoThumbUrl;
        video.preload = 'auto';
        video.muted = true;
        video.playsInline = true;
        video.controls = false;
        video.style.cssText = 'width:100%;height:100%;object-fit:cover;display:block;background:#000;';
        video.addEventListener('loadeddata', () => { video.currentTime = 0; }, { once: true });
        video.addEventListener('seeked', () => video.pause(), { once: true });
        video.addEventListener('error', () => { holder.textContent = 'No preview'; holder.style.color = '#888'; holder.style.fontSize = '11px'; }, { once: true });
        holder.replaceChildren(video);
      });
    };
    const render = () => {
      const tracks = current();
      const query = String(search?.value || '').toLowerCase();
      libraryBox.innerHTML = files.filter(f => String(f.name || '').toLowerCase().includes(query)).map(f => {
        const i = files.indexOf(f);
        const url = f.url || ('/uploads/videos/' + f.name);
        const added = tracks.some(t => t.url === url);
        return `<div style="display:flex;align-items:center;gap:10px;padding:8px 0;border-bottom:1px solid rgba(148,163,184,.12);"><div data-video-thumb-url="${this.esc(url)}" style="width:88px;height:50px;flex:0 0 88px;border-radius:4px;overflow:hidden;background:#000;display:grid;place-items:center;color:#666;font-size:18px;">▶</div><span style="flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;" title="${this.esc(f.name || url)}">${this.esc(f.name || url)}</span><button type="button" data-video-add-index="${i}" ${added ? 'disabled' : ''} style="padding:4px 8px;">${added ? 'Added' : 'Add'}</button><button type="button" data-video-delete-index="${i}" title="Delete from server" style="padding:4px 8px;color:#dc2626;">🗑</button></div>`;
      }).join('') || '<small style="color:#888;">No matching saved videos.</small>';
      playlistBox.innerHTML = tracks.map((t, i) => `<div style="display:flex;align-items:center;gap:10px;padding:8px 0;border-bottom:1px solid rgba(148,163,184,.12);"><div data-video-thumb-url="${this.esc(t.url || '')}" style="width:88px;height:50px;flex:0 0 88px;border-radius:4px;overflow:hidden;background:#000;display:grid;place-items:center;color:#666;font-size:18px;">▶</div><span style="flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;" title="${this.esc(t.name || t.url)}">${i + 1}. ${this.esc(t.name || t.url)}</span><label style="display:flex;flex-direction:column;gap:2px;font-size:11px;color:#aaa;flex:0 0 118px;">Wait after<input type="text" data-video-wait-index="${i}" value="${this.esc(t.wait_after == null ? '' : String(t.wait_after))}" placeholder="0 or 1-10secs" title="Seconds, or a range such as 1-10secs" style="width:100%;box-sizing:border-box;padding:4px;border-radius:4px;border:1px solid var(--border,#30363d);background:var(--bg-elev,#21262d);color:var(--text,#e6edf3);"></label><button type="button" data-video-remove-index="${i}" style="padding:4px 8px;">Remove</button></div>`).join('') || '<small style="color:#888;">Playlist is empty.</small>';
      hydrateVideoThumbs(box);
    };
    libraryBox.onclick = e => { const button = e.target.closest('[data-video-delete-index]'); if (button) { const f = files[Number(button.dataset.videoDeleteIndex)]; if (!f) return; const name = f.name || ''; const url = f.url || ('/uploads/videos/' + name); const otherWidgets = (this.currentLayout?.widgets || []).filter(w => w.id !== widget.id && w.props?.playlist?.some(t => t.url === url)); const msg = otherWidgets.length ? 'WARNING: This video is also used in ' + otherWidgets.length + ' other widget(s) in this layout. Those will show a blank slot.' : ''; if (!confirm('Delete "' + name + '" from the server? This cannot be undone.' + (msg ? '\n\n' + msg : ''))) return; API.deleteFile('videos', name).then(() => { files = files.filter(x => x.name !== name); if (current().some(t => t.url === url)) { const w = live(); w.props.playlist = w.props.playlist.filter(t => t.url !== url); if (!w.props.playlist.length) w.props.url = ''; this.selectedWidget = w; this.saveCurrent(); } render(); }).catch(err => { alert('Delete failed: ' + (err?.message || err)); }); } else { const button = e.target.closest('[data-video-add-index]'); if (!button) return; const f = files[Number(button.dataset.videoAddIndex)]; if (!f) return; const url = f.url || ('/uploads/videos/' + f.name); const tracks = current().slice(); if (!tracks.some(t => t.url === url)) tracks.push({ name: f.name || url, url }); commit(tracks); } };
    playlistBox.onclick = e => { const button = e.target.closest('[data-video-remove-index]'); if (!button) return; const tracks = current().slice(); tracks.splice(Number(button.dataset.videoRemoveIndex), 1); commit(tracks); };
    playlistBox.onchange = e => { const input = e.target.closest('[data-video-wait-index]'); if (!input) return; const tracks = current().slice(); const index = Number(input.dataset.videoWaitIndex); if (!tracks[index]) return; const value = String(input.value || '').trim(); tracks[index] = { ...tracks[index] }; if (value) tracks[index].wait_after = value; else delete tracks[index].wait_after; commit(tracks); };
    if (search) search.oninput = render;
    const close = () => { overlay.remove(); this._videoPickerOverlay = null; };
    box.querySelector('[data-video-picker-close]').onclick = close; overlay.onclick = e => { if (e.target === overlay) close(); };
    API.listFiles('videos').then(rows => { files = Array.isArray(rows) ? rows : []; render(); }).catch(() => { files = []; render(); });
  },

  openFontPicker() {
    // Don't double-open.
    if (this._fontPickerIframe) return;
    const overlay = document.createElement('div');
    overlay.style.cssText = 'position:fixed;inset:0;background:rgba(0,0,0,0.7);z-index:9999;display:flex;align-items:center;justify-content:center;';
    const box = document.createElement('div');
    box.style.cssText = 'width:min(900px,95vw);height:min(700px,90vh);background:var(--bg,#0d1117);border:1px solid var(--border,#30363d);border-radius:8px;overflow:hidden;display:flex;flex-direction:column;';
    const header = document.createElement('div');
    header.style.cssText = 'padding:10px 16px;border-bottom:1px solid var(--border,#30363d);display:flex;align-items:center;justify-content:space-between;background:var(--bg-card,#161b22);';
    header.innerHTML = '<span style="font-weight:600;color:var(--text,#e6edf3);">Font Picker</span><button type="button" id="font-picker-close" style="padding:4px 10px;border-radius:4px;border:1px solid var(--border,#30363d);background:var(--bg-elev,#21262d);color:var(--text,#e6edf3);cursor:pointer;">×</button>';
    const props = (this.selectedWidget && this.selectedWidget.props) || {};
    const current = props.font_family || props.fontFamily || 'sans-serif';
    const iframe = document.createElement('iframe');
    iframe.src = '/font-picker.html?current=' + encodeURIComponent(current);
    iframe.style.cssText = 'flex:1;border:0;background:transparent;';
    box.appendChild(header);
    box.appendChild(iframe);
    overlay.appendChild(box);
    document.body.appendChild(overlay);
    this._fontPickerIframe = iframe;
    this._fontPickerOverlay = overlay;
    const self = this;
    const E = this.el;
    const close = () => {
      window.removeEventListener('message', self._fontPickerMessageHandler);
      if (self._fontPickerOverlay && self._fontPickerOverlay.parentNode) {
        self._fontPickerOverlay.parentNode.removeChild(self._fontPickerOverlay);
      }
      self._fontPickerIframe = null;
      self._fontPickerOverlay = null;
      self._fontPickerMessageHandler = null;
    };
    self._fontPickerMessageHandler = (ev) => {
      const data = ev.data || {};
      if (data && data.type === 'font-picked' && data.cssValue) {
        if (self.selectedWidget) {
          if (!self.selectedWidget.props) self.selectedWidget.props = {};
          // Clear the legacy fontFamily so future saves don't keep it.
          delete self.selectedWidget.props.fontFamily;
          self.selectedWidget.props.font_family = data.cssValue;
          // Update the font-family <select> in the props panel so
          // the user sees the picked value as the selected option.
          // If the cssValue isn't in any optgroup (e.g. a custom
          // string the user typed in the picker), we add it as a
          // temporary option and select it; the user can still see
          // and edit it via the Custom... fallback.
          const select = E && E.props && E.props.querySelector && E.props.querySelector('select[data-prop="font_family"]');
          if (select) {
            // Try to find an existing option matching the picked value.
            var found = false;
            for (var oi = 0; oi < select.options.length; oi++) {
              if (select.options[oi].value === data.cssValue) {
                select.selectedIndex = oi;
                found = true;
                break;
              }
            }
            if (!found) {
              // Insert a temporary option and select it.
              var opt = document.createElement('option');
              opt.value = data.cssValue;
              opt.textContent = data.cssValue;
              // Put it before the __custom__ option so it shows up.
              var customOpt = Array.from(select.options).find(function (o) { return o.value === '__custom__'; });
              if (customOpt) select.insertBefore(opt, customOpt);
              else select.appendChild(opt);
              opt.selected = true;
              // Hide the custom input — the picker-supplied value
              // is shown in the select itself.
              const customInput = E && E.props && E.props.querySelector('input[data-prop="font_family_custom"]');
              if (customInput) customInput.style.display = 'none';
            }
          }
          self.saveCurrent();
          self.renderCanvas();
        }
        close();
        onPickerClose();
      }
    };
    window.addEventListener('message', self._fontPickerMessageHandler);
    // Close button + overlay click + refresh select on close so any
    // newly-installed font is reflected in the open dropdown.
    const onPickerClose = () => {
      // Refresh the open select with the latest installed list.
      // We don't await — the UI updates as soon as the fetch
      // resolves. If the picker was used to install a new font,
      // the user's pick is preserved by the message handler above.
      self._refreshOpenFontFamilySelects();
    };
    const closeBtn = header.querySelector('#font-picker-close');
    if (closeBtn) closeBtn.addEventListener('click', () => { close(); onPickerClose(); });
    overlay.addEventListener('click', (e) => {
      if (e.target === overlay) {
        close();
        onPickerClose();
      }
    });
  },
};
