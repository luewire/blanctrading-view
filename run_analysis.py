#!/usr/bin/env python3
"""Run one headless Antigravity paper-analysis cycle on the VPS."""

from __future__ import annotations

import fcntl
import json
import os
import stat
import subprocess
import sys
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path


HOME = Path.home()
DATA = HOME / ".vibe-trading"
CONFIG = DATA / "telegram_report.json"
TRAINING_STATE = DATA / "paper_training.json"
PROMPT_FILE = Path(__file__).with_name("paper_cycle_prompt.txt")
LOCK = DATA / "analysis.lock"
AGY = HOME / ".local" / "bin" / "agy"
MODEL = "gemini-4-hydrogen-low"


def read_config() -> dict:
    info = CONFIG.stat()
    if info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) & 0o077:
        raise RuntimeError("Telegram config permissions are too broad.")
    config = json.loads(CONFIG.read_text(encoding="utf-8"))
    token = config.get("token")
    chat_id = str(config.get("chat_id", ""))
    if not isinstance(token, str) or not token or not chat_id:
        raise RuntimeError("Telegram config is incomplete.")
    return {"token": token, "chat_id": chat_id}


def notify(config: dict, message: str) -> None:
    body = urllib.parse.urlencode({"chat_id": config["chat_id"], "text": message}).encode()
    request = urllib.request.Request(
        f"https://api.telegram.org/bot{config['token']}/sendMessage",
        data=body,
        method="POST",
    )
    with urllib.request.urlopen(request, timeout=15) as response:
        result = json.loads(response.read())
    if not result.get("ok"):
        raise RuntimeError("Telegram status message failed.")


def main() -> int:
    os.umask(0o077)
    manual = "--manual" in sys.argv[1:]
    DATA.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(DATA, 0o700)
    try:
        config = read_config()
    except (OSError, ValueError, KeyError, RuntimeError, json.JSONDecodeError):
        return 2

    if not manual and TRAINING_STATE.exists():
        try:
            state_info = TRAINING_STATE.stat()
            if state_info.st_uid != os.getuid() or stat.S_IMODE(state_info.st_mode) & 0o077:
                return 2
            training = json.loads(TRAINING_STATE.read_text(encoding="utf-8"))
            if training.get("report_sent") or datetime.now(timezone.utc) >= datetime.fromisoformat(training["ends_at"]):
                return 0
        except (OSError, ValueError, KeyError, json.JSONDecodeError):
            return 2

    with LOCK.open("a+") as lock:
        os.chmod(LOCK, 0o600)
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            if manual:
                try:
                    notify(config, "Analisis paper OKX lain masih berjalan. Tunggu hasilnya sebelum meminta analisis baru.")
                except Exception:
                    pass
            return 0

        try:
            prompt_lines = PROMPT_FILE.read_text(encoding="utf-8").strip().splitlines()
            if manual:
                prompt_lines[0] = "Jalankan satu siklus SIMULASI paper trading OKX sekarang atas permintaan /check pengguna. Jangan membuat jadwal baru."
            else:
                prompt_lines[0] = "Jalankan satu siklus pemindaian dan simulasi paper trading OKX untuk masa forward-test 7 hari."
                for index, line in enumerate(prompt_lines):
                    if line.startswith("5)"):
                        prompt_lines[index] = "5) Ini siklus otomatis forward-test. Jangan memanggil telegram-report/send_report atau mengirim laporan scan/NO PAPER TRADE. Stage hanya paper signal yang lolos seluruh gate; pemantau terpisah mengirim alert TP/SL dan evaluasi akhir dikirim setelah 7 hari."
                        break
            prompt = "\n".join(prompt_lines)
            result = subprocess.run(
                [
                    str(AGY), "-p", prompt,
                    f"--model={MODEL}",
                    "--mode=default",
                    "--print-timeout=12m",
                ],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=750,
                check=False,
            )
            if result.returncode != 0:
                if manual:
                    notify(config, "Analisis paper gagal dijalankan di VPS. Tidak ada sinyal simulasi baru yang dibuat.")
                return result.returncode or 1
        except Exception:
            if manual:
                try:
                    notify(config, "Analisis paper gagal dijalankan di VPS. Tidak ada sinyal simulasi baru yang dibuat.")
                except Exception:
                    pass
            return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
