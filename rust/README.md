# Rust application

The crate contains the bot runtime, OKX market/account clients, Telegram listener and reporting, the legacy local paper simulator, and a separate deterministic OKX Demo forward trader. Secrets and runtime data stay outside the repository under owner-only permissions.

## OKX Demo forward-test

The new strategy is **Demo-only**. Signed private requests use the fixed OKX API host and always include `x-simulated-trading: 1`; there is no production trading route in this module. Create a dedicated API key from OKX Demo Trading with Read and Trade permissions. Do not reuse the old read-only/live key. The `demo-configure` command prompts for key, secret, and passphrase without echoing them, then stores them at `~/.vibe-trading/okx_demo_trade.json` with mode `0600`.

The bot reads Trading-account equity from the Demo account; it does not move money and has no transfer/withdraw code. It uses cross margin in one-way/net mode, caps configured leverage at 10x, targets 2% equity risk per trade (hard ceiling 2.5%), limits exposure to two positions and 4% aggregate stop risk, and blocks new entries after a 6% UTC-day equity loss. Each order is a bounded FOK limit (max 0.10% from the current best quote) with attached exchange TP/SL. If a fill or its protection cannot be verified, the bot blocks entries and requests a reduce-only close.

Watchlist is fixed to SOL, XRP, DOGE, SUI, LINK and AVAX USDT linear perpetuals. Entry is deterministic: confirmed 4H EMA50/EMA200 trend with ADX14 above 25, then a confirmed 1H EMA20 pullback and directional candle. The stop distance is `max(1.5 × ATR14(1H), 1.5% of entry)`; full TP is 2R. Contract sizes are calculated from live `ctVal`, `lotSz`, `minSz`, tick size, fees and funding, then rounded down to the exchange lot.

Every close is reconciled from OKX position history and recorded in `~/.vibe-trading/demo-trading/forward_test.sqlite3`; the private CSV scorecard is `forward_test.csv`. It contains realized net PnL, R, running win rate, profit factor, and drawdown based on the closed-trade PnL curve. Avoid manual Demo trades/deposits during the evaluation so those metrics remain attributable to the bot. A minimum of 150 closed Demo trades is required before any separate live-readiness review; reaching 150 does not switch the bot to Live.

The Demo learner reads these same closed rows (`r_multiple` plus the three setup features saved at entry: 4H ADX, 4H EMA gap, and 1H pullback distance). It refits a one-split decision tree in memory on each Demo cycle after 30 eligible closes, and blocks only a branch with at least 10 examples and mean net outcome below -0.25R. Before warm-up, with no sufficiently bad branch, or when old rows lack features, deterministic entries remain unchanged. `demo-status` reports sample count and whether a learned filter is active. This is a transparent setup filter, not LLM fine-tuning or a profitability guarantee; it cannot alter sizing, leverage, or account risk limits.

The one-minute Demo timer is installed with the systemd units but is **not enabled by deployment**. It stays off until the Demo key is configured and a human enables it. Enabling the timer starts placing simulated orders on the OKX Demo account.

```sh
/opt/vibe-trading/bin/blanc-trading demo-configure
/opt/vibe-trading/bin/blanc-trading demo-status
/opt/vibe-trading/bin/blanc-trading demo-check
sudo systemctl enable --now vibe-trading-rust-demo-cycle.timer
```

The Telegram listener responds to `/check` and `/analyze` with a deterministic, read-only market report, `/history` with the ten latest records from the local paper ledger, `/trader-news` with linked CoinDesk RSS headlines, and `/trader-copycat UNIQUE_CODE` with publicly visible OKX lead-trader swap positions and recent closed positions. `/history` is not OKX order history. The research commands are read-only and never create signals or orders. Public copy-trading data can be delayed or hidden and must not be treated as a live feed. `demo-check --notify` sends the same market report, while `demo-cycle` is the only command that can submit Demo orders. `demo-scorecard` sends the scorecard to the configured private chat.

For API behavior, see the [official OKX API v5 documentation](https://www.okx.com/docs-v5/en/), especially Demo Trading headers, contract metadata, order placement with attached TP/SL, and positions history.

## Legacy local paper simulator

The existing AGGRESSIVE local paper profile remains separate; it never sends orders to OKX. It uses `~/.vibe-trading/auto-trader-paper/paper_aggressive_rust.sqlite3`. It is not used as the result ledger for the Demo forward-test.

## Paper strategy

The selected paper profile is AGGRESSIVE: up to 1% risk per signal, 3% aggregate open stop risk, 3% daily stop, and 50x as a maximum simulated perpetual leverage ceiling. Risk and exchange position tiers reduce the actual simulated size and leverage. Spot is long-only. A pending entry expires after six hours. The simulator books a 50% partial exit at 1R, moves the remaining stop to break-even, and trails at 1.5 ATR where fresh candle data is available. Multiple paper positions are allowed only under aggregate risk and virtual margin caps.

## Trader-skill adaptation

The stock-specific SEC 13F, Congress filing, tax-lot, and US earnings modules are not used for OKX swaps. Their budget and pre-trade risk-gate ideas are already represented by `demo_sizing`, `demo_strategy`, and the paper ledger: proposed size is derived from current equity and stop distance, then checked against contract rules, open-risk, position-count, and daily-loss limits before any Demo order path. `/trader-news` is a separate read-only headline digest. `/trader-copycat UNIQUE_CODE` adapts the public-investor lookup into a view of an OKX lead trader's publicly visible positions and recent history; it is not an execution copier and does not infer that their position is suitable for this account.

Starting capital uses Funding plus Trading equity; Earn is excluded. Virtual reallocation changes only the Rust simulation. It never moves exchange assets.

## Build and install

Run `sudo bash setup_vps.sh` for a new Ubuntu VPS. For a VPS with the previous bot already installed, run `sudo bash deploy_rust.sh`. Both scripts build the locked release natively on the VPS with one compiler job. The migration script archives existing SQLite ledgers before it disables the old services. It starts a new seven-day Rust paper evaluation and removes the old bot scripts and virtual environment only after the Rust service and read-only account check succeed.

The migration script is a separate system-wide cutover and removes the old Python runtime after its checks. Do not run it merely to enable the Demo trader. The Demo systemd timer is deliberately omitted from the script's enabled services.

## Commands

- `blanc-trading mcp-market|mcp-account|mcp-paper|mcp-telegram` — start an MCP stdio server.
- `blanc-trading telegram-listener` — poll the configured private Telegram chat for `/check`, `/analyze`, `/history`, `/trader-news`, and `/trader-copycat UNIQUE_CODE`.
- `blanc-trading analysis --manual|--scheduled` — run one AI analysis cycle.
- `blanc-trading paper-status` — display paper risk and position status.
- `blanc-trading paper-history` — display up to ten recent local paper-ledger records.
- `blanc-trading paper-monitor-once` — refresh open paper positions and send close alerts.
- `blanc-trading paper-training --start|--report` — manage the seven-day forward-test.
- `blanc-trading paper-backup` — integrity-check, rotate, and send a private ledger backup.
- `blanc-trading demo-configure` — securely save a dedicated OKX Demo API key.
- `blanc-trading demo-check [--notify]` — read-only deterministic market analysis.
- `blanc-trading demo-cycle` — one Demo-only scan and possible simulated order cycle.
- `blanc-trading demo-status` — show Demo configuration and trade counts without secrets.
- `blanc-trading demo-scorecard` — send the OKX Demo forward-test CSV.

The systemd unit files live in `systemd/`. Analysis runs every 15 minutes, position monitoring every minute, backups daily, and the scorecard is sent when the seven-day period ends. Manual Telegram requests reply with the current-cycle analysis; scheduled scans remain quiet unless a paper trade closes.
