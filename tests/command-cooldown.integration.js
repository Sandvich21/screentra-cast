#!/usr/bin/env node
'use strict';

const fs = require('fs');
const path = require('path');

const root = path.resolve(__dirname, '..');
const rateLimit = fs.readFileSync(path.join(root, 'src/rate_limit.rs'), 'utf8');
const postgres = fs.readFileSync(path.join(root, 'src/postgres.rs'), 'utf8');
const api = fs.readFileSync(path.join(root, 'src/api.rs'), 'utf8');
const postgresSchema = fs.readFileSync(path.join(root, 'migrations/postgres/0001_initial.sql'), 'utf8');

function expect(condition, message) {
  if (!condition) throw new Error(message);
}

// The durable command queue uses one burst policy (the per-action spacing table was never called and is gone).
expect(/pub const CLIENT_COMMAND_BURST_COOLDOWN_SECS: i64 = \d+;/.test(rateLimit), 'missing burst cooldown constant');
expect(postgres.includes('crate::rate_limit::CLIENT_COMMAND_BURST_COOLDOWN_SECS'), 'PostgreSQL queue must apply the burst cooldown');
expect(postgresSchema.includes('CREATE TABLE IF NOT EXISTS client_command_cooldowns'), 'missing PostgreSQL cooldown table');
expect(postgres.includes('INSERT INTO client_command_cooldowns'), 'PostgreSQL queue must reserve cooldown atomically');
expect(postgres.includes('client_command_cooldowns.burst_started_at::timestamptz'), 'PostgreSQL cooldown must compare persisted timestamps');
expect(api.includes('"client_command_cooldown"'), 'cooldown rejection must be audited separately');
expect(api.includes('"command cooldown active"'), 'cooldown audit detail must be fixed and bounded');
expect(api.includes('StatusCode::TOO_MANY_REQUESTS'), 'cooldown HTTP responses must be 429');
expect(api.includes('retry after {retry_after} seconds'), 'cooldown response must expose bounded retry guidance');

console.log('command_cooldown_contract=passed');
