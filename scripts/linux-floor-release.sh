#!/bin/sh
# Build seefi and seefi-ui inside the Ubuntu 22.04 release floor (glibc 2.35),
# package the exact archive, and install that archive into a fresh home.
# The caller is the container job. This script does not install host packages.
set -eu

# The names scripts/install.sh asks for.
arch=$(uname -m)
case "$arch" in
    x86_64 | aarch64) ;;
    *)
        printf 'error: no published archive for CPU architecture %s\n' "$arch" >&2
        exit 1
        ;;
esac

root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
cd "$root"

version=$(getconf GNU_LIBC_VERSION)
printf '%s\n' "$version"
if [ "$version" != "glibc 2.35" ]; then
    printf 'error: Linux release floor requires glibc 2.35, found %s\n' "$version" >&2
    exit 1
fi

if command -v git >/dev/null 2>&1; then
    git config --global --add safe.directory "$root"
fi

cargo build --workspace --release --locked

sh scripts/check-glibc-ceiling.sh 2.35 \
    target/release/seefi \
    target/release/seefi-ui

target/release/seefi --version
target/release/seefi-ui --version
target/release/seefi self-check
target/release/seefi verify
target/release/seefi verify-live-adapter
target/release/seefi csi-verify
target/release/seefi verify-csi-stream
target/release/seefi rti-verify
target/release/seefi localize-verify
target/release/seefi holo-verify
target/release/seefi radar-verify
target/release/seefi track-verify
target/release/seefi verify-rti-stream
target/release/seefi verify-wifi-scan
target/release/seefi verify-bench-tools
target/release/seefi-ui --bench
target/release/seefi repo-check

mkdir -p dist/stage
cp target/release/seefi dist/stage/seefi
cp target/release/seefi-ui dist/stage/seefi-ui
chmod 755 dist/stage/seefi dist/stage/seefi-ui
archive="seefi-linux-${arch}.tar.gz"
tar -czf "dist/${archive}" -C dist/stage seefi seefi-ui
(
    cd dist
    sha256sum "${archive}" > "${archive}.sha256"
)
cat "dist/${archive}.sha256"

fresh=$(mktemp -d)
profile="${fresh}/home/.bashrc"
install_dir="${fresh}/home/.local/bin"
mkdir -p "${fresh}/home"
printf '# sentinel profile\n' >"$profile"
before=$(cksum "$profile")

env HOME="${fresh}/home" \
    SEEFI_INSTALL_DIR="$install_dir" \
    SEEFI_RELEASE_BASE="${root}/dist" \
    sh scripts/install.sh

after=$(cksum "$profile")
if [ "$before" != "$after" ]; then
    printf 'error: fresh-home install modified the shell profile\n' >&2
    exit 1
fi

work=$(mktemp -d)
(
    cd "$work"
    "${install_dir}/seefi" --version
    "${install_dir}/seefi" verify
)
"${install_dir}/seefi-ui" --version | tee "${fresh}/seefi-ui-startup.txt"
printf '%s\n' "UI startup receipt:"
cat "${fresh}/seefi-ui-startup.txt"
printf '%s\n' "Synthetic seefi verify passed on the packaged linux-${arch} archive. This is not a physical radio or room qualification."
