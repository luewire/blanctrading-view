//! Read-only OKX private account context. Credential values are never logged.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::str::FromStr;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{SecondsFormat, Utc};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::Url;
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;

use crate::okx::get_json;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Deserialize)]
struct Credentials {
    api_key: String,
    secret_key: String,
    passphrase: String,
}

fn credential_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or_else(|| "HOME is unavailable.".to_string())?;
    Ok(PathBuf::from(home)
        .join(".vibe-trading")
        .join("okx_readonly.json"))
}

fn credentials() -> Result<Credentials, String> {
    let path = credential_path()?;
    let parent = path
        .parent()
        .ok_or_else(|| "Credential location is invalid.".to_string())?;
    let dir_meta = fs::symlink_metadata(parent)
        .map_err(|_| "OKX read-only credentials are not configured.".to_string())?;
    let meta = fs::symlink_metadata(&path)
        .map_err(|_| "OKX read-only credentials are not configured.".to_string())?;
    if !dir_meta.is_dir()
        || dir_meta.uid() != unsafe { libc::geteuid() }
        || dir_meta.permissions().mode() & 0o077 != 0
        || !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.permissions().mode() & 0o077 != 0
    {
        return Err(
            "OKX credential file permissions are too broad or ownership is invalid.".into(),
        );
    }
    let data =
        fs::read(&path).map_err(|_| "OKX read-only credentials are not configured.".to_string())?;
    let creds: Credentials = serde_json::from_slice(&data)
        .map_err(|_| "OKX read-only credentials are malformed.".to_string())?;
    if creds.api_key.is_empty() || creds.secret_key.is_empty() || creds.passphrase.is_empty() {
        return Err("OKX read-only credentials are incomplete.".into());
    }
    Ok(creds)
}

fn signed_get(path: &str, params: &[(&str, &str)]) -> Result<Vec<Value>, String> {
    let creds = credentials()?;
    let mut url = Url::parse(&format!("https://openapi.okx.com{path}"))
        .map_err(|_| "OKX account endpoint is invalid.".to_string())?;
    if !params.is_empty() {
        url.query_pairs_mut().extend_pairs(params.iter().copied());
    }
    let mut request_path = url.path().to_owned();
    if let Some(query) = url.query().filter(|query| !query.is_empty()) {
        request_path.push_str(&format!("?{query}"));
    }
    let timestamp = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let payload = format!("{timestamp}GET{request_path}");
    let mut mac = HmacSha256::new_from_slice(creds.secret_key.as_bytes())
        .map_err(|_| "OKX request signing failed.".to_string())?;
    mac.update(payload.as_bytes());
    let signature = STANDARD.encode(mac.finalize().into_bytes());
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    for (name, value) in [
        ("OK-ACCESS-KEY", creds.api_key.as_str()),
        ("OK-ACCESS-SIGN", signature.as_str()),
        ("OK-ACCESS-TIMESTAMP", timestamp.as_str()),
        ("OK-ACCESS-PASSPHRASE", creds.passphrase.as_str()),
    ] {
        headers.insert(
            name,
            HeaderValue::from_str(value)
                .map_err(|_| "OKX request header is invalid.".to_string())?,
        );
    }
    // Send the exact canonical path used in the prehash instead of rebuilding
    // the query string a second time in the transport layer.
    get_json(&request_path, &[], headers)
        .map_err(|error| format!("OKX read-only request failed for {request_path}: {error}"))
}

fn amount(value: &Value) -> Option<Decimal> {
    Decimal::from_str(value.as_str()?).ok()
}

fn balance_context() -> Result<Value, String> {
    let rows = signed_get("/api/v5/account/balance", &[])?;
    let Some(account) = rows.first() else {
        return Ok(json!({"equity_usd":null,"available_equity_usd":null,"assets":[]}));
    };
    let mut assets = Vec::new();
    let mut available_total = Decimal::ZERO;
    let mut complete = true;
    for detail in account
        .get("details")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let eq = detail.get("eq").and_then(amount).unwrap_or(Decimal::ZERO);
        if eq.is_zero() {
            continue;
        }
        let eq_usd = detail.get("eqUsd").and_then(amount);
        let avail = detail
            .get("availBal")
            .filter(|v| !v.is_null() && v.as_str() != Some(""))
            .and_then(amount)
            .or_else(|| detail.get("availEq").and_then(amount));
        assets.push(json!({"currency":detail.get("ccy"),"equity":detail.get("eq"),"available":detail.get("availBal"),"equity_usd":detail.get("eqUsd")}));
        match (eq_usd, avail) {
            (Some(value), Some(free)) if value >= Decimal::ZERO && free >= Decimal::ZERO => {
                available_total += free * value / eq
            }
            _ => complete = false,
        }
    }
    let available = account
        .get("availEq")
        .and_then(amount)
        .filter(|x| *x >= Decimal::ZERO)
        .or_else(|| {
            if complete {
                Some(available_total)
            } else {
                None
            }
        });
    Ok(
        json!({"equity_usd":account.get("totalEq"),"adjusted_equity_usd":account.get("adjEq"),
        "available_equity_usd":available.map(|v|v.to_string()),"assets":assets}),
    )
}

fn portfolio_valuation() -> Result<Value, String> {
    let rows = signed_get("/api/v5/asset/asset-valuation", &[("ccy", "USD")])?;
    let Some(row) = rows.first() else {
        return Err("OKX returned no account-wide asset valuation.".into());
    };
    let details = row
        .get("details")
        .ok_or_else(|| "OKX account-wide asset valuation is incomplete.".to_string())?;
    let total = row
        .get("totalBal")
        .filter(|v| !v.is_null())
        .ok_or_else(|| "OKX account-wide total is unavailable.".to_string())?;
    Ok(
        json!({"total_equity_usd":total,"funding_equity_usd":details.get("funding"),
        "trading_equity_usd":details.get("trading"),"earn_equity_usd":details.get("earn"),
        "as_of_utc_ms":row.get("ts")}),
    )
}

fn positions_context() -> Result<Vec<Value>, String> {
    let rows = signed_get("/api/v5/account/positions", &[("instType", "SWAP")])?;
    Ok(rows.into_iter().filter(|row|amount(row.get("pos").unwrap_or(&Value::Null)).is_some_and(|x|!x.is_zero()))
        .map(|row|json!({"instrument":row.get("instId"),"side":row.get("posSide"),
            "margin_mode":row.get("mgnMode"),"size":row.get("pos"),"average_entry":row.get("avgPx"),
            "mark_price":row.get("markPx"),"unrealized_pnl":row.get("upl"),"leverage":row.get("lever"),
            "liquidation_price":row.get("liqPx")})).collect())
}

pub fn get_account_context() -> Result<String, String> {
    let context = json!({
        "as_of_utc":Utc::now().to_rfc3339_opts(SecondsFormat::Secs,true),
        "equity":{"portfolio":portfolio_valuation()?,"trading_account":balance_context()?},
        "open_swap_positions":positions_context()?,
        "privacy":"Total account equity includes Funding, Trading and Earn. Paper capital uses Funding plus Trading only; Earn is excluded. Virtual reallocation does not transfer real assets or make locked funds available. The active paper profile limits risk per signal to 1%, aggregate open stop risk to 3%, daily loss to 3%, and simulated perpetual leverage to at most 50x. Do not copy token-level asset breakdowns, live position sizes, live PnL, or liquidation prices into Telegram. No trade, transfer or withdrawal API is available."
    });
    serde_json::to_string(&context).map_err(|_| "Could not format OKX account context.".into())
}
