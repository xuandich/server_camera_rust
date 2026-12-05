#!/bin/sh
# Build APK khong can Gradle. Can: JDK, Android SDK (build-tools + platform).
# Dung: ANDROID_HOME=~/android-sdk ./build.sh
set -e
cd "$(dirname "$0")"
SDK="${ANDROID_HOME:-$HOME/android-sdk}"
BT=$(ls -d "$SDK"/build-tools/* | sort -V | tail -1)
JAR=$(ls -d "$SDK"/platforms/android-* | sort -V | tail -1)/android.jar
OUT=build
KS="${KEYSTORE:-$HOME/.android/debug.keystore}"

rm -rf $OUT && mkdir -p $OUT/classes $OUT/dex
[ -f "$KS" ] || { mkdir -p "$(dirname "$KS")"; keytool -genkeypair -keystore "$KS" -storepass android -keypass android \
  -alias androiddebugkey -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Android Debug,O=Android,C=US"; }

"$BT/aapt2" compile --dir res -o $OUT/res.zip
"$BT/aapt2" link -o $OUT/base.apk -I "$JAR" --manifest AndroidManifest.xml \
  --min-sdk-version 24 --target-sdk-version 35 $OUT/res.zip
javac -source 8 -target 8 -Xlint:-options -cp "$JAR" -d $OUT/classes $(find src -name '*.java')
"$BT/d8" --release --min-api 24 --lib "$JAR" --output $OUT/dex $(find $OUT/classes -name '*.class')
cp $OUT/base.apk $OUT/unsigned.apk
(cd $OUT/dex && zip -q ../unsigned.apk classes.dex)
"$BT/zipalign" -f 4 $OUT/unsigned.apk $OUT/aligned.apk
"$BT/apksigner" sign --ks "$KS" --ks-pass pass:android --key-pass pass:android \
  --out $OUT/camsnap.apk $OUT/aligned.apk
ls -l $OUT/camsnap.apk
