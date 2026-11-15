'use strict';
// Test-only Node oracle for the front's Nextcloud MCP pass-through (mcp_nextcloud.rs). It runs core's REAL
// code at the checkout given: mcp-wiring.cjs parseNextcloudOrigins and createCredentialOriginCheck over a
// matrix of operator lists and addresses, and createMcpWiring(...).mcpAuthHeaders() over a matrix of request
// scopes and storage connections (storageFor scripted, as index.cjs wires authService.getStorage(userId, true)),
// recording what each answered: the parsed list, the origin verdict, the headers or null, a throw, and the
// warnings core logged. Synthetic data only; nothing is contacted.
//
//   node bins/noevia-server/tests/mcp-nextcloud-oracle.cjs <core-checkout> <out.json>
//
// tests/mcp_nextcloud_oracle.rs replays the output through mcp_nextcloud::{Origins, decide}. The sha256 of
// every core file it loads is in the fixture.
process.env.TZ = 'UTC';
console.warn = () => {};
console.log = () => {};
const fs = require('node:fs');
const crypto = require('node:crypto');
const path = require('node:path');
const { AsyncLocalStorage } = require('node:async_hooks');

const [core, out] = process.argv.slice(2);
if (!core || !out) throw new Error('Usage: node mcp-nextcloud-oracle.cjs <core-checkout> <out.json>');
const SOURCES = ['mcp-wiring.cjs', 'tool-rate-limit.cjs'];
const req = (m) => require(path.join(path.resolve(core), 'server', m));
const wiringExports = req('mcp-wiring.cjs');
const { createMcpWiring, createCredentialOriginCheck, parseNextcloudOrigins } = wiringExports;

// ── The operator's list and the origin check ────────────────────────────────────────────────────────
const LISTS = [
  '',
  ' ',
  ',',
  'https://cloud.example.test',
  'https://cloud.example.test/',
  'https://cloud.example.test///',
  ' https://cloud.example.test , http://nc.lan:8080/ ',
  'https://cloud.example.test,,http://nc.lan:8080',
  '﻿https://cloud.example.test﻿',
  ' https://cloud.example.test　',
  ' https://cloud.example.test ',
  '\thttps://cloud.example.test\n',
  'https://cloud.example.test/ /',
  'https://CLOUD.example.test',
  'https://cloud.example.test:443',
  'http://nc.lan:80',
  'http://nc.lan',
  'http://[::1]:8080',
  'http://127.0.0.1:8080',
  'https://xn--bcher-kva.example',
  'https://bücher.example',
  'https://cloud.example.test/remote.php/dav',
  // noevia#2904 item 2: listed non-http origins, against blob: addresses wrapping them.
  'ws://cloud.example.test, https://cloud.example.test',
  'ftp://cloud.example.test',
  'wss://cloud.example.test:8443',
];
const URLS = [
  '',
  'not a url',
  '/relative/path',
  'https://cloud.example.test',
  'https://cloud.example.test/',
  'https://cloud.example.test/remote.php/dav/files/qa',
  'https://CLOUD.Example.TEST/x',
  'https://cloud.example.test:443/x',
  'https://cloud.example.test:8443/x',
  'https://qa:pw@cloud.example.test/x',
  'https://cloud.example.test./x',
  'http://cloud.example.test/x',
  'https://cloud.example.test.evil.test/',
  'https://evil.test/?https://cloud.example.test',
  'https://evil.test/#https://cloud.example.test',
  'http://nc.lan:8080/remote.php/dav',
  'http://nc.lan/',
  'http://nc.lan:80/',
  'http://nc.lan:8081/',
  'http://[::1]:8080/',
  'http://[0:0:0:0:0:0:0:1]:8080/',
  'http://127.0.0.1:8080/',
  'http://2130706433:8080/',
  'https://bücher.example/',
  'https://xn--bcher-kva.example/',
  '  https://cloud.example.test/  ',
  'https:cloud.example.test/x',
  'https:/cloud.example.test/x',
  'HTTPS://cloud.example.test/x',
  'https://cloud.example.test\\remote.php',
  'ftp://cloud.example.test/',
  'ws://cloud.example.test/',
  'blob:https://cloud.example.test/0000',
  'blob:http://nc.lan:8080/0000',
  'blob:https://qa:pw@cloud.example.test/0000',
  'blob:ws://cloud.example.test/0000',
  'blob:wss://cloud.example.test:8443/0000',
  'blob:ftp://cloud.example.test/0000',
  'blob:blob:https://cloud.example.test/0000',
  'blob:dav://cloud.example.test/0000',
  'blob:not a url',
  'BLOB:https://cloud.example.test/0000',
  'wss://cloud.example.test:8443/',
  'dav://cloud.example.test/',
];
const origins = [];
for (const list of LISTS) {
  const parsed = parseNextcloudOrigins(list);
  const check = createCredentialOriginCheck(list);
  origins.push({ list, parsed, allowed: URLS.map((url) => [url, check(url)]) });
}
// An operator list naming the opaque origin: core's check then matches any address with one (the port
// refuses: mcp_nextcloud.rs's named difference).
{
  const list = 'null';
  const check = createCredentialOriginCheck(list);
  origins.push({ list, parsed: parseNextcloudOrigins(list), allowed: URLS.map((url) => [url, check(url)]), opaqueListed: true });
}

// ── mcpAuthHeaders over request scopes and storage connections ──────────────────────────────────────
const NC_ORIGINS = ['https://cloud.example.test', 'http://nc.lan:8080'];
const ALICE = 'aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa';
const CONN = (over) => ({ kind: 'nextcloud', baseUrl: 'https://cloud.example.test/remote.php/dav', bucket: '', region: 'us-east-1', username: 'qa-alice', corpusRoot: '', secret: 'qa-app-password', secretConfigured: true, secretNeedsReauth: false, ...over });
const LOCAL = { kind: 'local', baseUrl: '', bucket: '', region: 'us-east-1', username: '', corpusRoot: '' };
const SCENARIOS = [
  { why: 'no scope', scope: null, storage: CONN({}) },
  { why: 'no workspace', scope: { authn: { user: { id: ALICE } } }, storage: CONN({}) },
  { why: 'empty workspace account', scope: { workspace: { userId: '' } }, storage: LOCAL },
  { why: 'local default', scope: { workspace: { userId: ALICE } }, storage: LOCAL },
  { why: 'nextcloud on the list', scope: { workspace: { userId: ALICE } }, storage: CONN({}) },
  { why: 'webdav on the list', scope: { workspace: { userId: ALICE } }, storage: CONN({ kind: 'webdav', baseUrl: 'http://nc.lan:8080/remote.php/dav/files/qa' }) },
  { why: 's3', scope: { workspace: { userId: ALICE } }, storage: CONN({ kind: 's3' }) },
  { why: 'an unknown kind', scope: { workspace: { userId: ALICE } }, storage: CONN({ kind: 'Nextcloud' }) },
  { why: 'no user name', scope: { workspace: { userId: ALICE } }, storage: CONN({ username: '' }) },
  { why: 'no credential', scope: { workspace: { userId: ALICE } }, storage: CONN({ secret: '', secretConfigured: false }) },
  { why: 'a credential that no longer opens', scope: { workspace: { userId: ALICE } }, storage: CONN({ secret: '', secretConfigured: false, secretNeedsReauth: true }) },
  { why: 'off the list (host)', scope: { workspace: { userId: ALICE } }, storage: CONN({ baseUrl: 'https://other.example.test/dav' }) },
  { why: 'off the list (scheme)', scope: { workspace: { userId: ALICE } }, storage: CONN({ baseUrl: 'http://cloud.example.test/dav' }) },
  { why: 'off the list (port)', scope: { workspace: { userId: ALICE } }, storage: CONN({ baseUrl: 'https://cloud.example.test:8443/dav' }) },
  // noevia#2904 item 4: the warning names the address without its user:password@ (core with the fix).
  { why: 'off the list with userinfo', scope: { workspace: { userId: ALICE } }, storage: CONN({ baseUrl: 'https://qa:qa-pw@other.example.test/dav' }) },
  { why: 'off the list with two @', scope: { workspace: { userId: ALICE } }, storage: CONN({ baseUrl: 'https://qa@x:qa-pw@other.example.test/dav?a@b' }) },
  { why: 'off the list with backslashes', scope: { workspace: { userId: ALICE } }, storage: CONN({ baseUrl: 'https:\\\\qa:qa-pw@other.example.test\\dav' }) },
  { why: 'opaque with userinfo', scope: { workspace: { userId: ALICE } }, storage: CONN({ baseUrl: 'dav://qa:qa-pw@cloud.example.test/' }) },
  { why: 'on the list with userinfo', scope: { workspace: { userId: ALICE } }, storage: CONN({ baseUrl: 'https://qa:qa-pw@cloud.example.test/remote.php/dav' }) },
  { why: 'an address that does not parse', scope: { workspace: { userId: ALICE } }, storage: CONN({ baseUrl: 'not a url' }) },
  { why: 'an empty address', scope: { workspace: { userId: ALICE } }, storage: CONN({ baseUrl: '' }) },
  { why: 'upper-case host on the list', scope: { workspace: { userId: ALICE } }, storage: CONN({ baseUrl: 'https://CLOUD.example.test/dav' }) },
  { why: 'user info in the address', scope: { workspace: { userId: ALICE } }, storage: CONN({ baseUrl: 'https://someone:else@cloud.example.test/dav' }) },
  { why: 'non-ASCII credential', scope: { workspace: { userId: ALICE } }, storage: CONN({ username: 'qa-älice', secret: 'pä:ss wörd🙂' }) },
  { why: 'a colon in the user name', scope: { workspace: { userId: ALICE } }, storage: CONN({ username: 'qa:alice' }) },
  { why: 'the store cannot be read', scope: { workspace: { userId: ALICE } }, throws: 'SQLITE_BUSY: database is locked' },
  { why: 'an empty operator list', scope: { workspace: { userId: ALICE } }, storage: CONN({}), origins: [] },
];

const scope = new AsyncLocalStorage();
const auth = [];
for (const s of SCENARIOS) {
  const warns = [];
  const asked = [];
  const wiring = createMcpWiring({
    servers: [],
    mcp: { connect() {}, callTool() {}, disconnect() {}, resultToText: () => '' },
    discovery: { discover: async () => ({ unchanged: true }) },
    directoryMcp: { asServers: () => [], boxFor: () => null, headersFor: () => ({}), signal: () => 'static' },
    mcpOAuth: { connected: () => false, tokenFor: async () => null },
    directoryUrlAllowed: async () => false,
    credentialOriginAllowed: createCredentialOriginCheck(s.origins || NC_ORIGINS),
    scope,
    storageFor: (userId) => {
      asked.push(userId);
      if (s.throws) throw new Error(s.throws);
      return s.storage;
    },
    isWriteTool: () => false,
    internal: { mintToken: () => 'unused' },
    internalKey: Buffer.from('unused'),
    reduceToolResult: (text) => ({ text, reduced: false }),
    env: {},
    logger: { log() {}, warn(m) { warns.push(String(m)); } },
    directoryCheckMs: 0,
  });
  // Construction warns once that no MCP server is configured; only what mcpAuthHeaders logs is recorded.
  warns.length = 0;
  let result;
  try {
    const run = () => wiring.mcpAuthHeaders();
    result = { headers: s.scope ? scope.run(s.scope, run) : run() };
  } catch (err) {
    result = { thrown: String((err && err.message) || err) };
  }
  auth.push({
    why: s.why,
    workspaceUser: s.scope && s.scope.workspace ? String(s.scope.workspace.userId ?? '') : null,
    storage: s.throws ? null : s.storage,
    origins: s.origins || NC_ORIGINS,
    asked,
    ...result,
    warns,
  });
}

const sha = (f) => crypto.createHash('sha256').update(fs.readFileSync(path.join(path.resolve(core), 'server', f))).digest('hex');
const fixture = {
  version: 1,
  // noevia#2904 item 4: the replay needs a core whose refusal warning drops the userinfo.
  coreWithoutUserinfo: typeof wiringExports.withoutUserinfo === 'function',
  recordedWith: process.version,
  sources: Object.fromEntries(SOURCES.map((f) => [`server/${f}`, sha(f)])),
  origins,
  auth,
};
fs.writeFileSync(out, JSON.stringify(fixture, null, 1) + '\n');
