// Oracle: Node's decision-settings.cjs describe(), backend() and sensitivityBackend() over synthetic
// settings rows, deployment environments and machine assignments, for noevia-rs tests/decision_state.rs
// (port queue 10). Keys are synthetic. A backend is recorded as its effective base URL, model, wording
// and health headers; nothing else of it is observable without a request.
// node decision-state-oracle.cjs <noevia-core checkout> decision-state-oracle.json
const path = require('node:path'), fs = require('node:fs');
const core = process.argv[2];
const { createDecisionSettings } = require(path.join(core, 'server/decision-settings.cjs'));
const K1 = 'synthetic-key-AAAA', K2 = 'synthetic-key-BBBB', K3 = 'synthetic-key-CCCC';
const kev = 'kev-0.8b';
const row = (o) => JSON.stringify(o);
const L = 'http://10.1.0.5:8040', M = 'http://10.1.0.9';
const cases = [
  { name: 'unset', env: {} },
  { name: 'deployment laya', env: { COWORK_DECISION_URL: L } },
  { name: 'deployment kev with key', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: K1 } },
  { name: 'deployment laya ignores key', env: { COWORK_DECISION_URL: L, COWORK_DECISION_API_KEY: K1 } },
  { name: 'deployment kev invalid key', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: 'has space' } },
  { name: 'deployment kev padded key', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: ' Kev-0.8B ', COWORK_DECISION_API_KEY: ` ${K1} ` } },
  { name: 'deployment unknown model', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: 'custom-model-x' } },
  { name: 'deployment long model', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: 'm'.repeat(70) } },
  { name: 'deployment public url', env: { COWORK_DECISION_URL: 'http://8.8.8.8:8040' } },
  { name: 'deployment url with path', env: { COWORK_DECISION_URL: `${L}/v1` } },
  { name: 'deployment link-local', env: { COWORK_DECISION_URL: 'http://169.254.1.2:8040', COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: K1 } },
  { name: 'admin row other host', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: K1 }, saved: row({ url: 'http://10.1.0.7:8040', timeoutMs: 900 }) },
  { name: 'admin row same host other port', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: K1 }, saved: row({ url: 'http://10.1.0.5:9000', timeoutMs: 900 }) },
  { name: 'admin row chosen model', env: { COWORK_DECISION_URL: L, COWORK_DECISION_API_KEY: K1 }, saved: row({ url: L, timeoutMs: 900, model: kev }) },
  { name: 'admin row chosen laya over env kev', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: K1 }, saved: row({ url: L, timeoutMs: 900, model: 'laya' }) },
  { name: 'admin row unknown chosen', env: { COWORK_DECISION_URL: L }, saved: row({ url: L, timeoutMs: 900, model: 'zzz' }) },
  { name: 'admin row refused url', env: { COWORK_DECISION_URL: L }, saved: row({ url: 'http://8.8.8.8:8040', timeoutMs: 900 }) },
  { name: 'admin row empty url', env: { COWORK_DECISION_URL: L }, saved: row({ url: '', timeoutMs: 900 }) },
  { name: 'malformed row', env: { COWORK_DECISION_URL: L }, saved: '{' },
  { name: 'null row', env: { COWORK_DECISION_URL: L }, saved: 'null' },
  { name: 'number row', env: { COWORK_DECISION_URL: L }, saved: '5' },
  { name: 'array row', env: { COWORK_DECISION_URL: L }, saved: '[]' },
  { name: 'machine wins', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: K1 }, saved: row({ url: 'http://10.1.0.7:8040', timeoutMs: 900 }), decisionMachine: { address: M, port: 8040 } },
  { name: 'machine same host as env gets key', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: K1 }, decisionMachine: { address: 'http://10.1.0.5', port: 9100 } },
  { name: 'machine link-local refused', env: { COWORK_DECISION_URL: L }, decisionMachine: { address: 'http://169.254.7.7', port: 8040 } },
  { name: 'machine chosen model', env: { COWORK_DECISION_URL: L }, saved: row({ url: L, timeoutMs: 900, model: kev }), decisionMachine: { address: M, port: 8040 } },
  { name: 'sensitivity shared with machine decision', env: { COWORK_DECISION_URL: L }, decisionMachine: { address: M, port: 8040 } },
  { name: 'sensitivity own url', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: K1, COWORK_SENSITIVITY_DECISION_URL: 'http://10.1.0.20:8041' } },
  { name: 'sensitivity own url model', env: { COWORK_DECISION_URL: L, COWORK_SENSITIVITY_DECISION_URL: 'http://10.1.0.20:8041', COWORK_SENSITIVITY_DECISION_MODEL: kev } },
  { name: 'sensitivity own url own key', env: { COWORK_DECISION_URL: L, COWORK_DECISION_API_KEY: K1, COWORK_SENSITIVITY_DECISION_URL: 'http://10.1.0.20:8041', COWORK_SENSITIVITY_DECISION_MODEL: kev, COWORK_SENSITIVITY_DECISION_API_KEY: ` ${K2} ` } },
  { name: 'sensitivity same host as decision shares key', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: K1, COWORK_SENSITIVITY_DECISION_URL: 'http://10.1.0.5:8041', COWORK_SENSITIVITY_DECISION_MODEL: kev } },
  { name: 'sensitivity url refused', env: { COWORK_DECISION_URL: L, COWORK_SENSITIVITY_DECISION_URL: 'http://8.8.8.8:8041' } },
  { name: 'sensitivity link-local refused', env: { COWORK_DECISION_URL: L, COWORK_SENSITIVITY_DECISION_URL: 'http://169.254.1.2:8041' } },
  { name: 'sensitivity blank url is shared', env: { COWORK_DECISION_URL: L, COWORK_SENSITIVITY_DECISION_URL: '   ' } },
  { name: 'sensitivity machine', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: K1 }, sensitivityMachine: { address: M, port: 8041 } },
  { name: 'sensitivity machine same host as decision', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: K1 }, sensitivityMachine: { address: 'http://10.1.0.5', port: 8041 }, },
  { name: 'sensitivity machine own key', env: { COWORK_DECISION_URL: L, COWORK_DECISION_API_KEY: K1, COWORK_SENSITIVITY_DECISION_URL: 'http://10.1.0.9:8041', COWORK_SENSITIVITY_DECISION_MODEL: kev, COWORK_SENSITIVITY_DECISION_API_KEY: K3 }, sensitivityMachine: { address: M, port: 8041 } },
  { name: 'sensitivity machine link-local', env: { COWORK_DECISION_URL: L }, sensitivityMachine: { address: 'http://169.254.7.7', port: 8041 } },
  { name: 'both machines', env: { COWORK_DECISION_URL: L, COWORK_SENSITIVITY_DECISION_MODEL: kev }, decisionMachine: { address: M, port: 8040 }, sensitivityMachine: { address: 'http://10.1.0.10', port: 8041 } },
  // 2026-12-01 rename (phase 1): new profile ids, old ones still read. (The monorepo copy also records the NOEVIA_SYSTEM_ONE_API_KEY / LAYA_API_KEY cases of noevia#3096; noevia-rs has no system-one key yet, so they are not carried here.)
  { name: 'rename deployment typesafe id', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: ' TypeSafe ', COWORK_DECISION_API_KEY: K1 } },
  { name: 'rename deployment system-one id', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: 'system-one' } },
  { name: 'rename admin row new id over old env', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: K1 }, saved: row({ url: L, timeoutMs: 900, model: 'system-one' }) },
  { name: 'rename admin row old typesafe id', env: { COWORK_DECISION_URL: L, COWORK_DECISION_API_KEY: K1 }, saved: row({ url: L, timeoutMs: 900, model: 'Kev-0.8B' }) },
  // Review of #3525 (B1): a Settings save rewrites the old id to `typesafe`; the deployment's old id keeps the served model.
  { name: 'rename re-save typesafe keeps old served model', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: K1 }, saved: row({ url: L, timeoutMs: 1200, model: 'typesafe' }) },
  { name: 'rename re-save typesafe explicit served model', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: kev, COWORK_DECISION_API_KEY: K1, NOEVIA_DECISION_SERVED_MODEL: 'syn/served' }, saved: row({ url: L, timeoutMs: 1200, model: 'typesafe' }) },
  { name: 'rename re-save typesafe no served model', env: { COWORK_DECISION_URL: L, COWORK_DECISION_MODEL: 'typesafe', COWORK_DECISION_API_KEY: K1 }, saved: row({ url: L, timeoutMs: 1200, model: 'typesafe' }) },
  { name: 'rename sensitivity typesafe id', env: { COWORK_DECISION_URL: L, COWORK_SENSITIVITY_DECISION_URL: 'http://10.1.0.20:8041', COWORK_SENSITIVITY_DECISION_MODEL: 'typesafe' } },
];
const machineUrl = (m) => () => (m ? `${m.address}:${m.port}` : null);
const brief = (b) => (b ? { baseUrl: b.baseUrl, model: b.model, wording: b.wording, servedModel: b.servedModel ?? null, healthHeaders: b.healthHeaders } : null);
const out = cases.map((c) => {
  const s = createDecisionSettings({ store: { get: () => (c.saved === undefined ? null : c.saved) }, env: c.env, machineUrl: machineUrl(c.decisionMachine), sensitivityMachineUrl: machineUrl(c.sensitivityMachine) });
  return { ...c, expect: { describe: s.describe(), backend: brief(s.backend()), sensitivityBackend: brief(s.sensitivityBackend()) } };
});
fs.writeFileSync(process.argv[3], JSON.stringify(out, null, 1) + '\n');
console.log(`${out.length} cases`);
