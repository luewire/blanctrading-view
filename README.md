# Blanc Trading View — Rust

Bot OKX dalam Rust dengan dua jalur terpisah: **paper trading lokal** untuk evaluasi strategi dan **forward-test otomatis di OKX Demo**. Telegram mengirim analisis dan notifikasi hasil posisi. Analisis AI Antigravity yang sudah ada tetap berjalan untuk paper; strategi Demo memakai aturan deterministik dan tidak memanggil LLM.

> **Demo only for exchange orders.** Modul forward-test hanya mengirim order ke OKX Demo Trading, selalu memakai header `x-simulated-trading: 1`, dan tidak menyediakan jalur order Live, transfer, atau withdraw. Gunakan API key Demo khusus. Jangan gunakan kembali key Live atau read-only lama. Hasil Demo tidak menjamin kinerja Live atau profit.

## OKX Demo strategy

- Watchlist tetap: SOL, XRP, DOGE, SUI, LINK, dan AVAX USDT linear perpetual.
- Arah 4H dari EMA50/EMA200 dan ADX14 di atas 25; entry searah tren setelah pullback EMA20 dan candle 1H tertutup mengonfirmasi pantulan.
- Stop `max(1.5 × ATR14 1H, 1.5% harga)` dan full TP 2R.
- Risiko target 2% dari equity Demo saat ini per trade, hard cap 2.5%; paling banyak dua posisi dan total stop risk 4% dari equity.
- Cross margin, one-way/net mode, leverage dibatasi 10x, dan stop rugi harian 6% dari equity awal hari UTC.
- Order masuk berupa FOK limit dengan batas slippage, ukuran dibulatkan menurut `ctVal`, `lotSz`, `minSz`, dan tick OKX; TP/SL dikirim sebagai attached algo order. Bila fill atau proteksi tidak dapat diverifikasi, posisi dicatat, close reduce-only dicoba, dan entry baru dihentikan.

Bot memakai equity yang dilaporkan akun Demo untuk compounding. Bila ingin memulai forward-test dengan modal sekitar **100 USDT**, atur saldo akun Demo terlebih dahulu. Bot tidak mengubah saldo akun.

Setiap penutupan dicatat ke SQLite dan diekspor sebagai CSV berisi PnL bersih, R, win rate berjalan, profit factor, dan drawdown. Setelah setidaknya 150 trade Demo tertutup, bot dapat mengirim scorecard; jumlah itu tidak mengaktifkan trading Live.

## Kunci dan layanan

- Telegram dan OKX credentials disimpan di `/home/vibetrading/.vibe-trading` dengan izin owner-only.
- Key untuk modul Demo harus dibuat pada halaman **Demo Trading API** OKX dengan izin Read dan Trade. Tidak diperlukan izin Transfer atau Withdraw.
- `/check` dan `/analyze` memberi analisis read-only. Timer Demo berjalan setiap menit untuk memeriksa candle 1H yang baru tutup dan **tidak dinyalakan oleh skrip deploy**.
- Timer Demo baru akan mengirim order simulasi setelah API key Demo disiapkan dan operator menyalakannya secara terpisah.
- Unit ada di `rust/systemd/`; binary Rust dibangun lokal dari lockfile.

## Menjalankan secara lokal

```sh
cargo check --locked --manifest-path rust/Cargo.toml
cargo run --locked --manifest-path rust/Cargo.toml -- demo-configure
cargo run --locked --manifest-path rust/Cargo.toml -- demo-status
cargo run --locked --manifest-path rust/Cargo.toml -- demo-check
```

`demo-configure` meminta API key, secret, dan passphrase Demo secara tersembunyi. `demo-check` hanya membaca data pasar. Perintah `demo-cycle` dapat membuka order **OKX Demo** bila sinyal dan seluruh guard lolos.

## VPS

Pemasangan baru dan migrasi layanan lama tersedia melalui `setup_vps.sh` dan `deploy_rust.sh`. Skrip migrasi mematikan layanan Python lama serta menghapus runtime Python bot dari VPS setelah pemasangan Rust berhasil. Tinjau skrip sebelum menjalankannya. Migrasi tidak diperlukan untuk meninjau kode atau membangun binary secara lokal.

Untuk detail konfigurasi dan perintah, lihat [rust/README.md](rust/README.md). Periksa perilaku dan risiko strategi di akun Demo terlebih dahulu; target pertumbuhan, win rate, atau profit tidak dijamin.
