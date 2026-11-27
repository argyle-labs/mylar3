#!/usr/bin/env bash
# Search Mylar's Wanted issues one at a time through orca, with long gaps so
# indexers never see a burst. Failed-download handling is switched off only
# while a single issue is being searched, and is always switched back on.
#
#   fetch-missing.sh [-s SERIES]... [-g GAP_SECS] [-t GRAB_TIMEOUT_SECS] [-r] [-n]
#     -s  only this series (exact name, repeatable); default: every Wanted issue
#     -g  pause between issues (default 600)
#     -t  how long to wait for one issue to leave Wanted (default 600)
#     -r  retry releases Mylar marked failed (toggles failed_download_handling)
#     -n  dry run: list what would be searched
#     -m  stop after this many seconds (default 259200 = 3 days)
#   FETCH_DEADLINE (epoch secs), if set, is a hard stop that survives restarts.
set -euo pipefail

endpoint=mylar3
gap=600
grab_timeout=600
retry_failed=0
dry=0
series=()
max_secs=259200
while getopts "s:g:t:rnm:" o; do
  case $o in
    s) series+=("$OPTARG") ;;
    g) gap=$OPTARG ;;
    t) grab_timeout=$OPTARG ;;
    r) retry_failed=1 ;;
    n) dry=1 ;;
    m) max_secs=$OPTARG ;;
    *) sed -n '2,14p' "$0"; exit 2 ;;
  esac
done

log() { printf '%s %s\n' "$(date '+%F %T')" "$*"; }
o() { orca "$@" 2>/dev/null; }

wanted() {
  local out try
  for try in 1 2 3 4 5; do
    if out=$(o mylar3 wanted list "name=$endpoint" limit=1000) && jq -e '.issues' >/dev/null <<<"$out"; then
      jq -c '.issues[]' <<<"$out"
      return 0
    fi
    sleep $((try * 15))
  done
  return 1
}

handling() {
  local try
  for try in 1 2 3 4 5; do
    if o mylar3 configure "name=$endpoint" "failed_download_handling=$1" | jq -e '.verified == true or .in_sync == true' >/dev/null; then
      return 0
    fi
    sleep $((try * 15))
  done
  log "could not verify failed_download_handling=$1, stopping"
  exit 1
}

deadline=$(( $(date +%s) + max_secs ))
if [ -n "${FETCH_DEADLINE:-}" ] && [ "$FETCH_DEADLINE" -lt "$deadline" ]; then deadline=$FETCH_DEADLINE; fi
expired() { [ "$(date +%s)" -ge "$deadline" ]; }

restore() { if [ "$retry_failed" = 1 ]; then handling true; fi; }
trap restore EXIT
trap 'exit 130' INT TERM

filter='.'
if [ ${#series[@]} -gt 0 ]; then
  filter="select(.series as \$n | $(printf '%s\n' "${series[@]}" | jq -R . | jq -sc .) | index(\$n))"
fi

listing=$(wanted) || { log "could not read the Wanted list, stopping"; exit 1; }
mapfile -t todo < <(jq -c "$filter" <<<"$listing")
log "${#todo[@]} wanted issue(s) to search"

n=0
for row in "${todo[@]}"; do
  n=$((n + 1))
  id=$(jq -r .issue_id <<<"$row")
  label="$(jq -r '"\(.series) #\(.issue_number)"' <<<"$row")"
  if expired; then log "time limit reached, stopping"; exit 0; fi
  if [ "$dry" = 1 ]; then log "[$n/${#todo[@]}] would search $label"; continue; fi

  [ "$retry_failed" = 1 ] && handling false
  o mylar3 issue queue "name=$endpoint" "issue_id=\"$id\"" >/dev/null || log "queue call failed for $label"

  result="still Wanted"
  waited=0
  while [ "$waited" -lt "$grab_timeout" ]; do
    sleep 20
    waited=$((waited + 20))
    if ! now=$(wanted); then
      continue
    fi
    if ! jq -e --arg id "$id" 'select(.issue_id == $id)' >/dev/null <<<"$now"; then
      result="grabbed after ${waited}s"
      break
    fi
  done
  [ "$retry_failed" = 1 ] && handling true

  log "[$n/${#todo[@]}] $label: $result"
  if [ "$n" -lt "${#todo[@]}" ]; then
    sleep "$gap"
  fi
done
log "done"
