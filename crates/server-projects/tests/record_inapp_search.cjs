#!/usr/bin/env node
'use strict';
// Recorded answers of noevia-core's in-app MCP `project_search` tool (server/mcp-internal-tools.cjs, run by
// server/mcp-internal.cjs createHandler's tools/call with a minted token) for crates/server-projects
// src/inapp_search.rs: tests/node_inapp_search.rs replays every call through begin/finish.
//
//   NOEVIA_CORE_CHECKOUT=<noevia-core checkout> \
//     node crates/server-projects/tests/record_inapp_search.cjs > crates/server-projects/tests/fixtures/node-inapp-search.v1.json
//   ... node crates/server-projects/tests/record_inapp_search.cjs --check crates/server-projects/tests/fixtures/node-inapp-search.v1.json
//     records again and fails unless the result is byte-identical to the committed file.
//
// Synthetic QA data only, no files written. The ports are fakes: getProject answers the case's project (or none),
// ragAvailable is true (the front's index reader is always there), and search answers the case's hits and records
// the query it was asked. Recorded per call: the JSON-RPC result core's server answers and `searched` (the query the
// search got, or null when none ran). Each core source file's sha256 is recorded.
//
// Council p29 (noevia#2853/#2854): every case is recorded twice, with NOEVIA_INAPP_CLIP_SAFE unset and with it
// `1` (`safe` in the record; core reads it per call). A case marked `coreOnly: 'unset'` is core's only unset (the
// cut halves a pair there; the safe cut does not). Needs a core checkout with the switch (core
// council/p29-2-inapp-clip-core or later): the recorder refuses one where the switch changes no answer.

const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

const checkout = process.env.NOEVIA_CORE_CHECKOUT;
if (!checkout) {
  process.stderr.write('Set NOEVIA_CORE_CHECKOUT to a noevia-core checkout.\n');
  process.exit(2);
}
const root = path.resolve(checkout);
for (const k of ['log', 'info', 'warn', 'error', 'debug']) console[k] = (...a) => process.stderr.write(`${a.map(String).join(' ')}\n`);
const SOURCE_FILES = ['server/mcp-internal.cjs', 'server/mcp-internal-tools.cjs'];
const sources = Object.fromEntries(SOURCE_FILES.map((f) => [f, crypto.createHash('sha256').update(fs.readFileSync(path.join(root, f))).digest('hex')]));
const { createHandler, mintToken } = require(path.join(root, 'server', 'mcp-internal.cjs'));
const { createInternalTools } = require(path.join(root, 'server', 'mcp-internal-tools.cjs'));

const KEY = Buffer.alloc(32, 7);
const USER = '0000aaaa-1111-2222-3333-444455558888';
const files = (...names) => names.map((name) => ({ name, content: `QA text of ${name}` }));
const hit = (file, body, score = 0.5) => ({ file, body, score });
const base = { id: 'qa-proj', name: 'QA', files: files('QA-a.md', 'QA-b.md') };
const long = (n, ch = 'a') => ch.repeat(n);
// "[from QA-a.md] " is 15 UTF-16 units.
const PREFIX = 15;

const cases = [
  // requireProject first, then the query.
  { note: 'no project in the call', project: null, pid: null, args: { query: 'qa' } },
  { note: 'no project of that id', project: null, pid: 'qa-other', args: { query: 'qa' } },
  { note: 'no project and no query', project: null, pid: null, args: {} },
  // String(args.query || '').trim()
  { note: 'query trimmed', args: { query: '  QA budget \n' }, hits: [hit('QA-a.md', 'budget line')] },
  { note: 'BOM and NBSP trimmed', args: { query: '\ufeffQA\u00a0' }, hits: [] },
  { note: 'NEL kept', args: { query: '\u0085QA' }, hits: [] },
  { note: 'missing query', args: {} },
  { note: 'blank query', args: { query: '   ' } },
  { note: 'zero query', args: { query: 0 } },
  { note: 'false query', args: { query: false } },
  { note: 'null query', args: { query: null } },
  { note: 'empty array query', args: { query: [] } },
  { note: 'number query', args: { query: 12.5 }, hits: [] },
  { note: 'big number query', args: { query: 1e21 }, hits: [] },
  { note: 'small number query', args: { query: 1e-7 }, hits: [] },
  { note: 'negative zero is falsy', args: { query: -0 } },
  { note: 'true query', args: { query: true }, hits: [] },
  { note: 'object query', args: { query: { a: 1 } }, hits: [] },
  { note: 'nested array query', args: { query: [' a', null, [1, [2]], {}, 'b '] }, hits: [] },
  { note: 'own toString key (String() throws)', args: { query: { toString: 1 } }, coreOnly: true },
  { note: 'own toString key inside an array', args: { query: ['qa', { toString: 'x' }] }, coreOnly: true },
  { note: 'own valueOf key only', args: { query: { valueOf: 1 } }, hits: [] },
  { note: 'arguments an array', rawArgs: ['qa'] },
  { note: 'arguments a string', rawArgs: 'qa' },
  { note: 'arguments null', rawArgs: null },
  // The filter over the project's files as stored now.
  { note: 'stale rows dropped, order kept', args: { query: 'qa' },
    hits: [hit('QA-b.md', 'second'), hit('QA-gone.md', 'stale'), hit('QA-a.md', 'first'), hit('QA-b.md', 'again')] },
  { note: 'nothing usable', args: { query: 'qa "x"' }, hits: [hit('QA-gone.md', 'stale')] },
  { note: 'no hits', args: { query: 'qa' }, hits: [] },
  { note: 'odd file records', project: { id: 'qa-proj', files: [{ name: 'QA-a.md' }, { name: 7 }, 'QA-c.md', { title: 'QA-d.md' }, 3, true] },
    args: { query: 'qa' }, hits: [hit('QA-a.md', 'a'), hit('7', 'seven'), hit('QA-c.md', 'c'), hit('QA-d.md', 'd')] },
  { note: 'files null', project: { id: 'qa-proj', files: null }, args: { query: 'qa' }, hits: [hit('QA-a.md', 'a')] },
  { note: 'files missing', project: { id: 'qa-proj' }, args: { query: 'qa' }, hits: [hit('QA-a.md', 'a')] },
  { note: 'files empty string', project: { id: 'qa-proj', files: '' }, args: { query: 'qa' }, hits: [hit('QA-a.md', 'a')] },
  { note: 'files zero', project: { id: 'qa-proj', files: 0 }, args: { query: 'qa' }, hits: [hit('QA-a.md', 'a')] },
  { note: 'files a string (TypeError)', project: { id: 'qa-proj', files: 'QA-a.md' }, args: { query: 'qa' }, hits: [hit('QA-a.md', 'a')], coreOnly: true },
  { note: 'files an object (TypeError)', project: { id: 'qa-proj', files: { a: 1 } }, args: { query: 'qa' }, hits: [], coreOnly: true },
  { note: 'a null file (TypeError)', project: { id: 'qa-proj', files: [null] }, args: { query: 'qa' }, hits: [], coreOnly: true },
  // clip at 8 000 UTF-16 units.
  { note: 'exactly the cap', args: { query: 'qa' }, hits: [hit('QA-a.md', long(8000 - PREFIX))] },
  { note: 'one over the cap', args: { query: 'qa' }, hits: [hit('QA-a.md', long(8001 - PREFIX))] },
  { note: 'several hits over the cap', args: { query: 'qa' }, hits: [hit('QA-a.md', long(5000)), hit('QA-b.md', long(5000, 'b'))] },
  { note: 'astral char ends at the cap', args: { query: 'qa' }, hits: [hit('QA-a.md', long(8000 - PREFIX - 2) + '\u{1F600}')] },
  { note: 'astral char cut by the cap (lone surrogate)', args: { query: 'qa' }, hits: [hit('QA-a.md', long(8000 - PREFIX - 1) + '\u{1F600}b')], coreOnly: 'unset' },
  { note: 'astral char cut in the second hit', args: { query: 'qa' }, hits: [hit('QA-a.md', long(4000)), hit('QA-b.md', long(8000 - 4000 - 2 - 2 * PREFIX - 1, 'b') + '\u{1F600}')], coreOnly: 'unset' },
  { note: 'astral char one past the cap', args: { query: 'qa' }, hits: [hit('QA-a.md', long(8000 - PREFIX) + '\u{1F600}')] },
  // #2853 item 1: the no-match answer quotes the query; with the switch it is clipped.
  { note: 'long query nothing matched', args: { query: long(9000, 'q') }, hits: [hit('QA-gone.md', 'stale')] },
  { note: 'query exactly filling the no-match cap', args: { query: long(8000 - 35, 'q') }, hits: [] },
  { note: 'astral query cut by the no-match cap', args: { query: long(8000 - 33 - 1, 'q') + '\u{1F600}' }, hits: [] },
  { note: 'unicode bodies and names', project: { id: 'qa-proj', files: files('QA-ü ñ.md', 'QA 日本.md') }, args: { query: 'QA ü' },
    hits: [hit('QA 日本.md', '日本語のテキスト'), hit('QA-ü ñ.md', 'café \u2028 line')] },
  { note: 'unicode query nothing matched', args: { query: 'QA 😀 日本' }, hits: [] },
];

async function main() {
  const out = [];
  const before = process.env.NOEVIA_INAPP_CLIP_SAFE;
  for (const safe of [false, true]) for (const c of cases) {
    if (safe) process.env.NOEVIA_INAPP_CLIP_SAFE = '1'; else delete process.env.NOEVIA_INAPP_CLIP_SAFE;
    const project = c.project === undefined ? base : c.project;
    const pid = c.pid === undefined ? 'qa-proj' : c.pid;
    let searched = null;
    const definitions = createInternalTools({
      cap: 8000,
      getProject: (id) => (project && id === pid && id != null ? project : null),
      ragAvailable: () => true,
      search: async (projectId, query, userId) => {
        searched = query;
        if (projectId !== project.id || userId !== USER) throw new Error('recorder: wrong project or user');
        return (c.hits || []).map((h) => ({ ...h }));
      },
    });
    const handle = createHandler({ key: KEY, definitions });
    const args = 'rawArgs' in c ? c.rawArgs : c.args;
    const message = { jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'project_search', arguments: args } };
    const reply = await handle(message, mintToken(KEY, { uid: USER, pid }));
    if (reply.status !== 200 || !reply.body || !reply.body.result) throw new Error(`recorder: ${c.note}: ${JSON.stringify(reply)}`);
    out.push({
      note: c.note,
      project,
      // The arguments as the front's MCP call carries them (JSON text, parsed by the front's js_json).
      arguments: JSON.stringify(args === undefined ? null : args),
      hits: (c.hits || []).map((h) => [h.file, h.body]),
      safe,
      coreOnly: c.coreOnly === true || (c.coreOnly === 'unset' && !safe),
      searched,
      result: reply.body.result,
    });
  }
  if (before == null) delete process.env.NOEVIA_INAPP_CLIP_SAFE; else process.env.NOEVIA_INAPP_CLIP_SAFE = before;
  // A core without the switch answers both modes alike: refuse to record that as the safe half.
  const half = out.length / 2;
  const changed = out.slice(0, half).filter((u, i) => JSON.stringify(u.result) !== JSON.stringify(out[half + i].result)).length;
  if (changed < 3) throw new Error(`recorder: NOEVIA_INAPP_CLIP_SAFE=1 changed ${changed} answers; this core checkout lacks the switch`);
  const text = `${JSON.stringify({ version: 1, sources, cases: out }, null, 1)}\n`;
  const check = process.argv.indexOf('--check');
  if (check >= 0) {
    const want = fs.readFileSync(process.argv[check + 1], 'utf8');
    if (want !== text) {
      process.stderr.write('record_inapp_search: the recording differs from the committed fixture\n');
      process.exit(1);
    }
    process.stderr.write(`record_inapp_search: ${out.length} calls identical\n`);
    return;
  }
  process.stdout.write(text);
}

main().catch((e) => { process.stderr.write(`${e.stack || e}\n`); process.exit(1); });
