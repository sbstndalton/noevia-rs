'use strict';
// Records core's rag-status.json and embedding-worker-owner behaviour for tests/rag_status_native.rs.
// Run on the N5 builder from a pinned noevia-core main checkout (synthetic data only):
//   n5run --with <core checkout> -- node <this file> <core checkout> > rag-status-owner-node.v1.json
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const core = path.resolve(process.argv[2]);
const { ragState } = require(path.join(core, 'server/rust-health.cjs'));
const { writeSnapshot, intervalFrom } = require(path.join(core, 'server/published-snapshot.cjs'));
const { createOwner, PROTOCOL } = require(path.join(core, 'server/rust-embedding-background.cjs'));

(async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'rag-status-oracle-'));
  const out = { protocol: PROTOCOL, ragState: [], snapshots: [], intervals: [], owner: [] };

  const rags = [
    ['available', () => true, async () => 'available'],
    ['degraded', () => true, async () => 'degraded'],
    ['off', () => true, async () => 'off'],
    ['unavailable word', () => false, async () => 'unavailable'],
    ['unknown word', () => true, async () => 'bogus'],
    ['probe throws', () => true, async () => { throw new Error('boom'); }],
  ];
  for (const [name, ragAvailable, retrievalStatus] of rags) {
    out.ragState.push({ name, state: await ragState({ ragAvailable, retrievalStatus }) });
  }

  for (const [name, everyMs, state, now] of [
    ['available', 10000, { ragAvailable: true, retrievalStatus: undefined, retrieval: 'available' }, 1700000000123],
    ['degraded fast', 1000, { ragAvailable: true, retrieval: 'degraded' }, 1700000000456],
    ['state cannot override the header', 10000, { ragAvailable: false, retrieval: 'off', version: 9, kind: 'x', writtenAt: 1, everyMs: 2 }, 1700000000789],
  ]) {
    const file = path.join(dir, `${name.replace(/ /g, '-')}.json`);
    writeSnapshot(file, 'rag-status', everyMs, state, now);
    out.snapshots.push({ name, everyMs, now, state, mode: (fs.statSync(file).mode & 0o777).toString(8), body: fs.readFileSync(file, 'utf8') });
  }

  for (const v of [undefined, '', '10000', '999', '1000', '300000', '300001', 'abc', '2500x']) {
    out.intervals.push({ input: v === undefined ? null : v, every: intervalFrom(v, 10000) });
  }

  const START = 'start-0001';
  const SECRET = 'synthetic-front-secret';
  const ask = (owner, { method = 'GET', url = '/internal/embedding-worker-owner', token = SECRET, ip = '127.0.0.1', headers = {} }) => {
    const req = { method, url, headers: { 'x-noevia-store-token': token, ...headers }, socket: { remoteAddress: ip } };
    let reply = null;
    const handled = owner.handle(req, {}, (_res, status, body) => { reply = { status, body }; });
    return { handled, reply };
  };
  const mk = (foregroundBusy) => createOwner({ env: { NOEVIA_START_ID: START }, frontSecret: SECRET, dataDir: dir, foregroundBusy, features: () => 'rust-embedding-background-v1 rust-index-outbox-v3 rust-media-background-v1' });
  const cases = [
    ['idle owner', mk(() => false), {}],
    ['foreground busy', mk(() => true), {}],
    ['wrong method', mk(() => false), { method: 'POST' }],
    ['wrong token', mk(() => false), { token: 'nope' }],
    ['not loopback', mk(() => false), { ip: '10.0.0.9' }],
    ['proxied request', mk(() => false), { headers: { 'x-forwarded-for': '1.2.3.4' } }],
    ['other path', mk(() => false), { url: '/internal/other' }],
  ];
  for (const [name, owner, req] of cases) out.owner.push({ name, ...ask(owner, req) });
  const stopped = mk(() => false); stopped.stop();
  out.owner.push({ name: 'stopped owner', ...ask(stopped, {}) });
  out.start = START;
  process.stdout.write(JSON.stringify(out, null, 1) + '\n');
})();
