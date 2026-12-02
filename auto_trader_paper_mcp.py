#!/usr/bin/env python3
"""Paper-only OKX trade simulator. Contains no order, transfer, or withdrawal calls."""

from __future__ import annotations

import fcntl
import json
import os
import sqlite3
import uuid
from datetime import datetime, timedelta, timezone
from decimal import Decimal, InvalidOperation
from pathlib import Path
from zoneinfo import ZoneInfo

from mcp.server.fastmcp import FastMCP
from okx_account_mcp import get_okx_account_context
from okx_signal_mcp import _api_get, calculate_okx_signal_size
from paper_risk import estimate_isolated_liquidation_price, stop_precedes_liquidation


MAX_RISK_FRACTION = Decimal("0.005")
DAILY_STOP_FRACTION = Decimal("0.01")
PAPER_MAX_LEVERAGE = Decimal("20")
MAX_AGGREGATE_OPEN_RISK_FRACTION = Decimal("0.01")
LIQUIDATION_STOP_BUFFER = Decimal("0.01")
PENDING_LIFETIME = timedelta(hours=6)
JAKARTA = ZoneInfo("Asia/Jakarta")
DATA_DIR = Path.home() / ".vibe-trading" / "auto-trader-paper"
DATABASE = DATA_DIR / "paper.sqlite3"
LOCKFILE = DATA_DIR / "paper.lock"
mcp = FastMCP("okx-auto-trader-paper")
os.umask(0o077)


def _decimal(value: object, label: str) -> Decimal:
    try:
        number = Decimal(str(value))
    except (InvalidOperation, TypeError, ValueError):
        raise ValueError(f"{label} must be a valid number.") from None
    if not number.is_finite():
        raise ValueError(f"{label} must be finite.")
    return number


def _now() -> datetime:
    return datetime.now(timezone.utc)


def _db() -> sqlite3.Connection:
    DATA_DIR.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(DATA_DIR, 0o700)
    connection = sqlite3.connect(DATABASE, timeout=5, isolation_level=None)
    os.chmod(DATABASE, 0o600)
    connection.row_factory = sqlite3.Row
    connection.execute("PRAGMA journal_mode=WAL")
    connection.execute("""CREATE TABLE IF NOT EXISTS paper_trades (
        id TEXT PRIMARY KEY, inst_id TEXT NOT NULL, market_type TEXT NOT NULL,
        side TEXT NOT NULL, entry_low TEXT NOT NULL, entry_high TEXT NOT NULL,
        stop_price TEXT NOT NULL, target_price TEXT NOT NULL, size TEXT NOT NULL,
        unit_multiplier TEXT NOT NULL, notional_usd TEXT NOT NULL, risk_cap_usd TEXT NOT NULL,
        status TEXT NOT NULL, mark_at_stage TEXT NOT NULL, entry_price TEXT,
        last_price TEXT, day_mark TEXT, day_mark_date TEXT, opened_at TEXT,
        closed_at TEXT, exit_price TEXT, pnl_usd TEXT, daily_pnl_usd TEXT,
        expires_at TEXT NOT NULL, reason TEXT, simulated_leverage TEXT,
        liquidation_price TEXT
    )""")
    columns = {row[1] for row in connection.execute("PRAGMA table_info(paper_trades)")}
    if "simulated_leverage" not in columns:
        connection.execute("ALTER TABLE paper_trades ADD COLUMN simulated_leverage TEXT")
    if "liquidation_price" not in columns:
        connection.execute("ALTER TABLE paper_trades ADD COLUMN liquidation_price TEXT")
    connection.execute("""CREATE TABLE IF NOT EXISTS paper_daily (
        local_date TEXT PRIMARY KEY, equity_usd TEXT NOT NULL, realized_pnl_usd TEXT NOT NULL
    )""")
    return connection


def _lock_context():
    DATA_DIR.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(DATA_DIR, 0o700)
    lock = LOCKFILE.open("a+")
    os.chmod(LOCKFILE, 0o600)
    return lock


def _json(value: object) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def _guard_row(db: sqlite3.Connection, equity: Decimal) -> sqlite3.Row:
    day = _now().astimezone(JAKARTA).date().isoformat()
    db.execute(
        "INSERT OR IGNORE INTO paper_daily(local_date,equity_usd,realized_pnl_usd) VALUES(?,?,?)",
        (day, str(equity), "0"),
    )
    return db.execute("SELECT * FROM paper_daily WHERE local_date=?", (day,)).fetchone()


def _daily_pnl(db: sqlite3.Connection, day_row: sqlite3.Row) -> Decimal:
    pnl = Decimal(day_row["realized_pnl_usd"])
    day = day_row["local_date"]
    for trade in db.execute("SELECT * FROM paper_trades WHERE status='OPEN'"):
        if trade["day_mark_date"] == day:
            direction = Decimal("1") if trade["side"] == "LONG" else Decimal("-1")
            pnl += (
                Decimal(trade["size"]) * Decimal(trade["unit_multiplier"]) * direction
                * (Decimal(trade["last_price"]) - Decimal(trade["day_mark"]))
            )
    return pnl


def _reserved_open_risk(db: sqlite3.Connection) -> Decimal:
    """Conservatively sum remaining stop risk across pending and open paper positions."""
    total = Decimal("0")
    rows = db.execute("SELECT * FROM paper_trades WHERE status IN ('PENDING','OPEN')")
    for trade in rows:
        stop = Decimal(trade["stop_price"])
        if trade["status"] == "PENDING":
            # Reserve against the entry-zone edge that is furthest from the stop.
            reference = Decimal(trade["entry_high"] if trade["side"] == "LONG" else trade["entry_low"])
        else:
            reference = Decimal(trade["entry_price"] or trade["last_price"])
        distance = abs(reference - stop)
        total += Decimal(trade["size"]) * Decimal(trade["unit_multiplier"]) * distance
    return total


def _reserved_margin(db: sqlite3.Connection) -> Decimal:
    """Virtual capital tied up by existing paper positions and orders."""
    total = Decimal("0")
    rows = db.execute("SELECT notional_usd,simulated_leverage FROM paper_trades WHERE status IN ('PENDING','OPEN')")
    for trade in rows:
        leverage = Decimal(trade["simulated_leverage"] or "1")
        total += Decimal(trade["notional_usd"]) / leverage
    return total


def _candidate_size(
    inst_id: str, side: str, entry: Decimal, stop: Decimal,
    equity: Decimal, available: Decimal,
) -> dict:
    raw = calculate_okx_signal_size(
        inst_id=inst_id, side=side.lower(), entry_price=float(entry), stop_price=float(stop),
        equity_usd=float(equity), available_equity_usd=float(available),
    )
    result = json.loads(raw)
    if not result.get("eligible"):
        raise ValueError("Sizing ditolak: " + str(result.get("reason", "risiko tidak lolos")))
    return result


def _account_equity() -> tuple[Decimal, Decimal, Decimal]:
    """Use Funding+Trading as paper capital; exclude Earn and never invent balances."""
    context = json.loads(get_okx_account_context())
    portfolio = context["equity"]["portfolio"]
    funding = _decimal(portfolio["funding_equity_usd"], "Funding equity")
    trading = _decimal(portfolio["trading_equity_usd"], "Trading equity")
    earn = _decimal(portfolio["earn_equity_usd"], "Earn equity")
    equity = funding + trading
    available = _decimal(context["equity"]["trading_account"]["available_equity_usd"], "available Trading equity")
    return equity, available, earn


def _perp_liquidation_price(inst_id: str, side: str, entry: Decimal, size: Decimal) -> Decimal:
    """Estimate isolated liquidation using the instrument's public OKX tier MMR."""
    inst_family = inst_id.removesuffix("-SWAP")
    rows = _api_get("/api/v5/public/position-tiers", {
        "instType": "SWAP", "uly": inst_family, "tdMode": "isolated",
    })
    for tier in rows:
        minimum = _decimal(tier.get("minSz"), "OKX tier minimum size")
        maximum = _decimal(tier.get("maxSz"), "OKX tier maximum size")
        if minimum <= size <= maximum:
            max_leverage = _decimal(tier.get("maxLever"), "OKX tier maximum leverage")
            if max_leverage < PAPER_MAX_LEVERAGE:
                raise ValueError("Paper signal rejected: this OKX position tier does not allow the 20x paper cap.")
            mmr = _decimal(tier.get("mmr"), "OKX maintenance margin rate")
            return estimate_isolated_liquidation_price(entry, side, PAPER_MAX_LEVERAGE, mmr)
    raise ValueError("Paper signal rejected: OKX isolated position tier/MMR was unavailable for this size.")


def _fresh_price(inst_id: str) -> Decimal:
    if inst_id.endswith("-USDT-SWAP"):
        rows = _api_get("/api/v5/public/mark-price", {"instType": "SWAP", "instId": inst_id})
        row = next((item for item in rows if item.get("instId") == inst_id), None)
        field, ts_field = "markPx", "ts"
    else:
        rows = _api_get("/api/v5/market/ticker", {"instId": inst_id})
        row = next((item for item in rows if item.get("instId") == inst_id), None)
        field, ts_field = "last", "ts"
    if not row or not row.get(field) or not row.get(ts_field):
        raise ValueError("OKX tidak mengembalikan harga dan waktu terbaru untuk instrumen ini.")
    timestamp_ms = int(row[ts_field])
    age_ms = int(_now().timestamp() * 1000) - timestamp_ms
    if age_ms < -5000 or age_ms > 30_000:
        raise ValueError("Harga OKX basi atau timestamp tidak valid; simulasi ditahan.")
    return _decimal(row[field], "OKX mark/last price")


@mcp.tool()
def stage_paper_signal(
    inst_id: str,
    market_type: str,
    side: str,
    entry_low: float,
    entry_high: float,
    stop_price: float,
    target_price: float,
    trigger_confirmed: bool,
    reason: str,
) -> str:
    """Stage one paper-only signal. It never submits an OKX order.

    Call only after complete 4H/1H/15m analysis and a confirmed trigger. Entry must
    still be within reach; the paper entry remains pending for at most six hours.
    """
    inst_id = inst_id.strip().upper()
    market_type = market_type.strip().upper()
    side = side.strip().upper()
    if market_type not in {"SPOT", "PERP"} or side not in {"LONG", "SHORT"}:
        raise ValueError("market_type must be SPOT or PERP and side LONG or SHORT.")
    if market_type == "SPOT" and side != "LONG":
        raise ValueError("Paper spot signals support LONG only.")
    if market_type == "SPOT" and not inst_id.endswith("-USDT"):
        raise ValueError("Use an exact USDT spot instrument ID.")
    if market_type == "PERP" and not inst_id.endswith("-USDT-SWAP"):
        raise ValueError("Use an exact linear USDT swap instrument ID.")
    if not trigger_confirmed:
        raise ValueError("No paper trade staged: the 15m trigger is not confirmed.")
    low, high = _decimal(entry_low, "entry_low"), _decimal(entry_high, "entry_high")
    stop, target = _decimal(stop_price, "stop_price"), _decimal(target_price, "target_price")
    equity, _actual_available, _excluded_earn = _account_equity()
    # Paper-only virtual reallocation: eligible Funding+Trading equity is treated as
    # deployable across buckets. Earn is excluded; no exchange transfer is requested.
    virtual_available = equity
    mark = _fresh_price(inst_id)
    if min(low, high, stop, target, equity, virtual_available, mark) <= 0 or low > high:
        raise ValueError("Prices and total portfolio equity must be positive; entry zone must be ordered.")
    entry = (low + high) / 2
    if side == "LONG" and not (stop < low <= high < target):
        raise ValueError("LONG requires stop below entry zone and target above it.")
    if side == "SHORT" and not (target < low <= high < stop):
        raise ValueError("SHORT requires target below entry zone and stop above it.")
    risk_distance = abs(entry - stop)
    reward_distance = abs(target - entry)
    if reward_distance / risk_distance < Decimal("1.5"):
        raise ValueError("Paper signal rejected: TP1 reward/risk is below 1:1.5.")

    sizing = _candidate_size(inst_id, side, entry, stop, equity, virtual_available)
    size = _decimal(sizing["maximum_size"], "maximum_size")
    notional = _decimal(sizing["estimated_notional_usd"], "estimated_notional_usd")
    zone_notional = notional * high / entry
    risk_cap = equity * MAX_RISK_FRACTION
    planned_loss = _decimal(sizing["planned_price_loss_at_stop_usd"], "planned_price_loss_at_stop_usd")
    unit_multiplier = planned_loss / (size * risk_distance)
    worst_entry = high if side == "LONG" else low
    worst_stop_loss = size * unit_multiplier * abs(worst_entry - stop)
    if planned_loss > risk_cap * Decimal("0.8") or size <= 0:
        raise ValueError("Paper signal rejected: planned loss exceeds the 0.5% risk policy.")
    if worst_stop_loss > risk_cap * Decimal("0.8"):
        raise ValueError("Paper signal rejected: worst-case entry-zone stop loss exceeds 0.4% equity reserve policy.")
    simulated_leverage = PAPER_MAX_LEVERAGE if market_type == "PERP" else Decimal("1")
    liquidation_price = None
    if market_type == "PERP":
        if zone_notional > virtual_available * PAPER_MAX_LEVERAGE:
            raise ValueError("Paper signal rejected: notional exceeds the 20x isolated cap on virtual portfolio equity.")
        liquidation_price = _perp_liquidation_price(inst_id, side, worst_entry, size)
        if not stop_precedes_liquidation(
            side, stop, liquidation_price, worst_entry, LIQUIDATION_STOP_BUFFER,
        ):
            raise ValueError("Paper signal rejected: stop is not at least 1% of entry ahead of the estimated liquidation price.")

    now = _now()
    signal_id = str(uuid.uuid4())
    with _lock_context() as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        db = _db()
        try:
            db.execute("BEGIN IMMEDIATE")
            daily = _guard_row(db, equity)
            daily_pnl = _daily_pnl(db, daily)
            daily_limit = Decimal(daily["equity_usd"]) * DAILY_STOP_FRACTION
            if daily_pnl <= -daily_limit:
                raise ValueError("Paper daily stop reached; no new signal staged.")
            if db.execute(
                "SELECT 1 FROM paper_trades WHERE inst_id=? AND status IN ('PENDING','OPEN') LIMIT 1",
                (inst_id,),
            ).fetchone():
                raise ValueError("This instrument already has a pending/open paper trade.")
            open_risk = _reserved_open_risk(db)
            max_open_risk = min(
                equity * MAX_AGGREGATE_OPEN_RISK_FRACTION,
                max(Decimal("0"), daily_limit + min(daily_pnl, Decimal("0"))),
            )
            if open_risk + worst_stop_loss > max_open_risk:
                raise ValueError(
                    "Paper signal rejected: combined stop risk across open/pending positions would exceed the 1% portfolio risk budget."
                )
            reserved_margin = _reserved_margin(db)
            new_margin = zone_notional / simulated_leverage
            if reserved_margin + new_margin > virtual_available:
                raise ValueError(
                    "Paper signal rejected: combined virtual margin for open/pending positions exceeds total account equity."
                )
            db.execute("""INSERT INTO paper_trades(
                id,inst_id,market_type,side,entry_low,entry_high,stop_price,target_price,
                size,unit_multiplier,notional_usd,risk_cap_usd,status,mark_at_stage,
                last_price,expires_at,reason,simulated_leverage,liquidation_price
            ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)""", (
                signal_id, inst_id, market_type, side, str(low), str(high), str(stop), str(target),
                str(size), str(unit_multiplier), str(zone_notional), str(risk_cap), "PENDING",
                str(mark), str(mark), (now + PENDING_LIFETIME).isoformat(), str(reason)[:500],
                str(simulated_leverage), str(liquidation_price) if liquidation_price is not None else None,
            ))
            db.execute("COMMIT")
        except Exception:
            db.execute("ROLLBACK")
            raise
        finally:
            db.close()
    return _json({
        "paper_only": True, "status": "PENDING", "signal_id": signal_id,
        "instrument": inst_id, "market_type": market_type, "side": side,
        "entry_zone": [str(low), str(high)], "stop": str(stop), "target": str(target),
        "maximum_size": str(size), "estimated_notional_usd": str(zone_notional),
        "simulated_leverage": str(simulated_leverage),
        "estimated_liquidation_price": str(liquidation_price) if liquidation_price is not None else None,
        "planned_price_loss_usd": str(worst_stop_loss), "risk_cap_usd": str(risk_cap),
        "virtual_reallocation": True, "virtual_capital_usd": str(virtual_available),
        "actual_exchange_funds_moved": False,
        "daily_stop_usd": str(daily_limit), "expires_at_utc": (now + PENDING_LIFETIME).isoformat(),
        "note": "No OKX order was sent. Pending entry fills only after an observed mark enters the zone.",
    })


@mcp.tool()
def observe_paper_market(inst_id: str) -> str:
    """Fetch a fresh OKX mark/last price and update the paper ledger; never sends any order."""
    inst_id = inst_id.strip().upper()
    price = _fresh_price(inst_id)
    now = _now()
    today = now.astimezone(JAKARTA).date().isoformat()
    events: list[dict] = []
    with _lock_context() as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        db = _db()
        try:
            db.execute("BEGIN IMMEDIATE")
            rows = db.execute(
                "SELECT * FROM paper_trades WHERE inst_id=? AND status IN ('PENDING','OPEN')", (inst_id,)
            ).fetchall()
            for trade in rows:
                if trade["status"] == "PENDING":
                    if now >= datetime.fromisoformat(trade["expires_at"]):
                        db.execute("UPDATE paper_trades SET status='EXPIRED',last_price=? WHERE id=?", (str(price), trade["id"]))
                        events.append({"signal_id": trade["id"], "event": "EXPIRED"})
                        continue
                    low, high = Decimal(trade["entry_low"]), Decimal(trade["entry_high"])
                    if low <= price <= high:
                        db.execute("""UPDATE paper_trades SET status='OPEN',entry_price=?,last_price=?,
                            day_mark=?,day_mark_date=?,opened_at=? WHERE id=?""",
                            (str(price), str(price), str(price), today, now.isoformat(), trade["id"]))
                        events.append({"signal_id": trade["id"], "event": "PAPER_FILLED", "fill_price": str(price)})
                    else:
                        db.execute("UPDATE paper_trades SET last_price=? WHERE id=?", (str(price), trade["id"]))
                    continue

                day_mark = Decimal(trade["day_mark"])
                if trade["day_mark_date"] != today:
                    day_mark = price
                    db.execute("UPDATE paper_trades SET day_mark=?,day_mark_date=? WHERE id=?",
                               (str(price), today, trade["id"]))
                side = trade["side"]
                stop, target = Decimal(trade["stop_price"]), Decimal(trade["target_price"])
                exit_reason = None
                exit_price = price
                raw_liquidation = trade["liquidation_price"]
                liq_price = Decimal(raw_liquidation) if raw_liquidation else None
                liquidated = liq_price is not None and (
                    (side == "LONG" and price <= liq_price)
                    or (side == "SHORT" and price >= liq_price)
                )
                if liquidated:
                    exit_reason = "LIQUIDATION_ESTIMATE"
                    exit_price = liq_price
                elif (side == "LONG" and price <= stop) or (side == "SHORT" and price >= stop):
                    exit_reason = "STOP"
                elif (side == "LONG" and price >= target) or (side == "SHORT" and price <= target):
                    exit_reason = "TP1"
                if exit_reason:
                    entry = Decimal(trade["entry_price"])
                    direction = Decimal("1") if side == "LONG" else Decimal("-1")
                    multiplier = Decimal(trade["unit_multiplier"])
                    total_pnl = Decimal(trade["size"]) * multiplier * direction * (exit_price - entry)
                    daily_leg = Decimal(trade["size"]) * multiplier * direction * (exit_price - day_mark)
                    daily = db.execute("SELECT * FROM paper_daily WHERE local_date=?", (today,)).fetchone()
                    if daily is None:
                        daily = _guard_row(db, Decimal(trade["risk_cap_usd"]) / MAX_RISK_FRACTION)
                    daily_realized = Decimal(daily["realized_pnl_usd"]) + daily_leg
                    db.execute("UPDATE paper_daily SET realized_pnl_usd=? WHERE local_date=?",
                               (str(daily_realized), today))
                    db.execute("""UPDATE paper_trades SET status='CLOSED',last_price=?,exit_price=?,
                        closed_at=?,pnl_usd=?,daily_pnl_usd=?,reason=? WHERE id=?""",
                        (str(price), str(exit_price), now.isoformat(), str(total_pnl), str(daily_leg), exit_reason, trade["id"]))
                    events.append({"signal_id": trade["id"], "event": "PAPER_CLOSED", "reason": exit_reason,
                                   "instrument": trade["inst_id"], "side": side,
                                   "entry_price": trade["entry_price"],
                                   "observed_price": str(price), "exit_price": str(exit_price),
                                   "estimated_liquidation_price": str(liq_price) if liq_price is not None else None,
                                   "pnl_usd": str(total_pnl), "daily_pnl_usd": str(daily_leg)})
                else:
                    db.execute("UPDATE paper_trades SET last_price=? WHERE id=?", (str(price), trade["id"]))
            db.execute("COMMIT")
        except Exception:
            db.execute("ROLLBACK")
            raise
        finally:
            db.close()
    return _json({"paper_only": True, "instrument": inst_id, "mark_price": str(price), "events": events,
                  "note": "Simulated outcomes use observed marks and do not represent executable fills."})


@mcp.tool()
def get_paper_trader_status() -> str:
    """Show paper-only state and daily loss gate using the existing read-only account."""
    equity, actual_available, excluded_earn = _account_equity()
    with _lock_context() as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        db = _db()
        try:
            daily = _guard_row(db, equity)
            trades = [dict(row) for row in db.execute(
                """SELECT id,inst_id,market_type,side,status,entry_low,entry_high,entry_price,
                stop_price,target_price,size,last_price,pnl_usd,reason,expires_at,
                simulated_leverage,liquidation_price
                FROM paper_trades WHERE status IN ('PENDING','OPEN') ORDER BY rowid DESC"""
            )]
            pnl = _daily_pnl(db, daily)
            loss_limit = Decimal(daily["equity_usd"]) * DAILY_STOP_FRACTION
            open_risk = _reserved_open_risk(db)
            virtual_margin = _reserved_margin(db)
            return _json({
                "paper_only": True, "local_date_wib": daily["local_date"],
                "daily_start_equity_usd": daily["equity_usd"], "daily_pnl_usd": str(pnl),
                "daily_loss_limit_usd": str(loss_limit), "new_entries_allowed": pnl > -loss_limit,
                "paper_capital_funding_plus_trading_usd": str(equity),
                "excluded_earn_equity_usd": str(excluded_earn),
                "actual_trading_available_usd_read_only": str(actual_available),
                "virtual_reallocation": True, "actual_exchange_funds_moved": False,
                "open_pending_stop_risk_usd": str(open_risk),
                "aggregate_open_risk_cap_usd": str(equity * MAX_AGGREGATE_OPEN_RISK_FRACTION),
                "virtual_margin_reserved_usd": str(virtual_margin),
                "per_signal_risk_fraction": str(MAX_RISK_FRACTION),
                "open_or_pending": trades,
            })
        finally:
            db.close()


def monitor_paper_trades_once() -> str:
    """Refresh every active paper instrument; used by the lightweight local monitor."""
    DATA_DIR.mkdir(mode=0o700, parents=True, exist_ok=True)
    db = _db()
    try:
        instruments = [row[0] for row in db.execute(
            "SELECT DISTINCT inst_id FROM paper_trades WHERE status IN ('PENDING','OPEN')"
        )]
    finally:
        db.close()
    results = []
    for inst_id in instruments:
        try:
            results.append(json.loads(observe_paper_market(inst_id)))
        except Exception as exc:
            results.append({"instrument": inst_id, "error": str(exc)[:200], "fail_closed": True})
    return _json({"paper_only": True, "instruments_checked": len(instruments), "results": results})


@mcp.tool()
def monitor_paper_trades() -> str:
    """Refresh every active paper position using current OKX public prices."""
    return monitor_paper_trades_once()


if __name__ == "__main__":
    mcp.run(transport="stdio")
