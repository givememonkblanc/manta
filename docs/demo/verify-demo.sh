#!/bin/sh
# Reproducible 30s demo for docs/manta-demo.gif: failing test -> Manta repair -> exit 0.
# Usage: docs/demo/verify-demo.sh   (requires `manta` on PATH, a configured provider, and cargo)
set -eu
dir="$(mktemp -d)"; trap 'rm -rf "$dir"' EXIT
cd "$dir"
cargo init --lib --name demo >/dev/null 2>&1
cat > src/lib.rs <<'R'
pub fn add(a: i32, b: i32) -> i32 { a - b }

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn adds() { assert_eq!(add(2, 3), 5); }
}
R
echo '$ cargo test        # fails'; cargo test 2>&1 | tail -4 || true
echo '$ manta --auto -p "Fix the failing test" --verify "cargo test"'
manta --auto -p "Fix the failing test" --verify "cargo test"
echo "exit code: $?"
