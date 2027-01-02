# 36. Peta cakupan: seberapa jauh Rust dari "backend penuh"

Dihitung dari kode pada 20 Des 2026: repo Node `master` `8d520b7c` dan repo ini `main`. **Diperbarui 2 Januari 2027 (backup FreeRADIUS):** empat rute `/api/admin/system/freeradius-backup` sudah ada di Rust; diuji di CI dengan `freeradius` dan `systemctl` tiruan. Arsip lama di `<app>/backups/freeradius` tidak dipindahkan oleh Rust.

**Diperbarui 2 Januari 2027 (pemantau PPPoE):** `GET/POST/DELETE /api/network/routers/:id/pppoe-monitor` sudah ada di Rust; diuji di CI dengan router tiruan. Penerima kejadiannya (`/api/monitoring/pppoe-event`) masih di Node.

**Diperbarui 2 Januari 2027 (deposit saldo):** `GET/POST /api/admin/pppoe/users/:id/deposit` sudah ada di Rust.

**Diperbarui 2 Januari 2027 (perbaiki auto-stop):** `GET/POST /api/admin/pppoe/repair-auto-stop` sudah ada di Rust; diuji di CI dengan router tiruan.

**Diperbarui 2 Januari 2027 (status FreeRADIUS lama):** `GET/POST /api/system/radius` sudah ada di Rust; diuji di CI dengan `systemctl` tiruan.

**Diperbarui 2 Jan 2027 (admin sinkron RADIUS):** `GET/POST /api/admin/pppoe/radius-sync` dan `POST /api/admin/pppoe/sync-all-radius` sudah ada di Rust. Beda dengan Node: sinkron semua tidak menghidupkan lagi pelanggan stop atau blokir dan tidak melepas isolir.

**Diperbarui 2 Jan 2027 (PPP secret router lokal):** `GET/POST /api/pppoe/users/sync-check` dan `POST /api/pppoe/users/migrate-local-auth` sudah ada di Rust.

**Diperbarui 2 Jan 2027 (pindah router ke RADIUS):** `POST /api/pppoe/users/bulk-migrate-radius` sudah ada di Rust.

**Diperbarui 1 Jan 2027 (sinkron ulang RADIUS massal):** `POST /api/pppoe/users/bulk-sync-radius` sudah ada di Rust.

**Diperbarui 29 Des 2026 (impor dan ekspor data pelanggan):** `GET /api/pppoe/customers/export` dan `GET/POST /api/pppoe/customers/bulk` sudah ada di Rust.

**Diperbarui 29 Des 2026 (instalatur):** `PATCH /api/pppoe/installers/:id` dan `GET/POST /api/pppoe/installers/import-technicians` sudah ada di Rust.

**Diperbarui 29 Des 2026 (ubah massal pelanggan):** `PUT /api/pppoe/users/bulk-update` sudah ada di Rust.

**Diperbarui 29 Des 2026 (ekspor pelanggan):** `GET /api/pppoe/users/export` sudah ada di Rust.

**Diperbarui 29 Des 2026 (cek isolir):** `GET /api/pppoe/users/check-isolation` sudah ada di Rust.

**Diperbarui 29 Des 2026 (addon pelanggan):** `GET/POST /api/pppoe/users/:id/addons` dan `DELETE /api/customer-addons/:id` sudah ada di Rust.

**Diperbarui 28 Des 2026 (aktivitas pelanggan):** `GET /api/pppoe/users/:id/activity` sudah ada di Rust.

**Diperbarui 28 Des 2026 (status massal):** `PUT /api/pppoe/users/bulk-status` sudah ada di Rust.

**Diperbarui 28 Des 2026 (pelanggan PPPoE):** `/api/pppoe/customers` (daftar, detail, tambah, ubah, hapus) sudah ada di Rust.

**Diperbarui 28 Des 2026 (sesi realtime):** `GET /api/sessions/realtime` (data langsung dari router, hanya baca) sudah ada di Rust.

**Diperbarui 28 Des 2026 (export sesi):** `GET /api/sessions/export` (Excel dan tabel PDF) sudah ada di Rust, perilaku sama dengan Node.

**Diperbarui 28 Des 2026 (pengingat tagihan):** perbaikan Node #315 sudah diikuti Rust: pengingat yang gagal tidak diulang otomatis, dan pesan yang belum pasti terkirim tidak dialihkan ke penyedia lain.

**Diperbarui 28 Des 2026 (sinkron hotspot):** job `hotspot_sync` dan `POST /api/sessions/sync` sudah ada di Rust (router hanya dibaca). Belum dicoba pada router asli.

**Diperbarui 27 Des 2026 (sinkron sesi PPPoE):** job `pppoe_session_sync` sudah ada di Rust (router hanya dibaca). Belum dicoba pada router asli. Belum: job `hotspot_sync` dan `POST /api/sessions/sync`.

**Diperbarui 26 Des 2026 (putus sesi):** `POST /api/sessions/disconnect` sudah ada di Rust, hanya aktif dengan `RUST_ROUTER_ACCESS_ENABLED=true`. Belum dicoba pada router asli.

**Diperbarui 26 Des 2026 (sesi aktif):** `GET /api/sessions` sudah ada di Rust, termasuk pembacaan sesi langsung dari router. Belum dicoba pada router asli. **Diperbarui 26 Des 2026 (WhatsApp: webhook):** `GET` dan `POST /api/whatsapp/webhook` sudah ada di Rust. Rute ini terbuka tanpa login, sama seperti Node, karena gateway tidak mengirim kredensial.

**Diperbarui 26 Des 2026 (WhatsApp: broadcast tagihan):** `POST /api/whatsapp/broadcast-invoice` sudah ada di Rust untuk WhatsApp, hanya aktif bila `RUST_WHATSAPP_ENABLED=true`. Tanpa `channel` (seperti halaman web) atau `both`: WhatsApp terkirim dan email dilaporkan dilewati. `email` saja ditolak (503). Belum: webhook, email.

**Diperbarui 26 Des 2026 (WhatsApp: broadcast):** `POST /api/whatsapp/broadcast` sudah ada di Rust untuk kanal WhatsApp, hanya aktif bila `RUST_WHATSAPP_ENABLED=true`. Kanal `email` dan `both` ditolak (503) sebelum ada yang terkirim, karena pengirim email belum dipindah. Belum: broadcast tagihan, webhook, email.

**Diperbarui 26 Des 2026 (WhatsApp: QR dan restart):** QR tautan perangkat dan restart sesi sudah ada di Rust, hanya aktif bila `RUST_WHATSAPP_ENABLED=true`. Beda yang disengaja: balasan 422 dari WAHA dibaca (Node kehilangan status sesinya), dan login GOWA hanya dikirim ke alamat gateway itu sendiri saat mengambil gambar QR. Belum: broadcast, broadcast tagihan, webhook.

**Diperbarui 26 Des 2026 (WhatsApp: kirim, tes, status):** `POST /api/whatsapp/send`, tes penyedia dan status perangkat sudah ada di Rust. Ketiganya hanya menghubungi penyedia bila `RUST_WHATSAPP_ENABLED=true` (bawaan mati, jawaban 503). Beda yang disengaja: nomor atau pesan yang bukan teks ditolak, dan sertifikat TLS gateway `mpwa` tetap diperiksa. Teks galat jaringan berbeda dari Node. Belum: QR, restart, broadcast, webhook.

**Diperbarui 26 Des 2026 (data WhatsApp):** penyedia, templat, pengaturan pengingat, dan riwayat WhatsApp sudah ada di Rust. QR, status, restart, tes, kirim, broadcast, dan webhook **belum**.

**Diperbarui 26 Des 2026 (pengaturan email):** `/api/settings/email`, templatnya, dan `/api/email/history` sudah ada di Rust. `/api/settings/email/test` dan pengiriman email **belum**: Rust belum punya pengirim email.

**Diperbarui 26 Des 2026 (pengaturan isolir):** `/api/settings/isolation` beserta templat dan `postpaid-mode` sudah ada di Rust. Menyimpan pengaturan menulis atribut RADIUS grup `isolir` seperti Node, tetapi **tidak** mengubah route VPS, iptables, atau `/etc/vpn/vpn.conf` saat pool isolir berganti; itu masih harus lewat Node.

**Diperbarui 26 Desember 2026:** pengaturan perusahaan (`GET`/`POST /api/company`) sudah ada di Rust. Berbeda dari Node: kunci dan rahasia listener QRIS tidak pernah dijawab, kolom QRIS hanya ditulis dengan izin `settings.payment`, dan ganti zona waktu hanya disimpan di database (jam server, MySQL, dan `.env` tidak diubah).

**Diperbarui 26 Desember 2026:** pengaturan peta (`GET`/`PUT /api/settings/map`) sudah ada di Rust.

**Diperbarui 26 Desember 2026:** notifikasi pembayaran dari HP (`GET`/`POST /api/payment/qris-notify`) sudah ada di Rust, sehingga route QRIS Mandiri lengkap. Nonce anti-putar-ulang disimpan di memori seperti Node: tidak dibagi antar proses dan hilang saat restart. Lebih ketat: kolom teks berjenis lain dianggap tidak dikirim. Belum diuji dengan HP asli; jangan arahkan aplikasi listener produksi ke Rust dulu.

**Diperbarui 26 Desember 2026:** cek status QR (`GET /api/payment/qris-status`) sudah ada di Rust, gambar QR digambar di server sebagai PNG 320 piksel. Notifikasi dari HP belum ada.

**Diperbarui 26 Desember 2026:** pembayaran QRIS Mandiri yang dikonfirmasi admin (`POST .../qris-mandiri/unmatched/{id}` dan `POST /api/payment/qris-test`) sudah ada di Rust, lewat jalur pelunasan yang sama dengan callback gateway. Pesan galat database tidak ditampilkan. Notifikasi dari HP dan cek status QR belum ada.

**Diperbarui 26 Desember 2026:** pengaturan QRIS Mandiri (`GET`/`POST /api/payment-gateway/qris-mandiri`) sudah ada di Rust. Lebih ketat dari Node: nilai berjenis salah, termasuk angka unik yang bukan bilangan bulat, ditolak (Node menjawab sukses). Notifikasi, status, simulasi, dan penanganan pembayaran tak cocok belum ada.

**Diperbarui 26 Des 2026 (pengaturan gateway)**: `GET`/`POST /api/payment-gateway/config` dan `GET /api/payment-gateway/webhook-logs` ada di Rust. Sengaja lebih ketat: id dan waktu tidak bisa ditulis dari halaman.

**Diperbarui 26 Des 2026 (bukti bayar)**: `POST /api/customer/payments/{id}/proof` ada di Rust. Sengaja lebih ketat: isi file harus gambar dan menentukan ekstensinya; klaim yang sudah disetujui tidak dikembalikan ke pending.

**Diperbarui 26 Des 2026 (pembayaran portal)**: `GET /api/customer/payment-methods` dan `GET`/`POST /api/customer/payments` ada di Rust, diuji dengan gateway tiruan. Unggah bukti (`/payments/{id}/proof`) belum.

**Diperbarui 25 Des 2026 (cek pesanan)**: `GET /api/payment/check-order` dan `/api/payment/duitku-methods` ada di Rust, diuji dengan gateway tiruan. Perlu ditinjau: `check-order` tanpa login mengembalikan nama, nomor HP, username, dan token bayar pelanggan (sama seperti Node).

**Diperbarui 25 Des 2026 (link pembayaran)**: `POST /api/payment/create` ada di Rust kecuali QRIS Mandiri. Diuji dengan gateway tiruan, belum dengan sandbox asli.

**Diperbarui 25 Des 2026 (webhook voucher)**: webhook kini juga menangani pesanan voucher (`EVC-`); semua jenis pesanan webhook sudah ada, kecuali e-mail.

**Diperbarui 25 Des 2026 (webhook saldo)**: webhook kini juga menangani top-up saldo pelanggan dan deposit agen; yang belum hanya pesanan voucher (`EVC-`).

**Diperbarui 25 Des 2026 (webhook gateway)**: `/api/payment/webhook` ada di Rust untuk tagihan PPPoE; voucher, top-up dan deposit agen belum. Diuji hanya dengan tanda tangan buatan di CI, belum dengan sandbox gateway. Jangan arahkan webhook gateway asli ke Rust sebelum itu.

**Diperbarui 25 Des 2026 (halaman bayar publik)**: `/api/pay/{token}`, `/api/pay/manual` dan `/api/upload/payment-proof` ada di Rust. Temuan: halaman `/pay-manual` mengirim `POST /api/manual-payments` tanpa sesi, sedangkan rute itu meminta izin `invoices.create`, jadi pelanggan yang belum login ditolak (401) di Node maupun Rust. Belum diubah: membuka rute tulis untuk publik adalah keputusan pemilik.

**Diperbarui 25 Des 2026 (transfer manual)**: `/api/manual-payments` (kirim) dan `/api/manual-payments/:id` (lihat, setujui, tolak, hapus) kini ada di Rust; 125 lengkap, 12 sebagian, 433 belum dari 570 rute. **Diperbarui 25 Des 2026 (pembayaran di halaman pelanggan)**: `/api/pppoe/users/:id/mark-paid`, `extend` dan `promise` kini ada di Rust; 123 lengkap, 13 sebagian, 434 belum dari 570 rute. **Diperbarui 25 Des 2026 (tagihan admin)**: `/api/invoices` (buat, ubah, tandai lunas, hapus), `generate`, `send-reminder` dan `check` kini ada di Rust; 120 lengkap, 13 sebagian, 437 belum dari 570 rute. `send-reminders-bulk` sengaja belum dipindah: tidak ada layar yang memakainya dan ia mengirim ke semua pelanggan tanpa jeda. **Diperbarui 25 Des 2026 (status dan cetak voucher)**: `sync-status`, `cleanup-mikrotik`, `print-html` dan `/api/voucher-templates` kini ada di Rust, juga job `hotspot_voucher_sync` (tiap 5 menit bila `RUST_CRON_ENABLED=true`); 116 lengkap, 14 sebagian, 440 belum dari 570 rute. Voucher yang belum: ekspor Excel/PDF dan `vouchers/validate`. **Diperbarui 25 Des 2026 (voucher hotspot)**: profil hotspot dan voucher (daftar, buat, manual, impor dan ekspor CSV, ubah, hapus, sinkron ulang, kirim WhatsApp) kini ada di Rust (diuji dengan router dan gateway WhatsApp tiruan). Belum: ekspor Excel/PDF, cetak HTML, `sync-status`, `cleanup-mikrotik`, `vouchers/validate`; 110 lengkap, 14 sebagian, 446 belum dari 570 rute. **Diperbarui 24 Des 2026 (paket dan router)**: tambah, ubah, hapus `/api/pppoe/profiles` dan `/api/network/routers` serta `POST /api/pppoe/profiles/sync-radius` kini ada di Rust (diuji dengan router dan `radclient` tiruan); 99 lengkap, 15 sebagian, 456 belum dari 570 rute. **Diperbarui 24 Des 2026 (tambah, hapus dan persetujuan pelanggan)**: `POST` dan `DELETE /api/pppoe/users` serta `GET`/`POST /api/pppoe/approvals` kini ada di Rust sebagai **sebagian** (belum: web push browser ke teknisi; pesan selamat datang WhatsApp dan e-mail diantrekan tetapi belum dikirim Rust); 96 lengkap, 17 sebagian, 457 belum dari 570 rute. **Diperbarui 24 Des 2026 (penjadwal)**: backend Rust punya penjadwal sendiri untuk job yang sudah diport (aktif bersama `RUST_CRON_ENABLED=true`); kalimat "belum ada penjadwal" di catatan berikut sudah tidak berlaku. Rute tidak berubah. **Diperbarui 24 Des 2026 (pekerja antrean)**: `POST /api/cron` kini juga menjalankan `external_task_processor` untuk secret PPP, ARP, hotspot, putus sesi dan `reload_radius` (mati kecuali `RUST_CRON_ENABLED=true` dan `RUST_ROUTER_ACCESS_ENABLED=true`; belum: `send_wa`, `send_email`, `sync_radius`; diuji hanya dengan router dan `radclient` tiruan). Belum ada penjadwal di server tanpa Node. Rute tetap sebagian, hitungan tidak berubah. **Diperbarui 24 Des 2026 (ubah pelanggan)**: `PUT /api/pppoe/users` dan `PUT /api/pppoe/users/:id` kini ada di Rust; tetap **sebagian** (antrean `external_task` ditulis, belum ada pekerjanya di Rust), jadi hitungan tidak berubah. **Diperbarui 24 Des 2026 (menu FreeRADIUS)**: `/api/freeradius/{config/list,config/read,config/save,logs,radtest,radcheck,auth-log}` kini ada di Rust (diuji dengan `radtest` dan `freeradius` tiruan); 96 lengkap, 16 sebagian, 458 belum dari 570 rute. **Diperbarui 24 Des 2026 (layanan FreeRADIUS)**: `/api/freeradius/{status,start,stop,restart,cleanup-stale}` kini ada di Rust (diuji dengan `systemctl` tiruan); 89 lengkap, 16 sebagian, 465 belum dari 570 rute. **Diperbarui 24 Des 2026 (ganti status pelanggan)**: `PUT /api/pppoe/users/status` kini ada di Rust sebagai **sebagian** (belum: e-mail isolir, web push browser; MikroTik dan CoA mati kecuali `RUST_ROUTER_ACCESS_ENABLED=true`; diuji hanya dengan router dan `radclient` tiruan); 84 lengkap, 16 sebagian, 470 belum dari 570 rute. **Diperbarui 24 Des 2026 (sync-radius pelanggan)**: `POST /api/pppoe/users/:id/sync-radius` kini ada di Rust; 84 lengkap, 15 sebagian, 471 belum dari 570 rute. **Diperbarui 24 Des 2026 (CoA)**: `GET`/`POST /api/radius/coa` kini ada di Rust (`POST` mati kecuali `RUST_ROUTER_ACCESS_ENABLED=true`; diuji hanya dengan `radclient` tiruan); 83 lengkap, 15 sebagian, 472 belum dari 570 rute. **Diperbarui 23 Des 2026 (hook FreeRADIUS)**: `/api/radius/{authorize,post-auth,accounting}` kini ada di Rust (diuji tanpa FreeRADIUS asli); `/api/radius/coa` belum. **Diperbarui 23 Des 2026 (pembersihan)**: `POST /api/cron` kini juga menjalankan lima job pembersihan; rute tetap sebagian, hitungan tidak berubah. **Diperbarui 23 Des 2026 (perpanjangan otomatis)**: `POST /api/cron` kini juga menjalankan `auto_renewal` (belum: web push browser; mati kecuali `RUST_CRON_ENABLED=true` dan `RUST_ROUTER_ACCESS_ENABLED=true`); rute tetap sebagian, hitungan tidak berubah. **Diperbarui 23 Des 2026 (pengingat tagihan)**: `POST /api/cron` kini juga menjalankan `invoice_reminder` lewat WhatsApp dan push (belum: e-mail, web push browser; mati kecuali `RUST_CRON_ENABLED=true`); rute tetap sebagian, hitungan tidak berubah. **Diperbarui 23 Des 2026 (buat tagihan)**: `POST /api/cron` kini juga menjalankan `invoice_generate` (belum: web push browser; mati kecuali `RUST_CRON_ENABLED=true`); rute tetap sebagian, hitungan tidak berubah. **Diperbarui 23 Des 2026 (tagihan basi)**: `POST /api/cron` kini juga menjalankan `invoice_auto_cancel`; rute tetap sebagian, hitungan tidak berubah. **Diperbarui 23 Des 2026 (status tagihan)**: `POST /api/cron` kini juga menjalankan `invoice_status_update`; rute tetap sebagian, hitungan tidak berubah. **Diperbarui 23 Des 2026 (auto stop)**: `POST /api/cron` kini juga menjalankan `auto_stop` (belum: e-mail "akun dihentikan"); rute tetap sebagian, hitungan tidak berubah. **Diperbarui 23 Des 2026 (isolir otomatis)**: `POST /api/cron` ada di Rust hanya untuk `pppoe_auto_isolir` (job lain dijawab 501; belum: e-mail isolir, web push browser; mati kecuali `RUST_CRON_ENABLED=true` dan `RUST_ROUTER_ACCESS_ENABLED=true`); 79 lengkap, 15 sebagian, 476 belum dari 570 rute. **Diperbarui 23 Des 2026 (akses router)**: `mark-paid` dan `promise` kolektor kini bisa membuka akses di MikroTik dan mengirim CoA (mati kecuali `RUST_ROUTER_ACCESS_ENABLED=true`; diuji hanya dengan router dan `radclient` tiruan). Keduanya tetap sebagian (belum: WhatsApp dan e-mail pada `mark-paid`, web push browser), jadi hitungan tidak berubah. **Diperbarui 23 Des 2026 (push FCM)**: Rust kini bisa mengirim push ke aplikasi HP (mati kecuali `RUST_PUSH_ENABLED=true`) di semua rute yang sudah memberi notifikasi, dan menyimpan `customer_app_notices` pada `mark-paid` dan `promise` (sebelumnya terlewat). `/api/customer/suspend-request` menjadi lengkap; web push browser belum ada, jadi `/api/customer/tickets` dan `/api/collector/ont-removals*` tetap sebagian; 79 lengkap, 14 sebagian, 477 belum dari 570 rute. **Diperbarui 22 Des 2026 (tiket, suspend, notifikasi pelanggan)**: `/api/customer/notifications` lengkap; `/api/customer/tickets` dan `/api/customer/suspend-request` **sebagian** (belum: push ke aplikasi admin dan browser teknisi). Tanggal tanpa zona kini dibaca sebagai waktu perusahaan, juga di janji bayar kolektor; 78 lengkap, 15 sebagian, 477 belum dari 570 rute. **Diperbarui 22 Des 2026 (dashboard pelanggan)**: `GET /api/customer/dashboard` kini ada di Rust dan menanyai MikroTik langsung (jawaban disimpan 20 detik di memori, tidak dibagi dengan Redis milik Node); diuji dengan router tiruan; 77 lengkap, 13 sebagian, 480 belum dari 570 rute. **Diperbarui 22 Des 2026 (rute baca pelanggan)**: `/api/customer/{profile,packages,invoices,payment-history,usage,app-notices,referral/rewards,auto-renewal,notifications/:id/read}` kini ada di Rust; 76 lengkap, 13 sebagian, 481 belum dari 570 rute. **Diperbarui 22 Des 2026 (login pelanggan)**: `/api/customer/login`, `/api/customer/auth/{login,bypass-login,send-otp,verify-otp,logout}` dan `/api/customer/me` kini ada di Rust. Satu beda disengaja: teks tanpa angka tidak lagi cocok dengan pelanggan yang nomor HP-nya kosong; 67 lengkap, 13 sebagian, 490 belum dari 570 rute. **Diperbarui 22 Des 2026 (token push semua aplikasi)**: `POST` dan `DELETE /api/{admin,agent,customer,technician}/push-token` kini ada di Rust (penyimpanan token; pengiriman FCM tetap belum); 60 lengkap, 13 sebagian, 497 belum dari 570 rute. **Diperbarui 22 Des 2026 (kirim tagihan lewat WhatsApp)**: `POST /api/collector/send-invoice` kini ada di Rust, bersama modul pengirim WhatsApp (14 jenis penyedia termasuk GoKaChat, urutan prioritas dan cadangan, riwayat). Pengiriman mati kecuali `RUST_WHATSAPP_ENABLED=true`; 56 lengkap, 13 sebagian, 501 belum dari 570 rute. **Diperbarui 22 Des 2026 (dashboard kolektor)**: `GET /api/collector/dashboard` kini ada di Rust; hari dan bulan memakai zona perusahaan (Node memakai zona proses server, sama bila keduanya Asia/Jakarta); 55 lengkap, 13 sebagian, 502 belum dari 570 rute. **Diperbarui 22 Des 2026 (token push kolektor)**: `POST` dan `DELETE /api/collector/push-token` kini ada di Rust (penyimpanan token; pengiriman FCM tetap belum ada di Rust); 54 lengkap, 13 sebagian, 503 belum dari 570 rute. **Diperbarui 22 Des 2026 (tugas cabut ONT kolektor)**: `GET`, `POST` (selalu 403, seperti Node) `/api/collector/ont-removals` dan `PATCH /api/collector/ont-removals/:id` kini ada di Rust sebagai **sebagian** (baris tugas, pembatalan otomatis tugas pelanggan yang sudah aktif lagi, notifikasi admin dan bel kolektor; belum: web push ke teknisi dan kolektor, FCM, push ke aplikasi admin); 53 lengkap, 13 sebagian, 504 belum dari 570 rute. `POST /api/collector/send-invoice` ditunda: seluruh isinya mengirim WhatsApp dan Rust belum punya modul pengirim WA. **Diperbarui 22 Des 2026 (janji bayar kolektor)**: `POST /api/collector/promise` kini ada di Rust sebagai **sebagian** (bagian database: baris janji, status pelanggan terisolir kembali aktif, baris RADIUS, notifikasi admin; belum: MikroTik buka akses dan putus sesi, CoA, push ke pelanggan dan admin); 53 lengkap, 11 sebagian, 506 belum dari 570 rute. **Diperbarui 21 Des 2026 (mark-paid kolektor)**: `POST /api/collector/mark-paid` kini ada di Rust sebagai **sebagian** (hanya bagian database: invoice, payment, bukti, buku besar, masa aktif, status, notifikasi admin, tugas cabut ONT, baris RADIUS; belum: MikroTik, CoA, WhatsApp, push, email); 53 lengkap, 10 sebagian, 507 belum dari 570 rute. **Diperbarui 21 Des 2026 (notifikasi kolektor)**: `POST` (tandai dibaca) dan `DELETE /api/collector/notifications` kini ada di Rust; 53 lengkap, 9 sebagian, 508 belum dari 570 rute (9,3% lengkap). Baris kode dan rute terpakai di tabel dihitung ulang dari CSV. **Diperbarui 21 Des 2026 (sore)**: tabel dihitung ulang setelah `isolir`, `proofs`, `setoran` dan `setoran/unassigned` (GET): 52 lengkap, 10 sebagian, 508 belum dari 570 rute (9,1% lengkap). **Diperbarui 21 Des 2026 (tabel CSV dihitung ulang dari `lib.rs`)**: 49 lengkap, 9 sebagian, 512 belum dari 570 rute (8,6% lengkap); angka di catatan sebelumnya ini menggantikan perkiraan lama. **Diperbarui 21 Des 2026 (siang)**: `GET /api/collector/users` (daftar pelanggan kolektor: wilayah tugas, tagihan, riwayat bayar, filter status/jatuh tempo, pesan WhatsApp dari templat admin) kini ada di Rust; sekitar 48 dari 570 rute. Pembaca tanggal `dueFrom`/`dueTo`/`date` meniru V8: bulan 1-12, hari 1-31, hari berlebih bergulir ke bulan berikutnya. **Diperbarui 21 Des 2026 (pagi)**: `GET /api/collector/history`, `GET /api/collector/my-settlements` (sudah digabung) dan `GET /api/collector/notifications` (hanya baca; menandai dibaca dan menghapus menunggu uji rute tulis) kini ada di Rust; sekitar 47 dari 570 rute (8,2%). **Diperbarui 20 Des 2026 (malam, PR rute baca kolektor)**: `GET /api/collector/list` dan `GET /api/collector/my-collections` kini ada di Rust. Hitungan terbaru: sekitar 44 dari 570 rute lengkap (7,7%); PR #24, #25, 2FA dan login portal sudah dihitung di angka ini, tabel CSV menyusul. **Sebelumnya (PR login portal)**: login, sesi dan logout kolektor dan teknisi (6 rute `/api/collector/auth/*` dan `/api/technician/auth/*`) kini ada di Rust, dengan token JWT dan cookie yang sama dengan Node; token agen dan pelanggan belum. **Sebelumnya (PR 2FA)**: `POST /api/admin/auth/verify-2fa` kini ada di Rust, dan `pre-login` untuk akun 2FA tidak lagi ditolak (menerbitkan token di `admin_two_factor_pending`); rute dari PR #24 dan #25 belum dihitung ke angka di bawah (sekitar 35 lengkap). **Sebelumnya (sore)** setelah PR #17, #18, #19 dan #23: 11 rute bertambah lengkap (status di CSV diubah menurut rute yang kini ada di `lib.rs`; angka lain tidak dihitung ulang dari kode Node). Data per rute: [`data/36-cakupan/rute-node.csv`](data/36-cakupan/rute-node.csv) (path, metode, jumlah baris, klien pemakai, status Rust).

## Jawaban singkat
**Belum.** Rust melayani sekitar 5,4% rute Node dan jauh di bawah itu dari sisi kode. Masih banyak kode Node yang tidak ada di Rust sama sekali. Untuk panel yang hidup tanpa Node di backend, hampir semua halaman akan 404.

## Angka
| Ukuran | Nilai |
|---|---|
| Rute API Node (`route.ts`) | 570 (855 pasangan metode) |
| Status Rust: lengkap / sebagian / belum | **79 / 14 / 477** |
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
