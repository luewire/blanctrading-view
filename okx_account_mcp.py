#!/usr/bin/env python3
"""Read-only OKX account context for private signal analysis."""

from __future__ import annotations

import base64
import fcntl
import hashlib
import hmac
import json
import os
import stat
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from decimal import Decimal, InvalidOperation
from pathlib import Path

from mcp.server.fastmcp import FastMCP
from okx_transport import urlopen as okx_urlopen


API_BASE = "https://openapi.okx.com"
CREDENTIALS = Path.home() / ".vibe-trading" / "okx_readonly.json"
PORTFOLIO_CACHE = Path.home() / ".vibe-trading" / "portfolio_valuation_cache.json"
PORTFOLIO_LOCK = Path.home() / ".vibe-trading" / "portfolio_valuation.lock"
PORTFOLIO_CACHE_SECONDS = 5
mcp = FastMCP("okx-readonly-account")


def _credentials() -> tuple[str, str, str]:
    try:
        info = CREDENTIALS.stat()
        if info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) & 0o077:
            raise RuntimeError("OKX credential file permissions are too broad.")
        data = json.loads(CREDENTIALS.read_text(encoding="utf-8"))
        values = (data["api_key"], data["secret_key"], data["passphrase"])
    except RuntimeError:
        raise
    except (OSError, ValueError, KeyError, TypeError, json.JSONDecodeError):
        raise RuntimeError("OKX read-only credentials are not configured on this server.") from None
    if any(not isinstance(value, str) or not value for value in values):
        raise RuntimeError("OKX read-only credentials are not configured on this server.")
    return values


def _signed_get(path: str) -> list[dict]:
    api_key, secret_key, passphrase = _credentials()
    timestamp = datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")
    signature_payload = f"{timestamp}GET{path}".encode("utf-8")
    signature = base64.b64encode(
        hmac.new(secret_key.encode("utf-8"), signature_payload, hashlib.sha256).digest()
    ).decode("ascii")
    request = urllib.request.Request(
        f"{API_BASE}{path}",
        headers={
            "Accept": "application/json",
            "User-Agent": "VibeTradingReadOnlyAccount/1.0",
            "OK-ACCESS-KEY": api_key,
            "OK-ACCESS-SIGN": signature,
            "OK-ACCESS-TIMESTAMP": timestamp,
            "OK-ACCESS-PASSPHRASE": passphrase,
        },
        method="GET",
    )
    try:
        with okx_urlopen(request, timeout=12) as response:
            payload = json.loads(response.read())
    except urllib.error.HTTPError as exc:
        okx_code = ""
        try:
            error_payload = json.loads(exc.read())
            if isinstance(error_payload, dict) and error_payload.get("code"):
                okx_code = f" (OKX code {error_payload['code']})"
        except (OSError, json.JSONDecodeError):
            pass
        raise RuntimeError(
            f"OKX account read failed with HTTP {exc.code}{okx_code} for {path.split('?')[0]}."
        ) from None
    except (OSError, json.JSONDecodeError, TimeoutError) as exc:
        reason = str(exc).replace(api_key, "[redacted]").replace(secret_key, "[redacted]")
        reason = reason.replace(passphrase, "[redacted]")[:160]
        raise RuntimeError(
            f"Could not read OKX account data from {path.split('?')[0]} "
            f"({type(exc).__name__}: {reason})."
        ) from None

    if not isinstance(payload, dict) or payload.get("code") != "0":
        code = payload.get("code", "unknown") if isinstance(payload, dict) else "invalid"
        # Avoid returning server messages that might include user/account details.
        raise RuntimeError(f"OKX rejected the read-only account request (code {code}).")
    data = payload.get("data")
    if not isinstance(data, list):
        raise RuntimeError("OKX returned an unexpected account-data format.")
    return [row for row in data if isinstance(row, dict)]


def _balance_context() -> dict:
    data = _signed_get("/api/v5/account/balance")
    if not data:
        return {"equity_usd": None, "available_equity_usd": None, "assets": []}
    account = data[0]
    assets = []
    available_total = Decimal("0")
    available_complete = True
    for detail in account.get("details", []):
        if not isinstance(detail, dict):
            continue
        try:
            equity = float(detail.get("eq", "0") or 0)
        except (TypeError, ValueError):
            equity = 0.0
        if equity == 0:
            continue
        assets.append({
            "currency": detail.get("ccy"),
            "equity": detail.get("eq"),
            "available": detail.get("availBal"),
            "equity_usd": detail.get("eqUsd"),
        })

        # acct balance's account-level availEq is empty for some account modes.
        # Sum the per-currency spendable balances instead, converting each one
        # with OKX's own USD-equity ratio (eqUsd / eq). Prefer availBal because
        # it is the available balance used for spot and isolated trading; use
        # availEq only when OKX leaves availBal blank for that currency.
        raw_free = detail.get("availBal")
        if raw_free in (None, ""):
            raw_free = detail.get("availEq")
        try:
            native_equity = Decimal(str(detail.get("eq", "")))
            equity_usd = Decimal(str(detail.get("eqUsd", "")))
            free_balance = Decimal(str(raw_free))
            if (not native_equity.is_finite() or not equity_usd.is_finite()
                    or not free_balance.is_finite() or native_equity <= 0
                    or equity_usd < 0 or free_balance < 0):
                raise InvalidOperation
            available_total += free_balance * equity_usd / native_equity
        except (InvalidOperation, TypeError, ValueError, ZeroDivisionError):
            # Do not pass a partial/guessed available balance to position sizing.
            available_complete = False

    raw_account_available = account.get("availEq")
    # In spot/simple mode the aggregate field is commonly empty. The detailed
    # balances above are the safe fallback; otherwise retain the API aggregate.
    if raw_account_available not in (None, ""):
        try:
            account_available = Decimal(str(raw_account_available))
            available_value = (
                str(account_available)
                if account_available.is_finite() and account_available >= 0
                else None
            )
        except (InvalidOperation, TypeError, ValueError):
            available_value = None
    elif available_complete:
        available_value = str(available_total)
    else:
        available_value = None

    return {
        "equity_usd": account.get("totalEq"),
        "adjusted_equity_usd": account.get("adjEq"),
        "available_equity_usd": available_value,
        "assets": assets,
    }


def _positions_context() -> list[dict]:
    params = urllib.parse.urlencode({"instType": "SWAP"})
    rows = _signed_get(f"/api/v5/account/positions?{params}")
    positions = []
    for row in rows:
        try:
            size = float(row.get("pos", "0") or 0)
        except (TypeError, ValueError):
            size = 0.0
        if size == 0:
            continue
        positions.append({
            "instrument": row.get("instId"),
            "side": row.get("posSide"),
            "margin_mode": row.get("mgnMode"),
            "size": row.get("pos"),
            "average_entry": row.get("avgPx"),
            "mark_price": row.get("markPx"),
            "unrealized_pnl": row.get("upl"),
            "leverage": row.get("lever"),
            "liquidation_price": row.get("liqPx"),
        })
    return positions


def _portfolio_valuation() -> dict:
    """Read the account-wide USD valuation across Trading, Funding, and Earn."""
    cache_dir = PORTFOLIO_CACHE.parent
    cache_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(cache_dir, 0o700)
    with PORTFOLIO_LOCK.open("a+") as lock:
        os.chmod(PORTFOLIO_LOCK, 0o600)
        fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            info = PORTFOLIO_CACHE.stat()
            if (info.st_uid == os.getuid()
                    and stat.S_IMODE(info.st_mode) & 0o077 == 0
                    and datetime.now(timezone.utc).timestamp() - info.st_mtime <= PORTFOLIO_CACHE_SECONDS):
                cached = json.loads(PORTFOLIO_CACHE.read_text(encoding="utf-8"))
                if isinstance(cached, dict) and cached.get("total_equity_usd"):
                    return cached
        except (OSError, ValueError, json.JSONDecodeError):
            pass

        data = _signed_get("/api/v5/asset/asset-valuation?ccy=USD")
        if not data:
            raise RuntimeError("OKX did not return the account-wide asset valuation.")
        valuation = data[0]
        details = valuation.get("details", {})
        if not isinstance(details, dict) or not valuation.get("totalBal"):
            raise RuntimeError("OKX returned incomplete account-wide asset valuation.")
        result = {
            "total_equity_usd": valuation.get("totalBal"),
            "funding_equity_usd": details.get("funding"),
            "trading_equity_usd": details.get("trading"),
            "earn_equity_usd": details.get("earn"),
            "as_of_utc_ms": valuation.get("ts"),
        }
        fd, temporary = tempfile.mkstemp(prefix=".portfolio-valuation-", dir=cache_dir)
        try:
            os.fchown(fd, os.getuid(), os.getgid())
            os.fchmod(fd, stat.S_IRUSR | stat.S_IWUSR)
            with os.fdopen(fd, "w", encoding="utf-8") as handle:
                json.dump(result, handle, separators=(",", ":"))
                handle.write("\n")
            os.replace(temporary, PORTFOLIO_CACHE)
        finally:
            try:
                os.unlink(temporary)
            except FileNotFoundError:
                pass
        return result


@mcp.tool()
def get_okx_account_context() -> str:
    """Read current account equity and active perpetual positions for private analysis only.

    Requires an OKX API key with Read permission stored in an owner-only file.
    This tool has no order, transfer, or withdrawal operation.
    """
    context = {
        "as_of_utc": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "equity": {
            "portfolio": _portfolio_valuation(),
            "trading_account": _balance_context(),
        },
        "open_swap_positions": _positions_context(),
        "privacy": "The user authorized showing account-wide total equity including Funding, Trading, and Earn, plus nominal per-trade risk in the configured private Telegram chat. Paper capital is Funding plus Trading only; exclude Earn from paper sizing. Funding and Trading may be virtually reallocated in simulation only; this does not transfer real assets or make locked funds available. Use that paper-capital sum for 0.5% per-signal risk and 1% aggregate open-risk ceiling. Do not copy token-level asset breakdowns, live position sizes, PnL, or liquidation prices into Telegram.",
    }
    return json.dumps(context, ensure_ascii=False)


if __name__ == "__main__":
    mcp.run(transport="stdio")
