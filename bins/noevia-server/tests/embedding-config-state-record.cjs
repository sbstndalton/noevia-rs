#!/usr/bin/env node
'use strict';
// Recorded answers for crates/embedding-migration/src/state.rs (port queue 08), from noevia-core's own
// server/embedding-config.cjs (loadEmbeddingConfig: get(), active(), next(), previous(), version(),
// modelNames(), the damaged flag, refuseSeeded / releaseSeeded) over synthetic state files.
//
//   NOEVIA_CORE_CHECKOUT=<noevia-core checkout> \
//     node bins/noevia-server/tests/embedding-config-state-record.cjs > bins/noevia-server/tests/fixtures/node-embedding-config-state.v1.json
//
// Every input is synthetic and QA-named (.invalid hosts, qa-embed-* models). A scenario runs in a fresh temporary
// working directory with a relative state file (so messages naming it are the same on replay). A write step is
// tmp + rename (as the front writes) and then pins the file's mtime to a distinct second, so identity changes
// (inode, size, mtime) are deterministic rather than a race on inode reuse. The sources' sha256 are checked.

const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const checkout = process.env.NOEVIA_CORE_CHECKOUT;
if (!checkout) { process.stderr.write('Set NOEVIA_CORE_CHECKOUT to a noevia-core checkout.\n'); process.exit(2); }
const root = path.resolve(checkout);
const SOURCES = {
  'server/embedding-config.cjs': '7ece65f0c32f29cb796d301eadf45de432fa125d0e50d3cec539347295d01498',
  'server/embedding-config-lock.cjs': 'dddeed10606f3a782a51278151651ba7c693b2816746cb115f400a81b43622d2',
  'server/embedding-profile.cjs': 'fa349dd5909a912335bb81e81b1e670e1ed774cbca626da30853e24c3743b740',
};
for (const [rel, want] of Object.entries(SOURCES)) {
  const got = crypto.createHash('sha256').update(fs.readFileSync(path.join(root, rel))).digest('hex');
  if (got !== want) { process.stderr.write(`source hash mismatch for ${rel}: ${got}\n`); process.exit(1); }
}
for (const k of ['log', 'info', 'warn', 'error', 'debug']) console[k] = (...a) => process.stderr.write(`${a.map(String).join(' ')}\n`);
const { loadEmbeddingConfig } = require(path.join(root, 'server', 'embedding-config.cjs'));

const FILE = 'state/embedding-config.json';
const SVC = 'http://qa-embed.invalid:8080';
const OTHER = 'http://qa-other.invalid:9090';
const t = (model, profile, baseUrl = null) => ({ baseUrl, model, profile });
const saved = (active, next = null, previous = null) => JSON.stringify({ version: 1, active, next, previous }, null, 2);
const A = t('qa-embed-a', 'nomic-v1');
const B = t('qa-embed-b', 'embeddinggemma-2', SVC);
const C = t('qa-embed-c', 'nomic-v1', OTHER);

const write = (content) => ({ op: 'write', content });
const get = { op: 'get' };
const SCENARIOS = [
  { name: 'missing file, empty environment', env: {}, reread: false, steps: [get] },
  { name: 'missing file, no state file at all', env: { EMBEDDING_MODEL: 'qa-embed-a' }, noFile: true, reread: false, steps: [get] },
  { name: 'seeded from the environment', env: { EMBEDDING_BASE_URL: SVC, EMBED_MODEL: 'qa-embed-a', EMBEDDING_PROFILE: 'embeddinggemma-2' }, reread: false, steps: [get] },
  { name: 'EMBEDDING_MODEL wins over EMBED_MODEL', env: { EMBEDDING_MODEL: ' qa-embed-a ', EMBED_MODEL: 'qa-embed-z' }, reread: false, steps: [get] },
  { name: 'seeded next pending, no profile', env: { EMBEDDING_MODEL: 'qa-embed-a', EMBEDDING_NEXT_MODEL: 'qa-embed-b', EMBEDDING_NEXT_BASE_URL: SVC }, reread: false, steps: [get] },
  { name: 'seeded next with its profile', env: { EMBEDDING_MODEL: 'qa-embed-a', EMBEDDING_NEXT_MODEL: 'qa-embed-b', EMBEDDING_NEXT_PROFILE: 'embeddinggemma-2' }, reread: false, steps: [get] },
  { name: 'seeded next equal to active is dropped', env: { EMBEDDING_MODEL: 'qa-embed-a', EMBEDDING_NEXT_MODEL: 'qa-embed-a' }, reread: false, steps: [get] },
  { name: 'seeded unknown profile kept as given', env: { EMBEDDING_MODEL: 'qa-embed-a', EMBEDDING_PROFILE: 'qa-nope' }, reread: false, steps: [get] },
  { name: 'saved file wins over the environment', env: { EMBEDDING_MODEL: 'qa-embed-env' }, file: saved(A, B, C), reread: false, steps: [get] },
  { name: 'saved file with only active, trailing slash and padding normalised', env: {}, file: saved(t(' qa-embed-a ', ' ', `${SVC}//`)), reread: false, steps: [get] },
  { name: 'damaged: not JSON', env: { EMBEDDING_MODEL: 'qa-embed-env' }, file: '{"version": 1,', reread: false, steps: [get] },
  { name: 'damaged: unknown version', env: {}, file: JSON.stringify({ version: 2, active: A }), reread: false, steps: [get] },
  { name: 'damaged: unknown profile in the file', env: {}, file: saved(t('qa-embed-a', 'qa-nope')), reread: false, steps: [get] },
  { name: 'damaged: active missing', env: {}, file: JSON.stringify({ version: 1 }), reread: false, steps: [get] },
  { name: 'damaged: bad address in next', env: {}, file: saved(A, t('qa-embed-b', 'nomic-v1', 'ftp://qa-embed.invalid/')), reread: false, steps: [get] },
  { name: 'damaged without reread waits for a restart', env: {}, file: 'x', reread: false, steps: [get, write(saved(A)), get] },
  { name: 'reread: absent at start, then written, changed, removed', env: { EMBEDDING_MODEL: 'qa-embed-env' }, reread: true, steps: [get, write(saved(A)), get, get, write(saved(A, B)), get, { op: 'remove' }, get] },
  { name: 'reread: same content rewritten bumps the version', env: {}, file: saved(A), reread: true, steps: [get, write(saved(A)), get, write(saved(A)), get] },
  { name: 'reread: damaged file then a good one', env: {}, file: saved(A), reread: true, steps: [get, write('nope'), get, get, write(saved(B, null, A)), get] },
  { name: 'reread: damaged at start, replaced', env: { EMBEDDING_MODEL: 'qa-embed-env' }, file: '[]', reread: true, steps: [get, write(saved(A, C)), get] },
  { name: 'reread: unknown version at runtime', env: {}, file: saved(A), reread: true, steps: [write(JSON.stringify({ version: 3, active: A })), get, write(saved(A)), get] },
  { name: 'reread: a directory in place of the file', env: {}, file: saved(A), reread: true, steps: [get, { op: 'dir' }, get, { op: 'rmdir' }, get, write(saved(B)), get] },
  { name: 'reread: a directory at start', env: {}, dirAtStart: true, reread: true, steps: [get, { op: 'rmdir' }, get, write(saved(A)), get] },
  { name: 'refuseSeeded active and next, then released (transient)', env: { EMBEDDING_MODEL: 'qa-embed-a', EMBEDDING_BASE_URL: SVC, EMBEDDING_NEXT_MODEL: 'qa-embed-b', EMBEDDING_NEXT_BASE_URL: OTHER }, reread: false, steps: [get, { op: 'refuse', reasons: { active: 'qa not on this network', next: 'qa next not on this network' }, transient: true }, get, { op: 'release', which: 'next' }, get, { op: 'release', which: 'active' }, get] },
  { name: 'refuseSeeded permanent stays', env: { EMBEDDING_MODEL: 'qa-embed-a', EMBEDDING_NEXT_MODEL: 'qa-embed-b' }, reread: false, steps: [{ op: 'refuse', reasons: { active: 'qa one' }, transient: false }, { op: 'refuse', reasons: { active: 'qa two', next: '' }, transient: true }, get, { op: 'release', which: 'active' }, get] },
  { name: 'refuseSeeded does nothing over a saved file', env: {}, file: saved(A, B), reread: false, steps: [{ op: 'refuse', reasons: { active: 'qa', next: 'qa' }, transient: true }, get] },
  { name: 'reread: a saved file replaces held refusals', env: { EMBEDDING_MODEL: 'qa-embed-a', EMBEDDING_NEXT_MODEL: 'qa-embed-b' }, reread: true, steps: [{ op: 'refuse', reasons: { active: 'qa', next: 'qa' }, transient: true }, get, write(saved(B)), get, { op: 'release', which: 'next' }, get] },
];

function record(sc) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'qa-embed-state-'));
  const cwd = process.cwd();
  process.chdir(dir);
  const logs = [];
  try {
    fs.mkdirSync('state');
    if (sc.file !== undefined) fs.writeFileSync(FILE, sc.file);
    if (sc.dirAtStart) fs.mkdirSync(FILE);
    let tick = 0;
    const cfg = loadEmbeddingConfig({ env: sc.env, stateFile: sc.noFile ? null : FILE, nativeOwner: {}, reread: sc.reread, log: (l) => logs.push(l) });
    const steps = [];
    const snap = () => ({
      get: cfg.get(), active: cfg.active(), next: cfg.next(), previous: cfg.previous(),
      version: cfg.version(), models: cfg.modelNames(), damaged: cfg.damaged ?? null, logs: logs.slice(),
    });
    for (const s of sc.steps) {
      if (s.op === 'write') {
        const tmp = `${FILE}.tmp`; fs.writeFileSync(tmp, s.content); fs.renameSync(tmp, FILE);
        tick += 1; fs.utimesSync(FILE, 1700000000 + tick, 1700000000 + tick);
      } else if (s.op === 'remove') fs.unlinkSync(FILE);
      else if (s.op === 'dir') { fs.unlinkSync(FILE); fs.mkdirSync(FILE); }
      else if (s.op === 'rmdir') fs.rmdirSync(FILE);
      else if (s.op === 'refuse') { cfg.refuseSeeded(s.reasons, { transient: s.transient }); }
      else if (s.op === 'release') { cfg.releaseSeeded(s.which); }
      steps.push({ step: s, after: snap() });
    }
    return { name: sc.name, env: sc.env, reread: sc.reread, noFile: !!sc.noFile, file: sc.file ?? null, dirAtStart: !!sc.dirAtStart, steps };
  } finally { process.chdir(cwd); fs.rmSync(dir, { recursive: true, force: true }); }
}

process.stdout.write(`${JSON.stringify({ version: 1, sources: SOURCES, file: FILE, scenarios: SCENARIOS.map(record) }, null, 1)}\n`);
