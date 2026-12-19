#!/bin/sh
# Demo `command` origin in plain POSIX sh: no jq, because the capture image has none.
# File names here are ours and contain no characters that need JSON escaping.
set -eu
root="$(cd "$(dirname "$0")/data" && pwd)"
id="${2:-}"; id="${id#/}"

describe() {
  when=$(date -u -d "@$(stat -c %Y "$root/$1")" +%Y-%m-%dT%H:%M:%SZ)
  if [ -d "$root/$1" ]; then
    printf '{"Branch":{"name":"%s","id":"%s","meta":{"size":null,"content_type":null,"modified":"%s","extra":{}},"children":null}}' "$(basename "$1")" "$1" "$when"
  else
    printf '{"Leaf":{"name":"%s","id":"%s","meta":{"size":%s,"content_type":null,"modified":"%s","extra":{}}}}' "$(basename "$1")" "$1" "$(stat -c %s "$root/$1")" "$when"
  fi
}

case "$1" in
  get) describe "$id" ;;
  list)
    printf '['; comma=
    for f in "$root/$id"/*; do
      [ -e "$f" ] || continue
      printf '%s' "$comma"; describe "${f#"$root"/}" | sed 's|"id":"/|"id":"|'; comma=,
    done
    printf ']' ;;
esac
