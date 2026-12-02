#!/bin/sh
# Installs the sych binary from a verified GitHub release archive:
#   curl -fsSL https://bondiano.github.io/sych/install.sh | sh
# SYCH_VERSION selects a release (`v0.3.0` or `0.3.0`, default: latest),
# SYCH_BIN_DIR selects the install directory (default: ~/.local/bin).
set -eu

repo="bondiano/sych"
bin_dir="${SYCH_BIN_DIR:-$HOME/.local/bin}"
api="https://api.github.com/repos/$repo/releases?per_page=20"

fail() {
  echo "sych: $*" >&2
  exit 1
}

release_tag() {
  normalized=v${1#v}
  printf '%s' "$normalized" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$' ||
    fail "no release \`$1\`: SYCH_VERSION takes v0.3.0 or 0.3.0"
  printf '%s' "$normalized"
}

latest_tag() {
  curl -fsSL -H 'accept: application/vnd.github+json' "$api" 2>/dev/null |
    sed -n 's/.*"tag_name": *"\(v[0-9][0-9.]*\)".*/\1/p' |
    head -n 1
}

case $(uname -s) in
  Darwin) os=apple-darwin ;;
  Linux) os=unknown-linux-gnu ;;
  *) fail "no prebuilt binary for $(uname -s); build from source with cargo install --git https://github.com/$repo --locked sych-app" ;;
esac

case $(uname -m) in
  x86_64 | amd64) arch=x86_64 ;;
  arm64 | aarch64) arch=aarch64 ;;
  *) fail "no prebuilt binary for $(uname -m); build from source with cargo install --git https://github.com/$repo --locked sych-app" ;;
esac

# An x86_64 shell under Rosetta on Apple silicon gets the native arm64 binary.
if [ "$os" = apple-darwin ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ]; then
  arch=aarch64
fi

if [ "$os" = apple-darwin ] && [ "$arch" = x86_64 ]; then
  fail "no prebuilt Intel macOS binary; build from source with cargo install --git https://github.com/$repo --locked sych-app"
fi

target=$arch-$os
if [ -n "${SYCH_VERSION:-}" ]; then
  tag=$(release_tag "$SYCH_VERSION")
else
  tag=$(latest_tag)
fi
[ -n "$tag" ] || fail "could not determine the latest release tag; set SYCH_VERSION=0.3.0"

version=${tag#v}
name=sych-$version-$target
archive=$name.tar.gz
url=https://github.com/$repo/releases/download/$tag/$archive

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM

echo "Downloading $url"
curl -fsSL "$url" -o "$tmp/$archive" || fail "download failed: $url"
curl -fsSL "$url.sha256" -o "$tmp/$archive.sha256" || fail "download failed: $url.sha256"

if command -v sha256sum >/dev/null 2>&1; then
  (cd "$tmp" && sha256sum -c --quiet "$archive.sha256") || fail "checksum mismatch for $archive"
else
  (cd "$tmp" && shasum -a 256 -c "$archive.sha256" >/dev/null) || fail "checksum mismatch for $archive"
fi

tar -xzf "$tmp/$archive" -C "$tmp" "$name/sych" || fail "$archive holds no $name/sych"
[ -f "$tmp/$name/sych" ] || fail "$archive holds no $name/sych"
mkdir -p "$bin_dir"
install -m 0755 "$tmp/$name/sych" "$bin_dir/sych"
echo "Installed $("$bin_dir/sych" --version) to $bin_dir/sych"

case :$PATH: in
  *:"$bin_dir":*) ;;
  *) echo "Add $bin_dir to your PATH: export PATH=\"$bin_dir:\$PATH\"" ;;
esac
