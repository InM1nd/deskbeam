#!/bin/bash
# Builds dist/DeskBeam-tv.apk with the SDK's own tools: no Gradle, no dependencies.
#   ANDROID_HOME        SDK with platforms;android-34 and build-tools;34.0.0
#   DESKBEAM_KEYSTORE   release key (password in DESKBEAM_KEYSTORE_PASS). An update installs over the app only
#                       when it is signed with the same key.
set -euo pipefail
cd "$(dirname "$0")"
: "${ANDROID_HOME:?}" "${DESKBEAM_KEYSTORE:?}" "${DESKBEAM_KEYSTORE_PASS:?}"
export DESKBEAM_KEYSTORE_PASS
TOOLS="$ANDROID_HOME/build-tools/34.0.0" PLATFORM="$ANDROID_HOME/platforms/android-34/android.jar"
JAVA="${JAVA_HOME:+$JAVA_HOME/bin/}"

# One version for the PC and the TV: they are released together.
VERSION=${DESKBEAM_TV_VERSION:-$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' ../Cargo.toml | head -1)}
IFS=. read -r MAJOR MINOR PATCH <<<"${VERSION%%-*}"
OUT=../target/android-tv
rm -rf "$OUT" && mkdir -p "$OUT/classes" "$OUT/gen" "$OUT/dex" ../dist

"$TOOLS/aapt2" compile --dir res -o "$OUT/res.zip"
"$TOOLS/aapt2" link -I "$PLATFORM" --manifest AndroidManifest.xml --java "$OUT/gen" -o "$OUT/app.apk" \
    --min-sdk-version 33 --target-sdk-version 34 \
    --version-name "$VERSION" --version-code $((MAJOR * 10000 + MINOR * 100 + PATCH)) "$OUT/res.zip"
"${JAVA}javac" -Xlint:all,-options,-serial -source 11 -target 11 -encoding UTF-8 -classpath "$PLATFORM" -d "$OUT/classes" \
    $(find src "$OUT/gen" -name '*.java')
"${JAVA}java" -cp "$OUT/classes" com.deskbeam.tv.Noise # against the vectors in PROTOCOL.md
"$TOOLS/d8" --release --min-api 33 --lib "$PLATFORM" --output "$OUT/dex" $(find "$OUT/classes" -name '*.class')
(cd "$OUT/dex" && zip -q ../app.apk classes.dex)
"$TOOLS/zipalign" -f 4 "$OUT/app.apk" "$OUT/aligned.apk"
"$TOOLS/apksigner" sign --ks "$DESKBEAM_KEYSTORE" --ks-pass env:DESKBEAM_KEYSTORE_PASS --out ../dist/DeskBeam-tv.apk "$OUT/aligned.apk"
rm -f ../dist/DeskBeam-tv.apk.idsig
ls -l ../dist/DeskBeam-tv.apk
