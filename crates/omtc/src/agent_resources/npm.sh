prefix="${HOME:?HOME is required}/.npm-global"
export PATH="$prefix/bin:$PATH"
if ! npm --version >/dev/null 2>&1; then
    case "$(uname -s)-$(uname -m)" in
        Linux-x86_64) arch=linux-x64; hash=dde10a3a9dc4b3a942ecd0aef322dd9ed3ad869eebe7988cfba8101efd6ea937;;
        Linux-aarch64|Linux-arm64) arch=linux-arm64; hash=b6f6681e3560e4d61ffbcd6686e25640624276f4b6b28015647bbeee0fb9a5a8;;
        Darwin-x86_64) arch=darwin-x64; hash=584e8ea7a28ae61bd74d550c23883026b6febf7c0def35588a0ff62128875272;;
        Darwin-arm64) arch=darwin-arm64; hash=a729e07b7a04780eaf657544ab0a6d6c25a64a06f835cbc4caf50d9fe4126e14;;
        *) echo "Unsupported Node.js platform" >&2; exit 1;;
    esac
    echo "Installing Node.js v24.24.0 and npm"
    mkdir -p "$prefix/bin"
    tmp=$(mktemp -d "$prefix/.node.XXXXXXXX")
    trap 'rm -rf "$tmp"' EXIT
    name=node-v24.24.0-$arch
    file="$tmp/node.tar.gz"
    download() {
        url="$1/v24.24.0/$name.tar.gz"
        if command -v curl >/dev/null; then
            curl -fL --retry 2 --connect-timeout 15 -o "$file" "$url"
        else
            wget -O "$file" "$url"
        fi
    }
    if [ "${OMT_INSTALL_MIRROR:-}" = 1 ]; then
        download https://npmmirror.com/mirrors/node || download https://nodejs.org/dist
    else
        download https://nodejs.org/dist
    fi
    if command -v sha256sum >/dev/null; then
        digest=$(sha256sum < "$file")
    else
        digest=$(shasum -a 256 < "$file")
    fi
    [ "${digest%% *}" = "$hash" ] || { echo "Node.js SHA-256 mismatch" >&2; exit 1; }
    tar -xzf "$file" -C "$tmp"
    "$tmp/$name/bin/node" --version
    if [ ! -d "$prefix/$name" ]; then mv "$tmp/$name" "$prefix/"; fi
    for tool in node npm npx; do
        if [ ! -e "$prefix/bin/$tool" ]; then ln -s "../$name/bin/$tool" "$prefix/bin/$tool"; fi
    done
    export npm_config_prefix="$prefix"
elif [ ! -w "$(npm root -g)" ] || [ ! -w "$(npm prefix -g)/bin" ]; then
    export npm_config_prefix="$prefix"
fi
"$@"
