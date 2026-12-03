# Rust parity review (local, static)

Date: 2026-12-03

This is a source-level comparison of the Rust paper implementation with the
current Python paper implementation, written before the separate OKX Demo
forward-trader was added. Its read-only exchange row refers to the paper path,
not the newer `demo_*` modules. No unit tests, live account actions, service
starts, persistent VPS changes, or cutover were performed.

## Reviewed behavior

| Area | Rust behavior | Review |
| --- | --- | --- |
| Profile | 1% risk per signal, 3% aggregate stop risk, 3% daily stop, max 50x | Matches the requested aggressive paper profile and existing Python profile caps. |
| Entry | Pending entry expires after six hours; only fills inside the range after slippage. Staging rejects a mark already beyond the entry range in the signal direction. | Fill mechanics match Python; stale/passed setups now fail closed before they enter the ledger. |
| Spot/perp | Spot long-only; linear USDT swaps use isolated tier/leverage and estimated liquidation checks | Same restrictions and safety intent as Python. |
| Exits | Estimated liquidation, stop, 50% TP at 1R, move remaining stop to breakeven, 1.5 ATR trail, final target | Transition ordering and fee/slippage accounting match the Python monitor by source review. |
| PnL | Entry/exit fees and slippage included; daily PnL and lifetime realized PnL are tracked separately. Open marks must be from the current WIB day and no older than three minutes before a new entry. A mark gap at rollover is conservatively booked to the new day. | Formula structure matches Python. Daily stop estimation reserves the close fee of remaining open size. |
| Capital | Rust uses separate SQLite ledger and compounds simulated equity from the frozen Funding + Trading baseline; Earn excluded | Deliberately isolated from the running Python ledger. |
| Alerts | Telegram close alert is emitted only for simulated closed positions; `/check` and `/analyze` request a manual analysis | Same requested low-noise alert behavior. Numeric or string prices render without JSON quotes. |
| Legacy paper exchange path | Read-only private account calls and public market data only | No order, transfer, or withdrawal endpoint is used by the paper simulator. The separate OKX Demo trader is outside this parity comparison. |
| Telegram privacy | Account context may be used for private analysis; the Rust manual-analysis prompt forbids printing token-level balances and live position/PnL/liquidation details. Only paper-position numbers are identified as simulated. | Matches the private-report boundary in the Python account context. |
| Weekly report | Hourly persistent timer checks the Rust session end time | A timer enabled before session start or after restart will still report once the seven-day end is due. |

## Remaining before cutover

- This was static source review, not behavioral parity testing. The developer
  instructions for this task prohibit adding/running tests unless requested.
- Linux release compilation now passes via `cargo zigbuild` for
  `x86_64-unknown-linux-gnu`. The ELF requires at most GLIBC 2.30; the VPS is
  x86_64 with GLIBC 2.43. A one-shot usage-only smoke run in `/tmp` succeeded,
  and `ldd` found all runtime libraries. The binary was then removed.
- Ubuntu 26.04 `systemd-analyze verify` accepted all Rust unit templates after
  their `ExecStart` paths were temporarily redirected to `/usr/bin/true` in a
  disposable directory. The templates remain uninstalled and inactive.
- No runtime CPU/RAM measurements or behavioral parity run were made; the
  Python services remain active. The Rust analysis service uses the same
  1300 MB memory ceiling as the existing Python analysis service because both
  launch Antigravity; actual headroom on the 2 GB VPS remains unmeasured. A real
  Rust run must use its separate ledger and must not alter Python's active trial
  or shared Antigravity MCP settings.
- No second-model review was run; source-review findings were reconciled and
  fixed.
- The Rust code has not been deployed. Keep the Python seven-day run intact.

## Build checks

`cargo fmt --check`, `cargo check --locked`, Linux `cargo zigbuild --release
--locked --target x86_64-unknown-linux-gnu`, `python3 -m json.tool
mcp_config.sample.json`, and `git diff --check` completed successfully. On the VPS, `systemd-analyze verify`
accepted the copied templates in `/tmp`; the compiled binary passed a usage-only
smoke run and all shared libraries resolved. No Rust service was installed or
started. The Python analysis, monitor, and timer services were active both
before and after the checks, and no temporary VPS files remain.
