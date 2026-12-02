#!/usr/bin/env python3
"""Start and report a seven-day paper forward-test without placing live orders."""

from __future__ import annotations

import json
import os
import sqlite3
import stat
import sys
import tempfile
import urllib.parse
import urllib.request
from datetime import datetime, timedelta, timezone
from decimal import Decimal, InvalidOperation
from pathlib import Path
from zoneinfo import ZoneInfo


HOME = Path.home()
DATA = HOME / ".vibe-trading"
STATE = DATA / "paper_training.json"
DB = DATA / "auto-trader-paper" / "paper.sqlite3"
CONFIG = DATA / "telegram_report.json"
WIB = ZoneInfo("Asia/Jakarta")
DURATION = timedelta(days=7)


def now_utc() -> datetime:
    return datetime.now(timezone.utc)


def read_state() -> dict | None:
    if not STATE.exists():
        return None
    info = STATE.stat()
    if info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) & 0o077:
        raise RuntimeError("Training state permissions are too broad.")
    return json.loads(STATE.read_text(encoding="utf-8"))


def write_state(state: dict) -> None:
    DATA.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(DATA, 0o700)
    fd, temp_name = tempfile.mkstemp(prefix="paper-training-", dir=DATA)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as temp_file:
            json.dump(state, temp_file, ensure_ascii=False)
            temp_file.flush()
            os.fsync(temp_file.fileno())
        os.chmod(temp_name, 0o600)
        os.replace(temp_name, STATE)
    finally:
        if os.path.exists(temp_name):
            os.unlink(temp_name)


def start_session() -> None:
    existing = read_state()
    if existing and not existing.get("report_sent"):
        end = datetime.fromisoformat(existing["ends_at"])
        if now_utc() < end:
            print(f"Paper forward-test already active; ends {end.astimezone(WIB).isoformat()}")
            return
    started = now_utc()
    state = {
        "started_at": started.isoformat(),
        "ends_at": (started + DURATION).isoformat(),
        "report_sent": False,
    }
    write_state(state)
    print(f"Paper forward-test started; ends {(started + DURATION).astimezone(WIB).isoformat()}")


def read_config() -> dict:
    info = CONFIG.stat()
    if info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) & 0o077:
        raise RuntimeError("Telegram config permissions are too broad.")
    config = json.loads(CONFIG.read_text(encoding="utf-8"))
    if not config.get("token") or not config.get("chat_id"):
        raise RuntimeError("Telegram config is incomplete.")
    return config


def pnl_report(started_at: datetime) -> tuple[str, int, Decimal]:
    if not DB.exists():
        return "Belum ada transaksi paper tercatat.", 0, Decimal("0")
    db = sqlite3.connect(f"file:{DB}?mode=ro", uri=True)
    db.row_factory = sqlite3.Row
    try:
        rows = db.execute(
            """SELECT inst_id,side,status,entry_price,last_price,exit_price,pnl_usd,
               risk_cap_usd,reason,closed_at,size,unit_multiplier FROM paper_trades ORDER BY closed_at"""
        ).fetchall()
        closed = []
        open_positions = []
        for row in rows:
            closed_at = datetime.fromisoformat(row["closed_at"]) if row["closed_at"] else None
            if row["status"] == "CLOSED" and closed_at and closed_at >= started_at:
                try:
                    pnl = Decimal(row["pnl_usd"] or "0")
                    risk = Decimal(row["risk_cap_usd"] or "0")
                except (InvalidOperation, TypeError):
                    continue
                closed.append({"row": row, "pnl": pnl, "risk": risk})
            elif row["status"] == "OPEN" and row["entry_price"] and row["last_price"]:
                try:
                    direction = Decimal("1") if row["side"] == "LONG" else Decimal("-1")
                    unrealized = (
                        Decimal(row["last_price"]) - Decimal(row["entry_price"])
                    ) * direction * Decimal(row["size"]) * Decimal(row["unit_multiplier"])
                    open_positions.append((row["inst_id"], unrealized))
                except (InvalidOperation, TypeError):
                    pass

        count = len(closed)
        wins = sum(1 for item in closed if item["pnl"] > 0)
        losses = sum(1 for item in closed if item["pnl"] < 0)
        gross_win = sum((item["pnl"] for item in closed if item["pnl"] > 0), Decimal("0"))
        gross_loss = -sum((item["pnl"] for item in closed if item["pnl"] < 0), Decimal("0"))
        net = sum((item["pnl"] for item in closed), Decimal("0"))
        factor = "∞" if gross_loss == 0 and gross_win > 0 else (
            f"{gross_win / gross_loss:.2f}" if gross_loss > 0 else "—"
        )
        expectancy = net / count if count else Decimal("0")
        cumulative = peak = drawdown = Decimal("0")
        for item in closed:
            cumulative += item["pnl"]
            peak = max(peak, cumulative)
            drawdown = max(drawdown, peak - cumulative)
        r_values = [item["pnl"] / item["risk"] for item in closed if item["risk"] > 0]
        mean_r = sum(r_values, Decimal("0")) / len(r_values) if r_values else Decimal("0")
        if count < 20:
            grade = "DATA BELUM CUKUP untuk menyimpulkan strategi unggul"
        elif net > 0 and Decimal(factor.replace("∞", "999999")) >= Decimal("1.2") and mean_r > 0:
            grade = "POSITIF SEMENTARA di paper; tetap belum membuktikan kesiapan live"
        else:
            grade = "BELUM MENUNJUKKAN KEUNGGULAN yang cukup di paper"
        lines = [
            f"Trade ditutup: {count} (menang {wins}, rugi {losses})",
            f"PnL realized: ${net:+.2f} | expectancy: ${expectancy:+.2f}/trade",
            f"Profit factor: {factor} | max drawdown realized: ${drawdown:.2f} | rata-rata R: {mean_r:+.2f}",
            f"Posisi masih terbuka: {len(open_positions)}",
        ]
        if open_positions:
            open_pnl = sum((item[1] for item in open_positions), Decimal("0"))
            lines.append(f"Unrealized indikatif: {open_pnl:+.4f} (belum direalisasi; estimasi kasar)")
        lines.append(f"Evaluasi: {grade}")
        lines.append("Simulasi tidak menjamin hasil live. Jangan beralih live hanya dari satu minggu atau target PnL.")
        return "\n".join(lines), count, net
    finally:
        db.close()


def send_report() -> bool:
    state = read_state()
    if not state:
        print("No paper forward-test is configured.")
        return False
    if state.get("report_sent"):
        return False
    started_at = datetime.fromisoformat(state["started_at"])
    ends_at = datetime.fromisoformat(state["ends_at"])
    if now_utc() < ends_at:
        print(f"Paper evaluation not due until {ends_at.astimezone(WIB).isoformat()}")
        return False
    stats, count, _net = pnl_report(started_at)
    message = (
        "📊 RAPOR FORWARD-TEST OKX PAPER — 7 HARI\n"
        f"Periode: {started_at.astimezone(WIB):%d %b %H:%M}–{ends_at.astimezone(WIB):%d %b %H:%M} WIB\n"
        f"{stats}\n\n"
        "Ini evaluasi simulasi dari data yang tercatat, bukan sinyal live atau jaminan profit."
    )
    config = read_config()
    body = urllib.parse.urlencode({"chat_id": config["chat_id"], "text": message}).encode()
    req = urllib.request.Request(
        f"https://api.telegram.org/bot{config['token']}/sendMessage", data=body, method="POST"
    )
    with urllib.request.urlopen(req, timeout=20) as response:
        result = json.loads(response.read())
    if not result.get("ok"):
        raise RuntimeError("Telegram weekly paper report failed.")
    state["report_sent"] = True
    state["closed_trades_reported"] = count
    state["reported_at"] = now_utc().isoformat()
    write_state(state)
    print("Seven-day paper evaluation sent.")
    return True


if __name__ == "__main__":
    os.umask(0o077)
    if "--start" in sys.argv[1:]:
        start_session()
    elif "--report" in sys.argv[1:]:
        send_report()
    else:
        raise SystemExit("Use --start or --report")
