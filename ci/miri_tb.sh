#!/bin/bash
set -e

if [ -z "$1" ]; then
  echo "Error: TARGET is not provided"
  exit 1
fi

TARGET="$1"

# Install cross-compilation toolchain on Linux
if [ "$(uname)" = "Linux" ]; then
  case "$TARGET" in
    aarch64-unknown-linux-gnu)
      sudo apt-get update && sudo apt-get install -y gcc-aarch64-linux-gnu
      ;;
    i686-unknown-linux-gnu)
      sudo apt-get update && sudo apt-get install -y gcc-multilib
      ;;
    powerpc64-unknown-linux-gnu)
      sudo apt-get update && sudo apt-get install -y gcc-powerpc64-linux-gnu
      ;;
    s390x-unknown-linux-gnu)
      sudo apt-get update && sudo apt-get install -y gcc-s390x-linux-gnu
      ;;
    riscv64gc-unknown-linux-gnu)
      sudo apt-get update && sudo apt-get install -y gcc-riscv64-linux-gnu
      ;;
  esac
fi

rustup toolchain install nightly --no-self-update --component miri --component rust-src
rustup override set nightly
cargo miri setup --target "$TARGET"

# A backtrace for each panic that a test expects would take most of the time here.
export RUST_BACKTRACE=0
export MIRIFLAGS="-Zmiri-strict-provenance -Zmiri-disable-isolation -Zmiri-symbolic-alignment-check -Zmiri-tree-borrows"

python3 -B ci/miri_run.py --selftest
python3 -B ci/miri_run.py --package iradix --target "$TARGET"

# Two threads that let go of the same nodes, in many orders.
if [ "$TARGET" = x86_64-unknown-linux-gnu ]; then
  MIRIFLAGS="$MIRIFLAGS -Zmiri-many-seeds=0..64" \
    cargo miri test --lib --target "$TARGET" two_threads
fi
