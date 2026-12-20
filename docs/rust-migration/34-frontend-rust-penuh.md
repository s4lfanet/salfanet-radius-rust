# 34 — Frontend + backend Rust penuh (tanpa Node)

Diuji di VM dev (Ubuntu 22.04, 4 core, 4 GB), instalasi bersih, 2026-12-20.

## Susunan
Nginx :80 → `/api/auth/*` ke frontend (NextAuth) :3000, `/api/*` ke Rust :3002, sisanya ke frontend.
Frontend dari repo Node (`frontend/`), seed dari repo Node (`backend/prisma/seeds/seed-all.ts`). Pemasang: `deploy/install-frontend-rust.sh`.

## Yang ditambahkan
`POST /api/admin/auth/pre-login` dan `POST /api/admin/auth/verify` di Rust (`apps/api/src/login.rs`): panggilan NextAuth `authorize()`. Perilaku sama dengan Node: 400 kosong, 401 salah/tidak aktif, 403 + `requires2FA` bila 2FA aktif, 429 setelah 10 per 15 menit, 200 `{id,username,email,name,role}`. Menulis `lastLogin` dan satu baris `activity_logs` (LOGIN).

## Hasil uji (sebelum/sesudah)
| Cek | Hasil |
|---|---|
| `/admin/login` lewat Nginx | 200 |
| Login `superadmin` lewat NextAuth | sesi terbentuk |
| `/api/pppoe/areas`, `/api/pppoe/profiles`, `/api/dashboard/stats` dengan sesi | 200 |
| `/api/customers` | 404 (belum ada di Rust) |

## Batas yang jujur
- Rust baru punya sekitar 20 endpoint (Node: 570 berkas rute). Selain yang tercatat di doc 02 (fase selesai), halaman panel akan 404.
- `verify-2fa` belum ada: `pre-login` menolak akun 2FA (403, pesan jelas), `verify` memberi 403 `requires2FA` seperti Node. Akun 2FA tidak bisa masuk.
- Frontend dan Rust harus memakai `NEXTAUTH_SECRET` yang sama, kalau tidak Rust menolak cookie sesi (401).
- Belum diuji: 2FA, tulis selain login, beban. Tidak ada klaim kinerja.
- `lastLogin` ditulis dengan jam UTC (`now_utc_ms`); Node memakai `nowWIB()`. Selisih belum dibandingkan.

## `GET /api/public/apk-releases` (ditambahkan)
Sumber unggahan saja: berkas di `$SALFANET_APP_DIR/frontend/public/downloads`, catatan unggahan di `$SALFANET_APK_DIR/releases.json` (bawaan `/var/data/salfanet/apk`). Versi dibaca dari `AndroidManifest.xml` di dalam APK.
- Diuji pada APK asli (`salfanet-admin` arm64 dari rilis `apk-latest`): Rust `versionCode 2124`, `versionName 2.0.24`; pembacaan Node (`apk-meta.ts`) pada berkas yang sama: 2124 / 2.0.24. Sama.
- Bila sumber GitHub aktif, Node bertanya ke GitHub dulu; Rust tidak, dan selalu memakai APK unggahan (perilaku Node ketika GitHub tidak terjangkau). `source` selalu `upload`.
- `?v=` pada `url` untuk berkas tanpa catatan unggahan memakai hash ukuran+mtime; angka mtime bisa beda di digit terakhir dari Node, jadi id-nya bisa lain (fungsinya hanya pemecah cache).
- Unggah APK (`POST`) belum ada di Rust.
- `rust-run.sh` sekarang meneruskan `SALFANET_APP_DIR` dan `SALFANET_APK_DIR`; tanpa itu Rust mencari di `/var/www/salfanet-radius`.

## `GET /api/health` dan `GET /api/payment-gateway/qris-mandiri/unmatched` (ditambahkan)
- `health`: publik. `version` adalah versi biner Rust (rute Node menjawab versi aplikasi), `uptimeSeconds` dihitung sejak proses mulai.
- `qris unmatched` (izin `settings.payment`): diuji dengan 6 baris `webhook_logs` + 4 `qris_pending` + 1 invoice di DB dev, dibandingkan dengan logika Prisma Node yang disalin dari rutenya: 4 item, JSON identik byte-per-byte (1621 byte). Tercakup: payload rusak/kosong/ber-tipe lain, kandidat kedaluwarsa, log `paid` dan log di luar 30 hari tersaring. Urutan kandidat memakai `ORDER BY id` (Node tidak mengurutkan, jadi urutan dua kandidat atau lebih bisa berbeda).
- Tidak dimigrasi dengan sengaja: `admin/system/info` dan `admin/system/changelog` (membaca git aplikasi Node dan mengatur pembaruannya; tidak berlaku untuk deployment Rust), `freeradius/status` (memanggil `systemctl`/`ps`; ditunda).
