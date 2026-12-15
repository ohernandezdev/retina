#!/usr/bin/env bash
# Regenerate sections 3, 5 and 6 of THIRD_PARTY_LICENSES.txt from the locked dependency sources:
# every Rust crate compiled into the binary for the four release targets with its licence and
# notice files in full (3), and the copyright notices inside the C, C++ and assembly files (5)
# and Rust files (6) that are compiled. `cargo test --test notices` checks them, and that the
# native objects of the build come from the inventoried files; this rewrites them.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fetch --locked
RETINA_REGEN_NOTICES=1 cargo test --locked -p retina --test notices third_party
git diff --stat -- THIRD_PARTY_LICENSES.txt
