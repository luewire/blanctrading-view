//! Public OKX market scanner and technical summaries for the AI report.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use chrono_tz::Asia::Jakarta;
use serde_json::{Value, json};

use crate::okx::public_get;

const TIMEFRAMES: [&str; 3] = ["15m", "1H", "4H"];
const STABLES: [&str; 8] = [
    "USDT", "USDC", "USDE", "DAI", "TUSD", "FDUSD", "USDD", "PYUSD",
];
const SPECIAL: [(&str, &str); 3] = [
    ("ANTHROPIC", "ANTUSDT Perp (Anthropic)"),
    ("XAU", "XAUUSDT Perp (Gold)"),
    ("XAG", "XAGUSDT Perp (Silver)"),
];

fn rate_limit() {
    static LAST: OnceLock<Mutex<Instant>> = OnceLock::new();
    let last = LAST.get_or_init(|| Mutex::new(Instant::now() - Duration::from_secs(1)));
    if let Ok(mut at) = last.lock() {
        let remaining = Duration::from_millis(110).saturating_sub(at.elapsed());
        if !remaining.is_zero() {
            thread::sleep(remaining);
        }
        *at = Instant::now();
    }
}

fn get(path: &str, params: &[(&str, &str)]) -> Result<Vec<Value>, String> {
    rate_limit();
    public_get(path, params).map_err(|_| format!("OKX data unavailable at {path}"))
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.parse::<f64>().ok())
        .filter(|n| n.is_finite())
}

fn field_number(v: &Value, name: &str) -> Option<f64> {
    number(v.get(name)?)
}

fn fmt(value: Option<f64>, digits: usize) -> String {
    let Some(value) = value else {
        return "n/a".into();
    };
    let mut s = format!("{value:.digits$}");
    while s.contains('.') && s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    s
}

fn ema(values: &[f64], period: usize) -> Option<f64> {
    if values.len() < period {
        return None;
    }
    let alpha = 2.0 / (period as f64 + 1.0);
    let mut current = values[..period].iter().sum::<f64>() / period as f64;
    for value in &values[period..] {
        current = alpha * value + (1.0 - alpha) * current;
    }
    Some(current)
}

fn rsi(values: &[f64], period: usize) -> Option<f64> {
    if values.len() <= period {
        return None;
    }
    let changes: Vec<f64> = values.windows(2).map(|w| w[1] - w[0]).collect();
    let mut gain = changes[..period].iter().map(|x| x.max(0.0)).sum::<f64>() / period as f64;
    let mut loss = changes[..period].iter().map(|x| (-x).max(0.0)).sum::<f64>() / period as f64;
    for delta in &changes[period..] {
        gain = (gain * (period as f64 - 1.0) + delta.max(0.0)) / period as f64;
        loss = (loss * (period as f64 - 1.0) + (-delta).max(0.0)) / period as f64;
    }
    Some(if loss == 0.0 {
        if gain == 0.0 { 50.0 } else { 100.0 }
    } else {
        100.0 - 100.0 / (1.0 + gain / loss)
    })
}

fn candle_summary(inst_id: &str, bar: &str) -> Value {
    let rows = match get(
        "/api/v5/market/candles",
        &[("instId", inst_id), ("bar", bar), ("limit", "100")],
    ) {
        Ok(rows) => rows,
        Err(error) => return json!({"error": error}),
    };
    let mut candles = Vec::<(i64, f64, f64, f64, f64, f64)>::new();
    for row in rows {
        let Some(c) = row.as_array() else { continue };
        if c.len() < 9 || c[8].as_str() != Some("1") {
            continue;
        }
        let parsed = (|| {
            Some((
                c[0].as_str()?.parse::<i64>().ok()?,
                number(&c[1])?,
                number(&c[2])?,
                number(&c[3])?,
                number(&c[4])?,
                number(&c[5])?,
            ))
        })();
        if let Some(candle) = parsed {
            candles.push(candle);
        }
    }
    candles.sort_by_key(|c| c.0);
    if candles.len() < 30 {
        return json!({"insufficient_bars": candles.len()});
    }
    let closes: Vec<f64> = candles.iter().map(|c| c.4).collect();
    let recent = &candles[candles.len().saturating_sub(50)..];
    let high = recent.iter().map(|c| c.2).fold(f64::NEG_INFINITY, f64::max);
    let low = recent.iter().map(|c| c.3).fold(f64::INFINITY, f64::min);
    let span = high - low;
    let volume_window = &candles[candles.len() - 21..candles.len() - 1];
    let avg_volume = volume_window.iter().map(|c| c.5).sum::<f64>() / volume_window.len() as f64;
    let last = candles[candles.len() - 1];
    let prior = candles[candles.len() - 2].4;
    let as_of = DateTime::<Utc>::from_timestamp_millis(last.0)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    let fib = |ratio: f64, from_high: bool| {
        if from_high {
            high - span * ratio
        } else {
            low + span * ratio
        }
    };
    json!({
        "bar": bar,
        "as_of_utc": as_of,
        "close": last.4,
        "change_pct": if prior != 0.0 { Some((last.4/prior-1.0)*100.0) } else { None },
        "ema20": ema(&closes,20), "ema50": ema(&closes,50), "rsi14": rsi(&closes,14),
        "swing_high_50": high, "swing_low_50": low,
        "fib_retrace_from_high": {"0.382": fib(0.382,true), "0.5": fib(0.5,true), "0.618": fib(0.618,true)},
        "fib_retrace_from_low": {"0.382": fib(0.382,false), "0.5": fib(0.5,false), "0.618": fib(0.618,false)},
        "volume_vs_20bar_avg": if avg_volume != 0.0 { Some(last.5/avg_volume) } else { None },
        "completed_bars": candles.len()
    })
}

fn change(last: Option<f64>, open: Option<f64>) -> Option<f64> {
    match (last, open) {
        (Some(last), Some(open)) if open > 0.0 => Some((last / open - 1.0) * 100.0),
        _ => None,
    }
}

fn turnover_by_type(inst_type: &str, ticker: &Value) -> f64 {
    let amount = field_number(ticker, "volCcy24h").unwrap_or(0.0);
    if inst_type == "SPOT" {
        amount
    } else {
        amount * field_number(ticker, "last").unwrap_or(0.0)
    }
}

fn instrument_candidate(
    inst: &Value,
    ticker: &Value,
    inst_type: &str,
    label: String,
    mark: Option<&Value>,
) -> Value {
    let last = field_number(ticker, "last").unwrap_or(0.0);
    let bid = field_number(ticker, "bidPx");
    let ask = field_number(ticker, "askPx");
    let mid = match (bid, ask) {
        (Some(b), Some(a)) if b > 0.0 && a > 0.0 => Some((b + a) / 2.0),
        _ => None,
    };
    let spread = match (bid, ask, mid) {
        (Some(b), Some(a), Some(m)) if a >= b && m > 0.0 => Some((a - b) / m * 100.0),
        _ => None,
    };
    let inst_id = inst
        .get("instId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    json!({
        "inst_id":inst_id, "inst_type":inst_type, "label":label,
        "category":inst.get("instCategory").and_then(Value::as_str).unwrap_or(""),
        "last":last,
        "change_24h_pct":change(Some(last),field_number(ticker,"open24h")),
        "turnover_24h_usdt":turnover_by_type(inst_type,ticker), "spread_pct":spread,
        "ticker_ts":ticker.get("ts").unwrap_or(&Value::Null),
        "mark_price":mark.and_then(|m|field_number(m,"markPx")),
        "mark_price_ts":mark.and_then(|m|m.get("ts")).unwrap_or(&Value::Null)
    })
}

fn mark_map() -> HashMap<String, Value> {
    get("/api/v5/public/mark-price", &[("instType", "SWAP")])
        .unwrap_or_default()
        .into_iter()
        .filter_map(|item| Some((item.get("instId")?.as_str()?.to_owned(), item)))
        .collect()
}

fn select_instruments(top: usize) -> Result<Vec<Value>, String> {
    let mut selected = Vec::<Value>::new();
    for inst_type in ["SPOT", "SWAP"] {
        let instruments = get("/api/v5/public/instruments", &[("instType", inst_type)])?;
        let tickers = get("/api/v5/market/tickers", &[("instType", inst_type)])?;
        let ticker_map: HashMap<String, Value> = tickers
            .into_iter()
            .filter_map(|t| Some((t.get("instId")?.as_str()?.to_owned(), t)))
            .collect();
        let marks = if inst_type == "SWAP" {
            mark_map()
        } else {
            HashMap::new()
        };
        let mut eligible = Vec::new();
        for inst in &instruments {
            if inst.get("state").and_then(Value::as_str) != Some("live") {
                continue;
            }
            let Some(id) = inst.get("instId").and_then(Value::as_str) else {
                continue;
            };
            let Some(ticker) = ticker_map.get(id) else {
                continue;
            };
            let label = if inst_type == "SPOT" {
                let base = inst
                    .get("baseCcy")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if inst.get("quoteCcy").and_then(Value::as_str) != Some("USDT")
                    || STABLES.contains(&base)
                {
                    continue;
                }
                id.replace("-USDT", "/USDT Spot")
            } else {
                if !id.ends_with("-USDT-SWAP") {
                    continue;
                }
                format!("{}USDT Perp", id.trim_end_matches("-USDT-SWAP"))
            };
            if field_number(ticker, "last").unwrap_or(0.0) <= 0.0 {
                continue;
            }
            eligible.push(instrument_candidate(
                inst,
                ticker,
                inst_type,
                label,
                marks.get(id),
            ));
        }
        eligible.sort_by(|a, b| {
            field_number(b, "turnover_24h_usdt")
                .unwrap_or(0.0)
                .total_cmp(&field_number(a, "turnover_24h_usdt").unwrap_or(0.0))
        });
        selected.extend(eligible.into_iter().take(top));

        if inst_type == "SWAP" {
            for (base, label) in SPECIAL {
                let found = instruments.iter().find(|i| {
                    i.get("state").and_then(Value::as_str) == Some("live")
                        && i.get("instId").and_then(Value::as_str).is_some_and(|id| {
                            id.starts_with(&format!("{base}-")) && id.ends_with("-USDT-SWAP")
                        })
                });
                let Some(inst) = found else {
                    selected.push(json!({"inst_id":format!("{base}-USDT-SWAP"),"inst_type":"SWAP","label":label,"unavailable":true}));
                    continue;
                };
                let id = inst
                    .get("instId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let Some(ticker) = ticker_map.get(id) else {
                    selected.push(
                        json!({"inst_id":id,"inst_type":"SWAP","label":label,"unavailable":true}),
                    );
                    continue;
                };
                selected.retain(|c| c.get("inst_id").and_then(Value::as_str) != Some(id));
                selected.push(instrument_candidate(
                    inst,
                    ticker,
                    "SWAP",
                    label.to_owned(),
                    marks.get(id),
                ));
            }
        }
    }
    Ok(selected)
}

fn derivatives_context(inst_id: &str) -> Value {
    let funding = get("/api/v5/public/funding-rate", &[("instId", inst_id)])
        .ok()
        .and_then(|v| v.into_iter().next());
    let oi = get(
        "/api/v5/public/open-interest",
        &[("instType", "SWAP"), ("instId", inst_id)],
    )
    .ok()
    .and_then(|v| v.into_iter().next());
    json!({"funding_rate":funding.as_ref().and_then(|v|field_number(v,"fundingRate")),
        "open_interest":{"contracts":oi.as_ref().and_then(|v|field_number(v,"oi")),
        "base_currency":oi.as_ref().and_then(|v|field_number(v,"oiCcy"))}})
}

fn render_candidate(item: &Value) -> Vec<String> {
    let label = item
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("Unknown");
    let typ = item.get("inst_type").and_then(Value::as_str).unwrap_or("?");
    let id = item.get("inst_id").and_then(Value::as_str).unwrap_or("?");
    if item.get("unavailable").and_then(Value::as_bool) == Some(true) {
        return vec![format!(
            "{label} | unavailable: instrument is not live or ticker data is missing."
        )];
    }
    let mut lines = vec![
        format!("{label} | {typ} | OKX ID: {id}"),
        format!(
            "  Last: {} | 24h: {}% | 24h turnover≈{} USDT | spread: {}%",
            fmt(field_number(item, "last"), 6),
            fmt(field_number(item, "change_24h_pct"), 2),
            fmt(field_number(item, "turnover_24h_usdt"), 0),
            fmt(field_number(item, "spread_pct"), 3)
        ),
    ];
    if typ == "SWAP" {
        lines.push(format!(
            "  Mark price: {} | mark timestamp UTC(ms): {}",
            fmt(field_number(item, "mark_price"), 6),
            item.get("mark_price_ts")
                .and_then(Value::as_str)
                .unwrap_or("unavailable")
        ));
    }
    let Some(timeframes) = item.get("timeframes").and_then(Value::as_object) else {
        return lines;
    };
    for timeframe in TIMEFRAMES {
        let Some(summary) = timeframes.get(timeframe) else {
            continue;
        };
        if let Some(error) = summary.get("error").and_then(Value::as_str) {
            lines.push(format!("  {timeframe}: DATA ERROR — {error}"));
            continue;
        }
        if let Some(count) = summary.get("insufficient_bars").and_then(Value::as_u64) {
            lines.push(format!(
                "  {timeframe}: insufficient completed candle data ({count} bars; need 30)."
            ));
            continue;
        }
        let fibh = summary.get("fib_retrace_from_high").unwrap_or(&Value::Null);
        let fibl = summary.get("fib_retrace_from_low").unwrap_or(&Value::Null);
        lines.push(format!("  {timeframe}: as-of {} close={} change={}% EMA20={} EMA50={} RSI14={} swing50=[{}, {}] volume/20bar={}x",
            summary.get("as_of_utc").and_then(Value::as_str).unwrap_or("n/a"),fmt(field_number(summary,"close"),6),
            fmt(field_number(summary,"change_pct"),3),fmt(field_number(summary,"ema20"),6),fmt(field_number(summary,"ema50"),6),
            fmt(field_number(summary,"rsi14"),2),fmt(field_number(summary,"swing_low_50"),6),fmt(field_number(summary,"swing_high_50"),6),
            fmt(field_number(summary,"volume_vs_20bar_avg"),2)));
        lines.push(format!(
            "    Fib retrace from high 38.2/50/61.8={}/{}/{}; from low={}/{}/{}",
            fmt(field_number(fibh, "0.382"), 6),
            fmt(field_number(fibh, "0.5"), 6),
            fmt(field_number(fibh, "0.618"), 6),
            fmt(field_number(fibl, "0.382"), 6),
            fmt(field_number(fibl, "0.5"), 6),
            fmt(field_number(fibl, "0.618"), 6)
        ));
    }
    if let Some(ctx) = item.get("derivatives_context") {
        let oi = ctx.get("open_interest").unwrap_or(&Value::Null);
        lines.push(format!(
            "  Perp context: funding_rate_raw={} open_interest={} contracts",
            fmt(field_number(ctx, "funding_rate"), 8),
            fmt(field_number(oi, "contracts"), 2)
        ));
    }
    lines
}

pub fn scan_market(top_per_market: usize) -> Result<String, String> {
    if !(1..=10).contains(&top_per_market) {
        return Err("top_per_market must be an integer from 1 to 10.".into());
    }
    let mut items = select_instruments(top_per_market)?;
    for item in &mut items {
        if item.get("unavailable").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(id) = item
            .get("inst_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            continue;
        };
        let mut tfs = serde_json::Map::new();
        for timeframe in TIMEFRAMES {
            tfs.insert(timeframe.into(), candle_summary(&id, timeframe));
        }
        item["timeframes"] = Value::Object(tfs);
        if item.get("inst_type").and_then(Value::as_str) == Some("SWAP") {
            item["derivatives_context"] = derivatives_context(&id);
        }
    }
    let now = Utc::now().with_timezone(&Jakarta).to_rfc3339();
    let mut lines=vec!["OKX PUBLIC MARKET SCAN — DATA ONLY, NO ACCOUNT OR ORDER ACCESS".into(),
        format!("Scan time (Asia/Jakarta): {now}"),
        format!("Universe: top {top_per_market} active USDT spot + top {top_per_market} active USDT swaps by 24h turnover,"),
        "plus XAGUSDT Perp (Silver), XAUUSDT Perp (Gold), and ANTUSDT Perp (Anthropic) when live.".into(),
        format!("Candidates returned: {}. Candles include completed bars only; current partial bars are excluded.",items.len()),
        "Indicator values and Fibonacci levels are descriptive measurements, not standalone trade instructions.".into(),
        "A DATA ERROR means analysis for that timeframe is unavailable; never describe it as a completed NO TRADE analysis.".into(),String::new()];
    for item in &items {
        lines.extend(render_candidate(item));
    }
    Ok(lines.join("\n"))
}
