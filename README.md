# Vibe Trading VPS package

This package is paper-only. It has no live order, transfer, or withdrawal code.

## Runtime layout

- `/opt/vibe-trading`: application code and the pinned Python environment.
- `/home/vibetrading/.vibe-trading/telegram_report.json`: fixed private Telegram destination and bot token; owner-only.
- `/home/vibetrading/.vibe-trading/okx_readonly.json`: OKX read-only credentials; owner-only.
- `/home/vibetrading/.vibe-trading/auto-trader-paper/paper.sqlite3`: paper-trade ledger.
- `/home/vibetrading/.gemini/config/mcp_config.json`: allowlisted MCP servers and tools.
- `/home/vibetrading/.gemini/antigravity-cli/settings.json`: Antigravity permissions, with all shell, browser, and file tools denied.

## Services

- `vibe-trading-analysis.service`: Telegram `/analyze` listener.
- `vibe-trading-cycle.timer`: scheduled analysis at 00:00, 06:00, 12:00, and 18:00 WIB.
- `vibe-trading-paper-monitor.timer`: refreshes simulated paper entries/exits every minute.

Credentials are intentionally not included in this package. The services must remain disabled until the user separately authorizes sending the named OKX read-only credentials and Telegram bot token/chat destination to this VPS, and Antigravity CLI is authenticated by the user.
