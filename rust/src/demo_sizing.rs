//! Contract sizing and tick/lot rounding for linear USDT perpetuals.

use rust_decimal::Decimal;

use crate::demo_okx::Instrument;
use crate::indicators::Candle;
use crate::risk::Side;

pub const RISK_PER_TRADE: Decimal = Decimal::from_parts(2, 0, 0, false, 2);
pub const MAX_SINGLE_RISK: Decimal = Decimal::from_parts(25, 0, 0, false, 3);
pub const MAX_OPEN_RISK: Decimal = Decimal::from_parts(4, 0, 0, false, 2);
pub const MAX_POSITIONS: usize = 2;
pub const MAX_LEVERAGE: u32 = 10;
pub const DAILY_LOSS_LIMIT: Decimal = Decimal::from_parts(6, 0, 0, false, 2);
pub const MAX_ENTRY_SLIPPAGE: Decimal = Decimal::from_parts(1, 0, 0, false, 3);

#[derive(Debug, Clone)]
pub struct SizedOrder {
    pub side: Side,
    pub contracts: Decimal,
    pub entry_reference: Decimal,
    pub limit_price: Decimal,
    pub stop_price: Decimal,
    pub take_profit_price: Decimal,
    pub notional_usd: Decimal,
    pub risk_usd: Decimal,
    pub risk_fraction: Decimal,
    pub estimated_cost_fraction: Decimal,
    pub margin_required_usd: Decimal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeError {
    InvalidInput,
    NoBookLiquidity,
    StopInvalid,
    BelowMinimum,
    RiskTooHigh,
    InsufficientMargin,
}

fn floor_to(value: Decimal, step: Decimal) -> Option<Decimal> {
    if step <= Decimal::ZERO {
        return None;
    }
    Some((value / step).floor() * step)
}

fn ceil_to(value: Decimal, step: Decimal) -> Option<Decimal> {
    if step <= Decimal::ZERO {
        return None;
    }
    Some((value / step).ceil() * step)
}

pub fn round_entry_limit(side: Side, bid: Decimal, ask: Decimal, tick: Decimal) -> Option<Decimal> {
    if bid <= Decimal::ZERO || ask <= Decimal::ZERO || ask < bid || tick <= Decimal::ZERO {
        return None;
    }
    match side {
        Side::Long => floor_to(ask * (Decimal::ONE + MAX_ENTRY_SLIPPAGE), tick),
        Side::Short => ceil_to(bid * (Decimal::ONE - MAX_ENTRY_SLIPPAGE), tick),
    }
}

pub fn round_bracket_prices(
    side: Side,
    stop: Decimal,
    target: Decimal,
    tick: Decimal,
) -> Option<(Decimal, Decimal)> {
    let rounded = match side {
        Side::Long => (floor_to(stop, tick)?, ceil_to(target, tick)?),
        Side::Short => (ceil_to(stop, tick)?, floor_to(target, tick)?),
    };
    if rounded.0 > Decimal::ZERO && rounded.1 > Decimal::ZERO {
        Some(rounded)
    } else {
        None
    }
}

pub fn risk_fraction_with_costs(taker_fee: Decimal, funding_rate: Decimal) -> Decimal {
    let exchange_fees = taker_fee * Decimal::from(2u32);
    let slippage = MAX_ENTRY_SLIPPAGE * Decimal::from(2u32);
    let funding_buffer = funding_rate.abs() * Decimal::from(3u32);
    (exchange_fees + slippage + funding_buffer).max(Decimal::new(2, 3))
}

pub fn size_order(
    equity: Decimal,
    available_equity: Decimal,
    instrument: &Instrument,
    side: Side,
    bid: Decimal,
    ask: Decimal,
    atr_1h: Decimal,
    taker_fee: Decimal,
    funding_rate: Decimal,
) -> Result<SizedOrder, SizeError> {
    if equity <= Decimal::ZERO
        || available_equity <= Decimal::ZERO
        || instrument.ct_val <= Decimal::ZERO
        || instrument.lot_sz <= Decimal::ZERO
        || instrument.min_sz <= Decimal::ZERO
        || atr_1h <= Decimal::ZERO
        || taker_fee < Decimal::ZERO
    {
        return Err(SizeError::InvalidInput);
    }
    let limit_price =
        round_entry_limit(side, bid, ask, instrument.tick_sz).ok_or(SizeError::NoBookLiquidity)?;
    // Size against the worst price this bounded FOK order is allowed to pay/receive.
    let entry = limit_price;
    let stop_distance = (atr_1h * Decimal::new(15, 1)).max(entry * Decimal::new(15, 3));
    let (raw_stop, raw_target) = match side {
        Side::Long => (
            entry - stop_distance,
            entry + stop_distance * Decimal::from(2u32),
        ),
        Side::Short => (
            entry + stop_distance,
            entry - stop_distance * Decimal::from(2u32),
        ),
    };
    let (stop, target) = round_bracket_prices(side, raw_stop, raw_target, instrument.tick_sz)
        .ok_or(SizeError::StopInvalid)?;
    let actual_distance = (entry - stop).abs();
    let cost_fraction = risk_fraction_with_costs(taker_fee, funding_rate);
    let per_contract_notional = instrument.ct_val * entry;
    let per_contract_risk =
        instrument.ct_val * actual_distance + per_contract_notional * cost_fraction;
    if per_contract_risk <= Decimal::ZERO {
        return Err(SizeError::InvalidInput);
    }
    let risk_budget = equity * RISK_PER_TRADE;
    let raw_contracts = risk_budget / per_contract_risk;
    let contracts = floor_to(raw_contracts, instrument.lot_sz).ok_or(SizeError::InvalidInput)?;
    if contracts < instrument.min_sz {
        return Err(SizeError::BelowMinimum);
    }
    let risk_usd = contracts * per_contract_risk;
    let risk_fraction = risk_usd / equity;
    if risk_fraction > MAX_SINGLE_RISK {
        return Err(SizeError::RiskTooHigh);
    }
    let notional = contracts * per_contract_notional;
    let margin_required = notional / Decimal::from(MAX_LEVERAGE);
    if margin_required > available_equity {
        return Err(SizeError::InsufficientMargin);
    }
    Ok(SizedOrder {
        side,
        contracts,
        entry_reference: entry,
        limit_price,
        stop_price: stop,
        take_profit_price: target,
        notional_usd: notional,
        risk_usd,
        risk_fraction,
        estimated_cost_fraction: cost_fraction,
        margin_required_usd: margin_required,
    })
}

pub fn utc_day_start_ms(timestamp_ms: i64) -> i64 {
    const DAY_MS: i64 = 86_400_000;
    timestamp_ms.div_euclid(DAY_MS) * DAY_MS
}

pub fn confirmed_candle_close(
    candles: &[Candle],
    timeframe_ms: i64,
    now_ms: i64,
) -> Option<Candle> {
    candles.iter().rev().find_map(|candle| {
        (candle.confirmed
            && candle.timestamp_ms + timeframe_ms <= now_ms
            && now_ms - (candle.timestamp_ms + timeframe_ms) <= 5 * 60 * 1000)
            .then_some(*candle)
    })
}
