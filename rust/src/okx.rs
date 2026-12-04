//! Public, read-only OKX market-data transport.
//! TLS continues to validate `openapi.okx.com` even when connecting to a
//! fallback IP address, matching the Python transport's hostname safeguards.

use reqwest::Url;
use reqwest::header::HeaderMap;
use std::collections::HashSet;
use std::net::{SocketAddr, ToSocketAddrs};
use std::str::FromStr;
use std::sync::OnceLock;
use std::time::Duration;

use chrono::Utc;
use rust_decimal::Decimal;
use serde_json::Value;
use thiserror::Error;

const HOST: &str = "openapi.okx.com";
const BASE: &str = "https://openapi.okx.com";
const FALLBACK_IPS: [&str; 3] = ["104.26.4.165", "104.26.5.165", "172.67.71.221"];

#[derive(Debug, Error)]
pub enum OkxError {
    #[error("invalid OKX public endpoint")]
    InvalidEndpoint,
    #[error("OKX returned HTTP status {0}")]
    ApiHttp(u16),
    #[error("OKX API error {code}: {message}")]
    ApiRejected { code: String, message: String },
    #[error("OKX network request failed ({0})")]
    Connection(&'static str),
    #[error("invalid OKX response")]
    InvalidResponse,
}

/// GET a public v5 endpoint. The path is restricted to the public API prefix.
pub fn public_get(path: &str, params: &[(&str, &str)]) -> Result<Vec<Value>, OkxError> {
    get_json(path, params, HeaderMap::new())
}

pub fn fresh_price(inst_id: &str) -> Result<Decimal, OkxError> {
    let (path, params, field) = if inst_id.ends_with("-USDT-SWAP") {
        (
            "/api/v5/public/mark-price",
            vec![("instType", "SWAP"), ("instId", inst_id)],
            "markPx",
        )
    } else {
        ("/api/v5/market/ticker", vec![("instId", inst_id)], "last")
    };
    let rows = public_get(path, &params)?;
    let row = rows
        .iter()
        .find(|item| item.get("instId").and_then(Value::as_str) == Some(inst_id))
        .ok_or(OkxError::InvalidResponse)?;
    let raw = row
        .get(field)
        .and_then(Value::as_str)
        .ok_or(OkxError::InvalidResponse)?;
    let stamp = row
        .get("ts")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or(OkxError::InvalidResponse)?;
    let age = Utc::now().timestamp_millis() - stamp;
    if !(-5_000..=30_000).contains(&age) {
        return Err(OkxError::InvalidResponse);
    }
    Decimal::from_str(raw)
        .ok()
        .filter(|price| *price > Decimal::ZERO)
        .ok_or(OkxError::InvalidResponse)
}

pub fn position_tier(inst_id: &str, size: &str) -> Result<Value, OkxError> {
    let family = inst_id
        .strip_suffix("-SWAP")
        .ok_or(OkxError::InvalidEndpoint)?;
    let rows = public_get(
        "/api/v5/public/position-tiers",
        &[
            ("instType", "SWAP"),
            ("uly", family),
            ("tdMode", "isolated"),
        ],
    )?;
    let size = Decimal::from_str(size).map_err(|_| OkxError::InvalidResponse)?;
    rows.into_iter()
        .find(|row| {
            let min = row
                .get("minSz")
                .and_then(Value::as_str)
                .and_then(|v| Decimal::from_str(v).ok());
            let max = row
                .get("maxSz")
                .and_then(Value::as_str)
                .and_then(|v| Decimal::from_str(v).ok());
            matches!((min,max),(Some(a),Some(b)) if a<=size && size<=b)
        })
        .ok_or(OkxError::InvalidResponse)
}

pub fn atr_15m(inst_id: &str, period: usize) -> Result<Option<Decimal>, OkxError> {
    let period = period.clamp(2, 100);
    let limit = (period + 2).to_string();
    let rows = public_get(
        "/api/v5/market/candles",
        &[("instId", inst_id), ("bar", "15m"), ("limit", &limit)],
    )?;
    let mut bars: Vec<(i64, Decimal, Decimal, Decimal)> = rows
        .iter()
        .filter_map(|row| {
            let c = row.as_array()?;
            if c.len() < 9 || c[8].as_str() != Some("1") {
                return None;
            }
            Some((
                c[0].as_str()?.parse().ok()?,
                Decimal::from_str(c[2].as_str()?).ok()?,
                Decimal::from_str(c[3].as_str()?).ok()?,
                Decimal::from_str(c[4].as_str()?).ok()?,
            ))
        })
        .collect();
    bars.sort_by_key(|b| b.0);
    if bars.len() < period + 1 {
        return Ok(None);
    }
    let ranges: Vec<Decimal> = bars
        .windows(2)
        .map(|w| {
            let (_, _, _, prev_close) = w[0];
            let (_, high, low, _) = w[1];
            (high - low)
                .max((high - prev_close).abs())
                .max((low - prev_close).abs())
        })
        .collect();
    let slice = &ranges[ranges.len() - period..];
    Ok(Some(
        slice.iter().copied().sum::<Decimal>() / Decimal::from(period),
    ))
}

pub fn get_json(
    path: &str,
    params: &[(&str, &str)],
    headers: HeaderMap,
) -> Result<Vec<Value>, OkxError> {
    if !path.starts_with("/api/v5/") || path.starts_with("//") || path.contains("..") {
        return Err(OkxError::InvalidEndpoint);
    }
    let mut url = Url::parse(&format!("{BASE}{path}")).map_err(|_| OkxError::InvalidEndpoint)?;
    if !params.is_empty() {
        url.query_pairs_mut().extend_pairs(params.iter().copied());
    }
    let clients = http_clients();
    if clients.is_empty() {
        return Err(OkxError::Connection("DNS resolution"));
    }
    let mut last_error = "network connection";
    for client in clients {
        match client.get(url.clone()).headers(headers.clone()).send() {
            Ok(response) => {
                let status = response.status().as_u16();
                let body: Value = response.json().map_err(|_| {
                    if (200..300).contains(&status) {
                        OkxError::InvalidResponse
                    } else {
                        OkxError::ApiHttp(status)
                    }
                })?;
                if body.get("code").and_then(Value::as_str) != Some("0") {
                    let code = body
                        .get("code")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_owned();
                    let message = safe_api_message(&code).to_owned();
                    return Err(OkxError::ApiRejected { code, message });
                }
                if !(200..300).contains(&status) {
                    return Err(OkxError::ApiHttp(status));
                }
                return body
                    .get("data")
                    .and_then(Value::as_array)
                    .cloned()
                    .ok_or(OkxError::InvalidResponse);
            }
            Err(error) => {
                last_error = if error.is_timeout() {
                    "timeout"
                } else if error.is_connect() {
                    "connect/TLS"
                } else {
                    "request"
                }
            }
        }
    }
    Err(OkxError::Connection(last_error))
}

fn safe_api_message(code: &str) -> &'static str {
    match code {
        "50101" => "API key environment mismatch",
        "50102" => "request timestamp expired",
        "50105" => "API passphrase rejected",
        "50110" => "API key IP whitelist rejected",
        "50111" | "50119" => "API key rejected",
        "50112" => "request timestamp invalid",
        "50113" => "request signature rejected",
        "50114" => "API authorization rejected",
        "50120" => "API key lacks permission",
        _ => "request rejected",
    }
}

fn http_clients() -> &'static [reqwest::blocking::Client] {
    static CLIENTS: OnceLock<Vec<reqwest::blocking::Client>> = OnceLock::new();
    CLIENTS.get_or_init(|| {
        connect_addresses()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|address| {
                reqwest::blocking::Client::builder()
                    .https_only(true)
                    .timeout(Duration::from_secs(12))
                    .connect_timeout(Duration::from_secs(5))
                    .resolve_to_addrs(HOST, &[address])
                    .build()
                    .ok()
            })
            .collect()
    })
}

fn connect_addresses() -> Result<Vec<SocketAddr>, OkxError> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    if let Ok(addresses) = (HOST, 443).to_socket_addrs() {
        for address in addresses {
            if seen.insert(address.ip()) {
                result.push(SocketAddr::new(address.ip(), 0));
            }
        }
    }
    for fallback in FALLBACK_IPS {
        let ip = fallback
            .parse()
            .map_err(|_| OkxError::Connection("fallback address"))?;
        if seen.insert(ip) {
            result.push(SocketAddr::new(ip, 0));
        }
    }
    if result.is_empty() {
        return Err(OkxError::Connection("no resolved addresses"));
    }
    Ok(result)
}
