#!/usr/bin/env node
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const appSource = fs.readFileSync(path.join(__dirname, '..', 'static', 'js', 'app.js'), 'utf8');
const indexSource = fs.readFileSync(path.join(__dirname, '..', 'static', 'index.html'), 'utf8');
assert.match(indexSource, /\/js\/app\.js\?v=20261217-multiple-daily-schedule-intervals/, 'browser cache should be busted for multi-interval schedules');
assert.match(appSource, /<label>Weekly Schedule<\/label>/, 'schedule form should show a weekly timetable');
assert.ok(appSource.includes('sched-add-interval') && appSource.includes('sched-remove-interval'), 'each weekday should expose add/remove interval controls');
assert.ok(appSource.includes('sched-extra-start') && appSource.includes('sched-extra-end'), 'additional intervals should have editable time inputs');
assert.match(appSource, /class="sched-timeline-track"[\s\S]*?cursor:crosshair/);
assert.match(appSource, /track\.onpointerdown[\s\S]*?track\.onpointerup/, 'time ranges should be drawable on the timetable');
assert.ok(appSource.includes('sched-window-handle-${edge}'), 'both schedule endpoints should render as draggable handles');
assert.match(appSource, /track\.onpointermove[\s\S]*?resizeWindow\(event\)/, 'dragging an endpoint should continuously resize its time');
const timeMatch = appSource.match(/function scheduleTimeToMinutes\([\s\S]*?\n}\n/);
const adjustMatch = appSource.match(/function adjustScheduleWindowEdge\([\s\S]*?\n}\n/);
const match = appSource.match(/function buildDisplayScheduleTimeline\([\s\S]*?\n}\n/);
const normalizeMatch = appSource.match(/function normalizeScheduleDayWindows\([\s\S]*?\n}\n/);
const payloadMatch = appSource.match(/function buildScheduleDayWindowsPayload\([\s\S]*?\n}\n/);
assert(timeMatch && adjustMatch && match && normalizeMatch && payloadMatch, 'display schedule time helpers are missing');
assert.ok(appSource.includes('sched-day-start') && appSource.includes('sched-day-end'), 'each day should have its own editable start and end times');
assert.ok(!appSource.includes('sched-start') && !appSource.includes('sched-end'), 'the shared time fields should be removed');
const context = {};
vm.runInNewContext(`${timeMatch[0]}\n${adjustMatch[0]}\n${match[0]}\n${normalizeMatch[0]}\n${payloadMatch[0]}\nglobalThis.__adjustWindow = adjustScheduleWindowEdge; globalThis.__buildTimeline = buildDisplayScheduleTimeline; globalThis.__normalizeWindows = normalizeScheduleDayWindows; globalThis.__buildPayload = buildScheduleDayWindowsPayload;`, context);
const normalWindow = { start_time: '09:00', end_time: '17:00' };
assert.equal(context.__adjustWindow(normalWindow, 'start', 630), true);
assert.equal(normalWindow.start_time, '10:30', 'dragging the start handle should update only the start');
assert.equal(normalWindow.end_time, '17:00');
assert.equal(context.__adjustWindow(normalWindow, 'end', 1050), true);
assert.equal(normalWindow.end_time, '17:30', 'dragging the end handle should update only the end');
assert.equal(context.__adjustWindow(normalWindow, 'start', 1050), true);
assert.equal(normalWindow.start_time, '17:15', 'handles must keep at least 15 minutes between the endpoints');
const overnightWindow = { start_time: '22:00', end_time: '02:00' };
assert.equal(context.__adjustWindow(overnightWindow, 'end', 180), true);
assert.equal(overnightWindow.end_time, '03:00', 'the end handle should work on an overnight window');
assert.equal(context.__adjustWindow(overnightWindow, 'start', 90), true);
assert.equal(overnightWindow.start_time, '03:15', 'overnight start handles should not cross the end');
const rows = context.__buildTimeline({ dayMask: 62, startTime: '09:00', endTime: '17:00' });
assert.equal(rows.length, 7, 'timeline should contain all seven days');
assert.deepEqual(Array.from(rows.filter(row => row.selected).map(row => row.day)), [1, 2, 3, 4, 5]);
assert.equal(rows[1].segments.length, 1);
assert.equal(rows[1].segments[0].startMinute, 540);
assert.equal(rows[1].segments[0].endMinute, 1020);
assert.equal(rows[0].segments.length, 0);

const custom = context.__buildTimeline({
  dayWindows: [
    { day: 0, enabled: false, start_time: '09:00', end_time: '17:00' },
    { day: 1, enabled: true, start_time: '08:30', end_time: '16:00' },
    { day: 2, enabled: true, start_time: '10:00', end_time: '18:30' },
    { day: 3, enabled: false, start_time: '09:00', end_time: '17:00' },
    { day: 4, enabled: false, start_time: '09:00', end_time: '17:00' },
    { day: 5, enabled: false, start_time: '09:00', end_time: '17:00' },
    { day: 6, enabled: false, start_time: '09:00', end_time: '17:00' },
  ],
});
assert.equal(custom[1].segments[0].startMinute, 510, 'Monday can have its own start');
assert.equal(custom[1].segments[0].endMinute, 960, 'Monday can have its own end');
assert.equal(custom[2].segments[0].startMinute, 600, 'Tuesday can have a different start');
assert.equal(custom[2].segments[0].endMinute, 1110, 'Tuesday can have a different end');
assert.equal(custom[3].segments.length, 0, 'disabled days should not display an active window');
const multiWindowDays = Array.from({ length: 7 }, (_, day) => ({
  day,
  enabled: day === 1,
  start_time: day === 1 ? '08:00' : '09:00',
  end_time: day === 1 ? '11:00' : '17:00',
  intervals: day === 1
    ? [{ start_time: '08:00', end_time: '11:00' }, { start_time: '12:30', end_time: '16:00' }]
    : [{ start_time: '09:00', end_time: '17:00' }],
}));
const multiple = context.__buildTimeline({ dayWindows: multiWindowDays });
assert.deepEqual(Array.from(multiple[1].segments.map(segment => [segment.startMinute, segment.endMinute])), [[480, 660], [750, 960]], 'a day should render each separate interval');
const multiplePayload = context.__buildPayload(multiWindowDays);
assert.equal(multiplePayload.day_windows[1].intervals.length, 2, 'all same-day intervals must be sent to the API');
const overlappingDays = multiWindowDays.map(window => ({ ...window, intervals: window.intervals.map(interval => ({ ...interval })) }));
overlappingDays[1].intervals[1].start_time = '10:30';
assert.equal(context.__buildPayload(overlappingDays), null, 'overlapping intervals should be rejected before save');
const overnightOverlapDays = multiWindowDays.map(window => ({ ...window, intervals: window.intervals.map(interval => ({ ...interval })) }));
overnightOverlapDays[1].intervals = [{ start_time: '22:00', end_time: '02:00' }];
overnightOverlapDays[1].start_time = '22:00';
overnightOverlapDays[1].end_time = '02:00';
overnightOverlapDays[2].enabled = true;
overnightOverlapDays[2].intervals = [{ start_time: '01:00', end_time: '03:00' }];
overnightOverlapDays[2].start_time = '01:00';
overnightOverlapDays[2].end_time = '03:00';
assert.equal(context.__buildPayload(overnightOverlapDays), null, 'overnight intervals must not overlap the next weekday');
const customPayload = context.__buildPayload([
  { day: 0, enabled: false, start_time: '09:00', end_time: '17:00' },
  { day: 1, enabled: true, start_time: '08:30', end_time: '16:00' },
  { day: 2, enabled: true, start_time: '10:00', end_time: '18:30' },
  { day: 3, enabled: false, start_time: '09:00', end_time: '17:00' },
  { day: 4, enabled: false, start_time: '09:00', end_time: '17:00' },
  { day: 5, enabled: false, start_time: '09:00', end_time: '17:00' },
  { day: 6, enabled: false, start_time: '09:00', end_time: '17:00' },
]);
assert.equal(customPayload.day_of_week, 6, 'the compatibility day mask should reflect enabled days');
assert.equal(customPayload.day_windows[1].start_time, '08:30');
assert.equal(customPayload.day_windows[2].end_time, '18:30');
assert.equal(context.__buildPayload(customPayload.day_windows.slice(1)), null, 'incomplete weekly windows must be rejected');
const oldRecord = context.__normalizeWindows({ dayMask: 62, startTime: '09:00', endTime: '17:00' });
assert.deepEqual(Array.from(oldRecord.filter(window => window.enabled).map(window => window.day)), [1, 2, 3, 4, 5], 'legacy schedules should retain their original days');
assert.equal(oldRecord[3].start_time, '09:00', 'legacy schedules should reuse their shared time for each selected day');

const overnight = context.__buildTimeline({
  dayWindows: [
    { day: 0, enabled: false, start_time: '09:00', end_time: '17:00' },
    { day: 1, enabled: true, start_time: '22:30', end_time: '02:00' },
    { day: 2, enabled: false, start_time: '09:00', end_time: '17:00' },
    { day: 3, enabled: false, start_time: '09:00', end_time: '17:00' },
    { day: 4, enabled: false, start_time: '09:00', end_time: '17:00' },
    { day: 5, enabled: false, start_time: '09:00', end_time: '17:00' },
    { day: 6, enabled: false, start_time: '09:00', end_time: '17:00' },
  ],
});
assert.deepEqual(Array.from(overnight[1].segments.map(segment => [segment.startMinute, segment.endMinute])), [[1350, 1440]]);
assert.equal(overnight[1].segments[0].windowDay, 1);
assert.equal(overnight[1].segments[0].edgeStart, 'start');
assert.equal(overnight[1].segments[0].edgeEnd, null);
assert.deepEqual(Array.from(overnight[2].segments.map(segment => [segment.startMinute, segment.endMinute])), [[0, 120]]);
assert.equal(overnight[2].segments[0].windowDay, 1, 'the continuation segment must edit its originating day');
assert.equal(overnight[2].segments[0].edgeEnd, 'end', 'overnight end handle belongs to the prior day window');
console.log('display schedule timeline: per-day windows, overnight handles, and edge resizing pass');
