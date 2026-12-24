# deploy/

Skrip untuk server dengan **panel Rust**: frontend Next.js (dari repo Node, pada SHA di `../legacy-ref.txt`) + backend Rust. Semuanya dijalankan sebagai root; tidak ada yang membaca atau menampilkan kata sandi.

| Skrip | Fungsi |
|---|---|
| `install-frontend-rust.sh` | Pasang dari server bersih (butuh `DATABASE_URL` dan `PUBLIC_URL`). Aman diulang. |
| `install-freeradius.sh` | Pasang FreeRADIUS dan arahkan modul `rest` ke backend Rust. Dijalankan otomatis oleh pemasang dan `update-vm.sh`; daftar router diperbarui otomatis tiap menit. |
| `update-vm.sh` | Perbarui backend (biner dari rilis `rust-edge`) dan frontend (bila `legacy-ref.txt` berubah). `backend` / `frontend` untuk salah satu. Pulih otomatis bila gagal. |
| `rust-update.sh` | Hanya biner: `check`, `apply`, `rollback`, `status`. Dipakai juga oleh tombol "Update Sekarang" di halaman Informasi Sistem. |
| `uninstall-rust.sh` | Hapus pemasangan. Tanpa `--yes` hanya menampilkan. Tidak menghapus database. |
| `ecosystem.rust.config.js`, `rust-run.sh` | Definisi PM2 dan peluncur biner; dipakai skrip di atas. |
| `nginx/salfanet-frontend-rust.conf` | Situs Nginx yang dipasang pemasang. |

## Mode campuran (lama, bukan bagian pemasangan di atas)
`rust-cutover.sh`, `rust-backend.version`, `nginx/rust-areas-get.conf.example` dibuat untuk memindahkan satu rute ke Rust di server yang masih memakai backend Node. Skrip itu memuat `deploy/update-lib.sh` dari **repo Node** (tidak ada di repo ini), jadi hanya berjalan di server yang masih punya pengait tersebut. Jangan dipakai di server hasil `install-frontend-rust.sh`.
