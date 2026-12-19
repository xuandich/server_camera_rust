# camsnap

Server Rust (chi dung `std` + `md5`) chay tren router OpenWrt (WRT1200AC), lay snapshot 1s/lan tu DVR KBVision/Dahua, giu anh trong RAM va phuc vu qua web.

## Deploy (luon qua SSH)

Viec deploy **luon thuc hien qua SSH** toi router, khong copy tay bang cach khac:

```sh
./install.sh root@192.168.191.2
```

`install.sh` build (`cargo build --release`, target armv7 musl), roi qua `ssh` (dropbear khong co sftp nen dung `ssh ... 'cat > file' < file`) day:
- `/usr/bin/camsnap` (binary), `/etc/init.d/camsnap` (procd service)
- `/etc/camsnap.conf` tu `etc/camsnap.conf` (neu co), chmod 600
roi `enable` + `restart` service.

Kiem tra qua SSH: `ssh root@192.168.191.2 'logread -e camsnap | tail; netstat -ltn | grep 8081'`

## Moi truong

- Router: OpenWrt 25.12 (dung `apk`, khong phai `opkg`), ARMv7 Cortex-A9, musl hard-float. SSH bang key.
- Flash `/overlay` chi con ~9MB -> khong them dependency nang, giu binary nho (~430KB).
- Router: `192.168.191.2` (ZeroTier), `192.168.2.1` (br-lan). DVR: `192.168.1.200` (o phia WAN cua router, qua `192.168.1.4/24`).
- Camera RTSP: H.264 (`src/h264.rs`) va H.265 (`src/h265.rs`, dung ban sao `vendor/rusty_h265`, Apache-2.0, pure Rust). Camera 2 mat (192.168.1.195, .198: khung 640x720 = 2 anh 640x360 xep tren/duoi) them `#split` sau URL trong `RTSP_CAMS` -> kenh tren = 101+i, kenh duoi = 201+i (i = vi tri trong `RTSP_CAMS`, tu 0).
- Anh chi nam trong RAM (bo nho tien trinh), khong ghi ra flash.

## Cau hinh

- `etc/camsnap.conf`: ban that (co mat khau DVR), nam trong `.gitignore`, **khong commit**. `etc/camsnap.conf.example` la file mau.
- Trang quan ly `/admin` (sua conf, luu, backup, restart) can `ADMIN_USER`/`ADMIN_PASS` trong conf; khong dat thi bi tat (403). Backup luu o `/etc/camsnap.conf.bak/` (giu 20 ban). Restart = `setsid sh -c 'sleep 1; /etc/init.d/camsnap restart'`. POST can header `X-Camsnap: 1` (chong CSRF). Cau hinh sai bi tu choi truoc khi ghi (`parse_config`).
- `CHANNELS="1 2 3 5"`, `LISTEN="127.0.0.1:8081 192.168.2.1:8081 192.168.191.2:8081"` (chi nghe tren 3 IP nay, khong dung `0.0.0.0`).

## Luu y ve DVR

- Digest auth MD5 `qop=auth` tai `/cgi-bin/snapshot.cgi?channel=N`.
- DVR bi qua tai/dong ket noi (`phan hoi sai`) khi lay nhieu kenh dong thoi (thu 16 kenh bi loi). Nonce digest dung chung giua cac kenh (`CHAL`); kenh 5 khong tra du lieu va treo, nen chi dung kenh 1 2 3. Tranh don dap request. Neu bi, de DVR nghi ~90s.
- `nc -w` khong dung duoc tren BusyBox cua router; dung `(printf ...; sleep N) | nc host port`.

## Build / test

- `cargo build --release` (cross-compile bang `rust-lld`, cau hinh trong `.cargo/config.toml`).
- Test tren may: `cargo test --target x86_64-unknown-linux-gnu`.
- Repo: https://github.com/xuandich/server_camera_rust (chi commit/push khi nguoi dung yeu cau).

## Git

- Commit message chi 1 dong tieu de ngan gon, khong co body, **khong co dong Co-Authored-By**.

## Quy tac khi viet code

- Sau moi lan sua code **luon kiem tra format**: `cargo fmt` roi `cargo fmt -- --check` (phai dat), va `cargo clippy --release` (khong con warning) truoc khi commit/deploy.
