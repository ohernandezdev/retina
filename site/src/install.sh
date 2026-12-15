#!/bin/sh
set -eu

case "${1:-}" in
  claude) folder=.claude ;;
  cursor) folder=.cursor ;;
  copilot) folder=.copilot ;;
  codex|other) folder=.agents ;;
  *) echo 'Usage: sh install.sh claude|codex|cursor|copilot|other' >&2; exit 1 ;;
esac

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
  Darwin-arm64) target=aarch64-apple-darwin ;;
  Darwin-x86_64) target=x86_64-apple-darwin ;;
  *) echo 'No Retina release for this system. Build from source instead.' >&2; exit 1 ;;
esac

bin="$HOME/.local/bin"
skill="$HOME/$folder/skills/retina"
for path in "$bin/retina" "$skill"; do
  if [ -e "$path" ] || [ -L "$path" ]; then
    echo "Already exists: $path. Move it aside first." >&2
    exit 1
  fi
done

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' INT TERM HUP
cd "$tmp"
base='@DOWNLOAD@'
archive="retina-$target.tar.gz"
curl -fsSL "$base/SHA256SUMS.txt" -o SHA256SUMS.txt
curl -fsSL "$base/$archive" -o "$archive"
awk -v file="$archive" '$2 == file { print $1 "  " file; n++ } END { exit n != 1 }' SHA256SUMS.txt > check
if command -v sha256sum >/dev/null; then
  sha256sum -c check
else
  shasum -a 256 -c check
fi
tar -xzf "$archive" retina SKILL.md
./retina --version
mkdir -p "$bin" "$skill"
install -m 755 retina "$bin/retina"
install -m 644 SKILL.md "$skill/SKILL.md"
echo "Installed $bin/retina and $skill/SKILL.md"
case ":$PATH:" in
  *":$bin:"*) ;;
  *) echo 'Add this to your shell profile: export PATH="$HOME/.local/bin:$PATH"' ;;
esac
echo 'Restart your agent to load the skill.'
