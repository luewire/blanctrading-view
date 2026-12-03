//! Starts the external Antigravity CLI for one paper-analysis cycle.

use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use fs2::FileExt;

struct Unlock<'a>(&'a fs::File);
impl Drop for Unlock<'_> {
    fn drop(&mut self) {
        let _ = FileExt::unlock(self.0);
    }
}

fn home_path(name: &str) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("HOME is unavailable.")?;
    Ok(PathBuf::from(home).join(".vibe-trading").join(name))
}

fn notify(message: &str) {
    let _ = crate::telegram::send_report(message);
}

pub fn run(manual: bool, telegram_command: &str) -> Result<(), String> {
    if !manual && !crate::training::cycle_is_active()? {
        return Ok(());
    }
    let dir = home_path("")?;
    fs::create_dir_all(&dir).map_err(|_| "Private bot state directory unavailable.")?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
        .map_err(|_| "Could not secure bot state directory.")?;
    let lock_path = home_path("analysis_rust.lock")?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
        .map_err(|_| "Could not open analysis lock.")?;
    fs::set_permissions(
        home_path("analysis_rust.lock")?,
        fs::Permissions::from_mode(0o600),
    )
    .map_err(|_| "Could not secure analysis lock.")?;
    if let Err(error) = lock.try_lock_exclusive() {
        if error.kind() == io::ErrorKind::WouldBlock {
            if manual {
                notify(
                    "Analisis paper Rust lain masih berjalan. Tunggu hasilnya sebelum meminta analisis baru.",
                );
            }
            return Ok(());
        }
        return Err("Could not acquire analysis lock.".into());
    }
    let _unlock = Unlock(&lock);
    let prompt_path = std::env::var_os("BLANC_PROMPT_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/opt/vibe-trading/paper_cycle_prompt.txt"));
    let source =
        fs::read_to_string(prompt_path).map_err(|_| "Paper analysis prompt is unavailable.")?;
    let mut lines: Vec<String> = source.lines().map(str::to_owned).collect();
    if let Some(first) = lines.first_mut() {
        *first = if manual {
            format!(
                "Jalankan satu siklus SIMULASI paper trading OKX sekarang atas permintaan Telegram {telegram_command}. Jangan membuat jadwal baru."
            )
        } else {
            "Jalankan satu siklus pemindaian dan simulasi paper trading OKX; mode ini hanya mencatat ledger Rust yang terpisah.".into()
        };
    }
    if !manual {
        for line in &mut lines {
            if line.starts_with("5)") {
                *line = "5) Siklus otomatis: jangan mengirim laporan scan/NO PAPER TRADE ke Telegram. Stage hanya sinyal paper yang lolos seluruh gate; pemantau Rust mengirim notifikasi hanya saat posisi paper ditutup.".into();
                break;
            }
        }
    }
    if manual {
        lines.push("Privasi Telegram: boleh tampilkan equity total dan risiko nominal paper yang diizinkan pemilik. Jangan tampilkan rincian saldo per token, jumlah/ukuran posisi OKX live, PnL live, harga entry live, atau harga likuidasi live. Angka posisi paper hanya boleh disebut sebagai simulasi.".into());
    }
    let prompt = lines.join("\n");
    let agy = std::env::var_os("BLANC_AGY_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/vibetrading/.local/bin/agy"));
    let mut child = Command::new(agy)
        .arg("-p")
        .arg(prompt)
        .arg("--model=gemini-4-hydrogen-low")
        .arg("--mode=default")
        .arg("--print-timeout=12m")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Antigravity CLI could not start; no paper signal was created.".to_string())?;
    let deadline = Instant::now() + Duration::from_secs(750);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => {
                if manual {
                    notify(
                        "Analisis paper gagal dijalankan. Tidak ada sinyal simulasi baru yang dipastikan.",
                    );
                }
                return Err("Antigravity analysis process returned an error.".into());
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_secs(1)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                if manual {
                    notify(
                        "Analisis paper melewati batas waktu. Tidak ada sinyal baru yang dipastikan.",
                    );
                }
                return Err("Antigravity analysis timed out.".into());
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                if manual {
                    notify(
                        "Analisis paper gagal diperiksa. Tidak ada sinyal baru yang dipastikan.",
                    );
                }
                return Err("Antigravity analysis status could not be read.".into());
            }
        }
    }
}
