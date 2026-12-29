# Catatan Perubahan ([English](CHANGELOG.md))

## 0.1.8
### Diperbaiki
- `no configuration file provided: not found` saat dijalankan di luar folder proyek:
  nama project, service, dan container sekarang dicari lewat engine.
- CI tidak bisa mengeksekusi skrip end-to-end.

## 0.1.1
### Diperbaiki
- Log tidak muncul saat container belum jalan, dan hilang setelah restart.
- Opsi Compose seperti `-p` tanpa kata `logs` menghasilkan perintah yang salah.
- Flag gaya `-ft`, `level=warning`, dan nama field huruf besar tidak dikenali.
- Timestamp aplikasi merusak pola custom; `</dev/null` dibaca alih-alih menjalankan compose.
- `[general]` di `./logwhale.toml` diabaikan; `G` tidak melanjutkan follow.
- Versi minimum Rust salah (sekarang 1.89); sertifikat CA privat ditolak.
- Mode plain bisa meninggalkan proses anak saat di-kill.

### Ditambahkan
- Follower yang menyambung ulang, baris kejadian container, `--no-reconnect`, `--reconnect`,
  tes end-to-end Docker asli di CI. TLS sekarang memakai `ring`.

## 0.1.0
- Rilis pertama: TUI dan output plain/JSON, parsing pintar dan custom, bahasa filter,
  pencarian, pagination, salin, follow, notifikasi, workflow CI dan rilis.
