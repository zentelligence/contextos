#!/usr/bin/env bash
# Exercise the glibc floor check against recorded `objdump -p` output, through a stand-in `objdump`.
set -euo pipefail

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
fixture_dir="$(mktemp -d)"
trap 'rm -rf -- "${fixture_dir}"' EXIT
mkdir -p "${fixture_dir}/tools"

# Prints the file it is asked about, so each fixture "binary" is the output objdump would give for it.
cat >"${fixture_dir}/tools/objdump" <<'STUB'
#!/usr/bin/env bash
[[ "$1" == "-p" ]] || exit 2
grep -q 'not an object' "${@: -1}" && exit 1
cat "${@: -1}"
STUB
chmod +x "${fixture_dir}/tools/objdump"

write_binary() {
  local name="$1" version
  shift
  {
    printf 'Version References:\n  required from libc.so.6:\n'
    for version in "$@"; do
      printf '    0x069691b9 0x00 04 %s\n' "${version}"
    done
  } >"${fixture_dir}/${name}"
}

run_check() {
  (cd "${fixture_dir}" && PATH="${fixture_dir}/tools:${PATH}" \
    bash "${script_dir}/check-glibc-floor.sh" "$@") >"${fixture_dir}/output" 2>&1
}

assert_passes() {
  local reason="$1"
  shift
  if ! run_check "$@"; then
    printf 'expected the check to pass: %s\n' "${reason}" >&2
    cat "${fixture_dir}/output" >&2
    exit 1
  fi
}

assert_rejects() {
  local reason="$1" message="$2"
  shift 2
  if run_check "$@"; then
    printf 'expected the check to fail: %s\n' "${reason}" >&2
    exit 1
  fi
  if ! grep -qF -- "${message}" "${fixture_dir}/output"; then
    printf 'expected "%s" in the output: %s\n' "${message}" "${reason}" >&2
    cat "${fixture_dir}/output" >&2
    exit 1
  fi
}

write_binary at-floor GLIBC_2.2.5 GLIBC_2.39 GLIBC_2.4
write_binary above-floor GLIBC_2.2.5 GLIBC_2.43 GLIBC_2.39
write_binary other-libraries GLIBC_2.17 GLIBCXX_3.4.31 CXXABI_1.3.15 GLIBC_ABI_DT_RELR
write_binary no-versions
printf 'not an object\n' >"${fixture_dir}/unreadable"

assert_passes 'a binary needing exactly the floor runs on it' 2.39 at-floor
assert_passes 'versions compare by number, so 2.4 is older than 2.39' 2.39 at-floor other-libraries
assert_rejects 'a newer requirement cannot start on the floor' 'above-floor needs glibc 2.43' 2.39 above-floor
assert_rejects 'one bad binary fails the set' 'above-floor needs glibc 2.43' 2.39 at-floor above-floor other-libraries
assert_rejects 'a binary with no glibc requirement was not really checked' 'no-versions' 2.39 no-versions
assert_rejects 'a file objdump cannot read was not checked' 'unreadable' 2.39 unreadable
assert_rejects 'a missing file was not checked' 'absent' 2.39 absent
assert_rejects 'a malformed floor is refused' 'usage:' latest at-floor
assert_rejects 'a check of nothing is refused' 'usage:' 2.39

printf 'glibc floor checks passed.\n'
