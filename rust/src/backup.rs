//! Owner-only SQLite backups for the isolated Rust paper ledger.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;

use chrono::Utc;

use crate::ledger::PaperLedger;

pub fn backup_and_send() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("HOME is unavailable.")?;
    let directory = PathBuf::from(home)
        .join(".vibe-trading")
        .join("backups-rust");
    fs::create_dir_all(&directory).map_err(|_| "Backup directory unavailable.")?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
        .map_err(|_| "Could not secure backup directory.")?;
    let name = format!(
        "paper_aggressive_rust-{}.sqlite3",
        Utc::now().format("%Y%m%dT%H%M%SZ")
    );
    let destination = directory.join(name);
    let ledger = PaperLedger::open_default().map_err(|_| "Paper ledger unavailable.")?;
    ledger
        .backup_to(&destination)
        .map_err(|_| "SQLite paper backup failed its integrity check.")?;
    crate::telegram::send_document(
        &destination,
        "OKX Rust paper ledger backup. Simulated data only; no credentials.",
    )?;

    let mut files: Vec<_> = fs::read_dir(&directory)
        .map_err(|_| "Could not list backup directory.")?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("paper_aggressive_rust-") && n.ends_with(".sqlite3"))
        })
        .collect();
    files.sort_by_key(|path| fs::metadata(path).and_then(|meta| meta.modified()).ok());
    let remove_count = files.len().saturating_sub(7);
    for old in files.into_iter().take(remove_count) {
        let meta = fs::symlink_metadata(&old).map_err(|_| "Backup rotation failed.")?;
        if meta.is_file()
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.permissions().mode() & 0o077 == 0
        {
            fs::remove_file(old).map_err(|_| "Backup rotation failed.")?;
        }
    }
    Ok(destination)
}
