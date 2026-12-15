#!/usr/bin/env bash
# Pack a release archive whose members carry no account name of the machine that made it:
#
#   scripts/package-tar.sh OUT.tar.gz DIR MEMBER...
#
# Owner and group are 0 with no names, for GNU tar (Linux) and bsdtar (macOS), and macOS adds no
# resource forks or extended attributes. scripts/release-artifacts.sh checks it.
set -euo pipefail
out=${1:?usage: scripts/package-tar.sh OUT.tar.gz DIR MEMBER...}
dir=${2:?usage: scripts/package-tar.sh OUT.tar.gz DIR MEMBER...}
shift 2
[ $# -gt 0 ] || { echo "no members to pack" >&2; exit 1; }
case "$(tar --version 2>/dev/null)" in
  *GNU*) owner=(--owner=0 --group=0 --numeric-owner) ;;
  *) owner=(--uid 0 --gid 0 --uname "" --gname "" --no-mac-metadata --no-xattrs) ;;
esac
COPYFILE_DISABLE=1 tar -czf "$out" "${owner[@]}" -C "$dir" "$@"
