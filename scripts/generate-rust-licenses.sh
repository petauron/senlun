#!/bin/sh
# Generate RUST_THIRD_PARTY_LICENSES.html and RUST_STDLIB_LICENSES.html at build
# time using the pinned cargo-about binary for the current Linux architecture.
set -eu

CARGO_ABOUT_VERSION=0.9.2
case "$(uname -s):$(uname -m)" in
  Linux:x86_64)
    target=x86_64-unknown-linux-musl
    sha256=9099a59e820c38a68b9d65f300662a567d56562f9a10f6aa4c7e86c17c2566af
    ;;
  Linux:aarch64)
    target=aarch64-unknown-linux-musl
    sha256=af5169282fb6f84e13471493f405437e43ac517744c9ae12fbe2cdf0a6f0e5a8
    ;;
  *)
    echo "Unsupported host for Rust license generation: $(uname -s)/$(uname -m)" >&2
    exit 1
    ;;
esac

tool_directory=$(mktemp -d)
trap 'rm -rf "$tool_directory"' EXIT
archive="$tool_directory/cargo-about.tar.gz"
curl --fail --location --proto '=https' --tlsv1.2 \
  --output "$archive" \
  "https://github.com/EmbarkStudios/cargo-about/releases/download/$CARGO_ABOUT_VERSION/cargo-about-$CARGO_ABOUT_VERSION-$target.tar.gz"
printf '%s  %s\n' "$sha256" "$archive" | sha256sum --check
tar --extract --gzip --file "$archive" --directory "$tool_directory" --strip-components=1

rustup component add rust-docs
cargo fetch --locked
CARGO_ABOUT="$tool_directory/cargo-about" node scripts/rust-licenses.mjs
test -s RUST_THIRD_PARTY_LICENSES.html
test -s RUST_STDLIB_LICENSES.html
