use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    unsafe {
        libc::umask(0o077);
    }
    let command = std::env::args().nth(1);
    let result = match command.as_deref() {
        Some("mcp-market" | "mcp-account" | "mcp-paper" | "mcp-telegram") => {
            blanc_trading::mcp::run_signal_server().await
        }
        Some("telegram-listener") => {
            return match blanc_trading::telegram::listen() {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            };
        }
        Some("analysis") => {
            let manual = std::env::args().any(|arg| arg == "--manual");
            let scheduled = std::env::args().any(|arg| arg == "--scheduled");
            if !manual && !scheduled {
                eprintln!("Use analysis --manual or analysis --scheduled.");
                return ExitCode::from(2);
            }
            let telegram_command = std::env::args()
                .find_map(|arg| arg.strip_prefix("--telegram-command=").map(str::to_owned))
                .unwrap_or_else(|| "/check".into());
            return match blanc_trading::runner::run(manual, &telegram_command) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            };
        }
        Some("paper-status") => {
            return match blanc_trading::paper_service::paper_status() {
                Ok(value) => {
                    println!("{}", value);
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("Paper status unavailable: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        Some("paper-history") => {
            return match blanc_trading::paper_service::paper_history(10) {
                Ok(value) => {
                    println!("{value}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("Paper history unavailable: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        Some("paper-monitor-once") => {
            return match blanc_trading::paper_service::monitor_paper_trades() {
                Ok(value) => {
                    if blanc_trading::telegram::notify_closed_trades(&value).is_err() {
                        eprintln!(
                            "Paper state updated, but a Telegram close alert remains queued."
                        );
                    }
                    println!("{}", value);
                    ExitCode::SUCCESS
                }
                Err(_) => ExitCode::FAILURE,
            };
        }
        Some("paper-training") => {
            return if std::env::args().any(|arg| arg == "--start") {
                match blanc_trading::training::start() {
                    Ok(status) => {
                        println!("{status}");
                        ExitCode::SUCCESS
                    }
                    Err(_) => ExitCode::FAILURE,
                }
            } else if std::env::args().any(|arg| arg == "--report") {
                match blanc_trading::training::send_due_report() {
                    Ok(sent) => {
                        if sent {
                            println!("Rust paper evaluation sent.");
                        }
                        ExitCode::SUCCESS
                    }
                    Err(_) => ExitCode::FAILURE,
                }
            } else {
                eprintln!("Use paper-training --start or paper-training --report.");
                ExitCode::from(2)
            };
        }
        Some("paper-backup") => {
            return match blanc_trading::backup::backup_and_send() {
                Ok(path) => {
                    println!(
                        "Paper ledger backup sent: {}",
                        path.file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("backup")
                    );
                    ExitCode::SUCCESS
                }
                Err(_) => ExitCode::FAILURE,
            };
        }
        Some("demo-configure") => {
            return match blanc_trading::demo_config::configure() {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Demo credential setup failed: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        Some("demo-check") => {
            let result = blanc_trading::demo::check();
            return match result {
                Ok(report) if std::env::args().any(|arg| arg == "--notify") => {
                    match blanc_trading::telegram::send_report(&report) {
                        Ok(()) => ExitCode::SUCCESS,
                        Err(error) => {
                            eprintln!("Telegram report failed: {error}");
                            ExitCode::FAILURE
                        }
                    }
                }
                Ok(report) => {
                    println!("{report}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("Demo market check failed: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        Some("demo-cycle") => {
            return match blanc_trading::demo::cycle() {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Demo cycle stopped safely: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        Some("demo-status") => {
            return match blanc_trading::demo::status() {
                Ok(value) => {
                    println!("{value}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("Demo status unavailable: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        Some("demo-scorecard") => {
            return match blanc_trading::demo::send_scorecard() {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Demo scorecard unavailable: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        _ => {
            eprintln!(
                "Usage: blanc-trading mcp-market|mcp-account|mcp-paper|mcp-telegram|telegram-listener|analysis|paper-status|paper-history|paper-monitor-once|paper-training|paper-backup|demo-configure|demo-check [--notify]|demo-cycle|demo-status|demo-scorecard"
            );
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("Rust bot service failed to start or stopped unexpectedly.");
            ExitCode::FAILURE
        }
    }
}
