#!/usr/bin/env bash
# Collect the release archives from a build directory into dist/,
# check them and write SHA256SUMS.txt, ready to attach to a GitHub release:
#
#   scripts/release-artifacts.sh RUN_DIR [DIST_DIR]
#
# RUN_DIR is a build directory whose artifacts/ folder holds the packaged archives:
#   retina-x86_64-unknown-linux-gnu.tar.gz   (glibc-floor job: release.yml's Linux build)
#   retina-aarch64-apple-darwin.tar.gz       (macos job)
#   retina-x86_64-apple-darwin.tar.gz        (macos job, cross-compiled; optional)
#   retina-x86_64-pc-windows-msvc.zip        (windows job)
# The binaries must have been built with scripts/release-env.sh (no local paths inside).
#
# Checks, for every archive: exactly the five members (the binary, README.md, LICENSE,
# THIRD_PARTY_LICENSES.txt, SKILL.md), the documents equal to this checkout's, the version
# the binary prints (Linux x86-64 runs here; the others by the -version banner inside them)
# equal to crates/retina/Cargo.toml's, and no local path in the binary (home directories,
# temporary build paths, CI directories), and no account name in the tar headers. The release
# notes are written with links to the tag's files. Exit 1 on any failure; nothing is uploaded.
#
# DIST_DIR (default dist) is emptied first when an earlier run of this script made it; any other
# directory with files in it is refused.
set -euo pipefail
run=${1:?usage: scripts/release-artifacts.sh RUN_DIR [DIST_DIR]}
cd "$(dirname "$0")/.."
dist=${2:-dist}
src=$run/artifacts
[ -d "$src" ] || { echo "no $src: collect the build artifacts first" >&2; exit 1; }
version=$(sed -n 's/^version *= *"\(.*\)"/\1/p' crates/retina/Cargo.toml | head -1)
required=(retina-x86_64-unknown-linux-gnu.tar.gz retina-aarch64-apple-darwin.tar.gz retina-x86_64-pc-windows-msvc.zip)
optional=(retina-x86_64-apple-darwin.tar.gz)
fail=0
bad() { echo "FAIL: $*" >&2; fail=1; }

# Only a directory this script made (it leaves .retina-dist in it) or an empty one is emptied.
if [ -e "$dist" ]; then
  [ -d "$dist" ] || { echo "$dist exists and is not a directory" >&2; exit 1; }
  if [ ! -f "$dist/.retina-dist" ] && [ -n "$(ls -A "$dist")" ]; then
    echo "$dist is not empty and this script did not make it: give another directory or empty it yourself" >&2
    exit 1
  fi
  rm -rf "$dist"
fi
mkdir -p "$dist"
echo "made by scripts/release-artifacts.sh, which empties this directory on its next run" > "$dist/.retina-dist"
tmp=$(mktemp -d "$dist/.check.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

# Local paths a binary must not hold. Generic toolchain paths (/rustc/<hash>, /usr/...) are fine.
leaks='(/home/[A-Za-z0-9_.-]+/|/Users/[A-Za-z0-9_.-]+/|[A-Za-z]:\\Users\\|/tmp/[A-Za-z0-9_.-]+-|/root/|\\\\runneradmin\\\\|/runner/work/)'

for name in "${required[@]}" "${optional[@]}"; do
  if [ ! -f "$src/$name" ]; then
    case " ${optional[*]} " in
      *" $name "*) echo "skip: $name (optional, not in this run)"; continue ;;
      *) bad "$name is missing from $src"; continue ;;
    esac
  fi
  cp "$src/$name" "$dist/"
  before=$fail; fail=0
  d=$tmp/${name%%.*}; mkdir -p "$d"
  case $name in
    *.zip) exe=retina.exe; members=$(python3 -c 'import sys, zipfile; print("\n".join(sorted(zipfile.ZipFile(sys.argv[1]).namelist())))' "$dist/$name")
           python3 -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' "$dist/$name" "$d" ;;
    *) exe=retina; members=$(tar -tzf "$dist/$name" | sort); tar -xzf "$dist/$name" -C "$d" ;;
  esac
  # No account names: the members belong to 0/0 (scripts/package-tar.sh).
  case $name in
    *.tar.gz)
      owners=$(tar -tvzf "$dist/$name" | awk '{print $2}' | sort -u | tr '\n' ' ')
      [ "$owners" = "0/0 " ] || [ "$owners" = "root/root " ] || bad "$name: its members belong to '$owners' (want 0/0)" ;;
  esac
  want=$(printf '%s\n' LICENSE README.md SKILL.md THIRD_PARTY_LICENSES.txt "$exe" | sort)
  [ "$members" = "$want" ] || bad "$name members: $(echo $members) (want: $(echo $want))"
  for f in README.md LICENSE THIRD_PARTY_LICENSES.txt; do
    [ -f "$d/$f" ] && cmp -s <(tr -d '\r' < "$d/$f") <(tr -d '\r' < "$f") || bad "$name: $f differs from this checkout's"
  done
  [ -f "$d/SKILL.md" ] && cmp -s <(tr -d '\r' < "$d/SKILL.md") <(tr -d '\r' < skills/retina/SKILL.md) || bad "$name: SKILL.md differs from skills/retina/SKILL.md"
  [ -f "$d/$exe" ] || { fail=$((fail | before)); continue; }
  if [ "$name" = retina-x86_64-unknown-linux-gnu.tar.gz ] && [ "$(uname -sm)" = "Linux x86_64" ]; then
    got=$("$d/$exe" --version)
    [ "$got" = "retina $version" ] || bad "$name: --version says '$got', Cargo.toml says $version"
  else
    LC_ALL=C grep -aqF "(Retina $version: an FFmpeg" "$d/$exe" || bad "$name: no 'Retina $version' version string in $exe"
  fi
  n=$({ LC_ALL=C grep -aoE "$leaks" "$d/$exe" || true; } | wc -l)
  if [ "$n" -gt 0 ]; then
    bad "$name: $n local paths in $exe, e.g.:"
    LC_ALL=C grep -aoE ".{0,40}$leaks.{0,60}" "$d/$exe" | head -5 | sed 's/^/    /' >&2
  fi
  [ "$fail" = 0 ] && echo "ok: $name ($(wc -c < "$dist/$name") bytes)"
  fail=$((fail | before))
done

(cd "$dist" && sha256sum retina-* > SHA256SUMS.txt && cat SHA256SUMS.txt)
# The release page's notes: the same text, with links to the tag's files.
python3 scripts/release_notes.py "docs/RELEASE-$version.md" "v$version" > "$dist/RELEASE-$version.md" || bad "docs/RELEASE-$version.md: no release notes"
if [ "$fail" = 0 ]; then
  echo "dist/ is ready for v$version. Publish it yourself, for example:"
  echo "  gh release create v$version --title \"Retina $version\" --notes-file $dist/RELEASE-$version.md $dist/retina-* $dist/SHA256SUMS.txt"
else
  echo "release-artifacts: checks failed; do not publish $dist/" >&2
fi
exit $fail
