#!/usr/bin/env bash
set -euo pipefail

PACKAGE_DIR="$(cd "$(dirname "$0")" && pwd)"
APP_DIR="/opt/vibe-trading"
BOT_HOME="/home/vibetrading"

if [[ "$(id -u)" -ne 0 ]]; then
  echo "Run this installer as root." >&2
  exit 1
fi

apt-get update
DEBIAN_FRONTEND=noninteractive apt-get install -y ca-certificates curl python3-venv

if ! id vibetrading >/dev/null 2>&1; then
  useradd --system --create-home --home-dir "$BOT_HOME" --shell /usr/sbin/nologin vibetrading
fi

timedatectl set-timezone Asia/Jakarta
chmod 0750 "$BOT_HOME"
install -d -o root -g root -m 0755 "$APP_DIR"
install -d -o vibetrading -g vibetrading -m 0700 "$BOT_HOME/.vibe-trading"
install -d -o vibetrading -g vibetrading -m 0700 "$BOT_HOME/.gemini/config"
install -d -o vibetrading -g vibetrading -m 0700 "$BOT_HOME/.gemini/antigravity-cli"
install -d -o vibetrading -g vibetrading -m 0700 "$BOT_HOME/.local/bin"

for file in \
  auto_trader_paper_mcp.py \
  paper_risk.py \
  okx_account_mcp.py \
  okx_signal_mcp.py \
  okx_transport.py \
  telegram_analyze_listener.py \
  telegram_report_mcp.py \
  run_analysis.py \
  run_paper_monitor_once.py \
  run_paper_training_report.py \
  paper_cycle_prompt.txt \
  requirements.txt; do
  install -o root -g root -m 0644 "$PACKAGE_DIR/$file" "$APP_DIR/$file"
done

python3 -m venv "$APP_DIR/.venv"
"$APP_DIR/.venv/bin/pip" install --no-cache-dir -r "$APP_DIR/requirements.txt"

install -o vibetrading -g vibetrading -m 0644 "$PACKAGE_DIR/mcp_config.json" "$BOT_HOME/.gemini/config/mcp_config.json"
install -o vibetrading -g vibetrading -m 0600 "$PACKAGE_DIR/agy-settings.json" "$BOT_HOME/.gemini/antigravity-cli/settings.json"
install -o root -g root -m 0644 "$PACKAGE_DIR/systemd/vibe-trading-analysis.service" /etc/systemd/system/
install -o root -g root -m 0644 "$PACKAGE_DIR/systemd/vibe-trading-cycle.service" /etc/systemd/system/
install -o root -g root -m 0644 "$PACKAGE_DIR/systemd/vibe-trading-cycle.timer" /etc/systemd/system/
install -o root -g root -m 0644 "$PACKAGE_DIR/systemd/vibe-trading-paper-monitor.service" /etc/systemd/system/
install -o root -g root -m 0644 "$PACKAGE_DIR/systemd/vibe-trading-paper-monitor.timer" /etc/systemd/system/
install -o root -g root -m 0644 "$PACKAGE_DIR/systemd/vibe-trading-weekly-report.service" /etc/systemd/system/
install -o root -g root -m 0644 "$PACKAGE_DIR/systemd/vibe-trading-weekly-report.timer" /etc/systemd/system/

runuser -u vibetrading -- env HOME="$BOT_HOME" bash "$PACKAGE_DIR/antigravity-install.sh" --dir "$BOT_HOME/.local/bin"
chown -R vibetrading:vibetrading "$BOT_HOME/.gemini" "$BOT_HOME/.local"
systemctl daemon-reload

echo "Runtime installed. Services remain stopped until secrets are configured and Antigravity is authenticated by the account owner."
