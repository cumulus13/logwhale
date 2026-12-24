# 🐳 logwhale

TUI/CLI berwarna untuk `docker compose logs` dan perintah `... logs ...` lainnya.
[English](README.md)

## Instalasi
```sh
cargo install logwhale
```
Atau unduh binary dari GitHub Releases. Build membutuhkan Rust 1.88+.

## Pemakaian
Opsi logwhale ditulis **paling depan**; sisanya diteruskan ke perintah.
```sh
logwhale                          # docker compose logs
logwhale -f --tail 200 api db     # docker compose logs -f ...
logwhale -p shop logs -f -t
logwhale docker compose -f prod.yml logs --since 1h
logwhale docker logs -f my-container
logwhale --level warn kubectl logs -f deploy/api
logwhale --input app.log
docker compose logs | logwhale
logwhale --plain --filter 'status>=500' -f
logwhale --json logs > logs.ndjson
```

## Tombol
| Tombol | Aksi |
|---|---|
| `j` `k`, `b` / `Space`, `Ctrl-u` `Ctrl-d`, `g` `G` | gerak, halaman, setengah halaman, awal/akhir |
| `:N`, `:p N` | lompat ke baris / halaman |
| `h` `l`, `w` | geser mendatar, bungkus baris |
| `f` | follow hidup/mati |
| `/` `?` `n` `N` | cari (regex, smart-case) |
| `&` | ekspresi filter |
| `1`-`7`, `0` | level minimum, semua level |
| `s` | tampilkan/sembunyikan service |
| `e` `E`, `m` `'` | error berikut/sebelumnya, bookmark |
| `y`, `v` lalu `y`, `Y` | salin baris, seleksi, semua hasil filter |
| `c` | salin baris mentah atau pesan saja |
| `:copy 10-20`, `:write f.log` | salin rentang, simpan |
| `Enter`, `t` `o` `z` | detail; tampilkan waktu, service, emoji |
| `H`, `q` | bantuan, keluar |

Clipboard: native, `termux-clipboard-set` (perlu Termux:API), atau OSC 52 (SSH).

## Filter
`level>=warn and (service=api* or msg~"time ?out") and not path=/health*`

`=` `!=` wildcard (`*`, `?`), `~` `!~` regex, `>` `>=` `<` `<=` angka atau level,
`and` `or` `not` `( )`, kata tanpa operator dicocokkan sebagai teks. Field: `service container level
msg raw time format` ditambah semua field hasil parsing (`status method path ip ...`, key JSON/logfmt).

## Parsing
JSON (pino, bunyan, zap, MongoDB, ...), logfmt, access dan error nginx/Apache, PostgreSQL,
Redis, MySQL, syslog, Python, gaya log4j, lanjutan stack trace.
Uji satu baris dengan `logwhale --test-line '<baris>'`.

Format custom: `--pattern '{time:ts} [{level}] {module}: {msg}'`, `--regex`, atau `[[format]]`
di config (per service, dengan `template` tampilan).

## Konfigurasi
`logwhale --sample-config > logwhale.toml`. Config user: `<direktori config>/logwhale/config.toml`.
`[[notify]]` di `./logwhale.toml` diabaikan kecuali memakai `--trust-local`, karena bisa
menjalankan perintah dan mengirim environment variable. `--config FILE` selalu dipercaya.

## Notifikasi
GNTP/Growl, ntfy, Telegram, webhook, Discord, Slack, Gotify, command, bell.
```sh
logwhale --notify gntp --notify-when 'level>=error' -f
logwhale --notify ntfy:https://ntfy.sh/topikku -f
logwhale --config logwhale.toml --test-notify
```
Tiap target punya filter, cooldown untuk pesan berulang, batas laju, dan threshold opsional
(N kecocokan dalam rentang waktu). Aktif hanya saat follow (atau dengan `--notify-history`).

## Keterbatasan
- Password GNTP belum didukung (crate `gntp` 0.1.16 belum mengimplementasikannya).
- Tampilan menyimpan `buffer` baris terakhir; `Y` dan `:write` hanya mencakup itu.
- Opsi `logwhale` harus ditulis sebelum perintah.

## 👤 Author
        
[Hadi Cahyadi](mailto:cumulus13@gmail.com)
    

[![Buy Me a Coffee](https://www.buymeacoffee.com/assets/img/custom_images/orange_img.png)](https://www.buymeacoffee.com/cumulus13)

[![Donate via Ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/cumulus13)
 
[Support me on Patreon](https://www.patreon.com/cumulus13)