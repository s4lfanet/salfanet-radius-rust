# Aturan untuk agen (dan kontributor)

Berlaku untuk setiap agen AI dan orang yang mengubah repo ini.

## Git dan GitHub

- Jangan push langsung ke `main`. Semua perubahan lewat branch dan PR; merge diputuskan pemilik.
- Jangan pernah `--force` / `--force-with-lease` ke branch yang sudah dipush orang lain, dan jangan sama sekali ke `main`.
- Remote push diblokir secara bawaan: `git remote set-url --push <remote> PUSH-DIBLOKIR`. Buka hanya untuk push yang diizinkan, lalu kembalikan dan buktikan dengan `git config --get remote.<remote>.pushurl`.
- Jangan membuat tag atau rilis (`rust-v*`) kecuali pemilik menyuruh. Workflow rilis hanya membuat **draft**.
- Jangan menyentuh repo `s4lfanet/salfanet-radius` dari pekerjaan di repo ini. Perubahan di sana punya PR sendiri di repo itu.
- Jangan membuat PAT dan jangan mengambil token dari penyimpan kredensial git.

## Secret

- Tidak ada password, token, `NEXTAUTH_SECRET`, URL database berkredensial, isi `.env`, fixtures (`fixtures*.json`), kunci (`*.pem`, `*.key`), atau log di berkas, commit, PR, maupun laporan.
- Contoh memakai placeholder (`user:pass@127.0.0.1`) dan alamat dokumentasi (192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24). Jangan memakai IP atau hostname mesin nyata.
- Sebelum push, pindai riwayat yang akan dipush, mis. `gitleaks git --log-opts="<base>..HEAD"`.

## Keselamatan produksi

- Tidak menyentuh produksi, Nginx aplikasi, FreeRADIUS, PM2 aplikasi, database aplikasi, Redis aplikasi, atau VM dev kecuali pemilik menyuruh secara terpisah.
- Tidak mengaktifkan `RUST_BACKEND_ENABLED` atau memasang apa pun di server mana pun.
- Fitur tulis Rust mati secara bawaan. Tidak ada dual-write; satu backend menulis per domain.
- Kontrak API lama (bentuk JSON, urutan kunci, status, pesan) tidak diubah.
- Tidak ada klaim performa tanpa data. Tulis apa yang belum teruji.
- Jangan menyebut sesuatu "terverifikasi" di VM sebelum hasil dari VM ditempel ke PR atau dokumen.

## Perubahan

- Satu tujuan per PR. Perubahan perilaku harus disebut eksplisit di deskripsi PR.
- CI (`.github/workflows/rust.yml`) harus hijau: fmt, clippy `-D warnings`, test, dan build release.
- Perkakas compat hanya untuk database di `127.0.0.1`/`localhost`.
