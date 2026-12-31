#!/bin/sh
# Installs biggo from its GitHub releases: downloads the archive for this system, checks it
# against the published checksums, and puts the executable in a directory.
#
#   curl -fsSL https://raw.githubusercontent.com/biggo-analytics/biggo/main/install.sh | sh
#
# Settings, as environment variables:
#   BIGGO_VERSION   the release to install, such as v0.4.0 (default: the latest)
#   BIGGO_INSTALL   the directory to install into (default: ~/.local/bin)
#   BIGGO_DOWNLOAD  where the releases are (default: the releases of the GitHub repository)
set -eu

fail() {
  echo "install.sh: $1" >&2
  exit 1
}

# Everything is in a function that the last line calls: when the download of this script itself is
# cut short, nothing runs.
main() {
  releases="${BIGGO_DOWNLOAD:-https://github.com/biggo-analytics/biggo/releases}"
  version="${BIGGO_VERSION:-}"
  into="${BIGGO_INSTALL:-$HOME/.local/bin}"

  case "$(uname -s)" in
    Darwin) system="apple-darwin" ;;
    Linux) system="unknown-linux-gnu" ;;
    *) fail "there is no prebuilt biggo for $(uname -s); see the README for building from source" ;;
  esac
  case "$(uname -m)" in
    arm64 | aarch64) machine="aarch64" ;;
    x86_64 | amd64) machine="x86_64" ;;
    *) fail "there is no prebuilt biggo for $(uname -m); see the README for building from source" ;;
  esac
  name="biggo-$machine-$system"

  if [ -n "$version" ]; then
    from="$releases/download/$version"
  else
    from="$releases/latest/download"
  fi

  command -v curl > /dev/null || fail "curl is needed to download biggo"
  if command -v sha256sum > /dev/null; then
    digest() { sha256sum "$1" | cut -d ' ' -f 1; }
  elif command -v shasum > /dev/null; then
    digest() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
  else
    fail "sha256sum or shasum is needed to check the download"
  fi

  # An address that begins with https must not lead to one that does not. Another address, such as
  # that of a server in the same building, is what the caller asked for.
  case "$from" in
    https:*) only="=https" ;;
    *) only="=http,https,file" ;;
  esac
  download() {
    echo "downloading $from/$1"
    curl --proto "$only" --proto-redir "$only" -fsSL "$from/$1" -o "$work/$1" \
      || fail "cannot download $from/$1"
  }

  work="$(mktemp -d)"
  trap 'rm -rf "$work"' EXIT
  download "$name.tar.gz"
  download SHA256SUMS

  wanted="$(awk -v file="$name.tar.gz" '$2 == file || $2 == "*" file { print $1 }' "$work/SHA256SUMS")"
  [ -n "$wanted" ] || fail "SHA256SUMS has no line for $name.tar.gz"
  found="$(digest "$work/$name.tar.gz")"
  [ "$wanted" = "$found" ] || fail "the download does not match its checksum; nothing was installed"

  tar -xzf "$work/$name.tar.gz" -C "$work"
  chmod 755 "$work/$name/biggo"
  # A biggo that does not run here must not take the place of one that does.
  installed="$("$work/$name/biggo" version)" \
    || fail "the downloaded biggo does not run on this system; nothing was installed"

  mkdir -p "$into"
  # Moved into place in one step, so a biggo that is running is never half replaced.
  cp "$work/$name/biggo" "$into/.biggo.new"
  chmod 755 "$into/.biggo.new"
  mv -f "$into/.biggo.new" "$into/biggo"

  echo "installed $installed in $into"
  case ":$PATH:" in
    *":$into:"*) ;;
    *) echo "$into is not on your PATH; add it to run biggo by name" ;;
  esac
}

main
