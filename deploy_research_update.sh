#!/usr/bin/env bash
set -Eeuo pipefail

repo_root="$(cd -- "$(dirname -- "$0")" && pwd)"
rust_dir="$repo_root/rust"
binary=/opt/vibe-trading/bin/blanc-trading
backup="/var/backups/blanc-trading-before-research-$(date -u +%Y%m%dT%H%M%SZ)"

cd "$rust_dir"
if ! command -v cargo >/dev/null 2>&1; then
    export HOME=/root
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    . /root/.cargo/env
fi
export PATH=/root/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
CARGO_BUILD_JOBS=1 CARGO_PROFILE_RELEASE_DEBUG=0 cargo build --release --locked

install -d -m 700 /var/backups
cp -a "$binary" "$backup"
temporary_binary="$(mktemp /opt/vibe-trading/bin/blanc-trading.XXXXXX)"
install -o root -g root -m 0755 target/release/blanc-trading "$temporary_binary"
mv -f "$temporary_binary" "$binary"

if ! systemctl restart vibe-trading-rust-telegram.service \
    || ! systemctl is-active --quiet vibe-trading-rust-telegram.service; then
    install -o root -g root -m 0755 "$backup" "$binary"
    systemctl restart vibe-trading-rust-telegram.service || true
    echo 'Update failed; previous Telegram listener binary restored.' >&2
    exit 1
fi

printf 'Read-only research and history commands deployed. Listener: '
systemctl is-active vibe-trading-rust-telegram.service
printf 'Backup binary: %s\n' "$backup"
