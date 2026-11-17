#!/usr/bin/env node
'use strict';
// Recorded routed-local hand-off for crates/chat-upstream: the contract src/refusal.rs's ROUTED_LOCAL_CAP lift and
// its caps() reading are replayed against (tests/node_routed_local.rs).
//
//   NOEVIA_CORE_CHECKOUT=<noevia-core checkout with routeTargetKept> \
//     node crates/chat-upstream/tests/record_routed_local.cjs > crates/chat-upstream/tests/fixtures/node-routed-local.v1.json
//   ... node crates/chat-upstream/tests/record_routed_local.cjs --check crates/chat-upstream/tests/fixtures/node-routed-local.v1.json
//     records again and fails unless the result is byte-identical to the committed file.
//
// Every answer is computed by noevia-core's own code over synthetic, QA-named inputs:
//   server/rust-chat-native.cjs  createHandoff().requested/capabilities (the caps header as core reads it, with the
//                                per-start secret), routeTargetKept (the route target refusal() sees) and refusal()
//   server/chat.cjs              only checked: its refusal input must pass `native.routeTargetKept(routeTarget,
//                                handoffCaps)` as `routeTarget` (the recorder fails when it no longer does)
// The source files' sha256 are recorded.

const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

const checkout = process.env.NOEVIA_CORE_CHECKOUT;
if (!checkout) {
  process.stderr.write('Set NOEVIA_CORE_CHECKOUT to a noevia-core checkout.\n');
  process.exit(2);
}
const core = path.resolve(checkout);
const FILES = ['server/chat.cjs', 'server/rust-chat-native.cjs'];
const SOURCES = {};
for (const rel of FILES) SOURCES[rel] = crypto.createHash('sha256').update(fs.readFileSync(path.join(core, rel))).digest('hex');
for (const level of ['log', 'info', 'warn', 'error']) console[level] = (...args) => process.stderr.write(`${args.map(String).join(' ')}\n`);

const chatSource = fs.readFileSync(path.join(core, 'server/chat.cjs'), 'utf8');
if ((chatSource.match(/\brouteTarget: native\.routeTargetKept\(routeTarget, handoffCaps\),/g) || []).length !== 1) {
  process.stderr.write('chat.cjs no longer passes routeTargetKept(routeTarget, handoffCaps) as the refusal input; update the recorder and the port.\n');
  process.exit(1);
}

const native = require(path.join(core, 'server/rust-chat-native.cjs'));
if (typeof native.routeTargetKept !== 'function' || native.ROUTED_LOCAL_CAP !== 'routed-local') {
  process.stderr.write('rust-chat-native.cjs has no routeTargetKept / ROUTED_LOCAL_CAP; record against a core with the routed-local lift.\n');
  process.exit(1);
}

const SECRET = 'qa-front-secret-0123456789abcdef';
const handoff = native.createHandoff({ secret: SECRET, relayed: () => true });

// ── Inputs (synthetic, QA-named) ─────────────────────────────────────────
// A route target: absent, or {route, row} with each of these (`undefined` = the key left out).
const ROUTES = ['local', 'cloud', 'LOCAL', ' local', undefined, null];
const ROWS = [null, undefined, 0, '', false, { id: 'qa-cloud' }, 'qa-cloud', 1];
const TARGETS = [{ absent: true }, { value: null }];
for (const route of ROUTES) for (const row of ROWS) {
  const value = {};
  if (route !== undefined) value.route = route;
  if (row !== undefined) value.row = row;
  if (route === 'local') value.reason = 'mode';
  TARGETS.push({ value });
}
TARGETS.push({ value: { route: 'local', reason: 'sensitive-rule', detail: 'private-tools', cloud: {}, row: null } });

const TODAY = 'skills,once,provenance,more-tools,retrieved-images,supervise,tool-gate,reasoner';
// The caps header (`absent`: not sent), as the front would send it or as a hand-made request might.
const HEADERS = [{ absent: true }, '', 'routed-local', ' routed-local ', TODAY, `${TODAY},routed-local`, `routed-local,${TODAY}`,
  'routed-local,routed-local', 'routed-locals', 'Routed-Local', ',,routed-local,,', '\trouted-local\n', ' routed-local　',
  '﻿routed-local', '\u0085routed-local', ' routed-local ', '᠎routed-local', `${'q'.repeat(987)},routed-local`,
  `${'q'.repeat(988)},routed-local`, `${'é'.repeat(987)},routed-local`];

// The rest of the provider checks: the default row, another row, a machine, a key.
const PROVIDERS = [{}, { providerId: 'qa-other' }, { machine: true }, { external: true }, { chatgpt: true }, { authorized: true }];

// The header's caps as core reads them, once per header (they depend on nothing else).
const capsOf = (header) => {
  const headers = { 'x-noevia-chat-handoff': SECRET };
  if (typeof header === 'string') headers[native.CAPS_HEADER] = header;
  const req = { headers };
  if (handoff.requested(req) !== true) { process.stderr.write('the hand-off secret was not accepted\n'); process.exit(1); }
  return handoff.capabilities(req);
};
const headers = HEADERS.map((header) => ({ header, caps: [...capsOf(header)] }));

// Each case by index: target `t`, header `h`, provider `p`; `kept` routeTargetKept's answer, `node` refusal()'s.
const cases = [];
TARGETS.forEach((target, ti) => HEADERS.forEach((header, hi) => PROVIDERS.forEach((provider, pi) => {
  const routeTarget = target.absent ? undefined : target.value;
  const kept = native.routeTargetKept(routeTarget, capsOf(header));
  const t = { chatIdNotText: false, deleted: false, diary: false, providerId: 'default', defaultProviderId: 'default', machine: false, external: false,
    chatgpt: false, authorized: false, messages: [], ...provider, routeTarget: kept };
  cases.push({ t: ti, h: hi, p: pi, kept, node: native.refusal(t) });
})));

const out = `${JSON.stringify({ version: 1, sources: SOURCES, targets: TARGETS, headers, providers: PROVIDERS, cases }, null, 1)}\n`;
const check = process.argv.indexOf('--check');
if (check !== -1) {
  const file = process.argv[check + 1];
  if (fs.readFileSync(file, 'utf8') !== out) { process.stderr.write(`${file} differs from a fresh recording\n`); process.exit(1); }
  process.stderr.write(`${file} matches (${TARGETS.length} targets, ${HEADERS.length} headers, ${cases.length} cases)\n`);
} else process.stdout.write(out);
