| baris | sisi | ulangan | p50 ms median (min-maks, rentang %) | p95 ms median (min-maks, rentang %) | p99 ms median (min-maks, rentang %) | rps median | byte/jawaban | galat+non2xx | CPU penggerak maks % | CPU VM idle sebelum maks % | koneksi DB maks |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 60 | node-cache | 5 | 8.5 (7.5-10.9, 40.2%) | 12.4 (10.9-19.3, 68.0%) | 16.3 (14.1-27.1, 80.1%) | 458.0 | 13493 | 0 | 14.6 | 15 | 11 |
| 60 | node-nocache | 5 | 11.6 (11.3-14.1, 24.0%) | 17.1 (16.3-23.8, 44.2%) | 22.3 (20.8-31.9, 50.1%) | 330.9 | 13493 | 0 | 11.2 | 15 | 11 |
| 60 | rust | 5 | 4.2 (4.0-5.0, 26.0%) | 7.6 (6.6-13.0, 84.5%) | 10.2 (8.6-17.6, 88.8%) | 874.4 | 13493 | 0 | 19.5 | 35 | 10 |
| 5000 | node-cache | 5 | 71.6 (67.4-75.8, 11.7%) | 111.1 (98.1-117.9, 17.8%) | 139.6 (116.3-148.3, 22.9%) | 53.9 | 1023981 | 0 | 5.5 | 27 | 12 |
| 5000 | node-nocache | 5 | 325.9 (307.1-330.4, 7.1%) | 499.4 (480.7-529.9, 9.8%) | 595.4 (518.3-614.7, 16.2%) | 12.1 | 1023981 | 0 | 1.9 | 43 | 12 |
| 5000 | rust | 5 | 180.3 (176.8-199.6, 12.6%) | 312.4 (288.1-354.3, 21.2%) | 377.2 (345.1-441.3, 25.5%) | 20.1 | 1023981 | 0 | 2.6 | 15 | 10 |
| 50000 | node-cache | 2 | 752.2 (686.5-817.9, 17.5%) | 986.8 (852.0-1121.6, 27.3%) | 2772.3 (1243.9-4300.7, 110.3%) | 5.0 | 10328864 | 0 | 3.0 | 80 | 12 |
| 50000 | node-nocache | 2 | 6389.8 (6069.9-6709.8, 10.0%) | 8918.3 (8887.2-8949.4, 0.7%) | 9481.4 (8951.8-10011.0, 11.2%) | 0.6 | 10328864 | 0 | 0.7 | 80 | 12 |
| 50000 | rust | 1 | 3625.2 (3625.2-3625.2, 0.0%) | 6451.0 (6451.0-6451.0, 0.0%) | 7962.4 (7962.4-7962.4, 0.0%) | 1.1 | 10328864 | 0 | 1.2 | 99 | 10 |

Gerbang validitas (rentang <= 15% untuk p50/p95/p99 per sisi, tanpa galat, >= 3 ulangan, CPU penggerak <= 60%, VM idle <= 15% sebelum uji, badan jawaban identik):
- 60 baris: TIDAK VALID. node-cache: rentang p50 40.2% > 15%; node-cache: rentang p95 68.0% > 15%; node-cache: rentang p99 80.1% > 15%; node-nocache: rentang p50 24.0% > 15%; node-nocache: rentang p95 44.2% > 15%; node-nocache: rentang p99 50.1% > 15%; rust: rentang p50 26.0% > 15%; rust: rentang p95 84.5% > 15%; rust: rentang p99 88.8% > 15%; rust: VM tidak idle sebelum uji (> 15%)
- 5000 baris: TIDAK VALID. node-cache: rentang p95 17.8% > 15%; node-cache: rentang p99 22.9% > 15%; node-cache: VM tidak idle sebelum uji (> 15%); node-nocache: rentang p99 16.2% > 15%; node-nocache: VM tidak idle sebelum uji (> 15%); rust: rentang p95 21.2% > 15%; rust: rentang p99 25.5% > 15%; data tidak identik antar sisi (sidik jari badan: 48cc078211546612, 2be08a1103bc0776)
- 50000 baris: TIDAK VALID. node-cache: hanya 2 ulangan (< 3); node-cache: rentang p50 17.5% > 15%; node-cache: rentang p95 27.3% > 15%; node-cache: rentang p99 110.3% > 15%; node-cache: VM tidak idle sebelum uji (> 15%); node-nocache: hanya 2 ulangan (< 3); node-nocache: VM tidak idle sebelum uji (> 15%); rust: hanya 1 ulangan (< 3); rust: VM tidak idle sebelum uji (> 15%); data tidak identik antar sisi (sidik jari badan: c17e3e1293732b41, 40b9917f05bd8fd5)

Bila sebuah ukuran "TIDAK VALID", angka p50/p95/p99 di atas tidak boleh dipakai untuk klaim peningkatan atau penurunan performa.
