#!/usr/bin/env bash
# Build Linux packages for nimbus-gui: a Debian .deb and an AppImage.
#
# The script is independent of the calling directory: it finds the repository from its own
# path, builds the release binary with the workspace's Rust 1.100.1 toolchain, stages the
# package trees, assembles both archives and checks what it built. It needs no dpkg-deb or
# FUSE: the .deb is assembled with ar + tar + xz, and the official appimagetool is downloaded
# into a cache directory (never committed) and run with APPIMAGE_EXTRACT_AND_RUN=1.
#
# Outputs (default): dist/linux/nimbus-gui_<version>_<arch>.deb
#                    dist/linux/nimbus-gui-<version>-<arch>.AppImage
#
# Examples:
#   packaging/linux/build.sh                      # build binary, .deb and AppImage
#   packaging/linux/build.sh --skip-build         # package target/release/nimbus-gui
#   packaging/linux/build.sh --only deb           # just the .deb
#   CARGO_TARGET_DIR=/big/target packaging/linux/build.sh
#
# The packages are unsigned; signing and publication are the owner's release steps.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/../.." && pwd)"
PACKAGING_DIR="$SCRIPT_DIR"

# Pinned to the workspace's GUI toolchain (see HANDOFF.md / AGENTS.md).
RUST_TOOLCHAIN="1.100.1"

# Official AppImage tooling, pinned by release and SHA-256. appimagetool 1.9.1 otherwise
# downloads the type2 runtime from the moving `continuous` tag at build time; passing a pinned
# runtime keeps the result reproducible and works offline once cached.
APPIMAGE_TOOL_VERSION="1.9.1"
APPIMAGE_RUNTIME_VERSION="20251108"

TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
OUT_DIR="$REPO_ROOT/dist/linux"
ONLY="all"
SKIP_BUILD=0
BINARY=""
SCRATCH=""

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
Build Linux packages for nimbus-gui (.deb and AppImage).

Usage: packaging/linux/build.sh [options]

Options:
  --only deb|appimage|all  Which package(s) to build (default: all).
  --skip-build             Reuse the already-built release binary at
                           <target-dir>/release/nimbus-gui instead of running cargo.
  --binary PATH            Package this executable (implies --skip-build).
  --target-dir DIR         Cargo target directory (default: \$CARGO_TARGET_DIR or
                           <repo>/target).
  --out-dir DIR            Where to write artifacts (default: <repo>/dist/linux).
  -h, --help               Show this help.

Outputs:
  <out-dir>/nimbus-gui_<version>_<deb-arch>.deb
  <out-dir>/nimbus-gui-<version>-<appimage-arch>.AppImage

The release binary is built with: cargo +${RUST_TOOLCHAIN} build --release -p nimbus-gui --locked
AppImage tooling is cached under \${NIMBUS_PACKAGING_CACHE:-\${XDG_CACHE_HOME:-\$HOME/.cache}/nimbus-packaging}.
The packages are not signed.
EOF
}

parse_args() {
    while (($# > 0)); do
        case "$1" in
            --only)
                (($# >= 2)) || die "--only needs deb, appimage or all"
                ONLY="$2"
                shift 2
                ;;
            --only=*)
                ONLY="${1#*=}"
                shift
                ;;
            --skip-build)
                SKIP_BUILD=1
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
    case "$ONLY" in
        all|deb|appimage) ;;
        *) die "--only must be deb, appimage or all (got: $ONLY)" ;;
    esac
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
        x86_64|amd64)
            DEB_ARCH="amd64"
            APPIMAGE_ARCH="x86_64"
            ;;
        aarch64|arm64)
            DEB_ARCH="arm64"
            APPIMAGE_ARCH="aarch64"
            ;;
        armv7l)
            DEB_ARCH="armhf"
            APPIMAGE_ARCH="armhf"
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

cleanup() {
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

# --- shared package tree pieces ------------------------------------------------

install_desktop_entry() {
    local root="$1"
    install -Dm644 "$PACKAGING_DIR/nimbus-gui.desktop" "$root/usr/share/applications/nimbus-gui.desktop"
}

install_icon_tree() {
    local root="$1"
    local png size_dir
    install -Dm644 "$PACKAGING_DIR/icons/nimbus-gui.svg" \
        "$root/usr/share/icons/hicolor/scalable/apps/nimbus-gui.svg"
    for png in "$PACKAGING_DIR"/icons/hicolor/*/apps/nimbus-gui.png; do
        [[ -f "$png" ]] || die "missing icon $png"
        size_dir="$(basename "$(dirname "$(dirname "$png")")")"
        install -Dm644 "$png" "$root/usr/share/icons/hicolor/$size_dir/apps/nimbus-gui.png"
    done
}

install_copyright() {
    local root="$1"
    install -Dm644 "$PACKAGING_DIR/copyright" "$root/usr/share/doc/nimbus-gui/copyright"
}

# --- .deb ---------------------------------------------------------------------

# Maps a DT_NEEDED soname to the Debian package that owns it. Deriving Depends from the
# linked binary keeps the control file honest: a newly linked library fails packaging here
# instead of silently missing from Depends. Glibc's loader sonames can appear as NEEDED on
# some binaries; they belong to libc6 too (one per architecture build.sh supports).
deb_package_for_soname() {
    case "$1" in
        libc.so.6|libm.so.6|libdl.so.2|libpthread.so.0|librt.so.1|\
        ld-linux-x86-64.so.2|ld-linux-aarch64.so.1|ld-linux-armhf.so.3)
            printf 'libc6\n'
            ;;
        libgcc_s.so.1)
            printf 'libgcc-s1\n'
            ;;
        libxcb.so.1)
            printf 'libxcb1\n'
            ;;
        libxkbcommon.so.0)
            printf 'libxkbcommon0\n'
            ;;
        libxkbcommon-x11.so.0)
            printf 'libxkbcommon-x11-0\n'
            ;;
        *)
            return 1
            ;;
    esac
}

deb_depends() {
    local binary="$1"
    local soname pkg
    local packages=()
    while IFS= read -r soname; do
        [[ -n "$soname" ]] || continue
        pkg="$(deb_package_for_soname "$soname")" ||
            die "no Debian package mapping for linked library $soname; add it to deb_package_for_soname"
        packages+=("$pkg")
    done < <(readelf -d "$binary" | awk -F'[][]' '/\(NEEDED\)/ { print $2 }' | LC_ALL=C sort -u)
    ((${#packages[@]} > 0)) || die "couldn't read the linked libraries of $binary with readelf"
    printf '%s\n' "${packages[@]}" | LC_ALL=C sort -u | paste -sd ',' - | sed 's/,/, /g'
}

stage_deb() {
    local root="$1"
    local depends installed_size
    install -Dm755 "$BINARY" "$root/usr/bin/nimbus-gui"
    install_desktop_entry "$root"
    install_icon_tree "$root"
    install_copyright "$root"
    mkdir -p "$root/DEBIAN"
    chmod 755 "$root/DEBIAN"

    depends="$(deb_depends "$BINARY")"
    installed_size="$(du -sk "$root/usr" | cut -f1)"
    cat > "$root/DEBIAN/control" <<EOF
Package: nimbus-gui
Version: $VERSION
Architecture: $DEB_ARCH
Maintainer: PeachGB <arianmateos@gmail.com>
Installed-Size: $installed_size
Depends: $depends
Recommends: xdg-desktop-portal, mesa-vulkan-drivers | libgl1
Section: utils
Priority: optional
Homepage: https://github.com/PeachGB/nimbus
Description: desktop file manager for nimbus vaults
 Nimbus is a desktop file manager for nimbus vaults: browse local, remote and
 encrypted vaults, move files between them, sync vaults, and create new vaults,
 with a docking layout you can rearrange.
 .
 The window opens a folder given on the command line (such as a desktop launch
 on a folder) in the LOCAL vault when that folder is inside the local vault.
EOF
    chmod 644 "$root/DEBIAN/control"

    (
        cd "$root"
        LC_ALL=C find usr -type f -print | LC_ALL=C sort | while IFS= read -r file; do
            printf '%s  %s\n' "$(md5sum "$file" | cut -d' ' -f1)" "$file"
        done
    ) > "$root/DEBIAN/md5sums"
    chmod 644 "$root/DEBIAN/md5sums"
}

# Writes a deterministic xz-compressed tar of `members` from `directory`.
write_tar_xz() {
    local directory="$1"
    local output="$2"
    shift 2
    tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
        -C "$directory" -cf - "$@" | xz -c -6 > "$output"
}

assemble_deb() {
    local root="$1"
    local output="$2"
    local work="$SCRATCH/deb/ar"
    mkdir -p "$work"
    write_tar_xz "$root/DEBIAN" "$work/control.tar.xz" .
    write_tar_xz "$root" "$work/data.tar.xz" ./usr
    printf '2.0\n' > "$work/debian-binary"
    rm -f "$output"
    (
        cd "$work"
        ar rcD "$output" debian-binary control.tar.xz data.tar.xz
    )
    chmod 644 "$output"
}

verify_deb() {
    local deb="$1"
    local dir="$SCRATCH/verify-deb"
    local members
    mkdir -p "$dir/control" "$dir/data"
    members="$(ar t "$deb" | paste -sd ' ' -)"
    [[ "$members" == "debian-binary control.tar.xz data.tar.xz" ]] ||
        die "unexpected .deb members: $members"
    [[ "$(ar p "$deb" debian-binary)" == "2.0" ]] ||
        die "debian-binary must contain 2.0"
    (
        cd "$dir"
        ar x "$deb"
    )
    tar -xJf "$dir/control.tar.xz" -C "$dir/control"
    tar -xJf "$dir/data.tar.xz" -C "$dir/data"

    [[ -f "$dir/control/control" ]] || die ".deb has no control file"
    [[ -f "$dir/control/md5sums" ]] || die ".deb has no md5sums file"
    local field
    for field in Package Version Architecture Maintainer Installed-Size Depends Recommends \
        Section Priority Homepage Description; do
        grep -q "^$field: " "$dir/control/control" ||
            die ".deb control is missing $field"
    done
    grep -qx "Package: nimbus-gui" "$dir/control/control" ||
        die ".deb package name isn't nimbus-gui"
    grep -qx "Version: $VERSION" "$dir/control/control" ||
        die ".deb version doesn't match the workspace version $VERSION"
    grep -qx "Architecture: $DEB_ARCH" "$dir/control/control" ||
        die ".deb architecture doesn't match the host ($DEB_ARCH)"
    (cd "$dir/data" && md5sum --check --status "$dir/control/md5sums") ||
        die ".deb md5sums don't match the packaged files"

    local binary="$dir/data/usr/bin/nimbus-gui"
    [[ -x "$binary" ]] || die ".deb binary isn't executable"
    file "$binary" | grep 'ELF' >/dev/null || die ".deb binary isn't an ELF file"
    [[ -f "$dir/data/usr/share/applications/nimbus-gui.desktop" ]] ||
        die ".deb desktop entry is missing"
    desktop-file-validate "$dir/data/usr/share/applications/nimbus-gui.desktop"
    [[ -f "$dir/data/usr/share/icons/hicolor/scalable/apps/nimbus-gui.svg" ]] ||
        die ".deb scalable icon is missing"
    [[ -f "$dir/data/usr/share/doc/nimbus-gui/copyright" ]] ||
        die ".deb copyright is missing"
    local png size_dir
    for png in "$PACKAGING_DIR"/icons/hicolor/*/apps/nimbus-gui.png; do
        size_dir="$(basename "$(dirname "$(dirname "$png")")")"
        [[ -f "$dir/data/usr/share/icons/hicolor/$size_dir/apps/nimbus-gui.png" ]] ||
            die ".deb is missing the $size_dir icon"
    done

    # The control and data archives must carry root:root and the executable bit. Read all of
    # tar's output (plain grep, not -q): an early close would make tar fail under pipefail.
    tar --numeric-owner -tvJf "$dir/control.tar.xz" | grep ' 0/0 .* ./control$' >/dev/null ||
        die ".deb control file isn't owned by root:root"
    tar --numeric-owner -tvJf "$dir/data.tar.xz" |
        grep '^-rwxr-xr-x 0/0 .* ./usr/bin/nimbus-gui$' >/dev/null ||
        die ".deb binary isn't 0755 root:root"
    log "Verified .deb structure, control fields, permissions and md5sums"
}

build_deb() {
    ensure_scratch
    local root="$SCRATCH/deb/root"
    local output="$OUT_DIR/nimbus-gui_${VERSION}_${DEB_ARCH}.deb"
    mkdir -p "$root"
    stage_deb "$root"
    log "Assembling $output"
    assemble_deb "$root" "$output"
    verify_deb "$output"
}

# --- AppImage -----------------------------------------------------------------

cache_root() {
    if [[ -n "${NIMBUS_PACKAGING_CACHE:-}" ]]; then
        printf '%s\n' "$NIMBUS_PACKAGING_CACHE"
    elif [[ -n "${XDG_CACHE_HOME:-}" ]]; then
        printf '%s/nimbus-packaging\n' "$XDG_CACHE_HOME"
    else
        printf '%s/.cache/nimbus-packaging\n' "$HOME"
    fi
}

appimagetool_sha256() {
    case "$1" in
        x86_64) printf 'ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0\n' ;;
        aarch64) printf 'f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158\n' ;;
        armhf) printf '42b61cba5495d8aaf418a5c9a015a49b85ad92efabcbd3c341f1540440e4e23d\n' ;;
        *) return 1 ;;
    esac
}

runtime_sha256() {
    case "$1" in
        x86_64) printf '2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d\n' ;;
        aarch64) printf '00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444\n' ;;
        armhf) printf 'e9060d37577b8a29914ec12d8740add24e19ff29012fb1fa0f60daf62db0688d\n' ;;
        *) return 1 ;;
    esac
}

# Downloads `url` to `destination` and verifies its pinned SHA-256; an existing cached file
# with the right hash is reused. Downloads go to a temporary sibling first, so an interrupted
# run never leaves a half file that looks like a verified tool.
fetch_pinned() {
    local url="$1"
    local expected="$2"
    local destination="$3"
    if [[ -f "$destination" ]] &&
        [[ "$(sha256sum "$destination" | cut -d' ' -f1)" == "$expected" ]]; then
        return
    fi
    mkdir -p "$(dirname "$destination")"
    local partial="$destination.part.$$"
    log "Downloading $(basename "$destination")" >&2
    curl -fsSL --retry 3 --retry-delay 1 -o "$partial" "$url"
    local actual
    actual="$(sha256sum "$partial" | cut -d' ' -f1)"
    if [[ "$actual" != "$expected" ]]; then
        rm -f "$partial"
        die "sha256 mismatch for $url: expected $expected, got $actual"
    fi
    mv -f "$partial" "$destination"
}

fetch_appimage_tools() {
    local tool_hash runtime_hash cache
    cache="$(cache_root)"
    tool_hash="$(appimagetool_sha256 "$APPIMAGE_ARCH")" ||
        die "no pinned appimagetool for $APPIMAGE_ARCH"
    runtime_hash="$(runtime_sha256 "$APPIMAGE_ARCH")" ||
        die "no pinned AppImage runtime for $APPIMAGE_ARCH"
    APPIMAGETOOL="$cache/appimage/$APPIMAGE_TOOL_VERSION/appimagetool-$APPIMAGE_ARCH.AppImage"
    APPIMAGE_RUNTIME="$cache/appimage/type2-runtime/$APPIMAGE_RUNTIME_VERSION/runtime-$APPIMAGE_ARCH"
    fetch_pinned \
        "https://github.com/AppImage/appimagetool/releases/download/$APPIMAGE_TOOL_VERSION/appimagetool-$APPIMAGE_ARCH.AppImage" \
        "$tool_hash" "$APPIMAGETOOL"
    fetch_pinned \
        "https://github.com/AppImage/type2-runtime/releases/download/$APPIMAGE_RUNTIME_VERSION/runtime-$APPIMAGE_ARCH" \
        "$runtime_hash" "$APPIMAGE_RUNTIME"
    chmod 755 "$APPIMAGETOOL"
}

write_apprun() {
    local path="$1"
    cat > "$path" <<'EOF'
#!/bin/sh
# AppImage entry point: run the bundled binary relative to this AppDir, so the AppImage can
# live anywhere. Arguments (such as a folder to open) pass straight through.
set -eu
here="$(CDPATH= cd -- "$(dirname -- "$(readlink -f "$0")")" && pwd)"
exec "$here/usr/bin/nimbus-gui" "$@"
EOF
    chmod 755 "$path"
}

stage_appdir() {
    local root="$1"
    install -Dm755 "$BINARY" "$root/usr/bin/nimbus-gui"
    install_desktop_entry "$root"
    install_icon_tree "$root"
    install_copyright "$root"
    # appimagetool reads the desktop entry and icon from the AppDir root, and .DirIcon is what
    # the runtime shows for the mounted image.
    install -Dm644 "$PACKAGING_DIR/nimbus-gui.desktop" "$root/nimbus-gui.desktop"
    install -Dm644 "$PACKAGING_DIR/icons/hicolor/512x512/apps/nimbus-gui.png" "$root/nimbus-gui.png"
    install -Dm644 "$PACKAGING_DIR/icons/nimbus-gui.svg" "$root/nimbus-gui.svg"
    ln -s nimbus-gui.png "$root/.DirIcon"
    write_apprun "$root/AppRun"
}

verify_appimage() {
    local appimage="$1"
    local dir="$SCRATCH/verify-appimage"
    mkdir -p "$dir"
    # --appimage-extract uses the runtime's built-in squashfs reader, so it needs no FUSE.
    (
        cd "$dir"
        "$appimage" --appimage-extract >/dev/null
    )
    local root="$dir/squashfs-root"
    local required=(
        AppRun
        .DirIcon
        nimbus-gui.desktop
        nimbus-gui.png
        nimbus-gui.svg
        usr/bin/nimbus-gui
        usr/share/applications/nimbus-gui.desktop
        usr/share/icons/hicolor/scalable/apps/nimbus-gui.svg
        usr/share/doc/nimbus-gui/copyright
    )
    local path
    for path in "${required[@]}"; do
        [[ -e "$root/$path" ]] || die "AppImage is missing $path"
    done
    local png size_dir
    for png in "$PACKAGING_DIR"/icons/hicolor/*/apps/nimbus-gui.png; do
        size_dir="$(basename "$(dirname "$(dirname "$png")")")"
        [[ -f "$root/usr/share/icons/hicolor/$size_dir/apps/nimbus-gui.png" ]] ||
            die "AppImage is missing the $size_dir icon"
    done
    [[ -x "$root/AppRun" ]] || die "AppImage AppRun isn't executable"
    [[ -x "$root/usr/bin/nimbus-gui" ]] || die "AppImage binary isn't executable"
    file "$root/usr/bin/nimbus-gui" | grep 'ELF' >/dev/null || die "AppImage binary isn't an ELF file"
    cmp -s "$root/nimbus-gui.desktop" "$PACKAGING_DIR/nimbus-gui.desktop" ||
        die "AppImage desktop entry differs from packaging/linux/nimbus-gui.desktop"
    desktop-file-validate "$root/nimbus-gui.desktop"
    log "Verified AppImage contents, desktop entry and icon"
}

build_appimage() {
    ensure_scratch
    local appdir="$SCRATCH/appimage/Nimbus.AppDir"
    local output="$OUT_DIR/nimbus-gui-${VERSION}-${APPIMAGE_ARCH}.AppImage"
    mkdir -p "$appdir" "$SCRATCH/tmp"
    stage_appdir "$appdir"
    fetch_appimage_tools
    log "Packaging $output"
    (
        cd "$SCRATCH/appimage"
        # Keep appimagetool's self-extraction inside our scratch and avoid FUSE.
        TMPDIR="$SCRATCH/tmp" \
            ARCH="$APPIMAGE_ARCH" \
            APPIMAGE_EXTRACT_AND_RUN=1 \
            "$APPIMAGETOOL" --no-appstream --runtime-file "$APPIMAGE_RUNTIME" \
            "$appdir" "$output"
    )
    [[ -f "$output" ]] || die "appimagetool didn't write $output"
    chmod 755 "$output"
    verify_appimage "$output"
}

print_artifact() {
    local path="$1"
    local size hash
    size="$(wc -c < "$path" | tr -d ' ')"
    hash="$(sha256sum "$path" | cut -d' ' -f1)"
    printf '%s\n  size: %s bytes\n  sha256: %s\n' "$path" "$size" "$hash"
}

check_prerequisites() {
    require_command desktop-file-validate "used to validate nimbus-gui.desktop"
    require_command file "used to verify the packaged binary is an ELF file"
    require_command sha256sum "used for artifact and downloadable-tool checksums"
    if [[ "$ONLY" != "appimage" ]]; then
        require_command ar "used to assemble the .deb archive"
        require_command tar "used to create the .deb control and data archives"
        require_command xz "used to compress the .deb archives"
        require_command readelf "used to derive .deb Depends from the linked libraries"
        require_command md5sum "used to write and verify .deb md5sums"
        require_command paste "used to join the .deb Depends and member lists"
        require_command du "used to compute the .deb Installed-Size"
    fi
    if [[ "$ONLY" != "deb" ]]; then
        require_command curl "used to download the pinned AppImage tooling"
        require_command cmp "used to compare the AppImage desktop entry"
    fi
}

main() {
    parse_args "$@"
    resolve_paths
    detect_arch
    trap cleanup EXIT
    check_prerequisites
    desktop-file-validate "$PACKAGING_DIR/nimbus-gui.desktop"
    VERSION="$(workspace_version)"
    mkdir -p "$OUT_DIR"
    build_binary

    local artifacts=()
    if [[ "$ONLY" != "appimage" ]]; then
        build_deb
        artifacts+=("$OUT_DIR/nimbus-gui_${VERSION}_${DEB_ARCH}.deb")
    fi
    if [[ "$ONLY" != "deb" ]]; then
        build_appimage
        artifacts+=("$OUT_DIR/nimbus-gui-${VERSION}-${APPIMAGE_ARCH}.AppImage")
    fi

    printf '\nArtifacts:\n'
    local artifact
    for artifact in "${artifacts[@]}"; do
        print_artifact "$artifact"
    done
}

main "$@"
