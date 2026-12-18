#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -lt 4 ]; then
    echo "Usage: $0 <version> <arch: amd64|arm64> <binary-path> <output-dir>" >&2
    exit 1
fi

RAW_VERSION="$1"
VERSION="${RAW_VERSION#v}"
ARCH="$2"
BINARY_PATH="$3"
OUT_DIR="$4"

if [ ! -f "$BINARY_PATH" ]; then
    echo "Error: binary not found at $BINARY_PATH" >&2
    exit 1
fi

PKG_NAME="rpm-pm"
DEB_FILE="${OUT_DIR}/${PKG_NAME}_${VERSION}_${ARCH}.deb"
STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

mkdir -p \
    "$OUT_DIR" \
    "$STAGE_DIR/DEBIAN" \
    "$STAGE_DIR/usr/bin" \
    "$STAGE_DIR/lib/systemd/system" \
    "$STAGE_DIR/usr/share/doc/${PKG_NAME}"

install -m 0755 "$BINARY_PATH" "$STAGE_DIR/usr/bin/${PKG_NAME}"
install -m 0644 packaging/systemd/rpm-pm.service "$STAGE_DIR/lib/systemd/system/rpm-pm.service"
install -m 0644 README.md "$STAGE_DIR/usr/share/doc/${PKG_NAME}/README.md"
install -m 0644 LICENSE "$STAGE_DIR/usr/share/doc/${PKG_NAME}/copyright"

INSTALLED_SIZE_KB="$(du -sk "$STAGE_DIR/usr" "$STAGE_DIR/lib" | awk '{sum += $1} END {print sum}')"

cat > "$STAGE_DIR/DEBIAN/control" <<EOF
Package: ${PKG_NAME}
Version: ${VERSION}
Section: admin
Priority: optional
Architecture: ${ARCH}
Installed-Size: ${INSTALLED_SIZE_KB}
Depends: libc6
Recommends: gzip
Maintainer: Tushar <tushar-at-nido@users.noreply.github.com>
Homepage: https://github.com/tushar-at-nido/rpm-pm
Description: Lightweight PM2-compatible Rust Process Manager
 Single-binary Linux process supervisor with a ratatui monit TUI,
 built-in daily and size-based log rotation, and embedded SQLite
 per-instance environment management.
EOF

cat > "$STAGE_DIR/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = "configure" ]; then
    if [ ! -e /usr/local/bin/rpm ] && [ ! -e /usr/bin/rpm ]; then
        mkdir -p /usr/local/bin
        ln -s /usr/bin/rpm-pm /usr/local/bin/rpm
    fi
fi
exit 0
EOF

cat > "$STAGE_DIR/DEBIAN/prerm" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = "remove" ] || [ "$1" = "purge" ]; then
    if [ -L /usr/local/bin/rpm ] && [ "$(readlink /usr/local/bin/rpm)" = "/usr/bin/rpm-pm" ]; then
        rm -f /usr/local/bin/rpm
    fi
fi
exit 0
EOF

chmod 0755 "$STAGE_DIR/DEBIAN/postinst" "$STAGE_DIR/DEBIAN/prerm"
find "$STAGE_DIR" -type d -exec chmod 0755 {} +

dpkg-deb --root-owner-group --build "$STAGE_DIR" "$DEB_FILE"
echo "Built Debian package: $DEB_FILE"
