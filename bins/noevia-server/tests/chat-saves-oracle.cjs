'use strict';
// Test-only Node oracle for the native turn's saves (council p31-1, bins/noevia-server/src/chat_saves.rs and
// crates/server-projects chat_meta.rs). For every case it runs core's own projects.cjs (createProjectStore:
// setChatTitle, chatAutoNamed, their applyChatMeta and getProject) and chat-title.cjs (isDerivedTitle, TITLE_MAX) at
// the checkout given, over a workspace holding the case's projects.json and free-chats.json as core's workspace
// holds them (JSON.parse of the file; no projectsFile/freeChatsFile, so the re-read is the file itself). A save is
// recorded as the file it would write (the last one wins: getProject's heal, then the meta change). Synthetic data
// only (QA- names); no model, no network.
//
//   node bins/noevia-server/tests/chat-saves-oracle.cjs <core-checkout> <out.json>
//
// Deterministic. tests/chat_saves.rs replays tests/fixtures/chat-saves-node.v1.json through chat_saves.rs over a
// temporary data directory (CHAT_SAVES_ORACLE_REQUIRED=1: a missing fixture fails).
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');

const [core, out] = process.argv.slice(2);
if (!core || !out) throw new Error('Usage: node chat-saves-oracle.cjs <core-checkout> <out.json>');
const server = path.join(path.resolve(core), 'server');
const req = (m) => require(path.join(server, m));
const { createProjectStore } = req('projects.cjs');
const chatTitle = req('chat-title.cjs');

// The lines this oracle reproduces beside the module (rust-chat-native.cjs's ops call these exactly); refuse on drift.
const native = fs.readFileSync(path.join(server, 'rust-chat-native.cjs'), 'utf8');
const index = fs.readFileSync(path.join(server, 'index.cjs'), 'utf8');
for (const [file, text, line] of [
  ['rust-chat-native.cjs', native, 'try { autoNamed = chatTitles.autoNamed(list, chat, first) === true; } catch { autoNamed = false; }'],
  ['rust-chat-native.cjs', native, "try { chatTitles.save(list, chat, title, first); } catch { /* the client saves it too */ }"],
  ['index.cjs', index, 'chatTitles: { save: (projectId, chatId, title, firstMessage) => projectStore.setChatTitle(projectId, chatId, title, firstMessage),'],
  ['index.cjs', index, 'autoNamed: (projectId, chatId, firstMessage) => projectStore.chatAutoNamed(projectId, chatId, firstMessage) },'],
]) {
  if (!text.includes(line)) throw new Error(`chat-saves-oracle: ${file} no longer holds: ${line}`);
}

/** One case's workspace, as workspace.cjs holds the files, and the store over it. */
function storeFor(projectsText, freeText) {
  const parsed = JSON.parse(projectsText);
  let free = [];
  if (freeText !== null) { try { const v = JSON.parse(freeText); free = Array.isArray(v) ? v : []; } catch { free = []; } }
  const saved = { projects: null, free: null };
  const ws = {
    revoked: false, userId: 'qa-user', dir: '/nonexistent-qa',
    projects: Array.isArray(parsed.projects) ? parsed.projects : [],
    freeChats: free,
    saveProjects() { saved.projects = JSON.parse(JSON.stringify({ projects: this.projects })); },
    saveFreeChats() { saved.free = JSON.parse(JSON.stringify(this.freeChats)); },
  };
  const store = createProjectStore({
    fs, path, rag: {}, storageClient: {}, documentSources: {}, authService: {},
    currentWorkspace: () => ws, PROJECTS: ws.projects, FREE_CHATS: ws.freeChats,
    PROJECT_ROOT_FOLDER: 'QA', createProjectFolder: async () => 'QA',
  });
  return { store, saved };
}

// ── The cases ──────────────────────────────────────────────────────────────
const FIRSTS = [
  'QA hello',
  '  QA padded first message  ',
  `QA ${'long words here '.repeat(8)}end`,
  `QA ${'x'.repeat(75)}😀tail`,
  '',
];
const TITLES = ['QA Train times', '   QA padded title   ', `QA ${'y'.repeat(70)}`, '　﻿', 'QA 😀 two', `QA ${'z'.repeat(56)}😀`];
const stored = (first) => [
  undefined, null, '', chatTitle.derivedTitle(first), first.slice(0, 80), first.trim(), 'QA my own name', 5,
];

function metaWith(id, title) {
  const m = { id, updatedAt: 1700000000000 };
  if (title !== undefined) m.title = title;
  return m;
}

/** The chat lists around the target meta: [before..., target, after...]. */
const SHAPES = [
  (t) => [t],
  (t) => [null, 0, 'c1', { id: 7 }, t],
  (t) => [t, metaWith('c1', 'QA second copy')],
  (t) => [metaWith('c0', 'QA other'), t],
  () => [metaWith('c0', 'QA other')],
  () => [],
];

const cases = [];
let n = 0;
function add(kind, listId, projectsText, freeText, chatId, title, first) {
  const { store, saved } = storeFor(projectsText, freeText);
  let result;
  try {
    result = kind === 'save' ? store.setChatTitle(listId, chatId, title, first) === true : store.chatAutoNamed(listId, chatId, first) === true;
  } catch {
    result = false; // the op's catch (autoNamed false; a save that threw saved what it saved before)
  }
  cases.push({ n: n++, kind, listId, projects: projectsText, free: freeText, chatId, title, first, result,
    savedProjects: saved.projects, savedFree: saved.free });
}

for (const first of FIRSTS) {
  for (const st of stored(first)) {
    for (const [si, shape] of SHAPES.entries()) {
      const target = metaWith('c1', st);
      const list = shape(target);
      for (const title of (si === 0 ? TITLES : TITLES.slice(0, 2))) {
        // Free list.
        const freeText = JSON.stringify(list);
        const emptyProjects = JSON.stringify({ projects: [] });
        add('save', null, emptyProjects, freeText, 'c1', title, first);
        // A project list, as the only project, after another one, after a null, and a heal project.
        const projects = [
          [{ id: 'proj-qa', name: 'QA', chats: list }],
          [{ id: 'proj-other', name: 'QA other', chats: [] }, { id: 'proj-qa', name: 'QA', chats: list, instructionSkills: {} }],
          [null, { id: 'proj-qa', name: 'QA', chats: list }],
          [{ id: 'cowork-chat-context-qa', routing: 'manual', chats: list }],
        ];
        for (const ps of projects) {
          const pid = ps.some((p) => p && p.id === 'cowork-chat-context-qa') ? 'cowork-chat-context-qa' : 'proj-qa';
          add('save', pid, JSON.stringify({ projects: ps }), null, 'c1', title, first);
        }
        add('save', 'proj-missing', JSON.stringify({ projects: projects[0] }), null, 'c1', title, first);
      }
      // autoNamed: once per list shape and stored title.
      add('autoNamed', null, JSON.stringify({ projects: [] }), JSON.stringify(list), 'c1', '', first);
      add('autoNamed', 'proj-qa', JSON.stringify({ projects: [{ id: 'proj-qa', chats: list }] }), null, 'c1', '', first);
      add('autoNamed', 'proj-qa', JSON.stringify({ projects: [null, { id: 'proj-qa', chats: list }] }), null, 'c1', '', first);
      add('autoNamed', 'cowork-chat-context-qa', JSON.stringify({ projects: [{ id: 'cowork-chat-context-qa', routing: 'manual', chats: list }] }), null, 'c1', '', first);
    }
  }
}
// Odd files: chats not a list, free list not a list or no file, an unknown project.
for (const first of FIRSTS.slice(0, 2)) {
  add('save', 'proj-qa', JSON.stringify({ projects: [{ id: 'proj-qa', chats: 'QA not a list' }] }), null, 'c1', 'QA T', first);
  add('save', null, JSON.stringify({ projects: [] }), JSON.stringify({ id: 'c1' }), 'c1', 'QA T', first);
  add('save', null, JSON.stringify({ projects: [] }), null, 'c1', 'QA T', first);
  add('autoNamed', null, JSON.stringify({ projects: [] }), null, 'c1', '', first);
  add('autoNamed', 'proj-x', JSON.stringify({ projects: [{ id: 'proj-qa', chats: [] }] }), null, 'c1', '', first);
}

const hashes = {};
for (const f of ['projects.cjs', 'chat-title.cjs', 'instruction-skills.cjs', 'rust-chat-native.cjs', 'index.cjs']) {
  hashes[f] = crypto.createHash('sha256').update(fs.readFileSync(path.join(server, f))).digest('hex');
}
fs.writeFileSync(out, `${JSON.stringify({ version: 1, titleMax: chatTitle.TITLE_MAX, hashes, cases }, null, 1)}\n`);
console.log(`chat-saves-oracle: ${cases.length} cases`);
