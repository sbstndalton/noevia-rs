'use strict';
// Records core's /internal/preset-read/facts answers (server/rust-preset-read-bridge.cjs over a real
// createPresetStore) for synthetic preset files. Usage: node tools/record-preset-facts.cjs <core checkout> <out.json>
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const core = path.resolve(process.argv[2]);
const { createPresetStore } = require(path.join(core, 'server/llamacpp-presets.cjs'));
const { createPresetReadBridge, PATH } = require(path.join(core, 'server/rust-preset-read-bridge.cjs'));

async function ask(manager, model) {
  let out;
  const bridge = createPresetReadBridge({
    secret: 's', manager: () => manager, readJson: async () => ({ model }),
    json: (_r, status, body) => { out = { status, body }; },
  });
  await bridge({ url: PATH, method: 'POST', socket: { remoteAddress: '127.0.0.1' }, headers: { 'x-noevia-store-token': 's' } }, {});
  return out;
}
const bigLine = 'x'.repeat(1024 * 1024 + 10);
const files = [
  ['plain', '[*]\nparallel=2\n[m]\nc=4096\nmodel=/private/synthetic.gguf\n', 'm'],
  ['missing-section', '[*]\nparallel=2\n[m]\nc=4096\n', 'other'],
  ['aliases-and-spacing', '  [qa-a] ; note\n ngl = 99 \nctk=q8_0\nunknown-key=1\nLLAMA_ARG_CTX_SIZE=8192\nc=2048\n[*]\nnp=3\n', 'qa-a'],
  ['no-defaults', '[m]\nc=1\n', 'm'],
  ['crlf', '[*]\r\nparallel=2\r\n[m]\r\nc=4096\r\n', 'm'],
  ['empty-file', '', 'm'],
  ['empty-model', '[*]\nparallel=2\n', ''],
  ['unicode-lossy', '[m]\nmodel=/syénthetic.gguf\nc=7\n', 'm'],
  ['duplicate-section', '[m]\nc=1\n[m]\nc=2\n', 'm'],
  ['oversized', '[m]\n#' + bigLine + '\n', 'm'],
];
(async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'preset-facts-'));
  const cases = [];
  for (const [name, text, model] of files) {
    const file = path.join(dir, `${name}.ini`);
    fs.writeFileSync(file, text);
    cases.push({ name, setup: 'file', text, model, answer: await ask({ presetFacts: createPresetStore(file).get }, model) });
  }
  const sub = path.join(dir, 'a-directory.ini'); fs.mkdirSync(sub);
  cases.push({ name: 'nonregular-directory', setup: 'directory', model: 'm', answer: await ask({ presetFacts: createPresetStore(sub).get }, 'm') });
  const link = path.join(dir, 'link.ini'); fs.writeFileSync(path.join(dir, 't.ini'), '[m]\nc=1\n'); fs.symlinkSync(path.join(dir, 't.ini'), link);
  cases.push({ name: 'nonregular-symlink', setup: 'symlink', model: 'm', answer: await ask({ presetFacts: createPresetStore(link).get }, 'm') });
  cases.push({ name: 'read-failed-absent-file', setup: 'absent', model: 'm', answer: await ask({ presetFacts: createPresetStore(path.join(dir, 'nope.ini')).get }, 'm') });
  cases.push({ name: 'unconfigured', setup: 'unconfigured', model: 'm', answer: await ask({ presetFacts: () => null }, 'm') });
  cases.push({ name: 'unavailable', setup: 'unavailable', model: 'm', answer: await ask({}, 'm') });
  fs.rmSync(dir, { recursive: true, force: true });
  fs.writeFileSync(process.argv[3], JSON.stringify(cases, null, 1) + '\n');
})();
