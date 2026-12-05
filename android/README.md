# camsnap-android

App Android toi gian (WebView, Java) mo trang camsnap. Khong co thu vien ngoai, APK khoang 13 KB.

- Dia chi server: hang `URL` trong `src/vn/camsnap/MainActivity.java` (ZeroTier `192.168.191.2`, LAN `192.168.2.1`).
- Build khong can Gradle: `ANDROID_HOME=~/android-sdk ./build.sh` (can JDK `javac` va Android SDK gom `build-tools` + `platforms;android-35`).
- APK: `build/camsnap.apk`, ky bang debug key `~/.android/debug.keystore` (tu tao neu chua co). Muon cap nhat khong phai go app cu thi giu nguyen keystore nay.
- Cai: `adb install build/camsnap.apk`, hoac chep sang may roi mo.
- Dien thoai can o LAN hoac vao mang ZeroTier.
