//! Signed OKX Demo Trading API. The production trading profile is not supported.

use std::str::FromStr;
use std::sync::OnceLock;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{SecondsFormat, Utc};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::Url;
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::redirect::Policy;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::Sha256;
use thiserror::Error;

use crate::demo_config::{self, DemoCredentials};
use crate::indicators::Candle;
use crate::okx::public_get;

type HmacSha256 = Hmac<Sha256>;
const BASE: &str = "https://openapi.okx.com";

#[derive(Debug, Error)]
pub enum DemoError {
    #[error("OKX Demo credentials are unavailable or unsafe")]
    Credentials,
    #[error("invalid OKX API path")]
    InvalidPath,
    #[error("OKX Demo request failed")]
    Transport,
    #[error("OKX Demo returned an unsuccessful response: {0}")]
    Api(String),
    #[error("OKX Demo response is malformed")]
    Response,
    #[error("OKX public market data is unavailable")]
    Market,
}

fn client() -> Result<&'static Client, DemoError> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .https_only(true)
                .redirect(Policy::none())
                .timeout(Duration::from_secs(12))
                .connect_timeout(Duration::from_secs(5))
                .build()
                .map_err(|_| "client".to_owned())
        })
        .as_ref()
        .map_err(|_| DemoError::Transport)
}

fn auth_headers(
    credentials: &DemoCredentials,
    method: &str,
    request_path: &str,
    body: &str,
) -> Result<HeaderMap, DemoError> {
    let timestamp = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let payload = format!("{timestamp}{method}{request_path}{body}");
    let mut mac = HmacSha256::new_from_slice(credentials.secret_key.as_bytes())
        .map_err(|_| DemoError::Credentials)?;
    mac.update(payload.as_bytes());
    let signature = STANDARD.encode(mac.finalize().into_bytes());
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert("x-simulated-trading", HeaderValue::from_static("1"));
    for (name, value) in [
        ("OK-ACCESS-KEY", credentials.api_key.as_str()),
        ("OK-ACCESS-SIGN", signature.as_str()),
        ("OK-ACCESS-TIMESTAMP", timestamp.as_str()),
        ("OK-ACCESS-PASSPHRASE", credentials.passphrase.as_str()),
    ] {
        headers.insert(
            name,
            HeaderValue::from_str(value).map_err(|_| DemoError::Credentials)?,
        );
    }
    Ok(headers)
}

fn response_rows(response: reqwest::blocking::Response) -> Result<Vec<Value>, DemoError> {
    if !response.status().is_success() {
        return Err(DemoError::Transport);
    }
    let body: Value = response.json().map_err(|_| DemoError::Response)?;
    let code = body
        .get("code")
        .and_then(Value::as_str)
        .ok_or(DemoError::Response)?;
    if code != "0" {
        let msg = body
            .get("msg")
            .and_then(Value::as_str)
            .unwrap_or("request rejected");
        return Err(DemoError::Api(format!("code {code}: {msg}")));
    }
    body.get("data")
        .and_then(Value::as_array)
        .cloned()
        .ok_or(DemoError::Response)
}

pub fn private_get(path: &str, params: &[(&str, &str)]) -> Result<Vec<Value>, DemoError> {
    private_request("GET", path, params, None)
}

pub fn private_post(path: &str, body: &Value) -> Result<Vec<Value>, DemoError> {
    private_request("POST", path, &[], Some(body))
}

fn private_request(
    method: &str,
    path: &str,
    params: &[(&str, &str)],
    body: Option<&Value>,
) -> Result<Vec<Value>, DemoError> {
    if !path.starts_with("/api/v5/") || path.starts_with("//") || path.contains("..") {
        return Err(DemoError::InvalidPath);
    }
    let credentials = demo_config::load().map_err(|_| DemoError::Credentials)?;
    let mut url = Url::parse(&format!("{BASE}{path}")).map_err(|_| DemoError::InvalidPath)?;
    url.query_pairs_mut().extend_pairs(params.iter().copied());
    let mut signed_path = url.path().to_owned();
    if let Some(query) = url.query() {
        signed_path.push('?');
        signed_path.push_str(query);
    }
    let body_text = body
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| DemoError::Response)?
        .unwrap_or_default();
    let headers = auth_headers(&credentials, method, &signed_path, &body_text)?;
    let client = client()?;
    let response = match method {
        "GET" => client.get(url).headers(headers).send(),
        "POST" => client.post(url).headers(headers).body(body_text).send(),
        _ => return Err(DemoError::InvalidPath),
    }
    .map_err(|_| DemoError::Transport)?;
    response_rows(response)
}

pub fn public_get_checked(path: &str, params: &[(&str, &str)]) -> Result<Vec<Value>, DemoError> {
    public_get(path, params).map_err(|_| DemoError::Market)
}

pub fn demo_header_marker() -> &'static str {
    "x-simulated-trading: 1"
}

#[derive(Debug, Clone)]
pub struct Instrument {
    pub inst_id: String,
    pub ct_val: Decimal,
    pub lot_sz: Decimal,
    pub min_sz: Decimal,
    pub tick_sz: Decimal,
    pub ct_val_ccy: String,
}

impl Instrument {
    pub fn from_row(row: &Value) -> Result<Self, DemoError> {
        fn decimal(row: &Value, key: &str) -> Result<Decimal, DemoError> {
            row.get(key)
                .and_then(Value::as_str)
                .and_then(|value| Decimal::from_str(value).ok())
                .filter(|value| *value > Decimal::ZERO)
                .ok_or(DemoError::Response)
        }
        let inst_id = row
            .get("instId")
            .and_then(Value::as_str)
            .ok_or(DemoError::Response)?;
        if !inst_id.ends_with("-USDT-SWAP")
            || row.get("ctType").and_then(Value::as_str) != Some("linear")
            || row.get("settleCcy").and_then(Value::as_str) != Some("USDT")
            || row.get("state").and_then(Value::as_str) != Some("live")
        {
            return Err(DemoError::Response);
        }
        Ok(Self {
            inst_id: inst_id.to_owned(),
            ct_val: decimal(row, "ctVal")?,
            lot_sz: decimal(row, "lotSz")?,
            min_sz: decimal(row, "minSz")?,
            tick_sz: decimal(row, "tickSz")?,
            ct_val_ccy: row
                .get("ctValCcy")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        })
    }
}

pub fn instrument(inst_id: &str) -> Result<Instrument, DemoError> {
    let rows = public_get_checked(
        "/api/v5/public/instruments",
        &[("instType", "SWAP"), ("instId", inst_id)],
    )?;
    rows.iter()
        .find(|row| row.get("instId").and_then(Value::as_str) == Some(inst_id))
        .ok_or(DemoError::Response)
        .and_then(Instrument::from_row)
}

pub fn candles(inst_id: &str, bar: &str, limit: usize) -> Result<Vec<Candle>, DemoError> {
    let limit_text = limit.to_string();
    let rows = public_get_checked(
        "/api/v5/market/candles",
        &[("instId", inst_id), ("bar", bar), ("limit", &limit_text)],
    )?;
    let mut candles = Vec::new();
    for row in rows {
        let Some(columns) = row.as_array() else {
            continue;
        };
        if columns.len() < 9 {
            continue;
        }
        let Some(timestamp_ms) = columns[0].as_str().and_then(|v| v.parse().ok()) else {
            continue;
        };
        let parse = |index: usize| {
            columns[index]
                .as_str()
                .and_then(|v| Decimal::from_str(v).ok())
        };
        let (Some(open), Some(high), Some(low), Some(close)) =
            (parse(1), parse(2), parse(3), parse(4))
        else {
            continue;
        };
        candles.push(Candle {
            timestamp_ms,
            open,
            high,
            low,
            close,
            confirmed: columns[8].as_str() == Some("1"),
        });
    }
    candles.sort_by_key(|candle| candle.timestamp_ms);
    candles.dedup_by_key(|candle| candle.timestamp_ms);
    Ok(candles)
}

pub fn account_config() -> Result<Value, DemoError> {
    private_get("/api/v5/account/config", &[])?
        .into_iter()
        .next()
        .ok_or(DemoError::Response)
}

pub fn balance() -> Result<Value, DemoError> {
    private_get("/api/v5/account/balance", &[("ccy", "USDT")])?
        .into_iter()
        .next()
        .ok_or(DemoError::Response)
}

pub fn positions() -> Result<Vec<Value>, DemoError> {
    private_get("/api/v5/account/positions", &[("instType", "SWAP")])
}

pub fn open_algos() -> Result<Vec<Value>, DemoError> {
    private_get(
        "/api/v5/trade/orders-algo-pending",
        &[("ordType", "conditional")],
    )
}

pub fn algo_by_client_id(algo_client_id: &str) -> Result<Option<Value>, DemoError> {
    let rows = private_get(
        "/api/v5/trade/order-algo",
        &[("algoClOrdId", algo_client_id)],
    )?;
    Ok(rows.into_iter().next())
}

pub fn order(inst_id: &str, order_id: &str) -> Result<Value, DemoError> {
    private_get(
        "/api/v5/trade/order",
        &[("instId", inst_id), ("ordId", order_id)],
    )?
    .into_iter()
    .next()
    .ok_or(DemoError::Response)
}

pub fn order_by_client_id(inst_id: &str, client_order_id: &str) -> Result<Value, DemoError> {
    private_get(
        "/api/v5/trade/order",
        &[("instId", inst_id), ("clOrdId", client_order_id)],
    )?
    .into_iter()
    .next()
    .ok_or(DemoError::Response)
}

pub fn pending_orders() -> Result<Vec<Value>, DemoError> {
    private_get("/api/v5/trade/orders-pending", &[("instType", "SWAP")])
}

pub fn fee_rate(inst_id: &str) -> Result<Decimal, DemoError> {
    let rows = private_get(
        "/api/v5/account/trade-fee",
        &[("instType", "SWAP"), ("instId", inst_id)],
    )?;
    let row = rows.first().ok_or(DemoError::Response)?;
    let value = row
        .get("taker")
        .and_then(Value::as_str)
        .and_then(|v| Decimal::from_str(v).ok())
        .ok_or(DemoError::Response)?;
    Ok(value.abs())
}

pub fn funding_rate(inst_id: &str) -> Result<Decimal, DemoError> {
    let rows = public_get_checked("/api/v5/public/funding-rate", &[("instId", inst_id)])?;
    rows.first()
        .and_then(|row| row.get("fundingRate"))
        .and_then(Value::as_str)
        .and_then(|value| Decimal::from_str(value).ok())
        .ok_or(DemoError::Response)
}

pub fn positions_history(inst_id: &str) -> Result<Vec<Value>, DemoError> {
    private_get(
        "/api/v5/account/positions-history",
        &[("instType", "SWAP"), ("instId", inst_id), ("limit", "100")],
    )
}

pub fn account_equity_usdt(balance: &Value) -> Result<Decimal, DemoError> {
    balance
        .get("totalEq")
        .and_then(Value::as_str)
        .and_then(|value| Decimal::from_str(value).ok())
        .filter(|value| *value > Decimal::ZERO)
        .ok_or(DemoError::Response)
}

pub fn available_equity_usdt(balance: &Value) -> Result<Decimal, DemoError> {
    balance
        .get("availEq")
        .and_then(Value::as_str)
        .and_then(|value| Decimal::from_str(value).ok())
        .filter(|value| *value >= Decimal::ZERO)
        .ok_or(DemoError::Response)
}

pub fn request_order(body: &Value) -> Result<Value, DemoError> {
    private_post("/api/v5/trade/order", body)?
        .into_iter()
        .next()
        .ok_or(DemoError::Response)
}

pub fn set_cross_leverage(inst_id: &str) -> Result<Value, DemoError> {
    let response = private_post(
        "/api/v5/account/set-leverage",
        &json!({"instId":inst_id,"lever":"10","mgnMode":"cross"}),
    )?
    .into_iter()
    .next()
    .ok_or(DemoError::Response)?;
    if response.get("sCode").and_then(Value::as_str) != Some("0") {
        let message = response
            .get("sMsg")
            .and_then(Value::as_str)
            .unwrap_or("could not set cross leverage");
        return Err(DemoError::Api(message.to_owned()));
    }
    Ok(response)
}

pub fn best_bid_ask(inst_id: &str) -> Result<(Decimal, Decimal), DemoError> {
    let rows = public_get_checked("/api/v5/market/books", &[("instId", inst_id), ("sz", "1")])?;
    let data = rows.first().ok_or(DemoError::Response)?;
    let timestamp = data
        .get("ts")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<i64>().ok())
        .ok_or(DemoError::Response)?;
    let age = Utc::now().timestamp_millis() - timestamp;
    if !(-5_000..=5_000).contains(&age) {
        return Err(DemoError::Market);
    }
    let price = |key: &str| -> Result<Decimal, DemoError> {
        data.get(key)
            .and_then(Value::as_array)
            .and_then(|levels| levels.first())
            .and_then(Value::as_array)
            .and_then(|level| level.first())
            .and_then(Value::as_str)
            .and_then(|value| Decimal::from_str(value).ok())
            .filter(|value| *value > Decimal::ZERO)
            .ok_or(DemoError::Response)
    };
    Ok((price("bids")?, price("asks")?))
}

pub fn close_reduce_only(inst_id: &str, side: &str, size: Decimal) -> Result<Value, DemoError> {
    if size <= Decimal::ZERO || !matches!(side, "long" | "short") {
        return Err(DemoError::Response);
    }
    let order_side = if side == "long" { "sell" } else { "buy" };
    let response = request_order(&json!({"instId":inst_id,"tdMode":"cross","side":order_side,
        "ordType":"market","sz":size.normalize().to_string(),"reduceOnly":true,
        "clOrdId":format!("safe{}",Utc::now().timestamp_millis())}))?;
    if response.get("sCode").and_then(Value::as_str) != Some("0") {
        let message = response
            .get("sMsg")
            .and_then(Value::as_str)
            .unwrap_or("reduce-only close request was rejected");
        return Err(DemoError::Api(message.to_owned()));
    }
    Ok(response)
}
