# camsnap

Xem snapshot (1 giay/lan) tu DVR KBVision/Dahua qua web, chay truc tiep tren router OpenWrt (WRT1200AC).
Anh chi nam trong RAM, chi lay tu DVR khi co nguoi dang xem. Chi dung std + `md5`, binary ~430KB.

- Build: `cargo build --release` (target armv7 musl, linker rust-lld; can `rustup target add armv7-unknown-linux-musleabihf`)
- Cai len router: `./install.sh root@192.168.191.2`
- Cau hinh: `/etc/camsnap.conf` tren router (mau: `etc/camsnap.conf.example`, chua user/mat khau DVR, quyen 600). Ban that o `etc/camsnap.conf` (da nam trong .gitignore), `install.sh` se day no len router
- Firewall: zone ZeroTier phai cho phep TCP 8081 vao router.
