#!/bin/bash
# Compares a pull request with its base and writes the report into a comment. Part of `action.yml`.
set -euo pipefail

if [ -z "$NUMBER" ]; then
    echo "::error::This only works for the pull_request event."
    exit 1
fi
# GitHub checks out the pull request merged into its base, so the first parent is the base alone.
# Usually without any parents, though.
if ! git rev-parse --quiet --verify HEAD^1 >/dev/null; then
    git fetch --quiet --depth=2 origin "$GITHUB_SHA"
fi

code=0
report=$(backend-checker --config "$CONFIG" --against HEAD^1 2>&1) || code=$?
# It stands for this comment, so the next run can find it. There can be more than one backend.
marker="<!-- backend-checker $CONFIG -->"
# The report can have three backticks in it, from an answer of the app.
comment="$marker
Compared with \`$BASE\`:

\`\`\`\`\`text
$report
\`\`\`\`\`"
echo "$comment" | tee -a "$GITHUB_STEP_SUMMARY"

write_comment() {
    local comments="repos/$GITHUB_REPOSITORY/issues/$NUMBER/comments" old
    old=$(gh api --paginate "$comments" --jq ".[] | select(.body | startswith(\"$marker\")) | .url") || return
    if [ -n "$old" ]; then
        gh api --method PATCH "${old%%$'\n'*}" --raw-field body="$comment" >/dev/null
    else
        gh api "$comments" --raw-field body="$comment" >/dev/null
    fi
}
# The token of a pull request from a fork can only read.
write_comment || echo "::warning::Can't write the comment. The report is in the summary of this run."

# A change is often meant to be there, so only a check that didn't work fails the job.
if [ "$code" -gt 1 ]; then
    exit "$code"
fi
