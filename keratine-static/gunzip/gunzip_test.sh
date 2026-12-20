#!/bin/bash
# Checks with gunzip that the gzip copy which StaticFiles sends is the file: BODY is the program that writes the body
# sent for a path, and each FILE of testdata/ that has a copy is compared with what gunzip makes of its body.
set -eu
body="$1"
shift
tmp="${TEST_TMPDIR:-$(mktemp -d)}"
for file in "$@"; do
    name="${file##*/testdata/}"
    "$body" "$name" > "$tmp/body.gz"
    if cmp -s "$tmp/body.gz" "$file"; then
        echo "FAIL: $name went as the file itself" >&2
        exit 1
    fi
    gunzip -c "$tmp/body.gz" > "$tmp/unpacked"
    cmp "$tmp/unpacked" "$file"
    echo "$name: $(wc -c < "$tmp/body.gz") bytes of gzip give back its $(wc -c < "$file")"
done
