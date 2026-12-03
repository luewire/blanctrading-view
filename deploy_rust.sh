#!/usr/bin/env bash
set -Eeuo pipefail

APP_DIR=/opt/vibe-trading
BOT_HOME=/home/vibetrading
STATE_DIR="$BOT_HOME/.vibe-trading"
MCP_DIR="$BOT_HOME/.gemini/config"
SRC_DIR="$(cd "$(dirname "$0")" && pwd)"
MODE=${1:-migrate}
[[ "$MODE" == migrate || "$MODE" == --prepare-only ]] || { echo "Usage: $0 [--prepare-only]" >&2; exit 2; }
[[ $(id -u) -eq 0 ]] || { echo "Run this deployment as root." >&2; exit 1; }
[[ -d "$SRC_DIR/rust/src" ]] || { echo "Rust source directory is missing." >&2; exit 1; }

MIGRATION_COMMITTED=0
PYTHON_STOPPED=0
CONFIG_BACKUP=

rollback() {
  status=$?
  trap - EXIT
  if [[ $status -ne 0 && "$MODE" == migrate && "$MIGRATION_COMMITTED" -eq 0 ]]; then
    echo "Deployment failed before cutover completed; restoring the previous configuration and services." >&2
    if [[ -n "$CONFIG_BACKUP" && -f "$CONFIG_BACKUP" ]]; then
      install -o vibetrading -g vibetrading -m 0600 "$CONFIG_BACKUP" "$MCP_DIR/mcp_config.json" || true
    fi
    for unit in vibe-trading-rust-analysis.timer vibe-trading-rust-paper-monitor.timer vibe-trading-rust-backup.timer vibe-trading-rust-weekly-report.timer vibe-trading-rust-telegram.service; do
      systemctl disable --now "$unit" >/dev/null 2>&1 || true
    done
    if [[ "$PYTHON_STOPPED" -eq 1 ]]; then
      systemctl enable --now vibe-trading-analysis.service >/dev/null 2>&1 || true
      systemctl enable --now vibe-trading-cycle.timer vibe-trading-paper-monitor.timer vibe-trading-weekly-report.timer vibe-trading-backup.timer >/dev/null 2>&1 || true
    fi
  fi
  exit "$status"
}
trap rollback EXIT

export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y --no-install-recommends build-essential cmake curl perl sqlite3 ca-certificates

if ! command -v cargo >/dev/null 2>&1; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
fi
export PATH=/root/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
if ! id vibetrading >/dev/null 2>&1; then
  useradd --system --create-home --home-dir "$BOT_HOME" --shell /usr/sbin/nologin vibetrading
fi
install -d -o root -g root -m 0755 "$APP_DIR" "$APP_DIR/bin"
install -d -o vibetrading -g vibetrading -m 0700 "$STATE_DIR" "$MCP_DIR"
install -d -o vibetrading -g vibetrading -m 0700 "$BOT_HOME/.gemini" "$BOT_HOME/.gemini/config" "$BOT_HOME/.gemini/antigravity-cli" "$BOT_HOME/.local/bin"
chmod 0750 "$BOT_HOME"

# Move only explicitly named owner-only credentials from the retired service
# account; no credential bytes are printed or copied into the release tree.
legacy_state=/home/vibeadmin/.vibe-trading
if [[ -e "$legacy_state" ]]; then
  [[ -d "$legacy_state" && ! -L "$legacy_state" ]] || { echo "Legacy credential directory is not a real directory." >&2; exit 1; }
  legacy_dir_meta=$(stat -c '%U:%a' "$legacy_state")
  [[ "$legacy_dir_meta" == "vibeadmin:700" ]] || { echo "Legacy credential directory must be vibeadmin-owned with mode 700." >&2; exit 1; }
fi
for file in telegram_report.json okx_readonly.json; do
  if [[ ( ! -e "$STATE_DIR/$file" || ! -s "$STATE_DIR/$file" ) && -e "$legacy_state/$file" ]]; then
    [[ -f "$legacy_state/$file" && ! -L "$legacy_state/$file" ]] || { echo "Legacy credential must be a regular file: $file" >&2; exit 1; }
    legacy_meta=$(stat -c '%U:%a' "$legacy_state/$file")
    [[ "$legacy_meta" == "vibeadmin:600" ]] || { echo "Legacy credential permissions are not owner-only: $file" >&2; exit 1; }
    if [[ -e "$STATE_DIR/$file" ]]; then
      [[ -f "$STATE_DIR/$file" && ! -L "$STATE_DIR/$file" ]] || { echo "Incomplete credential target is not a regular file: $file" >&2; exit 1; }
      target_meta=$(stat -c '%U:%a' "$STATE_DIR/$file")
      [[ "$target_meta" == "vibetrading:600" ]] || { echo "Incomplete credential target has unsafe ownership or permissions: $file" >&2; exit 1; }
    fi
    install -o vibetrading -g vibetrading -m 0600 "$legacy_state/$file" "$STATE_DIR/$file"
  fi
done

echo "Building the locked Rust release with one compiler job..."
CARGO_BUILD_JOBS=1 CARGO_PROFILE_RELEASE_DEBUG=0 cargo build --release --locked --manifest-path "$SRC_DIR/rust/Cargo.toml"
install -o root -g root -m 0755 "$SRC_DIR/rust/target/release/blanc-trading" "$APP_DIR/bin/blanc-trading"
install -o root -g root -m 0644 "$SRC_DIR/paper_cycle_prompt.txt" "$APP_DIR/paper_cycle_prompt.txt"

if [[ -f "$SRC_DIR/agy-settings.json" ]]; then
  install -o vibetrading -g vibetrading -m 0600 "$SRC_DIR/agy-settings.json" "$BOT_HOME/.gemini/antigravity-cli/settings.json"
fi

if [[ ! -x "$BOT_HOME/.local/bin/agy" && -x "$SRC_DIR/antigravity-install.sh" ]]; then
  runuser -u vibetrading -- env HOME="$BOT_HOME" bash "$SRC_DIR/antigravity-install.sh" --dir "$BOT_HOME/.local/bin"
fi

for unit in "$SRC_DIR"/rust/systemd/*; do
  install -o root -g root -m 0644 "$unit" "/etc/systemd/system/$(basename "$unit")"
done

if [[ "$MODE" == --prepare-only ]]; then
  if [[ ! -e "$MCP_DIR/mcp_config.json" ]]; then
    install -o vibetrading -g vibetrading -m 0600 "$SRC_DIR/rust/mcp_config.sample.json" "$MCP_DIR/mcp_config.json"
  fi
  systemctl daemon-reload
  echo "Rust binary and services prepared. Services are stopped; add credentials and finish Antigravity login before enabling them."
  MIGRATION_COMMITTED=1
  exit 0
fi

for file in telegram_report.json okx_readonly.json; do
  [[ -f "$STATE_DIR/$file" ]] || { echo "Required owner-only credential file is missing: $STATE_DIR/$file" >&2; exit 1; }
done

if [[ -f "$MCP_DIR/mcp_config.json" ]]; then
  timestamp=$(date -u +%Y%m%dT%H%M%SZ)
  CONFIG_BACKUP="$STATE_DIR/mcp_config.pre-rust.$timestamp.json"
  install -o vibetrading -g vibetrading -m 0600 "$MCP_DIR/mcp_config.json" "$CONFIG_BACKUP"
fi

old_units=(vibe-trading-analysis.service vibe-trading-cycle.service vibe-trading-cycle.timer vibe-trading-paper-monitor.service vibe-trading-paper-monitor.timer vibe-trading-weekly-report.service vibe-trading-weekly-report.timer vibe-trading-backup.service vibe-trading-backup.timer)
systemctl disable --now vibe-trading-cycle.timer vibe-trading-paper-monitor.timer vibe-trading-weekly-report.timer vibe-trading-backup.timer >/dev/null 2>&1 || true
for unit in "${old_units[@]}"; do systemctl stop "$unit" >/dev/null 2>&1 || true; done
PYTHON_STOPPED=1

timestamp=$(date -u +%Y%m%dT%H%M%SZ)
archive="$STATE_DIR/pre-rust-ledgers-$timestamp"
install -d -o vibetrading -g vibetrading -m 0700 "$archive"
while IFS= read -r -d '' database; do
  relative=${database#"$STATE_DIR"/}
  destination="$archive/$relative"
  install -d -o vibetrading -g vibetrading -m 0700 "$(dirname "$destination")"
  sqlite3 "$database" ".backup \"$destination\""
  chown vibetrading:vibetrading "$destination"
  chmod 0600 "$destination"
done < <(find "$STATE_DIR" -type d \( -name 'pre-rust-ledgers-*' -o -name 'backups-rust' \) -prune -o -type f \( -name '*.sqlite3' -o -name '*.sqlite' -o -name '*.db' \) -print0)

install -o vibetrading -g vibetrading -m 0600 "$SRC_DIR/rust/mcp_config.sample.json" "$MCP_DIR/mcp_config.json"
timedatectl set-timezone Asia/Jakarta || true
systemctl daemon-reload

status_file=$(mktemp /run/blanc-paper-status.XXXXXX)
chmod 0600 "$status_file"
if ! runuser -u vibetrading -- env HOME="$BOT_HOME" PATH="$BOT_HOME/.local/bin:/usr/local/bin:/usr/bin:/bin" "$APP_DIR/bin/blanc-trading" paper-status >"$status_file" 2>&1; then
  echo "Read-only account preflight failed:" >&2
  sed -n '1,8p' "$status_file" >&2
  rm -f "$status_file"
  echo "Rust binary installed, but the read-only account status check failed. Previous services will be restored." >&2
  exit 1
fi
rm -f "$status_file"

# Start the new Rust forward-test only after the read-only account preflight.
runuser -u vibetrading -- env HOME="$BOT_HOME" PATH="$BOT_HOME/.local/bin:/usr/local/bin:/usr/bin:/bin" "$APP_DIR/bin/blanc-trading" paper-training --start

systemctl enable --now vibe-trading-rust-telegram.service
systemctl enable --now vibe-trading-rust-analysis.timer vibe-trading-rust-paper-monitor.timer
systemctl enable --now vibe-trading-rust-backup.timer vibe-trading-rust-weekly-report.timer
for unit in vibe-trading-rust-telegram.service vibe-trading-rust-analysis.timer vibe-trading-rust-paper-monitor.timer vibe-trading-rust-backup.timer vibe-trading-rust-weekly-report.timer; do
  systemctl is-active --quiet "$unit"
done

MIGRATION_COMMITTED=1
systemctl disable vibe-trading-analysis.service vibe-trading-cycle.timer vibe-trading-paper-monitor.timer vibe-trading-weekly-report.timer vibe-trading-backup.timer >/dev/null 2>&1 || true
rm -f /etc/systemd/system/vibe-trading-analysis.service /etc/systemd/system/vibe-trading-cycle.service /etc/systemd/system/vibe-trading-cycle.timer /etc/systemd/system/vibe-trading-paper-monitor.service /etc/systemd/system/vibe-trading-paper-monitor.timer /etc/systemd/system/vibe-trading-weekly-report.service /etc/systemd/system/vibe-trading-weekly-report.timer /etc/systemd/system/vibe-trading-backup.service /etc/systemd/system/vibe-trading-backup.timer
rm -rf /etc/systemd/system/vibe-trading-analysis.service.d
systemctl daemon-reload

# Remove the old bot runtime only after Rust services and the read-only account check passed.
find "$APP_DIR" -maxdepth 1 -type f -name '*.py' -delete
rm -rf "$APP_DIR/.venv" "$APP_DIR/__pycache__"
rm -f "$APP_DIR/requirements.txt"
if [[ -d /home/vibeadmin/blanc-update ]]; then
  find /home/vibeadmin/blanc-update -type f -name '*.py' -delete
  rm -f /home/vibeadmin/blanc-update/requirements.txt /home/vibeadmin/blanc-update/deploy.sh
fi
if [[ -n "$CONFIG_BACKUP" ]]; then rm -f "$CONFIG_BACKUP"; fi

echo "Rust-only bot is active. Previous SQLite ledgers are archived under $archive."
echo "Python services, bot scripts, and the bot virtual environment have been removed from the VPS."
systemctl --no-pager --plain list-timers vibe-trading-rust-*
