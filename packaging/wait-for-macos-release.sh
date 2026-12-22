#!/usr/bin/env bash
# TE.4.5: hold a release publisher until the macOS job has PUBLISHED the tag's release.
#
# A `v*` tag has three publishers (release-native's macOS and Windows jobs, release-web's bundle)
# and only the macOS one carries `latest.json`, the manifest every installed app polls at
# `releases/latest/download/latest.json`. Whichever landed first used to create the release and
# mark it latest, so that URL 404ed until macOS caught up (3.5 minutes on v1.4.4), and for good
# if the macOS job died. The other two call this first, so the release only ever exists with the
# macOS assets on it.
#
# "Published with a .dmg" is the signal, not `latest.json` itself: a build without the updater
# secret ships no manifest and must not hang here. softprops/action-gh-release creates a draft,
# uploads every file, then publishes, so a published release with the dmg has the manifest too
# whenever there is one.
#
# Times out LOUD. A timeout means macOS never published: fix that job, then re-run this one.
#
# usage: wait-for-macos-release.sh <tag> [timeout seconds = 3600] [poll seconds = 30]
#   GITHUB_REPOSITORY picks the repo (set on a runner); unset, `gh` uses the checkout's.
set -euo pipefail

tag="${1:?usage: wait-for-macos-release.sh <tag> [timeout seconds] [poll seconds]}"
timeout="${2:-3600}"
poll="${3:-30}"
repo=()
[ -n "${GITHUB_REPOSITORY:-}" ] && repo=(--repo "$GITHUB_REPOSITORY")

deadline=$(( $(date +%s) + timeout ))
while :; do
  # Fails while there is no release for the tag at all; that is "not yet", same as a draft.
  state=$(gh release view "$tag" ${repo[@]+"${repo[@]}"} --json isDraft,assets \
    --jq '[.isDraft, ([.assets[].name] | any(endswith(".dmg")))] | @tsv' 2>/dev/null || true)
  if [ "$state" = $'false\ttrue' ]; then
    echo "release $tag is published with the macOS assets on it"
    exit 0
  fi
  if [ "$(date +%s)" -ge "$deadline" ]; then
    echo "::error::release $tag has no published macOS assets after ${timeout}s (state: '${state:-no release}'). The macOS job of release-native has to publish first: fix or re-run it, then re-run this job"
    exit 1
  fi
  sleep "$poll"
done
