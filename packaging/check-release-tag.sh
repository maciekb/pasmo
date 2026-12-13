#!/usr/bin/env bash
set -euo pipefail

tag="v${VERSION}"
ref=$(gh api "repos/${GITHUB_REPOSITORY}/git/ref/tags/${tag}")
tag_object=$(jq -er 'select(.object.type == "tag") | .object.sha' <<< "$ref")
gh api "repos/${GITHUB_REPOSITORY}/git/tags/${tag_object}" | jq -e \
  --arg tag "$tag" --arg sha "$REVIEWED_SHA" \
  '.tag == $tag and .object.type == "commit" and .object.sha == $sha and .verification.verified == true' > /dev/null
# The tag lookup only returns published releases. The write-enabled job
# can also see drafts left by interrupted uploads in the release list.
tags=$(gh api --paginate "repos/${GITHUB_REPOSITORY}/releases?per_page=100" --jq '.[].tag_name')
if grep -Fxq -- "$tag" <<< "$tags"; then
  echo "A release or draft already exists for $tag; refusing to overwrite it" >&2
  exit 1
fi
