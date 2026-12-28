#!/usr/bin/env bash
# PostToolUse hook: after a commit, warn if the build folder has outgrown its limit.
#
# A full gate leaves tens of gigabytes in `target/`, and stale artefacts pile up after a version or toolchain change
# until the disk fills in the middle of a build. Measuring it reads every folder's metadata, so it happens once per
# commit rather than continuously. It only reports: clearing the folder under a running build would break that build.
#
# CONTEXTOS_TARGET_LIMIT_GB overrides the limit. A payload that cannot be read is ignored.
set -uo pipefail

limit_gb="${CONTEXTOS_TARGET_LIMIT_GB:-50}"
[[ "${limit_gb}" =~ ^[0-9]+$ ]] || {
  printf 'CONTEXTOS_TARGET_LIMIT_GB must be a whole number of gigabytes, not "%s".\n' "${limit_gb}" >&2
  exit 2
}

payload="$(cat)"
tool="$(jq -r '.tool_name // empty' <<<"${payload}" 2>/dev/null)"
if [[ "${tool}" != *git_commit ]]; then
  command="$(jq -r '.tool_input.command // empty' <<<"${payload}" 2>/dev/null)"
  grep -qE '(^|[^[:alnum:]_-])git([[:space:]]+[^;&|[:space:]]+)*[[:space:]]+commit([[:space:]]|$)' \
    <<<"${command}" || exit 0
fi

target="${CARGO_TARGET_DIR:-${CLAUDE_PROJECT_DIR:-.}/target}"
[[ -d "${target}" ]] || exit 0
used_gb="$(du -s --block-size=1G "${target}" 2>/dev/null | cut -f1)"
[[ "${used_gb}" =~ ^[0-9]+$ ]] || exit 0

if ((used_gb > limit_gb)); then
  printf 'The build folder %s holds %s GB, over its %s GB limit. Once no build is running, clear it with "cargo clean".\n' \
    "${target}" "${used_gb}" "${limit_gb}" >&2
  exit 2
fi
exit 0
