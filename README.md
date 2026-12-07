# SIMETRI — Rust + Axum

Implementasi backend Rust mandiri di folder baru. Aplikasi Python di direktori induk tetap tersedia. Runtime baru memakai Axum 0.8, Tokio, SQLx/PostgreSQL, MiniJinja, dan reqwest; Python tidak diperlukan untuk menjalankannya.

Template, CSS, JavaScript, rute halaman, form HTMX, serta nama tabel/kolom mengikuti aplikasi asal. Skema di `migrations/001_schema.sql` berasal dari model SQLModel aplikasi asal. Dependensi dikunci dalam `Cargo.lock`.

## Menjalankan

Prasyarat: Rust/Cargo minimal 1.95, linker C, CMake, dan PostgreSQL. SQLite untuk sesi WhatsApp dibundel saat kompilasi. Jalankan dari folder ini agar lokasi template, aset, dan `.env` benar.

```bash
cd simetri-rust
cp .env.example .env
```

Isi konfigurasi database uji, `SECRET_KEY`, Google OAuth, dan `INITIAL_ADMIN_EMAIL` sebelum inisialisasi. `.env` dibaca hanya dari folder kerja ini; aplikasi tidak mencari atau menyalin `.env` induk. Tanpa `SECRET_KEY` pada HTTP lokal, aplikasi membuat kunci sementara sehingga sesi terhapus saat restart.

Buat database PostgreSQL kosong dengan nama sesuai `DB_NAME`, lalu:

```bash
cargo run --locked -- --init-db
./run.sh
```

Buka `http://localhost:8001`. `--init-db` membuat tabel yang belum ada, mengisi master bidang/jenis kejadian, dan menambahkan email admin jika dikonfigurasi. Perintah ini dapat dijalankan ulang. Startup biasa tidak membuat atau mengubah skema. Akun harus ada pada whitelist sebelum dapat login dengan Google.

Untuk mencoba data lama, restore backup PostgreSQL ke database uji terpisah, arahkan `.env` baru ke hasil restore tersebut, dan jalankan server. Tidak ada migrasi data otomatis atau koneksi ke database lama dari konfigurasi bawaan. `--init-db` tidak mengubah struktur tabel yang sudah ada; perubahan skema lama memerlukan migrasi tersendiri.

## Fitur

| Modul | Implementasi |
|---|---|
| Login | Google OAuth, state JWT berumur 10 menit, sesi JWT cookie 7 hari, whitelist dan pemeriksaan akun aktif setiap request |
| Kronologi | Timeline, pencarian, filter dokumen/jenis, paginasi, CRUD, lampiran file dan tautan, batas akses dokumen sesuai peran |
| Dokumen | CRUD, cakupan/tahun/jenis, default tunggal melalui transaksi dan lock, status, penghapusan kronologi terkait |
| Arsip | CRUD, pencarian, filter, statistik, lampiran Google Drive |
| Agenda | Kalender, navigasi bulan, CRUD, tautan surat, foto dokumentasi |
| Pagu | Matriks OPD/kategori, rincian, filter, CRUD, nominal Decimal, pembatasan perubahan bagi pengguna OPD |
| Admin | Whitelist, peran, bidang, OPD, nomor HP, aktivasi, penghapusan aman referensi pengguna, audit trail |
| Chatbot | Konteks database sesuai akses, Gemini, hasil pencarian lokal bila API belum dikonfigurasi atau tidak tersedia |
| WhatsApp | Pencarian, agenda, pencatatan kronologi, arsip, koreksi metadata, media lanjutan, pesan kutipan, terusan dan sesi media/perintah 120 detik |

Foto agenda diunggah melalui `POST /lampiran/agenda/{id}/upload`, seperti rute aplikasi asal. Field file pada semua endpoint upload mendukung multipart. Batas total request/berkas WhatsApp adalah 50 MiB.

Upload Drive menggunakan service account, mendukung Shared Drive, dan mengikuti hierarki folder aplikasi asal. Letakkan kredensial sendiri pada lokasi `GOOGLE_SERVICE_ACCOUNT_FILE`; berkas kredensial tidak disertakan. Upload berkas dan perubahan database diikat dalam transaksi; bila upload gagal, perubahan database dibatalkan dan berkas yang sempat diunggah dibersihkan sebisa mungkin. Penghapusan database dicatat lebih dulu; kegagalan penghapusan Drive masuk log untuk ditindaklanjuti. Tautan baca publik pada lampiran mengikuti perilaku aplikasi asal; jika organisasi menolak izin tersebut, izin folder tetap berlaku.

## WhatsApp

Mode bawaan adalah `native`: `whatsapp-rust` 0.8.0 berjalan di proses SIMETRI yang sama, menggunakan runtime Tokio yang sama. Node.js, gateway terpisah, dan REST API WhatsApp eksternal tidak diperlukan. Pesan dan media diakses langsung melalui koneksi WhatsApp Web. Riwayat chat tidak diimpor ke SIMETRI.

```dotenv
WA_MODE=native
WA_SESSION_DIR=data/whatsapp
WA_DEVICE_ID=Simetri
```

Jalankan ulang aplikasi, login sebagai admin, lalu buka **Admin → WhatsApp** (`/admin/whatsapp`). Pindai QR melalui **WhatsApp → Perangkat tertaut → Tautkan perangkat**. QR diperbarui otomatis dan hanya tersedia bagi admin; gambar dibuat lokal tanpa layanan QR eksternal. Setelah status terhubung, kirim perintah dari nomor pengguna aktif yang terdaftar. Nomor bot sendiri dan pesan grup diabaikan. Identitas LID dipetakan ke nomor telepon melalui metadata/pemetaan library; LID yang belum terpetakan diabaikan.

Sesi pairing dan kunci enkripsi disimpan di `WA_SESSION_DIR/session.db` dan dipakai kembali setelah restart. Direktori diberi izin `0700` pada Unix dan dikunci agar tidak dipakai dua proses secara bersamaan. Jalankan satu proses untuk satu sesi WhatsApp. Direktori bawaan dikecualikan dari Git; lokasi khusus juga harus berada di luar aset publik dan repositori. Lindungi cadangannya seperti kredensial akun. Sesi gateway lama tidak diimpor; lakukan pairing baru.

Tombol **Hubungkan ulang** memulai ulang koneksi. **Hentikan koneksi** menghentikannya sampai dimulai melalui halaman admin atau aplikasi direstart. **Lepaskan perangkat** mencoba unlink pada server lalu menghapus sesi lokal setelah library melepaskan penyimpanannya. Bila server tidak dapat dijangkau, hapus juga perangkat melalui ponsel. Pairing berikutnya memerlukan QR baru. `WA_MODE=disabled` menonaktifkan WhatsApp.

Library ini merupakan klien tidak resmi. Perubahan protokol dapat memerlukan pembaruan dependensi; penggunaan dapat berisiko pembatasan akun. Referensi: [whatsapp-rust](https://github.com/oxidezap/whatsapp-rust).

Untuk migrasi sementara, `WA_MODE=gateway` tetap mendukung integrasi lama. Hanya mode ini yang membuka webhook `POST http://localhost:8001/api/whatsapp`; pada mode native/disabled endpoint tersebut mengembalikan 404. Payload gateway mengikuti aplikasi asal:

```json
{"event":"message","device_id":"Simetri","payload":{"id":"pesan-unik","from":"6281234567890@s.whatsapp.net","body":"simetri-cari \"rapat RKPD\"","is_from_me":false}}
```

Contoh perintah:

```text
simetri-cari "rapat RKPD"
simetri-agenda hari ini
simetri-agenda tanggal 29 Oktober 2026
simetri rkpd Rapat pembahasan indikator bersama OPD
arsipkan Surat Masuk perihal: Undangan RKPD nomor: 001/ABC
ubah perihal: Undangan rapat koordinasi
```

Nomor pengirim harus cocok penuh setelah normalisasi dengan nomor pengguna aktif. Nomor yang dipakai lebih dari satu akun ditolak. Pesan grup dan pesan bot sendiri diabaikan. Pencarian memperlakukan `%`/`_` sebagai karakter biasa.

Khusus mode gateway: jika `WA_GATEWAY_USER`/`WA_GATEWAY_PASSWORD` diisi, Basic Auth **wajib** pada webhook. Pengiriman balasan menggunakan `WA_API_URL` dan perangkat yang dikonfigurasi. Media lokal dibatasi pada `WA_MEDIA_DIR`; media HTTP harus berasal dari origin gateway pada `WA_API_URL`, tanpa redirect. Media dari WhatsApp yang memerlukan unduhan diproses melalui API download gateway. Variabel gateway tersebut tidak dipakai pada mode native.

Sesi 120 detik dan deduplikasi pesan 1 jam disimpan di memori, sehingga gunakan satu proses aplikasi untuk alur WhatsApp. Restart menghapus sesi tersebut. Sesi media dibatasi 10 berkas/50 MiB per pengirim. Respons webhook memakai ringkasan `search`, `agenda`, `archive`, atau `kejadian`, tanpa menyertakan isi hasil pencarian atau balasan. Isi balasan dikirim hanya ke nomor WhatsApp penerima. Balasan gateway yang gagal dicatat pada respons webhook; pesan sudah diproses dan tidak mengulang mutasi database hanya karena pengiriman balasan gagal.

## Validasi

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Suite memeriksa halaman/form, CRUD, pembatasan akses, nominal uang, prefix deployment, OAuth, upload/rollback Drive, Gemini, serta alur WhatsApp melalui server tiruan. Tes tambahan memeriksa adapter pesan native (caption, kutipan, terusan), kedaluwarsa QR, persistensi sesi SQLite tanpa koneksi WhatsApp, akses admin, token tindakan, dan penutupan webhook pada mode native. Pairing dan kirim-terima pesan riil memerlukan nomor uji serta koneksi WhatsApp dan tidak dijalankan oleh suite otomatis.

Tes integrasi memerlukan executable `initdb` dan `postgres` pada PATH. Tes membuat cluster PostgreSQL sementara di `/tmp`, memakai socket Unix, dan menghapusnya setelah selesai. Tes tidak membaca `.env` atau menghubungi database produksi. Login Google/Drive/Gemini dengan kredensial riil perlu diperiksa pada lingkungan staging sebelum pengalihan layanan.

`GET /healthz` memeriksa proses dan `GET /readyz` memeriksa koneksi PostgreSQL. Endpoint ini juga tersedia di bawah `ROOT_PATH`. Prefix dapat dipertahankan atau dibuang oleh reverse proxy; tautan dan cookie tetap memakai `ROOT_PATH` dari konfigurasi.

## Deployment

```bash
cargo build --release --locked
```

Gunakan contoh `deploy/simetri-rust.service` dan `deploy/nginx.conf`, lalu sesuaikan user, direktori, dan konfigurasi server. Deploy memerlukan direktori `templates`, `static`, `.env`, serta kredensial Drive di samping binary. Untuk HTTPS, isi `SERVER_URL`, `ROOT_PATH`, `COOKIE_SECURE=true`, `SECRET_KEY` tetap minimal 32 karakter, dan callback Google yang sesuai URL publik.

Unit systemd membuat `/var/lib/simetri-rust` sebagai direktori tulis dengan izin `0700` dan menetapkan `WA_SESSION_DIR=/var/lib/simetri-rust/whatsapp`. Bila `.env` menetapkan `WA_SESSION_DIR`, sesuaikan dengan lokasi tersebut; lokasi lain memerlukan penyesuaian `ReadWritePaths`. Direktori aplikasi tetap hanya-baca. Tidak ada service gateway tambahan untuk mode native.

Generator data demonstrasi pagu hanya tersedia bagi admin dengan `ENABLE_DEMO_SEED=true`, menambah 150 baris bertanda `#DEMO`, dan tidak menghapus data lama. Gunakan hanya pada database uji. Master OPD dan kategori belanja mengikuti data referensi organisasi dan tidak dibuat-buat oleh inisialisasi.
