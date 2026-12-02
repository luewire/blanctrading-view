#!/usr/bin/env python3
"""Refresh paper positions and notify Telegram only when TP/SL closes one."""

from __future__ import annotations

import json
import os
import stat
import tempfile
import urllib.parse
import urllib.request
from pathlib import Path

from auto_trader_paper_mcp import monitor_paper_trades_once


CONFIG = Path.home() / ".vibe-trading" / "telegram_report.json"
OUTBOX = Path.home() / ".vibe-trading" / "paper_close_notifications.json"


def telegram_config() -> dict:
    info = CONFIG.stat()
    if info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) & 0o077:
        raise RuntimeError("Telegram config permissions are too broad.")
    config = json.loads(CONFIG.read_text(encoding="utf-8"))
    if not config.get("token") or not config.get("chat_id"):
        raise RuntimeError("Telegram config is incomplete.")
    return config


def notify_closed_trades(result: dict) -> None:
    closures = [
        event
        for item in result.get("results", [])
        for event in item.get("events", [])
        if event.get("event") == "PAPER_CLOSED"
    ]
    queued = {}
    if OUTBOX.exists():
        outbox_stat = OUTBOX.stat()
        if outbox_stat.st_uid != os.getuid() or stat.S_IMODE(outbox_stat.st_mode) & 0o077:
            raise RuntimeError("Paper notification outbox permissions are too broad.")
        queued = {item["signal_id"]: item for item in json.loads(OUTBOX.read_text(encoding="utf-8"))}
    for event in closures:
        queued[event["signal_id"]] = event
    if not queued:
        return

    def save_outbox(items: dict) -> None:
        OUTBOX.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        fd, temp_name = tempfile.mkstemp(prefix="paper-close-", dir=OUTBOX.parent)
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as temp_file:
                json.dump(list(items.values()), temp_file, ensure_ascii=False)
                temp_file.flush()
                os.fsync(temp_file.fileno())
            os.chmod(temp_name, 0o600)
            os.replace(temp_name, OUTBOX)
        finally:
            if os.path.exists(temp_name):
                os.unlink(temp_name)

    save_outbox(queued)
    config = telegram_config()
    labels = {
        "TP1": "TAKE PROFIT",
        "STOP": "STOP LOSS",
        "LIQUIDATION_ESTIMATE": "BATAS LIKUIDASI SIMULASI",
    }
    for signal_id, event in list(queued.items()):
        side = event.get("side", "")
        direction = "LONG" if side == "LONG" else "SHORT" if side == "SHORT" else side
        pnl = float(event.get("pnl_usd", 0))
        message = (
            "📣 PAPER TRADING — POSISI SELESAI\n"
            f"{event.get('instrument', 'Instrumen tidak diketahui')} — {direction}\n"
            f"Hasil: {labels.get(event.get('reason'), 'POSISI SELESAI')}\n"
            f"Entry simulasi: {event.get('entry_price', '—')}\n"
            f"Exit simulasi: {event.get('exit_price', '—')}\n"
            f"PnL simulasi: ${pnl:+.2f}\n"
            "Tidak ada order OKX yang dikirim."
        )
        body = urllib.parse.urlencode({"chat_id": config["chat_id"], "text": message}).encode()
        request = urllib.request.Request(
            f"https://api.telegram.org/bot{config['token']}/sendMessage",
            data=body,
            method="POST",
        )
        with urllib.request.urlopen(request, timeout=15) as response:
            telegram_result = json.loads(response.read())
        if not telegram_result.get("ok"):
            raise RuntimeError("Telegram paper-close notification failed.")
        queued.pop(signal_id, None)
        save_outbox(queued)


if __name__ == "__main__":
    os.umask(0o077)
    result = json.loads(monitor_paper_trades_once())
    notify_closed_trades(result)
    print(json.dumps(result, ensure_ascii=False, separators=(",", ":")))
