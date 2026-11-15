'use strict';
// Test-only Node oracle for the front's routed MCP tool call (council p26, mcp_route.rs). For every call it runs
// core's REAL executor (server/mcp-wiring.cjs createMcpWiring -> executeMcpToolCall(name, args, signal, serverId),
// or executeOperatorToolCall for a fixed caller, with core's real tool-result-reduce.cjs, tool-rate-limit.cjs and
// mcp.cjs resultToText) at the checkout given, over a fixed discovery snapshot, with a scripted MCP transport
// that answers every tool with a text naming the tool and the server it reached. It records, per call: what
// was asked (name, serverId, operator, editTarget), the Nextcloud pass-through core's own mcpAuthHeaders gives
// for that scope, the transport rounds (address, tool), the text answered or the publicMessage thrown, and
// core's routing and reducer log lines. Synthetic data only; nothing is contacted.
//
//   node bins/noevia-server/tests/mcp-route-oracle.cjs <core-checkout> <out.json>
//
// Deterministic (Date.now is fixed). tests/mcp_route_oracle.rs replays it through mcp_route::run. The sha256
// of every core file it loads is in the fixture.
process.env.TZ = 'UTC';
console.warn = () => {};
console.log = () => {};
const fs = require('node:fs');
const crypto = require('node:crypto');
const path = require('node:path');
const { AsyncLocalStorage } = require('node:async_hooks');

const [core, out] = process.argv.slice(2);
if (!core || !out) throw new Error('Usage: node mcp-route-oracle.cjs <core-checkout> <out.json>');
const SOURCES = ['mcp-wiring.cjs', 'mcp.cjs', 'tool-rate-limit.cjs', 'tool-result-reduce.cjs', 'mcp-internal.cjs'];
const req = (m) => require(path.join(path.resolve(core), 'server', m));
const { createMcpWiring, createCredentialOriginCheck } = req('mcp-wiring.cjs');
const { resultToText } = req('mcp.cjs');
const { createToolRateLimit } = req('tool-rate-limit.cjs');
const { reduceToolResult } = req('tool-result-reduce.cjs');
const internal = req('mcp-internal.cjs');

const clock = { now: 1_800_000_000_000 };
Date.now = () => clock.now;

const CAP = 8000;
const OPERATOR = [
  { id: 'alpha', url: 'http://alpha.lan:9/mcp', auth: 'none' },
  { id: 'search', url: 'http://search.lan:9/mcp', auth: 'bearer', tokenEnv: 'SEARCH_TOKEN' },
  { id: 'second', url: 'http://second.lan:9/mcp', auth: 'none' },
  { id: 'nextcloud', url: 'http://nc.lan:8000/mcp', auth: 'nextcloud' },
  { id: 'dup', url: 'http://dup.lan:9/mcp', auth: 'none' },
];
const DIRECTORY = [
  { id: 'dir-x', url: 'https://x.example.test/mcp', auth: 'directory', directory: true, title: 'QA X', addedBy: 'admin-1' },
  // An operator id a directory entry also took: core's id map keeps the later one.
  { id: 'dup', url: 'https://dup.example.test/mcp', auth: 'none', directory: true, title: 'QA Dup', addedBy: 'admin-1' },
];
const SHARED_HEADERS = { 'dir-x': { 'X-Api-Key': 'qa-shared-key' } };
const ENV = { SEARCH_TOKEN: 'qa-search-token' };
const NC_ORIGINS = ['https://cloud.example.test'];
const STORAGE = { 'user-nc': { kind: 'nextcloud', baseUrl: 'https://cloud.example.test/', username: 'qa-user', secret: 'qa-app-pass' } };

// A listing of near-identical rows: long enough that core's reducer hoists the keys.
const ROWS = JSON.stringify(Array.from({ length: 260 }, (_, i) => ({ id: `qa-${i}`, title: `QA note ${i}`, category: 'qa', modified: 1_700_000_000 + i, favorite: i % 3 === 0 })));
const PLAIN_LONG = 'qa é 😀 '.repeat(1400);
/** What a tool answers, by `server/name` (default: "<name> from <server>"). */
const RESULTS = {
  'alpha/big_rows': { content: [{ type: 'text', text: ROWS }] },
  'alpha/big_plain': { content: [{ type: 'text', text: PLAIN_LONG }] },
  'alpha/empty': { content: [] },
  'search/tool_error': { isError: true, content: [{ type: 'text', text: 'bad qa input' }] },
};

/** Offers in snapshot order: [name, server]. Duplicates and order matter (core's Map keeps first position, last entry). */
const SNAPSHOTS = {
  mixed: [
    ['tavily_search', 'search'], ['tavily_search', 'dir-x'],
    ['tavily_extract', 'search'],
    ['twice', 'alpha'], ['twice', 'second'],
    ['dironly', 'dir-x'],
    ['d', 'dup'],
    ['ghost', 'unconfigured'],
    ['big_rows', 'alpha'], ['big_plain', 'alpha'], ['empty', 'alpha'], ['tool_error', 'search'],
    ['nc_list', 'nextcloud'],
    ['repeat', 'alpha'], ['repeat', 'alpha'],
    ['order', 'second'], ['order', 'alpha'], ['order', 'second'],
    ['three', 'alpha'], ['three', 'search'], ['three', 'dir-x'],
    ['op_and_dir', 'alpha'], ['op_and_dir', 'dir-x'], ['op_and_dir', 'dup'],
  ],
  empty: [],
  single: [['twice', 'second'], ['tavily_search', 'dir-x']],
};
const NAMES = ['tavily_search', 'tavily_extract', 'twice', 'dironly', 'd', 'ghost', 'big_rows', 'big_plain', 'empty', 'tool_error', 'nc_list', 'repeat', 'order', 'three', 'op_and_dir', 'missing'];
const SERVER_IDS = [undefined, null, 'alpha', 'search', 'second', 'dir-x', 'dup', 'nextcloud', 'unconfigured', ''];

function snapshotOf(offers) {
  const all = [...OPERATOR, ...DIRECTORY];
  const servers = all.map((s) => ({ id: s.id, url: s.url, auth: s.auth, error: null, discoveredAt: 1, toolCount: offers.filter(([, id]) => id === s.id).length }));
  return {
    version: 1, incarnation: 'oracle', generation: 1, enabled: true, error: null, discoveredAt: 1, failedAt: 0, remoteFailStreak: 0, servers, boxes: [],
    offers: offers.map(([name, server]) => ({ name, server, readOnly: true, tool: { type: 'function', function: { name, description: name, parameters: { type: 'object', properties: {}, required: [] } } } })),
  };
}

function callsFor() {
  const calls = [];
  for (const name of NAMES) {
    for (const serverId of SERVER_IDS) calls.push({ name, serverId, operator: false });
    calls.push({ name, serverId: undefined, operator: true });
  }
  // An approval for a project file edit is never sent to these servers, wherever routing points.
  for (const name of ['twice', 'nc_list', 'dironly', 'ghost']) calls.push({ name, serverId: undefined, operator: false, editTarget: 'digest-1' });
  calls.push({ name: 'nc_list', serverId: 'nextcloud', operator: false, editTarget: 'digest-1' });
  return calls;
}

async function run(snapName) {
  const scope = new AsyncLocalStorage();
  const logs = [];
  let rounds = [];
  const byUrl = new Map([...OPERATOR, ...DIRECTORY].map((s) => [s.url, s.id]));
  const mcp = {
    resultToText,
    async connect(url, headers) { rounds.push({ url, headers: { ...(headers || {}) } }); return { session: { id: 'qa-session' } }; },
    async callTool(url, session, name) {
      const round = rounds[rounds.length - 1];
      round.name = name;
      const server = byUrl.get(url);
      const scripted = RESULTS[`${server}/${name}`];
      return JSON.parse(JSON.stringify(scripted || { content: [{ type: 'text', text: `${name} from ${server}` }] }));
    },
    async disconnect() { return true; },
  };
  const offers = SNAPSHOTS[snapName];
  const wiring = createMcpWiring({
    servers: OPERATOR.map((s) => ({ ...s })),
    mcp,
    discovery: { discover: async () => snapshotOf(offers) },
    directoryMcp: { asServers: () => DIRECTORY.map((s) => ({ ...s })), boxFor: () => null, headersFor: (id) => SHARED_HEADERS[id] || {}, signal: () => 'static' },
    mcpOAuth: { connected: () => true, tokenFor: async () => null, async session() { throw new Error('oracle: no sign-in server'); }, async reject() { return true; } },
    mcpKeys: { hasKey: () => true, async headers() { throw new Error('oracle: no key server'); } },
    directoryUrlAllowed: async () => true,
    credentialOriginAllowed: createCredentialOriginCheck(NC_ORIGINS),
    scope,
    storageFor: (userId) => STORAGE[userId] || { kind: 'local', baseUrl: '', username: '' },
    isWriteTool: () => false,
    internal,
    internalKey: Buffer.from('oracle-internal-key-0123456789abcdef'),
    reduceToolResult,
    resultCap: CAP,
    env: ENV,
    logger: { log(m) { logs.push(String(m)); }, warn(m) { logs.push(String(m)); } },
    toolRateLimit: createToolRateLimit(),
    directoryCheckMs: 0,
  });
  await wiring.discoverMcpTools(true);
  const recorded = [];
  for (const call of callsFor()) {
    rounds = [];
    logs.length = 0;
    const store = {
      workspace: { userId: 'user-nc' },
      authn: { user: { id: 'user-nc' } },
      internalCallProject: null,
      internalEditTarget: typeof call.editTarget === 'string' ? call.editTarget : null,
    };
    const args = { q: 'qa' };
    const nextcloud = scope.run(store, () => wiring.mcpAuthHeaders());
    let text = null;
    let thrown = null;
    try {
      text = await scope.run(store, () => (call.operator
        ? wiring.executeOperatorToolCall(call.name, args, undefined)
        : wiring.executeMcpToolCall(call.name, args, undefined, call.serverId)));
    } catch (err) {
      if (!err || typeof err.publicMessage !== 'string') throw err;
      thrown = err.publicMessage;
    }
    recorded.push({
      request: {
        name: call.name, ...(call.serverId === undefined ? {} : { serverId: call.serverId }), operator: call.operator,
        arguments: args, user: 'user-nc', workspaceUser: 'user-nc', project: null,
        editTarget: typeof call.editTarget === 'string' ? call.editTarget : null, write: false,
      },
      nextcloud: nextcloud || null,
      rounds: rounds.map((r) => ({ url: r.url, name: r.name ?? null, headers: r.headers })),
      text, thrown, logs: [...logs],
    });
  }
  return { name: snapName, offers, calls: recorded };
}

(async () => {
  const scenarios = [];
  for (const name of Object.keys(SNAPSHOTS)) scenarios.push(await run(name));
  const sha = (f) => crypto.createHash('sha256').update(fs.readFileSync(path.join(path.resolve(core), 'server', f))).digest('hex');
  const fixture = {
    version: 1,
    generator: 'noevia-rs bins/noevia-server/tests/mcp-route-oracle.cjs (from noevia-core server/mcp-wiring.cjs executeMcpToolCall / executeOperatorToolCall)',
    sources: Object.fromEntries(SOURCES.map((f) => [`server/${f}`, sha(f)])),
    coreRef: process.env.NOEVIA_CORE_REF || null,
    resultCap: CAP,
    servers: [...OPERATOR, ...DIRECTORY], sharedHeaders: SHARED_HEADERS, env: ENV, results: RESULTS,
    scenarios,
  };
  fs.writeFileSync(out, JSON.stringify(fixture, null, 1) + '\n');
})().catch((err) => { process.stderr.write(`${err.stack || err}\n`); process.exit(1); });
