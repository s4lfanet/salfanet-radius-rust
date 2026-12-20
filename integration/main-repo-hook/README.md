# Pengait updater di repo Node (tidak dipasang)

`pr289-rust-hook.patch` adalah perubahan yang dibawa PR #289 (**repo salfanet-radius**, commit `5a12b397`) ke empat berkas milik repo Node:

| Berkas (repo salfanet-radius) | Isi perubahan |
|---|---|
| `deploy/update-lib.sh` | Fungsi `rust_update_step` dan pembantunya: baca bendera, unduh biner yang dipin, cek sha256, uji jalan di port percobaan, lalu ganti layanan PM2 `salfanet-rust`. Jika gagal, update tetap lanjut. |
| `backend/src/app/api/admin/system/changelog/route.ts` | Satu panggilan `rust_update_step` setelah aplikasi sehat (diabaikan jika fungsi tidak ada). |
| `backend/.env.example` | Contoh `RUST_BACKEND_ENABLED="false"`, `RUST_BACKEND_RELEASES_URL`, `RUST_BACKEND_PORT` (dikomentari). |
| `.gitignore` | `backend-rust/bin/`. |

Patch ini sama dengan `git diff 5a12b397^ 59a35b05` untuk keempat berkas tersebut (PR #290 dan #291 tidak mengubahnya lagi), kecuali konteks hunk `.gitignore`: PR #293 menghapus blok "Hasil build Rust" dari `.gitignore` repo Node, jadi hunk itu disesuaikan agar `git apply --check` lolos di master `b69e6ab3` dan sesudahnya. Isi yang ditambahkan (dua baris komentar dan `backend-rust/bin/`) tetap sama.

## Status

Tidak untuk dipasang sekarang. Repo salfanet-radius dikembalikan menjadi Node penuh, dan pembersihannya mencakup pengait ini. Patch disimpan supaya pengait bisa dipasang kembali tanpa menggali riwayat repo lama.

## Cara memasang kembali nanti (keputusan pemilik, lewat PR di repo salfanet-radius)

```bash
# di klon salfanet-radius, pada branch baru dari master
git apply --check /path/ke/salfanet-radius-rust/integration/main-repo-hook/pr289-rust-hook.patch
git apply        /path/ke/salfanet-radius-rust/integration/main-repo-hook/pr289-rust-hook.patch
```

Pengait hanya berguna bila berkas yang dipakainya juga ada di instalasi: `deploy/rust-backend.sh`, `deploy/rust-backend.version`, `deploy/rust-run.sh`, `deploy/ecosystem.rust.config.js` (dari repo ini). Cara mengirimnya ke instalasi (salin ke repo Node atau unduh dari rilis repo ini) belum diputuskan. Patch aslinya dibuat terhadap master 59a35b05 dan hunk `.gitignore` sudah disesuaikan ke `b69e6ab3` (diperiksa: `git apply --check` lolos dan `bash -n deploy/update-lib.sh` bersih di salinan repo Node pada commit itu); jika `update-lib.sh` atau `route.ts` berubah setelahnya, `git apply --check` akan menunjukkan konflik yang perlu diselesaikan dengan tangan.

Bendera tetap mati secara bawaan setelah pemasangan. Pemasangan tidak mengarahkan trafik apa pun.

## Sumber unduhan biner (RUST_BACKEND_RELEASES_URL)

Rilis biner sekarang dibuat di repo ini (`rust-release.yml`), bukan di repo salfanet-radius. Instalasi yang menyalakan bendera memakai:

```
RUST_BACKEND_ENABLED=true
RUST_BACKEND_RELEASES_URL=https://github.com/s4lfanet/salfanet-radius-rust/releases/download
```

Biner diunduh dari `<URL>/<tag>/salfanet-api-x86_64-linux-musl` dan dicocokkan dengan `sha256` di `deploy/rust-backend.version`. Rilis lama `rust-v0.1.0` di repo salfanet-radius tidak dihapus.
