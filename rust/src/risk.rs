use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use thiserror::Error;

use crate::profile::RiskProfile;

pub fn default_fee_rate() -> Decimal {
    Decimal::new(5, 4)
}
pub fn default_slippage() -> Decimal {
    Decimal::new(3, 4)
}
fn maintenance_margin_rate() -> Decimal {
    Decimal::new(5, 3)
}
fn liquidation_stop_multiple() -> Decimal {
    Decimal::new(3, 0)
}
fn liquidation_buffer() -> Decimal {
    Decimal::new(1, 2)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Long,
    Short,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarketKind {
    Spot,
    LinearPerpetual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PositionSize {
    pub quantity: Decimal,
    pub notional_usd: Decimal,
    pub leverage: u32,
    pub margin_usd: Decimal,
    pub risk_usd: Decimal,
    pub estimated_liquidation_price: Option<Decimal>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SizingError {
    #[error("capital, entry and stop must be positive")]
    InvalidPositiveInput,
    #[error("stop must be below entry for long and above entry for short")]
    InvalidStop,
    #[error("spot paper signals are long only")]
    SpotShort,
    #[error("risk profile is invalid")]
    InvalidProfile,
    #[error("position does not satisfy the stop-to-liquidation safety gate")]
    LiquidationBuffer,
    #[error("not enough available margin for the minimum position")]
    InsufficientMargin,
    #[error("decimal arithmetic overflow")]
    Arithmetic,
}

/// Calculates a paper position size. Leverage is only a ceiling and is reduced
/// based on the stop gap. Exchange lot and contract multipliers are applied by
/// the instrument adapter after this generic USD sizing step.
pub fn size_position(
    capital: Decimal,
    entry: Decimal,
    stop: Decimal,
    side: Side,
    market: MarketKind,
    profile: RiskProfile,
    fee_rate: Decimal,
    slippage: Decimal,
    available_margin: Option<Decimal>,
) -> Result<PositionSize, SizingError> {
    profile
        .validate()
        .map_err(|_| SizingError::InvalidProfile)?;
    if capital <= Decimal::ZERO || entry <= Decimal::ZERO || stop <= Decimal::ZERO {
        return Err(SizingError::InvalidPositiveInput);
    }
    if (side == Side::Long && stop >= entry) || (side == Side::Short && stop <= entry) {
        return Err(SizingError::InvalidStop);
    }
    if market == MarketKind::Spot && side == Side::Short {
        return Err(SizingError::SpotShort);
    }
    if fee_rate < Decimal::ZERO || slippage < Decimal::ZERO {
        return Err(SizingError::InvalidPositiveInput);
    }

    let stop_distance = (entry - stop).abs();
    let round_trip_cost = (entry + stop)
        .checked_mul(fee_rate + slippage)
        .ok_or(SizingError::Arithmetic)?;
    let risk_per_unit = stop_distance + round_trip_cost;
    if risk_per_unit <= Decimal::ZERO {
        return Err(SizingError::InvalidPositiveInput);
    }

    let max_risk = capital
        .checked_mul(profile.risk_per_signal)
        .ok_or(SizingError::Arithmetic)?;
    let mut quantity = max_risk
        .checked_div(risk_per_unit)
        .ok_or(SizingError::Arithmetic)?;
    let mut notional = quantity.checked_mul(entry).ok_or(SizingError::Arithmetic)?;

    let leverage = if market == MarketKind::Spot {
        1
    } else {
        let stop_fraction = stop_distance
            .checked_div(entry)
            .ok_or(SizingError::Arithmetic)?;
        let denominator = liquidation_stop_multiple() * stop_fraction
            + maintenance_margin_rate()
            + liquidation_buffer();
        let leverage_ceiling = Decimal::ONE
            .checked_div(denominator)
            .ok_or(SizingError::Arithmetic)?
            .floor();
        let capped = profile
            .max_leverage
            .min(leverage_ceiling.to_u32().unwrap_or(0));
        if capped < 2 {
            return Err(SizingError::LiquidationBuffer);
        }
        capped
    };

    let mut margin = notional
        .checked_div(Decimal::from(leverage))
        .ok_or(SizingError::Arithmetic)?;
    if let Some(available) = available_margin {
        if available <= Decimal::ZERO {
            return Err(SizingError::InsufficientMargin);
        }
        if margin > available {
            let scale = available
                .checked_div(margin)
                .ok_or(SizingError::Arithmetic)?;
            quantity = quantity.checked_mul(scale).ok_or(SizingError::Arithmetic)?;
            notional = notional.checked_mul(scale).ok_or(SizingError::Arithmetic)?;
            margin = available;
        }
    }

    let risk_usd = quantity
        .checked_mul(risk_per_unit)
        .ok_or(SizingError::Arithmetic)?;
    let estimated_liquidation_price = if market == MarketKind::LinearPerpetual {
        let liquidation_gap = Decimal::ONE
            .checked_div(Decimal::from(leverage))
            .ok_or(SizingError::Arithmetic)?
            - maintenance_margin_rate();
        let price = match side {
            Side::Long => entry * (Decimal::ONE - liquidation_gap),
            Side::Short => entry * (Decimal::ONE + liquidation_gap),
        };
        let buffer = entry * liquidation_buffer();
        let stop_is_safe = match side {
            Side::Long => stop >= price + buffer,
            Side::Short => stop <= price - buffer,
        };
        if !stop_is_safe {
            return Err(SizingError::LiquidationBuffer);
        }
        Some(price)
    } else {
        None
    };
    if quantity <= Decimal::ZERO || notional <= Decimal::ZERO {
        return Err(SizingError::InsufficientMargin);
    }

    Ok(PositionSize {
        quantity,
        notional_usd: notional,
        leverage,
        margin_usd: margin,
        risk_usd,
        estimated_liquidation_price,
    })
}
