#!/bin/sh
# HueTui installer for Linux and macOS
#   curl -fsSL https://raw.githubusercontent.com/jli-software/HueTui/main/install.sh | sh
# Options: HUETUI_VERSION=v0.1.0  HUETUI_INSTALL_DIR=~/.local/bin
#          HUETUI_NO_PATH=1 leaves your shell settings alone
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
    first=yes
    [ ! -e "$dir/huetui" ] || first=no
    chmod 755 "$tmp/$asset"
    # next to the target first, so the swap works while huetui is running
    cp "$tmp/$asset" "$dir/.huetui.new"
    mv -f "$dir/.huetui.new" "$dir/huetui"
    echo "Installed: $dir/huetui"
    case ":$PATH:" in
        *":$dir:"*) ;;
        *) add_to_path ;;
    esac

    # the script itself comes through stdin, so ask the terminal directly
    if [ "$first" = yes ] && [ -t 1 ] && (: </dev/tty) 2>/dev/null; then
        printf 'Connect your Hue Bridge now? [Y/n] '
        read -r answer </dev/tty || answer=n
        case "$answer" in
            [Nn]*) ;;
            *) "$dir/huetui" pair </dev/tty || echo "Not connected yet. Try again with: huetui pair" ;;
        esac
    fi
    echo "Start with: huetui"
}

# Make "huetui" work in new terminals: one line in the shell's own settings.
add_to_path() {
    if [ -n "${HUETUI_NO_PATH:-}" ]; then
        echo "Not in your PATH: $dir"
        return
    fi
    line="export PATH=\"$dir:\$PATH\""
    case "${SHELL:-}" in
        */zsh) profile="${ZDOTDIR:-$HOME}/.zshrc" ;;
        */bash)
            profile="$HOME/.bashrc"
            if [ "$os" = macos ]; then
                profile="$HOME/.bash_profile"
                # a new .bash_profile would hide an existing .profile
                [ -e "$profile" ] || [ ! -e "$HOME/.profile" ] || profile="$HOME/.profile"
            fi
            ;;
        */fish)
            profile="${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d/huetui.fish"
            line="fish_add_path \"$dir\""
            ;;
        *) profile="$HOME/.profile" ;;
    esac
    if ! grep -qsF "$line" "$profile"; then
        mkdir -p "$(dirname "$profile")"
        printf '\n# added by the huetui installer\n%s\n' "$line" >>"$profile"
        echo "Added $dir to your PATH in $profile"
    fi
    echo "Open a new terminal so it finds huetui."
}

get() { curl --proto '=https' --tlsv1.2 -fsSL "$1"; }

fail() {
    echo "huetui: $1" >&2
    exit 1
}

main "$@"
