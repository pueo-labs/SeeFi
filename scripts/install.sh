#!/bin/sh
# One-command installer for SeeFi (macOS & Linux).
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/pueo-labs/SeeFi/main/scripts/install.sh | sh
# Options:
#   SEEFI_INSTALL_DIR="$HOME/.local/bin"   Destination for release binaries
#   SEEFI_FROM_SOURCE=1                    Skip the release and build with cargo
#   SEEFI_RELEASE_BASE                     Local directory or base URL of the
#                                          release assets. Default: GitHub latest.
# A downloaded release that cannot start is not installed and does not fall
# back to a source build. Pass SEEFI_FROM_SOURCE=1 to build on purpose.
# seefi verify replays a synthetic fixture. It does not qualify a radio or a room.

set -eu

REPO="pueo-labs/SeeFi"
BIN_NAME="seefi"
UI_NAME="seefi-ui"
INSTALL_DIR="${SEEFI_INSTALL_DIR:-$HOME/.local/bin}"

say() {
    printf '%s\n' "$*"
}

err() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

detect_target() {
    os="$(uname -s)"
    arch="$(uname -m)"
    case "$os" in
        Linux) os_slug="linux" ;;
        Darwin) os_slug="macos" ;;
        *) err "unsupported OS '$os' (use scripts/install.ps1 on Windows)" ;;
    esac
    case "$arch" in
        x86_64 | amd64) arch_slug="x86_64" ;;
        arm64 | aarch64) arch_slug="aarch64" ;;
        *) err "unsupported CPU architecture '$arch'" ;;
    esac
    printf '%s-%s' "$os_slug" "$arch_slug"
}

verify_sha256() {
    file="$1"
    expected="$2"
    if command -v sha256sum >/dev/null 2>&1; then
        actual="$(sha256sum "$file" | awk '{print $1}')"
    elif command -v shasum >/dev/null 2>&1; then
        actual="$(shasum -a 256 "$file" | awk '{print $1}')"
    else
        printf 'error: neither sha256sum nor shasum found to verify release checksum\n' >&2
        return 1
    fi
    if [ "$actual" != "$expected" ]; then
        printf 'error: SHA-256 checksum mismatch for %s (expected %s, got %s)\n' "$file" "$expected" "$actual" >&2
        return 1
    fi
}

verify_release_attestation() {
    archive_path="$1"
    asset_name="$2"
    if [ -n "${SEEFI_RELEASE_BASE:-}" ]; then
        say "Note: SEEFI_RELEASE_BASE is set; verified SHA-256 checksum only (GitHub build provenance attestation was not checked)."
        return 0
    fi
    if command -v gh >/dev/null 2>&1; then
        if [ -n "${GH_TOKEN:-}" ] || [ -n "${GITHUB_TOKEN:-}" ] || gh auth status >/dev/null 2>&1; then
            if [ -z "${GH_TOKEN:-}" ] && [ -n "${GITHUB_TOKEN:-}" ]; then
                GH_TOKEN="$GITHUB_TOKEN" gh attestation verify "$archive_path" \
                    --repo "$REPO" \
                    --signer-workflow "pueo-labs/SeeFi/.github/workflows/release.yml" >/dev/null || {
                    printf 'error: GitHub build provenance attestation failed for %s\n' "$asset_name" >&2
                    return 1
                }
            else
                gh attestation verify "$archive_path" \
                    --repo "$REPO" \
                    --signer-workflow "pueo-labs/SeeFi/.github/workflows/release.yml" >/dev/null || {
                    printf 'error: GitHub build provenance attestation failed for %s\n' "$asset_name" >&2
                    return 1
                }
            fi
            return 0
        fi
        say "Note: gh CLI is not authenticated (set GH_TOKEN or run gh auth login); verified SHA-256 checksum only (GitHub build provenance attestation was not checked)."
        return 0
    fi
    say "Note: gh CLI not found; verified SHA-256 checksum only (GitHub build provenance attestation was not checked)."
    return 0
}

release_base() {
    if [ -n "${SEEFI_RELEASE_BASE:-}" ]; then
        printf '%s\n' "$SEEFI_RELEASE_BASE"
    else
        printf '%s\n' "https://github.com/${REPO}/releases/latest/download"
    fi
}

fetch_asset() {
    base="$1"
    name="$2"
    dest="$3"
    case "$base" in
        http://* | https://*)
            curl -fsSL "${base}/${name}" -o "$dest"
            ;;
        *)
            cp "${base}/${name}" "$dest"
            ;;
    esac
}

# Probe one executable. On failure, say why and that nothing was replaced.
probe_executable() {
    bin="$1"
    label="$2"
    err_file="$3"
    if "$bin" --version >/dev/null 2>"$err_file"; then
        return 0
    fi
    printf '%s\n' "${label} from this release cannot start on this machine." >&2
    if [ -s "$err_file" ]; then
        cat "$err_file" >&2
    fi
    printf '%s\n' "Existing binaries and PATH were not changed." >&2
    return 1
}

restore_previous() {
    backup="$1"
    dest_dir="$2"
    # Every earlier file has a complete backup, or the install stopped before touching it.
    for name in "$BIN_NAME" "$UI_NAME"; do
        if [ ! -f "${backup}/${name}" ]; then
            rm -f "${dest_dir}/${name}"
        elif ! cp -f "${backup}/${name}" "${dest_dir}/${name}"; then
            printf '%s\n' "Could not restore ${name}. The previous copy is in ${backup}." >&2
            return 1
        fi
    done
    rm -rf "$backup"
}

# Stage both executables on the destination filesystem, probe those copies,
# then rename them into place. The second rename rolls the first one back.
commit_release_binaries() {
    src_dir="$1"
    dest_dir="$2"
    probe_err="$3"
    backup=""
    staged_cli=""
    staged_ui=""

    # The caller checks the result of this function, which turns `set -e` off in here.
    mkdir -p "$dest_dir" || return 1
    backup="$(mktemp -d)" || return 1
    for name in "$BIN_NAME" "$UI_NAME"; do
        if [ -f "${dest_dir}/${name}" ] && ! cp -p "${dest_dir}/${name}" "${backup}/${name}"; then
            rm -rf "$backup"
            printf '%s\n' "Could not back up ${name}. Existing binaries and PATH were not changed." >&2
            return 1
        fi
    done

    if ! staged_cli="$(mktemp "${dest_dir}/.${BIN_NAME}-install.XXXXXX")" ||
        ! staged_ui="$(mktemp "${dest_dir}/.${UI_NAME}-install.XXXXXX")"; then
        rm -f "$staged_cli"
        rm -rf "$backup"
        printf '%s\n' "Could not write to ${dest_dir}. Existing binaries and PATH were not changed." >&2
        return 1
    fi

    if ! cp "${src_dir}/${BIN_NAME}" "$staged_cli"; then
        rm -f "$staged_cli" "$staged_ui"
        rm -rf "$backup"
        printf '%s\n' "Could not stage ${BIN_NAME}. Existing binaries and PATH were not changed." >&2
        return 1
    fi
    if ! cp "${src_dir}/${UI_NAME}" "$staged_ui"; then
        rm -f "$staged_cli" "$staged_ui"
        rm -rf "$backup"
        printf '%s\n' "Could not stage ${UI_NAME}. Existing binaries and PATH were not changed." >&2
        return 1
    fi
    chmod 755 "$staged_cli" "$staged_ui"

    if ! probe_executable "$staged_cli" "$BIN_NAME" "$probe_err"; then
        rm -f "$staged_cli" "$staged_ui"
        rm -rf "$backup"
        return 1
    fi
    if ! probe_executable "$staged_ui" "$UI_NAME" "$probe_err"; then
        rm -f "$staged_cli" "$staged_ui"
        rm -rf "$backup"
        return 1
    fi

    if ! mv -f "$staged_cli" "${dest_dir}/${BIN_NAME}"; then
        rm -f "$staged_cli" "$staged_ui"
        rm -rf "$backup"
        printf '%s\n' "Could not replace ${BIN_NAME}. Existing binaries and PATH were not changed." >&2
        return 1
    fi
    if ! mv -f "$staged_ui" "${dest_dir}/${UI_NAME}"; then
        printf '%s\n' "Could not replace ${UI_NAME}. Restoring the previous binaries." >&2
        rm -f "$staged_ui"
        restore_previous "$backup" "$dest_dir" || return 1
        printf '%s\n' "Existing binaries and PATH were not changed." >&2
        return 1
    fi

    if ! probe_executable "${dest_dir}/${BIN_NAME}" "$BIN_NAME" "$probe_err"; then
        restore_previous "$backup" "$dest_dir"
        return 1
    fi
    if ! probe_executable "${dest_dir}/${UI_NAME}" "$UI_NAME" "$probe_err"; then
        restore_previous "$backup" "$dest_dir"
        return 1
    fi

    rm -rf "$backup"
    return 0
}

# Returns 0 when both binaries are installed, 1 when no archive is published,
# and 2 when the archive was fetched but must not replace the current install.
try_release_install() {
    target="$1"
    base=""
    asset=""
    tmp_dir=""
    expected=""
    probe_err=""

    if [ -z "${SEEFI_RELEASE_BASE:-}" ]; then
        if ! command -v curl >/dev/null 2>&1 || ! command -v tar >/dev/null 2>&1; then
            return 1
        fi
    elif ! command -v tar >/dev/null 2>&1; then
        printf 'error: tar is required to unpack the release archive\n' >&2
        return 2
    fi

    base="$(release_base)"
    asset="${BIN_NAME}-${target}.tar.gz"
    tmp_dir="$(mktemp -d)"
    trap 'rm -rf "$tmp_dir"' EXIT INT TERM

    if ! fetch_asset "$base" "$asset" "${tmp_dir}/${asset}"; then
        rm -rf "$tmp_dir"
        trap - EXIT INT TERM
        if [ -n "${SEEFI_RELEASE_BASE:-}" ]; then
            printf 'error: could not read %s from %s\n' "$asset" "$base" >&2
            return 2
        fi
        return 1
    fi
    if ! fetch_asset "$base" "${asset}.sha256" "${tmp_dir}/${asset}.sha256"; then
        rm -rf "$tmp_dir"
        trap - EXIT INT TERM
        if [ -n "${SEEFI_RELEASE_BASE:-}" ]; then
            printf 'error: could not read %s.sha256 from %s\n' "$asset" "$base" >&2
            return 2
        fi
        return 1
    fi

    expected="$(awk '{print tolower($1)}' "${tmp_dir}/${asset}.sha256")"
    if [ -z "$expected" ] || [ "${#expected}" -ne 64 ]; then
        rm -rf "$tmp_dir"
        trap - EXIT INT TERM
        printf 'error: invalid SHA-256 checksum file for %s\n' "$asset" >&2
        printf '%s\n' "Existing binaries and PATH were not changed." >&2
        return 2
    fi
    if ! verify_sha256 "${tmp_dir}/${asset}" "$expected"; then
        rm -rf "$tmp_dir"
        trap - EXIT INT TERM
        printf '%s\n' "Existing binaries and PATH were not changed." >&2
        return 2
    fi
    if ! verify_release_attestation "${tmp_dir}/${asset}" "$asset"; then
        rm -rf "$tmp_dir"
        trap - EXIT INT TERM
        printf '%s\n' "Existing binaries and PATH were not changed." >&2
        return 2
    fi

    tar -xzf "${tmp_dir}/${asset}" -C "$tmp_dir"
    if [ ! -f "${tmp_dir}/${BIN_NAME}" ] || [ ! -f "${tmp_dir}/${UI_NAME}" ]; then
        rm -rf "$tmp_dir"
        trap - EXIT INT TERM
        printf 'error: release archive must contain %s and %s\n' "$BIN_NAME" "$UI_NAME" >&2
        printf '%s\n' "Existing binaries and PATH were not changed." >&2
        return 2
    fi
    chmod 755 "${tmp_dir}/${BIN_NAME}" "${tmp_dir}/${UI_NAME}"

    probe_err="${tmp_dir}/probe.err"
    if ! probe_executable "${tmp_dir}/${BIN_NAME}" "$BIN_NAME" "$probe_err"; then
        rm -rf "$tmp_dir"
        trap - EXIT INT TERM
        return 2
    fi
    if ! probe_executable "${tmp_dir}/${UI_NAME}" "$UI_NAME" "$probe_err"; then
        rm -rf "$tmp_dir"
        trap - EXIT INT TERM
        return 2
    fi

    fetch_status=0
    commit_release_binaries "$tmp_dir" "$INSTALL_DIR" "$probe_err" || fetch_status=$?
    if [ "$fetch_status" -ne 0 ]; then
        rm -rf "$tmp_dir"
        trap - EXIT INT TERM
        return 2
    fi

    rm -rf "$tmp_dir"
    trap - EXIT INT TERM

    say "Installed ${BIN_NAME} and ${UI_NAME} (${target} release) to ${INSTALL_DIR}"
    case ":${PATH}:" in
        *":${INSTALL_DIR}:"*) ;;
        *) say "Note: add ${INSTALL_DIR} to your PATH, e.g.: export PATH=\"${INSTALL_DIR}:\$PATH\"" ;;
    esac
    return 0
}

install_from_source() {
    if ! command -v cargo >/dev/null 2>&1; then
        err "cargo is not installed. Install Rust (>= 1.88) from https://rustup.rs and re-run with SEEFI_FROM_SOURCE=1."
    fi
    say "Building ${BIN_NAME} (0 external crates) and ${UI_NAME} (winit + softbuffer) from source..."
    cargo install --git "https://github.com/${REPO}.git" --locked --force seefi-cli seefi-ui
}

main() {
    target=""
    status=0
    if [ "${SEEFI_FROM_SOURCE:-0}" = "1" ]; then
        install_from_source
        if command -v "$BIN_NAME" >/dev/null 2>&1; then
            "$BIN_NAME" --version
            say "Try: ${BIN_NAME} verify"
            say "seefi verify replays a synthetic fixture. It does not qualify a physical radio or a room."
        else
            say "Installed via cargo. Ensure \$HOME/.cargo/bin is in your PATH, then run: ${BIN_NAME} verify"
        fi
        exit 0
    fi

    target="$(detect_target)"
    try_release_install "$target" || status=$?
    if [ "$status" -eq 0 ]; then
        "${INSTALL_DIR}/${BIN_NAME}" --version
        "${INSTALL_DIR}/${UI_NAME}" --version
        say "Try: ${BIN_NAME} verify"
        say "seefi verify replays a synthetic fixture. It does not qualify a physical radio or a room."
        exit 0
    fi
    if [ "$status" -eq 2 ]; then
        printf '%s\n' "The prebuilt release was not installed." >&2
        printf '%s\n' "To build against this machine's libraries instead, re-run with SEEFI_FROM_SOURCE=1." >&2
        exit 1
    fi
    say "No prebuilt release found for ${target}."
    say "Build from source with SEEFI_FROM_SOURCE=1, or:"
    say "  cargo install --git https://github.com/${REPO}.git --locked --force seefi-cli seefi-ui"
    exit 1
}

write_fake_bin() {
    path="$1"
    code="$2"
    printf '#!/bin/sh\n%s\n' "$code" >"$path"
    chmod 755 "$path"
}

hash_file() {
    file="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$file" | awk '{print $1}'
    else
        shasum -a 256 "$file" | awk '{print $1}'
    fi
}

pack_release() {
    payload="$1"
    dest_dir="$2"
    archive="seefi-linux-x86_64.tar.gz"
    mkdir -p "$dest_dir"
    tar -czf "${dest_dir}/${archive}" -C "$payload" seefi seefi-ui
    hash="$(hash_file "${dest_dir}/${archive}")"
    printf '%s  %s\n' "$hash" "$archive" >"${dest_dir}/${archive}.sha256"
}

assert_unchanged() {
    dest="$1"
    profile="$2"
    if ! cmp -s "$dest/seefi" "$dest/seefi.orig"; then
        err "seefi bytes changed"
    fi
    if ! cmp -s "$dest/seefi-ui" "$dest/seefi-ui.orig"; then
        err "seefi-ui bytes changed"
    fi
    if ! cmp -s "$profile" "$profile.orig"; then
        err "shell profile changed"
    fi
}

self_test() {
    work=""
    payload=""
    rel=""
    dest=""
    profile=""
    out=""
    err_file=""
    status=0
    mv_dir=""
    real_mv=""

    if ! command -v tar >/dev/null 2>&1; then
        err "self-test requires tar"
    fi
    if ! command -v sha256sum >/dev/null 2>&1 && ! command -v shasum >/dev/null 2>&1; then
        err "self-test requires sha256sum or shasum"
    fi

    work="$(mktemp -d)"
    trap 'rm -rf "$work"' EXIT INT TERM
    profile="${work}/home/.bashrc"
    mkdir -p "${work}/home"
    printf '# sentinel profile\n' >"$profile"
    cp "$profile" "$profile.orig"

    # Negative control: checksum-valid archive, CLI starts, UI does not.
    payload="${work}/bad-ui"
    rel="${work}/bad-ui-rel"
    dest="${work}/bad-ui-dest"
    mkdir -p "$payload" "$dest"
    write_fake_bin "$payload/seefi" "echo seefi-new; exit 0"
    write_fake_bin "$payload/seefi-ui" "echo GLIBC_2.43 not found >&2; exit 1"
    printf 'old-seefi\n' >"$dest/seefi"
    printf 'old-seefi-ui\n' >"$dest/seefi-ui"
    cp "$dest/seefi" "$dest/seefi.orig"
    cp "$dest/seefi-ui" "$dest/seefi-ui.orig"
    pack_release "$payload" "$rel"
    out="${work}/bad-ui.out"
    err_file="${work}/bad-ui.err"
    status=0
    (
        INSTALL_DIR="$dest"
        SEEFI_RELEASE_BASE="$rel"
        try_release_install linux-x86_64
    ) >"$out" 2>"$err_file" || status=$?
    if [ "$status" -eq 0 ]; then
        err "unlaunchable seefi-ui was installed"
    fi
    if [ "$status" -ne 2 ]; then
        err "unlaunchable seefi-ui returned status ${status}, want 2"
    fi
    if grep -q "Installed " "$out"; then
        err "failed UI install reported success"
    fi
    if ! grep -q "seefi-ui from this release cannot start" "$err_file"; then
        err "failed UI install did not explain why"
    fi
    if ! grep -q "GLIBC_2.43 not found" "$err_file"; then
        err "failed UI install hid the loader diagnostic"
    fi
    assert_unchanged "$dest" "$profile"
    say "negative control: broken seefi-ui left both binaries and the profile alone"

    # Failed update of the second binary rolls the first replacement back.
    payload="${work}/rollback"
    rel="${work}/rollback-rel"
    dest="${work}/rollback-dest"
    mkdir -p "$payload" "$dest"
    write_fake_bin "$payload/seefi" "echo seefi-new; exit 0"
    write_fake_bin "$payload/seefi-ui" "echo seefi-ui-new; exit 0"
    printf 'old-seefi\n' >"$dest/seefi"
    printf 'old-seefi-ui\n' >"$dest/seefi-ui"
    cp "$dest/seefi" "$dest/seefi.orig"
    cp "$dest/seefi-ui" "$dest/seefi-ui.orig"
    pack_release "$payload" "$rel"
    mv_dir="${work}/mv-bin"
    mkdir -p "$mv_dir"
    real_mv="$(command -v mv)"
    cat >"${mv_dir}/mv" <<EOF
#!/bin/sh
last=
for last in "\$@"; do
    :
done
base=\$(basename "\$last")
if [ "\$base" = "seefi-ui" ]; then
    echo "refusing to replace seefi-ui" >&2
    exit 1
fi
exec '${real_mv}' "\$@"
EOF
    chmod 755 "${mv_dir}/mv"
    out="${work}/rollback.out"
    err_file="${work}/rollback.err"
    status=0
    (
        PATH="${mv_dir}:${PATH}"
        INSTALL_DIR="$dest"
        SEEFI_RELEASE_BASE="$rel"
        try_release_install linux-x86_64
    ) >"$out" 2>"$err_file" || status=$?
    if [ "$status" -eq 0 ]; then
        err "second-binary replacement failure was treated as success"
    fi
    if grep -q "Installed " "$out"; then
        err "rolled-back install reported success"
    fi
    if ! grep -q "Restoring the previous binaries" "$err_file"; then
        err "second-binary failure did not restore"
    fi
    assert_unchanged "$dest" "$profile"
    say "rollback: second replacement failure restored both binaries"

    # A backup that cannot be made stops the install before anything is replaced.
    dest="${work}/no-backup-dest"
    mkdir -p "$dest"
    printf 'old-seefi\n' >"$dest/seefi"
    printf 'old-seefi-ui\n' >"$dest/seefi-ui"
    cp "$dest/seefi" "$dest/seefi.orig"
    cp "$dest/seefi-ui" "$dest/seefi-ui.orig"
    printf '#!/bin/sh\n[ "$1" = "-p" ] && exit 1\nexec "%s" "$@"\n' "$(command -v cp)" >"${mv_dir}/cp"
    chmod 755 "${mv_dir}/cp"
    err_file="${work}/no-backup.err"
    status=0
    (
        PATH="${mv_dir}:${PATH}"
        INSTALL_DIR="$dest"
        SEEFI_RELEASE_BASE="$rel"
        try_release_install linux-x86_64
    ) >/dev/null 2>"$err_file" || status=$?
    if [ "$status" -eq 0 ] || ! grep -q "Could not back up seefi" "$err_file"; then
        err "a failed backup did not stop the install"
    fi
    assert_unchanged "$dest" "$profile"
    say "failed backup: the install stopped and left both binaries alone"

    # Positive control: fresh directory, both executables, profile untouched.
    payload="${work}/good"
    rel="${work}/good-rel"
    dest="${work}/good-dest"
    mkdir -p "$payload"
    write_fake_bin "$payload/seefi" "echo seefi-new; exit 0"
    write_fake_bin "$payload/seefi-ui" "echo seefi-ui-new; exit 0"
    pack_release "$payload" "$rel"
    out="${work}/good.out"
    err_file="${work}/good.err"
    status=0
    (
        INSTALL_DIR="$dest"
        SEEFI_RELEASE_BASE="$rel"
        try_release_install linux-x86_64
    ) >"$out" 2>"$err_file" || status=$?
    if [ "$status" -ne 0 ]; then
        printf '%s\n' "$(cat "$err_file")" >&2
        err "good archive did not install"
    fi
    if ! grep -q "Installed seefi and seefi-ui" "$out"; then
        err "good archive did not report installation"
    fi
    if [ -s "$err_file" ]; then
        err "good archive wrote to stderr"
    fi
    got="$( "$dest/seefi" --version )"
    if [ "$got" != "seefi-new" ]; then
        err "installed seefi did not start"
    fi
    got="$( "$dest/seefi-ui" --version )"
    if [ "$got" != "seefi-ui-new" ]; then
        err "installed seefi-ui did not start"
    fi
    if ! cmp -s "$profile" "$profile.orig"; then
        err "shell profile changed after success"
    fi
    say "positive control: fresh install starts both binaries"

    # A bad checksum must not replace a working install.
    payload="${work}/checksum"
    rel="${work}/checksum-rel"
    dest="${work}/checksum-dest"
    mkdir -p "$payload" "$dest"
    write_fake_bin "$payload/seefi" "echo seefi-new; exit 0"
    write_fake_bin "$payload/seefi-ui" "echo seefi-ui-new; exit 0"
    printf 'old-seefi\n' >"$dest/seefi"
    printf 'old-seefi-ui\n' >"$dest/seefi-ui"
    cp "$dest/seefi" "$dest/seefi.orig"
    cp "$dest/seefi-ui" "$dest/seefi-ui.orig"
    pack_release "$payload" "$rel"
    printf '%s  %s\n' "0000000000000000000000000000000000000000000000000000000000000000" "seefi-linux-x86_64.tar.gz" >"${rel}/seefi-linux-x86_64.tar.gz.sha256"
    status=0
    (
        INSTALL_DIR="$dest"
        SEEFI_RELEASE_BASE="$rel"
        try_release_install linux-x86_64
    ) >/dev/null 2>"${work}/checksum.err" || status=$?
    if [ "$status" -ne 2 ]; then
        err "bad checksum returned status ${status}, want 2"
    fi
    if ! grep -q "checksum mismatch" "${work}/checksum.err"; then
        err "bad checksum was not reported"
    fi
    assert_unchanged "$dest" "$profile"
    say "checksum mismatch left the existing install alone"

    # Build provenance attestation checks: failing gh attestation blocks, passing gh pins signer workflow, unauthenticated/missing gh states SHA-256 only.
    att_dir="${work}/att"
    mkdir -p "$att_dir/bin" "$att_dir/emptybin"
    printf 'archive-bytes\n' >"${att_dir}/sample.tar.gz"
    write_fake_bin "${att_dir}/bin/gh" 'if [ "$1" = "auth" ]; then exit 0; fi; printf "%s\n" "$*" > "'"${att_dir}"'/gh.args"; exit 1'
    status=0
    (
        SEEFI_RELEASE_BASE=""
        PATH="${att_dir}/bin:${PATH}"
        verify_release_attestation "${att_dir}/sample.tar.gz" "sample.tar.gz"
    ) >/dev/null 2>"${att_dir}/att.err" || status=$?
    if [ "$status" -eq 0 ] || ! grep -q "attestation failed" "${att_dir}/att.err"; then
        err "failing gh attestation verify was not rejected"
    fi
    write_fake_bin "${att_dir}/bin/gh" 'if [ "$1" = "auth" ]; then exit 0; fi; printf "%s\n" "$*" > "'"${att_dir}"'/gh.args"; exit 0'
    (
        SEEFI_RELEASE_BASE=""
        PATH="${att_dir}/bin:${PATH}"
        verify_release_attestation "${att_dir}/sample.tar.gz" "sample.tar.gz"
    ) || err "passing gh attestation verify failed"
    if ! grep -q -- "--signer-workflow pueo-labs/SeeFi/.github/workflows/release.yml" "${att_dir}/gh.args"; then
        err "gh attestation verify did not pin release.yml signer workflow"
    fi
    write_fake_bin "${att_dir}/bin/gh" 'if [ "$1" = "auth" ]; then exit 1; fi; echo "unexpected verify call" >&2; exit 9'
    unauth_out="$(
        SEEFI_RELEASE_BASE=""
        GH_TOKEN=""
        GITHUB_TOKEN=""
        PATH="${att_dir}/bin:${PATH}"
        verify_release_attestation "${att_dir}/sample.tar.gz" "sample.tar.gz"
    )"
    if ! printf '%s\n' "$unauth_out" | grep -q "verified SHA-256 checksum only"; then
        err "unauthenticated gh fallback did not state SHA-256 only"
    fi
    no_gh_out="$(
        SEEFI_RELEASE_BASE=""
        PATH="${att_dir}/emptybin"
        verify_release_attestation "${att_dir}/sample.tar.gz" "sample.tar.gz"
    )"
    if ! printf '%s\n' "$no_gh_out" | grep -q "verified SHA-256 checksum only"; then
        err "missing gh fallback did not state SHA-256 only"
    fi
    say "attestation checks: fail closed, pinned signer workflow, honest fallback"

    rm -rf "$work"
    trap - EXIT INT TERM
    say "install.sh self-test passed"
}

case "${1:-}" in
    --self-test)
        self_test
        ;;
    "")
        main "$@"
        ;;
    *)
        err "unknown argument: $1"
        ;;
esac
