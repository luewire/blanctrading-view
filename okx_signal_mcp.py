#!/usr/bin/env python3
"""Read-only OKX market scanner for Antigravity signal reports."""

from __future__ import annotations

import json
import math
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from decimal import Decimal, InvalidOperation, ROUND_FLOOR
from zoneinfo import ZoneInfo

from mcp.server.fastmcp import FastMCP
from okx_transport import urlopen as okx_urlopen


API_BASE = "https://openapi.okx.com"
PINNED = {
    "ANTHROPIC": "ANTUSDT Perp (Anthropic)",
    "XAU": "XAUUSDT Perp (Gold)",
    "XAG": "XAGUSDT Perp (Silver)",
}
TIMEFRAMES = ("15m", "1H", "4H")
BAR_LIMIT = 100
REQUEST_INTERVAL = 0.11
STABLE_BASES = {"USDT", "USDC", "USDE", "DAI", "TUSD", "FDUSD", "USDD", "PYUSD"}
MAX_RISK_FRACTION = Decimal("0.005")
PRICE_RISK_FRACTION = Decimal("0.8")
MAX_SIGNAL_LEVERAGE = Decimal("20")

mcp = FastMCP("okx-market-signal")
_last_request_at = 0.0


def _number(value: object) -> float | None:
    try:
        result = float(value)
    except (TypeError, ValueError):
        return None
    return result if math.isfinite(result) else None


def _decimal(value: object, label: str) -> Decimal:
    try:
        result = Decimal(str(value))
    except (InvalidOperation, TypeError, ValueError):
        raise ValueError(f"{label} must be a valid number.") from None
    if not result.is_finite():
        raise ValueError(f"{label} must be a finite number.")
    return result


def _floor_to_step(value: Decimal, step: Decimal) -> Decimal:
    if step <= 0:
        raise ValueError("OKX returned an invalid order size step.")
    return (value / step).to_integral_value(rounding=ROUND_FLOOR) * step


@mcp.tool()
def calculate_okx_signal_size(
    inst_id: str,
    side: str,
    entry_price: float,
    stop_price: float,
    equity_usd: float,
    available_equity_usd: float,
) -> str:
    """Calculate read-only maximum spot units or linear USDT swap contracts for the 0.5% risk cap.

    Paper futures sizing is restricted to linear USDT swaps at no more than 20x
    notional-to-available-Trading-equity. This never submits an order.
    Twenty percent of the risk cap is withheld as a reserve; this estimates stop-price loss only and
    excludes unknown account-specific fees, funding, and gap/slippage risk. It never submits orders.
    """
    if not isinstance(inst_id, str) or not inst_id or len(inst_id) > 48:
        raise ValueError("Use the exact OKX instrument ID returned by the market scanner.")
    side = side.strip().lower() if isinstance(side, str) else ""
    if side not in {"long", "short"}:
        raise ValueError("side must be long or short.")
    entry = _decimal(entry_price, "entry_price")
    stop = _decimal(stop_price, "stop_price")
    equity = _decimal(equity_usd, "equity_usd")
    available = _decimal(available_equity_usd, "available_equity_usd")
    if entry <= 0 or stop <= 0 or equity <= 0 or available <= 0:
        raise ValueError("Entry, stop, equity, and available equity must all be above zero.")
    if (side == "long" and stop >= entry) or (side == "short" and stop <= entry):
        raise ValueError("Stop price must be below entry for long and above entry for short.")

    is_swap = inst_id.endswith("-USDT-SWAP")
    is_spot = inst_id.endswith("-USDT") and not is_swap
    if not (is_swap or is_spot):
        raise ValueError("Only USDT spot and linear USDT perpetual instruments are supported.")
    if is_spot and side != "long":
        raise ValueError("Spot signal sizing only supports long positions.")

    inst_type = "SWAP" if is_swap else "SPOT"
    rows = _api_get("/api/v5/public/instruments", {"instType": inst_type, "instId": inst_id})
    instrument = next((row for row in rows if row.get("instId") == inst_id), None)
    if not instrument or instrument.get("state") != "live":
        return json.dumps({"eligible": False, "reason": "Instrument metadata is missing or instrument is not live."})

    lot_size = _decimal(instrument.get("lotSz"), "OKX lot size")
    min_size = _decimal(instrument.get("minSz"), "OKX minimum size")
    if lot_size <= 0 or min_size <= 0:
        return json.dumps({"eligible": False, "reason": "OKX size increments are unavailable."})

    loss_per_unit = abs(entry - stop)
    if is_swap:
        base_ccy = inst_id.split("-", 1)[0]
        if instrument.get("ctType") != "linear" or instrument.get("settleCcy") != "USDT":
            return json.dumps({"eligible": False, "reason": "Only linear USDT-settled swaps can pass this risk check."})
        if instrument.get("ctValCcy") != base_ccy:
            return json.dumps({"eligible": False, "reason": "Contract value currency is not the instrument base currency; sizing was blocked."})
        contract_value = _decimal(instrument.get("ctVal"), "OKX contract value")
        contract_multiplier = _decimal(instrument.get("ctMult") or "1", "OKX contract multiplier")
        if contract_value <= 0 or contract_multiplier <= 0:
            return json.dumps({"eligible": False, "reason": "OKX contract value metadata is invalid."})
        loss_per_unit *= contract_value * contract_multiplier
        notional_per_unit = contract_value * contract_multiplier * entry
        max_notional = available * MAX_SIGNAL_LEVERAGE
        unit_label = "contracts"
        sizing_leverage = MAX_SIGNAL_LEVERAGE
    else:
        if instrument.get("quoteCcy") != "USDT":
            return json.dumps({"eligible": False, "reason": "Only USDT-quoted spot instruments can pass this risk check."})
        notional_per_unit = entry
        max_notional = available
        unit_label = str(instrument.get("baseCcy") or "base units")
        sizing_leverage = Decimal("1")

    if loss_per_unit <= 0 or notional_per_unit <= 0:
        return json.dumps({"eligible": False, "reason": "Risk per unit could not be calculated."})
    risk_cap = equity * MAX_RISK_FRACTION
    price_loss_budget = risk_cap * PRICE_RISK_FRACTION
    by_risk = _floor_to_step(price_loss_budget / loss_per_unit, lot_size)
    by_available_margin = _floor_to_step(max_notional / notional_per_unit, lot_size)
    size = min(by_risk, by_available_margin)
    if size < min_size:
        return json.dumps({
            "eligible": False,
            "reason": "OKX minimum order size would exceed the allowed planned stop-loss risk or available margin.",
            "risk_cap_usd": float(risk_cap),
            "planned_price_loss_budget_usd": float(price_loss_budget),
            "minimum_size": str(min_size),
        }, ensure_ascii=False)

    notional = size * notional_per_unit
    estimated_stop_loss = size * loss_per_unit
    return json.dumps({
        "eligible": True,
        "instrument": inst_id,
        "side": side.upper(),
        "maximum_size": str(size),
        "size_unit": unit_label,
        "estimated_notional_usd": float(notional),
        "maximum_account_risk_usd": float(risk_cap),
        "planned_price_loss_at_stop_usd": float(estimated_stop_loss),
        "risk_reserve_usd": float(risk_cap - estimated_stop_loss),
        "estimated_initial_margin_usd_at_cap": float(notional / sizing_leverage) if is_swap else float(notional),
        "maximum_recommended_leverage": float(sizing_leverage),
        "risk_basis": "80% of 0.5% equity cap for price loss; reserve remains for costs and execution slippage.",
        "limitations": "Estimate only; account-specific fees, funding, mark-price liquidation, and price gaps are not included. No order was sent.",
    }, ensure_ascii=False)


def _api_get(path: str, params: dict[str, str]) -> list[dict | list]:
    global _last_request_at
    wait = REQUEST_INTERVAL - (time.monotonic() - _last_request_at)
    if wait > 0:
        time.sleep(wait)
    query = urllib.parse.urlencode(params)
    request = urllib.request.Request(
        f"{API_BASE}{path}?{query}",
        headers={"Accept": "application/json", "User-Agent": "VibeTradingMarketScanner/1.0"},
    )
    last_error: Exception | None = None
    for attempt in range(3):
        try:
            with okx_urlopen(request, timeout=12) as response:
                payload = json.loads(response.read())
            _last_request_at = time.monotonic()
            if not isinstance(payload, dict) or payload.get("code") != "0":
                code = payload.get("code", "unknown") if isinstance(payload, dict) else "invalid"
                raise RuntimeError(
                    f"OKX returned market-data code {code} for {path}."
                )
            data = payload.get("data")
            if not isinstance(data, list):
                raise RuntimeError("OKX returned an unexpected market-data format.")
            # OKX returns market metadata as objects but candle bars as arrays.
            return [row for row in data if isinstance(row, (dict, list))]
        except urllib.error.HTTPError as exc:
            raise RuntimeError(
                f"OKX market-data request failed with HTTP {exc.code} "
                f"for {path}."
            ) from None
        except (OSError, json.JSONDecodeError, TimeoutError) as exc:
            last_error = exc
            if attempt < 2:
                time.sleep(0.5 * (attempt + 1))
    error_detail = str(last_error)[:180] if last_error else "unknown error"
    raise RuntimeError(
        f"Could not read public OKX market data from {path} "
        f"after 3 attempts ({error_detail}); check network or OKX availability."
    ) from last_error


def _ema(values: list[float], period: int) -> float | None:
    if len(values) < period:
        return None
    alpha = 2 / (period + 1)
    current = sum(values[:period]) / period
    for value in values[period:]:
        current = alpha * value + (1 - alpha) * current
    return current


def _rsi(values: list[float], period: int = 14) -> float | None:
    if len(values) <= period:
        return None
    changes = [values[i] - values[i - 1] for i in range(1, len(values))]
    gains = [max(change, 0.0) for change in changes]
    losses = [max(-change, 0.0) for change in changes]
    avg_gain = sum(gains[:period]) / period
    avg_loss = sum(losses[:period]) / period
    for gain, loss in zip(gains[period:], losses[period:]):
        avg_gain = (avg_gain * (period - 1) + gain) / period
        avg_loss = (avg_loss * (period - 1) + loss) / period
    if avg_loss == 0:
        return 100.0 if avg_gain else 50.0
    return 100 - (100 / (1 + avg_gain / avg_loss))


def _format_number(value: float | None, digits: int = 6) -> str:
    if value is None:
        return "n/a"
    rendered = f"{value:.{digits}f}"
    return rendered.rstrip("0").rstrip(".") if "." in rendered else rendered


def _change_pct(last: float | None, open_24h: float | None) -> float | None:
    if last is None or open_24h is None or open_24h <= 0:
        return None
    return ((last / open_24h) - 1) * 100


def _candle_summary(inst_id: str, bar: str) -> dict | None:
    rows = _api_get(
        "/api/v5/market/candles",
        {"instId": inst_id, "bar": bar, "limit": str(BAR_LIMIT)},
    )
    candles = []
    for row in rows:
        if len(row) < 9 or str(row[8]) != "1":
            continue
        ts, open_, high, low, close, volume, quote_volume = (
            _number(row[0]), _number(row[1]), _number(row[2]), _number(row[3]),
            _number(row[4]), _number(row[5]), _number(row[7]),
        )
        if None in (ts, open_, high, low, close, volume):
            continue
        candles.append({"ts": int(ts), "open": open_, "high": high, "low": low,
                        "close": close, "volume": volume, "quote_volume": quote_volume})
    candles.sort(key=lambda candle: candle["ts"])
    if len(candles) < 30:
        return {"insufficient_bars": len(candles)}

    closes = [candle["close"] for candle in candles]
    recent = candles[-50:]
    high = max(candle["high"] for candle in recent)
    low = min(candle["low"] for candle in recent)
    span = high - low
    avg_volume = sum(candle["volume"] for candle in candles[-21:-1]) / min(20, len(candles) - 1)
    last = candles[-1]
    prior_close = closes[-2]
    return {
        "bar": bar,
        "as_of_utc": datetime.fromtimestamp(last["ts"] / 1000, timezone.utc).isoformat(),
        "close": last["close"],
        "change_pct": ((last["close"] / prior_close) - 1) * 100 if prior_close else None,
        "ema20": _ema(closes, 20),
        "ema50": _ema(closes, 50),
        "rsi14": _rsi(closes),
        "swing_high_50": high,
        "swing_low_50": low,
        "fib_retrace_from_high": {
            "0.382": high - span * 0.382,
            "0.5": high - span * 0.5,
            "0.618": high - span * 0.618,
        },
        "fib_retrace_from_low": {
            "0.382": low + span * 0.382,
            "0.5": low + span * 0.5,
            "0.618": low + span * 0.618,
        },
        "volume_vs_20bar_avg": last["volume"] / avg_volume if avg_volume else None,
        "completed_bars": len(candles),
    }


def _turnover_usdt(inst_type: str, ticker: dict) -> float:
    volume = _number(ticker.get("volCcy24h")) or 0.0
    if inst_type == "SPOT":
        # OKX reports spot volCcy24h in quote currency.
        return volume
    # OKX reports derivatives volCcy24h in base currency.
    return volume * (_number(ticker.get("last")) or 0.0)


def _select_instruments(top_per_market: int) -> list[dict]:
    selections: list[dict] = []
    ticker_sets: dict[str, dict[str, dict]] = {}
    mark_price_sets: dict[str, dict[str, dict]] = {}
    instrument_sets: dict[str, list[dict]] = {}
    for inst_type in ("SPOT", "SWAP"):
        instruments = _api_get("/api/v5/public/instruments", {"instType": inst_type})
        instrument_sets[inst_type] = instruments
        tickers = _api_get("/api/v5/market/tickers", {"instType": inst_type})
        ticker_map = {item.get("instId"): item for item in tickers if item.get("instId")}
        ticker_sets[inst_type] = ticker_map
        mark_map: dict[str, dict] = {}
        if inst_type == "SWAP":
            try:
                marks = _api_get("/api/v5/public/mark-price", {"instType": "SWAP"})
                mark_map = {item.get("instId"): item for item in marks if item.get("instId")}
            except RuntimeError:
                mark_map = {}
        mark_price_sets[inst_type] = mark_map
        eligible = []
        for instrument in instruments:
            inst_id = str(instrument.get("instId", ""))
            if instrument.get("state") != "live" or inst_id not in ticker_map:
                continue
            if inst_type == "SPOT":
                base = str(instrument.get("baseCcy", ""))
                if instrument.get("quoteCcy") != "USDT" or base in STABLE_BASES:
                    continue
                label = inst_id.replace("-USDT", "/USDT Spot")
            else:
                if not inst_id.endswith("-USDT-SWAP"):
                    continue
                label = inst_id.removesuffix("-USDT-SWAP") + "USDT Perp"
            ticker = ticker_map[inst_id]
            last = _number(ticker.get("last"))
            bid = _number(ticker.get("bidPx"))
            ask = _number(ticker.get("askPx"))
            if last is None or last <= 0:
                continue
            turnover = _turnover_usdt(inst_type, ticker)
            mid = ((bid + ask) / 2) if bid and ask else None
            spread_pct = ((ask - bid) / mid * 100) if mid and ask >= bid else None
            eligible.append({
                "inst_id": inst_id,
                "inst_type": inst_type,
                "label": label,
                "category": str(instrument.get("instCategory", "")),
                "last": last,
                "change_24h_pct": _change_pct(last, _number(ticker.get("open24h"))),
                "turnover_24h_usdt": turnover,
                "spread_pct": spread_pct,
                "ticker_ts": ticker.get("ts", ""),
                "mark_price": _number(mark_price_sets[inst_type].get(inst_id, {}).get("markPx")),
                "mark_price_ts": mark_price_sets[inst_type].get(inst_id, {}).get("ts", ""),
            })
        eligible.sort(key=lambda item: item["turnover_24h_usdt"], reverse=True)
        selections.extend(eligible[:top_per_market])

    swap_instruments = instrument_sets["SWAP"]
    for base, label in PINNED.items():
        match = next((item for item in swap_instruments
                      if item.get("state") == "live"
                      and str(item.get("instId", "")).startswith(base + "-")
                      and str(item.get("instId", "")).endswith("-USDT-SWAP")), None)
        if not match:
            selections.append({"inst_id": f"{base}-USDT-SWAP", "inst_type": "SWAP",
                               "label": label, "unavailable": True})
            continue
        inst_id = str(match["instId"])
        ticker = ticker_sets["SWAP"].get(inst_id)
        if not ticker:
            selections.append({"inst_id": inst_id, "inst_type": "SWAP", "label": label,
                               "unavailable": True})
            continue
        last = _number(ticker.get("last")) or 0.0
        bid = _number(ticker.get("bidPx"))
        ask = _number(ticker.get("askPx"))
        mid = ((bid + ask) / 2) if bid and ask else None
        selected = {
            "inst_id": inst_id, "inst_type": "SWAP", "label": label,
            "category": str(match.get("instCategory", "")), "last": last,
            "change_24h_pct": _change_pct(last, _number(ticker.get("open24h"))),
            "turnover_24h_usdt": _turnover_usdt("SWAP", ticker),
            "spread_pct": ((ask - bid) / mid * 100) if mid and ask >= bid else None,
            "ticker_ts": ticker.get("ts", ""),
            "mark_price": _number(mark_price_sets["SWAP"].get(inst_id, {}).get("markPx")),
            "mark_price_ts": mark_price_sets["SWAP"].get(inst_id, {}).get("ts", ""),
        }
        selections = [item for item in selections if item["inst_id"] != inst_id]
        selections.append(selected)

    return selections


def _funding_and_oi(inst_id: str) -> dict:
    result = {"funding_rate": None, "open_interest": None}
    try:
        data = _api_get("/api/v5/public/funding-rate", {"instId": inst_id})
        if data:
            result["funding_rate"] = _number(data[0].get("fundingRate"))
    except RuntimeError:
        pass
    try:
        data = _api_get("/api/v5/public/open-interest", {"instType": "SWAP", "instId": inst_id})
        if data:
            result["open_interest"] = {
                "contracts": _number(data[0].get("oi")),
                "base_currency": _number(data[0].get("oiCcy")),
            }
    except RuntimeError:
        pass
    return result


def _render_candidate(item: dict) -> list[str]:
    lines = [
        f"{item['label']} | {item['inst_type']} | OKX ID: {item['inst_id']}",
        f"  Last: {_format_number(item.get('last'))} | 24h: {_format_number(item.get('change_24h_pct'), 2)}%"
        f" | 24h turnover≈{_format_number(item.get('turnover_24h_usdt'), 0)} USDT"
        f" | spread: {_format_number(item.get('spread_pct'), 3)}%",
    ]
    if item.get("inst_type") == "SWAP":
        lines.append(
            f"  Mark price: {_format_number(item.get('mark_price'))}"
            f" | mark timestamp UTC(ms): {item.get('mark_price_ts') or 'unavailable'}"
        )
    if item.get("unavailable"):
        return [f"{item['label']} | unavailable: instrument is not live or ticker data is missing."]
    for timeframe, summary in item.get("timeframes", {}).items():
        if summary is None:
            lines.append(f"  {timeframe}: insufficient completed candle data")
            continue
        if "error" in summary:
            lines.append(f"  {timeframe}: DATA ERROR — {summary['error']}")
            continue
        if "insufficient_bars" in summary:
            lines.append(
                f"  {timeframe}: insufficient completed candle data "
                f"({summary['insufficient_bars']} bars; need 30)."
            )
            continue
        lines.append(
            f"  {timeframe}: as-of {summary['as_of_utc']} close={_format_number(summary['close'])}"
            f" change={_format_number(summary['change_pct'], 3)}%"
            f" EMA20={_format_number(summary['ema20'])} EMA50={_format_number(summary['ema50'])}"
            f" RSI14={_format_number(summary['rsi14'], 2)}"
            f" swing50=[{_format_number(summary['swing_low_50'])}, {_format_number(summary['swing_high_50'])}]"
            f" volume/20bar={_format_number(summary['volume_vs_20bar_avg'], 2)}x"
        )
        lines.append(
            f"    Fib retrace from high 38.2/50/61.8={_format_number(summary['fib_retrace_from_high']['0.382'])}/"
            f"{_format_number(summary['fib_retrace_from_high']['0.5'])}/"
            f"{_format_number(summary['fib_retrace_from_high']['0.618'])}; from low="
            f"{_format_number(summary['fib_retrace_from_low']['0.382'])}/"
            f"{_format_number(summary['fib_retrace_from_low']['0.5'])}/"
            f"{_format_number(summary['fib_retrace_from_low']['0.618'])}"
        )
    if item.get("derivatives_context"):
        context = item["derivatives_context"]
        funding = context.get("funding_rate")
        oi = context.get("open_interest") or {}
        lines.append(
            f"  Perp context: funding_rate_raw={_format_number(funding, 8)}"
            f" open_interest={_format_number(oi.get('contracts'), 2)} contracts"
        )
    return lines


@mcp.tool()
def scan_okx_market(top_per_market: int = 10) -> str:
    """Read public OKX data for liquid USDT spot/perps and pinned XAG, XAU, Anthropic perps.

    This tool is read-only: it does not access accounts, create orders, or use credentials.
    It returns market facts and indicator levels for an AI to assess; it does not make trades.
    """
    if isinstance(top_per_market, bool) or not isinstance(top_per_market, int):
        raise ValueError("top_per_market must be an integer from 1 to 10.")
    if top_per_market < 1 or top_per_market > 10:
        raise ValueError("top_per_market must be an integer from 1 to 10.")
    items = _select_instruments(top_per_market)
    for item in items:
        if item.get("unavailable"):
            continue
        item["timeframes"] = {}
        for timeframe in TIMEFRAMES:
            try:
                item["timeframes"][timeframe] = _candle_summary(item["inst_id"], timeframe)
            except RuntimeError as exc:
                item["timeframes"][timeframe] = {"error": str(exc)}
        if item["inst_type"] == "SWAP":
            item["derivatives_context"] = _funding_and_oi(item["inst_id"])

    lines = [
        "OKX PUBLIC MARKET SCAN — DATA ONLY, NO ACCOUNT OR ORDER ACCESS",
        f"Scan time (Asia/Jakarta): {datetime.now(timezone.utc).astimezone(ZoneInfo('Asia/Jakarta')).isoformat()}",
        f"Universe: top {top_per_market} active USDT spot + top {top_per_market} active USDT swaps by 24h turnover,",
        "plus XAGUSDT Perp (Silver), XAUUSDT Perp (Gold), and ANTUSDT Perp (Anthropic) when live.",
        f"Candidates returned: {len(items)}. Candles include completed bars only; current partial bars are excluded.",
        "Indicator values and Fibonacci levels are descriptive measurements, not standalone trade instructions.",
        "A DATA ERROR means analysis for that timeframe is unavailable; never describe it as a completed NO TRADE analysis.",
        "",
    ]
    for item in items:
        lines.extend(_render_candidate(item))
    return "\n".join(lines)


if __name__ == "__main__":
    mcp.run(transport="stdio")
