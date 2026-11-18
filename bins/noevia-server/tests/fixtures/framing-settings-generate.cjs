#!/usr/bin/env node
'use strict';
// Recorded Node oracle for the Rust front's GET and PUT /api/admin/framing-settings
// (bins/noevia-server/src/framing_settings_routes.rs), recorded from noevia-core's own
// server/routes/chat-framing.cjs (createChatFramingRoutes) with server/chat-framing.cjs
// (createFramingSettings), and the real server/http.cjs readJson, json and unauthorized.
//
//   NOEVIA_CORE_CHECKOUT=<noevia-core checkout> NOEVIA_CORE_REF=<sha> \
//     node bins/noevia-server/tests/fixtures/framing-settings-generate.cjs > bins/noevia-server/tests/fixtures/framing-settings-node.v1.json
//
// Each case is one request by a synthetic account (an administrator, a member, or no session) against
// an in-memory settings row ('framing:roles', seeded per case) with a recording audit. An anonymous
// request is answered by the gate that index.cjs runs before the route (unauthorized), which the route
// itself never sees. Nothing touches a database, the network or a data directory. The source files'
// sha256 are checked, so a changed Node file needs a fresh recording.

const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

const checkout = process.env.NOEVIA_CORE_CHECKOUT;
if (!checkout) {
  process.stderr.write('Set NOEVIA_CORE_CHECKOUT to a noevia-core checkout.\n');
  process.exit(2);
}
const server = path.join(path.resolve(checkout), 'server');
const SOURCES = {
  'server/routes/chat-framing.cjs': '58e9acd8ea2c53e345db35ca0417b48884dde5a61a40d7bae71475797f548604',
  'server/chat-framing.cjs': '52bbddeceaafb5ea108ce7ee385b63db99bbdf8c96e412d99452d817a49e03e1',
  'server/http.cjs': 'd9bc3d67258f4adcbd10bfaaf9e6674086110fbba079fe8f6678340d3a0080e0',
};
for (const [rel, want] of Object.entries(SOURCES)) {
  const got = crypto.createHash('sha256').update(fs.readFileSync(path.join(path.resolve(checkout), rel))).digest('hex');
  if (got !== want) {
    process.stderr.write(`source hash mismatch for ${rel}: ${got}\n`);
    process.exit(1);
  }
}
const { createChatFramingRoutes } = require(path.join(server, 'routes', 'chat-framing.cjs'));
const { createFramingSettings } = require(path.join(server, 'chat-framing.cjs'));
const { json, readJson, unauthorized } = require(path.join(server, 'http.cjs'));

const KEY = 'framing:roles';
const ADMIN = { id: 'aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa', role: 'admin' };
const MEMBER = { id: 'bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb', role: 'member' };
const AUTHN = { admin: { user: ADMIN, legacy: false }, member: { user: MEMBER, legacy: false } };
const VALID = '{"framingRouterModel":"qa-router","framingReasonerModel":"qa-reasoner","brainContextChars":5000}';
const BAD_BRAIN = '{"brainContextChars":"x"}';
const j = (v) => JSON.stringify(v);

// Stored rows the GET reads back (and the PUT's keep-the-budget rule reads).
const GET_SEEDS = [
  null, '', 'null', 'not json', '5', '[]', '"qa"', 'true', VALID,
  '{"framingRouterModel":" qa ","framingReasonerModel":"","brainContextChars":"5"}',
  '{"framingRouterModel":5,"framingReasonerModel":true}', '{"framingReasonerModel":null}',
  '{"brainContextChars":0}', '{"brainContextChars":200000}', '{"brainContextChars":200001}',
  '{"brainContextChars":1.5}', '{"brainContextChars":-1}', '{"brainContextChars":-0}',
];

// Bodies a PUT carries. Strings are raw text; objects are JSON-encoded.
const PUT_BODIES = [
  null, '', ' ', '{}', 'null', '0', '-0', '""', 'false', 'true', '5', '"x"', '[]', '[1,2]',
  '{', '{"framingRouterModel":', 'nul', "{'framingRouterModel':'x'}", '  {"framingRouterModel":"qa"}  ', '\n{}',
  '{"framingRouterModel":"qa","framingRouterModel":"qb"}',
  '{"brainContextChars":5000,"brainContextChars":6000}',
  '{"brainContextChars":1e3}', '{"brainContextChars":5.0}', '{"brainContextChars":-0}',
  j({ framingRouterModel: 'qa-router' }),
  j({ framingRouterModel: 'qa-router', framingReasonerModel: 'qa-reasoner' }),
  j({ framingRouterModel: null, framingReasonerModel: null }),
  j({ framingRouterModel: '', framingReasonerModel: '' }),
  j({ framingRouterModel: ' qa-router ', framingReasonerModel: '﻿qa ' }),
  j({ framingRouterModel: ' 　' }),
  j({ framingRouterModel: '᠎qa' }),
  j({ framingRouterModel: 'qa\u0085' }),
  j({ framingRouterModel: 'qa/ü' }),
  j({ framingRouterModel: 'a'.repeat(200) }),
  j({ framingRouterModel: 'a'.repeat(201) }),
  j({ framingRouterModel: `  ${'a'.repeat(199)}  ` }),
  j({ framingRouterModel: 'qa:model@v1+x-1.2_3/x' }),
  j({ framingRouterModel: 'bad model' }),
  j({ framingRouterModel: 5 }),
  j({ framingRouterModel: false }),
  j({ framingReasonerModel: {} }),
  j({ framingRouterModel: 'bad', framingReasonerModel: 5 }),
  j({ framingRouterModel: 'ok', framingReasonerModel: 'bad model' }),
  j({ brainContextChars: 0 }),
  j({ brainContextChars: 200000 }),
  j({ brainContextChars: 200001 }),
  j({ brainContextChars: -1 }),
  j({ brainContextChars: 1.5 }),
  j({ brainContextChars: '5000' }),
  j({ brainContextChars: null }),
  j({ brainContextChars: true }),
  j({ brainContextChars: [] }),
  j({ brainContextChars: 2000.0 }),
  j({ framingRouterModel: 'qa-router', brainContextChars: 1234 }),
  j({ framingRouterModel: 'bad model', brainContextChars: 9 }),
  j({ framingRouterModel: 'qa', brainContextChars: -5 }),
];
const BODY_LENGTH_CASES = [1048576, 1048577];

async function run(c) {
  const rows = new Map();
  if (c.seed !== null) rows.set(KEY, c.seed);
  const audits = [];
  const settings = createFramingSettings({
    store: { get: (key) => rows.get(key), set: (key, value) => rows.set(key, value) },
    audit: (action, actor, detail) => audits.push({ action, actor, detail: JSON.stringify(detail) }),
  });
  const route = createChatFramingRoutes({
    json,
    readJson,
    framing: { suggest: async () => ({ frame: null, reason: 'none' }) },
    settings,
    workspace: () => ({ projects: [], chats: [] }),
  });
  const raw = c.bodyLength !== undefined ? ' '.repeat(c.bodyLength) : c.body;
  const req = {
    method: c.method,
    async *[Symbol.asyncIterator]() {
      if (raw !== null) yield Buffer.from(raw, 'utf8');
    },
  };
  let status = null;
  let text = null;
  const res = { writeHead(code) { status = code; }, end(t) { text = t; } };
  if (c.user === 'anon') unauthorized(res);
  else await route(req, res, { path: '/api/admin/framing-settings', authn: AUTHN[c.user] });
  return { status, body: text, stored: rows.has(KEY) ? rows.get(KEY) : null, audits };
}

const cases = [];
const add = (name, user, method, seed, body, extra = {}) => cases.push({ name, user, method, seed, body, ...extra });

GET_SEEDS.forEach((seed, i) => add(`get-admin-${i}`, 'admin', 'GET', seed, null));
add('get-member', 'member', 'GET', VALID, null);
add('get-anon', 'anon', 'GET', VALID, null);
for (const method of ['POST', 'DELETE', 'PATCH']) {
  add(`${method.toLowerCase()}-admin`, 'admin', method, VALID, null);
  add(`${method.toLowerCase()}-admin-body`, 'admin', method, null, '{"framingRouterModel":"qa"}');
  add(`${method.toLowerCase()}-member`, 'member', method, VALID, '{}');
  add(`${method.toLowerCase()}-anon`, 'anon', method, VALID, '{}');
}
PUT_BODIES.forEach((body, i) => add(`put-admin-null-${i}`, 'admin', 'PUT', null, body));
[VALID, BAD_BRAIN].forEach((seed, s) => PUT_BODIES.forEach((body, i) => add(`put-admin-seed${s}-${i}`, 'admin', 'PUT', seed, body)));
add('put-member', 'member', 'PUT', VALID, '{"framingRouterModel":"qa-router"}');
add('put-anon', 'anon', 'PUT', VALID, '{"framingRouterModel":"qa-router"}');
for (const bodyLength of BODY_LENGTH_CASES) add(`put-admin-length-${bodyLength}`, 'admin', 'PUT', VALID, null, { bodyLength });

(async () => {
  const out = [];
  for (const c of cases) {
    const r = await run(c);
    const row = { name: c.name, user: c.user, method: c.method, seed: c.seed, expect: { status: r.status, body: r.body, stored: r.stored, audits: r.audits } };
    if (c.bodyLength !== undefined) row.bodyLength = c.bodyLength;
    else row.body = c.body;
    out.push(row);
  }
  const doc = { recordedFrom: process.env.NOEVIA_CORE_REF || 'unrecorded', key: KEY, cases: out };
  process.stdout.write(`${JSON.stringify(doc, null, 1)}\n`);
})();
