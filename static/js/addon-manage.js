/* Generic "Manage" panels for signed add-on packages (System > Add-ons > Signed add-on packages).
 *
 * The server decides which add-ons have a panel (`manage: { panel, title }` in GET /api/addons/v2, host-declared so
 * a package manifest can never make the page load a script). A panel's script registers itself here:
 *
 *   window.AddonManage.register('my-panel', { mount(el, api) { ... }, unmount() { ... } });
 *
 * and the Manage button opens it in a modal on the same page. `mount` gets the modal body element and
 * `{ close() }`; `unmount` (optional) runs when the modal closes (stop timers there).
 */
(function () {
  'use strict';
  const panels = Object.create(null);
  let open = null;

  function close() {
    if (!open) return;
    const { overlay, panel, onKey } = open;
    open = null;
    document.removeEventListener('keydown', onKey, true);
    try { if (panel && typeof panel.unmount === 'function') panel.unmount(); } catch (_) { /* closing must not fail */ }
    overlay.remove();
  }

  function show(id, title) {
    close();
    const panel = panels[id];
    const overlay = document.createElement('div');
    overlay.className = 'addon-manage-overlay';
    overlay.style.cssText = 'position:fixed;inset:0;background:rgba(0,0,0,.7);z-index:2100;display:flex;align-items:center;justify-content:center;';
    overlay.innerHTML = `<div class="addon-manage-modal" role="dialog" aria-modal="true" aria-label="${String(title || 'Manage').replace(/[&<>"']/g, '')}"
        style="background:var(--bg-modal,#16162a);border:1px solid var(--border-color,#333);border-radius:8px;width:min(1180px,96vw);max-height:92vh;display:flex;flex-direction:column;">
      <div style="display:flex;align-items:center;justify-content:space-between;gap:1rem;padding:.75rem 1.25rem;border-bottom:1px solid var(--border-color,#333);">
        <div class="addon-manage-title" style="font-weight:600;font-size:1.05rem;"></div>
        <button type="button" class="btn btn-secondary btn-sm addon-manage-close" aria-label="Close">Close</button>
      </div>
      <div class="addon-manage-body" style="padding:1rem 1.25rem;overflow:auto;"></div></div>`;
    overlay.querySelector('.addon-manage-title').textContent = title || 'Manage';
    const body = overlay.querySelector('.addon-manage-body');
    const onKey = (e) => { if (e.key === 'Escape') { e.stopPropagation(); close(); } };
    overlay.addEventListener('mousedown', (e) => { if (e.target === overlay) close(); });
    overlay.querySelector('.addon-manage-close').addEventListener('click', close);
    document.addEventListener('keydown', onKey, true);
    document.body.appendChild(overlay);
    open = { overlay, panel, onKey };
    if (!panel) { body.textContent = 'This add-on has no management panel in this build.'; return; }
    try {
      const r = panel.mount(body, { close });
      if (r && typeof r.catch === 'function') r.catch((e) => { body.textContent = String((e && e.message) || e); });
    } catch (e) { body.textContent = String((e && e.message) || e); }
  }

  window.AddonManage = {
    register(id, panel) { panels[id] = panel; },
    has(id) { return !!panels[id]; },
    open: show,
    close,
    isOpen() { return !!open; },
  };
})();
