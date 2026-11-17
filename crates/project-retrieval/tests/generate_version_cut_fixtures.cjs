#!/usr/bin/env node
'use strict';
// noevia#2518 oracle: records core rag.cjs searchProject over one Node-written index while wanted versions are
// pending (a re-index whose write failed, deletes that could not open the index), each search twice: with
// NOEVIA_SEARCH_VERSIONS_IN_SQL unset (the filter after the LIMIT) and with it set to 1 (the filter in the SQL).
// tests/version_cut.rs `node_recorded_cut_matches` replays every search against the native search's two cuts.
//
//   NOEVIA_CORE_CHECKOUT=<core checkout with the switch, npm ci done in server/> \
//     node crates/project-retrieval/tests/generate_version_cut_fixtures.cjs > crates/project-retrieval/tests/fixtures/version-cut.v1.json
//
// Synthetic QA data only. The texts and vectors are the F2-F6 recorder's (generate_search_fixtures.cjs).
process.env.NODE_ENV = 'test';
const crypto = require('crypto');
const fs = require('fs');
const os = require('os');
const path = require('path');
const checkout = process.env.NOEVIA_CORE_CHECKOUT;
if (!checkout) { process.stderr.write('Set NOEVIA_CORE_CHECKOUT to a noevia-core checkout.\n'); process.exit(2); }
const srv = path.join(path.resolve(checkout), 'server');
const ragSource = fs.readFileSync(path.join(srv, 'rag.cjs'), 'utf8');
if (!ragSource.includes('NOEVIA_SEARCH_VERSIONS_IN_SQL')) {
  process.stderr.write('this core checkout has no NOEVIA_SEARCH_VERSIONS_IN_SQL (council/p26-4-retrieval-core or later)\n');
  process.exit(1);
}
for (const k of Object.keys(process.env)) if (/^(RERANK_|RAG_|NOEVIA_FEATURE_RAG|EMBEDDING_|FILES_CONTEXT|NOEVIA_SEARCH_VERSIONS)/.test(k)) delete process.env[k];
console.warn = () => {}; // rag.cjs logs the failures made on purpose

const rag = require(path.join(srv, 'rag.cjs'));
const Database = require(path.join(srv, 'node_modules', 'better-sqlite3'));
const sqliteVec = require(path.join(srv, 'node_modules', 'sqlite-vec'));

const VOCAB = ['alpha', 'bravo', 'charlie', 'delta', 'echo', 'foxtrot', 'golf', 'hotel'];
const DIM = 9;
function vectorFor(text) {
  const words = String(text).toLowerCase().match(/[a-z]+/g) || [];
  const v = new Array(DIM).fill(0);
  for (const w of words) {
    const i = VOCAB.indexOf(w);
    if (i >= 0 && i < DIM - 1) v[i] += 1;
  }
  v[DIM - 1] += crypto.createHash('sha256').update(String(text)).digest()[0] / 2550;
  return v.map((x) => Math.fround(x));
}
let lastQuery = null;
rag._test.setRagFetch(async (url, init) => {
  const body = JSON.parse(init.body);
  const data = body.input.map((t, index) => {
    const embedding = vectorFor(t);
    if (t.startsWith('task: search result | query: ')) lastQuery = embedding;
    return { index, embedding };
  });
  return new Response(JSON.stringify({ data }), { status: 200, headers: { 'Content-Type': 'application/json' } });
});
function prose(sentences, seed, bias = null, biasEvery = 0) {
  const out = [];
  for (let s = 0; s < sentences; s++) {
    const n = 8 + ((s * 5 + seed) % 7);
    const ws = [];
    for (let i = 0; i < n; i++) ws.push(bias && biasEvery && (i + s) % biasEvery === 0 ? bias : VOCAB[(i * 3 + s * 7 + seed) % VOCAB.length]);
    out.push(ws.join(' ') + '.');
    if (s % 6 === 5) out.push('\n\n');
  }
  return out.join(' ').replace(/ \n\n /g, '\n\n');
}
function dumpIndex(file) {
  const db = new Database(file, { readonly: true });
  sqliteVec.load(db);
  const master = db.prepare("SELECT type, name, sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY rowid").all();
  const virtualNames = master.filter((m) => /CREATE VIRTUAL TABLE/i.test(m.sql)).map((m) => m.name);
  const schema = master.filter((m) => !virtualNames.some((v) => m.name !== v && m.name.startsWith(`${v}_`)) && !m.name.startsWith('sqlite_')).map((m) => m.sql);
  const chunks = db.prepare('SELECT id, file, chunk_no, body, content_hash, version, direct, kind, meta FROM chunks ORDER BY id').all();
  const vecMeta = db.prepare('SELECT key, value FROM vec_meta ORDER BY rowid').all();
  const vectors = {};
  for (const v of virtualNames) {
    vectors[v] = db.prepare(`SELECT chunk_id, embedding FROM ${v}`).all()
      .map((r) => ({ chunk_id: r.chunk_id, embedding: Array.from(new Float32Array(r.embedding.buffer, r.embedding.byteOffset, r.embedding.length / 4)) }));
  }
  const maps = {};
  for (const m of master.filter((x) => x.type === 'table' && /^vecmap_[0-9a-f]{16}$/.test(x.name))) {
    maps[m.name] = db.prepare(`SELECT chunk_id, content_hash FROM ${m.name} ORDER BY rowid`).all();
  }
  db.close();
  return { schema, chunks, vec_meta: vecMeta, vectors, maps };
}
const sha = (t) => crypto.createHash('sha256').update(t).digest('hex');

(async () => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'qa-version-cut-'));
  const user = 'qa-user-cut';
  const project = 'qa-proj-cut';
  let active = true;
  const target = { model: 'qa-embed-cut', profile: 'embeddinggemma-2', baseUrl: 'http://127.0.0.1:9' };
  rag.init({
    dataDir,
    inferenceUrl: 'http://127.0.0.1:9/v1',
    userDataDirFn: (u) => path.join(dataDir, 'users', u),
    userActive: (u) => active && u === user,
    embeddingConfig: { active: () => ({ ...target }) },
  });
  const indexFile = path.join(dataDir, 'users', user, 'rag', `${project}.db`);
  const stale = Array.from({ length: 9 }, (_, k) => prose(60, k * 13 + 3, 'hotel', 2) + ' ' + VOCAB[k % 8] + ' qa marker ' + k + '.').join('\n\n');
  const odd = 'qa-"odd"\\ü $.x.md';
  const files = [
    ['qa-stale.md', stale],
    ['qa-fresh.md', prose(50, 6, 'hotel', 4)],
    ['qa-gone.md', prose(60, 1)],
    [odd, prose(60, 2, 'echo', 2)],
    ['qa-plain.md', prose(60, 7, 'echo', 4)],
  ];
  const steps = [];
  for (const [file, text] of files) if (text.length <= 2400) throw new Error(`${file} would be injected whole, not indexed`);
  for (const [file, text] of files) steps.push({ step: 'index', file, version: sha(text), result: await rag.indexProjectFile(project, file, text, user) });
  // A re-index whose write fails (another connection holds the write lock past the 5 s busy timeout): the old
  // chunks stay, the wanted version is the new text's.
  const holder = new Database(indexFile);
  holder.exec('BEGIN IMMEDIATE');
  const changed = stale + ' alpha.';
  steps.push({ step: 'reindex-under-lock', file: 'qa-stale.md', version: sha(changed), result: await rag.indexProjectFile(project, 'qa-stale.md', changed, user).catch((e) => ({ threw: String(e.code || e.message) })) });
  holder.exec('ROLLBACK');
  holder.close();
  // Deletes that cannot open the index (the account is briefly inactive): the null versions stay.
  active = false;
  for (const file of ['qa-gone.md', odd]) { rag.deleteProjectFile(project, file, user); steps.push({ step: 'delete-inactive', file }); }
  active = true;
  const versions = JSON.parse(JSON.stringify({ ...rag.wantedVersions(project, user) }));
  const snapshot = dumpIndex(indexFile);
  const searches = [];
  for (const query of ['hotel', 'hotel hotel alpha', 'alpha bravo', 'charlie delta', 'echo', 'echo echo golf', 'golf foxtrot', 'zulu']) {
    const one = { query, versions };
    for (const [key, value] of [['today', undefined], ['in_sql', '1']]) {
      if (value === undefined) delete process.env.NOEVIA_SEARCH_VERSIONS_IN_SQL;
      else process.env.NOEVIA_SEARCH_VERSIONS_IN_SQL = value;
      // Core reads the switch once, when rag.cjs loads (noevia#2891); its test seam reads it again.
      if (rag._test && typeof rag._test.latchVersionSwitch === 'function') rag._test.latchVersionSwitch();
      lastQuery = null;
      one[key] = await rag.searchProject(project, query, user);
      one.query_vector = lastQuery;
    }
    delete process.env.NOEVIA_SEARCH_VERSIONS_IN_SQL;
    if (rag._test && typeof rag._test.latchVersionSwitch === 'function') rag._test.latchVersionSwitch();
    searches.push(one);
  }
  if (!searches.some((s) => JSON.stringify(s.today) !== JSON.stringify(s.in_sql))) throw new Error('no search shows #2518: the fixture would prove nothing');
  if (JSON.stringify(dumpIndex(indexFile)) !== JSON.stringify(snapshot)) throw new Error('a search wrote to the index');
  process.stdout.write(JSON.stringify({
    recorder: 'crates/project-retrieval/tests/generate_version_cut_fixtures.cjs',
    rag_sha256: sha(ragSource),
    node: process.version,
    TOP_K: 6,
    target,
    steps,
    snapshot,
    searches,
  }, null, 1) + '\n');
})().catch((e) => { process.stderr.write(`${e.stack || e}\n`); process.exit(1); });
