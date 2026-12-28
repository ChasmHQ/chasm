# Rencana perbaikan tampilan debugger

**Status:** D0–D3 selesai; D6 selesai; D4, D5 dan D7–D10 dicatat, belum dikerjakan. **Baseline:** `UI` di `3d1ffd3`. **Asal:** masukan penguji (27–28 Desember 2026), lalu dicoba ulang di aplikasi headless dengan fixture `examples/debugger` dan `SimpleVault`.

## Tujuan dan kriteria lulus

| Urutan | Tujuan | Bukti untuk menyatakan selesai |
|---|---|---|
| D0 | Satu tombol selalu membuka tampilan yang sama. | Dari halaman mana pun, dan dengan panel apa pun yang disembunyikan, *Foundry test or capture* menampilkan test debugger. Macro library tidak pernah tampil di halaman Debugger. |
| D1 | Konsol mengenal nama fungsi dan tidak pernah diam. | `b depo` dan `b Vault.depo` lalu Tab menjadi `b Vault.deposit` di kedua debugger, dan breakpoint-nya berhenti di fungsi itu. Tab yang tidak menemukan apa pun memberi alasan. |
| D2 | Yang bisa diklik selalu berefek. | Setiap baris menu Panels dan View mengubah tampilan, atau dimatikan. |
| D3 | Test debugger bisa dipakai tanpa panduan. | Pengguna baru bisa memilih tes, menjalankannya dan menutupnya tanpa membuka menu Panels. |

## Temuan

| No. | Temuan | Penyebab |
|---|---|---|
| 1 | Test debugger menampilkan Macro library setelah panel Code disembunyikan atau *Reset layout* ditekan. Klik ulang di sidebar tidak berefek. Akibat Hide tetap ada setelah aplikasi dibuka ulang. | Baris sidebar hanya mengisi `debugger-mode`. `focus_current()` di `panels.rs` tidak membuka lagi `DebugCode` yang tersembunyi, jadi zona tengah memakai dokumen terakhir. |
| 2 | *Test debugger layout* menyembunyikan sidebar di semua halaman. *View > Show sidebar* tidak mengembalikannya. | `reset()` menyembunyikan `Navigation`, sedangkan *Show sidebar* hanya mengubah `sidebar_collapsed`. |
| 3 | Menu layout tidak mengganti mode debugger, jadi panel kedua debugger bisa tercampur dan tombol Start tidak ada. | `preset()` tidak mengubah `debugger-mode`. |
| 4 | Saat tes pertama kali berhenti di baris 21, kode yang tampil baris 1–17. Setelah *Next line*, tampilannya benar. | Belum dipastikan. Mulai dari `follow-pc()` di `debugger.slint`. |
| 5 | Tab setelah `b` tidak menawarkan nama fungsi, di kedua debugger. | `console.rs` hanya menawarkan baris dan PC; `trace_console.rs` menawarkan `op`, `entry`, `if`, PC dan baris. |
| 6 | Step debugger menolak `b Vault.deposit` dan `b deposit` dengan `Usage: b <line>`. Test debugger menerima keduanya saat tes sedang berhenti. | Step debugger belum punya breakpoint per fungsi. |
| 7 | Tab diam kalau tidak ada yang cocok atau tes belum dimulai. | `List::key` tidak mengembalikan pesan. |
| 8 | `info b` ditolak di test debugger, tetapi diterima di step debugger. | `info()` di `console.rs` hanya mengenal `breakpoints`. |
| 9 | *Panels > Storage* dan *Response* bisa diklik tanpa efek saat tidak ada kontrak terbuka. | Baris menu tidak memeriksa apakah panelnya bisa tampil. |
| 10 | Form tes ada di tab Session yang tidak langsung tampil, Start awalnya menjalankan contoh bawaan, Stop tidak menutup panel, dan nama tab terpotong di jendela 1360 px. | Tata letak. |
| 11 | `F7`, `F8` dan `F10` punya arti berbeda di kedua debugger. Di step debugger, tombol maju dan mundur memakai nama yang sama. | Test debugger mengikuti shortcut TUI terminal. |

## Pekerjaan, berurutan

### D0: Tampilan yang konsisten (temuan 1–4)

- Pindahkan pergantian mode debugger dari Slint ke satu fungsi di Rust yang mengisi mode dan membuka panel yang dibutuhkan. Sidebar, menu layout, palette, *Debug steps* dan control API memakai fungsi yang sama.
- Halaman Debugger hanya menampilkan panel debugger. Dokumen terakhir (Macros, Contracts dan lainnya) tidak dipakai sebagai pengganti.
- Panel yang disembunyikan pengguna tetap tersembunyi, kecuali Code: tanpa Code, test debugger tidak bisa dipakai.
- *Test debugger layout* tidak lagi menyembunyikan sidebar. *Show sidebar* memperlihatkan sidebar, apa pun yang menyembunyikannya, dan tanda centangnya sesuai dengan layar.
- Workspace yang sudah menyimpan layout rusak harus pulih saat dibuka, tanpa *Reset layout*.
- Temuan 4: cari penyebabnya dulu, lalu tulis tes yang gagal sebelum diperbaiki.

### D1: Konsol (temuan 5–8)

- **Nama fungsi untuk Tab.** Cocokkan `depo` maupun `Vault.depo`, dan isi dengan nama lengkap `Kontrak.fungsi`. Kalau nama fungsi ada di beberapa kontrak, tampilkan semuanya. Fungsi internal ikut ditawarkan. Baris kode tetap ada di daftar, setelah fungsi.
- **Sumber nama.** Test debugger memakai daftar fungsi milik sesi di worker, karena itu juga yang dipakai untuk memasang breakpoint. `list_functions` yang ada sekarang hanya memuat fungsi ABI, jadi tidak cukup. Penambahan field di protokol worker harus kompatibel dengan klien lama.
- **Breakpoint per fungsi di step debugger.** `b Vault.deposit` dan `b deposit` berhenti setiap kali fungsi itu dimasuki, maju dan mundur. Nama ganda ditolak dengan daftar pilihannya, seperti di test debugger. `d`, `info b` dan daftar breakpoint ikut mendukungnya.
- **Pesan.** Tab tanpa hasil menampilkan satu baris singkat: tidak ada yang cocok, atau mulai tesnya dulu. Pesan ini tidak masuk transkrip atau riwayat perintah.
- `info b` diterima di kedua konsol.

### D2: Menu yang tidak berefek (temuan 9)

- Matikan *Storage* dan *Response* kalau tidak ada kontrak terbuka, dengan alasannya.
- Periksa semua baris Panels dan View di setiap halaman lewat tes klik: klik baris yang aktif harus mengubah layar, kecuali panelnya memang sudah tampil.

### D3: Tampilan baru test debugger (temuan 10–11)

- **Sebelum mulai:** satu form berisi file tes (dipilih dari daftar), nama tes, persetujuan menjalankan kode, dan opsi tambahan yang terlipat. Start aktif setelah form lengkap; alasan kalau belum aktif tertulis di sebelahnya. Contoh bawaan dan saved capture tetap ada sebagai pilihan lain.
- **Saat berhenti:** kode di tengah, Variables, Calls dan Stack di kanan, konsol di bawah. Panel lain tetap bisa dibuka dari menu.
- **Stop and close** menghentikan sesi dan kembali ke form dengan isian sebelumnya. Menutup tidak menghapus capture yang sudah disimpan.
- **Nama dan shortcut** kedua debugger di GUI disamakan dengan step debugger: Into `F11`, Over `F10`, Out `Shift+F11`, Instruction `F7`. Tombol mundur di step debugger memakai panah: `← Into`, `← Over`, `← Out`, `← Instr`. TUI terminal tidak diubah, jadi `DEBUGGER.md` harus menjelaskan perbedaannya.
- Nama tab utuh di jendela 1360 px dan 1100 px.

### D4: Toolbar step debugger lebih ringkas

- Baris atas hanya berisi `← Back`, `Continue`, `← Over`, `Step over`, `Step into`, `Step out` dan menu **More**. *More* berisi `← Into`, `← Out`, `Step instruction` dan `← Instruction`.
- Baris bawah berisi posisi (`Bank.sol:4`), `Step 1 of 122`, hash transaksi yang lebih kecil, dan menu **View** untuk Ops, State, Console dan Compact.
- *Find*, `pc` dan nama opcode pindah ke panel Ops. Selama panel Ops terbuka, *Find* dan *Step instruction* langsung terlihat.
- Saat pertama dibuka, yang tampil adalah kode, variabel dan konsol.
- Shortcut tidak berubah dan ditulis di tooltip. Tidak ada fitur yang dihapus.

### D5: Membaca isi mapping di tab Storage

- Kolom key langsung aktif kalau kontrak hanya punya satu mapping.
- Setelah *Read key* diklik, kursor pindah ke kolom key. Kolom yang terkunci terlihat jelas berbeda dari kolom aktif.
- Mapping bertingkat seperti `allowance[a][b]` meminta key kedua. Sekarang hanya ada satu key, sehingga hasilnya bisa 0 dan menyesatkan.

### D6: Satu pemanggilan tidak terlihat seperti dua kali

- Saat keluar dari fungsi, penanda berhenti di `}` penutupnya, bukan kembali ke baris `function …`. Compiler mencatat instruksi keluar sebagai milik seluruh fungsi, dan sekarang yang ditampilkan adalah baris pertamanya.
- Berlaku maju dan mundur. Breakpoint di baris `function …` tidak lagi berhenti saat keluar.
- Angka seperti `8×` di samping baris hanya tampil saat panel Ops terbuka, dengan keterangan "8 instruksi EVM". Angka itu bukan jumlah pemanggilan.
- Contoh untuk tes: `deposit()` di `Bank.sol`. Sekarang urutannya baris 19, 20, 19; seharusnya 19, 20, 21.

### D7: Tombol nilai otomatis di form Macro

- Di bawah sebuah kolom hanya tampil nilai yang diterima kolom itu. Sekarang kolom *Contract address* juga menawarkan snapshot, hash, block dan gas, yang pasti ditolak saat macro diperiksa.
- Saringannya memakai aturan yang sama dengan pemeriksaan macro (`Expected` di `macro_model.rs`), supaya keduanya tidak bisa berbeda.
- Tombol memakai nama yang mudah dibaca, misalnya "Alamat contract dari langkah deploy" atau "Akun Anvil #0". Teks `${...}` tetap yang disimpan di macro dan terlihat di kolomnya.
- Ada judul kecil di atasnya, misalnya "Isi dari langkah sebelumnya". Kalau tidak ada nilai yang cocok, judul dan tombolnya tidak tampil.
- Akun Anvil tidak ditawarkan untuk *Contract address*, karena akun biasa bukan contract. Mengetiknya sendiri tetap boleh.

### D8: Halaman Macros dibagi dua

Dipilih pengguna dari dua contoh: daftar macro dan isi macro tidak pernah tampil bersama, supaya *New macro* dan *Add step* tidak tertukar.

- **Halaman daftar:** semua macro dengan jumlah langkahnya, *New macro* dan *Import JSON*. Klik satu macro untuk membukanya.
- **Halaman macro:** *← All macros*, nama macro, menu `⋯`, dan *Run* sebagai satu-satunya tombol utama. Daftar langkah di kiri, isi langkah dan hasilnya di kanan.
- *Add step* ada di bawah daftar langkah. Setiap jenis langkah punya penjelasan satu baris, termasuk apakah langkah itu mengubah chain. Langkah baru tetap masuk setelah langkah yang dipilih.
- *Run* menjalankan *Validate* lebih dulu. Kalau ada yang salah, langkah yang bermasalah dibuka dan tidak ada yang dijalankan.
- Panah di sebelah *Run* berisi *Try without sending* (dry run) dan *Group sends in one block* (bundle). Bundle yang aktif tetap terlihat tanpa membuka menu. *Cancel* tampil selama macro berjalan.
- Menu `⋯` macro berisi Export, edit JSON dan Delete, dengan pertanyaan seperti sekarang. Menu `⋯` langkah berisi pindah, matikan dan hapus.
- Hasil langkah berupa satu kalimat; JSON lengkap ada di *Show details*. Revert yang tidak diverifikasi ditulis *Not verified*, tidak pernah centang hijau.
- Langkah ditulis seperti `Bank.deposit()` kalau contract dan ABI-nya dikenal; kalau tidak, alamat dan calldata tetap tampil.
- Format file macro dan control API tidak berubah.
- Dikerjakan bersama D7 karena halamannya sama.

### D9: Halaman Contracts tanpa pengulangan

Dipilih pengguna dari dua contoh: isian di tengah, hasil di kanan. Syarat dari pengguna: menu di sidebar tidak dihilangkan, dan tampilannya tidak terlalu disederhanakan.

- **Yang tetap ada:** ikon halaman di kiri, semua menu atas, tab contract, serta isi sidebar: Contracts dengan Deploy, New contract from template, Deployed dengan alamat, tanda VIEW/PAY/TX dan tombol hapus.
- Daftar fungsi cukup di sidebar. Kolom *Functions* di tengah hanya tampil saat sidebar disembunyikan, supaya fungsi tetap bisa dipilih.
- Fungsi view dan pure hanya punya *Read*. Fungsi lain punya *Send* dan *Try without sending*, tepat di bawah isian.
- Hasil dimulai dari status, nilai penting dan *Debug*. Raw JSON, Trace, Copy dan Save tetap ada di *Show details*.
- Tombol toolbar yang juga ada di menu dilepas dari toolbar. Shortcut tidak berubah.
- Nomor block cukup tampil sekali. Ikon lepas, pindah dan sembunyikan muncul saat kursor atau fokus keyboard ada di panel itu.
- Di jendela sempit, hasil pindah ke bawah isian.

### D10: Navigasi

Keputusan pengguna: tab dokumen di atas dihapus. Tab hanya dipakai untuk submenu halaman yang sedang dibuka.

- **Ikon paling kiri** memindahkan halaman, dengan nama kecil di bawah setiap ikon.
- **Sidebar** berisi isi halaman itu dan tidak ada menunya yang dihilangkan. *Chain* ditambahkan ke sidebar Explorer.
- **Tab** hanya submenu: Interact, Storage dan Details untuk contract; Chain, Investigation, History dan Timeline untuk Explorer. Pilihan di sidebar dan tab selalu sama.
- Berpindah contract lewat sidebar. Setiap contract yang terbuka, termasuk alamat yang dipasang di Details, harus bisa dicapai dari sana. Isian dan hasilnya tetap ada saat kembali.
- **Macros:** daftar macro dan *New macro* ada di sidebar, isi macro di tengah. Ini menggantikan halaman daftar terpisah di D8; *Add step* tetap di bawah daftar langkah.
- **Toolbar:** hanya *Recompile* yang tetap terlihat. Open project, Deploy, Open storage dan Layout ada di menu atau sidebar.
- Perintah dokumen di control API tetap berfungsi.
- **Ditunda oleh pengguna:** siapa yang diutamakan (pengguna baru atau auditor) dan tenggat demo.

## Batasan

- Persetujuan menjalankan kode lokal tetap wajib dan tetap berlaku untuk satu kali jalan.
- Panel tetap bisa dipindah, dilepas dan disembunyikan.
- Perilaku TUI terminal, `chasm cli` dan perintah control API yang sudah ada tidak berubah.
- Perubahan di worker membuat paket berikutnya harus membangun ulang `chasm-native` dan `chasm-native-worker`, bukan hanya `chasm.exe`.

## Verifikasi

- Tiap fase: tes unit untuk kasus berhasil dan gagal, lalu flow di `tests/live/ui_flows.py`. Flow baru mengulang langkah penguji: Macros → Debugger → *Foundry test or capture*, sembunyikan Code, buka ulang aplikasi. Flow `complete` ditambah nama fungsi.
- Bandingkan screenshot di 1360, 1100 dan 900 px.
- `CHANGELOG.md`, `DEBUGGER.md`, `docs/USER_GUIDE.md` dan skill AI diperbarui di commit yang sama dengan perubahannya.
- Commit per fase. Push hanya dengan izin.

## Progres

| Fase | Status |
|---|---|
| D0 | Selesai |
| D1 | Selesai |
| D2 | Selesai |
| D3 | Selesai |
| D4 | Dicatat, belum dimulai |
| D5 | Dicatat, belum dimulai |
| D6 | Selesai; flow di aplikasi yang berjalan belum diulang |
| D7 | Dicatat, belum dimulai |
| D8 | Dicatat, belum dimulai |
| D9 | Dicatat, belum dimulai |
| D10 | Dicatat, belum dimulai |
