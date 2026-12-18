#!/usr/bin/env bash
# Build a macOS disk image (.dmg) for nimbus-gui.
#
# The script is independent of the calling directory: it finds the repository from its own
# path, builds the release binary with the workspace's Rust 1.100.1 toolchain, stages a
# Nimbus.app bundle beside an Applications link, creates a compressed disk image with
# hdiutil and checks what it built (the image, the app-bundle layout, Info.plist and the
# licence files). It also prints the artifact's absolute path, size and SHA-256.
#
# Outputs (default): dist/macos/nimbus-gui-<version>-<arch>.dmg
#   where <arch> is aarch64 on Apple Silicon or x86_64 on Intel (from uname -m).
#
# Examples:
#   packaging/macos/build.sh                      # build binary and .dmg
#   packaging/macos/build.sh --skip-build         # package target/release/nimbus-gui
#   packaging/macos/build.sh --no-dmg             # stage and check Nimbus.app only
#   CARGO_TARGET_DIR=/big/target packaging/macos/build.sh
#
# Creating a disk image needs macOS. --no-dmg stages the app bundle under <out-dir>/stage
# without an image (the stage is the signing input for a signed release) and also works on
# other hosts for checking the bundle layout.
#
# The disk image is unsigned; signing and notarization are the owner's release steps.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/../.." && pwd)"
PACKAGING_DIR="$SCRIPT_DIR"

# Pinned to the workspace's GUI toolchain (see HANDOFF.md / AGENTS.md).
RUST_TOOLCHAIN="1.100.1"

# Values mirrored in Info.plist.in; kept here so the built bundle can be checked against them.
BUNDLE_NAME="Nimbus"
BUNDLE_ID="io.github.peachgb.nimbus"
VOLUME_NAME="Nimbus"
MINIMUM_SYSTEM_VERSION="12.0"
ICON_NAME="Nimbus.icns"
PLIST_TEMPLATE="$PACKAGING_DIR/Info.plist.in"
ICON_FILE="$PACKAGING_DIR/nimbus-gui.icns"

TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
OUT_DIR="$REPO_ROOT/dist/macos"
SKIP_BUILD=0
NO_DMG=0
BINARY=""
SCRATCH=""
MOUNT_POINT=""
VERSION=""
ARCH=""
ARTIFACT=""

log() {
    printf '==> %s\n' "$*"
}

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

# Fails before any work with the missing tool and why it's needed, so the user can install it
# without reading the script.
require_command() {
    local command="$1"
    local purpose="$2"
    command -v "$command" >/dev/null 2>&1 ||
        die "missing required tool '$command' ($purpose)"
}

usage() {
    cat <<EOF
Build a macOS disk image (.dmg) for nimbus-gui.

Usage: packaging/macos/build.sh [options]

Options:
  --skip-build             Reuse the already-built release binary at
                           <target-dir>/release/nimbus-gui instead of running cargo.
  --binary PATH            Package this executable (implies --skip-build).
  --target-dir DIR         Cargo target directory (default: \$CARGO_TARGET_DIR or
                           <repo>/target).
  --out-dir DIR            Where to write artifacts (default: <repo>/dist/macos).
  --no-dmg                 Stage and check Nimbus.app under <out-dir>/stage without
                           creating a disk image; the stage is the signing input for
                           a signed release. Works on non-macOS hosts for checking
                           the bundle layout; building a .dmg requires macOS.
  -h, --help               Show this help.

Outputs:
  <out-dir>/nimbus-gui-<version>-<arch>.dmg
    <arch> is aarch64 on Apple Silicon or x86_64 on Intel (from uname -m).

The release binary is built with: cargo +${RUST_TOOLCHAIN} build --release -p nimbus-gui --locked
The disk image is not signed.
EOF
}

parse_args() {
    while (($# > 0)); do
        case "$1" in
            --skip-build)
                SKIP_BUILD=1
                shift
                ;;
            --no-dmg)
                NO_DMG=1
                shift
                ;;
            --binary)
                (($# >= 2)) || die "--binary needs a path"
                BINARY="$2"
                SKIP_BUILD=1
                shift 2
                ;;
            --binary=*)
                BINARY="${1#*=}"
                SKIP_BUILD=1
                shift
                ;;
            --target-dir)
                (($# >= 2)) || die "--target-dir needs a directory"
                TARGET_DIR="$2"
                shift 2
                ;;
            --target-dir=*)
                TARGET_DIR="${1#*=}"
                shift
                ;;
            --out-dir)
                (($# >= 2)) || die "--out-dir needs a directory"
                OUT_DIR="$2"
                shift 2
                ;;
            --out-dir=*)
                OUT_DIR="${1#*=}"
                shift
                ;;
            -h|--help)
                usage
                exit 0
                ;;
            *)
                usage >&2
                die "unknown argument: $1"
                ;;
        esac
    done
}

is_darwin() {
    [[ "$(uname -s)" == "Darwin" ]]
}

# A .dmg can only be assembled on macOS. --no-dmg is the staging and checking path, and
# running it on another host keeps the bundle layout testable (binary format and Info.plist
# value checks are skipped there).
assert_host() {
    if is_darwin; then
        return
    fi
    if ((NO_DMG)); then
        log "Not on macOS: staging and checking the app bundle only (no .dmg is built)"
        return
    fi
    die "packaging/macos/build.sh must run on macOS to build a .dmg (use --no-dmg to stage the bundle on other hosts)"
}

absolute_path() {
    case "$1" in
        /*) printf '%s\n' "$1" ;;
        *) printf '%s/%s\n' "$PWD" "$1" ;;
    esac
}

resolve_paths() {
    TARGET_DIR="$(absolute_path "$TARGET_DIR")"
    OUT_DIR="$(absolute_path "$OUT_DIR")"
    if [[ -n "$BINARY" ]]; then
        BINARY="$(absolute_path "$BINARY")"
    else
        BINARY="$TARGET_DIR/release/nimbus-gui"
    fi
}

detect_arch() {
    case "$(uname -m)" in
        arm64|aarch64)
            ARCH="aarch64"
            ;;
        x86_64)
            ARCH="x86_64"
            ;;
        *)
            die "unsupported host architecture: $(uname -m)"
            ;;
    esac
}

workspace_version() {
    local version
    version="$(
        awk '
            /^\[workspace\.package\]$/ { in_section = 1; next }
            /^\[/ { in_section = 0 }
            in_section && /^version[[:space:]]*=/ {
                sub(/^[^=]*=[[:space:]]*/, "")
                gsub(/["[:space:]]/, "")
                print
                exit
            }
        ' "$REPO_ROOT/Cargo.toml"
    )"
    [[ -n "$version" ]] || die "couldn't read the workspace version from $REPO_ROOT/Cargo.toml"
    printf '%s\n' "$version"
}

# CFBundleShortVersionString is one to three dot-separated integers. The workspace version
# goes into both version keys, so a prerelease suffix such as 0.4.0-rc1 would make the
# property list invalid; catch it here instead of at install time. The case patterns are
# kept simple because macOS ships bash 3.2.
assert_bundle_version() {
    local version="$1"
    local dots
    case "$version" in
        ''|*[!0-9.]*|.*|*.|*..*)
            die "workspace version '$version' is not a valid macOS bundle version (expected one to three dot-separated numbers, e.g. 0.3.0)"
            ;;
    esac
    dots="$(printf '%s' "$version" | tr -cd '.' | wc -c | tr -d ' ')"
    ((dots <= 2)) ||
        die "workspace version '$version' has more than three parts (expected one to three dot-separated numbers, e.g. 0.3.0)"
}

sha256_of() {
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    elif command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        die "missing required tool 'shasum' or 'sha256sum' (used for artifact checksums)"
    fi
}

cleanup() {
    if [[ -n "$MOUNT_POINT" ]]; then
        hdiutil detach "$MOUNT_POINT" >/dev/null 2>&1 ||
            hdiutil detach "$MOUNT_POINT" -force >/dev/null 2>&1 || true
        MOUNT_POINT=""
    fi
    if [[ -n "$SCRATCH" && -d "$SCRATCH" ]]; then
        rm -rf -- "$SCRATCH"
    fi
}

ensure_scratch() {
    if [[ -z "$SCRATCH" ]]; then
        mkdir -p "${TMPDIR:-/tmp}"
        SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/nimbus-pkg.XXXXXX")"
    fi
}

build_binary() {
    if ((SKIP_BUILD)); then
        [[ -f "$BINARY" && -x "$BINARY" ]] || die "no built binary at $BINARY; build it first or omit --skip-build"
        log "Reusing $BINARY"
        return
    fi
    log "Building nimbus-gui (release) with Rust $RUST_TOOLCHAIN"
    (
        cd "$REPO_ROOT"
        cargo "+$RUST_TOOLCHAIN" build --release -p nimbus-gui --locked --target-dir "$TARGET_DIR"
    )
    [[ -f "$BINARY" && -x "$BINARY" ]] || die "cargo finished without producing $BINARY"
}

# --- app bundle ---------------------------------------------------------------

# BSD install on macOS has no -D, so create the parent directory first and then copy.
copy_file() {
    local source="$1"
    local destination="$2"
    local mode="$3"
    mkdir -p "$(dirname "$destination")"
    cp "$source" "$destination"
    chmod "$mode" "$destination"
}

test_packaging_inputs() {
    local input
    for input in "$PLIST_TEMPLATE" "$ICON_FILE" "$REPO_ROOT/LICENSE-APACHE" "$REPO_ROOT/LICENSE-MIT"; do
        [[ -f "$input" ]] || die "missing packaging input: $input"
    done
}

render_info_plist() {
    local destination="$1"
    sed "s/@VERSION@/$VERSION/g" "$PLIST_TEMPLATE" > "$destination"
    chmod 644 "$destination"
}

# Stages Nimbus.app with the binary, property list, icon and licence files. The bundle uses
# the standard macOS layout: Contents/MacOS for the executable, Contents/Resources for
# data and Contents/Info.plist for the metadata LaunchServices and the Finder read.
stage_bundle() {
    local bundle="$1"
    local contents="$bundle/Contents"
    copy_file "$BINARY" "$contents/MacOS/nimbus-gui" 755
    render_info_plist "$contents/Info.plist"
    copy_file "$ICON_FILE" "$contents/Resources/$ICON_NAME" 644
    copy_file "$REPO_ROOT/LICENSE-APACHE" "$contents/Resources/LICENSE-APACHE" 644
    copy_file "$REPO_ROOT/LICENSE-MIT" "$contents/Resources/LICENSE-MIT" 644
}

plist_value() {
    plutil -extract "$1" raw -o - "$2" 2>/dev/null
}

assert_plist_value() {
    local plist="$1"
    local key="$2"
    local expected="$3"
    local actual
    actual="$(plist_value "$key" "$plist")" || die "Info.plist is missing $key"
    [[ "$actual" == "$expected" ]] ||
        die "Info.plist has $key '$actual', expected '$expected'"
}

validate_info_plist() {
    local plist="$1"
    local output high_res
    if ! output="$(plutil -lint "$plist" 2>&1)"; then
        die "Info.plist is not a valid property list: $output"
    fi
    assert_plist_value "$plist" CFBundleExecutable "nimbus-gui"
    assert_plist_value "$plist" CFBundleIdentifier "$BUNDLE_ID"
    assert_plist_value "$plist" CFBundleName "$BUNDLE_NAME"
    assert_plist_value "$plist" CFBundlePackageType "APPL"
    assert_plist_value "$plist" CFBundleShortVersionString "$VERSION"
    assert_plist_value "$plist" CFBundleVersion "$VERSION"
    assert_plist_value "$plist" CFBundleIconFile "$ICON_NAME"
    assert_plist_value "$plist" LSMinimumSystemVersion "$MINIMUM_SYSTEM_VERSION"
    high_res="$(plutil -extract NSHighResolutionCapable xml1 -o - "$plist" 2>/dev/null)" ||
        die "Info.plist is missing NSHighResolutionCapable"
    case "$high_res" in
        *'<true/>'*) ;;
        *) die "Info.plist key NSHighResolutionCapable is not true" ;;
    esac
}

# Rejects a non-Mach-O binary or one built for a different architecture than the host, so
# an Intel binary is never published under an arm64 name (or the other way round).
assert_macho_arch() {
    local binary="$1"
    local archs expected
    archs="$(lipo -archs "$binary" 2>/dev/null)" || die "$binary is not a Mach-O executable"
    case "$ARCH" in
        aarch64) expected="arm64" ;;
        x86_64) expected="x86_64" ;;
        *) die "unsupported host architecture: $ARCH" ;;
    esac
    case " $archs " in
        *" $expected "*) ;;
        *) die "$binary does not contain the $expected architecture (found: $archs) for host architecture $ARCH" ;;
    esac
}

# Ad-hoc code signatures from the linker can still verify, so this is informational: the
# script never signs, and a Developer ID signature is an owner release step.
note_signature() {
    local bundle="$1"
    if command -v codesign >/dev/null 2>&1 && codesign --verify --strict "$bundle" >/dev/null 2>&1; then
        log "Note: Nimbus.app carries a code signature; this script does not sign"
    else
        log "Note: Nimbus.app is unsigned (expected); Gatekeeper blocks downloaded copies until the owner signs and notarizes"
    fi
}

verify_bundle() {
    local bundle="$1"
    local contents="$bundle/Contents"
    local binary="$contents/MacOS/nimbus-gui"
    local plist="$contents/Info.plist"
    [[ -d "$bundle" ]] || die "missing app bundle at $bundle"
    [[ -x "$binary" ]] || die "Nimbus.app is missing the executable Contents/MacOS/nimbus-gui"
    [[ -f "$plist" ]] || die "Nimbus.app is missing Contents/Info.plist"
    [[ -f "$contents/Resources/$ICON_NAME" ]] || die "Nimbus.app is missing Contents/Resources/$ICON_NAME"
    [[ -f "$contents/Resources/LICENSE-APACHE" ]] || die "Nimbus.app is missing Contents/Resources/LICENSE-APACHE"
    [[ -f "$contents/Resources/LICENSE-MIT" ]] || die "Nimbus.app is missing Contents/Resources/LICENSE-MIT"
    if command -v plutil >/dev/null 2>&1; then
        validate_info_plist "$plist"
    else
        log "Skipping Info.plist value checks (plutil is not available on this host)"
    fi
    if is_darwin; then
        assert_macho_arch "$binary"
        note_signature "$bundle"
    fi
    log "Verified Nimbus.app layout"
}

# Stages the disk image's source folder: Nimbus.app beside an Applications link, so opening
# the image and dragging the app to Applications installs it.
stage_dmg_source() {
    local directory="$1"
    mkdir -p "$directory"
    stage_bundle "$directory/Nimbus.app"
    ln -s /Applications "$directory/Applications"
}

# --- disk image ---------------------------------------------------------------

verify_dmg() {
    local dmg="$1"
    hdiutil verify "$dmg" >/dev/null || die "hdiutil verify failed for $dmg"

    local mount="$SCRATCH/mount"
    mkdir -p "$mount"
    hdiutil attach -readonly -nobrowse -noautoopen -mountpoint "$mount" "$dmg" >/dev/null ||
        die "couldn't mount $dmg"
    MOUNT_POINT="$mount"

    [[ -L "$mount/Applications" ]] || die "disk image is missing the Applications symlink"
    local target
    target="$(readlink "$mount/Applications")"
    [[ "$target" == "/Applications" ]] ||
        die "disk image Applications link points to '$target', expected /Applications"
    verify_bundle "$mount/Nimbus.app"

    hdiutil detach "$mount" >/dev/null || die "couldn't detach $mount"
    MOUNT_POINT=""
    log "Verified disk image contents, app bundle and Applications link"
}

build_dmg() {
    ensure_scratch
    local source="$SCRATCH/dmg"
    local staged="$SCRATCH/nimbus-gui-${VERSION}-${ARCH}.dmg"
    local output="$OUT_DIR/nimbus-gui-${VERSION}-${ARCH}.dmg"
    stage_dmg_source "$source"
    log "Creating $output"
    hdiutil create -volname "$VOLUME_NAME" -srcfolder "$source" -ov -format UDZO "$staged" >/dev/null ||
        die "hdiutil create failed"
    [[ -f "$staged" ]] || die "hdiutil create didn't write $staged"
    verify_dmg "$staged"
    mkdir -p "$OUT_DIR"
    mv -f "$staged" "$output"
    chmod 644 "$output"
    ARTIFACT="$output"
}

print_artifact() {
    local path="$1"
    local size hash
    size="$(wc -c < "$path" | tr -d ' ')"
    hash="$(sha256_of "$path")"
    printf '%s\n  size: %s bytes\n  sha256: %s\n' "$path" "$size" "$hash"
}

check_prerequisites() {
    if ! command -v shasum >/dev/null 2>&1 && ! command -v sha256sum >/dev/null 2>&1; then
        die "missing required tool 'shasum' or 'sha256sum' (used for artifact checksums)"
    fi
    if is_darwin; then
        require_command plutil "used to validate Info.plist"
        require_command lipo "used to check the binary's architecture"
        if ((NO_DMG == 0)); then
            require_command hdiutil "used to create and verify the .dmg"
        fi
    fi
}

main() {
    parse_args "$@"
    assert_host
    resolve_paths
    detect_arch
    trap cleanup EXIT
    check_prerequisites
    test_packaging_inputs
    VERSION="$(workspace_version)"
    assert_bundle_version "$VERSION"
    mkdir -p "$OUT_DIR"
    build_binary

    if ((NO_DMG)); then
        local stage="$OUT_DIR/stage"
        rm -rf -- "$stage"
        mkdir -p "$stage"
        stage_dmg_source "$stage"
        verify_bundle "$stage/Nimbus.app"
        [[ -L "$stage/Applications" ]] || die "staging directory is missing the Applications symlink"
        printf '\nStaged bundle:\n%s\n' "$stage"
        return
    fi

    build_dmg
    printf '\nArtifacts:\n'
    print_artifact "$ARTIFACT"
}

main "$@"
