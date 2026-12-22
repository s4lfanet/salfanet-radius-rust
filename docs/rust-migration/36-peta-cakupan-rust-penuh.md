# 36. Peta cakupan: seberapa jauh Rust dari "backend penuh"

Dihitung dari kode pada 20 Des 2026: repo Node `master` `8d520b7c` dan repo ini `main`. **Diperbarui 22 Des 2026 (token push semua aplikasi)**: `POST` dan `DELETE /api/{admin,agent,customer,technician}/push-token` kini ada di Rust (penyimpanan token; pengiriman FCM tetap belum); 60 lengkap, 13 sebagian, 497 belum dari 570 rute. **Diperbarui 22 Des 2026 (kirim tagihan lewat WhatsApp)**: `POST /api/collector/send-invoice` kini ada di Rust, bersama modul pengirim WhatsApp (14 jenis penyedia termasuk GoKaChat, urutan prioritas dan cadangan, riwayat). Pengiriman mati kecuali `RUST_WHATSAPP_ENABLED=true`; 56 lengkap, 13 sebagian, 501 belum dari 570 rute. **Diperbarui 22 Des 2026 (dashboard kolektor)**: `GET /api/collector/dashboard` kini ada di Rust; hari dan bulan memakai zona perusahaan (Node memakai zona proses server, sama bila keduanya Asia/Jakarta); 55 lengkap, 13 sebagian, 502 belum dari 570 rute. **Diperbarui 22 Des 2026 (token push kolektor)**: `POST` dan `DELETE /api/collector/push-token` kini ada di Rust (penyimpanan token; pengiriman FCM tetap belum ada di Rust); 54 lengkap, 13 sebagian, 503 belum dari 570 rute. **Diperbarui 22 Des 2026 (tugas cabut ONT kolektor)**: `GET`, `POST` (selalu 403, seperti Node) `/api/collector/ont-removals` dan `PATCH /api/collector/ont-removals/:id` kini ada di Rust sebagai **sebagian** (baris tugas, pembatalan otomatis tugas pelanggan yang sudah aktif lagi, notifikasi admin dan bel kolektor; belum: web push ke teknisi dan kolektor, FCM, push ke aplikasi admin); 53 lengkap, 13 sebagian, 504 belum dari 570 rute. `POST /api/collector/send-invoice` ditunda: seluruh isinya mengirim WhatsApp dan Rust belum punya modul pengirim WA. **Diperbarui 22 Des 2026 (janji bayar kolektor)**: `POST /api/collector/promise` kini ada di Rust sebagai **sebagian** (bagian database: baris janji, status pelanggan terisolir kembali aktif, baris RADIUS, notifikasi admin; belum: MikroTik buka akses dan putus sesi, CoA, push ke pelanggan dan admin); 53 lengkap, 11 sebagian, 506 belum dari 570 rute. **Diperbarui 21 Des 2026 (mark-paid kolektor)**: `POST /api/collector/mark-paid` kini ada di Rust sebagai **sebagian** (hanya bagian database: invoice, payment, bukti, buku besar, masa aktif, status, notifikasi admin, tugas cabut ONT, baris RADIUS; belum: MikroTik, CoA, WhatsApp, push, email); 53 lengkap, 10 sebagian, 507 belum dari 570 rute. **Diperbarui 21 Des 2026 (notifikasi kolektor)**: `POST` (tandai dibaca) dan `DELETE /api/collector/notifications` kini ada di Rust; 53 lengkap, 9 sebagian, 508 belum dari 570 rute (9,3% lengkap). Baris kode dan rute terpakai di tabel dihitung ulang dari CSV. **Diperbarui 21 Des 2026 (sore)**: tabel dihitung ulang setelah `isolir`, `proofs`, `setoran` dan `setoran/unassigned` (GET): 52 lengkap, 10 sebagian, 508 belum dari 570 rute (9,1% lengkap). **Diperbarui 21 Des 2026 (tabel CSV dihitung ulang dari `lib.rs`)**: 49 lengkap, 9 sebagian, 512 belum dari 570 rute (8,6% lengkap); angka di catatan sebelumnya ini menggantikan perkiraan lama. **Diperbarui 21 Des 2026 (siang)**: `GET /api/collector/users` (daftar pelanggan kolektor: wilayah tugas, tagihan, riwayat bayar, filter status/jatuh tempo, pesan WhatsApp dari templat admin) kini ada di Rust; sekitar 48 dari 570 rute. Pembaca tanggal `dueFrom`/`dueTo`/`date` meniru V8: bulan 1-12, hari 1-31, hari berlebih bergulir ke bulan berikutnya. **Diperbarui 21 Des 2026 (pagi)**: `GET /api/collector/history`, `GET /api/collector/my-settlements` (sudah digabung) dan `GET /api/collector/notifications` (hanya baca; menandai dibaca dan menghapus menunggu uji rute tulis) kini ada di Rust; sekitar 47 dari 570 rute (8,2%). **Diperbarui 20 Des 2026 (malam, PR rute baca kolektor)**: `GET /api/collector/list` dan `GET /api/collector/my-collections` kini ada di Rust. Hitungan terbaru: sekitar 44 dari 570 rute lengkap (7,7%); PR #24, #25, 2FA dan login portal sudah dihitung di angka ini, tabel CSV menyusul. **Sebelumnya (PR login portal)**: login, sesi dan logout kolektor dan teknisi (6 rute `/api/collector/auth/*` dan `/api/technician/auth/*`) kini ada di Rust, dengan token JWT dan cookie yang sama dengan Node; token agen dan pelanggan belum. **Sebelumnya (PR 2FA)**: `POST /api/admin/auth/verify-2fa` kini ada di Rust, dan `pre-login` untuk akun 2FA tidak lagi ditolak (menerbitkan token di `admin_two_factor_pending`); rute dari PR #24 dan #25 belum dihitung ke angka di bawah (sekitar 35 lengkap). **Sebelumnya (sore)** setelah PR #17, #18, #19 dan #23: 11 rute bertambah lengkap (status di CSV diubah menurut rute yang kini ada di `lib.rs`; angka lain tidak dihitung ulang dari kode Node). Data per rute: [`data/36-cakupan/rute-node.csv`](data/36-cakupan/rute-node.csv) (path, metode, jumlah baris, klien pemakai, status Rust).

## Jawaban singkat
**Belum.** Rust melayani sekitar 5,4% rute Node dan jauh di bawah itu dari sisi kode. Masih banyak kode Node yang tidak ada di Rust sama sekali. Untuk panel yang hidup tanpa Node di backend, hampir semua halaman akan 404.

## Angka
| Ukuran | Nilai |
|---|---|
| Rute API Node (`route.ts`) | 570 (855 pasangan metode) |
| Status Rust: lengkap / sebagian / belum | **60 / 13 / 497** |
| Rute yang dipanggil klien (frontend atau APK, terdeteksi dari string `/api/...`) | 498 |
| Dari rute terpakai itu, sudah lengkap di Rust | 48 |
| Baris kode rute Node | 79.622 (yang lengkap di Rust: 5.074, sekitar 6,4%) |
| Kode server Node di luar rute (`backend/src/server`, `backend/src/lib`) | 30.959 + 13.220 baris |
| Proses terpisah | `cron-runner.ts` (599 baris), `wa-service.js` (456 baris) |

Pemakai klien: frontend 452 rute, admin_app 248, collector_app 49, customer_app 37, technician_app 32, agent_app 24. Deteksi memakai pencocokan string `/api/...` pada kode frontend dan Dart; rute yang dipanggil lewat string yang dirakit di luar pola itu bisa terlewat, dan 42 string tidak cocok dengan rute mana pun (sebagian milik NextAuth: `/api/auth/*`, milik frontend). Angka ini perkiraan, bukan bukti.

## Cakupan per grup (rute | dipakai klien | di Rust)
`admin` 104 | 93 | 8 · `network` 67 | 50 | 1 · `customer` 37 | 33 | 0 · `pppoe` 34 | 29 | 7 · `genieacs` 29 | 25 | 0 · `settings` 27 | 25 | 1 · `collector` 24 | 24 | 13 · `technician` 23 | 22 | 0 · `hotspot` 22 | 19 | 1 · `agent` 19 | 17 | 0 · `olt` 18 | 18 | 0 · `whatsapp` 14 | 13 | 0 · `freeradius` 12 | 12 | 0 · `push` 12 | 12 | 0 · dan 36 grup kecil lain (lihat CSV)

## Yang bukan rute HTTP, dan tidak ada di Rust
Dari dependensi `backend/package.json` dan struktur kode:
- **WhatsApp** (`@whiskeysockets/baileys`, `wa-service.js`): tidak ada pustaka Rust yang sepadan dan matang. Risiko terbesar; pilihan: proses WA tetap terpisah (di luar "tanpa Node"), atau layanan pihak ketiga, atau menulis ulang protokolnya (tidak realistis).
- **Cron** (`cron-runner.ts`, `src/server/cron`): penagihan, isolir, pengingat, sinkron. Harus dipindah ke Rust dengan penjadwal sendiri; kegagalan di sini berdampak langsung ke uang pelanggan.
- **MikroTik** (`node-routeros`), **perangkat jaringan lewat SSH** (`ssh2`), **FreeRADIUS** (SQL dan perintah sistem), **OLT**, **GenieACS (TR-069)**.
- **Payment gateway:** Xendit, Midtrans, QRIS Mandiri, termasuk webhook yang tidak boleh gagal atau diproses ganda.
- **Notifikasi:** Firebase push (`firebase-admin`), Web Push (`web-push`), Telegram, email (`nodemailer`).
- **Laporan dan berkas:** PDF (`jspdf`, `pdfkit`), Excel (`exceljs`, `xlsx`), gambar (`sharp`), kode QR, unggah berkas, backup.
- **Autentikasi:** 2FA (`otpauth`), sesi NextAuth, JWT untuk agen/teknisi/kolektor/pelanggan (token di Rust baru memverifikasi cookie sesi admin; login admin tanpa 2FA).
- **Update web** (`/api/admin/system/changelog`, `info`): ada di Rust sejak #19 (membaca rilis `rust-edge`, bukan git), belum teruji di VM; frontend belum ikut ter-update otomatis oleh tombol itu (`deploy/update-vm.sh` melakukannya secara manual).

## Batas pasti "tanpa Node"
Frontend (`frontend/`) adalah Next.js dengan NextAuth dan SSR, jadi proses frontend tetap berjalan di runtime Node. Keputusan pemilik: frontend dan APK tidak berubah. "Tanpa Node" berarti **tanpa backend Node**, bukan tanpa Node sama sekali di server.

## Urutan yang disarankan (berdasarkan risiko, bukan ukuran)
0. **Pembaruan dari GitHub untuk instalasi Rust** (permintaan pemilik agar commit terbaru bisa langsung diuji di VM): padanan `/api/admin/system/changelog` untuk repo ini: cek commit baru di `main`, pasang biner terbaru dengan sha256, restart dengan rollback. Perlu rilis bergulir per commit dari CI.
1. **Baca saja, tanpa efek samping:** dashboard, daftar (pelanggan, invoice, paket, router, tiket), pengaturan, laporan tampilan. Dibandingkan byte-per-byte dengan Node pada database yang sama (metode doc 33).
2. **Autentikasi lengkap:** 2FA (`verify-2fa`, kini ada di Rust, PR 2FA; menunggu uji bandingnya hijau di CI), token agen/teknisi/kolektor/pelanggan, hak akses. Semua rute lain bergantung padanya.
3. **Tulis sederhana** (CRUD data master, tiket, catatan) dengan uji tulis di database uji.
4. **Pelanggan:** aplikasi pelanggan (37 rute), pembayaran manual, bukti bayar.
5. **Pembayaran:** invoice, webhook gateway, penyelesaian atomik. Hanya setelah ada uji sandbox gateway dan penanganan ganda (idempotensi). Lihat juga PR R-02 di repo Node.
6. **Jaringan:** MikroTik, RADIUS/FreeRADIUS, PPPoE/hotspot, isolir, OLT, GenieACS; diuji di staging dengan perangkat nyata, bukan produksi.
7. **Cron dan notifikasi:** setelah rutenya ada; satu penulis per tugas (tidak boleh Node dan Rust sama-sama menjalankan cron yang sama).
8. **WhatsApp, laporan PDF/Excel, backup, unggah.**

## Syarat per tahap (tidak berubah)
Badan identik dengan Node pada data yang sama untuk rute baca; uji tulis di database uji; tidak ada dual-write; tidak ada klaim performa tanpa pengukuran valid; tidak menyentuh produksi; frontend dan APK tidak diubah.
