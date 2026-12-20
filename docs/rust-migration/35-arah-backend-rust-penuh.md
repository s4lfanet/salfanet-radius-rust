# 35. Arah: backend Rust penuh (ditetapkan pemilik, 20 Des 2026)

## Keputusan pemilik
Repo ini menjadi **backend Rust penuh** untuk salfanet-radius, tanpa Node.js di sisi backend. Yang tetap dipakai dari repo `s4lfanet/salfanet-radius` hanya **frontend** (`frontend/`) dan **APK** (`mobile/`). Repo Node tetap ada dan tetap melayani produksi.

## Apa yang berubah dari rencana lama
| Sebelumnya | Sekarang |
|---|---|
| Strangler fig per endpoint, Node sebagai cadangan (Nginx fallback) | Target akhir: seluruh `/api/*` dilayani Rust |
| Rust opsional lewat update web repo Node (bendera `RUST_BACKEND_ENABLED`) | Pemasang sendiri di repo ini (`deploy/install-frontend-rust.sh`, doc 34) |
| Satu domain per cutover | Tetap berlaku selama transisi: tidak ada dua penulis untuk data yang sama |

Dokumen 25, 27, 32 (cutover bertahap dan fallback) tetap berlaku **hanya** bila Rust dan Node berjalan berdampingan (masa transisi di satu server). Untuk instalasi Rust penuh, fallback ke Node tidak ada.

## Yang harus jujur dicatat
- **Cakupan.** Menurut doc 34, Rust baru punya sekitar 20 endpoint, sedangkan Node punya sekitar 570 berkas rute. Tanpa endpoint lainnya, halaman panel akan 404. Rust penuh baru layak dipasang bila matriks paritas (doc 08) menunjukkan semua rute yang dipakai frontend dan APK ada dan teruji.
- **Frontend tetap Next.js.** Mengambil NextAuth dan SSR, jadi proses frontend masih memakai runtime Node. "Tanpa Node" di sini berarti tanpa **backend** Node. Mengganti runtime frontend tidak termasuk keputusan ini.
- **Selain rute HTTP**, Node juga menjalankan hal yang harus ada padanannya di Rust sebelum bisa menggantikan: cron (billing, isolir, pengingat), WhatsApp, integrasi FreeRADIUS dan MikroTik, webhook payment gateway, unggah berkas dan PDF, update web, backup. Semuanya harus dipetakan di matriks paritas, bukan diasumsikan.
- **Keamanan login.** `login.rs` gagal-aman: akun dengan 2FA aktif ditolak (403), tidak pernah dilewatkan tanpa 2FA. Akun 2FA belum bisa masuk di Rust sampai `verify-2fa` dibuat.

## Aturan yang tidak berubah
Tidak menyentuh produksi tanpa keputusan pemilik; bendera/fitur tulis default OFF; kontrak API yang dipakai frontend dan APK tidak diubah (frontend dan APK tidak dimodifikasi untuk Rust); tidak ada dual-write; tidak ada klaim performa tanpa pengukuran valid; tidak ada destructive migration; tanpa secret di repo; perubahan lewat PR dan merge atas perintah pemilik.

## Syarat sebelum Rust penuh melayani produksi
1. Matriks paritas (doc 08) lengkap: setiap rute yang dipanggil frontend dan APK, plus cron/webhook/integrasi, berstatus "ada dan teruji" atau "tidak dipakai" dengan bukti.
2. Uji berdampingan terhadap Node pada data yang sama (badan identik seperti doc 33) untuk rute baca; uji tulis di staging dengan DB uji.
3. Uji nyata dengan FreeRADIUS dan MikroTik di staging (bukan produksi), dan uji pembayaran di sandbox gateway.
4. Rencana migrasi data/skema tanpa perubahan destruktif, dan rollback ke repo Node yang teruji.
5. Keputusan pemilik, jadwal, dan ambang pembatalan (K4, K5).
