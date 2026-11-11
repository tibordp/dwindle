#!/bin/sh
# Makes a release: sets the workspace's version, commits that, and tags the commit
# vVERSION. Pushing the tag is what builds the release on GitHub (.github/workflows/release.yml).
#
#   scripts/release.sh            the next version: this month's first, YEAR.MONTH.0, or the
#                                 one after this month's last tag
#   scripts/release.sh VERSION    that version, as 2026.11.1
#
# It wants a clean tree on main, and pushes nothing.
set -eu
cd "$(dirname "$0")/.."

if [ -n "$(git status --porcelain)" ]; then
    echo "the tree has changes: commit or stash them first" >&2
    exit 1
fi
if [ "$(git rev-parse --abbrev-ref HEAD)" != main ]; then
    echo "releases are made from main" >&2
    exit 1
fi

if [ $# -gt 0 ]; then
    VERSION=$1
else
    MONTH=$(date -u +%Y.%-m)
    LAST=$(git tag --list "v$MONTH.*" | sed "s/^v$MONTH\.//" | sort -n | tail -1)
    VERSION=$MONTH.$(( ${LAST:--1} + 1 ))
fi
if ! echo "$VERSION" | grep -qE '^[0-9]{4}\.([1-9]|1[0-2])\.[0-9]+$'; then
    echo "$VERSION isn't YEAR.MONTH.N, as 2026.11.0" >&2
    exit 1
fi
if git rev-parse -q --verify "refs/tags/v$VERSION" >/dev/null; then
    echo "v$VERSION is tagged already" >&2
    exit 1
fi

# The one version, in [workspace.package], and the lock file's copy of it for each crate.
sed -i.bak "/^\[workspace.package\]/,/^\[/ s/^version = \".*\"/version = \"$VERSION\"/" Cargo.toml
rm Cargo.toml.bak
cargo update --workspace --quiet
git add Cargo.toml Cargo.lock
git commit -q -m "Release $VERSION"
git tag -a "v$VERSION" -m "dwindle $VERSION"
echo "tagged v$VERSION; to build and publish it: git push origin main v$VERSION"
