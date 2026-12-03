# Rust Rewrite Tasks

- [x] Stage 1: create Rust crate and port profile, sizing, and liquidation math.
- [x] Stage 2: implement the isolated paper ledger and state transitions; behavioral parity verification remains.
- [x] Stage 3: add Telegram commands/close alerts/backups and read-only OKX account/market operations.
- [x] Stage 4: expose MCP tools and invoke the external Antigravity CLI.
- [x] Stage 5: add disabled-by-default Rust systemd templates and side-by-side docs.
- [ ] Stage 6: finish behavioral parity and isolated runtime resource checks before any cutover. Linux release build, Ubuntu systemd parser, and usage-only VPS smoke verification now pass; Python services remain untouched. Remaining limits are recorded in `rust-parity-review.md`.
