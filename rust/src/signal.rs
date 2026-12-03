//! OKX lot-aware paper signal sizing, with no order submission path.

use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde_json::{Value, json};
use std::str::FromStr;

use crate::okx::public_get;

fn dec(value: &Value) -> Option<Decimal> {
    Decimal::from_str(value.as_str()?).ok()
}

fn floor_step(value: Decimal, step: Decimal) -> Option<Decimal> {
    if step <= Decimal::ZERO {
        return None;
    }
    Some((value / step).floor() * step)
}

fn rejected(reason: &str) -> Value {
    json!({"eligible": false, "reason": reason, "paper_only": true})
}

pub fn calculate_signal_size(
    inst_id: &str,
    side: &str,
    entry_price: f64,
    stop_price: f64,
    equity_usd: f64,
    available_equity_usd: f64,
    risk_fraction: Option<f64>,
    max_leverage: Option<f64>,
) -> Value {
    if inst_id.is_empty() || inst_id.len() > 48 || !inst_id.is_ascii() {
        return rejected("Use the exact ASCII OKX instrument ID returned by the scanner.");
    }
    let side = side.trim().to_ascii_lowercase();
    if !matches!(side.as_str(), "long" | "short") {
        return rejected("side must be long or short.");
    }
    let (Ok(entry), Ok(stop), Ok(equity), Ok(available), Ok(risk), Ok(lev_cap)) = (
        Decimal::from_str(&entry_price.to_string()),
        Decimal::from_str(&stop_price.to_string()),
        Decimal::from_str(&equity_usd.to_string()),
        Decimal::from_str(&available_equity_usd.to_string()),
        Decimal::from_str(&risk_fraction.unwrap_or(0.01).to_string()),
        Decimal::from_str(&max_leverage.unwrap_or(50.0).to_string()),
    ) else {
        return rejected("All numeric inputs must be finite numbers.");
    };
    if entry <= Decimal::ZERO
        || stop <= Decimal::ZERO
        || equity <= Decimal::ZERO
        || available <= Decimal::ZERO
    {
        return rejected("Entry, stop, equity, and available equity must be above zero.");
    }
    if risk <= Decimal::ZERO
        || risk > Decimal::new(1, 2)
        || lev_cap < Decimal::ONE
        || lev_cap > Decimal::from(50)
    {
        return rejected(
            "Risk must be at most 1%; simulated leverage ceiling must be between 1x and 50x.",
        );
    }
    let long = side == "long";
    if (long && stop >= entry) || (!long && stop <= entry) {
        return rejected("Stop price must be below entry for long and above entry for short.");
    }
    let swap = inst_id.ends_with("-USDT-SWAP");
    let spot = inst_id.ends_with("-USDT") && !swap;
    if !swap && !spot {
        return rejected("Only USDT spot and linear USDT perpetual instruments are supported.");
    }
    if spot && !long {
        return rejected("Spot signal sizing only supports LONG.");
    }

    let inst_type = if swap { "SWAP" } else { "SPOT" };
    let rows = match public_get(
        "/api/v5/public/instruments",
        &[("instType", inst_type), ("instId", inst_id)],
    ) {
        Ok(rows) => rows,
        Err(_) => {
            return rejected(
                "Could not safely read OKX instrument metadata; signal sizing was blocked.",
            );
        }
    };
    let Some(instrument) = rows
        .iter()
        .find(|item| item.get("instId").and_then(Value::as_str) == Some(inst_id))
    else {
        return rejected("Instrument metadata is missing.");
    };
    if instrument.get("state").and_then(Value::as_str) != Some("live") {
        return rejected("Instrument is not live.");
    }
    let (Some(lot), Some(min_size)) = (
        instrument.get("lotSz").and_then(dec),
        instrument.get("minSz").and_then(dec),
    ) else {
        return rejected("OKX lot size metadata is unavailable.");
    };
    if lot <= Decimal::ZERO || min_size <= Decimal::ZERO {
        return rejected("OKX lot size metadata is invalid.");
    }

    let mut multiplier = Decimal::ONE;
    let (loss_per_unit, notional_per_unit, unit_label, leverage) = if swap {
        let base = inst_id.split('-').next().unwrap_or_default();
        if instrument.get("ctType").and_then(Value::as_str) != Some("linear")
            || instrument.get("settleCcy").and_then(Value::as_str) != Some("USDT")
            || instrument.get("ctValCcy").and_then(Value::as_str) != Some(base)
        {
            return rejected("Only linear base-valued USDT swaps are supported.");
        }
        let Some(ct_val) = instrument.get("ctVal").and_then(dec) else {
            return rejected("Contract value metadata is unavailable.");
        };
        if let Some(raw) = instrument.get("ctMult").and_then(dec) {
            multiplier *= raw;
        }
        if ct_val <= Decimal::ZERO || multiplier <= Decimal::ZERO {
            return rejected("Contract multiplier metadata is invalid.");
        }
        let unit_factor = ct_val * multiplier;
        let stop_fraction = (entry - stop).abs() / entry;
        let leverage_limit = (Decimal::ONE
            / (Decimal::from(3) * stop_fraction + Decimal::new(5, 3) + Decimal::new(1, 2)))
        .floor();
        let sizing_leverage = lev_cap.min(leverage_limit);
        if sizing_leverage < Decimal::from(2) {
            return rejected(
                "Stop distance leaves no safe simulated leverage with a 3x liquidation buffer.",
            );
        }
        (
            (entry - stop).abs() * unit_factor,
            entry * unit_factor,
            "contracts",
            sizing_leverage,
        )
    } else {
        if instrument.get("quoteCcy").and_then(Value::as_str) != Some("USDT") {
            return rejected("Only USDT-quoted spot instruments are supported.");
        }
        ((entry - stop).abs(), entry, "base units", Decimal::ONE)
    };
    if loss_per_unit <= Decimal::ZERO || notional_per_unit <= Decimal::ZERO {
        return rejected("Risk per unit could not be calculated.");
    }

    let risk_cap = equity * risk;
    let price_budget = risk_cap * Decimal::new(8, 1);
    let Some(by_risk) = floor_step(price_budget / loss_per_unit, lot) else {
        return rejected("Invalid lot step.");
    };
    let max_notional = available * leverage;
    let Some(by_margin) = floor_step(max_notional / notional_per_unit, lot) else {
        return rejected("Invalid lot step.");
    };
    let size = by_risk.min(by_margin);
    if size < min_size {
        return json!({"eligible": false, "reason": "OKX minimum order size exceeds allowed paper risk or available margin.",
            "risk_cap_usd": risk_cap.to_f64(), "planned_price_loss_budget_usd": price_budget.to_f64(), "minimum_size": min_size.to_string(), "paper_only": true});
    }
    let notional = size * notional_per_unit;
    let loss = size * loss_per_unit;
    json!({"eligible": true, "instrument": inst_id, "side": side.to_ascii_uppercase(),
        "maximum_size": size.to_string(), "size_unit": unit_label, "estimated_notional_usd": notional.to_f64(),
        "maximum_account_risk_usd": risk_cap.to_f64(), "planned_price_loss_at_stop_usd": loss.to_f64(),
        "risk_reserve_usd": (risk_cap-loss).to_f64(),
        "estimated_initial_margin_usd_at_cap": (notional/leverage).to_f64(),
        "maximum_recommended_leverage": leverage.to_f64(),
        "risk_basis": "80% of paper equity-risk cap for price loss; fees/slippage are reserved. Leverage reduced by stop distance.",
        "paper_only": true, "order_sent": false})
}
