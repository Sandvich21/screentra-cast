/* E-Signatures page in the admin console. Four tabs:
 *   Inbox    – everything that needs attention or was signed, in one list, with a side panel for the details
 *   Forms    – the form cards and the visual builder (esign-builder.js)
 *   People   – who can sign, their groups, PINs and cards
 *   Settings – devices (kiosks), verify a PDF, audit log, seal key
 * Talks only to /api/esign/*. */
(function () {
  'use strict';
  const F = window.EsignForm, X = window.EsignExpr, esc = F.esc;
  const TABS = [['inbox', 'Inbox'], ['forms', 'Forms'], ['people', 'People'], ['settings', 'Settings']];
  const SETTINGS = [['devices', 'Devices'], ['portal', 'Staff portal'], ['email', 'Email'], ['verify', 'Verify a PDF'], ['audit', 'Audit log'], ['seal', 'Seal key']];
  const S = {
    tab: 'inbox', settings: 'devices', view: null, from: 'inbox', templates: [], signers: [], status: null,
    inbox: { chip: 'all', q: '', from: '', to: '', tsView: 'person' }, items: [], openId: null, fillTemplate: null,
    session: null, form: null, pad: null, template: null, editing: null, draft: null,
  };

  async function api(method, url, body, raw) {
    const init = { method, headers: {} };
    if (S.session) init.headers['X-Esign-Session'] = S.session.token;
    if (raw) { init.body = raw; init.headers['Content-Type'] = 'application/pdf'; }
    else if (body !== undefined) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(body); }
    const res = await fetch(url, init);
    const text = await res.text();
    let data; try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { error: text }; }
    if (!res.ok) { const e = new Error((data && data.error) || `Request failed (HTTP ${res.status})`); e.status = res.status; e.data = data; throw e; }
    return data;
  }
  async function download(url, fallbackName) {
    const res = await fetch(url);
    if (!res.ok) { let m = `Download failed (HTTP ${res.status})`; try { m = (await res.json()).error || m; } catch (_) {} throw new Error(m); }
    const blob = await res.blob();
    const cd = res.headers.get('Content-Disposition') || '';
    const m = /filename="([^"]+)"/.exec(cd);
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob); a.download = (m && m[1]) || fallbackName;
    document.body.appendChild(a); a.click(); a.remove();
    setTimeout(() => URL.revokeObjectURL(a.href), 5000);
  }
  function toast(msg, kind) {
    let box = document.getElementById('es-admin-toast');
    if (!box) { box = document.createElement('div'); box.id = 'es-admin-toast'; box.className = 'es-flash'; document.body.appendChild(box); }
    box.textContent = msg; box.dataset.kind = kind || 'ok'; box.hidden = false;
    clearTimeout(toast._t); toast._t = setTimeout(() => { box.hidden = true; }, 5000);
  }
  const fmtTime = (s) => { if (!s) return ''; const d = new Date(s); return isNaN(d) ? esc(s) : esc(d.toLocaleString(undefined, { year: 'numeric', month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' })); };
  const fmtDay = (s) => { if (!s) return ''; const d = new Date(s); return isNaN(d) ? esc(s) : esc(d.toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: 'numeric' })); };
  const localDay = (s) => { const d = new Date(s); return isNaN(d) ? '' : d.toLocaleDateString('en-CA'); };
  const cap = (k) => String(k || '').replace(/[-_]+/g, ' ').replace(/^./, (c) => c.toUpperCase());
  const kindLabel = (k) => ({ timesheet: 'Timesheet', requisition: 'Requisition' })[k] || cap(k);
  const realCode = (c) => (c && !String(c).startsWith('~') ? c : '');
  const root = () => document.getElementById('esign-root');
  const panel = () => document.getElementById('es-panel');

  function frame() {
    root().innerHTML = `
      <div class="es-admin">
        <div class="es-head"><h2 class="es-h1">E-Signatures</h2><p class="es-muted es-sub">Forms people fill in and sign, kept as sealed PDFs.</p></div>
        <div class="es-tabs-admin" role="tablist">${TABS.map(([k, l]) => `<button type="button" class="es-tabbtn${k === S.tab ? ' es-tabbtn-on' : ''}" data-tab="${k}" role="tab">${esc(l)}${k === 'inbox' && S.waiting ? ` <span class="es-count">${S.waiting}</span>` : ''}</button>`).join('')}</div>
        <div class="es-panel" id="es-panel"></div>
      </div>`;
    root().querySelectorAll('[data-tab]').forEach((b) => b.addEventListener('click', () => go(b.dataset.tab)));
  }
  function go(tab, opts) {
    closeDrawer();
    S.tab = tab; S.view = null; S.draft = null; S.editing = null;
    if (opts) Object.assign(S, opts);
    frame(); show();
  }
  async function show() {
    const p = panel();
    p.innerHTML = '<p class="es-muted">Loading…</p>';
    try {
      if (S.tab === 'inbox') await (S.view === 'fill' ? newForm(p) : inbox(p));
      else await ({ forms, people, settings })[S.tab](p);
    } catch (e) { p.innerHTML = `<p class="es-err">${esc(e.message)}</p>`; }
  }
  function startFill(opts) {
    closeDrawer();
    S.tab = 'inbox'; S.view = 'fill'; S.draft = null; S.editing = null;
    S.from = (opts && opts.from) || 'inbox';
    S.fillTemplate = (opts && opts.template) || null;
    if (opts && opts.draft) S.draft = opts.draft;
    if (opts && opts.editing) S.editing = opts.editing;
    frame(); show();
  }

  // ── Inbox ────────────────────────────────────────────────────────────────
  const STATUS = { waiting: ['Waiting for signature', 'warn'], ready: ['Ready to finalize', 'info'], signed: ['Signed', 'ok'], countersign: ['Waiting for next signature', 'warn'], unconfirmed: ['Email not confirmed', 'info'] };
  const pill = (st) => `<span class="es-pill es-pill-${STATUS[st][1]}">${STATUS[st][0]}</span>`;

  async function loadItems() {
    const [d, dr, t, sg, pe] = await Promise.all([
      api('GET', '/api/esign/documents?limit=1000'), api('GET', '/api/esign/drafts?status=open'),
      api('GET', '/api/esign/templates'), api('GET', '/api/esign/signers'), api('GET', '/api/esign/pending').catch(() => ({ pending: [] }))]);
    S.templates = (t.templates || []).filter((x) => !x.archived);
    S.signers = sg.signers || [];
    const tname = (id, kind) => { const x = (t.templates || []).find((y) => y.id === id); return x ? x.name : kindLabel(kind); };
    const docs = (d.documents || []).map((x) => ({
      type: 'doc', id: x.id, status: x.status === 'in_progress' ? 'countersign' : 'signed', kind: x.kind, form: tname(x.template_id, x.kind), person: x.signer.name, code: realCode(x.signer.code),
      date: x.updated_at, period: x.period || '', total: x.amount || '', title: x.title, rev: x.current_revision, signerId: x.signer.id || x.signer_id }));
    const drs = (dr.drafts || []).map((x) => ({
      type: 'draft', id: x.id, status: x.signature_required ? 'waiting' : 'ready', kind: x.kind, form: x.template_name || kindLabel(x.kind),
      person: x.signer.anonymous ? 'Anyone' : x.signer.name || '', code: realCode(x.signer.code), date: x.updated_at, period: x.period || '',
      total: x.entries ? `${x.entries} ${x.entries === 1 ? 'entry' : 'entries'}` : '', title: x.title }));
    const pend = (pe.pending || []).filter((x) => x.status === 'pending').map((x) => ({
      type: 'pending', id: x.id, status: 'unconfirmed', kind: '', form: x.form || '', person: `${x.name} <${x.email}>`, code: '', date: x.created_at, period: '', total: '', title: x.form || '' }));
    S.items = docs.concat(drs, pend).sort((a, b) => String(b.date).localeCompare(String(a.date)));
    S.waiting = drs.length + docs.filter((x) => x.status === 'countersign').length;
  }

  function chipsFor() {
    const base = [['all', 'All'], ['waiting', 'Waiting'], ['signed', 'Signed'], ['timesheet', 'Timesheets'], ['requisition', 'Requisitions']];
    const kinds = [...new Set(S.items.map((i) => i.kind).concat(S.templates.map((t) => t.kind)))].filter((k) => k && k !== 'timesheet' && k !== 'requisition').sort();
    return base.concat(kinds.map((k) => [k, kindLabel(k)]));
  }
  function matches(it) {
    const f = S.inbox, c = f.chip;
    if (c === 'waiting' && it.status === 'signed') return false;
    if (c === 'signed' && it.status !== 'signed') return false;
    if (!['all', 'waiting', 'signed'].includes(c) && it.kind !== c) return false;
    if (f.q) { const hay = `${it.person} ${it.code} ${it.form} ${it.title} ${it.period} ${STATUS[it.status][0]}`.toLowerCase(); if (!f.q.toLowerCase().split(/\s+/).every((w) => hay.includes(w))) return false; }
    const day = localDay(it.date);
    if (f.from && day < f.from) return false;
    if (f.to && day > f.to) return false;
    return true;
  }

  async function inbox(p) {
    await loadItems();
    const waiting = S.items.filter((i) => i.status !== 'signed');
    const week = Date.now() - 7 * 864e5;
    const recent = S.items.filter((i) => i.status === 'signed' && new Date(i.date).getTime() >= week);
    const lastSigned = S.items.find((i) => i.status === 'signed');
    frame();
    const p2 = panel();
    p2.innerHTML = `
      <div class="es-cards3">
        <div class="es-card es-ov${waiting.length ? ' es-ov-warn' : ''}"><div class="es-ov-n">${waiting.length}</div><div class="es-ov-l">Waiting for signature</div>
          <div class="es-small es-muted">${waiting.length ? `Oldest from ${fmtDay(waiting[waiting.length - 1].date)}` : 'Nothing is waiting.'}</div>
          ${waiting.length ? '<button type="button" class="es-btn es-btn-ghost" data-chip="waiting">Review</button>' : ''}</div>
        <div class="es-card es-ov"><div class="es-ov-n">${recent.length}</div><div class="es-ov-l">Recently signed</div>
          <div class="es-small es-muted">${recent.length ? 'In the last 7 days' : lastSigned ? `Last one ${fmtDay(lastSigned.date)}` : 'Nothing signed yet.'}</div>
          ${lastSigned ? '<button type="button" class="es-btn es-btn-ghost" data-chip="signed">See signed</button>' : ''}</div>
        <div class="es-card es-ov es-ov-cta"><div class="es-ov-l">Fill out a form</div><div class="es-small es-muted">Complete a form here and have the person sign on the spot.</div>
          <button type="button" class="es-btn es-btn-primary" data-fill>Fill out a form</button></div>
      </div>
      <div class="es-filterbar">
        <div class="es-chips" id="es-chips"></div>
        <div class="es-filters">
          <input class="es-input" id="es-q" type="search" placeholder="Search people, forms…" value="${esc(S.inbox.q)}">
          <label class="es-small es-muted">From <input class="es-input" id="es-from" type="date" value="${esc(S.inbox.from)}"></label>
          <label class="es-small es-muted">To <input class="es-input" id="es-to" type="date" value="${esc(S.inbox.to)}"></label>
          <select class="es-input" id="es-export" title="Download a spreadsheet"><option value="">Export CSV…</option>${[...new Set(S.items.map((i) => i.kind))].map((k) => `<option value="${esc(k)}">${esc(kindLabel(k))}${k === 'timesheet' || k === 'requisition' ? 's' : ''}</option>`).join('')}</select>
        </div>
      </div>
      <div id="es-inbox-list"></div>`;
    const paintChips = () => {
      p2.querySelector('#es-chips').innerHTML = chipsFor().map(([k, l]) => {
        const n = k === 'all' ? '' : S.items.filter((i) => (k === 'waiting' ? i.status !== 'signed' : k === 'signed' ? i.status === 'signed' : i.kind === k)).length;
        return `<button type="button" class="es-chip es-chip-btn${S.inbox.chip === k ? ' es-chip-on' : ''}" data-c="${esc(k)}">${esc(l)}${n !== '' ? ` <span class="es-chip-n">${n}</span>` : ''}</button>`;
      }).join('');
      p2.querySelectorAll('[data-c]').forEach((b) => b.addEventListener('click', () => setChip(b.dataset.c)));
    };
    const setChip = (c) => { S.inbox.chip = c; paintChips(); paintList(); };
    p2.querySelectorAll('[data-chip]').forEach((b) => b.addEventListener('click', () => { setChip(b.dataset.chip); p2.querySelector('#es-chips').scrollIntoView({ block: 'nearest' }); }));
    p2.querySelector('[data-fill]').addEventListener('click', () => startFill({ from: 'inbox' }));
    p2.querySelector('#es-q').addEventListener('input', (e) => { S.inbox.q = e.target.value.trim(); paintList(); });
    p2.querySelector('#es-from').addEventListener('change', (e) => { S.inbox.from = e.target.value; paintList(); });
    p2.querySelector('#es-to').addEventListener('change', (e) => { S.inbox.to = e.target.value; paintList(); });
    p2.querySelector('#es-export').addEventListener('change', async (e) => {
      const k = e.target.value; e.target.value = ''; if (!k) return;
      try { await download('/api/esign/export.csv?' + new URLSearchParams({ kind: k }), `esign-${k}.csv`); toast('CSV downloaded'); } catch (er) { toast(er.message, 'bad'); }
    });
    paintChips();
    paintList = () => paintInbox(p2.querySelector('#es-inbox-list'));
    paintList();
    if (S.openId) { const o = S.openId; S.openId = null; openDrawer(o.type, o.id); }
  }
  let paintList = () => {};

  async function paintInbox(box) {
    if (S.inbox.chip === 'timesheet' && S.inbox.tsView === 'person') return paintTimesheets(box);
    const rows = S.items.filter(matches);
    const c = S.inbox.chip;
    const empty = S.items.length
      ? 'Nothing matches these filters.'
      : 'No forms yet. Fill one out here, or set up a device or an interactive layout so people can fill them in.';
    box.innerHTML = `${c === 'timesheet' ? tsToggle() : ''}
      <div class="es-tablewrap"><table class="es-table es-list es-inbox"><thead><tr><th>Person</th><th>Form</th><th>Status</th><th>Date</th><th class="es-r">Total</th></tr></thead>
      <tbody>${rows.map((i) => `<tr class="es-row-click" tabindex="0" data-k="${i.type}:${esc(i.id)}"><td><b>${esc(i.person)}</b>${i.code ? ` <span class="es-muted es-small">${esc(i.code)}</span>` : ''}</td><td>${esc(i.form)}${i.period ? ` <span class="es-muted es-small">${esc(i.period)}</span>` : ''}</td><td>${pill(i.status)}</td><td>${fmtDay(i.date)}</td><td class="es-r">${esc(i.total)}</td></tr>`).join('') || `<tr><td colspan="5" class="es-muted es-empty">${empty}</td></tr>`}</tbody></table></div>`;
    bindRows(box); bindTsToggle(box);
  }
  function bindRows(box) {
    box.querySelectorAll('[data-k]').forEach((r) => {
      const open = () => { const [t, ...id] = r.dataset.k.split(':'); openDrawer(t, id.join(':')); };
      r.addEventListener('click', open);
      r.addEventListener('keydown', (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); open(); } });
    });
  }
  const tsToggle = () => `<div class="es-seg" role="group"><button type="button" class="es-segbtn${S.inbox.tsView === 'person' ? ' es-segbtn-on' : ''}" data-tsv="person">By person</button><button type="button" class="es-segbtn${S.inbox.tsView === 'list' ? ' es-segbtn-on' : ''}" data-tsv="list">List</button></div>`;
  function bindTsToggle(box) { box.querySelectorAll('[data-tsv]').forEach((b) => b.addEventListener('click', () => { S.inbox.tsView = b.dataset.tsv; paintList(); })); }

  async function paintTimesheets(box) {
    box.innerHTML = '<p class="es-muted">Loading…</p>';
    const d = await api('GET', '/api/esign/timesheets');
    const q = S.inbox.q.toLowerCase();
    const people = (d.people || []).filter((x) => !q || `${x.signer.name} ${x.signer.code}`.toLowerCase().includes(q));
    box.innerHTML = tsToggle() + (people.length ? `<div class="es-cards3 es-tsgrid">${people.map((x) => `
      <div class="es-card"><div class="es-ts-head"><div><b>${esc(x.signer.name)}</b> <span class="es-muted es-small">${esc(x.signer.code)}</span></div><div class="es-ts-total">${esc(X.display(x.total_hours, 'hours'))} h</div></div>
      <div class="es-small es-muted">${x.weeks.length} week${x.weeks.length === 1 ? '' : 's'} on record</div>
      <table class="es-table es-list es-mini"><tbody>${x.weeks.slice(0, 8).map((w) => `<tr class="es-row-click" tabindex="0" data-k="doc:${esc(w.document_id)}"><td>Week of ${esc(w.week_start || '')}</td><td class="es-r">${esc(X.display(w.hours, 'hours'))} h</td></tr>`).join('')}</tbody></table>
      ${x.weeks.length > 8 ? `<div class="es-small es-muted">…and ${x.weeks.length - 8} earlier. Use the List view to see them all.</div>` : ''}</div>`).join('')}</div>`
      : '<p class="es-muted es-empty">No timesheets yet.</p>');
    bindRows(box); bindTsToggle(box);
  }

  // ── Side panel (details of one inbox row) ────────────────────────────────
  function closeDrawer() { const d = document.getElementById('es-drawer'); if (d) { d.remove(); document.removeEventListener('keydown', drawerKey); } }
  function drawerKey(e) { if (e.key === 'Escape') closeDrawer(); }
  function openDrawer(type, id) {
    closeDrawer();
    const wrap = document.createElement('div');
    wrap.id = 'es-drawer'; wrap.className = 'es-admin es-drawer-wrap';
    wrap.innerHTML = '<div class="es-drawer-bg" data-x></div><aside class="es-drawer" role="dialog" aria-label="Details"><div class="es-drawer-body"><p class="es-muted">Loading…</p></div></aside>';
    document.body.appendChild(wrap);
    wrap.querySelector('[data-x]').addEventListener('click', closeDrawer);
    document.addEventListener('keydown', drawerKey);
    const body = wrap.querySelector('.es-drawer-body');
    (type === 'doc' ? docDetail : type === 'pending' ? pendingDetail : draftDetail)(body, id).catch((e) => { body.innerHTML = `<button type="button" class="es-x" data-close aria-label="Close">×</button><p class="es-err">${esc(e.message)}</p>`; body.querySelector('[data-close]').addEventListener('click', closeDrawer); });
  }
  const closeBtn = '<button type="button" class="es-x" data-close aria-label="Close">×</button>';

  async function docDetail(box, id) {
    const [d, ev] = await Promise.all([api('GET', '/api/esign/documents/' + encodeURIComponent(id)), api('GET', '/api/esign/audit?document=' + encodeURIComponent(id))]);
    const doc = d.document, latest = d.revisions[0];
    box.innerHTML = `
      ${closeBtn}
      <div class="es-dhead"><div class="es-small es-muted">${esc(d.definition ? d.definition.name : kindLabel(doc.kind))}</div><h3 class="es-h3">${esc(doc.title)}</h3>
        <div>${pill(doc.status === 'in_progress' ? 'countersign' : 'signed')} <span class="es-small es-muted">by ${esc(doc.signer.name)}${realCode(doc.signer.code) ? ` (${esc(doc.signer.code)})` : ''} · ${fmtTime(latest && latest.signed_at)}${d.revisions.length > 1 ? ` · revision ${esc(doc.current_revision)}` : ''}</span></div></div>
      <div class="es-row es-dactions"><button type="button" class="es-btn es-btn-primary" data-pdf="${esc(latest.revision)}">Download PDF</button>
        <button type="button" class="es-btn es-btn-ghost" data-check="${esc(latest.revision)}">Check seal</button>
        <button type="button" class="es-btn es-btn-ghost" data-correct>Correct it…</button><span data-check-out="${esc(latest.revision)}"></span></div>
      ${rolesHtml(latest, doc)}
      <div id="es-doc-form" class="es-dform"></div>
      <details class="es-fold"${d.revisions.length > 1 ? ' open' : ''}><summary>Revisions (${d.revisions.length})</summary>
        <table class="es-table es-list"><thead><tr><th>Rev.</th><th>Signed</th><th>Reason</th><th></th></tr></thead><tbody>
        ${d.revisions.map((r) => `<tr><td>${esc(r.revision)}${r.revision === doc.current_revision ? ' <span class="es-pill es-pill-ok">current</span>' : ' <span class="es-pill es-pill-warn">replaced</span>'}</td><td>${fmtTime(r.signed_at)}<div class="es-muted es-small">${esc(r.origin)}${r.client_ip ? ' · ' + esc(r.client_ip) : ''}</div></td><td>${esc(r.reason || '')}</td><td class="es-nowrap"><button type="button" class="es-btn es-btn-ghost" data-pdf="${esc(r.revision)}">PDF</button> <button type="button" class="es-btn es-btn-ghost" data-check="${esc(r.revision)}">Check seal</button> <span data-check-out="${esc(r.revision)}"></span></td></tr>`).join('')}
        </tbody></table></details>
      <details class="es-fold"><summary>History (${(ev.events || []).length})</summary>
        <table class="es-table es-list"><thead><tr><th>When</th><th>What</th><th>Who</th></tr></thead><tbody>${(ev.events || []).map((e) => `<tr><td>${fmtTime(e.at)}</td><td>${esc(e.action)}</td><td>${esc(e.actor || '')} <span class="es-muted es-small">${esc(e.origin || '')} ${esc(e.client_ip || '')}</span></td></tr>`).join('')}</tbody></table></details>
      <p class="es-small es-muted es-mono">Document ${esc(doc.id)} · content ${esc(latest.content_sha256.slice(0, 16))}…</p>`;
    if (d.definition && latest) F.render(box.querySelector('#es-doc-form'), d.definition, { values: latest.data, readOnly: true });
    box.querySelector('[data-close]').addEventListener('click', closeDrawer);
    box.querySelectorAll('[data-pdf]').forEach((b) => b.addEventListener('click', async () => { try { await download(`/api/esign/documents/${encodeURIComponent(id)}/revisions/${b.dataset.pdf}/pdf`, 'document.pdf'); } catch (e) { toast(e.message, 'bad'); } }));
    box.querySelectorAll('[data-check]').forEach((b) => b.addEventListener('click', async () => {
      const out = box.querySelector(`[data-check-out="${b.dataset.check}"]`);
      try { const v = await api('GET', `/api/esign/documents/${encodeURIComponent(id)}/revisions/${b.dataset.check}/verify`); out.innerHTML = v.valid ? '<span class="es-pill es-pill-ok">Seal is valid</span>' : '<span class="es-pill es-pill-bad">SEAL BROKEN</span>'; }
      catch (e) { out.innerHTML = `<span class="es-pill es-pill-bad">${esc(e.message)}</span>`; }
    }));
    const sl = box.querySelector('#es-sendlink');
    if (sl) sl.addEventListener('submit', async (ev) => {
      ev.preventDefault(); const out = box.querySelector('#es-sendlink-out');
      try { const r = await api('POST', `/api/esign/documents/${encodeURIComponent(id)}/send-link`, { email: box.querySelector('#es-sendlink-to').value.trim() || undefined }); out.innerHTML = `<span class="es-pill es-pill-ok">Sent to ${esc(r.sent.join(', '))}</span>`; }
      catch (e) { out.innerHTML = `<span class="es-err">${esc(e.message)}</span>`; }
    });
    const countersigned = (latest.roles || []).slice(1).some((r) => r && r.status === 'signed');
    if (countersigned) box.querySelector('[data-correct]').hidden = true;
    box.querySelector('[data-correct]').addEventListener('click', () => startFill({ from: 'inbox', editing: { id: doc.id, title: doc.title, signer: doc.signer, values: latest.data, template_id: doc.template_id, definition: d.definition } }));
  }

  function rolesHtml(latest, doc) {
    const roles = (latest && latest.roles) || [];
    if (!roles.length) return '';
    const next = roles.find((r) => r.status !== 'signed');
    return `<div class="es-card es-steps"><div class="es-label">Signatures</div><ol class="es-steplist">${roles.map((r) => `<li class="${r.status === 'signed' ? 'es-step-done' : r === next ? 'es-step-next' : ''}"><b>${esc(r.label)}</b> ${r.status === 'signed' ? `<span class="es-small">${esc(r.signer && r.signer.name)}${r.signer && r.signer.external ? ' (outside)' : ''} · ${fmtTime(r.signed_at)} · <span class="es-muted">${esc(String(r.identity_method || '').replace(/^portal:/, 'portal ').replace(/^email-link:/, 'emailed link to '))}</span></span>` : r === next ? '<span class="es-pill es-pill-warn">Waiting</span>' : '<span class="es-small es-muted">Later</span>'}</li>`).join('')}</ol>
      ${next && doc.status === 'in_progress' ? `<form class="es-row" id="es-sendlink" autocomplete="off"><input class="es-input" id="es-sendlink-to" type="email" placeholder="Email (blank: the step's people or address)" style="flex:1;min-width:200px"><button class="es-btn es-btn-primary" type="submit">Email signing link</button></form><div id="es-sendlink-out" class="es-small"></div><p class="es-small es-muted">The link works once and expires in 7 days. Staff can also sign it on the staff portal.</p>` : ''}</div>`;
  }

  async function pendingDetail(box, id) {
    const all = await api('GET', '/api/esign/pending');
    const x = (all.pending || []).find((p) => p.id === id);
    if (!x) throw new Error('Entry not found');
    box.innerHTML = `${closeBtn}<div class="es-dhead"><div class="es-small es-muted">${esc(x.form || '')}</div><h3 class="es-h3">Entry from ${esc(x.name)}</h3><div>${pill('unconfirmed')}</div></div>
      <dl class="es-dl"><dt>Email</dt><dd>${esc(x.email)}</dd><dt>Entered</dt><dd>${fmtTime(x.created_at)} on display <span class="es-mono es-small">${esc(x.client_id)}</span></dd></dl>
      <p class="es-small es-muted">Someone outside the organization sent this from a display. It is not a draft or a record until they open the link emailed to this address (valid 48 hours). Entries that are never confirmed are ignored.</p>`;
    box.querySelector('[data-close]').addEventListener('click', closeDrawer);
  }

  async function draftDetail(box, id) {
    const d = await api('GET', '/api/esign/drafts/' + encodeURIComponent(id));
    const anon = d.signer && d.signer.anonymous;
    const st = d.signature_required ? 'waiting' : 'ready';
    box.innerHTML = `
      ${closeBtn}
      <div class="es-dhead"><div class="es-small es-muted">${esc(d.template.name)}${d.template.current_version !== d.template_version ? ` · saved on version ${esc(d.template_version)} (the form is now version ${esc(d.template.current_version)})` : ''}</div><h3 class="es-h3">${esc(d.title)}</h3>
        <div>${pill(st)} <span class="es-small es-muted">${anon ? 'anyone can sign' : `for ${esc(d.signer.name)} (${esc(d.signer.code)})`}${d.source ? ' · from an interactive layout' : ''}</span></div></div>
      <div class="es-row es-dactions">
        ${d.signature_required ? '<button type="button" class="es-btn es-btn-primary" data-dsign>Sign here…</button>' : '<button type="button" class="es-btn es-btn-primary" data-dfinal>Finalize without a signature</button>'}
        <button type="button" class="es-btn es-btn-ghost es-danger" data-ddiscard>Discard</button></div>
      ${(d.missing || []).length ? `<div class="es-correction"><b>Still missing before it can be sealed:</b><ul class="es-small">${d.missing.slice(0, 12).map((m) => `<li>${esc(m.message)}</li>`).join('')}</ul>${d.signature_required ? 'The person can fill these in when they sign.' : 'It can\u2019t be finalized until these are filled in.'}</div>` : ''}
      <div id="es-draft-form" class="es-dform"></div>
      <details class="es-fold"><summary>Entries received (${(d.entries || []).length})</summary>
      <table class="es-table es-list"><thead><tr><th>Collected</th><th>Display</th><th>Identity</th><th>Row</th></tr></thead><tbody>${(d.entries || []).map((e) => `<tr><td>${fmtTime(e.collected_at)}</td><td class="es-mono es-small">${esc(e.client_id)}</td><td>${esc(e.identity)}</td><td>${e.row == null ? '' : esc(e.row + 1)}</td></tr>`).join('')}</tbody></table></details>`;
    F.render(box.querySelector('#es-draft-form'), d.definition, { values: d.data || d.values, readOnly: true });
    box.querySelector('[data-close]').addEventListener('click', closeDrawer);
    const sign = box.querySelector('[data-dsign]');
    if (sign) sign.addEventListener('click', () => startFill({ from: 'inbox', draft: { id: d.id, version: d.version, title: d.title, signer: anon ? null : d.signer, values: d.values, template_id: d.template.id, definition: d.definition } }));
    const fin = box.querySelector('[data-dfinal]');
    if (fin) fin.addEventListener('click', async () => {
      if (!confirm('Seal this as a PDF without a signature?')) return;
      try { const r = await api('POST', `/api/esign/drafts/${encodeURIComponent(d.id)}/finalize`, {}); toast(`Finalized: ${r.title}`); S.openId = { type: 'doc', id: r.document_id }; closeDrawer(); show(); }
      catch (e) { toast(e.message, 'bad'); }
    });
    box.querySelector('[data-ddiscard]').addEventListener('click', async () => {
      if (!confirm('Discard this? Nothing is sealed, and the entries stay in the audit log.')) return;
      try { await api('POST', `/api/esign/drafts/${encodeURIComponent(d.id)}/discard`, {}); toast('Discarded'); closeDrawer(); show(); }
      catch (e) { toast(e.message, 'bad'); }
    });
  }

  // ── Fill out a form here (the person signing confirms with code + PIN) ───────────────────────────────────────────
  async function newForm(p) {
    const t = await api('GET', '/api/esign/templates');
    S.templates = (t.templates || []).filter((x) => !x.archived);
    const ed = S.editing, dr = S.draft;
    const backTo = S.from === 'forms' ? 'Forms' : 'Inbox';
    p.innerHTML = `
      <div class="es-row es-backrow"><button type="button" class="es-btn es-btn-ghost" id="es-back">← Back to ${backTo}</button><h3 class="es-h3" style="margin:0">${dr ? 'Sign a form' : ed ? 'Correct a signed form' : 'Fill out a form'}</h3></div>
      ${dr ? `<div class="es-correction"><b>Signing the draft "${esc(dr.title)}".</b> ${dr.signer ? `Only ${esc(dr.signer.name)} can sign it.` : 'Anyone with a code and PIN can sign it.'} Check and complete the form, then sign.</div>` : ed ? `<div class="es-correction"><b>Correcting "${esc(ed.title)}".</b> ${esc(ed.signer.name)} must confirm with their code and PIN. Signing creates a new revision; earlier revisions stay on record.
        <label class="es-field"><span class="es-label">Reason for the correction <b class="es-req">*</b></span><input class="es-input" id="es-reason" maxlength="300"></label></div>` :
        `<label class="es-field" style="max-width:420px"><span class="es-label">Form</span><select class="es-input" id="es-tpl">${S.templates.map((x) => `<option value="${esc(x.id)}"${x.id === S.fillTemplate ? ' selected' : ''}>${esc(x.name)}</option>`).join('')}</select></label>`}
      <div class="es-card" id="es-who"></div>
      <div id="es-newform"></div>
      <div id="es-signbox" hidden>
        <h3 class="es-h3">Sign</h3>
        <label class="es-consent"><input type="checkbox" id="es-consent"> <span id="es-consent-text"></span></label>
        <div id="es-sigpad"></div>
        <p class="es-err" id="es-sign-err"></p>
        <div class="es-row es-row-end">${ed ? '<button type="button" class="es-btn es-btn-ghost" id="es-cancel-edit">Cancel correction</button>' : ''}${dr ? '<button type="button" class="es-btn es-btn-ghost" id="es-cancel-edit">Cancel</button>' : ''}<button type="button" class="es-btn es-btn-primary" id="es-sign-go">Sign and seal</button></div>
      </div>`;
    const pick = () => {
      const fixed = ed || dr;
      S.template = fixed ? { id: fixed.template_id, definition: fixed.definition } : S.templates.find((x) => x.id === p.querySelector('#es-tpl').value);
      if (!S.template) return;
      S.form = F.render(p.querySelector('#es-newform'), S.template.definition, { values: fixed ? fixed.values : undefined });
      p.querySelector('#es-consent-text').textContent = S.template.definition.consent_text;
    };
    if (!ed && !dr) p.querySelector('#es-tpl').addEventListener('change', pick);
    pick();
    renderWho(p);
    const cancel = p.querySelector('#es-cancel-edit');
    const back = () => go(S.from === 'forms' ? 'forms' : 'inbox');
    if (cancel) cancel.addEventListener('click', back);
    p.querySelector('#es-back').addEventListener('click', back);
    p.querySelector('#es-sign-go').addEventListener('click', async () => {
      const err = p.querySelector('#es-sign-err'); err.textContent = '';
      if (!p.querySelector('#es-consent').checked) { err.textContent = 'The signer must tick the consent box.'; return; }
      if (!S.pad || S.pad.isEmpty()) { err.textContent = 'Draw or type the signature.'; return; }
      const body = { template_id: S.template.id, values: S.form.getValues(), signature: S.pad.get(), consent: true };
      if (dr) { body.draft_id = dr.id; body.draft_version = dr.version; }
      try {
        let r;
        if (ed) { body.reason = (p.querySelector('#es-reason').value || '').trim(); r = await api('POST', `/api/esign/documents/${encodeURIComponent(ed.id)}/revisions`, body); }
        else r = await api('POST', '/api/esign/documents', body);
        toast(`Signed: ${r.title} (revision ${r.revision})`);
        await api('POST', '/api/esign/logout', {}).catch(() => {});
        S.session = null; go('inbox', { openId: { type: 'doc', id: r.document_id } });
      } catch (e) {
        if (e.status === 422 && e.data) { S.form.setErrors(e.data.errors, e.data.mismatches); err.textContent = e.message; }
        else if (e.status === 401) { S.session = null; renderWho(p); err.textContent = e.message; }
        else if (e.status === 409 && dr) { err.textContent = e.message + ' Open it again from the Inbox.'; }
        else err.textContent = e.message;
      }
    });
  }

  function renderWho(p) {
    const box = p.querySelector('#es-who');
    const sign = p.querySelector('#es-signbox');
    if (S.session) {
      box.innerHTML = `Signing as <b>${esc(S.session.signer.name)}</b> (${esc(S.session.signer.code)}). <button type="button" class="es-btn es-btn-ghost" id="es-who-out">Switch person</button>`;
      box.querySelector('#es-who-out').addEventListener('click', async () => { await api('POST', '/api/esign/logout', {}).catch(() => {}); S.session = null; renderWho(p); });
      sign.hidden = false;
      S.pad = F.signaturePad(p.querySelector('#es-sigpad'), { name: S.session.signer.name });
      return;
    }
    sign.hidden = true;
    const ed = S.editing, who = ed ? ed.signer : (S.draft && S.draft.signer);
    box.innerHTML = `<div class="es-small es-muted">The person signing confirms who they are with their employee code and PIN. ${ed ? `Only ${esc(ed.signer.name)} can sign this correction.` : ''}</div>
      <form class="es-row" id="es-who-form" style="margin-top:8px" autocomplete="off"><input class="es-input" id="es-who-code" placeholder="Employee code" style="width:160px" value="${who ? esc(who.code) : ''}"><input class="es-input" id="es-who-pin" type="password" inputmode="numeric" placeholder="PIN" style="width:120px" autocomplete="off"><button class="es-btn es-btn-primary" type="submit">Confirm signer</button><span class="es-err" id="es-who-err"></span></form>`;
    box.querySelector('#es-who-form').addEventListener('submit', async (ev) => {
      ev.preventDefault();
      try { S.session = await api('POST', '/api/esign/identify', { code: box.querySelector('#es-who-code').value, pin: box.querySelector('#es-who-pin').value }); renderWho(p); }
      catch (e) { box.querySelector('#es-who-err').textContent = e.message; box.querySelector('#es-who-pin').value = ''; }
    });
  }


  // ── People ───────────────────────────────────────────────────────────────
  const initials = (n) => String(n || '?').split(/\s+/).map((w) => w[0]).slice(0, 2).join('').toUpperCase();

  /** A small chip editor: shows chips with ×, an input that adds on Enter/comma, and suggestions. */
  function chipEditor(host, initial, suggestions, onChange) {
    let list = [...initial];
    const draw = () => {
      host.innerHTML = `<div class="es-chipbox">${list.map((g, i) => `<span class="es-chip">${esc(g)}<button type="button" class="es-chip-x" data-rm="${i}" aria-label="Remove ${esc(g)}">×</button></span>`).join('')}<input class="es-chipinput" list="${host.id}-dl" placeholder="${list.length ? 'Add another…' : 'Type a group, press Enter'}"></div><datalist id="${host.id}-dl">${suggestions.filter((s) => !list.some((l) => l.toLowerCase() === s.toLowerCase())).map((s) => `<option value="${esc(s)}">`).join('')}</datalist>`;
      const inp = host.querySelector('input');
      const add = () => { const v = inp.value.replace(/,/g, '').trim(); if (v && !list.some((l) => l.toLowerCase() === v.toLowerCase())) { list.push(v); onChange && onChange(list); } draw(); host.querySelector('input').focus(); };
      inp.addEventListener('keydown', (e) => { if (e.key === 'Enter' || e.key === ',') { e.preventDefault(); add(); } else if (e.key === 'Backspace' && !inp.value && list.length) { list.pop(); onChange && onChange(list); draw(); host.querySelector('input').focus(); } });
      inp.addEventListener('change', () => { if (inp.value.trim()) add(); });
      host.querySelectorAll('[data-rm]').forEach((b) => b.addEventListener('click', () => { list.splice(Number(b.dataset.rm), 1); onChange && onChange(list); draw(); }));
    };
    draw();
    return { get: () => { const inp = host.querySelector('input'); const extra = inp && inp.value.replace(/,/g, '').trim(); return extra && !list.some((l) => l.toLowerCase() === extra.toLowerCase()) ? list.concat(extra) : list.slice(); } };
  }

  async function people(p) {
    const d = await api('GET', '/api/esign/signers');
    S.signers = d.signers || [];
    const allGroups = [...new Set(S.signers.flatMap((s) => s.groups || []))].sort((a, b) => a.localeCompare(b));
    const person = (s) => `
      <div class="es-person${s.active ? '' : ' es-person-off'}" data-p="${esc(s.id)}">
        <div class="es-avatar" aria-hidden="true">${esc(initials(s.name))}</div>
        <div class="es-person-main"><div><b>${esc(s.name)}</b> <span class="es-muted es-small es-mono">${esc(s.code)}</span>${s.active ? '' : ' <span class="es-pill">Inactive</span>'}${s.locked_until ? ' <span class="es-pill es-pill-bad">Locked</span>' : ''}${s.external ? ' <span class="es-pill es-pill-info">Outside the organization</span>' : s.has_pin ? '' : ' <span class="es-pill es-pill-warn">No PIN</span>'}</div>
          <div class="es-small es-muted">${esc(s.email || 'No email')}${s.email && !s.external ? ' · can sign in to the staff portal with Google' : ''}${s.has_card ? ' · badge card assigned' : ''}</div>
          <div class="es-chips-ro">${(s.groups || []).map((g) => `<span class="es-chip">${esc(g)}</span>`).join('') || '<span class="es-small es-muted">No groups</span>'}</div></div>
        <div class="es-person-actions">${s.locked_until ? `<button type="button" class="es-btn es-btn-ghost" data-unlock="${esc(s.id)}">Unlock</button>` : ''}<button type="button" class="es-btn es-btn-ghost" data-pin="${esc(s.id)}">Reset PIN</button><button type="button" class="es-btn es-btn-ghost" data-edit="${esc(s.id)}">Edit</button></div>
      </div>`;
    p.innerHTML = `
      <div class="es-toolbar"><p class="es-small es-muted" style="margin:0;max-width:560px">People who can sign forms. Put people in groups, then limit a form to a group in the form builder.</p><button type="button" class="es-btn es-btn-primary" id="es-add-open">+ Add a person</button></div>
      <div id="es-add-box"></div>
      ${allGroups.length ? `<div class="es-chips es-groupbar"><span class="es-small es-muted">Groups</span>${allGroups.map((g) => `<button type="button" class="es-chip es-chip-btn${S.groupFilter === g ? ' es-chip-on' : ''}" data-g="${esc(g)}">${esc(g)} <span class="es-chip-n">${S.signers.filter((s) => (s.groups || []).includes(g)).length}</span></button>`).join('')}</div>` : ''}
      <div class="es-people">${S.signers.filter((s) => !S.groupFilter || (s.groups || []).includes(S.groupFilter)).map(person).join('') || '<p class="es-muted es-empty">No people yet. Add the first person who will sign forms.</p>'}</div>`;
    p.querySelectorAll('[data-g]').forEach((b) => b.addEventListener('click', () => { S.groupFilter = S.groupFilter === b.dataset.g ? '' : b.dataset.g; people(p); }));
    const patch = async (id, body, msg) => { try { await api('PATCH', '/api/esign/signers/' + encodeURIComponent(id), body); toast(msg); show(); } catch (e) { toast(e.message, 'bad'); } };
    const editor = (host, s) => {
      const isNew = !s; s = s || { groups: [] };
      host.innerHTML = `<form class="es-card es-pform" autocomplete="off">
        <div class="es-grid2">
          <label class="es-field"><span class="es-label">Full name</span><input class="es-input" name="name" value="${esc(s.name || '')}" required></label>
          <label class="es-field"><span class="es-label">Employee code</span><input class="es-input" name="code" value="${esc(s.code || '')}" ${isNew ? 'required' : 'disabled'}></label>
          <label class="es-field"><span class="es-label">Email <span class="es-muted">(optional; their Google sign-in and signing links)</span></span><input class="es-input" name="email" type="email" value="${esc(s.email || '')}"></label>
          ${isNew ? '<label class="es-field"><span class="es-label">PIN (4–8 digits)</span><input class="es-input" name="pin" type="password" inputmode="numeric" autocomplete="new-password" required></label>' : `<label class="es-field"><span class="es-label">Badge card <span class="es-muted">(optional, readers not tested)</span></span><input class="es-input" name="card" placeholder="${s.has_card ? 'Assigned. Type a new number to replace it' : 'Card number'}"></label>`}
        </div>
        <div class="es-field"><span class="es-label">Groups</span><div id="es-ge-${esc(s.id || 'new')}"></div></div>
        <div class="es-row es-row-end">${isNew ? '' : `<button type="button" class="es-btn es-btn-ghost" data-toggle>${s.active ? 'Deactivate' : 'Activate'}</button>${s.has_card ? '<button type="button" class="es-btn es-btn-ghost" data-rmcard>Remove card</button>' : ''}`}<button type="button" class="es-btn es-btn-ghost" data-cancel>Cancel</button><button type="submit" class="es-btn es-btn-primary">${isNew ? 'Add person' : 'Save'}</button></div></form>`;
      const ge = chipEditor(host.querySelector(`#es-ge-${CSS.escape(s.id || 'new')}`), s.groups || [], allGroups);
      host.querySelector('[data-cancel]').addEventListener('click', () => { host.innerHTML = ''; });
      const tg = host.querySelector('[data-toggle]'); if (tg) tg.addEventListener('click', () => patch(s.id, { active: !s.active }, s.active ? 'Deactivated' : 'Activated'));
      const rc = host.querySelector('[data-rmcard]'); if (rc) rc.addEventListener('click', () => patch(s.id, { clear_card: true }, 'Card removed'));
      host.querySelector('form').addEventListener('submit', async (ev) => {
        ev.preventDefault(); const f = new FormData(ev.target);
        try {
          if (isNew) await api('POST', '/api/esign/signers', { code: f.get('code'), name: f.get('name'), email: f.get('email'), pin: f.get('pin'), groups: ge.get() });
          else { const body = { name: f.get('name'), email: f.get('email'), groups: ge.get() }; if ((f.get('card') || '').trim()) body.card_uid = f.get('card').trim(); await api('PATCH', '/api/esign/signers/' + encodeURIComponent(s.id), body); }
          toast(isNew ? 'Person added' : 'Saved'); show();
        } catch (e) { toast(e.message, 'bad'); }
      });
      host.querySelector('input').focus();
    };
    p.querySelector('#es-add-open').addEventListener('click', () => editor(p.querySelector('#es-add-box'), null));
    p.querySelectorAll('[data-edit]').forEach((b) => b.addEventListener('click', () => {
      const s = S.signers.find((x) => x.id === b.dataset.edit);
      const row = p.querySelector(`[data-p="${CSS.escape(s.id)}"]`);
      let host = row.nextElementSibling; if (host && host.classList.contains('es-pedit')) { host.remove(); return; }
      host = document.createElement('div'); host.className = 'es-pedit'; row.after(host); editor(host, s);
    }));
    p.querySelectorAll('[data-pin]').forEach((b) => b.addEventListener('click', () => { const pin = prompt('New PIN (4 to 8 digits):'); if (pin) patch(b.dataset.pin, { pin }, 'PIN changed'); }));
    p.querySelectorAll('[data-unlock]').forEach((b) => b.addEventListener('click', () => patch(b.dataset.unlock, { unlock: true }, 'Unlocked')));
  }

  // ── Devices (kiosk links) ───────────────────────────────────────────────────────────────
  async function devices(p) {
    const [d, t, clients] = await Promise.all([api('GET', '/api/esign/kiosks'), api('GET', '/api/esign/templates'), api('GET', '/api/clients').catch(() => [])]);
    const tpls = (t.templates || []).filter((x) => !x.archived);
    const tplName = (id) => (tpls.find((x) => x.id === id) || { name: '(archived form)' }).name;
    const clientName = (id) => { const c = (clients || []).find((x) => x.id === id); return c ? (c.name || c.id) : id; };
    p.innerHTML = `
      <div class="es-card"><h3 class="es-h3">Add a device</h3>
        <form id="es-add-kiosk" class="es-row" style="flex-wrap:wrap;align-items:center">
          <input class="es-input" name="name" placeholder="Device name, e.g. Maintenance room" style="width:260px" required>
          <label class="es-small">Sign out after <input class="es-input" name="idle" type="number" min="20" max="600" value="60" style="width:80px"> s idle</label>
          ${tpls.map((x) => `<label class="es-small"><input type="checkbox" name="tpl" value="${esc(x.id)}" checked> ${esc(x.name)}</label>`).join('')}
          <button class="es-btn es-btn-primary" type="submit">Create link</button>
        </form>
        <div id="es-kiosk-new"></div>
        <p class="es-small es-muted">Open the link on the device (a browser in kiosk mode, or a Web page widget on a layout). The link is shown once; the server keeps only a hash of it. Revoking a link stops that device for good.</p></div>
      <table class="es-table es-list"><thead><tr><th>Name</th><th>Forms</th><th>Linked display</th><th>Idle sign-out</th><th>Created</th><th>Status</th><th></th></tr></thead><tbody>
      ${(d.kiosks || []).map((k) => `<tr><td>${esc(k.name)}</td><td class="es-small">${(k.template_ids || []).length ? esc(k.template_ids.map(tplName).join(', ')) : 'All forms'}</td><td class="es-small">${k.client_id ? esc(clientName(k.client_id)) : '<span class="es-muted">—</span>'}</td><td>${esc(k.idle_seconds)} s</td><td>${fmtTime(k.created_at)} ${esc(k.created_by || '')}</td><td>${k.revoked_at ? '<span class="es-badge">revoked</span>' : '<span class="es-badge es-badge-ok">active</span>'}</td><td>${k.revoked_at ? '' : `<button type="button" class="es-btn es-btn-ghost" data-kedit="${esc(k.id)}">Edit</button> <button type="button" class="es-btn es-btn-ghost" data-revoke="${esc(k.id)}">Revoke</button>`}</td></tr><tr class="es-kedit-row" data-kedit-row="${esc(k.id)}" hidden><td colspan="7"></td></tr>`).join('') || '<tr><td colspan="7" class="es-muted">No devices yet.</td></tr>'}
      </tbody></table>`;
    p.querySelectorAll('[data-kedit]').forEach((b) => b.addEventListener('click', () => {
      const k = d.kiosks.find((x) => x.id === b.dataset.kedit);
      const row = p.querySelector(`[data-kedit-row="${CSS.escape(k.id)}"]`);
      if (!row.hidden) { row.hidden = true; return; }
      const all = !(k.template_ids || []).length;
      row.hidden = false;
      row.firstElementChild.innerHTML = `<form class="es-card es-kedit" autocomplete="off">
        <div class="es-row" style="flex-wrap:wrap;align-items:center;margin-top:0">
          <label class="es-small">Name <input class="es-input" name="name" value="${esc(k.name)}" maxlength="80" style="width:220px"></label>
          <label class="es-small">Sign out after <input class="es-input" name="idle" type="number" min="20" max="600" value="${esc(k.idle_seconds)}" style="width:80px"> s idle</label>
          <label class="es-small">Linked display <select class="es-input" name="client" style="width:auto"><option value="">None</option>${(clients || []).map((c) => `<option value="${esc(c.id)}"${c.id === k.client_id ? ' selected' : ''}>${esc(c.name || c.id)}</option>`).join('')}${k.client_id && !(clients || []).some((c) => c.id === k.client_id) ? `<option value="${esc(k.client_id)}" selected>${esc(k.client_id)}</option>` : ''}</select></label>
        </div>
        <div class="es-row" style="flex-wrap:wrap"><label class="es-small"><input type="checkbox" name="all"${all ? ' checked' : ''}> All forms</label>${tpls.map((x) => `<label class="es-small"><input type="checkbox" name="tpl" value="${esc(x.id)}"${all || (k.template_ids || []).includes(x.id) ? ' checked' : ''}> ${esc(x.name)}</label>`).join('')}</div>
        <p class="es-small es-muted">Linking a display lets an interactive layout on that display use the person signed in on this device as the identity for its entries.</p>
        <div class="es-row es-row-end"><button type="submit" class="es-btn es-btn-primary">Save</button></div></form>`;
      row.querySelector('form').addEventListener('submit', async (ev) => {
        ev.preventDefault();
        const f = new FormData(ev.target);
        const body = { name: f.get('name'), idle_seconds: Number(f.get('idle')) || 60, client_id: f.get('client') || '' };
        if (f.get('all')) body.all_forms = true; else body.template_ids = f.getAll('tpl');
        if (!body.all_forms && !body.template_ids.length) { toast('Pick at least one form, or All forms', 'bad'); return; }
        try { await api('PUT', '/api/esign/kiosks/' + encodeURIComponent(k.id), body); toast('Device saved'); show(); } catch (e) { toast(e.message, 'bad'); }
      });
    }));
    p.querySelector('#es-add-kiosk').addEventListener('submit', async (ev) => {
      ev.preventDefault();
      const f = new FormData(ev.target);
      try {
        const k = await api('POST', '/api/esign/kiosks', { name: f.get('name'), idle_seconds: Number(f.get('idle')) || 60, template_ids: f.getAll('tpl') });
        const url = location.origin + k.path;
        p.querySelector('#es-kiosk-new').innerHTML = `<div class="es-correction"><b>Link for ${esc(k.name)}</b> (copy it now; it is not shown again):<div class="es-mono es-small" style="word-break:break-all;margin:6px 0" id="es-kiosk-url">${esc(url)}</div><button type="button" class="es-btn es-btn-ghost" id="es-kiosk-copy">Copy link</button></div>`;
        p.querySelector('#es-kiosk-copy').addEventListener('click', () => { navigator.clipboard && navigator.clipboard.writeText(url).then(() => toast('Copied'), () => toast('Copy failed; select the link and copy it', 'bad')); });
      } catch (e) { toast(e.message, 'bad'); }
    });
    p.querySelectorAll('[data-revoke]').forEach((b) => b.addEventListener('click', async () => { if (!confirm('Revoke this link? The device stops working until it gets a new one.')) return; try { await api('DELETE', '/api/esign/kiosks/' + encodeURIComponent(b.dataset.revoke)); toast('Revoked'); show(); } catch (e) { toast(e.message, 'bad'); } }));
  }


  // ── Verify ───────────────────────────────────────────────────────────────
  async function verify(p) {
    p.innerHTML = `<div class="es-card"><h3 class="es-h3">Check a signed PDF</h3><p class="es-small es-muted">Choose a PDF that this server produced. It matches only if not a single byte changed since it was sealed.</p>
      <input type="file" id="es-verify-file" accept="application/pdf,.pdf"><div id="es-verify-out" style="margin-top:12px"></div></div>`;
    p.querySelector('#es-verify-file').addEventListener('change', async (ev) => {
      const file = ev.target.files[0]; if (!file) return;
      const out = p.querySelector('#es-verify-out');
      out.innerHTML = '<p class="es-muted">Checking…</p>';
      try {
        const v = await api('POST', '/api/esign/verify', undefined, await file.arrayBuffer());
        out.innerHTML = v.valid
          ? `<div class="es-card"><span class="es-badge es-badge-ok">VALID</span> <b>${esc(v.title || '')}</b><dl class="es-dl"><dt>Document</dt><dd class="es-mono">${esc(v.document_id)}</dd><dt>Revision</dt><dd>${esc(v.revision)} ${v.superseded ? `<span class="es-badge es-badge-warn">superseded by revision ${esc(v.current_revision)}</span>` : '<span class="es-badge es-badge-ok">current</span>'}</dd><dt>Signed by</dt><dd>${esc(v.signer ? v.signer.name + ' (' + v.signer.code + ')' : '')}</dd><dt>Signed</dt><dd>${fmtTime(v.signed_at)}</dd><dt>File SHA-256</dt><dd class="es-mono es-small">${esc(v.pdf_sha256)}</dd><dt>Server key</dt><dd class="es-mono es-small">${esc(v.seal_key)}</dd></dl></div>`
          : `<div class="es-card"><span class="es-badge es-badge-bad">NOT VALID</span> ${esc(v.reason || 'The seal does not match.')}${v.checks ? `<div class="es-small">file hash ${v.checks.file_hash ? '✓' : '✗'} · content hash ${v.checks.content_hash ? '✓' : '✗'} · server signature ${v.checks.server_signature ? '✓' : '✗'}</div>` : ''}${v.pdf_sha256 ? `<div class="es-mono es-small">SHA-256 ${esc(v.pdf_sha256)}</div>` : ''}</div>`;
      } catch (e) { out.innerHTML = `<p class="es-err">${esc(e.message)}</p>`; }
    });
  }

  // ── Audit log ────────────────────────────────────────────────────────────────
  async function audit(p) {
    const d = await api('GET', '/api/esign/audit?limit=300');
    p.innerHTML = `<table class="es-table es-list"><thead><tr><th>When</th><th>What</th><th>Who</th><th>Document</th><th>Where</th><th>Detail</th></tr></thead><tbody>
      ${(d.events || []).map((e) => `<tr><td>${fmtTime(e.at)}</td><td>${esc(e.action)}</td><td>${esc(e.actor || '')}</td><td class="es-mono es-small">${esc((e.document_id || '').slice(0, 8))}</td><td>${esc(e.origin || '')} ${esc(e.client_ip || '')}</td><td class="es-small">${esc(e.detail ? JSON.stringify(e.detail).slice(0, 160) : '')}</td></tr>`).join('') || '<tr><td colspan="6" class="es-muted">Nothing yet.</td></tr>'}
      </tbody></table>`;
  }

  // ── Settings ─────────────────────────────────────────────────────────────
  async function settings(p) {
    p.innerHTML = `<div class="es-seg es-seg-lg" role="tablist">${SETTINGS.map(([k, l]) => `<button type="button" class="es-segbtn${S.settings === k ? ' es-segbtn-on' : ''}" data-s="${k}">${esc(l)}</button>`).join('')}</div><div id="es-set"></div>`;
    p.querySelectorAll('[data-s]').forEach((b) => b.addEventListener('click', () => { S.settings = b.dataset.s; settings(p); }));
    const box = p.querySelector('#es-set');
    box.innerHTML = '<p class="es-muted">Loading…</p>';
    try { await ({ devices, verify, audit, seal, email: emailSettings, portal: portalSettings })[S.settings](box); } catch (e) { box.innerHTML = `<p class="es-err">${esc(e.message)}</p>`; }
  }
  async function emailSettings(p) {
    const d = await api('GET', '/api/esign/settings/smtp');
    const m = d.smtp || {};
    p.innerHTML = `<form class="es-card es-pform" id="es-smtp" autocomplete="off"><h3 class="es-h3">Email (SMTP)</h3>
      <p class="es-small es-muted">Used to email signing links and to ask people outside the organization to confirm their entries. Nothing is emailed until this is set up.</p>
      <div class="es-grid2">
        <label class="es-field"><span class="es-label">Mail server</span><input class="es-input" name="host" value="${esc(m.host || '')}" placeholder="smtp.example.com" required></label>
        <label class="es-field"><span class="es-label">Port</span><input class="es-input" name="port" type="number" min="1" max="65535" value="${esc(m.port || 587)}"></label>
        <label class="es-field"><span class="es-label">Security</span><select class="es-input" name="security">${[['starttls', 'STARTTLS (port 587)'], ['tls', 'TLS (port 465)'], ['none', 'None (local relay only)']].map(([v, l]) => `<option value="${v}"${(m.security || 'starttls') === v ? ' selected' : ''}>${l}</option>`).join('')}</select></label>
        <label class="es-field"><span class="es-label">User name <span class="es-muted">(optional)</span></span><input class="es-input" name="username" value="${esc(m.username || '')}" autocomplete="off"></label>
        <label class="es-field"><span class="es-label">Password</span><input class="es-input" name="password" type="password" autocomplete="new-password" placeholder="${d.has_password ? 'Saved. Leave blank to keep it' : 'Not set'}"></label>
        <label class="es-field"><span class="es-label">Send from</span><input class="es-input" name="from_email" type="email" value="${esc(m.from_email || '')}" placeholder="forms@example.com" required></label>
        <label class="es-field"><span class="es-label">Sender name</span><input class="es-input" name="from_name" value="${esc(m.from_name || '')}" maxlength="80"></label>
      </div>
      ${d.has_password ? '<label class="esb-check"><input type="checkbox" name="clearpw"> Remove the saved password</label>' : ''}
      <div class="es-row es-row-end"><button class="es-btn es-btn-primary" type="submit">Save</button></div>
      <p class="es-small es-muted">The password is stored on the server in a file only the server can read, and is never shown again.</p></form>
      <form class="es-card es-row" id="es-smtp-test" autocomplete="off"><input class="es-input" type="email" id="es-smtp-to" placeholder="Send a test to…" style="flex:1;min-width:200px" required><button class="es-btn es-btn-ghost" type="submit"${d.configured ? '' : ' disabled'}>Send test email</button><span id="es-smtp-out" class="es-small"></span></form>
      <details class="es-fold"${(d.log || []).length ? ' open' : ''}><summary>Recently sent (${(d.log || []).length})</summary><table class="es-table es-list"><thead><tr><th>When</th><th>To</th><th>Subject</th><th>Result</th></tr></thead><tbody>${(d.log || []).map((l) => `<tr><td>${fmtTime(l.at)}</td><td>${esc(l.to)}</td><td>${esc(l.subject)}</td><td>${l.status === 'sent' ? '<span class="es-pill es-pill-ok">Sent</span>' : `<span class="es-pill es-pill-bad">Failed</span> <span class="es-small">${esc(l.error || '')}</span>`}</td></tr>`).join('') || '<tr><td colspan="4" class="es-muted">Nothing sent yet.</td></tr>'}</tbody></table></details>`;
    p.querySelector('#es-smtp').addEventListener('submit', async (ev) => {
      ev.preventDefault(); const f = new FormData(ev.target);
      const body = { host: f.get('host'), port: Number(f.get('port')) || 587, security: f.get('security'), username: f.get('username'), from_email: f.get('from_email'), from_name: f.get('from_name') };
      if (f.get('password')) body.password = f.get('password'); else if (f.get('clearpw')) body.password = '';
      try { await api('PUT', '/api/esign/settings/smtp', body); toast('Email settings saved'); emailSettings(p); } catch (e) { toast(e.message, 'bad'); }
    });
    p.querySelector('#es-smtp-test').addEventListener('submit', async (ev) => {
      ev.preventDefault(); const out = p.querySelector('#es-smtp-out'); out.textContent = 'Sending…';
      try { await api('POST', '/api/esign/settings/smtp/test', { to: p.querySelector('#es-smtp-to').value }); out.innerHTML = '<span class="es-pill es-pill-ok">Sent. Check the inbox.</span>'; }
      catch (e) { out.innerHTML = `<span class="es-err">${esc(e.message)}</span>`; }
    });
  }

  async function portalSettings(p) {
    const d = await api('GET', '/api/esign/settings/portal');
    const s = d.portal || {};
    const portalUrl = `${d.effective_base_url || location.origin}/esign/`;
    p.innerHTML = `<div class="es-card"><h3 class="es-h3">Staff portal</h3>
      <p class="es-small es-muted">People sign in on their own phone or computer to fill in forms, sign drafts that came from displays, and approve forms waiting for them. They only ever see their own forms.</p>
      <p><a class="es-link es-mono" href="${esc(portalUrl)}" target="_blank" rel="noopener">${esc(portalUrl)}</a></p></div>
      <form class="es-card es-pform" id="es-portal" autocomplete="off">
        <div class="es-label">How staff sign in</div>
        <label class="esb-check"><input type="checkbox" name="google"${s.google ? ' checked' : ''}> With Google (their verified Google email must match their email in People)</label>
        <label class="esb-check"><input type="checkbox" name="pin"${s.pin ? ' checked' : ''}> With employee code and PIN</label>
        <label class="es-field"><span class="es-label">Add people automatically for these Google domains <span class="es-muted">(optional)</span></span><input class="es-input" name="domains" value="${esc((s.auto_create_domains || []).join(', '))}" placeholder="example.com"></label>
        <label class="es-field"><span class="es-label">Address used in emailed links</span><input class="es-input" name="base_url" value="${esc(s.base_url || '')}" placeholder="${esc(d.effective_base_url || 'https://signage.example.com')}"></label>
        <label class="esb-check"><input type="checkbox" name="notify_next"${s.notify_next ? ' checked' : ''}> Email the next person when a form needs another signature</label>
        <div class="es-label" style="margin-top:12px">People outside the organization (display layouts)</div>
        <div class="es-grid2"><label class="es-field"><span class="es-label">Entries per display per hour</span><input class="es-input" type="number" name="per_display" min="1" max="500" value="${esc(s.external_per_display_hour || 10)}"></label>
        <label class="es-field"><span class="es-label">Entries per email address per hour</span><input class="es-input" type="number" name="per_email" min="1" max="50" value="${esc(s.external_per_email_hour || 3)}"></label></div>
        <div class="es-row es-row-end"><button class="es-btn es-btn-primary" type="submit">Save</button></div></form>
      <div class="es-card"><h3 class="es-h3">Google sign-in ${d.google_configured ? '<span class="es-pill es-pill-ok">Configured</span>' : '<span class="es-pill es-pill-warn">Not configured</span>'}</h3>
        ${d.google_configured ? '' : `<p class="es-small">${esc(d.google_missing || '')}</p>`}
        <p class="es-small es-muted">In Google Cloud Console create an OAuth client of type “Web application” and add these authorized redirect URIs:</p>
        <ul class="es-small es-mono">${(d.google_redirect_uris || [`${location.origin}/api/auth/google/callback`, `${location.origin}/api/esign/portal/google/callback`]).map((u) => `<li>${esc(u)}</li>`).join('')}</ul>
        <p class="es-small es-muted">Then set SIGNAGE_GOOGLE_CLIENT_ID, SIGNAGE_GOOGLE_CLIENT_SECRET and SIGNAGE_PUBLIC_URL (and optionally SIGNAGE_GOOGLE_ALLOWED_DOMAINS) in the server's environment and restart it.</p></div>`;
    p.querySelector('#es-portal').addEventListener('submit', async (ev) => {
      ev.preventDefault(); const f = new FormData(ev.target);
      const body = { google: !!f.get('google'), pin: !!f.get('pin'), notify_next: !!f.get('notify_next'), base_url: f.get('base_url'), auto_create_domains: String(f.get('domains') || '').split(/[\s,;]+/).filter(Boolean), external_per_display_hour: Number(f.get('per_display')) || 10, external_per_email_hour: Number(f.get('per_email')) || 3 };
      try { await api('PUT', '/api/esign/settings/portal', body); toast('Saved'); portalSettings(p); } catch (e) { toast(e.message, 'bad'); }
    });
  }

  async function seal(p) {
    const st = S.status || (S.status = await api('GET', '/api/esign/status'));
    p.innerHTML = `<div class="es-card"><h3 class="es-h3">Seal key</h3><p class="es-small es-muted">Every signed PDF is sealed with this server's key. Anyone can check a PDF against it under “Verify a PDF”; a PDF that was changed afterwards no longer matches.</p>
      <dl class="es-dl"><dt>Key fingerprint</dt><dd class="es-mono es-small">${esc(st.seal.key)}</dd><dt>Method</dt><dd>${esc(st.seal.alg)}</dd><dt>Signed documents</dt><dd>${esc(st.documents)}</dd><dt>People who can sign</dt><dd>${esc(st.active_signers)}</dd><dt>Idle sign-out</dt><dd>${esc(st.kiosk_idle_seconds)} seconds on a shared device</dd><dt>Badge readers</dt><dd class="es-small">${esc(st.identity && st.identity.card_reader)}</dd></dl></div>
      <details class="es-fold"><summary>Open-source libraries used</summary><table class="es-table es-list"><tbody>${(st.libraries || []).map((l) => `<tr><td>${esc(l.name)}</td><td class="es-small">${esc(l.use)}</td><td class="es-small es-muted">${esc(l.license)}</td></tr>`).join('')}</tbody></table></details>`;
  }

  // ── Forms (cards + visual builder) ───────────────────────────────────────
  async function forms(p) {
    await window.EsignBuilder.mount(p, {
      api, toast, esc, download,
      fill: (templateId) => startFill({ from: 'forms', template: templateId }),
      people: async () => { try { return (await api('GET', '/api/esign/signers')).signers || []; } catch (_) { return []; } },
    });
  }

  window.EsignAdmin = {
    async load() {
      if (!root()) return;
      if (!S.status) { try { S.status = await api('GET', '/api/esign/status'); } catch (_) {} }
      frame(); show();
    },
  };
})();
