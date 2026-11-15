'use strict';
// Test-only oracle for tests/fixture.rs (never shipped): evaluates the patterns and parsing
// expressions of noevia-core code-sandbox/tests/native-verifier-command.cjs over the JSON array of
// strings on stdin. Every regex is taken from the core file's own text (it must be there verbatim),
// so a change in core makes this oracle fail instead of comparing against a stale copy.
const fs = require('node:fs');
const file = process.argv[2];
const text = fs.readFileSync(file, 'utf8');
const present = (src) => { if (!text.includes(src)) throw Error('not in core file: ' + src); return src; };
const literal = (src) => new Function('return ' + present(src))();
const re = {
  initCaps: literal(String.raw`/^CapEff:\s+0*c0$/m`),
  uid1003: literal(String.raw`/^Uid:\s+1003\s+1003\s+1003\s+1003$/m`),
  gid1003: literal(String.raw`/^Gid:\s+1003\s+1003\s+1003\s+1003$/m`),
  groups: literal(String.raw`/^Groups:\s*$/m`),
  nnp: literal(String.raw`/^NoNewPrivs:\s+1$/m`),
  fd: literal(String.raw`/socket:\[|anon_inode:\[pidfd\]|\/run\/noevia-verify\//`),
  uid0: literal(String.raw`/^Uid:\s+0\s+0\s+0\s+0$/m`),
  pid: literal(String.raw`/^[1-9][0-9]*$/`),
};
present(String.raw`for (const field of ['CapInh', 'CapPrm', 'CapEff', 'CapAmb']) assert.match(status, new RegExp('^' + field + ':\\s+0+$', 'm'));`);
const zero = (field) => new RegExp('^' + field + ':\\s+0+$', 'm');
present(String.raw`.map((line) => line.trim().split(/\s+/)).find((fields) => fields[4] === '/verify/copy');`);
present(String.raw`assert.ok(mount && mount[5].split(',').includes('noexec')`);
present(String.raw`const fields = stat.slice(stat.lastIndexOf(') ') + 2).trim().split(/\s+/);`);
present(String.raw`assert.equal(Number(fields[1]), 1`);
present(String.raw`assert.equal(Number(fields[35]), os.constants.signals.SIGCHLD`);
present(String.raw`const pid = fs.readFileSync('/verify/run/qualification-clone-pid', 'utf8').trim();`);
const num = (v) => Number.isNaN(v) ? null : (v === Infinity ? 'Infinity' : (v === -Infinity ? '-Infinity' : v));
const inputs = JSON.parse(fs.readFileSync(0, 'utf8'));
const out = inputs.map((s) => {
  let mount;
  try {
    const found = s.split('\n').map((line) => line.trim().split(/\s+/)).find((fields) => fields[4] === '/verify/copy');
    mount = found ? found[5].split(',') : null;
  } catch (error) {
    mount = 'THROW';
  }
  const fields = s.slice(s.lastIndexOf(') ') + 2).trim().split(/\s+/);
  return {
    initCaps: re.initCaps.test(s), uid1003: re.uid1003.test(s), gid1003: re.gid1003.test(s),
    groups: re.groups.test(s), nnp: re.nnp.test(s), fd: re.fd.test(s), uid0: re.uid0.test(s),
    pid: re.pid.test(s.trim()),
    zero: ['CapInh', 'CapPrm', 'CapEff', 'CapAmb'].map((f) => zero(f).test(s)),
    mount,
    stat: [num(Number(fields[1])), num(Number(fields[3])), num(Number(fields[35]))],
  };
});
process.stdout.write(JSON.stringify(out));
