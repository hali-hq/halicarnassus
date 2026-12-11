#!/usr/bin/env bash
# Release notes for the "Next release" draft on GitHub: a summary written by
# hand (or by an agent after pushing main, see docs/agents/merging.md), then every commit
# since the last v* tag, each linked, and a link to the full comparison.
#
#   release-notes.sh body <ref> [summary-file]   print the notes for commits up to <ref>
#   release-notes.sh summary                     print the summary section of notes on stdin
#   release-notes.sh draft-id                    print the "Next release" draft's id, if any
#   release-notes.sh refresh                     create or update the draft for main's HEAD,
#                                                keeping its summary (release-notes.yml)
#   release-notes.sh show                        print the draft's notes
#   release-notes.sh set-summary <file>          replace the draft's summary with <file>
#
# A release (release.yml, run on main with a version) publishes the draft.
# Needs gh (authenticated) and a full clone, so the last tag can be found.
set -euo pipefail

REPO=${GITHUB_REPOSITORY:-hali-hq/halicarnassus}
DRAFT_TITLE="Next release"
DRAFT_TAG=next
PLACEHOLDER="_No summary yet._"
# GitHub takes notes up to 125,000 characters; the first release would list
# every commit there is.
MAX_CHANGES=300

# The release before <ref>: for a v* tag the one before it, otherwise the
# latest at or before <ref>. Nothing before the first release.
previous_tag() {
	local from=$1
	case "$1" in v*) git show-ref --tags --quiet --verify "refs/tags/$1" && from="$1^" ;; esac
	git describe --tags --abbrev=0 --match 'v*' "$from" 2>/dev/null || true
}

# A ref as it reads in a URL: a tag's own name, otherwise main.
ref_name() {
	if git show-ref --tags --quiet --verify "refs/tags/$1"; then echo "$1"; else echo main; fi
}

body() {
	local ref=$1 summary_file=${2:-} prev range compare summary
	prev=$(previous_tag "$ref")
	if [ -n "$prev" ]; then
		range="$prev..$ref"
		compare="https://github.com/$REPO/compare/$prev...$(ref_name "$ref")"
	else
		range=$ref
		compare="https://github.com/$REPO/commits/$(ref_name "$ref")"
	fi
	summary=$PLACEHOLDER
	if [ -n "$summary_file" ] && [ -s "$summary_file" ]; then
		summary=$(cat "$summary_file")
	fi
	echo "## Summary"
	echo
	echo "<!-- summary -->"
	echo "$summary"
	echo "<!-- /summary -->"
	echo
	echo "## Changes${prev:+ since $prev}"
	echo
	echo "<!-- The changes are regenerated on every push to main; edit only the summary above. -->"
	git log --no-merges -n "$MAX_CHANGES" --format="- %s ([\`%h\`](https://github.com/$REPO/commit/%H))" "$range"
	total=$(git rev-list --count --no-merges "$range")
	if [ "$total" -gt "$MAX_CHANGES" ]; then
		echo "- …and $((total - MAX_CHANGES)) earlier changes (see the full changelog)"
	fi
	echo
	echo "**Full changelog:** $compare"
}

summary() {
	awk '/<!-- \/summary -->/{on=0} on{print} /<!-- summary -->/{on=1}' |
		sed -e "/^$(printf '%s' "$PLACEHOLDER" | sed 's/[]\/$*.^[]/\\&/g')\$/d"
}

draft_id() {
	gh api "repos/$REPO/releases" --paginate \
		-q ".[] | select(.draft and .name == \"$DRAFT_TITLE\") | .id" | head -n1
}

draft_body() {
	gh api "repos/$REPO/releases/$1" -q .body
}

refresh() {
	local id tmp
	tmp=$(mktemp -d)
	trap 'rm -rf "$tmp"' RETURN
	id=$(draft_id)
	if [ -n "$id" ]; then
		draft_body "$id" | summary > "$tmp/summary.md"
	fi
	body HEAD "$tmp/summary.md" > "$tmp/body.md"
	if [ -n "$id" ]; then
		gh api -X PATCH "repos/$REPO/releases/$id" -F "body=@$tmp/body.md" -q .html_url
	else
		gh api -X POST "repos/$REPO/releases" -f tag_name=$DRAFT_TAG -f target_commitish=main \
			-f name="$DRAFT_TITLE" -F draft=true -F "body=@$tmp/body.md" -q .html_url
	fi
}

show() {
	local id
	id=$(draft_id)
	[ -n "$id" ] || { echo "no \"$DRAFT_TITLE\" draft yet: push to main first" >&2; exit 1; }
	draft_body "$id"
}

set_summary() {
	local file=$1 id tmp
	[ -s "$file" ] || { echo "empty summary file: $file" >&2; exit 1; }
	id=$(draft_id)
	[ -n "$id" ] || { echo "no \"$DRAFT_TITLE\" draft yet: push to main first" >&2; exit 1; }
	tmp=$(mktemp -d)
	trap 'rm -rf "$tmp"' RETURN
	draft_body "$id" > "$tmp/old.md"
	# Keep the changes as they are; only the summary section is replaced.
	awk -v f="$file" '
		/<!-- summary -->/ { print; while ((getline line < f) > 0) print line; skip=1; next }
		/<!-- \/summary -->/ { skip=0 }
		!skip { print }
	' "$tmp/old.md" > "$tmp/body.md"
	grep -q '<!-- /summary -->' "$tmp/body.md" || { echo "the draft has no summary section" >&2; exit 1; }
	gh api -X PATCH "repos/$REPO/releases/$id" -F "body=@$tmp/body.md" -q .html_url
}

case "${1:-}" in
	body) shift; body "$@" ;;
	summary) summary ;;
	draft-id) draft_id ;;
	refresh) refresh ;;
	show) show ;;
	set-summary) shift; set_summary "$@" ;;
	*) sed -n '2,15p' "$0" >&2; exit 2 ;;
esac
