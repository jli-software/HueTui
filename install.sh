#!/bin/sh
# HueTui installer for Linux and macOS
#   curl -fsSL https://raw.githubusercontent.com/jli-software/HueTui/main/install.sh | sh
# Options: HUETUI_VERSION=v0.1.0  HUETUI_INSTALL_DIR=~/.local/bin
set -eu

main() {
    repo="jli-software/HueTui"
    dir="${HUETUI_INSTALL_DIR:-$HOME/.local/bin}"

    case "$(uname -s)" in
        Linux) os=linux ;;
        Darwin) os=macos ;;
        *) fail "only Linux and macOS; on Windows use install.ps1" ;;
    esac
    case "$(uname -m)" in
        x86_64 | amd64) arch=x64 ;;
        aarch64 | arm64) arch=arm64 ;;
        *) fail "no build for $(uname -m)" ;;
    esac
    asset="huetui-$os-$arch"

    version="${HUETUI_VERSION:-}"
    if [ -z "$version" ]; then
        version=$(get "https://api.github.com/repos/$repo/releases/latest" |
            sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -n 1)
        [ -n "$version" ] || fail "no release found"
    fi
    base="https://github.com/$repo/releases/download/$version"

    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    echo "Downloading huetui $version ($os $arch) ..."
    get "$base/$asset" >"$tmp/$asset"
    get "$base/SHA256SUMS" >"$tmp/SHA256SUMS"
    want=$(awk -v f="$asset" '$2 == f || $2 == "*" f { print $1 }' "$tmp/SHA256SUMS")
    if command -v sha256sum >/dev/null; then
        have=$(sha256sum "$tmp/$asset" | cut -d ' ' -f 1)
    else
        have=$(shasum -a 256 "$tmp/$asset" | cut -d ' ' -f 1)
    fi
    if [ -z "$want" ] || [ "$want" != "$have" ]; then
        fail "checksum mismatch, nothing installed"
    fi

    mkdir -p "$dir"
    chmod 755 "$tmp/$asset"
    # next to the target first, so the swap works while huetui is running
    cp "$tmp/$asset" "$dir/.huetui.new"
    mv -f "$dir/.huetui.new" "$dir/huetui"
    echo "Installed: $dir/huetui"
    case ":$PATH:" in
        *":$dir:"*) echo "Start with: huetui" ;;
        *) echo "Add $dir to your PATH, then start with: huetui" ;;
    esac
}

get() { curl --proto '=https' --tlsv1.2 -fsSL "$1"; }

fail() {
    echo "huetui: $1" >&2
    exit 1
}

main "$@"
