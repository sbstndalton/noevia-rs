'use strict';
// Test-only Node oracle for the front's in-app project_search (council p21, inapp_search.rs). For every
// scenario it runs core's REAL in-app server handler (server/mcp-internal.cjs createHandler with a token from
// its own mintToken) over core's REAL tool definitions (server/mcp-internal-tools.cjs createInternalTools),
// with scripted ports: the call's project, whether retrieval is available, and the hits searchProject
// answers. It records the project and the hit sets once, and per case the call's arguments (as JSON text,
// so non-object arguments survive), whether the call has the project, the hit set's name, what the search was asked (project id, query, account; null when it was not asked) and the
// JSON-RPC result core's server answered. Synthetic data only; nothing is contacted.
//
//   node bins/noevia-server/tests/inapp-search-oracle.cjs <core-checkout> <out.json>
//
// Deterministic (crypto.randomUUID and Date.now are fixed). tests/inapp_search_oracle.rs replays it through
// inapp_search::prepare / finish. The sha256 of every core file it loads is in the fixture.
process.env.TZ = 'UTC';
console.warn = () => {};
console.log = () => {};
const fs = require('node:fs');
const crypto = require('node:crypto');
const path = require('node:path');

const [core, out] = process.argv.slice(2);
if (!core || !out) throw new Error('Usage: node inapp-search-oracle.cjs <core-checkout> <out.json>');
const SOURCES = ['mcp-internal.cjs', 'mcp-internal-tools.cjs'];
const req = (m) => require(path.join(path.resolve(core), 'server', m));
const internal = req('mcp-internal.cjs');
const { createInternalTools } = req('mcp-internal-tools.cjs');

const KEY = Buffer.from('oracle-internal-key-0123456789abcdef');
let jti = 0;
crypto.randomUUID = () => `00000000-0000-4000-8000-${String(++jti).padStart(12, '0')}`;
const NOW = 1_800_000_000_000;
Date.now = () => NOW;
const USER = 'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee';
const CAP = 8000;

const PROJECT = {
  id: 'qa-proj',
  files: [
    { name: 'qa-notes.md', content: 'QA notes' },
    { name: 'qa-scan.pdf', content: 'page text', document: { pages: 1 } },
    { name: 'qa-folder.md', source: 'QA/Shared' },
    { name: 'qa dir/qa-up.txt', content: 'upload' },
    { name: 5 },
    { content: 'no name' },
  ],
};

const ARGUMENTS = [
  '{}',
  '{"query":"alpha"}',
  '{"query":"  alpha  "}',
  '{"query":"\\talpha\\nbeta\\r\\n"}',
  '{"query":""}',
  '{"query":"   "}',
  '{"query":"\\u00a0\\ufeff\\u2028\\u3000"}',
  '{"query":"\\u00a0QA\\u3000"}',
  '{"query":null}',
  '{"query":false}',
  '{"query":0}',
  '{"query":-0}',
  '{"query":1}',
  '{"query":2.5}',
  '{"query":true}',
  '{"query":{}}',
  '{"query":["a","b"]}',
  '{"query":[]}',
  '[]',
  '["alpha"]',
  '"alpha"',
  'null',
  '7',
  '{"query":"QA \\ud83d\\ude00"}',
  '{"query":"a \\"quoted\\" \\\\ query"}',
  '{"query":"alpha","projectId":"qa-other","userId":"qa-bob"}',
  '{"Query":"alpha"}',
];

const long = (n, c = 'z') => c.repeat(n);
const HITS = {
  none: [],
  present: [{ file: 'qa-notes.md', body: 'QA notes', score: 0.9 }],
  absent: [{ file: 'qa-gone.md', body: 'stale row', score: 0.9 }],
  mixed: [
    { file: 'qa-scan.pdf', body: 'page\ntext', score: 0.8 },
    { file: 'qa-gone.md', body: 'stale row', score: 0.7 },
    { file: 'qa-notes.md', body: 'QA notes', score: 0.6 },
    { file: 'qa-notes.md', body: 'second chunk', score: 0.5 },
    { file: 'qa dir/qa-up.txt', body: 'upload', score: 0.4 },
  ],
  numeric: [{ file: '5', body: 'a number-named file', score: 0.9 }],
  folder: [{ file: 'qa-folder.md', body: 'from a folder', score: 0.9 }],
  exact: [{ file: 'qa-notes.md', body: long(CAP - '[from qa-notes.md] '.length), score: 0.9 }],
  over: [{ file: 'qa-notes.md', body: long(CAP), score: 0.9 }],
  joined: Array.from({ length: 9 }, (_, i) => ({ file: 'qa-notes.md', body: long(1000, String(i)), score: 0.9 - i / 100 })),
  astral: [{ file: 'qa-notes.md', body: `QA \u{1F600} smile`, score: 0.9 }],
  // The cut lands after a whole astral character, and through one.
  astralBefore: [{ file: 'qa-notes.md', body: `${long(CAP - '[from qa-notes.md] '.length - 2)}\u{1F600}tail`, score: 0.9 }],
  astralAcross: [{ file: 'qa-notes.md', body: `${long(CAP - '[from qa-notes.md] '.length - 1)}\u{1F600}tail`, score: 0.9 }],
};

function sha256(file) {
  return crypto.createHash('sha256').update(fs.readFileSync(path.join(path.resolve(core), 'server', file))).digest('hex');
}

async function main() {
  const cases = [];
  for (const withProject of [true, false]) {
    for (const rag of [true, false]) {
      for (const [hitsName, hits] of Object.entries(HITS)) {
        for (const args of ARGUMENTS) {
          let asked = null;
          const tools = createInternalTools({
            cap: CAP,
            getProject: (id) => (withProject && id === PROJECT.id ? JSON.parse(JSON.stringify(PROJECT)) : null),
            diary: async () => { throw new Error('not in this oracle'); },
            readProjectFile: async () => { throw new Error('not in this oracle'); },
            ragAvailable: () => rag,
            search: async (projectId, query, userId) => {
              asked = { projectId, query, userId };
              return JSON.parse(JSON.stringify(hits));
            },
            writeTextFile: async () => { throw new Error('not in this oracle'); },
          });
          const definitions = { project_search: tools.project_search };
          const handle = internal.createHandler({ key: KEY, definitions, now: () => NOW });
          const token = internal.mintToken(KEY, { uid: USER, pid: withProject ? PROJECT.id : null, now: NOW });
          const message = { jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'project_search', arguments: JSON.parse(args) } };
          const answer = await handle(message, token);
          cases.push({
            project: withProject,
            rag,
            hits: hitsName,
            arguments: args,
            asked,
            status: answer.status,
            result: answer.body && answer.body.result !== undefined ? answer.body.result : null,
            error: answer.body && answer.body.error !== undefined ? answer.body.error : null,
          });
        }
      }
    }
  }
  const sources = Object.fromEntries(SOURCES.map((f) => [`server/${f}`, sha256(f)]));
  fs.writeFileSync(out, `${JSON.stringify({ version: 1, user: USER, cap: CAP, sources, project: PROJECT, hits: HITS, cases })}\n`);
}

main().catch((e) => { process.stderr.write(`${e && e.stack}\n`); process.exit(1); });
