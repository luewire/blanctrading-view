//! Private Demo trade ledger and reproducible CSV scorecard.

use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::Utc;
use fs2::FileExt;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use rust_decimal::Decimal;

#[derive(Debug, Clone)]
pub struct DemoTrade {
    pub signal_id: String,
    pub client_order_id: String,
    pub algo_client_id: String,
    pub order_id: Option<String>,
    pub position_id: Option<String>,
    pub instrument: String,
    pub direction: String,
    pub contracts: Decimal,
    pub contract_value: Decimal,
    pub leverage: u32,
    pub entry_price: Decimal,
    pub stop_price: Decimal,
    pub target_price: Decimal,
    pub risk_usd: Decimal,
    pub equity_before: Decimal,
    pub opened_at: String,
    pub adx_4h: Decimal,
    pub trend_gap_pct: Decimal,
    pub pullback_atr: Decimal,
}

#[derive(Debug, Clone)]
pub struct OpenDemoTrade {
    pub signal_id: String,
    pub position_id: Option<String>,
    pub algo_client_id: String,
    pub instrument: String,
    pub direction: String,
    pub contracts: Decimal,
    pub contract_value: Decimal,
    pub entry_price: Decimal,
    pub stop_price: Decimal,
    pub target_price: Decimal,
    pub risk_usd: Decimal,
    pub equity_before: Decimal,
    pub opened_at: String,
    pub adx_4h: Decimal,
    pub trend_gap_pct: Decimal,
    pub pullback_atr: Decimal,
}

pub struct DemoLedger {
    connection: Connection,
    _lock: fs::File,
    pub directory: PathBuf,
}

impl DemoLedger {
    pub fn open_default() -> Result<Self, String> {
        let home = std::env::var_os("HOME").ok_or("HOME is unavailable.")?;
        Self::open(
            &PathBuf::from(home)
                .join(".vibe-trading")
                .join("demo-trading"),
        )
    }

    fn open(directory: &Path) -> Result<Self, String> {
        unsafe {
            libc::umask(0o077);
        }
        let parent = directory.parent().ok_or("Demo ledger path is invalid.")?;
        match fs::symlink_metadata(parent) {
            Ok(meta) => {
                if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } {
                    return Err("Demo state directory ownership is unsafe.".into());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(parent)
                    .map_err(|_| "Could not create private Demo state directory.")?;
            }
            Err(_) => return Err("Demo state directory is unavailable.".into()),
        }
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
            .map_err(|_| "Could not secure Demo state directory.")?;
        let parent_meta =
            fs::symlink_metadata(parent).map_err(|_| "Demo state directory is unavailable.")?;
        if !parent_meta.is_dir()
            || parent_meta.uid() != unsafe { libc::geteuid() }
            || parent_meta.permissions().mode() & 0o077 != 0
        {
            return Err("Demo state directory permissions are unsafe.".into());
        }
        fs::create_dir_all(directory).map_err(|_| "Could not create private Demo ledger.")?;
        let uid = unsafe { libc::geteuid() };
        let meta = fs::symlink_metadata(directory).map_err(|_| "Demo ledger is unavailable.")?;
        if !meta.is_dir() || meta.uid() != uid {
            return Err("Demo ledger directory ownership is unsafe.".into());
        }
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
            .map_err(|_| "Could not secure Demo ledger directory.")?;
        let lock_path = directory.join("trader.lock");
        if let Ok(meta) = fs::symlink_metadata(&lock_path) {
            if !meta.is_file() || meta.uid() != uid {
                return Err("Demo trader lock ownership is unsafe.".into());
            }
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&lock_path)
            .map_err(|_| "Could not open Demo trader lock.")?;
        if !lock
            .metadata()
            .map_err(|_| "Could not inspect Demo trader lock.")?
            .is_file()
        {
            return Err("Demo trader lock is invalid.".into());
        }
        lock.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| "Could not secure Demo trader lock.")?;
        lock.try_lock_exclusive()
            .map_err(|_| "Another Demo trader cycle is running.")?;
        let db_path = directory.join("forward_test.sqlite3");
        match fs::symlink_metadata(&db_path) {
            Ok(db_meta) => {
                if !db_meta.is_file() || db_meta.uid() != uid {
                    return Err("Demo ledger database ownership is unsafe.".into());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err("Demo ledger is unavailable.".into()),
        }
        let connection = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| "Could not open Demo ledger database.")?;
        fs::set_permissions(&db_path, fs::Permissions::from_mode(0o600))
            .map_err(|_| "Could not secure Demo ledger database.")?;
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA synchronous=FULL;
                 PRAGMA foreign_keys=ON;
                 CREATE TABLE IF NOT EXISTS demo_signals (
                    signal_id TEXT PRIMARY KEY,
                    client_order_id TEXT NOT NULL UNIQUE,
                    instrument TEXT NOT NULL,
                    state TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    note TEXT
                 );
                 CREATE TABLE IF NOT EXISTS demo_trades (
                    signal_id TEXT PRIMARY KEY REFERENCES demo_signals(signal_id),
                    order_id TEXT,
                    position_id TEXT,
                    algo_client_id TEXT NOT NULL,
                    instrument TEXT NOT NULL,
                    direction TEXT NOT NULL,
                    contracts TEXT NOT NULL,
                    contract_value TEXT NOT NULL,
                    leverage INTEGER NOT NULL,
                    entry_price TEXT NOT NULL,
                    stop_price TEXT NOT NULL,
                    target_price TEXT NOT NULL,
                    risk_usd TEXT NOT NULL,
                    equity_before TEXT NOT NULL,
                    opened_at TEXT NOT NULL,
                    closed_at TEXT,
                    exit_price TEXT,
                    gross_pnl_usd TEXT,
                    fee_usd TEXT,
                    funding_usd TEXT,
                    net_pnl_usd TEXT,
                    r_multiple TEXT,
                    close_reason TEXT
                    ,adx_4h TEXT NOT NULL DEFAULT '0'
                    ,trend_gap_pct TEXT NOT NULL DEFAULT '0'
                    ,pullback_atr TEXT NOT NULL DEFAULT '0'
                 );
                 CREATE INDEX IF NOT EXISTS idx_demo_trade_open ON demo_trades(closed_at, instrument);
                 CREATE TABLE IF NOT EXISTS demo_daily_equity (
                    utc_day TEXT PRIMARY KEY,
                    start_equity_usd TEXT NOT NULL,
                    stop_notified INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE IF NOT EXISTS demo_milestones (
                    name TEXT PRIMARY KEY,
                    sent_at TEXT NOT NULL
                 );",
            )
            .map_err(|_| "Could not initialize Demo ledger schema.")?;
        // Idempotent migration for ledgers created before the learner features.
        let mut columns = connection
            .prepare("PRAGMA table_info(demo_trades)")
            .map_err(|_| "Could not inspect Demo ledger schema.")?;
        let names = columns
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|_| "Could not inspect Demo ledger columns.")?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "Could not read Demo ledger columns.")?;
        drop(columns);
        for (name, declaration) in [
            ("adx_4h", "TEXT NOT NULL DEFAULT '0'"),
            ("trend_gap_pct", "TEXT NOT NULL DEFAULT '0'"),
            ("pullback_atr", "TEXT NOT NULL DEFAULT '0'"),
        ] {
            if !names.iter().any(|existing| existing == name) {
                connection
                    .execute(
                        &format!("ALTER TABLE demo_trades ADD COLUMN {name} {declaration}"),
                        [],
                    )
                    .map_err(|_| "Could not migrate Demo learner features.")?;
            }
        }
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = directory.join(format!("forward_test.sqlite3{suffix}"));
            if let Ok(sidecar_meta) = fs::symlink_metadata(&sidecar) {
                if !sidecar_meta.is_file() || sidecar_meta.uid() != uid {
                    return Err("Demo ledger sidecar ownership is unsafe.".into());
                }
                fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o600))
                    .map_err(|_| "Could not secure Demo ledger sidecar.")?;
            }
        }
        Ok(Self {
            connection,
            _lock: lock,
            directory: directory.to_path_buf(),
        })
    }

    pub fn signal_seen(&self, signal_id: &str) -> Result<bool, String> {
        self.connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM demo_signals WHERE signal_id=?1)",
                [signal_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|_| "Could not read Demo signal history.".into())
    }

    pub fn record_intent(
        &self,
        signal_id: &str,
        client_order_id: &str,
        instrument: &str,
        state: &str,
        note: &str,
    ) -> Result<(), String> {
        self.connection
            .execute(
                "INSERT OR IGNORE INTO demo_signals(signal_id,client_order_id,instrument,state,created_at,note) VALUES(?1,?2,?3,?4,?5,?6)",
                params![signal_id, client_order_id, instrument, state, Utc::now().to_rfc3339(), note],
            )
            .map_err(|_| "Could not persist Demo order intent.".to_string())?;
        Ok(())
    }

    pub fn update_intent(&self, signal_id: &str, state: &str, note: &str) -> Result<(), String> {
        self.connection
            .execute(
                "UPDATE demo_signals SET state=?2,note=?3 WHERE signal_id=?1",
                params![signal_id, state, note],
            )
            .map_err(|_| "Could not update Demo order intent.".to_string())?;
        Ok(())
    }

    pub fn intent_by_client_id(
        &self,
        client_order_id: &str,
    ) -> Result<Option<(String, String)>, String> {
        self.connection
            .query_row(
                "SELECT signal_id,state FROM demo_signals WHERE client_order_id=?1",
                [client_order_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|_| "Could not read Demo order intent.".into())
    }

    pub fn intent_state(&self, signal_id: &str) -> Result<Option<String>, String> {
        self.connection
            .query_row(
                "SELECT state FROM demo_signals WHERE signal_id=?1",
                [signal_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| "Could not read Demo order intent state.".into())
    }

    pub fn has_unresolved_intents(&self) -> Result<bool, String> {
        self.connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM demo_signals WHERE state IN ('SUBMITTING','UNKNOWN'))",
                [],
                |row| row.get(0),
            )
            .map_err(|_| "Could not inspect unresolved Demo order intents.".into())
    }

    pub fn save_open_trade(&self, trade: &DemoTrade) -> Result<(), String> {
        let tx = self
            .connection
            .unchecked_transaction()
            .map_err(|_| "Could not open Demo ledger transaction.")?;
        tx.execute(
            "UPDATE demo_signals SET state='OPEN',note='Exchange fill reconciled' WHERE signal_id=?1",
            [&trade.signal_id],
        )
        .map_err(|_| "Could not update Demo signal state.")?;
        tx.execute(
            "INSERT OR IGNORE INTO demo_trades(
                signal_id,order_id,position_id,algo_client_id,instrument,direction,contracts,contract_value,leverage,
                entry_price,stop_price,target_price,risk_usd,equity_before,opened_at,adx_4h,trend_gap_pct,pullback_atr
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
            params![
                trade.signal_id,
                trade.order_id,
                trade.position_id,
                trade.algo_client_id,
                trade.instrument,
                trade.direction,
                trade.contracts.to_string(),
                trade.contract_value.to_string(),
                trade.leverage,
                trade.entry_price.to_string(),
                trade.stop_price.to_string(),
                trade.target_price.to_string(),
                trade.risk_usd.to_string(),
                trade.equity_before.to_string(),
                trade.opened_at,
                trade.adx_4h.to_string(), trade.trend_gap_pct.to_string(), trade.pullback_atr.to_string(),
            ],
        )
        .map_err(|_| "Could not save Demo fill.".to_string())?;
        tx.commit()
            .map_err(|_| "Could not commit Demo fill.".into())
    }

    pub fn open_trades(&self) -> Result<Vec<OpenDemoTrade>, String> {
        let mut statement = self.connection.prepare(
            "SELECT signal_id,position_id,algo_client_id,instrument,direction,contracts,contract_value,entry_price,stop_price,target_price,risk_usd,equity_before,opened_at,adx_4h,trend_gap_pct,pullback_atr FROM demo_trades WHERE closed_at IS NULL ORDER BY opened_at",
        ).map_err(|_| "Could not query open Demo trades.")?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, String>(11)?,
                    row.get::<_, String>(12)?,
                    row.get::<_, String>(13)?,
                    row.get::<_, String>(14)?,
                    row.get::<_, String>(15)?,
                ))
            })
            .map_err(|_| "Could not read open Demo trades.")?;
        rows.map(|row| {
            let (
                signal_id,
                position_id,
                algo_client_id,
                instrument,
                direction,
                contracts,
                contract_value,
                entry_price,
                stop_price,
                target_price,
                risk_usd,
                equity_before,
                opened_at,
                adx_4h,
                trend_gap_pct,
                pullback_atr,
            ) = row.map_err(|_| "Could not read open Demo trade.")?;
            Ok(OpenDemoTrade {
                signal_id,
                position_id,
                algo_client_id,
                instrument,
                direction,
                contracts: parse_decimal(&contracts)?,
                contract_value: parse_decimal(&contract_value)?,
                entry_price: parse_decimal(&entry_price)?,
                stop_price: parse_decimal(&stop_price)?,
                target_price: parse_decimal(&target_price)?,
                risk_usd: parse_decimal(&risk_usd)?,
                equity_before: parse_decimal(&equity_before)?,
                opened_at,
                adx_4h: parse_decimal(&adx_4h)?,
                trend_gap_pct: parse_decimal(&trend_gap_pct)?,
                pullback_atr: parse_decimal(&pullback_atr)?,
            })
        })
        .collect()
    }

    pub fn set_daily_start_equity(
        &self,
        utc_day: &str,
        equity: Decimal,
    ) -> Result<Decimal, String> {
        self.connection
            .execute(
                "INSERT OR IGNORE INTO demo_daily_equity(utc_day,start_equity_usd) VALUES(?1,?2)",
                params![utc_day, equity.to_string()],
            )
            .map_err(|_| "Could not store UTC day starting equity.")?;
        let value: String = self
            .connection
            .query_row(
                "SELECT start_equity_usd FROM demo_daily_equity WHERE utc_day=?1",
                [utc_day],
                |row| row.get(0),
            )
            .map_err(|_| "Could not read UTC day starting equity.")?;
        parse_decimal(&value)
    }

    pub fn daily_stop_notified(&self, utc_day: &str) -> Result<bool, String> {
        self.connection
            .query_row(
                "SELECT stop_notified FROM demo_daily_equity WHERE utc_day=?1",
                [utc_day],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|_| "Could not read daily stop notification state.".into())
    }

    pub fn mark_daily_stop_notified(&self, utc_day: &str) -> Result<(), String> {
        self.connection
            .execute(
                "UPDATE demo_daily_equity SET stop_notified=1 WHERE utc_day=?1",
                [utc_day],
            )
            .map_err(|_| "Could not record daily stop notification.".to_string())?;
        Ok(())
    }

    pub fn close_trade(
        &self,
        signal_id: &str,
        position_id: Option<&str>,
        closed_at: &str,
        exit_price: Decimal,
        gross_pnl: Decimal,
        fee: Decimal,
        funding: Decimal,
        net_pnl: Decimal,
        reason: &str,
    ) -> Result<(), String> {
        let risk: Option<String> = self
            .connection
            .query_row(
                "SELECT risk_usd FROM demo_trades WHERE signal_id=?1 AND closed_at IS NULL",
                [signal_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| "Could not read Demo close risk.")?;
        let Some(risk) = risk else { return Ok(()) };
        let risk = parse_decimal(&risk)?;
        let r_multiple = if risk > Decimal::ZERO {
            net_pnl / risk
        } else {
            Decimal::ZERO
        };
        self.connection.execute(
            "UPDATE demo_trades SET position_id=COALESCE(?2,position_id),closed_at=?3,exit_price=?4,
             gross_pnl_usd=?5,fee_usd=?6,funding_usd=?7,net_pnl_usd=?8,r_multiple=?9,close_reason=?10
             WHERE signal_id=?1 AND closed_at IS NULL",
            params![signal_id, position_id, closed_at, exit_price.to_string(), gross_pnl.to_string(),
                fee.to_string(), funding.to_string(), net_pnl.to_string(), r_multiple.to_string(), reason],
        ).map_err(|_| "Could not reconcile closed Demo trade.")?;
        self.connection
            .execute(
                "UPDATE demo_signals SET state='CLOSED',note=?2 WHERE signal_id=?1",
                params![signal_id, reason],
            )
            .map_err(|_| "Could not update closed Demo signal.")?;
        Ok(())
    }

    pub fn export_scorecard(&self) -> Result<PathBuf, String> {
        let mut statement = self.connection.prepare(
            "SELECT signal_id,opened_at,closed_at,instrument,direction,entry_price,exit_price,contracts,contract_value,leverage,stop_price,target_price,fee_usd,funding_usd,gross_pnl_usd,net_pnl_usd,r_multiple,risk_usd,equity_before,close_reason
             FROM demo_trades WHERE closed_at IS NOT NULL ORDER BY closed_at,signal_id",
        ).map_err(|_| "Could not prepare Demo scorecard.")?;
        let rows = statement
            .query_map([], |row| {
                let mut fields = Vec::with_capacity(20);
                for column in 0..20 {
                    fields.push(row.get::<_, Option<String>>(column)?.unwrap_or_default());
                }
                Ok(fields)
            })
            .map_err(|_| "Could not read Demo scorecard.")?;
        let mut trades = Vec::new();
        for row in rows {
            trades.push(row.map_err(|_| "Could not read Demo scorecard row.")?);
        }
        let path = self.directory.join("forward_test.csv");
        let temporary = self
            .directory
            .join(format!("forward_test.csv.{}.tmp", std::process::id()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|_| "Could not create Demo scorecard CSV.")?;
        let mut writer = io::BufWriter::new(file);
        use std::io::Write;
        writeln!(writer,"signal_id,opened_at,closed_at,pair,direction,entry,exit,contracts,ctVal,max_leverage,stop,take_profit,fee_usd,funding_usd,gross_pnl_usd,net_pnl_usd,R,risk_usd,equity_before,running_win_rate,profit_factor,max_drawdown_usd,max_drawdown_pct,close_reason")
            .map_err(|_| "Could not write Demo scorecard CSV.")?;
        let mut wins = 0usize;
        let mut count = 0usize;
        let mut gross_wins = Decimal::ZERO;
        let mut gross_losses = Decimal::ZERO;
        let mut cumulative = Decimal::ZERO;
        let mut starting_equity: Option<Decimal> = None;
        let mut peak_equity: Option<Decimal> = None;
        let mut maximum_drawdown = Decimal::ZERO;
        let mut maximum_drawdown_pct = Decimal::ZERO;
        for mut trade in trades {
            let pnl = parse_decimal(&trade[15])?;
            let equity_before = parse_decimal(&trade[18])?;
            let curve_start = *starting_equity.get_or_insert(equity_before);
            count += 1;
            if pnl > Decimal::ZERO {
                wins += 1;
                gross_wins += pnl;
            }
            if pnl < Decimal::ZERO {
                gross_losses += pnl.abs();
            }
            cumulative += pnl;
            let current_equity = curve_start + cumulative;
            let peak = peak_equity.unwrap_or(current_equity).max(current_equity);
            peak_equity = Some(peak);
            let drawdown = peak - current_equity;
            maximum_drawdown = maximum_drawdown.max(drawdown);
            if peak > Decimal::ZERO {
                maximum_drawdown_pct =
                    maximum_drawdown_pct.max(drawdown / peak * Decimal::from(100u32));
            }
            let win_rate = Decimal::from(wins) * Decimal::from(100u32) / Decimal::from(count);
            let profit_factor = if gross_losses > Decimal::ZERO {
                (gross_wins / gross_losses).to_string()
            } else if gross_wins > Decimal::ZERO {
                "INF".into()
            } else {
                "".into()
            };
            trade.push(win_rate.to_string());
            trade.push(profit_factor);
            trade.push(maximum_drawdown.to_string());
            trade.push(maximum_drawdown_pct.to_string());
            let close_reason = trade.remove(19);
            trade.push(close_reason);
            let encoded = trade
                .iter()
                .map(|field| csv_escape(field))
                .collect::<Vec<_>>()
                .join(",");
            writeln!(writer, "{encoded}").map_err(|_| "Could not write Demo scorecard CSV.")?;
        }
        writer
            .flush()
            .map_err(|_| "Could not flush Demo scorecard CSV.")?;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))
            .map_err(|_| "Could not secure Demo scorecard CSV.")?;
        fs::rename(temporary, &path).map_err(|_| "Could not save Demo scorecard CSV.")?;
        Ok(path)
    }

    pub fn closed_trade_count(&self) -> Result<usize, String> {
        self.connection
            .query_row(
                "SELECT COUNT(*) FROM demo_trades WHERE closed_at IS NOT NULL",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| usize::try_from(count).unwrap_or(0))
            .map_err(|_| "Could not count closed Demo trades.".into())
    }

    pub fn learning_samples(&self) -> Result<Vec<crate::demo_learning::Sample>, String> {
        let mut statement = self.connection.prepare("SELECT adx_4h,trend_gap_pct,pullback_atr,r_multiple FROM demo_trades WHERE closed_at IS NOT NULL AND CAST(adx_4h AS REAL)>0 AND r_multiple IS NOT NULL ORDER BY closed_at")
            .map_err(|_| "Could not query Demo learning history.")?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(|_| "Could not read Demo learning history.")?;
        rows.map(|row| {
            let (adx_4h, trend_gap_pct, pullback_atr, net_r) =
                row.map_err(|_| "Could not read Demo learning sample.")?;
            Ok(crate::demo_learning::Sample {
                adx_4h: parse_decimal(&adx_4h)?,
                trend_gap_pct: parse_decimal(&trend_gap_pct)?,
                pullback_atr: parse_decimal(&pullback_atr)?,
                net_r: parse_decimal(&net_r)?,
            })
        })
        .collect()
    }

    pub fn milestone_sent(&self, name: &str) -> Result<bool, String> {
        self.connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM demo_milestones WHERE name=?1)",
                [name],
                |row| row.get(0),
            )
            .map_err(|_| "Could not read Demo report milestone.".into())
    }

    pub fn mark_milestone_sent(&self, name: &str) -> Result<(), String> {
        self.connection
            .execute(
                "INSERT OR IGNORE INTO demo_milestones(name,sent_at) VALUES(?1,?2)",
                params![name, Utc::now().to_rfc3339()],
            )
            .map_err(|_| "Could not store Demo report milestone.".to_string())?;
        Ok(())
    }
}

fn parse_decimal(value: &str) -> Result<Decimal, String> {
    Decimal::from_str(value).map_err(|_| "Demo ledger contains invalid numeric data.".into())
}

fn csv_escape(value: &str) -> String {
    if value
        .chars()
        .any(|character| matches!(character, ',' | '"' | '\n' | '\r'))
    {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}
