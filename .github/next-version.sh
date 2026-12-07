#!/usr/bin/env bash
# Usage: next-version.sh CARGO_VERSION [TAG...]
# Prints MAJOR.MINOR.(highest vMAJOR.MINOR.<n> tag patch + 1), or .0 if none.
set -eu
ver=${1:?usage: next-version.sh CARGO_VERSION [TAG...]}
shift
base=${ver%%[-+]*}   # drop -dev and +build
if ! [[ $base =~ ^([0-9]+)\.([0-9]+)(\.|$) ]]; then
  echo "no MAJOR.MINOR in version '$ver'" >&2
  exit 1
fi
mm="${BASH_REMATCH[1]}.${BASH_REMATCH[2]}"
next=0
for t in "$@"; do
  if [[ $t =~ ^v${mm//./\\.}\.([0-9]+)$ ]] && ((10#${BASH_REMATCH[1]} >= next)); then
    next=$((10#${BASH_REMATCH[1]} + 1))
  fi
done
echo "$mm.$next"
