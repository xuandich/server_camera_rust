#!/bin/sh
# Build + day len router.  Dung: ./install.sh [root@192.168.191.2]
set -e
R="${1:-root@192.168.191.2}"
cd "$(dirname "$0")"
cargo build --release
BIN=target/armv7-unknown-linux-musleabihf/release/camsnap

# dropbear khong co sftp -> dung ssh + cat
ssh "$R" 'cat > /usr/bin/camsnap.new && chmod +x /usr/bin/camsnap.new' < "$BIN"
ssh "$R" 'cat > /etc/init.d/camsnap && chmod +x /etc/init.d/camsnap' < etc/init.d/camsnap
if [ -f etc/camsnap.conf ]; then
    # Cau hinh cuc bo (khong nam trong git) la nguon chinh
    ssh "$R" 'cat > /etc/camsnap.conf' < etc/camsnap.conf
else
    ssh "$R" '[ -f /etc/camsnap.conf ]' || ssh "$R" 'cat > /etc/camsnap.conf' < etc/camsnap.conf.example
fi
ssh "$R" 'chmod 600 /etc/camsnap.conf; mv /usr/bin/camsnap.new /usr/bin/camsnap && /etc/init.d/camsnap enable && /etc/init.d/camsnap restart'
echo "Xong. Sua /etc/camsnap.conf tren router roi: /etc/init.d/camsnap restart"
echo "Xem: http://<ip-router>:8081/   (log: logread -e camsnap)"
