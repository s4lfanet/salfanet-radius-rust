# 32. Rust yang menggantung: batas waktu baca pada contoh Nginx (21 Des 2026)

Temuan doc 31 (b): dengan contoh lama (`proxy_read_timeout 300s` untuk semua metode) Rust yang **hidup tetapi tidak menjawab** membuat klien menunggu lima menit sebelum Nginx beralih ke Node; hanya proses yang mati yang beralih seketika. Ini usulan pengaturan contoh (`deploy/nginx/rust-areas-get.conf.example`); **tidak dipasang di server mana pun**.

## Perubahan

`proxy_read_timeout` tidak boleh memakai variabel dan berlaku per lokasi, sedangkan POST/PUT/DELETE harus tetap memakai 300 s seperti `location /api/` (batas pendek akan memotong tulis yang lambat). Maka `map` per metode diganti dua lokasi:

- `location = /api/pppoe/areas`: GET/HEAD dilempar dengan `rewrite … last` ke lokasi internal; metode lain ke Node saja, tanpa cadangan, batas 300 s seperti sebelumnya.
- `location = /__salfanet_areas_read` (`internal`): Rust dulu, Node cadangan, `proxy_connect_timeout 2s`, `proxy_read_timeout 10s`, `proxy_send_timeout 10s`, `proxy_next_upstream error timeout http_502 http_503 http_504`, `proxy_next_upstream_tries 2`, `proxy_next_upstream_timeout 15s`. URI `/api/pppoe/areas` ditulis eksplisit pada `proxy_pass` agar Rust dan Node menerima path asli.

## Pemilihan nilai

Dasar (5.000 baris, lewat Nginx uji, Rust sehat, putaran tertutup 15 s × 3 ulangan; VM bersama, jadi hanya acuan, bukan klaim performa):

| koneksi | p50 ms | p95 ms | p99 ms | maks ms |
|---|---|---|---|---|
| 1 | 77–108 | 92–179 | 102–206 | 105–218 |
| 4 | 225–275 | 412–480 | 479–547 | 527–615 |

Waktu terlama dari 1.184 permintaan: 613 ms. Dipilih **10 s**: ±16 kali waktu terlama dan ±18 kali p99 tertinggi pada 5.000 baris. Aturan turunannya: `proxy_read_timeout ≥ 20 × p99 Rust sehat pada jumlah baris produksi`. Jumlah baris produksi belum diketahui (K5, doc 30); pada ±50.000 baris jawaban 10 MB butuh beberapa detik (doc 31, tidak valid) sehingga **10 s harus dihitung ulang dari p99 produksi sebelum dipakai**.

## Bukti (VM dev, Nginx uji sendiri, `backend/tests/cutover/4d-timeout.sh`, keluaran: `data/timeout/4d-timeout.out`)

| Uji | Hasil |
|---|---|
| Rust sehat, 1.184 permintaan | semua 200, **0 fallback** (tidak ada baris log dengan dua hulu) |
| Rust digantung (`SIGSTOP`), 3 percobaan | 200 dari Node setelah **10,52 s, 10,16 s, 10,16 s** (< 11 s); hulu `:3132, :3131` — `504, 200` |
| Rust dilanjutkan (`SIGCONT`) | GET kembali ke Rust saja setelah `fail_timeout` (10 s) |
| POST/PUT/DELETE saat Rust digantung | ke Node saja (`:3131`), 0,01–0,02 s, tanpa Rust |
| POST ke Node yang butuh 13 s (> 10 s) | **201 setelah 13,03 s**, tidak dipotong |
| Rust digantung **dan** Node (cadangan) butuh 13 s | **504 setelah 20,03 s** (`504, 504`): batas yang diketahui |

Satu pemeriksaan gagal pada skrip: "PM2 aplikasi tidak berubah". Penyebabnya bukan uji ini: PM2 aplikasi di VM dev di-restart oleh update web yang berjalan sendiri di VM dan `salfanet-backend` masuk putaran restart (lihat laporan); hitungan restart berubah antara awal dan akhir uji. Pemeriksaan `/etc/nginx` tidak berubah lolos.

## Batas dan yang tidak terbukti

- Jalur baca ke Node (cadangan) juga dibatasi 10 s: bila Rust menggantung **dan** Node lambat > 10 s pada GET, klien mendapat 504 setelah ±20 s. Sebelumnya Node punya 300 s. Ini harga dari batas pendek; terjadi hanya bila kedua sisi bermasalah.
- Rust yang menggantung di tengah pengiriman badan: `proxy_read_timeout` berlaku antar-pembacaan, tidak diuji.
- Pengaturan di Nginx produksi (versi, `conf.d` lain, `if`/`rewrite` bersama konfigurasi situs) tidak diuji; Nginx uji 1.18.
- `rust-cutover.sh preflight/apply/rollback` bekerja dengan contoh baru pada uji ini (`apply` lolos `nginx -t`); 20 putaran penuh (doc 31 d) belum diulang untuk contoh baru.
- Log khusus `salfanet-areas.log` mencatat satu baris per permintaan pada lokasi akhir (internal); format tidak berubah.
