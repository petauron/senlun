#!/bin/sh
# Pack the already built and checked Service without adding any runtime files
# from the Agent distribution.
set -eu

test "$#" -eq 2
output=$1
architecture=$2
case "$architecture" in amd64|arm64) ;; *) echo 'Unsupported Service architecture' >&2; exit 1 ;; esac
version=$(cat version.txt)
printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'
source_date_epoch=$(git show -s --format=%ct HEAD)
stage="$output/senlun-v$version-linux-$architecture"
mkdir "$stage"
mkdir "$stage/web"
install -m 0755 target/release/senlun-service "$stage/senlun-service"
install -m 0644 LICENSE NOTICE RUST_THIRD_PARTY_LICENSES.html RUST_STDLIB_LICENSES.html "$stage/"
install -m 0644 web/THIRD_PARTY_NOTICES.md web/LICENSE.* web/dist/THIRD_PARTY_LICENSES.md "$stage/web/"
list_file=$(mktemp)
trap 'rm -f "$list_file"' EXIT
(
  cd "$stage"
  find . -type f | sed 's|^\./||' | LC_ALL=C sort > "$list_file"
  while IFS= read -r member; do
    checksum=$(sha256sum "$member" | cut -d ' ' -f 1)
    executable=false
    if [ "$member" = senlun-service ]; then executable=true; fi
    jq -n --arg path "$member" --arg sha256 "$checksum" --argjson executable "$executable" \
      '{path:$path,sha256:$sha256,executable:$executable}'
  done < "$list_file" | jq -cs '{files:.}' > manifest.json
  chmod 0644 manifest.json
  find . -type f | sed 's|^\./||' | LC_ALL=C sort > "$list_file"
)
tar --sort=name --mtime="@$source_date_epoch" --owner=0 --group=0 --numeric-owner \
  --format=gnu -czf "$stage.tar.gz" -C "$stage" -T "$list_file"
