'use strict';
// Oracle for tests/qualify.rs: runs core's own code-sandbox/tests/native-verifier-assertions.cjs over
// the cases file and prints one verdict per case ({ ok, message }). Test-only; never shipped.
const fs = require('node:fs'), path = require('node:path');
const [core, casesFile] = process.argv.slice(2);
const { assertRefusal, assertNotAdmitted, assertFinalAdmission } =
  require(path.join(core, 'code-sandbox/tests/native-verifier-assertions.cjs'));
const cases = JSON.parse(fs.readFileSync(casesFile, 'utf8'));
const verdicts = cases.map((c) => {
  try {
    if (c.fn === 'refusal') assertRefusal(c.mode, JSON.parse(c.result));
    else if (c.fn === 'final') assertFinalAdmission(JSON.parse(c.receipt), c.nonce, c.count);
    else if (c.fn === 'notAdmitted') assertNotAdmitted(c.dir);
    else throw Error('unknown oracle case');
    return { ok: true };
  } catch (error) {
    return { ok: false, message: String(error.message).split('\n')[0] };
  }
});
process.stdout.write(JSON.stringify(verdicts));
