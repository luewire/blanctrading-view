//! Owner-private Telegram delivery and command polling.
//! Telegram credentials remain in the existing owner-only JSON config.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use fs2::FileExt;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Deserialize)]
struct TelegramConfig {
    token: String,
    chat_id: String,
    #[serde(default)]
    bot_username: String,
}

#[derive(Default, Serialize, Deserialize)]
struct ListenerState {
    offset: i64,
}

fn data_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("HOME is unavailable.")?;
    Ok(PathBuf::from(home).join(".vibe-trading"))
}

fn read_config() -> Result<TelegramConfig, String> {
    let dir = data_dir()?;
    let path = dir.join("telegram_report.json");
    let parent = fs::symlink_metadata(&dir).map_err(|_| "Telegram config is unavailable.")?;
    let meta = fs::symlink_metadata(&path).map_err(|_| "Telegram config is unavailable.")?;
    let uid = unsafe { libc::geteuid() };
    if !parent.is_dir()
        || parent.uid() != uid
        || parent.permissions().mode() & 0o077 != 0
        || !meta.is_file()
        || meta.uid() != uid
        || meta.permissions().mode() & 0o077 != 0
    {
        return Err("Telegram config ownership or permissions are unsafe.".into());
    }
    let bytes = fs::read(path).map_err(|_| "Telegram config is unavailable.")?;
    let config: TelegramConfig =
        serde_json::from_slice(&bytes).map_err(|_| "Telegram config is invalid.")?;
    if config.token.is_empty() || config.chat_id.is_empty() {
        return Err("Telegram config is incomplete.".into());
    }
    Ok(config)
}

fn client() -> Result<Client, String> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .timeout(Duration::from_secs(35))
                .build()
                .map_err(|_| "Telegram client could not start.".into())
        })
        .as_ref()
        .map(Client::clone)
        .map_err(String::clone)
}

fn call(config: &TelegramConfig, method: &str, payload: &Value) -> Result<Value, String> {
    let url = format!("https://api.telegram.org/bot{}/{}", config.token, method);
    let response = client()?
        .post(url)
        .json(payload)
        .send()
        .map_err(|_| "Telegram request failed.".to_string())?;
    if !response.status().is_success() {
        return Err("Telegram request failed.".into());
    }
    let value: Value = response
        .json()
        .map_err(|_| "Telegram response was invalid.".to_string())?;
    if value.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err("Telegram rejected the request.".into());
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}

pub fn send_report(message: &str) -> Result<(), String> {
    let config = read_config()?;
    call(
        &config,
        "sendMessage",
        &json!({"chat_id":config.chat_id,"text":message}),
    )?;
    Ok(())
}

pub fn send_document(path: &std::path::Path, caption: &str) -> Result<(), String> {
    let config = read_config()?;
    let meta = fs::symlink_metadata(path).map_err(|_| "Backup file is unavailable.")?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.permissions().mode() & 0o077 != 0
    {
        return Err("Backup file permissions are unsafe.".into());
    }
    let token = &config.token;
    let file = reqwest::blocking::multipart::Part::file(path)
        .map_err(|_| "Backup file could not be opened for upload.")?;
    let form = reqwest::blocking::multipart::Form::new()
        .text("chat_id", config.chat_id.clone())
        .text("caption", caption.to_owned())
        .part("document", file);
    let response = client()?
        .post(format!("https://api.telegram.org/bot{token}/sendDocument"))
        .multipart(form)
        .send()
        .map_err(|_| "Telegram backup upload failed.")?;
    if !response.status().is_success() {
        return Err("Telegram backup upload failed.".into());
    }
    let body: Value = response
        .json()
        .map_err(|_| "Telegram backup response was invalid.")?;
    if body.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err("Telegram rejected the backup upload.".into());
    }
    Ok(())
}

pub fn notify_closed_trades(result: &Value) -> Result<(), String> {
    let dir = data_dir()?;
    let outbox_path = dir.join("paper_rust_close_outbox.json");
    let mut queued: Vec<Value> = if outbox_path.exists() {
        let meta =
            fs::symlink_metadata(&outbox_path).map_err(|_| "Paper close outbox unavailable.")?;
        if !meta.is_file()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.permissions().mode() & 0o077 != 0
        {
            return Err("Paper close outbox permissions are unsafe.".into());
        }
        serde_json::from_slice(
            &fs::read(&outbox_path).map_err(|_| "Paper close outbox unavailable.")?,
        )
        .map_err(|_| "Paper close outbox is invalid.")?
    } else {
        Vec::new()
    };
    if let Some(items) = result.get("results").and_then(Value::as_array) {
        for item in items {
            let instrument = item.get("instrument").and_then(Value::as_str).unwrap_or("");
            let side = item.get("side").and_then(Value::as_str).unwrap_or("");
            let signal_id = item.get("signal_id").and_then(Value::as_str).unwrap_or("");
            for event in item
                .get("events")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if event.get("event").and_then(Value::as_str) == Some("PAPER_CLOSED")
                    && !signal_id.is_empty()
                {
                    let closed = json!({"signal_id":signal_id,"instrument":instrument,"side":side,"reason":event.get("reason"),
                        "entry_price":event.get("entry_price"),"exit_price":event.get("exit_price"),"pnl_usd":event.get("pnl_usd")});
                    if !queued
                        .iter()
                        .any(|saved| saved.get("signal_id") == Some(&json!(signal_id)))
                    {
                        queued.push(closed);
                    }
                }
            }
        }
    }
    if queued.is_empty() {
        return Ok(());
    }
    fn save(path: &PathBuf, dir: &PathBuf, items: &[Value]) -> Result<(), String> {
        let temp = dir.join("paper_rust_close_outbox.tmp");
        fs::write(
            &temp,
            serde_json::to_vec(items).map_err(|_| "Could not encode paper notifications.")?,
        )
        .map_err(|_| "Could not save paper notification outbox.")?;
        fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))
            .map_err(|_| "Could not secure paper notification outbox.")?;
        fs::rename(&temp, path)
            .map_err(|_| "Could not commit paper notification outbox.".to_string())
    }
    save(&outbox_path, &dir, &queued)?;
    let labels = [
        ("TP1", "TAKE PROFIT"),
        ("STOP", "STOP LOSS"),
        ("BREAK_EVEN", "BREAK EVEN / STOP AT ENTRY"),
        ("TRAIL", "TRAILING STOP"),
        ("LIQUIDATION_ESTIMATE", "SIMULATED LIQUIDATION LIMIT"),
    ];
    let mut pending = Vec::new();
    for item in queued {
        let reason = item.get("reason").and_then(Value::as_str).unwrap_or("");
        let label = labels
            .iter()
            .find(|(code, _)| *code == reason)
            .map(|(_, label)| *label)
            .unwrap_or("POSITION CLOSED");
        let pnl = item
            .get("pnl_usd")
            .and_then(decimal_value)
            .unwrap_or_default();
        let message = format!(
            "📣 PAPER TRADING — POSISI SELESAI\n{} — {}\nHasil: {}\nEntry simulasi: {}\nExit simulasi: {}\nPnL simulasi: ${:+.2}\nTidak ada order OKX yang dikirim.",
            item.get("instrument")
                .and_then(Value::as_str)
                .unwrap_or("Instrumen"),
            item.get("side").and_then(Value::as_str).unwrap_or(""),
            label,
            item.get("entry_price")
                .map(value_text)
                .unwrap_or_else(|| "—".into()),
            item.get("exit_price")
                .map(value_text)
                .unwrap_or_else(|| "—".into()),
            pnl
        );
        if send_report(&message).is_err() {
            pending.push(item);
        }
    }
    save(&outbox_path, &dir, &pending)
}

fn decimal_value(value: &Value) -> Option<rust_decimal::Decimal> {
    match value {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.to_string().parse().ok(),
        _ => None,
    }
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => "—".into(),
    }
}

fn state_path() -> Result<PathBuf, String> {
    Ok(data_dir()?.join("telegram_rust_state.json"))
}

fn load_state(path: &PathBuf, config: &TelegramConfig) -> Result<ListenerState, String> {
    if path.exists() {
        let meta =
            fs::symlink_metadata(path).map_err(|_| "Telegram listener state is unavailable.")?;
        if !meta.is_file()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.permissions().mode() & 0o077 != 0
        {
            return Err("Telegram listener state permissions are unsafe.".into());
        }
        return serde_json::from_slice(
            &fs::read(path).map_err(|_| "Telegram listener state is unavailable.")?,
        )
        .map_err(|_| "Telegram listener state is invalid.".into());
    }
    // Skip setup backlog: the listener only reacts to commands sent after it starts.
    let latest = call(
        config,
        "getUpdates",
        &json!({"offset":-1,"timeout":0,"allowed_updates":["message"]}),
    )?;
    let offset = latest
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.get("update_id").and_then(Value::as_i64))
        .max()
        .unwrap_or(-1)
        + 1;
    Ok(ListenerState { offset })
}

fn save_state(path: &PathBuf, state: &ListenerState) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    fs::write(
        &tmp,
        serde_json::to_vec(state).map_err(|_| "Could not encode Telegram state.")?,
    )
    .map_err(|_| "Could not save Telegram state.")?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
        .map_err(|_| "Could not secure Telegram state.")?;
    fs::rename(&tmp, path).map_err(|_| "Could not save Telegram state.".to_string())
}

fn launch_analysis(command: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|_| "Rust bot executable path unavailable.")?;
    let mut process = Command::new(exe);
    if matches!(command, "/check" | "/analyze") {
        process.arg("demo-check").arg("--notify");
    } else {
        process
            .arg("analysis")
            .arg("--manual")
            .arg(format!("--telegram-command={command}"));
    }
    process
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|_| "Analysis process could not start.".to_string())?;
    Ok(())
}

pub fn listen() -> Result<(), String> {
    let config = read_config()?;
    let dir = data_dir()?;
    let lock_path = dir.join("telegram_rust.lock");
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
        .map_err(|_| "Could not open Telegram listener lock.".to_string())?;
    fs::set_permissions(
        dir.join("telegram_rust.lock"),
        fs::Permissions::from_mode(0o600),
    )
    .map_err(|_| "Could not secure Telegram listener lock.".to_string())?;
    lock.try_lock_exclusive()
        .map_err(|_| "Telegram listener is already running.".to_string())?;
    let path = state_path()?;
    let mut state = load_state(&path, &config)?;
    save_state(&path, &state)?;
    loop {
        match call(
            &config,
            "getUpdates",
            &json!({"offset":state.offset,"timeout":25,"allowed_updates":["message"]}),
        ) {
            Ok(updates) => {
                if let Some(items) = updates.as_array() {
                    for update in items {
                        state.offset = update
                            .get("update_id")
                            .and_then(Value::as_i64)
                            .unwrap_or(state.offset)
                            + 1;
                        let message = update.get("message").unwrap_or(&Value::Null);
                        let chat = message.get("chat").unwrap_or(&Value::Null);
                        let chat_id = chat
                            .get("id")
                            .map(|v| v.to_string().trim_matches('"').to_owned())
                            .unwrap_or_default();
                        if chat_id != config.chat_id
                            || chat.get("type").and_then(Value::as_str) != Some("private")
                        {
                            continue;
                        }
                        let text = message
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        let first = text
                            .split_whitespace()
                            .next()
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        let command = if !config.bot_username.is_empty() {
                            first
                                .strip_suffix(&format!(
                                    "@{}",
                                    config
                                        .bot_username
                                        .trim_start_matches('@')
                                        .to_ascii_lowercase()
                                ))
                                .unwrap_or(&first)
                        } else {
                            &first
                        };
                        if command == "/trader-news" {
                            save_state(&path, &state)?;
                            let report =
                                crate::research::news_digest().unwrap_or_else(|error| error);
                            call(
                                &config,
                                "sendMessage",
                                &json!({"chat_id":config.chat_id,"text":report}),
                            )?;
                            continue;
                        }
                        if command == "/trader-copycat" {
                            save_state(&path, &state)?;
                            let report = match text.split_whitespace().nth(1) {
                                Some(code) => crate::research::copycat_digest(code)
                                    .unwrap_or_else(|error| error),
                                None => "Format: /trader-copycat UNIQUE_CODE\nMasukkan uniqueCode dari profil lead trader OKX. Data hanya dipantau; bot tidak menyalin order.".into(),
                            };
                            call(
                                &config,
                                "sendMessage",
                                &json!({"chat_id":config.chat_id,"text":report}),
                            )?;
                            continue;
                        }
                        if command == "/history" {
                            save_state(&path, &state)?;
                            let history =
                                crate::paper_service::paper_history(10).unwrap_or_else(|_| {
                                    "Riwayat paper belum bisa dibaca. Coba lagi sebentar.".into()
                                });
                            call(
                                &config,
                                "sendMessage",
                                &json!({"chat_id":config.chat_id,"text":history}),
                            )?;
                            continue;
                        }
                        if !matches!(command, "/check" | "/analyze") {
                            continue;
                        }
                        call(
                            &config,
                            "sendMessage",
                            &json!({"chat_id":config.chat_id,"text":format!("Permintaan {command} diterima. Analisis deterministik OKX sedang diproses; hasil dikirim ke chat ini. Tidak ada order yang dikirim dari perintah ini.")}),
                        )?;
                        save_state(&path, &state)?;
                        if launch_analysis(command).is_err() {
                            let _ = call(
                                &config,
                                "sendMessage",
                                &json!({"chat_id":config.chat_id,"text":"Analisis gagal dimulai. Tidak ada sinyal paper baru yang dibuat."}),
                            );
                        }
                    }
                }
                save_state(&path, &state)?;
            }
            Err(_) => thread::sleep(Duration::from_secs(5)),
        }
    }
}
