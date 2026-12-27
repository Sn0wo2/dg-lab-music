#!/usr/bin/env bash
set -euo pipefail
platform=${1:-}
if [[ -z "$platform" ]]; then
  case "$(uname -s)" in
    Linux) platform=linux ;;
    Darwin) platform=darwin ;;
    MINGW*|MSYS*|CYGWIN*) platform=windows ;;
    *) echo "Unsupported OS" >&2; exit 2 ;;
  esac
  case "$(uname -m)" in
    x86_64|amd64) platform+=-x64 ;;
    aarch64|arm64) platform+=-arm64 ;;
    *) echo "Unsupported architecture" >&2; exit 2 ;;
  esac
fi
case "$platform" in
  windows-x64) digest=07b6d9e8dc90f798d020109f4588eb78dad4883f88020e159c0560580fa835b0 ;;
  linux-x64) digest=0605fc5730ecfbd6a115ae339e1a149c03f6f65df0e3b47304d502f3110d90f3 ;;
  linux-arm64) digest=947a01c6e9766e9754fffa0b200dac11f1f0646919c6c03aa0dd65d329c238d4 ;;
  darwin-arm64) digest=101f670350c17bce1d6c286feb1ea6cc3ca537527bb0673b08755f272bebdf7b ;;
  darwin-x64) digest=5fccf3c7533cab4bf767ec4e581bac7a16d69668a495115737998c6212fc92eb ;;
  *) echo "Unsupported platform: $platform" >&2; exit 2 ;;
esac
version=$(sed -n 's/^opentui = "=\([^"]*\)"/\1/p' Cargo.toml)
archive="opentui-native-v$version-$platform.zip"
dir=${2:-target/opentui}
mkdir -p "$dir"
cd "$dir"
if ! test -f "$archive"; then
  curl -fLsS --retry 3 "https://github.com/anomalyco/opentui/releases/download/v$version/$archive" -o "$archive.tmp"
  mv "$archive.tmp" "$archive"
fi
if command -v sha256sum >/dev/null; then
  echo "$digest  $archive" | sha256sum -c -
else
  echo "$digest  $archive" | shasum -a 256 -c -
fi
if command -v unzip >/dev/null; then
  unzip -qo "$archive"
else
  7z x -y "$archive"
fi
