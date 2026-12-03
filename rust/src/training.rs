//! Seven-day Rust paper forward-test state and Telegram scorecard.

use std::fs::{self, OpenOptions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;

use chrono::{DateTime, Duration, Utc};
use chrono_tz::Asia::Jakarta;
use fs2::FileExt;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::ledger::PaperLedger;

#[derive(Debug, Serialize, Deserialize)]
struct Session {
    started_at: DateTime<Utc>,
    ends_at: DateTime<Utc>,
    report_sent: bool,
}

fn path(name: &str) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("HOME is unavailable.")?;
    Ok(PathBuf::from(home).join(".vibe-trading").join(name))
}

struct OwnedLock {
    _file: fs::File,
}
impl Drop for OwnedLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self._file);
    }
}

fn lock() -> Result<OwnedLock, String> {
    let lock_path = path("paper_training_rust.lock")?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|_| "Could not open paper-training lock.")?;
    fs::set_permissions(lock_path, fs::Permissions::from_mode(0o600))
        .map_err(|_| "Could not secure paper-training lock.")?;
    file.lock_exclusive()
        .map_err(|_| "Could not lock paper-training state.")?;
    Ok(OwnedLock { _file: file })
}

fn load_state() -> Result<Option<Session>, String> {
    let path = path("paper_training_rust.json")?;
    if !path.exists() {
        return Ok(None);
    }
    let meta = fs::symlink_metadata(&path).map_err(|_| "Paper-training state is unavailable.")?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.permissions().mode() & 0o077 != 0
    {
        return Err("Paper-training state permissions are unsafe.".into());
    }
    serde_json::from_slice(&fs::read(path).map_err(|_| "Paper-training state is unavailable.")?)
        .map(Some)
        .map_err(|_| "Paper-training state is invalid.".into())
}

pub fn cycle_is_active() -> Result<bool, String> {
    Ok(load_state()?.is_some_and(|state| !state.report_sent && Utc::now() < state.ends_at))
}

fn save_state(state: &Session) -> Result<(), String> {
    let target = path("paper_training_rust.json")?;
    let temp = path("paper_training_rust.tmp")?;
    let bytes = serde_json::to_vec(state).map_err(|_| "Could not encode paper-training state.")?;
    fs::write(&temp, bytes).map_err(|_| "Could not save paper-training state.")?;
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))
        .map_err(|_| "Could not secure paper-training state.")?;
    fs::rename(temp, target).map_err(|_| "Could not commit paper-training state.".into())
}

pub fn start() -> Result<String, String> {
    let dir = path("")?;
    fs::create_dir_all(&dir).map_err(|_| "Private bot state directory unavailable.")?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
        .map_err(|_| "Could not secure bot state directory.")?;
    let _lock = lock()?;
    if let Some(existing) = load_state()? {
        if !existing.report_sent && Utc::now() < existing.ends_at {
            return Ok(format!(
                "Rust paper forward-test already active; ends {} WIB",
                existing
                    .ends_at
                    .with_timezone(&Jakarta)
                    .format("%d %b %Y %H:%M")
            ));
        }
    }
    let now = Utc::now();
    let state = Session {
        started_at: now,
        ends_at: now + Duration::days(7),
        report_sent: false,
    };
    save_state(&state)?;
    Ok(format!(
        "Rust paper forward-test started; ends {} WIB",
        state
            .ends_at
            .with_timezone(&Jakarta)
            .format("%d %b %Y %H:%M")
    ))
}

fn scorecard(start: DateTime<Utc>) -> Result<String, String> {
    let ledger = PaperLedger::open_default().map_err(|_| "Rust paper ledger unavailable.")?;
    let trades = ledger
        .closed_trades()
        .map_err(|_| "Rust paper ledger could not be read.")?;
    let closed: Vec<_> = trades
        .into_iter()
        .filter(|trade| {
            DateTime::parse_from_rfc3339(&trade.closed_at)
                .map(|time| time.with_timezone(&Utc) >= start)
                .unwrap_or(false)
        })
        .collect();
    let count = Decimal::from(closed.len());
    let net: Decimal = closed.iter().map(|trade| trade.pnl_usd).sum();
    let wins: Vec<_> = closed
        .iter()
        .filter(|trade| trade.pnl_usd > Decimal::ZERO)
        .collect();
    let losses: Vec<_> = closed
        .iter()
        .filter(|trade| trade.pnl_usd < Decimal::ZERO)
        .collect();
    let gross_win: Decimal = wins.iter().map(|trade| trade.pnl_usd).sum();
    let gross_loss: Decimal = losses.iter().map(|trade| trade.pnl_usd.abs()).sum();
    let factor = if gross_loss == Decimal::ZERO && gross_win > Decimal::ZERO {
        "∞".to_string()
    } else if gross_loss > Decimal::ZERO {
        format!("{:.2}", gross_win / gross_loss)
    } else {
        "—".into()
    };
    let expectancy = if count > Decimal::ZERO {
        net / count
    } else {
        Decimal::ZERO
    };
    let mean_r = if closed.is_empty() {
        Decimal::ZERO
    } else {
        closed
            .iter()
            .filter(|trade| trade.risk_cap_usd > Decimal::ZERO)
            .map(|trade| trade.pnl_usd / trade.risk_cap_usd)
            .sum::<Decimal>()
            / Decimal::from(
                closed
                    .iter()
                    .filter(|trade| trade.risk_cap_usd > Decimal::ZERO)
                    .count(),
            )
    };
    let mut cumulative = Decimal::ZERO;
    let mut peak = Decimal::ZERO;
    let mut drawdown = Decimal::ZERO;
    for trade in &closed {
        cumulative += trade.pnl_usd;
        peak = peak.max(cumulative);
        drawdown = drawdown.max(peak - cumulative);
    }
    let active = ledger
        .active_trades()
        .map_err(|_| "Rust paper ledger could not be read.")?;
    let open: Vec<_> = active
        .iter()
        .filter(|record| record.trade.status == crate::paper::TradeStatus::Open)
        .collect();
    let unrealized: Decimal = open
        .iter()
        .map(|record| {
            let t = &record.trade;
            let direction = if t.side == crate::risk::Side::Long {
                Decimal::ONE
            } else {
                -Decimal::ONE
            };
            t.partial_pnl_usd - t.entry_fee_usd
                + direction
                    * (t.last_price - t.entry_price.unwrap_or(t.last_price))
                    * t.remaining_size
                    * t.unit_multiplier
        })
        .sum();
    let grade = if closed.len() < 20 {
        "DATA BELUM CUKUP untuk menyimpulkan strategi unggul"
    } else if net > Decimal::ZERO
        && (factor == "∞" || factor.parse::<Decimal>().unwrap_or_default() >= Decimal::new(12, 1))
        && mean_r > Decimal::ZERO
    {
        "POSITIF SEMENTARA di paper; belum membuktikan kesiapan live"
    } else {
        "BELUM MENUNJUKKAN KEUNGGULAN yang cukup di paper"
    };
    Ok(format!(
        "Trade ditutup: {} (menang {}, rugi {})\nPnL realized: ${:+.2} | expectancy: ${:+.2}/trade\nProfit factor: {} | max drawdown realized: ${:.2} | rata-rata R: {:+.2}\nPosisi masih terbuka: {}\nUnrealized indikatif: ${:+.4}\nEvaluasi: {}\nSimulasi tidak menjamin hasil live. Jangan beralih live hanya dari satu minggu atau target PnL.",
        closed.len(),
        wins.len(),
        losses.len(),
        net,
        expectancy,
        factor,
        drawdown,
        mean_r,
        open.len(),
        unrealized,
        grade
    ))
}

pub fn send_due_report() -> Result<bool, String> {
    let _lock = lock()?;
    let Some(mut state) = load_state()? else {
        return Ok(false);
    };
    if state.report_sent || Utc::now() < state.ends_at {
        return Ok(false);
    }
    let stats = scorecard(state.started_at)?;
    let message = format!(
        "📊 RAPOR FORWARD-TEST OKX PAPER — AGGRESSIVE — 7 HARI\nPeriode: {}–{} WIB\nAturan: risiko 1%/sinyal, stop harian 3%, risiko terbuka maks. 3%; leverage perp sampai 50x hanya setelah gate stop/tier.\n{}\n\nIni evaluasi simulasi dari ledger Rust terpisah, bukan sinyal live atau jaminan profit.",
        state
            .started_at
            .with_timezone(&Jakarta)
            .format("%d %b %H:%M"),
        state.ends_at.with_timezone(&Jakarta).format("%d %b %H:%M"),
        stats
    );
    crate::telegram::send_report(&message)?;
    state.report_sent = true;
    save_state(&state)?;
    Ok(true)
}
