#!/bin/bash
# check-switch-rows.sh <release-tree> : checks the kit's switch tables against the code of an assembled release tree
# (the tarball's layout: rs/, core/, ...) before anything ships (#2808). Runs in CI ("Assembled release (pinned repos)")
# on the tree of release/versions.lock, and by hand on any assembled tree. Read only; no host, no container.
#   web-switches.txt  every row is KEY, a value pattern and the side that reads it (front | core | both); the code lines
#                     of the tree must read KEY on exactly that side (lib.sh kit_reads_sides). A mistyped key (read by
#                     nothing) or a wrong side is refused and named. Values are not checked: the reviewer still reads them.
#   switch-code.txt   every row names a web-switches.txt key, and holds in the tree (lib.sh kit_row_holds).
# Prints one line per row and `rows=ok` or `rows=refused`; exit 0, 1 (a row refused) or 64 (unusable input).
set -euo pipefail
HERE=$(cd -- "$(dirname -- "$0")" && pwd); . "$HERE/lib.sh"
T=${1:?release tree}; WS=${KIT_WEB_SWITCHES:-$HERE/web-switches.txt}; SC=${KIT_SWITCH_CODE:-$HERE/switch-code.txt}
[ -d "$T/rs/bins/noevia-server/src" ] && [ -d "$T/core/server" ] || { echo "rows_error=tree_unreadable:$T"; exit 64; }
[ -f "$WS" ] && [ -f "$SC" ] || { echo rows_error=tables_missing; exit 64; }
# a last line without its newline would be skipped by `read` (and still read by switch.sh's awk)
[ -z "$(tail -c1 "$WS")" ] && [ -z "$(tail -c1 "$SC")" ] || { echo rows_error=table_without_final_newline; exit 64; }
bad=0; n=0; seen=" "
while read -r k re side extra; do
  case "$k" in '' | '#'*) continue ;; esac; n=$((n + 1))
  if ! [[ "$k" =~ ^[A-Z][A-Z0-9_]*$ && "$re" == ^*$ && "$side" =~ ^(front|core|both)$ && -z "$extra" ]]; then echo "ROW_UNREADABLE $k (want: KEY ^pattern$ front|core|both)"; bad=1; continue; fi
  [[ "$seen" != *" $k "* ]] || { echo "ROW_DUPLICATE $k"; bad=1; continue; }; seen="$seen$k "
  got=$(kit_reads_sides "$T" "$k")
  if [ "$got" = "$side" ]; then echo "row ok $k side=$side"
  else echo "ROW_WRONG $k declared=$side code_reads=$got$([ "$got" = none ] && echo " (a key nothing reads flips nothing: a typo, or a switch this release's pins do not carry)")"; bad=1; fi
done <"$WS"
m=0
while read -r k p s; do
  case "$k" in '' | '#'*) continue ;; esac; m=$((m + 1))
  [[ "$seen" == *" $k "* ]] || { echo "CODE_ROW_KEY_UNKNOWN $k $p (not a web-switches.txt key)"; bad=1; continue; }
done <"$SC"
for k in $seen; do
  grep -qE "^$k[[:space:]]" "$SC" || continue
  if kit_row_holds "$T" "$SC" "$k"; then echo "code rows ok $k"; else echo "CODE_ROW_FAILS $k (a switch-code.txt row's file or code string is not in the tree)"; bad=1; fi
done
echo "rows=$([ $bad = 0 ] && echo ok || echo refused) web_switch_rows=$n switch_code_rows=$m tree=$T"
[ $bad = 0 ]
