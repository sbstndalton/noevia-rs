'use strict';
// Test-only Node oracle for the front's load decision (council p29-3, src/model_maint/load_refusal.rs). It runs
// core's REAL budget-watch-pending.cjs `pendingRefusal` at the checkout given over generated fence directories
// (payload `<sha256(model)>.json`, context `<sha256(model)>.context`, damaged archives, unrelated files, a
// payload that is a directory, an absent directory) and records, for every case, the files, the live revision
// and budget, and the answer. It also records `new Date(x).toISOString()` for the time values a fence holds.
// Synthetic data only; nothing is contacted.
//
//   node bins/noevia-server/tests/load-refusal-oracle.cjs <core-checkout> <out.json>
//
// Deterministic (seeded generator, fixed list). tests/load_refusal_oracle.rs replays it through
// load_refusal::pending_refusal and iso_of_ms. The sha256 of the core file it loads is in the fixture.
process.env.TZ = 'UTC';
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');

const [core, out] = process.argv.slice(2);
if (!core || !out) throw new Error('Usage: node load-refusal-oracle.cjs <core-checkout> <out.json>');
const SOURCE = path.join(path.resolve(core), 'server', 'budget-watch-pending.cjs');
const { pendingRefusal } = require(SOURCE);

const REV_A = 'a'.repeat(64);
const REV_B = '0123456789abcdef'.repeat(4);
const MODELS = ['qa-model', 'qa-other', 'qa-modèle-ü', 'qa model/with:odd chars'];
const REVISIONS = [null, REV_A, REV_B];
const BUDGETS = [16, 8, 24.5];
const hash = (m) => crypto.createHash('sha256').update(m).digest('hex');

// A small deterministic generator (mulberry32).
function rng(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
const pick = (r, list) => list[Math.floor(r() * list.length)];

// Payload texts for a model. Each is a function of (model, revision, budget) so that matching, stale and
// damaged forms all occur. `atString` marks the named difference (Node parses the date string).
function payloads(model) {
  const j = JSON.stringify;
  return [
    (rev, b) => j({ model, revision: rev, budgetGib: b, at: 1700000000000, recorded: true }),
    (rev, b) => j({ model, revision: rev, budgetGib: b, at: 0 }),
    (rev, b) => j({ model, revision: rev, budgetGib: b, at: -1 }),
    (rev, b) => j({ model, revision: rev, budgetGib: b, at: 1.9 }),
    (rev, b) => j({ model, revision: rev, budgetGib: b, at: null }),
    (rev, b) => j({ model, revision: rev, budgetGib: b, at: true }),
    (rev, b) => j({ model, revision: rev, budgetGib: b }),
    (rev, b) => `{"model":${j(model)},"revision":${j(rev)},"budgetGib":${b},"at":8640000000000001}`,
    // Not `"at":1e400`: js-json refuses numbers past f64 (a named difference, unit-tested in the port).
    (rev, b) => j({ model, revision: rev, budgetGib: b, at: 8.64e15 }),
    (rev, b) => j({ model, revision: rev, budgetGib: b, at: -8.64e15 }),
    (rev, b) => j({ model, revision: rev, revisionKnown: false, budgetGib: b, at: 5 }),
    (rev, b) => j({ model, revision: rev, revisionKnown: true, budgetGib: b, at: 5 }),
    (rev, b) => j({ model, revision: REV_B, budgetGib: b, at: 5 }),
    (rev, b) => j({ model, revision: rev, budgetGib: b + 1, at: 5 }),
    (rev, b) => j({ model: model + 'x', revision: rev, budgetGib: b, at: 5 }),
    (rev, b) => j({ model, revision: 'ABC', budgetGib: b, at: 5 }),
    (rev, b) => j({ model, budgetGib: b, at: 5 }),
    (rev, b) => j({ model, revision: rev, budgetGib: 0, at: 5 }),
    (rev, b) => j({ model, revision: rev, budgetGib: -2, at: 5 }),
    (rev, b) => j({ model, revision: rev, budgetGib: String(b), at: 5 }),
    (rev, b) => j({ model, revision: rev, budgetGib: b, at: 5, extra: '\ud800' }),
    () => '{',
    () => 'null',
    () => '5',
    () => '[]',
    () => '"text"',
    () => '﻿{}',
    () => '',
    // Named difference: a string date (Node parses it; the port reads the fence as damaged).
    (rev, b) => ({ atString: true, text: j({ model, revision: rev, budgetGib: b, at: '2023-11-14T22:13:20.000Z' }) }),
  ];
}

function contexts() {
  const j = JSON.stringify;
  return [
    (rev, b) => j({ revision: rev, revisionKnown: true, budgetGib: b }),
    (rev, b) => j({ revision: rev, revisionKnown: false, budgetGib: b }),
    (rev, b) => j({ revision: rev, revisionKnown: true, budgetGib: null }),
    (rev, b) => j({ revision: REV_B, revisionKnown: true, budgetGib: b }),
    (rev, b) => j({ revision: rev, revisionKnown: true, budgetGib: b * 2 }),
    (rev, b) => j({ revision: rev, revisionKnown: 'yes', budgetGib: b }),
    (rev, b) => j({ revisionKnown: true, budgetGib: b }),
    (rev, b) => j({ revision: rev, revisionKnown: true }),
    (rev, b) => j({ revision: rev, revisionKnown: true, budgetGib: String(b) }),
    () => 'not json',
    () => '0',
    () => '[]',
  ];
}

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'load-refusal-oracle-'));
const cases = [];
let n = 0;

function run(spec) {
  const dir = path.join(tmp, String(n++));
  const files = [];
  if (!spec.absent) {
    fs.mkdirSync(dir);
    for (const f of spec.files) {
      if (f.kind === 'dir') fs.mkdirSync(path.join(dir, f.name));
      else fs.writeFileSync(path.join(dir, f.name), f.text, 'utf8');
      files.push(f);
    }
  }
  let answer;
  try { answer = { value: pendingRefusal(spec.noDir ? null : dir, spec.model, spec.revision, spec.budget) }; }
  catch (e) { answer = { threw: String(e && e.name) }; }
  cases.push({ name: spec.name, noDir: !!spec.noDir, absent: !!spec.absent, files, model: spec.model,
    revision: spec.revision, budget: spec.budget, atString: !!spec.atString, answer });
}

// Hand cases first: every branch of pendingRefusal once.
const M = MODELS[0], H = hash(M);
run({ name: 'no directory given', noDir: true, files: [], model: M, revision: null, budget: 16 });
run({ name: 'directory absent', absent: true, files: [], model: M, revision: null, budget: 16 });
run({ name: 'empty directory', files: [], model: M, revision: null, budget: 16 });
run({ name: 'unrelated files only', files: [{ name: 'x.json', text: '{}' }, { name: hash('qa-other') + '.json', text: '{}' }], model: M, revision: null, budget: 16 });
run({ name: 'payload is a directory', files: [{ name: H + '.json', kind: 'dir' }], model: M, revision: null, budget: 16 });
run({ name: 'context only (crash pre-write)', files: [{ name: H + '.context', text: JSON.stringify({ revision: null, revisionKnown: true, budgetGib: 16 }) }], model: M, revision: null, budget: 16 });
run({ name: 'context only, stale', files: [{ name: H + '.context', text: JSON.stringify({ revision: null, revisionKnown: true, budgetGib: 8 }) }], model: M, revision: null, budget: 16 });
run({ name: 'damaged archive only', files: [{ name: H + '.json.damaged-1700000000000', text: 'x' }], model: M, revision: null, budget: 16 });
run({ name: 'context is a directory', files: [{ name: H + '.context', kind: 'dir' }], model: M, revision: null, budget: 16 });

// Seeded cases.
const r = rng(29_3);
for (let i = 0; i < 600; i++) {
  const model = pick(r, MODELS);
  const h = hash(model);
  const revision = pick(r, REVISIONS);
  const budget = pick(r, BUDGETS);
  // The identity the files were written under: mostly the live one, sometimes another.
  const wroteRev = r() < 0.75 ? revision : pick(r, REVISIONS);
  const wroteBudget = r() < 0.75 ? budget : pick(r, BUDGETS);
  const files = [];
  let atString = false;
  if (r() < 0.8) {
    const made = pick(r, payloads(model))(wroteRev, wroteBudget);
    if (made && typeof made === 'object') { atString = true; files.push({ name: h + '.json', text: made.text }); }
    else files.push({ name: h + '.json', text: made });
  }
  if (r() < 0.5) files.push({ name: h + '.context', text: pick(r, contexts())(wroteRev, wroteBudget) });
  if (r() < 0.15) files.push({ name: h + '.json.damaged-' + (1700000000000 + i), text: 'damaged' });
  if (r() < 0.2) files.push({ name: hash(model + '-neighbour') + '.json', text: JSON.stringify({ model: model + '-neighbour', revision: null, budgetGib: 16, at: 1 }) });
  run({ name: `seeded ${i}`, files, model, revision, budget, atString });
}

// new Date(x).toISOString() for the values a fence can hold.
const DATES = [0, -0, 1, -1, 1.9, -1.9, 0.5, -0.5, 1700000000000, 951782400000, 951868799999, 253402300799999,
  253402300800000, -62167219200000, -62167219200001, -62198755200000, 8.64e15, -8.64e15, 8640000000000001,
  -8640000000000001, 1e300, 4102444800000.25, -377705116800000, 2e15];
const dates = DATES.map((x) => {
  try { return { ms: x, iso: new Date(x).toISOString() }; } catch { return { ms: x, iso: null }; }
});

const sha = crypto.createHash('sha256').update(fs.readFileSync(SOURCE)).digest('hex');
fs.rmSync(tmp, { recursive: true, force: true });
fs.writeFileSync(out, JSON.stringify({ version: 1, source: { 'server/budget-watch-pending.cjs': sha }, cases, dates }, null, 1) + '\n');
