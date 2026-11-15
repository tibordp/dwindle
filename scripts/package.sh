#!/bin/sh
# Packs the builds from scripts/kindle.sh build into dist/, for a release of VERSION:
#
#   dwindle-VERSION.tar.gz                the main, recovery and shim builds, the licences that
#                                         go with them, and THIRD-PARTY.md
#   dwindle-VERSION-kernel-source.tar.gz  the source of the kernel built into the main build:
#                                         Amazon's linux-3.0.35, and modules/ with our patches,
#                                         config and build scripts, as GPLv2 asks
#   SHA256SUMS
#
# and target/release-notes.md. It needs Amazon's archive in kernel/.
set -eu
VERSION=$1
cd "$(dirname "$0")/.."
TARGET=armv7-unknown-linux-musleabihf
ARCHIVE=kernel/Kindle_src_5.16.2.1.1_4097470002.tar.gz
NAME=dwindle-$VERSION

rm -rf dist target/package
mkdir -p dist "target/package/$NAME"
out=target/package/$NAME
cp "target/$TARGET/release/dwindle" "$out/dwindle.main"
cp "target/recovery/$TARGET/release/dwindle" "$out/dwindle.recovery"
cp "target/$TARGET/release/dwindle-shim" "$out/init"
cp LICENSE "$out/LICENSE"
cp crates/ui/assets/icons.LICENSE "$out/LICENSE.icons"
cp modules/wario/firmware/LICENSE.sdma_firmware "$out/LICENSE.sdma_firmware"
cp THIRD-PARTY.md "$out/THIRD-PARTY.md"
cat > "$out/README.md" <<README
# dwindle $VERSION

- \`dwindle.main\`: the main build, with dwindle's kernel built in
- \`dwindle.recovery\`: the recovery build
- \`init\`: the shim, which goes at /sbin/init and chooses which of them boots

To install them, see README.md in dwindle's source at v$VERSION: from a clone of it,
\`DWINDLE_RELEASE=path/to/$NAME scripts/kindle.sh install\`.

dwindle is under the GNU General Public License, version 3 or later (LICENSE). The kernel
built into the main build is Linux, under the GPL version 2: its source is
$NAME-kernel-source.tar.gz, beside this. The SDMA firmware linked into that kernel is NXP's,
under LICENSE.sdma_firmware, and the icons are Tabler's, under LICENSE.icons. THIRD-PARTY.md
has the licences of the Rust crates built into the binaries.
README
tar -C target/package -czf "dist/$NAME.tar.gz" "$NAME"

src=target/package/$NAME-kernel-source
mkdir -p "$src"
tar -xzOf "$ARCHIVE" gplrelease/linux-3.0.35.tar.gz > "$src/linux-3.0.35.tar.gz"
git archive --format=tar "HEAD" modules | tar -x -C "$src"
cat > "$src/README.md" <<README
# The source of dwindle $VERSION's kernel

- \`linux-3.0.35.tar.gz\`: Amazon's kernel source for the Kindle Paperwhite 3, as in
  Kindle_src_5.16.2.1.1_4097470002.tar.gz from Amazon
- \`modules/\`: dwindle's changes and additions: for the Paperwhite 3's platform, wario,
  \`wario/patches/series\` and the patches, \`wario/kernel.config\` over Amazon's
  \`wario/config-3.0.35-lab126\`, dwindle's own modules, the firmware linked in, and the
  scripts that build it all (\`build-kernel.sh\` and \`kernel-in-container.sh\`), described in
  \`modules/README.md\`

Linux is under the GNU General Public License, version 2, in COPYING inside the source.
README
tar -C target/package -czf "dist/$NAME-kernel-source.tar.gz" "$NAME-kernel-source"

(cd dist && sha256sum ./*.tar.gz > SHA256SUMS)

previous=$(git describe --tags --abbrev=0 "HEAD^" 2>/dev/null || true)
{
    echo "dwindle $VERSION, for the Kindle Paperwhite 3 on firmware 5.16.2.1.1."
    echo
    echo "- \`$NAME.tar.gz\`: the main, recovery and shim builds, and their licences"
    echo "- \`$NAME-kernel-source.tar.gz\`: the source of the kernel built into the main build"
    echo
    echo "README.md in the source says how to install them, and their risks."
    echo
    if [ -n "$previous" ]; then
        echo "## Since $previous"
        echo
        git log --reverse --format='- %s' "$previous..HEAD^"
    fi
} > target/release-notes.md
ls -la dist
