# 29. Pemindahan proyek Rust ke repo salfanet-radius-rust

Tanggal: 19 Des 2026. Keputusan pemilik (Tian).

## Alasan

Repo `s4lfanet/salfanet-radius` dikembalikan menjadi aplikasi Node.js penuh. Proyek migrasi Rust (kode, skrip deploy opsional, uji, dan dokumen) pindah ke `s4lfanet/salfanet-radius-rust` dengan riwayat commitnya ikut. Dengan begitu, rilis dan CI Node tidak lagi bercampur dengan pekerjaan yang belum aktif.

Status tidak berubah: Rust **belum berjalan di produksi mana pun**. `RUST_BACKEND_ENABLED` mati, Nginx tidak diubah, dan tidak ada trafik ke Rust.

## Cara pemindahan

1. Klon baru `salfanet-radius` (master `59a35b05`, PR #291 repo salfanet-radius), hanya branch master dan tanpa tag.
2. `git filter-repo --path …` hanya untuk jalur di bawah. Jalur berkas **sama** dengan di repo lama, supaya workflow dan skrip tetap jalan.
3. `git filter-repo --replace-text` di seluruh riwayat untuk menyamarkan alamat IP dan hostname VM dev serta IP VPN laptop pemilik. Gantinya alamat dokumentasi 192.0.2.10 / 192.0.2.20 dan `dev-vm`. Pesan commit tidak berisi keduanya. Repo lama tetap memuat nilai aslinya.
4. Pemindaian secret seluruh riwayat (gitleaks v8.21.2 + pola manual): tidak ada kredensial. Hasil lengkap ada di laporan PR.
5. Branch `main` = hasil import (13 commit). Adaptasi agar mandiri ada di branch `feature/mandiri`.

### Yang dipindah

`backend-rust/`, `docs/rust-migration/`, `.github/workflows/rust.yml`, `.github/workflows/rust-release.yml`, `deploy/rust-backend.sh`, `deploy/rust-backend.version`, `deploy/rust-cutover.sh`, `deploy/rust-run.sh`, `deploy/ecosystem.rust.config.js`, `deploy/nginx/rust-areas-get.conf.example`, `backend/tests/cutover/`, `backend/tests/updater/{updater-scenarios.sh,updater-real-release.sh,render-updater.mjs}`, `backend/tests/update-lib-rust.test.ts`.

### Yang tidak dipindah

- Seluruh kode Node (frontend, backend, Prisma, seeder), dan dokumen selain `docs/rust-migration`.
- `backend-rs/target` (sisa build lama di riwayat).
- Pengait updater di berkas milik repo Node (`deploy/update-lib.sh`, `changelog/route.ts`, `backend/.env.example`, `.gitignore`). Disimpan hanya sebagai patch di [integration/main-repo-hook](../../integration/main-repo-hook/README.md).
- `deploy/fix-nginx-uploads.sh` dan `backend/tests/nginx/*` (branch `feature/rust-fix-nginx-backup` repo lama). Itu perbaikan deploy Node dan tetap di repo lama.
- Tag dan rilis. Rilis `rust-v0.1.0` (biner yang dipin di `deploy/rust-backend.version`) tetap di repo salfanet-radius dan tidak dihapus. Repo ini belum punya tag.

## Peta commit (repo lama ke repo ini)

Semua nomor PR dan SHA commit yang disebut di dokumen 00 sampai 27 merujuk ke **repo salfanet-radius**.

| Tanggal | PR (repo salfanet-radius) | Commit salfanet-radius | Commit salfanet-radius-rust |
|---|---|---|---|
| 2026-12-18 | #278 | `fe9fbba7fa9ebacd31f52770578c89aa70d7e6a1` | `5cedcdc0d5e960f56c836cb1d9b0349dbc71b3ef` |
| 2026-12-18 | #279 | `ce0e557922000aefbfc20525d251a0c0c1befcaf` | `8dd5f25ff905c2b277632c0e4101e40e7975f89e` |
| 2026-12-18 | #280 | `d645c6125d3b8ef2cedbfe4196eb3b58fb5264ee` | `a428274cf58e7bb1ef8993b0a8e3cedf19333f79` |
| 2026-12-18 | #281 | `486c1475226eb39036b8d67c83f48015a72a4ec3` | `f78670b70df10f78f792fb864d6795fc039cef46` |
| 2026-12-18 | #283 | `b7ce9b4a371f5d20a78fb6264fc645662c229548` | `7636eb8c6c2b9d2f911b32f32fbae938873efd95` |
| 2026-12-18 | #285 | `55b63ac0f659401b62335a4b03513e75308ed1fa` | `e5291ac5f8fa3602469267e69e85630df64e8bb2` |
| 2026-12-19 | #286 | `e7407d6acb37f385f328dd583784019a99ca8b7e` | `2f421596ead2140954bbc9f72cca54761e15b256` |
| 2026-12-19 | #287 | `35c09b77d2f7192c5ad8612e05a2a33cb4b45e53` | `055c4e4b939ac202a1af85c4eed628beb4792ecb` |
| 2026-12-19 | #284 | `4c230b9ec9d9ffee8935df4d34484171870e2c40` | `dbaa14a495fca74e376007bd1cd827ab91463376` |
| 2026-12-19 | #288 | `e79b432ffb8df31c90c3fa15eecba49d396cdfcd` | `d3f3a1fe4e2458eecc8ee51d268cc74b5b9ed459` |
| 2026-12-19 | #289 | `5a12b397869cdb411b6db6cae813ce5e9dbfde34` | `1449ea696f6d27bfce13c12e6369636043ca2e00` |
| 2026-12-19 | #290 | `a697526ffbcc9baa82c6001ea1ac2f17a7f1ad8f` | `2248e4dc3b13fd0d44a2e824b7601f100d2d1dc4` |
| 2026-12-19 | #291 | `59a35b05d9138956b286fe7e3f2ac7d3f7b0150a` | `c09c2ca06525bc563edb816c9e322437895202b7` |

PR #282 (repo salfanet-radius) tidak menyentuh jalur di atas, jadi tidak ada commitnya di sini. Pemetaan dibuat dengan mencocokkan waktu penulis dan judul commit. Rujukan "commit `5a12b397`" di `deploy/rust-backend.version` tetap benar: itu commit repo salfanet-radius tempat biner rilis dibangun.

## Adaptasi agar mandiri (branch `feature/mandiri`)

Tidak ada perubahan logika Rust, API, atau kontrak. Yang berubah hanya jalur berkas, CI, dan dokumentasi:

- **`legacy-ref.txt`** berisi SHA repo Node yang dipakai CI. Saat ini `59a35b05…` (master terbaru yang dipindah). Setelah PR pembersihan Rust di salfanet-radius di-merge, pin digeser ke SHA master yang memuat pembersihan itu, lewat PR di repo ini.
- **`LEGACY_DIR`** (bawaan `./legacy`, relatif terhadap akar repo) adalah tempat checkout repo Node. Dipakai oleh uji kontrak skema, `compat/generate.mjs`, `compat/chr-setup.mjs`, dan `backend/tests/update-lib-rust.test.ts`. `backend/tests/cutover/cutover-scenarios.sh` memakai `LEGACY_DIR` (bawaan `$SRC/legacy`) untuk `update-lib.sh` dan `deploy/nginx/salfanet.conf`. Skrip updater di VM memakai `SRC` yang bisa diatur lewat env dan harus berupa klon repo Node yang masih membawa pengait. Prasyaratnya ditulis di header skrip.
- **`rust.yml`**: checkout repo Node publik tanpa token (sparse, hanya `schema.prisma`) pada SHA di `legacy-ref.txt`. Kemudian fmt, clippy `-D warnings`, kontrak skema (gagal dengan pesan yang menunjuk `legacy-ref.txt`), test, dan build release. Berjalan pada push ke branch mana pun dan pada PR, bila `backend-rust/**`, `legacy-ref.txt`, atau workflow berubah. Job `legacy-drift` (harian dan manual) menjalankan kontrak terhadap master Node terkini, jadi perubahan skema Node tidak memecahkan Rust secara diam-diam.
- **`rust-release.yml`**: hanya untuk tag `rust-v*` atau `workflow_dispatch` (pemicu PR dry-run dihapus). Untuk tag, hasilnya tetap **draft**, tidak ada rilis publik otomatis. Permission `contents: read`, dengan `contents: write` hanya di job draft.
- Alamat bawaan skrip uji VM sekarang 192.0.2.10 (hasil penyamaran). Untuk VM nyata, set `VM`, `BASE`, atau `NGINX_URL` lewat env.

## Pembagian tanggung jawab

| | salfanet-radius (Node) | salfanet-radius-rust (repo ini) |
|---|---|---|
| Skema database (Prisma) | Pemilik | Membaca saja, dijaga uji kontrak |
| Endpoint produksi | Semua | Tidak ada sampai cutover |
| Penulisan data | Semua domain | Tidak ada (fitur tulis mati bawaan) |
| Updater web, Nginx, FreeRADIUS, PM2 aplikasi | Pemilik | Tidak menyentuh |
| Biner Rust, skrip cutover Rust, dokumen migrasi | Tidak ada setelah pembersihan | Pemilik |
| Pengait updater untuk Rust | Dilepas saat pembersihan | Disimpan sebagai patch |

Perubahan skema di repo Node tidak perlu menunggu repo ini. Jika `legacy-drift` gagal, repo ini yang menyesuaikan SQL Rust sebelum pin digeser.

## Risiko

- **Drift skema**: Node mengubah kolom yang dibaca Rust. Mitigasi: `legacy-drift` harian dan kontrak pada pin. Rust belum aktif, jadi dampaknya hanya pada rencana cutover.
- **Pengait dan biner berpisah**: instalasi yang menyalakan bendera butuh pengait (repo Node) dan berkas `deploy/rust-*` (repo ini) sekaligus. Setelah pembersihan, menyalakan bendera tidak berpengaruh sampai pengait dipasang kembali.
- **Rilis lama**: `deploy/rust-backend.version` menunjuk `rust-v0.1.0` di repo salfanet-radius. Rilis itu tidak boleh dihapus selama pin ini dipakai. Rilis baru dari repo ini akan memakai URL `…/salfanet-radius-rust/releases/download` (`RUST_BACKEND_RELEASES_URL`).
- **Rujukan lama**: nomor PR dan tautan relatif ke `backend/src/...` di dokumen 00 sampai 27 menunjuk ke repo salfanet-radius dan tidak bisa diklik di sini.
- **Riwayat ditulis ulang**: SHA di repo ini berbeda dari repo lama. Gunakan tabel di atas.

## Rollback pemindahan

Belum ada yang dihapus dari repo lama saat dokumen ini ditulis. Untuk membatalkan:

1. Jangan merge PR pembersihan di salfanet-radius. Jika sudah di-merge, revert commit pembersihan itu; semua berkas kembali, termasuk pengait (sama dengan `integration/main-repo-hook/pr289-rust-hook.patch`).
2. Perubahan yang dibuat di repo ini setelah pemindahan dibawa balik dengan patch (`git format-patch main..<branch>`), karena jalurnya sama.
3. Repo `salfanet-radius-rust` bisa diarsipkan. Tidak ada instalasi yang bergantung padanya: biner `rust-v0.1.0` diunduh dari repo lama.

## Pembaruan 20 Des 2026: pembersihan repo lama di-merge

PR #293 di salfanet-radius (commit `b69e6ab3`) menghapus semua berkas Rust dan mengembalikan `deploy/update-lib.sh`, `route.ts` updater, dan `.env.example` ke keadaan sebelum PR #289. `legacy-ref.txt` digeser ke `b69e6ab3`.

Akibat yang perlu diketahui:
- Uji kontrak skema di CI hanya butuh `backend/prisma/schema.prisma` dan tetap valid pada pin baru.
- `backend/tests/update-lib-rust.test.ts`, `backend/tests/updater/*`, dan `backend/tests/cutover/cutover-scenarios.sh` membaca `deploy/update-lib.sh` dari `LEGACY_DIR`. Pada pin baru berkas itu TIDAK lagi memuat bagian Rust. Sebelum menjalankan uji tersebut, pasang dulu `integration/main-repo-hook/pr289-rust-hook.patch` ke salinan repo Node (jangan ke repo Node itu sendiri). Uji itu tidak dijalankan di CI.
- Rilis `rust-v0.1.0` di repo salfanet-radius tetap ada dan tidak boleh dihapus selama `deploy/rust-backend.version` menunjuk ke sana.
