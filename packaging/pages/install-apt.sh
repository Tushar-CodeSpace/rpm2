#!/usr/bin/env bash
set -euo pipefail

APT_BASE_URL="${RPM2_APT_URL:-https://tushar-codespace.github.io/rpm2}"
KEYRING_PATH="/etc/apt/keyrings/rpm2.gpg"
LIST_PATH="/etc/apt/sources.list.d/rpm2.list"

if [ "$(id -u)" -ne 0 ]; then
  echo "Please run as root (e.g. curl -fsSL ${APT_BASE_URL}/install-apt.sh | sudo bash)" >&2
  exit 1
fi

command -v curl >/dev/null 2>&1 || { echo "curl is required" >&2; exit 1; }
command -v apt-get >/dev/null 2>&1 || { echo "apt-get is required (Debian/Ubuntu)" >&2; exit 1; }

echo "[rpm2-apt] Installing repository signing key to ${KEYRING_PATH}..."
mkdir -p /etc/apt/keyrings /etc/apt/sources.list.d
curl -fsSL "${APT_BASE_URL}/rpm2-archive-keyring.gpg" -o "$KEYRING_PATH"
chmod 0644 "$KEYRING_PATH"

echo "[rpm2-apt] Configuring ${LIST_PATH}..."
echo "deb [signed-by=${KEYRING_PATH}] ${APT_BASE_URL} stable main" > "$LIST_PATH"

echo "[rpm2-apt] Updating apt cache and installing rpm2..."
apt-get update
apt-get install -y rpm2

echo ""
echo "[rpm2-apt] Installed successfully!"
echo "  Binary : /usr/bin/rpm2 (and /usr/local/bin/rpm when unconflicted)"
echo "  Service: /lib/systemd/system/rpm2.service"
echo "  CLI    : rpm ls  |  rpm monit  |  rpm start app.js"
echo "  Upgrade: sudo apt update && sudo apt upgrade"
