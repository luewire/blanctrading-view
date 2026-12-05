//! Read-only market research helpers inspired by trader-skill.
//! Headlines and public lead-trader data never feed an order path.

use reqwest::blocking::Client;
use serde_json::Value;
use std::io::Read;
use std::time::Duration;

const OKX_BASE: &str = "https://www.okx.com";
const COINDESK_RSS: &str = "https://www.coindesk.com/arc/outboundfeeds/rss/";

fn http_client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent("blanc-trading-view/1.0 (read-only research)")
        .build()
        .map_err(|_| "Research HTTP client unavailable.".to_string())
}

fn clean_text(input: &str, max_chars: usize) -> String {
    let mut value = input
        .trim()
        .replace("<![CDATA[", "")
        .replace("]]>", "")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    let mut plain = String::with_capacity(value.len());
    let mut inside_tag = false;
    for ch in value.drain(..) {
        match ch {
            '<' => inside_tag = true,
            '>' => inside_tag = false,
            _ if !inside_tag && !ch.is_control() => plain.push(ch),
            _ => {}
        }
    }
    let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    let truncated: String = plain.chars().take(max_chars).collect();
    if plain.chars().count() > max_chars {
        format!("{truncated}…")
    } else {
        truncated
    }
}

fn rss_field(item: &str, tag: &str, max_chars: usize) -> Option<String> {
    let open = format!("<{tag}");
    let start = item.find(&open)?;
    let content_start = item[start..].find('>')? + start + 1;
    let close = format!("</{tag}>");
    let content_end = item[content_start..].find(&close)? + content_start;
    let raw = clean_text(&item[content_start..content_end], max_chars);
    (!raw.is_empty()).then_some(raw)
}

/// Returns a small, source-linked crypto news digest. It does not infer trade direction.
pub fn news_digest() -> Result<String, String> {
    let response = http_client()?
        .get(COINDESK_RSS)
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(|_| "Sumber berita belum dapat dihubungi.".to_string())?;
    if response
        .content_length()
        .is_some_and(|size| size > 1_000_000)
    {
        return Err("Ukuran feed berita melebihi batas yang aman.".into());
    }
    let mut bytes = Vec::with_capacity(64 * 1024);
    response
        .take(1_000_001)
        .read_to_end(&mut bytes)
        .map_err(|_| "Sumber berita mengirim data yang tidak terbaca.".to_string())?;
    if bytes.len() > 1_000_000 {
        return Err("Ukuran feed berita melebihi batas yang aman.".into());
    }
    let body = String::from_utf8_lossy(&bytes);
    let mut lines = vec![
        "📰 BERITA KRIPTO TERBARU".to_string(),
        "CoinDesk RSS • berita sebagai konteks, bukan sinyal buy/sell.".to_string(),
    ];
    let mut count = 0;
    for item in body.split("<item").skip(1).take(12) {
        let Some(title) = rss_field(item, "title", 220) else {
            continue;
        };
        let link = rss_field(item, "link", 250).unwrap_or_default();
        if !link.starts_with("https://www.coindesk.com/") {
            continue;
        }
        let date =
            rss_field(item, "pubDate", 80).unwrap_or_else(|| "waktu tidak dicantumkan".into());
        lines.push(format!("\n{}. {}\n{}\n{}", count + 1, title, date, link));
        count += 1;
        if count == 5 {
            break;
        }
    }
    if count == 0 {
        return Ok(
            "📰 BERITA KRIPTO TERBARU\nFeed tersedia, tetapi belum ada item yang dapat dibaca."
                .into(),
        );
    }
    Ok(lines.join("\n"))
}

fn okx_public(path: &str, unique_code: &str) -> Result<Value, String> {
    let value: Value = http_client()?
        .get(format!("{OKX_BASE}{path}"))
        .query(&[
            ("instType", "SWAP"),
            ("uniqueCode", unique_code),
            ("limit", "5"),
        ])
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(|_| "Data publik OKX Copy Trading tidak tersedia saat ini.".to_string())?
        .json()
        .map_err(|_| "Respons publik OKX tidak dapat dibaca.".to_string())?;
    if value.get("code").and_then(Value::as_str) != Some("0") {
        return Err("OKX tidak mengembalikan data untuk uniqueCode tersebut.".into());
    }
    Ok(value)
}

fn field(item: &Value, key: &str) -> String {
    item.get(key)
        .and_then(Value::as_str)
        .map(|value| clean_text(value, 80))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "-".into())
}

/// Observes a public OKX lead trader's visible positions and recent closes. Never copies orders.
pub fn copycat_digest(unique_code: &str) -> Result<String, String> {
    let code = unique_code.trim();
    if !matches!(code.len(), 16 | 18) || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err("Format uniqueCode tidak valid. Gunakan kode 16 atau 18 karakter dari profil lead trader OKX.".into());
    }
    let current = okx_public("/api/v5/copytrading/public-current-subpositions", code)?;
    let history = okx_public("/api/v5/copytrading/public-subpositions-history", code)?;
    let mut lines = vec![
        format!("👀 PANTAU LEAD TRADER OKX • {}", code),
        "Data publik; dapat terlambat atau menyembunyikan posisi. Pantauan saja—tidak menyalin order.".into(),
        "\nPosisi terbuka yang terlihat:".into(),
    ];
    let current_rows = current.get("data").and_then(Value::as_array);
    let mut shown = 0;
    if let Some(rows) = current_rows {
        for row in rows.iter().take(5) {
            lines.push(format!(
                "• {} {} • size {} • entry {} • mark {} • lev {}x",
                field(row, "instId"),
                field(row, "posSide").to_ascii_uppercase(),
                field(row, "subPos"),
                field(row, "openAvgPx"),
                field(row, "markPx"),
                field(row, "lever")
            ));
            shown += 1;
        }
    }
    if shown == 0 {
        lines.push("• Tidak ada posisi publik yang terlihat saat ini.".into());
    }
    lines.push("\nTrade tertutup terbaru (data maksimal 3 bulan):".into());
    let closed_rows = history.get("data").and_then(Value::as_array);
    let mut closed = 0;
    if let Some(rows) = closed_rows {
        for row in rows.iter().take(5) {
            lines.push(format!(
                "• {} {} • {} → {} • PnL {} {}",
                field(row, "instId"),
                field(row, "posSide").to_ascii_uppercase(),
                field(row, "openAvgPx"),
                field(row, "closeAvgPx"),
                field(row, "pnl"),
                field(row, "ccy")
            ));
            closed += 1;
        }
    }
    if closed == 0 {
        lines.push("• Tidak ada histori tertutup yang tersedia.".into());
    }
    Ok(lines.join("\n"))
}
