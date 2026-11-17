'use strict';
// Test-only Node oracle for the front's native embedding-service state (port 07, embedding_service_state.rs).
// It runs core's REAL server/embedding-service.cjs (createEmbeddingService with a nativeOwner stub, a fixed clock,
// a scripted model manager and a real intent file in a temp directory) through scripted steps and records, after
// every step, status(), managed(), enabled(), protectionKnown(), protectedNames() (sorted), fileOf() and the
// state seen from inside a PUT. Synthetic data only; nothing is contacted.
//
//   node bins/noevia-server/tests/embedding-service-state-oracle.cjs <core-checkout> <out.json>
//
// tests/embedding_service_state.rs replays it through embedding_service_state::EmbeddingServiceState.
process.env.TZ = 'UTC';
const fs = require('node:fs');
const os = require('node:os');
const crypto = require('node:crypto');
const path = require('node:path');

const [core, out] = process.argv.slice(2);
if (!core || !out) throw new Error('Usage: node embedding-service-state-oracle.cjs <core-checkout> <out.json>');
const file = path.join(path.resolve(core), 'server', 'embedding-service.cjs');
const { createEmbeddingService, resolveModelFile, sameAddress } = require(file);

const T0 = 1_800_000_000_000;
const START = 'qa-start-1';
const URL_ = 'http://qa-embed:8080/v1';
const PROTO = 'rust-embedding-service-intent-v1';
const svc = (models, extra = {}) => ({ managed: true, enabled: models.length > 0, models, previous: [], running: { loaded: models.map((m) => m.model) }, ...extra });
const NOMIC = { model: 'qa-nomic', file: 'qa/Qa-Nomic-v1.5.Q8_0.GGUF' };
const BGE = { model: 'qa-bge', file: 'qa/qa-bge-m3.gguf' };

const SCENARIOS = {
  unmanaged: { steps: [
    { do: 'observe' },
    { do: 'snapshot', value: null },
    { do: 'snapshot', value: { service: null, serviceAt: T0 - 1000 } },
    { do: 'direct', reply: { ok: false, status: 404, body: { error: 'qa' } } },
    { do: 'direct', reply: { ok: false, status: 500, body: null } },
    { do: 'direct', reply: null },
    { do: 'direct', throws: 'qa connect refused ' + 'x'.repeat(300) },
  ] },
  managed: { steps: [
    { do: 'snapshot', value: { service: svc([NOMIC]), serviceAt: T0 - 1000 } },
    { do: 'tick', ms: 10000 },
    { do: 'tick', ms: 6000 },
    { do: 'snapshot', value: { service: svc([BGE], { previous: [NOMIC], running: { loaded: ['qa-bge', 'qa-extra'] } }), serviceAt: T0 + 16000 } },
    { do: 'snapshot', value: { service: svc([NOMIC], { stale: true }), serviceAt: T0 + 16500 } },
    { do: 'snapshot', value: { service: svc([]), serviceAt: T0 + 17000 } },
    { do: 'snapshot', value: { service: svc([NOMIC]), serviceAt: T0 + 16800 } },
    { do: 'snapshot', value: { service: svc([BGE]), serviceAt: T0 + 90000 } },
    { do: 'direct', reply: { ok: true, status: 200, body: svc([BGE]) } },
    { do: 'direct', reply: { ok: false, status: 404, body: {} } },
    { do: 'direct', reply: { ok: true, status: 200, body: svc([BGE], { managed: false }) } },
  ] },
  stale: { steps: [
    { do: 'snapshot', value: { service: svc([NOMIC]), serviceAt: T0 } },
    { do: 'tick', ms: 15001 },
    { do: 'tick', ms: 5 },
    { do: 'snapshot', value: { service: svc([NOMIC], { enabled: 'yes' }), serviceAt: T0 + 15006 } },
  ] },
  serve: { steps: [
    { do: 'snapshot', value: { service: svc([NOMIC]), serviceAt: T0 - 500 } },
    { do: 'serve', models: [BGE], reply: { ok: true, status: 200, body: svc([BGE], { previous: [NOMIC] }) }, tickInside: 2000, snapshotInside: { service: svc([NOMIC]), serviceAt: T0 + 1 } },
    { do: 'snapshot', value: { service: svc([NOMIC]), serviceAt: T0 + 100 } },
    { do: 'tick', ms: 7000 },
    { do: 'snapshot', value: { service: svc([BGE], { previous: [NOMIC] }), serviceAt: T0 + 9100 } },
    { do: 'serve', models: [], reply: { ok: false, status: 400, body: { detail: 'qa refused' } }, tickInside: 100 },
    { do: 'serve', models: [NOMIC], reply: { ok: true, status: 200, body: { managed: false } }, tickInside: 100 },
    { do: 'direct', reply: { ok: true, status: 200, body: svc([NOMIC]) }, bumpGeneration: true },
  ] },
  intent: { intent: true, steps: [
    { do: 'snapshot', value: { service: svc([NOMIC]), serviceAt: T0 - 500 } },
    { do: 'intent', value: { protocol: PROTO, start: START, at: T0, models: [BGE], done: false } },
    { do: 'snapshot', value: { service: svc([NOMIC]), serviceAt: T0 + 100 } },
    { do: 'tick', ms: 119000 },
    { do: 'tick', ms: 2000 },
    { do: 'intent', value: { protocol: PROTO, start: START, at: T0 + 121000, models: [BGE, 'junk', null, { file: 'qa/qa-other.GGUF' }], done: true } },
    { do: 'snapshot', value: { service: svc([NOMIC]), serviceAt: T0 + 123000 } },
    { do: 'snapshot', value: { service: svc([BGE]), serviceAt: T0 + 128000 } },
    { do: 'intent', value: { protocol: PROTO, start: 'foreign', at: T0 + 121000, models: [{ model: 'qa-foreign' }], done: false } },
    { do: 'intent', value: { protocol: PROTO, start: START, at: T0 + 500000, models: [{ model: 'qa-future' }], done: false } },
    { do: 'intent', value: { protocol: 'other', start: START, at: T0 + 121000, models: [{ model: 'qa-proto' }], done: false } },
    { do: 'intent', value: { protocol: PROTO, start: START, at: T0 + 121000, models: [{ model: 'qa-nodone' }] } },
    { do: 'intent', raw: '{not json' },
    { do: 'intent', raw: JSON.stringify({ protocol: PROTO, start: START, at: T0 + 121000, models: [{ model: 'qa-big' }], done: false, pad: 'x'.repeat(70000) }) },
    { do: 'intent', value: null },
  ] },
};

const RESOLVE = [
  { model: 'qa-nomic', body: { models: [{ file: 'a/qa-nomic.gguf', modelId: 'qa-nomic' }] } },
  { model: 'qa-alias', body: [{ file: 'a/b.GGUF', sections: ['qa-alias'] }] },
  { model: ' qa-name ', body: { models: [{ file: 'a/c.gguf', name: 'qa-name' }] } },
  { model: 'qa-stem', body: { models: [{ file: 'a/d.gguf', stem: 'qa-stem' }] } },
  { model: 'qa-comp', body: { models: [{ file: 'a/e.gguf', name: 'qa-comp', companion: true }] } },
  { model: 'qa-nogguf', body: { models: [{ file: 'a/f.bin', name: 'qa-nogguf' }, null, { name: 'qa-nogguf' }] } },
  { model: '', body: [] },
  { model: 'qa-none', body: { error: 'x' } },
];
const ADDRESSES = [[URL_, 'http://qa-embed:8080'], ['http://qa-embed:8080/', URL_], [null, ''], [undefined, null], ['http://a/v1/', 'http://a'], ['http://a', 'http://b'], [' ', null]];

async function run(name, sc, dir) {
  let now = T0;
  let snapshot = null;
  const intentFile = path.join(dir, `${name}-intent.json`);
  const rec = [];
  let svcRef;
  const view = () => ({
    status: svcRef.status(), managed: svcRef.managed(), enabled: svcRef.enabled(), protectionKnown: svcRef.protectionKnown(),
    protectedNames: [...svcRef.protectedNames()].sort(), fileOf: [svcRef.fileOf('qa-nomic'), svcRef.fileOf('qa-bge'), svcRef.fileOf('nope')],
  });
  let putScript = null;
  const fetchJson = async (url, opts) => {
    if (opts.method === 'PUT') {
      const inside = putScript;
      if (inside.snapshotInside) snapshot = inside.snapshotInside;
      now += inside.tickInside ?? 0;
      inside.during = view();
      return inside.reply;
    }
    const r = directScript;
    // A PUT of this process runs and finishes while the GET is out: the GET's answer must not replace the state.
    if (r.bumpGeneration) { putScript = { reply: { ok: true, status: 200, body: { managed: false } }, tickInside: 0 }; await svcRef.serve([]); }
    if (r.throws) throw new Error(r.throws);
    return r.reply;
  };
  let directScript = null;
  svcRef = createEmbeddingService({
    nativeOwner: { snapshot: () => snapshot, kick() {} }, env: { EMBEDDING_SERVICE_URL: URL_, MODEL_LOADER_URL: 'http://qa-loader:1', NOEVIA_START_ID: START },
    fetchJson, now: () => now, log: () => {}, intentFile: sc.intent ? intentFile : null,
  });
  rec.push({ step: { do: 'initial', now }, view: view() });
  for (const step of sc.steps) {
    const entry = { step: { ...step } };
    if (step.do === 'snapshot') snapshot = step.value;
    else if (step.do === 'tick') now += step.ms;
    else if (step.do === 'intent') {
      if (step.raw !== undefined) fs.writeFileSync(intentFile, step.raw);
      else if (step.value === null) fs.rmSync(intentFile, { force: true });
      else fs.writeFileSync(intentFile, JSON.stringify(step.value));
    } else if (step.do === 'serve') {
      putScript = { ...step };
      try { await svcRef.serve(step.models); entry.threw = null; } catch (e) { entry.threw = { status: e.status, code: e.code, message: e.message }; }
      entry.during = putScript.during;
      entry.clockAfter = now;
    } else if (step.do === 'direct') {
      directScript = step;
      entry.result = await svcRef.refresh({ direct: true });
    }
    entry.now = now;
    entry.view = view();
    rec.push(entry);
  }
  return rec;
}

(async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'qa-embed-state-'));
  const scenarios = {};
  for (const [name, sc] of Object.entries(SCENARIOS)) scenarios[name] = await run(name, sc, dir);
  const resolve = [];
  for (const r of RESOLVE) resolve.push({ ...r, file: await resolveModelFile({ env: { MODEL_LOADER_URL: 'http://qa-loader:1' }, fetchJson: async () => ({ body: r.body }), model: r.model }) });
  const same = ADDRESSES.map(([a, b]) => ({ a: a ?? null, b: b ?? null, same: sameAddress(a, b) }));
  fs.rmSync(dir, { recursive: true, force: true });
  const sha = crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex');
  fs.writeFileSync(out, JSON.stringify({ version: 1, t0: T0, start: START, baseUrl: URL_, sources: { 'embedding-service.cjs': sha }, scenarios, resolve, same }, null, 1) + '\n');
})();
