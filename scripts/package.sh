#!/bin/sh
# Packs the builds from scripts/kindle.sh build into dist/, for a release of VERSION:
#
#   dwindle-VERSION.tar.gz                the main build for each of Lab126's platforms, wario
#                                         and rex, the recovery and shim builds, the licences
#                                         that go with them, and THIRD-PARTY.md
#   dwindle-VERSION-kernel-source.tar.gz  the source of the kernels built into the main builds:
#                                         Amazon's linux-3.0.35 and linux-4.1.15, and modules/
#                                         with our patches, configs and build scripts, as GPLv2
#                                         asks
#   SHA256SUMS
#
# and target/release-notes.md. It needs Amazon's archives in kernel/.
set -eu
VERSION=$1
cd "$(dirname "$0")/.."
TARGET=armv7-unknown-linux-musleabihf
NAME=dwindle-$VERSION

# Each platform: its Kindle, its firmware, Amazon's archive, and the Linux tree in it.
platforms() {
    echo "wario|Kindle Paperwhite 3|5.16.2.1.1|Kindle_src_5.16.2.1.1_4097470002.tar.gz|linux-3.0.35"
    echo "rex|Kindle basic 10th generation|5.18.1.1.1|Kindle_src_5.18.1.1.1_4769670023.tar.gz|linux-4.1.15"
}

rm -rf dist target/package
mkdir -p dist "target/package/$NAME"
out=target/package/$NAME
platforms | while IFS='|' read -r platform _ _ _ _; do
    cp "target/$platform/$TARGET/release/dwindle" "$out/dwindle.main.$platform"
done
cp "target/recovery/$TARGET/release/dwindle" "$out/dwindle.recovery"
cp "target/$TARGET/release/dwindle-shim" "$out/init"
cp LICENSE "$out/LICENSE"
cp crates/ui/assets/icons.LICENSE "$out/LICENSE.icons"
cp modules/wario/firmware/LICENSE.sdma_firmware "$out/LICENSE.sdma_firmware"
cp THIRD-PARTY.md "$out/THIRD-PARTY.md"
{
    echo "# dwindle $VERSION"
    echo
    platforms | while IFS='|' read -r platform kindle firmware _ _; do
        echo "- \`dwindle.main.$platform\`: the main build for $platform, the $kindle's platform (firmware $firmware), with dwindle's kernel for it built in"
    done
    echo "- \`dwindle.recovery\`: the recovery build, for every Kindle"
    echo "- \`init\`: the shim, which goes at /sbin/init and chooses which build boots"
    echo
    echo "To install them, see README.md in dwindle's source at v$VERSION: from a clone of it,"
    echo "\`DWINDLE_RELEASE=path/to/$NAME scripts/kindle.sh install\`, which picks the main build"
    echo "for the Kindle it installs on."
    echo
    echo "dwindle is under the GNU General Public License, version 3 or later (LICENSE). The kernels"
    echo "built into the main builds are Linux, under the GPL version 2: their source is"
    echo "$NAME-kernel-source.tar.gz, beside this. The SDMA firmware linked into wario's kernel is"
    echo "NXP's, under LICENSE.sdma_firmware, and the icons are Tabler's, under LICENSE.icons."
    echo "THIRD-PARTY.md has the licences of the Rust crates built into the binaries."
} > "$out/README.md"
tar -C target/package -czf "dist/$NAME.tar.gz" "$NAME"

src=target/package/$NAME-kernel-source
mkdir -p "$src"
platforms | while IFS='|' read -r _ _ _ archive linux; do
    tar -xzOf "kernel/$archive" "gplrelease/$linux.tar.gz" > "$src/$linux.tar.gz"
done
git archive --format=tar "HEAD" modules | tar -x -C "$src"
{
    echo "# The source of dwindle $VERSION's kernels"
    echo
    platforms | while IFS='|' read -r platform kindle _ archive linux; do
        echo "- \`$linux.tar.gz\`: Amazon's kernel source for the $kindle, $platform's kernel, as in"
        echo "  $archive from Amazon"
    done
    echo "- \`modules/\`: dwindle's changes and additions, for each platform in a directory of its"
    echo "  own: \`<platform>/patches/series\` and the patches, \`<platform>/kernel.config\` over"
    echo "  Amazon's config beside it, dwindle's own modules, the firmware linked in, and the scripts"
    echo "  that build it all (\`build-kernel.sh\` and \`kernel-in-container.sh\`, with \`PLATFORM\`),"
    echo "  described in \`modules/README.md\`"
    echo
    echo "Linux is under the GNU General Public License, version 2, in COPYING inside the source."
} > "$src/README.md"
tar -C target/package -czf "dist/$NAME-kernel-source.tar.gz" "$NAME-kernel-source"

(cd dist && sha256sum ./*.tar.gz > SHA256SUMS)

previous=$(git describe --tags --abbrev=0 "HEAD^" 2>/dev/null || true)
{
    echo "dwindle $VERSION, for the Kindle Paperwhite 3 on firmware 5.16.2.1.1 and the Kindle"
    echo "basic 10th generation on 5.18.1.1.1."
    echo
    echo "- \`$NAME.tar.gz\`: the main builds, one for each Kindle's platform, and the recovery and"
    echo "  shim builds, and their licences"
    echo "- \`$NAME-kernel-source.tar.gz\`: the source of the kernels built into the main builds"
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
