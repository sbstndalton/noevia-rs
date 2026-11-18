# Core oracle for auto-roles-snapshot.json

`cases.json`: synthetic inputs (each read is `{ "value": ... }`, no `value` for one that returns
nothing, or `{ "throws": <code or null> }`) and `AUTO_ROLES_PUBLISH_MS` values. `recorded.json`: what
core wrote for each, with the core commit and the sha256 of `server/rust-auto-roles.cjs` and
`server/published-snapshot.cjs` it was recorded from. Re-record when either changes (from a
noevia-core checkout at that commit, on the N5 builder):

    ~/bin/n5run --with <core> --pull -- 'node crates/auto-roles-snapshot/tests/fixtures/record.cjs <core> <core sha> > crates/auto-roles-snapshot/tests/fixtures/recorded.json'
