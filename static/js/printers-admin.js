/* Printers admin: scan clients, add discovered QL printers, sizes, retention. */
(function () {
  'use strict';
  const esc = (s) => String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const root = () => document.getElementById('printers-root');
  const S = { search: '', group: false, printers: [], groups: [], sizes: [], discovered: {}, settings: null, selected: null, jobs: [], sizesOpen: false, clients: [] };

  async function api(method, url, body) {
    const init = { method, headers: {} };
    if (body !== undefined) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(body); }
    const res = await fetch(url, init);
    const text = await res.text();
    let data; try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!res.ok) throw new Error((data && data.error) || ('HTTP ' + res.status));
    return data;
  }

  function flash(msg, bad) {
    const el = document.getElementById('pr-flash');
    if (!el) return;
    el.textContent = msg || '';
    el.style.color = bad ? '#fca5a5' : '#86efac';
  }

  function sizeLabel(id) {
    const s = S.sizes.find((x) => x.id === id);
    if (!s) return id || '—';
    return (s.dk_code ? s.dk_code + ' ' : '') + s.name + (s.verified ? '' : ' (unverified)');
  }

  async function load() {
    if (!root()) return;
    try {
      const [printers, sizes, settings, discovered, clients] = await Promise.all([
        api('GET', '/api/printers' + (S.search ? '?search=' + encodeURIComponent(S.search) : '') + (S.group ? (S.search ? '&' : '?') + 'group=client' : '')),
        api('GET', '/api/label-sizes'),
        api('GET', '/api/print-settings'),
        api('GET', '/api/printers/discovered'),
        api('GET', '/api/clients').catch(() => ([])),
      ]);
      S.printers = printers.printers || [];
      S.groups = printers.groups || [];
      S.sizes = sizes.sizes || [];
      S.settings = settings;
      S.discovered = discovered.clients || {};
      S.clients = Array.isArray(clients) ? clients : (clients.clients || []);
      render();
    } catch (e) {
      root().innerHTML = '<p>' + esc(e.message) + '</p>';
    }
  }

  function printerRows(list) {
    return list.map((p) => `<tr data-printer="${esc(p.id)}">
      <td>${esc(p.client_name || p.client_id)}</td>
      <td>${esc(p.model || 'QL')}</td>
      <td>${esc(p.serial)}</td>
      <td>${esc(p.connection || 'usb')}</td>
      <td>${esc(p.status)}${p.editor_lite_hint ? ' · check Editor Lite is off' : ''}</td>
      <td>${p.kind === 'standard' ? esc((p.default_media || 'letter') + (p.color_supported ? ' · color' : ' · greyscale') + (p.duplex_supported ? ' · duplex' : '')) : esc(sizeLabel(p.detected_size_id) || ((p.detected_width_mm || '') + ' mm'))}</td>
      <td>${p.kind === 'standard' ? esc((p.capabilities && p.capabilities.media_ready && p.capabilities.media_ready[0]) || p.default_media || '—') : esc(sizeLabel(p.effective_size_id))}</td>
      <td>${esc(p.last_seen || '—')}</td>
      <td>${esc(p.last_print_result || '—')}</td>
      <td><button type="button" class="btn btn-secondary btn-sm" data-open="${esc(p.id)}">Settings</button></td>
    </tr>`).join('') || '<tr><td colspan="10">No printers added yet. Scan, then add a discovered printer.</td></tr>';
  }

  function discoveredHtml() {
    const blocks = Object.entries(S.discovered).map(([client, report]) => {
      const printers = (report && report.printers) || [];
      if (!printers.length) return `<div><strong>${esc(client)}</strong>: none found</div>`;
      return `<div style="margin:.4rem 0;"><strong>${esc(client)}</strong> ${printers.map((p) =>
        `<button type="button" class="btn btn-secondary btn-sm" data-add-client="${esc(client)}" data-add-serial="${esc(p.serial)}" data-add-model="${esc(p.model || 'QL-800')}" data-add-vid="${esc(p.vendor_id || '04f9')}" data-add-pid="${esc(p.product_id || '')}" data-add-kind="${esc(p.kind || 'ql')}" data-add-uri="${esc(p.uri || '')}" data-add-connection="${esc(p.connection || 'usb')}" data-add-caps="${esc(JSON.stringify({ color_supported: !!p.color_supported, duplex_supported: !!p.duplex_supported, media_supported: p.media_supported || [], media_ready: p.media_ready || [], document_formats: p.document_formats || [], model: p.model || '', uri: p.uri || '' }))}">Add ${esc(p.model || 'printer')} ${esc(p.serial)}${p.kind === 'standard' ? ' · ' + esc(p.uri || 'IPP') : ''}</button>`
      ).join(' ')}</div>`;
    }).join('');
    return blocks || '<div style="color:var(--text-dim,#888);">Scan to look for USB printers on online clients.</div>';
  }

  function render() {
    const list = S.group ? [] : S.printers;
    const grouped = S.group ? S.groups.map((g) => `<h3>${esc(g.client_name || g.client_id)}</h3><table class="dt-grid"><thead><tr><th>Client</th><th>Model</th><th>Serial</th><th>Conn</th><th>Status</th><th>Detected roll</th><th>Effective roll</th><th>Last seen</th><th>Last print</th><th></th></tr></thead><tbody>${printerRows(g.printers || [])}</tbody></table>`).join('') : '';
    root().innerHTML = `<div>
      <h2 style="margin:0 0 .25rem;">Printers</h2>
      <p style="margin:0 0 1rem;color:var(--text-dim,#888);">Brother QL-800 label printers on kiosk clients. Scan first, then add a discovered printer. Office printers can be added by IP through a chosen player. Job history never includes field values. <button type="button" class="btn btn-secondary btn-sm" id="pr-edit-labels">Edit label templates in Templates</button></p>
      <div id="pr-flash" role="status" style="min-height:1.2em;margin-bottom:.75rem;"></div>
      <div class="sys-card" style="padding:1rem 1.25rem;margin-bottom:1rem;display:flex;gap:.5rem;flex-wrap:wrap;align-items:center;">
        <input id="pr-search" placeholder="Search client, model, serial, or roll" value="${esc(S.search)}" style="flex:1;min-width:220px;padding:.45rem .6rem;">
        <button type="button" class="btn btn-secondary" id="pr-group">${S.group ? 'Flat list' : 'Group by client'}</button>
        <button type="button" class="btn btn-primary" id="pr-scan">Scan for printers</button>
      </div>
      <div class="sys-card" style="padding:1rem 1.25rem;margin-bottom:1rem;display:flex;gap:.5rem;flex-wrap:wrap;align-items:center;">
        <select id="pr-probe-client" style="min-width:180px;padding:.45rem .6rem;">${(S.clients || []).map((c) => `<option value="${esc(c.id || c.client_id)}">${esc(c.name || c.id || c.client_id)}</option>`).join('')}</select>
        <input id="pr-probe-host" placeholder="Office printer IP or hostname" style="flex:1;min-width:220px;padding:.45rem .6rem;">
        <button type="button" class="btn btn-secondary" id="pr-probe">Add by IP</button>
      </div>
      <div class="sys-card" style="padding:1rem 1.25rem;margin-bottom:1rem;">
        <div style="font-weight:600;margin-bottom:.5rem;">Discovered (not yet added)</div>
        ${discoveredHtml()}
      </div>
      <div class="sys-card" style="padding:1rem 1.25rem;margin-bottom:1rem;overflow:auto;">
        ${S.group ? grouped : `<table class="dt-grid"><thead><tr><th>Client</th><th>Model</th><th>Serial</th><th>Conn</th><th>Status</th><th>Detected roll</th><th>Effective roll</th><th>Last seen</th><th>Last print</th><th></th></tr></thead><tbody>${printerRows(list)}</tbody></table>`}
      </div>
      <div id="pr-detail"></div>
      <details class="sys-collapsible" id="pr-sizes" style="margin-bottom:1rem;" ${S.sizesOpen ? 'open' : ''}>
        <summary>
          <span class="sys-collapsible-title">Label sizes</span>
          <span class="sys-collapsible-hint">${esc(S.sizes.length === 1 ? '1 size' : S.sizes.length + ' sizes')}</span>
        </summary>
        <div class="sys-collapsible-body" style="overflow:auto;">
          <table class="dt-grid"><thead><tr><th>Name</th><th>DK</th><th>Kind</th><th>mm</th><th>Printable dots</th><th>Status</th><th></th></tr></thead>
          <tbody>${S.sizes.map((s) => `<tr>
            <td>${esc(s.name)}</td><td>${esc(s.dk_code || '—')}</td><td>${esc(s.kind)}</td>
            <td>${esc(s.width_mm)} × ${esc(s.length_mm || s.default_length_mm || 'cont')}</td>
            <td>${esc(s.printable_w)} × ${esc(s.printable_l || 'cont')}</td>
            <td>${s.builtin ? 'built-in' : 'custom'}${s.verified ? '' : ' · unverified'}${s.archived_at ? ' · archived' : ''}</td>
            <td>${s.builtin ? 'read-only' : `<button type="button" class="btn btn-secondary btn-sm" data-archive-size="${esc(s.id)}">Archive</button> <button type="button" class="btn btn-secondary btn-sm" data-del-size="${esc(s.id)}">Delete</button>`}</td>
          </tr>`).join('')}</tbody></table>
          <div style="margin-top:.75rem;display:flex;gap:.4rem;flex-wrap:wrap;">
            <input id="pr-size-name" placeholder="Custom size name">
            <input id="pr-size-w" placeholder="Width mm" style="width:7rem;">
            <input id="pr-size-l" placeholder="Length mm" style="width:7rem;">
            <select id="pr-size-kind"><option value="die_cut">Die-cut</option><option value="continuous">Continuous</option><option value="round">Round</option></select>
            <button type="button" class="btn btn-secondary" id="pr-size-add">Add custom size</button>
          </div>
        </div>
      </details>
      <div class="sys-card" style="padding:1rem 1.25rem;">
        <div style="font-weight:600;margin-bottom:.5rem;">Retention</div>
        <label>Keep job images after finish (hours, 0 = delete immediately, max 24)
          <input id="pr-img-hours" type="number" min="0" max="24" value="${esc(S.settings && S.settings.image_retain_hours)}">
        </label>
        <label>Keep job history (days)
          <input id="pr-hist-days" type="number" min="1" max="365" value="${esc(S.settings && S.settings.history_retain_days)}">
        </label>
        <button type="button" class="btn btn-primary" id="pr-save-settings">Save retention</button>
      </div>
    </div>`;
    bind();
  }

  async function openPrinter(id) {
    const p = await api('GET', '/api/printers/' + encodeURIComponent(id));
    S.selected = p;
    const templates = await api('GET', '/api/label-templates').catch(() => ({ templates: [] }));
    const standard = p.kind === 'standard';
    const sizeOpts = S.sizes.filter((s) => !s.archived_at && (standard ? (s.kind === 'page' || s.kind === 'sheet') : (s.kind !== 'page' && s.kind !== 'sheet'))).map((s) => `<option value="${esc(s.id)}" ${p.override_size_id === s.id ? 'selected' : ''}>${esc(sizeLabel(s.id))}</option>`).join('');
    const tmplOpts = (templates.templates || []).map((t) => `<option value="${esc(t.layout_id)}" ${p.default_template_id === t.layout_id ? 'selected' : ''}>${esc(t.name)}</option>`).join('');
    const caps = p.capabilities || {};
    const mediaReady = (caps.media_ready || []).join(', ') || p.default_media || 'letter';
    document.getElementById('pr-detail').innerHTML = `<div class="sys-card" style="padding:1rem 1.25rem;margin-bottom:1rem;">
      <h3>${esc(p.model)} on ${esc(p.client_name || p.client_id)}</h3>
      ${standard ? `<p>Tied player: ${esc(p.client_name || p.client_id)}. ${esc(p.uri || '')}.</p>
      <p>Detected: media ${esc(mediaReady)}; ${p.color_supported ? 'color' : 'greyscale'}; ${p.duplex_supported ? 'duplex available' : 'simplex'}; label jobs stay one-sided.</p>
      <label>Paper <select id="pr-media"><option value="letter" ${p.default_media !== 'a4' ? 'selected' : ''}>Letter</option><option value="a4" ${p.default_media === 'a4' ? 'selected' : ''}>A4</option></select></label>
      <label>Media override <select id="pr-override"><option value="">Detected paper</option>${sizeOpts}</select></label>
      <label>Sheet cursor <input id="pr-cursor" type="number" min="0" value="${esc(p.sheet_cursor || 0)}" style="width:5rem;"></label>
      <button type="button" class="btn btn-secondary btn-sm" id="pr-cursor-reset">Reset cursor</button>
      ${p.color_supported ? `<label><input type="checkbox" id="pr-color" ${p.print_color !== false ? 'checked' : ''}> Print in color</label>` : '<p>This printer prints greyscale.</p>'}` : `
      <label>Roll override <select id="pr-override"><option value="">Detected roll</option>${sizeOpts}</select></label>
      <label><input type="checkbox" id="pr-cut" ${p.auto_cut ? 'checked' : ''}> Auto-cut</label>
      <label>Cut every <input id="pr-cut-every" type="number" min="1" max="255" value="${esc(p.cut_every || 1)}" style="width:5rem;"> labels (continuous)</label>`}
      <label>Default template <select id="pr-template"><option value="">Test label</option>${tmplOpts}</select> <span id="pr-template-status" role="status" style="margin-left:.4rem;font-size:.85rem;"></span></label>
      <label><input type="checkbox" id="pr-scale" ${p.scale_to_fit ? 'checked' : ''}> Scale to fit on mismatch</label>
      <label><input type="checkbox" id="pr-enabled" ${p.enabled ? 'checked' : ''}> Enabled</label>
      <div style="display:flex;gap:.4rem;flex-wrap:wrap;margin:.6rem 0;">
        <button type="button" class="btn btn-primary" id="pr-save">Save printer</button>
        <button type="button" class="btn btn-secondary" id="pr-test">Test print</button>
        <button type="button" class="btn btn-secondary" id="pr-scan-one">Scan this client</button>
        <button type="button" class="btn btn-secondary" id="pr-remove">Remove</button>
      </div>
      <div style="font-weight:600;">Recent jobs</div>
      <table class="dt-grid"><thead><tr><th>Time</th><th>Status</th><th>Trigger</th><th>Error</th><th></th></tr></thead>
      <tbody>${(p.recent_jobs || []).map((j) => `<tr><td>${esc(j.created_at)}</td><td>${esc(j.status)}</td><td>${esc(j.trigger)}</td><td>${esc(j.error_code || j.error_text || '')}</td><td><button type="button" class="btn btn-secondary btn-sm" data-reprint="${esc(j.id)}">Reprint</button></td></tr>`).join('') || '<tr><td colspan="5">No jobs yet.</td></tr>'}</tbody></table>
    </div>`;
    let savedTemplateId = p.default_template_id || '';
    let templateSaveSeq = 0;
    const templateSelect = document.getElementById('pr-template');
    const templateStatus = document.getElementById('pr-template-status');
    function setTemplateStatus(msg, bad) {
      if (!templateStatus) return;
      templateStatus.textContent = msg || '';
      templateStatus.style.color = bad ? '#fca5a5' : '#86efac';
    }
    templateSelect.onchange = async () => {
      const next = templateSelect.value || '';
      const seq = ++templateSaveSeq;
      setTemplateStatus('Saving…', false);
      try {
        await api('PATCH', '/api/printers/' + id, { default_template_id: next || null });
        if (seq !== templateSaveSeq) return;
        savedTemplateId = next;
        if (S.selected && S.selected.id === id) S.selected.default_template_id = next || null;
        setTemplateStatus('Saved', false);
      } catch (e) {
        if (seq !== templateSaveSeq) return;
        templateSelect.value = savedTemplateId;
        setTemplateStatus(e.message || 'Could not save', true);
      }
    };
    document.getElementById('pr-save').onclick = async () => {
      try {
        const body = {
          override_size_id: document.getElementById('pr-override').value || null,
          default_template_id: document.getElementById('pr-template').value || null,
          scale_to_fit: document.getElementById('pr-scale').checked,
          enabled: document.getElementById('pr-enabled').checked,
        };
        if (p.kind === 'standard') {
          body.default_media = document.getElementById('pr-media').value;
          body.sheet_cursor = Number(document.getElementById('pr-cursor').value || 0);
          const color = document.getElementById('pr-color');
          if (color) body.print_color = color.checked;
        } else {
          body.auto_cut = document.getElementById('pr-cut').checked;
          body.cut_every = Number(document.getElementById('pr-cut-every').value || 1);
        }
        await api('PATCH', '/api/printers/' + id, body);
        savedTemplateId = document.getElementById('pr-template').value || '';
        flash('Printer saved');
        load();
      } catch (e) { flash(e.message, true); }
    };
    const testBtn = document.getElementById('pr-test');
    if (testBtn) testBtn.onclick = async () => {
      try { await api('POST', '/api/printers/' + id + '/test-print', {}); flash('Test print queued'); }
      catch (e) { flash(e.message, true); }
    };
    document.getElementById('pr-scan-one').onclick = async () => {
      try { await api('POST', '/api/printers/scan', { client_id: p.client_id }); flash('Scan requested'); setTimeout(load, 1500); }
      catch (e) { flash(e.message, true); }
    };
    const resetCursor = document.getElementById('pr-cursor-reset');
    if (resetCursor) resetCursor.onclick = async () => {
      try {
        await api('PATCH', '/api/printers/' + id, { sheet_cursor: 0 });
        flash('Sheet cursor reset');
        openPrinter(id);
      } catch (e) { flash(e.message, true); }
    };
    document.getElementById('pr-remove').onclick = async () => {
      try { await api('DELETE', '/api/printers/' + id); flash('Printer removed'); load(); }
      catch (e) { flash(e.message, true); }
    };
    document.querySelectorAll('[data-reprint]').forEach((btn) => {
      btn.onclick = async () => {
        try { await api('POST', '/api/print-jobs/' + btn.dataset.reprint + '/reprint', {}); flash('Reprint queued'); }
        catch (e) { flash(e.message, true); }
      };
    });
  }

  function bind() {
    const editLabels = document.getElementById('pr-edit-labels');
    if (editLabels) editLabels.onclick = (e) => {
      e.preventDefault();
      if (window.TemplatesPage) TemplatesPage._pendingTab = 'label';
      const link = document.querySelector('.nav-link[data-page="widget-templates"]');
      if (link) link.click();
    };
    document.getElementById('pr-search').onchange = (e) => { S.search = e.target.value; load(); };
    document.getElementById('pr-group').onclick = () => { S.group = !S.group; load(); };
    const probeBtn = document.getElementById('pr-probe');
    if (probeBtn) probeBtn.onclick = async () => {
      try {
        await api('POST', '/api/printers/probe', {
          client_id: document.getElementById('pr-probe-client').value,
          host: document.getElementById('pr-probe-host').value,
        });
        flash('Player asked to probe that printer');
      } catch (e) { flash(e.message, true); }
    };
    document.getElementById('pr-scan').onclick = async () => {
      try { await api('POST', '/api/printers/scan', {}); flash('Scan requested on online clients'); setTimeout(load, 2000); }
      catch (e) { flash(e.message, true); }
    };
    const sizesMenu = document.getElementById('pr-sizes');
    if (sizesMenu) sizesMenu.addEventListener('toggle', () => { S.sizesOpen = sizesMenu.open; });
    document.querySelectorAll('[data-open]').forEach((btn) => { btn.onclick = () => openPrinter(btn.dataset.open); });
    document.querySelectorAll('[data-add-serial]').forEach((btn) => {
      btn.onclick = async () => {
        try {
          const kind = btn.dataset.addKind || 'ql';
          const body = { client_id: btn.dataset.addClient, serial: btn.dataset.addSerial, model: btn.dataset.addModel, vendor_id: btn.dataset.addVid, product_id: btn.dataset.addPid, kind };
          if (kind === 'standard') {
            body.uri = btn.dataset.addUri;
            body.connection = btn.dataset.addConnection || 'network';
            try { body.capabilities = JSON.parse(btn.dataset.addCaps || '{}'); } catch (_) { body.capabilities = {}; }
          }
          await api('POST', '/api/printers', body);
          flash('Printer added'); load();
        } catch (e) { flash(e.message, true); }
      };
    });
    document.getElementById('pr-size-add').onclick = async () => {
      try {
        await api('POST', '/api/label-sizes', {
          name: document.getElementById('pr-size-name').value,
          kind: document.getElementById('pr-size-kind').value,
          width_mm: Number(document.getElementById('pr-size-w').value),
          length_mm: Number(document.getElementById('pr-size-l').value),
          default_length_mm: Number(document.getElementById('pr-size-l').value),
        });
        flash('Custom size added'); load();
      } catch (e) { flash(e.message, true); }
    };
    document.querySelectorAll('[data-archive-size]').forEach((btn) => {
      btn.onclick = async () => { try { await api('PATCH', '/api/label-sizes/' + btn.dataset.archiveSize, { archived: true }); load(); } catch (e) { flash(e.message, true); } };
    });
    document.querySelectorAll('[data-del-size]').forEach((btn) => {
      btn.onclick = async () => { try { await api('DELETE', '/api/label-sizes/' + btn.dataset.delSize); load(); } catch (e) { flash(e.message, true); } };
    });
    document.getElementById('pr-save-settings').onclick = async () => {
      try {
        await api('PUT', '/api/print-settings', {
          image_retain_hours: Number(document.getElementById('pr-img-hours').value),
          history_retain_days: Number(document.getElementById('pr-hist-days').value),
        });
        flash('Retention saved');
      } catch (e) { flash(e.message, true); }
    };
  }

  window.PrintersAdmin = { load };
})();
