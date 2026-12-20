# salfanet-radius-rust

Backend **Rust penuh** untuk salfanet-radius: tujuannya menggantikan seluruh backend Node.js (tanpa Node di sisi backend). Yang tetap dipakai dari [salfanet-radius](https://github.com/s4lfanet/salfanet-radius) hanya **frontend** dan **APK**. Arah ini ditetapkan pemilik pada 20 Des 2026 (lihat [35](docs/rust-migration/35-arah-backend-rust-penuh.md)); sebelumnya pola strangler fig per endpoint. Selama paritas belum tercapai, produksi tetap dilayani repo Node.

## Status: BELUM AKTIF

- Tidak ada trafik produksi ke Rust. Nginx produksi tidak diubah.
- Bendera `RUST_BACKEND_ENABLED` mati secara bawaan di setiap instalasi.
- Backend Node.js (repo salfanet-radius) tetap **melayani produksi** sampai paritas Rust terbukti dan pemilik memutuskan cutover.
- Belum ada klaim performa. Angka di `docs/rust-migration` hanya berlaku untuk kondisi uji yang ditulis di sana.

## Hubungan dengan salfanet-radius

| Repo | Isi |
|---|---|
| `s4lfanet/salfanet-radius` | Aplikasi Node.js (frontend, backend, skema Prisma, updater web, Nginx, FreeRADIUS). Pemilik skema database. |
| `s4lfanet/salfanet-radius-rust` (repo ini) | `backend-rust/`, skrip deploy Rust opsional, uji cutover/updater Rust, dokumen migrasi. |

Riwayat dibawa dari salfanet-radius pada 19 Des 2026 ([29-pemindahan-repo](docs/rust-migration/29-pemindahan-repo.md); status dan langkah berikut di [30](docs/rust-migration/30-status-dan-langkah-berikut.md)). Nomor PR dan SHA commit di dokumen lama merujuk ke **repo salfanet-radius**.

Pengait updater (`deploy/update-lib.sh` dan lain-lain) adalah bagian dari repo Node dan disimpan di sini hanya sebagai patch: [integration/main-repo-hook](integration/main-repo-hook/README.md).

## Pasang, perbarui, hapus (server dengan panel Rust)
Rincian dan peringatan: [deploy/README.md](deploy/README.md).
```
DATABASE_URL=mysql://user:pass@127.0.0.1:3306/db PUBLIC_URL=http://ALAMAT bash deploy/install-frontend-rust.sh   # pasang
bash /opt/salfanet-rust/deploy/update-vm.sh                                                                     # perbarui
bash /opt/salfanet-rust/deploy/uninstall-rust.sh [--yes]                                                        # hapus
```

## Aturan keselamatan

1. Tidak ada dual-write. Untuk setiap domain hanya **satu** backend yang menulis.
2. Fitur tulis Rust **mati secara bawaan**. Penulisan area tetap di Node.
3. Kontrak API lama tidak diubah: bentuk JSON, urutan kunci, kode status, dan pesan.
4. Tidak ada klaim performa tanpa data terukur, beserta kondisi ukurnya.
5. Tidak menyentuh produksi: Nginx aplikasi, FreeRADIUS, PM2 aplikasi, database, dan Redis. Juga tidak mengaktifkan bendera di server mana pun tanpa keputusan pemilik.
6. Tidak ada secret di repo: tidak ada `.env`, fixtures, token, atau kunci.

## Build dan tes

Toolchain dipin di `backend-rust/rust-toolchain.toml`.

```bash
cd backend-rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace
```

### Uji kontrak skema

`crates/domain/tests/schema_contract.rs` mencocokkan kolom yang dibaca SQL Rust dengan `backend/prisma/schema.prisma` milik repo Node. Skema dibaca dari `LEGACY_DIR` (bawaan: `./legacy` di akar repo; nilai relatif dihitung dari akar repo):

```bash
git clone https://github.com/s4lfanet/salfanet-radius legacy
git -C legacy checkout "$(cat legacy-ref.txt)"
```

`legacy-ref.txt` berisi SHA commit repo Node yang dipakai CI. Untuk menggeser pin, buat PR yang mengubah berkas itu; CI menjalankan kontraknya. Job `legacy-drift` (harian dan manual) menjalankan kontrak yang sama terhadap master repo Node terkini, lalu gagal dengan pesan jelas bila perubahan skema Node akan memecahkan SQL Rust.

### Perkakas compat (perbandingan dengan backend Node)

Hanya untuk database **lokal** (`127.0.0.1`/`localhost`); perkakas menolak host lain. Butuh `LEGACY_DIR` berisi checkout repo Node: `generate.mjs` membaca skema Prisma dan `permissions.ts`, sedangkan `chr-setup.mjs` juga butuh dependensi `legacy/backend` sudah terpasang.

```bash
(cd backend-rust/compat && npm install --legacy-peer-deps)
export LEGACY_DIR=legacy
export DATABASE_URL=mysql://user:pass@127.0.0.1:3307/dev        # contoh; database dev lokal
export COMPAT_FIXTURES=/path/di/luar/repo/fixtures.json        # berisi secret uji, jangan di-commit
(cd backend-rust/compat && node generate.mjs)                  # membuat database baru, tidak menghapus apa pun
(cd backend-rust && cargo test --workspace -- --include-ignored)
```

Rincian lain ada di [backend-rust/README.md](backend-rust/README.md).

### Uji skrip deploy (VM dev saja)

`backend/tests/cutover/` dan `backend/tests/updater/` hanya dijalankan di VM dev, dengan instans Nginx dan PM2 terpisah. Prasyarat checkout repo Node ditulis di header tiap skrip. Keduanya tidak dijalankan di CI.

## Dokumen (`docs/rust-migration`)

| No | Dokumen |
|---|---|
| 00 | [Executive Summary](docs/rust-migration/00-executive-summary.md) |
| 01 | [Current Architecture Audit](docs/rust-migration/01-current-architecture-audit.md) |
| 02 | [API Inventory](docs/rust-migration/02-api-inventory.md) |
| 03 | [Database Audit](docs/rust-migration/03-database-audit.md) |
| 04 | [Authentication & Permission Audit](docs/rust-migration/04-authentication-audit.md) |
| 05 | [Cronjob & Background Job Inventory](docs/rust-migration/05-cronjob-inventory.md) |
| 06 | [Integration Audit](docs/rust-migration/06-integration-audit.md) |
| 07 | [Rust Target Architecture](docs/rust-migration/07-rust-target-architecture.md) |
| 08 | [Feature Parity Matrix](docs/rust-migration/08-feature-parity-matrix.md) |
| 09 | [Migration Roadmap](docs/rust-migration/09-migration-roadmap.md) |
| 10 | [Security & Risk Register](docs/rust-migration/10-security-risk-register.md) |
| 11 | [Benchmark Baseline](docs/rust-migration/11-benchmark-baseline.md) |
| 12 | [Testing Strategy](docs/rust-migration/12-testing-strategy.md) |
| 13 | [Deployment Strategy](docs/rust-migration/13-deployment-strategy.md) |
| 14 | [Rollback Strategy](docs/rust-migration/14-rollback-strategy.md) |
| 15 | [Implementation Progress](docs/rust-migration/15-implementation-progress.md) |
| 16 | [Production Readiness Checklist](docs/rust-migration/16-production-readiness-checklist.md) |
| 17 | [Architecture Decisions](docs/rust-migration/17-architecture-decisions.md) |
| 18 | [Catatan setelah rebase](docs/rust-migration/18-catatan-rebase-18-des.md) |
| 19 | [Rencana Tahap 3A](docs/rust-migration/19-rencana-tahap-3a.md) |
| 20 | [Hasil staging Linux + MySQL 8](docs/rust-migration/20-hasil-staging-linux-mysql.md) |
| 21 | [Rencana Tahap 3B](docs/rust-migration/21-rencana-tahap-3b.md) |
| 22 | [Paket area (3B-A)](docs/rust-migration/22-paket-area-tahap-3b.md) |
| 23 | [Settings dan role templates (3B-B)](docs/rust-migration/23-baca-settings-role-templates-tahap-3b.md) |
| 24 | [Nginx staging paket area (3B-C)](docs/rust-migration/24-nginx-staging-paket-area.md) |
| 25 | [Rencana cutover produksi (4A)](docs/rust-migration/25-rencana-cutover-produksi-4a.md) |
| 26 | [Pemasangan otomatis lewat update web (4B)](docs/rust-migration/26-pemasangan-otomatis-4b.md) |
| 27 | [Persiapan cutover (4C)](docs/rust-migration/27-persiapan-cutover-4c.md) |
| 28 | Belum ada. Nomor ini tidak pernah dipakai di repo salfanet-radius. |
| 29 | [Pemindahan repo](docs/rust-migration/29-pemindahan-repo.md) |

Aturan untuk agen dan kontributor: [AGENTS.md](AGENTS.md).
