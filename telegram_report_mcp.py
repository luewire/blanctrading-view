#!/usr/bin/env python3
"""MCP server that can only send a short report to one fixed Telegram chat."""

from __future__ import annotations

import json
import os
import stat
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

from mcp.server.fastmcp import FastMCP


CONFIG = Path.home() / ".vibe-trading" / "telegram_report.json"
MAX_REPORT_CHARS = 3500
mcp = FastMCP("telegram-report")


def read_config() -> dict:
    try:
        mode = stat.S_IMODE(CONFIG.stat().st_mode)
        if mode & 0o077 or CONFIG.stat().st_uid != os.getuid():
            raise RuntimeError("Telegram configuration permissions are too broad.")
        config = json.loads(CONFIG.read_text(encoding="utf-8"))
        token = config["token"]
        chat_id = int(config["chat_id"])
    except (OSError, ValueError, KeyError, TypeError, json.JSONDecodeError) as exc:
        raise RuntimeError("Telegram report delivery is not configured locally yet.") from exc
    if not isinstance(token, str) or not token or not chat_id:
        raise RuntimeError("Telegram report delivery is not configured locally yet.")
    return {"token": token, "chat_id": chat_id}


@mcp.tool()
def send_report(report: str) -> str:
    """Send plain-text report to the owner's fixed private Telegram chat."""
    if not isinstance(report, str):
        raise ValueError("Report must be text.")
    report = report.strip()
    utf16_length = len(report.encode("utf-16-le")) // 2
    if not report or utf16_length > MAX_REPORT_CHARS:
        raise ValueError(f"Report must contain 1 to {MAX_REPORT_CHARS} characters.")
    if any(ord(char) < 32 and char not in "\n\t\r" for char in report):
        raise ValueError("Report contains unsupported control characters.")

    config = read_config()
    url = f"https://api.telegram.org/bot{config['token']}/sendMessage"
    data = urllib.parse.urlencode(
        {"chat_id": config["chat_id"], "text": report, "disable_web_page_preview": "true"}
    ).encode()
    request = urllib.request.Request(url, data=data, method="POST")
    try:
        with urllib.request.urlopen(request, timeout=15) as response:
            result = json.loads(response.read())
    except (urllib.error.URLError, TimeoutError, json.JSONDecodeError) as exc:
        raise RuntimeError("Telegram delivery failed; details were withheld to protect the bot token.") from exc
    if not result.get("ok"):
        raise RuntimeError("Telegram rejected the report; details were withheld to protect the bot token.")
    return "Report sent to the configured private Telegram chat."


if __name__ == "__main__":
    mcp.run(transport="stdio")
