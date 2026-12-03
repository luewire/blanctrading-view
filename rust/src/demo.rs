//! OKX Demo-only automated 4H/1H perpetual trader.

use std::str::FromStr;
use std::thread;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use chrono_tz::Asia::Jakarta;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::demo_ledger::{DemoLedger, DemoTrade, OpenDemoTrade};
use crate::demo_okx::{self, DemoError};
use crate::demo_sizing::{
    DAILY_LOSS_LIMIT, MAX_OPEN_RISK, MAX_POSITIONS, SizeError, round_bracket_prices, size_order,
};
use crate::demo_strategy::{self, Analysis, EntrySignal, WATCHLIST};
use crate::indicators::Candle;
use crate::risk::Side;

const HOUR_MS: i64 = 3_600_000;
const FOUR_HOURS_MS: i64 = 4 * HOUR_MS;
const MAX_ENTRY_DELAY_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Clone)]
struct MarketAnalysis {
    analysis: Analysis,
    h1: Vec<Candle>,
    h4: Vec<Candle>,
}

fn decimal(value: &Value, key: &str) -> Option<Decimal> {
    value
        .get(key)
        .and_then(Value::as_str)
        .and_then(|raw| Decimal::from_str(raw).ok())
}

fn side_label(side: Side) -> &'static str {
    match side {
        Side::Long => "LONG",
        Side::Short => "SHORT",
    }
}

fn direction_from_position(position: &Value) -> Option<&'static str> {
    let size = decimal(position, "pos")?;
    if size > Decimal::ZERO {
        Some("long")
    } else if size < Decimal::ZERO {
        Some("short")
    } else {
        None
    }
}

fn parse_order_id(value: &Value) -> Option<String> {
    value
        .get("ordId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn hash_id(prefix: &str, material: &str) -> String {
    let digest = Sha256::digest(material.as_bytes());
    let mut hex = String::with_capacity(20);
    for byte in digest.iter().take(9) {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("{prefix}{hex}")
}

fn signal_identity(signal: &EntrySignal) -> (String, String, String) {
    let material = format!(
        "{}:{}:{}",
        signal.instrument,
        side_label(signal.side),
        signal.candle_timestamp_ms
    );
    (
        hash_id("s", &material),
        hash_id("o", &material),
        hash_id("a", &material),
    )
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn parse_candle_close(candles: &[Candle], timeframe_ms: i64, now: i64) -> Option<Candle> {
    candles
        .iter()
        .rev()
        .find(|candle| {
            candle.confirmed
                && candle.timestamp_ms + timeframe_ms <= now
                && now - (candle.timestamp_ms + timeframe_ms) <= MAX_ENTRY_DELAY_MS
        })
        .copied()
}

fn latest_closed(candles: &[Candle]) -> Option<Candle> {
    candles
        .iter()
        .rev()
        .find(|candle| candle.confirmed)
        .copied()
}

fn fetch_market_analysis(instrument: &str) -> Result<MarketAnalysis, DemoError> {
    let h4 = demo_okx::candles(instrument, "4H", 300)?;
    let h1 = demo_okx::candles(instrument, "1H", 100)?;
    let analysis = demo_strategy::analyze(instrument, &h4, &h1);
    Ok(MarketAnalysis { analysis, h1, h4 })
}

fn display_status(market: &MarketAnalysis) -> String {
    let a = &market.analysis;
    let trend = match a.trend {
        Some(demo_strategy::Trend::Up) => "TREND NAIK",
        Some(demo_strategy::Trend::Down) => "TREND TURUN",
        None => "TREN BELUM LOLOS",
    };
    let metrics = match (a.ema50_4h, a.ema200_4h, a.adx14_4h) {
        (Some(fast), Some(slow), Some(adx)) => {
            format!("EMA50/200 4H {fast}/{slow}, ADX14 {adx:.1}")
        }
        _ => "indikator 4H belum lengkap".into(),
    };
    match &a.signal {
        Some(signal) => format!(
            "{} — {} | {} | entry close {}",
            a.instrument,
            side_label(signal.side),
            metrics,
            signal.signal_close
        ),
        None => format!("{} — {} | {} | {}", a.instrument, trend, metrics, a.status),
    }
}

fn candle_is_recent(candle: Candle, timeframe_ms: i64, now: i64, maximum_age_ms: i64) -> bool {
    let closed_at = candle.timestamp_ms + timeframe_ms;
    closed_at <= now && now - closed_at <= maximum_age_ms
}

pub fn check() -> Result<String, String> {
    let now = now_ms();
    let mut lines = vec![format!(
        "📊 ANALISIS OKX DEMO | {}",
        Utc::now()
            .with_timezone(&Jakarta)
            .format("%d %b %Y %H:%M WIB")
    )];
    lines.push("Metode: Trend 4H (EMA50/200 + ADX14) • pullback EMA20 1H + candle tertutup".into());
    let mut valid_until = "tidak diketahui".to_owned();
    let mut has_market_error = false;
    for instrument in WATCHLIST {
        match fetch_market_analysis(instrument) {
            Ok(market) => {
                let current_h1 = parse_candle_close(&market.h1, HOUR_MS, now);
                let current_h4 = latest_closed(&market.h4).filter(|candle| {
                    candle_is_recent(
                        *candle,
                        FOUR_HOURS_MS,
                        now,
                        FOUR_HOURS_MS + MAX_ENTRY_DELAY_MS,
                    )
                });
                if let Some(close) = latest_closed(&market.h1) {
                    if let Some(expiry) =
                        DateTime::from_timestamp_millis(close.timestamp_ms + HOUR_MS * 2)
                    {
                        valid_until = expiry
                            .with_timezone(&Jakarta)
                            .format("%d %b %H:%M WIB")
                            .to_string();
                    }
                }
                if let Some(signal) = &market.analysis.signal {
                    if current_h1.map(|candle| candle.timestamp_ms)
                        != Some(signal.candle_timestamp_ms)
                        || current_h4.is_none()
                    {
                        lines.push(format!("{} — {} terdeteksi pada candle lama; sinyal kedaluwarsa, jangan entry.", instrument, side_label(signal.side)));
                        continue;
                    }
                    if let Ok((bid, ask)) = demo_okx::best_bid_ask(instrument) {
                        let Some(meta) = demo_okx::instrument(instrument).ok() else {
                            lines.push(format!(
                                "{} — setup ada, metadata kontrak gagal; tidak valid untuk entry.",
                                instrument
                            ));
                            continue;
                        };
                        let entry = match signal.side {
                            Side::Long => ask,
                            Side::Short => bid,
                        };
                        if let Some((raw_sl, raw_tp)) =
                            demo_strategy::stop_and_target(signal.side, entry, signal.atr_1h)
                        {
                            if let Some((sl, tp)) =
                                round_bracket_prices(signal.side, raw_sl, raw_tp, meta.tick_sz)
                            {
                                lines.push(format!("{} — {} | Entry ~{} • SL {} • TP {} | EMA20 1H {} | ADX14 4H {:.1}",
                                    instrument, side_label(signal.side), entry, sl, tp, signal.ema20_1h, signal.adx14_4h));
                            } else {
                                lines.push(format!("{} — setup ditolak; harga SL/TP tidak valid setelah pembulatan tick.", instrument));
                            }
                        } else {
                            lines.push(format!(
                                "{} — setup ada, tetapi jarak stop tidak valid.",
                                instrument
                            ));
                        }
                    } else {
                        lines.push(format!(
                            "{} — setup ada, tetapi order book tidak tersedia; jangan entry.",
                            instrument
                        ));
                    }
                } else if current_h1.is_none() || current_h4.is_none() {
                    lines.push(format!(
                        "{} — candle 1H/4H kedaluwarsa; analisis tidak dipakai untuk entry.",
                        instrument
                    ));
                } else {
                    lines.push(display_status(&market));
                }
            }
            Err(_) => {
                has_market_error = true;
                lines.push(format!(
                    "{} — data tidak tersedia; setup diabaikan.",
                    instrument
                ));
            }
        }
    }
    lines.push(format!("Batas entry sinyal: maksimal 5 menit sesudah candle 1H tutup; hasil pasar ini berlaku sampai candle 1H berikutnya tutup ({valid_until})."));
    if has_market_error {
        lines.push("⚠️ Sebagian data gagal dimuat; tidak dianggap sebagai sinyal.".into());
    }
    lines.push("Analisis ini tidak mengirim order. Eksekusi hanya melalui OKX Demo.".into());
    let report = lines.join("\n");
    Ok(report)
}

pub fn send_check() -> Result<(), String> {
    crate::telegram::send_report(&check()?)
}

fn is_zero_position(position: &Value) -> bool {
    decimal(position, "pos").is_none_or(|size| size.is_zero())
}

fn reconcile_closed_positions(
    ledger: &DemoLedger,
    remote_positions: &[Value],
) -> Result<(), String> {
    let open = ledger.open_trades()?;
    for trade in open {
        let remote = remote_positions.iter().find(|position| {
            position.get("instId").and_then(Value::as_str) == Some(trade.instrument.as_str())
                && !is_zero_position(position)
        });
        if remote.is_some() {
            continue;
        }
        let history = demo_okx::positions_history(&trade.instrument)
            .map_err(|_| "Could not reconcile a closed OKX Demo position.".to_string())?;
        let match_history = history.iter().find(|item| {
            if item.get("instId").and_then(Value::as_str) != Some(trade.instrument.as_str())
                || item.get("direction").and_then(Value::as_str) != Some(trade.direction.as_str())
            {
                return false;
            }
            let same_pos = trade
                .position_id
                .as_deref()
                .is_some_and(|id| item.get("posId").and_then(Value::as_str) == Some(id));
            let opened = item
                .get("cTime")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<i64>().ok());
            same_pos
                || opened.is_some_and(|timestamp| {
                    let trade_time = DateTime::parse_from_rfc3339(&trade.opened_at)
                        .ok()
                        .map(|t| t.timestamp_millis());
                    trade_time.is_some_and(|opened_at| (timestamp - opened_at).abs() < 120_000)
                })
        });
        let Some(history) = match_history else {
            continue;
        };
        let number = |key: &str| decimal(history, key).unwrap_or(Decimal::ZERO);
        let closed_ms = history
            .get("uTime")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or_else(now_ms);
        let closed_at = DateTime::from_timestamp_millis(closed_ms)
            .unwrap_or_else(Utc::now)
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        let exit = decimal(history, "closeAvgPx")
            .or_else(|| decimal(history, "markPx"))
            .unwrap_or(trade.entry_price);
        let net = decimal(history, "realizedPnl").unwrap_or_else(|| {
            number("pnl")
                + number("fee")
                + number("fundingFee")
                + number("liqPenalty")
                + number("settledPnl")
        });
        let reason = match history.get("type").and_then(Value::as_str) {
            Some("3") => "LIQUIDATION",
            Some("4") => "PARTIAL_LIQUIDATION",
            Some("5") => "ADL_PARTIAL",
            Some("6") => "ADL_EXIT",
            _ if trade.direction == "long" && exit >= trade.target_price => "TAKE_PROFIT",
            _ if trade.direction == "long" && exit <= trade.stop_price => "STOP_LOSS",
            _ if trade.direction == "short" && exit <= trade.target_price => "TAKE_PROFIT",
            _ if trade.direction == "short" && exit >= trade.stop_price => "STOP_LOSS",
            _ => "EXCHANGE_EXIT",
        };
        ledger.close_trade(
            &trade.signal_id,
            trade.position_id.as_deref(),
            &closed_at,
            exit,
            number("pnl"),
            number("fee"),
            number("fundingFee"),
            net,
            reason,
        )?;
        let r = if trade.risk_usd > Decimal::ZERO {
            net / trade.risk_usd
        } else {
            Decimal::ZERO
        };
        let message = format!(
            "📣 OKX DEMO — POSISI SELESAI: {reason}\n{} — {}\nExit ~{}\nPnL bersih {:+.4} USDT ({:+.2}R)\nFee {:+.4} • Funding {:+.4}\nTidak ada transaksi Live.",
            trade.instrument,
            trade.direction.to_uppercase(),
            exit,
            net,
            r,
            number("fee"),
            number("fundingFee")
        );
        let _ = crate::telegram::send_report(&message);
    }
    Ok(())
}

fn position_snapshot<'a>(positions: &'a [Value], instrument: &str) -> Option<&'a Value> {
    positions.iter().find(|position| {
        position.get("instId").and_then(Value::as_str) == Some(instrument)
            && !is_zero_position(position)
    })
}

fn ensure_demo_mode() -> Result<(), String> {
    let config = demo_okx::account_config()
        .map_err(|_| "Could not verify OKX Demo account mode.".to_string())?;
    if config.get("posMode").and_then(Value::as_str) != Some("net_mode") {
        return Err(
            "OKX Demo account is not in one-way/net position mode; no orders were sent.".into(),
        );
    }
    Ok(())
}

fn tracked_open_risk(
    ledger_open: &[OpenDemoTrade],
    exchange_positions: &[Value],
) -> Result<(Decimal, usize), String> {
    let active: Vec<_> = exchange_positions
        .iter()
        .filter(|position| !is_zero_position(position))
        .collect();
    if active.len() != ledger_open.len() {
        return Err(
            "Untracked or unreconciled OKX Demo position found; new entries are blocked.".into(),
        );
    }
    let mut risk = Decimal::ZERO;
    for position in &active {
        if position.get("mgnMode").and_then(Value::as_str) != Some("cross")
            || position.get("posSide").and_then(Value::as_str) != Some("net")
            || decimal(position, "lever")
                .is_none_or(|leverage| leverage > Decimal::from(crate::demo_sizing::MAX_LEVERAGE))
        {
            return Err(
                "An open position does not match cross/net mode or the 10x leverage cap; new entries are blocked.".into(),
            );
        }
        let inst = position.get("instId").and_then(Value::as_str).unwrap_or("");
        let direction = direction_from_position(position)
            .ok_or("Could not determine open position direction.")?;
        let tracked = ledger_open
            .iter()
            .find(|trade| trade.instrument == inst && trade.direction == direction)
            .ok_or(
                "An open OKX Demo position is not in the bot ledger; new entries are blocked.",
            )?;
        let size = decimal(position, "pos").unwrap_or(Decimal::ZERO).abs();
        if size != tracked.contracts {
            return Err(
                "Exchange position size differs from the bot ledger; new entries are blocked."
                    .into(),
            );
        }
        risk += tracked.risk_usd;
    }
    Ok((risk, active.len()))
}

fn has_full_bracket(
    algo: &Value,
    expected_client_id: &str,
    expected_stop: Decimal,
    expected_target: Decimal,
) -> bool {
    algo.get("algoClOrdId").and_then(Value::as_str) == Some(expected_client_id)
        && algo.get("state").and_then(Value::as_str) == Some("effective")
        && decimal(algo, "tpTriggerPx") == Some(expected_target)
        && decimal(algo, "slTriggerPx") == Some(expected_stop)
        && algo.get("tpTriggerPxType").and_then(Value::as_str) == Some("mark")
        && algo.get("slTriggerPxType").and_then(Value::as_str) == Some("mark")
}

fn position_id(positions: &[Value], inst: &str) -> Option<String> {
    position_snapshot(positions, inst)
        .and_then(|position| position.get("posId").and_then(Value::as_str))
        .map(str::to_owned)
}

fn entry_notification(trade: &DemoTrade) -> String {
    format!(
        "🟢 OKX DEMO — ORDER TERISI\n{} — {}\nEntry {} • SL {} • TP {}\nUkuran {} kontrak • risiko terhitung ${:.4} ({:.2}%) • leverage maks 10x\nBracket TP/SL terpasang di exchange. Tidak ada order Live.",
        trade.instrument,
        trade.direction.to_uppercase(),
        trade.entry_price,
        trade.stop_price,
        trade.target_price,
        trade.contracts,
        trade.risk_usd,
        trade.risk_usd / trade.equity_before * Decimal::from(100u32)
    )
}

fn make_filled_trade(
    signal: &EntrySignal,
    signal_id: String,
    client_order_id: String,
    algo_client_id: String,
    order_id: Option<String>,
    positions: &[Value],
    contracts: Decimal,
    entry_price: Decimal,
    risk_usd: Decimal,
    equity_before: Decimal,
    opened_at: String,
    contract_value: Decimal,
    stop_price: Decimal,
    target_price: Decimal,
) -> DemoTrade {
    let direction = match signal.side {
        Side::Long => "long",
        Side::Short => "short",
    };
    DemoTrade {
        signal_id,
        client_order_id,
        algo_client_id,
        order_id,
        position_id: position_id(positions, &signal.instrument),
        instrument: signal.instrument.clone(),
        direction: direction.to_owned(),
        contracts,
        contract_value,
        leverage: crate::demo_sizing::MAX_LEVERAGE,
        entry_price,
        stop_price,
        target_price,
        risk_usd,
        equity_before,
        opened_at,
        adx_4h: signal.adx14_4h,
        trend_gap_pct: if signal.ema200_4h > Decimal::ZERO {
            (signal.ema50_4h - signal.ema200_4h).abs() * Decimal::from(100u32) / signal.ema200_4h
        } else {
            Decimal::ZERO
        },
        pullback_atr: if signal.atr_1h > Decimal::ZERO {
            (signal.signal_close - signal.ema20_1h).abs() / signal.atr_1h
        } else {
            Decimal::ZERO
        },
    }
}

fn safe_close_request(
    ledger: &DemoLedger,
    trade: &DemoTrade,
    size: Decimal,
    reason: &str,
) -> Result<String, String> {
    ledger.update_intent(&trade.signal_id, "SAFE_CLOSE", reason)?;
    demo_okx::close_reduce_only(&trade.instrument, &trade.direction, size)
        .map(|_| "reduce-only close order accepted; awaiting exchange confirmation".to_owned())
        .map_err(|_| "reduce-only close request failed; entries remain halted".to_owned())
}

fn pending_reduce_only_close(instrument: &str) -> Result<bool, String> {
    let orders = demo_okx::pending_orders()
        .map_err(|_| "Could not check for an existing reduce-only close order.".to_owned())?;
    Ok(orders.iter().any(|order| {
        order.get("instId").and_then(Value::as_str) == Some(instrument)
            && (order.get("reduceOnly").and_then(Value::as_str) == Some("true")
                || order.get("reduceOnly").and_then(Value::as_bool) == Some(true))
    }))
}

fn order_detail_with_retry(
    instrument: &str,
    order_id: Option<&str>,
    client_order_id: &str,
) -> Option<Value> {
    for attempt in 0..3 {
        if let Some(order_id) = order_id {
            if let Ok(order) = demo_okx::order(instrument, order_id) {
                return Some(order);
            }
        }
        if let Ok(order) = demo_okx::order_by_client_id(instrument, client_order_id) {
            return Some(order);
        }
        if attempt < 2 {
            thread::sleep(Duration::from_millis(300));
        }
    }
    None
}

fn run_entry(
    ledger: &DemoLedger,
    signal: &EntrySignal,
    current_open_risk: Decimal,
    open_position_count: usize,
) -> Result<Option<String>, String> {
    if open_position_count >= MAX_POSITIONS {
        return Ok(Some(format!(
            "{} dilewati: batas dua posisi sudah tercapai.",
            signal.instrument
        )));
    }
    let direction = match signal.side {
        Side::Long => "long",
        Side::Short => "short",
    };
    let open = demo_okx::positions()
        .map_err(|_| "Could not refresh Demo positions before entry.".to_string())?;
    if position_snapshot(&open, &signal.instrument).is_some() {
        return Ok(Some(format!(
            "{} dilewati: pair sudah memiliki posisi terbuka.",
            signal.instrument
        )));
    }
    let (signal_id, client_order_id, algo_client_id) = signal_identity(signal);
    if ledger.signal_seen(&signal_id)? {
        return Ok(None);
    }
    let balance = demo_okx::balance()
        .map_err(|_| "Could not refresh OKX Demo account equity before entry.".to_string())?;
    let current_equity = demo_okx::account_equity_usdt(&balance)
        .map_err(|_| "OKX Demo USDT equity is missing or invalid.".to_string())?;
    let available_equity = demo_okx::available_equity_usdt(&balance)
        .map_err(|_| "OKX Demo available equity is missing or invalid.".to_string())?;
    let day = Utc::now().format("%Y-%m-%d").to_string();
    let start_equity = ledger.set_daily_start_equity(&day, current_equity)?;
    let daily_pnl = current_equity - start_equity;
    let daily_limit = start_equity * DAILY_LOSS_LIMIT;
    if daily_pnl <= -daily_limit {
        if !ledger.daily_stop_notified(&day)? {
            let message = format!(
                "⛔ OKX DEMO — BATAS RUGI HARIAN\nPnL equity hari UTC: {:+.4} USDT\nBatas: -{:.4} USDT (6% dari equity awal hari). Entry baru berhenti sampai hari UTC berikutnya; bracket posisi terbuka tetap aktif.",
                daily_pnl, daily_limit
            );
            let _ = crate::telegram::send_report(&message);
            ledger.mark_daily_stop_notified(&day)?;
        }
        return Ok(Some(
            "Batas rugi harian tercapai; entry baru dihentikan.".into(),
        ));
    }
    let metadata = demo_okx::instrument(&signal.instrument)
        .map_err(|_| "Could not load current OKX contract specifications.".to_string())?;
    let (bid, ask) = demo_okx::best_bid_ask(&signal.instrument)
        .map_err(|_| "Order book is unavailable; entry skipped.".to_string())?;
    let taker_fee = demo_okx::fee_rate(&signal.instrument)
        .map_err(|_| "Could not read the Demo account taker fee rate.".to_string())?;
    let funding = demo_okx::funding_rate(&signal.instrument)
        .map_err(|_| "Could not read the current funding rate.".to_string())?;
    let sized = size_order(
        current_equity,
        available_equity,
        &metadata,
        signal.side,
        bid,
        ask,
        signal.atr_1h,
        taker_fee,
        funding,
    )
    .map_err(|error| match error {
        SizeError::BelowMinimum => {
            "Rounded contract size is below OKX minSz; no order sent.".to_string()
        }
        SizeError::RiskTooHigh => {
            "Rounded stop risk exceeds 2.5% of equity; no order sent.".to_string()
        }
        SizeError::InsufficientMargin => {
            "Available Demo equity is insufficient at 10x maximum leverage.".to_string()
        }
        SizeError::NoBookLiquidity => "Order book is invalid or stale; no order sent.".to_string(),
        SizeError::StopInvalid => "Rounded SL/TP prices are invalid; no order sent.".to_string(),
        SizeError::InvalidInput => {
            "Instrument or sizing data is invalid; no order sent.".to_string()
        }
    })?;
    if sized.risk_usd > current_equity * crate::demo_sizing::MAX_SINGLE_RISK {
        return Err("Post-rounding risk exceeded the hard 2.5% limit; order rejected.".into());
    }
    if current_open_risk + sized.risk_usd > current_equity * MAX_OPEN_RISK {
        return Ok(Some(format!(
            "{} dilewati: total risiko terbuka akan melewati 4% equity.",
            signal.instrument
        )));
    }

    let actual_1h = demo_okx::candles(&signal.instrument, "1H", 5)
        .map_err(|_| "Could not refresh the entry candle.".to_string())?;
    let fresh = parse_candle_close(&actual_1h, HOUR_MS, now_ms())
        .is_some_and(|candle| candle.timestamp_ms == signal.candle_timestamp_ms);
    if !fresh {
        return Ok(Some(format!(
            "{} dilewati: sinyal 1H sudah melewati jendela entry 5 menit.",
            signal.instrument
        )));
    }

    demo_okx::set_cross_leverage(&signal.instrument)
        .map_err(|_| "Could not set/verify 10x maximum cross leverage in OKX Demo.".to_string())?;
    ledger.record_intent(
        &signal_id,
        &client_order_id,
        &signal.instrument,
        "SUBMITTING",
        &signal.rationale,
    )?;
    let order_side = if signal.side == Side::Long {
        "buy"
    } else {
        "sell"
    };
    let response = demo_okx::request_order(&json!({
        "instId":signal.instrument,
        "tdMode":"cross",
        "side":order_side,
        "ordType":"fok",
        "px":sized.limit_price.normalize().to_string(),
        "sz":sized.contracts.normalize().to_string(),
        "clOrdId":client_order_id,
        "tag":"blancdemo",
        "attachAlgoOrds":[{
            "attachAlgoClOrdId":algo_client_id,
            "tpTriggerPx":sized.take_profit_price.normalize().to_string(),
            "tpTriggerPxType":"mark",
            "tpOrdPx":"-1",
            "slTriggerPx":sized.stop_price.normalize().to_string(),
            "slTriggerPxType":"mark",
            "slOrdPx":"-1"
        }]
    }))
    .map_err(|_| {
        let _ = ledger.update_intent(
            &signal_id,
            "UNKNOWN",
            "Submission result uncertain; idempotency guard remains active",
        );
        "OKX Demo order result is unknown; new entry remains blocked pending reconciliation."
            .to_string()
    })?;
    if response
        .get("sCode")
        .and_then(Value::as_str)
        .is_some_and(|code| code != "0")
    {
        let message = response
            .get("sMsg")
            .and_then(Value::as_str)
            .unwrap_or("exchange rejected order");
        ledger.update_intent(&signal_id, "REJECTED", "Exchange rejected order")?;
        return Ok(Some(format!(
            "{}: OKX Demo menolak order ({}).",
            signal.instrument, message
        )));
    }
    let order_id = parse_order_id(&response);
    let Some(order) =
        order_detail_with_retry(&signal.instrument, order_id.as_deref(), &client_order_id)
    else {
        let positions = demo_okx::positions().unwrap_or_default();
        if let Some(position) = position_snapshot(&positions, &signal.instrument)
            .filter(|position| direction_from_position(position) == Some(direction))
        {
            let filled = decimal(position, "pos").unwrap_or(Decimal::ZERO).abs();
            let average = decimal(position, "avgPx").unwrap_or(sized.entry_reference);
            let risk_actual = filled * metadata.ct_val * (average - sized.stop_price).abs()
                + filled * metadata.ct_val * average * sized.estimated_cost_fraction;
            let trade = make_filled_trade(
                signal,
                signal_id,
                client_order_id,
                algo_client_id,
                order_id,
                &positions,
                filled,
                average,
                risk_actual,
                current_equity,
                Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
                metadata.ct_val,
                sized.stop_price,
                sized.take_profit_price,
            );
            ledger.save_open_trade(&trade)?;
            let status = safe_close_request(
                ledger,
                &trade,
                filled,
                "Order detail was unavailable; position found and safe close requested",
            )?;
            return Err(format!(
                "{} fill could not be reconciled from its order; {status}.",
                signal.instrument
            ));
        }
        ledger.update_intent(
            &signal_id,
            "UNKNOWN",
            "Submission accepted but fill could not be reconciled; manual reconciliation required",
        )?;
        return Err(
            "OKX Demo order fill is unknown; new entries are blocked pending reconciliation."
                .into(),
        );
    };
    let state = order.get("state").and_then(Value::as_str).unwrap_or("");
    let filled = decimal(&order, "accFillSz").unwrap_or(Decimal::ZERO);
    if filled <= Decimal::ZERO {
        if state == "canceled" {
            ledger.update_intent(&signal_id, "NOT_FILLED", "FOK was canceled without a fill")?;
            return Ok(Some(format!(
                "{} tidak terisi pada batas slippage; tidak ada posisi dibuka.",
                signal.instrument
            )));
        }
        ledger.update_intent(
            &signal_id,
            "UNKNOWN",
            "Order state/fill is inconsistent; manual reconciliation required",
        )?;
        return Err("OKX Demo returned an inconsistent FOK status; entries are blocked.".into());
    }
    let positions = demo_okx::positions().unwrap_or_default();
    let average = decimal(&order, "avgPx")
        .or_else(|| {
            position_snapshot(&positions, &signal.instrument)
                .and_then(|position| decimal(position, "avgPx"))
        })
        .unwrap_or(sized.entry_reference);
    let risk_actual = filled * metadata.ct_val * (average - sized.stop_price).abs()
        + filled * metadata.ct_val * average * sized.estimated_cost_fraction;
    let opened_at = order
        .get("fillTime")
        .and_then(Value::as_str)
        .and_then(|ts| ts.parse::<i64>().ok())
        .and_then(DateTime::from_timestamp_millis)
        .or_else(|| {
            order
                .get("cTime")
                .and_then(Value::as_str)
                .and_then(|ts| ts.parse::<i64>().ok())
                .and_then(DateTime::from_timestamp_millis)
        })
        .unwrap_or_else(Utc::now)
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    let trade = make_filled_trade(
        signal,
        signal_id,
        client_order_id,
        algo_client_id.clone(),
        order_id.or_else(|| parse_order_id(&order)),
        &positions,
        filled,
        average,
        risk_actual,
        current_equity,
        opened_at,
        metadata.ct_val,
        sized.stop_price,
        sized.take_profit_price,
    );
    // Persist every exchange fill before bracket checks or any emergency action.
    ledger.save_open_trade(&trade)?;
    if state != "filled" || filled != sized.contracts {
        let status = safe_close_request(
            ledger,
            &trade,
            filled,
            "FOK did not produce the exact requested fill; safe close required",
        )?;
        return Err(format!(
            "{} was only partially or inconsistently filled; {status}.",
            signal.instrument
        ));
    }
    if risk_actual > current_equity * crate::demo_sizing::MAX_SINGLE_RISK
        || current_open_risk + risk_actual > current_equity * MAX_OPEN_RISK
    {
        let status = safe_close_request(
            ledger,
            &trade,
            filled,
            "Actual fill exceeded post-fill risk limit; safe close required",
        )?;
        return Err(format!(
            "{} post-fill risk exceeded the configured cap; {status}.",
            signal.instrument
        ));
    }
    let mut bracket = None;
    for _ in 0..3 {
        if let Ok(Some(algo)) = demo_okx::algo_by_client_id(&algo_client_id) {
            if has_full_bracket(
                &algo,
                &algo_client_id,
                sized.stop_price,
                sized.take_profit_price,
            ) {
                bracket = Some(algo);
                break;
            }
        }
        thread::sleep(Duration::from_millis(250));
    }
    if bracket.is_none() {
        let status = safe_close_request(
            ledger,
            &trade,
            filled,
            "Attached TP/SL was not confirmed; safe close required",
        )?;
        return Err(format!(
            "{} fill has no confirmed attached TP/SL; {status} and entries halted.",
            trade.instrument,
        ));
    }
    let _ = crate::telegram::send_report(&entry_notification(&trade));
    Ok(None)
}

pub fn cycle() -> Result<(), String> {
    demo_config_guard()?;
    ensure_demo_mode()?;
    let ledger = DemoLedger::open_default()?;
    let positions =
        demo_okx::positions().map_err(|_| "Could not read OKX Demo positions.".to_string())?;
    reconcile_closed_positions(&ledger, &positions)?;
    let ledger_open = ledger.open_trades()?;
    let positions =
        demo_okx::positions().map_err(|_| "Could not refresh OKX Demo positions.".to_string())?;
    if ledger.has_unresolved_intents()? {
        return Err(
            "An order submission has an unknown result; entries remain halted for manual reconciliation."
                .into(),
        );
    }
    let (mut open_risk, mut open_count) = tracked_open_risk(&ledger_open, &positions)?;
    for trade in &ledger_open {
        if position_snapshot(&positions, &trade.instrument).is_some() {
            if ledger.intent_state(&trade.signal_id)?.as_deref() == Some("SAFE_CLOSE") {
                if pending_reduce_only_close(&trade.instrument)? {
                    return Err(format!(
                        "{} safe-close order is still pending; no duplicate close was sent.",
                        trade.instrument
                    ));
                }
                let position =
                    position_snapshot(&positions, &trade.instrument).expect("checked above");
                let size = decimal(position, "pos").unwrap_or(Decimal::ZERO).abs();
                let status = safe_close_request(
                    &ledger,
                    &DemoTrade {
                        signal_id: trade.signal_id.clone(),
                        client_order_id: String::new(),
                        algo_client_id: trade.algo_client_id.clone(),
                        order_id: None,
                        position_id: trade.position_id.clone(),
                        instrument: trade.instrument.clone(),
                        direction: trade.direction.clone(),
                        contracts: size,
                        contract_value: trade.contract_value,
                        leverage: crate::demo_sizing::MAX_LEVERAGE,
                        entry_price: trade.entry_price,
                        stop_price: trade.stop_price,
                        target_price: trade.target_price,
                        risk_usd: trade.risk_usd,
                        equity_before: trade.equity_before,
                        opened_at: trade.opened_at.clone(),
                        adx_4h: trade.adx_4h,
                        trend_gap_pct: trade.trend_gap_pct,
                        pullback_atr: trade.pullback_atr,
                    },
                    size,
                    "Retry safe close while an unprotected Demo position remains open",
                )?;
                return Err(format!(
                    "{} still has an emergency-close position; {status}. New entries are halted.",
                    trade.instrument
                ));
            }
            let bracket = demo_okx::algo_by_client_id(&trade.algo_client_id).map_err(|_| {
                "Could not verify attached protection on an open Demo position.".to_string()
            })?;
            if !bracket.as_ref().is_some_and(|algo| {
                has_full_bracket(
                    algo,
                    &trade.algo_client_id,
                    trade.stop_price,
                    trade.target_price,
                )
            }) {
                let position =
                    position_snapshot(&positions, &trade.instrument).expect("checked above");
                let size = decimal(position, "pos").unwrap_or(Decimal::ZERO).abs();
                let status = safe_close_request(
                    &ledger,
                    &DemoTrade {
                        signal_id: trade.signal_id.clone(),
                        client_order_id: String::new(),
                        algo_client_id: trade.algo_client_id.clone(),
                        order_id: None,
                        position_id: trade.position_id.clone(),
                        instrument: trade.instrument.clone(),
                        direction: trade.direction.clone(),
                        contracts: size,
                        contract_value: trade.contract_value,
                        leverage: crate::demo_sizing::MAX_LEVERAGE,
                        entry_price: trade.entry_price,
                        stop_price: trade.stop_price,
                        target_price: trade.target_price,
                        risk_usd: trade.risk_usd,
                        equity_before: trade.equity_before,
                        opened_at: trade.opened_at.clone(),
                        adx_4h: trade.adx_4h,
                        trend_gap_pct: trade.trend_gap_pct,
                        pullback_atr: trade.pullback_atr,
                    },
                    size,
                    "TP/SL bracket verification failed; safe close required",
                )?;
                return Err(format!(
                    "{} has no confirmed TP/SL bracket; {status}. Entries are halted.",
                    trade.instrument,
                ));
            }
        }
    }
    let open_algos = demo_okx::open_algos()
        .map_err(|_| "Could not verify active Demo protection orders.".to_string())?;
    for algo in &open_algos {
        let instrument = algo.get("instId").and_then(Value::as_str).unwrap_or("");
        let known = ledger_open.iter().any(|trade| {
            trade.instrument == instrument
                && trade.algo_client_id
                    == algo
                        .get("algoClOrdId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
        });
        if !known {
            return Err(
                "Untracked active OKX Demo algorithmic order found; entries are blocked.".into(),
            );
        }
    }
    let pending = demo_okx::pending_orders()
        .map_err(|_| "Could not verify pending OKX Demo orders.".to_string())?;
    if !pending.is_empty() {
        return Err("Unexpected pending OKX Demo order found; new entries are blocked.".into());
    }
    let balance =
        demo_okx::balance().map_err(|_| "Could not read OKX Demo trading equity.".to_string())?;
    let equity = demo_okx::account_equity_usdt(&balance)
        .map_err(|_| "OKX Demo USDT equity is missing or invalid.".to_string())?;
    let day = Utc::now().format("%Y-%m-%d").to_string();
    let start_equity = ledger.set_daily_start_equity(&day, equity)?;
    let daily_pnl = equity - start_equity;
    let daily_limit = start_equity * DAILY_LOSS_LIMIT;
    if daily_pnl <= -daily_limit {
        if !ledger.daily_stop_notified(&day)? {
            let message = format!(
                "⛔ OKX DEMO — BATAS RUGI HARIAN\nPnL equity hari UTC: {:+.4} USDT\nBatas: -{:.4} USDT (6% dari equity awal hari). Entry baru berhenti sampai hari UTC berikutnya; bracket posisi terbuka tetap aktif.",
                daily_pnl, daily_limit
            );
            let _ = crate::telegram::send_report(&message);
            ledger.mark_daily_stop_notified(&day)?;
        }
        return Ok(());
    }
    if open_risk > equity * MAX_OPEN_RISK {
        return Err(
            "Existing tracked risk exceeds the 4% equity cap; new entries are blocked.".into(),
        );
    }

    let now = now_ms();
    let learner = crate::demo_learning::Learner::train(&ledger.learning_samples()?);
    for instrument in WATCHLIST {
        let market = match fetch_market_analysis(instrument) {
            Ok(market) => market,
            Err(_) => continue,
        };
        let Some(signal) = market.analysis.signal else {
            continue;
        };
        if !learner.allows(crate::demo_learning::Features {
            adx_4h: signal.adx14_4h,
            trend_gap_pct: if signal.ema200_4h > Decimal::ZERO {
                (signal.ema50_4h - signal.ema200_4h).abs() * Decimal::from(100u32)
                    / signal.ema200_4h
            } else {
                Decimal::ZERO
            },
            pullback_atr: if signal.atr_1h > Decimal::ZERO {
                (signal.signal_close - signal.ema20_1h).abs() / signal.atr_1h
            } else {
                Decimal::ZERO
            },
        }) {
            eprintln!(
                "Demo learner blocked {}: historical low-ADX net R is negative ({} samples).",
                instrument, learner.samples
            );
            continue;
        }
        let Some(recent_h1) = parse_candle_close(&market.h1, HOUR_MS, now) else {
            continue;
        };
        if recent_h1.timestamp_ms != signal.candle_timestamp_ms {
            continue;
        }
        let Some(recent_h4) = latest_closed(&market.h4) else {
            continue;
        };
        if !candle_is_recent(
            recent_h4,
            FOUR_HOURS_MS,
            now,
            FOUR_HOURS_MS + MAX_ENTRY_DELAY_MS,
        ) {
            continue;
        }
        match run_entry(&ledger, &signal, open_risk, open_count) {
            Ok(Some(note)) => eprintln!("Demo cycle: {note}"),
            Ok(None) => {
                let refreshed_positions = demo_okx::positions()
                    .map_err(|_| "Could not refresh Demo positions after order.".to_string())?;
                let refreshed_open = ledger.open_trades()?;
                (open_risk, open_count) = tracked_open_risk(&refreshed_open, &refreshed_positions)?;
            }
            Err(error) => {
                let message = format!("⚠️ OKX DEMO — entry dihentikan: {error}");
                let _ = crate::telegram::send_report(&message);
                return Err(error);
            }
        }
    }
    let scorecard = ledger.export_scorecard()?;
    if ledger.closed_trade_count()? >= 150 && !ledger.milestone_sent("closed-trades-150")? {
        if crate::telegram::send_document(&scorecard,
            "Scorecard 150+ closed trades OKX Demo. Data hasil bursa Demo; belum mengaktifkan Live.").is_ok() {
            ledger.mark_milestone_sent("closed-trades-150")?;
        }
    }
    Ok(())
}

fn demo_config_guard() -> Result<(), String> {
    crate::demo_config::load().map(|_| ()).map_err(|_| {
        "OKX Demo Trading credentials are missing or unsafe; no order can be sent.".into()
    })
}

pub fn status() -> Result<String, String> {
    let configured = crate::demo_config::load().is_ok();
    let ledger = DemoLedger::open_default()?;
    let count = ledger.closed_trade_count()?;
    let open = ledger.open_trades()?.len();
    Ok(format!(
        "OKX Demo strategy: {}\nClosed Demo trades: {} / 150\nLearner: {} ({} eligible closed trades; warm-up {}); mean net R {}\nTracked open positions: {}\nRisk/trade: 2% • max positions: 2 • total risk: 4% • daily stop: 6% UTC • leverage max: 10x\nLive trading route: unavailable.",
        if configured {
            "credentials are present"
        } else {
            "credentials not configured"
        },
        count,
        if count >= crate::demo_learning::WARMUP_TRADES
            && crate::demo_learning::Learner::train(&ledger.learning_samples()?)
                .split
                .is_some()
        {
            "filtering historically weak setup branch"
        } else {
            "warm-up / no filter"
        },
        ledger.learning_samples()?.len(),
        crate::demo_learning::WARMUP_TRADES,
        crate::demo_learning::Learner::train(&ledger.learning_samples()?).mean_net_r,
        open
    ))
}

pub fn export_scorecard() -> Result<std::path::PathBuf, String> {
    DemoLedger::open_default()?.export_scorecard()
}

pub fn send_scorecard() -> Result<(), String> {
    let ledger = DemoLedger::open_default()?;
    let path = ledger.export_scorecard()?;
    crate::telegram::send_document(&path, "OKX Demo forward-test scorecard. No Live trading.")
}

#[allow(dead_code)]
fn _rounding_error_to_text(error: SizeError) -> &'static str {
    match error {
        SizeError::InvalidInput => "invalid sizing input",
        SizeError::NoBookLiquidity => "unavailable book",
        SizeError::StopInvalid => "invalid stop or target",
        SizeError::BelowMinimum => "below minimum contract size",
        SizeError::RiskTooHigh => "risk limit exceeded",
        SizeError::InsufficientMargin => "insufficient margin",
    }
}
