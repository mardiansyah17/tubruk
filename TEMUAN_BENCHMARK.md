# Temuan: penyebab angka buruk Tubruk di benchmark

Penyelidikan atas tiga temuan di `BENCHMARK.md`, dilakukan 2026-12-14 dengan build rilis yang sama
(`dist/Tubruk.app`, Apple M1, macOS 27.0.1). Dokumen ini hanya berisi diagnosis dan arah
perbaikan; belum ada kode yang diubah.

Ringkasan:

| # | Masalah | Penyebab | Bukti |
|---|---|---|---|
| 1 | CPU inti saat diam 5,4% | Kedipan cursor: ±9 render ulang seluruh jendela per detik | Cursor dibuat diam: 5,8% → 0,16% |
| 2 | Server TypeScript 494 MB (VS Code 337 MB) | Node bawaan Tubruk tanpa *pointer compression*, ditambah proses perantara | Ketiga proses tsserver 30–50% lebih besar untuk kerja yang sama |
| 3 | Tailwind + ESLint ±320 MB | Server tambahan langsung dijalankan saat file TS dibuka | Sesuai desain; VS Code bersih memang tidak menjalankannya |

---

## 1. CPU saat diam: kedipan cursor

### Percobaan ablation

Setiap konfigurasi dijalankan dengan HOME sementara, ditunggu dulu agar startup selesai, lalu
waktu CPU proses utama diukur selama 30 detik. Context switch diambil dari `top`.

Folder kecil (satu file `.txt`, tanpa language server):

| Setting | CPU | Context switch/dtk |
|---|---:|---:|
| bawaan | 3,53% | 265 |
| `editor.cursorBlinking: "solid"` | **0,10%** | 19 |
| `tubruk.pets.enabled: false` + `tubruk.media.enabled: false` | 3,53% | 264 |
| ketiganya dimatikan | 0,16% | 23 |

Skenario benchmark (`qorra`, `CommandPalette.tsx`, TS server aktif):

| Setting | CPU proses utama | Context switch/dtk |
|---|---:|---:|
| bawaan | 5,80% | 267 |
| `editor.cursorBlinking: "solid"` | **0,16%** | 23 |

Kesimpulan: hampir seluruh CPU diam (~97%) berasal dari kedipan cursor. Pet dan Now Playing di
macOS tidak berpengaruh, karena `overlay`/`media` di luar Windows masih stub dan timer-nya murah.

### Mengapa kedipan semahal itu

**a. Terlalu sering membangunkan render.** Lihat `anim::caret_blink` (`crates/ui/src/anim.rs`).
Satu siklus berlangsung 1.120 ms dan terdiri dari menyala 500 ms, pudar 160 ms dalam 4 langkah,
padam 300 ms, lalu muncul lagi 160 ms dalam 4 langkah. Setiap langkah menjadwalkan render
(`EditorView::schedule_blink`), sehingga ada 10 bangun per siklus, atau ±9 render/dtk.

Gaya bawaan `blink` membulatkan opasitas ke 0 atau 1
(`if alpha >= 0.5 { 1. } else { 0. }` di `EditorElement::paint`). Artinya, dari 10 render per
siklus hanya 2 yang benar-benar mengubah gambar; 8 sisanya terbuang.

**b. Setiap render membangun ulang seluruh jendela.** Kedipan me-notify `EditorView::pulse`.
GPUI ikut menandai semua leluhurnya kotor, sehingga cache `EditorView` (`Workspace::embed`)
gugur dan root `Workspace` dirender ulang (title bar, activity bar, tab, status bar, dan
seterusnya).

Hasil `sample` 5 detik pada proses utama dalam skenario benchmark:

- `Window::draw`: 87 sampel (±1,7% CPU main thread).
- `EditorElement::prepaint`: 41 sampel, hampir separuh `draw`. Semua span baris yang terlihat
  dihitung ulang tiap frame:
  - `EditorView::token` ±13 sampel: lookup `HashMap<&str, _>` dengan SipHash per span.
  - `Rope::line` ±12 sampel.
  - `DisplayLine::with_inlays` dan `LineShape::new`.
- Paint div `Workspace`: ±24 sampel.
- `Workspace::render` sendiri: hanya 3 sampel, jadi murah.

Sisa CPU di luar `draw` (5,8% − 1,7%) adalah ongkos per frame di thread lain. GPUI
membangunkan `CADisplayLink` (`gpui_apple/src/display_link.rs`), yang baru berhenti setelah satu
detak tanpa frame. Jadi tiap langkah kedipan menghasilkan ±2 callback, ditambah submit Metal,
FramePacing CoreAnimation, dan timer executor. Ini terlihat dari 267 vs 23 context switch/dtk.

Perkiraan ongkos: ±6,5 ms CPU per langkah kedipan × ±9/dtk.

### Arah perbaikan (urut dampak/usaha)

1. **Gaya `blink` cukup bangun saat nyala/padam berganti** (2× per siklus, bukan 10×).
   `caret_blink` perlu mode tanpa langkah pudar untuk `blink`.
   - Perkiraan: render turun ±5×, CPU diam ±1%.
   - Perubahannya kecil, dan test di `anim.rs` mudah ditambah.
2. **Kurangi langkah pudar untuk `smooth`/`phase`/`expand`**, atau pertimbangkan apakah 4 langkah
   memang perlu. Ini hanya berlaku kalau user memilih gaya itu.
3. **Pertimbangkan berhenti berkedip setelah lama diam** (mis. 10–30 dtk tanpa input, cursor
   tetap menyala). CPU diam bisa turun ke ±0,1%. Ini keputusan UX, karena VS Code tidak
   melakukannya; perlu persetujuan pemilik.
4. **Murahkan `EditorElement::prepaint` untuk frame yang hanya mengubah cursor.** Hasil
   per baris terlihat (span warna, shape) di-cache dengan kunci (versi dokumen, baris, lebar,
   tema), dan dibuang saat salah satunya berubah. `EditorView::token` sebaiknya memakai scope
   yang sudah di-intern/ID atau hasher cepat (FxHash), bukan SipHash atas string scope.
   Ini berguna juga saat mengetik dan menggulir.
5. (Lebih besar) Kurangi apa yang ikut dirender ulang saat view kecil di-notify, mis. memecah
   title bar/status bar/activity bar jadi view cached sendiri. Dampak untuk kedipan kecil
   (`Workspace::render` hanya 3/87 sampel), jadi ini bukan prioritas.

Cara ukur ulang setelah perbaikan: jalankan percobaan ablation yang sama (bawaan vs `solid`).
Target: selisih keduanya < 0,5%.

---

## 2. Server TypeScript lebih boros

### Perbandingan per proses

Proyek dan file sama, TypeScript sama (6.0.3, versi bawaan Tubruk maupun VS Code), diukur setelah
±40 dtk.

| Proses | Tubruk (footprint) | VS Code (footprint) |
|---|---:|---:|
| `typescript-language-server` (perantara LSP ↔ tsserver) | 26 MB | — |
| tsserver sintaks (`--serverMode partialSemantic`) | 124 MB | 83 MB |
| tsserver semantik | 293 MB | 218 MB |
| `typingsInstaller.js` | 50 MB | 35 MB |
| **Total** | **493 MB** | **336 MB** |

(RSS perantara memang ±66 MB, tapi footprint-nya hanya 26 MB, jadi bukan ~60 MB seperti dugaan
di `BENCHMARK.md`.)

### Penyebab utama: runtime Node tanpa pointer compression

```
Tubruk  : node v26.15.0                      v8_enable_pointer_compression = 0
VS Code : Code Helper (Plugin), Node v24.22.1 v8_enable_pointer_compression = 1 (Electron 43.8.9)
```

VS Code menjalankan tsserver di Node milik Electron, yang dibangun dengan pointer compression
(pointer heap V8 32-bit). Tubruk memakai Node resmi (`node/` di bundle), yang tanpa fitur itu.
Selisihnya konsisten 30–50% di ketiga proses, termasuk `typingsInstaller` yang hampir tidak
bekerja. Jadi selisih ini datang dari runtime, bukan karena Tubruk meminta kerja lebih banyak.

### Arah perbaikan

1. **Jalankan server npm dengan Node yang punya pointer compression.** Paling besar dampaknya
   (perkiraan −130 MB di proyek ini, dan juga berlaku untuk server npm lain).
   - Node resmi tidak merilis build ini untuk macOS/Windows; perlu build sendiri
     (`./configure --experimental-enable-pointer-compression`) atau sumber build pihak lain.
   - Batasannya: heap per isolate maksimal 4 GB. VS Code hidup dengan batas yang sama
     (`--max-old-space-size=3072`).
   - Perlu cek kompatibilitas addon native (Tailwind/ESLint memakai modul JS murni, seharusnya
     aman).
2. **Hilangkan proses perantara** (−26 MB, startup sedikit lebih cepat). Ada dua jalan:
   - Bicara ke tsserver langsung (protokol tsserver, seperti VS Code). Ini kerja besar.
   - Pakai LSP native TypeScript 7 begitu siap. Komentar `ponytail:` di
     `crates/lsp/src/install.rs` sudah menyebut ini sebagai jalan upgrade.
3. **Waktu CPU startup tsserver lebih lama** (8,3 vs 6,6 dtk). Dugaan: tidak ada code cache
   untuk `tsserver.js` (±9 MB JS), dan Node 26 tanpa pointer compression. Bisa dicoba
   `NODE_COMPILE_CACHE=<config>/node-cache` di environment server npm (Node ≥ 22.1).
   **Belum diukur.**

### Catatan: "CPU server saat diam 1,8%" sebagian besar artefak waktu ukur

Pengukuran CPU per server di Tubruk:

| Proses | dtk ke-30 s.d. 60 | dtk ke-60 s.d. 120 |
|---|---:|---:|
| tsserver semantik | 2,10% | 0,15% |
| tsserver sintaks | 0,80% | 0,00% |
| Tailwind | 0,30% | 0,25% |
| ESLint, perantara, typingsInstaller | 0,2–0,3% | ±0% |

Jadi fase "diam" benchmark (dtk 25–85) masih menangkap tsserver yang belum selesai menganalisis
proyek. Yang benar-benar terus memakai CPU hanya Tailwind (±0,25%; dugaan: watcher/polling
miliknya, belum diselidiki).

Dugaan yang perlu dicek: apakah Tubruk mengirim lebih banyak request awal daripada VS Code
(semantic tokens, inlay hint `editor.inlayHints.enabled: "on"`, code lens `editor.codeLens: true`),
sehingga tsserver lebih lama sibuk. Cara cek: trace LSP di panel Output, bandingkan dengan log
tsserver VS Code (`typescript.tsserver.log`).

Saran untuk skrip benchmark: perpanjang `--settle` (mis. 60 dtk) supaya fase diam benar-benar diam.

---

## 3. Tailwind dan ESLint dijalankan otomatis

Dengan folder proyek terbuka, keduanya langsung jalan saat `.tsx` dibuka:

- `tailwindcss` (`ADDITIONAL` di `crates/settings/src/lib.rs`):
  - Aktif karena `package.json` memakai `tailwindcss`.
  - Didaftarkan untuk `ts`/`tsx` juga, karena class Tailwind ada di JSX.
  - Footprint 283 MB, waktu CPU startup ±3,5 dtk.
- `eslint`: aktif karena ada `eslint.config.mjs`. Footprint 37 MB, murah.

Tailwind diambil dari `PATH` (`/usr/local/bin/tailwindcss-language-server`, shebang
`#!/usr/bin/env node`, sehingga berjalan di Node sistem v24). Penyebabnya, `start_server`
(`crates/ui/src/workspace/language.rs`) sengaja memilih program di PATH lebih dulu daripada versi
unduhan. Ini sesuai desain ("pilihan user"), tapi artinya Tailwind tidak ikut perbaikan Node
bawaan di temuan 2.

Ini bukan bug: VS Code dengan ekstensi Tailwind juga menyalakan server-nya begitu workspace memakai
Tailwind. Di benchmark, VS Code bersih memang tidak punya ekstensi itu, jadi perbandingannya tidak
setara. Opsinya:

1. **Tunda start server tambahan** sampai server utama selesai startup, atau beberapa detik
   setelah file dibuka. Memori akhirnya sama, tapi startup tidak berebut CPU dengan tsserver.
2. **Start saat dibutuhkan:** Tailwind baru dijalankan saat file CSS dibuka, atau saat completion/
   hover pertama di dalam atribut `className`/`class`.
   - Ongkosnya: warna class dan diagnostik Tailwind baru muncul setelah itu.
   - Ini keputusan UX, perlu persetujuan pemilik.
3. Untuk benchmark: catat angka "inti + TS" sebagai pembanding utama (sudah dilakukan), atau
   tambahkan ekstensi Tailwind + ESLint ke profil VS Code untuk varian "setara fitur".

---

## Catatan metode

- **Ablation** memakai HOME sementara dengan `settings.json` berisi satu setting yang diubah.
  Biner yang dipakai `dist/Tubruk.app`, jendela dalam keadaan aktif. Kedipan hanya berjalan saat
  jendela aktif dan editor fokus.
- **Peluncuran:** Tubruk harus diberi argumen **folder + file**, seperti skrip benchmark. Kalau
  hanya file, root server jatuh ke folder file itu (`server_root`), sehingga syarat aktivasi
  Tailwind/ESLint tidak terpenuhi.
- **Pembanding VS Code** memakai profil bersih (`--user-data-dir`/`--extensions-dir` baru) dan
  setting yang sama dengan skrip. Path `--user-data-dir` harus pendek: socket IPC VS Code
  dibatasi 103 karakter.
- **Profil CPU** diambil dengan `sample <pid> 5`. Footprint diambil dengan `footprint -p ...` untuk
  semua pid sekaligus.
