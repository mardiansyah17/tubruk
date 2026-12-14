# Benchmark resource: Tubruk vs VS Code

Diukur 2026-12-14 dengan `scripts/bench_vs_vscode.py`.

## Lingkungan

| | |
|---|---|
| Mesin | Apple M1, RAM 8 GB, macOS 27.0.1 |
| Tubruk | 0.1.0, build rilis (`dist/Tubruk.app`) |
| VS Code | 1.147.0 |
| Proyek uji | Next.js + TypeScript + Tailwind (±290 paket di `node_modules`) |
| File yang dibuka | `app/_components/CommandPalette.tsx` |

## Metode

- **Profil bersih untuk keduanya.**
  - VS Code: `--user-data-dir` dan `--extensions-dir` baru, jadi hanya ekstensi bawaan yang aktif.
  - Tubruk: `HOME` sementara. Hanya folder `servers/` yang ditautkan, supaya language server tidak diunduh di tengah pengukuran.
- **Setting yang sama**: minimap mati, telemetry mati, update otomatis mati.
- **Fitur AI VS Code dimatikan** (`chat.disableAIFeatures`). Tubruk tidak menjalankan agen apa pun sampai tab Claude/Codex dibuka. Tanpa setting ini, VS Code menjalankan proses Copilot sendiri.
- **Folder dan file sama.** Kedua editor dijalankan bergantian, tidak bersamaan, dan urutannya dibalik tiap putaran supaya cache disk dan suhu mesin tidak menguntungkan salah satu. Hasil = median dari 3 putaran.
- **Fase pengukuran**: 25 detik startup, lalu 60 detik diam.
- **Seluruh pohon proses dihitung**:
  - VS Code: main, renderer, GPU, utility, extension host, dan language server.
  - Tubruk: proses utama, language server, dan pekerja.
- **Proses dikelompokkan per peran**: inti editor (`core:*`) dan language server (`server:*`).
- **Memori** = phys_footprint, angka yang sama dengan kolom "Memory" di Activity Monitor. Nilainya diambil lewat `footprint` sekali untuk semua pid, jadi halaman memori yang dipakai bersama tidak dihitung dua kali.
- **CPU** = waktu CPU kumulatif (user + sys) per fase, diambil dari `ps`.

**Perbedaan language server.** Tubruk otomatis menjalankan server Tailwind dan ESLint di proyek ini, sedangkan VS Code bersih tidak punya keduanya. Karena itu angka yang paling fair untuk dibandingkan adalah **inti + server TypeScript**, karena server TypeScript dijalankan oleh kedua editor.

## Hasil (median 3 putaran)

| Metrik | Tubruk | VS Code | Selisih |
|---|---:|---:|---|
| Memori inti editor | **78 MB** | 723 MB | ~9× lebih hemat |
| Memori inti + server TypeScript | **567 MB** | 1.066 MB | ~1,9× lebih hemat |
| Memori semua proses | 886 MB | 1.085 MB | Tubruk juga menjalankan Tailwind + ESLint |
| RSS semua proses | 712 MB | 1.621 MB | |
| Waktu CPU inti selama startup | **2,3 dtk** | 17,5 dtk | ~7,5× lebih sedikit |
| Waktu CPU server selama startup | 11,6 dtk | 6,8 dtk | server Tubruk lebih berat |
| CPU inti saat diam | 5,4% | 5,1% | hampir sama |
| CPU server saat diam | 1,8% | 0% | |
| Jumlah proses | 7 | 11 | |

Nilai per putaran untuk memori inti, inti + TS, total, CPU inti saat diam, dan waktu CPU inti startup:

- Tubruk: (90, 567, 883 MB, 5,4%, 1,9 dtk), (78, 567, 886 MB, 4,1%, 2,3 dtk), (78, 579, 891 MB, 6,3%, 2,3 dtk)
- VS Code: (723, 1066, 1085 MB, 5,1%, 17,5 dtk), (787, 1090, 1148 MB, 5,3%, 16,8 dtk), (712, 1049, 1067 MB, 5,0%, 18,0 dtk)

### Rincian per peran (putaran terakhir)

| Peran | Tubruk: proses / MB / CPU dtk | VS Code: proses / MB / CPU dtk |
|---|---|---|
| main | 1 / 85 / 6,1 | 1 / 69 / 2,7 |
| renderer | n/a | 1 / 315 / 10,7 |
| GPU | n/a (di proses utama) | 1 / 152 / 2,3 |
| utility + extension host | n/a | 4 / 178 / 5,4 |
| server TypeScript | 4 / 494 / 8,3 | 3 / 337 / 6,6 |
| server Tailwind | 1 / 283 / 3,5 | n/a |
| server ESLint | 1 / 37 / 0,7 | n/a |
| server JSON | n/a | 1 / 18 / 0,2 |

## Temuan

1. **CPU inti saat diam 5,4% terlalu tinggi** untuk editor native yang tidak sedang dipakai; seharusnya mendekati 0–1%. Kemungkinan ada yang menggambar ulang terus, misalnya kedipan cursor yang membangun ulang seluruh jendela, animasi, atau polling. Ini prioritas untuk diselidiki.
2. **Server TypeScript Tubruk lebih boros**: 494 MB di 4 proses, sedangkan VS Code 337 MB di 3 proses. Sebagian karena `typescript-language-server` menambah satu proses Node perantara (~60 MB), dan waktu CPU startup-nya juga lebih lama.
3. **Tailwind dan ESLint dijalankan otomatis** dan memakan sekitar 320 MB. Server Tailwind dijalankan dari `PATH` (`/usr/local/bin`), bukan dari Node bawaan Tubruk. Server tambahan seperti ini bisa dinyalakan belakangan, misalnya baru saat file CSS dibuka atau saat dibutuhkan.

## Batasan

- **Belum diukur**: pemakaian saat mengetik atau menggulir, file besar, dan waktu sampai jendela tampil (butuh izin Accessibility atau otomasi input).
- **Satu proyek saja**: hanya proyek TypeScript kecil. Proyek besar atau bahasa lain bisa memberi hasil berbeda.
- **Ada Tubruk lain yang berjalan**: satu jendela Tubruk lain tetap terbuka selama pengukuran. Prosesnya tidak ikut dihitung, tapi tetap sedikit memakai CPU mesin.

## Mengulang

```sh
cargo build --release && ./release.sh   # dist/Tubruk.app
python3 scripts/bench_vs_vscode.py --folder <folder-proyek> --file <file-relatif> --runs 3 --out hasil.json
```

Opsi: `--settle` (detik startup, default 25), `--idle` (detik diam, default 60), `--apps tubruk,vscode`.
