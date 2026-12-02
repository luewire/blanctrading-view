#!/usr/bin/env python3
"""One-shot launcher for the paper-only price monitor."""

from auto_trader_paper_mcp import monitor_paper_trades_once


if __name__ == "__main__":
    print(monitor_paper_trades_once())
