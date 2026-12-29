#!/bin/sh
# Pack the already built and checked Agent without adding any runtime files
# from the Service distribution.
set -eu

test "$#" -eq 2
output=$1
architecture=$2
case "$architecture" in amd64|arm64) ;; *) echo 'Unsupported Agent architecture' >&2; exit 1 ;; esac
version=$(cat crates/senlun-agent/version.txt)
printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'
stage="$output/senlun-agent-v$version-linux-$architecture"
mkdir "$stage"
install -m 0755 target/release/senlun-agent "$stage/senlun-agent"
install -m 0644 LICENSE NOTICE RUST_THIRD_PARTY_LICENSES.html RUST_STDLIB_LICENSES.html \
  target/release/MUSL_COPYRIGHT.txt "$stage/"
(
  cd "$stage"
  for member in LICENSE MUSL_COPYRIGHT.txt NOTICE RUST_STDLIB_LICENSES.html RUST_THIRD_PARTY_LICENSES.html senlun-agent; do
    checksum=$(sha256sum "$member" | cut -d ' ' -f 1)
    executable=false
    if [ "$member" = senlun-agent ]; then executable=true; fi
    jq -n --arg path "$member" --arg sha256 "$checksum" --argjson executable "$executable" \
      '{path:$path,sha256:$sha256,executable:$executable}'
  done | jq -cs '{files:.}' > manifest.json
  chmod 0644 manifest.json
)
tar --sort=name --mtime="@$(git show -s --format=%ct HEAD)" --owner=0 --group=0 --numeric-owner \
  --format=gnu -czf "$stage.tar.gz" -C "$stage" \
  LICENSE MUSL_COPYRIGHT.txt NOTICE RUST_STDLIB_LICENSES.html RUST_THIRD_PARTY_LICENSES.html manifest.json senlun-agent
