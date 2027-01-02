#!/bin/sh
# verdict_command supplies the review client and its routing arguments.
set -e

for required in "$1" "$REPO" "$PULL" "$HEAD" "$REVIEWER"; do
    case "$required" in
        *[![:space:]]*) ;;
        *) exit 1 ;;
    esac
done
# An empty review is valid, but the hook must supply it.
[ "${TEXT+x}" ] || exit 1
case "$VERDICT" in
    PASS|FAIL) ;;
    *) exit 1 ;;
esac

writers=${WRITERS#"${WRITERS%%[![:space:]]*}"}
writer=${writers%%[[:space:]]*}
if [ -z "$writer" ]; then
    echo 'Cannot publish the review without a writer.'
    exit 65
fi

# Shipru publishes stdout on refusal. Never pass through the client's output.
if reply=$(printf '%s' "$TEXT" | "$@" --repo "$REPO" --pull "$PULL" --head "$HEAD" \
    --verdict "$VERDICT" --reviewer "$REVIEWER" --writer "$writer" 2>&1); then
    exit 0
fi
case "$reply" in
    *agent_branch_opened_by_no_app*)
        echo 'The agent branch was not opened by an app.'
        exit 65 ;;
    *) exit 1 ;;
esac
