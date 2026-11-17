#!/usr/bin/env bash
# Hermetic stand-in for `docker` in the qualification tests (tests/qualify.rs): it logs every call
# (arguments separated by 0x1f, one call per line) and answers from files in $FAKE_DOCKER_STATE.
# Nothing here starts a container. $FAKE_DOCKER_FAULT injects one failure (privileged, fewtasks,
# client-exit, top-error).
set -u
S="$FAKE_DOCKER_STATE"; F="${FAKE_DOCKER_FAULT:-}"
# One write per call: the client's `run` and the first `top` are logged by two processes at once, and
# a line written in two pieces would be split by the other's.
printf '%s\n' "$(printf '%s\037' "$@")" >> "$S/log"
case "$1" in
compose)
  for a in "$@"; do
    case "$a" in
      up) n=$(find "$S" -maxdepth 1 -name 'config-*' | wc -l); cp "$5" "$S/config-$n.json"; cp "$5" "$S/current.json"
          rm -f "$S/stopped";;
      ps) echo "cid-$3";;
    esac
  done;;
inspect)
  priv=false; [ "$F" = privileged ] && priv=true
  run=true; [ -e "$S/stopped" ] && run=false
  printf '[{"Config":{"User":"0:0"},"HostConfig":{"ReadonlyRootfs":true,"NetworkMode":"none","Privileged":%s,"CapAdd":["CAP_SETUID","setgid"],"CapDrop":["ALL"],"PortBindings":{},"PidsLimit":256,"Memory":2147483648,"NanoCpus":2000000000},"Mounts":[{"Destination":"/workspaces","Type":"bind","RW":false},{"Destination":"/run/noevia-verify","Type":"volume","RW":true},{"Destination":"/qualification/clone-fixture","Type":"bind","RW":false}],"State":{"Running":%s,"OOMKilled":false}}]\n' "$priv" "$run";;
top)
  [ -e "$S/stopped" ] && { echo "container is not running" >&2; exit 1; }
  [ "$F" = top-error ] && { echo "top failed" >&2; exit 1; }
  echo "PID PPID UID COMMAND"; echo "1 0 0 /usr/local/libexec/noevia/code-verify-native"
  if [ -e "$S/client-running" ]; then
    echo "9 1 1003 node verify.cjs"; n=260; [ "$F" = fewtasks ] && n=10
    for ((i = 0; i < n; i++)); do echo "$((100 + i)) 9 1003 sleep 1"; done
  fi;;
kill) touch "$S/stopped";;
wait) touch "$S/stopped"
  if grep -q '"VERIFY_TEST_USER":"1003:0"' "$S/current.json"; then echo 1; else echo 0; fi;;
cp) printf 'fixture\n' > "$3";;
run)
  case " $* " in
  *" --interactive "*)
    mode="${*: -2:1}"
    touch "$S/client-running"
    if [ "$mode" = disconnect ]; then read -r -t 10 _ || true; fi
    # Stay up for several 100 ms polls, and after a TERM for at least one more, so the call log
    # does not depend on timing once repeated polls are folded.
    if [ "$mode" = shutdown ]; then
      for ((i = 0; i < 100; i++)); do [ -e "$S/stopped" ] && break; sleep 0.1; done
    fi
    sleep 0.6
    rm -f "$S/client-running"
    [ "$F" = client-exit ] && exit 3
    case "$mode" in
      shutdown|malformed|partial|oversized|unconfigured) printf '{"case":"%s"}\n' "$mode";;
      *) printf 'progress\n{"case":"%s","status":"verified","report":true}\n' "$mode";;
    esac;;
  esac;;
logs) echo "synthetic verifier log";;
esac
exit 0
