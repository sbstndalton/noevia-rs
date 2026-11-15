'use strict';
// Test-only Node oracle for the chat brain's engine row answered by the front (chat_brain_front.rs
// `default_engine_from`, council p28-3). For every case (a process environment) it runs core's REAL code at the
// checkout given and records what core's facts bridge would send as `builder.engine`:
//
//   getProvider(DEFAULT_PROVIDER_ID)               providers.cjs createProviderRegistry over the merged view
//   { baseUrl, jsonSchemaParam, headers }          supportsJsonSchema(row) (plan-constrained-decoding.cjs),
//                                                  the text values of providerHeaders(row, {})
//
// The environment is read by index.cjs's own lines, copied here and checked verbatim against the checkout's
// index.cjs (the recorder refuses when one is missing), then evaluated over the case's env. The merged view is
// workspace.cjs loadShared + mergeProviders' shape with hostile rows around the default: a stale default row in
// the shared file, an account row carrying the default's id, a shared account row, an account `lemonade` row.
// Synthetic values only; nothing is contacted. Headers are recorded as [name, value] pairs, in order.
//
//   node bins/noevia-server/tests/chat-brain-engine-oracle.cjs <core-checkout> <out.json>
//
// tests/chat_brain_engine.rs replays it (CHAT_BRAIN_ENGINE_ORACLE_REQUIRED=1 fails when it is missing).
console.warn = () => {};
console.log = () => {};
const fs = require('node:fs');
const crypto = require('node:crypto');
const path = require('node:path');

const [core, out] = process.argv.slice(2);
if (!core || !out) throw new Error('Usage: node chat-brain-engine-oracle.cjs <core-checkout> <out.json>');
const server = path.join(path.resolve(core), 'server');
const SOURCES = ['index.cjs', 'providers.cjs', 'plan-constrained-decoding.cjs', 'sampling-recommendation.cjs', 'sampling-presets.cjs', 'workspace.cjs'];
const req = (m) => require(path.join(server, m));
const { createProviderRegistry } = req('providers.cjs');
const { supportsJsonSchema } = req('plan-constrained-decoding.cjs');

// index.cjs, verbatim (each line must be in the checkout's index.cjs).
const ENV_LINES = [
  "const INFERENCE_BASE = process.env.INFERENCE_BASE_URL || process.env.LEMONADE_BASE_URL || 'http://host.docker.internal:11434';",
  "const INFERENCE_KEY = process.env.INFERENCE_API_KEY || process.env.LEMONADE_API_KEY || '';",
  "const DEFAULT_PROVIDER_ID = process.env.DEFAULT_PROVIDER_ID || 'default';",
  "const DEFAULT_PROVIDER_LABEL = process.env.DEFAULT_PROVIDER_LABEL || 'Local inference';",
  "const MODEL_MANAGER_KIND = process.env.MODEL_MANAGER_KIND || (process.env.LEMONADE_BASE_URL ? 'lemonade' : 'none');",
  "const DEFAULT_PROVIDER_CAPABILITIES = require('./providers.cjs').engineCapabilities(MODEL_MANAGER_KIND);",
];
// The workspace store's default row (index.cjs createWorkspaceStore's second argument), as fragments.
const ROW_FRAGMENTS = [
  '{ id: DEFAULT_PROVIDER_ID, label: DEFAULT_PROVIDER_LABEL, baseUrl: INFERENCE_BASE, apiKey: INFERENCE_KEY, shared: true,',
  '...(DEFAULT_PROVIDER_CAPABILITIES ? { capabilities: DEFAULT_PROVIDER_CAPABILITIES } : {}) }',
];
// workspace.cjs, verbatim: the default row first, a stale default dropped, account rows after.
const VIEW_LINES = [
  'const filtered = rows.filter(p => p.id !== defaultProvider.id);',
  'filtered.unshift({ ...defaultProvider, shared: true });',
  'return [...loadShared(), ...privateProviders.filter(p => !p.shared && p.id !== defaultProvider.id)];',
];
const indexText = fs.readFileSync(path.join(server, 'index.cjs'), 'utf8');
const workspaceText = fs.readFileSync(path.join(server, 'workspace.cjs'), 'utf8');
for (const line of [...ENV_LINES, ...ROW_FRAGMENTS]) {
  if (!indexText.includes(line)) throw new Error(`index.cjs no longer has: ${line}`);
}
for (const line of VIEW_LINES) {
  if (!workspaceText.includes(line)) throw new Error(`workspace.cjs no longer has: ${line}`);
}
const readEnv = new Function('process', 'require', `${ENV_LINES.join('\n')}
return { DEFAULT_PROVIDER_ID, defaultProvider: ${ROW_FRAGMENTS.join(' ')} };`);

function view(defaultProvider) {
  const rows = [
    { id: defaultProvider.id, label: 'QA stale default', baseUrl: 'http://10.9.9.9:1', apiKey: 'qa-stale', capabilities: { jsonSchemaParam: true } },
    { id: 'qa-shared', label: 'QA shared', baseUrl: 'http://10.9.9.8:1', apiKey: 'qa-shared', shared: true },
  ];
  const privateProviders = [
    { id: defaultProvider.id, label: 'QA account default', baseUrl: 'http://10.9.9.7:1', apiKey: 'qa-own' },
    { id: 'qa-own-shared', baseUrl: 'http://10.9.9.6:1', shared: true },
    { id: 'lemonade', label: 'QA old name', baseUrl: 'http://10.9.9.5:1', apiKey: 'qa-old' },
  ];
  const filtered = rows.filter(p => p.id !== defaultProvider.id);
  filtered.unshift({ ...defaultProvider, shared: true });
  return [...filtered, ...privateProviders.filter(p => !p.shared && p.id !== defaultProvider.id)];
}

// `undefined` = the variable is unset.
const AXES = {
  INFERENCE_BASE_URL: [undefined, '', 'http://10.0.0.5:8080', 'https://api.openai.com/v1', 'https://api.openai.com/v1?x=1',
    'not a url', ' http://10.0.0.7 '],
  LEMONADE_BASE_URL: [undefined, '', 'http://10.0.0.6:8000/api'],
  INFERENCE_API_KEY: [undefined, '', 'qa-key', 'local', 'LOCAL', ' qa spaced ü '],
  LEMONADE_API_KEY: [undefined, 'qa-lemon'],
  MODEL_MANAGER_KIND: [undefined, '', 'llamacpp', 'LlamaCpp', 'lemonade', 'none', ' llamacpp'],
  DEFAULT_PROVIDER_ID: [undefined, '', 'qa-local', 'lemonade'],
};
const names = Object.keys(AXES);
const cases = [];
(function walk(i, env) {
  if (i === names.length) {
    const { DEFAULT_PROVIDER_ID, defaultProvider } = readEnv({ env }, (m) => req(m));
    const { getProvider, providerHeaders } = createProviderRegistry({ PROVIDERS: view(defaultProvider), DEFAULT_PROVIDER_ID });
    const row = getProvider(DEFAULT_PROVIDER_ID);
    // rust-chat-brain-facts.cjs builderFacts' `engine` (council p25-1 core branch), headers as pairs.
    const engine = row && typeof row === 'object' ? {
      baseUrl: typeof row.baseUrl === 'string' ? row.baseUrl : null,
      jsonSchemaParam: supportsJsonSchema(row) === true,
      headers: Object.entries(providerHeaders(row, {}) || {}).filter(([, v]) => typeof v === 'string'),
    } : null;
    cases.push({ env: { ...env }, engine });
    return;
  }
  for (const value of AXES[names[i]]) {
    const next = { ...env };
    if (value !== undefined) next[names[i]] = value;
    walk(i + 1, next);
  }
})(0, {});

const sha = Object.fromEntries(SOURCES.map((f) => [f, crypto.createHash('sha256').update(fs.readFileSync(path.join(server, f))).digest('hex')]));
fs.writeFileSync(out, `${JSON.stringify({ version: 1, sources: sha, cases })}\n`);
process.stderr.write(`chat-brain-engine oracle: ${cases.length} cases\n`);
