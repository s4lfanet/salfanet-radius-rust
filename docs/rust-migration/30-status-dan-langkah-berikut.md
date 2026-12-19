# 30. Status dan langkah berikut (20 Des 2026)

Dokumen ini adalah titik masuk setelah pemindahan repo ([29](29-pemindahan-repo.md)). Repo Node (`s4lfanet/salfanet-radius`) sudah murni Node.js (PR #293 dan #294, master `b2b1e719`). Semua pekerjaan Rust sekarang hanya di repo ini.

## Yang sudah ada

| Tahap | Isi | Bukti | Status |
|---|---|---|---|
| 1–2 | Fondasi, `GET /api/company/info`, rate limit di memori | CI, uji | Selesai, tanpa trafik |
| 3A | `public/areas`, `public/promo-banners`, `public/company` | Staging Linux + MySQL 8 (doc 20) | Selesai, tanpa trafik |
| 3B | Paket area (hapus cache Redis `pppoe:areas`), `settings/company`, `permissions/role-templates` | Staging, Nginx uji (doc 22–24) | Selesai, tanpa trafik |
| 4B | Pemasangan biner opsional lewat update web | Harness updater, rilis nyata `rust-v0.1.0` (doc 26) | Pengait **dihapus dari repo Node** (#293); patch di `integration/main-repo-hook/` |
| 4C | Contoh Nginx dan `rust-cutover.sh` untuk `GET /api/pppoe/areas` | 50 skenario lolos di VM dev (doc 27) | Siap, belum dipasang di server mana pun |

Tidak ada trafik produksi ke Rust. Tidak ada klaim performa (gerbang validitas (d) gagal: rentang 18–49% > 15%, terikat jaringan).

## Yang belum, dan urutannya

1. **Rilis dari repo ini.** `deploy/rust-backend.version` masih menunjuk `rust-v0.1.0` di repo Node (rilis itu jangan dihapus sebelum ini selesai). Buat tag dan rilis di repo ini, perbarui pin (tag, sha256) dan `RUST_BACKEND_RELEASES_URL`, baru rilis lama boleh dipertimbangkan untuk dihapus. Tag dibuat oleh Tian atau agen laptop (sandbox Claude tidak bisa membuat tag).
2. **Pengait updater tidak lagi di repo Node.** Selama pengait tidak dipasang kembali, bendera `RUST_BACKEND_ENABLED` tidak berpengaruh. Keputusan: pasang kembali pengait ke repo Node lewat PR terpisah **hanya saat cutover pertama diputuskan**, bukan sekarang.
3. **Tahap 4D (latihan di staging):** HTTPS dan cookie `__Secure-next-auth.session-token` ujung ke ujung; bukti bahwa 401 dan 500 dari Rust **tidak** memicu fallback ke Node (Rust sengaja menjawab 401/500, bukan 502); biaya DB `GET /api/pppoe/areas` pada 5.000 dan 50.000 baris (Rust membaca DB setiap GET, tanpa cache Redis); 20 kali apply/rollback `rust-cutover.sh`; jalur cadangan bawaan `/var/backups/salfanet-nginx`.
4. **CI yang belum pernah dijalankan di GitHub:** job `legacy-drift` (selalu "skipped" sejauh ini) dan `rust-release.yml`. Jalankan lewat `workflow_dispatch` atas izin pemilik.
5. **Keputusan pemilik sebelum cutover produksi:** hari dan jam cutover (K4), ambang pembatalan, nama berkas log `salfanet-areas.log`, K5, dan jumlah baris `pppoe_areas` di produksi.

Ambang pembatalan yang diusulkan (titik awal, belum disetujui): 5xx di atas garis dasar selama 2 menit; p95 lebih dari 2× garis dasar selama 5 menit; fallback lebih dari 1% permintaan; kenaikan `cache_invalidation_failures_total`; memori Rust di atas 150 MB; koneksi DB lebih dari 10 di atas garis dasar; lebih dari satu restart Rust.

## Aturan yang tidak berubah

Tanpa dual-write, satu backend menulis per domain, fitur tulis default OFF, kontrak API lama tidak diubah, tanpa klaim performa tanpa data, tidak menyentuh produksi, tanpa secret di repo.

## Risiko yang diketahui

- Perubahan skema di repo Node bisa memecahkan Rust (Rust menjawab 500 dan Nginx tidak fallback). Mitigasi: kontrak skema di CI pada pin `legacy-ref.txt` dan job `legacy-drift` harian.
- Nama cookie sesi bergantung pada konfigurasi `secure_cookies`; semua uji sejauh ini memakai cookie tanpa awalan `__Secure-`.
- Uji manual updater dan cutover membaca `update-lib.sh` dari repo Node, yang kini tanpa bagian Rust; pasang patch pengait ke salinan repo Node sebelum menjalankannya.
