#!/usr/bin/env bash
# Promote only a new verified fork draft. Never overwrite an existing release.
set -euo pipefail
[[ $# == 3 ]] || exit 2
dist=$1
version=$2
sha=$3
repo=croquete1/ApolloOffice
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
gh api --paginate "repos/$repo/releases?per_page=100" |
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
  gh api "repos/$repo/git/matching-refs/tags/$tag" |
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
gh release create "$tag" -R "$repo" --target "$sha" --draft --title "Apollo Office fork $version" \
  --notes "Compilação Linux x64 da main $sha. Manifesto Ed25519 próprio do fork." \
  "$dist/apollo-office-linux-x64" "$dist/latest.json" "$dist/latest.json.sig"
verified=$(mktemp -d)
trap 'rm -rf -- "$verified"' EXIT
check_draft() {
  gh release view "$tag" --repo "$repo" --json isDraft,tagName,targetCommitish |
    jq -e --arg tag "$tag" --arg sha "$sha" \
      'type == "object" and .isDraft == true and .tagName == $tag and .targetCommitish == $sha' >/dev/null
}
check_draft
gh release download "$tag" --repo "$repo" --pattern '*' --dir "$verified"
diff -qr -- "$dist" "$verified"
verify "$verified"
# Recheck release metadata immediately before promotion; this is not an atomic API lease.
check_draft
check_tag draft
gh release edit "$tag" --repo "$repo" --draft=false --latest
check_tag published
gh release view "$tag" --repo "$repo" --json isDraft,tagName |
  jq -e --arg tag "$tag" 'type == "object" and .isDraft == false and .tagName == $tag' >/dev/null
