# Salfanet backend (Rust)

Fondasi dan delapan endpoint baca. Belum ada trafik yang dialihkan; backend Node.js tetap melayani semuanya. Status dan rencana ada di [docs/rust-migration](../docs/rust-migration/15-implementation-progress.md).

## Isi

| Path | Fungsi |
|---|---|
| `apps/api` | Server Axum, bind loopback (default `127.0.0.1:3002`) |
| `crates/platform` | Konfigurasi env, pool MySQL, logging |
| `crates/auth` | Verifikasi token yang diterbitkan backend lama, dan permission |
| `crates/domain` | Query dan bentuk response |
| `crates/integrations` | Klien RouterOS API, penyedia WhatsApp, dan FCM |
| `compat/` | Membuat token dan data dengan library backend lama untuk diuji Rust |

## Konfigurasi

`DATABASE_URL`, `NEXTAUTH_SECRET`, `NEXTAUTH_URL` wajib; `JWT_SECRET`, `AGENT_JWT_SECRET`, `RUST_API_BIND`, `RUST_LOG` opsional. `RUST_WHATSAPP_ENABLED=true` mengizinkan pengiriman WhatsApp (bawaan mati); `WA_SERVICE_PORT` (bawaan 4000) untuk penyedia Baileys. `RUST_PUSH_ENABLED=true` mengizinkan push FCM ke aplikasi HP (bawaan mati); service account dibaca dari `FIREBASE_SERVICE_ACCOUNT_JSON` atau `FIREBASE_CONFIG_DIR` (bawaan `/var/data/salfanet/firebase`), sama dengan Node. `RUST_ROUTER_ACCESS_ENABLED=true` mengizinkan `mark-paid` dan `promise` kolektor membuka akses di MikroTik (secret PPP atau user hotspot, putus sesi, CoA lewat `radclient`); bawaan mati, karena mengubah konfigurasi router. `RUST_CRON_ENABLED=true` (bersama sakelar router) mengaktifkan `POST /api/cron` untuk `pppoe_auto_isolir` dan `auto_stop` (pelanggan terisolir lebih dari 30 hari dihentikan); `CRON_SECRET` sama dengan Node. `invoice_status_update`, `invoice_auto_cancel` dan `invoice_generate` (membuat tagihan) hanya butuh `RUST_CRON_ENABLED`, karena tidak menyentuh router. `invoice_reminder` (pengingat tagihan) mengirim WhatsApp dan push saja: **e-mail belum dikirim** oleh Rust, dan hasil job menuliskannya. `auto_renewal` (perpanjangan otomatis dari saldo) butuh kedua sakelar. Tagihan bulanan, perpanjangan dan pemasangan yang belum lunas dipotong sesuai nilainya; harga paket hanya ditambahkan bila periode berikutnya belum ditagih, dan saldo yang tidak cukup untuk semuanya tidak dipotong sama sekali. Lima job pembersihan (`activity_log_cleanup`, `webhook_log_cleanup`, `cron_history_cleanup`, `radpostauth_cleanup`, `tracking_cleanup`) menghapus baris lama dengan batas umur yang sama dengan Node, dan hanya butuh `RUST_CRON_ENABLED`. Jangan arahkan cron ke Rust dan Node sekaligus. `GET`/`POST /api/radius/coa` (putus atau ubah sesi lewat `radclient`) sudah ada; `POST` hanya mengirim paket bila `RUST_ROUTER_ACCESS_ENABLED=true`, selain itu dijawab 501. Berbeda dari Node: kunci router tidak ikut tertulis di pesan error, dan NAK atau router yang diam tetap dilaporkan sebagai NAK atau tanpa balasan. `POST /api/pppoe/users/{id}/sync-radius` sudah ada; berbeda dari Node, Rust tidak menulis ulang `clients.conf` atau me-restart FreeRADIUS (data pelanggan dibaca FreeRADIUS langsung dari SQL; perubahan router tetap diterapkan Node). `PUT /api/pppoe/users/status` (aktif, isolir, blokir, stop) sudah ada; MikroTik dan CoA hanya jalan bila `RUST_ROUTER_ACCESS_ENABLED=true`, selain itu hanya database yang berubah dan `coa.success` bernilai `false`. Belum: e-mail isolir dan web push browser. `/api/freeradius/{status,start,stop,restart,cleanup-stale}` (halaman Status FreeRADIUS) sudah ada; menu Konfigurasi, Log Langsung, RadTest, RadCheck dan Log Autentikasi (`config/{list,read,save}`, `logs`, `radtest`, `radcheck`, `auth-log`) juga sudah ada. Berbeda dari Node: `radcheck` tidak pernah mengembalikan data contoh saat database gagal; editor konfigurasi menolak jalur mutlak dan folder di luar daftar; salinan cadangan dinamai `.bak~<waktu>` supaya FreeRADIUS tidak ikut memuatnya. `PUT /api/pppoe/users` dan `PUT /api/pppoe/users/{id}` (ubah pelanggan) sudah ada: data, baris RADIUS dan antrean `external_task` ditulis sama seperti Node. Antrean itu dijalankan oleh job `external_task_processor` di `POST /api/cron` (butuh `RUST_CRON_ENABLED` dan `RUST_ROUTER_ACCESS_ENABLED`): secret PPP, ARP, hotspot, putus sesi dan `reload_radius`. `send_wa`, `send_email` dan `sync_radius` dibiarkan menunggu. Berbeda dari Node: secret PPP yang gagal dicoba ulang (Node mencatatnya berhasil), dan perubahan ARP atau hotspot dari edit pelanggan benar-benar diterapkan (Node gagal membaca nama kolomnya). Penjadwal ada di dalam backend: begitu `RUST_CRON_ENABLED=true`, job yang sudah ada di Rust dijalankan sesuai `cron_schedule_config` (atau jadwal bawaan Node) menurut jam perusahaan, tanpa cron di server; `invoice_generate`, `auto_renewal` dan `auto_stop` yang terlewat hari itu disusulkan saat start. Matikan dengan `RUST_SCHEDULER_ENABLED=false`; di server yang masih punya panel Node, `rust-run.sh` mematikannya sendiri. `POST /api/pppoe/users` (tambah), `DELETE /api/pppoe/users` (hapus, butuh sandi super admin) dan `/api/pppoe/approvals` (setujui/tolak pendaftaran teknisi) sudah ada. Berbeda dari Node: jawaban persetujuan tidak lagi memuat login dan secret router. Pesan selamat datang masuk antrean tetapi belum dikirim Rust. Tambah, ubah, hapus paket (`/api/pppoe/profiles`, `sync-radius`) dan router (`/api/network/routers`) sudah ada. Berbeda dari Node: grup RADIUS ditulis sebelum menjawab, bukan sesudahnya; kecepatan baru dikirim ke sesi berjalan hanya bila `RUST_ROUTER_ACCESS_ENABLED=true`; dan FreeRADIUS tidak di-restart dari rute ini, karena daftar router diperiksa tiap menit oleh skrip pemasang. Profil hotspot dan voucher (`/api/hotspot/profiles`, `/api/hotspot/voucher` dan turunannya kecuali ekspor Excel/PDF) sudah ada, juga template cetak (`/api/voucher-templates`); `cleanup-mikrotik` butuh izin `hotspot.manage` dan, berbeda dari Node, tidak menghapus voucher sah yang tidak terikat ke satu router; tagihan admin (`/api/invoices`, `generate`, `send-reminder`, `check`) sudah ada. Berbeda dari Node: menandai lunas berjalan dalam satu transaksi (bila gagal di tengah, tagihan tetap belum lunas), dan pengingat tanpa template aktif dilaporkan gagal, bukan "terkirim". Email belum dikirim oleh Rust; di halaman pelanggan `mark-paid`, `extend` dan `promise` sudah ada: `extend` berjalan dalam satu transaksi, `notificationSent` hanya `true` bila pesan memang dikirim, dan pembatalan janji pelanggan hotspot mengatur user hotspot, bukan PPP secret; transfer manual (`/api/manual-payments`) sudah ada. Berbeda dari Node: persetujuan langsung mencatat pemasukan di Riwayat Transaksi, pelanggan yang sedang online tidak diputus, tagihan yang sudah lunas lebih dulu tidak membuka RADIUS lagi, dan `GET /api/manual-payments/:id` tidak mengirim password pelanggan; router hanya disentuh bila `RUST_ROUTER_ACCESS_ENABLED=true`. Halaman dari link pembayaran (`GET /api/pay/{token}`, `GET /api/pay/manual`, `POST /api/upload/payment-proof`) sudah ada, tanpa login; berkas disimpan di `UPLOAD_DIR` (bawaan `/var/data/salfanet/uploads`, sama dengan Node) dan disajikan nginx sebagai `/uploads/`. Pengiriman transfernya (`POST /api/manual-payments`) masih butuh login admin, sama seperti Node. Webhook payment gateway (`GET`/`POST /api/payment/webhook`: Midtrans, Xendit, Duitku, Tripay) melunasi tagihan PPPoE, top-up saldo pelanggan (`TOPUP-`), deposit agen, dan pesanan voucher (`EVC-`: voucher dibuat, masuk RADIUS, dan kodenya dikirim lewat WhatsApp; e-mail belum). Pembuatan link pembayaran (`POST /api/payment/create`: Midtrans, Xendit, Duitku, Tripay, manual/tunai/transfer) ada; QRIS Mandiri (`qris_own`) **belum**. Berbeda dari Node: catatan pembayaran `pending` yang dibuat bersama link diselesaikan saat tagihannya lunas. `RUST_GATEWAY_STANDIN` hanya untuk uji dan hanya menerima alamat di mesin sendiri. Berbeda dari Node: tautan bayar yang kedaluwarsa atau batal tidak membatalkan tagihan, dan ganti paket yang dibayar lewat gateway juga memindahkan grup RADIUS. Berbeda dari Node: satu koneksi router per batch, bukan per voucher; voucher yang dihapus ikut hilang dari ketiga tabel RADIUS dan dari router, juga lewat hapus massal; kode acak yang sudah dipakai voucher lain tidak menyentuh voucher itu; daftar voucher tidak lagi gagal bila profilnya punya kuota data. Hook FreeRADIUS `/api/radius/{authorize,post-auth,accounting}` sudah ada di Rust dan hanya menerima panggilan dari mesin itu sendiri; FreeRADIUS tetap memanggil Node sampai `connect_uri` di modul `rest` diubah, dan itu belum dilakukan. Nama dan urutan fallback sama dengan `backend/.env`.

## Endpoint yang menggantikan backend lama

`GET /api/pppoe/areas`, `/api/pppoe/profiles`, `/api/hotspot/profiles`, `/api/network/routers`, `/api/pppoe/installers`, `/api/invoices`, `/api/pppoe/users`, `/api/pppoe/users/{id}`. Saat cutover, Nginx hanya mengalihkan method GET, dan **tidak** meneruskan path statis di bawah `/api/pppoe/users/` (mis. `export`).

## Endpoint operasional (hanya dari mesin sendiri)

`/health`, `/ready`, `/metrics`, `/openapi.json`, dan `/internal/auth/{admin,technician,collector,agent,customer}` untuk membandingkan hasil autentikasi dengan backend lama.

## Verifikasi

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace
```

Test kompatibilitas memerlukan MariaDB/MySQL **lokal** dan checkout repo Node `s4lfanet/salfanet-radius` di `LEGACY_DIR` (bawaan `./legacy` di akar repo, lihat [README akar](../README.md)):

```bash
export LEGACY_DIR=legacy
(cd compat && npm install --legacy-peer-deps)
export DATABASE_URL=mysql://user:pass@127.0.0.1:3307/dev
export COMPAT_FIXTURES=/path/di/luar/repo/fixtures.json
(cd compat && node generate.mjs)   # membuat database baru, tidak menghapus apa pun
cargo test --workspace -- --include-ignored
```

## Membandingkan penulisan

```bash
(cd compat && node generate.mjs && node clone.mjs)   # database A, dan salinan B untuk Rust
# jalankan backend lama pada A dan Rust pada B, lalu:
(cd compat && node prime.mjs && node writes-areas.mjs && node writes-negative.mjs && node writes-notices.mjs)
```

`clone.mjs` memerlukan `mariadb-dump` dan `mariadb` (set `MARIADB_BIN` bila tidak di lokasi bawaan). Pembacaan dibandingkan dengan `diff.mjs` pada pasangan yang belum ditulisi.

Perbandingan peka urutan kunci JSON (urutan adalah bagian kontrak). `compat/order-diff.mjs url…` menunjukkan letak perbedaan urutan; `compat/rate-limit-diff.mjs` membandingkan pembatas (satu menit antar jalan, atau mulai ulang server).

## Membandingkan dengan backend lama

Jalankan backend Node.js di `:3001` dan API Rust di `:3002` pada database hasil `generate.mjs`, dengan secret dari file fixtures dan `RADIUS_SERVER_IP` yang sama, lalu:

```bash
(cd compat && node diff.mjs)
```

## Menguji dengan MikroTik CHR

Jalankan CHR sekali pakai (mis. di QEMU) dengan API diteruskan ke `127.0.0.1:18728`, lalu:

```bash
export CHR_PASSWORD=…            # diset sebagai password admin CHR yang baru
(cd compat && node chr-setup.mjs)   # dua sesi PPP aktif
cargo test -p salfanet-integrations -- --include-ignored
```

`generate.mjs` menambahkan CHR sebagai router bila `CHR_PASSWORD` diset.

## Mencoba di browser

Pada database lokal kosong: terapkan skema, jalankan seeder repo (`backend/prisma/seeds/seed-all.ts`), lalu `compat/demo-seed.mjs`. Nyalakan frontend `:3000`, backend Node `:3001`, API Rust `:3002`, lalu `node compat/dev-proxy.mjs` dan buka `http://localhost:8080`. Proxy menandai setiap respons API dengan `x-served-by`; Bawaannya semua ke Node; `RUST=on` mengalihkan pembacaan yang sudah di Rust, dan penulisan baru ikut bila `RUST_WRITES=on` juga diset.
