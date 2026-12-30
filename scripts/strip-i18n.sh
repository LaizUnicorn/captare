#!/bin/sh
# Take the copied "where used" comments, and the blank lines between entries, out of
# the translations in assets/i18n/. template.toml keeps them.
#
#   scripts/strip-i18n.sh             every translation
#   scripts/strip-i18n.sh --resolve   the same, after first redoing the translations
#                                     that conflict in a merge or rebase. Run it before
#                                     editing a conflict: it starts each file over.
set -e
cd "$(dirname "$0")/.."

# The header, up to the first blank line, stays. Translator notes stay too.
strip() {
    awk '
        body && ($0 == "" || /^# (crates\/|captare-)/) { next }
        $0 == "" { body = 1 }
        !body && /^# GENERATED from the sources/ { next }
        !body && sub(/Comments say where each string$/, "template.toml says where each") { print; next }
        !body && $0 == "# appears." { print "# string appears."; next }
        { print }
    '
}

# Merge each conflicted translation again with all three versions stripped, so that
# only changes to the texts themselves can still conflict.
if [ "$1" = --resolve ]; then
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    for f in $(git diff --name-only --diff-filter=U -- assets/i18n); do
        [ "$f" = assets/i18n/template.toml ] && continue
        # There is no common version when both sides added the file.
        git show ":1:$f" 2>/dev/null | strip > "$tmp/1"
        for n in 2 3; do
            git show ":$n:$f" > "$tmp/raw"
            strip < "$tmp/raw" > "$tmp/$n"
        done
        if git merge-file -p -L ours -L base -L theirs "$tmp/2" "$tmp/1" "$tmp/3" > "$f"; then
            git add "$f"
        else
            echo "$f: resolve the marked conflicts by hand, then git add it"
        fi
    done
fi

for f in assets/i18n/*.toml; do
    [ "$f" = assets/i18n/template.toml ] && continue
    strip < "$f" > "$f.tmp"
    mv "$f.tmp" "$f"
done
