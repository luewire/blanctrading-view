//! Owner-only credentials for the isolated OKX Demo Trading profile.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct DemoCredentials {
    pub api_key: String,
    pub secret_key: String,
    pub passphrase: String,
}

fn data_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("HOME is unavailable.")?;
    Ok(PathBuf::from(home).join(".vibe-trading"))
}

fn credentials_path() -> Result<PathBuf, String> {
    Ok(data_dir()?.join("okx_demo_trade.json"))
}

pub fn load() -> Result<DemoCredentials, String> {
    let directory = data_dir()?;
    let path = credentials_path()?;
    let uid = unsafe { libc::geteuid() };
    let dir_meta = fs::symlink_metadata(&directory)
        .map_err(|_| "OKX Demo credentials are not configured.".to_string())?;
    let meta = fs::symlink_metadata(&path)
        .map_err(|_| "OKX Demo credentials are not configured.".to_string())?;
    if !dir_meta.is_dir()
        || dir_meta.uid() != uid
        || dir_meta.permissions().mode() & 0o077 != 0
        || !meta.is_file()
        || meta.uid() != uid
        || meta.permissions().mode() & 0o077 != 0
    {
        return Err("OKX Demo credentials have unsafe ownership or permissions.".into());
    }
    let credentials: DemoCredentials = serde_json::from_slice(
        &fs::read(path).map_err(|_| "OKX Demo credentials are unavailable.".to_string())?,
    )
    .map_err(|_| "OKX Demo credentials are malformed.".to_string())?;
    if credentials.api_key.is_empty()
        || credentials.secret_key.is_empty()
        || credentials.passphrase.is_empty()
    {
        return Err("OKX Demo credentials are incomplete.".into());
    }
    Ok(credentials)
}

fn read_hidden(label: &str) -> Result<String, String> {
    print!("{label}");
    io::stdout()
        .flush()
        .map_err(|_| "Terminal output failed.")?;
    let stdin = io::stdin();
    let fd = stdin.as_raw_fd();
    if unsafe { libc::isatty(fd) } != 1 {
        return Err("Credential setup requires an interactive terminal.".into());
    }
    let mut original: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut original) } != 0 {
        return Err("Could not configure hidden terminal input.".into());
    }
    let mut hidden = original;
    hidden.c_lflag &= !libc::ECHO;
    if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &hidden) } != 0 {
        return Err("Could not configure hidden terminal input.".into());
    }
    let mut value = String::new();
    let read_result = io::stdin().read_line(&mut value);
    let restored = unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &original) } == 0;
    println!();
    if !restored {
        return Err("Could not restore terminal input settings.".into());
    }
    read_result.map_err(|_| "Could not read credential input.".to_string())?;
    while value.ends_with('\n') || value.ends_with('\r') {
        value.pop();
    }
    if value.is_empty() {
        return Err("Credentials cannot be empty.".into());
    }
    Ok(value)
}

pub fn configure() -> Result<(), String> {
    let directory = data_dir()?;
    if !directory.exists() {
        fs::create_dir_all(&directory).map_err(|_| "Could not create private data directory.")?;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
            .map_err(|_| "Could not secure private data directory.")?;
    }
    let dir_meta =
        fs::symlink_metadata(&directory).map_err(|_| "Could not verify private data directory.")?;
    if !dir_meta.is_dir()
        || dir_meta.uid() != unsafe { libc::geteuid() }
        || dir_meta.permissions().mode() & 0o077 != 0
    {
        return Err("Private data directory ownership or permissions are unsafe.".into());
    }
    let path = credentials_path()?;
    if path.exists() {
        return Err(
            "OKX Demo credentials already exist; remove them explicitly before replacing.".into(),
        );
    }

    println!("Use a key created under OKX Demo Trading with Trade and Read permissions.");
    println!("These values are hidden and will only be saved in this user's private state folder.");
    let credentials = DemoCredentials {
        api_key: read_hidden("Paste OKX Demo API key (hidden): ")?,
        secret_key: read_hidden("Paste OKX Demo Secret key (hidden): ")?,
        passphrase: read_hidden("Paste OKX Demo Passphrase (hidden): ")?,
    };
    let bytes = serde_json::to_vec(&credentials).map_err(|_| "Could not encode credentials.")?;
    let temporary = directory.join(format!("okx_demo_trade.{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|_| "Could not create protected credential file.")?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| "Could not save protected credentials.")?;
    fs::rename(&temporary, &path).map_err(|_| {
        let _ = fs::remove_file(&temporary);
        "Could not commit protected credentials.".to_string()
    })?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
        .map_err(|_| "Could not secure credential file.")?;
    println!("OKX Demo credentials saved with owner-only permissions. Values were not printed.");
    Ok(())
}
