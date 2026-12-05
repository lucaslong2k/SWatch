#!/bin/sh
set -eu

REPO="${SWATCH_GITHUB_REPO:-lucaslong24/SWatch}"
BASE_URL="${SWATCH_RELEASE_BASE_URL:-https://github.com/${REPO}/releases/latest/download}"
PUBKEYS="5415f604ecc3c826ed487ce9198b6825ba5611b5c47273bc21457df3d315b996 a20d7a89e467c10849f0dcf878bde78664aa9730e5cd6d75a1e77b9d43c85a59"
ED25519_DER_PREFIX="302a300506032b6570032100"

fail() {
  echo "Lỗi: $*" >&2
  exit 1
}

have() {
  command -v "$1" >/dev/null 2>&1
}

[ "$(id -u)" -eq 0 ] || fail "Cần quyền root. Chạy lại: curl -fsSL <url>/install.sh | sudo sh"
[ "$(uname -s)" = "Linux" ] || fail "Chỉ hỗ trợ Linux"
if [ -f /etc/alpine-release ] || (have ldd && ldd --version 2>&1 | grep -qi musl); then
  fail "Không hỗ trợ Alpine/musl. Hãy dùng bản phân phối glibc hoặc Docker"
fi

case "$(uname -m)" in
  x86_64 | amd64) ASSET="swatch-linux-x86_64" ;;
  aarch64 | arm64) ASSET="swatch-linux-aarch64" ;;
  armv7l | armv7 | armhf) ASSET="swatch-linux-armv7" ;;
  *) fail "Kiến trúc không được hỗ trợ: $(uname -m)" ;;
esac

GLIBC_VERSION="$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}')"
[ -n "$GLIBC_VERSION" ] || fail "Không xác định được phiên bản glibc"
GLIBC_MAJOR="${GLIBC_VERSION%%.*}"
GLIBC_MINOR="${GLIBC_VERSION#*.}"
GLIBC_MINOR="${GLIBC_MINOR%%.*}"
if [ "$GLIBC_MAJOR" -lt 2 ] || { [ "$GLIBC_MAJOR" -eq 2 ] && [ "$GLIBC_MINOR" -lt 31 ]; }; then
  fail "Cần glibc >= 2.31 (hiện có $GLIBC_VERSION)"
fi

have systemctl || fail "Không tìm thấy systemd (systemctl)"

install_packages() {
  if have apt-get; then
    apt-get update -qq && apt-get install -y -qq "$@"
  elif have dnf; then
    dnf install -y -q "$@"
  elif have yum; then
    yum install -y -q "$@"
  elif have zypper; then
    zypper --non-interactive install "$@"
  elif have pacman; then
    pacman -Sy --noconfirm --needed "$@"
  else
    fail "Không tìm thấy trình quản lý gói để cài: $*"
  fi
}

SKIP_DEPS=0
for ARG in "$@"; do
  if [ "$ARG" = "--skip-deps" ]; then
    SKIP_DEPS=1
  fi
done

if ! have curl; then
  if [ "$SKIP_DEPS" -eq 1 ]; then
    fail "Thiếu curl và đang bật --skip-deps. Hãy cài thủ công: apt-get install -y curl ca-certificates"
  fi
  install_packages curl
fi
if [ ! -s /etc/ssl/certs/ca-certificates.crt ] && [ ! -s /etc/pki/tls/certs/ca-bundle.crt ]; then
  if [ "$SKIP_DEPS" -eq 1 ]; then
    fail "Thiếu ca-certificates và đang bật --skip-deps. Hãy cài thủ công: apt-get install -y ca-certificates"
  fi
  install_packages ca-certificates
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM
chmod 0700 "$TMP_DIR"
cd "$TMP_DIR"

for FILE in "$ASSET" SHA256SUMS SHA256SUMS.sig; do
  echo "Đang tải $FILE ..."
  curl -fsSL --retry 3 --proto '=https' --tlsv1.2 -o "$FILE" "$BASE_URL/$FILE" || fail "Không tải được $FILE từ $BASE_URL"
done

grep " ${ASSET}\$" SHA256SUMS | sha256sum -c - >/dev/null 2>&1 || fail "Mã băm SHA-256 của $ASSET không khớp SHA256SUMS"

if have openssl && have xxd && openssl version | grep -Eq 'OpenSSL (1\.1\.1|[3-9])'; then
  if [ "$(wc -c <SHA256SUMS.sig)" -eq 64 ]; then
    cp SHA256SUMS.sig sig.bin
  else
    tr -d ' \n\r' <SHA256SUMS.sig | xxd -r -p >sig.bin
  fi
  VERIFIED=0
  for KEY in $PUBKEYS; do
    printf '%s' "${ED25519_DER_PREFIX}${KEY}" | xxd -r -p >pub.der
    if openssl pkeyutl -verify -pubin -keyform DER -inkey pub.der -rawin -in SHA256SUMS -sigfile sig.bin >/dev/null 2>&1; then
      VERIFIED=1
      break
    fi
  done
  [ "$VERIFIED" -eq 1 ] || fail "Chữ ký ed25519 của SHA256SUMS không hợp lệ"
fi

mv "$ASSET" swatch
chmod 0755 swatch

"$TMP_DIR/swatch" install --verify-bootstrap "$TMP_DIR/SHA256SUMS" "$TMP_DIR/SHA256SUMS.sig" "$@"
