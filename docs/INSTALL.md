# Install Retina

## Homebrew

On macOS (Apple Silicon) and Linux x86-64:

```sh
brew install ohernandezdev/tap/retina
```

Homebrew installs the binary and puts the skill in
`$(brew --prefix retina)/share/retina/SKILL.md`.

## Agent installers

The **agent installers** ([shell](https://ohernandezdev.github.io/retina/install.sh), [PowerShell](https://ohernandezdev.github.io/retina/install.ps1))
on the [site](https://ohernandezdev.github.io/retina/#install) check `SHA256SUMS.txt` and install the binary and bundled skill without
overwriting existing files. Choose your system and agent, review the script, and restart
the agent afterwards. The skill goes in `skills/retina/` under `~/.claude` (Claude Code),
`~/.cursor` (Cursor), `~/.copilot` (GitHub Copilot) or `~/.agents` (Codex and others).

## Prebuilt binaries

[GitHub releases](https://github.com/ohernandezdev/retina/releases) include binaries for
Linux x86-64 (glibc 2.35+), macOS (Apple Silicon) and Windows x86-64.
On Intel Macs and Linux ARM, [build from source](#build-from-source) for now.
0.8.0 is the first release with the FFmpeg command line ([release notes](RELEASE-0.8.0.md)).

These commands download the latest release and install just the program. They can replace
a previous binary and do not check the checksum for you.

Linux and macOS, into `~/.local/bin`:

```sh
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) t=x86_64-unknown-linux-gnu ;;
  Darwin-arm64) t=aarch64-apple-darwin ;;
  Darwin-x86_64) t=; echo "Intel Mac: build from source with cargo install --locked --git https://github.com/ohernandezdev/retina retina" >&2 ;;
  *) t=; echo "no prebuilt retina for $(uname -sm): cargo install --locked --git https://github.com/ohernandezdev/retina retina" >&2 ;;
esac
if [ -n "$t" ]; then
  mkdir -p "$HOME/.local/bin" &&
    (
      tmp=$(mktemp -d "$HOME/.local/bin/.retina.XXXXXX") || exit 1
      trap 'rm -rf "$tmp"' EXIT HUP INT TERM
      curl -fsSL "https://github.com/ohernandezdev/retina/releases/latest/download/retina-$t.tar.gz" -o "$tmp/retina.tar.gz" &&
        tar -xzf "$tmp/retina.tar.gz" -C "$tmp" retina &&
        mv -f "$tmp/retina" "$HOME/.local/bin/retina"
    ) &&
    "$HOME/.local/bin/retina" --version &&
    { command -v retina >/dev/null || echo 'not on PATH yet: export PATH="$HOME/.local/bin:$PATH" (and add that line to your shell profile)'; }
fi
```

Windows x86_64 (PowerShell):

```powershell
$ErrorActionPreference = "Stop"; $ProgressPreference = "SilentlyContinue"
$u = "https://github.com/ohernandezdev/retina/releases/latest/download/retina-x86_64-pc-windows-msvc.zip"
$d = "$env:LOCALAPPDATA\Programs\retina"; $z = Join-Path $env:TEMP "retina-$PID.zip"
New-Item -ItemType Directory -Force $d | Out-Null
try { Invoke-WebRequest -UseBasicParsing $u -OutFile $z; Expand-Archive $z $d -Force } finally { Remove-Item $z -Force -ErrorAction SilentlyContinue }
& "$d\retina.exe" --version; if ($LASTEXITCODE -ne 0) { throw "retina.exe did not run" }
$p = [Environment]::GetEnvironmentVariable("Path", "User")
if (($p -split ";") -notcontains $d) { [Environment]::SetEnvironmentVariable("Path", ("$p".TrimEnd(";") + ";$d").TrimStart(";"), "User") }
if (($env:Path -split ";") -notcontains $d) { $env:Path += ";$d" }
```

Each archive holds the binary, `README.md`, `LICENSE`, `THIRD_PARTY_LICENSES.txt` and the
skill's `SKILL.md`; `SHA256SUMS.txt` is attached to the release.

## Build from source

With Rust 1.100 or newer:

```sh
cargo install --locked --git https://github.com/ohernandezdev/retina retina
```

Build tools: a C and C++ compiler and `cmake`; on Linux and macOS also `make` and `perl`
(libvpx). On x86-64, `nasm` 2.14 or newer is required (the AV1 assembly; on x86-64 Linux it
also builds the dav1d decoder). AArch64 needs no assembler beyond the C compiler. From a clone,
`cargo build --release --locked --bin retina` writes `target/release/retina`. The `retina`
crate on crates.io is a different project: use `--git`.

## As `ffmpeg` and `ffprobe`

To use Retina where a tool calls `ffmpeg` and `ffprobe`, link both names to it.
Retina reads the name it was started with:

```sh
bin="$(command -v retina)" && mkdir -p ~/.local/bin &&
for n in ffmpeg ffprobe; do
  if [ -e ~/.local/bin/$n ] || [ -L ~/.local/bin/$n ]; then echo "~/.local/bin/$n exists: not replaced"
  else ln -s "$bin" ~/.local/bin/$n; fi
done
command -v ffmpeg   # must print ~/.local/bin/ffmpeg; if not, put ~/.local/bin first on PATH
```

The real FFmpeg stays where it was: `type -a ffmpeg` lists both. Call it by its path
(`/usr/bin/ffmpeg`), or put its directory first for one command (`PATH=/usr/bin:$PATH COMMAND`), as
the comparison scripts need. `rm ~/.local/bin/ffmpeg ~/.local/bin/ffprobe` undoes the step.

With these two links first on `PATH`, [HyperFrames](https://github.com/heygen-com/hyperframes)
0.10 rendered every composition tested through Retina, with no command refused
([HyperFrames](bench/hyperframes.md)).

## Platforms

| Platform | Platform checks | GPU decoding |
|---|---|---|
| Linux x86-64 | Tests pass. The release build runs on glibc 2.35+ | NVDEC, VA-API |
| macOS (Apple Silicon) | Tests pass | VideoToolbox: H.264, HEVC, VP9 (AV1 on supported Macs, not tested on hardware) |
| Windows x86-64 | Tests pass | NVDEC is built in but not yet run on a GPU |

GPU decoding needs no extra packages at build time. At run time Retina loads the NVIDIA driver
(`libcuda`, `libnvcuvid`) or `libva` if it is there. If not, it decodes on the CPU.
`cargo install --locked --git https://github.com/ohernandezdev/retina --no-default-features retina`
builds without GPU decoding.

VP8 and VP9 *encoding* (libvpx) is built on Linux and macOS when the build runs on the target
machine itself. The Windows binary decodes VP8 and VP9 but does not encode them.

**For an agent:** [`skills/retina/SKILL.md`](../skills/retina/SKILL.md) is an Agent Skill with
the supported options and tested recipes: `npx skills add ohernandezdev/retina`.
