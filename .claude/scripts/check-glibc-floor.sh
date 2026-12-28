#!/usr/bin/env bash
# Fail if a Linux binary needs a newer glibc than the oldest one a release supports. The dynamic loader refuses to start
# such a binary, and a build silently requires whatever glibc its own host has.
set -euo pipefail

if [[ $# -lt 2 || ! "$1" =~ ^[0-9]+\.[0-9]+$ ]]; then
  printf 'usage: %s <newest allowed glibc, such as 2.39> <binary>...\n' "${0##*/}" >&2
  exit 2
fi

floor="$1"
shift
status=0

for binary in "$@"; do
  if [[ ! -f "${binary}" ]] || ! headers="$(objdump -p "${binary}")"; then
    printf '%s could not be read, so its glibc requirement is unknown.\n' "${binary}" >&2
    status=1
    continue
  fi
  required="$(sed -nE 's/.*[[:blank:]]GLIBC_([0-9]+(\.[0-9]+)+)$/\1/p' <<<"${headers}" | sort -V | tail -n 1)"
  if [[ -z "${required}" ]]; then
    printf '%s names no glibc version, so it is not the dynamically linked binary expected.\n' "${binary}" >&2
    status=1
  elif [[ "$(printf '%s\n' "${required}" "${floor}" | sort -V | tail -n 1)" != "${floor}" ]]; then
    printf '%s needs glibc %s, newer than the supported %s. Build it on an older image.\n' \
      "${binary}" "${required}" "${floor}" >&2
    status=1
  else
    printf '%s needs glibc %s, within the supported %s.\n' "${binary}" "${required}" "${floor}"
  fi
done

exit "${status}"
