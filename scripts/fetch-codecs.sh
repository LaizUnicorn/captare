#!/bin/sh
# Fetch the codec sources (the git submodules in third_party/codecs), trying again when one
# of the servers they come from fails for a moment. CI uses this: actions/checkout gives up
# on the whole job at the first error of a submodule.
set -eu
cd "$(dirname "$0")/.."
tries=5
try=1
# --force repairs what a failed try left half done; not on a developer's own checkout, whose
# changes it would discard.
# In a container the checkout belongs to another user, which git refuses without safe.directory.
until git -c safe.directory="$PWD" submodule sync --quiet --recursive &&
      git -c safe.directory="$PWD" submodule update --init --recursive ${CI:+--force} --depth 1; do
    if [ "$try" -ge "$tries" ]; then
        echo "error: the codec sources could not be fetched in $tries tries" >&2
        exit 1
    fi
    echo "fetching the codec sources failed (try $try of $tries), next try in $((try * ${RETRY_DELAY:-15})) s" >&2
    sleep "$((try * ${RETRY_DELAY:-15}))"
    try=$((try + 1))
done
