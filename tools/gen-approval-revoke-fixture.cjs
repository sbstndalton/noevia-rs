#!/usr/bin/env node
'use strict';
// Records core's revoke-on-delete rule for a chat-wide approval grant (noevia-core tests/server/approvals-reference.cjs
// revokeChatGrant, the rule server/rust-approval-registry.cjs asks the front for; the delete hook revokes the
// deleted chat's grant). Usage:
//   node tools/gen-approval-revoke-fixture.cjs <noevia-core checkout> <core sha> > contracts/http/approval-revoke.v1.json
// Synthetic users, chats and scope only. The Rust test (approval_revocation.rs) replays the cases.
const path = require('node:path');
const core = path.resolve(process.argv[2] || '');
const sha = process.argv[3] || 'unknown';
const { createApprovals } = require(path.join(core, 'tests/server/approvals-reference.cjs'));
const { binding } = require(path.join(core, 'tests/server/chat-grant-fixture.cjs'));

const OWNER = '11111111-2222-4333-8444-555555555555', OTHER = '11111111-2222-4333-8444-666666666666', scope = 'space:free';
// A grant is made for each (user, chat) in `grants`; then `revoke` runs in order; `after` is every grant's state.
const defs = [
  { name: 'chat-delete', grants: [[OWNER, 'qa-c1']], revoke: [[OWNER, 'qa-c1']] },
  { name: 'nothing-to-revoke', grants: [[OWNER, 'qa-c1']], revoke: [[OWNER, 'qa-c2']] },
  { name: 'foreign-account', grants: [[OWNER, 'qa-c1']], revoke: [[OTHER, 'qa-c1']] },
  { name: 'second-revoke', grants: [[OWNER, 'qa-c1']], revoke: [[OWNER, 'qa-c1'], [OWNER, 'qa-c1']] },
  { name: 'project-delete-chats', grants: [[OWNER, 'qa-c1'], [OWNER, 'qa-c2'], [OWNER, 'qa-c3']], revoke: [[OWNER, 'qa-c1'], [OWNER, 'qa-c2']] },
  { name: 'canonical-chat-id', grants: [[OWNER, 'qa-c1']], revoke: [[OWNER, 'qa-c1!!']] },
  { name: 'empty-ids', grants: [[OWNER, 'qa-c1']], revoke: [['', 'qa-c1'], [OWNER, ''], [OWNER, '!!']] },
];

(async () => {
  const cases = [];
  for (const def of defs) {
    const approvals = createApprovals();
    const bindings = new Map();
    for (const [i, [user, chat]] of def.grants.entries()) {
      const b = binding(user, chat, scope);
      bindings.set(`${user}:${chat}`, b);
      const ctl = new AbortController();
      const waiting = approvals.awaitApproval({ id: `q${i}`, userId: user, chatId: chat, scope, binding: b, abortSignal: ctl.signal });
      approvals.pendingApprovals.get(`q${i}`).decide('approve_all');
      await waiting;
    }
    const revoked = def.revoke.map(([user, chat]) => approvals.revokeChatGrant(user, chat));
    const after = def.grants.map(([user, chat]) => !!approvals.chatWideApproved(user, chat, scope, bindings.get(`${user}:${chat}`)));
    cases.push({ name: def.name, grants: def.grants, revoke: def.revoke, revoked, after });
  }
  process.stdout.write(`${JSON.stringify({ source: 'noevia-core tests/server/approvals-reference.cjs', core: sha, scope, cases }, null, 2)}\n`);
})();
