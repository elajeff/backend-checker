#!/bin/sh
# Installs the latest release, or updates the one that's there.
set -eu

case "$(uname -sm)" in
    "Linux x86_64") name=linux-x64 ;;
    "Darwin arm64") name=macos-arm64 ;;
    *)
        echo "There's no download for $(uname -sm). With Rust you can build it:" >&2
        echo "  cargo install --git https://github.com/elajeff/backend-checker" >&2
        exit 1
        ;;
esac

folder="$HOME/.local/bin"
if old=$(command -v backend-checker); then
    folder=$(dirname "$old")
fi
mkdir -p "$folder"
curl -fsSL "https://github.com/elajeff/backend-checker/releases/latest/download/backend-checker-$name.tar.gz" |
    tar -xzf - -C "$folder" backend-checker
echo "Installed $("$folder/backend-checker" --version) in $folder."

case ":$PATH:" in
    *":$folder:"*) ;;
    *) echo "That folder isn't in your PATH yet. Add this to your shell's settings: export PATH=\"$folder:\$PATH\"" ;;
esac
