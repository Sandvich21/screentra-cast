#!/usr/bin/env node
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const appSource = fs.readFileSync(path.join(__dirname, '..', 'static', 'js', 'app.js'), 'utf8');
assert.ok(appSource.includes('sched-power-overlap-warning'), 'the schedule editor should include an overlap warning');
assert.ok(appSource.includes('Power Off > Display Sleep > Power On'), 'the warning should state the precedence rule');

const helpers = [
  'scheduleTimeToMinutes',
  'powerScheduleDisplayTarget',
  'powerSchedulesShareDisplay',
  'powerScheduleIsEnabled',
  'powerScheduleWeeklyRanges',
  'weeklyPowerRangesOverlap',
  'findPowerScheduleOverlaps',
  'formatPowerScheduleOverlapWarning',
].map(name => {
  const match = appSource.match(new RegExp(`function ${name}\\([\\s\\S]*?\\n}\\n`));
  assert(match, `${name} is missing`);
  return match[0];
});
const context = {};
vm.runInNewContext(
  `const POWER_SCHEDULE_ACTIONS = ['power_on', 'power_off', 'display_sleep'];
const POWER_ACTION_LABELS = { power_on: 'Power On', display_sleep: 'Display Sleep', power_off: 'Power Off' };
${helpers.join('\n')}
globalThis.__findOverlaps = findPowerScheduleOverlaps;
globalThis.__formatWarning = formatPowerScheduleOverlapWarning;
`,
  context,
);

const powerOn = {
  id: 'sched-a',
  action: 'power_on',
  target_client: 'kiosk-54',
  display_index: 0,
  day_of_week: 2,
  start_time: '07:20',
  end_time: '17:00',
  day_windows: [
    { day: 0, enabled: false, start_time: '07:20', end_time: '17:00' },
    { day: 1, enabled: true, start_time: '07:20', end_time: '17:00' },
    { day: 2, enabled: false, start_time: '07:20', end_time: '17:00' },
    { day: 3, enabled: false, start_time: '07:20', end_time: '17:00' },
    { day: 4, enabled: false, start_time: '07:20', end_time: '17:00' },
    { day: 5, enabled: false, start_time: '07:20', end_time: '17:00' },
    { day: 6, enabled: false, start_time: '07:20', end_time: '17:00' },
  ],
};
const overnightSleep = {
  id: 'sched-b',
  action: 'display_sleep',
  target_client: 'kiosk-54',
  display_index: 0,
  day_of_week: 30,
  start_time: '14:35',
  end_time: '07:30',
  day_windows: [
    { day: 0, enabled: false, start_time: '14:35', end_time: '07:30' },
    { day: 1, enabled: true, start_time: '14:35', end_time: '07:30' },
    { day: 2, enabled: true, start_time: '14:35', end_time: '07:30' },
    { day: 3, enabled: true, start_time: '14:35', end_time: '07:30' },
    { day: 4, enabled: true, start_time: '14:35', end_time: '07:30' },
    { day: 5, enabled: false, start_time: '14:35', end_time: '07:30' },
    { day: 6, enabled: false, start_time: '14:35', end_time: '07:30' },
  ],
};

const overlaps = context.__findOverlaps(powerOn, [powerOn, overnightSleep]);
assert.equal(overlaps.length, 1, 'Monday afternoon power-on must overlap the overnight sleep window');
assert.equal(overlaps[0].id, 'sched-b');
const warning = context.__formatWarning(overlaps);
assert.match(warning, /Display Sleep/);
assert.match(warning, /Power Off > Display Sleep > Power On/);

const otherDisplay = { ...overnightSleep, id: 'sched-c', display_index: 1 };
assert.equal(context.__findOverlaps(powerOn, [otherDisplay]).length, 0, 'different displays should not warn');

const allDisplays = { ...overnightSleep, id: 'sched-all', display_index: -1 };
assert.equal(context.__findOverlaps(powerOn, [allDisplays]).length, 1, 'all-displays schedules overlap a specific display');

const sameAction = { ...powerOn, id: 'sched-d', start_time: '08:00', end_time: '12:00' };
sameAction.day_windows = powerOn.day_windows.map(window => ({ ...window, start_time: '08:00', end_time: '12:00' }));
assert.equal(context.__findOverlaps(powerOn, [sameAction]).length, 0, 'same-action overlaps are not conflicting');

const tuesdayMorningOn = {
  ...powerOn,
  id: 'sched-tue',
  day_windows: powerOn.day_windows.map(window => ({
    ...window,
    enabled: window.day === 2,
    start_time: '07:00',
    end_time: '08:00',
  })),
};
assert.equal(
  context.__findOverlaps(tuesdayMorningOn, [overnightSleep]).length,
  1,
  'Tuesday 07:00-08:00 overlaps Monday overnight sleep tail through 07:30',
);

console.log('power schedule overlap: overnight windows, precedence warning, and display targeting pass');
