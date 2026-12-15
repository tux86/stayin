#!/bin/sh
# Install stayin: download the latest release for this machine, check it, and
# put the binary on your PATH.
#
#   curl -fsSL https://raw.githubusercontent.com/tux86/stayin/main/install.sh | sh
#
# STAYIN_INSTALL_DIR  where to put the binary (default: ~/.local/bin)
# STAYIN_VERSION      a release tag such as v0.1.0 (default: the latest)
set -eu

repo="tux86/stayin"
install_dir="${STAYIN_INSTALL_DIR:-$HOME/.local/bin}"
version="${STAYIN_VERSION:-latest}"

fail() {
  echo "stayin install: $1" >&2
  exit 1
}

case "$(uname -s)" in
  Linux) os="unknown-linux-musl" ;;
  Darwin) os="apple-darwin" ;;
  *) fail "unsupported system: $(uname -s). Build from source: https://github.com/$repo" ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch="x86_64" ;;
  arm64 | aarch64) arch="aarch64" ;;
  *) fail "unsupported processor: $(uname -m). Build from source: https://github.com/$repo" ;;
esac

asset="stayin-$arch-$os.tar.gz"
if [ "$version" = "latest" ]; then
  url="https://github.com/$repo/releases/latest/download/$asset"
else
  url="https://github.com/$repo/releases/download/$version/$asset"
fi

command -v curl >/dev/null 2>&1 || fail "curl is required"
command -v tar >/dev/null 2>&1 || fail "tar is required"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "Downloading $asset ($version)…"
curl -fsSL "$url" -o "$tmp/$asset" || fail "could not download $url"
curl -fsSL "$url.sha256" -o "$tmp/$asset.sha256" || fail "could not download the checksum"

expected="$(cut -d ' ' -f 1 "$tmp/$asset.sha256")"
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "$tmp/$asset" | cut -d ' ' -f 1)"
elif command -v shasum >/dev/null 2>&1; then
  actual="$(shasum -a 256 "$tmp/$asset" | cut -d ' ' -f 1)"
else
  fail "sha256sum or shasum is required to check the download"
fi
[ "$expected" = "$actual" ] || fail "checksum mismatch: the download is corrupt or was tampered with"

tar -xzf "$tmp/$asset" -C "$tmp"
mkdir -p "$install_dir"
# Moved into place in one step, so a running stayin is never half-replaced.
cp "$tmp/stayin-$arch-$os/stayin" "$install_dir/.stayin.new"
chmod 755 "$install_dir/.stayin.new"
mv "$install_dir/.stayin.new" "$install_dir/stayin"

echo "Installed $("$install_dir/stayin" --version) to $install_dir/stayin"
case ":$PATH:" in
  *":$install_dir:"*) echo "Run: stayin" ;;
  *) echo "Add $install_dir to your PATH, then run: stayin" ;;
esac
