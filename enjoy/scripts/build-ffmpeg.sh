#!/usr/bin/env bash
# Builds the ffmpeg and ffprobe the app ships (ADR-025): ffmpeg 9.1 with only the components
# Enjoy runs, static, on macOS arm64. Needs clang, make, meson and ninja (all in Xcode
# command line tools plus `brew install meson ninja`); no nasm (arm64 uses its own assembly).
#
#   scripts/build-ffmpeg.sh [out-dir]     out-dir defaults to enjoy/.ffmpeg-build/out
#
# Writes <out-dir>/ffmpeg and <out-dir>/ffprobe. Sources are downloaded once into
# <work>/dl and checked against the SHA-256 pinned below; a mismatch stops the build.
set -euo pipefail

FFMPEG_VERSION=9.1
FFMPEG_SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
LAME_VERSION=3.100
LAME_SHA256=ddfe36cab873794038ae2c1210557ad34857a4b6bdc515785d1da9e175b1da1e
DAV1D_VERSION=1.5.1
DAV1D_SHA256=401813f1f89fa8fd4295805aa5284d9aed9bc7fc1fdbe554af4292f64cbabe21
# x264 publishes no release tarballs: the `stable` branch head on 2026-11-30, as a GitLab archive.
X264_COMMIT=b35605ace3ddf7c1a5d67a2eb553f034aef41d55
X264_SHA256=6eeb82934e69fd51e043bd8c5b0d152839638d1ce7aa4eea65a3fedcf83ff224

[ "$(uname -s)-$(uname -m)" = "Darwin-arm64" ] || { echo "macOS arm64 only (ADR-008)" >&2; exit 1; }

ROOT=$(cd "$(dirname "$0")/.." && pwd)
WORK=${FFMPEG_BUILD_DIR:-$ROOT/.ffmpeg-build}
OUT=${1:-$WORK/out}
PREFIX=$WORK/prefix
JOBS=$(sysctl -n hw.ncpu)
mkdir -p "$WORK/dl" "$WORK/src" "$PREFIX" "$OUT"

export MACOSX_DEPLOYMENT_TARGET=11.0
export PKG_CONFIG_PATH=$PREFIX/lib/pkgconfig
# Same inputs, same binary: no timestamps or build paths from the host.
export ZERO_AR_DATE=1 SOURCE_DATE_EPOCH=1700000000

fetch() { # name file url sha256
  local file=$WORK/dl/$2
  [ -f "$file" ] || curl -fsSL -o "$file" "$3"
  echo "$4  $file" | shasum -a 256 -c - >/dev/null || { echo "sha256 mismatch: $2" >&2; exit 1; }
  [ -d "$WORK/src/$1" ] || { mkdir -p "$WORK/src/$1"; tar -xf "$file" -C "$WORK/src/$1" --strip-components=1; }
}

fetch ffmpeg "ffmpeg-$FFMPEG_VERSION.tar.xz" "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz" "$FFMPEG_SHA256"
fetch lame "lame-$LAME_VERSION.tar.gz" "https://downloads.sourceforge.net/project/lame/lame/$LAME_VERSION/lame-$LAME_VERSION.tar.gz" "$LAME_SHA256"
fetch x264 "x264-$X264_COMMIT.tar.bz2" "https://code.videolan.org/videolan/x264/-/archive/$X264_COMMIT/x264-$X264_COMMIT.tar.bz2" "$X264_SHA256"
fetch dav1d "dav1d-$DAV1D_VERSION.tar.xz" "https://downloads.videolan.org/pub/videolan/dav1d/$DAV1D_VERSION/dav1d-$DAV1D_VERSION.tar.xz" "$DAV1D_SHA256"

# MP3 encoder: crop and compress write .mp3, and ffmpeg has no native one.
if [ ! -f "$PREFIX/lib/libmp3lame.a" ]; then
  (cd "$WORK/src/lame" && ./configure --prefix="$PREFIX" --disable-shared --enable-static \
      --disable-frontend --disable-gtktest && make -j"$JOBS" && make install)
fi

# H.264 encoder for compress_video (`-crf 30 -preset superfast`, as the Electron app ran it).
if [ ! -f "$PREFIX/lib/libx264.a" ]; then
  (cd "$WORK/src/x264" && ./configure --prefix="$PREFIX" --enable-static --enable-pic \
      --disable-cli --disable-opencl && make -j"$JOBS" && make install)
fi

# AV1 decoder (YouTube and imported files); ffmpeg's native av1 decoder needs a hardware decoder.
if [ ! -f "$PREFIX/lib/libdav1d.a" ]; then
  (cd "$WORK/src/dav1d" && meson setup build --prefix="$PREFIX" --libdir=lib --buildtype=release \
      --default-library=static -Denable_tools=false -Denable_tests=false -Denable_examples=false \
      && ninja -C build install)
fi

# The component list is derived in rust/DECISIONS.md ADR-025 from every argv the Rust code runs.
cd "$WORK/src/ffmpeg"
make distclean >/dev/null 2>&1 || true
./configure \
  --prefix="$PREFIX" --arch=arm64 --target-os=darwin --cc=clang \
  --extra-cflags="-I$PREFIX/include" --extra-ldflags="-L$PREFIX/lib" \
  --pkg-config-flags=--static \
  --disable-everything --disable-autodetect --disable-network \
  --disable-doc --disable-debug --disable-ffplay --disable-avdevice \
  --enable-ffmpeg --enable-ffprobe --enable-static --disable-shared \
  --enable-pthreads --enable-zlib --enable-gpl \
  --enable-libx264 --enable-libmp3lame --enable-libdav1d \
  --enable-protocol=file,pipe,fd \
  --enable-demuxer=mov,matroska,mp3,ogg,flac,wav,aac,ac3,eac3,dts,asf,avi,mpegts,mpegps,mpegvideo,h264,hevc,m4v,ffmetadata \
  --enable-muxer=mp4,mp3,wav,image2,pcm_f32le,pcm_s16le \
  --enable-decoder=h264,hevc,vp8,vp9,libdav1d,aac,mp3float,mp2float,opus,vorbis,flac,ac3,eac3,dca,alac,wmav1,wmav2,wmapro,mpeg1video,mpeg2video,mpeg4,msmpeg4v1,msmpeg4v2,msmpeg4v3,wmv1,wmv2,wmv3,vc1,pcm_s16le,pcm_s24le,pcm_s32le,pcm_f32le,pcm_f64le,pcm_u8,mjpeg,png \
  --enable-encoder=libx264,aac,libmp3lame,pcm_s16le,pcm_f32le,png,mjpeg \
  --enable-parser=h264,hevc,vp8,vp9,av1,aac,opus,vorbis,flac,mpegaudio,ac3,dca,mpegvideo,mpeg4video,vc1 \
  --enable-bsf=aac_adtstoasc,extract_extradata \
  --enable-filter=buffer,buffersink,abuffer,abuffersink,format,aformat,null,anull,scale,split,asplit,trim,atrim,concat,aresample,pan
make -j"$JOBS"
cp ffmpeg ffprobe "$OUT/"
strip -x "$OUT/ffmpeg" "$OUT/ffprobe"
ls -l "$OUT/ffmpeg" "$OUT/ffprobe"
