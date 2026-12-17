#!/usr/bin/env bash
# Builds the client for others to download, and puts it on the website with everything else there.
# For Git Bash on Windows. `publish.sh --dry-run` leaves the result in target/website.
set -euo pipefail
cd "$(dirname "$0")/.."
host=gronk
target=x86_64-pc-windows-msvc
out=target/website

# The client mustn't need a runtime that not everyone has installed, nor tell where it was built.
home=$(cygpath -w "$HOME")
CARGO_ENCODED_RUSTFLAGS=$(printf '%s\x1f' -Ctarget-feature=+crt-static "--remap-path-prefix=$home=~")--remap-path-prefix=$(cygpath -w "$PWD")=koeyo
export CARGO_ENCODED_RUSTFLAGS CFLAGS="/d1trimfile:$home\\" CXXFLAGS="/d1trimfile:$home\\"
cargo build --release --locked --target $target -p koeyo-client
client=target/$target/release/koeyo-client.exe
if grep -aqiF -e "$home" -e vcruntime140.dll $client; then
    echo "The client has paths of this computer in it, or needs Microsoft's runtime." >&2
    exit 1
fi

rm -rf $out
mkdir -p $out
cp website/*.{html,css,js,svg,webp,jpg} $out
cp $client $out/koeyo.exe
node website/licenses.mjs $target > $out/licenses.txt

# What changes has its version in its link, for nobody to get an old one from a cache.
version=$(cd $out && cat koeyo.exe *.css *.js *.webp *.txt | sha256sum | cut -c1-12)
sed -i \
    -e "s/{{V}}/$version/g" \
    -e "s/{{VERSION}}/$(sed -n 's/^version = "\(.*\)"/\1/p' client/Cargo.toml)/" \
    -e "s/{{DATE}}/$(LC_ALL=C date '+%B %-d, %Y')/" \
    -e "s/{{MB}}/$(($(stat -c %s $out/koeyo.exe) / 1000000))/" \
    -e "s/{{SHA256}}/$(sha256sum $out/koeyo.exe | cut -d' ' -f1)/" \
    $out/index.html
if grep -F '{{' $out/index.html; then exit 1; fi

[ "${1:-}" = --dry-run ] && exit
# The page comes last, when all that it links to is there.
tar -C $out -c --exclude index.html . | ssh $host 'tar -C /var/www/koeyo -x --no-same-permissions'
tar -C $out -c index.html | ssh $host 'tar -C /var/www/koeyo -x --no-same-permissions'
echo "https://koeyo.rustychads.com has version $version."
