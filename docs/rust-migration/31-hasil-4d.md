# 31. Hasil Tahap 4D (latihan di VM dev, 20 Des 2026)

Status: dijalankan di VM dev, di staging terisolasi (`/opt/rust-staging/4d`, Nginx uji sendiri, Redis uji 6391, database uji `rs_4d_node` dan `rs_4d_rust` yang dibuat dan dibuang skrip). Tidak menyentuh Nginx, PM2, Redis, database, atau FreeRADIUS aplikasi. Tidak ada bendera yang dinyalakan, tidak ada yang dipasang di server mana pun, tidak ada trafik produksi. Yang tidak terbukti ditulis "tidak terbukti".

Biner yang diuji: `salfanet-api 0.1.1 (fafe6b9e0582b74222db39d7efb29a4e4da7a432)`, musl, statis, 8.868.488 byte, sha256 `ac26538055c2364abef4b505f649f852cc8659da5805d66fa4b4d923fcb68026`. Dua build berturut-turut dari commit yang sama menghasilkan berkas yang sama. fmt, clippy `-D warnings` dan `cargo test --workspace` lolos pada commit yang sama (kontrak skema memakai schema Node `b69e6ab3`). Sisi Node pada uji (a)-(c) adalah build standalone repo Node dari `59a35b05` yang sudah ada di VM (bukan build `b69e6ab3`); sisi Node pada (d) adalah stub.

Skrip: `backend/tests/cutover/4d-*.sh`, `4d-load.mjs`, `4d-summarize.mjs`, `rehearsal-20.sh`. Data mentah: `docs/rust-migration/data/4d/`.

## Ringkasan

| Bagian | Hasil |
|---|---|
| (a) HTTPS dan cookie | Lulus 32/32. Node dan Rust menjawab sama pada 12 kombinasi (24 permintaan). |
| (b) Tanpa fallback / fallback | Lulus 27/27. 401 dan 500 dari Rust tidak memicu Node; mati, 502, 503, 504 memicu; tulis tidak pernah ke Rust. |
| (c) Biaya DB | **Tidak valid** pada ketiga ukuran. Seri 50.000 baris dihentikan karena VM kehabisan memori. **Rust dan Node mengembalikan badan berbeda pada 5.000 dan 50.000 baris (belum diketahui penyebabnya).** |
| (d) 20 putaran apply/rollback | 20/20 bersih, tidak ada `.bak-4c-*`, situs sama persis byte demi byte. Jalur bawaan diuji di namespace terpisah (20/20 pemeriksaan). |
| (e) Patch pengait | Patch lama tidak bisa dipasang di Node `b69e6ab3` (hunk `.gitignore`); dibuat ulang di cabang terpisah. |

## (a) HTTPS ujung ke ujung

Perintah: `RUST_BIN=… NODE_COPY=… bash backend/tests/cutover/4d-https.sh`. Nginx uji memakai `deploy/nginx/salfanet.conf` asli (port dipindah), TLS 1.2 dengan sertifikat uji sendiri di 127.0.0.1:8447 dan HTTP di 8448. Rust dipasang lewat `rust-cutover.sh apply` yang asli. Cookie berisi token super admin uji.

Kombinasi: `NEXTAUTH_URL` (https/http) × listener Nginx (https/http) × cookie (`__Secure-next-auth.session-token`, `next-auth.session-token`, tanpa cookie) × backend (Node, Rust) = 24 permintaan (12 kombinasi per backend). Tabel lengkap: `data/4d/4d-a-table.md`.

| NEXTAUTH_URL | `__Secure-…` | tanpa awalan | tanpa cookie |
|---|---|---|---|
| https (Node dan Rust, kedua listener) | 200 | 401 | 401 |
| http (Node dan Rust, kedua listener) | 401 | 200 | 401 |

- Bila `secure_cookies` aktif (`NEXTAUTH_URL` https), Rust menerima `__Secure-next-auth.session-token` (200, badan identik dengan Node) dan menolak cookie tanpa awalan dengan **401, bukan 500**: `{"success":false,"error":"Unauthorized"}`.
- Pilihan nama cookie hanya bergantung pada `NEXTAUTH_URL`, bukan pada listener (HTTP atau HTTPS) di depan Nginx. Node berperilaku sama. Jadi `NEXTAUTH_URL` produksi harus cocok dengan skema yang dipakai klien; bila tidak cocok, **Node dan Rust sama-sama** menolak (401).
- Tidak ada 5xx pada kasus mana pun. Hulu pada sisi Rust selalu `127.0.0.1:3132`.
- Tidak terbukti: cookie yang dipecah (`.0`, `.1`) untuk token besar, Cloudflare Tunnel, HTTP/2, `CF-Connecting-IP`, TLS 1.3, sertifikat sah.

## (b) Tanpa fallback dan fallback

Perintah: `bash backend/tests/cutover/4d-fallback.sh`. Kolom hulu dibaca dari log khusus `salfanet-areas.log` (`$upstream_addr` dan `$upstream_status`). Keluaran penuh: `data/4d/4d-b-fallback.out`. Node di database yang utuh menjawab 200, jadi bila fallback terjadi akan terlihat.

| Kondisi Rust | HTTP ke klien | Hulu di log | Fallback |
|---|---|---|---|
| sehat | 200 | `127.0.0.1:3132 200` | tidak |
| 401 (tanpa cookie, token rusak, token dibalik) | 401 | `127.0.0.1:3132 401` | **tidak** |
| 500 (tabel `pppoe_areas` di database uji Rust diganti nama; 5 ulangan) | 500 | `127.0.0.1:3132 500` | **tidak** |
| palsu 500 / 401 / 404 di port Rust | sama | hanya `:3132` | **tidak** |
| mati (proses dimatikan) | 200 | `:3132, :3131` — `502, 200` | ya |
| palsu 502 / 503 / 504 | 200 | `:3132, :3131` — `5xx, 200` | ya |
| menggantung, `proxy_read_timeout 300s` (isi contoh) | tidak ada jawaban dalam 8 s | — | **belum dalam 8 s** |
| menggantung, read timeout 3 s (hanya di Nginx uji) | 200 setelah 3 s | `:3132, :3131` — `504, 200` | ya |

- Metode tulis: penghitung di sisi Rust (pelayan palsu di port Rust) menerima hanya `GET` dan `HEAD`. `POST`, `PUT`, `DELETE`, `OPTIONS`, `PATCH` ke `:3131` saja, juga saat Rust mati. Tulis tidak pernah ke Rust dan tidak pernah dua kali.
- Setelah satu kegagalan Nginx menahan Rust di luar selama `fail_timeout` (10 s): permintaan berikutnya langsung ke Node tanpa mencoba Rust (terlihat pada HEAD yang mengikuti GET saat Rust mati). Ini perilaku yang sudah diketahui (doc 27), bukan cacat.
- **Temuan:** dengan pengaturan contoh, Rust yang *menggantung* (bukan mati) membuat klien menunggu sampai `proxy_read_timeout 300s` (lima menit) sebelum Nginx beralih ke Node. Mematikan proses cukup untuk fallback instan, tetapi proses hidup yang macet tidak. Perlu keputusan pemilik: turunkan `proxy_read_timeout` khusus lokasi ini, atau terima risikonya. Belum diubah.
- Tidak terbukti: Rust menjawab 500 karena skema produksi nyata berubah (hanya disimulasikan dengan mengganti nama tabel); jawaban 500 dengan badan besar.

## (c) Biaya database, p50/p95/p99

Perintah: `bash backend/tests/cutover/4d-dbcost.sh` (penggerak beban `4d-load.mjs` di VM, loopback, putaran tertutup 4 koneksi, 5 ulangan berselang-seling per ukuran). Tiga sisi: `node-cache` (Redis uji sendiri, cache aktif), `node-nocache` (Redis tertutup, selalu ke database; padanan adil untuk Rust), `rust`. Tabel `pppoe_areas` di database uji diisi baris dummy hingga 60 (isi asli), 5.000, dan 50.000 baris. Data mentah: `data/4d/4d-c-runs.jsonl`; ringkasan: `data/4d/4d-c-summary.md`.

**Putusan: tidak valid. Tidak ada klaim performa dibuat dari angka ini.** Gerbang yang gagal:

- **60 baris:** rentang p50/p95/p99 antar-ulangan 24–89% (> 15%) pada ketiga sisi; VM tidak idle (> 15%) sebelum sebagian ulangan.
- **5.000 baris:** rentang p95/p99 sampai 25%; VM tidak idle sebelum sebagian ulangan; **badan jawaban Rust tidak sama dengan Node** (lihat bawah).
- **50.000 baris:** hanya 1-2 ulangan (seri dihentikan), VM tidak idle, badan berbeda.

Alasan utama: VM dev dipakai bersama aplikasi (PM2 restart terjadwal tiap 6 jam, MySQL aplikasi) dan hanya 4 inti; pada seri 50.000 baris sebuah update web aplikasi (`run-update.sh`, `pnpm build`, ±3 GB) kebetulan berjalan bersamaan sehingga memori VM habis (4043 dari 4096 MB, beban ±20) dan saya menghentikan seri itu dengan `SIGTERM` lalu `SIGKILL` pada proses uji. Update itu bukan milik uji ini dan tidak disentuh.

Angka berikut hanya sebagai catatan kasar, bukan bukti: median p50 pada 5.000 baris — node-cache 71,6 ms, node-nocache 325,9 ms, rust 180,3 ms; pada 50.000 baris (1–2 ulangan) jauh lebih lambat dan tidak bisa dipakai. Koneksi DB terbanyak yang terlihat: Rust 10 (batas bawaan pool 10), Node 11–12. Satu hal yang cukup konsisten tetapi belum divalidasi: tanpa cache Redis Node lebih lambat dari Rust pada tabel besar; dengan cache Node lebih cepat dari Rust (Rust membaca DB di setiap GET dan tidak punya cache).

**Temuan: badan berbeda.** Pada 60 baris sidik jari badan identik di ketiga sisi (`c00d8907…`). Pada 5.000 dan 50.000 baris badan Rust berbeda dari Node (`2be08a11…` vs `48cc0782…`; `40b9917f…` vs `c17e3e12…`) dengan ukuran sama (1.023.981 byte). Penyebab belum diketahui. Kedua sisi memakai `ORDER BY name ASC`; baris dummy memiliki `createdAt` yang sama persis (satu `INSERT … SELECT`), jadi kandidatnya urutan/serialisasi pada data tidak lazim, tetapi **tidak terbukti**. Perlu dibandingkan langsung (diff badan) sebelum cutover; kontrak API tidak boleh berubah.

## (d) 20 putaran apply dan rollback

Perintah: `RUST_BIN=… LEGACY_DIR=… SRC=… bash backend/tests/cutover/rehearsal-20.sh local <sha256>` (Nginx uji sendiri, Node = stub yang mencatat metode, Rust = biner di atas). Tiap apply dan rollback: permintaan seketika, permintaan setelah 3 s, 5 metode, 3 path lain, putaran 5/10/15/20 dengan Rust dimatikan, rollback (ganjil biasa, genap `--purge`), situs dibandingkan byte demi byte. Tabel: `data/4d/rounds.tsv`.

- **20 dari 20 PASS**, 0 gagal. Setiap putaran: GET ke Rust setelah apply (200, `:3102`), HEAD ke Rust, POST/PUT/DELETE/OPTIONS ke Node, path lain tidak berubah, setelah rollback GET kembali ke Node dan situs **sama persis byte demi byte**.
- Putaran 5/10/15/20 (Rust mati): GET jatuh ke Node (`:3102, :3101` — `502, 200`), POST hanya ke Node tepat sekali.
- Tidak ada `*.bak-4c-*` atau `*.cutover-4c.*` di folder Nginx uji pada putaran mana pun; folder cadangan mode 700; 5 cadangan terbaru tersisa; `/etc/nginx`, PM2 aplikasi, dan master Nginx aplikasi tidak berubah.
- **Jalur bawaan `/var/backups/salfanet-nginx`:** di VM dev folder itu dipakai skrip perbaikan Nginx aplikasi, jadi diuji dengan bind mount di namespace mount terpisah (`4d-default-backup.sh`, `unshare -m`) tanpa `NGINX_BACKUP_DIR`. 7 putaran apply/rollback = 14 cadangan; tersisa 5 (bawaan `NGINX_BACKUP_KEEP=5`), nama `salfanet.cutover-4c.<waktu>.<apply|rollback>`, mode 700, situs sama persis. Folder asli tidak berubah (daftar isi dan mode sama sebelum dan sesudah). Keluaran: `data/4d/4d-d-default-backup.out`. 20 putaran penuh memakai `NGINX_BACKUP_DIR` terpisah (`$ROOT/nginx-backups`), bukan jalur bawaan.
- Tidak terbukti: Node nyata di sisi (d) (stub saja), Nginx dengan konfigurasi produksi lain (`conf.d/*.conf`, snippet yang tidak dikenal), restart Nginx aplikasi.

## (e) Patch pengait pada salinan repo Node

`integration/main-repo-hook/pr289-rust-hook.patch` **tidak bisa dipasang** di master Node `b69e6ab3`: `git apply --check` gagal di `.gitignore:197` karena PR #293 menghapus blok "Hasil build Rust". Tiga berkas lain lolos. Pada salinan repo Node di VM (`/opt/rust-staging/node-copy`, pushurl `PUSH-DIBLOKIR`, tidak pernah di-push) patch dipasang tanpa hunk `.gitignore`, hunk itu ditambahkan ulang, `bash -n deploy/update-lib.sh` bersih, dan patch hasil `git diff` bisa dipasang di klon bersih. Perbaikan ada di cabang terpisah `chore/patch-hook-b69e6ab3`. Salinan itu dipakai oleh (b), (d) untuk `update-lib.sh` dan `salfanet.conf`. Uji updater penuh terhadap rilis nyata dari repo ini belum dijalankan (rilis belum ada).

## Yang tidak terbukti

- Performa: tidak ada klaim (gerbang validitas tidak terpenuhi).
- Penyebab badan berbeda pada 5.000 dan 50.000 baris.
- Cookie terpecah, Cloudflare Tunnel, HTTP/2, TLS produksi.
- Rust menggantung di produksi (read timeout 300 s belum diubah).
- Node nyata pada (d); build Node `b69e6ab3` (uji memakai build `59a35b05`).
- Biner yang dibangun GitHub Actions: `rust-release.yml` dan `legacy-drift` belum pernah dijalankan.
