// App navigation and page logic
const MAX_APP_RESPONSE_BYTES = 4 * 1024 * 1024;
async function readAppTextBounded(response, maximumBytes = MAX_APP_RESPONSE_BYTES) {
    const reader = response.body && response.body.getReader ? response.body.getReader() : null;
    if (!reader) throw new Error('response body is unavailable');
    const decoder = new TextDecoder(); let total = 0, text = '';
    try {
        while (true) {
            const part = await reader.read();
            if (part.done) { text += decoder.decode(); return text; }
            const value = part.value || new Uint8Array();
            total += value.byteLength;
            if (total > maximumBytes) {
                try { await reader.cancel(); } catch (_) {}
                throw new Error('response exceeds its size limit');
            }
            text += decoder.decode(value, { stream: true });
        }
    } finally { reader.releaseLock(); }
}
async function readAppBlobBounded(response, maximumBytes = 64 * 1024 * 1024) {
    const reader = response.body && response.body.getReader ? response.body.getReader() : null;
    if (!reader) throw new Error('response body is unavailable');
    const chunks = []; let total = 0;
    try {
        while (true) {
            const part = await reader.read();
            if (part.done) {
                return new Blob(chunks, { type: response.headers.get('content-type') || 'application/octet-stream' });
            }
            const value = part.value || new Uint8Array();
            total += value.byteLength;
            if (total > maximumBytes) {
                try { await reader.cancel(); } catch (_) {}
                throw new Error('response exceeds its size limit');
            }
            chunks.push(value);
        }
    } finally { reader.releaseLock(); }
}
async function readAppJsonBounded(response, maximumBytes = MAX_APP_RESPONSE_BYTES) {
    return JSON.parse(await readAppTextBounded(response, maximumBytes));
}


// After the server accepted an update or rollback it exits and systemd starts the new binary a few seconds later.
// Poll /api/version until the new process answers, instead of reloading blindly into a connection error.
async function waitForServerRestart(setStatus, opts = {}) {
    const timeoutMs = opts.timeoutMs || 180000;
    const expectedTag = opts.expectedTag || '';
    const expectedCommit = opts.expectedCommit && opts.expectedCommit !== 'unknown' ? opts.expectedCommit : '';
    const started = Date.now();
    let sawDown = false;
    let before = null;
    try { before = await API.getVersion(); } catch (e) { sawDown = true; }
    const sleep = (ms) => new Promise(r => setTimeout(r, ms));
    while (Date.now() - started < timeoutMs) {
        await sleep(1500);
        let running = null;
        try { running = await API.getVersion(); } catch (e) { running = null; }
        if (!running) {
            sawDown = true;
            setStatus('Server is restarting… reconnecting (' + Math.round((Date.now() - started) / 1000) + 's)');
            continue;
        }
        const tag = running.release_tag || '';
        const commit = running.git_commit || '';
        const changed = (expectedTag && tag === expectedTag) || (expectedCommit && commit === expectedCommit);
        const processUptime = (v) => (v && typeof v.process_uptime_seconds === 'number') ? v.process_uptime_seconds : null;
        const restarted = before && (
            (processUptime(running) !== null && processUptime(before) !== null && processUptime(running) < processUptime(before))
            // Older servers only report machine uptime, which does not reset on a service restart.
            || (processUptime(running) === null && typeof running.uptime_seconds === 'number' && typeof before.uptime_seconds === 'number'
                && running.uptime_seconds < before.uptime_seconds)
        );
        if (sawDown || restarted || (changed && (!before || tag !== before.release_tag || commit !== before.git_commit))) {
            return { ok: true, running };
        }
        setStatus('Update applied. Waiting for the server to restart…');
    }
    return { ok: false };
}

(function bootstrapAuth(){
    let pendingReauth = null;
    let reauthOriginalText = null;
    function showOverlay(){
        const o = document.getElementById('auth-login-overlay');
        if (o) o.hidden = false;
    }
    function hideOverlay(){
        const o = document.getElementById('auth-login-overlay');
        if (o) o.hidden = true;
    }
    function showSetup(){
        const o = document.getElementById('auth-setup-overlay');
        if (o) o.hidden = false;
        hideOverlay();
    }
    function hideSetup(){
        const o = document.getElementById('auth-setup-overlay');
        if (o) o.hidden = true;
    }
    function setReauthMode(enabled) {
        const title = document.querySelector('.auth-login-title');
        const sub = document.querySelector('.auth-login-sub');
        const hint = document.querySelector('.auth-login-hint');
        const submit = document.querySelector('.auth-login-submit');
        if (!title || !sub || !hint || !submit) return;
        if (enabled) {
            if (!reauthOriginalText) reauthOriginalText = {
                title: title.textContent, sub: sub.textContent,
                hint: hint.textContent, submit: submit.textContent,
            };
            title.textContent = 'Re-authenticate to control this client';
            sub.textContent = 'Sign in again to unlock client controls. Your saved site password can fill this form.';
            hint.textContent = 'Client control stays authorized while commands are sent, up to 20 minutes idle.';
            submit.textContent = 'Re-authenticate';
        } else if (reauthOriginalText) {
            title.textContent = reauthOriginalText.title;
            sub.textContent = reauthOriginalText.sub;
            hint.textContent = reauthOriginalText.hint;
            submit.textContent = reauthOriginalText.submit;
            reauthOriginalText = null;
        }
    }
    window.requestClientControlReauth = function (scope) {
        if (pendingReauth) return pendingReauth.promise;
        let resolveRequest;
        let rejectRequest;
        const promise = new Promise((resolve, reject) => { resolveRequest = resolve; rejectRequest = reject; });
        pendingReauth = { scope, promise, resolve: resolveRequest, reject: rejectRequest };
        setReauthMode(true);
        const overlay = document.getElementById('auth-login-overlay');
        if (overlay) overlay.hidden = false;
        const password = document.getElementById('auth-login-password');
        if (password) { password.value = ''; password.focus(); }
        return promise;
    };
    async function refreshAuthGate(){
        try {
            const setup = await API.setupStatus();
            if (setup.setup_required) {
                showSetup();
                return;
            }
            hideSetup();
            const s = await API.status();
            if (!s.authenticated) showOverlay();
            else hideOverlay();
        } catch (_) { showOverlay(); }
    }
    function wire(){
        const form = document.getElementById('auth-login-form');
        const setupForm = document.getElementById('auth-setup-form');
        if (!form || !setupForm) { setTimeout(wire, 100); return; }
        if (form.dataset.wired) return;
        form.dataset.wired = '1';
        setupForm.dataset.wired = '1';
        const errEl = document.getElementById('auth-login-error');
        const setupErrEl = document.getElementById('auth-setup-error');
        const gbtn = document.getElementById('auth-google-login');
        if (gbtn && !gbtn.dataset.wired) {
            gbtn.dataset.wired = '1';
            gbtn.onclick = async () => { try { await API.loginWithGoogle(); } catch (err) { errEl.textContent = err.message; errEl.hidden = false; } };
        }
        form.addEventListener('submit', async (e) => {
            e.preventDefault();
            errEl.hidden = true;
            const pw = document.getElementById('auth-login-password').value || '';
            const usernameEl = document.getElementById('auth-login-username');
            const username = usernameEl ? usernameEl.value.trim() : '';
            try {
                const reauth = pendingReauth;
                await API.login(pw, username, reauth ? reauth.scope : undefined);
                if (reauth) {
                    pendingReauth = null;
                    setReauthMode(false);
                    hideOverlay();
                    reauth.resolve();
                    return;
                }
                hideOverlay();
                if (window.ScreentraPermissions && typeof ScreentraPermissions.load === 'function') {
                    const me = await ScreentraPermissions.load();
                    const nameEl = document.getElementById('account-menu-name');
                    const roleEl = document.getElementById('account-menu-role');
                    if (nameEl && me && me.username) nameEl.textContent = me.username;
                    if (roleEl && me && me.role) roleEl.textContent = me.role;
                }
                if (typeof App !== 'undefined' && App.refreshMaintenanceBanner) App.refreshMaintenanceBanner();
                if (typeof App !== 'undefined' && App.refreshEmergencyPageSettings) App.refreshEmergencyPageSettings();
                if (window.ScreentraApprovals && typeof ScreentraApprovals.refreshVisibility === 'function') {
                    await ScreentraApprovals.refreshVisibility();
                }
                if (typeof App !== 'undefined' && typeof App.restoreApprovalsRoute === 'function') App.restoreApprovalsRoute();
                if (window.HallPassAdmin) window.HallPassAdmin.refreshStatus();
                if (window.TemplatesPage && TemplatesPage.refreshList) TemplatesPage.refreshList();
                // Refresh only the page the user is currently viewing. Hidden
                // pages load lazily when opened instead of competing with the
                // initial dashboard render.
                const activePage = document.querySelector('.page.active')?.id;
                if (activePage === 'page-displays' && typeof App !== 'undefined' && App.loadConnectedClientsPage) await App.loadConnectedClientsPage();
                if (activePage === 'page-system' && typeof App !== 'undefined' && App.loadSystemPage) await App.loadSystemPage();
                // Deep links such as #google-directory may have opened System
                // before sign-in finished; apply them again now that APIs work.
                if (typeof App !== 'undefined' && typeof App.applyLegacyDashboardRoutes === 'function') App.applyLegacyDashboardRoutes();
                if (activePage === 'page-editor' && typeof Editor !== 'undefined' && typeof Editor.resetZoomToFit === 'function') Editor.resetZoomToFit();
                if (activePage === 'page-editor' && typeof Editor !== 'undefined' && typeof Editor.refresh === 'function') await Editor.refresh();
                if (activePage === 'page-editor' && typeof Editor !== 'undefined' && typeof Editor.onEditorShown === 'function') Editor.onEditorShown();
            } catch (err) {
                errEl.textContent = err.message || 'login failed';
                errEl.hidden = false;
            }
        });
        setupForm.addEventListener('submit', async (e) => {
            e.preventDefault();
            setupErrEl.hidden = true;
            const username = document.getElementById('auth-setup-username').value.trim();
            const displayName = document.getElementById('auth-setup-display-name').value.trim();
            const password = document.getElementById('auth-setup-password').value || '';
            const confirm = document.getElementById('auth-setup-confirm').value || '';
            if (password !== confirm) {
                setupErrEl.textContent = 'Passwords do not match';
                setupErrEl.hidden = false;
                return;
            }
            try {
                const showEmergency = document.getElementById('auth-setup-show-emergency');
                await API.createInitialAdmin(username, displayName, password, showEmergency && showEmergency.checked);
                window.location.reload();
            } catch (err) {
                setupErrEl.textContent = err.message || 'setup failed';
                setupErrEl.hidden = false;
            }
        });
        window.addEventListener('ripley:unauthorized', refreshAuthGate);
    }
    document.addEventListener('DOMContentLoaded', wire);
    if (document.readyState !== 'loading') wire();
    // Check setup state before deciding whether to show sign-in.
    (async () => {
        try {
            while (typeof API === 'undefined' || typeof API.setupStatus !== 'function') {
                await new Promise(resolve => setTimeout(resolve, 50));
            }
            await refreshAuthGate();
        } catch (_) { showOverlay(); }
    })();
})();

// Global HTML escape helper. Prefer this over inline regex substitutions.
window.esc = window.esc || function (v) { return String(v == null ? "" : v).replace(/[&<>"'`]/g, function (c) { return ({ "&":"&amp;", "<":"&lt;", ">":"&gt;", '"':"&quot;", "'":"&#39;", "`":"&#96;" })[c]; }); };

window.utcIsoToLocalInput = window.utcIsoToLocalInput || function (iso) {
  if (!iso) return '';
  const date = new Date(iso);
  if (!Number.isFinite(date.getTime())) return '';
  const pad = (n) => String(n).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`;
};
window.localInputToUtcIso = window.localInputToUtcIso || function (value) {
  if (!value) return null;
  const date = new Date(value);
  if (!Number.isFinite(date.getTime())) return null;
  return date.toISOString().replace(/\.\d{3}Z$/, 'Z');
};
window.contentExpiryStatus = window.contentExpiryStatus || function (publishAt, expiresAt, nowMs) {
  const now = Number.isFinite(nowMs) ? nowMs : Date.now();
  const expires = expiresAt ? Date.parse(expiresAt) : NaN;
  const publish = publishAt ? Date.parse(publishAt) : NaN;
  if (Number.isFinite(expires) && expires <= now) return 'Expired';
  if (Number.isFinite(publish) && publish > now) return 'Scheduled';
  if (Number.isFinite(expires) && (expires - now) <= 48 * 60 * 60 * 1000) return 'Expiring soon';
  return '';
};
window.contentExpiryBadgeHtml = window.contentExpiryBadgeHtml || function (publishAt, expiresAt) {
  const status = window.contentExpiryStatus(publishAt, expiresAt);
  if (!status) return '';
  const tone = status === 'Expired' ? '#fca5a5' : (status === 'Scheduled' ? '#93c5fd' : '#fbbf24');
  return `<span class="content-expiry-badge" data-expiry-status="${window.esc(status)}" style="display:inline-block;margin-left:.35rem;padding:.05rem .4rem;border-radius:999px;border:1px solid ${tone};color:${tone};font-size:.7rem;font-weight:700;">${window.esc(status)}</span>`;
};

function scheduleTimeToMinutes(value) {
    const parts = String(value || '').split(':');
    const isTwoDigits = value => value.length === 2 && Array.from(value).every(char => char >= '0' && char <= '9');
    if (parts.length !== 2 || !isTwoDigits(parts[0]) || !isTwoDigits(parts[1])) return null;
    const hours = Number(parts[0]);
    const minutes = Number(parts[1]);
    return hours < 24 && minutes < 60 ? hours * 60 + minutes : null;
}

function adjustScheduleWindowEdge(window, edge, requestedMinute) {
    const start = scheduleTimeToMinutes(window?.start_time);
    const end = scheduleTimeToMinutes(window?.end_time);
    if (start === null || end === null || (edge !== 'start' && edge !== 'end')) return false;

    const requested = Number(requestedMinute);
    if (!Number.isFinite(requested)) return false;
    const minute = Math.max(0, Math.min(1425, Math.round(requested / 15) * 15));
    const wrapsMidnight = start > end;
    let adjusted = minute;
    if (edge === 'start') {
        adjusted = wrapsMidnight ? Math.max(minute, end + 15) : Math.min(minute, end - 15);
    } else {
        adjusted = wrapsMidnight ? Math.min(minute, start - 15) : Math.max(minute, start + 15);
    }
    adjusted = Math.max(0, Math.min(1425, adjusted));
    if (edge === 'start') window.start_time = `${String(Math.floor(adjusted / 60)).padStart(2, '0')}:${String(adjusted % 60).padStart(2, '0')}`;
    else window.end_time = `${String(Math.floor(adjusted / 60)).padStart(2, '0')}:${String(adjusted % 60).padStart(2, '0')}`;
    return true;
}

function buildDisplayScheduleTimeline({ dayMask, startTime, endTime, dayWindows }) {
    const dayNames = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
    const hasDayWindows = Array.isArray(dayWindows) && dayWindows.length > 0;
    const sourceWindows = hasDayWindows ? dayWindows : dayNames.map((_, day) => ({
        day,
        enabled: Number(dayMask) === -1 || Number(dayMask) === 127 || (Number(dayMask) & (1 << day)) !== 0,
        start_time: startTime,
        end_time: endTime,
    }));
    const windowsByDay = new Map(sourceWindows.map(window => [Number(window.day), window]));
    const windows = dayNames.map((_, day) => windowsByDay.get(day) || {
        day, enabled: false, start_time: '', end_time: '', intervals: [],
    });
    const intervalsFor = window => Array.isArray(window.intervals) && window.intervals.length
        ? window.intervals
        : [{ start_time: window.start_time, end_time: window.end_time }];
    return dayNames.map((name, day) => {
        const segments = [];
        const window = windows[day];
        const intervals = intervalsFor(window);
        intervals.forEach((interval, intervalIndex) => {
            const start = scheduleTimeToMinutes(interval.start_time);
            const end = scheduleTimeToMinutes(interval.end_time);
            if (!window.enabled || start === null || end === null || start === end) return;
            if (start < end) segments.push({ startMinute: start, endMinute: end, windowDay: day, intervalIndex, edgeStart: 'start', edgeEnd: 'end' });
            else segments.push({ startMinute: start, endMinute: 1440, windowDay: day, intervalIndex, edgeStart: 'start', edgeEnd: null });
        });
        const previousDay = (day + 6) % 7;
        intervalsFor(windows[previousDay]).forEach((interval, intervalIndex) => {
            const start = scheduleTimeToMinutes(interval.start_time);
            const end = scheduleTimeToMinutes(interval.end_time);
            if (windows[previousDay].enabled && start !== null && end !== null && start > end) {
                segments.push({ startMinute: 0, endMinute: end, windowDay: previousDay, intervalIndex, edgeStart: null, edgeEnd: 'end' });
            }
        });
        return {
            day, name, selected: Boolean(window.enabled),
            startTime: intervals[0]?.start_time || window.start_time || '',
            endTime: intervals[0]?.end_time || window.end_time || '', segments,
        };
    });
}

function normalizeScheduleDayWindows({ dayWindows, dayMask, startTime, endTime }) {
    const dayNames = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
    const valid = Array.isArray(dayWindows) && dayWindows.length === 7
        && new Set(dayWindows.map(window => Number(window?.day))).size === 7
        && dayWindows.every(window => Number.isInteger(Number(window?.day)) && Number(window.day) >= 0 && Number(window.day) <= 6);
    const byDay = new Map(valid ? dayWindows.map(window => [Number(window.day), window]) : []);
    return dayNames.map((_, day) => {
        const saved = byDay.get(day);
        const selectedByLegacyMask = Number(dayMask) === -1 || Number(dayMask) === 127 || (Number(dayMask) & (1 << day)) !== 0;
        const normalizedStart = saved?.start_time || startTime || '09:00';
        const normalizedEnd = saved?.end_time || endTime || '17:00';
        const intervals = Array.isArray(saved?.intervals) && saved.intervals.length
            ? saved.intervals.map(interval => ({ start_time: interval.start_time, end_time: interval.end_time }))
            : [{ start_time: normalizedStart, end_time: normalizedEnd }];
        return {
            day,
            enabled: saved ? Boolean(saved.enabled) : selectedByLegacyMask,
            start_time: intervals[0].start_time,
            end_time: intervals[0].end_time,
            intervals,
        };
    });
}

function buildScheduleDayWindowsPayload(dayWindows) {
    if (!Array.isArray(dayWindows) || dayWindows.length !== 7) return null;
    const normalized = Array(7);
    for (const window of dayWindows) {
        const day = Number(window?.day);
        if (!Number.isInteger(day) || day < 0 || day > 6 || normalized[day]) return null;
        const intervals = Array.isArray(window.intervals) && window.intervals.length
            ? window.intervals.map(interval => ({ start_time: interval.start_time, end_time: interval.end_time }))
            : [{ start_time: window.start_time, end_time: window.end_time }];
        if (!intervals.length || intervals.length > 24) return null;
        if (intervals.some(interval => scheduleTimeToMinutes(interval.start_time) === null
            || scheduleTimeToMinutes(interval.end_time) === null
            || (Boolean(window.enabled) && interval.start_time === interval.end_time))) return null;
        normalized[day] = {
            day,
            enabled: Boolean(window.enabled),
            start_time: intervals[0].start_time,
            end_time: intervals[0].end_time,
            intervals,
        };
    }
    if (normalized.some(window => !window)) return null;
    const active = normalized.filter(window => window.enabled);
    if (!active.length) return null;
    const ranges = [];
    for (const window of active) {
        for (const interval of window.intervals) {
            const start = scheduleTimeToMinutes(interval.start_time);
            const end = scheduleTimeToMinutes(interval.end_time);
            const absoluteStart = window.day * 1440 + start;
            const absoluteEnd = window.day * 1440 + end + (end < start ? 1440 : 0);
            ranges.push([absoluteStart, absoluteEnd]);
        }
    }
    for (let left = 0; left < ranges.length; left += 1) {
        for (let right = left + 1; right < ranges.length; right += 1) {
            const [leftStart, leftEnd] = ranges[left];
            const [rightStart, rightEnd] = ranges[right];
            if ([-10080, 0, 10080].some(shift => leftStart < rightEnd + shift && rightStart + shift < leftEnd)) return null;
        }
    }
    return {
        day_of_week: active.reduce((mask, window) => mask | (1 << window.day), 0),
        start_time: active[0].start_time,
        end_time: active[0].end_time,
        day_windows: normalized,
    };
}

function buildPowerSchedulePayload({ targetClient, displayOption, action, controlMethod, brightness, contrast }) {
    const client = String(targetClient || '').trim();
    const rawIndex = displayOption && displayOption.value != null
        ? String(displayOption.value).trim() : '';
    const displayIndex = Number.parseInt(rawIndex, 10);
    if (!client || !rawIndex || !Number.isInteger(displayIndex) || displayIndex < 0) return null;

    const connector = String(
        displayOption.dataset?.connector || displayOption.dataset?.label || displayOption.textContent || ''
    ).trim();
    const displayName = (connector || `Display ${displayIndex}`).slice(0, 256);
    const display = `${client}:${displayName}`.slice(0, 256);
    if (action === 'display_settings') {
        if (controlMethod !== 'ddc') return null;
        const supplied = value => value !== null && value !== undefined && value !== '';
        const valid = value => Number.isInteger(value) && value >= 0 && value <= 100;
        if ((!supplied(brightness) && !supplied(contrast)) || (supplied(brightness) && !valid(brightness)) || (supplied(contrast) && !valid(contrast))) return null;
        return {
            display, display_name: displayName, display_index: displayIndex,
            action, power_state: null, control_method: 'ddc',
            ...(supplied(brightness) ? { brightness } : {}),
            ...(supplied(contrast) ? { contrast } : {}),
        };
    }
    return {
        display,
        display_name: displayName,
        display_index: displayIndex,
        action,
        power_state: action === 'power_on' ? 'on' : action === 'display_sleep' ? 'sleep' : 'off',
        control_method: controlMethod,
    };
}

const POWER_SCHEDULE_ACTIONS = ['power_on', 'power_off', 'display_sleep'];
const POWER_ACTION_LABELS = {
    power_on: 'Power On',
    display_sleep: 'Display Sleep',
    power_off: 'Power Off',
};

function powerScheduleDisplayTarget(schedule) {
    const client = String(schedule?.target_client || '').trim();
    const rawIndex = schedule?.display_index;
    const parsed = Number(rawIndex);
    const allDisplays = rawIndex === null || rawIndex === undefined || rawIndex === ''
        || (Number.isInteger(parsed) && parsed < 0);
    return {
        client,
        displayIndex: allDisplays ? null : (Number.isInteger(parsed) ? parsed : 0),
        allDisplays,
    };
}

function powerSchedulesShareDisplay(left, right) {
    const a = powerScheduleDisplayTarget(left);
    const b = powerScheduleDisplayTarget(right);
    if (!a.client || a.client !== b.client) return false;
    if (a.allDisplays || b.allDisplays) return true;
    return a.displayIndex === b.displayIndex;
}

function powerScheduleIsEnabled(schedule) {
    if (!POWER_SCHEDULE_ACTIONS.includes(schedule?.action)) return false;
    const windows = Array.isArray(schedule.day_windows) ? schedule.day_windows : [];
    if (windows.length) return windows.some(window => window?.enabled);
    const mask = Number(schedule.day_of_week);
    return mask === -1 || mask === 127 || mask > 0;
}

function powerScheduleWeeklyRanges(schedule) {
    const ranges = [];
    const windows = Array.isArray(schedule?.day_windows) ? schedule.day_windows : [];
    const source = windows.length
        ? windows
        : Array.from({ length: 7 }, (_, day) => ({
            day,
            enabled: Number(schedule?.day_of_week) === -1
                || Number(schedule?.day_of_week) === 127
                || (Number(schedule?.day_of_week) & (1 << day)) !== 0,
            start_time: schedule?.start_time,
            end_time: schedule?.end_time,
        }));
    for (const window of source) {
        if (!window?.enabled) continue;
        const day = Number(window.day);
        if (!Number.isInteger(day) || day < 0 || day > 6) continue;
        const intervals = Array.isArray(window.intervals) && window.intervals.length
            ? window.intervals
            : [{ start_time: window.start_time, end_time: window.end_time }];
        for (const interval of intervals) {
            const start = scheduleTimeToMinutes(interval.start_time);
            const end = scheduleTimeToMinutes(interval.end_time);
            if (start === null || end === null || start === end) continue;
            const absoluteStart = day * 1440 + start;
            // Inclusive end minute, matching the scheduler's active window.
            const absoluteEnd = day * 1440 + end + (end < start ? 1440 : 0) + 1;
            ranges.push([absoluteStart, absoluteEnd]);
        }
    }
    return ranges;
}

function weeklyPowerRangesOverlap(leftRanges, rightRanges) {
    for (const [leftStart, leftEnd] of leftRanges) {
        for (const [rightStart, rightEnd] of rightRanges) {
            if ([-10080, 0, 10080].some(shift => leftStart < rightEnd + shift && rightStart + shift < leftEnd)) {
                return true;
            }
        }
    }
    return false;
}

function findPowerScheduleOverlaps(candidate, schedules) {
    if (!powerScheduleIsEnabled(candidate)) return [];
    const candidateRanges = powerScheduleWeeklyRanges(candidate);
    if (!candidateRanges.length) return [];
    return (Array.isArray(schedules) ? schedules : []).filter(other => {
        if (!other || other.id && candidate.id && other.id === candidate.id) return false;
        if (!powerScheduleIsEnabled(other)) return false;
        if (other.action === candidate.action) return false;
        if (!powerSchedulesShareDisplay(candidate, other)) return false;
        return weeklyPowerRangesOverlap(candidateRanges, powerScheduleWeeklyRanges(other));
    });
}

function formatPowerScheduleOverlapWarning(overlaps) {
    if (!overlaps.length) return '';
    const names = overlaps.map(schedule => {
        const action = POWER_ACTION_LABELS[schedule.action] || schedule.action;
        const days = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
        const windows = Array.isArray(schedule.day_windows) ? schedule.day_windows.filter(window => window?.enabled) : [];
        const when = windows.length
            ? windows.sort((a, b) => Number(a.day) - Number(b.day)).map(window => {
                const intervals = Array.isArray(window.intervals) && window.intervals.length
                    ? window.intervals
                    : [{ start_time: window.start_time, end_time: window.end_time }];
                return `${days[Number(window.day)]} ${intervals.map(interval => `${interval.start_time}–${interval.end_time}`).join(', ')}`;
            }).join(' · ')
            : `${schedule.start_time}–${schedule.end_time}`;
        return `${action} (${when})`;
    });
    return `Overlaps ${names.join('; ')}. When windows overlap, Power Off > Display Sleep > Power On.`;
}


/**
 * Copy text to clipboard. Prefers the async Clipboard API; falls back to the
 * legacy textarea + document.execCommand("copy") when:
 *   - the page is served over HTTP (Clipboard API requires HTTPS or localhost), OR
 *   - the Clipboard API throws (focus / permission edge cases).
 * Resolves with true on success, false on failure.
 */
async function copyToClipboard(text) {
    // Try the modern API first
    if (navigator.clipboard && window.isSecureContext) {
        try {
            await navigator.clipboard.writeText(text);
            return true;
        } catch (_) { /* fall through to legacy */ }
    }
    // Legacy fallback: needs a focused/visible textarea we can select+copy
    try {
        const ta = document.createElement('textarea');
        ta.value = text;
        ta.setAttribute('readonly', '');
        ta.style.position = 'fixed';
        ta.style.top = '-1000px';
        ta.style.opacity = '0';
        document.body.appendChild(ta);
        ta.focus();
        ta.select();
        ta.setSelectionRange(0, text.length);
        const ok = document.execCommand('copy');
        document.body.removeChild(ta);
        return ok;
    } catch (_) {
        return false;
    }
}

const App = {
    init() {
        this.bindNav();
        this.bindLegacyTemplateRoutes();
        Editor.init();
        if (window.ScreentraPermissions && typeof ScreentraPermissions.load === 'function') {
            ScreentraPermissions.load().then(() => {
                if (window.ScreentraApprovals) {
                    ScreentraApprovals.applyNav();
                    ScreentraApprovals.refreshBadge();
                }
                this.restoreApprovalsRoute();
            });
        } else {
            this.restoreApprovalsRoute();
        }
        const approvalFilter = document.getElementById('approvals-status-filter');
        if (approvalFilter) approvalFilter.onchange = () => window.ScreentraApprovals && ScreentraApprovals.loadPage();
        const approvalRefresh = document.getElementById('btn-approvals-refresh');
        if (approvalRefresh) approvalRefresh.onclick = () => window.ScreentraApprovals && ScreentraApprovals.loadPage();
        this.refreshAddonPages();
        // Apply persisted system variables (theme, etc.) before any UI renders.
        let _savedVars = null;
        try { _savedVars = JSON.parse(localStorage.getItem('signage.systemVars') || 'null'); } catch (e) {}
        this.applySystemVars(_savedVars);
        this.refreshMaintenanceBanner();
        setInterval(() => this.refreshMaintenanceBanner(), 10000);
        this.refreshEmergencyPageSettings();
        this.refreshEmergencyBanner();
        setInterval(() => this.refreshEmergencyBanner(), 5000);
        // Only the active page should start data loading. Hidden pages are
        // fetched when opened, so the dashboard can become interactive without
        // waiting on clients, displays, system status, or backups.
        const activePage = document.querySelector('.page.active')?.id;
        if (activePage === 'page-displays') this.loadConnectedClientsPage ? this.loadConnectedClientsPage() : this.loadDisplaysPage();
        if (activePage === 'page-system') this.loadSystemPage();
        // Auto-refresh clock widgets every second
        setInterval(() => this.updateClocks(), 1000);
        // Refresh system info every 10s when on system page
        setInterval(() => {
            if (document.getElementById('page-system').classList.contains('active')) {
                this.loadSystemPage();
            }
        }, 10000);

        // Handle backup section
        this.setupBackupSection();
        this.wireBackupUpload();
    },
    /** Sidebar items that belong to an add-on (data-addon-page) show only
     * while an enabled add-on declares that admin page. */
    async refreshAddonPages() {
        const items = document.querySelectorAll('.nav-link[data-addon-page]');
        if (!items.length) return;
        let pages = new Set();
        try {
            const addons = await API.listAddons();
            for (const a of addons || []) if (a.enabled) for (const pg of a.admin_pages || []) pages.add(pg.id);
        } catch (e) { /* no access to add-ons: keep add-on pages hidden */ }
        window.AddonPages = pages;
        items.forEach((li) => {
            const on = pages.has(li.dataset.addonPage);
            li.hidden = !on;
            if (!on && li.classList.contains('active')) {
                const home = document.querySelector('.nav-link[data-page="editor"]');
                if (home) home.click();
            }
        });
        document.dispatchEvent(new CustomEvent('addon-pages-changed', { detail: { pages: [...pages] } }));
    },
    wireSystemCollapsibles() {
        document.querySelectorAll('#page-system .sys-collapsible').forEach(section => {
            if (section.dataset.systemCollapseWired) return;
            section.dataset.systemCollapseWired = '1';
            section.addEventListener('toggle', () => {
                if (!section.open) return;
                document.querySelectorAll('#page-system .sys-collapsible[open]').forEach(other => {
                    // Only enforce accordion behavior among sibling sections.
                    // Layout Defaults is nested inside System Variables & Time
                    // and must not close its parent when opened.
                    if (other !== section && other.parentElement === section.parentElement) other.open = false;
                });
            });
        });
    },

    wireBackupUpload() {
        const uploadBtn = document.getElementById('btn-upload-backup');
        const uploadFile = document.getElementById('upload-backup-file');
        if (uploadBtn && uploadFile && !uploadBtn.dataset.wired) {
            uploadBtn.onclick = () => uploadFile.click();
            uploadFile.onchange = () => {
                if (uploadFile.files[0]) this.handleUpload(uploadFile.files[0]);
                uploadFile.value = '';
            };
            uploadBtn.dataset.wired = '1';
        }
    },


    isGoogleWorkspaceRoute(hash, page) {
        const keys = ['google-directory', 'google-workspace', 'google_directory', 'google_workspace'];
        return keys.includes(hash) || keys.includes(page);
    },

    openGoogleWorkspaceSettings() {
        this._pendingGoogleWorkspace = true;
        const link = document.querySelector('.nav-link[data-page="system"]');
        if (link) link.click();
        else this.revealGoogleWorkspaceSection();
    },

    revealGoogleWorkspaceSection() {
        const section = document.getElementById('vars-google-workspace');
        if (!section) return;
        section.open = true;
        if (window.GoogleDirectoryAdmin) window.GoogleDirectoryAdmin.load();
        const scroll = () => {
            if (typeof section.scrollIntoView === 'function') section.scrollIntoView({ block: 'start' });
        };
        scroll();
        if (typeof requestAnimationFrame === 'function') requestAnimationFrame(scroll);
        setTimeout(scroll, 80);
    },

    wireGoogleWorkspaceSection() {
        const section = document.getElementById('vars-google-workspace');
        if (!section) return;
        if (!section.dataset.googleWorkspaceWired) {
            section.dataset.googleWorkspaceWired = '1';
            section.addEventListener('toggle', () => {
                if (section.open && window.GoogleDirectoryAdmin) window.GoogleDirectoryAdmin.load();
            });
        }
        if (section.open && window.GoogleDirectoryAdmin) window.GoogleDirectoryAdmin.load();
    },

    bindLegacyTemplateRoutes() {
        const go = () => {
            const hash = String(location.hash || '').replace(/^#/, '').toLowerCase();
            const params = new URLSearchParams(location.search);
            const page = (params.get('page') || '').toLowerCase();
            if (hash === 'labels' || hash === 'label' || hash === 'templates-label' || page === 'labels') {
                if (window.TemplatesPage) TemplatesPage._pendingTab = 'label';
                const link = document.querySelector('.nav-link[data-page="widget-templates"]');
                if (link) link.click();
            }
            if (this.isGoogleWorkspaceRoute(hash, page)) this.openGoogleWorkspaceSettings();
            if (hash === 'settings' || page === 'settings') {
                const link = document.querySelector('.nav-link[data-page="system"]');
                if (link) link.click();
            }
            if (hash === 'emergency' || page === 'emergency') this.openEmergencyRoute();
            if (hash === 'approvals' || page === 'approvals') this.openApprovalsRoute();
        };
        this.applyLegacyDashboardRoutes = go;
        window.addEventListener('hashchange', go);
        go();
    },

    bindNav() {
        document.querySelectorAll('.nav-link').forEach(link => {
            link.onclick = () => {
                let page = link.dataset.page;
                if (page === 'labels') {
                    page = 'widget-templates';
                    if (window.TemplatesPage) TemplatesPage._pendingTab = 'label';
                }
                if (page === 'google-directory' || page === 'google-workspace') {
                    page = 'system';
                    this._pendingGoogleWorkspace = true;
                }
                if (page === 'approvals' && !this.approvalsPageVisible()) {
                    this.openDefaultPage();
                    return;
                }
                document.querySelectorAll('.nav-link').forEach(l => l.classList.remove('active'));
                const active = page === 'widget-templates'
                    ? document.querySelector('.nav-link[data-page="widget-templates"]')
                    : page === 'system'
                        ? document.querySelector('.nav-link[data-page="system"]')
                        : link;
                if (active) active.classList.add('active');
                document.querySelectorAll('.page').forEach(p => p.classList.remove('active'));
                const pane = document.getElementById(`page-${page}`);
                if (pane) pane.classList.add('active');
                this.saveLastPage(page);

                if (page === 'editor') {
                    if (typeof Editor !== 'undefined' && typeof Editor.resetZoomToFit === 'function') Editor.resetZoomToFit();
                    if (typeof Editor !== 'undefined' && typeof Editor.refresh === 'function') Editor.refresh();
                    if (typeof Editor !== 'undefined' && typeof Editor.onEditorShown === 'function') Editor.onEditorShown();
                }
                if (page === 'displays') this.loadConnectedClientsPage ? this.loadConnectedClientsPage() : this.loadDisplaysPage();
                else if (typeof this.stopDiscoveredClientsRefresh === 'function') this.stopDiscoveredClientsRefresh();
                if (page === 'emergency') this.showEmergencyPage();
                if (page === 'approvals' && window.ScreentraApprovals) ScreentraApprovals.loadPage();
                if (page === 'schedules') this.loadSchedulesPage();
                if (page === 'widget-templates') {
                    const tab = (window.TemplatesPage && TemplatesPage._pendingTab) || undefined;
                    if (window.TemplatesPage) { TemplatesPage._pendingTab = null; TemplatesPage.load(tab); }
                    else this.loadWidgetTemplatesPage();
                }
                if (page === 'system') {
                    this.loadSystemPage();
                    if (this._pendingGoogleWorkspace) {
                        this._pendingGoogleWorkspace = false;
                        this.revealGoogleWorkspaceSection();
                    }
                }
                if (page === 'interactive-data' && window.DataTables) window.DataTables.load();
                if (page === 'printers' && window.PrintersAdmin) window.PrintersAdmin.load();
                if (page === 'hall-pass' && window.HallPassAdmin) window.HallPassAdmin.load();
                if (page === 'labels' && window.TemplatesPage) TemplatesPage.openLabelTab();
                
            };
        });

        const btnRD = document.getElementById('btn-refresh-displays');
        if (btnRD) btnRD.onclick = () => this.loadConnectedClientsPage ? this.loadConnectedClientsPage() : this.loadDisplaysPage();
        const btnRS = document.getElementById('btn-refresh-system');
        if (btnRS) btnRS.onclick = () => this.loadSystemPage();
        this.wireSystemCollapsibles();
        const btnFR = document.getElementById('btn-force-refresh');
        if (btnFR) btnFR.onclick = () => this.forceDisplayRefresh();

        // Sidebar collapse/expand + account menu
        this._initSidebarCollapse();
        this._initAccountMenu();

    },

    _initSidebarCollapse() {
        const sidebar = document.getElementById('sidebar');
        const collapseBtn = document.getElementById('sidebar-collapse-btn');
        if (!sidebar || !collapseBtn) return;

        const applySidebarSize = (collapsed) => {
            const size = collapsed ? '70px' : '220px';
            sidebar.style.setProperty('width', size, 'important');
            sidebar.style.setProperty('min-width', size, 'important');
            sidebar.style.setProperty('max-width', size, 'important');
            sidebar.style.setProperty('flex', `0 0 ${size}`, 'important');
        };
        const setSidebarState = (collapsed) => {
            sidebar.classList.toggle('collapsed', collapsed);
            applySidebarSize(collapsed);
            collapseBtn.innerHTML = collapsed ? '▶' : '◀';
            collapseBtn.title = collapsed ? 'Expand sidebar' : 'Collapse sidebar';
            collapseBtn.setAttribute('aria-label', collapseBtn.title);
        };

        // Restore saved state from localStorage
        const savedState = localStorage.getItem('signage.sidebarCollapsed') === 'true';
        setSidebarState(savedState);

        collapseBtn.onclick = () => {
            const isCollapsed = !sidebar.classList.contains('collapsed');
            setSidebarState(isCollapsed);
            localStorage.setItem('signage.sidebarCollapsed', isCollapsed ? 'true' : 'false');
            window.dispatchEvent(new Event('resize'));
            if (typeof Editor !== 'undefined' && typeof Editor.onEditorShown === 'function') {
                requestAnimationFrame(() => Editor.onEditorShown());
            }
        };
    },
    _initAccountMenu() {
        const btn = document.getElementById('account-menu-btn');
        const overlay = document.getElementById('account-popup-overlay');
        if (!btn || !overlay || btn.dataset.wired) return;
        btn.dataset.wired = '1';
        const setText = (id, text) => { const el = document.getElementById(id); if (el) el.textContent = text; };
        const status = (id, msg, bad=false) => { const el = document.getElementById(id); if (el) { el.textContent = msg || ''; el.style.color = bad ? 'var(--danger,#ef4444)' : 'var(--text-dim,#888)'; } };
        const close = () => { overlay.hidden = true; };
        const load = async () => {
            try {
                const a = await API.getAccount();
                setText('account-menu-name', a.username || 'Account');
                setText('account-menu-role', a.role || 'signed in');
                setText('account-profile-username', a.display_name || a.username || '—');
                setText('account-profile-role', a.role || '—');
                setText('account-profile-google', a.google_bound ? (a.google_email || 'Bound') : (a.google_configured ? 'Not bound' : 'Not configured'));
                status('account-google-status', a.google_configured ? (a.google_bound ? `Bound to ${a.google_email || 'Google'}` : 'Google OAuth configured. You can bind this account.') : 'Google OAuth is not configured on the server yet.');
                const bind = document.getElementById('btn-account-google-bind'); if (bind) bind.disabled = !a.google_configured || a.env_admin;
                const unbind = document.getElementById('btn-account-google-unbind'); if (unbind) unbind.disabled = !a.google_bound || a.env_admin;
                const passBtn = document.getElementById('btn-account-password'); if (passBtn) passBtn.disabled = !!a.env_admin;
                if (a.env_admin) status('account-password-status', 'Built-in admin password is managed by SIGNAGE_ADMIN_PASSWORD. Create a database admin user to change it here.');
            } catch (e) { status('account-google-status', 'Failed to load account: ' + e.message, true); }
        };
        btn.onclick = async () => { overlay.hidden = false; await load(); };
        const closeBtn = document.getElementById('account-popup-close'); if (closeBtn) closeBtn.onclick = close;
        overlay.addEventListener('click', (e) => { if (e.target === overlay) close(); });
        const passBtn = document.getElementById('btn-account-password');
        if (passBtn) passBtn.onclick = async () => {
            const cur = document.getElementById('account-current-password').value;
            const neu = document.getElementById('account-new-password').value;
            try { await API.changeAccountPassword(cur, neu); status('account-password-status', '✓ Password updated'); document.getElementById('account-current-password').value = ''; document.getElementById('account-new-password').value = ''; }
            catch (e) { status('account-password-status', '✕ ' + e.message, true); }
        };
        const bindBtn = document.getElementById('btn-account-google-bind');
        if (bindBtn) bindBtn.onclick = async () => { try { const r = await API.getGoogleBindUrl(); window.location.href = r.url; } catch (e) { status('account-google-status', '✕ ' + e.message, true); } };
        const unbindBtn = document.getElementById('btn-account-google-unbind');
        if (unbindBtn) unbindBtn.onclick = async () => { if (!(await App.confirm('Unbind Google from this account?', 'This will remove Google sign-in from this account.'))) return; try { await API.unbindGoogle(); status('account-google-status', '✓ Google unbound'); await load(); } catch (e) { status('account-google-status', '✕ ' + e.message, true); } };
        load().catch(() => {});
    },

    async loadDisplaysPage() {
        const displaysEl = document.getElementById('displays-list');
        const assignmentsEl = document.getElementById('assignments-list');
        if (!displaysEl || !assignmentsEl) return;
        try {
            const [displays, state] = await Promise.all([API.getDisplays(), API.getDisplayState()]);
            this.renderDisplays(displays);
            this.renderAssignments(displays, state);
        } catch (e) {
            displaysEl.innerHTML = `<p>Error: ${esc(e.message)}</p>`;
        }
    },
    renderDisplays(displays) {
        const container = document.getElementById('displays-list');
        if (!container) return;
        if (!displays.length) {
            container.innerHTML = '<p>No displays detected.</p>';
            return;
        }
        container.innerHTML = displays.map(d => {
            const status = String(d.status || 'unknown').replace(/[^a-zA-Z0-9_-]/g, '-');
            const connector = esc(d.connector || '');
            const label = esc(d.label || '');
            const hasOverride = d.override_width !== null && d.override_width !== undefined;
            const resText = d.current_mode ? d.current_mode.width + 'x' + d.current_mode.height : '—';
            return `
            <div class="display-card ${status}" data-connector="${connector}">
                <div class="display-badge ${status}">${esc(d.status || 'unknown')}</div>
                <div class="connector">${connector}</div>
                <div class="label">${label}</div>
                <div class="resolution">${resText}</div>
                ${hasOverride ? `<div class="override-badge">Size overridden: ${d.override_width}x${d.override_height}</div>` : ''}
                <div class="mode-list">
                    ${d.enabled ? 'Enabled' : 'Disabled'} ·
                    ${d.modes.slice(0, 3).map(m => m.width + 'x' + m.height).join(', ')}
                </div>
                ${d.status === 'connected' ? `<button class="btn btn-secondary btn-sm display-override-btn" data-connector="${connector}" data-width="${d.current_mode ? d.current_mode.width : 1920}" data-height="${d.current_mode ? d.current_mode.height : 1080}">📏 Set Size Override</button>` : ''}
            </div>
            `;
        }).join('');

        // Wire up override buttons — clicking opens a modal to set custom size
        container.querySelectorAll('.display-override-btn').forEach(btn => {
            btn.onclick = (e) => {
                e.stopPropagation();
                this.openSizeOverrideModal(btn.dataset.connector, parseInt(btn.dataset.width), parseInt(btn.dataset.height));
            };
        });

        // Also make the whole card clickable for connected displays
        container.querySelectorAll('.display-card.connected').forEach(card => {
            card.onclick = () => {
                const btn = card.querySelector('.display-override-btn');
                if (btn) btn.click();
            };
        });

    },
    openSizeOverrideModal(connector, currentW, currentH) {
        const overlay = document.createElement('div');
        overlay.className = 'fb-overlay';
        overlay.innerHTML = `
            <div class="fb-modal" style="width:400px">
                <div class="fb-header">
                    <h3>Set Display Size: ${esc(connector)}</h3>
                    <button class="fb-close">&times;</button>
                </div>
                <div style="padding:1.5rem;">
                    <p style="color:var(--text-dim);font-size:.85rem;margin-bottom:1rem;">
                        Force a custom resolution for this display. Useful when an adapter
                        (e.g. DP-to-HDMI) reports the wrong size to the computer.
                        The player will use this size when splitting the screen.
                    </p>
                    <div class="prop-row" style="margin-bottom:1rem;">
                        <div class="prop-group">
                            <label>Width (px)</label>
                            <input type="number" id="override-w" value="${currentW}" min="1" step="1">
                        </div>
                        <div class="prop-group">
                            <label>Height (px)</label>
                            <input type="number" id="override-h" value="${currentH}" min="1" step="1">
                        </div>
                    </div>
                    <div style="display:flex;gap:.5rem;flex-wrap:wrap;margin-bottom:1rem;">
                        <button class="btn btn-secondary btn-sm" data-w="1920" data-h="1080">1920×1080</button>
                        <button class="btn btn-secondary btn-sm" data-w="3840" data-h="2160">3840×2160</button>
                        <button class="btn btn-secondary btn-sm" data-w="4096" data-h="2160">4096×2160</button>
                    </div>
                    <div style="display:flex;gap:.5rem;">
                        <button class="btn btn-success btn-sm" id="override-save" style="flex:1">Save Override</button>
                        <button class="btn btn-danger btn-sm" id="override-clear">Clear Override</button>
                    </div>
                </div>
            </div>
        `;
        document.body.appendChild(overlay);

        const close = () => overlay.remove();
        overlay.querySelector('.fb-close').onclick = close;
        overlay.onclick = (e) => { if (e.target === overlay) close(); };

        // Preset buttons
        overlay.querySelectorAll('[data-w]').forEach(btn => {
            btn.onclick = () => {
                overlay.querySelector('#override-w').value = btn.dataset.w;
                overlay.querySelector('#override-h').value = btn.dataset.h;
            };
        });

        // Save
        overlay.querySelector('#override-save').onclick = async () => {
            const w = parseInt(overlay.querySelector('#override-w').value);
            const h = parseInt(overlay.querySelector('#override-h').value);
            if (!w || !h || w < 1 || h < 1) {
                alert('Enter valid dimensions');
                return;
            }
            try {
                await fetch('/api/display-overrides', {
                    method: 'PUT',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ display: connector, width: w, height: h }),
                });
                close();
                await this.loadDisplaysPage();
            } catch (e) {
                alert('Failed to save: ' + e.message);
            }
        };

        // Clear
        overlay.querySelector('#override-clear').onclick = async () => {
            try {
                await fetch(`/api/display-overrides/${connector}`, { method: 'DELETE' });
                close();
                await this.loadDisplaysPage();
            } catch (e) {
                alert('Failed to clear: ' + e.message);
            }
        };
    },
    async renderAssignments(displays, state) {
        const container = document.getElementById('assignments-list');
        if (!container) return;
        const connected = displays.filter(d => d.status === 'connected');

        if (!connected.length) {
            container.innerHTML = '<p>No connected displays.</p>';
            return;
        }

        // Load layouts for the dropdown
        let layouts = [];
        try { layouts = await API.getLayouts(); } catch (e) {}

        container.innerHTML = connected.map(d => {
            const assignment = state.assignments.find(a => a.display === d.connector);
            const currentLayoutId = assignment?.layout_id || '';
            const options = '<option value=\"\">— None —</option>' +
                layouts.map(l => `<option value=\"${esc(l.id)}\" ${l.id === currentLayoutId ? 'selected' : ''}>${esc(l.name)}</option>`).join('');
            return `
                <div class="assignment-row">
                    <span class="display-name">${esc(d.connector)}</span>
                    <select class="select" data-display="${esc(d.connector)}">${options}</select>
                </div>
            `;
        }).join('');

        // Wire up change events
        container.querySelectorAll('select').forEach(sel => {
            sel.onchange = async () => {
                const display = sel.dataset.display;
                const layoutId = sel.value || null;
                try {
                    const state = await API.getDisplayState();
                    const idx = state.assignments.findIndex(a => a.display === display);
                    if (idx >= 0) {
                        state.assignments[idx].layout_id = layoutId;
                    } else {
                        state.assignments.push({ display, layout_id: layoutId });
                    }
                    await API.setDisplayState(state);
                } catch (e) {
                    alert('Failed to update assignment: ' + e.message);
                }
            };
        });
    },
    emergencyPageEnabled() {
        return !(window.EmergencyPageSettings && window.EmergencyPageSettings.enabled === false);
    },
    approvalsPageVisible() {
        if (window.ScreentraApprovals && typeof ScreentraApprovals.pageVisible === 'function') {
            return ScreentraApprovals.pageVisible();
        }
        return !(window.ApprovalsPageSettings && window.ApprovalsPageSettings.visible === false);
    },
    saveLastPage(page) {
        if (!page) return;
        try { localStorage.setItem('signage.lastPage', page); } catch (_e) { /* storage may be blocked */ }
    },
    savedLastPage() {
        try { return localStorage.getItem('signage.lastPage') || ''; } catch (_e) { return ''; }
    },
    openDefaultPage() {
        const home = document.querySelector('.nav-link[data-page="editor"]');
        if (home) home.click();
    },
    applyApprovalsPageVisibility() {
        const visible = this.approvalsPageVisible();
        const nav = document.querySelector('.nav-link[data-page="approvals"]');
        if (nav && window.ScreentraApprovals && typeof ScreentraApprovals.applyNav === 'function') {
            ScreentraApprovals.applyNav();
        } else if (nav) {
            nav.hidden = !visible;
            nav.style.display = visible ? '' : 'none';
        }
        const approvalsNav = document.querySelector('.nav-link[data-page="approvals"]');
        const approvalsPane = document.getElementById('page-approvals');
        const onApprovals = (approvalsNav && approvalsNav.classList.contains('active'))
            || (approvalsPane && approvalsPane.classList.contains('active'));
        if (!visible && onApprovals) this.openDefaultPage();
    },
    async ensureApprovalsRouteReady() {
        if (window.ScreentraPermissions && !ScreentraPermissions.state.loaded && typeof ScreentraPermissions.load === 'function') {
            await ScreentraPermissions.load();
        }
        if (window.ScreentraApprovals && typeof ScreentraApprovals.refreshVisibility === 'function') {
            await ScreentraApprovals.refreshVisibility();
        }
    },
    async openApprovalsRoute() {
        await this.ensureApprovalsRouteReady();
        const requested = window.ScreentraApprovals && typeof ScreentraApprovals.fallbackPage === 'function'
            ? ScreentraApprovals.fallbackPage('approvals')
            : (this.approvalsPageVisible() ? 'approvals' : 'editor');
        if (requested !== 'approvals') {
            this.openDefaultPage();
            return;
        }
        const nav = document.querySelector('.nav-link[data-page="approvals"]');
        if (nav) nav.click();
    },
    restoreApprovalsRoute() {
        const hash = String(location.hash || '').replace(/^#/, '').toLowerCase();
        const params = new URLSearchParams(location.search);
        const page = (params.get('page') || '').toLowerCase();
        if (hash === 'approvals' || page === 'approvals' || this.savedLastPage() === 'approvals') {
            this.openApprovalsRoute();
        } else {
            this.applyApprovalsPageVisibility();
        }
    },
    currentRole() {
        return (window.ScreentraPermissions && ScreentraPermissions.state && ScreentraPermissions.state.role)
            || (window.Auth && Auth.role)
            || '';
    },
    applyEmergencyPageVisibility() {
        const enabled = this.emergencyPageEnabled();
        const nav = document.getElementById('nav-emergency') || document.querySelector('.nav-link[data-page="emergency"]');
        if (nav) {
            nav.hidden = !enabled;
            nav.style.display = enabled ? '' : 'none';
        }
        const openLink = document.getElementById('emergency-banner-open');
        if (openLink) openLink.hidden = !enabled;
        if (window.ScreentraPermissions && typeof ScreentraPermissions.applyNav === 'function') {
            ScreentraPermissions.applyNav();
        }
        if (!enabled) {
            const emergencyNav = document.querySelector('.nav-link[data-page="emergency"]');
            if (emergencyNav && emergencyNav.classList.contains('active')) {
                this.openEmergencyRoute();
            }
        }
    },
    showEmergencyPage() {
        const body = document.getElementById('emergency-page-body');
        const disabled = document.getElementById('emergency-page-disabled');
        const enabled = this.emergencyPageEnabled();
        if (enabled) {
            if (disabled) disabled.hidden = true;
            if (body) body.hidden = false;
            if (window.EmergencyAdmin) EmergencyAdmin.load();
            return;
        }
        const role = this.currentRole();
        if (!role) return;
        if (role === 'admin') {
            if (body) body.hidden = true;
            if (disabled) disabled.hidden = false;
            return;
        }
        this.showNotFoundPage();
    },
    showNotFoundPage() {
        document.querySelectorAll('.nav-link').forEach(l => l.classList.remove('active'));
        document.querySelectorAll('.page').forEach(p => p.classList.remove('active'));
        const pane = document.getElementById('page-not-found');
        if (pane) pane.classList.add('active');
    },
    async ensureEmergencyRouteReady() {
        if (!window.EmergencyPageSettings) await this.refreshEmergencyPageSettings();
        if (window.ScreentraPermissions && !ScreentraPermissions.state.loaded && typeof ScreentraPermissions.load === 'function') {
            await ScreentraPermissions.load();
        }
    },
    async openEmergencyRoute() {
        await this.ensureEmergencyRouteReady();
        if (!this.emergencyPageEnabled() && this.currentRole() && this.currentRole() !== 'admin') {
            this.showNotFoundPage();
            return;
        }
        document.querySelectorAll('.nav-link').forEach(l => l.classList.remove('active'));
        const nav = document.querySelector('.nav-link[data-page="emergency"]');
        if (nav && this.emergencyPageEnabled()) nav.classList.add('active');
        document.querySelectorAll('.page').forEach(p => p.classList.remove('active'));
        const pane = document.getElementById('page-emergency');
        if (pane) pane.classList.add('active');
        this.showEmergencyPage();
    },
    emergencyHideWarningText(settings) {
        const parts = [];
        if (settings && settings.configured_cap_feeds) parts.push(settings.configured_cap_feeds + ' CAP/NWS feed(s)');
        if (settings && settings.configured_webhooks) parts.push(settings.configured_webhooks + ' webhook(s)');
        if (settings && settings.active_alert) parts.push('an active emergency alert');
        if (!parts.length) return '';
        return 'Warning: ' + parts.join(', ') + ' still configured or active. Hiding the Emergency page does not stop feeds, webhooks, or overlays. Displays still show an active alert.';
    },
    async refreshEmergencyPageSettings() {
        try {
            const settings = await API.getSettings();
            window.EmergencyPageSettings = settings;
            this.applyEmergencyPageVisibility();
        } catch (_e) { /* signed out or unavailable */ }
    },
    async loadEmergencyPageSettings() {
        const card = document.getElementById('emergency-page-settings-card');
        const toggle = document.getElementById('show-emergency-page-toggle');
        const save = document.getElementById('btn-emergency-page-settings-save');
        const statusEl = document.getElementById('emergency-page-settings-status');
        const warningEl = document.getElementById('emergency-page-settings-warning');
        if (!card || !toggle || !save || !statusEl) return;
        if (toggle.dataset.dirtyWired !== '1') {
            toggle.dataset.dirtyWired = '1';
            toggle.addEventListener('change', () => { toggle.dataset.dirty = '1'; });
        }
        try {
            const settings = await API.getSettings();
            window.EmergencyPageSettings = settings;
            const savedOn = settings.show_emergency_page !== false && settings.enabled !== false;
            if (toggle.dataset.dirty !== '1') toggle.checked = savedOn;
            const admin = this.currentRole() === 'admin' || (window.ScreentraPermissions && ScreentraPermissions.can && ScreentraPermissions.can('server_admin'));
            toggle.disabled = !admin;
            save.hidden = !admin;
            const warning = this.emergencyHideWarningText(settings);
            if (warningEl) {
                warningEl.hidden = !warning;
                warningEl.textContent = warning;
            }
            if (toggle.dataset.dirty !== '1') {
                statusEl.textContent = savedOn ? 'Emergency page is shown.' : 'Emergency page is hidden.';
            }
            this.applyEmergencyPageVisibility();
        } catch (e) {
            statusEl.textContent = 'Emergency page setting unavailable.';
            return;
        }
        if (save.dataset.wired === '1') return;
        save.dataset.wired = '1';
        save.onclick = async () => {
            const next = !!toggle.checked;
            const settings = window.EmergencyPageSettings || {};
            if (!next && settings.hide_warning) {
                const warning = this.emergencyHideWarningText(settings) || 'Hiding the Emergency page does not stop configured emergency features.';
                if (!window.confirm(warning + ' Hide the Emergency page anyway?')) {
                    toggle.checked = true;
                    return;
                }
            }
            save.disabled = true;
            try {
                const saved = await API.setSettings({ show_emergency_page: next });
                window.EmergencyPageSettings = saved;
                toggle.dataset.dirty = '0';
                toggle.checked = saved.show_emergency_page !== false;
                statusEl.textContent = toggle.checked ? 'Emergency page is shown.' : 'Emergency page is hidden.';
                const warning = this.emergencyHideWarningText(saved);
                if (warningEl) {
                    warningEl.hidden = !warning;
                    warningEl.textContent = warning;
                }
                this.applyEmergencyPageVisibility();
            } catch (e) {
                statusEl.textContent = 'Could not update Emergency page setting: ' + e.message;
                toggle.checked = !next;
            } finally {
                save.disabled = false;
            }
        };
    },
    async refreshEmergencyBanner() {
        try {
            const data = await API.listEmergencyAlerts();
            if (window.EmergencyAdmin) EmergencyAdmin.renderBanner(data.winning);
            else {
                const banner = document.getElementById('emergency-active-banner');
                if (banner) banner.hidden = !(data && data.winning);
            }
            const openLink = document.getElementById('emergency-banner-open');
            if (openLink) openLink.hidden = !this.emergencyPageEnabled();
        } catch (_e) { /* signed out or unavailable */ }
    },
    updateMaintenanceBanner(status) {
        const banner = document.getElementById('maintenance-read-only-banner');
        const text = document.getElementById('maintenance-read-only-banner-text');
        if (!banner) return;
        const on = !!(status && (status.read_only || status.enabled));
        banner.hidden = !on;
        if (text && on) {
            const reason = status.reason ? ' Reason: ' + status.reason + '.' : '';
            const since = status.since ? ' Since ' + status.since + '.' : '';
            text.textContent = 'The server is in read-only maintenance. Displays keep playing; admin changes and kiosk submissions are paused.' + reason + since;
        }
    },
    async refreshMaintenanceBanner() {
        try {
            const auth = await fetch('/api/auth/status');
            if (!auth.ok) {
                this.updateMaintenanceBanner({ read_only: false });
                return;
            }
            const session = await readAppJsonBounded(auth, 64 * 1024);
            if (!session || !session.authenticated) {
                this.updateMaintenanceBanner({ read_only: false });
                return;
            }
            const res = await fetch('/api/system/readiness');
            if (!res.ok) return;
            const body = await readAppJsonBounded(res, 64 * 1024);
            this.updateMaintenanceBanner(body);
        } catch (_) {
            this.updateMaintenanceBanner({ read_only: false });
        }
    },
    async loadPrefetchSettings() {
        const card = document.getElementById('prefetch-settings-card');
        const statusEl = document.getElementById('prefetch-settings-status');
        const save = document.getElementById('btn-prefetch-settings-save');
        if (!card || !statusEl || !save) return;
        try {
            const settings = await API.getPrefetchSettings();
            const lookahead = document.getElementById('prefetch-lookahead-hours');
            const quietStart = document.getElementById('prefetch-quiet-start');
            const quietEnd = document.getElementById('prefetch-quiet-end');
            const quietMbps = document.getElementById('prefetch-quiet-mbps');
            const normalMbps = document.getElementById('prefetch-normal-mbps');
            if (lookahead) lookahead.value = settings.lookahead_hours ?? 24;
            if (quietStart) quietStart.value = settings.quiet_start || '';
            if (quietEnd) quietEnd.value = settings.quiet_end || '';
            if (quietMbps) quietMbps.value = settings.quiet_mbps ?? 8;
            if (normalMbps) normalMbps.value = settings.normal_mbps ?? 2;
            statusEl.textContent = 'Lookahead ' + (settings.lookahead_hours ?? 24) + 'h.';
            card.hidden = false;
        } catch (e) {
            statusEl.textContent = 'Prefetch settings unavailable.';
            return;
        }
        if (save.dataset.wired === '1') return;
        save.dataset.wired = '1';
        save.onclick = async () => {
            save.disabled = true;
            try {
                const saved = await API.setPrefetchSettings({
                    lookahead_hours: Number(document.getElementById('prefetch-lookahead-hours')?.value || 24),
                    quiet_start: document.getElementById('prefetch-quiet-start')?.value || null,
                    quiet_end: document.getElementById('prefetch-quiet-end')?.value || null,
                    quiet_mbps: Number(document.getElementById('prefetch-quiet-mbps')?.value || 8),
                    normal_mbps: Number(document.getElementById('prefetch-normal-mbps')?.value || 2),
                });
                statusEl.textContent = 'Saved lookahead ' + saved.lookahead_hours + 'h.';
            } catch (e) {
                statusEl.textContent = 'Save failed: ' + e.message;
            } finally {
                save.disabled = false;
            }
        };
    },
    async loadMaintenanceControls() {
        const toggle = document.getElementById('maintenance-read-only-toggle');
        const reason = document.getElementById('maintenance-read-only-reason');
        const save = document.getElementById('btn-maintenance-read-only-save');
        const statusEl = document.getElementById('maintenance-read-only-status');
        const card = document.getElementById('maintenance-read-only-card');
        if (!toggle || !save || !statusEl) return;
        try {
            const status = await API.getMaintenanceStatus();
            toggle.checked = !!status.enabled;
            if (reason && status.reason && !reason.value) reason.value = status.reason;
            const since = status.since ? ' since ' + status.since : '';
            statusEl.textContent = status.enabled
                ? 'Read-only maintenance is on' + since + '.'
                : 'Read-only maintenance is off.';
            this.updateMaintenanceBanner(status);
            if (card) card.hidden = false;
        } catch (e) {
            if (card) card.hidden = true;
            return;
        }
        if (save.dataset.wired === '1') return;
        save.dataset.wired = '1';
        save.onclick = async () => {
            save.disabled = true;
            try {
                const status = await API.setMaintenanceReadOnly(toggle.checked, reason ? reason.value : '');
                const since = status.since ? ' since ' + status.since : '';
                statusEl.textContent = status.enabled
                    ? 'Read-only maintenance is on' + since + '.'
                    : 'Read-only maintenance is off.';
                this.updateMaintenanceBanner(status);
            } catch (e) {
                statusEl.textContent = 'Could not update read-only maintenance: ' + e.message;
            } finally {
                save.disabled = false;
            }
        };
    },
    async loadSystemPage() {
        try {
            const status = await API.getSystemStatus();
            this.renderSystem(status);

            this.loadBackups();
            this.loadAddons();
            this.loadAddonExecutionApprovals();
            this.loadAddonClientStatuses();
        } catch (e) {
            document.getElementById('system-info').innerHTML = `<p>Error: ${esc(e.message)}</p>`;
        }
        // Wire interactive controls (these are idempotent so safe to call on every load).
        this.wireSystemCollapsibles();
        this.wireSoundSettings();
        this.wireSystemVars();
        this.wireUserManager();
        this.wireGoogleWorkspaceSection();
        this.wireSystemGoogleOAuth();
        this.wireVersionManager();
        this.wireAddonManager();
        this.wireSystemTime();
        this.wireExternalMonitoring();
        this.loadMaintenanceControls();
        this.loadPrefetchSettings();
        this.loadEmergencyPageSettings();
        if (window.ScreentraApprovals) {
            ScreentraApprovals.loadSettings();
            ScreentraApprovals.refreshBadge();
        }
        // If an import completed just before the service restarted, verify the
        // newly serving process reports the signed build identity.
        this.verifyPendingUpdate();
    },
    async verifyPendingUpdate() {
        let expected;
        try { expected = localStorage.getItem('ripley-pending-update-commit'); } catch (e) { return; }
        if (!expected) return;
        try {
            const running = await API.getVersion();
            const actual = running && running.git_commit ? running.git_commit : 'unknown';
            const status = document.getElementById('github-update-status') || document.getElementById('version-update-status');
            if (expected !== 'unknown' && actual !== expected) {
                if (status) status.textContent = '✕ Update applied but running build identity does not match expected commit.';
                try { localStorage.removeItem('ripley-pending-update-commit'); } catch (e) {}
                return;
            }
            if (status) status.textContent = '✓ Update applied; running build identity verified (' + esc(actual) + ').';
            try { localStorage.removeItem('ripley-pending-update-commit'); } catch (e) {}
        } catch (e) {
            // Keep the marker so the next system-page refresh can retry after
            // the restarted service finishes coming back up.
        }
    },
    renderSystem(s) {
        const container = document.getElementById('system-info');
        const fmtBytes = (b) => {
            if (b > 1e9) return (b / 1e9).toFixed(1) + ' GB';
            if (b > 1e6) return (b / 1e6).toFixed(1) + ' MB';
            return b + ' KB';
        };
        const fmtUptime = (s) => {
            const d = Math.floor(s / 86400);
            const h = Math.floor((s % 86400) / 3600);
            const m = Math.floor((s % 3600) / 60);
            return `${d}d ${h}h ${m}m`;
        };
        const memPct = s.memory_total ? (s.memory_used / s.memory_total * 100) : 0;
        const diskPct = s.disk_total ? (s.disk_used / s.disk_total * 100) : 0;

        const bar = (pct) => {
            const cls = pct > 90 ? 'crit' : pct > 75 ? 'warn' : '';
            return `<div class="progress-bar"><div class="progress-fill ${cls}" style="width:${pct}%"></div></div>`;
        };

        // Service status indicator: green dot for running, red for anything else.
        // The dot is appended to the "System Status" h2 in index.html.
        const isRunning = (s.service_status || '').toLowerCase() === 'running';
        const statusDotColor = isRunning ? 'var(--success, #2ecc71)' : 'var(--danger, #e74c3c)';
        const statusDotHtml = `<span id="service-status-dot" title="Service ${esc(s.service_status || 'unknown')}" style="display:inline-block;width:14px;height:14px;border-radius:50%;background:${statusDotColor};margin-left:0.5rem;vertical-align:middle;box-shadow:0 0 6px ${statusDotColor};"></span>`;
        const systemStatusHeader = document.getElementById('system-status-header');
        if (systemStatusHeader) {
            // Remove any previous dot first so the dot is always current.
            const oldDot = document.getElementById('service-status-dot');
            if (oldDot) oldDot.remove();
            systemStatusHeader.insertAdjacentHTML('beforeend', statusDotHtml);
        }

        // CPU temp display: "X°C" or "N/A". Appended to the CPU box's sub line so the box stays the same size.
        const cpuTempStr = s.cpu_temp !== null ? s.cpu_temp.toFixed(1) + '°C' : 'N/A';

        container.innerHTML = `
            <div class="sys-card">
                <h3>Hostname</h3>
                <div class="value">${esc(s.hostname || '')}</div>
                <div class="sub">${esc(s.os_name || '')} ${esc(s.os_version || '')}</div>
            </div>
            <div class="sys-card">
                <h3>Uptime</h3>
                <div class="value">${fmtUptime(s.uptime_seconds)}</div>
            </div>
            <div class="sys-card">
                <h3>CPU</h3>
                <div class="value">${s.cpu_usage.toFixed(1)}%</div>
                <div class="sub">${esc(String(s.cpu_count ?? ''))} cores · ${cpuTempStr}</div>
                ${bar(s.cpu_usage)}
            </div>
            <div class="sys-card">
                <h3>Memory</h3>
                <div class="value">${fmtBytes(s.memory_used)} / ${fmtBytes(s.memory_total)}</div>
                ${bar(memPct)}
            </div>
            <div class="sys-card">
                <h3>Disk (/)</h3>
                <div class="value">${fmtBytes(s.disk_used)} / ${fmtBytes(s.disk_total)}</div>
                ${bar(diskPct)}
            </div>
        `;
    },
    async forceDisplayRefresh() {
        const btn = document.getElementById('btn-force-refresh');
        const origText = btn.textContent;
        btn.disabled = true;
        btn.textContent = 'Clearing cache...';
        try {
            const res = await fetch('/api/clear-cache', { method: 'POST' });
            if (!res.ok) throw new Error(await readAppTextBounded(res, 64 * 1024));
            btn.textContent = '✓ Cache cleared! TVs reloading...';
            // The Chromium browser on each display is restarting; TVs will reload automatically
        } catch (e) {
            btn.textContent = '✗ Failed';
            setTimeout(() => { btn.textContent = origText; btn.disabled = false; }, 2000);
            alert('Failed to refresh displays: ' + e.message);
        }
    },
    updateClocks() {
        document.querySelectorAll('.widget-content.clock').forEach(el => {
            el.textContent = new Date().toLocaleTimeString();
        });
        document.querySelectorAll('.widget-content.datetime').forEach(el => {
            el.innerHTML = new Date().toLocaleDateString(undefined, {
                weekday: 'long', year: 'numeric', month: 'long', day: 'numeric'
            });
        });
    },
    confirm(title, body, opts = {}) {
        // opts.anchor: position popup near this element
        // opts.okLabel: label for confirm button (default "Confirm")
        // opts.cancel: whether to show cancel button (default true)
        return new Promise(resolve => {
            const id = 'app-confirm-' + Date.now();
            const ov = document.createElement('div');
            ov.id = id;
            const anchor = opts.anchor || null;
            let style;
            if (anchor) {
                const r = anchor.getBoundingClientRect();
                const sx = window.scrollX, sy = window.scrollY;
                const top = r.bottom + sy + 6;
                const left = Math.max(8, Math.min(r.left + sx, window.innerWidth - 320));
                style = `position:fixed;top:${top}px;left:${left}px;z-index:99998;background:transparent;font-family:system-ui,sans-serif;`;
            } else {
                style = 'position:fixed;inset:0;display:flex;align-items:center;justify-content:center;z-index:99998;background:rgba(0,0,0,0.45);font-family:system-ui,sans-serif;';
            }
            ov.style = style; if(anchor){ ov.style+= ';display:flex;align-items:flex-start;justify-content:flex-start'; }
            const cancelBtn = opts.cancel !== false
                ? `<button id="${id}-c" style="padding:7px 16px;border:1px solid var(--border,#30363d);border-radius:6px;background:transparent;color:var(--text,#e6edf3);cursor:pointer;font-size:14px;">Cancel</button>`
                : '';
            const okLabel = opts.okLabel || 'Confirm';
            const safeOkLabel = String(okLabel).replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
            ov.innerHTML = `<div style="background:var(--bg-card,#161b22);border:1px solid var(--border,#30363d);border-radius:10px;padding:18px 22px;max-width:400px;width:90%;box-shadow:0 8px 32px rgba(0,0,0,0.5);"><div id="${id}-t" style="font-size:15px;font-weight:600;color:var(--text,#e6edf3);margin-bottom:6px;"></div><div id="${id}-b" style="font-size:13px;color:var(--text-muted,#8b949e);margin-bottom:18px;line-height:1.5;"></div><div style="display:flex;gap:8px;justify-content:flex-end;">${cancelBtn}<button id="${id}-o" style="padding:7px 16px;border:none;border-radius:6px;background:var(--accent,#e94560);color:#fff;cursor:pointer;font-size:14px;font-weight:500;">${safeOkLabel}</button></div></div>`;
            document.body.appendChild(ov);
            document.getElementById(id+'-t').textContent = title;
            const be = document.getElementById(id+'-b'); if(be) be.textContent = body || '';
            if (opts.cancel !== false) document.getElementById(id+'-c').addEventListener('click', () => { ov.remove(); resolve(false); });
            document.getElementById(id+'-o').addEventListener('click', () => { ov.remove(); resolve(true); });
            if (!anchor) ov.addEventListener('click', e => { if (e.target === ov) { ov.remove(); resolve(false); } });
        });
    },
    // --- Backup Logic ---
    async setupBackupSection() {
        const container = document.getElementById('backup-section');
        if (!container) return;

        const createBtn = document.getElementById('btn-create-backup');
        if (createBtn) {
            createBtn.onclick = async () => {
                if (!(await App.confirm('Create a new system backup?', 'This may take a moment and will be saved to the backups panel.'))) return;
                
                const progressContainer = document.getElementById('backup-progress-container');
                const progressFill = document.getElementById('backup-progress-fill');
                
                createBtn.disabled = true;
                createBtn.textContent = 'Creating...';
                progressContainer.style.display = 'block';
                progressFill.style.width = '30%'; // Indeterminate start

                try {
                    const res = await fetch('/api/backups', { method: 'POST' });
                    if (!res.ok) throw new Error(await readAppTextBounded(res, 64 * 1024));
                    
                    progressFill.style.width = '100%';
                    setTimeout(() => {
                        progressContainer.style.display = 'none';
                        progressFill.style.width = '0%';
                    }, 1000);


                    await this.loadBackups();
                } catch (e) {
                    alert('Backup failed: ' + e.message);
                    progressContainer.style.display = 'none';
                } finally {
                    createBtn.disabled = false;
                    createBtn.textContent = 'Create New Backup';
                }
            };
        }

        this.setupSoftwareBackup();
        this.loadBackups();
    },
    async setupSoftwareBackup() {
        const destinationSelect = document.getElementById('backup-software-destination');
        const saveDestinationBtn = document.getElementById('btn-save-software-backup-destination');
        const shareKind = document.getElementById('backup-software-share-kind');
        const shareServer = document.getElementById('backup-software-share-server');
        const shareRemotePath = document.getElementById('backup-software-share-remote-path');
        const shareLabel = document.getElementById('backup-software-share-label');
        const shareUsername = document.getElementById('backup-software-share-username');
        const sharePassword = document.getElementById('backup-software-share-password');
        const shareDomain = document.getElementById('backup-software-share-domain');
        const usernameWrap = document.getElementById('backup-software-share-username-wrap');
        const passwordWrap = document.getElementById('backup-software-share-password-wrap');
        const domainWrap = document.getElementById('backup-software-share-domain-wrap');
        const saveShareBtn = document.getElementById('btn-save-software-backup-share');
        const clearShareBtn = document.getElementById('btn-clear-software-backup-share');
        const createBtn = document.getElementById('btn-create-software-backup');
        const status = document.getElementById('software-backup-status');
        const details = document.getElementById('software-backup-details');
        if (!destinationSelect || !saveDestinationBtn || !shareKind || !shareServer || !shareRemotePath || !shareLabel || !shareUsername || !sharePassword || !shareDomain || !usernameWrap || !passwordWrap || !domainWrap || !saveShareBtn || !clearShareBtn || !createBtn || !status || !details) return;

        const updateShareForm = () => {
            const smb = shareKind.value === 'smb';
            usernameWrap.style.display = smb ? '' : 'none';
            passwordWrap.style.display = smb ? '' : 'none';
            domainWrap.style.display = smb ? '' : 'none';
            sharePassword.required = smb;
            shareUsername.required = smb;
        };
        const clearCredentialInputs = () => {
            shareUsername.value = '';
            sharePassword.value = '';
            shareDomain.value = '';
        };
        const render = (settings) => {
            destinationSelect.value = settings.destination || 'remote';
            if (settings.share_kind) shareKind.value = settings.share_kind;
            shareServer.value = settings.share_server || '';
            shareRemotePath.value = settings.share_remote_path || '';
            shareLabel.value = settings.share_label || '';
            clearCredentialInputs();
            updateShareForm();
            clearShareBtn.disabled = !settings.configured;
            const localNeeded = destinationSelect.value !== 'remote';
            const remoteNeeded = destinationSelect.value !== 'local';
            const canCreate = (!localNeeded || settings.local_writable) && (!remoteNeeded || settings.writable);
            createBtn.disabled = !canCreate;
            const localState = settings.local_writable ? 'server device ready' : 'server device unavailable';
            const remoteState = !settings.configured ? 'remote share not configured' : (settings.mounted && settings.writable ? 'remote share mounted and ready' : (settings.mounted ? 'remote share not writable' : 'remote share not mounted'));
            status.textContent = `Server device: ${localState} · Remote share: ${remoteState}`;
            const last = settings.last_backup;
            const outcome = last ? [
                last.local ? `server device ${last.local.success ? 'stored' : 'failed'}` : null,
                last.remote ? `remote share ${last.remote.success ? 'stored' : 'failed'}` : null,
            ].filter(Boolean).join(' · ') : '';
            details.textContent = last
                ? `Last backup: ${last.filename} · ${(last.bytes / 1024 / 1024).toFixed(2)} MB · version ${last.version || 'unknown'} · ${last.created_at}${outcome ? `\nResult: ${outcome}` : ''}`
                : 'No server software backup has been created yet.';
        };
        const load = async () => {
            try { render(await API.getSoftwareBackupSettings()); }
            catch (e) { status.textContent = '✕ ' + e.message; createBtn.disabled = true; }
        };
        if (!shareKind.dataset.wired) {
            shareKind.dataset.wired = '1';
            shareKind.addEventListener('change', updateShareForm);
            updateShareForm();
        }
        if (!saveDestinationBtn.dataset.wired) {
            saveDestinationBtn.dataset.wired = '1';
            saveDestinationBtn.onclick = async () => {
                saveDestinationBtn.disabled = true;
                status.textContent = 'Saving backup destination…';
                try { render(await API.saveSoftwareBackupDestination(destinationSelect.value)); }
                catch (e) { status.textContent = '✕ ' + e.message; }
                finally { saveDestinationBtn.disabled = false; }
            };
        }
        if (!saveShareBtn.dataset.wired) {
            saveShareBtn.dataset.wired = '1';
            saveShareBtn.onclick = async () => {
                const kind = shareKind.value;
                const payload = {
                    kind,
                    server: shareServer.value.trim(),
                    remote_path: shareRemotePath.value.trim(),
                    label: shareLabel.value.trim(),
                };
                if (kind === 'smb') {
                    payload.username = shareUsername.value;
                    payload.password = sharePassword.value;
                    payload.domain = shareDomain.value.trim();
                    if (!payload.username || !payload.password) { status.textContent = 'Enter the SMB username and password.'; return; }
                }
                if (!payload.server || !payload.remote_path) { status.textContent = 'Enter the share server and remote share/export.'; return; }
                saveShareBtn.disabled = true;
                status.textContent = 'Adding and mounting remote share…';
                try {
                    render(await API.saveManagedSoftwareBackupShare(payload));
                    status.textContent = 'Remote share added and mounted. Credentials were saved on the server and cleared from the dashboard.';
                } catch (e) {
                    clearCredentialInputs();
                    status.textContent = '✕ ' + e.message;
                } finally {
                    clearCredentialInputs();
                    saveShareBtn.disabled = false;
                }
            };
        }
        if (!clearShareBtn.dataset.wired) {
            clearShareBtn.dataset.wired = '1';
            clearShareBtn.onclick = async () => {
                if (!(await App.confirm('Remove remote backup share?', 'This stops and removes the server mount and protected credential file. Existing files on the share are not deleted.'))) return;
                clearShareBtn.disabled = true;
                try { render(await API.clearSoftwareBackupShare()); }
                catch (e) { status.textContent = '✕ ' + e.message; clearShareBtn.disabled = false; }
            };
        }
        if (!createBtn.dataset.wired) {
            createBtn.dataset.wired = '1';
            createBtn.onclick = async () => {
                if (!(await App.confirm('Create server software backup?', 'One signed artifact will be created and stored atomically in each selected destination. A failure in one destination will not remove a successful copy in the other.'))) return;
                createBtn.disabled = true;
                status.textContent = 'Creating server software backup…';
                try { render(await API.createSoftwareBackup()); }
                catch (e) { status.textContent = '✕ ' + e.message; await load(); }
            };
        }
        await load();
    },
    async loadBackups() {
        const container = document.getElementById('backups-list');
        if (!container) return;

        try {
            const backups = await API.listBackups();
            if (backups.length === 0) {
                container.innerHTML = '<p>No backups found.</p>';
                return;
            }

            container.innerHTML = backups.map(b => `
                <div class="sys-card" style="display:flex; justify-content:space-between; align-items:center; margin-bottom:0.5rem; padding:0.75rem 1rem;">
                    <div style="display:flex; flex-direction:column; gap:0.25rem;">
                        <div style="font-weight:bold">${esc(b.name)}</div>
                        <div style="font-size:0.8rem; color:var(--text-dim)">${esc(new Date(b.created_at).toLocaleString())} · ${b.size_bytes ? (b.size_bytes / 1024 / 1024).toFixed(2) + ' MB' : 'Unknown size'}</div>
                    </div>
                    <div style="display:flex; gap:0.5rem;">
                        <button class="btn btn-secondary btn-sm restore-btn" data-id="${esc(b.id)}">Restore</button>
                        <button class="btn btn-secondary btn-sm download-btn" data-id="${esc(b.id)}">Download</button>
                        <button class="btn btn-danger btn-sm delete-btn" data-id="${esc(b.id)}">Delete</button>
                    </div>
                </div>
            `).join('');

            // Wire up buttons
            container.querySelectorAll('.restore-btn').forEach(btn => {
                btn.onclick = () => this.handleRestore(btn.dataset.id);
            });
            container.querySelectorAll('.download-btn').forEach(btn => {
                btn.onclick = () => this.handleDownload(btn.dataset.id);
            });
            container.querySelectorAll('.delete-btn').forEach(btn => {
                btn.onclick = () => this.handleDelete(btn.dataset.id);
            });

        } catch (e) {
            container.innerHTML = `<p>Error loading backups: ${esc(e.message)}</p>`;
        }
    },
    async loadAddons() {
        const container = document.getElementById('addons-list');
        if (!container) return;
        try {
            const addons = await API.listAddons();
            if (!addons.length) {
                container.innerHTML = '<p>No addons installed.</p>';
                await this.loadAddonsV2();
                return;
            }
            container.innerHTML = addons.map(addon => `
                <div class="sys-card" style="display:flex; justify-content:space-between; align-items:center; gap:1rem; margin-bottom:0.5rem; padding:0.75rem 1rem;">
                    <div style="display:flex; flex-direction:column; gap:0.25rem; min-width:0;">
                        <div style="font-weight:bold;">${esc(addon.name)} <span style="font-weight:normal; color:var(--text-dim);">v${esc(addon.version)}</span></div>
                        <div style="font-size:0.78rem; color:var(--text-dim);">${esc(addon.id)} · ${(addon.admin_pages || []).length ? `adds the ${(addon.admin_pages || []).map(pg => esc(pg.name)).join(', ')} page` : `${addon.widget_types.length} widget type(s)`} · ${addon.enabled ? 'Enabled' : 'Disabled'}</div>
                        <div style="font-size:0.8rem; color:var(--text-dim);">${esc(addon.description || 'No description')}</div>
                        ${addon.kind === 'client_extension' ? `<div style="font-size:0.78rem; color:var(--text-dim);">Signed client package · Client execution remains disabled${addon.rollback_available ? ` · rollback available: v${esc(addon.rollback_version)}` : ' · no retained rollback'}</div>` : ''}
                    </div>
                    <div style="display:flex; gap:0.5rem; flex-wrap:wrap; justify-content:flex-end;">
                        <button class="btn btn-secondary btn-sm addon-toggle" data-id="${esc(addon.id)}" data-enabled="${addon.enabled}">${addon.enabled ? 'Disable' : 'Enable'}</button>
                        ${addon.rollback_available ? `<button class="btn btn-secondary btn-sm addon-rollback" data-id="${esc(addon.id)}" data-kind="${esc(addon.kind)}">Rollback to v${esc(addon.rollback_version)}</button>` : ''}
                        ${(addon.admin_pages || []).length ? '' : `<button class="btn btn-danger btn-sm addon-delete" data-id="${esc(addon.id)}">Remove</button>`}
                    </div>
                </div>
            `).join('');
            container.querySelectorAll('.addon-toggle').forEach(btn => {
                btn.onclick = async () => {
                    try {
                        await API.setAddonEnabled(btn.dataset.id, btn.dataset.enabled !== 'true');
                        await this.loadAddons();
                        await this.refreshAddonPages();
                    } catch (e) { alert('Addon update failed: ' + e.message); }
                };
            });
            container.querySelectorAll('.addon-rollback').forEach(btn => {
                btn.onclick = async () => {
                    if (!(await App.confirm('Roll back this addon?', 'The retained previous manifest or package will be restored. Client execution remains disabled.'))) return;
                    try {
                        if (btn.dataset.kind === 'client_extension') {
                            await API.rollbackAddonPackage(btn.dataset.id);
                        } else {
                            await API.rollbackAddon(btn.dataset.id);
                        }
                        await this.loadAddons();
                    } catch (e) { alert('Addon rollback failed: ' + e.message); }
                };
            });
            container.querySelectorAll('.addon-delete').forEach(btn => {
                btn.onclick = async () => {
                    if (!(await App.confirm('Remove this addon?', 'The installed manifest will be deleted.'))) return;
                    try {
                        await API.deleteAddon(btn.dataset.id);
                        await this.loadAddons();
                    } catch (e) { alert('Addon removal failed: ' + e.message); }
                };
            });
        } catch (e) {
            container.innerHTML = `<p>Error loading addons: ${esc(e.message)}</p>`;
        }
        await this.loadAddonsV2();
    },
    /** Signed v2 packages: enable / disable (install, update and removal stay on the API and CLI). */
    async loadAddonsV2() {
        const box = document.getElementById('addons-v2-list');
        if (!box) return;
        try {
            const list = ((await API.listAddonsV2()) || {}).addons || [];
            if (!list.length) { box.innerHTML = '<p>No signed packages installed.</p>'; return; }
            box.innerHTML = list.map((a) => {
                const rec = (a.versions || {})[a.current] || {};
                const state = a.active ? 'Active' : a.enabled ? 'Enabled (not granted or revoked)' : 'Disabled';
                const note = a.id === 'screentra.esign-bridge' ? ' · sends kiosk entries to a separate Screentra e-sign server' : '';
                // Generic hook: the server lists a "manage" panel for add-ons that ship one (see addon-manage.js).
                const manage = a.manage && a.manage.panel && a.active
                    ? `<button class="btn btn-primary btn-sm addon-v2-manage" data-panel="${esc(a.manage.panel)}" data-title="${esc(a.manage.title || a.id)}">Manage</button>` : '';
                return `<div class="sys-card" style="display:flex; justify-content:space-between; align-items:center; gap:1rem; margin-bottom:0.5rem; padding:0.75rem 1rem;">
                    <div style="display:flex; flex-direction:column; gap:0.25rem; min-width:0;">
                        <div style="font-weight:bold;">${esc(a.id)} <span style="font-weight:normal; color:var(--text-dim);">v${esc(a.current)}</span></div>
                        <div style="font-size:0.78rem; color:var(--text-dim);">${esc(state)} · ${esc(rec.tier || '')} · key ${esc(rec.key_id || '')}${esc(note)}</div>
                    </div>
                    <div style="display:flex; gap:0.5rem;">${manage}<button class="btn btn-secondary btn-sm addon-v2-toggle" data-id="${esc(a.id)}" data-enabled="${a.enabled}">${a.enabled ? 'Disable' : 'Enable'}</button></div>
                </div>`;
            }).join('');
            box.querySelectorAll('.addon-v2-manage').forEach((btn) => {
                btn.onclick = () => {
                    if (window.AddonManage) window.AddonManage.open(btn.dataset.panel, btn.dataset.title);
                    else alert('The management panel is not available in this build.');
                };
            });
            box.querySelectorAll('.addon-v2-toggle').forEach((btn) => {
                btn.onclick = async () => {
                    try {
                        await API.setAddonV2Enabled(btn.dataset.id, btn.dataset.enabled !== 'true');
                        await this.loadAddonsV2();
                        await this.refreshAddonPages();
                    } catch (e) { alert('Package update failed: ' + e.message); }
                };
            });
        } catch (e) {
            box.innerHTML = `<p style="color:var(--text-dim);">${esc(e.message)}</p>`;
        }
    },
    async loadAddonExecutionApprovals() {
        const container = document.getElementById('addon-execution-approvals');
        if (!container) return;
        const labelCapability = (capability) => {
            const kind = String(capability?.kind || 'unknown').replace(/_/g, ' ');
            const target = String(capability?.target || 'unknown');
            const scope = capability?.scope ? ` · scope: ${esc(capability.scope)}` : '';
            const network = capability?.network;
            const networkText = network
                ? ` · ${esc(network.ip || '')}${network.mac ? ` / ${esc(network.mac)}` : ''} · ${esc(network.protocol || '')} · ports ${esc((network.ports || []).join(', '))}`
                : '';
            return `${esc(kind)} · ${esc(target)}${scope}${networkText}`;
        };
        try {
            const approvals = await API.listAddonExecutionApprovals();
            if (!approvals.length) {
                container.innerHTML = '<p style="color:var(--text-dim,#888);">No executable add-ons are awaiting administrator review.</p>';
                return;
            }
            container.innerHTML = approvals.map(record => {
                const request = record.request || {};
                const capabilities = Array.isArray(request.capabilities) ? request.capabilities : [];
                const approved = Array.isArray(record.capability_approved) ? record.capability_approved : [];
                const targetApproved = Array.isArray(record.target_approved) ? record.target_approved : [];
                const allApproved = capabilities.length === approved.length && approved.every(Boolean);
                const finalized = record.state !== 'pending';
                const capabilityHtml = capabilities.length
                    ? capabilities.map((capability, index) => `
                        <label style="display:block; margin:0.35rem 0;">
                            <input type="checkbox" class="addon-capability-approval" data-addon-id="${esc(record.addon_id)}" data-index="${index}" ${approved[index] ? 'checked' : ''} ${finalized ? 'disabled' : ''}>
                            ${labelCapability(capability)}
                        </label>`).join('')
                    : '<span style="color:var(--text-dim,#888);">No capabilities requested.</span>';
                const targetHtml = Array.isArray(request.targets) && request.targets.length
                    ? request.targets.map((target, index) => {
                        const targetReady = capabilities.every((capability, capabilityIndex) => capability.target !== target || approved[capabilityIndex]);
                        const isApproved = Boolean(targetApproved[index]);
                        const action = isApproved ? 'revoke' : 'approve';
                        const canAct = record.state !== 'revoked' && (isApproved || targetReady);
                        return `<div style="display:flex; align-items:center; gap:0.5rem; margin:0.35rem 0;">
                            <span>${esc(target)}: ${isApproved ? 'approved' : 'not approved'}</span>
                            ${record.state !== 'revoked' ? `<button class="btn btn-secondary btn-sm addon-target-approval" data-addon-id="${esc(record.addon_id)}" data-target="${esc(target)}" data-action="${action}" ${canAct ? '' : 'disabled'}>${isApproved ? 'Revoke' : 'Approve'} ${esc(target)}</button>` : ''}
                        </div>`;
                    }).join('')
                    : '<span style="color:var(--text-dim,#888);">No execution targets requested.</span>';
                const targetText = Array.isArray(request.targets) ? request.targets.map(target => esc(target)).join(', ') : 'unknown';
                const serverImage = request.server?.image ? `${esc(request.server.image)}@${esc(request.server.image_digest || '')}` : 'none';
                const clientImage = request.client?.image ? `${esc(request.client.image)}@${esc(request.client.image_digest || '')}` : 'none';
                return `
                    <div class="sys-card addon-execution-approval" style="margin-bottom:0.75rem; padding:0.9rem 1rem;">
                        <div style="display:flex; justify-content:space-between; gap:1rem; align-items:flex-start; flex-wrap:wrap;">
                            <div>
                                <div style="font-weight:600;">${esc(record.addon_id)} <span style="color:var(--text-dim);">v${esc(record.addon_version)}</span></div>
                                <div style="font-size:0.78rem; color:var(--text-dim);">Targets: ${targetText} · state: ${esc(record.state)}</div>
                                <div style="font-size:0.76rem; color:var(--text-dim); word-break:break-word;">Digest: ${esc(record.artifact_digest)}</div>
                                <div style="font-size:0.76rem; color:var(--text-dim);">Server image: ${serverImage}<br>Client image: ${clientImage}</div>
                            </div>
                            <div style="display:flex; gap:0.45rem; flex-wrap:wrap;">
                                ${!finalized ? `<button class="btn btn-primary btn-sm addon-approval-approve" data-addon-id="${esc(record.addon_id)}" ${allApproved ? '' : 'disabled'}>Approve selected capabilities</button>` : ''}
                                ${record.state === 'approved' ? `<button class="btn btn-danger btn-sm addon-approval-revoke" data-addon-id="${esc(record.addon_id)}">Revoke approval</button>` : ''}
                            </div>
                        </div>
                        <div style="margin-top:0.65rem; font-size:0.82rem;"><div style="font-weight:600; margin-bottom:0.3rem;">Target approvals</div>${targetHtml}</div>
                        <div style="margin-top:0.65rem; font-size:0.82rem;"><div style="font-weight:600; margin-bottom:0.3rem;">Capability approvals</div>${capabilityHtml}</div>
                        <div class="addon-approval-status" data-addon-status="${esc(record.addon_id)}" style="margin-top:0.5rem; font-size:0.78rem; color:var(--text-dim,#888);"></div>
                    </div>`;
            }).join('');
            container.querySelectorAll('.addon-capability-approval').forEach(input => {
                input.addEventListener('change', async () => {
                    const addonId = input.dataset.addonId;
                    const status = container.querySelector(`[data-addon-status="${CSS.escape(addonId)}"]`);
                    const checks = [...container.querySelectorAll(`.addon-capability-approval[data-addon-id="${CSS.escape(addonId)}"]`)].map(item => item.checked);
                    if (status) status.textContent = 'Saving capability decision…';
                    try {
                        await API.updateAddonExecutionCapabilities(addonId, checks);
                        await this.loadAddonExecutionApprovals();
                    } catch (error) {
                        if (status) status.textContent = `Save failed: ${error.message}`;
                        input.checked = !input.checked;
                    }
                });
            });
            container.querySelectorAll('.addon-target-approval').forEach(button => {
                button.addEventListener('click', async () => {
                    const addonId = button.dataset.addonId;
                    const target = button.dataset.target;
                    const status = container.querySelector(`[data-addon-status="${CSS.escape(addonId)}"]`);
                    if (status) status.textContent = `${button.dataset.action === 'approve' ? 'Approving' : 'Revoking'} ${target} execution…`;
                    try {
                        if (button.dataset.action === 'approve') {
                            await API.approveAddonExecutionTarget(addonId, target);
                        } else {
                            await API.revokeAddonExecutionTarget(addonId, target);
                        }
                        await this.loadAddonExecutionApprovals();
                    } catch (error) {
                        if (status) status.textContent = `Target decision failed: ${error.message}`;
                    }
                });
            });
            container.querySelectorAll('.addon-approval-approve').forEach(button => {
                button.addEventListener('click', async () => {
                    const status = container.querySelector(`[data-addon-status="${CSS.escape(button.dataset.addonId)}"]`);
                    if (status) status.textContent = 'Saving administrator approval…';
                    try {
                        await API.approveAddonExecution(button.dataset.addonId);
                        await this.loadAddonExecutionApprovals();
                    } catch (error) {
                        if (status) status.textContent = `Approval failed: ${error.message}`;
                    }
                });
            });
            container.querySelectorAll('.addon-approval-revoke').forEach(button => {
                button.addEventListener('click', async () => {
                    const status = container.querySelector(`[data-addon-status="${CSS.escape(button.dataset.addonId)}"]`);
                    if (status) status.textContent = 'Revoking administrator approval…';
                    try {
                        await API.revokeAddonExecution(button.dataset.addonId);
                        await this.loadAddonExecutionApprovals();
                    } catch (error) {
                        if (status) status.textContent = `Revocation failed: ${error.message}`;
                    }
                });
            });
        } catch (error) {
            container.innerHTML = `<p>Error loading execution approvals: ${esc(error.message)}</p>`;
        }
    },
    async loadAddonClientStatuses() {
        const select = document.getElementById('addon-client-status-select');
        const output = document.getElementById('addon-client-status');
        const serviceIdInput = document.getElementById('addon-client-service-id');
        const requestIdInput = document.getElementById('addon-client-transcription-request-id');
        const activationIdInput = document.getElementById('addon-client-activation-id');
        const serviceOptions = document.getElementById('addon-client-service-options');
        const activationOptions = document.getElementById('addon-client-activation-options');
        const statusButton = document.getElementById('btn-client-service-status');
        const rollbackButton = document.getElementById('btn-client-service-rollback');
        const transcriptionButton = document.getElementById('btn-client-service-transcription');
        const refreshButton = document.getElementById('btn-client-service-refresh');
        const commandStatus = document.getElementById('addon-client-service-command-status');
        if (!select || !output || select.dataset.wired === 'true') return;
        select.dataset.wired = 'true';

        const serviceIdPattern = /^[A-Za-z0-9._-]{1,128}$/;
        let selectedClientId = '';
        let reportedServices = [];
        const setCommandStatus = (message, bad = false) => {
            if (!commandStatus) return;
            commandStatus.textContent = message || '';
            commandStatus.style.color = bad ? 'var(--danger,#e66)' : 'var(--text-dim,#888)';
        };
        const setControlsDisabled = (disabled) => {
            [serviceIdInput, requestIdInput, activationIdInput, statusButton, rollbackButton, transcriptionButton, refreshButton]
                .filter(Boolean).forEach(element => { element.disabled = disabled; });
        };
        const renderServiceOptions = (services) => {
            reportedServices = Array.isArray(services) ? services.filter(service => service && service.id) : [];
            if (serviceOptions) {
                serviceOptions.innerHTML = reportedServices
                    .map(service => `<option value="${esc(service.id)}">${esc(service.id)}</option>`)
                    .join('');
            }
            const renderActivationOptions = () => {
                const selected = reportedServices.find(service => String(service.id) === String(serviceIdInput?.value || ''));
                const activationId = selected && (selected.activation_id || selected.activation_instance);
                if (activationIdInput && activationId && !activationIdInput.value) activationIdInput.value = String(activationId);
                if (activationOptions) {
                    activationOptions.innerHTML = reportedServices
                        .map(service => service.activation_id || service.activation_instance)
                        .filter(value => value)
                        .map(value => `<option value="${esc(value)}">${esc(value)}</option>`)
                        .join('');
                }
            };
            if (serviceIdInput) serviceIdInput.oninput = renderActivationOptions;
            renderActivationOptions();
        };
        const loadSelectedClientStatus = async (clientId) => {
            selectedClientId = clientId || '';
            if (!selectedClientId) {
                setControlsDisabled(true);
                output.textContent = 'Select a client to inspect its latest verified addon state.';
                setCommandStatus('');
                return;
            }
            setControlsDisabled(false);
            setCommandStatus('');
            output.textContent = 'Loading client addon status…';
            try {
                const payload = await API.getClientAddons(selectedClientId);
                const status = payload && payload.status;
                const report = status && status.report;
                const entries = report && Array.isArray(report.addons) ? report.addons : [];
                const capabilities = report && Array.isArray(report.capabilities) ? report.capabilities : [];
                const services = report && Array.isArray(report.services) ? report.services : [];
                if (!status || !report) {
                    renderServiceOptions([]);
                    output.textContent = 'No addon status has been reported by this client.';
                    return;
                }
                renderServiceOptions(services);
                const capabilityRows = capabilities.length
                    ? `<div style="margin:0.5rem 0;"><strong>Client capabilities</strong>${capabilities.map(capability => `<div>${esc(capability.id || 'unknown')}: ${esc(capability.state || 'unknown')}${capability.detail ? ` — ${esc(capability.detail)}` : ''}</div>`).join('')}</div>`
                    : '';
                const serviceRows = services.length
                    ? `<div style="margin:0.5rem 0;"><strong>Trusted client services</strong>${services.map(service => `<div>${esc(service.id || 'unknown')} ${esc(service.version || '')}: ${esc(service.state || 'unknown')}${service.activation_id || service.activation_instance ? ` — activation ${esc(service.activation_id || service.activation_instance)}` : ''}${service.detail ? ` — ${esc(service.detail)}` : ''}${service.model_id && service.model_sha256 ? ` — model ${esc(service.model_id)} (verified SHA-256 ${esc(String(service.model_sha256).slice(0, 12))}…)` : ''}${Number.isFinite(Number(service.restart_count)) && Number(service.restart_count) > 0 ? ` (restarts: ${esc(String(service.restart_count))})` : ''}</div>`).join('')}</div>`
                    : '';
                const rows = entries.length
                    ? entries.map(entry => `<div style="display:flex; justify-content:space-between; gap:1rem; padding:0.35rem 0; border-bottom:1px solid var(--border,#333);"><span>${esc(entry.id || 'Unknown addon')}</span><strong>${esc(entry.state || 'unknown')}</strong></div>`).join('')
                    : '<div>No client extensions are currently enabled.</div>';
                output.innerHTML = `<div style="margin-bottom:0.5rem;">Last reported: ${esc(status.received_at || 'unknown')}</div>${capabilityRows}${serviceRows}${rows}${report.error ? `<div style="margin-top:0.5rem; color:var(--danger,#e66);">${esc(report.error)}</div>` : ''}`;
            } catch (e) {
                output.textContent = 'Unable to load client addon status: ' + e.message;
            }
        };
        const queueServiceRequest = async (action) => {
            if (!selectedClientId) {
                setCommandStatus('Select an enrolled client first.', true);
                return;
            }
            const serviceId = String(serviceIdInput?.value || '').trim();
            const requestId = String(requestIdInput?.value || '').trim();
            const activationId = String(activationIdInput?.value || '').trim();
            if (!serviceIdPattern.test(serviceId)) {
                setCommandStatus('Enter or select a valid service ID (letters, numbers, dot, underscore, hyphen).', true);
                serviceIdInput?.focus();
                return;
            }
            if (action === 'client_service_transcribe_request' && !serviceIdPattern.test(requestId)) {
                setCommandStatus('Enter a valid push-to-talk request ID (letters, numbers, dot, underscore, hyphen).', true);
                requestIdInput?.focus();
                return;
            }
            if (action === 'client_service_rollback_request' && !serviceIdPattern.test(activationId)) {
                setCommandStatus('Enter or select a valid activation ID for the rollback assessment.', true);
                activationIdInput?.focus();
                return;
            }
            const button = action === 'client_service_status'
                ? statusButton
                : action === 'client_service_rollback_request' ? rollbackButton : transcriptionButton;
            if (button) button.disabled = true;
            try {
                const payload = action === 'client_service_status'
                    ? { service_id: serviceId }
                    : action === 'client_service_rollback_request'
                        ? { service_id: serviceId, activation_id: activationId }
                        : { service_id: serviceId, request_id: requestId, push_to_talk: true };
                const queued = await API.sendClientCommand(selectedClientId, action, payload);
                const requestedAt = queued && queued.requested_at ? ` (${String(queued.requested_at)})` : '';
                const label = action === 'client_service_status'
                    ? 'Service status request'
                    : action === 'client_service_rollback_request' ? 'Rollback assessment request' : 'Push-to-talk transcription request';
                setCommandStatus(`${label} queued${requestedAt}. Request accepted; client execution remains disabled.`);
            } catch (e) {
                setCommandStatus('Unable to queue request: ' + e.message, true);
            } finally {
                if (button) button.disabled = false;
            }
        };

        setControlsDisabled(true);
        if (statusButton) statusButton.onclick = () => queueServiceRequest('client_service_status');
        if (rollbackButton) rollbackButton.onclick = () => queueServiceRequest('client_service_rollback_request');
        if (transcriptionButton) transcriptionButton.onclick = () => queueServiceRequest('client_service_transcribe_request');
        if (refreshButton) refreshButton.onclick = () => loadSelectedClientStatus(selectedClientId);
        try {
            const clients = await API.getClients();
            const enrolled = (clients || [])
                .filter(client => client && client.enrolled === true && client.id)
                .sort((a, b) => String(a.id).localeCompare(String(b.id)));
            select.innerHTML = '<option value="">Select an enrolled client</option>' + enrolled
                .map(client => `<option value="${esc(client.id)}">${esc(client.name || client.id)}</option>`)
                .join('');
        } catch (e) {
            output.textContent = 'Unable to load clients: ' + e.message;
        }
        select.onchange = () => loadSelectedClientStatus(select.value);
    },
    wireAddonManager() {
        const button = document.getElementById('btn-addon-install');
        const input = document.getElementById('addon-manifest-input');
        const packageButton = document.getElementById('btn-addon-package');
        const packageUpdateButton = document.getElementById('btn-addon-package-update');
        const packageInput = document.getElementById('addon-package-file');
        const status = document.getElementById('addon-install-status');
        if (!button || !input || button.dataset.wired === 'true') return;
        button.dataset.wired = 'true';
        button.onclick = async () => {
            status.textContent = '';
            try {
                const manifest = JSON.parse(input.value);
                const installed = await API.listAddons();
                const exists = installed.some(addon => addon && addon.id === manifest.id);
                if (exists) {
                    await API.updateAddon(manifest);
                    status.textContent = '✓ Updated';
                } else {
                    await API.installAddon(manifest);
                    status.textContent = '✓ Installed';
                }
                input.value = '';
                await this.loadAddons();
            } catch (e) {
                status.textContent = '✕ ' + e.message;
            }
        };
        if ((packageButton || packageUpdateButton) && packageInput) {
            let packageMode = 'install';
            const choosePackage = (mode) => {
                packageMode = mode;
                packageInput.value = '';
                packageInput.click();
            };
            if (packageButton) packageButton.onclick = () => choosePackage('install');
            if (packageUpdateButton) packageUpdateButton.onclick = () => choosePackage('update');
            packageInput.onchange = async () => {
                const file = packageInput.files && packageInput.files[0];
                if (!file) return;
                if (packageButton) packageButton.disabled = true;
                if (packageUpdateButton) packageUpdateButton.disabled = true;
                status.textContent = packageMode === 'update'
                    ? 'Uploading and verifying signed update…'
                    : 'Uploading and verifying signature…';
                try {
                    if (packageMode === 'update') {
                        await API.updateAddonPackage(file);
                        status.textContent = '✓ Signed client package updated';
                    } else {
                        await API.installAddonPackage(file);
                        status.textContent = '✓ Signed client package installed';
                    }
                    packageInput.value = '';
                    await this.loadAddons();
                } catch (e) {
                    status.textContent = '✕ ' + e.message;
                } finally {
                    if (packageButton) packageButton.disabled = false;
                    if (packageUpdateButton) packageUpdateButton.disabled = false;
                }
            };
        }
    },
    async handleRestore(id) {
        if (!(await App.confirm('Restore this backup?', 'This will overwrite current settings and layouts. This cannot be undone.'))) return;
        
        try {
            const res = await fetch(`/api/backups/${id}`, { method: 'PUT' });
            if (!res.ok) throw new Error(await readAppTextBounded(res, 64 * 1024));
            alert('Restore successful! The system will now refresh.');
            window.location.reload();
        } catch (e) {
            alert('Restore failed: ' + e.message);
        }
    },
    async handleDownload(id) {
        window.location.href = `/api/backups/download/${id}`;
    },
    async handleUpload(file) {
        if (!file) return;
        if (!await App.confirm(`Upload and restore from "${file.name}"?`, `This will overwrite current settings and layouts.`)) return;

        const btn = document.getElementById('btn-upload-backup');
        const origText = btn.textContent;
        btn.disabled = true;
        btn.textContent = 'Uploading...';

        try {
            const formData = new FormData();
            formData.append('file', file);

            const res = await fetch('/api/backups/upload', {
                method: 'PUT',
                body: formData
            });

            if (!res.ok) throw new Error(await readAppTextBounded(res, 64 * 1024));

            btn.textContent = '✅ Uploaded!';
            alert('Backup uploaded and restored successfully! The system will now refresh.');
            window.location.reload();
        } catch (e) {
            alert('Upload failed: ' + e.message);
            btn.textContent = origText;
            btn.disabled = false;
        }
    },
    async handleDelete(id) {
        if (!(await App.confirm('Delete this backup forever?', 'This cannot be undone.'))) return;

        try {
            const res = await fetch(`/api/backups/${id}`, { method: 'DELETE' });
            if (!res.ok) throw new Error(await readAppTextBounded(res, 64 * 1024));

            await this.loadBackups();
        } catch (e) {
            alert('Delete failed: ' + e.message);
        }
    },

    // --- Schedule Logic ---
    async loadSchedulesPage() {
        const schedulesList = document.getElementById('schedules-list');
        if (!schedulesList) return;
        const loadId = (this._schedulesLoadId || 0) + 1;
        this._schedulesLoadId = loadId;

        // Wire actions immediately so the page is usable while data loads.
        const newLayoutBtn = document.getElementById('btn-new-schedule');
        if (newLayoutBtn) newLayoutBtn.onclick = () => this.openScheduleModal(null, null, 'layout');
        const newTaskBtn = document.getElementById('btn-new-task');
        if (newTaskBtn) newTaskBtn.onclick = () => this.openScheduleModal(null, null, 'task');
        const newPowerBtn = document.getElementById('btn-new-power-schedule');
        if (newPowerBtn) newPowerBtn.onclick = () => this.openScheduleModal(null, null, 'power', 'power_on');
        const displayScheduleBtn = document.getElementById('btn-new-tv-power');
        if (displayScheduleBtn) displayScheduleBtn.onclick = () => document.querySelector('.nav-link[data-page="schedules"]')?.click();

        try {
            // Paint the primary schedule rows as soon as their endpoint returns.
            const schedules = await API.listSchedules();
            if (loadId !== this._schedulesLoadId) return;
            this._schedulesCache = schedules;
            const powerActions = ['power_on', 'power_off', 'display_sleep'];
            const needsScheduleTargets = schedules.some(s => !powerActions.includes(s.action));
            this.renderSchedules(schedules, [], [], []);
            if (!needsScheduleTargets) return;

            // Names and display metadata enrich the already-visible rows. Do
            // not make the user wait for four full catalogs before seeing them.
            const [displays, layouts, clients] = await Promise.all([
                API.getDisplays(),
                API.getLayouts(),
                API.getClients(),
            ]);
            if (loadId !== this._schedulesLoadId) return;
            this.renderSchedules(schedules, displays, layouts, clients);
        } catch (e) {
            if (loadId === this._schedulesLoadId) schedulesList.innerHTML = `<p>Error loading schedules: ${esc(e.message)}</p>`;
        }
    },



    // ── Sound Settings ──
    // Wires the global duck-volume dropdown. The value is persisted to localStorage
    // so the user's choice survives page reloads.
    wireSoundSettings() {
        const sel = document.getElementById('global-duck-volume');
        const cur = document.getElementById('duck-current');
        if (!sel || !cur) return;

        // Initialize from localStorage if present, otherwise from SoundManager.
        let stored = null;
        try { stored = localStorage.getItem('signage.duckVolume'); } catch (e) { /* localStorage may be blocked */ }
        const initial = (stored !== null && !isNaN(parseFloat(stored)))
            ? parseFloat(stored)
            : (window.SoundManager ? window.SoundManager.DUCK_VOLUME : 0.45);

        // Reflect the value into the SoundManager and the dropdown UI.
        if (window.SoundManager) {
            window.SoundManager.DUCK_VOLUME = initial;
        }
        sel.value = String(initial);
        this._updateDuckLabel(initial);

        // Avoid double-wiring.
        if (sel.dataset.wired === '1') return;
        sel.dataset.wired = '1';

        sel.onchange = () => {
            const v = parseFloat(sel.value);
            if (isNaN(v)) return;
            if (window.SoundManager) {
                window.SoundManager.DUCK_VOLUME = v;
                // Re-run reconcile so all currently-active sources immediately pick up
                // the new duck volume. (Reconcile preserves the top-priority owner at 100%.)
                if (typeof window.SoundManager._reconcile === 'function') {
                    window.SoundManager._reconcile();
                }
                // If no public reconcile exists, the next acquire/release will pick it up.
                // Live changes are best-effort.
            }
            try { localStorage.setItem('signage.duckVolume', String(v)); } catch (e) { /* ignore */ }
            this._updateDuckLabel(v);
        };
    },
    _updateDuckLabel(v) {
        const cur = document.getElementById('duck-current');
        if (cur) cur.textContent = (v * 100).toFixed(0) + '%';
    },
    // ── System Variables (System Variables dropdown) ──
    // Persists the user's chosen system variables to localStorage and applies them.
    // Each variable is read on page load; changing + clicking Save updates both the UI
    // and the persistent store.
    SYSTEM_VARS_DEFAULTS: {
        'var-clock-format': '24',
        'var-refresh-interval': '10',
        'var-theme': 'dark',
        'var-default-color': '#ffffff',
        'var-default-accent': '#e94560',
        'var-default-align': 'center',
    },
    getSystemVars() {
        const out = {};
        for (const id of Object.keys(this.SYSTEM_VARS_DEFAULTS)) {
            const el = document.getElementById(id);
            if (el) out[id] = el.value;
        }
        return out;
    },
    setSystemVars(vars) {
        for (const id of Object.keys(vars || {})) {
            const el = document.getElementById(id);
            if (el) el.value = vars[id];
        }
    },
    saveSystemVars() {
        const vars = this.getSystemVars();
        try { localStorage.setItem('signage.systemVars', JSON.stringify(vars)); } catch (e) { /* ignore */ }
        this.applySystemVars(vars);
        const status = document.getElementById('vars-save-status');
        if (status) {
            status.textContent = '✓ Saved at ' + new Date().toLocaleTimeString();
            setTimeout(() => { status.textContent = ''; }, 3000);
        }
    },
    resetSystemVars() {
        try { localStorage.removeItem('signage.systemVars'); } catch (e) { /* ignore */ }
        this.setSystemVars(this.SYSTEM_VARS_DEFAULTS);
        this.applySystemVars(this.SYSTEM_VARS_DEFAULTS);
        const status = document.getElementById('vars-save-status');
        if (status) {
            status.textContent = '↺ Reset to defaults';
            setTimeout(() => { status.textContent = ''; }, 3000);
        }
    },
    applySystemVars(vars) {
        if (!vars) return;
        // Theme: swap a data-theme attribute on <html> so the CSS can theme itself.
        const theme = vars['var-theme'] || 'dark';
        document.documentElement.setAttribute('data-theme', theme);
        // Player refresh interval: store for the player to read if it ever listens.
        // (Currently the player uses a hard-coded 10s; future work could read this.)
        try { localStorage.setItem('signage.refreshInterval', String(vars['var-refresh-interval'] || 10)); } catch (e) { /* ignore */ }
        // Clock format, defaults, etc. are read by widgets from localStorage on render.
        try {
            localStorage.setItem('signage.clockFormat', String(vars['var-clock-format'] || 24));
            localStorage.setItem('signage.defaultColor', String(vars['var-default-color'] || '#ffffff'));
            localStorage.setItem('signage.defaultAccent', String(vars['var-default-accent'] || '#e94560'));
            localStorage.setItem('signage.defaultAlign', String(vars['var-default-align'] || 'center'));
        } catch (e) { /* ignore */ }
    },
    wireSystemVars() {
        // Load saved variables into the form
        let saved = null;
        try { saved = JSON.parse(localStorage.getItem('signage.systemVars') || 'null'); } catch (e) { /* ignore */ }
        const initial = saved || this.SYSTEM_VARS_DEFAULTS;
        this.setSystemVars(initial);
        this.applySystemVars(initial);

        // Wire Save / Reset (idempotent)
        const saveBtn = document.getElementById('btn-vars-save');
        const resetBtn = document.getElementById('btn-vars-reset');
        if (saveBtn && !saveBtn.dataset.wired) {
            saveBtn.dataset.wired = '1';
            saveBtn.onclick = () => this.saveSystemVars();
        }
        if (resetBtn && !resetBtn.dataset.wired) {
            resetBtn.dataset.wired = '1';
            resetBtn.onclick = () => this.resetSystemVars();
        }
    },


    // ── User Manager ──
    async wireUserManager() {
        const list = document.getElementById('users-list');
        if (!list) return;
        const status = document.getElementById('user-manager-status');
        const setStatus = (msg, bad=false) => { if (status) { status.textContent = msg || ''; status.style.color = bad ? 'var(--danger,#ef4444)' : 'var(--text-dim,#888)'; } };
        const esc = (v) => String(v ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
        const roleOptions = (role) => ['admin','layout-manager','operator','viewer','contributor'].map(r => `<option value="${r}" ${r===role?'selected':''}>${r}</option>`).join('');
        const catalog = { sites: [], buildings: [], clients: [], folders: [] };
        const selectedValues = (select) => Array.from(select.selectedOptions || []).map(opt => opt.value).filter(Boolean);
        const scopePickerHtml = (scopes, prefix) => {
            const selected = new Set((scopes || []).map(s => `${s.type || s.scope_type}:${s.value}`));
            const options = (type, values, labelFn) => (values || []).map(item => {
                const value = typeof item === 'string' ? item : item.id;
                const label = labelFn ? labelFn(item) : value;
                const key = `${type}:${value}`;
                return `<option value="${esc(value)}" ${selected.has(key)?'selected':''}>${esc(label)}</option>`;
            }).join('');
            return `<div class="user-scope-picker" data-scope-picker="${esc(prefix)}">
                <div style="font-size:.75rem;color:var(--text-dim,#888);">Scopes limit this user to matching sites, buildings, clients, or layout folders. Leave empty for global access. Admin ignores scopes.</div>
                <label>Sites<select class="select" multiple data-scope-type="site">${options('site', catalog.sites)}</select></label>
                <label>Buildings<select class="select" multiple data-scope-type="building">${options('building', catalog.buildings)}</select></label>
                <label>Clients<select class="select" multiple data-scope-type="client">${options('client', catalog.clients)}</select></label>
                <label>Layout folders<select class="select" multiple data-scope-type="layout_folder">${options('layout_folder', catalog.folders, f => f.name || f.id)}</select></label>
            </div>`;
        };
        const readScopes = (root) => {
            const scopes = [];
            (root || document).querySelectorAll('[data-scope-type]').forEach(select => {
                selectedValues(select).forEach(value => scopes.push({ type: select.dataset.scopeType, value }));
            });
            return scopes;
        };
        try {
            const loaded = await API.getScopeCatalog();
            catalog.sites = loaded.sites || [];
            catalog.buildings = loaded.buildings || [];
            catalog.clients = loaded.clients || [];
            catalog.folders = loaded.folders || [];
        } catch (_e) { /* catalog is admin-only */ }
        const newScopes = document.getElementById('user-new-scopes');
        if (newScopes) newScopes.innerHTML = scopePickerHtml([], 'new');
        const load = async () => {
            try {
                const users = await API.listUsers();
                if (!users.length) {
                    list.innerHTML = '<div class="client-empty">No database users yet. The built-in env admin password still works; create an admin user here when ready.</div>';
                    return;
                }
                list.innerHTML = users.map(u => `
                    <div class="user-row" data-id="${esc(u.id)}" style="display:grid;grid-template-columns:minmax(150px,1.2fr) minmax(150px,1.2fr) 150px 90px 220px;gap:.5rem;align-items:center;padding:.65rem;border:1px solid rgba(148,163,184,.18);border-radius:10px;margin-bottom:.5rem;background:rgba(15,23,42,.35);">
                        <input class="select user-username" value="${esc(u.username)}" title="Username">
                        <input class="select user-display" value="${esc(u.display_name)}" title="Display name">
                        <select class="select user-role">${roleOptions(u.role)}</select>
                        <label style="display:flex;align-items:center;gap:.35rem;font-size:.8rem;"><input type="checkbox" class="user-active" ${u.active?'checked':''}> Active</label>
                        <div style="display:flex;gap:.35rem;flex-wrap:wrap;justify-content:flex-end;">
                            <button class="btn btn-secondary btn-sm user-save">Save</button>
                            <button class="btn btn-secondary btn-sm user-password">Password</button>
                            <button class="btn btn-danger btn-sm user-delete">Delete</button>
                        </div>
                        <div style="grid-column:1/-1;">${scopePickerHtml(u.scopes || [], u.id)}</div>
                        <div style="grid-column:1/-1;font-size:.72rem;color:var(--text-dim,#888);">Role: ${esc(u.role)} · Created ${esc(u.created_at || '—')} · Last login ${esc(u.last_login_at || 'never')}${(window.ScreentraPermissions && ScreentraPermissions.scopeBadge(u.scopes)) || ((u.scopes && u.scopes.length) ? ' · Scoped: ' + u.scopes.map(s => (s.type||'') + ':' + (s.value||'')).join(', ') : '')}</div>
                    </div>`).join('');
                list.querySelectorAll('.user-row').forEach(row => {
                    const id = row.dataset.id;
                    row.querySelector('.user-save').onclick = async () => {
                        try {
                            await API.updateUser(id, {
                                username: row.querySelector('.user-username').value.trim(),
                                display_name: row.querySelector('.user-display').value.trim(),
                                role: row.querySelector('.user-role').value,
                                active: row.querySelector('.user-active').checked,
                                scopes: readScopes(row),
                            });
                            setStatus('✓ User saved');
                            await load();
                        } catch (e) { setStatus('✕ ' + e.message, true); }
                    };
                    row.querySelector('.user-password').onclick = async () => {
                        const pw = prompt('Enter a new password for this user (8+ characters):');
                        if (!pw) return;
                        try { await API.updateUser(id, { password: pw }); setStatus('✓ Password updated'); }
                        catch (e) { setStatus('✕ ' + e.message, true); }
                    };
                    row.querySelector('.user-delete').onclick = async () => {
                        if (!(await App.confirm('Delete this user?', 'This will remove the user account and all their data. This cannot be undone.'))) return;
                        try { await API.deleteUser(id); setStatus('✓ User deleted'); await load(); }
                        catch (e) { setStatus('✕ ' + e.message, true); }
                    };
                });
            } catch (e) {
                list.innerHTML = '<div class="client-empty">Failed to load users: ' + esc(e.message) + '</div>';
            }
        };
        const createBtn = document.getElementById('btn-user-create');
        if (createBtn && !createBtn.dataset.wired) {
            createBtn.dataset.wired = '1';
            createBtn.onclick = async () => {
                const username = document.getElementById('user-new-username').value.trim();
                const display = document.getElementById('user-new-display').value.trim();
                const role = document.getElementById('user-new-role').value;
                const password = document.getElementById('user-new-password').value;
                try {
                    await API.createUser({ username, display_name: display || username, role, password, active: true, scopes: readScopes(document.getElementById('user-new-scopes')) });
                    document.getElementById('user-new-username').value = '';
                    document.getElementById('user-new-display').value = '';
                    document.getElementById('user-new-password').value = '';
                    setStatus('✓ User created');
                    await load();
                } catch (e) { setStatus('✕ ' + e.message, true); }
            };
        }
        const refreshBtn = document.getElementById('btn-users-refresh');
        if (refreshBtn && !refreshBtn.dataset.wired) {
            refreshBtn.dataset.wired = '1';
            refreshBtn.onclick = load;
        }
        await load();
    },

    // ── Version Manager ──
    async wireVersionManager() {
        // Fetch and display the version info
        try {
            const v = await API.getVersion();
            const set = (id, val) => { const el = document.getElementById(id); if (el) el.textContent = val; };
            set('vi-version', v.release_tag ? v.release_tag.replace(/^v/, '') : (v.version || '—'));
            set('vi-build-time', v.build_time || '—');
            set('vi-git-commit', v.git_commit || '—');
            const fmtUp = (secs) => {
                const up = Math.max(0, Number(secs) || 0);
                const days = Math.floor(up / 86400);
                const hours = Math.floor((up % 86400) / 3600);
                const mins = Math.floor((up % 3600) / 60);
                return `${days}d ${hours}h ${mins}m`;
            };
            const processUp = (typeof v.process_uptime_seconds === 'number') ? v.process_uptime_seconds : v.uptime_seconds;
            set('vi-uptime', fmtUp(processUp));
            set('vi-machine-uptime', fmtUp(v.uptime_seconds));
            set('vi-install-dir', v.install_dir || '—');
            set('vi-db-path', v.database_path || '—');
        } catch (e) {
            console.warn('Could not load version info:', e);
        }

        // GitHub release updater
        const githubDetails = document.getElementById('github-update-details');
        const githubStatus = document.getElementById('github-update-status');
        const githubCheckBtn = document.getElementById('btn-github-update-check');
        const githubApplyBtn = document.getElementById('btn-github-update-apply');
        const githubRollbackBtn = document.getElementById('btn-github-update-rollback');
        const githubChannel = document.getElementById('github-release-channel');
        const githubAuto = document.getElementById('github-auto-update');
        const renderGithubUpdate = (u) => {
            if (!u) return;
            if (githubAuto) githubAuto.checked = !!u.auto_update;
            if (githubChannel) githubChannel.value = u.release_channel === 'rc' ? 'rc' : 'stable';
            const latest = u.latest_version || u.latest_tag || 'not checked';
            const state = u.state || 'unknown';
            if (githubDetails) {
                const lines = [
                    `Current: ${(u.current_tag ? u.current_tag.replace(/^v/, '') : u.current_version) || 'unknown'}${u.current_commit && u.current_commit !== 'unknown' ? ' (' + u.current_commit + ')' : ''}`,
                    `Latest ${u.release_channel === 'rc' ? 'RC / pre-release' : 'stable'}: ${latest}`,
                    u.latest_name ? `Release: ${u.latest_name}` : '',
                    u.asset_name ? `Artifact: ${u.asset_name}` : '',
                    u.checked_at ? `Last checked: ${u.checked_at}` : '',
                    u.rollback_available ? `Rollback available: ${u.previous_version || 'previous version'}` : 'No retained previous version to revert to',
                    u.latest_notes ? `\n${u.latest_notes}` : '',
                ].filter(Boolean);
                githubDetails.textContent = lines.join('\n');
            }
            if (githubApplyBtn) githubApplyBtn.disabled = state !== 'available';
            if (githubRollbackBtn) githubRollbackBtn.disabled = !u.rollback_available;
            if (githubStatus) {
                githubStatus.textContent = u.error ? '✕ ' + u.error : (state === 'available' ? 'Update available' : state === 'current' ? 'Already current' : '');
            }
        };
        const loadGithubUpdate = async () => {
            try { renderGithubUpdate(await API.getGithubUpdateStatus()); }
            catch (e) { if (githubStatus) githubStatus.textContent = '✕ ' + e.message; }
        };
        if (githubCheckBtn && !githubCheckBtn.dataset.wired) {
            githubCheckBtn.dataset.wired = '1';
            githubCheckBtn.onclick = async () => {
                githubCheckBtn.disabled = true;
                if (githubStatus) githubStatus.textContent = 'Checking GitHub releases…';
                try { renderGithubUpdate(await API.checkGithubUpdate()); }
                catch (e) { if (githubStatus) githubStatus.textContent = '✕ ' + e.message; }
                finally { githubCheckBtn.disabled = false; }
            };
        }
        if (githubApplyBtn && !githubApplyBtn.dataset.wired) {
            githubApplyBtn.dataset.wired = '1';
            githubApplyBtn.onclick = async () => {
                const channel = githubChannel?.value === 'rc' ? 'RC / pre-release' : 'stable';
                if (!(await App.confirm('Update server software?', `The signed ${channel} GitHub release will replace the server binary and frontend, preserve application data, and restart the service. The previous version will be retained for rollback.`))) return;
                githubApplyBtn.disabled = true;
                if (githubStatus) githubStatus.textContent = 'Downloading and verifying update…';
                try {
                    const result = await API.applyGithubUpdate();
                    const commit = result.manifest && result.manifest.git_commit ? result.manifest.git_commit : 'unknown';
                    const expectedTag = result.manifest && result.manifest.release_tag ? result.manifest.release_tag : '';
                    try { localStorage.setItem('ripley-pending-update-commit', commit); } catch (e) {}
                    const say = (text) => { if (githubStatus) githubStatus.textContent = text; };
                    say('✓ Update applied. The server is restarting…');
                    const back = await waitForServerRestart(say, { expectedTag, expectedCommit: commit });
                    if (back.ok) {
                        say('✓ Server is back on ' + (back.running.release_tag || back.running.version) + '. Reloading…');
                        setTimeout(() => window.location.reload(), 800);
                    } else {
                        say('Update applied, but the server has not answered yet. Reload this page in a minute.');
                    }
                } catch (e) {
                    if (githubStatus) githubStatus.textContent = '✕ ' + e.message;
                    await loadGithubUpdate();
                }
            };
        }
        if (githubRollbackBtn && !githubRollbackBtn.dataset.wired) {
            githubRollbackBtn.dataset.wired = '1';
            githubRollbackBtn.onclick = async () => {
                if (!(await App.confirm('Revert server software?', 'The retained previous server binary and frontend will be restored, application data will be preserved, and the service will restart.'))) return;
                githubRollbackBtn.disabled = true;
                if (githubStatus) githubStatus.textContent = 'Restoring the previous version…';
                try {
                    await API.rollbackGithubUpdate();
                    const say = (text) => { if (githubStatus) githubStatus.textContent = text; };
                    say('✓ Previous version restored. The server is restarting…');
                    const back = await waitForServerRestart(say, {});
                    if (back.ok) {
                        say('✓ Server is back on ' + (back.running.release_tag || back.running.version) + '. Reloading…');
                        setTimeout(() => window.location.reload(), 800);
                    } else {
                        say('Previous version restored, but the server has not answered yet. Reload this page in a minute.');
                    }
                } catch (e) {
                    if (githubStatus) githubStatus.textContent = '✕ ' + e.message;
                    await loadGithubUpdate();
                }
            };
        }
        if (githubAuto && !githubAuto.dataset.wired) {
            githubAuto.dataset.wired = '1';
            githubAuto.onchange = async () => {
                const desired = githubAuto.checked;
                githubAuto.disabled = true;
                if (githubStatus) githubStatus.textContent = desired ? 'Enabling automatic updates…' : 'Disabling automatic updates…';
                try { renderGithubUpdate(await API.setGithubAutoUpdate(desired, githubChannel?.value || 'stable')); }
                catch (e) { githubAuto.checked = !desired; if (githubStatus) githubStatus.textContent = '✕ ' + e.message; }
                finally { githubAuto.disabled = false; }
            };
        }
        if (githubChannel && !githubChannel.dataset.wired) {
            githubChannel.dataset.wired = '1';
            githubChannel.onchange = async () => {
                const desired = githubChannel.value === 'rc' ? 'rc' : 'stable';
                githubChannel.disabled = true;
                if (githubStatus) githubStatus.textContent = 'Saving release channel…';
                try {
                    renderGithubUpdate(await API.setGithubAutoUpdate(!!githubAuto?.checked, desired));
                    await loadGithubUpdate();
                } catch (e) {
                    if (githubStatus) githubStatus.textContent = '✕ ' + e.message;
                    await loadGithubUpdate();
                } finally { githubChannel.disabled = false; }
            };
        }
        await loadGithubUpdate();

    },


    async wireSystemGoogleOAuth() {
        const section = document.getElementById('vars-google-oauth');
        if (!section) return;
        const setText = (id, text) => { const el = document.getElementById(id); if (el) el.textContent = text; };
        const status = (msg, isError = false) => {
            const el = document.getElementById('sys-google-status');
            if (!el) return;
            el.textContent = msg;
            el.style.color = isError ? 'var(--danger,#ef4444)' : 'var(--text-dim,#888)';
        };
        const redirect = document.getElementById('sys-google-redirect-uri');
        if (redirect) redirect.value = `${window.location.origin}/api/auth/google/callback`;
        const copyBtn = document.getElementById('btn-copy-google-redirect');
        if (copyBtn && !copyBtn.dataset.wired) {
            copyBtn.dataset.wired = '1';
            copyBtn.onclick = async () => {
                const value = document.getElementById('sys-google-redirect-uri')?.value || '';
                try {
                    if (window.isSecureContext && navigator.clipboard) await navigator.clipboard.writeText(value);
                    else {
                        const ta = document.createElement('textarea');
                        ta.value = value;
                        ta.style.position = 'fixed';
                        ta.style.left = '-9999px';
                        document.body.appendChild(ta);
                        ta.focus();
                        ta.select();
                        document.execCommand('copy');
                        ta.remove();
                    }
                    status('✓ Redirect URI copied.');
                } catch (e) {
                    status('Copy failed; select the redirect URI and copy manually.', true);
                }
            };
        }
        const load = async () => {
            try {
                const a = await API.getAccount();
                setText('sys-google-configured', a.google_configured ? 'Yes' : 'No');
                setText('sys-google-bound', a.google_bound ? 'Yes' : 'No');
                setText('sys-google-email', a.google_email || '—');
                setText('sys-google-login-type', a.env_admin ? 'Built-in env admin' : `${a.username || 'user'} / ${a.role || 'role'}`);
                const bind = document.getElementById('btn-sys-google-bind');
                const unbind = document.getElementById('btn-sys-google-unbind');
                if (bind) bind.disabled = !a.google_configured || !!a.env_admin;
                if (unbind) unbind.disabled = !a.google_bound || !!a.env_admin;
                if (!a.google_configured) status('Google OAuth is not configured. Add the client ID/secret env vars and restart the server.');
                else if (a.env_admin) status('Google OAuth is configured, but the built-in env admin cannot be bound. Create/sign in as a database admin user first.');
                else if (a.google_bound) status(`Google is bound to ${a.google_email || 'this account'}.`);
                else status('Google OAuth is configured. Bind this account to enable Google sign-in.');
            } catch (e) {
                status('Failed to load Google OAuth status: ' + e.message, true);
            }
        };
        const refresh = document.getElementById('btn-google-oauth-refresh');
        if (refresh && !refresh.dataset.wired) {
            refresh.dataset.wired = '1';
            refresh.onclick = load;
        }
        const bind = document.getElementById('btn-sys-google-bind');
        if (bind && !bind.dataset.wired) {
            bind.dataset.wired = '1';
            bind.onclick = async () => {
                try {
                    const r = await API.getGoogleBindUrl();
                    if (r.url) window.location.href = r.url;
                    else status('Google bind URL was not returned.', true);
                } catch (e) {
                    status('Google bind failed: ' + e.message, true);
                }
            };
        }
        const unbind = document.getElementById('btn-sys-google-unbind');
        if (unbind && !unbind.dataset.wired) {
            unbind.dataset.wired = '1';
            unbind.onclick = async () => {
                if (!(await App.confirm('Unbind Google?', 'This will remove Google sign-in from the current account.'))) return;
                try {
                    await API.unbindGoogle();
                    status('✓ Google unbound.');
                    await load();
                } catch (e) {
                    status('Google unbind failed: ' + e.message, true);
                }
            };
        }
        await load();
    },


    // ── System Time ──
    // Shows the current local time, lets the user change the timezone, set the
    // system clock manually, or trigger an NTP re-sync. Live-updates the time
    // display every second.
    async wireSystemTime() {
        // Populate the timezone dropdown with common IANA zones
        const tzSelect = document.getElementById('var-timezone-select');
        if (tzSelect && !tzSelect.dataset.populated) {
            tzSelect.dataset.populated = '1';
            const common = [
                'America/New_York', 'America/Chicago', 'America/Denver', 'America/Los_Angeles',
                'America/Phoenix', 'America/Anchorage', 'Pacific/Honolulu',
                'America/Toronto', 'America/Mexico_City', 'America/Sao_Paulo',
                'Europe/London', 'Europe/Paris', 'Europe/Berlin', 'Europe/Madrid',
                'Europe/Rome', 'Europe/Moscow',
                'Africa/Cairo', 'Africa/Johannesburg',
                'Asia/Dubai', 'Asia/Kolkata', 'Asia/Bangkok', 'Asia/Shanghai',
                'Asia/Tokyo', 'Asia/Seoul', 'Asia/Singapore',
                'Australia/Sydney', 'Australia/Perth',
                'Pacific/Auckland', 'UTC',
            ];
            // Add a custom entry option
            tzSelect.innerHTML = '<option value="">— Select a timezone —</option>' +
                common.map(z => '<option value="' + z + '">' + z + '</option>').join('') +
                '<option value="__custom__">Other (enter manually)...</option>';
            // On selecting "Other", prompt for a custom value
            tzSelect.addEventListener('change', () => {
                if (tzSelect.value === '__custom__') {
                    const v = prompt('Enter IANA timezone (e.g. America/Chicago):');
                    if (v) {
                        // Add as a new option and select it
                        const opt = document.createElement('option');
                        opt.value = v;
                        opt.textContent = v;
                        opt.selected = true;
                        tzSelect.insertBefore(opt, tzSelect.querySelector('option[value="__custom__"]'));
                    } else {
                        tzSelect.value = '';
                    }
                }
            });
        }

        await this._refreshSystemTime();
        this._renderCurrentTime();

        // Start a 1-second interval to update the time display (only if not already running)
        if (this._timeRefreshInterval) clearInterval(this._timeRefreshInterval);
        this._timeRefreshInterval = setInterval(() => this._renderCurrentTime(), 1000);

        // Wire buttons (idempotent)
        const refreshBtn = document.getElementById('btn-time-refresh');
        if (refreshBtn && !refreshBtn.dataset.wired) {
            refreshBtn.dataset.wired = '1';
            refreshBtn.onclick = () => this._refreshSystemTime();
        }
        const tzBtn = document.getElementById('btn-tz-apply');
        if (tzBtn && !tzBtn.dataset.wired) {
            tzBtn.dataset.wired = '1';
            tzBtn.onclick = async () => {
                const sel = document.getElementById('var-timezone-select');
                const tz = sel.value.trim();
                if (!tz || tz === '__custom__') {
                    alert('Please select a timezone first.');
                    return;
                }
                if (!confirm('Change system timezone to ' + tz + '? This affects all programs and may log the change to system logs.')) return;
                const status = document.getElementById('time-action-status');
                if (status) status.textContent = 'Setting timezone...';
                try {
                    await API.setTimezone(tz);
                    if (status) status.textContent = '✓ Timezone changed. Refreshing...';
                    await this._refreshSystemTime();
                } catch (err) {
                    if (status) status.textContent = '✕ ' + err.message;
                }
            };
        }
        const setTimeBtn = document.getElementById('btn-set-time');
        if (setTimeBtn && !setTimeBtn.dataset.wired) {
            setTimeBtn.dataset.wired = '1';
            setTimeBtn.onclick = async () => {
                const dateInput = document.getElementById('var-set-date');
                const timeInput = document.getElementById('var-set-time');
                const date = dateInput.value;
                const time = timeInput.value;
                if (!date || !time) {
                    alert('Please enter both a date and a time.');
                    return;
                }
                const localDt = date + ' ' + time + ':00';
                if (!confirm('Set the system clock to ' + localDt + '?\n\nNTP will be temporarily disabled, the clock will be set, then NTP will be re-enabled.\n\nThis may briefly affect timestamps in logs and TLS certificate checks.')) return;
                const status = document.getElementById('time-action-status');
                if (status) status.textContent = 'Setting clock...';
                try {
                    await API.setSystemClock(localDt);
                    if (status) status.textContent = '✓ Clock set. Refreshing...';
                    await this._refreshSystemTime();
                } catch (err) {
                    if (status) status.textContent = '✕ ' + err.message;
                }
            };
        }
        const syncBtn = document.getElementById('btn-sync-ntp');
        if (syncBtn && !syncBtn.dataset.wired) {
            syncBtn.dataset.wired = '1';
            syncBtn.onclick = async () => {
                const status = document.getElementById('time-action-status');
                if (status) status.textContent = 'Triggering NTP sync...';
                try {
                    await API.syncNtp();
                    if (status) status.textContent = '✓ NTP sync triggered. Wait a few seconds, then click Refresh.';
                    setTimeout(() => this._refreshSystemTime(), 3000);
                } catch (err) {
                    if (status) status.textContent = '✕ ' + err.message;
                }
            };
        }
        // Trash: load and render trash list
        const openTrashBtn = document.getElementById('btn-open-trash');
        const trashList = document.getElementById('trash-list');
        if (openTrashBtn && !openTrashBtn.dataset.wired) {
            openTrashBtn.dataset.wired = '1';
            openTrashBtn.onclick = async () => {
                if (!trashList) return;
                if (trashList.style.display === 'none') {
                    try {
                        const entries = await API.listTrash();
                        if (!entries || entries.length === 0) {
                            trashList.innerHTML = '<p style="margin:0.5rem 0;color:var(--text-muted)">Trash is empty.</p>';
                        } else {
                            trashList.innerHTML = entries.map(e => `
                                <div style="display:flex;align-items:center;justify-content:space-between;padding:0.3rem 0;border-bottom:1px solid var(--border)" data-trash-id="${esc(e.id)}">
                                    <span style="flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;margin-right:0.5rem">
                                        <strong>${esc(e.category)}</strong>: ${esc(e.name)}
                                        <span style="color:var(--text-muted);font-size:0.8em"> — ${(e.size_bytes/1024).toFixed(1)} KB · ${esc(e.deleted_at)}</span>
                                    </span>
                                    <button class="btn btn-small btn-secondary btn-trash-restore" style="flex-shrink:0">↩ Restore</button>
                                </div>
                            `).join('');
                            trashList.onclick = async (e) => {
                                const btn = e.target.closest('.btn-trash-restore');
                                if (!btn) return;
                                const row = btn.closest('[data-trash-id]');
                                if (!row) return;
                                const id = row.dataset.trashId;
                                try {
                                    await API.restoreTrash(id);
                                    openTrashBtn.click();
                                } catch(err) {
                                    alert('Restore failed: ' + err.message);
                                }
                            };
                        }
                        trashList.style.display = 'block';
                        openTrashBtn.textContent = 'Close Trash';
                    } catch(err) {
                        trashList.innerHTML = '<p style="color:red">Failed to load trash: ' + esc(err.message) + '</p>';
                        trashList.style.display = 'block';
                    }
                } else {
                    trashList.style.display = 'none';
                    trashList.innerHTML = '';
                    openTrashBtn.textContent = 'Open Trash';
                }
            };
        }
    },

    async _refreshSystemTime() {
        try {
            const t = await API.getSystemTime();
            this._lastSystemTime = t;
            // Update the dropdown to show current timezone
            const sel = document.getElementById('var-timezone-select');
            if (sel) {
                const opts = Array.from(sel.options);
                const match = opts.find(o => o.value === t.timezone);
                if (match) {
                    sel.value = t.timezone;
                } else {
                    // Add the current timezone as a custom option
                    const opt = document.createElement('option');
                    opt.value = t.timezone;
                    opt.textContent = t.timezone + ' (current)';
                    opt.selected = true;
                    sel.insertBefore(opt, sel.firstChild.nextSibling);
                }
            }
            // Update the date/time input defaults
            const dt = t.local_time; // "2026-07-23T09:54:35-04:00"
            const datePart = dt.split('T')[0];
            const timePart = dt.split('T')[1].substring(0, 5);
            const dateIn = document.getElementById('var-set-date');
            const timeIn = document.getElementById('var-set-time');
            if (dateIn && !dateIn.value) dateIn.value = datePart;
            if (timeIn && !timeIn.value) timeIn.value = timePart;
        } catch (e) {
            console.warn('Failed to refresh system time:', e);
        }
    },
    _renderCurrentTime() {
        // Render the current time directly from the browser, since we know the offset.
        const now = new Date();
        const h = String(now.getHours()).padStart(2, '0');
        const m = String(now.getMinutes()).padStart(2, '0');
        const s = String(now.getSeconds()).padStart(2, '0');
        const timeEl = document.getElementById('sys-now-time');
        if (timeEl) timeEl.textContent = h + ':' + m + ':' + s;
        const dateEl = document.getElementById('sys-now-date');
        if (dateEl) dateEl.textContent = now.toLocaleDateString(undefined, { weekday: 'short', year: 'numeric', month: 'short', day: 'numeric' });
        // The timezone, NTP status, etc. only update on _refreshSystemTime
        if (this._lastSystemTime) {
            const t = this._lastSystemTime;
            const tzEl = document.getElementById('sys-now-tz');
            if (tzEl) tzEl.textContent = t.timezone + ' (' + t.timezone_abbr + ')';
            const ntpEl = document.getElementById('sys-now-ntp');
            if (ntpEl) {
                if (t.ntp_synchronized) {
                    ntpEl.innerHTML = '<span style="color:#4ade80;">✓ synced</span>';
                } else if (t.ntp_active) {
                    ntpEl.innerHTML = '<span style="color:#fbbf24;">⟳ syncing</span>';
                } else {
                    ntpEl.innerHTML = '<span style="color:#f87171;">✕ off</span>';
                }
            }
        }
    },

    // ── External Monitoring panel wiring ──
    // Renders the health endpoint URL + a curl one-liner, and wires
    // copy-to-clipboard buttons. Called from init() alongside the
    // other system menu wirings. The URL is derived from the page's
    // own host so it works regardless of which port the operator
    // hit (3000 HTTP, 3005 HTTPS, behind a reverse proxy, etc.).
    wireExternalMonitoring() {
        const urlEl = document.getElementById('monitor-health-url');
        const curlEl = document.getElementById('monitor-curl');
        if (!urlEl || !curlEl) return; // Page not yet rendered, or section collapsed.
        const origin = window.location.origin;
        const healthUrl = origin + '/api/system/health';
        const curlCmd = `curl -fsS ${healthUrl} | jq .`;
        urlEl.textContent = healthUrl;
        curlEl.textContent = curlCmd;
        // Test it now so the user sees a real response (or a clear
        // error) instead of guessing whether the endpoint works.
        this._testHealthEndpoint(healthUrl);
        // Copy buttons
        const copyUrl = document.getElementById('btn-monitor-copy-url');
        const copyCurl = document.getElementById('btn-monitor-copy-curl');
        if (copyUrl) {
            copyUrl.onclick = () => this._copyToClipboard(healthUrl, copyUrl);
        }
        if (copyCurl) {
            copyCurl.onclick = () => this._copyToClipboard(curlCmd, copyCurl);
        }
    },
    async _testHealthEndpoint(healthUrl) {
        // Show a small status line under the URL so the user knows
        // whether the endpoint actually responds. Uses fetch (not
        // API.getSystemTime etc.) so the no-auth path is exercised.
        const curlEl = document.getElementById('monitor-curl');
        if (!curlEl) return;
        const note = document.createElement('div');
        note.style.fontSize = '0.75rem';
        note.style.marginTop = '0.3rem';
        note.style.fontFamily = 'ui-monospace,Menlo,monospace';
        curlEl.parentNode.insertBefore(note, curlEl.nextSibling);
        try {
            const res = await fetch(healthUrl, { method: 'GET' });
            if (res.ok) {
                const body = await readAppTextBounded(res, 64 * 1024);
                note.style.color = '#4ade80';
                note.textContent = `✓ ${res.status} — ${body.slice(0, 120)}${body.length > 120 ? '…' : ''}`;
            } else {
                note.style.color = '#f87171';
                note.textContent = `✕ HTTP ${res.status} — endpoint returned an error`;
            }
        } catch (e) {
            note.style.color = '#fbbf24';
            note.textContent = `⟳ Could not reach the endpoint from this browser (${e.message}). The endpoint is still reachable from external monitors on the same network.`;
        }
    },
    async _copyToClipboard(text, btn) {
        try {
            // navigator.clipboard requires a secure context (HTTPS or
            // localhost). Fall back to a temporary textarea for the
            // dev http://server.example:3000 case.
            if (navigator.clipboard && window.isSecureContext) {
                await navigator.clipboard.writeText(text);
            } else {
                const ta = document.createElement('textarea');
                ta.value = text;
                ta.style.position = 'fixed';
                ta.style.left = '-9999px';
                document.body.appendChild(ta);
                ta.select();
                document.execCommand('copy');
                document.body.removeChild(ta);
            }
            const old = btn.textContent;
            btn.textContent = '✓ Copied';
            btn.style.color = '#4ade80';
            setTimeout(() => {
                btn.textContent = old;
                btn.style.color = '';
            }, 1500);
        } catch (e) {
            const old = btn.textContent;
            btn.textContent = '✕ Failed';
            btn.style.color = '#f87171';
            setTimeout(() => {
                btn.textContent = old;
                btn.style.color = '';
            }, 1500);
        }
    },

    // ── Template cache invalidation ──
    // Called after any widget-preset mutation so the editor's cached template
    // list refreshes on next render.
    _notifyTemplateChanged() {
        // Invalidate caches for both the editor's properties panel and the template editor's sidebar.
        this._tplSidebarCache = null;
        this._tplSidebarCacheAt = 0;
        window.dispatchEvent(new CustomEvent('widget-templates-changed'));
        if (typeof Editor !== 'undefined' && Editor.invalidateTemplateCache) {
            Editor.invalidateTemplateCache();
        }
        // If the template editor page is currently visible, re-render the sidebar
        const form = document.getElementById('tpl-page-form');
        if (form && form.style.display !== 'none') {
            this._renderTemplateSidebar();
        }
    },

    renderSchedules(schedules, displays, layouts, clients = []) {
        const container = document.getElementById('schedules-list');
        if (!container) return;

        if (schedules.length === 0) {
            container.innerHTML = '<p style="color:var(--text-dim)">No schedules yet. Click "+ New Layout Schedule" to add a layout switch, or "+ New Task" to add a scheduled task.</p>';
            return;
        }

        const dayNames = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];

        // Format a day-of-week bitmask into a human label.
        // Mirrors the Rust helpers in src/schedule.rs.
        function dayLabel(mask) {
            if (mask === -1) return 'Every Day';
            if (mask === 62) return 'Mon–Fri (Business Days)';
            if (mask === 65) return 'Sat–Sun (Weekends)';
            if (mask === 0) return 'Never';
            const days = [];
            for (let i = 0; i < 7; i++) {
                if ((mask & (1 << i)) !== 0) days.push(dayNames[i]);
            }
            return days.length ? days.join(', ') : 'Never';
        }

        function scheduleWindowLabel(schedule) {
            const windows = Array.isArray(schedule.day_windows) ? schedule.day_windows : [];
            const daySpecific = windows.filter(window => window?.enabled && Number.isInteger(Number(window.day)) && Number(window.day) >= 0 && Number(window.day) <= 6);
            if (daySpecific.length) {
                const shortNames = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
                return daySpecific.sort((a, b) => Number(a.day) - Number(b.day))
                    .map(window => {
                        const intervals = Array.isArray(window.intervals) && window.intervals.length
                            ? window.intervals
                            : [{ start_time: window.start_time, end_time: window.end_time }];
                        return `${shortNames[Number(window.day)]} ${intervals.map(interval => `${interval.start_time}–${interval.end_time}`).join(', ')}`;
                    }).join(' · ');
            }
            return `${dayLabel(schedule.day_of_week)}, ${schedule.start_time} – ${schedule.end_time}`;
        }

        // Separate display vs layout schedules
        const displayActions = ['power_on', 'power_off', 'display_sleep', 'display_settings'];
        const powerSchedules = schedules.filter(s => displayActions.includes(s.action));
        const layoutSchedules = schedules.filter(s => !displayActions.includes(s.action));

        container.innerHTML = '';


        // ── Power schedules section ──────────────────────────────────────────
        if (powerSchedules.length > 0) {
            const powerHeader = document.createElement('div');
            powerHeader.style.cssText = 'font-size:0.85rem; font-weight:bold; color:var(--accent); margin:1rem 0 0.5rem;';
            powerHeader.textContent = '⚡ Display Schedules';
            container.appendChild(powerHeader);

            const methodLabels = { auto: 'Auto', cec: 'HDMI-CEC', ddc: 'DDC/CI', dpms: 'Linux DPMS (KMS)', ir: 'IR', none: 'None', '': 'Auto' };
            powerSchedules.forEach(s => {
                const card = document.createElement('div');
                card.className = 'sys-card';
                card.style.cssText = 'display:flex; justify-content:space-between; align-items:center; margin-bottom:0.5rem; padding:0.75rem 1rem; border-left:3px solid var(--accent);';
                const isSleep = s.action === 'display_sleep';
                const method = methodLabels[s.control_method || 'auto'] || 'Auto';
                const displayIdx = s.display_index !== undefined && s.display_index !== null ? s.display_index : 0;
                const isSettings = s.action === 'display_settings';
                const actionLabel = isSettings ? 'DDC Brightness / Contrast' : s.action === 'power_on' ? 'Power On' : s.action === 'display_sleep' ? 'Display Sleep' : 'Power Off';
                const settingSummary = isSettings ? ` &nbsp;|&nbsp; Brightness <strong>${s.brightness === null || s.brightness === undefined ? '—' : esc(String(s.brightness))}</strong> · Contrast <strong>${s.contrast === null || s.contrast === undefined ? '—' : esc(String(s.contrast))}</strong>` : '';
                const endSummary = s.end_action === 'power_on' ? ' &nbsp;|&nbsp; End: <strong>Power On</strong>' : '';
                const overlapWarning = isSettings ? '' : formatPowerScheduleOverlapWarning(findPowerScheduleOverlaps(s, powerSchedules));
                card.innerHTML = `
                    <div style="display:flex; flex-direction:column; gap:0.2rem;">
                        <div style="font-weight:bold; font-size:1rem;">
                            ${isSettings ? '☀️' : s.action === 'power_on' ? '🔆' : s.action === 'display_sleep' ? '😴' : '⏻'} ${esc(scheduleWindowLabel(s))}
                        </div>
                        <div style="font-size:0.85rem; color:var(--text-dim);">
                            Client: <strong>${esc(s.target_client || '—')}</strong> &nbsp;|&nbsp;
                            Display <strong>${esc(String(displayIdx))}</strong> &nbsp;|&nbsp;
                            <strong>${actionLabel}</strong> via <strong>${esc(method)}</strong>${settingSummary}${endSummary}
                        </div>
                        ${overlapWarning ? `<div class="sched-power-overlap-warning" style="font-size:0.75rem; color:#f59e0b; background:rgba(245,158,11,0.1); border:1px solid rgba(245,158,11,0.3); border-radius:4px; padding:0.4rem 0.5rem; margin-top:0.35rem;">⚠️ ${esc(overlapWarning)}</div>` : ''}
                    </div>
                    <div style="display:flex; gap:0.5rem;">
                        <button class="btn btn-secondary btn-sm edit-schedule-btn" data-id="${esc(s.id)}" data-action="${esc(s.action)}">Edit</button>
                        <button class="btn btn-danger btn-sm delete-schedule-btn" data-id="${esc(s.id)}">Delete</button>
                    </div>`;
                container.appendChild(card);
            });
        }

        // ── Layout schedules section ──────────────────────────────────────────
        if (layoutSchedules.length > 0) {
            const layoutHeader = document.createElement('div');
            layoutHeader.style.cssText = 'font-size:0.85rem; font-weight:bold; color:var(--accent); margin:1rem 0 0.5rem;';
            layoutHeader.textContent = '🎬 Layout Schedules';
            container.appendChild(layoutHeader);

            layoutSchedules.forEach(s => {
                const display = displays.find(d => d.connector === s.display);
                const layout = layouts.find(l => l.id === s.layout_id);
                const client = clients.find(c => c.id === s.target_client);
                const clientLabel = client ? (client.name || client.id) : (s.target_client || 'Unassigned');
                const displayLabel = s.display_name || s.display || '—';
                const card = document.createElement('div');
                card.className = 'sys-card';
                card.style.cssText = 'display:flex; justify-content:space-between; align-items:center; margin-bottom:0.5rem; padding:0.75rem 1rem;';
                card.innerHTML = `
                    <div style="display:flex; flex-direction:column; gap:0.2rem;">
                        <div style="font-weight:bold; font-size:1rem;">
                            ⏰ ${esc(scheduleWindowLabel(s))}
                        </div>
                        <div style="font-size:0.85rem; color:var(--text-dim);">
                            <strong>Client:</strong> ${esc(clientLabel)}
                            &nbsp;|&nbsp;
                            <strong>Display:</strong> ${esc(displayLabel)} ${display ? '(' + esc(display.label) + ')' : ''}
                            &nbsp;|&nbsp;
                            <strong>Layout:</strong> ${esc(layout ? layout.name : s.layout_id)}
                        </div>
                    </div>
                    <div style="display:flex; gap:0.5rem;">
                        <button class="btn btn-secondary btn-sm edit-schedule-btn" data-id="${esc(s.id)}" data-action="layout">Edit</button>
                        <button class="btn btn-danger btn-sm delete-schedule-btn" data-id="${esc(s.id)}">Delete</button>
                    </div>`;
                container.appendChild(card);
            });
        }

        // Empty state
        if (schedules.length === 0) {
            container.innerHTML = '<p style="color:var(--text-dim)">No schedules yet. Click "+ New Layout Schedule" to add a layout switch, or "+ New Display Schedule" to add a display schedule.';
        }

        // Wire up buttons — power schedules open in 'power' mode, layout in 'layout'
        container.querySelectorAll('.edit-schedule-btn').forEach(btn => {
            const action = btn.dataset.action;
            const mode = displayActions.includes(action) ? 'power' : 'layout';
            btn.onclick = () => this.openScheduleModal(btn.dataset.id, schedules, mode, action);
        });
        container.querySelectorAll('.delete-schedule-btn').forEach(btn => {
            btn.onclick = () => this.handleDeleteSchedule(btn.dataset.id);
        });
    },

    openAssignLayoutModal(layoutId) {
        const layoutNameVal = document.getElementById('layout-browser-current')?.textContent?.trim() || layoutId || '';
        const modalId = 'assign-layout-modal';
        const existing = document.getElementById(modalId);
        if (existing) existing.remove();

        const overlay = document.createElement('div');
        overlay.id = modalId;
        overlay.style.cssText = 'position:fixed;inset:0;background:rgba(0,0,0,0.7);z-index:9000;display:flex;align-items:center;justify-content:center;';
        overlay.innerHTML = `
            <div style="background:var(--bg-card);border:1px solid var(--border);border-radius:8px;width:420px;max-height:80vh;display:flex;flex-direction:column;overflow:hidden;">
                <div style="padding:1rem 1.5rem;border-bottom:1px solid var(--border);display:flex;justify-content:space-between;align-items:center;">
                    <h3 style="margin:0;font-size:1rem;">Assign Layout</h3>
                    <button id="assign-modal-close" style="background:none;border:none;color:var(--text-dim);font-size:1.5rem;cursor:pointer;line-height:1;">&times;</button>
                </div>
                <div style="padding:1.25rem 1.5rem;display:flex;flex-direction:column;gap:1rem;overflow-y:auto;">
                    <div style="font-size:0.85rem;color:var(--text-dim);padding:0.5rem;background:var(--bg-elev);border-radius:4px;">
                        Assigning: <strong id="assign-layout-name" style="color:var(--accent);">${layoutNameVal || layoutId}</strong>
                    </div>
                    <div class="prop-group">
                        <label style="font-size:0.8rem;color:var(--text-dim);display:block;margin-bottom:0.3rem;">Device</label>
                        <select id="assign-client" class="select" style="width:100%;">
                            <option value="">— Select a device —</option>
                        </select>
                    </div>
                    <div class="prop-group">
                        <label style="font-size:0.8rem;color:var(--text-dim);display:block;margin-bottom:0.3rem;">Display</label>
                        <select id="assign-display" class="select" style="width:100%;" disabled>
                            <option value="">— Select a display —</option>
                        </select>
                        <div id="assign-display-hint" style="font-size:0.75rem;color:var(--text-dim);margin-top:0.25rem;">Choose a device first</div>
                    </div>
                    <div id="assign-status" style="display:none;font-size:0.85rem;padding:0.5rem;border-radius:4px;"></div>
                </div>
                <div style="padding:1rem 1.5rem;border-top:1px solid var(--border);display:flex;gap:0.5rem;justify-content:flex-end;">
                    <button id="assign-cancel" class="btn btn-secondary">Cancel</button>
                    <button id="assign-do" class="btn btn-primary" disabled>Assign</button>
                </div>
            </div>
        `;
        document.body.appendChild(overlay);

        const clientSel = overlay.querySelector('#assign-client');
        const displaySel = overlay.querySelector('#assign-display');
        const displayHint = overlay.querySelector('#assign-display-hint');
        const assignDo = overlay.querySelector('#assign-do');
        const statusDiv = overlay.querySelector('#assign-status');

        const close = () => { const m = document.getElementById(modalId); if (m) m.remove(); };
        overlay.querySelector('#assign-modal-close').onclick = close;
        overlay.querySelector('#assign-cancel').onclick = close;
        overlay.addEventListener('click', e => { if (e.target === overlay) close(); });

        ;(async () => {
            try {
                const clients = await API.getClients();
                const online = clients.filter(c => c.status === 'online');
                clientSel.innerHTML = '<option value="">— Select a device —</option>' +
                    online.map(c => `<option value="${esc(c.id)}">${esc(c.name || c.id)} (${esc(c.status)})</option>`).join('');
                if (online.length === 0) clientSel.innerHTML = '<option value="">No online devices</option>';
            } catch(e) { clientSel.innerHTML = '<option value="">Failed to load devices</option>'; }
        })();

        clientSel.onchange = async () => {
            displaySel.disabled = true;
            displaySel.innerHTML = '<option value="">— Select a display —</option>';
            assignDo.disabled = true;
            displayHint.textContent = 'Loading...';
            const clientId = clientSel.value;
            if (!clientId) { displayHint.textContent = 'Choose a device first'; return; }
            try {
                const displays = await API.getClientDisplays(clientId);
                displaySel.innerHTML = '<option value="">— Select a display —</option>' +
                    displays.map((d, i) => {
                        const active = d.status === 'active' || d.status === 'online' || d.assigned_layout_id;
                        const dot = active ? '●' : '○';
                        const label = d.label || d.name || `Display ${i}`;
                        return `<option value="${i}" data-active="${active}" data-connector="${esc(d.connector || '')}">${dot} ${esc(label)} — ${esc(d.status || 'unknown')}</option>`;
                    }).join('');
                displaySel.disabled = false;
                displayHint.textContent = `${displays.length} display(s) found`;
                displayHint.style.color = displays.length ? '#3fb950' : '#f85149';
            } catch(e) { displayHint.textContent = 'Failed to load'; displayHint.style.color = '#f85149'; }
        };

        displaySel.onchange = () => { assignDo.disabled = !displaySel.value; };

        assignDo.onclick = async () => {
            const clientId = clientSel.value;
            const displayIdx = parseInt(displaySel.value);
            if (!clientId || isNaN(displayIdx)) return;
            assignDo.disabled = true;
            assignDo.textContent = 'Assigning...';
            statusDiv.style.display = 'none';
            try {
                await API.assignClientDisplayLayout(clientId, displayIdx, layoutId);
                statusDiv.textContent = '✓ Layout assigned successfully';
                statusDiv.style.color = '#3fb950';
                statusDiv.style.background = 'rgba(63,185,80,0.1)';
                statusDiv.style.display = 'block';
                assignDo.textContent = 'Assigned!';
                setTimeout(close, 1500);
            } catch(e) {
                statusDiv.textContent = '✗ ' + e.message;
                statusDiv.style.color = '#f85149';
                statusDiv.style.background = 'rgba(248,81,73,0.1)';
                statusDiv.style.display = 'block';
                assignDo.disabled = false;
                assignDo.textContent = 'Assign';
            }
        };
    },

    async openScheduleModal(scheduleId, allSchedules, mode = 'layout', defaultAction = null) {
        // mode: 'layout' (with display+layout selectors) or 'task' (with a task selector)
        // Layout schedules target a registered client display. The server's
        // /api/displays endpoint describes the server host, so using it here
        // made the form show stale values such as Virtual-1.
        const [clients, layouts] = await Promise.all([API.getClients(), API.getLayouts()]);
        if (!Array.isArray(allSchedules)) {
            try {
                allSchedules = this._schedulesCache || await API.listSchedules();
            } catch (_) {
                allSchedules = this._schedulesCache || [];
            }
        }
        this._schedulesCache = allSchedules;

        const existing = scheduleId ? allSchedules.find(s => s.id === scheduleId) : null;

        const layoutOptions = layouts.filter(l => l.kind !== 'label').map(l =>
            `<option value="${esc(l.id)}" ${existing && existing.layout_id === l.id ? 'selected' : ''}>${esc(l.name)}</option>`
        ).join('');

        // Task selector is a placeholder for now — empty select, will be populated later
        const taskOptions = '<option value="">— Select a task (coming soon) —</option>';

        // Build the target-pickers section based on mode
        let targetSection = '';
        let modalTitle = 'New Layout Schedule';
        if (mode === 'task') {
            modalTitle = 'New Task Schedule';
            targetSection = `
                    <div class="prop-group">
                        <label>Task</label>
                        <select id="sched-task" class="select">${taskOptions}</select>
                        <div style="font-size:0.75rem; color:var(--text-dim); margin-top:0.25rem;">
                            Tasks are not yet defined. This schedule will be saved as a task placeholder.
                        </div>
                    </div>`;
        } else if (mode === 'power') {
            // Display Schedule: client → display → action → method → settings
            modalTitle = existing ? 'Edit Display Schedule' : 'New Display Schedule';
            const existingAction = defaultAction || (existing ? existing.action : 'power_on');
            const existingMethod = existing ? (existing.control_method || 'auto') : 'auto';
            const existingClientId = existing ? (existing.target_client || '') : '';
            const existingDisplayIdx = existing ? (existing.display_index !== undefined && existing.display_index !== null ? String(existing.display_index) : '0') : '0';
            const existingPowerState = existing ? (existing.power_state || 'on') : 'on';
            const existingEndAction = existing ? (existing.end_action || 'none') : 'none';
            const isDdcWake = existingMethod === 'ddc';
            const existingBrightness = existing && existing.brightness !== undefined && existing.brightness !== null ? String(existing.brightness) : '';
            const existingContrast = existing && existing.contrast !== undefined && existing.contrast !== null ? String(existing.contrast) : '';
            targetSection = `
                    <div class="prop-group">
                        <label>Client</label>
                        <select id="sched-power-client" class="select">
                            <option value="">— Select a client —</option>
                        </select>
                        <div id="sched-client-loader" style="display:none; font-size:0.75rem; color:var(--text-dim); margin-top:0.25rem;">Loading displays...</div>
                    </div>
                    <div class="prop-group">
                        <label>Display</label>
                        <select id="sched-power-display" class="select" disabled>
                            <option value="">— Select a display —</option>
                        </select>
                        <div style="font-size:0.75rem; color:var(--text-dim); margin-top:0.25rem;" id="sched-display-hint">Choose a client first</div>
                    </div>
                    <div class="prop-group">
                        <label>Schedule Action</label>
                        <select id="sched-power-action" class="select">
                            <option value="power_on" ${existingAction === 'power_on' ? 'selected' : ''}>Power On</option>
                            <option value="display_sleep" ${existingAction === 'display_sleep' ? 'selected' : ''}>Display Sleep</option>
                            <option value="power_off" ${existingAction === 'power_off' ? 'selected' : ''}>Power Off</option>
                            <option value="display_settings" ${existingAction === 'display_settings' ? 'selected' : ''}>DDC Brightness / Contrast</option>
                        </select>
                    </div>
                    <div class="prop-group">
                        <label>Schedule End Action</label>
                        <select id="sched-power-end-action" class="select">
                            <option value="none" ${existingEndAction === 'none' ? 'selected' : ''}>None</option>
                            <option value="power_on" ${existingEndAction === 'power_on' ? 'selected' : ''}>Power On Display</option>
                        </select>
                        <div style="font-size:0.75rem; color:var(--text-dim); margin-top:0.25rem;">For Display Sleep or Power Off schedules, turn the same display back on when the active window ends.</div>
                    </div>
                    <div class="prop-group">
                        <label>Control Method</label>
                        <select id="sched-power-method" class="select">
                            <option value="auto" ${existingMethod === 'auto' ? 'selected' : ''}>Auto (CEC preferred)</option>
                            <option value="cec" ${existingMethod === 'cec' ? 'selected' : ''}>HDMI-CEC</option>
                            <option value="ddc" ${existingMethod === 'ddc' ? 'selected' : ''}>DDC/CI</option>
                            <option value="dpms" ${existingMethod === 'dpms' ? 'selected' : ''}>Linux DPMS (KMS)</option>
                            <option value="ir" ${existingMethod === 'ir' ? 'selected' : ''}>IR (coming later)</option>
                            <option value="none" ${existingMethod === 'none' ? 'selected' : ''}>None (disabled)</option>
                        </select>
                        <div id="sched-ddc-method-note" style="display:${existingAction === 'display_settings' ? 'block' : 'none'}; font-size:0.75rem; color:var(--text-dim); margin-top:0.25rem;">DDC/CI is required for brightness and contrast schedules.</div>
                        <div id="sched-method-warning" style="display:${isDdcWake ? 'block' : 'none'}; font-size:0.75rem; color:#f59e0b; background:rgba(245,158,11,0.1); border:1px solid rgba(245,158,11,0.3); border-radius:4px; padding:0.5rem; margin-top:0.25rem;">
                            ⚠️ DDC/CI cannot wake a fully-powered-off display. Use "Power On" with CEC or Auto to cold-boot the display.
                        </div>
                    </div>
                    <div id="sched-display-settings" style="display:${existingAction === 'display_settings' ? 'block' : 'none'};">
                        <div class="prop-row">
                            <div class="prop-group">
                                <label for="sched-brightness">Brightness (0–100)</label>
                                <input type="number" id="sched-brightness" class="text-input" min="0" max="100" step="1" value="${existingBrightness}">
                            </div>
                            <div class="prop-group">
                                <label for="sched-contrast">Contrast (0–100)</label>
                                <input type="number" id="sched-contrast" class="text-input" min="0" max="100" step="1" value="${existingContrast}">
                            </div>
                        </div>
                        <div style="font-size:0.75rem; color:var(--text-dim);">Set either or both values. DDC/CI VCP 10 and VCP 12 are used.</div>
                    </div>
                    <div id="sched-power-state-preview" style="font-size:0.85rem; color:var(--text-dim); padding:0.5rem; background:var(--bg-elev); border-radius:4px; text-align:center;">
                        Will send: <strong id="sched-cmd-preview">—</strong> via <strong id="sched-method-preview">—</strong>
                    </div>
                    <div id="sched-power-overlap-warning" hidden style="font-size:0.75rem; color:#f59e0b; background:rgba(245,158,11,0.1); border:1px solid rgba(245,158,11,0.3); border-radius:4px; padding:0.5rem;"></div>`;
        } else {
            modalTitle = existing ? 'Edit Layout Schedule' : 'New Layout Schedule';
            targetSection = `
                    <div class="prop-group">
                        <label>Client Device</label>
                        <select id="sched-layout-client" class="select">
                            <option value="">— Select a client device —</option>
                        </select>
                        <div style="font-size:0.75rem; color:var(--text-dim); margin-top:0.25rem;">Choose the physical client that should receive this layout.</div>
                    </div>
                    <div class="prop-group">
                        <label>Client Display</label>
                        <select id="sched-layout-display" class="select" disabled>
                            <option value="">— Select a client first —</option>
                        </select>
                        <div id="sched-layout-display-hint" style="font-size:0.75rem; color:var(--text-dim); margin-top:0.25rem;">Choose a client device first</div>
                    </div>
                    <div class="prop-group">
                        <label>Layout</label>
                        <select id="sched-layout" class="select">${layoutOptions}</select>
                    </div>`;
        }

        // Day-of-week multi-selector with quick presets.
        // The day_of_week field is a bitmask: bit 0 = Sunday ... bit 6 = Saturday.
        // -1 = Every Day, 62 = Mon-Fri, 65 = Sat+Sun, 0 = None.
        const dayLongNames = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
        const initialMask = existing ? existing.day_of_week : -1;
        const initialDayWindows = normalizeScheduleDayWindows({
            dayWindows: existing?.day_windows,
            dayMask: initialMask,
            startTime: existing?.start_time || '09:00',
            endTime: existing?.end_time || '17:00',
        });

        const overlay = document.createElement('div');
        overlay.className = 'fb-overlay';
        overlay.innerHTML = `
            <div class="fb-modal" style="width:${mode === 'power' ? 'min(900px, calc(100vw - 2rem))' : 'min(760px, calc(100vw - 2rem))'}; max-height:90vh; overflow:auto">
                <div class="fb-header">
                    <h3>${modalTitle}</h3>
                    <button class="fb-close">&times;</button>
                </div>
                <div style="padding:1.5rem; display:flex; flex-direction:column; gap:1rem;">
${targetSection}
                    <div class="prop-group">
                        <label>Weekly Schedule</label>
                        <div id="sched-day-summary" style="font-size:0.8rem; color:var(--text-dim); margin:0.25rem 0 0.6rem;">
                            Select days and a recurring time window
                        </div>
                        <div style="display:grid; grid-template-columns:48px minmax(0, 1fr) 78px 78px; gap:0.4rem; padding-right:2px; margin-bottom:0.25rem; font-size:0.68rem; color:var(--text-dim); align-items:end;">
                            <span>Day</span>
                            <div style="display:flex; justify-content:space-between; position:relative;"><span>00:00</span><span>06:00</span><span>12:00</span><span>18:00</span><span>24:00</span></div>
                            <span>Start</span><span>End</span>
                        </div>
                        <div id="sched-day-grid" role="group" aria-label="Weekly schedule timeline" style="display:flex; flex-direction:column; gap:0.3rem;"></div>
                        <div style="display:flex; gap:0.25rem; flex-wrap:wrap; margin-top:0.6rem;">
                            <button type="button" class="btn btn-accent btn-sm sched-preset-btn" data-mask="-1" style="flex:1; padding:0.4rem 0.5rem; font-size:0.8rem;">Every Day</button>
                            <button type="button" class="btn btn-accent btn-sm sched-preset-btn" data-mask="62" style="flex:1; padding:0.4rem 0.5rem; font-size:0.8rem;">Business Days (Mon-Fri)</button>
                            <button type="button" class="btn btn-accent btn-sm sched-preset-btn" data-mask="65" style="flex:1; padding:0.4rem 0.5rem; font-size:0.8rem;">Weekends (Sat-Sun)</button>
                            <button type="button" class="btn btn-secondary btn-sm sched-preset-btn" data-mask="0" style="flex:1; padding:0.4rem 0.5rem; font-size:0.8rem;">Clear</button>
                        </div>
                        <div style="font-size:0.75rem; color:var(--text-dim); margin-top:0.45rem;">Drag either end handle to adjust that day’s start or end time, or drag an empty part of a row to draw a window. You can also edit the exact times. Presets only change which days are enabled. Times use the server’s local timezone.</div>
                        <input type="hidden" id="sched-day-mask" value="${initialMask}">
                    </div>
                    <div style="display:flex;gap:.5rem;">
                        <button class="btn btn-success btn-sm" id="sched-save" style="flex:1">${existing ? 'Update' : 'Create'} Schedule</button>
                        <button class="btn btn-secondary btn-sm" id="sched-cancel" style="flex:1">Cancel</button>
                    </div>
                </div>
            </div>
        `;
        document.body.appendChild(overlay);

        const close = () => overlay.remove();
        overlay.querySelector('.fb-close').onclick = close;
        overlay.querySelector('#sched-cancel').onclick = close;
        overlay.onclick = (e) => { if (e.target === overlay) close(); };

        // Each day retains its own enabled state and recurring time intervals.
        const dayWindows = initialDayWindows.map(window => ({ ...window }));
        let refreshPowerOverlapWarning = () => {};
        const grid = overlay.querySelector('#sched-day-grid');
        const minuteToTime = minute => `${String(Math.floor(minute / 60) % 24).padStart(2, '0')}:${String(minute % 60).padStart(2, '0')}`;
        const currentDayMask = () => dayWindows.reduce((mask, window) => window.enabled ? mask | (1 << window.day) : mask, 0);

        function renderDayBars() {
            const rows = buildDisplayScheduleTimeline({ dayWindows });
            rows.forEach(row => {
                const button = grid.querySelector(`.sched-day-btn[data-day="${row.day}"]`);
                const track = grid.querySelector(`.sched-timeline-track[data-day="${row.day}"]`);
                if (button) {
                    button.className = `btn btn-sm sched-day-btn ${row.selected ? 'btn-primary' : 'btn-secondary'}`;
                    button.setAttribute('aria-pressed', String(row.selected));
                    button.style.opacity = row.selected ? '1' : '.55';
                }
                if (track) {
                    track.innerHTML = row.segments.map(segment => {
                        const left = (segment.startMinute / 1440) * 100;
                        const width = ((segment.endMinute - segment.startMinute) / 1440) * 100;
                        const owner = dayWindows[segment.windowDay]?.intervals?.[segment.intervalIndex];
                        const bar = `<span aria-hidden="true" style="position:absolute; z-index:1; top:3px; bottom:3px; left:${left}%; width:${width}%; background:var(--accent); border-radius:4px; opacity:.92; pointer-events:none;"></span>`;
                        const makeHandle = (edge, minute) => edge ? `<button type="button" class="sched-window-handle sched-window-handle-${edge}" data-window-day="${segment.windowDay}" data-interval="${segment.intervalIndex}" data-edge="${edge}" aria-label="Drag ${dayLongNames[segment.windowDay]} interval ${segment.intervalIndex + 1} ${edge} time" title="Drag to adjust ${dayLongNames[segment.windowDay]} interval ${segment.intervalIndex + 1} ${edge} (${owner?.[edge === 'start' ? 'start_time' : 'end_time'] || ''})" style="position:absolute; z-index:2; top:0; left:${(minute / 1440) * 100}%; transform:translateX(-50%); width:18px; height:100%; display:flex; align-items:center; justify-content:center; padding:0; border:0; background:transparent; cursor:ew-resize; touch-action:none;"><span aria-hidden="true" style="width:5px; height:20px; border:1px solid var(--bg-card,#161b22); border-radius:3px; background:var(--text,#e6edf3); box-shadow:0 0 0 1px var(--accent); pointer-events:none;"></span></button>` : '';
                        return `${bar}${makeHandle(segment.edgeStart, segment.startMinute)}${makeHandle(segment.edgeEnd, segment.endMinute)}`;
                    }).join('');
                }
            });
            const active = dayWindows.filter(window => window.enabled);
            overlay.querySelector('#sched-day-summary').textContent = active.length
                ? active.map(window => `${dayLongNames[window.day]} ${window.intervals.map(interval => `${interval.start_time || '—'}–${interval.end_time || '—'}`).join(', ')}`).join(' · ')
                : 'No active days selected';
            overlay.querySelector('#sched-day-mask').value = currentDayMask();
            refreshPowerOverlapWarning();
        }

        function renderDayRows() {
            const rows = buildDisplayScheduleTimeline({ dayWindows });
            grid.innerHTML = rows.map(row => {
                const window = dayWindows[row.day];
                const additional = window.intervals.slice(1).map((interval, index) => `
                    <div style="grid-column:1 / -1; display:flex; gap:0.4rem; align-items:center; margin-top:0.3rem;">
                        <span style="width:48px; flex:none; font-size:0.72rem; opacity:.75;">Extra ${index + 1}</span>
                        <input type="time" class="text-input sched-extra-start" data-day="${row.day}" data-interval="${index + 1}" aria-label="${dayLongNames[row.day]} extra ${index + 1} start time" value="${esc(interval.start_time)}" style="width:78px; padding:0.3rem; font-size:0.76rem;">
                        <span>to</span>
                        <input type="time" class="text-input sched-extra-end" data-day="${row.day}" data-interval="${index + 1}" aria-label="${dayLongNames[row.day]} extra ${index + 1} end time" value="${esc(interval.end_time)}" style="width:78px; padding:0.3rem; font-size:0.76rem;">
                        <button type="button" class="btn btn-sm btn-secondary sched-remove-interval" data-day="${row.day}" data-interval="${index + 1}" aria-label="Remove ${dayLongNames[row.day]} extra interval ${index + 1}">Remove</button>
                    </div>`).join('');
                return `
                <div style="display:grid; grid-template-columns:48px minmax(0, 1fr) 78px 78px; gap:0.4rem; align-items:center;">
                    <button type="button" class="btn btn-sm sched-day-btn ${row.selected ? 'btn-primary' : 'btn-secondary'}" data-day="${row.day}" aria-pressed="${row.selected}" style="padding:0.32rem 0.15rem; font-size:0.76rem; opacity:${row.selected ? '1' : '.55'}">${row.name}</button>
                    <div class="sched-timeline-track" data-day="${row.day}" role="group" aria-label="${dayLongNames[row.day]} schedule windows; drag here to set this day" style="height:28px; position:relative; overflow:hidden; border:1px solid var(--border); border-radius:5px; background-color:var(--bg-elev); background-image:repeating-linear-gradient(to right, transparent 0, transparent calc(4.1666667% - 1px), var(--border) calc(4.1666667% - 1px), var(--border) 4.1666667%); cursor:crosshair; touch-action:none;"></div>
                    <input type="time" class="text-input sched-day-start" data-day="${row.day}" aria-label="${dayLongNames[row.day]} start time" value="${esc(row.startTime)}" style="width:100%; min-width:0; padding:0.3rem; font-size:0.76rem;">
                    <input type="time" class="text-input sched-day-end" data-day="${row.day}" aria-label="${dayLongNames[row.day]} end time" value="${esc(row.endTime)}" style="width:100%; min-width:0; padding:0.3rem; font-size:0.76rem;">
                    ${additional}
                    <div style="grid-column:2 / -1; margin-top:0.25rem;">
                        <button type="button" class="btn btn-sm btn-secondary sched-add-interval" data-day="${row.day}" ${window.intervals.length >= 24 ? 'disabled' : ''}>+ Add time interval</button>
                        ${window.intervals.length > 1 ? '<button type="button" class="btn btn-sm btn-secondary sched-remove-interval" data-day="' + row.day + '" data-interval="0">Remove first interval</button>' : ''}
                    </div>
                </div>`;
            }).join('');

            grid.querySelectorAll('.sched-day-btn').forEach(button => {
                button.onclick = () => {
                    const window = dayWindows[Number(button.dataset.day)];
                    window.enabled = !window.enabled;
                    renderDayBars();
                };
            });
            grid.querySelectorAll('.sched-day-start, .sched-day-end, .sched-extra-start, .sched-extra-end').forEach(input => {
                input.oninput = () => {
                    const window = dayWindows[Number(input.dataset.day)];
                    const interval = window.intervals[Number(input.dataset.interval || 0)];
                    if (input.classList.contains('sched-day-start') || input.classList.contains('sched-extra-start')) interval.start_time = input.value;
                    else interval.end_time = input.value;
                    window.start_time = window.intervals[0].start_time;
                    window.end_time = window.intervals[0].end_time;
                    renderDayBars();
                };
            });
            grid.querySelectorAll('.sched-add-interval').forEach(button => {
                button.onclick = () => {
                    const window = dayWindows[Number(button.dataset.day)];
                    const lastEnd = scheduleTimeToMinutes(window.intervals.at(-1)?.end_time || '17:00') ?? 1020;
                    let start = Math.min(1425, Math.ceil((lastEnd + 15) / 15) * 15);
                    if (start > 1365) start = 0;
                    const end = Math.min(1425, start + 60);
                    window.intervals.push({ start_time: minuteToTime(start), end_time: minuteToTime(end) });
                    window.enabled = true;
                    renderDayRows();
                };
            });
            grid.querySelectorAll('.sched-remove-interval').forEach(button => {
                button.onclick = () => {
                    const window = dayWindows[Number(button.dataset.day)];
                    window.intervals.splice(Number(button.dataset.interval), 1);
                    if (!window.intervals.length) window.intervals.push({ start_time: '09:00', end_time: '17:00' });
                    window.start_time = window.intervals[0].start_time;
                    window.end_time = window.intervals[0].end_time;
                    renderDayRows();
                };
            });
            grid.querySelectorAll('.sched-timeline-track').forEach(track => {
                let drag = null;
                const minuteAt = event => {
                    const rect = track.getBoundingClientRect();
                    const position = Math.max(0, Math.min(1, (event.clientX - rect.left) / Math.max(1, rect.width)));
                    return Math.min(1425, Math.round((position * 1440) / 15) * 15);
                };
                const syncWindowInputs = window => {
                    const startInput = grid.querySelector(`.sched-day-start[data-day="${window.day}"]`);
                    const endInput = grid.querySelector(`.sched-day-end[data-day="${window.day}"]`);
                    if (startInput) startInput.value = window.intervals[0].start_time;
                    if (endInput) endInput.value = window.intervals[0].end_time;
                    window.intervals.slice(1).forEach((interval, index) => {
                        const extraStart = grid.querySelector(`.sched-extra-start[data-day="${window.day}"][data-interval="${index + 1}"]`);
                        const extraEnd = grid.querySelector(`.sched-extra-end[data-day="${window.day}"][data-interval="${index + 1}"]`);
                        if (extraStart) extraStart.value = interval.start_time;
                        if (extraEnd) extraEnd.value = interval.end_time;
                    });
                };
                const resizeWindow = event => {
                    const window = dayWindows[drag.windowDay];
                    const interval = window?.intervals[drag.intervalIndex];
                    if (!interval || !adjustScheduleWindowEdge(interval, drag.edge, minuteAt(event))) return;
                    if (drag.intervalIndex === 0) {
                        window.start_time = interval.start_time;
                        window.end_time = interval.end_time;
                    }
                    syncWindowInputs(window);
                    renderDayBars();
                };
                track.onpointerdown = event => {
                    event.preventDefault();
                    const handle = event.target.closest?.('.sched-window-handle');
                    if (handle && track.contains(handle)) {
                        drag = {
                            mode: 'resize',
                            windowDay: Number(handle.dataset.windowDay),
                            intervalIndex: Number(handle.dataset.interval || 0),
                            edge: handle.dataset.edge,
                            initialMinute: minuteAt(event),
                            originalStart: dayWindows[Number(handle.dataset.windowDay)]?.intervals[Number(handle.dataset.interval || 0)]?.start_time,
                            originalEnd: dayWindows[Number(handle.dataset.windowDay)]?.intervals[Number(handle.dataset.interval || 0)]?.end_time,
                            moved: false,
                        };
                        track.setPointerCapture(event.pointerId);
                        return;
                    }
                    drag = { mode: 'draw', startMinute: minuteAt(event), windowDay: Number(track.dataset.day) };
                    track.setPointerCapture(event.pointerId);
                };
                track.onpointermove = event => {
                    if (drag?.mode !== 'resize') return;
                    if (minuteAt(event) !== drag.initialMinute) drag.moved = true;
                    if (drag.moved) resizeWindow(event);
                };
                track.onpointerup = event => {
                    if (!drag) return;
                    if (drag.mode === 'resize') {
                        if (minuteAt(event) !== drag.initialMinute) drag.moved = true;
                        if (drag.moved) resizeWindow(event);
                        drag = null;
                        renderDayBars();
                        return;
                    }
                    const dragEnd = minuteAt(event);
                    const startMinute = Math.min(drag.startMinute, dragEnd);
                    let endMinute = Math.max(drag.startMinute, dragEnd);
                    if (startMinute === endMinute) endMinute = Math.min(1440, startMinute + 15);
                    if (endMinute === 1440 && startMinute === 0) endMinute = 1425;
                    const window = dayWindows[drag.windowDay];
                    const primary = window.intervals[0];
                    primary.start_time = minuteToTime(startMinute);
                    primary.end_time = minuteToTime(endMinute);
                    window.start_time = primary.start_time;
                    window.end_time = primary.end_time;
                    window.enabled = true;
                    syncWindowInputs(window);
                    drag = null;
                    renderDayBars();
                };
                track.onpointercancel = () => {
                    if (drag?.mode === 'resize') {
                        const window = dayWindows[drag.windowDay];
                        const interval = window?.intervals[drag.intervalIndex];
                        if (interval) {
                            interval.start_time = drag.originalStart;
                            interval.end_time = drag.originalEnd;
                            if (drag.intervalIndex === 0) {
                                window.start_time = interval.start_time;
                                window.end_time = interval.end_time;
                            }
                            syncWindowInputs(window);
                        }
                    }
                    drag = null;
                    renderDayBars();
                };
            });
            renderDayBars();
        }

        overlay.querySelectorAll('.sched-preset-btn').forEach(button => {
            button.onclick = () => {
                const mask = Number.parseInt(button.dataset.mask, 10);
                dayWindows.forEach(window => { window.enabled = mask === -1 || mask === 127 || (mask & (1 << window.day)) !== 0; });
                renderDayBars();
            };
        });
        renderDayRows();

        // For layout schedules, populate the client device and then the
        // displays reported by that client. Keep offline clients selectable so
        // an operator can schedule a device that is temporarily unavailable.
        if (mode === 'layout') {
            const clientSel = overlay.querySelector('#sched-layout-client');
            const displaySel = overlay.querySelector('#sched-layout-display');
            const displayHint = overlay.querySelector('#sched-layout-display-hint');
            const existingClientId = existing ? (existing.target_client || '') : '';
            const existingDisplayIndex = existing && existing.display_index !== undefined && existing.display_index !== null
                ? String(existing.display_index) : '';
            const sortedClients = (clients || []).slice().sort((a, b) => {
                const online = value => ['online', 'connected'].includes(String(value || '').toLowerCase()) ? 0 : 1;
                return online(a.status) - online(b.status) || String(a.name || a.id).localeCompare(String(b.name || b.id));
            });
            clientSel.innerHTML = '<option value="">— Select a client device —</option>' +
                sortedClients.map(c => {
                    const status = c.status || 'unknown';
                    return `<option value="${esc(c.id)}" ${c.id === existingClientId ? 'selected' : ''}>${esc(c.name || c.id)} (${esc(status)})</option>`;
                }).join('');

            async function loadDisplaysForLayoutClient(clientId, selectedIndex) {
                if (!clientId) {
                    displaySel.innerHTML = '<option value="">— Select a client first —</option>';
                    displaySel.disabled = true;
                    displayHint.textContent = 'Choose a client device first';
                    return;
                }
                displaySel.innerHTML = '<option value="">Loading displays…</option>';
                displaySel.disabled = true;
                displayHint.textContent = 'Loading displays…';
                try {
                    const clientDisplays = await API.getClientDisplays(clientId);
                    const selected = selectedIndex !== undefined && selectedIndex !== null ? String(selectedIndex) : '';
                    displaySel.innerHTML = '<option value="">— Select a display —</option>' +
                        clientDisplays.map((d, i) => {
                            const index = d.display_index !== undefined && d.display_index !== null ? d.display_index : i;
                            const label = d.connector || d.label || ('Display ' + index);
                            const status = d.status ? ` (${d.status})` : '';
                            return `<option value="${esc(String(index))}" data-connector="${esc(label)}" ${String(index) === selected ? 'selected' : ''}>${esc(label)}${esc(status)}</option>`;
                        }).join('');
                    displaySel.disabled = false;
                    displayHint.textContent = clientDisplays.length ? `${clientDisplays.length} display(s) found` : 'No displays registered on this client';
                } catch (e) {
                    displaySel.innerHTML = '<option value="">— Displays unavailable —</option>';
                    displaySel.disabled = true;
                    displayHint.textContent = 'Could not load client displays: ' + e.message;
                }
            }

            clientSel.onchange = () => loadDisplaysForLayoutClient(clientSel.value);
            if (existingClientId) {
                await loadDisplaysForLayoutClient(existingClientId, existingDisplayIndex);
            }
        }

        // For power schedules, load client displays when client changes
        if (mode === 'power') {
            const clientSel = overlay.querySelector('#sched-power-client');
            const displaySel = overlay.querySelector('#sched-power-display');
            const hint = overlay.querySelector('#sched-display-hint');
            const methodSel = overlay.querySelector('#sched-power-method');
            const warning = overlay.querySelector('#sched-method-warning');
            const cmdPreview = overlay.querySelector('#sched-cmd-preview');
            const methodPreview = overlay.querySelector('#sched-method-preview');
            const actionSel = overlay.querySelector('#sched-power-action');
            const endActionSel = overlay.querySelector('#sched-power-end-action');

            const settingsSection = overlay.querySelector('#sched-display-settings');
            const ddcNote = overlay.querySelector('#sched-ddc-method-note');

            // Load clients
            const clients = await API.getClients();
            const connectedClients = clients.filter(c => c.status === 'connected' || c.status === 'online');
            const existingClientId = existing ? (existing.target_client || '') : '';
            clientSel.innerHTML = '<option value="">— Select a client —</option>' +
                connectedClients.map(c =>
                    `<option value="${esc(c.id)}" ${c.id === existingClientId ? 'selected' : ''}>${esc(c.name || c.id)} (${esc(c.status || 'unknown')})</option>`
                ).join('');

            async function loadDisplaysForClient(clientId, selectedIdx) {
                if (!clientId) {
                    displaySel.innerHTML = '<option value="">— Select a display —</option>';
                    displaySel.disabled = true;
                    hint.textContent = 'Choose a client first';
                    return;
                }
                hint.textContent = 'Loading displays...';
                try {
                    const displays = await API.getClientDisplays(clientId);
                    const idx = selectedIdx !== undefined ? String(selectedIdx) : '0';
                    displaySel.innerHTML = '<option value="">— Select a display —</option>' +
                        displays.map((d, i) => {
                            const index = d.display_index !== undefined && d.display_index !== null ? d.display_index : i;
                            const label = d.connector || d.label || ('Display ' + index);
                            return `<option value="${index}" data-connector="${esc(label)}" ${String(index) === idx ? 'selected' : ''}>${esc(label)}</option>`;
                        }).join('');
                    displaySel.disabled = false;
                    hint.textContent = displays.length ? `${displays.length} display(s) found` : 'No displays detected on this client';
                } catch(e) {
                    hint.textContent = 'Could not load displays: ' + e.message;
                }
            }

            function updatePreview() {
                const action = actionSel.value;
                const isSettings = action === 'display_settings';
                const canEndPowerOn = action === 'display_sleep' || action === 'power_off';
                settingsSection.style.display = isSettings ? 'block' : 'none';
                ddcNote.style.display = isSettings ? 'block' : 'none';
                methodSel.disabled = isSettings;
                endActionSel.disabled = !canEndPowerOn;
                if (!canEndPowerOn) endActionSel.value = 'none';
                if (isSettings) methodSel.value = 'ddc';
                const method = methodSel.value;
                const labels = { auto: 'Auto', cec: 'HDMI-CEC', ddc: 'DDC/CI', dpms: 'Linux DPMS (KMS)', ir: 'IR', none: 'None' };
                let cmd;
                if (isSettings) {
                    cmd = 'DDC/CI VCP 10/12';
                } else if (action === 'power_on') {
                    cmd = method === 'dpms' ? 'wlr-randr --output <selected connector> --on' : (method === 'cec' || method === 'auto') ? 'cec pow 0' : 'ddcutil VCP 6=1';
                } else if (action === 'display_sleep') {
                    cmd = 'wlr-randr --output <selected connector> --off';
                } else {
                    cmd = method === 'dpms' ? 'wlr-randr --output <selected connector> --off' : (method === 'cec' || method === 'auto') ? 'cec standby 0' : 'ddcutil VCP 6=4';
                }
                cmdPreview.textContent = cmd;
                methodPreview.textContent = labels[method] || method;
                warning.style.display = !isSettings && method === 'ddc' && action === 'power_on' ? 'block' : 'none';
            }
            const overlapWarningEl = overlay.querySelector('#sched-power-overlap-warning');
            refreshPowerOverlapWarning = () => {
                if (!overlapWarningEl) return;
                const action = actionSel.value;
                if (!POWER_SCHEDULE_ACTIONS.includes(action) || !clientSel.value || displaySel.value === '') {
                    overlapWarningEl.hidden = true;
                    overlapWarningEl.textContent = '';
                    return;
                }
                const candidate = {
                    id: existing ? existing.id : '',
                    action,
                    target_client: clientSel.value,
                    display_index: Number.parseInt(displaySel.value, 10),
                    day_of_week: currentDayMask(),
                    start_time: dayWindows.find(window => window.enabled)?.intervals?.[0]?.start_time || '09:00',
                    end_time: dayWindows.find(window => window.enabled)?.intervals?.[0]?.end_time || '17:00',
                    day_windows: dayWindows,
                };
                const overlaps = findPowerScheduleOverlaps(candidate, allSchedules);
                const message = formatPowerScheduleOverlapWarning(overlaps);
                overlapWarningEl.hidden = !message;
                overlapWarningEl.textContent = message ? `⚠️ ${message}` : '';
            };
            clientSel.onchange = async () => {
                await loadDisplaysForClient(clientSel.value);
                refreshPowerOverlapWarning();
            };
            displaySel.onchange = refreshPowerOverlapWarning;
            actionSel.onchange = () => {
                updatePreview();
                refreshPowerOverlapWarning();
            };
            methodSel.onchange = updatePreview;
            updatePreview();
            refreshPowerOverlapWarning();

            // If editing existing, load its displays
            if (existingClientId) {
                const existingDisplayIdx = existing ? (existing.display_index !== undefined && existing.display_index !== null ? String(existing.display_index) : '0') : '0';
                await loadDisplaysForClient(existingClientId, parseInt(existingDisplayIdx));
            }
        }

        overlay.querySelector('#sched-save').onclick = async () => {
            const dayWindowPayload = buildScheduleDayWindowsPayload(dayWindows);
            if (!dayWindowPayload) {
                alert('Enable at least one day, use different start and end times, and make sure intervals do not overlap.');
                return;
            }
            const { day_of_week, start_time, end_time } = dayWindowPayload;

            // In task mode, the task selector is empty/placeholder so we use a placeholder
            // task_id. The backend doesn't have a "task" concept yet; we still create a
            // schedule row with a placeholder display/layout so the schedule can be tracked.
            // Future work: add a `tasks` table and proper task_id foreign key.
            let display, layout_id, action, target_client, power_state, control_method, display_index, display_name, brightness, contrast, end_action;
            if (mode === 'power') {
                const clientSel = overlay.querySelector('#sched-power-client');
                const displaySel = overlay.querySelector('#sched-power-display');
                target_client = clientSel.value;
                action = overlay.querySelector('#sched-power-action').value;
                control_method = action === 'display_settings' ? 'ddc' : overlay.querySelector('#sched-power-method').value;
                const parseSetting = id => {
                    const value = overlay.querySelector(id)?.value ?? '';
                    return value === '' ? null : Number.parseInt(value, 10);
                };
                brightness = action === 'display_settings' ? parseSetting('#sched-brightness') : null;
                contrast = action === 'display_settings' ? parseSetting('#sched-contrast') : null;
                const powerPayload = buildPowerSchedulePayload({
                    targetClient: target_client,
                    displayOption: displaySel.options[displaySel.selectedIndex],
                    action,
                    controlMethod: control_method,
                    brightness,
                    contrast,
                });
                if (!powerPayload) {
                    alert(action === 'display_settings' ? 'Select a client and display, then enter brightness or contrast from 0 to 100.' : 'Please select a client and display.');
                    return;
                }
                ({ display, display_name, display_index, power_state, control_method, brightness, contrast } = powerPayload);
                end_action = overlay.querySelector('#sched-power-end-action').value;
                if (action !== 'display_sleep' && action !== 'power_off') end_action = 'none';
                layout_id = '';
                if (!target_client) {
                    alert('Please select a client.');
                    return;
                }
            } else if (mode === 'task') {
                // For now, task schedules use empty string placeholders. The day-of-week
                // and time fields are the meaningful parts; the backend treats them as
                // opaque strings.
                display = '';
                layout_id = '';
                action = 'task';
                target_client = '';
                power_state = null;
                control_method = null;
                display_index = null;
            } else {
                const clientSel = overlay.querySelector('#sched-layout-client');
                const displaySel = overlay.querySelector('#sched-layout-display');
                target_client = clientSel.value;
                const displayIndexValue = displaySel.value;
                layout_id = overlay.querySelector('#sched-layout').value;
                const selectedDisplay = displaySel.options[displaySel.selectedIndex];
                const connector = selectedDisplay ? selectedDisplay.dataset.connector : '';
                display_index = displayIndexValue !== '' ? parseInt(displayIndexValue, 10) : null;
                display = target_client && connector ? `${target_client}:${connector}` : '';
                if (!target_client || display_index === null || Number.isNaN(display_index) || !layout_id) {
                    alert('Please select a client device, client display, and layout.');
                    return;
                }
                action = 'switch_layout';
                power_state = null;
                control_method = null;
            }

            const schedule = {
                id: existing ? existing.id : '',
                display,
                layout_id,
                day_of_week,
                start_time,
                end_time,
                day_windows: dayWindowPayload.day_windows,
                created_at: existing ? existing.created_at : '',
                action,
                target_client,
                power_state,
                control_method,
                display_index,
                brightness: mode === 'power' && action === 'display_settings' ? brightness : null,
                contrast: mode === 'power' && action === 'display_settings' ? contrast : null,
                display_name: mode === 'power' ? display_name : mode === 'layout' ? (overlay.querySelector('#sched-layout-display option:checked')?.dataset.connector || '') : null,
                end_action: mode === 'power' ? end_action : 'none',
            };

            try {
                if (existing) {
                    await API.updateSchedule(existing.id, schedule);
                } else {
                    await API.createSchedule(schedule);
                }
                close();
                await this.loadSchedulesPage();
            } catch (e) {
                alert('Failed to save schedule: ' + e.message);
            }
        };
    },
    async handleDeleteSchedule(id) {
        if (!(await App.confirm('Delete this schedule?', 'This will remove the schedule. This cannot be undone.'))) return;
        try {
            await API.deleteSchedule(id);
            await this.loadSchedulesPage();
        } catch (e) {
            alert('Failed to delete schedule: ' + e.message);
        }
    },


    // ── Widget Template Editor ──
    currentTemplateId: null,
    currentTemplateAssets: [],
    removedTemplateAssetIds: [],


    widgetTypeIcon(t) {
        const icons = { text: '📝', variable_text: '🔠', variable_icon: '🌤️', variable: '🌤️', date: '🔠', image: '🖼️', video: '🎬', clock: '🕐', datetime: '📅', calendar: '📆', weather: '🌤️', webpage: '🌐', 'webpage-rss': '📰', music: '🎵', rectangle: '⬛' };
        return icons[t] || '📦';
    },

    widgetTemplateTypeLabel(template) {
        const type = String((template && template.widget_type) || '').toLowerCase();
        const webType = String((template && template.web_type) || '').toLowerCase();
        if (type === 'news' || (type === 'webpage' && (webType === 'rss' || webType === 'atom' || webType === 'rss_atom' || webType === 'feed'))) {
            return 'Embed RSS/Atom feed';
        }
        if (type === 'webpage') return 'Embed';
        return type;
    },

    templateEditorTypeValue(preset) {
        const type = String((preset && preset.widget_type) || 'weather').toLowerCase();
        let props = {};
        try { props = typeof preset?.props_json === 'string' ? JSON.parse(preset.props_json) : (preset?.props_json || preset?.props || {}); } catch (_) { props = {}; }
        const webType = String(props.web_type || preset?.web_type || '').toLowerCase();
        if (type === 'news' || (type === 'webpage' && (webType === 'rss' || webType === 'atom' || webType === 'rss_atom' || webType === 'feed'))) {
            return 'webpage-rss';
        }
        return type;
    },

    escapeHtml(s) {
        if (s == null) return '';
        return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
    },

    // ── Page-based Widget Template Editor ──
    // The Widget Templates page IS the editor. The sidebar lists templates,
    // the main area shows the block editor + raw JSON for the selected template.
    _tplSidebarCache: null,
    _tplSidebarCacheAt: 0,
    _tplSidebarFilterType: '',
    _tplSidebarSearch: '',
    _tplPageWired: false,

    // ── Interactive Data Collection ─────────────────────────────
    _interactiveDataState: { submissions: [], stats: null, selected: new Set(), lastGoogleConfigured: null },
    async loadInteractiveDataPage() {
      // Fetch submissions + stats in parallel
      const [list, stats] = await Promise.all([
        API.getInteractiveSubmissions({ limit: 500 }),
        API.getInteractiveSubmissionsStats(),
      ]);
      this._interactiveDataState.submissions = list.submissions || [];
      this._interactiveDataState.stats = stats;
      this.renderInteractiveData();
      this.populateInteractiveDataFilters();
      this.wireInteractiveDataButtons();
    },
    renderInteractiveData() {
      const subs = this._interactiveDataState.submissions;
      const stats = this._interactiveDataState.stats || {};
      const $ = (id) => document.getElementById(id);
      if ($('interactive-data-stat-total')) $('interactive-data-stat-total').textContent = stats.total ?? 0;
      if ($('interactive-data-stat-pending')) $('interactive-data-stat-pending').textContent = stats.pending ?? 0;
      if ($('interactive-data-stat-success')) $('interactive-data-stat-success').textContent = stats.success ?? 0;
      if ($('interactive-data-stat-failed')) $('interactive-data-stat-failed').textContent = (stats.failed ?? 0) + (this._interactiveDataState.lastGoogleConfigured === false ? 0 : 0);
      // failed counts include 'skipped' implicitly via the failed stat — but we want a clear "skipped" view too.
      // We'll merge skipped into the failed pill display for visibility, but display them separately in the table.

      const tbody = $('interactive-data-tbody');
      if (!tbody) return;
      if (!subs.length) {
        tbody.innerHTML = '<tr><td colspan="9" class="interactive-data-empty">No submissions yet. Interactive widgets (textbox, radio, dropdown, etc.) will appear here when users interact with them.</td></tr>';
        return;
      }
      const rows = subs.map(s => {
        const status = s.google_sync_status || 'pending';
        const statusBadge = {
          pending:  '<span class="interactive-data-badge pending">🟡 Pending</span>',
          success:  '<span class="interactive-data-badge success">🟢 Synced</span>',
          failed:   '<span class="interactive-data-badge failed">🔴 Failed</span>',
          skipped:  '<span class="interactive-data-badge skipped">⚪ Skipped</span>',
        }[status] || `<span class="interactive-data-badge">${esc(status)}</span>`;
        let payloadPretty = '';
        try {
          const obj = JSON.parse(s.payload_json || '{}');
          if (obj !== null && typeof obj === 'object' && !Array.isArray(obj)) {
            payloadPretty = Object.entries(obj).map(([k,v]) => `${esc(k)}: ${esc(Array.isArray(v) ? v.join(', ') : String(v))}`).join(' · ');
          } else {
            payloadPretty = esc(Array.isArray(obj) ? obj.join(', ') : String(obj));
          }
        } catch { payloadPretty = esc(s.payload_json || ''); }
        const checked = this._interactiveDataState.selected.has(s.id) ? 'checked' : '';
        const syncMsg = s.google_sync_message ? esc(s.google_sync_message) : '';
        const syncMsgCell = syncMsg ? `<div class="interactive-data-sync-msg">${syncMsg}</div>` : '';
        const collectedAt = s.collected_at ? esc(new Date(s.collected_at).toLocaleString()) : '—';
        const syncedAt = s.google_synced_at ? esc(new Date(s.google_synced_at).toLocaleString()) : '—';
        const widgetLabel = s.widget_label ? esc(s.widget_label) : '';
        return `<tr data-id="${esc(s.id)}">
          <td><input type="checkbox" class="interactive-data-row-check" data-id="${esc(s.id)}" ${checked}></td>
          <td>${collectedAt}</td>
          <td>${esc(s.client_id || '—')}</td>
          <td>${esc(s.interactive_layout_name || s.interactive_layout_id || '—')}</td>
          <td><span class="interactive-data-widget-type">${esc(s.widget_type || '')}</span>${widgetLabel ? '<div class="interactive-data-widget-label">' + widgetLabel + '</div>' : ''}</td>
          <td class="interactive-data-value-cell">${payloadPretty}</td>
          <td>${statusBadge}${syncMsgCell}</td>
          <td>${syncedAt}</td>
          <td><button class="btn btn-secondary btn-sm interactive-data-sync-one" data-id="${esc(s.id)}">☁ Sync</button> <button class="btn btn-ghost btn-sm interactive-data-delete-one" data-id="${esc(s.id)}">🗑</button></td>
        </tr>`;
      }).join('');
      tbody.innerHTML = rows;
      this.wireRowCheckboxes();
      this.wireRowButtons();
      this.updateBulkActionBar();
    },
    populateInteractiveDataFilters() {
      const subs = this._interactiveDataState.submissions;
      const clients = new Set();
      const pages = new Set();
      for (const s of subs) {
        if (s.client_id) clients.add(s.client_id);
        if (s.interactive_layout_id) pages.add(s.interactive_layout_id + '|' + (s.interactive_layout_name || ''));
      }
      const clientSel = document.getElementById('interactive-data-filter-client');
      const pageSel = document.getElementById('interactive-data-filter-page');
      if (clientSel) {
        const cur = clientSel.value;
        clientSel.innerHTML = '<option value="">All clients</option>' +
          Array.from(clients).sort().map(c => `<option value="${esc(c)}">${esc(c)}</option>`).join('');
        clientSel.value = cur;
      }
      if (pageSel) {
        const cur = pageSel.value;
        pageSel.innerHTML = '<option value="">All pages</option>' +
          Array.from(pages).sort().map(p => {
            const [id, name] = p.split('|');
            return `<option value="${esc(id)}">${esc(name || id)}</option>`;
          }).join('');
        pageSel.value = cur;
      }
    },
    wireInteractiveDataButtons() {
      const $ = (id) => document.getElementById(id);
      const refresh = $('btn-interactive-data-refresh');
      if (refresh && refresh.dataset.wired !== '1') {
        refresh.dataset.wired = '1';
        refresh.onclick = () => this.loadInteractiveDataPage();
      }
      const exportBtn = $('btn-interactive-data-export');
      if (exportBtn && exportBtn.dataset.wired !== '1') {
        exportBtn.dataset.wired = '1';
        exportBtn.onclick = async () => {
          const params = this.collectInteractiveDataFilterParams();
          const url = await API.getInteractiveSubmissionsCsvUrl(params);
          window.open(url, '_blank');
        };
      }
      const syncBtn = $('btn-interactive-data-sync');
      if (syncBtn && syncBtn.dataset.wired !== '1') {
        syncBtn.dataset.wired = '1';
        syncBtn.onclick = () => this.runInteractiveDataSync(null);
      }
      const applyBtn = $('btn-interactive-data-apply-filters');
      if (applyBtn && applyBtn.dataset.wired !== '1') {
        applyBtn.dataset.wired = '1';
        applyBtn.onclick = async () => {
          const params = this.collectInteractiveDataFilterParams();
          const list = await API.getInteractiveSubmissions({ ...params, limit: 500 });
          this._interactiveDataState.submissions = list.submissions || [];
          this.renderInteractiveData();
          this.populateInteractiveDataFilters();
        };
      }
      const clearBtn = $('btn-interactive-data-clear-filters');
      if (clearBtn && clearBtn.dataset.wired !== '1') {
        clearBtn.dataset.wired = '1';
        clearBtn.onclick = () => {
          const c = document.getElementById('interactive-data-filter-client'); if (c) c.value = '';
          const p = document.getElementById('interactive-data-filter-page'); if (p) p.value = '';
          const s = document.getElementById('interactive-data-filter-status'); if (s) s.value = '';
          if (applyBtn) applyBtn.click();
        };
      }
      const selectAll = $('interactive-data-select-all');
      if (selectAll && selectAll.dataset.wired !== '1') {
        selectAll.dataset.wired = '1';
        selectAll.onchange = (e) => {
          const checked = !!e.target.checked;
          this._interactiveDataState.selected.clear();
          if (checked) {
            for (const s of this._interactiveDataState.submissions) {
              this._interactiveDataState.selected.add(s.id);
            }
          }
          this.renderInteractiveData();
        };
      }
      const syncSel = $('btn-interactive-data-sync-selected');
      if (syncSel && syncSel.dataset.wired !== '1') {
        syncSel.dataset.wired = '1';
        syncSel.onclick = () => this.runInteractiveDataSync(Array.from(this._interactiveDataState.selected));
      }
      const delSel = $('btn-interactive-data-delete-selected');
      if (delSel && delSel.dataset.wired !== '1') {
        delSel.dataset.wired = '1';
        delSel.onclick = () => this.runInteractiveDataDelete(Array.from(this._interactiveDataState.selected));
      }
      const openG = $('interactive-data-open-google-settings');
      if (openG && openG.dataset.wired !== '1') {
        openG.dataset.wired = '1';
        openG.onclick = (e) => {
          e.preventDefault();
          this.openGoogleWorkspaceSettings();
        };
      }
    },
    collectInteractiveDataFilterParams() {
      const params = {};
      const c = document.getElementById('interactive-data-filter-client');
      const p = document.getElementById('interactive-data-filter-page');
      const s = document.getElementById('interactive-data-filter-status');
      if (c && c.value) params.client_id = c.value;
      if (p && p.value) params.page_id = p.value;
      if (s && s.value) params.status = s.value;
      return params;
    },
    wireRowCheckboxes() {
      document.querySelectorAll('.interactive-data-row-check').forEach(cb => {
        cb.onchange = (e) => {
          const id = parseInt(e.target.dataset.id, 10);
          if (e.target.checked) this._interactiveDataState.selected.add(id);
          else this._interactiveDataState.selected.delete(id);
          this.updateBulkActionBar();
        };
      });
    },
    wireRowButtons() {
      document.querySelectorAll('.interactive-data-sync-one').forEach(btn => {
        btn.onclick = () => this.runInteractiveDataSync([parseInt(btn.dataset.id, 10)]);
      });
      document.querySelectorAll('.interactive-data-delete-one').forEach(btn => {
        btn.onclick = () => this.runInteractiveDataDelete([parseInt(btn.dataset.id, 10)]);
      });
    },
    updateBulkActionBar() {
      const bar = document.getElementById('interactive-data-bulk-actions');
      const count = document.getElementById('interactive-data-selected-count');
      if (!bar || !count) return;
      const n = this._interactiveDataState.selected.size;
      if (n > 0) {
        bar.style.display = 'flex';
        count.textContent = String(n);
      } else {
        bar.style.display = 'none';
      }
    },
    async runInteractiveDataSync(ids) {
      const btn = document.getElementById('btn-interactive-data-sync');
      const oldText = btn ? btn.textContent : '';
      if (btn) { btn.disabled = true; btn.textContent = '⏳ Syncing…'; }
      try {
        const payload = ids && ids.length ? { action: 'sync_specific', ids } : { action: 'sync_all_pending' };
        const r = await API.syncInteractiveSubmissionsToGoogle(payload);
        this._interactiveDataState.lastGoogleConfigured = !!r.google_configured;
        this.showInteractiveDataStatus(r.message || (r.synced + ' submissions processed.'), r.google_configured === false ? 'warn' : 'ok');
        // Show banner if Google isn't configured
        const banner = document.getElementById('interactive-data-google-banner');
        if (banner) banner.style.display = (r.google_configured === false) ? '' : 'none';
        await this.loadInteractiveDataPage();
      } catch (e) {
        this.showInteractiveDataStatus('Sync failed: ' + e.message, 'err');
      } finally {
        if (btn) { btn.disabled = false; btn.textContent = oldText; }
      }
    },
    async runInteractiveDataDelete(ids) {
      if (!ids || !ids.length) return;
      if (!(await App.confirm('Delete ' + ids.length + ' submission(s)?', 'This cannot be undone.'))) return;
      try {
        await API.deleteInteractiveSubmissions(ids);
        for (const id of ids) this._interactiveDataState.selected.delete(id);
        await this.loadInteractiveDataPage();
      } catch (e) {
        alert('Delete failed: ' + e.message);
      }
    },
    showInteractiveDataStatus(msg, kind) {
      const banner = document.getElementById('interactive-data-google-banner');
      if (!banner) return;
      if (kind === 'ok' || kind === 'warn') {
        banner.classList.remove('interactive-data-banner-err');
        banner.classList.add('interactive-data-banner-ok');
        banner.style.display = '';
        banner.innerHTML = `<strong>${kind === 'ok' ? '✓' : '⚠'}</strong> <span>${esc(msg)}</span>`;
        setTimeout(() => { banner.style.display = 'none'; }, 5000);
      } else {
        banner.classList.remove('interactive-data-banner-ok');
        banner.classList.add('interactive-data-banner-err');
        banner.style.display = '';
        banner.innerHTML = `<strong>✗</strong> <span>${esc(msg)}</span>`;
      }
    },

    async loadWidgetTemplatesPage() {
        // Render the sidebar list of templates
        await this._renderTemplateSidebar();
        // If no template is currently selected, show the empty state
        if (!this.currentTemplateId) {
            this._showEmptyTemplateEditor();
        } else {
            this._showTemplateEditorForm();
        }
        // Wire page-level controls (idempotent)
        this._wireTemplatePageControls();
        this._wireTemplatePropertySections();
    },

    _showEmptyTemplateEditor() {
        const empty = document.getElementById('tpl-page-empty');
        const form = document.getElementById('tpl-page-form');
        if (empty) empty.style.display = 'flex';
        if (form) form.style.display = 'none';
    },

    _showTemplateEditorForm() {
        const empty = document.getElementById('tpl-page-empty');
        const form = document.getElementById('tpl-page-form');
        if (empty) empty.style.display = 'none';
        if (form) form.style.display = 'flex';
        this._wireTemplatePropertySections();
    },

    _tplIsLabelMode() { return this._tplVisualMode === 'label'; },

    _labelSizeMeta() {
        const sizes = (window.TemplatesPage && TemplatesPage.labelSizes) ? TemplatesPage.labelSizes() : [];
        const selected = document.getElementById('templates-label-size');
        const sizeId = (selected && selected.value) || '';
        return sizes.find((s) => s.id === sizeId) || sizes[0] || null;
    },

    _labelPrintsColor() {
        if (window.ScreentraCodeDraw && ScreentraCodeDraw.labelPrintsColor) {
            return ScreentraCodeDraw.labelPrintsColor(this._labelSizeMeta());
        }
        return false;
    },

    _labelMonoPreview() {
        if (!this._tplIsLabelMode()) return false;
        if (!this._labelPrintsColor()) return true;
        const mono = document.getElementById('templates-label-mono');
        return !!(mono && mono.checked);
    },

    setLabelSnapToSafeArea(enabled) {
        this._tplSnapToSafeArea = enabled !== false;
    },

    _labelSnapToSafeAreaEnabled() {
        if (!this._tplIsLabelMode()) return false;
        if (this._tplSnapToSafeArea != null) return this._tplSnapToSafeArea !== false;
        const box = document.getElementById('templates-label-snap-safe');
        if (box) return !!box.checked;
        return true;
    },

    _isCodeElement(el) {
        const type = el && (el.type || el.widget_type);
        return !!(window.ScreentraCodeDraw && ScreentraCodeDraw.isCodeType(type));
    },

    _codeElementPayload(el) {
        const props = (el && el.props) || {};
        if (window.ElementRegistry && ElementRegistry.displayText) return ElementRegistry.displayText(props) || props.text || '';
        return props.text || props.content || '';
    },

    _codeElementAspect(el) {
        if (!this._isCodeElement(el) || !window.ScreentraCodeDraw) return 1;
        const canvas = this._normalTemplateCanvasSize();
        return ScreentraCodeDraw.widgetAspect(
            { type: el.type, widget_type: el.type, props: el.props || {} },
            canvas,
            'canvas',
            this._codeElementPayload(el)
        );
    },

    _fitCodeElement(el, mutate) {
        if (!this._isCodeElement(el) || !window.ScreentraCodeDraw) return el;
        const canvas = this._normalTemplateCanvasSize();
        const fitted = ScreentraCodeDraw.fitBox(el, this._codeElementAspect(el), {
            canvas,
            unit: 'canvas',
            minW: this._tplIsLabelMode() ? 4 : 12,
            minH: this._tplIsLabelMode() ? 4 : 8,
        });
        if (mutate) {
            el.x = fitted.x;
            el.y = fitted.y;
            el.width = fitted.w;
            el.height = fitted.h;
        }
        return fitted;
    },

    _applyLabelSafeAreaSnap(el, handle) {
        if (!el || !this._labelSnapToSafeAreaEnabled()) return el;
        const api = window.LabelSafeSnap;
        if (!api) return el;
        const canvas = this._normalTemplateCanvasSize();
        const opts = { enabled: true, scale: this._tplCanvasScale() };
        const next = handle ? api.snapResize(el, handle, canvas, opts) : api.snapMove(el, canvas, opts);
        el.x = next.x;
        el.y = next.y;
        el.width = next.width;
        el.height = next.height;
        if (this._isCodeElement(el) && window.ScreentraCodeDraw) {
            const aspect = this._codeElementAspect(el);
            if (handle && (String(handle).includes('n') || String(handle).includes('s')) && !String(handle).includes('e') && !String(handle).includes('w')) {
                el.width = el.height * aspect;
            } else {
                el.height = el.width / aspect;
            }
            this._fitCodeElement(el, true);
        }
        return el;
    },

    _tplCanvasScale() {
        return this._tplIsLabelMode() ? (Number(this._tplDotScale) || 1) : 1;
    },

    _setTemplateVisualMode(mode) {
        this._tplVisualMode = mode === 'label' ? 'label' : 'widget';
        const label = this._tplIsLabelMode();
        const typeWrap = document.getElementById('tpl-widget-type');
        if (typeWrap && typeWrap.parentElement) typeWrap.parentElement.style.display = label ? 'none' : '';
        const dlBtn = document.getElementById('tpl-page-download');
        if (dlBtn) dlBtn.style.display = label ? 'none' : '';
        const canvasSection = document.getElementById('tpl-canvas-size-section');
        if (canvasSection) canvasSection.style.display = label ? 'none' : '';
        const extras = document.getElementById('wtfk-extras-section');
        if (extras) extras.style.display = label ? 'none' : '';
        const raw = document.getElementById('tpl-raw-props-section');
        if (raw) raw.style.display = label ? 'none' : '';
        const schema = document.getElementById('wtfk-form');
        if (schema) schema.style.display = label ? 'none' : '';
        const icons = document.getElementById('wtfk-weather-icons-section');
        if (icons && label) icons.style.display = 'none';
        const previewHeader = document.querySelector('#tpl-page-preview-pane .tpl-preview-header');
        if (previewHeader) {
            previewHeader.innerHTML = label
                ? '<span>👁️ Label Template Builder</span><span>Drag items into the preview · canvas locked to the printable paper size</span>'
                : '<span>👁️ Visual Template Builder</span><span>Drag items into the preview · repeat rows/columns from selected item</span>';
        }
        const builderHeading = document.querySelector('#tpl-builder-sections .tpl-template-properties-heading');
        if (builderHeading) builderHeading.textContent = label ? 'Label Properties' : 'Template Properties';
        this._syncTemplatePaletteForMode();
    },

    _syncTemplatePaletteForMode() {
        const palette = document.getElementById('tpl-element-palette');
        if (!palette) return;
        const title = palette.querySelector('.tpl-palette-title');
        if (this._tplIsLabelMode()) {
            if (title) title.textContent = 'Label Elements';
            const items = (window.ElementRegistry && ElementRegistry.forMode('label')) || [];
            palette.querySelectorAll('[data-tpl-add]').forEach((btn) => btn.remove());
            items.forEach((el) => {
                const btn = document.createElement('button');
                btn.type = 'button';
                btn.className = 'tpl-palette-item';
                btn.draggable = true;
                btn.dataset.tplAdd = el.widgetType;
                btn.textContent = ((el.icon || '') + ' ' + (el.label || el.widgetType)).trim();
                palette.appendChild(btn);
            });
        } else if (!palette.querySelector('[data-tpl-add="variable_text"]')) {
            if (title) title.textContent = 'Template Elements';
            palette.querySelectorAll('[data-tpl-add]').forEach((btn) => btn.remove());
            [
                ['text', '📝 Text Box'],
                ['variable_text', '🔠 Variable Text'],
                ['variable_icon', '🌤️ Variable Icon'],
                ['image', '🖼️ Image'],
                ['rectangle', '⬛ Shape'],
                ['code', '▦ 2D/3D code'],
            ].forEach(([type, label]) => {
                const btn = document.createElement('button');
                btn.type = 'button';
                btn.className = 'tpl-palette-item';
                btn.draggable = true;
                btn.dataset.tplAdd = type;
                btn.textContent = label;
                palette.appendChild(btn);
            });
        } else if (title) {
            title.textContent = 'Template Elements';
        }
        palette.dataset.wired = '';
        this._wireTemplateVisualBuilder();
        palette.hidden = false;
        palette.style.display = '';
    },

    _labelWidgetsToElements(widgets, canvas) {
        const cw = Math.max(1, Number(canvas && canvas.width) || 306);
        const ch = Math.max(1, Number(canvas && canvas.height) || 991);
        return (widgets || []).map((w, idx) => {
            const converted = window.ElementRegistry && ElementRegistry.convertLineWidget
                ? ElementRegistry.convertLineWidget({ widget_type: w.widget_type || w.type, type: w.widget_type || w.type, props: w.props || {} })
                : w;
            const type = (window.ElementRegistry && ElementRegistry.canonical(converted.widget_type || converted.type || w.widget_type || w.type)) || converted.widget_type || w.widget_type || w.type || 'text';
            w = Object.assign({}, w, { props: converted.props || w.props || {} });
            return {
                id: w.id || ('lbl-el-' + idx),
                type,
                x: (Number(w.x) || 0) / 100 * cw,
                y: (Number(w.y) || 0) / 100 * ch,
                width: (Number(w.w != null ? w.w : w.width) || 10) / 100 * cw,
                height: (Number(w.h != null ? w.h : w.height) || 10) / 100 * ch,
                z: w.z != null ? Number(w.z) : idx,
                props: Object.assign({}, w.props || {}),
                repeat: { mode: 'none', count: 1, gap_x: 0, gap_y: 10 },
            };
        });
    },

    _labelElementsToWidgets(elements, canvas) {
        const cw = Math.max(1, Number(canvas && canvas.width) || 306);
        const ch = Math.max(1, Number(canvas && canvas.height) || 991);
        return (elements || []).map((el) => ({
            id: el.id,
            widget_type: el.type,
            x: (Number(el.x) || 0) / cw * 100,
            y: (Number(el.y) || 0) / ch * 100,
            w: (Number(el.width) || 0) / cw * 100,
            h: (Number(el.height) || 0) / ch * 100,
            z: Number(el.z) || 0,
            props: Object.assign({}, el.props || {}),
        }));
    },

    collectLabelVisualWidgets() {
        const canvas = this._normalTemplateCanvasSize();
        return this._labelElementsToWidgets(this._tplElements || [], canvas);
    },

    _labelCodeInspectorHtml(el, props, esc) {
        const symbology = props.symbology || (el.type === 'barcode' ? 'code128' : 'qr');
        const logoOk = ['qr', 'aztec', 'datamatrix'].indexOf(symbology) >= 0;
        const mono = this._labelMonoPreview();
        const colorClass = mono ? ' tpl-mono-color' : '';
        const payload = window.ElementRegistry ? ElementRegistry.displayText(props) : (props.text || props.content || '');
        const err = window.ScreentraCodeDraw ? ScreentraCodeDraw.validateProps(props, payload, el.type, { monochrome: mono }) : '';
        const invert = window.ScreentraCodeDraw && ScreentraCodeDraw.invertedWarning(props, el.type, { monochrome: mono });
        const ecc = props.logo_url && symbology === 'qr' ? 'H' : (props.ecc || 'M');
        return `
                  <div class="tpl-element-row full"><label>Code type<select id="insp-symbology" data-tpl-prop="symbology"><option value="qr">QR</option><option value="datamatrix">Data Matrix</option><option value="aztec">Aztec</option><option value="pdf417">PDF417</option><option value="code128">Code 128</option><option value="code39">Code 39</option><option value="ean13">EAN-13</option><option value="upca">UPC-A</option><option value="itf14">ITF-14</option></select></label></div>
                  <div class="tpl-element-row"><label>Color<input type="color" id="insp-color" class="${colorClass.trim()}" data-tpl-prop="color" value="${esc(props.color||'#000000')}"></label><label>Background<input type="color" id="insp-bg" class="${colorClass.trim()}" data-tpl-prop="background" value="${esc(props.background||'#ffffff')}" ${props.transparent_bg ? 'disabled' : ''}></label></div>
                  ${mono ? '<div class="tpl-field-help" data-label-mono-note>This label prints in black and white</div>' : ''}
                  <div class="tpl-element-row full"><label><input type="checkbox" id="insp-trans" data-tpl-prop="transparent_bg" ${props.transparent_bg ? 'checked' : ''}> Transparent background</label></div>
                  ${symbology === 'qr' ? `<div class="tpl-element-row full"><label>Error correction<select id="insp-ecc" data-tpl-prop="ecc"><option value="L">L</option><option value="M">M</option><option value="Q">Q</option><option value="H">H</option></select></label></div>` : ''}
                  <div class="tpl-element-row full"><label><input type="checkbox" id="insp-quiet" data-tpl-prop="quiet_zone" ${props.quiet_zone !== false ? 'checked' : ''}> Quiet zone</label></div>
                  <div class="tpl-element-row full"><label>Quiet zone size<input type="number" min="0" max="16" id="insp-quiet-size" data-tpl-prop="quiet_zone_size" value="${props.quiet_zone_size == null ? 4 : Number(props.quiet_zone_size)}"></label></div>
                  ${logoOk ? `<div class="tpl-element-row full"><label>Center logo<input type="text" id="insp-logo" data-tpl-prop="logo_url" value="${esc(props.logo_url||'')}" placeholder="/uploads/images/logo.png"></label><button type="button" class="btn btn-secondary btn-sm" data-action="browse-code-logo">Choose</button></div>
                  ${props.logo_url ? `<div class="tpl-element-row full"><label>Logo size<input type="number" min="0.08" max="0.22" step="0.01" id="insp-logo-size" data-tpl-prop="logo_size" value="${Number(props.logo_size)||0.18}"></label></div>` : ''}` : ''}
                  ${err ? `<p class="tpl-field-help" data-code-error style="color:#b91c1c;">${esc(err)}</p>` : ''}
                  ${invert ? '<p class="tpl-field-help" style="color:#b45309;">Light-on-dark QR can fail on some scanners.</p>' : ''}
        `;
    },

    _fitLabelCanvasScale(canvasSize) {
        const stage = document.getElementById('tpl-preview');
        const cw = Math.max(1, Number(canvasSize && canvasSize.width) || 306);
        const stageW = Math.max(120, (stage && stage.clientWidth) || 640);
        const scale = Math.min(2, Math.max(0.4, Math.min(520 / cw, Math.max(240, stageW - 16) / cw)));
        this._tplDotScale = scale;
        return scale;
    },

    _clampLabelElement(el) {
        if (!el || !this._tplIsLabelMode()) return el;
        const canvas = this._normalTemplateCanvasSize();
        const minW = 4;
        const minH = 4;
        el.width = Math.max(minW, Math.min(canvas.width, Number(el.width) || minW));
        el.height = Math.max(minH, Math.min(canvas.height, Number(el.height) || minH));
        el.x = Math.max(0, Math.min(canvas.width - el.width, Number(el.x) || 0));
        el.y = Math.max(0, Math.min(canvas.height - el.height, Number(el.y) || 0));
        return el;
    },

    _labelElementOutside(el) {
        if (!el) return false;
        const canvas = this._normalTemplateCanvasSize();
        return (Number(el.x) || 0) < -0.01
            || (Number(el.y) || 0) < -0.01
            || (Number(el.x) || 0) + (Number(el.width) || 0) > canvas.width + 0.01
            || (Number(el.y) || 0) + (Number(el.height) || 0) > canvas.height + 0.01;
    },

    openLabelVisualEditor(doc) {
        const canvas = {
            width: Math.max(1, Number(doc && doc.canvas && doc.canvas.width) || 306),
            height: Math.max(1, Number(doc && doc.canvas && doc.canvas.height) || 991),
        };
        this._tplLockedCanvas = canvas;
        this._tplVisualMode = 'label';
        if (doc && Object.prototype.hasOwnProperty.call(doc, 'snapToSafeArea')) {
            this._tplSnapToSafeArea = doc.snapToSafeArea !== false;
        } else if (this._tplSnapToSafeArea == null) {
            this._tplSnapToSafeArea = true;
        }
        this._tplSnapGrid = Object.assign({ enabled: true, visible: true, size: 10, snap_size: 10 }, (doc && doc.snapGrid) || this._tplSnapGrid || {});
        this._tplCanvasSize = { width: canvas.width, height: canvas.height };
        this._tplElements = this._labelWidgetsToElements((doc && doc.widgets) || [], canvas);
        this._tplElements.forEach((el) => this._clampLabelElement(el));
        this._normalizeTemplateElementLayers();
        this._tplSelectedElementId = this._tplElements[0] ? this._tplElements[0].id : null;
        this._setTemplateVisualMode('label');
        this._showTemplateEditorForm();
        const nameEl = document.getElementById('tpl-name');
        if (nameEl && doc && doc.name != null) nameEl.value = doc.name;
        this._fitLabelCanvasScale(canvas);
        this._renderTemplateCanvas();
        this._renderTemplateElementProps();
        this._renderTemplateSnapGridProps();
        this._wireTemplateVisualBuilder();
    },

    _wireTemplatePropertySections() {
        document.querySelectorAll('#tpl-page-block-editor .tpl-prop-section').forEach(section => {
            if (section.dataset.tplCollapseWired) return;
            section.dataset.tplCollapseWired = '1';
            section.addEventListener('toggle', () => {
                if (this._tplInspectorRestoring) return;
                if (!section.open) return;
                document.querySelectorAll('#tpl-page-block-editor .tpl-prop-section[open]').forEach(other => {
                    if (other !== section) other.open = false;
                });
            });
        });
    },

    _wireTemplatePageControls() {
        if (this._tplPageWired) return;
        this._tplPageWired = true;

        // Sidebar search/filter
        const search = document.getElementById('tpl-page-search');
        if (search) {
            search.oninput = () => {
                this._tplSidebarSearch = search.value.toLowerCase();
                this._renderTemplateSidebar();
            };
        }
        const filter = document.getElementById('tpl-page-filter');
        if (filter) {
            filter.onchange = () => {
                this._tplSidebarFilterType = filter.value;
                this._renderTemplateSidebar();
            };
        }

        // Page header buttons
        const newBtn = document.getElementById('btn-new-template-page');
        if (newBtn) {
            newBtn.onclick = () => this.openTemplateEditor(null);
        }
        const resetBtn = document.getElementById('btn-reset-default-templates');
        if (resetBtn) {
            resetBtn.onclick = async () => {
                if (!confirm('This will DELETE any default templates (those whose ID starts with "default-") and re-create them from the bundled defaults. User-created templates will be preserved.\n\nContinue?')) return;
                try {
                    const result = await API.resetDefaultWidgetPresets();
                    alert('✓ ' + (result.message || 'Default templates reset'));
                    this._tplSidebarCache = null;
                    await this._renderTemplateSidebar();
                    if (window.TemplatesPage && TemplatesPage.refreshList) await TemplatesPage.refreshList();
                } catch (err) { alert('Reset failed: ' + err.message); }
            };
        }
        const importBtn = document.getElementById('btn-import-template');
        const importInput = document.getElementById('import-template-file');
        if (importBtn && importInput) {
            importBtn.onclick = () => importInput.click();
            importInput.onchange = async () => {
                if (!importInput.files || !importInput.files[0]) return;
                try {
                    const file = importInput.files[0];
                    const MAX_TEMPLATE_IMPORT_BYTES = 1 * 1024 * 1024;
                    if (file.size > MAX_TEMPLATE_IMPORT_BYTES) {
                        throw new Error('Template import is too large');
                    }
                    const text = await file.text();
                    await API.importWidgetPreset(text);
                    importInput.value = '';
                    this._tplSidebarCache = null;
                    await this._renderTemplateSidebar();
                } catch (err) { alert('Import failed: ' + err.message); }
            };
        }

        // Editor header buttons
        const saveBtn = document.getElementById('tpl-page-save');
        if (saveBtn) saveBtn.onclick = () => this.saveCurrentTemplate();
        const dlBtn = document.getElementById('tpl-page-download');
        if (dlBtn) dlBtn.onclick = () => {
            if (this.currentTemplateId) this.downloadTemplate(this.currentTemplateId);
            else alert('Save the template first to download it.');
        };
        const delBtn = document.getElementById('tpl-page-delete');
        if (delBtn) {
            delBtn.style.position = 'relative';
            delBtn.onclick = () => {
                if (this._tplIsLabelMode() && window.TemplatesPage && TemplatesPage.deleteCurrent) {
                    TemplatesPage.deleteCurrent();
                    return;
                }
                const box = document.getElementById('tpl-delete-confirm');
                if (!box) return;
                if (box.style.display === 'flex') { box.style.display = 'none'; return; }
                box.style.display = 'flex';
                const rect = delBtn.getBoundingClientRect();
                const gap = 6;
                const width = box.offsetWidth || 220;
                const height = box.offsetHeight || 90;
                const left = Math.max(8, Math.min(rect.left, window.innerWidth - width - 8));
                const below = rect.bottom + gap;
                const top = below + height <= window.innerHeight - 8
                    ? below
                    : Math.max(8, rect.top - height - gap);
                box.style.left = left + 'px';
                box.style.top = top + 'px';
            };
            const confirmBtn = document.getElementById('btn-tpl-confirm-delete');
            if (confirmBtn) {
                confirmBtn.onclick = async () => {
                    if (!this.currentTemplateId) return;
                    const box = document.getElementById('tpl-delete-confirm');
                    if (box) box.style.display = 'none';
                    try {
                        await API.deleteWidgetPreset(this.currentTemplateId);
                        this.currentTemplateId = null;
                        this.currentTemplateAssets = [];
                        this.removedTemplateAssetIds = [];
                        this._tplSidebarCache = null;
                        await this._renderTemplateSidebar();
                        this._showEmptyTemplateEditor();
                    } catch (err) { alert('Delete failed: ' + err.message); }
                };
            }
            const cancelBtn = document.getElementById('btn-tpl-cancel-delete');
            if (cancelBtn) {
                cancelBtn.onclick = () => {
                    const box = document.getElementById('tpl-delete-confirm');
                    if (box) box.style.display = 'none';
                };
            }
        };

        // Form inputs (idempotent via dataset.wired)
        this._wireTemplateFormInputs();
        // Visual drag/drop template builder
        this._wireTemplateVisualBuilder();
        // Icon upload
        this._wireIconUpload();
        // Raw JSON controls
        const copyBtn = document.getElementById('tpl-raw-copy');
        if (copyBtn) {
            copyBtn.onclick = () => {
                const raw = document.getElementById('tpl-raw-props');
                if (raw) {
                    raw.select();
                    document.execCommand('copy');
                    const orig = copyBtn.textContent;
                    copyBtn.textContent = '✓ Copied';
                    setTimeout(() => { copyBtn.textContent = orig; }, 1200);
                }
            };
        }
        const formatBtn = document.getElementById('tpl-raw-format');
        if (formatBtn) {
            formatBtn.onclick = () => this._updateRawPropsView();
        }
    
        // ── Element / Builder tab switching ──
        const elemTab  = document.querySelector('[data-tpl-tab="element"]');
        const buildTab = document.querySelector('[data-tpl-tab="template"]');
        const elemSecs = document.getElementById('tpl-element-sections');
        const buildSecs = document.getElementById('tpl-builder-sections');

        function switchToBuilderTab() {
            if (elemTab)  { elemTab.classList.remove('active');  }
            if (buildTab) { buildTab.classList.add('active'); }
            if (elemSecs) elemSecs.style.display = 'none';
            if (buildSecs) buildSecs.style.display = '';
        }
        function switchToElementTab() {
            if (buildTab) { buildTab.classList.remove('active'); }
            if (elemTab)  { elemTab.classList.add('active');  }
            if (buildSecs) buildSecs.style.display = 'none';
            if (elemSecs) elemSecs.style.display = '';
        }
        // Expose globally so _renderTemplateElementProps can call them
        window.switchToElementTab = switchToElementTab;
        window.switchToBuilderTab = switchToBuilderTab;

        if (elemTab)  elemTab.addEventListener('click',  switchToElementTab);
        if (buildTab) buildTab.addEventListener('click', switchToBuilderTab);

        // Initial state: Builder tab active, element sections hidden
        switchToBuilderTab();
},

    _wireIconUpload() {
        const input = document.getElementById('tpl-icon-upload');
        const btn = document.getElementById('tpl-icon-upload-btn');
        const status = document.getElementById('tpl-icon-upload-status');
        if (!input || !btn || input.dataset.wired) return;
        input.dataset.wired = '1';
        btn.onclick = () => input.click();
        input.addEventListener('change', async () => {
            const file = input.files && input.files[0];
            if (!file) return;
            const el = this._selectedTemplateElement();
            if (!el || el.type !== 'variable_icon' || el.props.variable_source !== 'weather') {
                alert('Select a weather variable icon element first, then upload a custom icon for it.');
                input.value = '';
                return;
            }
            const code = el.props.variable_key || '0';
            status.textContent = ' Uploading…';
            try {
                // Step 1: upload the image file
                const fileForm = new FormData();
                fileForm.append('file', file);
                const fileRes = await fetch('/api/files/icons', { method: 'PUT', body: fileForm });
                if (!fileRes.ok) { const txt = await readAppTextBounded(fileRes, 64 * 1024); throw new Error(txt || 'Upload failed'); }
                const fileEntry = await readAppJsonBounded(fileRes);
                // Step 2: register as a weather_icon asset on the preset
                const isNightUpload = String(code).endsWith('_night');
                const uploadKind = isNightUpload ? 'weather_icon_night' : 'weather_icon';
                const uploadKey = isNightUpload ? code : code;
                const assetRes = await fetch(`/api/widget-presets/${this.currentTemplateId}/assets`, {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ kind: uploadKind, key: uploadKey, url: fileEntry.url }),
                });
                if (!assetRes.ok) { const txt = await readAppTextBounded(assetRes, 64 * 1024); throw new Error(txt || 'Asset registration failed'); }
                const uploaded = await readAppJsonBounded(assetRes);
                // Add or replace the weather_icon asset
                // Add or replace both day and night variants
                this.currentTemplateAssets = (this.currentTemplateAssets || []).filter(a => !(a.kind === uploadKind && a.key === uploadKey));
                this.currentTemplateAssets.push({ kind: uploadKind, key: uploadKey, url: uploaded.url, preset_id: this.currentTemplateId || '' });
                status.textContent = ' ✓';
                setTimeout(() => { if (status) status.textContent = ''; }, 2000);
                this._renderTemplateCanvas();
            } catch (err) {
                status.textContent = ' ✗';
                alert('Upload failed: ' + err.message);
                setTimeout(() => { if (status) status.textContent = ''; }, 3000);
            }
            input.value = '';
        });
    },

    _wireTemplateFormInputs() {
        // The schema-driven editor wires its own listeners. We only need to:
        // 1. Wire the template name input
        // 2. Wire the widget-type selector (re-renders schema on change)
        // 3. Wire the raw JSON blur to sync back into the form
        const nameEl = document.getElementById('tpl-name');
        if (nameEl && !nameEl.dataset.wired) {
            nameEl.dataset.wired = '1';
            nameEl.addEventListener('input', () => {
                const lbl = document.getElementById('tpl-page-name-display');
                if (lbl) lbl.textContent = nameEl.value || '(unnamed)';
            });
        }
        const typeEl = document.getElementById('tpl-widget-type');
        if (typeEl && !typeEl.dataset.wired) {
            typeEl.dataset.wired = '1';
            typeEl.addEventListener('change', () => {
                this._loadSchemaForm(typeEl.value);
            });
        }
        // Raw JSON syncs back to the form on blur
        const rawEl = document.getElementById('tpl-raw-props');
        if (rawEl && !rawEl.dataset.blurWired) {
            rawEl.dataset.blurWired = '1';
            rawEl.addEventListener('blur', () => {
                try {
                    const newProps = JSON.parse(rawEl.value || '{}');
                    this._tplElements = Array.isArray(newProps.template_elements) ? newProps.template_elements : [];
                    delete newProps.template_elements;
                    this._tplSelectedElementId = this._tplElements[0]?.id || null;
                    const typeEl = document.getElementById('tpl-widget-type');
                    this._loadSchemaForm(typeEl ? typeEl.value : 'text', newProps);
                    this._renderTemplateCanvas();
                    this._renderTemplateElementProps();
                    this._updateRawPropsView();
                    this.updateTemplatePreview();
                } catch (e) {
                    alert('Invalid JSON: ' + e.message);
                }
            });
        }
    },

    // Render the schema-driven form for a widget type. If currentProps is
    // provided, pre-fills the fields.
    _loadSchemaForm(widgetType, currentProps) {
        const schema = window.getWidgetSchema(widgetType);
        const container = document.getElementById('wtfk-form');
        if (!container) return;
        // Load extras from props
        const extras = window.WidgetTemplateEditor.loadExtrasFromProps(schema, currentProps || {});
        // Render the schema form
        window.WidgetTemplateEditor.renderForm(container, schema, currentProps || {}, (key, val, props) => {
            // After any change, update the raw JSON view and preview
            this._updateRawPropsView();
            this.updateTemplatePreview();
            // Also update extras (in case a watchIf change affected them)
            const newExtras = window.WidgetTemplateEditor.loadExtrasFromProps(schema, props);
            // Preserve any custom row keys the user added
            const existingKeys = new Set(extras.map(e => e.key));
            for (const e of newExtras) {
                if (!existingKeys.has(e.key)) extras.push(e);
            }
        });
        // Store extras for later collection
        this._wtfCurrentExtras = extras;
        // Render the extras section
        const extrasContainer = document.getElementById('wtfk-extras');
        if (extrasContainer) {
            window.WidgetTemplateEditor.renderExtras(extrasContainer, schema, extras);
        }
        // Show/hide the weather icons section based on widget type
        const iconsSection = document.getElementById('wtfk-weather-icons-section');
        if (iconsSection) {
            iconsSection.style.display = (widgetType === 'weather') ? 'block' : 'none';
        }
    },

    async openTemplateEditor(presetId) {
        this._tplLockedCanvas = null;
        this._setTemplateVisualMode('widget');
        const labelTools = document.getElementById('templates-label-tools');
        if (labelTools) labelTools.hidden = true;
        const rulers = document.getElementById('templates-rulers');
        if (rulers && rulers.parentElement && rulers.parentElement.id === 'tpl-page-form') rulers.textContent = '';
        this.currentTemplateId = presetId;
        this.currentTemplateAssets = [];
        if (presetId) {
            try {
                const preset = await API.getWidgetPreset(presetId);
                this.fillTemplateForm(preset);
                this.currentTemplateAssets = preset.assets || [];
                this.removedTemplateAssetIds = [];
            } catch (err) { alert('Failed to load template: ' + err.message); return; }
        } else {
            this.fillTemplateForm({ name: '', widget_type: 'weather', props_json: '{}', assets: [] });
            this.currentTemplateAssets = [];
        }
        // Update the name display
        const nameIn = document.getElementById('tpl-name');
        const nameLbl = document.getElementById('tpl-page-name-display');
        if (nameLbl) nameLbl.textContent = (nameIn && nameIn.value) || '(unnamed)';
        // Show the form, hide the empty state
        this._showTemplateEditorForm();
        // Update the raw JSON view
        this._updateRawPropsView();
        // Render the live widget preview
        this.updateTemplatePreview();
        // Render weather icons / assets
        this._renderAssetsGrid();
        this._renderTemplateSnapGridProps();
        // Show/hide assets section
        const wtEl = document.getElementById('tpl-widget-type');
        if (wtEl) { const sec = document.getElementById('tpl-assets-section'); if (sec) sec.style.display = (wtEl.value === 'weather') ? 'block' : 'none'; }
        // Re-render the sidebar to highlight the active template
        this._renderTemplateSidebar();
        if (window.TemplatesPage && TemplatesPage.mountWidgetCanvas) TemplatesPage.mountWidgetCanvas();
        if (window.TemplatesPage && TemplatesPage.refreshList) TemplatesPage.refreshList();
    },

    async _renderTemplateSidebar() {
        const list = document.getElementById('tpl-page-list');
        if (!list) return;
        const now = Date.now();
        if (!this._tplSidebarCache || (now - this._tplSidebarCacheAt) > 5000) {
            try {
                this._tplSidebarCache = await API.listWidgetPresets();
                this._tplSidebarCacheAt = now;
            } catch (e) {
                list.innerHTML = '<p style="color:#e74c3c; padding:0.5rem; font-size:0.85rem;">Failed to load templates</p>';
                return;
            }
        }
        let templates = this._tplSidebarCache;
        if (this._tplSidebarFilterType) {
            templates = templates.filter(t => t.widget_type === this._tplSidebarFilterType);
        }
        if (this._tplSidebarSearch) {
            const q = this._tplSidebarSearch;
            templates = templates.filter(t => t.name.toLowerCase().includes(q) || t.widget_type.toLowerCase().includes(q));
        }
        if (templates.length === 0) {
            list.innerHTML = '<p style="color:#888; padding:0.5rem; font-size:0.85rem;">No templates match.</p>';
            return;
        }
        // Sort: defaults first, then by name
        templates.sort((a, b) => {
            const ad = a.id.startsWith('default-') ? 0 : 1;
            const bd = b.id.startsWith('default-') ? 0 : 1;
            if (ad !== bd) return ad - bd;
            return a.name.localeCompare(b.name);
        });
        list.innerHTML = templates.map(t => {
            const isDefault = t.id.startsWith('default-');
            const isSelected = t.id === this.currentTemplateId;
            return `
                <div class="tpl-sidebar-item" data-id="${this.escapeHtml(t.id)}" style="
                    padding:0.5rem 0.6rem;
                    margin-bottom:0.3rem;
                    border-radius:5px;
                    cursor:pointer;
                    background:${isSelected ? 'var(--accent,#4a90d9)' : 'rgba(255,255,255,0.05)'};
                    border:1px solid ${isSelected ? 'var(--accent,#4a90d9)' : 'transparent'};
                    color:${isSelected ? '#fff' : 'inherit'};
                ">
                    <div style="display:flex; align-items:center; gap:0.4rem;">
                        <span style="font-size:1.1rem;">${this.widgetTypeIcon(t.widget_type)}</span>
                        <div style="flex:1; min-width:0;">
                            <div style="font-size:0.85rem; font-weight:${isSelected ? 'bold' : 'normal'}; white-space:nowrap; overflow:hidden; text-overflow:ellipsis;">${this.escapeHtml(t.name)}</div>
                            <div style="font-size:0.7rem; color:${isSelected ? 'rgba(255,255,255,0.85)' : '#888'};">${this.escapeHtml(this.widgetTemplateTypeLabel(t))}${isDefault ? ' • DEFAULT' : ''}</div>
                        </div>
                    </div>
                </div>`;
        }).join('');
        // Wire click handlers
        list.querySelectorAll('.tpl-sidebar-item').forEach(el => {
            el.onclick = () => {
                const id = el.dataset.id;
                if (id !== this.currentTemplateId) {
                    this.openTemplateEditor(id);
                }
            };
        });
    },

    _updateRawPropsView() {
        const raw = document.getElementById('tpl-raw-props');
        if (raw) raw.value = JSON.stringify(this.collectTemplateProps() || {}, null, 2);
    },

    fillTemplateForm(preset) {
        const props = (() => { try { return JSON.parse(preset.props_json || '{}'); } catch (e) { return {}; } })();
        this._tplElements = Array.isArray(props.template_elements) ? props.template_elements : [];
        if (window.ElementRegistry && ElementRegistry.convertLegacyWidgets) {
            this._tplElements = this._tplElements.map((el) => {
                const converted = ElementRegistry.convertLegacyWidgets([{ widget_type: el.type, type: el.type, props: el.props || {} }])[0];
                return Object.assign({}, el, { type: converted.widget_type || converted.type || el.type, props: converted.props || el.props });
            });
        } else if (window.ElementRegistry && ElementRegistry.convertCodeWidgets) {
            this._tplElements = this._tplElements.map((el) => {
                const converted = ElementRegistry.convertCodeWidget({ widget_type: el.type, type: el.type, props: el.props || {} });
                return Object.assign({}, el, { type: converted.widget_type || el.type, props: converted.props || el.props });
            });
        }
        delete props.template_elements;
        this._tplSnapGrid = Object.assign({ enabled: true, visible: true, size: 10, snap_size: 10 }, props.snap_grid || {});
        delete props.snap_grid;
        this._tplCanvasSize = this._normalTemplateCanvasSize(props);
        delete props.template_width;
        delete props.template_height;
        this._normalizeTemplateElementLayers();
        this._tplSelectedElementId = this._tplElements[0]?.id || null;
        // Set the top-level name and widget type
        const nameEl = document.getElementById('tpl-name');
        const typeEl = document.getElementById('tpl-widget-type');
        if (nameEl) nameEl.value = preset.name || '';
        const editorType = this.templateEditorTypeValue(preset);
        if (typeEl) typeEl.value = editorType;
        // Render the schema-driven form with the current props
        this._loadSchemaForm(editorType, props);
        this._renderTemplateCanvas();
        this._renderTemplateElementProps();
        this._renderTemplateCanvasSizeProps();
        this._renderTemplateSnapGridProps();
    },

    collectTemplateProps() {
        const typeEl = document.getElementById('tpl-widget-type');
        const widgetType = typeEl ? typeEl.value : 'text';
        const schema = window.getWidgetSchema(widgetType);
        const container = document.getElementById('wtfk-form');
        if (!container || !schema) return null;
        // Collect from the schema-driven form
        const props = window.WidgetTemplateEditor.collectProps(container, schema);
        // Merge extras
        window.WidgetTemplateEditor.collectExtrasIntoProps(props, this._wtfCurrentExtras || []);
        delete props.template_elements;
        delete props.snap_grid;
        delete props.template_width;
        delete props.template_height;
        const canvasSize = this._normalTemplateCanvasSize();
        props.template_width = canvasSize.width;
        props.template_height = canvasSize.height;
        props.snap_grid = this._normalTemplateSnapGrid();
        if (Array.isArray(this._tplElements) && this._tplElements.length) {
            props.template_elements = this._tplElements.map(e => ({
                id: e.id,
                type: e.type,
                x: Number(e.x) || 0,
                y: Number(e.y) || 0,
                width: Number(e.width) || 120,
                height: Number(e.height) || 80,
                z: Number(e.z) || 0,
                props: (() => { const p = Object.assign({}, e.props || {}); delete p.calendar_variable; return p; })(),
                repeat: e.repeat || { mode: 'none', count: 1, gap_x: 0, gap_y: 10 },
            }));
        }
        // Also include current weather icon overrides
        if (widgetType === 'weather') {
            const icons = {};
            this.currentTemplateAssets.forEach(a => {
                if (a.kind === 'weather_icon' && a.url) icons[a.key] = a.url;
                if (a.kind === 'weather_icon_night' && a.url) icons[a.key] = a.url;
            });
            if (Object.keys(icons).length) props.custom_icons = icons;
        }
        return props;
    },

    async saveCurrentTemplate() {
        if (this._tplIsLabelMode() && window.TemplatesPage && TemplatesPage.saveCurrentSafe) {
            const nameEl = document.getElementById('templates-doc-name');
            const tplName = document.getElementById('tpl-name');
            if (nameEl && tplName) nameEl.value = tplName.value;
            return TemplatesPage.saveCurrentSafe();
        }
        const name = document.getElementById('tpl-name').value.trim();
        const editorType = document.getElementById('tpl-widget-type').value;
        const widget_type = editorType === 'webpage-rss' ? 'webpage' : editorType;
        const props = this.collectTemplateProps();
        if (!props) return;
        if (editorType === 'webpage-rss') props.web_type = 'rss';
        if (!name) { alert('Please enter a template name.'); return; }
        const data = { name, widget_type, props };
        try {
            if (this.currentTemplateId) {
                await API.updateWidgetPreset(this.currentTemplateId, data);
            } else {
                const created = await API.createWidgetPreset(data);
                this.currentTemplateId = created.id;
            }
            // Reconcile weather icon assets: delete cleared rows, then upsert current local uploads.
            if (widget_type === 'weather') {
                for (const assetId of (this.removedTemplateAssetIds || [])) {
                    await API.removeWidgetPresetAsset(this.currentTemplateId, assetId);
                }
                this.removedTemplateAssetIds = [];
                const nextAssets = [];
                for (const asset of this.currentTemplateAssets) {
                    if (asset.url && this._isLocalWeatherIconUrl(asset.url)) {
                        const saved = await API.addWidgetPresetAsset(this.currentTemplateId, asset.kind, asset.key, asset.url);
                        nextAssets.push(saved || asset);
                    }
                }
                this.currentTemplateAssets = nextAssets;
            }
            this._notifyTemplateChanged();
            // Re-render the sidebar to show the updated template
            this._tplSidebarCache = null;
            this._renderTemplateSidebar();
            // Show a brief success message
            const saveBtn = document.getElementById('tpl-page-save');
            if (saveBtn) {
                const orig = saveBtn.textContent;
                saveBtn.textContent = '✓ Saved';
                setTimeout(() => { saveBtn.textContent = orig; }, 1500);
            }
        } catch (err) { alert('Save failed: ' + err.message); }
    },

    _normalTemplateCanvasSize(props) {
        if (this._tplIsLabelMode() && this._tplLockedCanvas) {
            return {
                width: Math.max(1, Math.round(Number(this._tplLockedCanvas.width) || 306)),
                height: Math.max(1, Math.round(Number(this._tplLockedCanvas.height) || 991)),
            };
        }
        const src = props || this._tplCanvasSize || {};
        const width = Math.max(80, Math.min(4000, Number(src.template_width ?? src.width ?? 760) || 760));
        const height = Math.max(60, Math.min(4000, Number(src.template_height ?? src.height ?? 428) || 428));
        return { width: Math.round(width), height: Math.round(height) };
    },

    _setTemplateCanvasSize(width, height) {
        if (this._tplIsLabelMode()) return;
        this._tplCanvasSize = this._normalTemplateCanvasSize({ width, height });
        this._renderTemplateCanvas();
        this._updateRawPropsView();
    },

    _renderTemplateCanvasSizeProps() {
        const box = document.getElementById('tpl-canvas-size-props');
        if (!box) return;
        const c = this._normalTemplateCanvasSize();
        this._tplCanvasSize = c;
        box.innerHTML = `
          <div class="tpl-element-row"><label>Canvas Width<input type="number" min="80" max="4000" step="1" data-tpl-canvas="width" value="${Number(c.width)||760}"></label><label>Canvas Height<input type="number" min="60" max="4000" step="1" data-tpl-canvas="height" value="${Number(c.height)||428}"></label></div>
          <div class="tpl-field-help">Minimum canvas size: 80 × 60 px. You can also drag the bottom-right corner of the canvas preview to resize it.</div>`;
        box.querySelectorAll('[data-tpl-canvas]').forEach(input => input.oninput = () => {
            const current = this._normalTemplateCanvasSize();
            const key = input.dataset.tplCanvas;
            const next = Object.assign({}, current, { [key]: Number(input.value) || current[key] });
            this._setTemplateCanvasSize(next.width, next.height);
        });
    },

    _normalTemplateSnapGrid() {
        const g = this._tplSnapGrid || {};
        const size = Math.max(2, Math.min(100, Number(g.size || g.snap_size || 10) || 10));
        const snapSize = Math.max(1, Math.min(100, Number(g.snap_size || size) || size));
        return {
            enabled: g.enabled !== false,
            visible: g.visible !== false,
            size,
            snap_size: snapSize,
        };
    },

    _snapTemplateValue(value) {
        const g = this._normalTemplateSnapGrid();
        if (!g.enabled) return Math.round(Number(value) || 0);
        const step = Math.max(1, Number(g.snap_size) || Number(g.size) || 10);
        return Math.round((Number(value) || 0) / step) * step;
    },

    _renderTemplateSnapGridProps() {
        const box = document.getElementById('tpl-snap-grid-props');
        if (!box) return;
        const g = this._normalTemplateSnapGrid();
        this._tplSnapGrid = g;
        box.innerHTML = `
          <div class="tpl-element-row"><label>Snap to Grid<select data-tpl-snap="enabled"><option value="true">On</option><option value="false">Off</option></select></label><label>Show Grid<select data-tpl-snap="visible"><option value="true">On</option><option value="false">Off</option></select></label></div>
          <div class="tpl-element-row"><label>Grid Size<input type="number" min="2" max="100" data-tpl-snap="size" value="${Number(g.size)||10}"></label><label>Snap Size<input type="number" min="1" max="100" data-tpl-snap="snap_size" value="${Number(g.snap_size)||Number(g.size)||10}"></label></div>
          <div class="tpl-field-help">Grid Size controls the visible grid spacing. Snap Size controls the move/resize increment.</div>`;
        const enabled = box.querySelector('[data-tpl-snap="enabled"]'); if (enabled) enabled.value = String(g.enabled !== false);
        const visible = box.querySelector('[data-tpl-snap="visible"]'); if (visible) visible.value = String(g.visible !== false);
        box.querySelectorAll('[data-tpl-snap]').forEach(input => input.oninput = () => {
            const key = input.dataset.tplSnap;
            if (!this._tplSnapGrid) this._tplSnapGrid = this._normalTemplateSnapGrid();
            this._tplSnapGrid[key] = (key === 'enabled' || key === 'visible') ? input.value === 'true' : Number(input.value) || 10;
            this._tplSnapGrid = this._normalTemplateSnapGrid();
            this._renderTemplateCanvas();
            this._updateRawPropsView();
            this._renderTemplateSnapGridProps();
        });
    },

    _nextTemplateCalendarVariable() {
        const used = new Set((this._tplElements || []).map(e => e?.props?.calendar_variable).filter(Boolean));
        let idx = used.size + 1;
        while (used.has('calendar_' + idx)) idx += 1;
        return 'calendar_' + idx;
    },

    _nextTemplateElementZ() {
        const zs = (this._tplElements || []).map(e => Number(e.z) || 0);
        return zs.length ? Math.max(...zs) + 1 : 0;
    },

    _normalizeTemplateElementLayers() {
        if (!Array.isArray(this._tplElements)) return;
        this._tplElements.forEach((e, idx) => { if (e.z === undefined || e.z === null || e.z === '') e.z = idx; });
    },

    _setTemplateElementLayer(el, mode) {
        if (!el || !Array.isArray(this._tplElements)) return;
        this._normalizeTemplateElementLayers();
        const zs = this._tplElements.filter(e => e.id !== el.id).map(e => Number(e.z) || 0);
        if (mode === 'front') el.z = (zs.length ? Math.max(...zs) : 0) + 1;
        else if (mode === 'back') {
            const others = this._tplElements
                .filter(item => item.id !== el.id)
                .map((item, index) => ({ item, index }))
                .sort((a, b) => (Number(a.item.z) || 0) - (Number(b.item.z) || 0) || a.index - b.index);
            el.z = 0;
            others.forEach((entry, index) => { entry.item.z = index + 1; });
        }
        else if (mode === 'up') el.z = (Number(el.z) || 0) + 1;
        else if (mode === 'down') el.z = (Number(el.z) || 0) - 1;
        this._renderTemplateCanvas();
        this._renderTemplateElementProps();
        this._updateRawPropsView();
    },

    _templateElementDefaults(type, x = 24, y = 24) {
        x = this._snapTemplateValue(x); y = this._snapTemplateValue(y);
        const base = { id: 'tpl-el-' + Date.now() + '-' + Math.random().toString(16).slice(2), type, x, y, width: 180, height: 90, z: this._nextTemplateElementZ(), props: {}, repeat: { mode: 'none', count: 1, gap_x: 0, gap_y: 10 } };
        if (this._tplIsLabelMode()) {
            const defaults = window.ElementRegistry ? ElementRegistry.defaultProps(type, 'label') : {};
            const canvas = this._normalTemplateCanvasSize();
            const isCode = type === 'code' || type === 'qr' || type === 'barcode';
            base.width = isCode ? Math.round(canvas.width * 0.28) : Math.round(canvas.width * 0.7);
            const lineLike = type === 'line' || type === 'divider' || type === 'rule' || type === 'separator';
            if (lineLike) {
                base.type = 'rectangle';
                defaults.shape_mode = 'line';
                defaults.shape = 'line';
                defaults.line_orientation = defaults.line_orientation || 'horizontal';
                defaults.line_thickness = defaults.line_thickness == null ? 3 : defaults.line_thickness;
            }
            base.height = lineLike ? 8 : (isCode ? Math.round(canvas.width * 0.28) : 36);
            base.props = Object.assign({
                text: type === 'text' ? 'Text' : (defaults.text || ''),
                font_size: type === 'datetime' ? 19 : 21,
                align: 'left',
                source: 'static',
                color: '#000000',
                bold: true,
                autofit: true,
            }, defaults);
            if (type === 'datetime' && !base.props.text) base.props.text = '';
            this._clampLabelElement(base);
            if (isCode) this._fitCodeElement(base, true);
            return base;
        }
        if (type === 'text') { base.width = 220; base.height = 72; base.props = { text: 'Text box', color: '#ffffff', font_size: 24, align: 'center' }; }
        if (type === 'variable_text') { base.width = 210; base.height = 72; base.props = { label: 'Date Text', variable_source: 'date', variable_key: 'full_date', display_mode: 'text', default_text: 'Monday, Jan 1', day_offset: 0, weather_day_offset: 0, color: '#ffffff', font_size: 24, align: 'center' }; }
        if (type === 'variable_icon') { base.width = 120; base.height = 100; base.props = { label: 'Weather Icon', variable_source: 'weather', variable_key: 'weather_icon', display_mode: 'weather_icon', default_text: '🌤️', icon_style: 'custom_icons', weather_day_offset: 0, weather_icon_mode: 'default', weather_icon_alerts: false, color: '#ffffff', font_size: 26, align: 'center' }; }
        if (type === 'variable') { base.width = 120; base.height = 100; base.type = 'variable_icon'; base.props = { label: 'Weather Icon', variable_source: 'weather', variable_key: 'weather_icon', display_mode: 'weather_icon', default_text: '🌤️', icon_style: 'custom_icons', weather_day_offset: 0, weather_icon_mode: 'default', weather_icon_alerts: false, color: '#ffffff', font_size: 26, align: 'center' }; }
        if (type === 'date') { base.width = 210; base.height = 72; base.type = 'variable_text'; base.props = { label: 'Date Text', variable_source: 'date', variable_key: 'full_date', display_mode: 'text', default_text: 'Monday, Jan 1', day_offset: 0, weather_day_offset: 0, color: '#ffffff', font_size: 24, align: 'center' }; }
        if (type === 'image') { base.width = 160; base.height = 110; base.props = { url: '', alt: 'Image', fit: 'contain', radius: 0, radius_tl: 0, radius_tr: 0, radius_br: 0, radius_bl: 0 }; }
        if (type === 'rectangle') { base.width = 220; base.height = 120; base.props = { color: '#1e293b', opacity: 100, shape: 'rectangle', radius: 0, radius_tl: 0, radius_tr: 0, radius_br: 0, radius_bl: 0 }; }
        if (type === 'code' || type === 'qr' || type === 'barcode') { base.width = 140; base.height = 140; base.type = 'code'; base.props = { text: type === 'barcode' ? 'ABC-123' : 'SCREENTRA', source: 'static', symbology: type === 'barcode' ? 'code128' : 'qr', color: '#000000', background: '#ffffff', ecc: 'M' }; this._fitCodeElement(base, true); }
        return base;
    },

    _wireTemplateVisualBuilder() {
        const palette = document.getElementById('tpl-element-palette');
        const stage = document.getElementById('tpl-preview');
        if (!palette || !stage) return;
        palette.dataset.wired = '1';
        palette.querySelectorAll('[data-tpl-add]').forEach(btn => {
            btn.onclick = () => this._addTemplateElement(btn.dataset.tplAdd);
            if (btn.dataset.dragWired !== '1') {
                btn.dataset.dragWired = '1';
                btn.addEventListener('dragstart', (e) => e.dataTransfer.setData('text/plain', btn.dataset.tplAdd));
            }
        });
        if (stage.dataset.dropWired !== '1') {
            stage.dataset.dropWired = '1';
            stage.addEventListener('dragover', (e) => e.preventDefault());
            stage.addEventListener('drop', (e) => {
                e.preventDefault();
                const type = e.dataTransfer.getData('text/plain');
                if (!type) return;
                const canvas = stage.querySelector('.tpl-visual-canvas');
                const rect = (canvas || stage).getBoundingClientRect();
                const scale = this._tplCanvasScale();
                this._addTemplateElement(type, Math.max(0, this._snapTemplateValue((e.clientX - rect.left) / scale)), Math.max(0, this._snapTemplateValue((e.clientY - rect.top) / scale)));
            });
        }
    },

    _openTemplateElementsSection() {
        const section = document.getElementById('tpl-elements-section');
        if (section) section.open = true;
    },

    _addTemplateElement(type, x, y) {
        if (!Array.isArray(this._tplElements)) this._tplElements = [];
        if (this._tplIsLabelMode() && window.ElementRegistry && !ElementRegistry.isLabelSafe(type)) return;
        const el = this._templateElementDefaults(type, x ?? (30 + this._tplElements.length * 18), y ?? (30 + this._tplElements.length * 18));
        if (this._tplIsLabelMode()) this._clampLabelElement(el);
        this._tplElements.push(el);
        this._tplSelectedElementId = el.id;
        this._openTemplateElementsSection();
        this._renderTemplateCanvas();
        this._renderTemplateElementProps();
        this._updateRawPropsView();
    },

    _selectedTemplateElement() {
        return (this._tplElements || []).find(e => e.id === this._tplSelectedElementId) || null;
    },

    _templateElementHtml(el, repeatIndex = 0, ghost = false) {
        if (el.type === 'date') { el.type = 'variable_text'; if (!el.props.variable_source) el.props.variable_source = 'date'; if (!el.props.variable_key) el.props.variable_key = 'full_date'; }
        if (el.type === 'variable') { el.type = 'variable_icon'; if (!el.props.variable_source) el.props.variable_source = 'weather'; if (!el.props.variable_key) el.props.variable_key = 'weather_icon'; if (!el.props.display_mode) el.props.display_mode = 'weather_icon'; }
        const props = el.props || (el.props = {});
        const source = props.variable_source || (el.type === 'variable_icon' ? 'weather' : 'date');
        const key = props.variable_key || (el.type === 'variable_icon' ? 'weather_icon' : 'full_date');
        const mode = props.display_mode || (el.type === 'variable_icon' ? 'weather_icon' : 'text');
        const esc = (v) => this.escapeHtml(v == null ? '' : v);
        const weatherOffset = () => Math.max(0, Math.min(6, Number(props.day_offset ?? props.weather_day_offset) || 0));
        const sampleWeatherCodes = [2, 3, 61, 80, 95, 71, 1];
        const sampleHighs = [76, 72, 64, 66, 61, 41, 46];
        const sampleLows = [58, 56, 51, 50, 45, 28, 32];
        const samplePrecip = [20, 35, 70, 55, 85, 60, 10];
        const sampleAlerts = [['Tornado Warning'], ['Snow Squall Warning'], [], [], [], [], []];
        const sampleDescriptions = ['Partly cloudy', 'Overcast', 'Slight rain', 'Rain showers', 'Thunderstorm', 'Snow', 'Mainly clear'];
        const sampleMorningCodes = [45, null, null, null, null, null, null];
        const sampleMorningUntil = ['8:00 AM', '', '', '', '', '', ''];
        const defaultWeatherIcon = (code) => this.getWmoEmoji(Number(code));
        const assetForWeatherIcon = () => {
            const assets = this.currentTemplateAssets || [];
            const code = String(sampleWeatherCodes[weatherOffset()] ?? sampleWeatherCodes[0]);
            const preferred = assets.find(a => a.kind === 'weather_icon' && a.url && String(a.key) === code);
            return preferred?.url || '';
        };
        const dateText = () => {
            const d = new Date();
            d.setDate(d.getDate() + (Number(props.day_offset ?? props.weather_day_offset) || 0));
            if (key === 'day_name') return d.toLocaleDateString(undefined, {weekday:'long'});
            if (key === 'date_number') return String(d.getDate());
            if (key === 'month_day') return d.toLocaleDateString(undefined, {month:'short', day:'numeric'});
            return d.toLocaleDateString(undefined, {weekday:'long', month:'short', day:'numeric'});
        };
        const variableText = () => {
            // Source/key drive the function. Default Text is only a fallback placeholder.
            if (source === 'date') return dateText();
            if (source === 'calendar') {
                const index = Math.max(0, Math.min(29, Number(props.calendar_event_index ?? props.day_offset ?? props.weather_day_offset) || 0));
                const event = Array.isArray(props._calendar_events) ? props._calendar_events[index] : null;
                if (event) {
                    if (key === 'calendar_event_time') return event.time || '';
                    if (key === 'calendar_event_location') return event.location || '';
                    if (key === 'calendar_event_date') return event.date || '';
                    return event.summary || '';
                }
                return 'Loading calendar…';
            }
            if (source === 'weather') {
                const idx = weatherOffset();
                if (key === 'current_temp') return idx === 0 ? '72°F' : `${sampleHighs[idx]}°F`;
                if (key === 'high_temp') return `High ${sampleHighs[idx]}°F`;
                if (key === 'low_temp') return `Low ${sampleLows[idx]}°F`;
                if (key === 'weather_description') return sampleDescriptions[idx] || 'Weather';
                if (key === 'weather_alerts' || key === 'weather-alerts') return (sampleAlerts[idx] || []).join(' / ');
                if (key === 'morning_weather_condition') return sampleMorningCodes[idx] == null ? '' : (Number(sampleMorningCodes[idx]) === 45 ? 'Fog' : 'Morning weather');
                if (key === 'morning_weather_until') return sampleMorningUntil[idx] ? `until ${sampleMorningUntil[idx]}` : '';
                if (key === 'morning_weather_summary' || key === 'morning_weather') return sampleMorningUntil[idx] ? `Fog until ${sampleMorningUntil[idx]}` : '';
                if (key === 'precip_chance') return `${samplePrecip[idx]}%`;
                if (key === 'wind_speed') return 'Wind 8 mph';
                if (key === 'weather_icon') return props.default_text || '🌤️';
                return 'Weather';
            }
            return props.default_text || props.label || key;
        };
        let content = '';
        const sampleAlertsForElement = source === 'weather' ? (sampleAlerts[weatherOffset()] || []) : [];
        const sampleHasNoData = source === 'calendar' || (source === 'weather' && (key === 'weather_alerts' || key === 'weather-alerts' || key === 'weather-alert-code') && sampleAlertsForElement.length === 0);
        const imageBaseRadius = Number(props.radius ?? 0) || 0;
        const imageRadiusCss = `${Number(props.radius_tl ?? imageBaseRadius)||0}px ${Number(props.radius_tr ?? imageBaseRadius)||0}px ${Number(props.radius_br ?? imageBaseRadius)||0}px ${Number(props.radius_bl ?? imageBaseRadius)||0}px`;
        const imageFit = ['contain', 'cover', 'fill', 'none', 'scale-down'].includes(props.fit) ? props.fit : 'contain';
        if (el.type === 'text') {
            const shown = this._tplIsLabelMode() && window.ElementRegistry ? ElementRegistry.displayText(props) : (props.text || props.content || '');
            content = `<span>${esc(shown)}</span>`;
        } else if (el.type === 'variable_text') {
            const value = variableText();
            content = props.hide_if_empty && sampleHasNoData ? '' : `<span>${esc(value)}</span>`;
        } else if (el.type === 'variable_icon') {
            const severeWeatherIconHtml = key === 'weather_icon' && props.weather_icon_alerts && weatherOffset() === 0 && sampleAlertsForElement.length && typeof ripleyWeatherAlertConditionIconSvg === 'function'
                ? ripleyWeatherAlertConditionIconSvg(sampleAlertsForElement)
                : '';
            const alertIconHtml = source === 'weather' && (key === 'weather-alert-code' || key === 'weather_alerts' || key === 'weather-alerts' || severeWeatherIconHtml)
                ? (key === 'weather-alert-code' ? ripleyWeatherAlertColorCodeIconSvg(sampleAlertsForElement) : (severeWeatherIconHtml || ripleyWeatherAlertConditionIconSvg(sampleAlertsForElement)))
                : '';
            const iconUrl = (source === 'weather' && (key === 'weather_icon' || mode === 'weather_icon')) ? assetForWeatherIcon() : ((props.icon_style === 'custom_icons' || props.icon_style === 'image_url') ? assetForWeatherIcon() : '');
            const code = String(sampleWeatherCodes[weatherOffset()] ?? sampleWeatherCodes[0]);
            const morningCode = sampleMorningCodes[weatherOffset()];
            const splitIcon = props.weather_icon_mode === 'morning_split' && morningCode != null && weatherOffset() === 0;
            content = props.hide_if_empty && sampleHasNoData ? '' : (iconUrl ? `<img src="${esc(iconUrl)}" alt="" class="tpl-visual-output-img">` : (alertIconHtml || `<span class="tpl-visual-output-icon">${esc(splitIcon ? `${defaultWeatherIcon(morningCode)} → ${defaultWeatherIcon(code)}` : (source === 'weather' ? defaultWeatherIcon(code) : (props.default_text || '🌤️')))}</span>`));
        } else if (el.type === 'image') {
            content = props.url ? `<img src="${esc(props.url)}" alt="${esc(props.alt || '')}" class="tpl-visual-output-img" style="width:100%;height:100%;object-fit:${imageFit};border-radius:${imageRadiusCss};">` : '';
        } else if (el.type === 'code' || el.type === 'qr' || el.type === 'barcode') {
            const payload = window.ElementRegistry ? ElementRegistry.displayText(props) : (props.text || 'SCREENTRA');
            const mono = this._tplIsLabelMode() && this._labelMonoPreview();
            content = window.ScreentraCodeDraw ? ScreentraCodeDraw.renderSvg(payload, props, { widgetType: el.type, monochrome: !!mono }) : esc(payload);
        } else if (el.type === 'weather') {
            content = '';
        } else if (el.type === 'calendar') {
            content = '';
        }
        const rep = el.repeat || {};
        const canvasSize = this._normalTemplateCanvasSize();
        const groupElements = rep.group ? (this._tplElements || []).filter(item => item.repeat && item.repeat.group === rep.group) : [el];
        const groupMinY = groupElements.reduce((min, item) => Math.min(min, Number(item.y) || 0), Infinity);
        const groupMaxY = groupElements.reduce((max, item) => Math.max(max, (Number(item.y) || 0) + (Number(item.height) || 80)), -Infinity);
        const groupHeight = Number.isFinite(groupMaxY - groupMinY) ? groupMaxY - groupMinY : (Number(el.height) || 80);
        const rowStep = groupHeight + (Number(rep.gap_y) || 0);
        const x = (Number(el.x)||0) + repeatIndex * (Number(rep.gap_x)||0 + (rep.mode === 'columns' ? Number(el.width)||0 : 0));
        const y = rep.order === 'bottom-up' && (rep.mode === 'rows' || (rep.group && !rep.mode))
            ? canvasSize.height - groupHeight + (Number(el.y)||0) - groupMinY - repeatIndex * rowStep
            : (Number(el.y)||0) + repeatIndex * (Number(rep.gap_y)||0 + (rep.mode === 'rows' ? Number(el.height)||0 : 0));
        const shape = ['square', 'rounded'].includes(props.shape) ? 'rectangle' : (props.shape || 'rectangle');
        const baseRadius = Number(props.radius ?? 0) || 0;
        const radiusCss = shape === 'circle' ? '50%' : (shape === 'pill' ? '999px' : `${Number(props.radius_tl ?? baseRadius)||0}px ${Number(props.radius_tr ?? baseRadius)||0}px ${Number(props.radius_br ?? baseRadius)||0}px ${Number(props.radius_bl ?? baseRadius)||0}px`);
        const lineMode = shape === 'line' || props.shape_mode === 'line' || el.type === 'line';
        const lineVertical = props.line_orientation === 'vertical';
        const lineThickness = Number(props.line_thickness == null ? (el.type === 'line' ? 3 : 6) : props.line_thickness) || 6;
        const shapeExtra = lineMode ? (lineVertical ? `width:${lineThickness}px;` : `height:${lineThickness}px;`) : '';
        const scale = this._tplCanvasScale();
        const labelMode = this._tplIsLabelMode();
        const fontDots = Number(props.font_size) || (labelMode ? (window.ElementRegistry ? ElementRegistry.labelFontSize(el.type) : (el.type === 'datetime' ? 19 : 21)) : 24);
        const fontPx = labelMode ? Math.max(1, fontDots * scale) : fontDots;
        const textColor = props.color || (labelMode ? '#000000' : '#ffffff');
        const bold = labelMode && window.ElementRegistry ? ElementRegistry.labelBold(props) : (props.bold || props.font_weight === 'bold' || Number(props.fontWeight || 400) >= 600);
        const colorStyle = (el.type === 'text' || el.type === 'variable_text' || el.type === 'variable_icon' || el.type === 'datetime') ? `color:${esc(textColor)};font-size:${fontPx}px;font-weight:${bold ? '700' : '400'};text-align:${esc(props.align || (labelMode ? 'left' : 'center'))};` : '';
        const rawShapeOpacity = Number(props.opacity ?? 100);
        const shapeOpacity = Number.isFinite(rawShapeOpacity) ? (rawShapeOpacity >= 0 && rawShapeOpacity <= 1 ? rawShapeOpacity : Math.max(0, Math.min(100, rawShapeOpacity)) / 100) : 1;
        const rectFill = lineMode ? (props.color || '#000000') : (labelMode ? (props.fill ? (props.color || '#000000') : 'transparent') : (props.color || '#1e293b'));
        const rectBorder = !lineMode && labelMode && !props.fill ? 'box-shadow:inset 0 0 0 2px #000;' : '';
        const lineFillStyle = lineMode
            ? (lineVertical
                ? `position:absolute;top:0;bottom:0;left:50%;width:${lineThickness}px;margin-left:-${lineThickness / 2}px;background:${esc(rectFill)};opacity:${shapeOpacity};`
                : `position:absolute;left:0;right:0;top:50%;height:${lineThickness}px;margin-top:-${lineThickness / 2}px;background:${esc(rectFill)};opacity:${shapeOpacity};`)
            : `position:absolute;inset:0;background:${esc(rectFill)};opacity:${shapeOpacity};border-radius:${radiusCss};${rectBorder}`;
        const shapeFill = (el.type === 'rectangle' || el.type === 'line') ? `<span class="tpl-visual-shape-fill" style="${lineFillStyle}"></span>` : '';
        const shown = this._isCodeElement(el) ? this._fitCodeElement(el, false) : { x, y, w: Number(el.width)||120, h: Number(el.height)||80 };
        const drawX = (this._isCodeElement(el) ? shown.x : x) * scale;
        const drawY = (this._isCodeElement(el) ? shown.y : y) * scale;
        const drawW = (this._isCodeElement(el) ? shown.w : (Number(el.width)||120)) * scale;
        const drawH = (this._isCodeElement(el) ? shown.h : (Number(el.height)||80)) * scale;
        const style = `left:${drawX}px; top:${drawY}px; width:${drawW}px; height:${drawH}px; z-index:${Number(el.z)||0}; border-radius:${radiusCss}; ${colorStyle}`;
        const cls = ['tpl-visual-element', 'output-only', ghost ? 'repeat-ghost' : '', (!ghost && el.id === this._tplSelectedElementId) ? 'selected' : ''].filter(Boolean).join(' ');
        const handles = (!ghost && el.id === this._tplSelectedElementId) ? '<span class="tpl-resize-handle nw" data-resize="nw"></span><span class="tpl-resize-handle n" data-resize="n"></span><span class="tpl-resize-handle ne" data-resize="ne"></span><span class="tpl-resize-handle e" data-resize="e"></span><span class="tpl-resize-handle se" data-resize="se"></span><span class="tpl-resize-handle s" data-resize="s"></span><span class="tpl-resize-handle sw" data-resize="sw"></span><span class="tpl-resize-handle w" data-resize="w"></span>' : '';
        const align = props.align || (labelMode ? 'left' : 'center');
        const justify = align === 'left' ? 'flex-start' : (align === 'right' ? 'flex-end' : 'center');
        const outside = labelMode && this._labelElementOutside(el) ? ' tpl-label-outside' : '';
        return `<div class="${cls}${outside}" data-el-id="${esc(el.id)}" data-el-type="${esc(el.type || '')}" style="${style}">${shapeFill}<div class="tpl-visual-content" style="justify-content:${justify};text-align:${esc(align)};">${content}</div>${handles}</div>`;
    },

    _renderTemplateCanvas() {
        const stage = document.getElementById('tpl-preview');
        if (!stage) return;
        const elements = this._tplElements || [];
        const snapGrid = this._normalTemplateSnapGrid();
        const canvasSize = this._normalTemplateCanvasSize();
        this._tplCanvasSize = canvasSize;
        const labelMode = this._tplIsLabelMode();
        const scale = labelMode ? this._fitLabelCanvasScale(canvasSize) : 1;
        const gridCls = snapGrid.visible ? ' tpl-grid-visible' : '';
        const canvasCls = labelMode ? ' tpl-label-canvas' : '';
        const gridPx = (Number(snapGrid.size) || 10) * scale;
        const gridStyle = `--tpl-grid-size:${gridPx}px;width:${canvasSize.width * scale}px;height:${canvasSize.height * scale}px;`;
        const emptyMsg = labelMode ? 'Drag label elements here. The canvas is locked to the printable paper size.' : 'Drag elements here to build the widget template JSON.';
        const resizeHandle = labelMode ? '' : '<span class="tpl-canvas-resize-handle" title="Resize canvas"></span>';
        const safe = labelMode ? '<span class="tpl-label-safe" title="Safe printable area"></span>' : '';
        const outside = labelMode && elements.some((el) => this._labelElementOutside(el));
        const warn = outside ? '<div class="tpl-label-warn" role="status">An element is outside the printable area.</div>' : '';
        stage.innerHTML = `${warn}<div class="tpl-visual-canvas${gridCls}${canvasCls}" style="${gridStyle}">${safe}${elements.length ? '' : '<div class="tpl-visual-empty">' + emptyMsg + '</div>'}${resizeHandle}</div>`;
        const canvas = stage.querySelector('.tpl-visual-canvas');
        if (labelMode && canvas) {
            canvas.style.filter = this._labelMonoPreview() ? 'grayscale(1) contrast(1.2)' : '';
        }
        const html = [];
        this._normalizeTemplateElementLayers();
        [...elements].sort((a,b) => (Number(a.z)||0) - (Number(b.z)||0)).forEach(el => {
            html.push(this._templateElementHtml(el, 0, false));
            const rep = el.repeat || { mode: 'none', count: 1 };
            const count = Math.max(1, Math.min(30, Number(rep.count) || 1));
            if ((rep.mode && rep.mode !== 'none') || rep.group) {
                for (let i=1; i<count; i++) html.push(this._templateElementHtml(el, i, true));
            }
        });
        canvas.insertAdjacentHTML('beforeend', html.join(''));
        canvas.querySelectorAll('.tpl-visual-element:not(.repeat-ghost)').forEach(node => {
            node.onclick = (e) => { e.stopPropagation(); this._tplSelectedElementId = node.dataset.elId; this._openTemplateElementsSection(); this._renderTemplateCanvas(); this._renderTemplateElementProps(); };
            node.onmousedown = (e) => {
                if (e.button !== 0) return;
                e.preventDefault();
                e.stopPropagation();
                const el = (this._tplElements || []).find(x => x.id === node.dataset.elId);
                if (!el) return;
                this._tplSelectedElementId = el.id;
                this._openTemplateElementsSection();
                const resizeEdge = e.target?.classList?.contains('tpl-resize-handle') ? (e.target.dataset.resize || e.target.dataset.corner) : null;
                const startX = e.clientX, startY = e.clientY;
                const shownStart = this._isCodeElement(el) ? this._fitCodeElement(el, false) : null;
                const ox = shownStart ? shownStart.x : (Number(el.x)||0);
                const oy = shownStart ? shownStart.y : (Number(el.y)||0);
                const ow = shownStart ? shownStart.w : (Number(el.width)||120);
                const oh = shownStart ? shownStart.h : (Number(el.height)||80);
                const move = (ev) => {
                    App._tplDragging = true;
                    const scale = this._tplCanvasScale();
                    const dx = Math.round((ev.clientX - startX) / scale), dy = Math.round((ev.clientY - startY) / scale);
                    if (dx === 0 && dy === 0) return;
                    if (this._isCodeElement(el) && window.ScreentraCodeDraw) {
                        this._fitCodeElement(el, true);
                        if (resizeEdge) {
                            const aspect = this._codeElementAspect(el);
                            const canvas = this._normalTemplateCanvasSize();
                            let next = ScreentraCodeDraw.resizeLocked(
                                { x: ox, y: oy, w: ow, h: oh },
                                resizeEdge, dx, dy, aspect,
                                { canvas, unit: 'canvas', minW: this._tplIsLabelMode() ? 4 : 12, minH: this._tplIsLabelMode() ? 4 : 8 }
                            );
                            next = ScreentraCodeDraw.snapLocked(next, resizeEdge, aspect, {
                                start: { x: ox, y: oy, w: ow, h: oh },
                                stepX: this._normalTemplateSnapGrid().enabled ? Math.max(1, Number(this._normalTemplateSnapGrid().snap_size) || 10) : 0,
                                stepY: this._normalTemplateSnapGrid().enabled ? Math.max(1, Number(this._normalTemplateSnapGrid().snap_size) || 10) : 0,
                                canvas, unit: 'canvas',
                                minW: this._tplIsLabelMode() ? 4 : 12,
                                minH: this._tplIsLabelMode() ? 4 : 8,
                            });
                            el.x = next.x; el.y = next.y; el.width = next.w; el.height = next.h;
                        } else {
                            el.x = Math.max(0, this._snapTemplateValue(ox + dx));
                            el.y = Math.max(0, this._snapTemplateValue(oy + dy));
                        }
                    } else if (resizeEdge) {
                        if (resizeEdge.includes('e')) el.width = Math.max(12, this._snapTemplateValue(ow + dx));
                        if (resizeEdge.includes('s')) el.height = Math.max(8, this._snapTemplateValue(oh + dy));
                        if (resizeEdge.includes('w')) { const nw = Math.max(12, this._snapTemplateValue(ow - dx)); el.x = Math.max(0, this._snapTemplateValue(ox + (ow - nw))); el.width = nw; }
                        if (resizeEdge.includes('n')) { const nh = Math.max(8, this._snapTemplateValue(oh - dy)); el.y = Math.max(0, this._snapTemplateValue(oy + (oh - nh))); el.height = nh; }
                    } else {
                        el.x = Math.max(0, this._snapTemplateValue(ox + dx)); el.y = Math.max(0, this._snapTemplateValue(oy + dy));
                    }
                    if (this._tplIsLabelMode()) {
                        this._applyLabelSafeAreaSnap(el, resizeEdge);
                        this._clampLabelElement(el);
                        if (this._isCodeElement(el)) this._fitCodeElement(el, true);
                    }
                    this._renderTemplateCanvas(); this._renderTemplateElementProps(); this._updateRawPropsView();
                };
                const up = () => { App._tplDragging = false; document.removeEventListener('mousemove', move); document.removeEventListener('mouseup', up); };
                document.addEventListener('mousemove', move); document.addEventListener('mouseup', up);
            };
        });
        const canvasResize = canvas.querySelector('.tpl-canvas-resize-handle');
        if (canvasResize && !this._tplIsLabelMode()) canvasResize.onmousedown = (e) => {
            if (e.button !== 0) return;
            e.preventDefault();
            e.stopPropagation();
            const startX = e.clientX, startY = e.clientY;
            const start = this._normalTemplateCanvasSize();
            const move = (ev) => {
                const w = this._snapTemplateValue(start.width + Math.round(ev.clientX - startX));
                const h = this._snapTemplateValue(start.height + Math.round(ev.clientY - startY));
                this._tplCanvasSize = this._normalTemplateCanvasSize({ width: w, height: h });
                this._renderTemplateCanvas();
                this._renderTemplateCanvasSizeProps();
                this._updateRawPropsView();
            };
            const up = () => { document.removeEventListener('mousemove', move); document.removeEventListener('mouseup', up); };
            document.addEventListener('mousemove', move);
            document.addEventListener('mouseup', up);
        };
        canvas.onclick = () => { this._tplSelectedElementId = null; this._renderTemplateCanvas(); this._renderTemplateElementProps(); };
        if (window.TemplatesPage && TemplatesPage.mountWidgetCanvas && !this._tplCanvasHostLock) {
            this._tplCanvasHostLock = true;
            try { TemplatesPage.mountWidgetCanvas(); } finally { this._tplCanvasHostLock = false; }
        }
    },

    _renderTemplateElementProps() {
        const el = this._selectedTemplateElement();
        const noElMsg = '<div class="tpl-element-empty">No element selected. Drag an element into the preview or click an existing element to edit it.</div>';
        const inspectorRoot = document.getElementById('tpl-element-sections') || document.getElementById('tpl-page-block-editor');
        const sameElement = !!(el && this._tplInspectorElId === el.id);
        const schema = window.InspectorSchema;
        const snap = sameElement && schema && schema.captureUi ? schema.captureUi(inspectorRoot) : null;
        this._tplInspectorSame = sameElement;

        // Helper: clear a container and optionally set its innerHTML
        function clear(container, html) {
            if (!container) return;
            container.innerHTML = html || '';
        }

        // Helper: open/close <details> by element ID
        function setDetailsOpen(id, open) {
            if (App._tplDragging) return;
            // Property edits rebuild the fields; keep the sections the user already opened.
            if (App._tplInspectorSame) return;
            const d = document.getElementById(id);
            if (d) d.open = open;
        }

        // Helper: set value on an input/select if it exists
        function setVal(sel, val) {
            const el = typeof sel === 'string' ? document.querySelector(sel) : sel;
            if (el && val !== undefined) el.value = val;
        }

        if (!el) {
            // Nothing selected — clear all section containers, show builder tab
            clear(document.getElementById('tpl-position-props'));
            clear(document.getElementById('tpl-text-props'));
            clear(document.getElementById('tpl-variable-props'));
            clear(document.getElementById('tpl-image-props'));
            clear(document.getElementById('tpl-shape-props'));
            clear(document.getElementById('tpl-repeat-props'));
            setDetailsOpen('tpl-position-section', true);
            setDetailsOpen('tpl-text-section', false);
            setDetailsOpen('tpl-variable-section', false);
            setDetailsOpen('tpl-image-section', false);
            setDetailsOpen('tpl-shape-section', false);
            setDetailsOpen('tpl-repeat-section', false);
            if (window.switchToBuilderTab) window.switchToBuilderTab();
            const topDupOff = document.getElementById('tpl-el-top-duplicate');
            const topDelOff = document.getElementById('tpl-el-top-delete');
            if (topDupOff) topDupOff.disabled = true;
            if (topDelOff) topDelOff.disabled = true;
            this._tplInspectorElId = null;
            return;
        }

        // An element is selected — show the Element tab
        if (window.switchToElementTab) window.switchToElementTab();

        const rep = el.repeat || { mode: 'none', count: 1, gap_x: 0, gap_y: 10 };
        const props = el.props || (el.props = {});
        const esc = (v) => String(v == null ? '' : v).replace(/[&<>"'`]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":"&#39;",'`':'&#96;'}[c]));
        const topLabel = document.getElementById('tpl-el-top-label');
        if (topLabel) {
            const typeLabels = { text: 'Text', variable_text: 'Variable Text', variable_icon: 'Variable Icon', variable: 'Variable Icon', date: 'Variable Text', image: 'Image', rectangle: 'Shape', qr: '2D/3D code', barcode: '2D/3D code', code: '2D/3D code', line: 'Line', datetime: 'Date/time' };
            const topDup = document.getElementById('tpl-el-top-duplicate');
            const topDel = document.getElementById('tpl-el-top-delete');
            if (topDup) topDup.disabled = false;
            if (topDel) topDel.disabled = false;
            const elementLabel = typeLabels[el.type] || 'Element';
            const valueLabel = props.variable_key ? String(props.variable_key).replace(/_/g, ' ') : '';
            topLabel.textContent = valueLabel ? `${elementLabel} · ${valueLabel}` : elementLabel;
        }

        // ── Position & Size (always shown) ──
        const posBox = document.getElementById('tpl-position-props');
        if (posBox) {
            const pos = (n, fallback) => {
                const v = Number(n);
                const raw = Number.isFinite(v) ? v : fallback;
                return this._tplIsLabelMode() ? (Math.round(raw * 10) / 10) : raw;
            };
            const shownPos = this._isCodeElement(el) ? this._fitCodeElement(el, false) : null;
            posBox.innerHTML = `
              <div class="tpl-element-row"><label>X<input type="number" data-tpl-el="x" value="${pos(shownPos ? shownPos.x : el.x, 0)}"></label><label>Y<input type="number" data-tpl-el="y" value="${pos(shownPos ? shownPos.y : el.y, 0)}"></label></div>
              <div class="tpl-element-row"><label>Width<input type="number" data-tpl-el="width" value="${pos(shownPos ? shownPos.w : el.width, 120)}"></label><label>Height<input type="number" data-tpl-el="height" value="${pos(shownPos ? shownPos.h : el.height, 80)}"></label></div>
              <div class="tpl-element-row"><label>Z Layer<input type="number" data-tpl-el="z" value="${Number(el.z)||0}" step="1"></label><span class="tpl-field-help">Higher Z renders in front.</span></div>
            `;
            posBox.querySelectorAll('[data-tpl-el]').forEach(inp => {
                inp.oninput = () => {
                    const k = inp.dataset.tplEl;
                    el[k] = ['x','y','width','height'].includes(k) ? this._snapTemplateValue(Number(inp.value)||0) : Number(inp.value)||0;
                    if (this._isCodeElement(el) && (k === 'width' || k === 'height' || k === 'x' || k === 'y')) {
                        const aspect = this._codeElementAspect(el);
                        if (k === 'width' || k === 'x') el.height = el.width / aspect;
                        else if (k === 'height') el.width = el.height * aspect;
                        this._fitCodeElement(el, true);
                    }
                    if (this._tplIsLabelMode()) this._clampLabelElement(el);
                    this._renderTemplateCanvas();
                    this._updateRawPropsView && this._updateRawPropsView();
                    if (window.TemplatesPage && TemplatesPage.markLabelDirty) TemplatesPage.markLabelDirty();
                };
            });
        }
        setDetailsOpen('tpl-position-section', true);

        // ── Text fields ──
        const textBox = document.getElementById('tpl-text-props');
        const isText = el.type === 'text' || el.type === 'code' || el.type === 'qr' || el.type === 'barcode' || el.type === 'datetime';
        const isVariable = ['variable_text','variable_icon','variable','date'].includes(el.type);
        if (textBox) {
            if (isText && this._tplIsLabelMode()) {
                const canBind = !window.ElementRegistry || ElementRegistry.supportsDataBind(el.type);
                const source = props.source || 'static';
                const fields = (window.TemplatesPage && TemplatesPage.labelFields && TemplatesPage.labelFields()) || [];
                textBox.innerHTML = `
                  <div class="tpl-element-row full" data-bind-inspector="1"><label>Text<input type="text" id="insp-text" data-tpl-prop="text" value="${esc(props.text||props.content||'')}" placeholder="Enter text..."></label></div>
                  <div class="tpl-element-row"><label>Font Size<input type="number" min="1" id="insp-size" data-tpl-prop="font_size" value="${Number(props.font_size) || (window.ElementRegistry ? ElementRegistry.labelFontSize(el.type) : 21)}"></label><label><input type="checkbox" id="insp-bold" data-tpl-prop="bold" ${(window.ElementRegistry ? ElementRegistry.labelBold(props) : props.bold !== false) ? 'checked' : ''}> Bold</label></div>
                  <div class="tpl-element-row full"><label>Align<select id="insp-align" data-tpl-prop="align"><option value="left">Left</option><option value="center">Center</option><option value="right">Right</option></select></label></div>
                  <div class="tpl-element-row full"><label><input type="checkbox" id="insp-autofit" data-tpl-prop="autofit" ${props.autofit !== false ? 'checked' : ''}> Shrink text to fit</label></div>
                  ${canBind ? `<div class="tpl-element-row full"><label>Content source<select id="insp-source" data-tpl-prop="source"><option value="static">Static text</option><option value="field">Data table field</option><option value="builtin">Built-in</option></select></label></div>
                  <div class="tpl-element-row"><label>Prefix<input type="text" id="insp-prefix" data-tpl-prop="prefix" value="${esc(props.prefix||'')}"></label><label>Suffix<input type="text" id="insp-suffix" data-tpl-prop="suffix" value="${esc(props.suffix||'')}"></label></div>
                  ${source === 'field' ? `<div class="tpl-element-row full"><label>Field<select id="insp-field">${fields.map((f) => `<option value="${esc(f.id)}" data-key="${esc(f.key || f.field_key)}" ${props.field_id === f.id ? 'selected' : ''}>${esc(f.label)}</option>`).join('')}</select></label></div>${fields.length ? '' : '<div class="tpl-field-help">Choose a data source above to bind a field.</div>'}` : ''}
                  ${source === 'builtin' ? `<div class="tpl-element-row full"><label>Built-in<select id="insp-built"><option value="">None</option><option value="submitted_at" ${props.builtin_key === 'submitted_at' ? 'selected' : ''}>Submitted date/time</option><option value="record_id" ${props.builtin_key === 'record_id' ? 'selected' : ''}>Short record id</option><option value="client_name" ${props.builtin_key === 'client_name' ? 'selected' : ''}>Client/kiosk name</option></select></label></div>` : ''}
                  <div class="tpl-element-row full"><label>Date format<select id="insp-fmt" data-tpl-prop="format"><option value="">raw</option><option value="short_datetime">short_datetime</option><option value="date_only">date_only</option><option value="time_24">time_24</option></select></label></div>` : ''}
                  ${el.type === 'rectangle' ? '' : ''}
                  ${(el.type === 'code' || el.type === 'qr' || el.type === 'barcode') ? this._labelCodeInspectorHtml(el, props, esc) : ''}
                `;
                const alignSelect = textBox.querySelector('[data-tpl-prop="align"]');
                if (alignSelect) alignSelect.value = props.align || 'left';
                const sourceSelect = textBox.querySelector('#insp-source');
                if (sourceSelect) sourceSelect.value = source;
                const fmt = textBox.querySelector('#insp-fmt');
                if (fmt) fmt.value = props.format || '';
                const symbologySelect = textBox.querySelector('[data-tpl-prop="symbology"]');
                if (symbologySelect) symbologySelect.value = props.symbology || (el.type === 'barcode' ? 'code128' : 'qr');
                const eccSelect = textBox.querySelector('[data-tpl-prop="ecc"]');
                if (eccSelect) eccSelect.value = props.logo_url && ((props.symbology || 'qr') === 'qr') ? 'H' : (props.ecc || 'M');
                const applyLabelText = () => {
                    textBox.querySelectorAll('[data-tpl-prop]').forEach((inp) => {
                        const k = inp.dataset.tplProp;
                        el.props[k] = inp.type === 'checkbox' ? inp.checked : (inp.type === 'number' ? Number(inp.value) || 0 : inp.value);
                    });
                    if (el.props.logo_size != null) el.props.logo_size = Math.min(0.22, Math.max(0.08, Number(el.props.logo_size) || 0.18));
                    if (el.props.logo_url && (el.props.symbology || 'qr') === 'qr') el.props.ecc = 'H';
                    if (el.props.text != null) el.props.content = el.props.text;
                    if (this._isCodeElement(el)) this._fitCodeElement(el, true);
                    const field = textBox.querySelector('#insp-field');
                    const built = textBox.querySelector('#insp-built');
                    if (el.props.source === 'field' && field && field.value) {
                        el.props.field_id = field.value;
                        el.props.field_key = field.options[field.selectedIndex] ? field.options[field.selectedIndex].dataset.key : '';
                        el.props.builtin_key = '';
                    } else if (el.props.source === 'builtin' && built && built.value) {
                        el.props.builtin_key = built.value;
                        el.props.field_id = '';
                        el.props.field_key = '';
                    } else if (!el.props.source || el.props.source === 'static') {
                        el.props.source = 'static';
                        el.props.field_id = '';
                        el.props.field_key = '';
                        el.props.builtin_key = '';
                    }
                    this._renderTemplateCanvas();
                    if (window.TemplatesPage && TemplatesPage.markLabelDirty) TemplatesPage.markLabelDirty();
                };
                textBox.querySelectorAll('input,select').forEach((inp) => {
                    inp.oninput = applyLabelText;
                    inp.onchange = () => {
                        applyLabelText();
                        if (inp.id === 'insp-source' || inp.dataset.tplProp === 'symbology' || inp.dataset.tplProp === 'logo_url' || inp.dataset.tplProp === 'transparent_bg') this._renderTemplateElementProps();
                    };
                });
                const browseLogo = textBox.querySelector('[data-action="browse-code-logo"]');
                if (browseLogo) browseLogo.onclick = () => {
                    if (typeof FileBrowser === 'undefined') return;
                    FileBrowser.open('images', (url) => {
                        el.props.logo_url = url;
                        if ((el.props.symbology || 'qr') === 'qr') el.props.ecc = 'H';
                        this._fitCodeElement(el, true);
                        this._renderTemplateCanvas();
                        this._renderTemplateElementProps();
                        if (window.TemplatesPage && TemplatesPage.markLabelDirty) TemplatesPage.markLabelDirty();
                    });
                };
            } else if (isText) {
                textBox.innerHTML = `
                  <div class="tpl-element-row full"><label>Text<input type="text" data-tpl-prop="text" value="${esc(props.text||'')}" placeholder="Enter text..."></label></div>
                  <div class="tpl-element-row"><label>Font Size<input type="number" min="1" data-tpl-prop="font_size" value="${Number(props.font_size)||24}"></label><label>Text Color<input type="color" data-tpl-prop="color" value="${esc(props.color||'#ffffff')}"></label></div>
                  <div class="tpl-element-row full"><label>Align<select data-tpl-prop="align"><option value="left">Left</option><option value="center">Center</option><option value="right">Right</option></select></label></div>
                  <div class="tpl-element-row full"><label>Display binding<select data-tpl-prop="source"><option value="static">Static text</option><option value="field">Data table field</option><option value="builtin">Built-in</option></select></label></div>
                  <div class="tpl-element-row full"><label>Field key<input type="text" data-tpl-prop="field_key" value="${esc(props.field_key||'')}"></label></div>
                  <div class="tpl-element-row"><label>Prefix<input type="text" data-tpl-prop="prefix" value="${esc(props.prefix||'')}"></label><label>Suffix<input type="text" data-tpl-prop="suffix" value="${esc(props.suffix||'')}"></label></div>
                  <div class="tpl-element-row full"><label><input type="checkbox" data-tpl-prop="autofit" ${props.autofit ? 'checked' : ''}> Shrink text to fit</label></div>
                  ${(el.type === 'code' || el.type === 'qr' || el.type === 'barcode') ? `<div class="tpl-element-row full"><label>Code type<select data-tpl-prop="symbology"><option value="qr">QR</option><option value="datamatrix">Data Matrix</option><option value="aztec">Aztec</option><option value="pdf417">PDF417</option><option value="code128">Code 128</option><option value="code39">Code 39</option><option value="ean13">EAN-13</option><option value="upca">UPC-A</option><option value="itf14">ITF-14</option></select></label></div>
                  <div class="tpl-element-row"><label>Foreground<input type="color" data-tpl-prop="color" value="${esc(props.color||'#000000')}"></label><label>Background<input type="color" data-tpl-prop="background" value="${esc(props.background||'#ffffff')}"></label></div>
                  <div class="tpl-element-row full"><label><input type="checkbox" data-tpl-prop="transparent_bg" ${props.transparent_bg ? 'checked' : ''}> Transparent background</label></div>
                  <div class="tpl-element-row full"><label>Error correction<select data-tpl-prop="ecc"><option value="L">L</option><option value="M">M</option><option value="Q">Q</option><option value="H">H</option></select></label></div>
                  <div class="tpl-element-row full"><label><input type="checkbox" data-tpl-prop="quiet_zone" ${props.quiet_zone !== false ? 'checked' : ''}> Quiet zone</label></div>
                  <div class="tpl-element-row full"><label>Quiet zone size<input type="number" min="0" max="16" data-tpl-prop="quiet_zone_size" value="${props.quiet_zone_size == null ? 4 : Number(props.quiet_zone_size)}"></label></div>
                  <div class="tpl-element-row full"><label>Center logo<input type="text" data-tpl-prop="logo_url" value="${esc(props.logo_url||'')}" placeholder="/uploads/images/logo.png"></label><button type="button" class="btn btn-secondary btn-sm" data-action="browse-code-logo">Choose</button></div>
                  <div class="tpl-element-row full"><label>Logo size<input type="number" min="0.08" max="0.22" step="0.01" data-tpl-prop="logo_size" value="${Number(props.logo_size)||0.18}"></label></div>` : ''}
                `;
                const alignSelect = textBox.querySelector('[data-tpl-prop="align"]');
                if (alignSelect) alignSelect.value = props.align || 'center';
                const sourceSelect = textBox.querySelector('[data-tpl-prop="source"]');
                if (sourceSelect) sourceSelect.value = props.source || 'static';
                const symbologySelect = textBox.querySelector('[data-tpl-prop="symbology"]');
                if (symbologySelect) symbologySelect.value = props.symbology || (el.type === 'barcode' ? 'code128' : 'qr');
                const eccSelect = textBox.querySelector('[data-tpl-prop="ecc"]');
                if (eccSelect) eccSelect.value = props.logo_url && ((props.symbology || 'qr') === 'qr') ? 'H' : (props.ecc || 'M');
                textBox.querySelectorAll('[data-tpl-prop]').forEach(inp => {
                    const updateTextProp = () => {
                        const k = inp.dataset.tplProp;
                        const v = inp.type === 'checkbox' ? inp.checked : (inp.type === 'number' ? Number(inp.value)||0 : inp.value);
                        el.props[k] = v;
                        if (el.props.logo_size != null) el.props.logo_size = Math.min(0.22, Math.max(0.08, Number(el.props.logo_size) || 0.18));
                        if (el.props.logo_url && (el.props.symbology || 'qr') === 'qr') el.props.ecc = 'H';
                        if (this._isCodeElement(el) && { symbology: 1, text: 1, quiet_zone: 1, quiet_zone_size: 1, logo_url: 1, logo_size: 1, ecc: 1, source: 1 }[k]) {
                            this._fitCodeElement(el, true);
                        }
                        this._renderTemplateCanvas();
                        this._updateRawPropsView && this._updateRawPropsView();
                    };
                    inp.oninput = updateTextProp;
                    inp.onchange = updateTextProp;
                });
                const browseLogo = textBox.querySelector('[data-action="browse-code-logo"]');
                if (browseLogo) browseLogo.onclick = () => {
                    if (typeof FileBrowser === 'undefined') return;
                    FileBrowser.open('images', (url) => {
                        el.props.logo_url = url;
                        if ((el.props.symbology || 'qr') === 'qr') el.props.ecc = 'H';
                        this._fitCodeElement(el, true);
                        this._renderTemplateCanvas();
                        this._renderTemplateElementProps();
                        this._updateRawPropsView && this._updateRawPropsView();
                    });
                };
            } else if (isVariable) {
                textBox.innerHTML = `
                  <div class="tpl-element-row"><label>Font Size<input type="number" data-tpl-prop="font_size" value="${Number(props.font_size)||26}"></label><label>Text Color<input type="color" data-tpl-prop="color" value="${esc(props.color||'#ffffff')}"></label></div>
                  <div class="tpl-element-row full"><label>Align<select data-tpl-prop="align"><option value="left">Left</option><option value="center">Center</option><option value="right">Right</option></select></label></div>
                `;
                const variableAlignSelect = textBox.querySelector('[data-tpl-prop="align"]');
                if (variableAlignSelect) variableAlignSelect.value = props.align || 'center';
                textBox.querySelectorAll('[data-tpl-prop]').forEach(inp => {
                    const updateTextProp = () => {
                        const k = inp.dataset.tplProp;
                        const v = inp.type === 'checkbox' ? inp.checked : (inp.type === 'number' ? Number(inp.value)||0 : inp.value);
                        el.props[k] = v;
                        this._renderTemplateCanvas();
                        this._updateRawPropsView && this._updateRawPropsView();
                    };
                    inp.oninput = updateTextProp;
                    inp.onchange = updateTextProp;
                });
            } else {
                textBox.innerHTML = '';
            }
        }
        setDetailsOpen('tpl-text-section', isText || isVariable);

        // ── Variable fields ──
        const varBox = document.getElementById('tpl-variable-props');
        if (varBox) {
            if (isVariable) {
                const source = props.variable_source || (el.type === 'variable_icon' ? 'weather' : 'date');
                const key = props.variable_key || (el.type === 'variable_icon' ? 'weather_icon' : 'full_date');
                const isIconVariable = el.type === 'variable_icon' || props.display_mode === 'weather_icon' || key === 'weather_icon' || key === 'weather-alerts' || key === 'weather-alert-code';
                const isWeatherIconVariable = isIconVariable && source === 'weather' && key === 'weather_icon';
                const iconStyleField = isIconVariable ? `<div class="tpl-element-row"><label>Icon Style<select data-tpl-prop="icon_style"><option value="default">Default Icon</option><option value="custom_icons">Custom Icons</option><option value="image_url">Image URL</option></select></label></div>` : '';
                const iconOptionsField = isWeatherIconVariable ? `<div class="tpl-element-row"><label><input type="checkbox" data-tpl-prop="weather_auto_night" value="true" ${props.weather_auto_night!==false?'checked':''}> Auto night (7pm–6am)</label><label>Morning Icon<select data-tpl-prop="weather_icon_mode"><option value="default">Day icon only</option><option value="morning_split">Split morning → day icon</option></select></label></div>` : '';
                const variableHelp = isIconVariable && source === 'traffic' ? 'Traffic Variable Icon can render a server-generated Google Maps location snippet for each event.' : (isIconVariable ? 'Variable Icon renders a weather or alert Meteocon.' : (source === 'traffic' ? 'Traffic Variable renders live road events for the selected Traffic widget area.' : 'Variable Text renders a weather, calendar, traffic, or date value.'));
                const variableBehaviorField = `<div class="tpl-element-row full"><label><input type="checkbox" data-tpl-prop="hide_if_empty" ${props.hide_if_empty ? 'checked' : ''}> Hide when empty or unavailable</label></div>${isWeatherIconVariable ? `<div class="tpl-element-row full"><label><input type="checkbox" data-tpl-prop="weather_icon_alerts" ${props.weather_icon_alerts ? 'checked' : ''}> Use severe-weather icon today</label></div><div class="tpl-field-help">Today-only Weather: Icon override. Uses a Meteocon condition icon, never an alarm color code.</div>` : ''}`;
                const variableGroups = {
                    weather: [
                        ['current_temp', 'Current Temperature'], ['high_temp', 'Forecast High'], ['low_temp', 'Forecast Low'],
                        ['weather_icon', 'Weather Icon'], ['weather_description', 'Description'], ['weather-alerts', 'Weather Alerts'],
                        ['weather-alert-code', 'Alert Color Code'], ['morning_weather_summary', 'Morning Condition + Until'],
                        ['morning_weather_condition', 'Morning Condition'], ['morning_weather_until', 'Morning Until'],
                        ['precip_chance', 'Precipitation Chance'], ['wind_speed', 'Wind Speed']
                    ],
                    traffic: [
                        ['traffic_summary', 'Traffic Summary'], ['traffic_incidents', 'Crash / Incident Count'], ['traffic_crashes_closures', 'Crash / Road Closure Description'],
                        ['traffic_closures', 'Closure Count'], ['traffic_delays', 'Delay Count'],
                        ['traffic_event_road', 'Event Road'], ['traffic_event_direction', 'Event Direction'],
                        ['traffic_event_description', 'Event Description'], ['traffic_event_category', 'Event Category'],
                        ['traffic_event_distance', 'Event Distance'], ['traffic_event_map', 'Event Map Snippet']
                    ],
                    calendar: [
                        ['calendar_event_title', 'Event'], ['calendar_event_time', 'Event Time'],
                        ['calendar_event_date', 'Event Date'], ['calendar_event_location', 'Location']
                    ],
                    date: [
                        ['event', 'Event Number'], ['day_name', 'Day Name'], ['date_number', 'Date Number'],
                        ['month_day', 'Month + Day'], ['full_date', 'Full Date']
                    ]
                };
                const variableGroup = variableGroups[source] || variableGroups.weather;
                const variableLabel = source === 'weather' ? 'Weather Variable' : (source === 'traffic' ? 'Traffic Variable' : (source === 'calendar' ? 'Calendar Variable' : 'Date Variable'));
                const variableOptions = variableGroup.map(([value, label]) => `<option value="${value}">${label}</option>`).join('');
                varBox.innerHTML = `
                  <div class="tpl-element-row"><label>Data Source<select data-tpl-prop="variable_source"><option value="weather">Weather</option><option value="traffic">Traffic</option><option value="calendar">Calendar</option><option value="date">Date</option></select></label><label>${variableLabel}<select data-tpl-prop="variable_key">${variableOptions}</select></label></div>
                  <div class="tpl-element-row"><label>Display Mode<select data-tpl-prop="display_mode"><option value="text">Text</option><option value="weather_icon">Weather Icon</option></select></label><label>Forecast Day<input type="number" min="0" max="31" data-tpl-prop="day_offset" value="${Number(props.day_offset??props.weather_day_offset)||0}"></label></div>
                  <div class="tpl-element-row full"><label>Fallback Text<input type="text" data-tpl-prop="default_text" value="${esc(props.default_text||(el.type==='variable_icon'?'🌤️':'Monday, Jan 1'))}" placeholder="Shown if a value is unavailable"></label></div>
                  ${variableBehaviorField}
                  ${iconStyleField}
                  ${iconOptionsField}
                  <div class="tpl-field-help">${variableHelp}</div>
                `;
                const sourceSelect = varBox.querySelector('[data-tpl-prop="variable_source"]');
                const keySelect = varBox.querySelector('[data-tpl-prop="variable_key"]');
                const modeSelect = varBox.querySelector('[data-tpl-prop="display_mode"]');
                const iconSelect = varBox.querySelector('[data-tpl-prop="icon_style"]');
                const weatherIconModeSelect = varBox.querySelector('[data-tpl-prop="weather_icon_mode"]');
                if (sourceSelect) sourceSelect.value = props.variable_source || 'weather';
                if (keySelect) keySelect.value = props.variable_key || (el.type === 'variable_icon' ? 'weather_icon' : 'current_temp');
                if (modeSelect) modeSelect.value = props.display_mode || (el.type === 'variable_icon' ? 'weather_icon' : 'text');
                if (iconSelect) iconSelect.value = props.icon_style || 'default';
                if (weatherIconModeSelect) weatherIconModeSelect.value = props.weather_icon_mode || 'default';
                varBox.querySelectorAll('[data-tpl-prop]').forEach(inp => {
                    inp.oninput = () => {
                        const k = inp.dataset.tplProp;
                        const v = inp.type === 'checkbox' ? inp.checked : (inp.type === 'number' ? Number(inp.value)||0 : inp.value);
                        if (k === 'day_offset') el.props.weather_day_offset = v;
                        el.props[k] = v;
                        if (k === 'variable_source') {
                            if (v === 'weather') { el.props.variable_key = el.type === 'variable_icon' ? 'weather_icon' : 'current_temp'; el.props.display_mode = el.type === 'variable_icon' ? 'weather_icon' : 'text'; }
                            if (v === 'traffic') { el.props.variable_key = 'traffic_summary'; el.props.display_mode = 'text'; }
                            if (v === 'date') { el.props.variable_key = 'full_date'; el.props.display_mode = 'text'; }
                            if (v === 'calendar') { el.props.variable_key = 'calendar_event_title'; el.props.display_mode = 'text'; }
                            this._renderTemplateCanvas();
                            this._renderTemplateElementProps();
                            return;
                        }
                        if (k === 'variable_key') {
                            const weatherKeys = ['current_temp','high_temp','low_temp','weather_icon','weather_description','weather-alerts','weather-alert-code','morning_weather_summary','morning_weather_condition','morning_weather_until','precip_chance','wind_speed'];
                            const trafficKeys = ['traffic_summary','traffic_incidents','traffic_crashes_closures','traffic_closures','traffic_delays','traffic_event_road','traffic_event_direction','traffic_event_description','traffic_event_category','traffic_event_distance','traffic_event_map'];
                            const calendarKeys = ['calendar_event_title','calendar_event_time','calendar_event_date','calendar_event_location'];
                            if (weatherKeys.includes(v)) el.props.variable_source = 'weather';
                            else if (trafficKeys.includes(v)) el.props.variable_source = 'traffic';
                            else if (calendarKeys.includes(v)) el.props.variable_source = 'calendar';
                            el.props.display_mode = v === 'weather_icon' ? 'weather_icon' : 'text';
                            this._renderTemplateCanvas();
                            this._renderTemplateElementProps();
                            return;
                        }
                        this._renderTemplateCanvas();
                        this._updateRawPropsView && this._updateRawPropsView();
                    };
                });
            } else {
                varBox.innerHTML = '';
            }
        }
        setDetailsOpen('tpl-variable-section', isVariable);

        // ── Image fields ──
        const imgBox = document.getElementById('tpl-image-props');
        const isImage = el.type === 'image';
        if (imgBox) {
            if (isImage && this._tplIsLabelMode()) {
                imgBox.innerHTML = `<div class="tpl-element-row full"><label>Image URL<input type="text" id="insp-src" data-tpl-prop="url" value="${esc(props.url || props.src || '')}"></label></div>`;
                const src = imgBox.querySelector('#insp-src');
                if (src) src.onchange = () => { el.props.url = src.value; el.props.src = src.value; this._renderTemplateCanvas(); if (window.TemplatesPage && TemplatesPage.markLabelDirty) TemplatesPage.markLabelDirty(); };
            } else if (isImage) {
                const currentImageUrl = String(props.url || '');
                const embeddedImage = currentImageUrl.startsWith('data:image/');
                const imageUrlValue = embeddedImage ? '' : currentImageUrl;
                imgBox.innerHTML = `
                  <div class="tpl-element-row full"><label>Image URL<input type="text" data-tpl-prop="url" value="${esc(imageUrlValue)}" placeholder="${embeddedImage ? 'Embedded image (upload to replace)' : '/uploads/example.png'}"></label></div>
                  <div class="tpl-element-row full"><input type="file" data-tpl-image-upload accept="image/png,image/jpeg,image/gif,image/webp" style="display:none"><button type="button" class="btn btn-secondary btn-sm" data-tpl-image-upload-btn>⬆ Embed image</button><span class="tpl-inline-status" data-tpl-image-upload-status>${embeddedImage ? 'Embedded image stored in this template.' : ''}</span></div>
                  <div class="tpl-element-row full"><label>Scaling<select data-tpl-prop="fit"><option value="contain" ${(!props.fit || props.fit === 'contain') ? 'selected' : ''}>Fit inside (show entire image)</option><option value="cover" ${props.fit === 'cover' ? 'selected' : ''}>Fill frame (crop if needed)</option><option value="fill" ${props.fit === 'fill' ? 'selected' : ''}>Stretch to fill</option><option value="scale-down" ${props.fit === 'scale-down' ? 'selected' : ''}>Original size, scale down if needed</option><option value="none" ${props.fit === 'none' ? 'selected' : ''}>Original size</option></select></label></div>
                  <div class="tpl-element-row"><label>All Corners<input type="number" min="0" max="999" data-tpl-prop="radius" value="${Number(props.radius??0)||0}"></label></div>
                  <div class="tpl-element-row"><label>Top Left<input type="number" min="0" max="999" data-tpl-prop="radius_tl" value="${Number(props.radius_tl??props.radius??0)||0}"></label><label>Top Right<input type="number" min="0" max="999" data-tpl-prop="radius_tr" value="${Number(props.radius_tr??props.radius??0)||0}"></label></div>
                  <div class="tpl-element-row"><label>Bottom Left<input type="number" min="0" max="999" data-tpl-prop="radius_bl" value="${Number(props.radius_bl??props.radius??0)||0}"></label><label>Bottom Right<input type="number" min="0" max="999" data-tpl-prop="radius_br" value="${Number(props.radius_br??props.radius??0)||0}"></label></div>
                `;
                const imageUpload = imgBox.querySelector('[data-tpl-image-upload]');
                const imageUploadButton = imgBox.querySelector('[data-tpl-image-upload-btn]');
                const imageUploadStatus = imgBox.querySelector('[data-tpl-image-upload-status]');
                if (imageUpload && imageUploadButton) {
                    imageUploadButton.onclick = () => imageUpload.click();
                    imageUpload.onchange = async () => {
                        const file = imageUpload.files && imageUpload.files[0];
                        imageUpload.value = '';
                        if (!file) return;
                        try {
                            const MAX_EMBEDDED_IMAGE_BYTES = 2 * 1024 * 1024;
                            const allowedImageTypes = ['image/png', 'image/jpeg', 'image/gif', 'image/webp'];
                            if (!allowedImageTypes.includes(String(file.type || '').toLowerCase())) throw new Error('Use a PNG, JPG, GIF, or WebP image.');
                            if (file.size > MAX_EMBEDDED_IMAGE_BYTES) throw new Error('Embedded images must be 2 MB or smaller.');
                            if (imageUploadStatus) imageUploadStatus.textContent = 'Embedding…';
                            const dataUrl = await new Promise((resolve, reject) => {
                                const reader = new FileReader();
                                reader.onerror = () => reject(new Error('Could not read the image file.'));
                                reader.onload = () => resolve(String(reader.result || ''));
                                reader.readAsDataURL(file);
                            });
                            if (!dataUrl.startsWith('data:image/')) throw new Error('The selected file did not produce an image.');
                            el.props.url = dataUrl;
                            const urlInput = imgBox.querySelector('[data-tpl-prop="url"]');
                            if (urlInput) {
                                urlInput.value = '';
                                urlInput.placeholder = 'Embedded image (upload to replace)';
                            }
                            if (imageUploadStatus) imageUploadStatus.textContent = `Embedded in template (${Math.ceil(file.size / 1024)} KB). Save template to keep it.`;
                            this._renderTemplateCanvas();
                            this._updateRawPropsView && this._updateRawPropsView();
                        } catch (err) {
                            if (imageUploadStatus) imageUploadStatus.textContent = `Embed failed: ${err.message}`;
                        }
                    };
                }
                imgBox.querySelectorAll('[data-tpl-prop]').forEach(inp => {
                    const updateImageProp = () => {
                        const k = inp.dataset.tplProp;
                        const v = inp.type === 'number' ? Number(inp.value)||0 : inp.value;
                        el.props[k] = v;
                        if (k === 'radius') { el.props.radius_tl = v; el.props.radius_tr = v; el.props.radius_br = v; el.props.radius_bl = v; }
                        this._renderTemplateCanvas();
                        this._updateRawPropsView && this._updateRawPropsView();
                    };
                    inp.oninput = updateImageProp;
                    inp.onchange = updateImageProp;
                });
            } else {
                imgBox.innerHTML = '';
            }
        }
        setDetailsOpen('tpl-image-section', isImage);

        // ── Shape fields ──
        const shapeBox = document.getElementById('tpl-shape-props');
        const isShape = el.type === 'rectangle';
        if (this._tplIsLabelMode() && el.type === 'rectangle') {
            const shapeBoxLabel = document.getElementById('tpl-shape-props');
            if (shapeBoxLabel) {
                const lineMode = props.shape_mode === 'line' || props.shape === 'line';
                shapeBoxLabel.innerHTML = `<div class="tpl-element-row"><label>Shape<select id="insp-shape" data-tpl-prop="shape_mode"><option value="rectangle" ${lineMode ? '' : 'selected'}>Rectangle</option><option value="line" ${lineMode ? 'selected' : ''}>Line / Divider</option></select></label></div>`
                    + (lineMode
                        ? `<div class="tpl-element-row"><label>Orientation<select id="insp-line-orient" data-tpl-prop="line_orientation"><option value="horizontal" ${(props.line_orientation || 'horizontal') === 'horizontal' ? 'selected' : ''}>Horizontal</option><option value="vertical" ${props.line_orientation === 'vertical' ? 'selected' : ''}>Vertical</option></select></label><label>Thickness<input type="number" min="1" max="100" data-tpl-prop="line_thickness" value="${Number(props.line_thickness == null ? 3 : props.line_thickness)}"></label></div><div class="tpl-element-row"><label>Color<input type="color" data-tpl-prop="color" value="${esc(props.color || '#000000')}"></label></div>`
                        : `<div class="tpl-element-row full"><label><input type="checkbox" id="insp-fill" data-tpl-prop="fill" ${props.fill ? 'checked' : ''}> Fill rectangle</label></div>`);
                const fill = shapeBoxLabel.querySelector('#insp-fill');
                if (fill) fill.onchange = () => { el.props.fill = fill.checked; this._renderTemplateCanvas(); if (window.TemplatesPage && TemplatesPage.markLabelDirty) TemplatesPage.markLabelDirty(); };
                shapeBoxLabel.querySelectorAll('[data-tpl-prop]').forEach((inp) => {
                    inp.onchange = () => {
                        const k = inp.dataset.tplProp;
                        el.props[k] = inp.type === 'number' ? Number(inp.value) || 0 : inp.value;
                        if (k === 'shape_mode') el.props.shape = inp.value;
                        this._renderTemplateCanvas();
                        this._renderTemplateElementProps();
                        if (window.TemplatesPage && TemplatesPage.markLabelDirty) TemplatesPage.markLabelDirty();
                    };
                });
            }
            setDetailsOpen('tpl-shape-section', true);
        }
        if (shapeBox) {
            if (isShape && this._tplIsLabelMode()) {
                // Label rectangles keep the printable fill toggle from the shared inspector.
            } else if (isShape) {
                shapeBox.innerHTML = `
                  <div class="tpl-element-row"><label>Shape<select data-tpl-prop="shape"><option value="rectangle" ${['rectangle','square','rounded'].includes(props.shape || 'rectangle') ? 'selected' : ''}>Rectangle</option><option value="pill" ${props.shape === 'pill' ? 'selected' : ''}>Pill/Capsule</option><option value="circle" ${props.shape === 'circle' ? 'selected' : ''}>Circle/Oval</option><option value="line" ${props.shape === 'line' || props.shape_mode === 'line' ? 'selected' : ''}>Divider Line</option></select></label><label>Color<input type="color" data-tpl-prop="color" value="${esc(props.color||'#1e293b')}"></label></div>
                  ${(props.shape === 'line' || props.shape_mode === 'line') ? `<div class="tpl-element-row"><label>Orientation<select data-tpl-prop="line_orientation"><option value="horizontal" ${(props.line_orientation || 'horizontal') === 'horizontal' ? 'selected' : ''}>Horizontal</option><option value="vertical" ${props.line_orientation === 'vertical' ? 'selected' : ''}>Vertical</option></select></label><label>Thickness<input type="number" min="1" max="100" data-tpl-prop="line_thickness" value="${Number(props.line_thickness == null ? 6 : props.line_thickness)}"></label></div>` : ''}
                  <div class="tpl-element-row"><label>Opacity %<input type="number" min="0" max="100" step="1" data-tpl-prop="opacity" value="${Math.max(0,Math.min(100,Number(props.opacity??100)))}"></label></div>
                  <div class="tpl-element-row"><label>All Corners<input type="number" min="0" data-tpl-prop="radius" value="${Number(props.radius??12)||0}"></label></div>
                  <div class="tpl-element-row"><label>Top Left<input type="number" min="0" data-tpl-prop="radius_tl" value="${Number(props.radius_tl??props.radius??12)||0}"></label><label>Top Right<input type="number" min="0" data-tpl-prop="radius_tr" value="${Number(props.radius_tr??props.radius??12)||0}"></label></div>
                  <div class="tpl-element-row"><label>Bot. Left<input type="number" min="0" data-tpl-prop="radius_bl" value="${Number(props.radius_bl??props.radius??12)||0}"></label><label>Bot. Right<input type="number" min="0" data-tpl-prop="radius_br" value="${Number(props.radius_br??props.radius??12)||0}"></label></div>
                `;
                shapeBox.querySelectorAll('[data-tpl-prop]').forEach(inp => {
                    inp.oninput = () => {
                        const k = inp.dataset.tplProp;
                        const v = inp.type === 'number' ? Number(inp.value)||0 : inp.value;
                        el.props[k] = v;
                        if (k === 'radius') { el.props.radius_tl = v; el.props.radius_tr = v; el.props.radius_br = v; el.props.radius_bl = v; }
                        if (k === 'shape') el.props.shape_mode = v;
                        this._renderTemplateCanvas();
                        if (k === 'shape') this._renderTemplateElementProps();
                        this._updateRawPropsView && this._updateRawPropsView();
                    };
                });
            } else {
                shapeBox.innerHTML = '';
            }
        }
        setDetailsOpen('tpl-shape-section', isShape);

        // ── Repeat fields ──
        const repeatBox = document.getElementById('tpl-repeat-props');
        if (repeatBox) {
            const groupIds = [...new Set((this._tplElements || []).map(item => item.repeat && item.repeat.group).filter(Boolean))];
            const currentGroup = rep.group || '';
            const groupOptions = ['<option value="">No repeat group</option>']
                .concat(groupIds.map(group => `<option value="${esc(group)}" ${group === currentGroup ? 'selected' : ''}>${esc(group)}</option>`))
                .concat([`<option value="__new__">＋ Create new repeat group</option>`]).join('');
            repeatBox.innerHTML = `
              <div class="tpl-field-help">Assign elements to the same repeat group to repeat them together. In the Layout Editor, Weather controls the day count and Calendar controls the event count.</div>
              <div class="tpl-element-row"><label>Repeat group<select data-tpl-repeat="group">${groupOptions}</select></label><label>Direction<select data-tpl-repeat="mode"><option value="none">None</option><option value="rows">Rows</option><option value="columns">Columns</option></select></label></div>
              <div class="tpl-element-row"><label>Repeat order<select data-tpl-repeat="order"><option value="top-down">Top to bottom</option><option value="bottom-up">Bottom to top</option></select></label><label>Default count<input type="number" min="1" max="30" data-tpl-repeat="count" value="${Math.max(1, Number(rep.count)||1)}"></label></div>
              <div class="tpl-element-row"><label>Gap X<input type="number" data-tpl-repeat="gap_x" value="${Number(rep.gap_x)||0}"></label><label>Gap Y<input type="number" data-tpl-repeat="gap_y" value="${Number(rep.gap_y)||0}"></label></div>
              <label class="tpl-checkbox"><input type="checkbox" data-tpl-repeat="hide_if_empty" ${rep.hide_if_empty ? 'checked' : ''}> Hide group when there are no events</label>
              <label class="tpl-checkbox"><input type="checkbox" data-tpl-repeat="preserve_size" ${rep.preserve_size ? 'checked' : ''}> Keep layout size when there are fewer events</label>
            `;
            repeatBox.querySelector('[data-tpl-repeat="mode"]').value = rep.mode || (rep.group ? 'rows' : 'none');
            repeatBox.querySelector('[data-tpl-repeat="order"]').value = rep.order === 'bottom-up' ? 'bottom-up' : 'top-down';
            repeatBox.querySelectorAll('[data-tpl-repeat]').forEach(inp => {
                const updateRepeat = () => {
                    if (!el.repeat) el.repeat = {};
                    const k = inp.dataset.tplRepeat;
                    if (k === 'group') {
                        let group = inp.value;
                        if (group === '__new__') {
                            const used = new Set((this._tplElements || []).map(item => item.repeat && item.repeat.group).filter(Boolean));
                            let n = 1;
                            while (used.has('repeat-group-' + n)) n += 1;
                            group = 'repeat-group-' + n;
                        }
                        if (group) {
                            el.repeat.group = group;
                            if (!el.repeat.mode || el.repeat.mode === 'none') el.repeat.mode = 'rows';
                        } else {
                            delete el.repeat.group;
                            el.repeat.mode = 'none';
                        }
                    } else {
                        const value = (k === 'hide_if_empty' || k === 'preserve_size') ? inp.checked : ((k === 'mode' || k === 'order') ? inp.value : Math.max(k === 'count' ? 1 : 0, Number(inp.value) || 0));
                        el.repeat[k] = value;
                        if (el.repeat.group) {
                            (this._tplElements || []).forEach(item => {
                                if (item !== el && item.repeat && item.repeat.group === el.repeat.group) {
                                    item.repeat[k] = value;
                                }
                            });
                        }
                    }
                    this._renderTemplateCanvas();
                    this._updateRawPropsView && this._updateRawPropsView();
                    this._renderTemplateElementProps();
                };
                inp.oninput = inp.tagName === 'SELECT' ? null : updateRepeat;
                inp.onchange = updateRepeat;
            });
        }
        setDetailsOpen('tpl-repeat-section', !this._tplIsLabelMode());
        const repeatSection = document.getElementById('tpl-repeat-section');
        if (repeatSection) repeatSection.style.display = this._tplIsLabelMode() ? 'none' : '';
        const variableSection = document.getElementById('tpl-variable-section');
        if (variableSection && this._tplIsLabelMode()) variableSection.style.display = 'none';
        else if (variableSection) variableSection.style.display = '';

        // ── Type selector (in position section header) + action buttons ──
        // Update type selector value
        const typeSel = document.querySelector('[data-tpl-el="type"]');
        if (typeSel) typeSel.value = el.type;
        // Wire type change
        document.querySelectorAll('[data-tpl-el="type"]').forEach(sel => {
            sel.onchange = () => {
                el.type = sel.value;
                Object.assign(el, this._templateElementDefaults(sel.value, el.x, el.y), { id: el.id, z: Number(el.z)||0 });
                this._renderTemplateCanvas();
                this._updateRawPropsView && this._updateRawPropsView();
                this._renderTemplateElementProps();
            };
        });
        // Wire action buttons
        const front = document.getElementById('tpl-el-front');
        if (front) front.onclick = () => { this._setTemplateElementLayer(el, 'front'); this._renderTemplateCanvas(); this._updateRawPropsView && this._updateRawPropsView(); };
        const back = document.getElementById('tpl-el-back');
        if (back) back.onclick = () => { this._setTemplateElementLayer(el, 'back'); this._renderTemplateCanvas(); this._updateRawPropsView && this._updateRawPropsView(); };
        const dup = document.getElementById('tpl-el-duplicate');
        if (dup && !dup.onclick) {
            dup.onclick = (e) => {
                e.stopPropagation();
                const el2 = this._selectedTemplateElement();
                if (!el2) { alert('No element selected to duplicate.'); return; }
                const copy = JSON.parse(JSON.stringify(el2));
                copy.id = 'tpl-el-' + Date.now();
                copy.x = this._snapTemplateValue((Number(copy.x)||0) + 20);
                copy.y = this._snapTemplateValue((Number(copy.y)||0) + 20);
                copy.z = this._nextTemplateElementZ();
                this._tplElements.push(copy);
                this._tplSelectedElementId = copy.id;
                this._renderTemplateCanvas();
                this._updateRawPropsView && this._updateRawPropsView();
                this._renderTemplateElementProps();
            };
        }
        const del = document.getElementById('tpl-el-delete');
        if (del && !del.onclick) {
            del.onclick = (e) => {
                e.stopPropagation();
                const el2 = this._selectedTemplateElement();
                if (!el2) return;
                this._tplElements = (this._tplElements||[]).filter(x => x.id !== el2.id);
                this._tplSelectedElementId = null;
                this._renderTemplateCanvas();
                this._updateRawPropsView && this._updateRawPropsView();
                this._renderTemplateElementProps();
            };
        }
        this._tplInspectorElId = el ? el.id : null;
        if (snap && schema && schema.restoreUi) {
            this._tplInspectorRestoring = true;
            schema.restoreUi(inspectorRoot, snap);
            const self = this;
            setTimeout(() => { self._tplInspectorRestoring = false; }, 0);
        }
    },

    updateTemplatePreview() {
        const preview = document.getElementById('tpl-preview');
        if (!preview) return;
        const props = this.collectTemplateProps() || {};
        // The Visual Template Builder should show only the user-configured visual elements.
        // Do not fall back to default weather/calendar iframe renderers here; that made custom
        // templates look like the default template until elements were added or re-rendered.
        this._renderTemplateCanvas();
        this._renderTemplateElementProps();
        const raw = document.getElementById('tpl-raw-props');
        if (raw) raw.textContent = JSON.stringify(props, null, 2);
    },

    _buildPreviewUrl(widgetType, props) {
        // Build a URL to the widget's HTML page with all the relevant props as query params.
        // This is the same format that player.html uses, so the preview shows exactly what the user will see.
        const params = new URLSearchParams();
        switch (widgetType) {
            case 'weather': {
                // Phase 6: the weather add-on's own frame through the generic preview host (was /weather.html).
                const weatherProps = {
                    _widget_type: 'weather',
                    lat: Number(props.lat) || 0,
                    lon: Number(props.lon) || 0,
                    template: props.template || '3day',
                    color: props.color || '#ffffff',
                    accent: props.accent || props.accent_color || '#4a90d9',
                    location: props.location || props.weather_location || '',
                    weather_morning_icon: 'off',
                };
                // Pass custom icons so the preview uses them
                if (this.currentTemplateAssets) {
                    const iconAssets = this.currentTemplateAssets.filter(a => a.kind === 'weather_icon' && a.url);
                    if (iconAssets.length) {
                        const iconMap = {};
                        iconAssets.forEach(a => { iconMap[a.key] = a.url; });
                        weatherProps.custom_icons = iconMap;
                    }
                }
                params.set('addon', 'screentra.weather');
                params.set('widget', 'forecast');
                params.set('props', JSON.stringify(weatherProps));
                return '/addon-preview.html?' + params.toString();
            }
            case 'calendar':
                params.set('template', props.template || 'list');
                params.set('color', props.color || '#ffffff');
                params.set('accent', props.accent || props.accent_color || '#e94560');
                params.set('maxevents', props.max_events || 5);
                params.set('incweather', props.include_weather === 'true' ? 'true' : 'false');
                params.set('lat', props.lat || 0);
                params.set('lon', props.lon || 0);
                return '/calendar.html?' + params.toString();
            case 'clock':
                // Clock widget is simple - inline render
                return null;
            case 'datetime':
                return null;
            case 'text':
                params.set('text', props.text || 'Sample text');
                params.set('color', props.color || '#ffffff');
                params.set('size', props.font_size || 24);
                params.set('weight', props.font_weight || 400);
                params.set('align', props.align || 'center');
                return null; // For now, fallback to inline
            case 'image':
                params.set('url', props.url || '');
                return null;
            case 'video':
                return null;
            case 'webpage':
                params.set('url', props.url || '');
                return null;
            case 'music':
                return null;
            default:
                return null;
        }
    },

    hexToRgb(hex) {
        const m = /^#?([a-f\d]{2})([a-f\d]{2})([a-f\d]{2})$/i.exec(hex);
        if (!m) return null;
        return { r: parseInt(m[1], 16), g: parseInt(m[2], 16), b: parseInt(m[3], 16) };
    },


    _isLocalWeatherIconUrl(url) {
        const value = String(url || '').trim();
        if (!(value.startsWith('/uploads/images/') || value.startsWith('/uploads/icons/'))) return false;
        return !value.includes('..') && !value.includes('\\') && !value.includes('\0');
    },

    _renderAssetsGrid() {
        const grid = document.getElementById('tpl-weather-icons');
        if (!grid) return;
        const WMO = [
            { code: 0, desc: 'Clear' }, { code: 1, desc: 'Mainly clear' }, { code: 2, desc: 'Partly cloudy' }, { code: 3, desc: 'Overcast' },
            { code: 45, desc: 'Fog' }, { code: 48, desc: 'Rime fog' },
            { code: 51, desc: 'Light drizzle' }, { code: 53, desc: 'Moderate drizzle' }, { code: 55, desc: 'Dense drizzle' },
            { code: 61, desc: 'Slight rain' }, { code: 63, desc: 'Moderate rain' }, { code: 65, desc: 'Heavy rain' },
            { code: 71, desc: 'Slight snow' }, { code: 73, desc: 'Moderate snow' }, { code: 75, desc: 'Heavy snow' },
            { code: 80, desc: 'Rain showers' }, { code: 81, desc: 'Heavy showers' }, { code: 82, desc: 'Violent showers' },
            { code: 95, desc: 'Thunderstorm' }, { code: 96, desc: 'Thunder + hail' }, { code: 99, desc: 'Severe thunder' },
        ];
        const currentByKey = {};
        this.currentTemplateAssets.forEach(a => { if (a.kind === 'weather_icon') currentByKey[a.key] = a.url; });
        const currentByKeyN = {};
        this.currentTemplateAssets.forEach(a => { if (a.kind === 'weather_icon_night') currentByKeyN[a.key] = a.url; });
        const dayGrid = document.getElementById('wmo-day-grid');
        const targetGrid = dayGrid || grid;
        targetGrid.innerHTML = WMO.map(w => {
            const url = currentByKey[String(w.code)] || '';
            const isCustom = !!url;
            return `<div class="weather-icon-tile" data-code="${w.code}" style="background:rgba(0,0,0,0.3); padding:0.4rem; border-radius:4px; display:flex; align-items:center; gap:0.4rem; border:1px solid ${isCustom ? 'var(--accent,#4a90d9)' : 'transparent'}; cursor:pointer;">
                <button type="button" class="weather-icon-pick" data-code="${w.code}" title="Upload icon for weather code ${w.code}" style="font-size:1.5rem; flex-shrink:0; min-width:36px; width:36px; height:36px; text-align:center; background:rgba(255,255,255,.06); border:1px solid rgba(255,255,255,.12); border-radius:6px; color:inherit; cursor:pointer; display:flex; align-items:center; justify-content:center; padding:0;">${isCustom ? `<img src="${this.escapeHtml(url)}" style="width:28px; height:28px; object-fit:contain;"  /><span style="display:none;">${this.getWmoEmoji(w.code)}</span>` : this.getWmoEmoji(w.code)}</button>
                <div style="flex:1; min-width:0;">
                    <div style="font-size:0.7rem; color:#aaa;">${w.code} — ${w.desc}</div>
                    <div style="display:flex; align-items:center; gap:.4rem; margin-top:.2rem;">
                        <span style="flex:1; min-width:0; font-size:.7rem; color:${isCustom ? 'var(--accent,#4a90d9)' : '#aaa'}; white-space:nowrap; overflow:hidden; text-overflow:ellipsis;">${isCustom ? 'Custom icon' : 'Default weather icon'}</span>
                        ${isCustom ? `<button type="button" class="btn btn-danger btn-sm weather-icon-delete" data-code="${w.code}" title="Delete custom icon and use the default weather icon" style="padding:.18rem .45rem; font-size:.68rem;">Delete</button>` : ''}
                    </div>
                </div>
            </div>`;
        }).join('');
        // CSP-safe: attach error handler via JS instead of inline onerror attribute
        grid.querySelectorAll('img').forEach(img => {
            img.addEventListener('error', () => {
                img.style.display = 'none';
                const fallback = img.nextElementSibling;
                if (fallback) fallback.style.display = '';
            });
        });
        const setIconUrl = (code, url) => {
            url = String(url || '').trim();
            const status = document.getElementById('tpl-icon-upload-status');
            if (url && !this._isLocalWeatherIconUrl(url)) {
                if (status) status.textContent = 'Use an uploaded local icon path from /uploads/images/ or /uploads/icons/.';
                return false;
            }
            const isNight = String(code).endsWith('_night');
                const realCode = isNight ? String(code).replace('_night', '') : String(code);
                const kind = isNight ? 'weather_icon_night' : 'weather_icon';
                const existing = this.currentTemplateAssets.find(a => a.kind === kind && a.key === realCode);
            if (url) {
                if (existing) { existing.url = url; }
                else { this.currentTemplateAssets.push({ kind: kind, key: realCode, url, preset_id: this.currentTemplateId || '' }); }
            } else if (existing) {
                if (existing.id) {
                    this.removedTemplateAssetIds = Array.from(new Set([...(this.removedTemplateAssetIds || []), existing.id]));
                }
                this.currentTemplateAssets = this.currentTemplateAssets.filter(a => a !== existing);
            }
            this._updateRawPropsView();
            this._renderTemplateCanvas();
            return true;
        };
        const openUploadForCode = (code) => {
            this._pendingWeatherIconCode = String(code);
            const status = document.getElementById('tpl-icon-upload-status');
            if (status) status.textContent = `Upload icon for code ${code}`;
            const file = document.getElementById('tpl-icon-upload');
            if (file) file.click();
        };
        // Wire click-to-upload on each icon/tile.
        grid.querySelectorAll('.weather-icon-pick').forEach(btn => btn.onclick = (ev) => { ev.preventDefault(); ev.stopPropagation(); openUploadForCode(btn.dataset.code); });
        // Populate night grid with existing night icons
        const nightGrid = document.getElementById('wmo-night-grid');
        if (nightGrid) {
            nightGrid.innerHTML = WMO.map(w => {
                const nkey = String(w.code) + '_night';
                const nurl = (currentByKeyN || {})[nkey] || '';
                const nisCustom = !!nurl;
                return `<div class="weather-icon-tile" data-code="${w.code}_night" style="background:rgba(0,0,0,0.3);padding:0.4rem;border-radius:4px;display:flex;align-items:center;gap:0.4rem;border:1px solid ${nisCustom?'var(--accent,#4a90d9)':'transparent'};cursor:pointer;">
                    <button type="button" class="weather-icon-pick" data-code="${w.code}_night" title="Night icon for ${w.code}" style="font-size:1.5rem;flex-shrink:0;min-width:36px;width:36px;height:36px;text-align:center;background:rgba(255,255,255,.06);border:1px solid rgba(255,255,255,.12);border-radius:6px;color:inherit;cursor:pointer;display:flex;align-items:center;justify-content:center;padding:0;">${nisCustom?`<img src="${this.escapeHtml(nurl)}" style="width:28px;height:28px;object-fit:contain;"  /><span style="display:none;">🌙</span>`:'<span style="font-size:1.4rem;">🌙</span>'}</button>
                    <div style="flex:1;min-width:0;"><div style="font-size:0.7rem;color:#aaa;">${w.code} ${w.desc} (night)</div><div style="font-size:.7rem;color:${nisCustom?'var(--accent,#4a90d9)':'#aaa'};">${nisCustom?'Custom night':'Default night'}</div></div>
                    ${nisCustom?`<button type="button" class="btn btn-danger btn-sm weather-icon-delete" data-code="${w.code}_night" title="Delete" style="padding:.18rem .45rem;font-size:.68rem;">Delete</button>`:''}
                </div>`;
            }).join('');
        }
        // Wire day/night tab toggle
        const nightTabBtn = document.getElementById('wmo-night-tab');
        const dayTabBtn = document.getElementById('wmo-day-tab');
        const dayGridEl = document.getElementById('wmo-day-grid');
        if (nightTabBtn && dayTabBtn) {
            nightTabBtn.addEventListener('click', () => {
                nightTabBtn.style.opacity = '1';
                dayTabBtn.style.opacity = '0.5';
                if (dayGridEl) dayGridEl.style.display = 'none';
                if (nightGrid) nightGrid.style.display = '';
                const status = document.getElementById('tpl-icon-upload-status');
                if (status) status.textContent = 'Night icons — uploaded here, shown after 7pm.';
            });
            dayTabBtn.addEventListener('click', () => {
                dayTabBtn.style.opacity = '1';
                nightTabBtn.style.opacity = '0.5';
                if (dayGridEl) dayGridEl.style.display = '';
                if (nightGrid) nightGrid.style.display = 'none';
                const status = document.getElementById('tpl-icon-upload-status');
                if (status) status.textContent = '';
            });
        }
        grid.querySelectorAll('.weather-icon-tile').forEach(tile => tile.onclick = (ev) => {
            if (ev.target && ev.target.closest && ev.target.closest('.weather-icon-delete')) return;
            openUploadForCode(tile.dataset.code);
        });
        // Delete custom icon overrides and fall back to the built-in/default WMO icon.
        grid.querySelectorAll('.weather-icon-delete').forEach(btn => {
            btn.onclick = (ev) => {
                ev.preventDefault();
                ev.stopPropagation();
                const code = btn.dataset.code;
                const status = document.getElementById('tpl-icon-upload-status');
                if (setIconUrl(code, '')) {
                    if (status) status.textContent = `Custom icon deleted for code ${code}. Save template to keep the default icon.`;
                    this._renderAssetsGrid();
                }
            };
        });
        const uploadBtn = document.getElementById('tpl-icon-upload-btn');
        if (uploadBtn) uploadBtn.onclick = () => {
            const code = this._pendingWeatherIconCode || (WMO[0] && String(WMO[0].code));
            openUploadForCode(code);
        };
        const uploadInput = document.getElementById('tpl-icon-upload');
        if (uploadInput && !uploadInput.dataset.tplWeatherUploadWired) {
            uploadInput.dataset.tplWeatherUploadWired = '1';
            uploadInput.onchange = async () => {
                const file = uploadInput.files && uploadInput.files[0];
                uploadInput.value = '';
                if (!file) return;
                const code = this._pendingWeatherIconCode;
                const status = document.getElementById('tpl-icon-upload-status');
                if (!code) { if (status) status.textContent = 'Pick a weather code first.'; return; }
                try {
                    if (status) status.textContent = `Uploading icon for code ${code}...`;
                    const entry = await API.uploadFile('images', file);
                    setIconUrl(code, entry.url);
                    if (status) status.textContent = `Icon uploaded for code ${code}. Save template to keep it.`;
                    this._renderAssetsGrid();
                } catch (err) {
                    if (status) status.textContent = `Upload failed: ${err.message}`;
                }
            };
        }
    },
    // Backward-compat alias (old name)
    renderWeatherIconGrid() { this._renderAssetsGrid(); },

    getWmoEmoji(code) {
        const map = { 0:'☀️', 1:'🌤️', 2:'⛅', 3:'☁️', 45:'🌫️', 48:'🌫️', 51:'🌦️', 53:'🌦️', 55:'🌦️', 61:'🌧️', 63:'🌧️', 65:'🌧️', 71:'❄️', 73:'❄️', 75:'❄️', 80:'🌦️', 81:'🌧️', 82:'🌧️', 95:'⛈️', 96:'⛈️', 99:'⛈️' };
        return map[code] || '❓';
    },

    async downloadTemplate(presetId) {
        if (!presetId) {
            alert('Save the template first to download it.');
            return;
        }
        // Use a native navigation download instead of fetch->Blob->synthetic click.
        // The browser handles Content-Disposition, cookies, and filename correctly,
        // and this avoids popup/download blocking on some display/browser configs.
        window.location.href = API.exportWidgetPresetUrl(presetId);
    },

};

// Boot
document.addEventListener('DOMContentLoaded', () => App.init());


// Connected Clients process check + error log + downloadable report
// Captures every load / search / assignment / command action result so users
// can download a report from the server UI.
(function extendConnectedClientsDiagnostics(){
  if (typeof App === 'undefined') return;
  if (!App._clientDiagnostics) {
    App._clientDiagnostics = {
      // Each entry: { ts, action, status, detail, durationMs, clientId, info }
      events: [],
      // Cap retained events so the UI log doesn't grow unbounded.
      maxEvents: 500,
      // Per-process checks. lastCheckAt is used to throttle UI polling.
      lastCheckAt: null,
      lastReport: null,
      errors: 0,
      warnings: 0,
      checksRun: 0,
    };
    App.clientDiagnostics = {
      log(action, status, detail, extra) {
        const entry = {
          ts: new Date().toISOString(),
          action: String(action || ''),
          status: String(status || 'info'),
          detail: typeof detail === 'string' ? detail : (() => { try { return JSON.stringify(detail); } catch (_e) { return String(detail); } })(),
          clientId: extra && extra.clientId ? String(extra.clientId) : null,
          durationMs: extra && Number.isFinite(extra.durationMs) ? extra.durationMs : null,
        };
        const diag = App._clientDiagnostics;
        diag.events.push(entry);
        if (diag.events.length > diag.maxEvents) {
          diag.events.splice(0, diag.events.length - diag.maxEvents);
        }
        if (entry.status === 'error') diag.errors++;
        else if (entry.status === 'warning') diag.warnings++;
        try {
          if (typeof console !== 'undefined') {
            const fn = entry.status === 'error' ? console.error
              : entry.status === 'warning' ? console.warn
              : console.info;
            fn('[client-diag]', entry.action, entry.status, entry.detail || '', entry);
          }
        } catch (_e) {}
      },
      async runChecks() {
        const diag = App._clientDiagnostics;
        const startedAt = Date.now();
        const report = {
          generatedAt: new Date().toISOString(),
          browser: {
            ua: (typeof navigator !== 'undefined' && navigator.userAgent) || '',
            onLine: (typeof navigator !== 'undefined' && navigator.onLine) !== false,
            location: (typeof window !== 'undefined' && window.location) ? window.location.origin : '',
          },
          api: {},
          checks: [],
          clients: {
            known: Array.isArray(App._lastClients) ? App._lastClients.length : 0,
            online: 0,
            stale: 0,
            offline: 0,
            candidates: 0,
          },
          errors: 0,
          warnings: 0,
          eventCount: diag.events.length,
        };
        let passed = 0, failed = 0, warned = 0;
        const safeCheck = async (name, fn) => {
          const t0 = Date.now();
          try {
            const out = await fn();
            const dur = Date.now() - t0;
            const ok = !!(out && out.ok !== false);
            const status = ok ? 'pass' : 'warn';
            const entry = { name, status, durationMs: dur, detail: out && out.detail ? out.detail : (out && out.note ? out.note : null) };
            report.checks.push(entry);
            if (ok) passed++; else warned++;
            App.clientDiagnostics.log('check:' + name, status, entry.detail || '', { durationMs: dur });
            return entry;
          } catch (e) {
            const dur = Date.now() - t0;
            const entry = { name, status: 'fail', durationMs: dur, detail: e && e.message ? e.message : String(e) };
            report.checks.push(entry);
            failed++;
            App.clientDiagnostics.log('check:' + name, 'error', entry.detail, { durationMs: dur });
            return entry;
          }
        };
        await safeCheck('auth-token', async () => {
          const tok = (typeof localStorage !== 'undefined') ? (localStorage.getItem('signage.authToken') || localStorage.getItem('ripley.authToken') || '') : '';
          return { ok: !!tok, detail: tok ? 'token present in localStorage' : 'no auth token in localStorage' };
        });
        await safeCheck('server-reachable', async () => {
          try {
            const r = await fetch('/api/version', { cache: 'no-store' });
            report.api.version = { status: r.status, ok: r.ok };
            return { ok: r.ok, detail: `/api/version HTTP ${r.status}` };
          } catch (e) {
            return { ok: false, detail: 'fetch failed: ' + (e && e.message ? e.message : String(e)) };
          }
        });
        await safeCheck('clients-list', async () => {
          try {
            const r = await fetch('/api/clients', { cache: 'no-store' });
            report.api.clients = { status: r.status, ok: r.ok };
            if (!r.ok) return { ok: false, detail: `/api/clients HTTP ${r.status}` };
            const arr = await readAppJsonBounded(r);
            report.clients.known = Array.isArray(arr) ? arr.length : 0;
            for (const c of (arr || [])) {
              const s = (c && c.status || '').toLowerCase();
              if (s === 'online') report.clients.online++;
              else if (s === 'stale') report.clients.stale++;
              else if (s === 'offline') report.clients.offline++;
              if (c && c.enrolled === false) report.clients.candidates++;
            }
            return { ok: true, detail: `${report.clients.known} client(s) known` };
          } catch (e) {
            return { ok: false, detail: 'fetch failed: ' + (e && e.message ? e.message : String(e)) };
          }
        });
        await safeCheck('clients-search', async () => {
          try {
            const r = await fetch('/api/clients/search', { cache: 'no-store' });
            report.api.clientsSearch = { status: r.status, ok: r.ok };
            if (!r.ok) return { ok: false, detail: `/api/clients/search HTTP ${r.status}` };
            return { ok: true, detail: 'client detection search endpoint reachable' };
          } catch (e) {
            return { ok: false, detail: 'fetch failed: ' + (e && e.message ? e.message : String(e)) };
          }
        });
        await safeCheck('layouts-cache', async () => {
          const layouts = App._clientLayouts || [];
          return { ok: Array.isArray(layouts), detail: `${layouts.length} layout(s) cached for assignment dropdown` };
        });
        await safeCheck('last-render', async () => {
          if (!diag.lastReport || !diag.lastReport.generatedAt) return { ok: true, detail: 'no prior report (first run)' };
          return { ok: true, detail: 'previous run at ' + diag.lastReport.generatedAt };
        });
        report.totals = { passed, warned, failed, durationMs: Date.now() - startedAt };
        report.errors = diag.errors;
        report.warnings = diag.warnings;
        report.eventCount = diag.events.length;
        diag.lastCheckAt = new Date().toISOString();
        diag.lastReport = report;
        diag.checksRun++;
        return report;
      },
      downloadReport() {
        const diag = App._clientDiagnostics;
        const report = diag.lastReport || { generatedAt: new Date().toISOString(), note: 'no checks have been run yet' };
        const payload = {
          report,
          events: diag.events.slice(),
          totals: { errors: diag.errors, warnings: diag.warnings, eventCount: diag.events.length, checksRun: diag.checksRun },
        };
        const text = JSON.stringify(payload, null, 2);
        const ts = new Date().toISOString().replace(/[:.]/g, '-');
        const filename = `ripley-client-diagnostics-${ts}.json`;
        const blob = new Blob([text], { type: 'application/json' });
        const url = URL.createObjectURL(blob);
        const a = document.createElement('a');
        a.href = url;
        a.download = filename;
        document.body.appendChild(a);
        a.click();
        setTimeout(() => { try { URL.revokeObjectURL(url); a.remove(); } catch (_e) {} }, 1500);
        App.clientDiagnostics.log('report:download', 'info', filename);
        return filename;
      },
      async uploadReport() {
        // Optional: POST the latest report to the server so it can be archived.
        const diag = App._clientDiagnostics;
        const report = diag.lastReport || { generatedAt: new Date().toISOString() };
        const payload = { report, events: diag.events.slice() };
        try {
          const r = await fetch('/api/clients/diagnostics', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
          });
          const ok = r.ok;
          App.clientDiagnostics.log('report:upload', ok ? 'info' : 'error', `/api/clients/diagnostics HTTP ${r.status}`);
          return { ok, status: r.status };
        } catch (e) {
          App.clientDiagnostics.log('report:upload', 'error', 'fetch failed: ' + (e && e.message ? e.message : String(e)));
          return { ok: false, error: e && e.message ? e.message : String(e) };
        }
      },
      clear() {
        const diag = App._clientDiagnostics;
        diag.events = [];
        diag.errors = 0;
        diag.warnings = 0;
        diag.lastReport = null;
        App.clientDiagnostics.log('diagnostics:clear', 'info', 'cleared');
      },
    };
  }
})();

// Connected Clients settings panel
(function extendConnectedClientsPanel(){
  if (typeof App === 'undefined' || typeof API === 'undefined') return;
  API.getConnectedClients = async function(search=false) {
    const params = new URLSearchParams();
    const filters = (typeof App !== 'undefined' && App._clientFilters) ? App._clientFilters : {};
    const site = String(filters.site || '').trim();
    const building = String(filters.building || '').trim();
    if (site) params.set('site', site);
    if (building) params.set('building', building);
    const query = params.toString();
    const path = search ? '/api/clients/search' : '/api/clients';
    const res = await fetch(query ? `${path}?${query}` : path);
    if (!res.ok) throw new Error('Failed to fetch connected clients');
    return readAppJsonBounded(res);
  };

  API.setClientSiteTags = async function(clientId, site, building) {
    const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/site-tags`, {
      method: 'PATCH',
      headers: {'Content-Type': 'application/json'},
      body: JSON.stringify({ site: site ?? '', building: building ?? '' }),
    });
    const body = await readAppJsonBounded(res).catch(() => ({}));
    if (!res.ok) throw new Error(body.error || body || `HTTP ${res.status}`);
    return body;
  };

  App.loadConnectedClientsPage = async function(){
    this.wireConnectedClientsPanel();
    if (typeof this.wireClientReleasesPanel === 'function') this.wireClientReleasesPanel();
    await this.loadConnectedClients(false);
    if (typeof this.loadClientReleasesPanel === 'function') await this.loadClientReleasesPanel();
    this.startDiscoveredClientsRefresh();
  };

  App.discoveredClientsPanelVisible = function(){
    const page = document.getElementById('page-displays');
    return !!(page && page.classList.contains('active'));
  };

  App.stopDiscoveredClientsRefresh = function(){
    if (this._discoveredClientsTimer) {
      clearInterval(this._discoveredClientsTimer);
      this._discoveredClientsTimer = null;
    }
  };

  App.startDiscoveredClientsRefresh = function(){
    this.stopDiscoveredClientsRefresh();
    if (!this.discoveredClientsPanelVisible()) return;
    this.refreshDiscoveredClients();
    this._discoveredClientsTimer = setInterval(() => {
      if (!this.discoveredClientsPanelVisible()) {
        this.stopDiscoveredClientsRefresh();
        return;
      }
      this.refreshDiscoveredClients();
    }, 3000);
  };

  App.formatDiscoveredAge = function(seconds){
    const age = Number(seconds);
    if (!Number.isFinite(age) || age < 0) return 'just now';
    if (age < 5) return 'just now';
    if (age < 60) return `${Math.floor(age)}s ago`;
    const minutes = Math.floor(age / 60);
    return `${minutes}m ago`;
  };

  App.renderDiscoveredClients = function(clients){
    const list = document.getElementById('discovered-clients-list');
    if (!list) return;
    const esc = (v) => String(v ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
    if (!clients || !clients.length) {
      list.innerHTML = '<div class="client-empty">No unadopted players are announcing right now.</div>';
      return;
    }
    list.innerHTML = clients.map(client => {
      const age = client.last_seen_age_seconds != null
        ? client.last_seen_age_seconds
        : 0;
      return `<div class="discovered-client-row" data-client-id="${esc(client.client_id)}">
        <div>
          <div class="discovered-client-name">${esc(client.hostname || client.client_id)}</div>
          <div class="discovered-client-meta">${esc(client.client_id)} · v${esc(client.client_version || 'unknown')}</div>
        </div>
        <div>
          <div class="discovered-client-meta">${esc(client.ip || '—')}</div>
          <div class="discovered-client-age">Last seen: ${esc(this.formatDiscoveredAge(age))}</div>
        </div>
        <div class="discovered-client-actions">
          <button type="button" class="btn btn-primary btn-sm discovered-client-adopt" data-client-id="${esc(client.client_id)}" data-hostname="${esc(client.hostname || '')}" data-ip="${esc(client.ip || '')}">Adopt</button>
          <button type="button" class="btn btn-secondary btn-sm discovered-client-dismiss" data-client-id="${esc(client.client_id)}">Dismiss</button>
        </div>
      </div>`;
    }).join('');
    list.querySelectorAll('.discovered-client-dismiss').forEach(btn => {
      btn.addEventListener('click', async (event) => {
        event.preventDefault();
        const clientId = btn.getAttribute('data-client-id');
        if (!clientId) return;
        btn.disabled = true;
        try {
          await API.dismissDiscoveredClient(clientId);
          await this.refreshDiscoveredClients();
        } catch (error) {
          btn.disabled = false;
          list.insertAdjacentHTML('afterbegin', `<div class="client-empty">Could not dismiss client: ${esc(error && error.message ? error.message : error)}</div>`);
        }
      });
    });
    list.querySelectorAll('.discovered-client-adopt').forEach(btn => {
      btn.addEventListener('click', (event) => {
        event.preventDefault();
        this.openDiscoveredAdoptDialog({
          client_id: btn.getAttribute('data-client-id'),
          hostname: btn.getAttribute('data-hostname'),
          ip: btn.getAttribute('data-ip'),
        });
      });
    });
  };

  App.setDiscoveredAdoptStatus = function(message, kind){
    const status = document.getElementById('discovered-adopt-status');
    if (!status) return;
    if (!message) {
      status.hidden = true;
      status.textContent = '';
      status.className = 'discovered-adopt-status';
      return;
    }
    status.hidden = false;
    status.textContent = message;
    status.className = `discovered-adopt-status ${kind === 'ok' ? 'ok' : 'err'}`;
  };

  App.closeDiscoveredAdoptDialog = function(){
    const modal = document.getElementById('discovered-adopt-modal');
    if (modal) modal.hidden = true;
    this._discoveredAdoptClient = null;
    this.setDiscoveredAdoptStatus('', '');
  };

  App.openDiscoveredAdoptDialog = function(client){
    const modal = document.getElementById('discovered-adopt-modal');
    if (!modal || !client || !client.client_id) return;
    this._discoveredAdoptClient = client;
    const setText = (id, value) => {
      const el = document.getElementById(id);
      if (el) el.textContent = value || '—';
    };
    setText('discovered-adopt-hostname', client.hostname);
    setText('discovered-adopt-ip', client.ip);
    setText('discovered-adopt-client-id', client.client_id);
    setText('discovered-adopt-ca', this._discoveredCaSha256 || 'Not available');
    const input = document.getElementById('discovered-adopt-code');
    if (input) input.value = '';
    const siteInput = document.getElementById('discovered-adopt-site');
    const buildingInput = document.getElementById('discovered-adopt-building');
    if (siteInput) siteInput.value = '';
    if (buildingInput) buildingInput.value = '';
    this.setDiscoveredAdoptStatus('', '');
    modal.hidden = false;
    if (input) input.focus();
    if (!modal.dataset.wired) {
      modal.dataset.wired = '1';
      const close = () => this.closeDiscoveredAdoptDialog();
      document.getElementById('discovered-adopt-close')?.addEventListener('click', close);
      document.getElementById('discovered-adopt-cancel')?.addEventListener('click', close);
      document.getElementById('discovered-adopt-submit')?.addEventListener('click', () => this.submitDiscoveredAdopt());
      input?.addEventListener('keydown', (event) => {
        if (event.key === 'Enter') {
          event.preventDefault();
          this.submitDiscoveredAdopt();
        }
      });
    }
  };

  App.discoveredAdoptTagError = function(value, field){
    const text = String(value || '');
    if ([...text].some(ch => ch.charCodeAt(0) < 32 || ch.charCodeAt(0) === 127)) {
      return `${field} cannot contain control characters.`;
    }
    if ([...text].length > 64) return `${field} must be at most 64 characters.`;
    return '';
  };

  App.discoveredAdoptErrorMessage = function(error){
    const status = error && error.status;
    const text = String((error && error.message) || error || '');
    if (status === 429 || /rate limit/i.test(text)) return 'Too many adoption attempts. Wait and try again.';
    if (status === 423 || /locked out/i.test(text)) return 'The player is locked out after repeated wrong codes. Wait for the on-screen code to rotate.';
    if (status === 409 || /busy/i.test(text)) return 'The player is busy with another adoption session.';
    if (/wrong pairing code|confirm_failed|key confirmation/i.test(text)) return 'Wrong pairing code. Check the 6-digit code on the player screen.';
    if (status === 502 || /unreachable/i.test(text)) return 'Could not reach the player. Confirm it is still announcing on the LAN.';
    if (status === 503 || /maintenance_read_only/i.test(text)) return 'The server is in read-only maintenance. Adoption is paused.';
    if (/6 digits/i.test(text)) return 'Enter the 6-digit pairing code shown on the player.';
    if (/site cannot contain|building cannot contain|site must be at most|building must be at most/i.test(text)) {
      return text;
    }
    return text || 'Adoption failed.';
  };

  App.submitDiscoveredAdopt = async function(){
    const client = this._discoveredAdoptClient;
    const input = document.getElementById('discovered-adopt-code');
    const submit = document.getElementById('discovered-adopt-submit');
    if (!client || !client.client_id) return;
    const code = String(input && input.value ? input.value : '').trim();
    if (!/^\d{6}$/.test(code)) {
      this.setDiscoveredAdoptStatus('Enter the 6-digit pairing code shown on the player.', 'err');
      return;
    }
    const site = String(document.getElementById('discovered-adopt-site')?.value || '').trim();
    const building = String(document.getElementById('discovered-adopt-building')?.value || '').trim();
    const tagError = this.discoveredAdoptTagError(site, 'Site') || this.discoveredAdoptTagError(building, 'Building');
    if (tagError) {
      this.setDiscoveredAdoptStatus(tagError, 'err');
      return;
    }
    if (submit) submit.disabled = true;
    this.setDiscoveredAdoptStatus('Adopting…', 'ok');
    try {
      await API.adoptDiscoveredClient(client.client_id, code, { site, building });
      this.setDiscoveredAdoptStatus('Adoption succeeded. Waiting for the player to check in.', 'ok');
      await this.refreshDiscoveredClients();
    } catch (error) {
      this.setDiscoveredAdoptStatus(this.discoveredAdoptErrorMessage(error), 'err');
    } finally {
      if (submit) submit.disabled = false;
    }
  };

  App.refreshDiscoveredClients = async function(){
    const panel = document.getElementById('discovered-clients-panel');
    const list = document.getElementById('discovered-clients-list');
    if (!panel || !list) return;
    if (!this.discoveredClientsPanelVisible()) {
      this.stopDiscoveredClientsRefresh();
      return;
    }
    try {
      const status = await fetch('/api/auth/status');
      const session = status.ok ? await readAppJsonBounded(status, 64 * 1024) : null;
      if (!session || session.role !== 'admin') {
        panel.hidden = true;
        this.stopDiscoveredClientsRefresh();
        return;
      }
      panel.hidden = false;
      const payload = await API.getDiscoveredClients();
      if (!this.discoveredClientsPanelVisible()) return;
      const clients = Array.isArray(payload) ? payload : (payload && Array.isArray(payload.clients) ? payload.clients : []);
      this._discoveredCaSha256 = payload && !Array.isArray(payload) ? (payload.ca_sha256 || '') : '';
      this.renderDiscoveredClients(clients);
    } catch (error) {
      if (error && error.status === 403) {
        panel.hidden = true;
        this.stopDiscoveredClientsRefresh();
        return;
      }
      const esc = (v) => String(v ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
      panel.hidden = false;
      list.innerHTML = `<div class="client-empty">Failed to load discovered clients: ${esc(error && error.message ? error.message : error)}</div>`;
    }
  };

  App.wireConnectedClientsPanel = function(){
    const btn = document.getElementById('btn-client-search');
    if (btn && !btn.dataset.wired) {
      btn.dataset.wired = '1';
      btn.onclick = () => this.loadConnectedClients(true);
    }
    this.wireClientSiteFilters();
  };

  App.clientSiteTagLabel = function(value){
    const text = String(value ?? '').trim();
    return text || 'Untagged';
  };

  App.clientSiteTagsHtml = function(client){
    const esc = (v) => String(v ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
    const site = String(client && client.site || '').trim();
    const building = String(client && client.building || '').trim();
    return `<div class="client-site-tags">
        <span class="client-site-tag${site ? '' : ' is-empty'}"><span>Site</span>${esc(site || 'Untagged')}</span>
        <span class="client-site-tag${building ? '' : ' is-empty'}"><span>Building</span>${esc(building || 'Untagged')}</span>
      </div>
      <div class="client-site-edit">
        <label>Site<input type="text" class="client-site-input" maxlength="64" value="${esc(site)}" placeholder="Site"></label>
        <label>Building<input type="text" class="client-building-input" maxlength="64" value="${esc(building)}" placeholder="Building"></label>
        <button type="button" class="btn btn-secondary btn-sm client-site-save">Save tags</button>
      </div>`;
  };

  App.wireClientSiteTagEditors = function(clients){
    const list = document.getElementById('connected-clients-list');
    if (!list) return;
    list.querySelectorAll('.client-card').forEach(card => {
      const save = card.querySelector('.client-site-save');
      if (!save || save.dataset.wired === '1') return;
      save.dataset.wired = '1';
      save.addEventListener('click', async (event) => {
        event.stopPropagation();
        const clientId = card.dataset.clientId;
        if (!clientId) return;
        const site = card.querySelector('.client-site-input')?.value ?? '';
        const building = card.querySelector('.client-building-input')?.value ?? '';
        save.disabled = true;
        try {
          await API.setClientSiteTags(clientId, site, building);
          await App.loadConnectedClients(false);
        } catch (error) {
          save.disabled = false;
          if (typeof App.setStatus === 'function') App.setStatus('Saving site tags failed: ' + error.message, true);
          else alert('Saving site tags failed: ' + error.message);
        }
      });
    });
    this.refreshClientSiteFilterOptions(clients);
  };

  App.refreshClientSiteFilterOptions = function(clients){
    const sites = new Set();
    const buildings = new Set();
    (clients || []).forEach(client => {
      const site = String(client.site || '').trim();
      const building = String(client.building || '').trim();
      if (site) sites.add(site);
      if (building) buildings.add(building);
    });
    const fill = (id, values) => {
      const list = document.getElementById(id);
      if (!list) return;
      list.innerHTML = Array.from(values).sort((a,b) => a.localeCompare(b)).map(value => `<option value="${String(value).replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]))}"></option>`).join('');
    };
    fill('client-site-options', sites);
    fill('client-building-options', buildings);
  };

  App.clientUpdateRingHtml = function(client){
    const esc = (v) => String(v ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
    const ring = String(client && client.update_ring || 'stable');
    return `<div class="client-update-ring">
        <span class="client-update-ring-pill">${esc(ring)}</span>
        <label>Update ring
          <select class="client-ring-select">
            <option value="canary" ${ring==='canary'?'selected':''}>Canary</option>
            <option value="stable" ${ring==='stable'?'selected':''}>Stable</option>
            <option value="pinned" ${ring==='pinned'?'selected':''}>Pinned</option>
          </select>
        </label>
        <button type="button" class="btn btn-secondary btn-sm client-ring-save">Save ring</button>
      </div>`;
  };

  App.wireClientUpdateRingEditors = function(){
    const list = document.getElementById('connected-clients-list');
    if (!list) return;
    list.querySelectorAll('.client-card').forEach(card => {
      const save = card.querySelector('.client-ring-save');
      if (!save || save.dataset.wired === '1') return;
      save.dataset.wired = '1';
      save.addEventListener('click', async (event) => {
        event.stopPropagation();
        const clientId = card.dataset.clientId;
        const ring = card.querySelector('.client-ring-select')?.value || 'stable';
        if (!clientId) return;
        save.disabled = true;
        try {
          await API.setClientUpdateRing(clientId, ring);
          await App.loadConnectedClients(false);
        } catch (error) {
          save.disabled = false;
          if (typeof App.setStatus === 'function') App.setStatus('Saving update ring failed: ' + error.message, true);
          else alert('Saving update ring failed: ' + error.message);
        }
      });
    });
  };

  App.setClientReleasesStatus = function(message, isError){
    const status = document.getElementById('client-releases-status');
    if (!status) return;
    status.hidden = !message;
    status.textContent = message || '';
    status.style.color = isError ? 'var(--danger,#f85149)' : 'var(--text-muted,#9ca3af)';
  };

  App.clientUpdateResultSummary = function(client){
    const result = client && client.last_update_result;
    if (!result || typeof result !== 'object') return '';
    const when = result.finished_at || result.verified_at || result.rolled_back_at || result.started_at || '';
    const versions = [result.from_version, result.attempted_version].filter(Boolean).join(' → ');
    let status = 'failed';
    if (result.rolled_back) status = 'rolled back';
    else if (result.verified) status = 'verified';
    else if (result.pending) status = 'pending';
    else if (result.ok && result.updated === false) status = 'checked';
    return [status, versions, when].filter(Boolean).join(' · ');
  };

  App.renderClientReleasesPanel = function(releasesPayload, rolloutsPayload){
    const esc = (v) => String(v ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
    const releases = (releasesPayload && releasesPayload.releases) || [];
    const rollouts = (rolloutsPayload && rolloutsPayload.rollouts) || [];
    const list = document.getElementById('client-releases-list');
    const rolloutList = document.getElementById('client-rollouts-list');
    const select = document.getElementById('client-rollout-release');
    if (list) {
      list.innerHTML = releases.length ? releases.map(release => `<div class="client-release-row" data-release-id="${esc(release.id)}">
          <div class="client-release-row-title">${esc(release.version)} · ${esc(release.release_tag)}</div>
          <div class="client-release-row-meta">${esc(release.sha256)} · ${esc(release.uploaded_at || '')}</div>
          <div class="client-rollout-actions">
            <button type="button" class="btn btn-ghost btn-sm client-release-delete">Delete</button>
          </div>
        </div>`).join('') : '<div class="client-empty">No stored client releases yet.</div>';
    }
    if (select) {
      select.innerHTML = releases.map(release => `<option value="${esc(release.id)}">${esc(release.version)} (${esc(release.release_tag)})</option>`).join('');
    }
    if (rolloutList) {
      rolloutList.innerHTML = rollouts.length ? rollouts.map(rollout => {
        const remaining = rollout.bake_remaining_seconds == null ? '—' : `${Math.max(0, Math.floor(rollout.bake_remaining_seconds / 60))} min`;
        const progress = rollout.progress || {};
        const ringLine = ['canary','stable','pinned'].map(ring => {
          const row = progress[ring] || {};
          return `${ring}: ${row.updated||0} updated / ${row.pending||0} pending / ${row.unhealthy||0} unhealthy / ${row.rolled_back||0} rolled back`;
        }).join(' · ');
        return `<div class="client-rollout-row" data-rollout-id="${esc(rollout.id)}">
          <div class="client-rollout-row-title">${esc(rollout.state)} · batch ${esc(rollout.batch_percent)}%</div>
          <div class="client-rollout-row-meta">Bake remaining: ${esc(remaining)}${rollout.paused_reason ? ' · ' + esc(rollout.paused_reason) : ''}</div>
          ${rollout.state === 'paused' && rollout.paused_reason ? `<div class="client-rollout-pause-reason">Paused: ${esc(rollout.paused_reason)}</div>` : ''}
          <div class="client-rollout-row-meta">${esc(ringLine)}</div>
          <div class="client-rollout-actions">
            <button type="button" class="btn btn-secondary btn-sm client-rollout-pause">Pause</button>
            <button type="button" class="btn btn-secondary btn-sm client-rollout-resume">Resume</button>
            <button type="button" class="btn btn-primary btn-sm client-rollout-promote">Promote</button>
            <button type="button" class="btn btn-danger btn-sm client-rollout-cancel">Cancel</button>
          </div>
        </div>`;
      }).join('') : '<div class="client-empty">No rollouts yet.</div>';
    }
    App.wireClientReleasesPanel();
  };

  App.loadClientReleasesPanel = async function(){
    try {
      const [releases, rollouts] = await Promise.all([API.listClientReleases(), API.listClientRollouts()]);
      App.renderClientReleasesPanel(releases, rollouts);
    } catch (error) {
      App.setClientReleasesStatus('Failed to load releases: ' + error.message, true);
    }
  };

  App.wireClientReleasesPanel = function(){
    const form = document.getElementById('client-release-upload-form');
    if (form && !form.dataset.wired) {
      form.dataset.wired = '1';
      form.addEventListener('submit', async (event) => {
        event.preventDefault();
        const installer = document.getElementById('client-release-installer')?.files?.[0];
        const signature = document.getElementById('client-release-signature')?.files?.[0];
        if (!installer || !signature) {
          App.setClientReleasesStatus('Installer and signature files are required.', true);
          return;
        }
        const data = new FormData();
        data.append('installer', installer);
        data.append('signature', signature);
        const notes = document.getElementById('client-release-notes')?.value || '';
        if (notes) data.append('notes', notes);
        try {
          await API.uploadClientRelease(data);
          App.setClientReleasesStatus('Release uploaded.', false);
          await App.loadClientReleasesPanel();
        } catch (error) {
          App.setClientReleasesStatus('Upload failed: ' + error.message, true);
        }
      });
    }
    const start = document.getElementById('btn-start-client-rollout');
    if (start && !start.dataset.wired) {
      start.dataset.wired = '1';
      start.addEventListener('click', async () => {
        const releaseId = document.getElementById('client-rollout-release')?.value;
        if (!releaseId) {
          App.setClientReleasesStatus('Upload a release before starting a rollout.', true);
          return;
        }
        try {
          await API.startClientRollout({
            release_id: releaseId,
            bake_hours: Number(document.getElementById('client-rollout-bake-hours')?.value || 24),
            site: document.getElementById('client-rollout-site')?.value || '',
            building: document.getElementById('client-rollout-building')?.value || '',
          });
          App.setClientReleasesStatus('Canary rollout started.', false);
          await App.loadClientReleasesPanel();
        } catch (error) {
          App.setClientReleasesStatus('Start rollout failed: ' + error.message, true);
        }
      });
    }
    document.querySelectorAll('.client-release-delete').forEach(btn => {
      if (btn.dataset.wired === '1') return;
      btn.dataset.wired = '1';
      btn.addEventListener('click', async () => {
        const id = btn.closest('.client-release-row')?.dataset.releaseId;
        if (!id) return;
        try {
          await API.deleteClientRelease(id);
          await App.loadClientReleasesPanel();
        } catch (error) {
          App.setClientReleasesStatus('Delete failed: ' + error.message, true);
        }
      });
    });
    document.querySelectorAll('.client-rollout-row').forEach(row => {
      const id = row.dataset.rolloutId;
      const bind = (selector, action) => {
        const btn = row.querySelector(selector);
        if (!btn || btn.dataset.wired === '1') return;
        btn.dataset.wired = '1';
        btn.addEventListener('click', async () => {
          try {
            const payload = action === 'pause' || action === 'cancel'
              ? { reason: window.prompt('Reason', action === 'pause' ? 'paused by admin' : 'cancelled by admin') || '' }
              : {};
            await API.clientRolloutAction(id, action, payload);
            await App.loadClientReleasesPanel();
          } catch (error) {
            App.setClientReleasesStatus(action + ' failed: ' + error.message, true);
          }
        });
      };
      bind('.client-rollout-pause', 'pause');
      bind('.client-rollout-resume', 'resume');
      bind('.client-rollout-promote', 'promote');
      bind('.client-rollout-cancel', 'cancel');
    });
    const bulk = document.getElementById('btn-apply-bulk-ring');
    if (bulk && !bulk.dataset.wired) {
      bulk.dataset.wired = '1';
      bulk.addEventListener('click', async () => {
        const ids = Array.from(document.querySelectorAll('.client-bulk-check:checked')).map(input => input.closest('.client-card')?.dataset.clientId).filter(Boolean);
        const ring = document.getElementById('client-bulk-ring')?.value || 'stable';
        if (!ids.length) {
          App.setClientReleasesStatus('Select one or more clients first.', true);
          return;
        }
        try {
          await API.setClientUpdateRingBulk(ids, ring);
          await App.loadConnectedClients(false);
        } catch (error) {
          App.setClientReleasesStatus('Bulk ring update failed: ' + error.message, true);
        }
      });
    }
  };

  App.wireClientSiteFilters = function(){
    const site = document.getElementById('client-filter-site');
    const building = document.getElementById('client-filter-building');
    const clear = document.getElementById('btn-clear-site-filters');
    if (!App._clientFilters) App._clientFilters = {};
    if (site && !site.dataset.wired) {
      site.dataset.wired = '1';
      site.value = App._clientFilters.site || '';
      const applySite = () => {
        App._clientFilters.site = site.value.trim();
        App.loadConnectedClients(false);
      };
      site.addEventListener('change', applySite);
      site.addEventListener('keydown', (event) => { if (event.key === 'Enter') applySite(); });
    }
    if (building && !building.dataset.wired) {
      building.dataset.wired = '1';
      building.value = App._clientFilters.building || '';
      const applyBuilding = () => {
        App._clientFilters.building = building.value.trim();
        App.loadConnectedClients(false);
      };
      building.addEventListener('change', applyBuilding);
      building.addEventListener('keydown', (event) => { if (event.key === 'Enter') applyBuilding(); });
    }
    if (clear && !clear.dataset.wired) {
      clear.dataset.wired = '1';
      clear.onclick = () => {
        App._clientFilters.site = '';
        App._clientFilters.building = '';
        if (site) site.value = '';
        if (building) building.value = '';
        App.loadConnectedClients(false);
      };
      clear.onmousedown = (event) => { event.preventDefault(); };
    }
  };

  App.loadConnectedClients = async function(search){
    const list = document.getElementById('connected-clients-list');
    const status = document.getElementById('client-search-status');
    const btn = document.getElementById('btn-client-search');
    if (!list) return;
    const loadSeq = (App._clientsLoadSeq = (App._clientsLoadSeq || 0) + 1);
    const t0 = Date.now();
    if (search) {
      if (btn) { btn.disabled = true; btn.textContent = 'Searching…'; }
      if (status) status.textContent = 'Scanning local network and refreshing neighbor table…';
    } else if (status && !status.textContent) status.textContent = 'Showing known connected/seen clients.';
    App.clientDiagnostics.log(search ? 'clients:search:start' : 'clients:list:start', 'info', search ? 'detection search requested' : 'initial list load');
    try {
      const [clients, serverVersion] = await Promise.all([
        API.getConnectedClients(search),
        API.getVersion().catch(() => null),
      ]);
      if (loadSeq !== App._clientsLoadSeq) return;
      this._serverVersion = serverVersion && typeof serverVersion.version === 'string'
        ? serverVersion
        : null;
      this._lastClients = Array.isArray(clients) ? clients : [];
      this.renderConnectedClients(clients);
      const dur = Date.now() - t0;
      if (status) status.textContent = search ? `Search complete: ${clients.length} client(s) found.` : `${clients.length} client(s) known.`;
      App.clientDiagnostics.log(search ? 'clients:search:ok' : 'clients:list:ok', 'info',
        `${Array.isArray(clients) ? clients.length : 0} client(s)`, { durationMs: dur });
    } catch (e) {
      if (loadSeq !== App._clientsLoadSeq) return;
      const dur = Date.now() - t0;
      list.innerHTML = `<div class="client-empty">Failed to load clients: ${esc(e.message)}</div>`;
      if (status) status.textContent = 'Client detection failed.';
      App.clientDiagnostics.log(search ? 'clients:search:error' : 'clients:list:error', 'error',
        e && e.message ? e.message : String(e), { durationMs: dur });
    } finally {
      if (btn) { btn.disabled = false; btn.textContent = '🔍 Client Detection Search'; }
    }
  };

  // Render per-client diagnostics log into the client detail modal.
  // Returns an HTML string showing only events for the given clientId.
  App.renderClientDiagnosticsLog = function(clientId) {
    const diag = App._clientDiagnostics;
    if (!diag) return '<div class="client-diag-empty">Diagnostics not initialized.</div>';
    const events = diag.events.filter(e => !clientId || e.clientId === clientId);
    const recent = events.slice(-30).reverse().map(e => {
      const color = e.status === 'error' ? '#fca5a5' : e.status === 'warning' ? '#fde68a' : '#86efac';
      const dur = e.durationMs != null ? ` <span style="color:#64748b;">(${e.durationMs}ms)</span>` : '';
      return `<div class="client-diag-row"><span style="color:${color};font-weight:600;">[${esc(e.status)}]</span> <span>${esc(e.action)}</span> ${e.detail ? `<span style="color:#94a3b8;">— ${esc(e.detail)}</span>` : ''}${dur} <span style="color:#64748b;">@ ${esc(e.ts.replace('T',' ').replace('Z',''))}</span></div>`;
    }).join('') || '<div class="client-diag-empty">No diagnostic events recorded for this client yet.</div>';
    const errorCount = events.filter(e => e.status === 'error').length;
    const warnCount = events.filter(e => e.status === 'warning').length;
    return `
      <div class="client-diag-log" style="max-height:240px; overflow:auto; padding:.5rem; border:1px solid rgba(148,163,184,.18); border-radius:8px; background:rgba(2,6,23,.45); font-family:ui-monospace,SFMono-Regular,Menlo,monospace; font-size:.78rem;">${recent}</div>
      <div style="display:flex; gap:.5rem; margin-top:.5rem; font-size:.78rem; color:var(--text-dim,#94a3b8);">
        <span>events: ${events.length}</span>
        <span style="color:#fca5a5;">errors: ${errorCount}</span>
        <span style="color:#fde68a;">warnings: ${warnCount}</span>
      </div>
    `;
  };

  App.renderConnectedClients = function(clients){
    const list = document.getElementById('connected-clients-list');
    if (!list) return;
    const esc = (v) => String(v ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
    const fmtBytes = (b) => {
      if (b === null || b === undefined) return '—';
      if (b > 1e9) return (b/1e9).toFixed(1)+' GB';
      if (b > 1e6) return (b/1e6).toFixed(1)+' MB';
      return b+' KB';
    };
    const fmtUptime = (s) => {
      if (s === null || s === undefined) return 'Unknown';
      const d=Math.floor(s/86400), h=Math.floor((s%86400)/3600), m=Math.floor((s%3600)/60);
      return `${d}d ${h}h ${m}m`;
    };
    if (!clients || !clients.length) {
      list.innerHTML = '<div class="client-empty">No connected clients found yet. Run Client Detection Search.</div>';
      return;
    }
    list.innerHTML = clients.map(c => {
      return `<div class="client-card" data-client-id="${esc(c.id)}">
        <div class="client-main">
          <div><div class="client-name">${esc(c.name)}</div><div class="client-sub">${esc(c.address)}</div></div>
        </div>
        <div class="client-last-seen">Last seen: ${esc(c.last_seen)}</div>
      </div>`;
    }).join('');
  };
})();
// Connected Clients enrollment/status UI v2
(function extendConnectedClientsEnrollmentUi(){
  if (typeof App === 'undefined') return;
  App.renderConnectedClients = function(clients){
    const list = document.getElementById('connected-clients-list');
    if (!list) return;
    const esc = (v) => String(v ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
    const fmtBytes = (b) => {
      if (b === null || b === undefined) return '—';
      if (b > 1e9) return (b/1e9).toFixed(1)+' GB';
      if (b > 1e6) return (b/1e6).toFixed(1)+' MB';
      return b+' KB';
    };
    const fmtUptime = (s) => {
      if (s === null || s === undefined) return 'Unknown';
      const d=Math.floor(s/86400), h=Math.floor((s%86400)/3600), m=Math.floor((s%3600)/60);
      return `${d}d ${h}h ${m}m`;
    };
    if (!clients || !clients.length) {
      list.innerHTML = '<div class="client-empty">No connected clients found yet. Run Client Detection Search.</div>';
      return;
    }
    const order = {online:0, stale:1, offline:2, 'not enrolled':3, seen:4};
    clients = clients.slice().sort((a,b)=>(order[a.status]??9)-(order[b.status]??9));
    list.innerHTML = clients.map(c => {
      const enrolled = c.enrolled !== false;
      if (c.is_virtual) {
        const virtualUrl = `${window.location.origin}/player.html?client_id=${encodeURIComponent(c.id)}`;
        return `<div class="client-card virtual-client-card enrolled" data-client-id="${esc(c.id)}">
          <div class="client-card-kicker"><span>VIRTUAL CLIENT</span></div>
          <div class="client-main">
            <div class="client-identity"><div>
              <div class="client-name">${esc(c.name)}</div>
              <div class="client-sub">Virtual Client</div>
            </div></div>
          </div>
          ${typeof App.clientSiteTagsHtml === 'function' ? App.clientSiteTagsHtml(c) : ''}
          <div class="virtual-client-card-content">
            <label>URL</label>
            <div class="virtual-client-url-row">
              <input type="text" readonly value="${esc(virtualUrl)}" aria-label="Virtual client URL">
              <button type="button" class="btn btn-secondary btn-sm virtual-client-copy">Copy</button>
            </div>
            <button type="button" class="btn btn-danger btn-sm virtual-client-delete">Delete Virtual Client</button>
          </div>
        </div>`;
      }
      return `<div class="client-card ${esc(c.status).replace(/\s+/g,'-')} ${enrolled?'enrolled':'candidate'}" data-client-id="${esc(c.id)}">
            <div class="client-card-kicker"><span>${enrolled ? 'CLIENT' : 'PENDING ADOPTION'}</span></div>
        <div class="client-main">
          <div class="client-identity"><div>
            <div class="client-name">${esc(c.name)}</div>
            <div class="client-sub">${esc(c.address)} ${c.version ? '· v'+esc(c.version) : ''}${c.update_ring ? ' · '+esc(c.update_ring) : ''}${typeof App.clientUpdateResultSummary === 'function' && App.clientUpdateResultSummary(c) ? ' · '+esc(App.clientUpdateResultSummary(c)) : ''}${c.prefetch && c.prefetch.total != null ? ' · '+esc(String(c.prefetch.ready||0)+'/'+String(c.prefetch.total)+' staged') : ''}</div>
          </div></div>
        </div>
        ${typeof App.clientSiteTagsHtml === 'function' ? App.clientSiteTagsHtml(c) : ''}
        ${enrolled && typeof App.clientUpdateRingHtml === 'function' ? App.clientUpdateRingHtml(c) : ''}
        ${!enrolled ? `<div class="client-pairing-code"><span>PAIRING CODE</span><strong>${esc(c.pairing_code || '—')}</strong><small>Confirm this matches the code shown on the device.</small></div>` : ''}
        <div class="client-last-seen">Last seen: ${esc(c.last_seen)}</div>
        ${enrolled ? '<div class="client-card-footer"><span>DEVICE DETAILS</span><span>Click card to inspect displays and controls →</span></div>' : `<div class="client-action-row"><button type="button" class="btn btn-primary btn-sm client-adopt" data-client-id="${esc(c.id)}">Adopt Client</button><button type="button" class="btn btn-danger btn-sm client-reject" data-client-id="${esc(c.id)}">Reject</button></div><div class="client-action-hint">Confirm the pairing code on the device before adopting it.</div>`}
      </div>`;
    }).join('');
    list.querySelectorAll('.virtual-client-copy').forEach(btn => {
      btn.addEventListener('click', async (e) => {
        e.stopPropagation();
        const input = btn.closest('.virtual-client-url-row')?.querySelector('input');
        if (!input) return;
        try { await navigator.clipboard.writeText(input.value); btn.textContent = 'Copied'; }
        catch (_) { input.select(); document.execCommand('copy'); btn.textContent = 'Copied'; }
        setTimeout(() => { btn.textContent = 'Copy'; }, 1500);
      });
    });
    list.querySelectorAll('.virtual-client-delete').forEach(btn => {
      btn.addEventListener('click', async (e) => {
        e.stopPropagation();
        const card = btn.closest('.virtual-client-card');
        const client = clients.find(x => x.id === card?.dataset.clientId);
        if (!client || !await App.confirm(`Delete virtual client "${client.name || client.id}"?`, 'This removes the virtual client and its display.')) return;
        try {
          const response = await fetch(`/api/clients/${encodeURIComponent(client.id)}/virtual`, { method: 'DELETE' });
          const body = await readAppJsonBounded(response).catch(() => ({}));
          if (!response.ok) throw new Error(body.error || `HTTP ${response.status}`);
          await App.loadConnectedClients(false);
        } catch (error) {
          if (typeof App.setStatus === 'function') App.setStatus('Delete failed: ' + error.message, true);
          else alert('Delete failed: ' + error.message);
        }
      });
    });
    list.querySelectorAll('.client-adopt').forEach(btn => {
      btn.addEventListener('click', async (e) => {
        e.stopPropagation();
        const clientId = btn.dataset.clientId;
        if (!clientId) return;
        btn.disabled = true;
        btn.textContent = 'Adopting…';
        try {
          await API.adoptClient(clientId);
          await App.loadConnectedClients(false);
        } catch (error) {
          btn.disabled = false;
          btn.textContent = 'Adopt Client';
          if (typeof App.setStatus === 'function') App.setStatus('Adoption failed: ' + error.message, true);
          else alert('Adoption failed: ' + error.message);
        }
      });
    });
    list.querySelectorAll('.client-reject').forEach(btn => {
      btn.addEventListener('click', async (e) => {
        e.stopPropagation();
        const clientId = btn.dataset.clientId;
        if (!clientId) return;
        if (typeof App.confirm === 'function' && !await App.confirm('Reject pending client?', 'This removes the unadopted candidate from the server.')) return;
        btn.disabled = true;
        try {
          const response = await fetch(`/api/clients/${encodeURIComponent(clientId)}`, { method: 'DELETE' });
          const body = await readAppJsonBounded(response).catch(() => ({}));
          if (!response.ok) throw new Error(body.error || `HTTP ${response.status}`);
          await App.loadConnectedClients(false);
        } catch (error) {
          btn.disabled = false;
          if (typeof App.setStatus === 'function') App.setStatus('Reject failed: ' + error.message, true);
          else alert('Reject failed: ' + error.message);
        }
      });
    });
    if (typeof App.wireClientSiteTagEditors === 'function') App.wireClientSiteTagEditors(clients);
    if (typeof App.wireClientUpdateRingEditors === 'function') App.wireClientUpdateRingEditors();
  };
})();

// Connected Clients install-command UI v3
(function extendConnectedClientInstallCommands(){
  if (typeof App === 'undefined') return;
  App.buildClientInstallCommands = function(opts){
    opts = opts || {};
    const server = String(opts.server || window.location.origin).replace(/\/+$/,'');
    const maxDisplays = Number.isFinite(opts.maxDisplays) ? opts.maxDisplays : null;
    // 1. Bundle install — canonical, recommended. No RIPLEY_SERVER_URL needed
    //    because the bundle's bootstrap script installs without prompting.
    const bundle = `curl --fail --show-error --location --proto '=https' --tlsv1.2 -o /tmp/ripley-bundle-install.sh ${server}/install/player-client-bundle-install.sh && RIPLEY_MAX_DISPLAYS=${maxDisplays || 2} bash /tmp/ripley-bundle-install.sh`;
    // 2. Direct one-liner — installer will prompt for URL on TTY, install CA,
    //    add groups, and start seatd.
    const oneLiner = `RIPLEY_MAX_DISPLAYS=${maxDisplays || 2} curl -fsSL ${server}/install/player-client.sh | bash`;
    // 3. Offline-friendly — assumes RIPLEY_SERVER_URL already set in env.
    const withEnv = `RIPLEY_SERVER_URL=${server} RIPLEY_MAX_DISPLAYS=${maxDisplays || 2} curl -fsSL ${server}/install/player-client.sh | bash`;
    return {
      server: server,
      maxDisplays: maxDisplays || 2,
      bundle: bundle,
      oneLiner: oneLiner,
      withEnv: withEnv,
      recommended: bundle,
      // Legacy compatibility: this is what the older Copy Install Command
      // button used to emit. Some external notes/screenshots still reference it.
      legacy: `RIPLEY_SERVER_URL=${server} curl -fsSL ${server}/install/player-client.sh | bash`,
    };
  };

  App.copyText = async function(text){
    if (typeof copyToClipboard === 'function') {
      try { return await copyToClipboard(text); } catch (_e) {}
    }
    try {
      if (navigator && navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(text);
        return true;
      }
    } catch (_e) {}
    return false;
  };

    App.copyClientInstallCommand = async function(ip){
    const cmds = (typeof this.buildClientInstallCommands === 'function')
      ? this.buildClientInstallCommands()
      : { legacy: `RIPLEY_SERVER_URL=${window.location.origin} curl -fsSL ${window.location.origin}/install/player-client.sh | bash` };
    const cmd = cmds.recommended || cmds.bundle || cmds.legacy;
    if (await App.copyText(cmd)) alert('Install command copied to clipboard.');
    else alert('Clipboard copy failed: browser blocked the copy. The install command is shown above — please copy it manually.');
  };

  const previous = App.renderConnectedClients;
  App.renderConnectedClients = function(clients){
    previous.call(this, clients);
    const list = document.getElementById('connected-clients-list');
    if (!list) return;
    const cmds = (typeof this.buildClientInstallCommands === 'function')
      ? this.buildClientInstallCommands()
      : { bundle: `RIPLEY_SERVER_URL=${window.location.origin} curl -fsSL ${window.location.origin}/install/player-client.sh | bash`, oneLiner: '' };
    const escCmd = (s) => String(s).replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
    list.querySelectorAll('.client-card.candidate').forEach(card => {
      const sub = card.querySelector('.client-sub');
      const ipMatch = sub ? sub.textContent.match(/(?:\d{1,3}\.){3}\d{1,3}/) : null;
      const ip = ipMatch ? ipMatch[0] : '';
      const box = document.createElement('div');
      box.className = 'client-install-box';
      box.innerHTML = `
        <div class="client-install-title">Install / Enroll Command</div>
        <div class="client-install-tabs">
          <button type="button" class="btn btn-secondary btn-sm client-install-tab" data-which="bundle">Bundle (recommended)</button>
          <button type="button" class="btn btn-ghost btn-sm client-install-tab" data-which="oneLiner">One-liner</button>
        </div>
        <code class="client-install-cmd" data-which="bundle">${escCmd(cmds.bundle)}</code>
        <code class="client-install-cmd" data-which="oneLiner" style="display:none">${escCmd(cmds.oneLiner)}</code>
        <div class="client-install-actions">
          <button class="btn btn-secondary btn-sm client-install-copy">Copy Command</button>
          <button class="btn btn-ghost btn-sm client-install-toggle" type="button">Show one-liner</button>
        </div>
        <div class="client-install-note">Run this on ${esc(ip || 'the target player')} as the player user. The installer detects the OS, adds required groups, starts a seat daemon, installs the CA, and registers the client. Set <code>RIPLEY_MAX_DISPLAYS</code> for multi-display boxes.</div>
      `;
      const codeEls = box.querySelectorAll('.client-install-cmd');
      const tabs = box.querySelectorAll('.client-install-tab');
      const toggle = box.querySelector('.client-install-toggle');
      const switchTo = (which) => {
        codeEls.forEach(el => { el.style.display = (el.dataset.which === which) ? '' : 'none'; });
        tabs.forEach(t => { t.classList.toggle('btn-secondary', t.dataset.which === which); t.classList.toggle('btn-ghost', t.dataset.which !== which); });
        toggle.textContent = which === 'bundle' ? 'Show one-liner' : 'Show bundle';
      };
      tabs.forEach(t => { t.onclick = () => switchTo(t.dataset.which); });
      toggle.onclick = () => {
        const visible = box.querySelector('.client-install-cmd:not([style*="display: none"])');
        switchTo(visible && visible.dataset.which === 'bundle' ? 'oneLiner' : 'bundle');
      };
      box.querySelector('.client-install-copy').onclick = async () => {
        const visible = box.querySelector('.client-install-cmd:not([style*="display: none"])');
        const which = visible ? visible.dataset.which : 'bundle';
        const cmd = cmds[which] || cmds.bundle;
        if (await App.copyText(cmd)) {
          box.querySelector('.client-install-copy').textContent = '✓ Copied';
          setTimeout(() => { const b = box.querySelector('.client-install-copy'); if (b) b.textContent = 'Copy Command'; }, 1500);
        }
      };
      card.appendChild(box);
    });
  };
})();

// Connected Clients layout assignment UI v4
(function extendClientLayoutAssignmentUi(){
  if (typeof App === 'undefined' || typeof API === 'undefined') return;
  API.setClientAssignment = async function(clientId, layoutId){
    const t0 = Date.now();
    App.clientDiagnostics.log('assignment:set:start', 'info', layoutId || '(clear)', { clientId });
    try {
      const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/assignment`, {method:'PUT', headers:{'Content-Type':'application/json'}, body: JSON.stringify({layout_id: layoutId || null})});
      const dur = Date.now() - t0;
      if (!res.ok) {
        const body = await readAppTextBounded(res, 64 * 1024);
        App.clientDiagnostics.log('assignment:set:error', 'error', `HTTP ${res.status} ${body}`, { clientId, durationMs: dur });
        throw new Error(body || ('HTTP ' + res.status));
      }
      App.clientDiagnostics.log('assignment:set:ok', 'info', `HTTP ${res.status}`, { clientId, durationMs: dur });
      return readAppJsonBounded(res);
    } catch (e) {
      App.clientDiagnostics.log('assignment:set:error', 'error', e && e.message ? e.message : String(e), { clientId, durationMs: Date.now() - t0 });
      throw e;
    }
  };
  const priorLoad = App.loadConnectedClients;
  App.loadConnectedClients = async function(search){
    // The client list is the primary view. Do not block it on the full layout
    // catalog; layout data is fetched when assignment/bulk controls need it.
    return priorLoad.call(this, search);
  };
  const previous = App.renderConnectedClients;
  App.renderConnectedClients = function(clients){
    previous.call(this, clients);
    const layouts = this._clientLayouts || [];
    document.querySelectorAll('.client-card.enrolled:not(.virtual-client-card)').forEach((card, idx) => {
      const c = clients.filter(x => x.enrolled !== false).sort((a,b)=>({online:0,stale:1,offline:2}[a.status]??9)-({online:0,stale:1,offline:2}[b.status]??9))[idx];
      if (!c || card.querySelector('.client-assignment-box')) return;
      const box = document.createElement('div');
      box.className = 'client-assignment-box';
const btn = document.createElement('button');
      btn.className = 'btn btn-secondary';
      btn.style.cssText = 'font-size:0.8rem;padding:0.3rem 0.75rem;';
      btn.textContent = c.assigned_layout_id ? 'Reassign Layout \u2192' : '+ Assign Layout';
      btn.addEventListener('click', () => App.openClientDetail(c.id));
      box.appendChild(btn);
      const hint = card.querySelector('.client-last-seen');
      if (hint) hint.insertAdjacentElement('afterend', box); else card.appendChild(box);
    });
  };
})();

// Connected Clients bulk assignment + nudge UI v5
(function extendBulkAssignmentUi(){
  if (typeof App === 'undefined' || typeof API === 'undefined') return;
  if (!App._bulkSelection) App._bulkSelection = new Set();
  API.bulkAssignClients = async function(clientIds, layoutId){
    const t0 = Date.now();
    App.clientDiagnostics.log('assignment:bulk:start', 'info', `${(clientIds||[]).length} client(s) -> ${layoutId || '(clear)'}`);
    try {
      const res = await fetch('/api/clients/assign-bulk', {method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({client_ids: clientIds, layout_id: layoutId || null})});
      const dur = Date.now() - t0;
      if (!res.ok) {
        const body = await readAppTextBounded(res, 64 * 1024);
        App.clientDiagnostics.log('assignment:bulk:error', 'error', `HTTP ${res.status} ${body}`, { durationMs: dur });
        throw new Error(body || ('HTTP ' + res.status));
      }
      App.clientDiagnostics.log('assignment:bulk:ok', 'info', `HTTP ${res.status}`, { durationMs: dur });
      return readAppJsonBounded(res);
    } catch (e) {
      App.clientDiagnostics.log('assignment:bulk:error', 'error', e && e.message ? e.message : String(e), { durationMs: Date.now() - t0 });
      throw e;
    }
  };
  API.nudgeClient = async function(clientId){
    const t0 = Date.now();
    App.clientDiagnostics.log('nudge:start', 'info', clientId, { clientId });
    try {
      const res = await fetch(`/api/clients/${encodeURIComponent(clientId)}/nudge`, {method:'POST'});
      const dur = Date.now() - t0;
      if (!res.ok) {
        const body = await readAppTextBounded(res, 64 * 1024);
        App.clientDiagnostics.log('nudge:error', 'error', `HTTP ${res.status} ${body}`, { clientId, durationMs: dur });
        throw new Error(body || ('HTTP ' + res.status));
      }
      App.clientDiagnostics.log('nudge:ok', 'info', `HTTP ${res.status}`, { clientId, durationMs: dur });
      return readAppJsonBounded(res);
    } catch (e) {
      App.clientDiagnostics.log('nudge:error', 'error', e && e.message ? e.message : String(e), { clientId, durationMs: Date.now() - t0 });
      throw e;
    }
  };
  const previous = App.renderConnectedClients;
  App.renderConnectedClients = function(clients){
    previous.call(this, clients);
    const list = document.getElementById('connected-clients-list');
    if (!list) return;
    const esc = (v) => String(v ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
    let layouts = this._clientLayouts || [];
    list.querySelectorAll('.client-card.enrolled:not(.virtual-client-card)').forEach(card => {
      if (card.querySelector('.client-bulk-toggle')) return;
      const idMatch = (card.querySelector('.client-name')?.textContent || '').trim();
      const id = card.dataset.clientId || idMatch;
      const clientObj = clients.find(c => c.name === idMatch || c.id === idMatch);
      if (clientObj) card.dataset.clientId = clientObj.id;
      const head = card.querySelector('.client-badges');
      const toggle = document.createElement('label');
      toggle.className = 'client-bulk-toggle';
      toggle.innerHTML = `<input type="checkbox" class="client-bulk-check"> Select`;
      head?.insertAdjacentElement('afterbegin', toggle);
      const actions = document.createElement('div');
      actions.className = 'client-actions';
      actions.innerHTML = `<button class="btn btn-secondary btn-sm client-nudge">Nudge</button><button class="btn btn-ghost btn-sm client-preview">Preview</button><button class="btn btn-accent btn-sm client-live-preview">Open Live Preview</button><button class="btn btn-ghost btn-sm client-pull-logs">Pull Logs</button><button class="btn btn-ghost btn-sm client-clear-cache">Clear Cache</button><button class="btn btn-danger btn-sm client-restart" title="Restart the client device">Restart Client</button>`;
      const actionAnchor = card.querySelector('.client-card-footer') || card.querySelector('.client-last-seen');
      if (actionAnchor) actionAnchor.insertAdjacentElement('beforebegin', actions); else card.appendChild(actions);
      const nudgeBtn = actions.querySelector('.client-nudge');
      const restartBtn = actions.querySelector('.client-restart');
      const pullLogsBtn = actions.querySelector('.client-pull-logs');
      const clearCacheBtn = actions.querySelector('.client-clear-cache');
      const previewBtn = actions.querySelector('.client-preview');
      const livePreviewBtn = actions.querySelector('.client-live-preview');
      const status = card.querySelector('.client-assignment-status');
      if (clientObj) {
        nudgeBtn.onclick = async () => {
          nudgeBtn.disabled = true;
          const prev = nudgeBtn.textContent;
          nudgeBtn.textContent = 'Nudging…';
          try { const r = await API.nudgeClient(clientObj.id); nudgeBtn.textContent = 'Nudged ✓'; if (status) status.textContent = `Nudged client ${clientObj.id} (assigned: ${r.layout_id || 'none'}). It will pull on next heartbeat.`; }
          catch(e) { nudgeBtn.textContent = 'Nudge failed'; if (status) status.textContent = 'Nudge failed: '+e.message; }
          finally { setTimeout(() => { nudgeBtn.textContent = prev; nudgeBtn.disabled = false; }, 3000); }
        };
        if (pullLogsBtn) pullLogsBtn.onclick = async (event) => {
          event.stopPropagation();
          pullLogsBtn.disabled = true;
          const prev = pullLogsBtn.textContent;
          pullLogsBtn.textContent = 'Pulling…';
          try {
            const r = await API.sendClientCommand(clientObj.id, 'pull_logs');
            pullLogsBtn.textContent = 'Pull queued ✓';
            if (status) status.textContent = r.message || `Log pull queued for ${clientObj.id}.`;
          } catch (e) {
            pullLogsBtn.textContent = 'Pull failed';
            if (status) status.textContent = 'Pull Logs failed: ' + e.message;
          } finally {
            setTimeout(() => { pullLogsBtn.textContent = prev; pullLogsBtn.disabled = false; }, 4000);
          }
        };
        if (clearCacheBtn) clearCacheBtn.onclick = async (event) => {
          event.stopPropagation();
          if (!await App.confirm(`Clear cache on "${clientObj.name || clientObj.id}"?`, 'This removes cached media and browser caches, then reloads the player. Client identity, tokens, and server configuration are kept.')) return;
          clearCacheBtn.disabled = true;
          const prev = clearCacheBtn.textContent;
          clearCacheBtn.textContent = 'Clearing…';
          try {
            const r = await API.sendClientCommand(clientObj.id, 'clear_cache');
            clearCacheBtn.textContent = 'Clear queued ✓';
            if (status) status.textContent = r.message || `Cache clear queued for ${clientObj.id}.`;
          } catch (e) {
            clearCacheBtn.textContent = 'Clear failed';
            if (status) status.textContent = 'Clear Cache failed: ' + e.message;
            clearCacheBtn.disabled = false;
          }
          setTimeout(() => { clearCacheBtn.textContent = prev; clearCacheBtn.disabled = false; }, 5000);
        };
        restartBtn.onclick = async (event) => {
          event.stopPropagation();
          if (!await App.confirm(`Restart client "${clientObj.name || clientObj.id}"?`, 'This will reboot the client device and temporarily stop its displays.')) return;
          restartBtn.disabled = true;
          const prev = restartBtn.textContent;
          restartBtn.textContent = 'Restarting…';
          try {
            const r = await API.sendClientCommand(clientObj.id, 'restart_client');
            restartBtn.textContent = 'Restart queued ✓';
            if (status) status.textContent = r.message || `Restart queued for ${clientObj.id}.`;
          } catch(e) {
            restartBtn.textContent = 'Restart failed';
            if (status) status.textContent = 'Restart failed: ' + e.message;
            restartBtn.disabled = false;
          }
          setTimeout(() => { restartBtn.textContent = prev; restartBtn.disabled = false; }, 5000);
        };
        previewBtn.onclick = () => {
          if (!clientObj.assigned_layout_id) { if (status) status.textContent = 'No assigned layout to preview.'; return; }
          window.open(`/preview.html?layout=${encodeURIComponent(clientObj.assigned_layout_id)}`, '_blank');
        };
        livePreviewBtn.onclick = (event) => {
          event.stopPropagation();
          const liveButton = card.querySelector('.client-display-live-button');
          if (liveButton) {
            liveButton.scrollIntoView({behavior:'smooth', block:'center'});
            liveButton.click();
          } else {
            if (status) status.textContent = 'Opening client display previews…';
            App.openClientDetail(clientObj);
          }
        };
      }
      const checkbox = toggle.querySelector('input');
      checkbox.checked = App._bulkSelection.has(card.dataset.clientId);
      checkbox.onchange = () => {
        if (checkbox.checked) App._bulkSelection.add(card.dataset.clientId); else App._bulkSelection.delete(card.dataset.clientId);
        updateBulkBar();
      };
    });
    updateBulkBar();

    async function updateBulkBar(){
      let bar = document.getElementById('client-bulk-bar');
      const selected = Array.from(App._bulkSelection);
      if (selected.length === 0) { bar?.remove(); return; }
      // Layouts can be created in the editor while this page remains open.
      // Refresh the catalog when assignment is opened instead of relying on
      // the page-load snapshot (which previously required a full page reload).
      try {
        const freshLayouts = await API.getLayouts();
        layouts = Array.isArray(freshLayouts) ? freshLayouts : [];
        App._clientLayouts = layouts;
      } catch (_) {}
      if (!bar) {
        bar = document.createElement('div');
        bar.id = 'client-bulk-bar';
        bar.className = 'client-bulk-bar';
        bar.innerHTML = `<div class="client-bulk-summary"><span class="client-bulk-count">0</span> clients selected</div><select class="select client-bulk-layout"><option value="">— Select layout to assign —</option></select><button class="btn btn-primary btn-sm client-bulk-apply">Assign to Selected</button><button class="btn btn-ghost btn-sm client-bulk-clear">Clear Selection</button><span class="client-bulk-status"></span>`;
        list.parentElement.insertBefore(bar, list);
        bar.querySelector('.client-bulk-clear').onclick = () => { App._bulkSelection.clear(); document.querySelectorAll('.client-bulk-check').forEach(cb => cb.checked = false); updateBulkBar(); };
        bar.querySelector('.client-bulk-apply').onclick = async () => {
          const layoutSel = bar.querySelector('.client-bulk-layout');
          const target = layoutSel.value || null;
          const status = bar.querySelector('.client-bulk-status');
          status.textContent = `Applying assignment to ${selected.length} client(s)…`;
          try { const r = await API.bulkAssignClients(selected, target); status.textContent = `Updated ${r.updated}/${selected.length} client(s).`; }
          catch(e) { status.textContent = 'Bulk assign failed: '+e.message; }
        };
      }
      bar.querySelector('.client-bulk-count').textContent = selected.length;
      const layoutSel = bar.querySelector('.client-bulk-layout');
      layoutSel.innerHTML = `<option value="">— Select layout to assign —</option>${layouts.map(l=>`<option value="${esc(l.id)}">${esc(l.name)}</option>`).join('')}<option value="__clear__">— Clear assignment —</option>`;
    }
  };
})();
// Connected Clients detail modal/panel UI v6
(function extendClientDetailUi(){
  if (typeof App === 'undefined' || typeof API === 'undefined') return;
  if (App._clientDetailMounted) return;
  App._clientDetailMounted = true;
  App._openClientId = null;

  function esc(v){return String(v??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));}
  function fmtBytes(b){ if(!b&&b!==0) return '-'; const u=['B','KB','MB','GB','TB']; let i=0; while(b>=1024&&i<u.length-1){b/=1024;i++;} return b.toFixed(i?2:0)+' '+u[i]; }
  function fmtUptime(s){ if(s==null) return '-'; s=Number(s); const d=Math.floor(s/86400), h=Math.floor((s%86400)/3600), m=Math.floor((s%3600)/60); return [d?d+'d':'', h?h+'h':'', m?m+'m':'', Math.floor(s%60)+'s'].filter(Boolean).join(' '); }

  API.deleteClient = async function(id){
    const res = await fetch(`/api/clients/${encodeURIComponent(id)}`, {method:'DELETE'});
    if (!res.ok) throw new Error(await readAppTextBounded(res, 64 * 1024));
    return readAppJsonBounded(res);
  };

  function ensureOverlay(){
    let ov = document.getElementById('client-detail-overlay');
    if (ov) return ov;
    ov = document.createElement('div');
    ov.id = 'client-detail-overlay';
    ov.className = 'client-detail-overlay';
    ov.addEventListener('click', (e)=>{ if (e.target === ov) close(); });
    document.body.appendChild(ov);
    return ov;
  }

  function close(){
    const closingClientId = App._openClientId;
    const ov = document.getElementById('client-detail-overlay');
    if (ov) ov.innerHTML = '';
    ov?.classList.remove('open');
    if (closingClientId && typeof API.clearStepUp === 'function') API.clearStepUp().catch(() => {});
    App._openClientId = null;
    document.removeEventListener('keydown', onKey);
  }
  function onKey(e){ if (e.key === 'Escape') close(); }

  function buildCard(client, serverUrl){
    const c = client;
    const isVirtual = c.is_virtual;

    // ── Virtual client: simplified layout selector only ──────────────────────
    if (isVirtual) {
      const clientUrl = serverUrl.replace(/\/$/,'') + '/player.html?client_id=' + encodeURIComponent(c.id);
      return `
        <div class="client-detail-modal" role="dialog" aria-modal="true">
          <header class="client-detail-header">
            <div>
              <h3>${esc(c.name || c.hostname || c.id)}</h3>
              <p class="client-detail-sub" style="color:var(--text-muted,#94a3b8);font-size:.8rem;">Virtual Client · ${esc(c.id)}</p>
            </div>
            <button class="btn btn-ghost client-detail-close" type="button">Close ✕</button>
          </header>
          <section class="client-detail-section">
            <h4>Admin URL</h4>
            <div style="display:flex;gap:.5rem;align-items:center;margin-bottom:.5rem;">
              <input id="vc-detail-url" type="text" readonly value="${esc(clientUrl)}"
                style="flex:1;padding:.5rem .75rem;background:var(--bg-elev,#21262d);border:1px solid var(--border,#30363d);border-radius:6px;color:var(--text,#e6edf3);font-size:.8rem;outline:none;" />
              <button class="btn btn-secondary btn-sm vc-detail-copy-url">Copy</button>
            </div>
            <p id="vc-detail-copy-msg" style="color:var(--success,#3fb950);font-size:.8rem;display:none;margin:0;">Copied!</p>
          </section>
          <section class="client-detail-section">
            <h4>Content</h4>
            <div style="display:flex;flex-direction:column;gap:.75rem;">
              <div>
                <label for="vc-detail-layout" style="display:block;margin-bottom:.25rem;color:var(--text,#e6edf3);font-size:.8rem;font-weight:500;">Layout</label>
                <select id="vc-detail-layout" class="select" style="width:100%;">
                  <option value="">— None —</option>
                </select>
              </div>
            </div>
            <p id="vc-detail-status" style="color:var(--text-muted,#94a3b8);font-size:.8rem;margin:.5rem 0 0 0;"></p>
          </section>
          <section class="client-detail-section">
            <button class="btn btn-danger btn-sm client-detail-delete">Delete Virtual Client</button>
          </section>
        </div>
      `;
    }

    // ── Normal client: full detail card ───────────────────────────────────────
    const _cmds = (typeof App.buildClientInstallCommands === 'function')
      ? App.buildClientInstallCommands({ server: serverUrl })
      : { bundle: `RIPLEY_SERVER_URL=${serverUrl} curl -fsSL ${serverUrl.replace(/\/$/,'')}/install/player-client.sh | bash`, oneLiner: '' };
    const installCmd = `${_cmds.bundle}

# Alternative one-liner (will prompt for server URL on TTY):
${_cmds.oneLiner}`;
    return `
      <div class="client-detail-modal" role="dialog" aria-modal="true">
        <header class="client-detail-header">
          <div>
            <h3>${esc(c.name || c.hostname || c.id)}</h3>
            <p class="client-detail-sub">${esc(c.id)} · ${esc(c.address||'')}</p>
          </div>
          <button class="btn btn-ghost client-detail-close" type="button">Close ✕</button>
        </header>
        <section class="client-detail-grid">
          <div><span>Version</span><b>${esc(c.version||'-')}</b></div>
          <div><span>Update ring</span><b>${esc(c.update_ring||'stable')}</b></div>
          <div><span>Last update</span><b>${esc((typeof App.clientUpdateResultSummary === 'function' && App.clientUpdateResultSummary(c)) || '—')}</b></div>
          <div class="client-detail-activity-card"><span>Activity</span><b>Uptime: ${esc(fmtUptime(c.uptime_seconds))}</b><b>Last seen: ${esc(c.last_seen||'-')}</b></div>
        </section>
        <section class="client-detail-section">
          <h4>Update ring</h4>
          <div class="client-detail-update-ring">
            <label for="client-detail-update-ring">Ring
              <select id="client-detail-update-ring" class="select">
                <option value="canary" ${c.update_ring==='canary'?'selected':''}>Canary</option>
                <option value="stable" ${!c.update_ring||c.update_ring==='stable'?'selected':''}>Stable</option>
                <option value="pinned" ${c.update_ring==='pinned'?'selected':''}>Pinned</option>
              </select>
            </label>
            <button class="btn btn-primary btn-sm client-detail-save-update-ring" type="button">Save ring</button>
          </div>
        </section>
        <section class="client-detail-section">
          <h4>Site tags</h4>
          <div class="client-detail-site-tags">
            <label for="client-detail-site">Site<input id="client-detail-site" class="input" type="text" maxlength="64" value="${esc(c.site || '')}" placeholder="Site"></label>
            <label for="client-detail-building">Building<input id="client-detail-building" class="input" type="text" maxlength="64" value="${esc(c.building || '')}" placeholder="Building"></label>
            <button class="btn btn-primary btn-sm client-detail-save-site-tags" type="button">Save tags</button>
          </div>
        </section>
        <section class="client-detail-section">
          <h4>Controls</h4>
          <div class="client-theme-control-row">
            <label for="client-detail-theme-select">Theme</label>
            <select id="client-detail-theme-select" class="select">
              <option value="default" ${!c.theme||c.theme==='default'?'selected':''}>Default</option>
              <option value="light" ${c.theme==='light'?'selected':''}>Light</option>
              <option value="classic" ${c.theme==='classic'?'selected':''}>Classic</option>
            </select>
          </div>
          <div class="client-detail-actions">
            <button class="btn btn-primary btn-sm client-detail-preview" ${c.assigned_layout_id?'':'disabled'}>Preview Assigned Layout</button>
            <button class="btn btn-secondary btn-sm client-detail-nudge">Nudge Client</button>
            <button class="btn btn-primary btn-sm client-detail-save-theme">Save Theme</button>
            <button class="btn btn-ghost btn-sm client-detail-copy-id">Copy Client ID</button>
            <button class="btn btn-secondary btn-sm client-detail-copy-install">Copy Bundle Install</button><button class="btn btn-ghost btn-sm client-detail-copy-install-one">Copy One-Liner</button>
            <button class="btn btn-danger btn-sm client-detail-delete">Delete Client</button>
          </div>
          <p class="client-detail-status"></p>
        </section>
        <section class="client-detail-section">
          <h4>Display Control <span style="font-weight:normal;font-size:0.8em;color:var(--text-muted)">DDC/CI + CEC + Linux DPMS</span></h4>
          <div style="display:flex;gap:0.5rem;margin-bottom:0.6rem;align-items:center;">
            <span style="font-size:0.85em">Display:</span>
            <select class="kiosk-pane-select client-detail-display-select" style="flex:1;max-width:220px">
              <option value="0">Display 0</option>
            </select>
            <span style="font-size:0.85em">Method:</span>
            <select class="kiosk-pane-select client-detail-control-method" style="max-width:180px">
              <option value="auto">Auto</option>
              <option value="ddc">DDC/CI</option>
              <option value="dpms">Linux DPMS (KMS)</option>
              <option value="cec">CEC</option>
              <option value="ir">IR (later)</option>
            </select>
          </div>
          <p class="client-detail-display-note" style="margin:.35rem 0 .6rem;color:var(--text-muted,#94a3b8);font-size:.78rem;line-height:1.35;">
            DDC/CI power and input switching are monitor-dependent. Some monitors may report a successful DDC command while remaining in standby or using the wrong input. For reliable DP wake, select DisplayPort manually and disable Auto Source Switch on the monitor, then use Wake (Display) for Linux DPMS.
          </p>
          <div style="display:flex;gap:0.4rem;flex-wrap:wrap;margin-bottom:0.5rem;">
            <button class="btn btn-sm btn-secondary client-detail-display-power" data-state="on" title="Compositor DPMS: wake selected display">Wake (Display)</button>
            <button class="btn btn-sm btn-secondary client-detail-ddc" data-vcp="D6" data-val="1" title="DDC/CI: wake display from sleep">Power On (DDC)</button>
            <button class="btn btn-sm btn-secondary client-detail-ddc" data-vcp="D6" data-val="2" title="DDC/CI: request standby (may be unsupported by some displays)">Standby (DDC)</button>
            <button class="btn btn-sm btn-secondary client-detail-display-power" data-state="off" title="Compositor DPMS: put selected display into standby">Standby (Display)</button>
            <button class="btn btn-sm btn-secondary client-detail-cec" data-cmd="pow 0" title="CEC: send power-on to TV">CEC On</button>
            <button class="btn btn-sm btn-secondary client-detail-cec" data-cmd="standby 0" title="CEC: send standby to TV">CEC Off</button>
          </div>
          <div class="client-detail-ddc-value-row">
            <label for="client-detail-brightness-value">Brightness</label>
            <input type="range" min="1" max="100" value="50" class="client-detail-ddc-slider" data-vcp="10" data-value-input="client-detail-brightness-value" aria-label="Brightness slider">
            <input id="client-detail-brightness-value" type="number" min="1" max="100" value="50" class="client-detail-ddc-value" aria-label="Brightness current value" title="Brightness value from 1 to 100">
            <button class="btn btn-xs btn-secondary client-detail-ddc-apply" data-vcp="10" style="flex-shrink:0">Set</button>
          </div>
          <div class="client-detail-ddc-value-row">
            <label for="client-detail-contrast-value">Contrast</label>
            <input type="range" min="1" max="100" value="50" class="client-detail-ddc-slider" data-vcp="12" data-value-input="client-detail-contrast-value" aria-label="Contrast slider">
            <input id="client-detail-contrast-value" type="number" min="1" max="100" value="50" class="client-detail-ddc-value" aria-label="Contrast current value" title="Contrast value from 1 to 100">
            <button class="btn btn-xs btn-secondary client-detail-ddc-apply" data-vcp="12" style="flex-shrink:0">Set</button>
          </div>
          <p class="client-detail-display-status" style="margin-top:0.4rem;font-size:0.8em;color:var(--text-muted)"></p>
        </section>
        <section class="client-detail-section client-audio-control-section">
          <h4>Audio</h4>
          <div class="client-audio-output-panel">
            <h5>Client audio output</h5>
            <div class="client-audio-output-row">
              <button class="btn btn-secondary btn-sm client-audio-scan">Scan audio devices</button>
              <select class="select client-audio-device-select" disabled><option value="">Scan the client to find audio outputs</option></select>
              <button class="btn btn-primary btn-sm client-audio-use" disabled>Use selected output</button>
            </div>
            <div class="client-audio-volume-row">
              <label for="client-audio-volume-value">Volume</label>
              <input type="range" min="0" max="100" value="50" class="client-audio-volume-slider" aria-label="Client audio volume">
              <input id="client-audio-volume-value" type="number" min="0" max="100" value="50" class="client-audio-volume-value" aria-label="Client audio volume value">
              <button class="btn btn-xs btn-secondary client-audio-volume-set">Set</button>
            </div>
            <p class="client-command-status client-audio-status">The client controls the selected PipeWire audio output.</p>
          </div>
          <div style="display:flex;gap:0.4rem;margin-top:0.6rem;flex-wrap:wrap;">
            <button class="btn btn-sm btn-secondary client-detail-cec" data-cmd="is 0">HDMI-1</button>
            <button class="btn btn-sm btn-secondary client-detail-cec" data-cmd="is 1">HDMI-2</button>
          </div>
          <p class="client-detail-display-status" style="margin-top:0.4rem;font-size:0.8em;color:var(--text-muted)"></p>
          <div class="client-bluetooth-panel">
            <h5>Bluetooth speaker</h5>
            <div class="client-bluetooth-row">
              <button class="btn btn-secondary btn-sm client-bluetooth-scan">Search for speakers</button>
              <select class="select client-bluetooth-device-select" disabled><option value="">Search to find Bluetooth devices</option></select>
              <button class="btn btn-primary btn-sm client-bluetooth-connect" disabled>Connect and select audio</button>
            </div>
            <p class="client-command-status client-bluetooth-status">The client performs the Bluetooth search and connection.</p>
          </div>
        </section>
        <section class="client-detail-section">
          <h4>Diagnostics</h4>
          <div class="client-detail-diagnostics-log">${App.renderClientDiagnosticsLog(c.id)}</div>
        </section>
        ${!c.enrolled ? `<section class="client-detail-section"><h4>Install on this device</h4><pre class="client-detail-pre">${esc(installCmd)}</pre></section>` : ''}
      </div>
    `;
  }

  App.openClientDetail = function(client){
    const ov = ensureOverlay();
    const server = (App._serverUrl || (window.location.origin));
    ov.innerHTML = buildCard(client, server);
    ov.classList.add('open');
    document.addEventListener('keydown', onKey);
    App._openClientId = client.id;

    const modal = ov.querySelector('.client-detail-modal');
    const setStatus = (msg) => { const s = modal.querySelector('.client-detail-status'); if (s) s.textContent = msg; };

    modal.querySelector('.client-detail-close').onclick = close;
    // ── Normal client handlers (skip for virtual) ───────────────────────────────
    if (!client.is_virtual) {
      const previewBtn = modal.querySelector('.client-detail-preview');
      if (previewBtn) {
        previewBtn.onclick = () => {
          if (!client.assigned_layout_id) return;
          window.open(`/preview.html?layout=${encodeURIComponent(client.assigned_layout_id)}`, '_blank');
        };
      }
      modal.querySelector('.client-detail-nudge').onclick = async () => {
        try { const r = await API.nudgeClient(client.id); setStatus(`Nudged ${client.id} (assigned: ${r.layout_id || 'none'}).`); }
        catch(e){ setStatus('Nudge failed: '+e.message); }
      };
      const saveRing = modal.querySelector('.client-detail-save-update-ring');
      if (saveRing) {
        saveRing.onclick = async () => {
          const status = modal.querySelector('.client-detail-status');
          const ring = document.getElementById('client-detail-update-ring')?.value || 'stable';
          if (status) status.textContent = 'Saving ring...';
          try {
            const saved = await API.setClientUpdateRing(client.id, ring);
            client.update_ring = saved.update_ring || ring;
            if (status) status.textContent = 'Update ring saved.';
            if (typeof App.loadConnectedClients === 'function') await App.loadConnectedClients(false);
          } catch (e) {
            if (status) status.textContent = 'Save failed: ' + e.message;
          }
        };
      }
      const saveSiteTags = modal.querySelector('.client-detail-save-site-tags');
      if (saveSiteTags) {
        saveSiteTags.onclick = async () => {
          const status = modal.querySelector('.client-detail-status');
          const site = document.getElementById('client-detail-site')?.value ?? '';
          const building = document.getElementById('client-detail-building')?.value ?? '';
          if (status) status.textContent = 'Saving tags...';
          try {
            const saved = await API.setClientSiteTags(client.id, site, building);
            client.site = saved.site || null;
            client.building = saved.building || null;
            if (status) status.textContent = 'Site tags saved.';
            if (typeof App.loadConnectedClients === 'function') await App.loadConnectedClients(false);
          } catch (e) {
            if (status) status.textContent = 'Save failed: ' + e.message;
          }
        };
      }
      modal.querySelector('.client-detail-save-theme').onclick = async () => {
        const sel = document.getElementById('client-detail-theme-select');
        const themeVal = sel ? sel.value : (client.theme || 'default');
        const status = modal.querySelector('.client-detail-status');
        status.textContent = 'Saving...';
        try {
          const res = await fetch(`/api/clients/${encodeURIComponent(client.id)}/theme`, {
            method: 'PATCH',
            headers: {'Content-Type':'application/json'},
            body: JSON.stringify({theme: themeVal})
          });
          if (res.ok) {
            client.theme = themeVal;
            const themeValueEl = document.getElementById('client-detail-theme-value');
            if (themeValueEl) themeValueEl.textContent = themeVal;
            status.textContent = 'Theme saved.';
          } else {
            status.textContent = 'Save failed: ' + res.status;
          }
        } catch(e) { status.textContent = 'Save failed: ' + e.message; }
        setTimeout(() => { if (status.textContent === 'Theme saved.') status.textContent = ''; }, 3000);
      };
      modal.querySelector('.client-detail-copy-id').onclick = async () => {
        if (await copyToClipboard(client.id)) setStatus('Copied client id to clipboard.');
        else setStatus('Clipboard copy failed: browser blocked the copy. Select the text manually from the field below.');
      };
      modal.querySelector('.client-detail-copy-install').onclick = async () => {
        const cmds = (typeof App.buildClientInstallCommands === 'function')
          ? App.buildClientInstallCommands({ server })
          : { bundle: `RIPLEY_SERVER_URL=${server} curl -fsSL ${server.replace(/\/$/,'')}/install/player-client.sh | bash` };
        if (await App.copyText(cmds.bundle)) setStatus('Copied bundle install command. Paste it on the target player.');
        else setStatus('Clipboard copy failed: browser blocked the copy. Use the install command shown below.');
      };
      modal.querySelector('.client-detail-copy-install-one').onclick = async () => {
        const cmds = (typeof App.buildClientInstallCommands === 'function')
          ? App.buildClientInstallCommands({ server })
          : { oneLiner: `RIPLEY_SERVER_URL=${server} curl -fsSL ${server.replace(/\/$/,'')}/install/player-client.sh | bash` };
        if (await App.copyText(cmds.oneLiner)) setStatus('Copied one-liner install command.');
        else setStatus('Clipboard copy failed: browser blocked the copy.');
      };
      modal.querySelector('.client-detail-delete').onclick = async () => {
        if (!await App.confirm(`Delete client "${client.name || client.id}" from registry?`, `This will not uninstall the agent on the device.`)) return;
        try {
          const r = await API.deleteClient(client.id);
          setStatus(r.deleted ? 'Client removed.' : 'Client was already gone.');
          if (typeof App.loadConnectedClients === 'function') App.loadConnectedClients(false);
          setTimeout(close, 800);
        } catch(e){ setStatus('Delete failed: '+e.message); }
      };

      // Display control: DDC/CI + CEC with per-display method selection
      (async () => {
        const dispSelect = modal.querySelector('.client-detail-display-select');
        const methodSelect = modal.querySelector('.client-detail-control-method');
        const setDisplayStatus = (msg, type) => {
          modal.querySelectorAll('.client-detail-display-status').forEach(el => {
            el.textContent = msg;
            el.style.color = type === 'err' ? 'var(--accent)' : type === 'ok' ? 'var(--success)' : 'var(--text-muted)';
          });
        };

        // Load display list
        try {
          const displays = await API.getClientDisplays(client.id);
          dispSelect.innerHTML = '';
          displays.forEach((d, i) => {
            const label = d.label || d.connector || `Display ${i}`;
            dispSelect.add(new Option(label, String(i)));
          });
        } catch(e) {
          dispSelect.innerHTML = '<option value="0">Display 0 (load failed)</option>';
        }

        const loadControlMethod = async (dispIdx) => {
          try {
            const info = await API.getDisplayControl(client.id, Number(dispIdx));
            methodSelect.value = info.control_method || 'auto';
          } catch {
            methodSelect.value = 'auto';
          }
        };

        // Save method on change
        methodSelect.onchange = async () => {
          const idx = dispSelect.value;
          setDisplayStatus('Saving...');
          try {
            await API.setDisplayControlMethod(client.id, Number(idx), methodSelect.value);
            setDisplayStatus('Method saved.', 'ok');
          } catch(e) {
            setDisplayStatus('Save failed: ' + e.message, 'err');
          }
          setTimeout(() => setDisplayStatus(''), 3000);
        };

        // Load on display change
        dispSelect.onchange = () => loadControlMethod(dispSelect.value);

        // Initial load
        await loadControlMethod(dispSelect.value);

        const waitForDisplayCommandResult = async (action, requestedAt, timeoutMs = 30000) => {
          const requestedMs = Date.parse(requestedAt || '');
          const deadline = Date.now() + timeoutMs;
          while (Date.now() < deadline) {
            await new Promise(resolve => setTimeout(resolve, 2500));
            try {
              const clients = await API.getConnectedClients(false);
              const current = clients.find(item => item.id === client.id);
              const result = current && current.last_command_result;
              const completedAt = Date.parse(current?.last_command_at || '');
              if (result && result.action === action
                && (result.requested_at === requestedAt || (!Number.isNaN(requestedMs) && completedAt >= requestedMs))) {
                return result;
              }
            } catch (_) {
              // Keep the queued state on transient client-list failures.
            }
          }
          return null;
        };

        const sendCommand = async (action, payload, displayIdx) => {
          const method = methodSelect.value;
          setDisplayStatus('Sending...');
          let fallback = null;
          if (method === 'auto' && (action === 'ddc_set' || action === 'cec_send')) {
            fallback = action === 'ddc_set' ? 'cec' : 'ddc';
          }
          const trySend = async (act, pay) => {
            const queued = await API.sendDisplayCommand(client.id, Number(displayIdx), act, pay);
            const result = queued.result || await waitForDisplayCommandResult(act, queued.requested_at);
            if (!result) return { queued: true, requestedAt: queued.requested_at };
            if (!result.ok) {
              const error = new Error(result.message || 'Client reported command failure');
              error.commandResult = result;
              throw error;
            }
            return { queued: false, message: result.message || 'OK' };
          };
          try {
            const outcome = await trySend(action, payload);
            setDisplayStatus(outcome.queued
              ? `Queued ${action}; client result is still pending.`
              : outcome.message, 'ok');
          } catch(e) {
            const errMsg = e.message;
            const isDdcFail = errMsg.startsWith('ddcutil_') || ['not found', 'No such file', 'unable', 'communication', 'timeout'].some(t => errMsg.includes(t));
            const isDdcStandby = action === 'ddc_set' && payload.vcp === 'D6' && Number(payload.value) === 2;
            // DDC/CI standby has no safe CEC equivalent: CEC standby may
            // hard-power-off a display. Never translate a failed D6=2 request
            // into a CEC standby command.
            if (fallback && isDdcFail && !isDdcStandby) {
              const altAction = action === 'ddc_set' ? 'cec_send' : 'ddc_set';
              const altPayload = action === 'ddc_set'
                ? { cmd: payload.vcp === 'D6' ? (payload.value === 1 ? 'pow 0' : 'standby 0') : `setvcp ${payload.vcp} ${payload.value}` }
                : { vcp: payload.cmd.startsWith('pow') ? 'D6' : payload.cmd.startsWith('vol') ? '62' : '10', value: payload.cmd.includes('up') ? 70 : payload.cmd.includes('down') ? 30 : 0 };
              setDisplayStatus(`DDC failed (${errMsg}). Trying CEC...`);
              try {
                const outcome = await trySend(altAction, altPayload);
                setDisplayStatus(outcome.queued ? 'CEC fallback queued; client result is still pending.' : 'CEC fallback: ' + outcome.message, 'ok');
              } catch(e2) {
                setDisplayStatus(`Both failed. DDC: ${errMsg} | CEC: ${e2.message}`, 'err');
              }
            } else {
              setDisplayStatus('Error: ' + errMsg, 'err');
            }
          }
        };

        modal.querySelectorAll('.client-detail-ddc-slider[data-value-input]').forEach(slider => {
          const valueInput = document.getElementById(slider.dataset.valueInput);
          if (!valueInput) return;
          const syncValue = (raw) => {
            const value = Math.max(Number(slider.min || 1), Math.min(Number(slider.max || 100), Number(raw) || Number(slider.min || 1)));
            slider.value = String(value);
            valueInput.value = String(value);
          };
          slider.oninput = () => syncValue(slider.value);
          valueInput.oninput = () => {
            if (valueInput.value !== '') syncValue(valueInput.value);
          };
          valueInput.onchange = () => syncValue(valueInput.value);
        });

        modal.querySelectorAll('.client-detail-ddc[data-vcp][data-val]').forEach(btn => {
          btn.onclick = () => {
            const vcp = btn.dataset.vcp, val = btn.dataset.val;
            sendCommand('ddc_set', { vcp, value: Number(val) }, dispSelect.value);
          };
        });
        modal.querySelectorAll('.client-detail-display-power[data-state]').forEach(btn => {
          btn.onclick = () => {
            sendCommand('display_power', { state: btn.dataset.state }, dispSelect.value);
          };
        });
        modal.querySelectorAll('.client-detail-ddc-apply').forEach(btn => {
          btn.onclick = () => {
            const vcp = btn.dataset.vcp;
            const slider = modal.querySelector(`.client-detail-ddc-slider[data-vcp="${vcp}"]`);
            if (!slider) return;
            const valueInput = slider.dataset.valueInput ? document.getElementById(slider.dataset.valueInput) : null;
            const value = Math.max(1, Math.min(100, Number(valueInput?.value ?? slider.value) || 1));
            sendCommand('ddc_set', { vcp, value }, dispSelect.value);
          };
        });
        modal.querySelectorAll('.client-detail-cec').forEach(btn => {
          btn.onclick = () => {
            const cmd = btn.dataset.cmd;
            sendCommand('cec_send', { cmd }, dispSelect.value);
          };
        });
      })();
    }

    // ── Virtual client: wire layout selector ─────────────────────────────────
    if (client.is_virtual) {
      const layoutSel = document.getElementById('vc-detail-layout');
      const statusEl = document.getElementById('vc-detail-status');
      const copyBtn = document.querySelector('.vc-detail-copy-url');
      const copyMsg = document.getElementById('vc-detail-copy-msg');
      const urlInput = document.getElementById('vc-detail-url');

      // Copy URL
      if (copyBtn) {
        copyBtn.addEventListener('click', () => {
          const url = urlInput ? urlInput.value : '';
          if (navigator.clipboard && navigator.clipboard.writeText) {
            navigator.clipboard.writeText(url).then(() => {
              copyMsg.style.display = 'block';
              setTimeout(() => { copyMsg.style.display = 'none'; }, 2000);
            });
          } else {
            urlInput.select();
            document.execCommand('copy');
            copyMsg.style.display = 'block';
            setTimeout(() => { copyMsg.style.display = 'none'; }, 2000);
          }
        });
      }

      // Populate layout selector
      (async () => {
        try {
          const layouts = await API.getLayouts();
          if (layoutSel) {
            layouts.forEach(l => {
              const opt = document.createElement('option');
              opt.value = l.id;
              opt.textContent = l.name || l.id;
              if (l.id === client.assigned_layout_id) opt.selected = true;
              layoutSel.appendChild(opt);
            });
          }
        } catch(e) { if (statusEl) statusEl.textContent = 'Failed to load layouts: ' + e.message; }
      })();

      // Save on layout change
      if (layoutSel) {
        layoutSel.addEventListener('change', async () => {
          if (!statusEl) return;
          statusEl.textContent = 'Saving…';
          try {
            await API.setVirtualClientLayout(client.id, layoutSel.value || null);
            client.assigned_layout_id = layoutSel.value || null;
            statusEl.textContent = 'Saved. Client will pull on next heartbeat.';
          } catch(e) {
            statusEl.textContent = 'Save failed: ' + e.message;
          }
          setTimeout(() => { if (statusEl) statusEl.textContent = ''; }, 3000);
        });
      }

      const virtualDeleteBtn = modal.querySelector('.client-detail-delete');
      if (virtualDeleteBtn) {
        virtualDeleteBtn.onclick = async () => {
          if (!await App.confirm(`Delete virtual client "${client.name || client.id}"?`, 'This removes the virtual client and its display.')) return;
          try {
            const r = await fetch(`/api/clients/${encodeURIComponent(client.id)}/virtual`, { method: 'DELETE' }).then(async response => {
              const body = await readAppJsonBounded(response).catch(() => ({}));
              if (!response.ok) throw new Error(body.error || `HTTP ${response.status}`);
              return body;
            });
            if (statusEl) statusEl.textContent = r.deleted ? 'Virtual client removed.' : 'Virtual client was already gone.';
            if (typeof App.loadConnectedClients === 'function') App.loadConnectedClients(false);
            setTimeout(close, 800);
          } catch(e) { if (statusEl) statusEl.textContent = 'Delete failed: ' + e.message; }
        };
      }

      return; // end virtual client wiring
    }
  };

  // Wire click on existing client cards to open detail
  const previous = App.renderConnectedClients;
  App.renderConnectedClients = function(clients){
    previous.call(this, clients);
    const list = document.getElementById('connected-clients-list');
    if (!list) return;
    list.querySelectorAll('.client-card').forEach(card => {
      if (card.dataset.detailWired === '1') return;
      card.dataset.detailWired = '1';
      card.style.cursor = 'pointer';
      card.addEventListener('click', (e) => {
        if (e.target.closest('button,select,input,label')) return;
        const id = card.dataset.clientId;
        const c = (clients || []).find(x => x.id === id);
        if (c) App.openClientDetail(c);
      });
    });
  };
})();
// Connected Clients search + filter + counters bar UI v7
(function extendClientFiltersUi(){
  if (typeof App === 'undefined') return;
  if (App._clientFiltersMounted) return;
  App._clientFiltersMounted = true;

  const STORAGE_KEY = 'signage.clientFilters.v1';
  App._clientFilters = Object.assign({
    text: '',
    status: 'all',
    role: 'all',
    enrollment: 'all',
    sort: 'last_seen',
    site: '',
    building: '',
  }, JSON.parse(localStorage.getItem(STORAGE_KEY) || '{}'));
  function saveFilters(){ localStorage.setItem(STORAGE_KEY, JSON.stringify(App._clientFilters)); }

  function passesFilter(client, f){
    if (f.status !== 'all') {
      const s = (client.status || 'unknown').toLowerCase();
      if (f.status === 'online' && s !== 'online') return false;
      if (f.status === 'stale' && s !== 'stale') return false;
      if (f.status === 'offline' && s !== 'offline') return false;
      if (f.status === 'candidate' && client.enrolled) return false;
    }
    if (f.role !== 'all' && (client.role || '').toLowerCase() !== f.role) return false;
    if (f.enrollment === 'enrolled' && !client.enrolled) return false;
    if (f.enrollment === 'candidate' && client.enrolled) return false;
    if (f.site && String(client.site || '').trim() !== String(f.site).trim()) return false;
    if (f.building && String(client.building || '').trim() !== String(f.building).trim()) return false;
    if (f.text) {
      const haystack = [client.name, client.hostname, client.id, client.address, client.role, client.status, client.site, client.building].join(' ').toLowerCase();
      if (!haystack.includes(f.text.toLowerCase())) return false;
    }
    return true;
  }

  function sortClients(list, sortKey){
    const arr = list.slice();
    arr.sort((a,b) => {
      if (sortKey === 'name') return (a.name||a.id||'').localeCompare(b.name||b.id||'');
      if (sortKey === 'status') return (a.status||'').localeCompare(b.status||'');
      if (sortKey === 'role') return (a.role||'').localeCompare(b.role||'');
      return new Date(b.last_seen||0) - new Date(a.last_seen||0);
    });
    return arr;
  }

  function ensureBar(){
    let bar = document.getElementById('client-filters-bar');
    if (bar) return bar;
    bar = document.createElement('div');
    bar.id = 'client-filters-bar';
    bar.className = 'client-filters-bar';
    bar.innerHTML = `
      <div class="client-filters-controls">
        <input type="search" id="client-filter-text" placeholder="Search name, IP, id, role…" class="client-filter-input">
        <select id="client-filter-status" class="select client-filter-select">
          <option value="all">All status</option>
          <option value="online">Online</option>
          <option value="stale">Stale</option>
          <option value="offline">Offline</option>
          <option value="candidate">Not enrolled</option>
        </select>
        <select id="client-filter-role" class="select client-filter-select">
          <option value="all">All roles</option>
          <option value="player">Player</option>
          <option value="all-in-one">All-in-one</option>
          <option value="server">Server</option>
        </select>
        <select id="client-filter-enrollment" class="select client-filter-select">
          <option value="all">All enrollment</option>
          <option value="enrolled">Enrolled</option>
          <option value="candidate">Not enrolled</option>
        </select>
        <select id="client-filter-sort" class="select client-filter-select">
          <option value="last_seen">Sort: Last seen</option>
          <option value="name">Sort: Name</option>
          <option value="status">Sort: Status</option>
          <option value="role">Sort: Role</option>
        </select>
        <button type="button" class="btn btn-ghost btn-sm client-filter-clear">Clear</button>
      </div>
      <div class="client-filters-counters" id="client-filters-counters"></div>
    `;
    const list = document.getElementById('connected-clients-list');
    list?.parentElement?.insertBefore(bar, list);

    bar.querySelector('#client-filter-text').value = App._clientFilters.text;
    bar.querySelector('#client-filter-status').value = App._clientFilters.status;
    bar.querySelector('#client-filter-role').value = App._clientFilters.role;
    bar.querySelector('#client-filter-enrollment').value = App._clientFilters.enrollment;
    bar.querySelector('#client-filter-sort').value = App._clientFilters.sort;

    bar.querySelector('#client-filter-text').oninput = (e) => { App._clientFilters.text = e.target.value; saveFilters(); rerender(); };
    bar.querySelector('#client-filter-status').onchange = (e) => { App._clientFilters.status = e.target.value; saveFilters(); rerender(); };
    bar.querySelector('#client-filter-role').onchange = (e) => { App._clientFilters.role = e.target.value; saveFilters(); rerender(); };
    bar.querySelector('#client-filter-enrollment').onchange = (e) => { App._clientFilters.enrollment = e.target.value; saveFilters(); rerender(); };
    bar.querySelector('#client-filter-sort').onchange = (e) => { App._clientFilters.sort = e.target.value; saveFilters(); rerender(); };
    bar.querySelector('.client-filter-clear').onclick = () => {
      App._clientFilters = { text:'', status:'all', role:'all', enrollment:'all', sort:'last_seen', site:'', building:'' };
      const sitePage = document.getElementById('client-filter-site');
      const buildingPage = document.getElementById('client-filter-building');
      if (sitePage) sitePage.value = '';
      if (buildingPage) buildingPage.value = '';
      saveFilters();
      if (typeof App.loadConnectedClients === 'function') App.loadConnectedClients(false);
      else rerender();
    };
    return bar;
  }

  function rerender(){
    if (typeof App.renderConnectedClients === 'function' && App._lastClients) {
      App.renderConnectedClients(App._lastClients);
    } else if (typeof App.loadConnectedClients === 'function') {
      App.loadConnectedClients();
    }
  }

  function applyCardVisibility(){
    const list = document.getElementById('connected-clients-list');
    if (!list) return;
    const f = App._clientFilters;
    const allCards = list.querySelectorAll('.client-card');
    let shown = 0, total = 0;
    const counters = { online:0, stale:0, offline:0, candidate:0, enrolled:0 };
    allCards.forEach(card => {
      total++;
      const c = (App._lastClients || []).find(x => x.id === card.dataset.clientId) || {};
      const passes = passesFilter(c, f);
      card.style.display = passes ? '' : 'none';
      if (passes) shown++;
      const status = (c.status || 'unknown').toLowerCase();
      if (status in counters) counters[status]++;
      if (c.enrolled === false) counters.candidate++;
      if (c.enrolled === true) counters.enrolled++;
    });
    const bar = ensureBar();
    const ctr = bar.querySelector('#client-filters-counters');
    if (ctr) {
      ctr.innerHTML = `
        <span class="client-counter client-counter-total"><b>${shown}</b>/${total} shown</span>
        <span class="client-counter client-counter-online"><b>${counters.online}</b> online</span>
        <span class="client-counter client-counter-stale"><b>${counters.stale}</b> stale</span>
        <span class="client-counter client-counter-offline"><b>${counters.offline}</b> offline</span>
        <span class="client-counter client-counter-enrolled"><b>${counters.enrolled}</b> enrolled</span>
        <span class="client-counter client-counter-candidate"><b>${counters.candidate}</b> not enrolled</span>
      `;
    }
  }

  // Override render: cache clients, apply filter before display
  const previous = App.renderConnectedClients;
  App.renderConnectedClients = function(clients){
    App._lastClients = clients || [];
    const f = App._clientFilters;
    const sorted = sortClients(App._lastClients, f.sort);
    previous.call(this, sorted);
    ensureBar();
    applyCardVisibility();
  };
})();
// Connected Clients heartbeat history sparkline charts UI v8
(function extendClientHistoryUi(){
  if (typeof App === 'undefined' || typeof API === 'undefined') return;
  if (App._clientHistoryMounted) return;
  App._clientHistoryMounted = true;

  API.getClientHistory = async function(id, limit=50){
    const res = await fetch(`/api/clients/${encodeURIComponent(id)}/history?limit=${limit}`);
    if (!res.ok) throw new Error(await readAppTextBounded(res, 64 * 1024));
    return readAppJsonBounded(res);
  };

  function esc(v){return String(v??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));}

  function buildSparkline(values, opts={}){
    const w = opts.width || 320;
    const h = opts.height || 56;
    const pad = 4;
    const series = opts.series || [{values, color: opts.color || '#7dd3fc', label: opts.label || 'Usage', unit: opts.unit || '%'}];
    const count = Math.max(...series.map(s => (s.values || []).length), 0);
    if (count < 2) return `<svg class="${opts.className||'client-sparkline'}" viewBox="0 0 ${w} ${h}"><text x="${w/2}" y="${h/2}" fill="#64748b" font-size="11" text-anchor="middle">no data</text></svg>`;
    const valid = series.flatMap(s => (s.values || []).filter(v => v !== null && v !== undefined && Number.isFinite(Number(v))).map(Number));
    if (!valid.length) return `<svg class="${opts.className||'client-sparkline'}" viewBox="0 0 ${w} ${h}"><text x="${w/2}" y="${h/2}" fill="#64748b" font-size="11" text-anchor="middle">no data</text></svg>`;
    const observedMin = Math.min(...valid);
    const observedMax = Math.max(...valid);
    const autoScale = opts.scale === 'auto';
    const observedRange = Math.max(observedMax - observedMin, opts.percentage ? 0.5 : 1);
    const margin = Math.max(observedRange * 0.15, opts.percentage ? 0.25 : 1);
    const max = autoScale
      ? (opts.percentage ? Math.min(100, observedMax + margin) : observedMax + margin)
      : (opts.percentage ? 100 : Math.max(observedMax, 1));
    const min = autoScale
      ? (opts.percentage ? Math.max(0, observedMin - margin) : observedMin - margin)
      : (opts.percentage ? 0 : Math.min(observedMin, 0));
    const range = (max - min) || 1;
    const step = (w - pad*2) / (count - 1);
    const point = (value, index) => [pad + index*step, h - pad - ((Number(value) - min) / range) * (h - pad*2)];
    const makePath = vals => (vals || []).reduce((result, value, index) => {
      if (value === null || value === undefined || !Number.isFinite(Number(value))) return result;
      const p = point(value, index);
      result.push((result.length ? 'L' : 'M') + p[0].toFixed(1) + ',' + p[1].toFixed(1));
      return result;
    }, []).join(' ');
    const grid = [0.25, 0.5, 0.75].map(f => `<line x1="${pad}" y1="${(h-pad-f*(h-pad*2)).toFixed(1)}" x2="${w-pad}" y2="${(h-pad-f*(h-pad*2)).toFixed(1)}" stroke="rgba(148,163,184,.18)" stroke-width=".7"/>`).join('')
      + [0.25, 0.5, 0.75].map(f => `<line x1="${(pad+f*(w-pad*2)).toFixed(1)}" y1="${pad}" x2="${(pad+f*(w-pad*2)).toFixed(1)}" y2="${h-pad}" stroke="rgba(148,163,184,.12)" stroke-width=".7"/>`).join('');
    const paths = series.map((s, index) => {
      const stroke = s.color || '#7dd3fc';
      const path = makePath(s.values);
      if (!path) return '';
      const area = index === 0 && series.length === 1 ? `${path} L ${w-pad},${h-pad} L ${pad},${h-pad} Z` : '';
      return `${area ? `<path d="${area}" fill="${stroke}" fill-opacity="0.15"/>` : ''}<path d="${path}" fill="none" stroke="${stroke}" stroke-width="2"/>`;
    }).join('');
    const points = series.map(s => (s.values || []).map((value, i) => {
      if (value === null || value === undefined || !Number.isFinite(Number(value))) return '';
      const p = point(value, i);
      return `<circle class="client-spark-point" cx="${p[0].toFixed(1)}" cy="${p[1].toFixed(1)}" r="3" fill="${s.color || '#7dd3fc'}" fill-opacity=".12" stroke="${s.color || '#7dd3fc'}" stroke-width="1"/>`;
    }).join('')).join('');
    const hoverPoints = Array.from({length: count}, (_, i) => {
      const timestamp = opts.timestamps && opts.timestamps[i] ? opts.timestamps[i] : 'unknown time';
      const details = series.map(s => {
        const value = s.values && s.values[i];
        return value === null || value === undefined || !Number.isFinite(Number(value)) ? `${s.label}: unavailable` : `${s.label}: ${Number(value).toFixed(1)}${s.unit}`;
      }).join(' · ');
      return `<rect class="client-spark-hover-point" x="${(pad + i*step - Math.max(5, step/2)).toFixed(1)}" y="${pad}" width="${Math.max(10, step).toFixed(1)}" height="${h-pad*2}" fill="transparent"><title>${esc(details)} — recorded ${esc(timestamp)}</title></rect>`;
    }).join('');
    const threshold = opts.threshold || 80;
    const thresholdLine = opts.percentage && !autoScale ? `<line x1="${pad}" y1="${h-pad-(threshold/100)*(h-pad*2)}" x2="${w-pad}" y2="${h-pad-(threshold/100)*(h-pad*2)}" stroke="#fca5a5" stroke-dasharray="3 3" stroke-width="1" opacity="0.6"/>` : '';
    return `<svg class="${opts.className||'client-sparkline'}" viewBox="0 0 ${w} ${h}" preserveAspectRatio="none" role="img" aria-label="${esc(opts.ariaLabel || opts.label || 'Usage')} history">${grid}${thresholdLine}${paths}${points}${hoverPoints}</svg>`;
  }

  async function loadHistory(modal, clientId){
    const panel = modal.querySelector('.client-history-panel');
    if (!panel) return;
    modal.querySelectorAll('.client-detail-history-cell').forEach(cell => cell.remove());
    panel.innerHTML = '<p class="client-history-loading">Loading heartbeat history…</p>';
    try {
      const data = await API.getClientHistory(clientId, 50);
      const parseNumber = value => {
        const n = Number(value);
        return Number.isFinite(n) ? n : null;
      };
      const hb = (data.heartbeats || []).slice().sort((a, b) => {
        const at = Date.parse(a.recorded_at || '');
        const bt = Date.parse(b.recorded_at || '');
        return (Number.isFinite(at) ? at : 0) - (Number.isFinite(bt) ? bt : 0);
      });
      if (hb.length < 2) {
        panel.innerHTML = `<p class="client-history-loading">Need ≥2 heartbeats to chart. Got ${hb.length}. Wait for another heartbeat.</p>`;
        return;
      }
      const cpu = hb.map(h => parseNumber(h.cpu_usage));
      const cpuTemp = hb.map(h => parseNumber(h.cpu_temp));
      const mem = hb.map(h => {
        const used = parseNumber(h.memory_used);
        const total = parseNumber(h.memory_total);
        return used !== null && total !== null && total > 0 ? (used / total) * 100 : null;
      });
      const latestWith = (field) => [...hb].reverse().find(h => parseNumber(h[field]) !== null) || hb[hb.length - 1];
      const last = latestWith('cpu_usage');
      const latestMemory = latestWith('memory_used');
      const sampleTimes = hb.map(h => h.recorded_at);
      const fmtStorage = (bytes) => {
        const n = Number(bytes);
        if (!Number.isFinite(n) || n < 0) return '—';
        if (n >= 1024 ** 4) return `${(n / (1024 ** 4)).toFixed(2)} TB`;
        if (n >= 1024 ** 3) return `${(n / (1024 ** 3)).toFixed(2)} GB`;
        if (n >= 1024 ** 2) return `${(n / (1024 ** 2)).toFixed(2)} MB`;
        if (n >= 1024) return `${(n / 1024).toFixed(1)} KB`;
        return `${Math.round(n)} B`;
      };
      const diskUsedBytes = parseNumber(last.disk_used);
      const diskTotalBytes = parseNumber(last.disk_total);
      const diskHasData = diskUsedBytes !== null && diskUsedBytes >= 0 && diskTotalBytes !== null && diskTotalBytes > 0;
      const diskUsedPct = diskHasData ? Math.max(0, Math.min(100, (diskUsedBytes / diskTotalBytes) * 100)) : 0;
      const diskUsedLabel = diskHasData ? fmtStorage(diskUsedBytes) : '—';
      const diskTotalLabel = diskHasData ? fmtStorage(diskTotalBytes) : '—';
      const memUsedBytes = parseNumber(latestMemory.memory_used);
      const memTotalBytes = parseNumber(latestMemory.memory_total);
      const memUsedGb = memUsedBytes === null ? null : (memUsedBytes / (1024 ** 3));
      const memUsedLabel = memUsedGb === null ? '—' : `${memUsedGb.toFixed(2)} GB used`;
      const latestMemPct = memUsedBytes !== null && memTotalBytes !== null && memTotalBytes > 0 ? (memUsedBytes / memTotalBytes) * 100 : null;
      const latestCpu = parseNumber(last.cpu_usage);
      const latestCpuTemp = parseNumber(last.cpu_temp);
      panel.innerHTML = `
        <div class="client-history-grid">
          <div class="client-history-cell">
            <header><span>CPU</span><b>${latestCpu === null ? '—' : `${latestCpu.toFixed(1)}%`}${latestCpuTemp === null ? '' : ` · ${latestCpuTemp.toFixed(1)}°C`}</b></header>
            ${buildSparkline(cpu, {percentage: true, threshold: 80, series: [{values: cpu, color: '#86efac', label: 'CPU usage', unit: '%'}, {values: cpuTemp, color: '#fb923c', label: 'CPU temp', unit: '°C'}], ariaLabel: 'CPU usage and temperature history', timestamps: sampleTimes})}
            <footer><span class="client-history-legend"><i class="client-history-legend-usage"></i>usage <i class="client-history-legend-temp"></i>temp</span> · ${hb.length} samples · last ${esc(last.recorded_at)}</footer>
          </div>
          <div class="client-history-cell">
            <header><span>Memory</span><b>${latestMemPct === null ? '—' : `${latestMemPct.toFixed(1)}%`} · ${memUsedLabel}</b></header>
            ${buildSparkline(mem, {percentage: true, scale: 'auto', color: '#bae6fd', label: 'Memory', unit: '%', timestamps: sampleTimes})}
            <footer>${hb.length} samples</footer>
          </div>
          <div class="client-history-cell client-history-disk-cell">
            <header><span>Disk</span><b class="client-disk-summary">${diskHasData ? `${diskUsedLabel} / ${diskTotalLabel}` : 'No data'}</b></header>
            <div class="client-disk-pie" style="--disk-used:${diskUsedPct};" role="img" aria-label="Disk usage: ${diskHasData ? `${diskUsedLabel} used of ${diskTotalLabel}` : 'data unavailable'} (${diskUsedPct.toFixed(1)} percent)"><span>${diskUsedPct.toFixed(1)}%</span></div>
            <footer>${diskHasData ? `${diskUsedLabel} used of ${diskTotalLabel}` : 'Disk data unavailable'} · ${hb.length} samples</footer>
          </div>
        </div>
        <div class="client-history-actions">
          <button class="btn btn-ghost btn-sm client-history-refresh">Refresh</button>
          <button class="btn btn-ghost btn-sm client-history-clear">Clear History</button>
          <span class="client-history-status"></span>
        </div>
      `;
      const detailGrid = modal.querySelector('.client-detail-grid');
      const historyGrid = panel.querySelector('.client-history-grid');
      if (detailGrid && historyGrid) {
        historyGrid.querySelectorAll('.client-history-cell').forEach(cell => {
          cell.classList.add('client-detail-history-cell');
          detailGrid.appendChild(cell);
        });
        historyGrid.remove();
      }
      panel.querySelector('.client-history-refresh').onclick = () => loadHistory(modal, clientId);
      panel.querySelector('.client-history-clear').onclick = async () => {
        if (!(await App.confirm('Clear heartbeat history?', 'Future heartbeats will start fresh.'))) return;
        const status = panel.querySelector('.client-history-status');
        try {
          const r = await fetch(`/api/clients/${encodeURIComponent(clientId)}/history`, {method:'DELETE'});
          status.textContent = r.ok ? 'History cleared.' : `Failed (${r.status})`;
          loadHistory(modal, clientId);
        } catch(e) { status.textContent = 'Failed: '+e.message; }
      };
    } catch(e) {
      panel.innerHTML = `<p class="client-history-loading">Failed to load history: ${esc(e.message)}</p>`;
    }
  }

  // Patch openClientDetail to inject history panel
  const prev = App.openClientDetail;
  if (prev) {
    App.openClientDetail = function(client){
      if (client && client.is_virtual) return prev.call(this, client);
      prev.call(this, client);
      const modal = document.querySelector('.client-detail-modal');
      if (!modal) return;
      if (modal.querySelector('.client-history-panel')) return;
      const details = modal.querySelector('.client-detail-grid');
      const section = document.createElement('section');
      section.className = 'client-detail-section client-history-section';
      section.innerHTML = `<div class="client-history-actions-card"><h4>Heartbeat History</h4><div class="client-history-panel"><p class="client-history-loading">Loading heartbeat history…</p></div></div>`;
      const historyCard = section.querySelector('.client-history-actions-card');
      if (details && historyCard) {
        details.appendChild(historyCard);
        section.remove();
      } else if (!details) {
        modal.appendChild(section);
      }
      loadHistory(modal, client.id);
    };
  }
})();
// Connected Clients command broadcast UI v9
(function extendCommandBroadcastUi(){
  if (typeof App === 'undefined' || typeof API === 'undefined') return;
  if (App._commandBroadcastMounted) return;
  App._commandBroadcastMounted = true;

  API.setClientDisplayCount = async function(id, maxDisplays){
    const res = await fetch(`/api/clients/${encodeURIComponent(id)}/display-count`, {
      method:'POST', headers:{'Content-Type':'application/json'},
      body: JSON.stringify({max_displays: Number(maxDisplays)}),
    });
    if (!res.ok) throw new Error(await readAppTextBounded(res, 64 * 1024));
    return readAppJsonBounded(res);
  };
  API.setClientTouchBinding = async function(id, payload){
    const res = await fetch(`/api/clients/${encodeURIComponent(id)}/touch-binding`, {
      method:'POST', headers:{'Content-Type':'application/json'},
      body: JSON.stringify(payload || {}),
    });
    if (!res.ok) throw new Error(await readAppTextBounded(res, 64 * 1024));
    return readAppJsonBounded(res);
  };
  API.sendBulkCommand = async function(clientIds, action){
    const res = await fetch('/api/clients/command-bulk', {
      method:'POST', headers:{'Content-Type':'application/json'},
      body: JSON.stringify({client_ids: clientIds, action, requested_by:'web-ui'}),
    });
    if (!res.ok) throw new Error(await readAppTextBounded(res, 64 * 1024));
    return readAppJsonBounded(res);
  };
  API.getClientCommand = async function(id){
    const res = await fetch(`/api/clients/${encodeURIComponent(id)}/command`, {method:'GET'});
    if (!res.ok) throw new Error(await readAppTextBounded(res, 64 * 1024));
    return readAppJsonBounded(res);
  };
  API.clearClientCommand = async function(id){
    const res = await fetch(`/api/clients/${encodeURIComponent(id)}/command`, {method:'DELETE'});
    if (!res.ok) throw new Error(await readAppTextBounded(res, 64 * 1024));
    return readAppJsonBounded(res);
  };

  const ACTIONS = [
    {key:'restart_renderer', label:'Restart Renderer'},
    {key:'reload_layout',    label:'Reload Layout'},
    {key:'restart_kiosk',    label:'Restart Kiosk Browser'},
    {key:'refresh_cache',    label:'Refresh Cache'},
    {key:'pull_logs',        label:'Pull Logs'},
    {key:'clear_cache',      label:'Clear Cache'},
    {key:'update_client',    label:'Update/Reinstall Client'},
  ];

  function esc(v){return String(v??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));}

  function commandOptionsHtml(){
    return ACTIONS.map(a => `<option value="${a.key}">${a.label}</option>`).join('');
  }

  async function waitForCommandResult(clientId, action, requestedAt, timeoutMs=90000) {
    const requestedMs = Date.parse(requestedAt || '');
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      await new Promise(resolve => setTimeout(resolve, 2500));
      try {
        const clients = await API.getConnectedClients(false);
        const current = clients.find(item => item.id === clientId);
        const result = current && current.last_command_result;
        const completedAt = Date.parse(current?.last_command_at || '');
        const resultRequestedAt = result && result.requested_at;
        if (result && result.action === action
          && (resultRequestedAt === requestedAt || (!Number.isNaN(requestedMs) && completedAt >= requestedMs))) {
          return result;
        }
      } catch (_) {
        // Keep waiting; a transient admin request failure must not turn a
        // successfully executing client command into a false failure.
      }
    }
    return null;
  }

  // Inject into existing detail modal
  const prevOpen = App.openClientDetail;
  App.openClientDetail = function(client){
    if (client && client.is_virtual) return prevOpen.call(this, client);
    prevOpen.call(this, client);
    const modal = document.querySelector('.client-detail-modal');
    if (!modal) return;
    if (modal.querySelector('.client-command-panel')) return;
    const section = document.createElement('section');
    section.className = 'client-detail-section client-command-panel';
    section.innerHTML = `
      <h4>Send Command</h4>
      <div class="client-command-row">
        <select class="select client-command-select">${commandOptionsHtml()}</select>
        <button class="btn btn-primary btn-sm client-command-send">Send</button>
        <button class="btn btn-ghost btn-sm client-command-poll">Check Pending</button>
        <button class="btn btn-ghost btn-sm client-command-clear">Clear Pending</button>
      </div>
      <p class="client-command-status"></p>
    `;
    modal.appendChild(section);

    const status = (msg, ok=true) => {
      const s = section.querySelector('.client-command-status');
      s.textContent = msg;
      s.style.color = ok ? '#86efac' : '#fca5a5';
    };
    if (client.last_command_result) {
      const last = client.last_command_result;
      status(`Last result: ${last.ok ? 'succeeded' : 'failed'} "${last.action || 'command'}"${last.message ? ` — ${last.message}` : ''}`, !!last.ok);
    }
    section.querySelector('.client-command-send').onclick = async () => {
      const action = section.querySelector('.client-command-select').value;
      const button = section.querySelector('.client-command-send');
      button.disabled = true;
      try {
        const r = await API.sendClientCommand(client.id, action);
        status(`Queued "${r.action}" for ${client.id} at ${esc(r.requested_at)}; waiting for execution...`);
        const result = await waitForCommandResult(client.id, action, r.requested_at);
        if (!result) {
          status(`Queued "${r.action}". No execution result received within 90 seconds.`, false);
        } else if (result.ok) {
          status(`Completed "${r.action}" at ${esc(result.finished_at || result.started_at || r.requested_at)}.`);
        } else {
          status(`Failed "${r.action}": ${esc(result.message || 'client reported failure')}`, false);
        }
      } catch(e){ status('Failed: '+e.message, false); }
      finally { button.disabled = false; }
    };
    if (!modal.querySelector('.client-display-count-panel')) {
      const countSection = document.createElement('section');
      countSection.className = 'client-detail-section client-display-count-panel';
      const detected = Number(client.installer_detected_max_displays || 1);
      const current = Number(client.max_displays || detected || 1);
      const opts = [1,2,3,4].filter(n => n <= Math.max(1, detected)).map(n => `<option value="${n}" ${n===current?'selected':''}>${n}</option>`).join('');
      countSection.innerHTML = `<h4>Active displays</h4><div class="client-command-row"><label>Enabled display count <select class="select client-display-count-select">${opts}</select></label><button class="btn btn-primary btn-sm client-display-count-save">Apply</button></div><p class="client-command-status client-display-count-status">Detected ${esc(detected)} display(s). Setting this to 1 keeps touchscreen-only mode; 2+ enables secondary browser windows.</p>`;
      modal.appendChild(countSection);
      countSection.querySelector('.client-display-count-save').onclick = async () => {
        const v = Number(countSection.querySelector('.client-display-count-select').value || 1);
        const st = countSection.querySelector('.client-display-count-status');
        if (v > 1 && !await App.confirm(`Enable ${v} active displays?`, `Active displays on ${client.name || client.id}.`)) return;
        try {
          const r = await API.setClientDisplayCount(client.id, v);
          st.textContent = `Queued display count ${r.active_max_displays}; player will restart kiosk services.`;
          st.style.color = '#86efac';
          setTimeout(() => { if (App.loadConnectedClients) App.loadConnectedClients(); }, 1500);
        } catch(e) { st.textContent = 'Failed: '+e.message; st.style.color = '#fca5a5'; }
      };
    }
    if (!modal.querySelector('.client-touch-binding-panel')) {
      const touchSection = document.createElement('section');
      touchSection.className = 'client-detail-section client-touch-binding-panel';
      const tb = client.touch_binding || {};
      const detected = Math.max(1, Number(client.installer_detected_max_displays || client.max_displays || 1));
      const displayOpts = [0,1,2,3].filter(n => n < Math.max(1, detected)).map(n => `<option value="${n}">Display ${n}</option>`).join('') || '<option value="0">Display 0</option>';
      const quickDevices = ['/dev/input/event0','/dev/input/event1','/dev/input/event2','/dev/input/event3','/dev/input/event4','/dev/input/event5'];
      const deviceOpts = quickDevices.map(p => `<option value="${p}" ${p===(tb.device_path||'')?'selected':''}>${p}</option>`).join('');
      touchSection.innerHTML = `<h4>Touchscreen binding</h4>
        <div class="client-command-row">
          <label>Touch device <input class="input client-touch-device" list="client-touch-devices-${esc(client.id)}" value="${esc(tb.device_path||'/dev/input/event0')}" placeholder="/dev/input/event0"></label>
          <datalist id="client-touch-devices-${esc(client.id)}">${deviceOpts}</datalist>
          <label>Device name <input class="input client-touch-name" value="${esc(tb.device_name||'')}" placeholder="optional; client can resolve from path"></label>
          <label>Bind to <select class="select client-touch-display-a">${displayOpts}</select></label>
          <label class="client-touch-joined-label"><input type="checkbox" class="client-touch-joined" ${tb.allow_joined_displays?'checked':''}> allow joined/tiled two-display touch surface</label>
          <label class="client-touch-display-b-wrap" style="display:none">Second display <select class="select client-touch-display-b">${displayOpts}</select></label>
          <button class="btn btn-primary btn-sm client-touch-save">Apply touch binding</button>
        </div>
        <p class="client-command-status client-touch-status">Use one display for normal touch panels. Check joined/tiled only for PCs where two physical outputs act like one touch surface, e.g. Surface Studio/NVIDIA Mosaic-style desktops.</p>`;
      modal.appendChild(touchSection);
      const idxs = tb.target_display_indexes || [0,1];
      touchSection.querySelector('.client-touch-display-a').value = String(idxs[0] ?? 0);
      touchSection.querySelector('.client-touch-display-b').value = String(idxs[1] ?? Math.min(1, detected-1));
      const toggleJoined = () => { touchSection.querySelector('.client-touch-display-b-wrap').style.display = touchSection.querySelector('.client-touch-joined').checked ? 'inline-flex' : 'none'; };
      touchSection.querySelector('.client-touch-joined').onchange = toggleJoined;
      toggleJoined();
      touchSection.querySelector('.client-touch-save').onclick = async () => {
        const joined = touchSection.querySelector('.client-touch-joined').checked;
        const a = Number(touchSection.querySelector('.client-touch-display-a').value || 0);
        const b = Number(touchSection.querySelector('.client-touch-display-b').value || 1);
        if (joined && a === b) { alert('Choose two different displays for joined/tiled touch mode.'); return; }
        if (joined && !(await App.confirm('Enable joined/tiled mode?', 'This maps the touchscreen across the active desktop on the client. Use this only for Surface/NVIDIA-style joined screens.'))) return;
        const st = touchSection.querySelector('.client-touch-status');
        try {
          const r = await API.setClientTouchBinding(client.id, {device_path: touchSection.querySelector('.client-touch-device').value || null, device_name: touchSection.querySelector('.client-touch-name').value || null, target_display_indexes: joined ? [a,b] : [a], allow_joined_displays: joined});
          st.textContent = `Queued touch binding for ${joined ? 'joined displays '+a+','+b : 'display '+a}; player will reload labwc/browser services.`;
          st.style.color = '#86efac';
          setTimeout(() => { if (App.loadConnectedClients) App.loadConnectedClients(); }, 1500);
        } catch(e) { st.textContent = 'Failed: '+e.message; st.style.color = '#fca5a5'; }
      };
    }
    section.querySelector('.client-command-poll').onclick = async () => {
      try {
        const r = await API.getClientCommand(client.id);
        status(r ? `Pending: ${r.action} (queued ${esc(r.requested_at)})` : 'No pending command.', !!r);
      } catch(e){ status('Failed: '+e.message, false); }
    };
    section.querySelector('.client-command-clear').onclick = async () => {
      try { const r = await API.clearClientCommand(client.id); status(`Cleared pending command (${r.cleared}).`, true); }
      catch(e){ status('Failed: '+e.message, false); }
    };
  };

  // Inject into existing bulk bar
  const prevBulk = App.renderConnectedClients;
  App.renderConnectedClients = function(clients){
    prevBulk.call(this, clients);
    const bar = document.getElementById('client-bulk-bar');
    if (!bar) return;
    if (bar.querySelector('.client-bulk-command')) return;
    const wrap = document.createElement('div');
    wrap.className = 'client-bulk-command';
    wrap.innerHTML = `
      <label class="client-bulk-command-label">
        Broadcast:
        <select class="select client-bulk-command-select">${commandOptionsHtml()}</select>
      </label>
      <button class="btn btn-secondary btn-sm client-bulk-command-send">Send to Selected</button>
      <span class="client-bulk-command-status"></span>
    `;
    bar.appendChild(wrap);
    const status = (msg, ok=true) => {
      const s = wrap.querySelector('.client-bulk-command-status');
      s.textContent = msg; s.style.color = ok ? '#86efac' : '#fca5a5';
    };
    wrap.querySelector('.client-bulk-command-send').onclick = async () => {
      const ids = Array.from(App._bulkSelection || []);
      if (!ids.length) { status('Select clients first.', false); return; }
      const action = wrap.querySelector('.client-bulk-command-select').value;
      try {
        const r = await API.sendBulkCommand(ids, action);
        status(`Queued "${action}" for ${r.queued}/${ids.length} clients.`);
      } catch(e){ status('Failed: '+e.message, false); }
    };
  };
})();
// Connected Clients command history UI
(function extendClientCommandHistoryUi(){
  if (typeof App === 'undefined' || typeof API === 'undefined') return;
  if (App._commandHistoryMounted) return;
  App._commandHistoryMounted = true;

  function esc(v){return String(v??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));}

  function statusBadge(status){
    const value = String(status || 'queued');
    return `<span class="client-cmdhist-badge client-cmdhist-${esc(value)}">${esc(value)}</span>`;
  }

  function resultDetail(row){
    const result = row && row.result;
    if (!result) return row && row.status === 'queued' ? 'Waiting for the player to pick this up.' : '';
    const message = result.message || result.action || '';
    if (result.ok === true) return message ? `Succeeded: ${message}` : 'Succeeded';
    if (result.ok === false) return message ? `Failed: ${message}` : 'Failed';
    return message;
  }

  function renderRows(commands){
    if (!commands.length) {
      return '<p class="client-cmdhist-empty">No commands have been issued for this client yet.</p>';
    }
    return `<div class="client-cmdhist-list">${commands.map(row => {
      const canCancel = row.status === 'queued';
      return `<article class="client-cmdhist-row" data-command-id="${esc(row.id || '')}">
        <div class="client-cmdhist-main">
          <strong class="client-cmdhist-action">${esc(row.action || 'command')}</strong>
          ${statusBadge(row.status)}
        </div>
        <div class="client-cmdhist-meta">
          <span>Requested by ${esc(row.requested_by || 'unknown')}</span>
          <span>Requested ${esc(row.requested_at || '—')}</span>
          <span>Delivered ${esc(row.delivered_at || '—')}</span>
          <span>Finished ${esc(row.finished_at || '—')}</span>
          <span>Expires ${esc(row.expires_at || '—')}</span>
        </div>
        <div class="client-cmdhist-result">${esc(resultDetail(row))}</div>
        ${canCancel ? `<button type="button" class="btn btn-ghost btn-sm client-cmdhist-cancel" data-command-id="${esc(row.id || '')}">Cancel</button>` : ''}
      </article>`;
    }).join('')}</div>`;
  }

  async function loadHistory(section, client){
    const body = section.querySelector('.client-cmdhist-body');
    const status = section.querySelector('.client-cmdhist-status');
    if (!body) return;
    body.innerHTML = '<p class="client-cmdhist-empty">Loading command history…</p>';
    try {
      const data = await API.getClientCommandHistory(client.id, 50);
      const commands = Array.isArray(data && data.commands) ? data.commands : [];
      body.innerHTML = renderRows(commands);
      if (status) status.textContent = commands.length ? `${commands.length} recent command(s).` : '';
      body.querySelectorAll('.client-cmdhist-cancel').forEach(button => {
        button.onclick = async () => {
          const commandId = button.getAttribute('data-command-id') || '';
          if (!commandId) return;
          button.disabled = true;
          try {
            await API.cancelClientCommand(client.id, commandId);
            await loadHistory(section, client);
          } catch (error) {
            if (status) {
              status.textContent = 'Cancel failed: ' + (error && error.message ? error.message : 'unknown error');
              status.style.color = '#fca5a5';
            }
            button.disabled = false;
          }
        };
      });
    } catch (error) {
      body.innerHTML = `<p class="client-cmdhist-empty">${esc(error && error.message ? error.message : 'Failed to load command history')}</p>`;
    }
  }

  const previousOpen = App.openClientDetail;
  App.openClientDetail = function(client){
    if (client && client.is_virtual) return previousOpen.call(this, client);
    previousOpen.call(this, client);
    const modal = document.querySelector('.client-detail-modal');
    if (!modal || !client) return;
    if (modal.querySelector('.client-command-history-panel')) return;
    const section = document.createElement('section');
    section.className = 'client-detail-section client-command-history-panel';
    section.innerHTML = `
      <h4>Command History</h4>
      <div class="client-command-row">
        <button type="button" class="btn btn-ghost btn-sm client-cmdhist-refresh">Refresh</button>
      </div>
      <p class="client-command-status client-cmdhist-status"></p>
      <div class="client-cmdhist-body"></div>
    `;
    const cmdPanel = modal.querySelector('.client-command-panel');
    if (cmdPanel && cmdPanel.nextSibling) modal.insertBefore(section, cmdPanel.nextSibling);
    else modal.appendChild(section);
    section.querySelector('.client-cmdhist-refresh').onclick = () => loadHistory(section, client);
    loadHistory(section, client);
  };
})();
// Connected Clients diagnostics bundle UI
(function extendClientDiagnosticsBundlesUi(){
  if (typeof App === 'undefined' || typeof API === 'undefined') return;
  if (App._diagnosticsBundlesMounted) return;
  App._diagnosticsBundlesMounted = true;

  function esc(v){return String(v??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));}

  function formatBytes(value){
    const size = Number(value || 0);
    if (!Number.isFinite(size) || size < 0) return '0 B';
    if (size < 1024) return `${size} B`;
    if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KiB`;
    return `${(size / (1024 * 1024)).toFixed(2)} MiB`;
  }

  function renderBundles(bundles){
    if (!bundles.length) {
      return '<p class="client-diagbundle-empty">No diagnostics bundles have been uploaded for this client yet.</p>';
    }
    return `<div class="client-diagbundle-list">${bundles.map(row => `
      <article class="client-diagbundle-row" data-bundle-id="${esc(row.bundle_id || '')}">
        <div class="client-diagbundle-main">
          <strong>${esc(row.created_at || 'unknown time')}</strong>
          <span>${esc(formatBytes(row.size_bytes))}</span>
        </div>
        <div class="client-diagbundle-meta">
          <span>Bundle ${esc(row.bundle_id || '—')}</span>
          <span>Requested by ${esc(row.requested_by || 'unknown')}</span>
          <span>Expires ${esc(row.expires_at || '—')}</span>
        </div>
        <button type="button" class="btn btn-ghost btn-sm client-diagbundle-download" data-bundle-id="${esc(row.bundle_id || '')}">Download</button>
      </article>`).join('')}</div>`;
  }

  async function loadBundles(section, client){
    const body = section.querySelector('.client-diagbundle-body');
    const status = section.querySelector('.client-diagbundle-status');
    if (!body) return;
    body.innerHTML = '<p class="client-diagbundle-empty">Loading diagnostics bundles…</p>';
    try {
      const data = await API.getClientDiagnosticsBundles(client.id);
      const bundles = Array.isArray(data && data.bundles) ? data.bundles : [];
      body.innerHTML = renderBundles(bundles);
      if (status) status.textContent = bundles.length ? `${bundles.length} bundle(s) available.` : '';
      body.querySelectorAll('.client-diagbundle-download').forEach(button => {
        button.onclick = async () => {
          const bundleId = button.getAttribute('data-bundle-id') || '';
          if (!bundleId) return;
          button.disabled = true;
          try {
            const file = await API.downloadClientDiagnosticsBundle(client.id, bundleId);
            const url = URL.createObjectURL(file.blob);
            const link = document.createElement('a');
            link.href = url;
            link.download = file.filename || `${bundleId}.tar.gz`;
            document.body.appendChild(link);
            link.click();
            link.remove();
            URL.revokeObjectURL(url);
            if (status) status.textContent = `Downloaded ${bundleId}.`;
          } catch (error) {
            if (status) {
              status.textContent = 'Download failed: ' + (error && error.message ? error.message : 'unknown error');
              status.style.color = '#fca5a5';
            }
          } finally {
            button.disabled = false;
          }
        };
      });
    } catch (error) {
      body.innerHTML = `<p class="client-diagbundle-empty">${esc(error && error.message ? error.message : 'Failed to load diagnostics bundles')}</p>`;
    }
  }

  const previousOpen = App.openClientDetail;
  App.openClientDetail = function(client){
    if (client && client.is_virtual) return previousOpen.call(this, client);
    previousOpen.call(this, client);
    const modal = document.querySelector('.client-detail-modal');
    if (!modal || !client) return;
    if (modal.querySelector('.client-diagnostics-bundles-panel')) return;
    const section = document.createElement('section');
    section.className = 'client-detail-section client-diagnostics-bundles-panel';
    section.innerHTML = `
      <h4>Diagnostics Bundles</h4>
      <div class="client-command-row">
        <button type="button" class="btn btn-secondary btn-sm client-detail-pull-logs">Pull Logs</button>
        <button type="button" class="btn btn-ghost btn-sm client-detail-clear-cache">Clear Cache</button>
        <button type="button" class="btn btn-ghost btn-sm client-diagbundle-refresh">Refresh</button>
      </div>
      <p class="client-command-status client-diagbundle-status"></p>
      <div class="client-diagbundle-body"></div>
    `;
    const historyPanel = modal.querySelector('.client-command-history-panel');
    if (historyPanel && historyPanel.nextSibling) modal.insertBefore(section, historyPanel.nextSibling);
    else modal.appendChild(section);
    const status = section.querySelector('.client-diagbundle-status');
    section.querySelector('.client-diagbundle-refresh').onclick = () => loadBundles(section, client);
    section.querySelector('.client-detail-pull-logs').onclick = async () => {
      try {
        await API.sendClientCommand(client.id, 'pull_logs');
        if (status) { status.style.color = '#86efac'; status.textContent = 'Pull Logs queued. Refresh after the player uploads the bundle.'; }
      } catch (error) {
        if (status) { status.style.color = '#fca5a5'; status.textContent = 'Pull Logs failed: ' + (error && error.message ? error.message : 'unknown error'); }
      }
    };
    section.querySelector('.client-detail-clear-cache').onclick = async () => {
      if (!await App.confirm(`Clear cache on "${client.name || client.id}"?`, 'This removes cached media and browser caches, then reloads the player. Client identity, tokens, and server configuration are kept.')) return;
      try {
        await API.sendClientCommand(client.id, 'clear_cache');
        if (status) { status.style.color = '#86efac'; status.textContent = 'Clear Cache queued.'; }
      } catch (error) {
        if (status) { status.style.color = '#fca5a5'; status.textContent = 'Clear Cache failed: ' + (error && error.message ? error.message : 'unknown error'); }
      }
    };
    loadBundles(section, client);
  };
})();
// Connected Clients last command result UI v10
(function extendLastCommandResultUi(){
  if (typeof App === 'undefined') return;
  if (App._lastCommandResultMounted) return;
  App._lastCommandResultMounted = true;

  function esc(v){return String(v??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));}

  function buildPanel(client){
    const result = client.last_command_result;
    const at = client.last_command_at;
    if (!result) {
      return `
        <h4>Last Command Result</h4>
        <p class="client-lastcmd-empty">No command has been executed yet for this client.</p>
      `;
    }
    const ok = result.ok === true;
    const cls = ok ? 'client-lastcmd-ok' : 'client-lastcmd-fail';
    return `
      <h4>Last Command Result</h4>
      <div class="client-lastcmd ${cls}">
        <div class="client-lastcmd-row">
          <span class="client-lastcmd-action">${esc(result.action || '')}</span>
          <span class="client-lastcmd-badge">${ok ? 'OK' : 'FAILED'}</span>
        </div>
        <div class="client-lastcmd-msg">${esc(result.message || '')}</div>
        <div class="client-lastcmd-meta">
          <span>Started: ${esc(result.started_at || '')}</span>
          <span>Finished: ${esc(result.finished_at || '')}</span>
          <span>Reported at: ${esc(at || '')}</span>
        </div>
      </div>
    `;
  }

  const prev = App.openClientDetail;
  if (prev) {
    App.openClientDetail = function(client){
      if (client && client.is_virtual) return prev.call(this, client);
      prev.call(this, client);
      const modal = document.querySelector('.client-detail-modal');
      if (!modal) return;
      if (modal.querySelector('.client-lastcmd')) return;
      const section = document.createElement('section');
      section.className = 'client-detail-section client-lastcmd-section';
      section.innerHTML = buildPanel(client);
      // insert AFTER command panel (which uses class client-command-panel) if present
      const cmdPanel = modal.querySelector('.client-command-panel');
      if (cmdPanel && cmdPanel.nextSibling) {
        modal.insertBefore(section, cmdPanel.nextSibling);
      } else {
        modal.appendChild(section);
      }
    };
  }
})();
// Connected Clients multi-display + per-display layout assignment UI v12
(function extendMultiDisplayUi(){
  if (typeof App === 'undefined' || typeof API === 'undefined') return;
  if (App._multiDisplayMountedV12) return;
  App._multiDisplayMountedV12 = true;

  function esc(v){return String(v??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));}
  function layoutName(id){
    if (!id) return '—';
    const layouts = (App.state && App.state.layouts) || [];
    const l = layouts.find(x => x.id === id);
    return l ? (l.name || l.id) : id;
  }

  async function ensureLayouts(){
    App.state = App.state || {};
    if (Array.isArray(App.state.layouts) && App.state.layouts.length) return App.state.layouts;
    if (typeof API.getLayouts === 'function') {
      App.state.layouts = await API.getLayouts();
      return App.state.layouts;
    }
    const r = await fetch('/api/layouts');
    if (!r.ok) throw new Error(await readAppTextBounded(r, 64 * 1024));
    App.state.layouts = await readAppJsonBounded(r);
    return App.state.layouts;
  }

  API.getClientDisplays = async function(id){
    const r = await fetch(`/api/clients/${encodeURIComponent(id)}/displays`, {method:'GET'});
    if (!r.ok) throw new Error(await readAppTextBounded(r, 64 * 1024));
    return readAppJsonBounded(r);
  };
  API.bulkAssignDisplays = async function(id, layoutId){
    const r = await fetch(`/api/clients/${encodeURIComponent(id)}/displays/bulk-assign`, {
      method:'POST', headers:{'Content-Type':'application/json'},
      body: JSON.stringify({layout_id: layoutId || null}),
    });
    if (!r.ok) throw new Error(await readAppTextBounded(r, 64 * 1024));
    return readAppJsonBounded(r);
  };
  API.assignDisplayLayout = async function(id, idx, layoutId){
    const r = await fetch(`/api/clients/${encodeURIComponent(id)}/displays/${idx}/layout`, {
      method:'POST', headers:{'Content-Type':'application/json'},
      body: JSON.stringify({layout_id: layoutId || null}),
    });
    if (!r.ok) throw new Error(await readAppTextBounded(r, 64 * 1024));
    return readAppJsonBounded(r);
  };
  API.sendDisplayCommand = async function(id, idx, action, payload={}){
    const r = await fetch(`/api/clients/${encodeURIComponent(id)}/displays/${idx}/command`, {
      method:'POST', headers:{'Content-Type':'application/json'},
      body: JSON.stringify({action, payload:{display_index:idx, ...payload}, requested_by:'web-ui'}),
    });
    if (!r.ok) throw new Error(await readAppTextBounded(r, 64 * 1024));
    return readAppJsonBounded(r);
  };

  function layoutOptionsHtml(selectedId, includeClear=true){
    const layouts = (App.state && App.state.layouts) || [];
    const opts = [];
    if (includeClear) opts.push(`<option value="">— No layout —</option>`);
    for (const l of layouts) {
      const sel = selectedId && l.id === selectedId ? ' selected' : '';
      opts.push(`<option value="${esc(l.id)}"${sel}>${esc(l.name || l.id)}</option>`);
    }
    return opts.join('');
  }

  function displayMode(d){
    if (!d.width || !d.height) return '—';
    const refresh = d.refresh_rate ? ` @ ${d.refresh_rate}Hz` : '';
    return `${d.width}×${d.height}${refresh}`;
  }

  // Keep the display API helpers above for the preview/quick-action tiles; do not
  // inject the old redundant tabular assignment section into the client modal.
})();


// Connected Clients display preview/live tile UI v13
(function extendClientDisplayTilesUi(){
  if (typeof App === 'undefined' || typeof API === 'undefined') return;
  if (App._displayTilesMountedV13) return;
  App._displayTilesMountedV13 = true;

  function esc(v){return String(v??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));}
  function layoutName(id){
    if (!id) return 'No layout';
    const layouts = (App.state && App.state.layouts) || App._clientLayouts || [];
    const l = layouts.find(x => x.id === id);
    return l ? (l.name || l.id) : id;
  }
  async function ensureLayouts(){
    App.state = App.state || {};
    if (Array.isArray(App.state.layouts) && App.state.layouts.length) return App.state.layouts;
    if (Array.isArray(App._clientLayouts) && App._clientLayouts.length) { App.state.layouts = App._clientLayouts; return App.state.layouts; }
    if (typeof API.getLayouts === 'function') App.state.layouts = await API.getLayouts();
    else {
      const layoutsResponse = await fetch('/api/layouts');
      if (!layoutsResponse.ok) throw new Error(await readAppTextBounded(layoutsResponse, 64 * 1024));
      App.state.layouts = await readAppJsonBounded(layoutsResponse);
    }
    return App.state.layouts;
  }
  if (!API.getClientDisplays) {
    API.getClientDisplays = async function(id){
      const r = await fetch(`/api/clients/${encodeURIComponent(id)}/displays`, {method:'GET'});
      if (!r.ok) throw new Error(await readAppTextBounded(r, 64 * 1024));
      return readAppJsonBounded(r);
    };
  }
  if (!API.sendDisplayCommand) {
    API.sendDisplayCommand = async function(id, idx, action, payload={}){
      const r = await fetch(`/api/clients/${encodeURIComponent(id)}/displays/${idx}/command`, {
        method:'POST', headers:{'Content-Type':'application/json'},
        body: JSON.stringify({action, payload:{display_index:idx, ...payload}, requested_by:'web-ui'}),
      });
      if (!r.ok) throw new Error(await readAppTextBounded(r, 64 * 1024));
      return readAppJsonBounded(r);
    };
  }
  if (!API.assignDisplayLayout) {
    API.assignDisplayLayout = async function(id, idx, layoutId){
      const r = await fetch(`/api/clients/${encodeURIComponent(id)}/displays/${idx}/layout`, {
        method:'POST', headers:{'Content-Type':'application/json'},
        body: JSON.stringify({layout_id: layoutId || null}),
      });
      if (!r.ok) throw new Error(await readAppTextBounded(r, 64 * 1024));
      return readAppJsonBounded(r);
    };
  }
  function modeText(d){
    if (!d.width || !d.height) return 'No mode';
    return `${d.width}×${d.height}${d.refresh_rate ? ' @ '+d.refresh_rate+'Hz' : ''}`;
  }
  function statusClass(d){
    const s = d.status || 'unknown';
    return String(s).toLowerCase().replace(/[^a-z0-9_-]+/g,'-').replace(/^-+|-+$/g,'').slice(0,40) || 'unknown';
  }
  function displayHealthValue(d){
    const health = String(d && d.health || '').toLowerCase();
    return ['ok', 'blank', 'frozen', 'sleeping'].includes(health) ? health : '';
  }
  function displayHealthLabel(health){
    return ({ ok: 'Healthy', blank: 'Blank', frozen: 'Frozen', sleeping: 'Sleeping' })[health] || '';
  }
  function formatWatchdogWhen(value){
    if (!value) return '';
    const date = new Date(value);
    if (Number.isNaN(date.getTime())) return String(value);
    const delta = Date.now() - date.getTime();
    if (delta >= 0 && delta < 90 * 1000) return 'just now';
    if (delta >= 0 && delta < 90 * 60 * 1000) return `${Math.max(1, Math.round(delta / 60000))} min ago`;
    return date.toLocaleString();
  }
  function displayHealthMeta(d){
    const parts = [];
    if (d && d.health_since) parts.push(`since ${formatWatchdogWhen(d.health_since)}`);
    if (d && d.watchdog_last_recovery) parts.push(`last recovery ${formatWatchdogWhen(d.watchdog_last_recovery)}`);
    if (d && d.watchdog_reason) parts.push(String(d.watchdog_reason));
    return parts.join(' · ');
  }
  function displayHealthPillHtml(d){
    const health = displayHealthValue(d);
    if (!health) return '';
    const meta = displayHealthMeta(d);
    const title = meta ? `${displayHealthLabel(health)} · ${meta}` : displayHealthLabel(health);
    return `<span class="client-display-health-pill client-display-health-${esc(health)}" title="${esc(title)}">${esc(displayHealthLabel(health))}</span>`;
  }
  function clientHasUnhealthyDisplay(displays){
    return (displays || []).some(d => ['blank', 'frozen'].includes(displayHealthValue(d)));
  }
  window.displayHealthValue = displayHealthValue;
  window.displayHealthPillHtml = displayHealthPillHtml;
  window.displayHealthMeta = displayHealthMeta;
  window.clientHasUnhealthyDisplay = clientHasUnhealthyDisplay;
  function tileHtml(d, compact=false){
    const assigned = !!d.assigned_layout_id;
    const title = d.label || d.connector || `Display ${d.display_index}`;
    const preview = assigned
      ? `<iframe class="client-display-tile-frame" src="/preview.html?layout=${encodeURIComponent(d.assigned_layout_id)}&display=${encodeURIComponent(d.display_index)}" loading="lazy" sandbox="allow-scripts allow-same-origin"></iframe>`
      : `<div class="client-display-tile-empty"><strong>No layout</strong><span>Waiting for publish</span></div>`;
    const healthMeta = displayHealthMeta(d);
    return `<article class="client-display-tile ${compact?'compact':''} status-${esc(statusClass(d))}" data-display-index="${esc(d.display_index)}">
      <div class="client-display-tile-preview">${preview}</div>
      <div class="client-display-live-controls"><button class="btn btn-ghost btn-sm client-display-live-button" type="button">Live View</button><span class="client-display-live-status"></span></div>
      <div class="client-display-tile-meta">
        <div class="client-display-tile-title"><span>${esc(d.display_index)}</span><b>${esc(title)}</b>${displayHealthPillHtml(d)}</div>
        <div class="client-display-tile-sub">:${esc(d.port)} · ${esc(modeText(d))}</div>
        <div class="client-display-tile-row"><span class="client-display-status client-display-status-${esc(statusClass(d))}">${esc(d.status || 'unknown')}</span><em>${esc(layoutName(d.assigned_layout_id))}</em></div>
        ${healthMeta ? `<div class="client-display-health-meta">${esc(healthMeta)}</div>` : ''}
      </div>
    </article>`;
  }
  function wireLiveView(container, client){
    container.querySelectorAll('.client-display-live-button').forEach(button => {
      if (button.dataset.liveWired === '1') return;
      button.dataset.liveWired = '1';
      const tile = button.closest('.client-display-tile');
      const preview = tile?.querySelector('.client-display-tile-preview');
      const status = tile?.querySelector('.client-display-live-status');
      const displayIndex = Number(tile?.dataset.displayIndex);
      if (!preview || !Number.isInteger(displayIndex)) return;
      const fallback = preview.innerHTML;
      let timer = null;
      let stopped = false;
      let liveObjectUrl = null;
      const setStatus = (text, kind='') => { if (status) { status.textContent = text; status.dataset.state = kind; } };
      const clearFrame = () => {
        if (liveObjectUrl) { URL.revokeObjectURL(liveObjectUrl); liveObjectUrl = null; }
      };
      const restore = () => {
        if (timer) { clearInterval(timer); timer = null; }
        clearFrame();
        preview.innerHTML = fallback;
        button.textContent = 'Live View';
        button.disabled = false;
        setStatus('');
      };
      const fetchFrame = async () => {
        if (stopped) return;
        try {
          const url = `/clients/${encodeURIComponent(client.id)}/screenshot?display=${displayIndex}&t=${Date.now()}`;
          const response = await fetch(url, {cache:'no-store', credentials:'same-origin'});
          if (response.status === 204) { setStatus('Waiting for client capture…'); return; }
          if (!response.ok) throw new Error(`HTTP ${response.status}`);
          const blob = await readAppBlobBounded(response, 8 * 1024 * 1024);
          clearFrame();
          liveObjectUrl = URL.createObjectURL(blob);
          let image = preview.querySelector('.client-display-live-frame');
          if (!image) { preview.innerHTML = ''; image = document.createElement('img'); image.className = 'client-display-live-frame'; preview.appendChild(image); }
          image.src = liveObjectUrl;
          image.alt = `Live display ${displayIndex}`;
          setStatus(`Live · ${new Date().toLocaleTimeString()}`, 'live');
        } catch (error) {
          setStatus(`Live view unavailable: ${error.message}`, 'error');
        }
      };
      button.onclick = async () => {
        if (timer) {
          stopped = true;
          try { await API.sendDisplayCommand(client.id, displayIndex, 'stop_display_preview', {display_index: displayIndex}); } catch (_) {}
          restore();
          return;
        }
        stopped = false;
        button.disabled = true;
        button.textContent = 'Starting…';
        setStatus('Requesting live capture…');
        try {
          await API.sendDisplayCommand(client.id, displayIndex, 'start_display_preview', {display_index: displayIndex, interval_seconds: 1, duration_seconds: 120});
          button.disabled = false;
          button.textContent = 'Stop Live View';
          timer = setInterval(fetchFrame, 1000);
          await fetchFrame();
        } catch (error) {
          button.disabled = false;
          button.textContent = 'Live View';
          setStatus(`Live view request failed: ${error.message}`, 'error');
        }
      };
    });
  }
  function layoutOptionsHtml(selectedId){
    const layouts = (App.state && App.state.layouts) || App._clientLayouts || [];
    return `<option value="">— No layout —</option>` + layouts.map(l => `<option value="${esc(l.id)}" ${selectedId===l.id?'selected':''}>${esc(l.name || l.id)}</option>`).join('');
  }
  async function renderCardTiles(card, client){
    if (!client || client.enrolled === false) return;
    let root = card.querySelector('.client-card-display-strip');
    if (!root) {
      root = document.createElement('div');
      root.className = 'client-card-display-strip';
      root.innerHTML = '<span class="client-card-display-loading">Loading displays…</span>';
      const last = card.querySelector('.client-last-seen') || card.lastElementChild;
      last?.insertAdjacentElement('afterend', root);
    }
    try {
      await ensureLayouts();
      const displays = await API.getClientDisplays(client.id);
      if (!displays.length) { root.innerHTML = '<span class="client-card-display-loading">No displays reported</span>'; return; }
      const active = displays.filter(d => ['online', 'connected'].includes(String(d.status || '').toLowerCase()));
      const inactive = displays.filter(d => !['online', 'connected'].includes(String(d.status || '').toLowerCase()));
      const activeVisible = active.slice(0, 4);
      const activeOverflow = active.length > activeVisible.length
        ? `<span class="client-card-display-more">+${active.length - activeVisible.length} active display${active.length - activeVisible.length === 1 ? '' : 's'}</span>`
        : '';
      const inactiveHtml = inactive.length
        ? `<details class="client-card-disconnected-displays"><summary>${inactive.length} disconnected display${inactive.length === 1 ? '' : 's'}</summary><div class="client-card-disconnected-list">${inactive.map(d => tileHtml(d, true)).join('')}</div></details>`
        : '';
      root.classList.toggle('client-card-display-focus', active.length === 1 && inactive.length > 0);
      root.innerHTML = activeVisible.map(d => tileHtml(d, true)).join('') + activeOverflow + inactiveHtml;
      let badge = card.querySelector('.client-display-unhealthy-badge');
      if (clientHasUnhealthyDisplay(displays)) {
        if (!badge) {
          badge = document.createElement('span');
          badge.className = 'client-display-unhealthy-badge';
          const identity = card.querySelector('.client-name') || card.querySelector('.client-card-kicker');
          identity?.insertAdjacentElement('afterend', badge);
        }
        badge.textContent = 'Display alert';
        badge.title = 'One or more displays reported a blank or frozen screen';
      } else if (badge) {
        badge.remove();
      }
      wireLiveView(root, client);
    } catch(e) {
      root.innerHTML = `<span class="client-card-display-loading">Display load failed</span>`;
    }
  }
  async function renderDetailTiles(modal, client){
    let section = modal.querySelector('.client-display-tiles-section');
    if (!section) {
      section = document.createElement('section');
      section.className = 'client-detail-section client-display-tiles-section';
      section.innerHTML = `<h4>Display previews / quick actions</h4><div class="client-display-tiles-status">Loading display previews…</div><div class="client-display-tiles-grid"></div>`;
      const displaysSection = modal.querySelector('.client-detail-section:last-of-type');
      if (displaysSection && displaysSection.nextSibling) modal.insertBefore(section, displaysSection.nextSibling);
      else modal.appendChild(section);
    }
    const status = section.querySelector('.client-display-tiles-status');
    const grid = section.querySelector('.client-display-tiles-grid');
    try {
      await ensureLayouts();
      const displays = await API.getClientDisplays(client.id);
      if (!displays.length) { status.textContent = 'No displays reported yet.'; grid.innerHTML = ''; return; }
      status.textContent = `${displays.length} display(s) reported. Thumbnails show assigned layout previews or no-layout state.`;
      grid.innerHTML = displays.map(d => {
        const orientation = ['normal', 'rotated_right', 'rotated_left', 'flipped'].includes(d.orientation) ? d.orientation : 'normal';
        return `<div class="client-display-tile-wrap" data-display-index="${esc(d.display_index)}" data-assigned-layout-id="${esc(d.assigned_layout_id || '')}">
        ${tileHtml(d, false)}
        <div class="client-display-tile-actions">
          <div style="display:flex;align-items:center;gap:.5rem;padding:.25rem 0;font-size:.78rem;">
            <span style="color:var(--text-dim,#888);white-space:nowrap;">Orientation</span>
            <select class="select" data-orientation="${esc(orientation)}" style="font-size:.78rem;flex:1;">
              <option value="normal" ${orientation === 'normal' ? 'selected' : ''}>Landscape (normal)</option>
              <option value="rotated_right" ${orientation === 'rotated_right' ? 'selected' : ''}>Portrait (rotate right)</option>
              <option value="rotated_left" ${orientation === 'rotated_left' ? 'selected' : ''}>Portrait (rotate left)</option>
              <option value="flipped" ${orientation === 'flipped' ? 'selected' : ''}>Flipped (180°)</option>
            </select>
          </div>
        </div>
        <div class="client-display-tile-publish">
          <select class="select client-display-tile-layout">${layoutOptionsHtml(d.assigned_layout_id)}</select>
          <button class="btn btn-primary btn-sm client-display-tile-assign">Publish</button>
        </div>
        <div class="client-display-tile-actions">
          <label class="client-display-static-sign"><input type="checkbox" class="client-display-static-toggle" ${d.watchdog_static ? 'checked' : ''}> Static sign</label>
          <button class="btn btn-ghost btn-sm" data-action="reload_layout">Reload</button>
          <button class="btn btn-ghost btn-sm" data-action="restart_renderer">Renderer</button>
          <button class="btn btn-ghost btn-sm client-display-tile-open" ${d.assigned_layout_id?'':'disabled'}>Open Preview</button>
        </div>
        <div class="client-display-tile-action-status"></div>
      </div>`;
      }).join('');
      wireLiveView(grid, client);
      grid.querySelectorAll('.client-display-tile-assign').forEach(btn => {
        btn.onclick = async () => {
          const wrap = btn.closest('.client-display-tile-wrap');
          const idx = Number(wrap.dataset.displayIndex);
          const sel = wrap.querySelector('.client-display-tile-layout');
          const st = wrap.querySelector('.client-display-tile-action-status');
          try {
            const r = await API.assignDisplayLayout(client.id, idx, sel.value || null);
            st.textContent = `Published ${layoutName(r.assigned_layout_id)}; reload queued.`;
            st.style.color = '#86efac';
            await renderDetailTiles(modal, client);
          } catch(e) { st.textContent = 'Publish failed: '+e.message; st.style.color = '#fca5a5'; }
        };
      });
      grid.querySelectorAll('[data-action]').forEach(btn => {
        btn.onclick = async () => {
          const wrap = btn.closest('.client-display-tile-wrap');
          const idx = Number(wrap.dataset.displayIndex);
          const st = wrap.querySelector('.client-display-tile-action-status');
          try { await API.sendDisplayCommand(client.id, idx, btn.dataset.action); st.textContent = `Queued ${btn.dataset.action} for display ${idx}.`; st.style.color = '#86efac'; }
          catch(e){ st.textContent = 'Command failed: '+e.message; st.style.color = '#fca5a5'; }
        };
      });
      grid.querySelectorAll('.client-display-static-toggle').forEach(input => {
        input.onchange = async () => {
          const wrap = input.closest('.client-display-tile-wrap');
          const idx = Number(wrap.dataset.displayIndex);
          const st = wrap.querySelector('.client-display-tile-action-status');
          const next = !!input.checked;
          try {
            const result = await API.setDisplayWatchdogStatic(client.id, idx, next);
            input.checked = !!result.watchdog_static;
            st.textContent = result.watchdog_static ? 'Static sign enabled.' : 'Static sign disabled.';
            st.style.color = '#86efac';
          } catch(e) {
            input.checked = !next;
            st.textContent = 'Static sign update failed: '+e.message;
            st.style.color = '#fca5a5';
          }
        };
      });
      grid.querySelectorAll('.client-display-tile-open').forEach(btn => {
        btn.onclick = () => {
          const wrap = btn.closest('.client-display-tile-wrap');
          const idx = Number(wrap.dataset.displayIndex);
          const sel = wrap.querySelector('.client-display-tile-layout');
          if (sel.value) window.open(`/preview.html?layout=${encodeURIComponent(sel.value)}&display=${encodeURIComponent(idx)}`, '_blank');
        };
      });
      grid.querySelectorAll('select[data-orientation]').forEach(sel => {
        sel.onchange = async () => {
          const wrap = sel.closest('.client-display-tile-wrap');
          const idx = Number(wrap.dataset.displayIndex);
          const st = wrap.querySelector('.client-display-tile-action-status');
          const orig = sel.dataset.orientation;
          try {
            await API.updateDisplayOrientation(client.id, idx, sel.value);
            sel.dataset.orientation = sel.value;
            st.textContent = `Orientation set to ${sel.value} for display ${idx}.`;
            st.style.color = '#86efac';
          } catch(e) {
            sel.value = orig;
            st.textContent = 'Orientation update failed: '+e.message;
            st.style.color = '#fca5a5';
          }
        };
      });
    } catch(e) {
      status.textContent = 'Failed to load display previews: '+e.message;
      grid.innerHTML = '';
    }
  }

  const prevRender = App.renderConnectedClients;
  if (prevRender) {
    App.renderConnectedClients = function(clients){
      const result = prevRender.call(this, clients);
      // The compact client cards are the primary dashboard surface. Populate
      // their display tiles here so Live View is available without opening the
      // detail modal; the modal keeps the same controls as a secondary path.
      const byId = new Map((clients || []).map(client => [String(client.id), client]));
      document.querySelectorAll('.client-card.enrolled:not(.virtual-client-card)').forEach(card => {
        const client = byId.get(String(card.dataset.clientId));
        if (client) renderCardTiles(card, client);
      });
      return result;
    };
  }
  const prevDetail = App.openClientDetail;
  if (prevDetail) {
    App.openClientDetail = function(client){
      prevDetail.call(this, client);
      if (client && client.is_virtual) return;
      const modal = document.querySelector('.client-detail-modal');
      if (modal && client && client.enrolled !== false) renderDetailTiles(modal, client);
    };
  }
})();

// Connected Clients client-version update action v1
(function extendClientVersionUpdateUi(){
  if (typeof App === 'undefined' || typeof API === 'undefined') return;

  function parseVersion(value) {
    const match = String(value || '').trim().replace(/^v/i, '').match(/^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?/);
    if (!match) return null;
    return {
      numbers: [Number(match[1]), Number(match[2]), Number(match[3])],
      prerelease: match[4] ? match[4].split('.') : [],
    };
  }

  function compareVersions(left, right) {
    const a = parseVersion(left);
    const b = parseVersion(right);
    if (!a || !b) return null;
    for (let i = 0; i < 3; i += 1) {
      if (a.numbers[i] !== b.numbers[i]) return a.numbers[i] < b.numbers[i] ? -1 : 1;
    }
    if (!a.prerelease.length && !b.prerelease.length) return 0;
    if (!a.prerelease.length) return 1;
    if (!b.prerelease.length) return -1;
    const length = Math.max(a.prerelease.length, b.prerelease.length);
    for (let i = 0; i < length; i += 1) {
      if (i >= a.prerelease.length) return -1;
      if (i >= b.prerelease.length) return 1;
      const av = a.prerelease[i];
      const bv = b.prerelease[i];
      if (av === bv) continue;
      const an = /^\d+$/.test(av);
      const bn = /^\d+$/.test(bv);
      if (an && bn) return Number(av) < Number(bv) ? -1 : 1;
      if (an !== bn) return an ? -1 : 1;
      return av < bv ? -1 : 1;
    }
    return 0;
  }

  function updateAvailable(client) {
    if (!client || client.is_virtual || client.enrolled === false) return false;
    const serverVersion = App._serverVersion && App._serverVersion.version;
    const comparison = compareVersions(client.version, serverVersion);
    return comparison !== null && comparison < 0;
  }

  function statusElement(card) {
    let status = card.querySelector('.client-update-status');
    if (!status) {
      status = document.createElement('div');
      status.className = 'client-update-status';
      status.style.cssText = 'margin-top:.35rem;font-size:.78rem;color:var(--text-dim,#94a3b8);';
      const anchor = card.querySelector('.client-card-footer') || card.querySelector('.client-last-seen');
      if (anchor) anchor.insertAdjacentElement('afterend', status);
      else card.appendChild(status);
    }
    return status;
  }

  const previous = App.renderConnectedClients;
  App.renderConnectedClients = function(clients){
    previous.call(this, clients);
    const serverVersion = App._serverVersion && App._serverVersion.version;
    if (!serverVersion) return;
    const byId = new Map((clients || []).map(client => [String(client.id), client]));
    document.querySelectorAll('.client-card.enrolled:not(.virtual-client-card)').forEach(card => {
      const client = byId.get(String(card.dataset.clientId));
      if (!updateAvailable(client)) return;
      if (card.querySelector('.client-update-button')) return;

      const notice = document.createElement('div');
      notice.className = 'client-update-notice';
      notice.style.cssText = 'margin:.45rem 0;color:#fbbf24;font-size:.8rem;font-weight:600;';
      notice.textContent = `Client v${client.version} is older than server v${serverVersion}`;
      const actions = card.querySelector('.client-actions');
      if (actions) actions.insertAdjacentElement('beforebegin', notice);
      else {
        const anchor = card.querySelector('.client-card-footer') || card.querySelector('.client-last-seen');
        if (anchor) anchor.insertAdjacentElement('afterend', notice);
        else card.appendChild(notice);
      }

      const button = document.createElement('button');
      button.type = 'button';
      button.className = 'btn btn-warning btn-sm client-update-button';
      button.textContent = 'Update Client';
      button.title = `Update client from v${client.version} to the server version v${serverVersion}`;
      if (actions) actions.appendChild(button);
      else notice.insertAdjacentElement('afterend', button);
      button.onclick = async (event) => {
        event.stopPropagation();
        if (typeof App.confirm === 'function' && !await App.confirm(
          `Update client "${client.name || client.id}"?`,
          'The client will download and verify the signed client installer from this server, then restart its client services.'
        )) return;
        button.disabled = true;
        button.textContent = 'Queueing update…';
        const status = statusElement(card);
        try {
          const result = await API.sendClientCommand(client.id, 'update_client');
          button.textContent = 'Update queued ✓';
          status.textContent = result.message || 'Update queued; the client will apply it on its next heartbeat.';
          status.style.color = '#86efac';
          setTimeout(() => App.loadConnectedClients(false), 7000);
        } catch (error) {
          button.disabled = false;
          button.textContent = 'Update Client';
          status.textContent = 'Client update failed: ' + (error && error.message ? error.message : String(error));
          status.style.color = '#fca5a5';
        }
      };
    });
  };
})();

// Scene / multi-display publish manager v1
(function sceneManager(){
  if (window.__ripleySceneManagerV1) return; window.__ripleySceneManagerV1 = true;
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
  
  // Template element context menu — wired once on first call
  function showTplElMenu(x, y) {
    var menu = document.getElementById('tpl-element-menu');
    if (!menu) return;
    menu.style.display = 'block';
    menu.style.left = Math.max(4, x) + 'px';
    menu.style.top = Math.max(4, y) + 'px';
    var r = menu.getBoundingClientRect();
    if (r.right > window.innerWidth) menu.style.left = Math.max(4, x - r.width) + 'px';
    if (r.bottom > window.innerHeight) menu.style.top = Math.max(4, y - r.height) + 'px';
  }

  function hideTplElMenu() {
    var m = document.getElementById('tpl-element-menu');
    if (m) m.style.display = 'none';
  }

  // Dismiss on outside click
  document.addEventListener('click', function(e) {
    var m = document.getElementById('tpl-element-menu');
    if (m && e.target.closest('#tpl-element-menu') === null) hideTplElMenu();
  });

  // Top-bar Delete button
  document.addEventListener('click', function(e) {
    var btn = e.target.closest('#tpl-el-top-delete,#tpl-el-delete');
    if (!btn || btn.disabled) return;
    var el = App._selectedTemplateElement();
    if (!el) return;
    App._tplElements = (App._tplElements || []).filter(function(x) { return x.id !== el.id; });
    App._tplSelectedElementId = App._tplElements[0]?.id || null;
    hideTplElMenu();
    if (App._renderTemplateCanvas) App._renderTemplateCanvas();
    if (App._renderTemplateElementProps) App._renderTemplateElementProps();
    if (App._updateRawPropsView) App._updateRawPropsView();
    if (App.updateTemplatePreview) App.updateTemplatePreview();
  });

  // Top-bar Duplicate button
  document.addEventListener('click', function(e) {
    var btn = e.target.closest('#tpl-el-top-duplicate');
    if (!btn || btn.disabled) return;
    var el = App._selectedTemplateElement();
    if (!el) return;
    var copy = JSON.parse(JSON.stringify(el));
    copy.id = 'tpl_' + Date.now() + '_' + Math.random().toString(36).slice(2, 7);
    copy.x = (copy.x || 0) + 20;
    copy.y = (copy.y || 0) + 20;
    App._tplElements = (App._tplElements || []).concat(copy);
    App._tplSelectedElementId = copy.id;
    hideTplElMenu();
    if (App._renderTemplateCanvas) App._renderTemplateCanvas();
    if (App._renderTemplateElementProps) App._renderTemplateElementProps();
    if (App._updateRawPropsView) App._updateRawPropsView();
    if (App.updateTemplatePreview) App.updateTemplatePreview();
  });

  // Context menu actions (Duplicate, Bring to Front, Send to Back, Delete)
  document.addEventListener('click', function(e) {
    var btn = e.target.closest('[data-menu-action]');
    if (!btn) return;
    var action = btn.dataset.menuAction;
    var el = App._selectedTemplateElement();
    if (!el) return;
    if (action === 'delete') {
      App._tplElements = (App._tplElements || []).filter(function(x) { return x.id !== el.id; });
      App._tplSelectedElementId = App._tplElements[0]?.id || null;
    } else if (action === 'duplicate') {
      var copy = JSON.parse(JSON.stringify(el));
      copy.id = 'tpl_' + Date.now() + '_' + Math.random().toString(36).slice(2, 7);
      copy.x = (copy.x || 0) + 20;
      copy.y = (copy.y || 0) + 20;
      App._tplElements = (App._tplElements || []).concat(copy);
      App._tplSelectedElementId = copy.id;
    } else if (action === 'front' || action === 'back') {
      if (App._setTemplateElementLayer) {
        App._setTemplateElementLayer(el, action);
      }
      hideTplElMenu();
      return;
    } else {
      return;
    }
    hideTplElMenu();
    if (App._renderTemplateCanvas) App._renderTemplateCanvas();
    if (App._renderTemplateElementProps) App._renderTemplateElementProps();
    if (App._updateRawPropsView) App._updateRawPropsView();
    if (App.updateTemplatePreview) App.updateTemplatePreview();
  });

  // Wire right-click on template canvas elements → show context menu
  // Use event delegation on the preview stage (never dynamically removed/replaced)
  var previewStage = document.getElementById('tpl-preview');
  if (previewStage) {
    previewStage.addEventListener('contextmenu', function(evt) {
      var el = evt.target.closest ? evt.target.closest('.tpl-visual-element') : null;
      if (!el) return;
      evt.preventDefault();
      App._tplSelectedElementId = el.dataset.elId || null;
      showTplElMenu(evt.clientX, evt.clientY);
    });
  }

  // Also wire existing elements on load (fallback for any not caught by delegation)
  document.querySelectorAll('.tpl-visual-element').forEach(function(el) {
    el.addEventListener('contextmenu', function(evt) {
      evt.preventDefault();
      App._tplSelectedElementId = el.dataset.elId || null;
      showTplElMenu(evt.clientX, evt.clientY);
    });
  });

  // ── expose for layout-editor.js / editor.js ──────────────────
  window._showTplElementMenu = showTplElMenu;
  window._hideTplElementMenu = hideTplElMenu;
  window._App = App; // allow editor.js to call App methods if needed

  // Legacy nav helpers: extend the real editor object without replacing it.
  window.Editor = window.Editor || {};
  Object.assign(window.Editor, {
    refreshLayoutList: window.Editor.refreshLayoutList || function() { return Promise.resolve(); },
    refreshDisplayDropdown: window.Editor.refreshDisplayDropdown || function() {},
    init: window.Editor.init || function() {},
    refresh: window.Editor.refresh || function() {},
    invalidateTemplateCache: window.Editor.invalidateTemplateCache || function() {}
  });
})();


// ── Virtual Client Modal ─────────────────────────────────────────────────────
(function initVirtualClientModal() {
    const btnCreate = document.getElementById('btn-create-virtual');
    const modal = document.getElementById('vc-modal');
    const closeBtn = document.getElementById('vc-modal-close');
    const cancelBtn = document.getElementById('vc-modal-cancel');
    const createBtn = document.getElementById('vc-modal-create');
    const nameInput = document.getElementById('vc-name');
    const resultDiv = document.getElementById('vc-result');
    const urlInput = document.getElementById('vc-url');
    const copyBtn = document.getElementById('vc-copy');
    const copyMsg = document.getElementById('vc-copy-msg');

    function showModal() {
        if (!modal) return;
        modal.hidden = false;
        modal.style.display = 'flex';
        resultDiv.hidden = true;
        resultDiv.style.display = 'none';
        nameInput.value = '';
        nameInput.focus();
    }
    function hideModal() {
        if (!modal) return;
        modal.hidden = true;
        modal.style.display = 'none';
    }

    if (btnCreate) btnCreate.addEventListener('click', showModal);
    if (closeBtn) closeBtn.addEventListener('click', hideModal);
    if (cancelBtn) cancelBtn.addEventListener('click', hideModal);
    if (modal) {
        modal.addEventListener('click', (e) => { if (e.target === modal) hideModal(); });
    }

    if (createBtn) {
        createBtn.addEventListener('click', async () => {
            const name = (nameInput.value || '').trim() || 'Virtual Client';
            createBtn.disabled = true;
            createBtn.textContent = 'Creating…';
            try {
                const result = await API.createVirtualClient(name);
                // result: { id, name, url }
                const serverBase = window.location.origin;
                const fullUrl = new URL(result.url || ('/player.html?client_id=' + encodeURIComponent(result.id)), window.location.origin).href;
                urlInput.value = fullUrl;
                resultDiv.hidden = false;
                resultDiv.style.display = 'flex';
                nameInput.value = result.name || name;
                createBtn.textContent = 'Created';
                createBtn.disabled = false;
                // Refresh client list so new virtual client appears
                if (typeof App !== 'undefined' && App.loadConnectedClients) {
                    App.loadConnectedClients(false);
                }
            } catch (e) {
                alert('Failed to create virtual client: ' + e.message);
                createBtn.textContent = 'Create';
                createBtn.disabled = false;
            }
        });
    }

    if (copyBtn) {
        copyBtn.addEventListener('click', () => {
            const url = urlInput.value;
            if (!url) return;
            if (navigator.clipboard && navigator.clipboard.writeText) {
                navigator.clipboard.writeText(url).then(() => {
                    copyMsg.style.display = 'block';
                    setTimeout(() => { copyMsg.style.display = 'none'; }, 2000);
                }).catch(() => {
                    urlInput.select();
                    document.execCommand('copy');
                    copyMsg.style.display = 'block';
                    setTimeout(() => { copyMsg.style.display = 'none'; }, 2000);
                });
            } else {
                urlInput.select();
                document.execCommand('copy');
                copyMsg.style.display = 'block';
                setTimeout(() => { copyMsg.style.display = 'none'; }, 2000);
            }
        });
    }
})();

// Group client control sections into a tabbed Controls submenu.
(function installClientControlsSubmenu(){
    if (typeof App === 'undefined') return;
    const previousOpen = App.openClientDetail;

    function directHeading(section){
        return Array.from(section.children).find(el => el.tagName === 'H4');
    }

    function sectionWithHeading(modal, prefix){
        return Array.from(modal.querySelectorAll('section')).find(section => {
            const heading = directHeading(section);
            return heading && heading.textContent.trim().toLowerCase().startsWith(prefix);
        });
    }

    function mount(modal){
        if (!modal || modal.querySelector('.client-controls-submenu')) return;
        const controls = sectionWithHeading(modal, 'controls');
        if (!controls) return;
        const previews = modal.querySelector('.client-display-tiles-section');
        if (previews && controls.parentNode) controls.parentNode.insertBefore(previews, controls);

        const themeRow = controls.querySelector('.client-theme-control-row');
        const themeSave = controls.querySelector('.client-detail-save-theme');
        let themeSection = null;
        if (themeRow) {
            themeSection = document.createElement('section');
            themeSection.className = 'client-detail-section client-theme-panel';
            themeSection.innerHTML = '<h4>Theme</h4>';
            themeSection.appendChild(themeRow);
            if (themeSave) {
                const themeActions = document.createElement('div');
                themeActions.className = 'client-detail-actions';
                themeActions.appendChild(themeSave);
                themeSection.appendChild(themeActions);
            }
        }

        const entries = [
            ['display', 'Display Controls', sectionWithHeading(modal, 'display control')],
            ['audio', 'Audio', sectionWithHeading(modal, 'audio')],
            ['theme', 'Theme', themeSection],
            ['command', 'Send Command', modal.querySelector('.client-command-panel')],
            ['command-history', 'Command History', modal.querySelector('.client-command-history-panel')],
            ['active-displays', 'Active Displays', modal.querySelector('.client-display-count-panel')],
            ['touch', 'Touchscreen Binding', modal.querySelector('.client-touch-binding-panel')],
        ].filter(([, , section]) => section);
        if (!entries.length) return;

        const resultSection = modal.querySelector('.client-lastcmd-section');
        const submenu = document.createElement('div');
        submenu.className = 'client-controls-submenu';
        submenu.innerHTML = '<div class="client-controls-tabs" role="tablist" aria-label="Client controls"></div><div class="client-controls-panels"></div>';
        const tabs = submenu.querySelector('.client-controls-tabs');
        const panels = submenu.querySelector('.client-controls-panels');

        entries.forEach(([key, label, section], index) => {
            const tab = document.createElement('button');
            tab.type = 'button';
            tab.className = 'client-controls-tab' + (index === 0 ? ' active' : '');
            tab.dataset.controlsTab = key;
            tab.setAttribute('role', 'tab');
            tab.setAttribute('aria-selected', index === 0 ? 'true' : 'false');
            tab.textContent = label;
            tabs.appendChild(tab);

            const panel = document.createElement('div');
            panel.className = 'client-controls-panel';
            panel.dataset.controlsPanel = key;
            panel.hidden = index !== 0;
            panel.appendChild(section);
            if (key === 'command' && resultSection) panel.appendChild(resultSection);
            panels.appendChild(panel);

            tab.onclick = () => {
                tabs.querySelectorAll('.client-controls-tab').forEach(item => {
                    const active = item === tab;
                    item.classList.toggle('active', active);
                    item.setAttribute('aria-selected', active ? 'true' : 'false');
                });
                panels.querySelectorAll('.client-controls-panel').forEach(item => {
                    item.hidden = item !== panel;
                });
            };
        });
        controls.appendChild(submenu);
    }

    App.openClientDetail = function(client){
        previousOpen.call(this, client);
        mount(document.querySelector('.client-detail-modal'));
    };
})();

// Bluetooth speaker search and audio-output selection in client cards.
(function installBluetoothAudioUi(){
    if (typeof App === 'undefined' || typeof API === 'undefined') return;
    const previousOpen = App.openClientDetail;

    function setStatus(el, text, ok = null){
        if (!el) return;
        el.textContent = text;
        if (ok === true) el.style.color = '#86efac';
        else if (ok === false) el.style.color = '#fca5a5';
        else el.style.color = 'var(--accent-muted)';
    }

    async function waitForResult(clientId, action, requestedAt){
        for (let attempt = 0; attempt < 40; attempt++) {
            await new Promise(resolve => setTimeout(resolve, 1500));
            try {
                const clients = await API.getClients();
                const fresh = (clients || []).find(item => item.id === clientId);
                const result = fresh && fresh.last_command_result;
                if (!result || result.action !== action) continue;
                const finished = result.finished_at || result.started_at || '';
                if (requestedAt && finished && finished < requestedAt) continue;
                return result;
            } catch (_) { /* keep polling through transient refresh failures */ }
        }
        return null;
    }

    function showDevices(select, devices){
        select.innerHTML = '';
        if (!devices.length) {
            select.add(new Option('No Bluetooth devices found', ''));
            select.disabled = true;
            return;
        }
        select.add(new Option('Select a Bluetooth speaker…', ''));
        devices.forEach(device => {
            const option = new Option(`${device.name || 'Unknown device'} — ${device.address}`, device.address);
            option.dataset.name = device.name || device.address;
            select.add(option);
        });
        select.disabled = false;
    }

    function mount(modal, client){
        const panel = modal && modal.querySelector('.client-bluetooth-panel');
        if (!panel || panel.dataset.bound === 'true') return;
        panel.dataset.bound = 'true';
        const scan = panel.querySelector('.client-bluetooth-scan');
        const select = panel.querySelector('.client-bluetooth-device-select');
        const connect = panel.querySelector('.client-bluetooth-connect');
        const status = panel.querySelector('.client-bluetooth-status');

        const result = client.last_command_result;
        if (result && result.action === 'bluetooth_scan' && result.details && Array.isArray(result.details.devices)) {
            showDevices(select, result.details.devices);
        }
        select.onchange = () => { connect.disabled = !select.value; };

        scan.onclick = async () => {
            scan.disabled = true;
            connect.disabled = true;
            setStatus(status, 'Searching on the client for Bluetooth devices…');
            try {
                const queued = await API.sendClientCommand(client.id, 'bluetooth_scan', {duration_seconds: 10});
                const result = await waitForResult(client.id, 'bluetooth_scan', queued.requested_at);
                if (!result) { setStatus(status, 'Search timed out. Check the client command result.', false); return; }
                const devices = result.details && Array.isArray(result.details.devices) ? result.details.devices : [];
                showDevices(select, devices);
                setStatus(status, result.message || `Found ${devices.length} Bluetooth device(s).`, result.ok);
            } catch (e) {
                setStatus(status, 'Search failed: ' + e.message, false);
            } finally {
                scan.disabled = false;
            }
        };

        connect.onclick = async () => {
            const option = select.options[select.selectedIndex];
            if (!option || !select.value) return;
            connect.disabled = true;
            scan.disabled = true;
            setStatus(status, `Connecting to ${option.dataset.name || option.textContent} on the client…`);
            try {
                const queued = await API.sendClientCommand(client.id, 'bluetooth_connect', {
                    address: select.value,
                    name: option.dataset.name || option.textContent,
                });
                const result = await waitForResult(client.id, 'bluetooth_connect', queued.requested_at);
                if (!result) { setStatus(status, 'Connection timed out. Check the client command result.', false); return; }
                setStatus(status, result.message || 'Bluetooth connection completed.', result.ok);
            } catch (e) {
                setStatus(status, 'Connection failed: ' + e.message, false);
            } finally {
                connect.disabled = !select.value;
                scan.disabled = false;
            }
        };
    }

    App.openClientDetail = function(client){
        previousOpen.call(this, client);
        mount(document.querySelector('.client-detail-modal'), client);
    };
})();

// Client-side PipeWire output scan, selection, and volume controls.
(function installClientAudioOutputUi(){
    if (typeof App === 'undefined' || typeof API === 'undefined') return;
    const previousOpen = App.openClientDetail;

    function setStatus(el, text, ok = null){
        if (!el) return;
        el.textContent = text;
        el.style.color = ok === true ? '#86efac' : ok === false ? '#fca5a5' : 'var(--accent-muted)';
    }

    async function waitForResult(clientId, action, requestedAt){
        for (let attempt = 0; attempt < 40; attempt++) {
            await new Promise(resolve => setTimeout(resolve, 1500));
            try {
                const clients = await API.getClients();
                const fresh = (clients || []).find(item => item.id === clientId);
                const result = fresh && fresh.last_command_result;
                if (!result || result.action !== action) continue;
                const finished = result.finished_at || result.started_at || '';
                if (requestedAt && finished && finished < requestedAt) continue;
                return result;
            } catch (_) { /* tolerate transient heartbeat refreshes */ }
        }
        return null;
    }

    function mount(modal, client){
        const panel = modal && modal.querySelector('.client-audio-output-panel');
        if (!panel || !client) return;
        const scan = panel.querySelector('.client-audio-scan');
        const select = panel.querySelector('.client-audio-device-select');
        const use = panel.querySelector('.client-audio-use');
        const slider = panel.querySelector('.client-audio-volume-slider');
        const value = panel.querySelector('.client-audio-volume-value');
        const setVolume = panel.querySelector('.client-audio-volume-set');
        const status = panel.querySelector('.client-audio-status');
        if (!scan || !select || !use || !slider || !value || !setVolume) return;

        const renderDevices = (devices) => {
            select.innerHTML = '';
            if (!devices.length) {
                select.add(new Option('No audio outputs found', ''));
                select.disabled = true;
                use.disabled = true;
                return;
            }
            select.add(new Option('Select an audio output…', ''));
            devices.forEach(device => {
                const option = new Option(`${device.name || 'Audio output'}${device.default ? ' (current)' : ''}`, device.id);
                select.add(option);
                if (device.default) option.selected = true;
            });
            select.disabled = false;
            use.disabled = !select.value;
        };

        select.onchange = () => { use.disabled = !select.value; };
        slider.oninput = () => { value.value = slider.value; };
        value.oninput = () => {
            if (value.value !== '') slider.value = String(Math.max(0, Math.min(100, Number(value.value) || 0)));
        };
        value.onchange = () => {
            const v = Math.max(0, Math.min(100, Number(value.value) || 0));
            value.value = String(v); slider.value = String(v);
        };

        scan.onclick = async () => {
            scan.disabled = true; use.disabled = true;
            setStatus(status, 'Scanning audio outputs on the client…');
            try {
                const queued = await API.sendClientCommand(client.id, 'audio_list');
                const result = await waitForResult(client.id, 'audio_list', queued.requested_at);
                if (!result) { setStatus(status, 'Audio scan timed out. Check the client command result.', false); return; }
                const devices = result.details && Array.isArray(result.details.devices) ? result.details.devices : [];
                renderDevices(devices);
                setStatus(status, result.message || `Found ${devices.length} audio output(s).`, result.ok);
            } catch (e) { setStatus(status, 'Audio scan failed: ' + e.message, false); }
            finally { scan.disabled = false; }
        };

        use.onclick = async () => {
            if (!select.value) return;
            use.disabled = true; scan.disabled = true;
            setStatus(status, 'Selecting audio output on the client…');
            try {
                const queued = await API.sendClientCommand(client.id, 'audio_set_default', {sink_id: select.value});
                const result = await waitForResult(client.id, 'audio_set_default', queued.requested_at);
                if (!result) { setStatus(status, 'Audio output selection timed out.', false); return; }
                setStatus(status, result.message || 'Audio output selected.', result.ok);
            } catch (e) { setStatus(status, 'Audio output selection failed: ' + e.message, false); }
            finally { use.disabled = !select.value; scan.disabled = false; }
        };

        setVolume.onclick = async () => {
            const amount = Math.max(0, Math.min(100, Number(value.value) || 0));
            value.value = String(amount); slider.value = String(amount);
            setVolume.disabled = true;
            setStatus(status, `Setting client volume to ${amount}%…`);
            try {
                const queued = await API.sendClientCommand(client.id, 'audio_set_volume', {
                    sink_id: select.value || '@DEFAULT_AUDIO_SINK@', value: amount,
                });
                const result = await waitForResult(client.id, 'audio_set_volume', queued.requested_at);
                if (!result) { setStatus(status, 'Volume command timed out.', false); return; }
                setStatus(status, result.message || 'Client volume updated.', result.ok);
            } catch (e) { setStatus(status, 'Volume update failed: ' + e.message, false); }
            finally { setVolume.disabled = false; }
        };
    }

    App.openClientDetail = function(client){
        previousOpen.call(this, client);
        mount(document.querySelector('.client-detail-modal'), client);
    };
})();
// Prefetch manifest summary on client details (F8). Staging counts come from the player in F9.
(function extendPrefetchClientDetail(){
  if (typeof App === 'undefined' || typeof API === 'undefined') return;
  if (App._prefetchDetailMounted) return;
  App._prefetchDetailMounted = true;
  const previousOpen = App.openClientDetail;
  App.openClientDetail = function(client){
    previousOpen.call(this, client);
    if (!client || client.is_virtual) return;
    const modal = document.querySelector('.client-detail-modal');
    if (!modal || modal.querySelector('.client-prefetch-summary')) return;
    const details = modal.querySelector('.client-detail-grid') || modal;
    const card = document.createElement('div');
    card.className = 'client-prefetch-summary';
    card.style.cssText = 'margin-top:0.75rem;padding:0.75rem;border:1px solid var(--border,#30363d);border-radius:8px;grid-column:1 / -1;width:100%;box-sizing:border-box;';
    card.innerHTML = '<h4 style="margin:0 0 0.35rem 0;">Prefetch manifest</h4><div class="client-prefetch-summary-text" style="font-size:0.85rem;color:var(--text-dim,#888);">Loading…</div>';
    details.appendChild(card);
    const text = card.querySelector('.client-prefetch-summary-text');
    API.getClientPrefetch(client.id).then((summary) => {
      const count = Number(summary.asset_count || 0);
      const bytes = Number(summary.total_bytes || 0);
      const sizeLabel = bytes >= 1024 * 1024
        ? (bytes / (1024 * 1024)).toFixed(2) + ' MB'
        : (bytes / 1024).toFixed(1) + ' KB';
      const next = summary.next_needed_at ? new Date(summary.next_needed_at).toLocaleString() : 'none';
      const staged = summary.staged_status || 'not reported yet';
      const cache = summary.prefetch || {};
      const cacheBytes = Number(cache.cache_bytes || 0);
      const quotaBytes = Number(cache.quota_bytes || 0);
      const cacheLabel = cacheBytes >= 1024 * 1024
        ? (cacheBytes / (1024 * 1024)).toFixed(2) + ' MB'
        : (cacheBytes / 1024).toFixed(1) + ' KB';
      const quotaLabel = quotaBytes >= 1024 * 1024
        ? (quotaBytes / (1024 * 1024)).toFixed(0) + ' MB'
        : (quotaBytes ? (quotaBytes / 1024).toFixed(1) + ' KB' : '—');
      const usage = cache.cache_bytes == null ? '' : ' Cache: ' + cacheLabel + ' of ' + quotaLabel + '.';
      text.textContent = 'Prefetch manifest: ' + count + ' assets, ' + sizeLabel + ', next needed at ' + next + '. Staging: ' + staged + '.' + usage;
    }).catch((error) => {
      text.textContent = 'Prefetch manifest unavailable: ' + error.message;
    });
  };
})();

if (typeof window !== 'undefined') window.App = App;

