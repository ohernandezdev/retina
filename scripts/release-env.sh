# Source this before a release build (`. scripts/release-env.sh && cargo build --release ...`):
# the binary then carries no local paths (home directory, Cargo home, checkout). Rust source
# paths are remapped with --remap-path-prefix, C and C++ ones (cc crate, libvpx, dav1d) with
# -ffile-prefix-map. On Windows RUSTFLAGS would replace .cargo/config.toml's static C runtime
# flag, so it is repeated here. scripts/release-artifacts.sh checks the binaries.
_rh=$HOME; _rc=${CARGO_HOME:-$HOME/.cargo}; _rw=$PWD; _win=
case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*) _win=1; _rh=$(cygpath -w "$_rh"); _rc=$(cygpath -w "$_rc"); _rw=$(cygpath -w "$_rw") ;;
esac
# When several prefixes match, rustc uses the last one: the most specific comes last.
RUSTFLAGS="--remap-path-prefix=$_rh=~ --remap-path-prefix=$_rc=~/.cargo --remap-path-prefix=$_rw=."
if [ -n "$_win" ]; then
  RUSTFLAGS="-C target-feature=+crt-static $RUSTFLAGS"
  # MSVC: /d1trimfile drops the prefix from __FILE__ (assert messages in libopus and others).
  CFLAGS="${CFLAGS:-} /d1trimfile:$_rc\\ /d1trimfile:$_rh\\ /d1trimfile:$_rw\\"
  CXXFLAGS="${CXXFLAGS:-} /d1trimfile:$_rc\\ /d1trimfile:$_rh\\ /d1trimfile:$_rw\\"
  export CFLAGS CXXFLAGS
else
  CFLAGS="${CFLAGS:-} -ffile-prefix-map=$_rh=~ -ffile-prefix-map=$_rc=~/.cargo -ffile-prefix-map=$_rw=."
  CXXFLAGS="${CXXFLAGS:-} -ffile-prefix-map=$_rh=~ -ffile-prefix-map=$_rc=~/.cargo -ffile-prefix-map=$_rw=."
  export CFLAGS CXXFLAGS
fi
export RUSTFLAGS
# The macOS release binaries run on macOS 11 and later (release.yml sets the same).
[ "$(uname -s)" = Darwin ] && export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-11.0}
unset _rh _rc _rw _win
