#!/usr/bin/env bash
set -euo pipefail

PUSH=false
if [[ "${1:-}" == "--push" ]]; then
    PUSH=true
elif [[ $# -gt 0 ]]; then
    echo "Usage: $0 [--push]" >&2
    exit 1
fi

VERSION="$(grep -m1 '^version = ' Cargo.toml | sed -E 's/^version = "([^"]+)"/\1/')"
if [[ -z "${VERSION}" ]]; then
    echo "Failed to read version from Cargo.toml" >&2
    exit 1
fi
TAG="v${VERSION}"

if [[ -n "$(git status --porcelain)" ]]; then
    echo "Working tree is not clean; commit or stash changes before tagging." >&2
    exit 1
fi

CURRENT_BRANCH="$(git rev-parse --abbrev-ref HEAD)"
if [[ "${CURRENT_BRANCH}" != "main" ]]; then
    echo "Releases must be tagged from 'main' (current branch: ${CURRENT_BRANCH})." >&2
    exit 1
fi

if git rev-parse "${TAG}" >/dev/null 2>&1; then
    echo "Tag ${TAG} already exists." >&2
    exit 1
fi

cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked

git tag -a "${TAG}" -m "Release ${TAG}"
echo "Created tag ${TAG}."

if [[ "${PUSH}" == "true" ]]; then
    git push origin main --follow-tags
else
    echo "Run: git push origin main --follow-tags"
fi
