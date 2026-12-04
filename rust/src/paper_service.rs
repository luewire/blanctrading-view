//! Paper-only orchestration over public OKX prices and an isolated SQLite ledger.
//! This module has no exchange order, transfer, or withdrawal code.

use chrono::{Duration, Utc};
use chrono_tz::Asia::Jakarta;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde_json::{Value, json};
use std::str::FromStr;
use uuid::Uuid;

use crate::ledger::{PaperLedger, PaperRecord, PendingSignal};
use crate::okx;
use crate::paper::PaperEvent;
use crate::profile::{RiskProfile, aggressive};
use crate::risk::Side;

fn decimal_value(value: &Value) -> Option<Decimal> {
    match value {
        Value::String(s) => Decimal::from_str(s).ok(),
        Value::Number(n) => Decimal::from_str(&n.to_string()).ok(),
        _ => None,
    }
}

fn dec_field(value: &Value, key: &str) -> Result<Decimal, String> {
    value
        .get(key)
        .and_then(decimal_value)
        .filter(|n| *n >= Decimal::ZERO)
        .ok_or_else(|| format!("Required numeric OKX field `{key}` is unavailable."))
}

fn paper_account_equity() -> Result<Decimal, String> {
    let raw = crate::account::get_account_context()?;
    let value: Value = serde_json::from_str(&raw)
        .map_err(|_| "Read-only account context is incomplete.".to_string())?;
    let portfolio = value
        .pointer("/equity/portfolio")
        .ok_or_else(|| "OKX portfolio equity is unavailable.".to_string())?;
    let funding = dec_field(portfolio, "funding_equity_usd")?;
    let trading = dec_field(portfolio, "trading_equity_usd")?;
    Ok(funding + trading)
}

fn local_date() -> String {
    Utc::now().with_timezone(&Jakarta).date_naive().to_string()
}

fn profile() -> RiskProfile {
    aggressive()
}

/// Stages a paper-only pending entry after validating the confirmed setup.
pub fn stage_paper_signal(
    inst_id: &str,
    market_type: &str,
    side: &str,
    entry_low: Decimal,
    entry_high: Decimal,
    stop: Decimal,
    target: Decimal,
    trigger_confirmed: bool,
    reason: &str,
) -> Result<Value, String> {
    let inst_id = inst_id.trim().to_ascii_uppercase();
    let market_type = market_type.trim().to_ascii_uppercase();
    let side = side.trim().to_ascii_uppercase();
    if !trigger_confirmed {
        return Err("No paper trade staged: 15m trigger is not confirmed.".into());
    }
    if !matches!(market_type.as_str(), "SPOT" | "PERP")
        || !matches!(side.as_str(), "LONG" | "SHORT")
        || (market_type == "SPOT" && (side != "LONG" || !inst_id.ends_with("-USDT")))
        || (market_type == "PERP" && !inst_id.ends_with("-USDT-SWAP"))
    {
        return Err(
            "Only exact USDT spot LONG and linear USDT perpetual LONG/SHORT are supported.".into(),
        );
    }
    if reason.trim().is_empty() || reason.len() > 500 {
        return Err("Signal reason must be present and at most 500 characters.".into());
    }
    let side = if side == "LONG" {
        Side::Long
    } else {
        Side::Short
    };
    if entry_low <= Decimal::ZERO
        || entry_high < entry_low
        || stop <= Decimal::ZERO
        || target <= Decimal::ZERO
    {
        return Err("Signal prices are invalid.".into());
    }
    if (side == Side::Long && !(stop < entry_low && entry_high < target))
        || (side == Side::Short && !(target < entry_low && entry_high < stop))
    {
        return Err("Stop/entry/target ordering is invalid for this direction.".into());
    }
    let equity = {
        let ledger =
            PaperLedger::open_default().map_err(|_| "Paper ledger is unavailable.".to_string())?;
        ledger
            .compounded_equity(paper_account_equity()?)
            .map_err(|_| "Paper equity could not be calculated.".to_string())?
    };
    if equity <= Decimal::ZERO {
        return Err("Compounded paper equity is zero; staging is blocked.".into());
    }
    let mark = okx::fresh_price(&inst_id)
        .map_err(|_| "Fresh OKX price unavailable; staging is blocked.".to_string())?;
    let zone_already_passed = match side {
        Side::Long => mark > entry_high,
        Side::Short => mark < entry_low,
    };
    if zone_already_passed {
        return Err("Paper signal rejected: price has already passed the entry zone in the signal direction.".into());
    }
    let mid = (entry_low + entry_high) / Decimal::from(2);
    let risk_distance = (mid - stop).abs();
    let reward_distance = (target - mid).abs();
    if risk_distance <= Decimal::ZERO || reward_distance / risk_distance < Decimal::new(15, 1) {
        return Err("Paper setup rejected: TP1 reward/risk is below 1:1.5.".into());
    }
    let mid_f64 = mid
        .to_string()
        .parse::<f64>()
        .map_err(|_| "Entry price is invalid.".to_string())?;
    let stop_f64 = stop
        .to_string()
        .parse::<f64>()
        .map_err(|_| "Stop price is invalid.".to_string())?;
    let mut max_leverage = profile().max_leverage;
    let mut sized = crate::signal::calculate_signal_size(
        &inst_id,
        if side == Side::Long { "long" } else { "short" },
        mid_f64,
        stop_f64,
        equity.to_string().parse().unwrap_or(0.0),
        equity.to_string().parse().unwrap_or(0.0),
        Some(0.01),
        Some(max_leverage as f64),
    );
    if sized.get("eligible").and_then(Value::as_bool) != Some(true) {
        return Err(sized
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("Paper sizing was rejected.")
            .to_string());
    }

    let mut simulated_leverage = decimal_value(
        sized
            .get("maximum_recommended_leverage")
            .unwrap_or(&Value::Null),
    )
    .and_then(|value| value.to_u32())
    .ok_or("Sizing leverage is incomplete.")?;

    let mut liquidation = None;
    let mut tier_mmr = Decimal::ZERO;
    if market_type == "PERP" {
        let mut stable = false;
        for _ in 0..3 {
            let size = sized
                .get("maximum_size")
                .and_then(Value::as_str)
                .ok_or("Sizing result is incomplete.")?;
            let tier = okx::position_tier(&inst_id, size).map_err(|_| {
                "OKX position tier unavailable; perpetual staging blocked.".to_string()
            })?;
            let tier_max = decimal_value(tier.get("maxLever").unwrap_or(&Value::Null))
                .and_then(|x| x.to_u32())
                .ok_or("OKX tier leverage is incomplete.")?;
            tier_mmr = decimal_value(tier.get("mmr").unwrap_or(&Value::Null))
                .ok_or("OKX tier MMR unavailable.")?;
            if tier_mmr < Decimal::ZERO || tier_mmr >= Decimal::ONE {
                return Err("OKX tier maintenance margin rate is invalid; staging blocked.".into());
            }
            let worst_entry = if side == Side::Long {
                entry_high
            } else {
                entry_low
            };
            let stop_fraction = (worst_entry - stop).abs() / worst_entry;
            let safe = (Decimal::ONE
                / (Decimal::from(3) * stop_fraction + tier_mmr + Decimal::new(1, 2)))
            .floor()
            .to_u32()
            .unwrap_or(0);
            let next = max_leverage.min(tier_max).min(safe);
            if next < 2 {
                return Err("Stop does not leave a safe tier-adjusted liquidation buffer.".into());
            }
            if simulated_leverage <= next {
                stable = true;
                break;
            }
            max_leverage = next;
            sized = crate::signal::calculate_signal_size(
                &inst_id,
                if side == Side::Long { "long" } else { "short" },
                mid_f64,
                stop_f64,
                equity.to_string().parse().unwrap_or(0.0),
                equity.to_string().parse().unwrap_or(0.0),
                Some(0.01),
                Some(max_leverage as f64),
            );
            if sized.get("eligible").and_then(Value::as_bool) != Some(true) {
                return Err("Tier-adjusted paper sizing was rejected.".into());
            }
            simulated_leverage = decimal_value(
                sized
                    .get("maximum_recommended_leverage")
                    .unwrap_or(&Value::Null),
            )
            .and_then(|value| value.to_u32())
            .ok_or("Tier-adjusted sizing leverage is incomplete.")?;
        }
        if !stable {
            return Err("OKX leverage tier did not stabilize; staging blocked.".into());
        }
        let entry = if side == Side::Long {
            entry_high
        } else {
            entry_low
        };
        let lev = Decimal::from(simulated_leverage);
        let liq = if side == Side::Long {
            entry * (Decimal::ONE - Decimal::ONE / lev) / (Decimal::ONE - tier_mmr)
        } else {
            entry * (Decimal::ONE + Decimal::ONE / lev) / (Decimal::ONE + tier_mmr)
        };
        let buffer = entry * Decimal::new(1, 2);
        if (side == Side::Long && stop < liq + buffer)
            || (side == Side::Short && stop > liq - buffer)
        {
            return Err(
                "Stop is not safely ahead of estimated liquidation; staging blocked.".into(),
            );
        }
        liquidation = Some(liq);
    }

    let size = Decimal::from_str(
        sized
            .get("maximum_size")
            .and_then(Value::as_str)
            .ok_or("Sizing result missing size.")?,
    )
    .map_err(|_| "Sizing result invalid.")?;
    let notional_mid = decimal_value(sized.get("estimated_notional_usd").unwrap_or(&Value::Null))
        .ok_or("Sizing notional is missing.")?;
    let notional = notional_mid * entry_high / mid;
    let planned_loss = decimal_value(
        sized
            .get("planned_price_loss_at_stop_usd")
            .unwrap_or(&Value::Null),
    )
    .ok_or("Sizing risk is missing.")?;
    let unit_multiplier = planned_loss / (size * risk_distance);
    let worst_entry = if side == Side::Long {
        entry_high
    } else {
        entry_low
    };
    let worst_loss = size * unit_multiplier * (worst_entry - stop).abs();
    let risk_cap = equity * profile().risk_per_signal;
    if size <= Decimal::ZERO || worst_loss > risk_cap * Decimal::new(8, 1) {
        return Err(
            "Worst-case entry-zone stop loss exceeds 80% of the 1% paper risk budget.".into(),
        );
    }
    let expires = Utc::now() + Duration::hours(6);
    let pending = PendingSignal {
        id: Uuid::new_v4().to_string(),
        instrument: inst_id.clone(),
        market_type,
        side,
        entry_low,
        entry_high,
        stop,
        target,
        size,
        unit_multiplier,
        notional_usd: notional,
        risk_cap_usd: risk_cap,
        mark,
        expires_at: expires.to_rfc3339(),
        reason: reason.to_owned(),
        leverage: if liquidation.is_some() {
            simulated_leverage
        } else {
            1
        },
        liquidation_price: liquidation,
    };
    let date = local_date();
    let mut ledger =
        PaperLedger::open_default().map_err(|_| "Paper ledger unavailable.".to_string())?;
    ledger
        .stage_guarded(
            &pending,
            equity,
            profile().daily_loss_stop,
            equity * profile().max_open_risk,
            worst_loss,
            notional / Decimal::from(pending.leverage),
            &date,
        )
        .map_err(|error| format!("Paper signal rejected by portfolio gate: {error}"))?;
    Ok(
        json!({"paper_only":true,"order_sent":false,"status":"PENDING","signal_id":pending.id,
        "instrument":inst_id,"market_type":pending.market_type,"side":if side==Side::Long{"LONG"}else{"SHORT"},
        "entry_zone":[entry_low,entry_high],"stop":stop,"target":target,"maximum_size":size,
        "estimated_notional_usd":notional,"simulated_leverage":pending.leverage,
        "estimated_liquidation_price":pending.liquidation_price,"planned_stop_loss_usd":worst_loss,
        "risk_cap_usd":risk_cap,"expires_at_utc":expires.to_rfc3339(),
        "note":"Paper ledger only. No OKX order, transfer, or withdrawal was sent."}),
    )
}

/// Reads only active records from the isolated Rust paper ledger.
pub fn active_records() -> Result<Vec<PaperRecord>, String> {
    let ledger =
        PaperLedger::open_default().map_err(|_| "Paper ledger unavailable.".to_string())?;
    ledger
        .active_trades()
        .map_err(|_| "Paper ledger could not be read.".to_string())
}

/// Formats the most recent local paper-ledger records for Telegram.
pub fn paper_history(limit: usize) -> Result<String, String> {
    let ledger =
        PaperLedger::open_default().map_err(|_| "Paper ledger unavailable.".to_string())?;
    let records = ledger
        .recent_trades(limit.clamp(1, 10))
        .map_err(|_| "Paper ledger could not be read.".to_string())?;
    if records.is_empty() {
        return Ok("📚 RIWAYAT PAPER\nBelum ada trade paper yang tercatat.".into());
    }

    let mut lines = vec![
        format!("📚 RIWAYAT PAPER — {} TERBARU", records.len()),
        "Ledger simulasi lokal; bukan histori order/fill OKX.".into(),
    ];
    for (index, record) in records.iter().enumerate() {
        let trade = &record.trade;
        let side = if trade.side == Side::Long {
            "LONG"
        } else {
            "SHORT"
        };
        let status = format!("{:?}", trade.status).to_ascii_uppercase();
        let timestamp = record
            .closed_at
            .as_deref()
            .or(record.opened_at.as_deref())
            .unwrap_or(&record.expires_at);
        let timestamp = chrono::DateTime::parse_from_rfc3339(timestamp)
            .map(|time| {
                time.with_timezone(&Jakarta)
                    .format("%d %b %H:%M WIB")
                    .to_string()
            })
            .unwrap_or_else(|_| "waktu tidak tersedia".into());
        let entry = trade
            .entry_price
            .map(|price| price.to_string())
            .unwrap_or_else(|| format!("{}–{} (zona)", trade.entry_low, trade.entry_high));
        let exit = record
            .exit_price
            .map(|price| price.to_string())
            .unwrap_or_else(|| "—".into());
        let pnl = record
            .pnl_usd
            .map(|value| format!("{:+.2}", value))
            .unwrap_or_else(|| "belum realized".into());
        lines.push(format!(
            "\n{}. {} • {} {} • {}\nEntry {} → Exit {} • PnL {} USD",
            index + 1,
            timestamp,
            trade.instrument,
            side,
            status,
            entry,
            exit,
            pnl
        ));
    }
    Ok(lines.join("\n"))
}

/// Monitors simulated entries/exits using fresh public OKX prices.
pub fn monitor_paper_trades() -> Result<Value, String> {
    let mut ledger =
        PaperLedger::open_default().map_err(|_| "Paper ledger unavailable.".to_string())?;
    let _operation = ledger.lock_operations().map_err(|_| {
        "Another Rust paper operation is in progress; monitor will retry next cycle.".to_string()
    })?;
    let records = active_records()?;
    let mut instruments: Vec<String> = records.iter().map(|r| r.trade.instrument.clone()).collect();
    instruments.sort();
    instruments.dedup();
    if instruments.is_empty() {
        return Ok(
            json!({"paper_only":true,"instruments_checked":0,"results":[],"order_sent":false}),
        );
    }
    let date = local_date();
    let profile = profile();
    let mut updates = Vec::new();
    let starting = ledger
        .stored_starting_equity()
        .map_err(|_| "Paper starting equity unavailable.".to_string())?
        .ok_or_else(|| {
            "Paper run has not been initialized; monitoring cannot advance paper state.".to_string()
        })?;
    let equity = ledger
        .compounded_equity(starting)
        .map_err(|_| "Paper equity unavailable.".to_string())?;
    let instrument_count = instruments.len();
    for instrument in instruments {
        let price = match okx::fresh_price(&instrument) {
            Ok(value) => value,
            Err(_) => {
                updates.push(json!({"instrument":instrument,"error":"Fresh OKX price unavailable; paper state was not advanced.","fail_closed":true}));
                continue;
            }
        };
        let atr = okx::atr_15m(&instrument, 14).ok().flatten();
        for mut record in records
            .iter()
            .filter(|r| r.trade.instrument == instrument)
            .cloned()
        {
            let observed_at = Utc::now();
            let expired = chrono::DateTime::parse_from_rfc3339(&record.expires_at)
                .map(|expiry| observed_at >= expiry.with_timezone(&Utc))
                .unwrap_or(true);
            record.last_observed_at = Some(observed_at.to_rfc3339());
            let events = record.trade.observe(price, atr, expired, &date, profile);
            let mut daily_delta = Decimal::ZERO;
            let mut event_json = Vec::new();
            for event in events {
                match event {
                    PaperEvent::Filled {
                        fill_price,
                        fee_usd,
                    } => {
                        record.opened_at = Some(Utc::now().to_rfc3339());
                        daily_delta -= fee_usd;
                        event_json.push(json!({"event":"PAPER_FILLED","fill_price":fill_price,"fee_usd":fee_usd}));
                    }
                    PaperEvent::PartialTakeProfit {
                        pnl_usd,
                        daily_pnl_usd,
                    } => {
                        daily_delta += daily_pnl_usd;
                        event_json.push(json!({"event":"PARTIAL_TP1","pnl_usd":pnl_usd}));
                    }
                    PaperEvent::DailyRollover { daily_pnl_usd } => {
                        daily_delta += daily_pnl_usd;
                        event_json
                            .push(json!({"event":"DAILY_ROLLOVER_MARK","pnl_usd":daily_pnl_usd}));
                    }
                    PaperEvent::Closed {
                        reason,
                        exit_price,
                        pnl_usd,
                        daily_pnl_usd,
                    } => {
                        record.closed_at = Some(Utc::now().to_rfc3339());
                        record.exit_price = Some(exit_price);
                        record.pnl_usd = Some(pnl_usd);
                        record.daily_pnl_usd = Some(daily_pnl_usd);
                        record.reason = Some(reason.to_string());
                        daily_delta += daily_pnl_usd;
                        event_json.push(json!({"event":"PAPER_CLOSED","reason":reason,"entry_price":record.trade.entry_price,"exit_price":exit_price,"pnl_usd":pnl_usd,"daily_pnl_usd":daily_pnl_usd}));
                    }
                    PaperEvent::Expired => event_json.push(json!({"event":"EXPIRED"})),
                }
            }
            ledger
                .persist_observation(&record, &date, equity, daily_delta)
                .map_err(|_| "Paper observation could not be committed to SQLite.".to_string())?;
            if !event_json.is_empty() {
                updates.push(json!({"instrument":instrument,"signal_id":record.trade.id,"events":event_json}));
            }
        }
    }
    Ok(
        json!({"paper_only":true,"instruments_checked":instrument_count,"results":updates,
        "note":"Simulated outcomes use observed OKX marks, not executable fills. No order was sent."}),
    )
}

/// Fetches one fresh mark and advances any pending/open entry for that instrument.
pub fn observe_paper_market(inst_id: &str) -> Result<Value, String> {
    let inst_id = inst_id.trim().to_ascii_uppercase();
    let mut ledger =
        PaperLedger::open_default().map_err(|_| "Paper ledger unavailable.".to_string())?;
    let _operation = ledger.lock_operations().map_err(|_| {
        "Another Rust paper operation is in progress; observation was skipped.".to_string()
    })?;
    let records = active_records()?;
    let selected: Vec<PaperRecord> = records
        .into_iter()
        .filter(|r| r.trade.instrument == inst_id)
        .collect();
    if selected.is_empty() {
        return Ok(json!({"paper_only":true,"instrument":inst_id,"events":[],"order_sent":false}));
    }
    let price = okx::fresh_price(&inst_id)
        .map_err(|_| "Fresh OKX price unavailable; paper state was not advanced.".to_string())?;
    let atr = okx::atr_15m(&inst_id, 14).ok().flatten();
    let date = local_date();
    let now = Utc::now();
    let starting = ledger
        .stored_starting_equity()
        .map_err(|_| "Paper starting equity unavailable.".to_string())?
        .ok_or_else(|| "Paper account was not initialized; observation blocked.".to_string())?;
    let equity = ledger
        .compounded_equity(starting)
        .map_err(|_| "Paper equity unavailable.".to_string())?;
    let mut events_json = Vec::new();
    for mut record in selected {
        let expired = chrono::DateTime::parse_from_rfc3339(&record.expires_at)
            .map(|expiry| now >= expiry.with_timezone(&Utc))
            .unwrap_or(true);
        record.last_observed_at = Some(now.to_rfc3339());
        let events = record.trade.observe(price, atr, expired, &date, profile());
        let mut daily_delta = Decimal::ZERO;
        let mut event_json = Vec::new();
        for event in events {
            match event {
                PaperEvent::Filled {
                    fill_price,
                    fee_usd,
                } => {
                    record.opened_at = Some(now.to_rfc3339());
                    daily_delta -= fee_usd;
                    event_json.push(
                        json!({"event":"PAPER_FILLED","fill_price":fill_price,"fee_usd":fee_usd}),
                    );
                }
                PaperEvent::PartialTakeProfit {
                    pnl_usd,
                    daily_pnl_usd,
                } => {
                    daily_delta += daily_pnl_usd;
                    event_json.push(json!({"event":"PARTIAL_TP1","pnl_usd":pnl_usd}));
                }
                PaperEvent::DailyRollover { daily_pnl_usd } => {
                    daily_delta += daily_pnl_usd;
                    event_json.push(json!({"event":"DAILY_ROLLOVER_MARK","pnl_usd":daily_pnl_usd}));
                }
                PaperEvent::Closed {
                    reason,
                    exit_price,
                    pnl_usd,
                    daily_pnl_usd,
                } => {
                    record.closed_at = Some(now.to_rfc3339());
                    record.exit_price = Some(exit_price);
                    record.pnl_usd = Some(pnl_usd);
                    record.daily_pnl_usd = Some(daily_pnl_usd);
                    record.reason = Some(reason.to_string());
                    daily_delta += daily_pnl_usd;
                    event_json.push(json!({"event":"PAPER_CLOSED","reason":reason,"entry_price":record.trade.entry_price,"exit_price":exit_price,"pnl_usd":pnl_usd,"daily_pnl_usd":daily_pnl_usd}));
                }
                PaperEvent::Expired => event_json.push(json!({"event":"EXPIRED"})),
            }
        }
        ledger
            .persist_observation(&record, &date, equity, daily_delta)
            .map_err(|_| "Paper observation could not be committed to SQLite.".to_string())?;
        if !event_json.is_empty() {
            events_json.push(json!({"signal_id":record.trade.id,"instrument":inst_id,"side":if record.trade.side==Side::Long{"LONG"}else{"SHORT"},"events":event_json}));
        }
    }
    Ok(
        json!({"paper_only":true,"instrument":inst_id,"mark_price":price,"events":events_json,
        "note":"Simulation uses observed OKX marks, not executable fills. No order was sent."}),
    )
}

/// Returns compact paper-only account and risk-gate state.
pub fn paper_status() -> Result<Value, String> {
    let profile = profile();
    let account_equity = paper_account_equity()?;
    let mut ledger =
        PaperLedger::open_default().map_err(|_| "Paper ledger unavailable.".to_string())?;
    let equity = ledger
        .compounded_equity(account_equity)
        .map_err(|_| "Paper equity unavailable.".to_string())?;
    let date = local_date();
    let (realized, daily_pnl) = ledger
        .daily_pnl(&date, equity)
        .map_err(|_| "Paper daily PnL unavailable.".to_string())?;
    let daily_start = ledger
        .daily_start_equity(&date, equity)
        .map_err(|_| "Paper daily start equity unavailable.".to_string())?;
    let (open_risk, margin, count) = ledger
        .active_aggregates()
        .map_err(|_| "Paper risk aggregates unavailable.".to_string())?;
    let records = ledger
        .active_trades()
        .map_err(|_| "Paper ledger unavailable.".to_string())?;
    let open: Vec<Value> = records.iter().map(|record| {
        let t = &record.trade;
        json!({"signal_id":t.id,"instrument":t.instrument,"market_type":record.market_type,
            "side":if t.side==Side::Long{"LONG"}else{"SHORT"},"status":format!("{:?}",t.status).to_uppercase(),
            "entry_zone":[t.entry_low,t.entry_high],"entry_price":t.entry_price,"stop":t.stop_price,
            "target":t.target_price,"remaining_size":t.remaining_size,"partial_done":t.partial_done,
            "last_price":t.last_price,"simulated_leverage":t.simulated_leverage,"expires_at_utc":record.expires_at})
    }).collect();
    let open_marks_fresh = records
        .iter()
        .filter(|record| record.trade.status == crate::paper::TradeStatus::Open)
        .all(|record| {
            record.trade.day_mark_date == date
                && record
                    .last_observed_at
                    .as_deref()
                    .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
                    .is_some_and(|observed| {
                        let age = Utc::now() - observed.with_timezone(&Utc);
                        age <= Duration::seconds(180) && age >= Duration::seconds(-30)
                    })
        });
    let daily_limit = daily_start * profile.daily_loss_stop;
    Ok(
        json!({"paper_only":true,"profile":profile.name,"local_date_wib":date,
        "initial_funding_plus_trading_equity_usd":ledger.starting_equity(account_equity).map_err(|_|"Paper account unavailable.")?,
        "current_okx_funding_plus_trading_usd_read_only":account_equity,
        "compounded_paper_equity_usd":equity,"daily_realized_pnl_usd":realized,
        "daily_pnl_usd":daily_pnl,"daily_loss_limit_usd":daily_limit,
        "new_entries_allowed":daily_pnl > -daily_limit && open_marks_fresh,"open_market_marks_fresh":open_marks_fresh,"open_pending_stop_risk_usd":open_risk,
        "aggregate_open_risk_cap_usd":equity*profile.max_open_risk,"virtual_margin_reserved_usd":margin,
        "active_or_pending_count":count,"open_or_pending":open,
        "risk_per_signal_fraction":profile.risk_per_signal,"daily_loss_stop_fraction":profile.daily_loss_stop,
        "max_perpetual_leverage_ceiling":profile.max_leverage,
        "earn_excluded":true,"actual_exchange_funds_moved":false,"order_sent":false}),
    )
}
