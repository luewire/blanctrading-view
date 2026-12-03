# Rust Rewrite Plan

## Approved extension: isolated OKX Demo forward-test (2026-12-03)

The user supplied a separate deterministic OKX Perpetual strategy plan. This
extends the original Rust paper rewrite without changing its local paper
profile or cutting over the active Python trial. The new forward-test uses a
dedicated OKX Demo API key and a separate SQLite ledger; it must never share a
Live/read-only key or turn Demo results into an automatic Live mode.

- Six USDT linear perpetuals: SOL, XRP, DOGE, SUI, LINK, AVAX.
- 4H EMA50/200 + ADX14 trend filter, closed 1H EMA20 pullback confirmation.
- 2% compounding target risk/trade, 2.5% hard single-trade cap, max two
  positions, aggregate risk 4%, 6% UTC-day loss stop, cross/net, max 10x.
- FOK bounded entry with attached exchange TP/SL; 1.5 ATR / 1.5% stop and 2R
  full target. Every fill is persisted before bracket validation and any
  fail-safe reduce-only close.
- Closed Demo positions feed a separate CSV scorecard; 150 trades prompts a
  review only, never a Live switch.
- Demo timer remains disabled by deployment; no VPS cutover or service start
  has been authorized by this extension.

## Goal
Replace the Python bot runtime with a small Rust runtime while preserving Telegram commands, OKX read-only data access, Antigravity analysis, paper-trade behavior, SQLite records, risk limits, and systemd operation.

## Boundaries
- Keep Antigravity CLI external; it is the model/runtime and cannot be made lighter by rewriting the bot.
- Keep the original paper path read-only. The separately approved Demo module
  may submit orders only to OKX Demo using a dedicated Demo key and the
  simulated-trading header; no Live order, transfer, or withdrawal route.
- Preserve the existing seven-day Python paper run and its ledger. Rust runs alongside it with a separate database until parity is demonstrated and the user chooses a cutover.
- Preserve current aggressive paper constraints: at most 1% risk per signal, 3% aggregate open risk, 3% daily stop, and 50x as a paper ceiling with existing stop/liquidation sizing checks.
- Never print secrets; keep owner-only credential and state files.

## Migration stages
1. **Core types and risk math:** add a Rust crate with typed profiles, decimal-based risk sizing, and isolated liquidation estimates.
2. **Paper ledger:** port SQLite schema and migrations, locking, staging, pending expiry, fill/exit simulation, partial TP, break-even and ATR trailing, and daily PnL guard. Use a separate Rust ledger.
3. **OKX data and Telegram:** port market/account read-only requests and Telegram `/check` listener/notifications with timeout, TLS verification, and same-chat authorization.
4. **MCP and analysis runner:** expose equivalent tools through the official Rust MCP SDK and invoke the existing `agy` CLI as a separate child process.
5. **Operations:** add Rust systemd units and side-by-side deployment instructions; do not replace or stop Python units until a reviewed cutover.
6. **Parity and cutover:** compare Python and Rust paper decisions on identical recorded market inputs, review SQLite and Telegram behavior, then switch only after the user asks to cut over.

## Acceptance criteria
- Rust and Python return the same eligibility, size, leverage, liquidation guard, and paper state transitions for the same inputs, within explicit numeric tolerances.
- Spot remains long-only; perpetuals remain linear USDT only.
- Paper database is isolated from the active Python forward-test until cutover.
- Paper modules remain read-only; Demo order calls must use the fixed OKX host
  and simulated-trading header. No Live-order, transfer, or withdrawal route.
- All services recover after restart and produce no secret values in logs.
- Measure resident memory and cycle time on the same VPS workload before claiming a resource improvement.

## Current checkpoint
Stages 1–5 are implemented locally and `cargo check --locked` succeeds. Parity review, runtime/resource measurements, and a user-requested cutover remain. No production services or VPS files have been changed by this local rewrite.

The approved OKX Demo extension is implemented locally in `rust/src/demo*.rs`
and `rust/src/indicators.rs`. `cargo check --locked` succeeds. The Demo key is
not configured here, no orders have been sent, the Demo systemd timer has not
been enabled, and no VPS deployment has been performed.
