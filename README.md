# OKX Paper Trading Signal Bot

An AI-assisted OKX market scanner that sends text analysis to a private Telegram chat and records hypothetical trades in a local paper-trading ledger.

> **Paper trading only.** This project does not place OKX orders, transfer funds, or withdraw assets. Paper results do not represent executable fills and do not guarantee live results. Use it for experimentation, not as financial advice.

## What it does

- Scans selected OKX spot and linear USDT perpetual markets.
- Builds analysis from market candles and available indicators across 4H, 1H, and 15m timeframes.
- Runs analysis on an hourly schedule for a seven-day paper forward-test and on demand when you send `/check` (`/analyze` remains an alias).
- Simulates entries, exits, and PnL locally; an independent timer refreshes simulated positions every minute and Telegram only alerts when a paper position reaches TP, SL, or its simulated liquidation guard.
- A pending entry setup expires after six hours. Once paper-filled, the position remains monitored until its exit condition is reached.
- Sends one Telegram scorecard after seven days with closed-trade count, win rate, realized PnL, expectancy, profit factor, drawdown, and a sample-size qualification. Hourly scan summaries are suppressed.
- Uses Funding + Trading equity as virtually reallocatable paper capital; Earn is excluded. It does not move or redeem real assets. Each signal risks at most 0.5%, combined open stop risk is capped at 1% of paper capital, combined virtual margin cannot exceed paper capital, the daily loss stop is 1%, and simulated perpetual leverage is capped at 20x. Position count is determined by these risk and margin caps rather than a fixed count.

The liquidation price is only an estimate. It excludes exchange-specific deductions, fees, funding, slippage, and price gaps; it is not an OKX liquidation oracle.

## Components

- **Antigravity CLI** analyzes each scheduled cycle and on-demand request; this is forward-testing a strategy, not training model weights.
- **OKX public market data** provides candles, prices, and other supported market fields.
- **Optional OKX read-only API key** supplies account balance and position context. The app does not need Trade, Transfer, or Withdraw permissions.
- **Telegram bot** sends requested analysis and TP/SL alerts to one configured private chat; commands are accepted only from that chat.
- **SQLite** stores the paper ledger locally on the server.

## Requirements

- A Linux VPS running Ubuntu with systemd (the installer uses `apt`).
- Root access for the one-time system setup.
- An Antigravity CLI account that the server owner can authenticate interactively.
- A Telegram bot and its private chat ID.
- Optional OKX API credentials with **Read-only** permission. Keep Trade, Transfer, and Withdraw disabled.

## Install

Clone the repository on the VPS, review the scripts, then run the installer as root:

```bash
git clone https://github.com/luewire/blanctrading-view.git
cd blanctrading-view
sudo bash setup_vps.sh
```

The installer prepares the Python environment, installs the Antigravity CLI, and places the systemd units. It leaves the bot services stopped. The Antigravity installer downloads a binary from its upstream service and verifies the published SHA-512 checksum; review that installer before running it if you do not trust the upstream source.

## Configure credentials

Create these two files on the VPS. Do not commit them or paste their values into chat, logs, or shell commands.

`/home/vibetrading/.vibe-trading/telegram_report.json`:

```json
{"token":"YOUR_TELEGRAM_BOT_TOKEN","chat_id":"YOUR_PRIVATE_CHAT_ID","bot_username":"your_bot_username"}
```

`/home/vibetrading/.vibe-trading/okx_readonly.json`:

```json
{"api_key":"YOUR_READ_ONLY_API_KEY","secret_key":"YOUR_SECRET_KEY","passphrase":"YOUR_API_PASSPHRASE"}
```

Set owner-only permissions:

```bash
sudo chown -R vibetrading:vibetrading /home/vibetrading/.vibe-trading
sudo chmod 700 /home/vibetrading/.vibe-trading
sudo chmod 600 /home/vibetrading/.vibe-trading/telegram_report.json /home/vibetrading/.vibe-trading/okx_readonly.json
```

Authenticate Antigravity as the `vibetrading` account using its supported interactive login flow. Do not copy a browser callback URL, authorization code, or session token into this repository.

Start the services after configuration. The listener accepts `/check`, the paper monitor runs every minute, and analysis runs hourly for the seven-day evaluation. Scheduled scan summaries are suppressed; only TP/SL alerts and the final scorecard go to Telegram.

```bash
sudo systemctl enable --now vibe-trading-analysis.service
sudo -u vibetrading env HOME=/home/vibetrading /opt/vibe-trading/.venv/bin/python /opt/vibe-trading/run_paper_training_report.py --start
sudo systemctl enable --now vibe-trading-cycle.timer vibe-trading-weekly-report.timer
sudo systemctl enable --now vibe-trading-paper-monitor.timer
```

Send `/check` to the configured private Telegram bot for an extra on-demand analysis. Each pending entry setup is valid for six hours. Paper positions are monitored every minute; the bot sends only TP/SL alerts and a seven-day scorecard during the forward-test. There is no guaranteed return target, no live order, and no model-weight training.

## Risk and security

- **20x is a simulation ceiling, not a recommended leverage setting or a profit target.** Higher leverage can make small price moves cause large losses in real trading.
- Never add API credentials, Telegram tokens, session files, SQLite databases, SSH keys, or server-specific configuration to Git.
- Use a dedicated OKX key with Read-only permission and IP restrictions where available.
- Treat AI analysis as fallible. Review signals independently; do not enable exchange trading permissions for this project.
- This repository has no license granting reuse. Contact the owner before redistributing or using it commercially.

## Development checks

```bash
python3 -m unittest discover -s tests
python3 -m py_compile auto_trader_paper_mcp.py okx_signal_mcp.py paper_risk.py run_analysis.py
```
