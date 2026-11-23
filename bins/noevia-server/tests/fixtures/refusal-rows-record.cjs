'use strict';
// Records what a running stack answers for every unlisted method of the 78 route rows that reach the
// refusal table or the residual families (residual_fallback.rs): signed out, as a member, and as an
// administrator, with and without the CSRF token on unsafe methods. The stack is tools/front/replay-front.sh
// (the front with Node at contracts/http/front-core.ref behind it, a fresh synthetic data dir), so the
// answers are Node's when the front proxies, and the front's own when it answers.
//
//   node refusal-rows-record.cjs <base e.g. http://127.0.0.1:18021> <data-dir> <fixture.json> <out.json>
//
// The fixture (refusal-rows-node.json) gives the paths: one concrete path per row and method. Only the
// unlisted methods are sent, so no route that starts work is reached (the methods native dispatch takes
// are never sent). Fails loudly (exit 2) when the fixture or the data dir is missing. Synthetic accounts only.
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');

const ORIGIN = 'http://127.0.0.1:18021';
const HOST = '127.0.0.1:18021';
const UNSAFE = ['POST', 'PUT', 'PATCH', 'DELETE'];
const ROLES = ['anon', 'member', 'member-nocsrf', 'admin', 'admin-nocsrf'];
const [base, dataDir, fixturePath, outPath] = process.argv.slice(2);
if (!base || !dataDir || !fixturePath || !outPath) { process.stderr.write('usage: refusal-rows-record.cjs <base> <data-dir> <fixture.json> <out.json>\n'); process.exit(2); }
for (const f of [fixturePath, path.join(dataDir, 'first-run-setup-code')]) {
  if (!fs.existsSync(f)) { process.stderr.write(`refusal-rows-record: missing ${f}\n`); process.exit(2); }
}

function request(method, p, headers, body) {
  const u = new URL(base);
  return new Promise((resolve, reject) => {
    const sized = body === undefined ? {} : { 'content-length': String(Buffer.byteLength(body)) };
    const req = http.request({ host: u.hostname, port: u.port, method, path: p, agent: false, headers: { host: HOST, connection: 'close', ...sized, ...headers } }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, text: Buffer.concat(chunks).toString('utf8') }));
      res.on('error', reject);
    });
    req.setTimeout(30000, () => req.destroy(new Error(`timeout ${method} ${p}`)));
    req.on('error', reject);
    if (body !== undefined) req.write(body);
    req.end();
  });
}
function jar(res) {
  const cookies = (res.headers['set-cookie'] || []).map((c) => c.split(';')[0]);
  const csrf = cookies.find((c) => c.startsWith('cowork_csrf='))?.split('=')[1];
  if (!csrf || cookies.length < 2) throw new Error(`no session cookies (${res.status})`);
  return { cookie: cookies.join('; '), csrf };
}
const post = (p, json, extra = {}) => request('POST', p, { origin: ORIGIN, 'content-type': 'application/json', ...extra }, JSON.stringify(json));

// The same account steps as tests/residual-grid-oracle.cjs (synthetic admin, then an invited member).
async function accounts() {
  const code = fs.readFileSync(path.join(dataDir, 'first-run-setup-code'), 'utf8').trim();
  const setup = await post('/api/setup/complete', { setupCode: code, username: 'refusal-admin', displayName: 'Refusal Admin', password: 'refusal-rows-Synthetic-pw-1', diaryEnabled: false });
  if (setup.status !== 201) throw new Error(`setup ${setup.status}`);
  const admin = jar(setup);
  const invite = await post('/api/admin/invitations', { role: 'member' }, { cookie: admin.cookie, 'x-csrf-token': admin.csrf });
  if (invite.status !== 201) throw new Error(`invite ${invite.status}`);
  const accept = await post('/api/auth/invitations/accept', { token: JSON.parse(invite.text).token, username: 'refusal-member', displayName: 'Refusal Member', password: 'refusal-rows-Synthetic-pw-2', diaryEnabled: false });
  if (accept.status !== 201) throw new Error(`accept ${accept.status}`);
  return { admin, member: jar(accept) };
}
function headersFor(who, method, ids) {
  const h = { origin: ORIGIN };
  const acct = who.startsWith('admin') ? ids.admin : who.startsWith('member') ? ids.member : null;
  if (acct) h.cookie = acct.cookie;
  if (acct && !who.endsWith('-nocsrf')) h['x-csrf-token'] = acct.csrf;
  if (UNSAFE.includes(method)) h['content-type'] = 'application/json';
  return h;
}

(async () => {
  const fixture = JSON.parse(fs.readFileSync(fixturePath, 'utf8'));
  const seen = new Set();
  const targets = [];
  for (const c of fixture.cases) {
    const key = `${c.pattern} ${c.method} ${c.path}`;
    if (seen.has(key)) continue;
    seen.add(key);
    targets.push(c);
  }
  const ids = await accounts();
  const out = [];
  for (const t of targets) {
    for (const who of ROLES) {
      if (who.endsWith('-nocsrf') && !UNSAFE.includes(t.method)) continue;
      const body = UNSAFE.includes(t.method) ? '{}' : undefined;
      const r = await request(t.method, t.path, headersFor(who, t.method, ids), body);
      out.push({ pattern: t.pattern, method: t.method, path: t.path, who, status: r.status,
        content_type: r.headers['content-type'] || '', cache_control: r.headers['cache-control'] || '',
        www_authenticate: r.headers['www-authenticate'] || '', body: t.method === 'HEAD' ? '' : r.text });
    }
  }
  fs.writeFileSync(outPath, JSON.stringify({ base, cases: out }, null, 1) + '\n');
  process.stdout.write(`refusal-rows-record: ${out.length} cases -> ${outPath}\n`);
})().catch((e) => { process.stderr.write(`refusal-rows-record: ${e && e.message}\n`); process.exit(1); });
