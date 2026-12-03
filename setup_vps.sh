#!/usr/bin/env bash
set -Eeuo pipefail

PACKAGE_DIR="$(cd "$(dirname "$0")" && pwd)"
BOT_HOME=/home/vibetrading

if [[ $(id -u) -ne 0 ]]; then
  echo "Jalankan pemasang ini dengan sudo." >&2
  exit 1
fi
[[ -d "$PACKAGE_DIR/rust/src" ]] || { echo "Folder sumber Rust tidak ditemukan." >&2; exit 1; }

export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y --no-install-recommends ca-certificates curl

if ! id vibetrading >/dev/null 2>&1; then
  useradd --system --create-home --home-dir "$BOT_HOME" --shell /usr/sbin/nologin vibetrading
fi
timedatectl set-timezone Asia/Jakarta || true
chmod 0750 "$BOT_HOME"
install -d -o vibetrading -g vibetrading -m 0700 \
  "$BOT_HOME/.vibe-trading" \
  "$BOT_HOME/.gemini" \
  "$BOT_HOME/.gemini/config" \
  "$BOT_HOME/.gemini/antigravity-cli" \
  "$BOT_HOME/.local/bin"

if [[ -f "$PACKAGE_DIR/agy-settings.json" ]]; then
  install -o vibetrading -g vibetrading -m 0600 \
    "$PACKAGE_DIR/agy-settings.json" "$BOT_HOME/.gemini/antigravity-cli/settings.json"
fi

if [[ ! -x "$BOT_HOME/.local/bin/agy" ]]; then
  runuser -u vibetrading -- env HOME="$BOT_HOME" \
    bash "$PACKAGE_DIR/antigravity-install.sh" --dir "$BOT_HOME/.local/bin"
fi

bash "$PACKAGE_DIR/deploy_rust.sh" --prepare-only
echo "Selesai. Siapkan Telegram dan OKX read-only untuk analisis paper, lalu login Antigravity sebagai vibetrading."
echo "Untuk forward-test order simulasi, buat API key Demo terpisah dengan blanc-trading demo-configure; timer Demo sengaja nonaktif sampai diaktifkan operator."
