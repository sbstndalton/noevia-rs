'use strict';
// Oracle for src/task_facts.rs (NOEVIA_RUST_TASK_FACTS): what noevia-core's own task facts bridge
// (server/rust-task-facts.cjs) answers, over its own read-only feature adapter (server/features.cjs
// createReadOnlyFeatures, with rust-browser-executor.cjs's engine rule), for a surface the front runs.
//
//   node task-facts-oracle.cjs <noevia-core checkout> <fixture.json>           write the fixture
//   node task-facts-oracle.cjs <noevia-core checkout> <fixture.json> --check   exit 1 when it differs
//
// The grid: surface x administrator x the flag's env value x the saved setting (typed or not) x the
// browser engine variable, plus a settings store that cannot be read. Both executors are the front's
// (frontOwns/browserOwns true), so the bridge must never open a task store: a case that does is a
// failure of the recording. Synthetic values only; loopback only.
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const crypto = require('node:crypto');

const [coreDir, out, mode] = process.argv.slice(2);
if (!coreDir || !out) { console.error('usage: task-facts-oracle.cjs <noevia-core> <fixture.json> [--check]'); process.exit(2); }
const serverDir = path.resolve(coreDir, 'server');
const need = (name) => require(path.join(serverDir, name));
const Database = require(require.resolve('better-sqlite3', { paths: [serverDir] }));
const { createReadOnlyFeatures } = need('features.cjs');
const { createTaskFactsBridge, PATH } = need('rust-task-facts.cjs');
const { json, readJson } = need('http.cjs');
const SOURCES = ['features.cjs', 'rust-task-facts.cjs', 'rust-browser-executor.cjs', 'trusted-front.cjs'];
const sha = (name) => crypto.createHash('sha256').update(fs.readFileSync(path.join(serverDir, name))).digest('hex');
const SECRET = 'qa-front-secret-'.padEnd(48, 'x');

const ENVS = [null, 'true', 'off', ' YES ', ''];
const STORED = [null, 'true', 'false', 'TRUE', 1, ' true'];
const ENGINES = [null, '', ' \t', '\uFEFF', '\u0085', 'ws://qa-chromium.invalid:9222'];
const DYNAMIC = ['stepSupervision', 'toolGate', 'systemOneRouting', 'chatFraming', 'framingReasoner'];

async function bridgeFor({ env, engine, broken, db, opened }) {
  const processEnv = { NOEVIA_CODE_EXECUTOR: 'rust', NOEVIA_RUST_BROWSER: '1' };
  if (env !== null) { processEnv.NOEVIA_FEATURE_CODE_HARNESS = env; processEnv.NOEVIA_FEATURE_BROWSER_EXECUTOR = env; }
  if (engine !== null) processEnv.NOEVIA_BROWSER_ENGINE = engine;
  const availability = Object.fromEntries(DYNAMIC.map((n) => [n, () => null]));
  const runtime = () => (broken ? null : { read: (fn) => fn(db) });
  const { features } = createReadOnlyFeatures({ db, env: processEnv, availability, runtime });
  const store = (surface) => ({ facts: () => { opened.push(surface); return { approvals: {} }; } });
  const handle = createTaskFactsBridge({
    secret: SECRET, json, readJson, features, log: () => {}, frontOwns: () => true, browserOwns: () => true,
    services: { code: store('code'), browser: store('browser') }, workspace: () => ({}), asUser: (u, fn) => fn(),
  });
  const server = http.createServer(async (req, res) => { if (!await handle(req, res)) { res.statusCode = 599; res.end(); } });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const call = async (body) => {
    const r = await fetch(`http://127.0.0.1:${server.address().port}${PATH}`, {
      method: 'POST', headers: { 'x-noevia-store-token': SECRET, 'content-type': 'application/json' }, body: JSON.stringify(body),
    });
    const text = await r.text();
    return { status: r.status, body: text ? JSON.parse(text) : null };
  };
  return { call, close: () => new Promise((resolve) => server.close(resolve)) };
}

async function record() {
  const db = new Database(':memory:');
  db.exec('CREATE TABLE settings(key TEXT PRIMARY KEY,value)');
  const put = db.prepare('INSERT OR REPLACE INTO settings VALUES(?,?)');
  const drop = db.prepare('DELETE FROM settings WHERE key=?');
  const cases = [];
  const opened = [];
  const grid = [];
  for (const env of ENVS) for (const engine of ENGINES) grid.push({ env, engine, broken: false });
  for (const env of [null, 'true']) grid.push({ env, engine: 'ws://qa-chromium.invalid:9222', broken: true });
  try {
    for (const g of grid) {
      const b = await bridgeFor({ ...g, db, opened });
      try {
        for (const stored of (g.broken ? [null, 'true'] : STORED)) {
          for (const key of ['feature:codeHarness', 'feature:browserExecutor']) {
            if (stored === null) drop.run(key); else put.run(key, stored);
          }
          for (const surface of ['code', 'browser']) for (const admin of [true, false]) {
            const answer = await b.call({ user: 'qa-user', surface, admin });
            cases.push({ surface, admin, env: g.env, stored, engine: g.engine, broken: g.broken, status: answer.status, body: answer.body });
          }
        }
      } finally { await b.close(); }
    }
  } finally { db.close(); }
  if (opened.length) throw new Error(`the bridge opened a task store for an owned surface: ${opened.join(',')}`);
  const sources = Object.fromEntries(SOURCES.map((n) => [n, sha(n)]));
  return { version: 1, sources, cases };
}

record().then((fixture) => {
  const text = `${JSON.stringify(fixture, null, 1)}\n`;
  if (mode === '--check') {
    const old = fs.existsSync(out) ? fs.readFileSync(out, 'utf8') : '';
    if (old !== text) { console.error(`task-facts-oracle: ${out} differs from core's answers (${fixture.cases.length} cases); re-record`); process.exit(1); }
    console.log(`task-facts-oracle: ${fixture.cases.length} cases match`);
    return;
  }
  fs.writeFileSync(out, text);
  console.log(`task-facts-oracle: wrote ${fixture.cases.length} cases to ${out}`);
}).catch((e) => { console.error(e); process.exit(1); });
