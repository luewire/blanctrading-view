"""Conservative, approximate isolated-perpetual liquidation checks for paper trades."""

from __future__ import annotations

from decimal import Decimal, InvalidOperation


def _decimal(value: object, label: str) -> Decimal:
    try:
        result = Decimal(str(value))
    except (InvalidOperation, TypeError, ValueError):
        raise ValueError(f"{label} must be numeric.") from None
    if not result.is_finite():
        raise ValueError(f"{label} must be finite.")
    return result


def estimate_isolated_liquidation_price(
    entry: object,
    side: str,
    leverage: object,
    maintenance_margin_rate: object,
) -> Decimal:
    """Estimate linear isolated liquidation price from entry, leverage, and OKX MMR.

    This simplified estimate excludes fees, funding, tier deductions, and price gaps.
    It is suitable only as an additional conservative paper-trade gate, not as a live
    liquidation-price oracle.
    """
    entry_price = _decimal(entry, "entry")
    leverage_value = _decimal(leverage, "leverage")
    mmr = _decimal(maintenance_margin_rate, "maintenance_margin_rate")
    normalized_side = side.strip().upper() if isinstance(side, str) else ""
    if entry_price <= 0 or leverage_value <= 1 or not (Decimal("0") <= mmr < Decimal("1")):
        raise ValueError("Invalid liquidation-estimate inputs.")
    if normalized_side == "LONG":
        return entry_price * (Decimal("1") - Decimal("1") / leverage_value) / (Decimal("1") - mmr)
    if normalized_side == "SHORT":
        return entry_price * (Decimal("1") + Decimal("1") / leverage_value) / (Decimal("1") + mmr)
    raise ValueError("side must be LONG or SHORT.")


def stop_precedes_liquidation(
    side: str,
    stop: object,
    liquidation_price: object,
    entry: object,
    buffer_fraction: object = Decimal("0.01"),
) -> bool:
    """Require the paper stop to sit at least 1% of entry before estimated liquidation."""
    stop_price = _decimal(stop, "stop")
    liq_price = _decimal(liquidation_price, "liquidation_price")
    entry_price = _decimal(entry, "entry")
    buffer = _decimal(buffer_fraction, "buffer_fraction")
    normalized_side = side.strip().upper() if isinstance(side, str) else ""
    if min(stop_price, liq_price, entry_price) <= 0 or buffer < 0:
        return False
    if normalized_side == "LONG":
        return stop_price >= liq_price + entry_price * buffer
    if normalized_side == "SHORT":
        return stop_price <= liq_price - entry_price * buffer
    return False
