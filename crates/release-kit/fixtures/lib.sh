# shellcheck shell=bash
# deploy/release-kit/lib.sh: helpers shared by the release kit scripts (sourced, never run). See README.md.
# Every time a kit script prints or records is taken from the clock here (`date -u`), never written by hand (#2632).

kit_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
kit_stamp() { date -u +%Y%m%dT%H%M%SZ; }
kit_epoch() { date -u +%s; }
log() { echo "[$(date -u +%H:%M:%SZ)] $*"; }

# Every key a kit.conf may hold (one kit.conf serves every script of a release kit; README.md describes each).
KIT_CONF_KEYS="APPDATA COMPOSE_DIR PROJECT FLIPS_DIR GATE WEB EGRESS WEB_URL WEB_ANCHOR_KEY WEB_VERSION WEB_IMAGE RELEASE_ID RELEASE_VERSION ROLLBACK_VERSION ROLLBACK_IMAGE RELEASE_KEYS PREFLIGHT_FILES TARGET_TREE DIARY DIARY_VERSION DIARY_IMAGE DIARY_OLD_TAG DIARY_OLD_IMAGE DIARY_STATE DIARY_FLIPS_DIR BACKUP_ROOT DIARY_BACKUP_PREFIX DIARY_HEALTH_URL"
# kit_conf <file>: reads KEY=VALUE lines of a kit.conf (never sourced: no shell runs from it) into
# CONF_<KEY> variables. Blank lines and # comments are skipped; an unknown key, a repeated key or a value with a
# character outside [A-Za-z0-9_./:@+,-] is refused, so a path or id can never carry a command.
kit_conf() {
  local file=$1 line k v allowed=" $KIT_CONF_KEYS " seen=" "
  for k in $KIT_CONF_KEYS; do unset "CONF_$k"; done   # nothing from the caller's environment counts as configuration
  [ -f "$file" ] || { echo "kit_error=conf_missing:$file"; return 1; }
  while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in '' | '#'*) continue ;; esac
    [[ "$line" =~ ^([A-Z][A-Z0-9_]*)=([A-Za-z0-9_./:@+,-]*)$ ]] || { echo "kit_error=conf_line_unreadable"; return 1; }
    k=${BASH_REMATCH[1]}; v=${BASH_REMATCH[2]}
    [[ "$allowed" == *" $k "* ]] || { echo "kit_error=conf_key_unknown:$k"; return 1; }
    [[ "$seen" != *" $k "* ]] || { echo "kit_error=conf_key_repeated:$k"; return 1; }
    seen="$seen$k "
    printf -v "CONF_$k" '%s' "$v"
  done <"$file"
  return 0
}

# kit_clock <forward|rollback>: no kit step inside the nightly backup window (04:00-04:30 America/New_York); forward
# steps also never 08:00-09:30Z (the host's maintenance window). Prints <prefix>_error=... and returns 1 inside one.
kit_clock() {
  local hm u
  hm=$(TZ=America/New_York date +%H%M)
  if ((10#$hm >= 400 && 10#$hm < 430)); then echo "${KIT_PREFIX:-kit}_error=window_new_york_$hm"; return 1; fi
  [ "$1" = rollback ] && return 0
  u=$(date -u +%H%M)
  if ((10#$u >= 800 && 10#$u < 930)); then echo "${KIT_PREFIX:-kit}_error=window_utc_$u"; return 1; fi
  return 0
}

# kit_running <name...>: how many shell processes run one of these kit scripts: the shell's script argument (its first
# argument that is not an option; never a `-c` command string) has one of these base names. An editor, a pager or a
# process whose command line merely mentions a name is not counted.
kit_running() {
  ps -eo args | awk -v names=" $* " '$1 ~ /(^|\/)(ba|da)?sh$/ {
    for (i = 2; i <= NF; i++) { if ($i == "-c") next; if ($i == "-o" || $i == "+o" || $i == "-O" || $i == "+O" || $i == "--rcfile" || $i == "--init-file") { i++; continue } if ($i !~ /^[-+]/) break }
    if (i > NF) next; b = $i; sub(/^.*\//, "", b); if (index(names, " " b " ")) n++
  } END { print n + 0 }'
}

# .env helpers. env_get <file> <key>: the value of the first KEY= line, or '-' when there is none.
env_get() { awk -v k="$2" 'index($0, k "=") == 1 { print substr($0, length(k) + 2); f = 1; exit } END { if (!f) print "-" }' "$1"; }
# env_put <file> <key> <value|-> : the file with KEY's line replaced (or appended, or removed for '-'), on stdout.
env_put() {
  if [ "$3" = - ]; then awk -v k="$2" 'index($0, k "=") != 1' "$1"
  elif [ "$(env_get "$1" "$2")" = - ]; then cat "$1"; printf '%s=%s\n' "$2" "$3"
  else awk -v k="$2" -v v="$3" 'index($0, k "=") == 1 { print k "=" v; next } { print }' "$1"; fi
}
# env_keys_differing <a> <b>: key names whose lines differ between two .env files (sorted, one per line; a line that is
# not KEY=... is reported as (non-key-line)). Never prints a value.
env_keys_differing() {
  diff <(LC_ALL=C sort "$1") <(LC_ALL=C sort "$2") | grep -E '^[<>]' \
    | sed -E 's/^[<>] ([A-Za-z_][A-Za-z0-9_]*)=.*/\1/; t; s/^[<>] .*/(non-key-line)/' | LC_ALL=C sort -u || true
}

# The dry-run gate (#2632): a DRY run records a digest of exactly what the real run would write; the real run needs that
# digest's first 12 characters in CONFIRM_DRY, from a DRY at least 60 and at most 3600 seconds old, over byte-identical
# inputs; a confirmation works once. So a dry run and the real run can never be chained in one command line: somebody
# has to read the dry run and come back. Only removals (rollbacks to absent) do without it. The ages are fixed (no
# environment override).
KIT_DRY_MIN_AGE=60; KIT_DRY_MAX_AGE=3600
kit_digest() { cat "$@" | sha256sum | cut -c1-64; }
kit_dry_record() {  # kit_dry_record <state dir> <scope> <digest>
  install -d -m 0700 "$1/dry"; printf '%s %s\n' "$(kit_epoch)" "$3" >"$1/dry/$2"
  echo "DRY recorded at $(kit_now): to run it for real, read the diff above, wait at least $KIT_DRY_MIN_AGE s, then run the same command again with CONFIRM_DRY=${3:0:12} in front (valid for $KIT_DRY_MAX_AGE s while nothing changes)"
}
kit_dry_check() {  # kit_dry_check <state dir> <scope> <digest>: returns 0 when a matching, aged DRY exists
  local f="$1/dry/$2" at dg age
  [ -n "${CONFIRM_DRY:-}" ] || { echo "${KIT_PREFIX:-kit}_error=dry_run_first (run with DRY=1, read it, then CONFIRM_DRY=<digest>)"; return 1; }
  [ -f "$f" ] || { echo "${KIT_PREFIX:-kit}_error=no_dry_run_recorded"; return 1; }
  read -r at dg <"$f"
  [ "$dg" = "$3" ] && [ "${CONFIRM_DRY}" = "${3:0:12}" ] || { echo "${KIT_PREFIX:-kit}_error=dry_run_digest_differs (the files changed since the DRY, or another command): run DRY=1 again"; return 1; }
  age=$(($(kit_epoch) - at))
  [ "$age" -ge "$KIT_DRY_MIN_AGE" ] || { echo "${KIT_PREFIX:-kit}_error=dry_run_too_recent_${age}s (read it first; at least $KIT_DRY_MIN_AGE s)"; return 1; }
  [ "$age" -le "$KIT_DRY_MAX_AGE" ] || { echo "${KIT_PREFIX:-kit}_error=dry_run_too_old_${age}s"; return 1; }
  rm -f "$f"; return 0
}

# Compose override lines of one service's environment list (`      KEY: ${KEY:-}`).
ovr_line() { printf '      %s: ${%s:-}' "$1" "$1"; }
# ovr_block <file> <service>: the lines of that service's block (top-level service keys are indented two spaces).
ovr_block() { awk -v s="$2:" '/^  [A-Za-z0-9_-]+:/ { cur = $1 } cur == s' "$1"; }
# ovr_drop <file> <service> <key>: the file without KEY's switch line in that service's block, on stdout.
ovr_drop() { awk -v s="$2:" -v l="$(ovr_line "$3")" '/^  [A-Za-z0-9_-]+:/ { cur = $1 } !(cur == s && $0 == l)' "$1"; }

# The Diary switches: the four DIARY_RUST_* keys and the native leaf selectors (*_IMPL). diary-switch.sh accepts only
# these; rollback-diary.sh removes all of them when the image goes back (#2636).
diary_leaves() { echo DIARY_CORPUS_WRITE_IMPL DIARY_CORPUS_PARSE_IMPL DIARY_SCORE_GAP_IMPL DIARY_TEMPORAL_FOCUS_IMPL DIARY_ENTITY_FOCUS_IMPL DIARY_INDEX_TRANSFORM_IMPL DIARY_STORAGE_BACKOFF_IMPL DIARY_BACKUP_IMPL DIARY_BACKUP_FORMAT_IMPL WORKSPACE_EXPORT_IMPL WORKSPACE_IMPORT_APPLY_IMPL WORKSPACE_RULES_IMPL WORKSPACE_RESTORE_VERIFY_IMPL; }
diary_switch_keys() { echo DIARY_RUST_ANSWER DIARY_RUST_INDEX DIARY_RUST_ROUTES DIARY_RUST_WRITES "$(diary_leaves)"; }

# diary_idle <container>: no write or exchange in the last 3 minutes besides the web's storage-backup posts, and between
# two of those posts (the web posts about every 2 minutes: the last one 10-80 s ago, or none in 150 s).
# Fails closed: a log that cannot be read is never idle.
diary_idle() { local w last age l3 l150
  l3=$(docker logs --since 3m "$1" 2>&1) && l150=$(docker logs --timestamps --since 150s "$1" 2>&1) || { echo "idle check: the Diary log could not be read"; return 1; }
  w=$(grep -E '"(POST|PUT|DELETE|PATCH) /' <<<"$l3" | grep -vc 'POST /api/storage-backup' || true)
  last=$(grep 'POST /api/storage-backup' <<<"$l150" | tail -1 | cut -d' ' -f1)
  age=999; [ -z "$last" ] || age=$(( $(kit_epoch) - $(date -u -d "$last" +%s) ))
  echo "idle check: diary_writes3m=$w last_backup_post_age=${age}s"; [ "$w" = 0 ] && [ "$age" -ge 10 ] && { [ "$age" -le 80 ] || [ "$age" = 999 ]; }; }
# diary_manifest <dir> <out-prefix>: names, types, modes, sizes and sha256 of a Diary data tree (never contents).
diary_manifest() {
  (cd "$1" && find . -printf '%y %m %s %P\n' | LC_ALL=C sort -k4 >"$2.ls" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0r sha256sum >"$2.sha")
}

# Which side of a release reads a web switch (#2808, #2686): web-switches.txt's third column, front | core | both. It is
# checked against CODE lines only (kit_code_lines: no comment line or block, no trailing // comment, nothing from a Rust
# file's first top-level #[cfg(test)] mod on, as the assembler's code_body reads) and never a test file:
#   front  rs/bins/noevia-server/src and rs/crates/*/src, *.rs, without tests.rs files and tests/ directories, the key
#          as a string literal ("KEY"); other binaries (bins/web-supervisor, bins/noevia-diary, ...) do not count.
#   core   core/server, *.cjs *.js *.mjs, without *.test.* / *.spec.* files and test(s)/ directories, the key as a
#          string literal ('KEY', "KEY", `KEY`) or a property (env.KEY, process.env.KEY).
# kit_code_lines <file> [js]: the code lines of a file (js: ' and ` quote strings too, for the trailing-comment cut).
# Callers read its whole output (grep >/dev/null, never grep -q): an early exit would fail the pipe under pipefail.
kit_code_lines() {
  [ -f "$1" ] || return 0
  awk -v js="${2:-0}" '
    function cut(l,   i, c, q, o) { q = ""; o = ""
      for (i = 1; i <= length(l); i++) { c = substr(l, i, 1)
        if (q != "") { o = o c; if (c == "\\") { i++; o = o substr(l, i, 1) } else if (c == q) q = ""; continue }
        if (c == "\"" || (js && (c == "\x27" || c == "`"))) { q = c; o = o c; continue }
        if (c == "/" && substr(l, i + 1, 1) == "/") break
        o = o c }
      return o }
    # a top-level test module ends the file; a declared one (`mod x;`, its own file) is only skipped (kit_rs_test_file)
    function testmod(l) { if (cut(l) ~ /;[ \t]*$/) return 1; exit }
    block { if (index($0, "*/")) block = 0; next }
    /^#\[cfg\(test\)\]/ { r = $0; sub(/^#\[cfg\(test\)\][ \t]*/, "", r)
      if (r ~ /^(pub(\([a-z]+\))? )?mod[ \t]/) { testmod(r); next } if (r == "") { pend = 1; next } }
    pend && /^[ \t]*#\[/ { next }
    pend { pend = 0; if ($0 ~ /^(pub(\([a-z]+\))? )?mod[ \t]/) { testmod($0); next } }
    { line = $0; sub(/^[ \t]+/, "", line) }
    line ~ /^\/\// { next }
    line ~ /^\/\*/ { if (!index(line, "*/")) block = 1; next }
    { print cut($0) }
  ' "$1"
}
# kit_rs_test_file <file>: 0 when the Rust file is a module its parent declares under #[cfg(test)] (`mod x;` in
# lib.rs/main.rs/mod.rs beside it, or in the <dir>.rs whose module directory holds it; attributes may come between).
kit_rs_test_file() { local f=$1 d n p
  case "$f" in */mod.rs) d=${f%/mod.rs}; n=${d##*/}; d=${d%/*} ;; *) d=${f%/*}; n=${f##*/}; n=${n%.rs} ;; esac
  [[ "$n" =~ ^[A-Za-z0-9_]+$ ]] || return 1
  for p in "$d/lib.rs" "$d/main.rs" "$d/mod.rs" "$d.rs"; do
    [ -f "$p" ] && [ "$p" != "$f" ] || continue
    awk -v n="$n" 'BEGIN { m = "^[ \t]*(pub(\\([a-z]+\\))? )?mod[ \t]+" n "[ \t]*;([ \t]*//.*)?$" }
      /^[ \t]*#\[cfg\(test\)\]/ { r = $0; sub(/^[ \t]*#\[cfg\(test\)\][ \t]*/, "", r); if (r ~ m) { f = 1; exit } if (r == "") pend = 1; next }
      pend && /^[ \t]*#\[/ { next }
      pend { pend = 0; if ($0 ~ m) { f = 1; exit } }
      END { exit !f }' "$p" && return 0
  done; return 1; }
# kit_side_reads <tree> <key> <front|core>: 0 when a code line of that side of the tree reads KEY (see above).
kit_side_reads() {
  local t=$1 k=$2 f
  [[ "$k" =~ ^[A-Z][A-Z0-9_]*$ ]] || return 1
  case "$3" in
    front) while IFS= read -r -d '' f; do ! kit_rs_test_file "$t/$f" || continue; kit_code_lines "$t/$f" 0 | grep -F -- "\"$k\"" >/dev/null && return 0
           done < <(cd "$t" 2>/dev/null && find rs/bins/noevia-server/src rs/crates/*/src -type f -name '*.rs' ! -name tests.rs ! -path '*/tests/*' -print0 2>/dev/null | xargs -0r grep -lZF -- "$k" 2>/dev/null) ;;
    core)  while IFS= read -r -d '' f; do kit_code_lines "$t/$f" 1 | grep -E -- "[\"'\`]$k[\"'\`]|(^|[^A-Za-z0-9_\$])env\\.$k([^A-Za-z0-9_\$]|\$)" >/dev/null && return 0
           done < <(cd "$t" 2>/dev/null && find core/server -type f \( -name '*.cjs' -o -name '*.js' -o -name '*.mjs' \) ! -name '*.test.*' ! -name '*.spec.*' ! -path '*/test/*' ! -path '*/tests/*' ! -path '*/__tests__/*' ! -path '*/node_modules/*' -print0 2>/dev/null | xargs -0r grep -lZF -- "$k" 2>/dev/null) ;;
  esac
  return 1
}
# kit_reads_sides <tree> <key>: which sides read KEY: front, core, both or none.
kit_reads_sides() { local fr=0 co=0; kit_side_reads "$1" "$2" front && fr=1; kit_side_reads "$1" "$2" core && co=1
  case "$fr$co" in 11) echo both ;; 10) echo front ;; 01) echo core ;; *) echo none ;; esac; }
# kit_reads <tree> <key> <front|core|both>: 0 when every side named reads KEY (an unknown side never does).
kit_reads() { case "$3" in front | core) kit_side_reads "$1" "$2" "$3" ;; both) kit_side_reads "$1" "$2" front && kit_side_reads "$1" "$2" core ;; *) return 1 ;; esac; }
# kit_row_holds <tree> <switch-code.txt> <key>: every switch-code.txt row of KEY holds in the tree: the file is there and,
# when the row names a string, one of its code lines carries it.
kit_row_holds() { local k p s js
  while read -r k p s || [ -n "$k" ]; do
    case "$k" in '' | '#'*) continue ;; esac; [ "$k" = "$3" ] || continue
    [ -f "$1/$p" ] || return 1; [ -n "$s" ] || continue
    js=0; case "$p" in *.cjs | *.js | *.mjs) js=1 ;; esac
    kit_code_lines "$1/$p" "$js" | grep -F -- "$s" >/dev/null || return 1
  done <"$2"; return 0; }
