#!/usr/bin/env bash
# Writes the names of the items, methods, fields and variants of the standard library (std, core,
# alloc), one per line, to crates/molde-extract/src/std_names.txt. Obfuscation (T1.4) never renames
# these names: a crate's `x.len()` may call a std method, and syntax alone cannot tell.
#
# Reads the HTML docs of the active toolchain (the `rust-docs` rustup component). Platform
# intrinsics and SIMD are left out: thousands of names that crates for molde do not call.
set -euo pipefail
docs="$(rustc --print sysroot)/share/doc/rust/html"
out="$(cd "$(dirname "$0")/.." && pwd)/crates/molde-extract/src/std_names.txt"
cd "$docs"
skip=( \( -name arch -o -name core_arch -o -name intrinsics -o -name simd -o -name core_simd \) -prune -o )
{
  # Items and modules: struct.Vec.html, fn.swap.html, collections/.
  find std core alloc "${skip[@]}" -name '*.html' -print | sed -nE 's|.*/[a-z]+\.([A-Za-z0-9_]+)\.html$|\1|p'
  find std core alloc "${skip[@]}" -type d -print | sed 's|.*/||'
  # Members: id="method.len", id="structfield.start", id="variant.Less".
  find std core alloc "${skip[@]}" -name '*.html' -print0 \
    | xargs -0 grep -ohE 'id="(method|tymethod|structfield|variant|associatedconstant|associatedtype)\.[A-Za-z0-9_]+"' \
    | sed -E 's/.*\.([A-Za-z0-9_]+)"/\1/'
} | grep -E '^[A-Za-z_][A-Za-z0-9_]*$' | LC_ALL=C sort -u > "$out"
echo "$(wc -l < "$out") names from $(rustc --version) written to $out"
