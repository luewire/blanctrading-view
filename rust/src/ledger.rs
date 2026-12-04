//! Isolated SQLite store for the Rust paper forward-test.
//!
//! It intentionally uses a new database filename so the in-progress Python
//! seven-day evaluation cannot be modified by the migration.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use fs2::FileExt;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use rust_decimal::Decimal;
use std::str::FromStr;
use thiserror::Error;

use crate::paper::{PaperTrade, TradeStatus};
use crate::risk::Side;

#[derive(Debug, Error)]
pub enum LedgerError {
    #[error("HOME is not set")]
    MissingHome,
    #[error("paper ledger path is not a directory")]
    InvalidDirectory,
    #[error("ledger lock is already held")]
    Busy,
    #[error("paper ledger contains an invalid or incomplete value")]
    InvalidData,
    #[error("ledger I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

#[derive(Debug, Error)]
pub enum StageError {
    #[error("instrument already has a pending or open paper position")]
    Duplicate,
    #[error("daily paper loss stop is reached")]
    DailyStop,
    #[error("aggregate paper stop risk would exceed the profile limit")]
    AggregateRisk,
    #[error("paper margin would exceed virtual capital")]
    VirtualMargin,
    #[error("an open paper position has a stale mark or is missing today's mark")]
    StaleMarketData,
    #[error("ledger operation failed: {0}")]
    Ledger(#[from] LedgerError),
    #[error("SQLite staging transaction failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

pub struct PaperLedger {
    pub connection: Connection,
    _lock: File,
    operation_lock_path: PathBuf,
    pub database_path: PathBuf,
}

struct FileLock<'a>(&'a File);
impl Drop for FileLock<'_> {
    fn drop(&mut self) {
        let _ = FileExt::unlock(self.0);
    }
}

pub struct OperationLock(File);
impl Drop for OperationLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}

#[derive(Debug, Clone)]
pub struct PendingSignal {
    pub id: String,
    pub instrument: String,
    pub market_type: String,
    pub side: Side,
    pub entry_low: Decimal,
    pub entry_high: Decimal,
    pub stop: Decimal,
    pub target: Decimal,
    pub size: Decimal,
    pub unit_multiplier: Decimal,
    pub notional_usd: Decimal,
    pub risk_cap_usd: Decimal,
    pub mark: Decimal,
    pub expires_at: String,
    pub reason: String,
    pub leverage: u32,
    pub liquidation_price: Option<Decimal>,
}

#[derive(Debug, Clone)]
pub struct PaperRecord {
    pub trade: PaperTrade,
    pub market_type: String,
    pub expires_at: String,
    pub reason: Option<String>,
    pub mark_at_stage: Decimal,
    pub opened_at: Option<String>,
    pub closed_at: Option<String>,
    pub exit_price: Option<Decimal>,
    pub pnl_usd: Option<Decimal>,
    pub daily_pnl_usd: Option<Decimal>,
    pub last_observed_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ClosedTrade {
    pub closed_at: String,
    pub pnl_usd: Decimal,
    pub risk_cap_usd: Decimal,
}

impl PaperLedger {
    pub fn open_default() -> Result<Self, LedgerError> {
        let home = std::env::var_os("HOME").ok_or(LedgerError::MissingHome)?;
        let directory = PathBuf::from(home)
            .join(".vibe-trading")
            .join("auto-trader-paper");
        Self::open(&directory)
    }

    pub fn open(directory: &Path) -> Result<Self, LedgerError> {
        fs::create_dir_all(directory)?;
        let owner = unsafe { libc::geteuid() };
        let metadata = fs::symlink_metadata(directory)?;
        if !metadata.is_dir() || metadata.uid() != owner {
            return Err(LedgerError::InvalidDirectory);
        }
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
        let lock_path = directory.join("paper-rust.lock");
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)?;
        let lock_metadata = lock.metadata()?;
        if !lock_metadata.is_file() || lock_metadata.uid() != owner {
            return Err(LedgerError::InvalidDirectory);
        }
        lock.set_permissions(fs::Permissions::from_mode(0o600))?;
        let operation_lock_path = directory.join("paper-operation.lock");
        let operation_lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&operation_lock_path)?;
        let operation_metadata = operation_lock.metadata()?;
        if !operation_metadata.is_file() || operation_metadata.uid() != owner {
            return Err(LedgerError::InvalidDirectory);
        }
        operation_lock.set_permissions(fs::Permissions::from_mode(0o600))?;
        let database_path = directory.join("paper_aggressive_rust.sqlite3");
        if database_path.exists() {
            let db_metadata = fs::symlink_metadata(&database_path)?;
            if !db_metadata.is_file() || db_metadata.uid() != owner {
                return Err(LedgerError::InvalidDirectory);
            }
        }
        let connection = Connection::open_with_flags(
            &database_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )?;
        fs::set_permissions(&database_path, fs::Permissions::from_mode(0o600))?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;",
        )?;
        initialize_schema(&connection)?;

        Ok(Self {
            connection,
            _lock: lock,
            operation_lock_path,
            database_path,
        })
    }

    pub fn lock_operations(&self) -> Result<OperationLock, LedgerError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.operation_lock_path)?;
        file.try_lock_exclusive().map_err(|error| {
            if error.kind() == io::ErrorKind::WouldBlock {
                LedgerError::Busy
            } else {
                LedgerError::Io(error)
            }
        })?;
        Ok(OperationLock(file))
    }

    pub fn stage_guarded(
        &mut self,
        signal: &PendingSignal,
        equity: Decimal,
        daily_loss_fraction: Decimal,
        aggregate_risk_cap: Decimal,
        worst_stop_loss: Decimal,
        new_margin: Decimal,
        local_date: &str,
    ) -> Result<(), StageError> {
        let _operation = self.lock_operations()?;
        let _guard = Self::lock(&self._lock)?;
        let tx = self.connection.transaction()?;
        tx.execute("INSERT OR IGNORE INTO paper_daily(local_date,equity_usd,realized_pnl_usd) VALUES(?,?,?)",rusqlite::params![local_date,equity.to_string(),"0"])?;
        let (daily_equity_raw, realized_raw): (String, String) = tx.query_row(
            "SELECT equity_usd,realized_pnl_usd FROM paper_daily WHERE local_date=?",
            [local_date],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let daily_equity = decimal(&daily_equity_raw)?;
        let daily_limit = daily_equity * daily_loss_fraction;
        let mut daily_pnl = decimal(&realized_raw)?;
        let mut open=tx.prepare("SELECT side,last_price,day_mark,remaining_size,size,unit_multiplier,day_mark_date,last_observed_at FROM paper_trades WHERE status='OPEN'")?;
        for row in open.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
            ))
        })? {
            let (side, last, mark, remaining, size, multiplier, mark_date, observed_at) = row?;
            if mark_date.as_deref() != Some(local_date) {
                return Err(StageError::StaleMarketData);
            }
            let observed_at = observed_at
                .as_deref()
                .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
                .map(|value| value.with_timezone(&Utc))
                .ok_or(StageError::StaleMarketData)?;
            let mark_age = Utc::now() - observed_at;
            if mark_age > Duration::seconds(180) || mark_age < Duration::seconds(-30) {
                return Err(StageError::StaleMarketData);
            }
            let dir = if side == "LONG" {
                Decimal::ONE
            } else {
                -Decimal::ONE
            };
            let last = decimal(last.as_deref().ok_or(LedgerError::InvalidData)?)?;
            let mark = decimal(mark.as_deref().ok_or(LedgerError::InvalidData)?)?;
            let remaining = decimal(remaining.as_deref().unwrap_or(&size))?;
            let multiplier = decimal(&multiplier)?;
            daily_pnl += dir * (last - mark) * remaining * multiplier
                - last * remaining * multiplier * crate::risk::default_fee_rate();
        }
        drop(open);
        if daily_pnl <= -daily_limit {
            return Err(StageError::DailyStop);
        }
        let duplicate:i64=tx.query_row("SELECT EXISTS(SELECT 1 FROM paper_trades WHERE inst_id=? AND status IN ('PENDING','OPEN'))",[&signal.instrument],|r|r.get(0))?;
        if duplicate != 0 {
            return Err(StageError::Duplicate);
        }
        let (risk, margin, _) = aggregate_values(&tx)?;
        let risk_limit =
            aggregate_risk_cap.min((daily_limit + daily_pnl.min(Decimal::ZERO)).max(Decimal::ZERO));
        if risk + worst_stop_loss > risk_limit {
            return Err(StageError::AggregateRisk);
        }
        if margin + new_margin > equity {
            return Err(StageError::VirtualMargin);
        }
        tx.execute(
            "INSERT INTO paper_trades (
                id,inst_id,market_type,side,entry_low,entry_high,stop_price,target_price,size,
                unit_multiplier,notional_usd,risk_cap_usd,status,mark_at_stage,last_price,
                expires_at,reason,simulated_leverage,liquidation_price,initial_stop_price,
                remaining_size,entry_fee_usd,partial_pnl_usd,partial_done,best_price
             ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params![
                signal.id,
                signal.instrument,
                signal.market_type,
                side_db(signal.side),
                signal.entry_low.to_string(),
                signal.entry_high.to_string(),
                signal.stop.to_string(),
                signal.target.to_string(),
                signal.size.to_string(),
                signal.unit_multiplier.to_string(),
                signal.notional_usd.to_string(),
                signal.risk_cap_usd.to_string(),
                "PENDING",
                signal.mark.to_string(),
                signal.mark.to_string(),
                signal.expires_at,
                signal.reason,
                signal.leverage.to_string(),
                signal.liquidation_price.map(|p| p.to_string()),
                signal.stop.to_string(),
                signal.size.to_string(),
                "0",
                "0",
                0,
                signal.mark.to_string()
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn instrument_has_active_trade(&self, instrument: &str) -> Result<bool, LedgerError> {
        let _guard = Self::lock(&self._lock)?;
        let exists: i64 = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM paper_trades WHERE inst_id=? AND status IN ('PENDING','OPEN'))",
            [instrument], |row| row.get(0),
        )?;
        Ok(exists != 0)
    }

    pub fn active_aggregates(&self) -> Result<(Decimal, Decimal, usize), LedgerError> {
        let _guard = Self::lock(&self._lock)?;
        let mut stmt = self.connection.prepare("SELECT side,status,entry_low,entry_high,stop_price,entry_price,size,remaining_size,unit_multiplier,notional_usd,simulated_leverage FROM paper_trades WHERE status IN ('PENDING','OPEN')")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, Option<String>>(10)?,
            ))
        })?;
        let (mut risk, mut margin, mut count) = (Decimal::ZERO, Decimal::ZERO, 0usize);
        for row in rows {
            let (
                side,
                status,
                low,
                high,
                stop,
                entry,
                size,
                remaining,
                multiplier,
                notional,
                leverage,
            ) = row?;
            let side = side_from_db(&side)?;
            let size = decimal(&size)?;
            let remaining = decimal(remaining.as_deref().unwrap_or(&size.to_string()))?;
            let reference = if status == "PENDING" {
                if side == Side::Long {
                    decimal(&high)?
                } else {
                    decimal(&low)?
                }
            } else {
                decimal(entry.as_deref().ok_or(LedgerError::InvalidData)?)?
            };
            let stop = decimal(&stop)?;
            let distance = match side {
                Side::Long => (reference - stop).max(Decimal::ZERO),
                Side::Short => (stop - reference).max(Decimal::ZERO),
            };
            risk += (if status == "PENDING" { size } else { remaining })
                * decimal(&multiplier)?
                * distance;
            let lev = leverage
                .as_deref()
                .unwrap_or("1")
                .parse::<u32>()
                .unwrap_or(1)
                .max(1);
            let mut reserved = decimal(&notional)? / Decimal::from(lev);
            if status == "OPEN" && size > Decimal::ZERO {
                reserved *= remaining / size;
            }
            margin += reserved;
            count += 1;
        }
        Ok((risk, margin, count))
    }

    pub fn daily_realized(&mut self, date: &str, equity: Decimal) -> Result<Decimal, LedgerError> {
        let _guard = Self::lock(&self._lock)?;
        self.connection.execute("INSERT OR IGNORE INTO paper_daily(local_date,equity_usd,realized_pnl_usd) VALUES(?,?,?)",rusqlite::params![date,equity.to_string(),"0"])?;
        let value: String = self.connection.query_row(
            "SELECT realized_pnl_usd FROM paper_daily WHERE local_date=?",
            [date],
            |row| row.get(0),
        )?;
        decimal(&value)
    }

    pub fn daily_start_equity(
        &mut self,
        date: &str,
        equity: Decimal,
    ) -> Result<Decimal, LedgerError> {
        let _guard = Self::lock(&self._lock)?;
        self.connection.execute(
            "INSERT OR IGNORE INTO paper_daily(local_date,equity_usd,realized_pnl_usd) VALUES(?,?,?)",
            rusqlite::params![date,equity.to_string(),"0"],
        )?;
        let value: String = self.connection.query_row(
            "SELECT equity_usd FROM paper_daily WHERE local_date=?",
            [date],
            |row| row.get(0),
        )?;
        decimal(&value)
    }

    pub fn add_daily_pnl(&mut self, date: &str, delta: Decimal) -> Result<(), LedgerError> {
        let _guard = Self::lock(&self._lock)?;
        let old: String = self.connection.query_row(
            "SELECT realized_pnl_usd FROM paper_daily WHERE local_date=?",
            [date],
            |row| row.get(0),
        )?;
        let next = decimal(&old)? + delta;
        self.connection.execute(
            "UPDATE paper_daily SET realized_pnl_usd=? WHERE local_date=?",
            rusqlite::params![next.to_string(), date],
        )?;
        Ok(())
    }

    pub fn starting_equity(
        &mut self,
        current_account_equity: Decimal,
    ) -> Result<Decimal, LedgerError> {
        let _guard = Self::lock(&self._lock)?;
        self.connection.execute(
            "INSERT OR IGNORE INTO paper_account(id,starting_equity_usd) VALUES(1,?)",
            [current_account_equity.to_string()],
        )?;
        let raw: String = self.connection.query_row(
            "SELECT starting_equity_usd FROM paper_account WHERE id=1",
            [],
            |row| row.get(0),
        )?;
        decimal(&raw)
    }

    /// Read the paper run's frozen starting capital without creating a new run.
    pub fn stored_starting_equity(&self) -> Result<Option<Decimal>, LedgerError> {
        let _guard = Self::lock(&self._lock)?;
        let value: Option<String> = self
            .connection
            .query_row(
                "SELECT starting_equity_usd FROM paper_account WHERE id=1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        value.map(|raw| decimal(&raw)).transpose()
    }

    pub fn compounded_equity(
        &self,
        current_account_equity: Decimal,
    ) -> Result<Decimal, LedgerError> {
        let _guard = Self::lock(&self._lock)?;
        self.connection.execute(
            "INSERT OR IGNORE INTO paper_account(id,starting_equity_usd) VALUES(1,?)",
            [current_account_equity.to_string()],
        )?;
        let raw: String = self.connection.query_row(
            "SELECT starting_equity_usd FROM paper_account WHERE id=1",
            [],
            |row| row.get(0),
        )?;
        let mut equity = decimal(&raw)?;
        let mut closed = self
            .connection
            .prepare("SELECT pnl_usd FROM paper_trades WHERE status='CLOSED'")?;
        for value in closed.query_map([], |row| row.get::<_, Option<String>>(0))? {
            equity += decimal(value?.as_deref().unwrap_or("0"))?;
        }
        let mut open=self.connection.prepare("SELECT side,entry_price,last_price,remaining_size,size,unit_multiplier,partial_pnl_usd,entry_fee_usd FROM paper_trades WHERE status='OPEN'")?;
        for row in open.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
            ))
        })? {
            let (side, entry, last, remaining, size, multiplier, partial, fee) = row?;
            let entry = decimal(
                entry
                    .as_deref()
                    .ok_or(LedgerError::InvalidData)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
            )?;
            let last = decimal(last.as_deref().ok_or(rusqlite::Error::InvalidQuery)?)?;
            let remaining = decimal(remaining.as_deref().unwrap_or(&size))?;
            let factor = decimal(multiplier.as_deref().unwrap_or("1"))?;
            let direction = if side == "LONG" {
                Decimal::ONE
            } else {
                -Decimal::ONE
            };
            equity += decimal(partial.as_deref().unwrap_or("0"))?
                - decimal(fee.as_deref().unwrap_or("0"))?
                + direction * (last - entry) * remaining * factor;
        }
        Ok(equity.max(Decimal::ZERO))
    }

    pub fn daily_pnl(
        &mut self,
        date: &str,
        equity: Decimal,
    ) -> Result<(Decimal, Decimal), LedgerError> {
        let realized = self.daily_realized(date, equity)?;
        let mut total = realized;
        for record in self.active_trades()? {
            let t = record.trade;
            if t.status == TradeStatus::Open && t.day_mark_date == date {
                let direction = if t.side == Side::Long {
                    Decimal::ONE
                } else {
                    -Decimal::ONE
                };
                total +=
                    direction * (t.last_price - t.day_mark) * t.remaining_size * t.unit_multiplier
                        - t.last_price
                            * t.remaining_size
                            * t.unit_multiplier
                            * crate::risk::default_fee_rate();
            }
        }
        Ok((realized, total))
    }

    pub fn active_trades(&self) -> Result<Vec<PaperRecord>, LedgerError> {
        let _guard = Self::lock(&self._lock)?;
        let mut stmt=self.connection.prepare("SELECT id,inst_id,market_type,side,status,entry_low,entry_high,entry_price,stop_price,initial_stop_price,target_price,liquidation_price,size,remaining_size,unit_multiplier,notional_usd,simulated_leverage,entry_fee_usd,partial_pnl_usd,partial_done,best_price,last_price,day_mark,day_mark_date,expires_at,reason,mark_at_stage,opened_at,closed_at,exit_price,pnl_usd,daily_pnl_usd,last_observed_at FROM paper_trades WHERE status IN ('PENDING','OPEN') ORDER BY rowid DESC")?;
        let rows = stmt.query_map([], read_record)?;
        rows.map(|row| row.map_err(LedgerError::from)).collect()
    }

    pub fn recent_trades(&self, limit: usize) -> Result<Vec<PaperRecord>, LedgerError> {
        let _guard = Self::lock(&self._lock)?;
        let mut stmt = self.connection.prepare(
            "SELECT id,inst_id,market_type,side,status,entry_low,entry_high,entry_price,stop_price,initial_stop_price,target_price,liquidation_price,size,remaining_size,unit_multiplier,notional_usd,simulated_leverage,entry_fee_usd,partial_pnl_usd,partial_done,best_price,last_price,day_mark,day_mark_date,expires_at,reason,mark_at_stage,opened_at,closed_at,exit_price,pnl_usd,daily_pnl_usd,last_observed_at FROM paper_trades ORDER BY rowid DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit.min(20) as i64], read_record)?;
        rows.map(|row| row.map_err(LedgerError::from)).collect()
    }

    pub fn closed_trades(&self) -> Result<Vec<ClosedTrade>, LedgerError> {
        let _guard = Self::lock(&self._lock)?;
        let mut stmt = self.connection.prepare(
            "SELECT closed_at,pnl_usd,risk_cap_usd FROM paper_trades WHERE status='CLOSED' ORDER BY closed_at",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut result = Vec::new();
        for row in rows {
            let (closed_at, pnl, risk) = row?;
            result.push(ClosedTrade {
                closed_at: closed_at.ok_or(rusqlite::Error::InvalidQuery)?,
                pnl_usd: decimal(pnl.as_deref().unwrap_or("0"))
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
                risk_cap_usd: decimal(&risk).map_err(|_| rusqlite::Error::InvalidQuery)?,
            });
        }
        Ok(result)
    }

    pub fn backup_to(&self, destination: &Path) -> Result<(), LedgerError> {
        let _guard = Self::lock(&self._lock)?;
        if destination.exists() {
            return Err(LedgerError::InvalidDirectory);
        }
        let filename = destination.to_str().ok_or(LedgerError::InvalidDirectory)?;
        let escaped = filename.replace('\'', "''");
        self.connection
            .execute_batch(&format!("VACUUM INTO '{escaped}';"))?;
        fs::set_permissions(destination, fs::Permissions::from_mode(0o600))?;
        let check = Connection::open_with_flags(destination, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let result: String = check.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        if result != "ok" {
            let _ = fs::remove_file(destination);
            return Err(LedgerError::InvalidData);
        }
        Ok(())
    }

    pub fn persist(&mut self, record: &PaperRecord) -> Result<(), LedgerError> {
        let _guard = Self::lock(&self._lock)?;
        let t = &record.trade;
        self.connection.execute("UPDATE paper_trades SET status=?,entry_price=?,stop_price=?,remaining_size=?,entry_fee_usd=?,partial_pnl_usd=?,partial_done=?,best_price=?,last_price=?,day_mark=?,day_mark_date=?,opened_at=?,closed_at=?,exit_price=?,pnl_usd=?,daily_pnl_usd=?,reason=?,last_observed_at=? WHERE id=?",
            rusqlite::params![status_db(t.status),t.entry_price.map(|v|v.to_string()),t.stop_price.to_string(),t.remaining_size.to_string(),t.entry_fee_usd.to_string(),t.partial_pnl_usd.to_string(),i64::from(t.partial_done),t.best_price.to_string(),t.last_price.to_string(),t.day_mark.to_string(),t.day_mark_date,record.opened_at,record.closed_at,record.exit_price.map(|v|v.to_string()),record.pnl_usd.map(|v|v.to_string()),record.daily_pnl_usd.map(|v|v.to_string()),record.reason,record.last_observed_at,t.id])?;
        Ok(())
    }

    /// Atomically stores one simulator transition and its realized daily PnL delta.
    pub fn persist_observation(
        &mut self,
        record: &PaperRecord,
        local_date: &str,
        equity: Decimal,
        daily_delta: Decimal,
    ) -> Result<(), LedgerError> {
        let _guard = Self::lock(&self._lock)?;
        let tx = self.connection.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO paper_daily(local_date,equity_usd,realized_pnl_usd) VALUES(?,?,?)",
            rusqlite::params![local_date, equity.to_string(), "0"],
        )?;
        let old: String = tx.query_row(
            "SELECT realized_pnl_usd FROM paper_daily WHERE local_date=?",
            [local_date],
            |row| row.get(0),
        )?;
        let next = decimal(&old)? + daily_delta;
        tx.execute(
            "UPDATE paper_daily SET realized_pnl_usd=? WHERE local_date=?",
            rusqlite::params![next.to_string(), local_date],
        )?;
        let t = &record.trade;
        tx.execute("UPDATE paper_trades SET status=?,entry_price=?,stop_price=?,remaining_size=?,entry_fee_usd=?,partial_pnl_usd=?,partial_done=?,best_price=?,last_price=?,day_mark=?,day_mark_date=?,opened_at=?,closed_at=?,exit_price=?,pnl_usd=?,daily_pnl_usd=?,reason=?,last_observed_at=? WHERE id=?",
            rusqlite::params![status_db(t.status),t.entry_price.map(|v|v.to_string()),t.stop_price.to_string(),t.remaining_size.to_string(),t.entry_fee_usd.to_string(),t.partial_pnl_usd.to_string(),i64::from(t.partial_done),t.best_price.to_string(),t.last_price.to_string(),t.day_mark.to_string(),t.day_mark_date,record.opened_at,record.closed_at,record.exit_price.map(|v|v.to_string()),record.pnl_usd.map(|v|v.to_string()),record.daily_pnl_usd.map(|v|v.to_string()),record.reason,record.last_observed_at,t.id])?;
        tx.commit()?;
        Ok(())
    }

    fn lock(file: &File) -> Result<FileLock<'_>, LedgerError> {
        file.try_lock_exclusive().map_err(|error| {
            if error.kind() == io::ErrorKind::WouldBlock {
                LedgerError::Busy
            } else {
                LedgerError::Io(error)
            }
        })?;
        Ok(FileLock(file))
    }
}

fn decimal(value: &str) -> Result<Decimal, LedgerError> {
    Decimal::from_str(value).map_err(|_| LedgerError::InvalidData)
}

fn aggregate_values(db: &Connection) -> Result<(Decimal, Decimal, usize), LedgerError> {
    let mut stmt=db.prepare("SELECT side,status,entry_low,entry_high,stop_price,entry_price,size,remaining_size,unit_multiplier,notional_usd,simulated_leverage FROM paper_trades WHERE status IN ('PENDING','OPEN')")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, Option<String>>(5)?,
            row.get::<_, String>(6)?,
            row.get::<_, Option<String>>(7)?,
            row.get::<_, String>(8)?,
            row.get::<_, String>(9)?,
            row.get::<_, Option<String>>(10)?,
        ))
    })?;
    let (mut risk, mut margin, mut count) = (Decimal::ZERO, Decimal::ZERO, 0usize);
    for row in rows {
        let (side, status, low, high, stop, entry, size, remaining, multiplier, notional, leverage) =
            row?;
        let side = side_from_db(&side)?;
        let size = decimal(&size)?;
        let remaining = decimal(remaining.as_deref().unwrap_or(&size.to_string()))?;
        let reference = if status == "PENDING" {
            if side == Side::Long {
                decimal(&high)?
            } else {
                decimal(&low)?
            }
        } else {
            decimal(entry.as_deref().ok_or(LedgerError::InvalidData)?)?
        };
        let stop = decimal(&stop)?;
        let distance = match side {
            Side::Long => (reference - stop).max(Decimal::ZERO),
            Side::Short => (stop - reference).max(Decimal::ZERO),
        };
        risk +=
            (if status == "PENDING" { size } else { remaining }) * decimal(&multiplier)? * distance;
        let leverage = leverage
            .as_deref()
            .unwrap_or("1")
            .parse::<u32>()
            .unwrap_or(1)
            .max(1);
        let mut reserved = decimal(&notional)? / Decimal::from(leverage);
        if status == "OPEN" && size > Decimal::ZERO {
            reserved *= remaining / size;
        }
        margin += reserved;
        count += 1;
    }
    Ok((risk, margin, count))
}

fn side_db(side: Side) -> &'static str {
    match side {
        Side::Long => "LONG",
        Side::Short => "SHORT",
    }
}
fn side_from_db(value: &str) -> Result<Side, LedgerError> {
    match value {
        "LONG" => Ok(Side::Long),
        "SHORT" => Ok(Side::Short),
        _ => Err(LedgerError::InvalidData),
    }
}

fn status_db(status: TradeStatus) -> &'static str {
    match status {
        TradeStatus::Pending => "PENDING",
        TradeStatus::Open => "OPEN",
        TradeStatus::Closed => "CLOSED",
        TradeStatus::Expired => "EXPIRED",
    }
}
fn read_record(row: &rusqlite::Row<'_>) -> Result<PaperRecord, rusqlite::Error> {
    let text = |index| row.get::<_, String>(index);
    let option_text = |index| row.get::<_, Option<String>>(index);
    let num = |index| {
        text(index)?
            .parse::<Decimal>()
            .map_err(|_| rusqlite::Error::InvalidQuery)
    };
    let opt_num = |index| {
        option_text(index)?
            .map(|v| {
                v.parse::<Decimal>()
                    .map_err(|_| rusqlite::Error::InvalidQuery)
            })
            .transpose()
    };
    let status = text(4)?;
    let side = text(3)?;
    let trade = PaperTrade {
        id: text(0)?,
        instrument: text(1)?,
        side: match side.as_str() {
            "LONG" => Side::Long,
            "SHORT" => Side::Short,
            _ => return Err(rusqlite::Error::InvalidQuery),
        },
        status: match status.as_str() {
            "PENDING" => TradeStatus::Pending,
            "OPEN" => TradeStatus::Open,
            "CLOSED" => TradeStatus::Closed,
            "EXPIRED" => TradeStatus::Expired,
            _ => return Err(rusqlite::Error::InvalidQuery),
        },
        entry_low: num(5)?,
        entry_high: num(6)?,
        entry_price: opt_num(7)?,
        stop_price: num(8)?,
        initial_stop_price: num(9)?,
        target_price: num(10)?,
        liquidation_price: opt_num(11)?,
        size: num(12)?,
        remaining_size: opt_num(13)?.unwrap_or(num(12)?),
        unit_multiplier: num(14)?,
        notional_usd: num(15)?,
        simulated_leverage: text(16)?.parse().unwrap_or(1),
        entry_fee_usd: num(17)?,
        partial_pnl_usd: num(18)?,
        partial_done: row.get::<_, i64>(19)? != 0,
        best_price: num(20)?,
        last_price: num(21)?,
        day_mark: opt_num(22)?.unwrap_or(Decimal::ZERO),
        day_mark_date: option_text(23)?.unwrap_or_default(),
    };
    Ok(PaperRecord {
        trade,
        market_type: text(2)?,
        expires_at: text(24)?,
        reason: option_text(25)?,
        mark_at_stage: num(26)?,
        opened_at: option_text(27)?,
        closed_at: option_text(28)?,
        exit_price: opt_num(29)?,
        pnl_usd: opt_num(30)?,
        daily_pnl_usd: opt_num(31)?,
        last_observed_at: option_text(32)?,
    })
}

fn initialize_schema(db: &Connection) -> Result<(), rusqlite::Error> {
    db.execute_batch(
        "BEGIN IMMEDIATE;
         CREATE TABLE IF NOT EXISTS paper_trades (
            id TEXT PRIMARY KEY, inst_id TEXT NOT NULL, market_type TEXT NOT NULL,
            side TEXT NOT NULL, entry_low TEXT NOT NULL, entry_high TEXT NOT NULL,
            stop_price TEXT NOT NULL, target_price TEXT NOT NULL, size TEXT NOT NULL,
            unit_multiplier TEXT NOT NULL, notional_usd TEXT NOT NULL, risk_cap_usd TEXT NOT NULL,
            status TEXT NOT NULL, mark_at_stage TEXT NOT NULL, entry_price TEXT,
            last_price TEXT, day_mark TEXT, day_mark_date TEXT, opened_at TEXT,
            closed_at TEXT, exit_price TEXT, pnl_usd TEXT, daily_pnl_usd TEXT,
            expires_at TEXT NOT NULL, reason TEXT, simulated_leverage TEXT,
            liquidation_price TEXT, initial_stop_price TEXT, remaining_size TEXT,
            entry_fee_usd TEXT, partial_pnl_usd TEXT, partial_done INTEGER NOT NULL DEFAULT 0,
            best_price TEXT, last_observed_at TEXT
         );
         CREATE INDEX IF NOT EXISTS idx_paper_trades_active ON paper_trades(status, inst_id);
         CREATE TABLE IF NOT EXISTS paper_daily (
            local_date TEXT PRIMARY KEY, equity_usd TEXT NOT NULL, realized_pnl_usd TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS paper_account (
            id INTEGER PRIMARY KEY CHECK (id=1), starting_equity_usd TEXT NOT NULL
         );
         COMMIT;",
    )?;
    let has_observation_column: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('paper_trades') WHERE name='last_observed_at')",
        [],
        |row| row.get(0),
    )?;
    if !has_observation_column {
        db.execute_batch("ALTER TABLE paper_trades ADD COLUMN last_observed_at TEXT;")?;
    }
    Ok(())
}
