#!/bin/sh
# Compares rdtc with dtc on every board file of a Linux source tree.
#
#   tests/kernel.sh LINUX_DIR [ARCH...]
#
# Needs dtc and a C preprocessor (clang or gcc) and a built target/release/rdtc.
# Files that do not preprocess, or that dtc rejects, are counted separately.
set -eu
linux=${1:?usage: tests/kernel.sh LINUX_DIR [ARCH...]}
shift
[ $# -gt 0 ] || set -- arm arm64 riscv
RDTC=$(cd "$(dirname "$0")/.." && pwd)/target/release/rdtc
CC=${CC:-cc}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
export RDTC CC TMP
cd "$linux"

cat > "$TMP/one" <<'EOF'
#!/bin/sh
f=$1
t=$TMP/$$
# Next to the source, because /include/ and /incbin/ are relative to it.
src=$(dirname "$f")/.rdtc-$$.dts
trap 'rm -f "$t".* "$src"' EXIT
$CC -E -nostdinc -Iinclude -Iscripts/dtc/include-prefixes -I"$(dirname "$f")" \
    -undef -D__DTS__ -x assembler-with-cpp "$f" -o "$src" 2>/dev/null ||
    { echo "unprocessed"; exit; }
for flags in "" "-@"; do
    dtc -q -O dtb $flags -o "$t.a" "$src" 2>/dev/null || { echo "rejected"; exit; }
    "$RDTC" -q -O dtb $flags -o "$t.b" "$src" 2>/dev/null && cmp -s "$t.a" "$t.b" ||
        { echo "DIFFERENT $f $flags"; exit; }
    # And back again.
    "$RDTC" -q -I dtb -O dts -o "$t.dts" "$t.b" 2>/dev/null &&
        "$RDTC" -q -O dtb -o "$t.c" "$t.dts" 2>/dev/null && cmp -s "$t.b" "$t.c" ||
        { echo "ROUND-TRIP $f $flags"; exit; }
done
echo "identical"
EOF
chmod +x "$TMP/one"
for arch; do find "arch/$arch/boot/dts" -name '*.dts' -o -name '*.dtso'; done |
    xargs -P "${JOBS:-4}" -n 1 "$TMP/one" | sort | uniq -c | tee "$TMP/result"
! grep -Eq 'DIFFERENT|ROUND-TRIP' "$TMP/result"
