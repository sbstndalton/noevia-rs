'use strict';
// Test-only Node oracle for the front's load decision (council p32-1, noevia#2912 "over_budget itself has no Node
// comparison"; src/model_maint/load_refusal.rs `over_budget`). It runs core's REAL llamacpp-manager.cjs source for
// `sizeKnobProblem`, `footprint` (with its `footprints` cache), `quarantined`/`quarantine`/`quarantineRefusal` and
// `overBudget`, cut out of the file at the checkout given and evaluated in a fresh context, over scripted facts:
// `presets` (null, a `get` that throws, or a profile), `autoconfig.modelsPath`, `inferenceBudget.budgetGib()`,
// `readModel` (resolves, rejects, answers `{error}`), `estimateFootprint` (an estimate, a throw with or without
// `code: 'autoconfig_impl'`) and `Date.now()`. `budgetWatchDir` is null (the fence half has its own oracle,
// load-refusal-oracle.cjs). Each case is a sequence of steps sharing one manager state (quarantine and footprint
// cache), so cache ages, revisions, the 64 caps and quarantine release are all recorded.
// Synthetic data only; nothing is contacted.
//
//   node bins/noevia-server/tests/over-budget-oracle.cjs <core-checkout> <out.json>
//
// Deterministic (seeded generator, fixed list). tests/over_budget_oracle.rs replays it through
// load_refusal::over_budget. The sha256 of the core file is in the fixture; the cut fails loudly if the functions
// moved.
process.env.TZ = 'UTC';
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const crypto = require('node:crypto');

const [core, out] = process.argv.slice(2);
if (!core || !out) throw new Error('Usage: node over-budget-oracle.cjs <core-checkout> <out.json>');
const SOURCE = path.join(path.resolve(core), 'server', 'llamacpp-manager.cjs');
const text = fs.readFileSync(SOURCE, 'utf8');
const { pendingRefusal } = require(path.join(path.resolve(core), 'server', 'budget-watch-pending.cjs'));

// The cut: from `function sizeKnobProblem(` to the closing brace of `async function overBudget(`.
function cut(src) {
  const start = src.indexOf('  function sizeKnobProblem(options) {');
  const head = src.indexOf('  async function overBudget(model) {');
  if (start < 0 || head < 0 || head < start) throw new Error('llamacpp-manager.cjs: sizeKnobProblem/overBudget not found');
  for (const name of ['const footprints = new Map()', 'async function footprint(model)', 'const quarantined = new Map()',
    'function quarantine(model, budgetGib)', 'function quarantineRefusal(model, budgetGib)']) {
    const at = src.indexOf(name, start);
    if (at < 0 || at > head) throw new Error(`llamacpp-manager.cjs: ${name} not between the cut markers`);
  }
  let depth = 0, i = src.indexOf('{', head);
  for (; i < src.length; i++) {
    if (src[i] === '{') depth++;
    else if (src[i] === '}' && --depth === 0) break;
  }
  if (depth !== 0) throw new Error('llamacpp-manager.cjs: overBudget has no closing brace');
  return src.slice(start, i + 1);
}
const BODY = cut(text);

const REV_A = 'a'.repeat(64);
const REV_B = '0123456789abcdef'.repeat(4);
const MODELS = ['qa-model', 'qa-other', 'qa-modèle-ü'];
const T0 = 1700000000000;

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

// Knob values as models.ini gives them (strings). Fractions of ctx are avoided: `toLocaleString` of a fraction
// is a named difference, unit-tested in the port.
const KNOBS = ['8192', '4096', '0', ' 2048 ', '+512', '-1', 'abc', '1e3', '', '9007199254740993', '12.5', '0x10'];
const KNOB_KEYS = ['ctx-size', 'c', 'ubatch-size', 'batch-size'];
// Budgets as `inferenceBudget.budgetGib()` answers them; the replay gets `Number(x)` as text.
const BUDGETS = [16, 8, 24.5, 12, 0, -1, null, undefined, '12', 'abc', 3.75];
function estimate(r) {
  const total = pick(r, [10.5, 7.25, 16, 16.01, 30, 2, 24.5, Infinity, NaN, null, '9', 8]);
  const ctx = pick(r, [8192, 4096, 131072, 0, 1000000, null, undefined]);
  const est = { totalGib: total, modelGib: 7.25, kvGib: 2.5, ctx, cacheRamGib: 0.5, extraGib: 0.25,
    cacheRamUnbounded: r() < 0.12 };
  if (ctx === undefined) delete est.ctx;
  return est;
}
// What `estimateFootprint` does in a step: an estimate, a falsy answer, or a throw.
function estimator(r) {
  const x = r();
  if (x < 0.62) return { kind: 'value', value: estimate(r) };
  if (x < 0.7) return { kind: 'value', value: pick(r, [null, 0, '', false]) };
  if (x < 0.85) return { kind: 'impl', message: pick(r, ['Footprint estimate is unavailable.', 'the estimator refused (qa)']) };
  return { kind: 'other', message: 'qa other failure' };
}
function profile(r) {
  const x = r();
  if (x < 0.1) return { kind: 'none' };
  if (x < 0.18) return { kind: 'throws' };
  const section = () => {
    const o = {};
    for (const k of KNOB_KEYS) if (r() < 0.3) o[k] = pick(r, KNOBS);
    if (r() < 0.5) o['cache-ram'] = pick(r, ['0', '2048', '-1']);
    if (r() < 0.3) o.temp = '0.7';
    return o;
  };
  return { kind: 'profile', revision: pick(r, [REV_A, REV_A, REV_B, null]), defaults: section(), options: section() };
}

// Runs one case: a fresh copy of core's functions over a scripted world, then each step in order.
async function run(steps) {
  const world = { presets: null, modelsPath: '/models', budget: 16, read: 'ok', est: { kind: 'value', value: null }, now: T0, estimateOptions: [] };
  const ctx = {
    console,
    world,
    require: (name) => {
      if (name === './budget-watch-pending.cjs') return { pendingRefusal };
      if (name === './llamacpp-autoconfig.cjs') return {
        estimateFootprint: (args) => {
          world.estimateOptions.push(JSON.stringify(args.options));
          const e = world.est;
          if (e.kind === 'impl') throw Object.assign(new Error(e.message), { code: 'autoconfig_impl' });
          if (e.kind === 'other') throw new Error(e.message);
          return e.value && typeof e.value === 'object' ? { ...e.value } : e.value;
        },
      };
      throw new Error(`unexpected require ${name}`);
    },
  };
  vm.createContext(ctx);
  const manager = vm.runInContext(`(function () {
    const RealDate = Date;
    // Date.now() is the world's clock; new Date(x) is the real one.
    Date = class extends RealDate { static now() { return world.now; } };
    const budgetWatchDir = null;
    const inferenceBudget = { budgetGib: () => world.budget };
    const autoconfig = { get modelsPath() { return world.modelsPath; } };
    let presets = null;
    const setPresets = (p) => { presets = p; };
    async function readModel(model) {
      if (world.read === 'reject') throw new Error('unreadable');
      if (world.read === 'error') return { error: 'unreadable' };
      return { meta: {}, modelFile: { size: 1 }, mmproj: null };
    }
    ${BODY}
    return { overBudget, quarantine, setPresets, sizes: () => ({ footprints: footprints.size, quarantined: quarantined.size }) };
  })()`, ctx, { filename: 'llamacpp-manager.cjs (cut)' });
  const answers = [];
  for (const step of steps) {
    world.now = step.now;
    world.budget = step.budget;
    world.modelsPath = step.mount ? '/models' : '';
    world.read = step.read;
    world.est = step.est;
    world.estimateOptions = [];
    const p = step.profile;
    manager.setPresets(p.kind === 'none' ? null : {
      get: () => {
        if (p.kind === 'throws') throw new Error('preset state unavailable (qa)');
        return { revision: p.revision, defaults: { ...p.defaults }, options: { ...p.options } };
      },
    });
    if (step.op === 'quarantine') {
      manager.quarantine(step.model, step.budget);
      answers.push({ op: 'quarantine', sizes: manager.sizes() });
      continue;
    }
    let answer;
    try {
      const v = await manager.overBudget(step.model);
      answer = { value: v === null ? null : JSON.stringify(v.body) };
    } catch (e) {
      answer = { threw: e?.name || 'Error' };
    }
    answers.push({ op: 'decide', ...answer, estimateOptions: world.estimateOptions, sizes: manager.sizes() });
  }
  return answers;
}

// A step as the fixture writes it: the budget is `Number(x)` as text (NaN has no JSON form).
function step(r, prev, op) {
  const reuse = prev && r() < 0.6;
  const s = {
    op,
    model: reuse && r() < 0.8 ? prev.model : pick(r, MODELS),
    now: (prev ? prev.now : T0) + pick(r, [0, 1, 1000, 59999, 60000, 60001, 3600000]),
    budget: reuse && r() < 0.7 ? prev.budget : pick(r, BUDGETS),
    mount: r() < 0.85,
    read: pick(r, ['ok', 'ok', 'ok', 'reject', 'error']),
    est: reuse && r() < 0.5 ? prev.est : estimator(r),
    profile: reuse && r() < 0.6 ? prev.profile : profile(r),
  };
  return s;
}

function hand() {
  const p = { kind: 'profile', revision: REV_A, defaults: { 'ctx-size': '8192' }, options: {} };
  const s = (o) => ({ op: 'decide', model: 'qa-model', now: T0, budget: 16, mount: true, read: 'ok',
    est: { kind: 'value', value: { totalGib: 30, modelGib: 7.25, kvGib: 2.5, ctx: 8192, cacheRamGib: 0.5, extraGib: 0.25, cacheRamUnbounded: false } },
    profile: p, ...o });
  return [
    { name: 'over', steps: [s({})] },
    { name: 'fits', steps: [s({ est: { kind: 'value', value: { totalGib: 16, ctx: 8192 } } })] },
    { name: 'cache-hit-then-expiry', steps: [s({}), s({ now: T0 + 59999, est: { kind: 'value', value: null } }), s({ now: T0 + 60000, est: { kind: 'value', value: null } })] },
    { name: 'cache-by-revision', steps: [s({}), s({ profile: { ...p, revision: REV_B }, est: { kind: 'value', value: null } })] },
    { name: 'quarantine-hold-release', steps: [s({ op: 'quarantine' }), s({ now: T0 + 5 }), s({ budget: 8 }), s({})] },
    { name: 'quarantine-revision-null', steps: [s({ op: 'quarantine', profile: { kind: 'none' } }), s({ profile: { kind: 'none' } })] },
    { name: 'quarantine-nan', steps: [s({ op: 'quarantine', budget: 'abc' }), s({ budget: 'abc' })] },
    { name: 'knob-before-budget', steps: [s({ budget: 0, profile: { ...p, options: { 'batch-size': '0' } } })] },
    { name: 'preset-throws', steps: [s({ profile: { kind: 'throws' } }), s({ profile: { kind: 'throws' }, budget: 0 })] },
    { name: 'impl-fault', steps: [s({ est: { kind: 'impl', message: 'Footprint estimate is unavailable.' } })] },
    { name: 'other-fault-not-cached', steps: [s({ est: { kind: 'other', message: 'x' } }), s({})] },
    { name: 'unreadable-cached', steps: [s({ read: 'reject' }), s({}), s({ read: 'error', model: 'qa-other' }), s({ model: 'qa-other' })] },
    { name: 'no-mount', steps: [s({ mount: false })] },
    { name: 'unbounded', steps: [s({ est: { kind: 'value', value: { totalGib: 3, cacheRamUnbounded: true, ctx: 8192 } } })] },
    { name: 'infinite-ctx-null', steps: [s({ est: { kind: 'value', value: { totalGib: Infinity, ctx: null } } })] },
    { name: 'over-ctx-null-throws', steps: [s({ est: { kind: 'value', value: { totalGib: 30, ctx: null } } })] },
    { name: 'footprint-cap', steps: Array.from({ length: 66 }, (_, i) => s({ model: `qa-m${i % 65}`, now: T0 + i })) },
    { name: 'quarantine-cap', steps: Array.from({ length: 66 }, (_, i) => s({ op: 'quarantine', model: `qa-q${i}` })).concat([s({ model: 'qa-q0' }), s({ model: 'qa-q65' })]) },
  ];
}

(async () => {
  const r = rng(0x5eed32);
  const cases = hand();
  for (let n = 0; n < 400; n++) {
    const steps = [];
    let prev = null;
    const count = 1 + Math.floor(r() * 6);
    for (let k = 0; k < count; k++) {
      prev = step(r, prev, r() < 0.15 ? 'quarantine' : 'decide');
      steps.push(prev);
    }
    cases.push({ name: `seeded-${n}`, steps });
  }
  for (const c of cases) {
    c.answers = await run(c.steps);
    for (const s of c.steps) {
      s.budgetNumber = String(Number(s.budget));
      // The estimate as JSON text (Infinity/NaN have none): the replay parses the same text Node stringified.
      s.est = s.est.kind === 'value' ? { kind: 'value', text: s.est.value === undefined ? 'null' : JSON.stringify(s.est.value), nonFinite: s.est.value && typeof s.est.value === 'object' ? Object.keys(s.est.value).filter((k) => typeof s.est.value[k] === 'number' && !Number.isFinite(s.est.value[k])).map((k) => [k, String(s.est.value[k])]) : [] } : s.est;
      delete s.budget;
    }
  }
  const sha = crypto.createHash('sha256').update(text).digest('hex');
  fs.writeFileSync(out, `${JSON.stringify({ version: 1, source: 'server/llamacpp-manager.cjs', sha256: sha, cases }, null, 1)}\n`);
  console.log(`over-budget oracle: ${cases.length} cases, ${cases.reduce((n, c) => n + c.steps.length, 0)} steps -> ${out}`);
})().catch((e) => { console.error(e); process.exit(1); });
