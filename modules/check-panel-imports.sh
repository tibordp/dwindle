#!/bin/bash
# Run in rex's built tree by kernel-in-container.sh. Amazon's mxc_epdc_v2_fb.ko, a different
# build on each rex Kindle, is loaded into our kernel with its version checks waived, as their
# source can't build it, so this checks it in their place, for each Kindle's module: each symbol
# it imports must have the CRC it has in Amazon's kernel, or, if not, differ only in types the
# driver can't touch. A symbol Amazon's kernel exported without a CRC, 0, only has to be there.
#
# For a symbol whose CRC differs, the expansion of types its CRC is computed from is made for
# the file it's in, and compared with Amazon's, kept in modules/rex/amazons-symtypes. The
# symbol's own line has to match, and every type both have has to match too, but for the
# networking ones in modules/rex/mxc_epdc_v2_fb.networking. A type only one side reaches, through
# those, doesn't count.
set -e
AMAZONS=/in/rex/amazons-symtypes
ALLOWED=$(grep -v '^#' /in/rex/mxc_epdc_v2_fb.networking | grep . | sed 's/^/s#/')
failed=0
check() {
    while read -r crc symbol; do
        checked=$((checked + 1))
        ours=$(awk -v s="$symbol" '$2 == s { print $1 }' Module.symvers)
        [ "$ours" = "$crc" ] && continue
        if [ "$crc" = 0x00000000 ] && [ -n "$ours" ]; then continue; fi
        reference=$(grep -l -r "^$symbol " "$AMAZONS" | head -1)
        if [ -z "$reference" ]; then
            echo "$symbol: ${ours:-missing} here, $crc in Amazon's, and no expansion of Amazon's to tell why in $AMAZONS" >&2
            failed=1
            continue
        fi
        file=${reference#"$AMAZONS"/}
        make -s KBUILD_SYMTYPES=1 "$file" > /dev/null 2>&1 || { echo "$symbol: can't make $file here" >&2; failed=1; continue; }
        mine="$file"
        if [ "$(grep "^$symbol " "$reference")" != "$(grep "^$symbol " "$mine")" ]; then
            echo "$symbol: its own declaration differs from Amazon's" >&2
            failed=1
            continue
        fi
        for name in $(grep -o -E '^[st]#[A-Za-z_0-9]+ ' "$mine" | sort -u); do
            theirs=$(grep "^$name " "$reference" || true)
            here=$(grep "^$name " "$mine")
            [ -z "$theirs" ] || [ "$theirs" = "$here" ] && continue
            if ! printf '%s\n' "$ALLOWED" | grep -q -x "$name"; then
                echo "$symbol: ${name#?#} differs from Amazon's, and isn't one a panel driver can't touch" >&2
                failed=1
            fi
        done
    done < <(grep -v '^#' "$1")
}
for imports in /in/rex/mxc_epdc_v2_fb.*.imports; do
    checked=0
    check "$imports"
    sku=${imports#/in/rex/mxc_epdc_v2_fb.}
    echo "${sku%.imports}: the $checked symbols Amazon's panel driver uses are as in theirs, but for networking"
done
[ "$failed" = 0 ] || exit 1
