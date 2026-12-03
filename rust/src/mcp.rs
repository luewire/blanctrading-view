use rmcp::{
    ServiceExt, handler::server::wrapper::Parameters, schemars, tool, tool_router, transport::stdio,
};
use serde::Deserialize;
use std::str::FromStr;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SignalSizeArgs {
    inst_id: String,
    side: String,
    entry_price: f64,
    stop_price: f64,
    equity_usd: f64,
    available_equity_usd: f64,
    risk_fraction: Option<f64>,
    max_leverage: Option<f64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ScanArgs {
    top_per_market: Option<u8>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct StagePaperArgs {
    inst_id: String,
    market_type: String,
    side: String,
    entry_low: f64,
    entry_high: f64,
    stop_price: f64,
    target_price: f64,
    trigger_confirmed: bool,
    reason: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ObserveArgs {
    inst_id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ReportArgs {
    message: String,
}

#[derive(Debug, Clone)]
pub struct SignalServer;

#[tool_router(server_handler)]
impl SignalServer {
    #[tool(
        name = "scan_okx_market",
        description = "Scan liquid USDT spot and linear perpetual instruments and report 15m/1H/4H data, including XAG/XAU/ANT perpetuals. Public data only; no order access."
    )]
    fn scan_market(&self, Parameters(args): Parameters<ScanArgs>) -> String {
        crate::scanner::scan_market(args.top_per_market.unwrap_or(10) as usize).unwrap_or_else(
            |error| format!("OKX scan failed: {error}. Missing data is not a no-trade decision."),
        )
    }

    #[tool(
        name = "get_okx_account_context",
        description = "Read account equity and open perpetual positions using the stored read-only OKX key. No order, transfer, or withdrawal operation."
    )]
    fn account_context(&self) -> String {
        crate::account::get_account_context()
            .unwrap_or_else(|error| format!("OKX read-only account data unavailable: {error}"))
    }

    #[tool(
        name = "calculate_okx_signal_size",
        description = "Read public OKX instrument metadata and calculate a paper-only, lot-aware position size. Never sends an order."
    )]
    fn calculate_size(&self, Parameters(args): Parameters<SignalSizeArgs>) -> String {
        crate::signal::calculate_signal_size(
            &args.inst_id,
            &args.side,
            args.entry_price,
            args.stop_price,
            args.equity_usd,
            args.available_equity_usd,
            args.risk_fraction,
            args.max_leverage,
        )
        .to_string()
    }

    #[tool(
        name = "stage_paper_signal",
        description = "Stage a risk-checked simulated entry in the isolated Rust paper ledger. Never sends an OKX order."
    )]
    fn stage_paper(&self, Parameters(args): Parameters<StagePaperArgs>) -> String {
        let convert = |value: f64| rust_decimal::Decimal::from_str(&value.to_string());
        let values = (
            convert(args.entry_low),
            convert(args.entry_high),
            convert(args.stop_price),
            convert(args.target_price),
        );
        match values {
            (Ok(low), Ok(high), Ok(stop), Ok(target)) => crate::paper_service::stage_paper_signal(
                &args.inst_id, &args.market_type, &args.side, low, high, stop, target,
                args.trigger_confirmed, &args.reason,
            ).map(|value| value.to_string()).unwrap_or_else(|error| serde_json::json!({"paper_only":true,"status":"REJECTED","order_sent":false,"reason":error}).to_string()),
            _ => serde_json::json!({"paper_only":true,"status":"REJECTED","order_sent":false,"reason":"Prices must be finite numbers."}).to_string(),
        }
    }

    #[tool(
        name = "get_paper_trader_status",
        description = "Read Rust paper-only account, positions, and risk status. No exchange orders are possible."
    )]
    fn paper_status(&self) -> String {
        crate::paper_service::paper_status().map(|v| v.to_string()).unwrap_or_else(|error| serde_json::json!({"paper_only":true,"status":"DATA_INCOMPLETE","error":error,"order_sent":false}).to_string())
    }

    #[tool(
        name = "observe_paper_market",
        description = "Advance one Rust paper position using fresh public OKX prices. No exchange order is sent."
    )]
    fn observe_paper_market(&self, Parameters(args): Parameters<ObserveArgs>) -> String {
        crate::paper_service::observe_paper_market(&args.inst_id)
            .map(|v| v.to_string())
            .unwrap_or_else(|error| {
                serde_json::json!({"paper_only":true,"fail_closed":true,"error":error}).to_string()
            })
    }

    #[tool(
        name = "monitor_paper_trades",
        description = "Refresh all active Rust paper positions and return simulated TP/SL events. No exchange orders are sent."
    )]
    fn monitor_paper_trades(&self) -> String {
        crate::paper_service::monitor_paper_trades()
            .map(|v| v.to_string())
            .unwrap_or_else(|error| {
                serde_json::json!({"paper_only":true,"fail_closed":true,"error":error}).to_string()
            })
    }

    #[tool(
        name = "send_report",
        description = "Send a paper analysis report to the configured owner-private Telegram chat. No exchange orders are sent."
    )]
    fn send_report(&self, Parameters(args): Parameters<ReportArgs>) -> String {
        if args.message.trim().is_empty() || args.message.len() > 3500 {
            return serde_json::json!({"sent":false,"error":"Report must contain 1–3500 characters."}).to_string();
        }
        match crate::telegram::send_report(&args.message) {
            Ok(()) => {
                serde_json::json!({"sent":true,"destination":"configured private Telegram chat"})
                    .to_string()
            }
            Err(_) => {
                serde_json::json!({"sent":false,"error":"Telegram report could not be sent."})
                    .to_string()
            }
        }
    }
}

pub async fn run_signal_server() -> Result<(), Box<dyn std::error::Error>> {
    SignalServer.serve(stdio()).await?.waiting().await?;
    Ok(())
}
