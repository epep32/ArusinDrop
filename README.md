# Arusin Drop

Kirim file antar perangkat di jaringan lokal yang sama, kayak AirDrop tapi
buat ekosistem Arus (ArusinOS · Arus Browser · KursorinAI · Arusin Drop).
Windows, Linux/ArusinOS, dan HP Android.
Tauri v2 + Rust, UI vanilla JS, ringan, tanpa internet, tanpa akun.

## Cara pakai

1. Buka Arusin Drop di dua perangkat yang nyambung ke WiFi/LAN yang sama.
2. Perangkat lain muncul sendiri di daftar (discovery otomatis).
3. Di HP ketuk **pilih file dari perangkat**; di PC seret file ke kotak
   "seret file ke sini" (atau tempel path-nya). Lalu klik/ketuk
   **kirim ke sini** di perangkat tujuan.
4. Di perangkat penerima muncul tawaran masuk. File **nggak ditulis
   apa-apa** sebelum dia klik **terima**. Kalau ditolak atau dibiarkan
   2 menit, kiriman batal.
5. File yang diterima masuk ke folder `Downloads/ArusinDrop`
   (Windows: `%USERPROFILE%\Downloads\ArusinDrop`; HP Android:
   `Download/ArusinDrop`, kelihatan di aplikasi Files). Nama yang bentrok
   otomatis jadi `nama (1).ext`, dst. Progres kirim/terima kelihatan
   di bagian aktivitas.

Kalau perangkat tujuan nggak muncul (sebagian router memblokir broadcast
antar klien WiFi), pakai **kirim manual pakai IP**: IP tujuan kelihatan di
pojok kanan atas aplikasi dia, port bawaannya 47832.

## Cara kerja

- **Discovery**: UDP broadcast JSON tiap 2 detik ke port **47831**
  (isi: id perangkat, nama, port TCP), plus balasan unicast biar dua arah
  ketemu. Peer yang nggak terdengar lebih dari 7 detik hilang dari daftar.
- **Transfer**: TCP port **47832** (geser ke 47833+ kalau lagi dipakai,
  port aslinya yang diumumkan). Protokolnya: satu baris header JSON
  `{app, v, file_name, size, sender_name}`, penerima balas satu baris
  `{"accept":true|false}`, baru pengirim mengalirkan tepat `size` byte
  mentah. Penerima nulis ke file `.part` dulu, di-rename setelah utuh.
- **Keamanan dasar**: nama file dari pengirim disanitasi (semua komponen
  path dibuang, jadi `../../jahat.txt` cuma jadi `jahat.txt`; karakter
  terlarang Windows dan nama reserved kayak `CON` dijinakkan), ukuran di
  atas **50 GiB ditolak** sebelum penerima ditanya, header dibatasi 8 KiB.
- **Firewall**: Windows mungkin nanya izin jaringan pas pertama jalan,
  izinkan buat jaringan privat. Di Linux pastikan port UDP 47831 dan
  TCP 47832 nggak diblokir firewall lokal.

## Bluetooth: batas jujurnya (v0.1)

Bluetooth di v0.1 **cuma buat menemukan perangkat sekitar, bukan buat
kirim file**. Transfer tetap lewat WiFi/LAN. Arusin Drop juga **belum
mengiklankan diri lewat BLE**, jadi perangkat lain nggak akan nemu
"Arusin Drop" dari scan bluetooth mereka.

- **Linux**: jalanin `bluetoothctl --timeout 8 scan on` lalu
  `bluetoothctl devices`, hasilnya ditampilkan. Butuh paket `bluez`;
  kalau nggak ada, aplikasi bilang terus terang.
- **Windows**: jalanin PowerShell
  `Get-PnpDevice -Class Bluetooth`. Ini daftar perangkat bluetooth yang
  **dikenal Windows** (pernah dipasangkan/terpasang), bukan hasil scan
  udara langsung. Ditulis apa adanya di UI juga.
- **Android**: daftar perangkat yang **pernah dipasangkan** ke HP itu
  (butuh izin bluetooth di Android 12+; ditolak = daftar kosong).
  Bukan scan udara langsung, sama kayak Windows.
- **macOS**: scan bluetooth belum didukung di v0.1.

## Versi HP (Android)

APK universal semua arsitektur (aarch64, armv7, i686, x86_64) biar HP
jadul bisa, Android 7.0 (API 24) ke atas, ditandatangani kunci debug
buat instal langsung dari GitHub (bukan Play Store). Discovery UDP dan
transfer TCP-nya kode Rust yang sama persis kayak desktop; aplikasi
megang `WifiManager.MulticastLock` selama dibuka biar broadcast
discovery nggak disaring driver WiFi HP. File pilihan dari picker HP
disalin dulu ke folder singgah aplikasi sebelum dikirim, jadi butuh
ruang kosong kira-kira sebesar file-nya. File masuk dipublikasikan ke
`Download/ArusinDrop` lewat MediaStore (Android 10+, tanpa izin
storage). Jaga aplikasi tetap terbuka selama kirim/terima; belum ada
foreground service, jadi Android bisa membunuh prosesnya kalau aplikasi
ditinggal lama di latar.

## Batas lain yang perlu diketahui

- Satu file sekali kirim; folder belum didukung (zip dulu kalau perlu).
- Belum ada enkripsi: siapa pun di jaringan lokal yang sama secara teori
  bisa ngintip isi file pas lewat. Jangan kirim file super rahasia di
  WiFi publik. Persetujuan penerima tetap wajib, jadi file nggak bisa
  masuk diam-diam.
- Belum ada resume kalau koneksi putus di tengah; file `.part` dibuang,
  kirim ulang dari awal.
- Nama perangkat bawaan ngambil hostname; bisa diganti di UI tapi belum
  disimpan permanen antar sesi.

## Build sendiri

Butuh Rust, Node 20, dan (Linux) paket dev WebKitGTK:
`libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libayatana-appindicator3-dev`.

```bash
python3 scripts/make_icon.py   # ikon dibuat dari script, nggak ada di repo
npm install
npm run tauri build            # Windows: NSIS, Linux: .deb + AppImage
npm run android:init           # bikin src-tauri/gen/android (sekali)
python3 scripts/patch_android.py
npm run android:build          # APK universal semua arsitektur
```

Inti protokolnya ada di `crates/arusin-core` tanpa dependensi GUI, jadi
bisa dites sendiri (sanitasi nama, header, kirim/terima loopback,
penolakan, parser bluetooth):

```bash
cargo test --manifest-path crates/arusin-core/Cargo.toml
```

Buat tes dua instance di satu mesin, ganti port instance kedua:
`ARUSIN_DROP_UDP_PORT=47841 ARUSIN_DROP_TCP_PORT=47842`.

## Lisensi

MIT, lihat [LICENSE](LICENSE).
