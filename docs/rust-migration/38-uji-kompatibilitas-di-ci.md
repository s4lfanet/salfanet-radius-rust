# 38. Uji kompatibilitas Node vs Rust di CI (tanpa VM)

Workflow `.github/workflows/rust-compat.yml` menjalankan perbandingan yang dulu hanya bisa dikerjakan di VM staging, setiap ada perubahan di `backend-rust/`, `legacy-ref.txt` atau workflow itu (PR, push ke `main`, dan manual).

## Yang dijalankan
1. MySQL 8.0 (service container, hilang setelah job).
2. Backend Rust (release, glibc) dan backend Node dari repo lama pada SHA `legacy-ref.txt` (build standalone), berdampingan.
3. `compat/generate.mjs`: skema Prisma + data sintetis + token. Tidak ada rahasia atau data nyata.
4. `compat/diff.mjs`: semua endpoint x semua peran pada satu database, dibandingkan status, header, dan badan (urutan kunci dan tulisan angka ikut dihitung). Hasil terakhir: **0 perbedaan pada 530 permintaan**.
5. `compat/clone.mjs` lalu `compat/public-diff.mjs`: rute publik pada dua salinan database, termasuk data kosong, tabel hilang (500), dan kontrol negatif (perbandingnya harus bisa gagal). Hasil terakhir: **0 perbedaan pada 28 perbandingan**.

Kedua langkah memakai `pipefail`, jadi satu perbedaan menggagalkan job.

## Artinya untuk menambah rute
Rute baru ditambahkan ke daftar `ENDPOINTS` di `compat/diff.mjs` (dan kasus khusus di `public-diff.mjs` bila perlu). PR-nya hijau hanya bila jawaban Rust identik dengan Node pada data uji. Uji VM tidak lagi diperlukan untuk rute baca.

## Batas yang jujur
- Hanya sebanyak yang dicakup data sintetis dan daftar kasusnya; rute yang datanya tidak ada di seed hanya terbukti pada data kosong.
- Redis dimatikan (port tertutup) untuk kedua sisi, jadi perilaku cache tidak diuji.
- Tidak menguji MikroTik, FreeRADIUS, payment gateway, atau Nginx. Rute yang bergantung pada itu tetap perlu uji terpisah.
- Penulisan (POST/PUT/DELETE) belum ada di CI; harness tulis (`writes-*.mjs`) bisa dipindahkan dengan cara yang sama.
- Versi MySQL produksi tidak diketahui; CI memakai 8.0.
