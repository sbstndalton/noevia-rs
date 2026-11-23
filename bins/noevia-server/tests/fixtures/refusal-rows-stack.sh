#!/bin/sh
# Records one stack's answers for refusal-rows-record.cjs (the port-9 refusal table oracle). Run on the build host
# (pcrun, cwd = the rs checkout that owns tools/front). One stack: replay-front.sh with the front binary and the paired
# Node core (noevia-core at contracts/http/front-core.ref) behind it, the recorder, then the stack is stopped.
# usage: refusal-rows-stack.sh <rs checkout> <front binary> <paired core checkout> <recorder checkout> <out.json> <label>
set -u
rs="$1"; bin="$2"; core="$3"; rec="$4"; out="$5"; label="$6"
export TMPDIR="${TMPDIR:-/cache/tmp}"
data="$(mktemp -d "$TMPDIR/rr-data.XXXXXX")"
log="$TMPDIR/rr-$label.log"
[ -x "$bin" ] || { echo "refusal-rows-stack: missing binary $bin" >&2; exit 2; }
[ -d "$core" ] || { echo "refusal-rows-stack: missing core $core" >&2; exit 2; }
cd "$rs" || exit 2
export NOEVIA_REPLAY_NATIVE_MOVE_START="${NOEVIA_REPLAY_NATIVE_MOVE_START:?}"
UI_DATA_DIR="$data" UI_PORT=18021 setsid sh tools/front/replay-front.sh "$core" "$bin" > "$log" 2>&1 &
pid=$!
i=0
until curl -fsS -o /dev/null http://127.0.0.1:18021/api/ready 2>/dev/null; do
  i=$((i+1)); [ $i -gt 120 ] && { echo "refusal-rows-stack: $label not ready (see $log)" >&2; kill -- -$pid 2>/dev/null; exit 3; }
  sleep 1
done
node "$rec/bins/noevia-server/tests/fixtures/refusal-rows-record.cjs" http://127.0.0.1:18021 "$data" "$rec/bins/noevia-server/tests/fixtures/refusal-rows-node.json" "$out"
rc=$?
kill -- -$pid 2>/dev/null; sleep 2; kill -9 -- -$pid 2>/dev/null
echo "refusal-rows-stack: $label recorder exit $rc"
exit $rc
