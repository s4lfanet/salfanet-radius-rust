# 33. Penyebab badan `GET /api/pppoe/areas` berbeda pada 5.000 dan 50.000 baris (21 Des 2026)

Temuan dari doc 31 (c): pada 60 baris badan Node dan Rust identik, pada 5.000 dan 50.000 baris tidak (ukuran sama, sidik jari beda). Dugaan itu menjadi pemblokir cutover, jadi diuji satu per satu. **Kesimpulan: penyebabnya data uji, bukan kode Rust. Tidak ada perubahan kode Rust.**

## Hasil

| Uji | Hasil |
|---|---|
| **Satu database yang sama** untuk Node dan Rust, 60 baris | byte demi byte identik (13.493 byte) |
| idem, **5.000 baris** | byte demi byte identik (1.023.981 byte) |
| idem, **50.000 baris** | byte demi byte identik (10.328.864 byte) |
| Node dari cache Redis vs Node tanpa cache (60, 5.000, 50.000) | byte demi byte identik |
| **Dua database** yang diisi terpisah (meniru uji lama), 5.000 baris | **berbeda**; perbedaan pertama di offset 529 |

Data mentah dan keluaran skrip: `docs/rust-migration/data/body/`. Skrip: `backend/tests/cutover/4d-body.sh` dan `4d-body-diff.mjs` (VM dev, Node tanpa cache pada Redis tertutup, Node dengan Redis uji sendiri di 6391, Rust biner 0.1.1; berhenti bila memori tersedia < 1 GB).

## Perbedaan pertama pada uji dua database

Baris dummy dibuat dengan `NOW(3)` pada tiap database, sehingga `createdAt` dan `updatedAt` berbeda beberapa milidetik sampai beberapa detik antar-database:

```
createdAt dummy pertama: node-db=2026-12-20 07:50:48.204  rust-db=2026-12-20 07:50:49.946
baris pertama berbeda: indeks 2
  kunci createdAt: node="2026-12-20T07:50:48.204Z" rust="2026-12-20T07:50:49.946Z"
  kunci updatedAt: node="2026-12-20T07:50:48.204Z" rust="2026-12-20T07:50:49.946Z"
baris yang berbeda pada indeks yang sama: 4940 dari 5000   (4.940 = baris dummy; 60 baris asli identik)
urutan id sama: true      urutan kunci per baris sama; jumlah baris sama (5000)
```

Tidak ada selisih lain: nama, deskripsi, `isActive`, `_count`, `userCount`, urutan baris, dan urutan kunci sama.

## Hipotesis

| | Hipotesis | Putusan |
|---|---|---|
| i | `createdAt`/`updatedAt`/`id` dummy tidak identik antar-database | **Terbukti.** Hanya `createdAt` dan `updatedAt` yang berbeda (id sama). |
| ii | Serialisasi tanggal, boolean, atau NULL berbeda pada jumlah baris besar | **Ditolak.** Pada database yang sama format dan nilainya identik di 5.000 dan 50.000 baris. |
| iii | Urutan baris | **Ditolak.** `urutan id sama: true`; `ORDER BY name ASC` di kedua sisi. |
| iv | Pemotongan pada batas baris/ukuran respons | **Ditolak.** 5.000 baris di kedua sisi, ukuran sama, dan identik penuh pada 50.000 baris (10,3 MB). |
| v | Node menyajikan cache Redis yang basi | **Ditolak.** Node dari cache identik dengan Node tanpa cache pada semua ukuran. |

## Akibat

- `4d-dbcost.sh` (doc 31) mengisi dua database terpisah dengan `NOW(3)`; itulah sumber "data tidak identik" di tabel gerbang validitas doc 31. Sekarang `createdAt` dan `updatedAt` dummy bernilai tetap (`2026-01-01 00:00:00.000`), sama di semua database.
- Putusan doc 31 (c) tetap "tidak valid" untuk performa (rentang ulangan dan VM tidak idle); yang gugur hanya dugaan bahwa Rust menjawab badan berbeda. Seri performa belum diulang.
- Tidak terbukti: badan identik pada data produksi (hanya data uji dan dummy), `createdAt` dengan tipe waktu/zona lain, kolom `description` NULL (dummy selalu terisi; 60 baris asli diuji identik).
