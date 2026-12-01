#!/usr/bin/env bash
# Replaces one file in the rolling "latest" release.
#
# The "latest" tag follows main, and the release attached to it holds one
# file per platform. Each platform's workflow replaces only its own file, so
# the two never overwrite each other.
#
# Usage: publish-latest.sh <file>     (needs GH_TOKEN, GITHUB_REPOSITORY, GITHUB_SHA)
set -euo pipefail

asset="$1"
repo="$GITHUB_REPOSITORY"

# Move the tag to this commit, creating it the first time.
gh api --silent -X PATCH "repos/$repo/git/refs/tags/latest" -f sha="$GITHUB_SHA" -F force=true 2>/dev/null ||
  gh api --silent -X POST "repos/$repo/git/refs" -f ref="refs/tags/latest" -f sha="$GITHUB_SHA" ||
  # The other platform's workflow created it in the same moment.
  gh api --silent -X PATCH "repos/$repo/git/refs/tags/latest" -f sha="$GITHUB_SHA" -F force=true

if ! gh release view latest --repo "$repo" >/dev/null 2>&1; then
  gh release create latest --repo "$repo" --title "Latest build" --notes-file .github/release-notes.md --latest ||
    gh release view latest --repo "$repo" >/dev/null
fi

gh release upload latest "$asset" --repo "$repo" --clobber
gh release edit latest --repo "$repo" --notes-file .github/release-notes.md
echo "Published $asset from ${GITHUB_SHA:0:7}"
