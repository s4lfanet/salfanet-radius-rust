# 37. Pembaruan backend Rust dari GitHub (untuk uji di VM)

Tujuan: setiap commit baru di `main` yang mengubah backend Rust bisa dipasang di VM dengan satu perintah, supaya hasilnya langsung bisa diuji. Tidak ada deployment otomatis: server hanya memasang bila pemiliknya menjalankan perintah.

## Cara kerja
1. **CI** (`.github/workflows/rust-edge.yml`): push ke `main` yang mengubah `backend-rust/`, `legacy-ref.txt` atau workflow ini membangun biner statis (fmt, clippy, tes, `cargo build --release --locked`, verifikasi biner) dan mengunggahnya ke rilis pre-release `rust-edge`: biner, `.sha256`, lalu `edge-sha.txt` (commit asal build) paling akhir. Build dari commit yang bukan lagi ujung `main` dilewati.
2. **Server** (`deploy/rust-update.sh`):

```
bash /opt/salfanet-rust/deploy/rust-update.sh check      # ada build baru? (exit 10 = ada)
bash /opt/salfanet-rust/deploy/rust-update.sh apply      # pasang
bash /opt/salfanet-rust/deploy/rust-update.sh rollback   # kembali ke biner sebelumnya
bash /opt/salfanet-rust/deploy/rust-update.sh status
```

`apply` mengunduh biner dan sha256, memeriksa `sha256sum -c`, memastikan commit di `--version` sama dengan `edge-sha.txt`, menyimpan biner lama sebagai `salfanet-api.prev`, mengganti, merestart PM2 `salfanet-rust`, menunggu `/health` (40 detik), dan **mengembalikan biner lama otomatis** bila tidak sehat. Satu pembaruan pada satu waktu (kunci `flock`). Status terakhir ada di `/var/lib/salfanet-rust-update/status.json`. Tanpa kata sandi atau token; hanya unduhan publik.

## Yang tidak disentuh
Frontend, database, Nginx, FreeRADIUS, MikroTik, produksi Node.

## Sudah diuji / belum
- Diuji di sandbox cloud dengan biner dan PM2 tiruan (tanpa jaringan): `check` (10 dan 0), `apply` sukses, `apply` ulang (sudah terbaru), sha256 rusak ditolak, commit `--version` tidak cocok ditolak, build tidak sehat dikembalikan otomatis, `rollback` manual, kegagalan baca `edge-sha`, dan kunci tidak tertahan oleh proses yang dimulai PM2 (bug yang ditemukan dan diperbaiki saat uji).
- **Belum diuji:** dengan PM2 asli, dengan unduhan dari GitHub, dan di VM. Rilis `rust-edge` pertama baru ada setelah PR ini di-merge dan CI di `main` selesai; uji pertama di VM sekaligus menguji unduhan nyata.
- Frontend tidak ikut diperbarui. Bila `legacy-ref.txt` berubah, frontend di VM perlu dibangun ulang dengan cara yang sama seperti pemasangan (belum diotomatiskan).

## Halaman "Informasi Sistem" (panel)
Rute `GET /api/admin/system/info`, `GET /api/admin/system/changelog` (`?action=status` untuk polling) dan `POST /api/admin/system/changelog` (`{"action":"update"}`) kini ada di Rust dan memakai bentuk JSON yang sama dengan rute Node, jadi halaman yang sudah ada langsung bekerja.
- Versi terpasang = commit di biner itu sendiri; versi tersedia dan "ada pembaruan" = `rust-update.sh check`; daftar commit = perbandingan GitHub (`api.github.com/.../compare`).
- Tombol "Update Sekarang" memulai `rust-update.sh apply` terlepas dari proses API (diwariskan ke init), karena skrip me-restart API itu sendiri. Progres dibaca dari `/var/lib/salfanet-rust-update/status.json`; log di `/tmp/salfanet-rust-update.log`.
- Izin: `settings.view` + SUPER_ADMIN untuk info, `settings.view` untuk changelog, `settings.edit` untuk memulai update (sama seperti Node).
- **Belum diuji di VM.** Hanya dikompilasi, tes unit untuk pembaca pesan, dan pemisahan proses diuji di sandbox. Yang belum otomatis: frontend (Next.js) tidak ikut diperbarui oleh tombol ini.
## Pembaruan manual penuh (backend + frontend)
```
bash /opt/salfanet-rust/deploy/update-vm.sh            # backend lalu frontend, hanya yang berubah
bash /opt/salfanet-rust/deploy/update-vm.sh backend    # hanya biner
bash /opt/salfanet-rust/deploy/update-vm.sh frontend   # hanya frontend
```
Skrip menarik `main` ke `/opt/salfanet-rust`, menjalankan `rust-update.sh apply`, lalu membandingkan `legacy-ref.txt` dengan `/opt/salfanet-web/.salfanet-web-ref`. Bila beda, frontend dibangun di `/opt/salfanet-web.new` (memakai `frontend/.env` yang sama), baru menggantikan yang berjalan; versi lama disimpan di `.prev` dan dipulihkan bila `/admin/login` tidak menjawab. Bila build gagal, yang berjalan tidak disentuh. **Belum diuji di VM** (sandbox tidak punya PM2/Nginx/VM); hanya diperiksa sintaksnya.

## Menghapus pemasangan
`bash /opt/salfanet-rust/deploy/uninstall-rust.sh` menampilkan apa yang akan dihapus; `--yes` menghapus (PM2, situs Nginx, `/opt/salfanet-web*`, `/opt/salfanet-rust`, status dan log update). Database tidak pernah dihapus. Folder hanya dihapus bila berpenanda hasil pemasang (`.salfanet-web-installed`) atau clone repo ini. Diuji di folder sementara; belum diuji di VM.

## Langkah berikutnya
Tombol "Cek pembaruan" di panel (padanan `/api/admin/system/changelog`) dengan pemanggil ke skrip ini, dikerjakan sebagai PR terpisah setelah skrip ini terbukti di VM.
