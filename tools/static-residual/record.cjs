'use strict';
// Node oracle for bins/noevia-server static_residual.rs (council p17, platform): what core answers
// for a bundle request whose raw target is not canonical. core index.cjs routes on
// `new URL(req.url, 'http://' + host).pathname` and its last mount is spa-routes.cjs
// serveStatic(req, res, p) over static-files.cjs; this runs exactly those two modules (and
// http.cjs's json) on a synthetic build directory and records each answer. Synthetic files only;
// no network, no account data.
//
// Usage: node tools/static-residual/record.cjs <core checkout> [out.json]
// The core files are pinned by sha256 (the N5 builder syncs trees without .git).
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const zlib = require('node:zlib');

const CORE_REF = '55e007dad23b612dbe4a26b8a7467eac062e82c2';
const PINS = {
  'server/static-files.cjs': 'caba38113732dc421fdf3703f00a9af1a720141b545cffe3e4aca65b52ebaa30',
  'server/spa-routes.cjs': 'ae7ba70fea9c0d14af2a6658784cc33e9399e1391f1d0d3f4e75f859bf1d3b2f',
};
const core = path.resolve(process.argv[2] || '');
const out = path.resolve(process.argv[3] || path.join(__dirname,
  '../../bins/noevia-server/tests/fixtures/static-residual-node.v1.json'));
const sha = (bytes) => crypto.createHash('sha256').update(bytes).digest('hex');
for (const [file, want] of Object.entries(PINS)) {
  const got = sha(fs.readFileSync(path.join(core, file)));
  if (got !== want) throw Error(`${file}: sha256 ${got}, want ${want} (core ${CORE_REF})`);
}

// The build: text files over 1 KiB are compressed by both servers, so both sizes are present.
const FILES = {
  'index.html': `<!doctype html><title>noevia</title>${'x'.repeat(2000)}`,
  'assets/app-abc123.js': 'console.log(1);'.repeat(200),
  'assets/sub/s-1.css': 'a{b:c}',
  'theme.js': 't()',
  'version.json': '{"version":"rel-1","web":"w"}',
  'a%41.js': 'percent()',
  'robots.txt': 'User-agent: *\n',
};
const dist = fs.mkdtempSync(path.join(os.tmpdir(), 'static-residual-'));
for (const [name, body] of Object.entries(FILES)) {
  fs.mkdirSync(path.dirname(path.join(dist, name)), { recursive: true });
  fs.writeFileSync(path.join(dist, name), body);
}

const { json } = require(path.join(core, 'server/http.cjs'));
const staticFiles = require(path.join(core, 'server/static-files.cjs')).createStaticFiles(dist);
const serveStatic = require(path.join(core, 'server/spa-routes.cjs'))
  .createStaticFallback({ staticFiles, indexFile: path.join(dist, 'index.html'), json });

const NAV = { 'sec-fetch-dest': 'document' };
const GZ = { 'accept-encoding': 'gzip' };
const BR = { 'accept-encoding': 'gzip, br' };
const targets = [
  '/assets/../index.html', '/a/%2e%2E/index.html', '/a/.%2E/index.html', '/a/%2E./index.html',
  '/c/./abc', '/c/x/../abc', '/x/..', '/x/../', '/x/./', '/settings/x/%2E%2e/models',
  '/p/x/./chats', '/models/x/../a%2Fb', '/spaces/a/./b', '/coworkers/./c',
  '/x/../assets/app-abc123.js', '/assets//app-abc123.js', '/assets/./app-abc123.js',
  '/assets/sub/../sub/s-1.css', '/assets//sub//s-1.css', '/x/../theme.js', '/x/../version.json',
  '/x/../a%41.js', '/x/../aA.js', '/x/../robots.txt',
  '/a//b', '/c//abc', '/c/abc//', '/x/../nope', '/x/../assets/missing.js', '/x/../assets/',
  '/x/../index.html/', '/./assets', '/x/../settings/Models', '/x/../c/' + 'a'.repeat(121),
  '/x/%7Bq%7D/..', '/x/../%7B', '/x/../.synthetic',
  // Pathnames with a leading `//` (path.join collapses them; isClientRoute refuses them).
  '/.//index.html', '/x/..//assets/app-abc123.js', '/.//version.json', '/.//', '/.//c/abc',
];
const cases = [];
for (const target of targets) {
  for (const [method, headers] of [['GET', {}], ['GET', NAV], ['GET', GZ], ['GET', BR], ['HEAD', {}]]) {
    cases.push({ method, target, headers });
  }
}

function run({ method, target, headers }) {
  const pathname = new URL(target, 'http://front.test').pathname;
  return new Promise((resolve) => {
    const req = { method, url: target, headers: { host: 'front.test', ...headers } };
    let status = 0, sent = {};
    const res = {
      headersSent: false,
      writeHead(code, h) { status = code; sent = { ...h }; this.headersSent = true; },
      setHeader(k, v) { sent[k] = v; },
      end(body) {
        let bytes = body === undefined ? Buffer.alloc(0) : Buffer.from(body);
        const encoding = sent['Content-Encoding'];
        if (encoding === 'br') bytes = zlib.brotliDecompressSync(bytes);
        if (encoding === 'gzip') bytes = zlib.gunzipSync(bytes);
        const pick = (name) => {
          const key = Object.keys(sent).find((k) => k.toLowerCase() === name);
          return key === undefined ? null : String(sent[key]);
        };
        resolve({
          method, target, headers, pathname, status,
          reply: {
            'content-type': pick('content-type'), 'cache-control': pick('cache-control'),
            etag: pick('etag'), 'content-encoding': pick('content-encoding'), vary: pick('vary'),
          },
          bodyLength: bytes.length, bodySha256: sha(bytes),
        });
      },
    };
    serveStatic(req, res, pathname);
  });
}

(async () => {
  const answers = [];
  for (const c of cases) answers.push(await run(c));
  // A revalidation of each served answer: the same request with its ETag.
  for (const a of answers.filter((x) => x.status === 200 && x.method === 'GET')) {
    answers.push(await run({ method: 'GET', target: a.target,
      headers: { ...a.headers, 'if-none-match': a.reply.etag } }));
  }
  const fixture = { version: 1, source: { core: CORE_REF, sha256: PINS, node: process.version },
    files: FILES, answers };
  fs.writeFileSync(out, `${JSON.stringify(fixture, null, 1)}\n`);
  fs.rmSync(dist, { recursive: true, force: true });
  console.log(`static-residual: ${answers.length} answers -> ${path.relative(process.cwd(), out)}`);
})();
