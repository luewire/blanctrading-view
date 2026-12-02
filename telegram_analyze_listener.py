#!/usr/bin/env python3
"""Private Telegram /analyze listener for the user's signal-only OKX workflow."""

from __future__ import annotations

import fcntl
import json
import os
import stat
import subprocess
import sys
import time
import urllib.parse
import urllib.request
from pathlib import Path


HOME = Path.home()
CONFIG = HOME / ".vibe-trading" / "telegram_report.json"
STATE = HOME / ".vibe-trading" / "telegram_analyze_state.json"
LOCK = HOME / ".vibe-trading" / "telegram_analyze.lock"
RUN_ANALYSIS = Path(__file__).with_name("run_analysis.py")
COOLDOWN_SECONDS = 600


def read_json(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def write_state(state: dict) -> None:
    temp = STATE.with_suffix(".tmp")
    temp.write_text(json.dumps(state), encoding="utf-8")
    os.chmod(temp, 0o600)
    temp.replace(STATE)


def telegram_call(token: str, method: str, payload: dict) -> dict:
    url = f"https://api.telegram.org/bot{token}/{method}"
    body = urllib.parse.urlencode(payload).encode()
    req = urllib.request.Request(url, data=body, method="POST")
    with urllib.request.urlopen(req, timeout=35) as response:
        data = json.loads(response.read())
    if not data.get("ok"):
        raise RuntimeError("Telegram request failed")
    return data["result"]


def start_analysis() -> None:
    subprocess.Popen(
        [sys.executable, str(RUN_ANALYSIS), "--manual"],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        close_fds=True,
        start_new_session=True,
    )


def main() -> None:
    os.umask(0o077)
    CONFIG.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with LOCK.open("a+") as lock:
        os.chmod(LOCK, 0o600)
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        config = read_json(CONFIG)
        config_stat = CONFIG.stat()
        if config_stat.st_uid != os.getuid() or stat.S_IMODE(config_stat.st_mode) & 0o077:
            raise RuntimeError("Telegram configuration permissions are too broad.")
        token = config["token"]
        allowed_chat = str(config["chat_id"])
        bot_username = str(config.get("bot_username", "")).lstrip("@").lower()
        if STATE.exists():
            state = read_json(STATE)
        else:
            # Ignore queued setup/old messages on first install; only new commands
            # sent after the listener starts can trigger an analysis.
            latest = telegram_call(token, "getUpdates", {"offset": -1, "timeout": 0})
            state = {
                "offset": max((int(item["update_id"]) for item in latest), default=-1) + 1,
                "last_started": 0,
            }
            write_state(state)

        while True:
            try:
                updates = telegram_call(token, "getUpdates", {
                    "offset": int(state.get("offset", 0)), "timeout": 25,
                    "allowed_updates": json.dumps(["message"]),
                })
                for update in updates:
                    state["offset"] = int(update["update_id"]) + 1
                    message = update.get("message", {})
                    chat_id = str(message.get("chat", {}).get("id", ""))
                    text = str(message.get("text", "")).strip()
                    if chat_id != allowed_chat or message.get("chat", {}).get("type") != "private":
                        continue
                    command = text.split(maxsplit=1)[0].lower() if text else ""
                    if bot_username and command.endswith("@" + bot_username):
                        command = command.rsplit("@", 1)[0]
                    if command != "/analyze":
                        continue

                    now = int(time.time())
                    remaining = COOLDOWN_SECONDS - (now - int(state.get("last_started", 0)))
                    if remaining > 0:
                        minutes = max(1, (remaining + 59) // 60)
                        telegram_call(token, "sendMessage", {
                            "chat_id": allowed_chat,
                            "text": f"Analisis baru saja dimulai. Coba /analyze lagi dalam sekitar {minutes} menit.",
                        })
                        continue
                    telegram_call(token, "sendMessage", {
                        "chat_id": allowed_chat,
                        "text": "Permintaan diterima. Analisis OKX sedang dimulai di VPS; hasilnya akan dikirim ke chat ini.",
                    })
                    state["last_started"] = now
                    write_state(state)
                    try:
                        start_analysis()
                    except OSError:
                        telegram_call(token, "sendMessage", {
                            "chat_id": allowed_chat,
                            "text": "Analisis gagal dimulai di VPS. Coba lagi beberapa menit kemudian.",
                        })
                        state["last_started"] = 0
                    write_state(state)
                write_state(state)
            except (OSError, ValueError, KeyError, RuntimeError, TimeoutError):
                time.sleep(5)


if __name__ == "__main__":
    main()
