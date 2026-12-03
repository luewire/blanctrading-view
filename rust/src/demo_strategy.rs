//! Fixed-watchlist, deterministic 4H/1H trend-following signal rules.

use rust_decimal::Decimal;

use crate::indicators::{Candle, adx, atr, ema};
use crate::risk::Side;

pub const WATCHLIST: [&str; 6] = [
    "SOL-USDT-SWAP",
    "XRP-USDT-SWAP",
    "DOGE-USDT-SWAP",
    "SUI-USDT-SWAP",
    "LINK-USDT-SWAP",
    "AVAX-USDT-SWAP",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trend {
    Up,
    Down,
}

#[derive(Debug, Clone)]
pub struct EntrySignal {
    pub instrument: String,
    pub side: Side,
    pub candle_timestamp_ms: i64,
    pub signal_close: Decimal,
    pub atr_1h: Decimal,
    pub ema20_1h: Decimal,
    pub ema50_4h: Decimal,
    pub ema200_4h: Decimal,
    pub adx14_4h: Decimal,
    pub rationale: String,
}

#[derive(Debug, Clone)]
pub struct Analysis {
    pub instrument: String,
    pub trend: Option<Trend>,
    pub ema50_4h: Option<Decimal>,
    pub ema200_4h: Option<Decimal>,
    pub adx14_4h: Option<Decimal>,
    pub signal: Option<EntrySignal>,
    pub status: &'static str,
}

fn confirmed(candles: &[Candle]) -> Vec<Candle> {
    candles
        .iter()
        .copied()
        .filter(|candle| candle.confirmed)
        .collect()
}

pub fn analyze(instrument: &str, h4: &[Candle], h1: &[Candle]) -> Analysis {
    let h4 = confirmed(h4);
    let h1 = confirmed(h1);
    let mut analysis = Analysis {
        instrument: instrument.to_owned(),
        trend: None,
        ema50_4h: None,
        ema200_4h: None,
        adx14_4h: None,
        signal: None,
        status: "Data candle tertutup belum cukup.",
    };
    let closes4h: Vec<_> = h4.iter().map(|candle| candle.close).collect();
    let ema50 = ema(&closes4h, 50).last().copied().flatten();
    let ema200 = ema(&closes4h, 200).last().copied().flatten();
    let adx_now = adx(&h4, 14).last().copied().flatten();
    analysis.ema50_4h = ema50;
    analysis.ema200_4h = ema200;
    analysis.adx14_4h = adx_now;
    let (Some(ema50), Some(ema200), Some(adx_now)) = (ema50, ema200, adx_now) else {
        return analysis;
    };
    if adx_now <= Decimal::from(25u32) {
        analysis.status = "Sideways: ADX 4H tidak melewati 25.";
        return analysis;
    }
    let trend = if ema50 > ema200 {
        Trend::Up
    } else if ema50 < ema200 {
        Trend::Down
    } else {
        analysis.status = "EMA50 dan EMA200 4H belum memberi arah.";
        return analysis;
    };
    analysis.trend = Some(trend);
    if h1.len() < 30 {
        analysis.status = "Data 1H tertutup belum cukup untuk EMA20/ATR14.";
        return analysis;
    }
    let closes1h: Vec<_> = h1.iter().map(|candle| candle.close).collect();
    let ema20 = ema(&closes1h, 20).last().copied().flatten();
    let atr14 = atr(&h1, 14).last().copied().flatten();
    let (Some(ema20), Some(atr14)) = (ema20, atr14) else {
        analysis.status = "Data 1H tertutup belum cukup untuk EMA20/ATR14.";
        return analysis;
    };
    let Some(last) = h1.last() else {
        return analysis;
    };
    let tolerance = atr14 * Decimal::new(25, 2);
    let signal_side = match trend {
        Trend::Up
            if (last.low - ema20).abs() <= tolerance
                && last.close > ema20
                && last.close > last.open =>
        {
            Some(Side::Long)
        }
        Trend::Down
            if (last.high - ema20).abs() <= tolerance
                && last.close < ema20
                && last.close < last.open =>
        {
            Some(Side::Short)
        }
        _ => None,
    };
    if let Some(side) = signal_side {
        let rationale = format!(
            "Trend {:?} 4H (EMA50 {}, EMA200 {}, ADX14 {}); pantulan 1H di EMA20 {} dengan ATR14 {}.",
            trend, ema50, ema200, adx_now, ema20, atr14
        );
        analysis.signal = Some(EntrySignal {
            instrument: instrument.to_owned(),
            side,
            candle_timestamp_ms: last.timestamp_ms,
            signal_close: last.close,
            atr_1h: atr14,
            ema20_1h: ema20,
            ema50_4h: ema50,
            ema200_4h: ema200,
            adx14_4h: adx_now,
            rationale,
        });
        analysis.status = "Setup memenuhi aturan deterministik.";
    } else {
        analysis.status = "Belum ada pullback dan pantulan 1H yang terkonfirmasi.";
    }
    analysis
}

pub fn stop_and_target(side: Side, entry: Decimal, atr_1h: Decimal) -> Option<(Decimal, Decimal)> {
    if entry <= Decimal::ZERO || atr_1h <= Decimal::ZERO {
        return None;
    }
    let distance = (atr_1h * Decimal::new(15, 1)).max(entry * Decimal::new(15, 3));
    match side {
        Side::Long => Some((entry - distance, entry + distance * Decimal::from(2u32))),
        Side::Short => Some((entry + distance, entry - distance * Decimal::from(2u32))),
    }
}
