/* Hall Pass dashboard. Visible only while screentra.hall-pass is enabled. */
(function () {
  'use strict';

  const S = { status: null, destinations: [], passes: [], history: [], editing: null, timer: null };

  const esc = (s) => String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

  async function blobUrl(url) {
    const res = await fetch(url, { credentials: 'same-origin' });
    if (!res.ok) return '';
    return URL.createObjectURL(await res.blob());
  }

  async function saveDownload(url, filename) {
    const res = await fetch(url, { credentials: 'same-origin' });
    if (!res.ok) throw new Error('Download failed');
    const blob = await res.blob();
    const obj = URL.createObjectURL(blob);
    // Do not attach the temporary anchor: the page link guard cancels clicks on in-document <a href>.
    const a = document.createElement('a');
    a.href = obj;
    a.download = filename;
    a.click();
    setTimeout(() => URL.revokeObjectURL(obj), 2000);
  }

  async function api(method, url, body, raw) {
    const init = { method, headers: {}, credentials: 'same-origin' };
    if (body !== undefined && !(body instanceof FormData)) {
      init.headers['Content-Type'] = 'application/json';
      init.body = JSON.stringify(body);
    } else if (body instanceof FormData) {
      init.body = body;
    }
    const res = await fetch(url, init);
    if (raw) return res;
    const text = await res.text();
    let data; try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!res.ok) {
      const err = new Error((data && data.error) || ('HTTP ' + res.status));
      err.status = res.status;
      err.data = data;
      throw err;
    }
    return data;
  }

  function nav() { return document.getElementById('nav-hall-pass'); }
  function page() { return document.getElementById('page-hall-pass'); }

  function fmtElapsed(sec) {
    const s = Math.max(0, Number(sec) || 0);
    const m = Math.floor(s / 60);
    const r = s % 60;
    return m + ':' + String(r).padStart(2, '0');
  }

  async function refreshStatus() {
    try {
      S.status = await api('GET', '/api/hall-pass/status');
    } catch (_) {
      S.status = { addon_active: false };
    }
    const on = !!(S.status && S.status.addon_active);
    if (nav()) nav().hidden = !on;
    return on;
  }

  async function load() {
    const on = await refreshStatus();
    if (!on) return;
    const root = page();
    if (!root) return;
    const [dest, active, hist] = await Promise.all([
      api('GET', '/api/hall-pass/destinations'),
      api('GET', '/api/hall-pass/passes'),
      api('GET', '/api/hall-pass/passes?history=1'),
    ]);
    S.destinations = dest.destinations || [];
    S.passes = active.passes || [];
    S.history = hist.passes || [];
    render();
    if (S.timer) clearInterval(S.timer);
    S.timer = setInterval(() => {
      S.passes.forEach((p) => { p.elapsed_seconds = (Number(p.elapsed_seconds) || 0) + 1; });
      const cells = root.querySelectorAll('[data-elapsed]');
      cells.forEach((el) => {
        const pass = S.passes.find((p) => p.id === el.dataset.elapsed);
        if (pass) el.textContent = fmtElapsed(pass.elapsed_seconds);
      });
    }, 1000);
  }

  function render() {
    const root = page();
    if (!root) return;
    const writer = (S.status && S.status.writer) || {};
    root.innerHTML = `
      <div class="page-header"><h2>Hall Pass</h2></div>
      <p class="hall-pass-note">${esc((S.status && S.status.scope_note) || 'Non-emergency hallway traffic only. Emergencies use phones, radios, cell phones, and the classroom two-way PA system.')}</p>
      <div class="hall-pass-panel">
        <strong>Writer:</strong> ${esc(writer.label || 'Download / Preview Only')}
        <span class="hall-pass-note"> — ${esc(writer.hardware_note || 'ACS ACR1552U-MF testing pending.')}</span>
      </div>
      <h3>Destination capacity</h3>
      <div class="hall-pass-grid">${S.destinations.map(card).join('') || '<p>No destinations yet.</p>'}</div>
      <h3>Active passes</h3>
      <table class="hall-pass-table">
        <thead><tr><th>Student</th><th>Destination</th><th>Elapsed</th><th>Return by</th><th>Status</th><th></th></tr></thead>
        <tbody>${S.passes.map(row).join('') || '<tr><td colspan="6">No active passes.</td></tr>'}</tbody>
      </table>
      <div class="hall-pass-panel">
        <h3>Issue test pass</h3>
        <form class="hall-pass-form" id="hp-issue">
          <label>Student name <input name="student_name" required placeholder="Jordan Miller"></label>
          <label>Origin room <input name="origin_room" placeholder="204"></label>
          <label>Destination <select name="destination_id">${S.destinations.filter((d) => d.enabled).map((d) => `<option value="${esc(d.id)}">${esc(d.name)}</option>`).join('')}</select></label>
          <label><input type="checkbox" name="override_capacity"> Staff override if full</label>
          <button class="btn btn-success" type="submit">Issue Test Pass</button>
        </form>
        <div id="hp-issue-msg" class="hall-pass-note"></div>
        <div class="hall-pass-preview" id="hp-preview"></div>
      </div>
      <div class="hall-pass-panel">
        <h3>Destinations & route maps</h3>
        <form class="hall-pass-form" id="hp-dest">
          <input type="hidden" name="id">
          <label>Name <input name="name" required></label>
          <label>Room / wing <input name="room_label"></label>
          <label>Cap <input name="capacity" type="number" min="1" value="2"></label>
          <label>Minutes <input name="expected_minutes" type="number" min="1" value="10"></label>
          <label><input type="checkbox" name="has_kiosk"> Has kiosk</label>
          <label><input type="checkbox" name="enabled" checked> Enabled</label>
          <button class="btn btn-success" type="submit">Save destination</button>
        </form>
        <table class="hall-pass-table" style="margin-top:.75rem;">
          <thead><tr><th>Name</th><th>Room</th><th>Cap</th><th>Mins</th><th>Kiosk</th><th>Map</th><th></th></tr></thead>
          <tbody>${S.destinations.map(destRow).join('')}</tbody>
        </table>
      </div>
      <div class="hall-pass-panel">
        <h3>History</h3>
        <form class="hall-pass-form" id="hp-hist">
          <label>Status <select name="status"><option value="">All closed / overdue</option><option>returned</option><option>cancelled</option><option>expired</option></select></label>
          <label>Destination <select name="destination_id"><option value="">All</option>${S.destinations.map((d) => `<option value="${esc(d.id)}">${esc(d.name)}</option>`).join('')}</select></label>
          <button class="btn btn-secondary" type="submit">Filter</button>
          <button type="button" class="btn btn-secondary" id="hp-csv">CSV export</button>
        </form>
        <table class="hall-pass-table" id="hp-hist-table">
          <thead><tr><th>Pass</th><th>Student</th><th>Destination</th><th>Status</th><th>Issued</th></tr></thead>
          <tbody>${S.history.map((p) => `<tr><td>${esc(p.pass_code)}</td><td>${esc(p.student_name)}</td><td>${esc(p.destination_name)}</td><td>${esc(p.display_status)}</td><td>${esc(p.issued_at)}</td></tr>`).join('') || '<tr><td colspan="5">No history yet.</td></tr>'}</tbody>
        </table>
      </div>`;
    bind();
    hydrateAuthImages(root);
  }

  async function hydrateAuthImages(root) {
    const imgs = (root || document).querySelectorAll('img[data-auth-src]');
    for (const img of imgs) {
      const url = await blobUrl(img.dataset.authSrc);
      if (url) img.src = url;
    }
  }

  function card(d) {
    return `<div class="hall-pass-card${d.full ? ' full' : ''}">
      <h4>${esc(d.name)}</h4>
      <div>${esc(d.active_count)} / ${esc(d.capacity)} active</div>
      <div>${d.full ? '<span class="hall-pass-badge full">Full / wait</span>' : '<span class="hall-pass-badge">Open</span>'}
        ${d.has_kiosk ? '' : ' <span class="hall-pass-badge">Non-kiosk</span>'}</div>
      <div class="hall-pass-note">${esc(d.expected_minutes)} min expected</div>
    </div>`;
  }

  function row(p) {
    const overdue = p.overdue ? ' overdue' : '';
    return `<tr class="hall-pass-row${overdue}">
      <td>${esc(p.student_name)}<div class="hall-pass-note">${esc(p.pass_code)} · ${esc(p.origin_room)}</div></td>
      <td>${esc(p.destination_name)}</td>
      <td data-elapsed="${esc(p.id)}">${fmtElapsed(p.elapsed_seconds)}</td>
      <td>${esc((p.expected_return_at || '').slice(11, 16))}</td>
      <td><span class="hall-pass-badge${p.overdue ? ' overdue' : ''}">${esc(p.display_status)}</span></td>
      <td class="hall-pass-actions">
        ${p.has_kiosk && p.status === 'issued' ? `<button class="btn btn-secondary btn-sm" data-arrive="${esc(p.id)}">Mark Arrived</button>` : ''}
        <button class="btn btn-success btn-sm" data-return="${esc(p.id)}">Return</button>
        <button class="btn btn-danger btn-sm" data-cancel="${esc(p.id)}">Cancel / Override</button>
        <button class="btn btn-secondary btn-sm" data-preview="${esc(p.id)}">Preview / Download</button>
      </td>
    </tr>`;
  }

  function destRow(d) {
    return `<tr>
      <td>${esc(d.name)}</td><td>${esc(d.room_label)}</td><td>${esc(d.capacity)}</td><td>${esc(d.expected_minutes)}</td>
      <td>${d.has_kiosk ? 'Yes' : 'No'}</td>
      <td>${d.has_map ? `<img alt="Route map" data-auth-src="/api/hall-pass/destinations/${encodeURIComponent(d.id)}/map" style="height:36px;background:#fff;">` : '—'}
        <input type="file" accept="image/png" data-map="${esc(d.id)}"></td>
      <td><button class="btn btn-secondary btn-sm" data-edit="${esc(d.id)}">Edit</button>
          <button class="btn btn-danger btn-sm" data-del="${esc(d.id)}">Delete</button></td>
    </tr>`;
  }

  function bind() {
    const issue = document.getElementById('hp-issue');
    if (issue) issue.onsubmit = async (e) => {
      e.preventDefault();
      const fd = new FormData(issue);
      const msg = document.getElementById('hp-issue-msg');
      try {
        const body = {
          student_name: fd.get('student_name'),
          origin_room: fd.get('origin_room'),
          destination_id: fd.get('destination_id'),
          override_capacity: !!fd.get('override_capacity'),
        };
        const res = await api('POST', '/api/hall-pass/passes', body);
        msg.textContent = 'Issued ' + res.pass.pass_code;
        await showPreview(res.pass.id);
        await load();
      } catch (err) {
        if (err.data && err.data.full) msg.textContent = 'Destination is full / wait. Check staff override to issue anyway.';
        else msg.textContent = err.message;
      }
    };
    document.querySelectorAll('[data-arrive]').forEach((btn) => { btn.onclick = () => act('arrive', btn.dataset.arrive); });
    document.querySelectorAll('[data-return]').forEach((btn) => { btn.onclick = () => act('return', btn.dataset.return); });
    document.querySelectorAll('[data-cancel]').forEach((btn) => { btn.onclick = () => act('cancel', btn.dataset.cancel); });
    document.querySelectorAll('[data-preview]').forEach((btn) => { btn.onclick = () => showPreview(btn.dataset.preview); });
    const destForm = document.getElementById('hp-dest');
    if (destForm) destForm.onsubmit = async (e) => {
      e.preventDefault();
      const fd = new FormData(destForm);
      const body = {
        name: fd.get('name'), room_label: fd.get('room_label'),
        capacity: Number(fd.get('capacity') || 2), expected_minutes: Number(fd.get('expected_minutes') || 10),
        has_kiosk: !!fd.get('has_kiosk'), enabled: !!fd.get('enabled'),
      };
      const id = fd.get('id');
      if (id) await api('PUT', '/api/hall-pass/destinations/' + encodeURIComponent(id), body);
      else await api('POST', '/api/hall-pass/destinations', body);
      destForm.reset();
      destForm.enabled.checked = true;
      await load();
    };
    document.querySelectorAll('[data-edit]').forEach((btn) => {
      btn.onclick = () => {
        const d = S.destinations.find((x) => x.id === btn.dataset.edit);
        if (!d || !destForm) return;
        destForm.id.value = d.id;
        destForm.name.value = d.name;
        destForm.room_label.value = d.room_label || '';
        destForm.capacity.value = d.capacity;
        destForm.expected_minutes.value = d.expected_minutes;
        destForm.has_kiosk.checked = !!d.has_kiosk;
        destForm.enabled.checked = !!d.enabled;
      };
    });
    document.querySelectorAll('[data-del]').forEach((btn) => {
      btn.onclick = async () => { if (confirm('Delete this destination?')) { await api('DELETE', '/api/hall-pass/destinations/' + encodeURIComponent(btn.dataset.del)); await load(); } };
    });
    document.querySelectorAll('[data-map]').forEach((input) => {
      input.onchange = async () => {
        if (!input.files[0]) return;
        const fd = new FormData();
        fd.append('file', input.files[0]);
        await api('POST', '/api/hall-pass/destinations/' + encodeURIComponent(input.dataset.map) + '/map', fd);
        await load();
      };
    });
    const hist = document.getElementById('hp-hist');
    if (hist) hist.onsubmit = async (e) => {
      e.preventDefault();
      const fd = new FormData(hist);
      const q = new URLSearchParams({ history: '1' });
      if (fd.get('status')) q.set('status', fd.get('status'));
      if (fd.get('destination_id')) q.set('destination_id', fd.get('destination_id'));
      const res = await api('GET', '/api/hall-pass/passes?' + q.toString());
      S.history = res.passes || [];
      const csv = document.getElementById('hp-csv');
      if (csv) csv.dataset.query = q.toString();
      const table = document.querySelector('#hp-hist-table tbody');
      if (table) table.innerHTML = S.history.map((p) => `<tr><td>${esc(p.pass_code)}</td><td>${esc(p.student_name)}</td><td>${esc(p.destination_name)}</td><td>${esc(p.display_status)}</td><td>${esc(p.issued_at)}</td></tr>`).join('') || '<tr><td colspan="5">No matching history.</td></tr>';
    };
    const csv = document.getElementById('hp-csv');
    if (csv) csv.onclick = () => saveDownload('/api/hall-pass/history.csv' + (csv.dataset.query ? '?' + csv.dataset.query : ''), 'hall-pass-history.csv');
  }

  async function act(kind, id) {
    await api('POST', '/api/hall-pass/passes/' + encodeURIComponent(id) + '/' + kind, {});
    if (kind === 'return' || kind === 'cancel') await showPreview(id, true);
    await load();
  }

  async function showPreview(id, idlePreferred) {
    const box = document.getElementById('hp-preview');
    if (!box) return;
    const active = '/api/hall-pass/passes/' + encodeURIComponent(id) + '/image.png';
    const idle = '/api/hall-pass/passes/' + encodeURIComponent(id) + '/idle.png';
    const packed = '/api/hall-pass/passes/' + encodeURIComponent(id) + '/image.bin';
    box.innerHTML = `
      <div><div>Active pass</div><img alt="Active hall pass" data-auth-src="${active}"><div>
        <button type="button" class="btn btn-secondary btn-sm" data-dl="${active}" data-name="hall-pass.png">Download PNG</button>
        <button type="button" class="btn btn-secondary btn-sm" data-dl="${packed}" data-name="hall-pass.bin">Download 1 bpp</button>
      </div></div>
      <div><div>Idle / checked-in</div><img alt="Idle hall pass" data-auth-src="${idle}"><div>
        <button type="button" class="btn btn-secondary btn-sm" data-dl="${idle}" data-name="hall-pass-idle.png">Download idle PNG</button>
      </div></div>`;
    await hydrateAuthImages(box);
    box.querySelectorAll('[data-dl]').forEach((btn) => { btn.onclick = () => saveDownload(btn.dataset.dl, btn.dataset.name); });
    if (idlePreferred) box.scrollIntoView({ block: 'nearest' });
  }

  document.addEventListener('DOMContentLoaded', () => { refreshStatus(); });

  window.HallPassAdmin = { load, refreshStatus };
})();
