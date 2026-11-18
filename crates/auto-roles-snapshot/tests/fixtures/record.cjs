'use strict';
// Records what core publishes as auto-roles-snapshot.json for every case in cases.json beside this
// file: `autoRolesState` (server/rust-auto-roles.cjs) over the case's inputs, written by
// `writeSnapshot` (server/published-snapshot.cjs) at the case's clock and interval, read back as
// bytes. A build that throws writes nothing; its error is recorded instead. Also records
// `intervalFrom(value, 15000)` for every `intervals` value (null: undefined).
//
//   node record.cjs <noevia-core checkout> [<its commit, when it has no .git>] > recorded.json
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { execFileSync } = require('node:child_process');

const core = path.resolve(process.argv[2]);
const sources = ['server/rust-auto-roles.cjs', 'server/published-snapshot.cjs'];
const roles = require(path.join(core, sources[0]));
const { writeSnapshot, intervalFrom } = require(path.join(core, sources[1]));
const { cases, intervals } = JSON.parse(fs.readFileSync(path.join(__dirname, 'cases.json'), 'utf8'));

// `{ value }` returns it (no key: undefined); `{ throws: code }` throws an Error with that code (null: none).
const reader = (input) => () => {
  if (input && 'throws' in input) throw Object.assign(new Error('synthetic'), input.throws === null ? {} : { code: input.throws });
  return input?.value;
};
const errorName = (err) => (err instanceof TypeError ? 'TypeError' : err?.code ?? 'Error');

async function main() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'qa-auto-roles-oracle-'));
  const out = [];
  try {
    for (const c of cases) {
      const file = path.join(dir, `${out.length}.json`);
      const servedCatalogue = async () => reader(c.catalogue)();
      try {
        const state = await roles.autoRolesState({ servedCatalogue, remoteRoles: reader(c.remoteRoles), machineModels: reader(c.machineModels) });
        writeSnapshot(file, roles.KIND, c.everyMs ?? 15000, state, c.now ?? 1763000000000);
        out.push({ name: c.name, body: fs.readFileSync(file, 'utf8') });
      } catch (err) {
        out.push({ name: c.name, error: errorName(err) });
      }
    }
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
  let coreSha = process.argv[3] ?? null;
  if (!coreSha) try { coreSha = execFileSync('git', ['-C', core, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim(); } catch { /* not a git checkout here */ }
  const sha256 = Object.fromEntries(sources.map((s) => [s, crypto.createHash('sha256').update(fs.readFileSync(path.join(core, s))).digest('hex')]));
  const recorded = {
    coreSha,
    sha256,
    node: process.version,
    snapshotFile: roles.SNAPSHOT_FILE,
    kind: roles.KIND,
    intervals: intervals.map((v) => intervalFrom(v === null ? undefined : v, 15000)),
    cases: out,
  };
  process.stdout.write(`${JSON.stringify(recorded, null, 1)}\n`);
}

main().catch((err) => { console.error(err); process.exit(1); });
