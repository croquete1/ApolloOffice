#!/usr/bin/env bash
# Promote only a new verified fork draft. Never overwrite an existing release.
set -euo pipefail
[[ $# == 3 ]] || exit 2
dist=$1
version=$2
sha=$3
repo=croquete1/ApolloOffice
host=github.com
tag="fork-v$version"
root="$(cd "$(dirname "$0")/.." && pwd)"
export PYTHONPATH="$root"
verify() {
  python3 - "$1" "$version" "$sha" "${APOLLO_OFFICE_UPDATE_PUBKEY:?trusted key required}" <<'PY'
import json
from pathlib import Path
import sys
from scripts.fork_release_manifest import fork_manifest, FORK_ASSETS
from scripts.release_manifest import verify_trusted_signature
directory = Path(sys.argv[1])
expected = FORK_ASSETS | {"latest.json", "latest.json.sig"}
if {p.name for p in directory.iterdir()} != expected:
    raise SystemExit("invalid fork staged inventory")
for name in expected:
    path = directory / name
    if path.is_symlink() or not path.is_file() or path.stat().st_size == 0:
        raise SystemExit("invalid fork staged file")
verify_trusted_signature(directory, sys.argv[4])
if json.loads((directory / "latest.json").read_bytes()) != fork_manifest(directory, sys.argv[2], sys.argv[3]):
    raise SystemExit("fork manifest mismatch")
PY
}
verify "$dist"
# An existing draft is evidence of a possibly interrupted upload, not authority to replace it.
gh api --hostname "$host" --paginate "repos/$repo/releases?per_page=100" |
  jq -se --arg tag "$tag" '
    length > 0
    and all(.[]; type == "array" and all(.[]; type == "object"
      and (.tag_name | type == "string" and length > 0)))
    and all(.[][]; .tag_name != $tag)
  ' >/dev/null || {
    echo "Cannot prove fork release tag is unused; refusing to publish." >&2
    exit 1
  }
# GitHub ignores target_commitish when a tag already exists. Before draft
# creation require absence; before promotion accept only absence or a direct
# ref to the exact source SHA. After promotion require the exact tag.
check_tag() {
  gh api --hostname "$host" "repos/$repo/git/matching-refs/tags/$tag" |
    jq -se --arg ref "refs/tags/$tag" --arg sha "$sha" --arg phase "$1" '
      length == 1 and (.[0] | type == "array"
        and all(.[]; type == "object" and (.ref | type == "string"))
        and ([.[] | select(.ref == $ref)] |
          if $phase == "new" then length == 0
          elif length == 0 then $phase == "draft"
          else length == 1 and .[0].object.type == "commit" and .[0].object.sha == $sha
          end))
    ' >/dev/null
}
check_tag new
gh release create "$tag" -R "$host/$repo" --target "$sha" --draft --title "Apollo Office fork $version" \
  --notes "Compilação Linux x64 da main $sha. Manifesto Ed25519 próprio do fork." \
  "$dist/apollo-office-linux-x64" "$dist/latest.json" "$dist/latest.json.sig"
verified=$(mktemp -d)
trap 'rm -rf -- "$verified"' EXIT
# Bind all further checks and the promotion to the immutable release ID.
# A tag-based edit could otherwise select another release after verification.
release_id=$(gh api --hostname "$host" --paginate "repos/$repo/releases?per_page=100" |
  jq -ser --arg tag "$tag" --arg sha "$sha" '
    def positive_id: type == "number" and . > 0 and . <= 9007199254740991 and floor == .;
    if length > 0 and all(.[]; type == "array" and all(.[]; type == "object" and (.tag_name | type == "string")))
    then [.[][] | select(.tag_name == $tag)]
    else error("invalid release inventory") end |
    if length == 1 and (.[0] | .draft == true and .target_commitish == $sha and (.id | positive_id))
    then .[0].id else error("cannot identify exact draft") end
  ')
[[ "$release_id" =~ ^[1-9][0-9]*$ ]]
release_path="repos/$repo/releases/$release_id"
snapshot() {
  jq -ce --argjson id "$release_id" --arg tag "$tag" --arg sha "$sha" --argjson draft "$1" '
    def positive_id: type == "number" and . > 0 and . <= 9007199254740991 and floor == .;
    if type == "object" and .id == $id and .tag_name == $tag and .target_commitish == $sha and .draft == $draft
      and (.assets | type == "array" and length == 3
        and all(.[]; type == "object" and (.id | positive_id) and (.size | positive_id) and .state == "uploaded")
        and ([.[].id] | unique | length == 3)
        and ([.[].name] | sort == ["apollo-office-linux-x64","latest.json","latest.json.sig"]))
    then [.assets[] | {id,name,size,state,digest}] | sort_by(.name)
    else error("release identity or asset inventory mismatch") end
  '
}
read_snapshot() {
  gh api --hostname "$host" "$release_path" | snapshot "$1"
}
expected=$(read_snapshot true)
# Download the exact asset IDs from the verified release, never resolve the
# mutable tag again. Bound each response by the expected local file size.
for name in apollo-office-linux-x64 latest.json latest.json.sig; do
  asset_id=$(jq -er --arg name "$name" '.[] | select(.name == $name) | .id' <<< "$expected")
  remote_size=$(jq -er --arg name "$name" '.[] | select(.name == $name) | .size' <<< "$expected")
  local_size=$(stat -c %s -- "$dist/$name")
  [[ "$asset_id" =~ ^[1-9][0-9]*$ && "$remote_size" =~ ^[1-9][0-9]*$ && "$remote_size" == "$local_size" ]]
  gh api --hostname "$host" -H 'Accept: application/octet-stream' "repos/$repo/releases/assets/$asset_id" |
    head -c "$((local_size + 1))" > "$verified/$name"
  [[ "$(stat -c %s -- "$verified/$name")" == "$local_size" ]]
  cmp -- "$dist/$name" "$verified/$name"
done
diff -qr -- "$dist" "$verified"
verify "$verified"
# Recheck immutable release and asset identity immediately before promotion.
# GitHub does not offer a conditional mutation of this entire snapshot.
[[ "$(read_snapshot true)" == "$expected" ]]
check_tag draft
promoted=$(gh api --hostname "$host" --method PATCH "$release_path" -F draft=false -f make_latest=true | snapshot false)
[[ "$promoted" == "$expected" ]]
check_tag published
[[ "$(read_snapshot false)" == "$expected" ]]
