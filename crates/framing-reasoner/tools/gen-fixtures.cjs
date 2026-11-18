'use strict';
// Records tests/fixtures/framing-reasoner.v1.json from noevia-core's own framing-reasoner.cjs:
//
//   node crates/framing-reasoner/tools/gen-fixtures.cjs <noevia-core>/server > crates/framing-reasoner/tests/fixtures/framing-reasoner.v1.json
//
// Two parts, synthetic data only:
//   completion  createEngineCompletion over a fake engine: every request it sent (url, method,
//               headers in order, the exact body text) and the outcome (the content, or the error
//               class and status) for each scripted reply sequence.
//   admit       admitReasoner for each input, with the load guard absent, allowing, refusing or
//               throwing.
// A reply is { status, text } or { status, padTo } (a 200 reply of exactly padTo bytes:
// PAD_HEAD + 'a' * n + PAD_TAIL), or { transport: true } (fetch rejects). The sha256 of every
// source file the completion reads goes into the fixture (checked by a Rust const).
const path = require('node:path');
const fs = require('node:fs');
const crypto = require('node:crypto');

const dir = process.argv[2];
if (!dir) { process.stderr.write('usage: gen-fixtures.cjs <noevia-core>/server\n'); process.exit(2); }
const FR = require(path.resolve(dir, 'framing-reasoner.cjs'));
const { PACKET_JSON_SCHEMA } = require(path.resolve(dir, 'task-packet.cjs'));

const SOURCES = ['framing-reasoner.cjs', 'plan-constrained-decoding.cjs', 'http.cjs', 'sampling-recommendation.cjs'];
const sources = Object.fromEntries(SOURCES.map(f => [f, crypto.createHash('sha256').update(fs.readFileSync(path.join(dir, f))).digest('hex')]));

const PAD_HEAD = '{"choices":[{"message":{"content":"';
const PAD_TAIL = '"}}]}';
const CAP = 4 * 1024 * 1024;
const ok = content => ({ status: 200, text: JSON.stringify({ choices: [{ message: { role: 'assistant', content } }] }) });
const SCHEMA_ON = { id: 'qa-local', baseUrl: 'http://qa-engine:8080/v1', capabilities: { jsonSchemaParam: true }, qaKey: 'QA-not-a-key' };
const SCHEMA_OFF = { id: 'qa-plain', baseUrl: 'http://qa-engine:8080', capabilities: {} };
const MESSAGES = [
  { role: 'system', content: FR.SYSTEM },
  { role: 'user', content: 'QA request: summarise the QA tool result é—😀 "quoted" \\ back\nslash' },
];
const LONE = [{ role: 'user', content: 'QA lone \ud83d half' }];

const C = (name, provider, replies, extra = {}) => ({ name, provider, replies, model: 'qa-reasoner-7b', messages: MESSAGES, schema: PACKET_JSON_SCHEMA, ...extra });
const completion = [
  C('constrained_ok', SCHEMA_ON, [ok('{"packet_schema":1}')]),
  C('rejected_400_retries_plain', SCHEMA_ON, [{ status: 400, text: 'bad' }, ok('plain')]),
  C('rejected_422_retries_plain', SCHEMA_ON, [{ status: 422, text: '' }, ok('plain')]),
  C('rejected_501_retries_plain', SCHEMA_ON, [{ status: 501, text: '' }, ok('plain')]),
  C('server_500_no_retry', SCHEMA_ON, [{ status: 500, text: 'down' }]),
  C('rejected_then_500', SCHEMA_ON, [{ status: 400, text: '' }, { status: 500, text: '' }]),
  C('rejected_twice_one_retry', SCHEMA_ON, [{ status: 400, text: '' }, { status: 422, text: '' }]),
  C('unsupported_provider_plain', SCHEMA_OFF, [ok('plain')]),
  C('unsupported_provider_400_no_retry', SCHEMA_OFF, [{ status: 400, text: '' }]),
  C('harmony_model_plain', SCHEMA_ON, [ok('plain')], { model: 'QA-gpt-oss-20b' }),
  C('harmony_model_dotted', SCHEMA_ON, [ok('plain')], { model: 'qa/GPT.OSS' }),
  C('near_miss_not_harmony', SCHEMA_ON, [ok('x')], { model: 'qa-gptoss2' }),
  C('capability_not_true', { ...SCHEMA_ON, capabilities: { jsonSchemaParam: 'true' } }, [ok('x')]),
  C('oversize_reply', SCHEMA_ON, [{ status: 200, padTo: CAP + 1 }]),
  C('oversize_unconstrained', SCHEMA_OFF, [{ status: 200, padTo: CAP + 1 }]),
  C('exact_cap_reply', SCHEMA_ON, [{ status: 200, padTo: CAP }]),
  C('no_content_empty_choices', SCHEMA_ON, [{ status: 200, text: '{"choices":[]}' }]),
  C('no_content_number', SCHEMA_ON, [{ status: 200, text: '{"choices":[{"message":{"content":42}}]}' }]),
  C('no_content_null_body', SCHEMA_ON, [{ status: 200, text: 'null' }]),
  C('no_content_string_choices', SCHEMA_ON, [{ status: 200, text: '{"choices":"abc"}' }]),
  C('choices_index_object', SCHEMA_ON, [{ status: 200, text: '{"choices":{"0":{"message":{"content":"obj"}}}}' }]),
  C('empty_string_content', SCHEMA_ON, [{ status: 200, text: '{"choices":[{"message":{"content":""}}]}' }]),
  C('invalid_json_no_retry', SCHEMA_ON, [{ status: 200, text: 'not json' }]),
  C('empty_body', SCHEMA_OFF, [{ status: 200, text: '' }]),
  C('created_201_ok', SCHEMA_OFF, [{ ...ok('made'), status: 201 }]),
  C('redirect_status_error', SCHEMA_OFF, [{ status: 302, text: '' }]),
  C('transport_no_retry', SCHEMA_ON, [{ transport: true }]),
  C('rejected_then_transport', SCHEMA_ON, [{ status: 501, text: '' }, { transport: true }]),
  C('no_engine_null', null, []),
  C('no_engine_empty_base', { ...SCHEMA_ON, baseUrl: '' }, []),
  C('base_trailing_slashes', { ...SCHEMA_ON, baseUrl: 'http://qa-engine:8080/v1//' }, [ok('x')]),
  C('base_double_v1', { ...SCHEMA_ON, baseUrl: 'http://qa-engine:8080/v1/v1' }, [ok('x')]),
  C('base_plain_slash', { ...SCHEMA_OFF, baseUrl: 'http://qa-engine:8080/' }, [ok('x')]),
  C('base_v1x_kept', { ...SCHEMA_OFF, baseUrl: 'http://qa-engine:8080/v1x' }, [ok('x')]),
  C('lone_surrogate_messages', SCHEMA_ON, [{ status: 200, text: '{"choices":[{"message":{"content":"half \\ud83d"}}]}' }], { messages: LONE }),
  C('schema_key_order', SCHEMA_ON, [ok('x')], { schema: { z: 1, a: [true, null, 1.5, -0, 1e21], m: { '2': 'b', '1': 'a', k: 'c' } } }),
];

function replyText(r) {
  if (r.padTo === undefined) return r.text;
  return PAD_HEAD + 'a'.repeat(r.padTo - PAD_HEAD.length - PAD_TAIL.length) + PAD_TAIL;
}

function classify(e) {
  if (e?.message === 'no local engine') return { kind: 'no_engine' };
  if (e?.code === 'too_large') return { kind: 'too_large', status: e.status };
  if (e instanceof SyntaxError) return { kind: 'invalid_json' };
  if (e?.message === 'no content') return { kind: 'no_content' };
  if (e?.transport) return { kind: 'transport' };
  if (typeof e?.status === 'number') return { kind: 'status', status: e.status };
  return { kind: 'other', message: String(e?.message) };
}

async function recordCompletion(c) {
  const replies = [...c.replies];
  const requests = [];
  const fetch = async (url, init) => {
    requests.push({ url, method: init.method, headers: Object.entries(init.headers), body: init.body });
    const r = replies.shift();
    if (!r) throw Object.assign(Error('unscripted'), { unscripted: true });
    if (r.transport) throw Object.assign(Error('QA engine down'), { transport: true });
    return new Response(replyText(r), { status: r.status });
  };
  const complete = FR.createEngineCompletion({
    getProvider: id => (id === 'qa-default' ? c.provider : null),
    providerHeaders: (p, base) => (p.qaKey ? { ...base, Authorization: `Bearer ${p.qaKey}` } : { ...base }),
    providerId: 'qa-default',
    fetch,
  });
  let outcome;
  try {
    const content = await complete({ model: c.model, messages: c.messages, schema: c.schema, signal: new AbortController().signal });
    outcome = { ok: true, content: content.length > 64 ? { len: content.length } : content };
  } catch (e) { outcome = { ok: false, ...classify(e) }; }
  if (replies.length) throw Error(`${c.name}: ${replies.length} reply(ies) left unread`);
  return { name: c.name, provider: c.provider, model: c.model, messages: c.messages, schema: c.schema, replies: c.replies, requests, outcome };
}

const ADMIT = [
  ['answer_local_same', { model: 'qa-a', answerModel: 'qa-a', answerIsLocal: true }, 'none'],
  ['answer_local_same_keep_refuses', { model: 'qa-a', answerModel: 'qa-a', answerIsLocal: true, keep: ['qa-a'] }, 'refuse'],
  ['answer_same_not_local', { model: 'qa-a', answerModel: 'qa-a', answerIsLocal: false }, 'allow'],
  ['answer_empty_local', { model: '', answerModel: '', answerIsLocal: true, keep: [''] }, 'allow'],
  ['not_on_keep', { model: 'qa-r', answerModel: 'qa-a', answerIsLocal: true, keep: ['qa-x'] }, 'allow'],
  ['keep_default', { model: 'qa-r', answerModel: 'qa-a', answerIsLocal: true }, 'allow'],
  ['keep_not_array', { model: 'qa-r', answerModel: null, answerIsLocal: false, keep: 'qa-r' }, 'allow'],
  ['keep_no_guard', { model: 'qa-r', answerModel: 'qa-a', answerIsLocal: true, keep: ['qa-r'] }, 'none'],
  ['keep_guard_allows', { model: 'qa-r', answerModel: 'qa-a', answerIsLocal: true, keep: ['qa-r'] }, 'allow'],
  ['keep_guard_refuses', { model: 'qa-r', answerModel: 'qa-a', answerIsLocal: true, keep: ['qa-x', 'qa-r'] }, 'refuse'],
  ['keep_guard_throws', { model: 'qa-r', answerModel: null, answerIsLocal: false, keep: ['qa-r'] }, 'throw'],
];
const GUARDS = {
  none: () => undefined,
  allow: () => async () => null,
  refuse: () => async () => ({ error: 'QA over budget' }),
  throw: () => async () => { throw Error('QA guard failed'); },
};

(async () => {
  const out = { v: 1, sources, cap: CAP, padHead: PAD_HEAD, padTail: PAD_TAIL, maxOutputTokens: 1200, completion: [], admit: [] };
  for (const c of completion) out.completion.push(await recordCompletion(c));
  for (const [name, input, guard] of ADMIT) {
    const seen = [];
    const g = GUARDS[guard]();
    const loadRefusal = g && (async m => { seen.push(m); return g(m); });
    const result = await FR.admitReasoner({ ...input, ...(loadRefusal ? { loadRefusal } : {}) });
    out.admit.push({ name, input, guard, result, guardCalls: seen });
  }
  process.stdout.write(`${JSON.stringify(out, null, 1)}\n`);
})().catch(e => { process.stderr.write(`${e.stack}\n`); process.exit(1); });
