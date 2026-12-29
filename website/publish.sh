#!/usr/bin/env bash
# Builds the client and its installer, puts them in this version's release on GitHub (which it
# makes, if publish-linux.sh hasn't yet), and puts the page that links to it on the website. For
# Git Bash on Windows, with NSIS installed, Node.js, and gh logged in.
# `publish.sh --dry-run` leaves the result in target/website.
#
# Clients update themselves from update.json, which is signed with the key at
# ~/.koeyo-publish/update-signing.pem (or KOEYO_SIGNING_KEY): client/src/update.rs has its public
# half. Keep a copy of it somewhere safe: without it, those who installed koeyo can't be updated.
set -euo pipefail
cd "$(dirname "$0")/.."
host=gronk
repo=ejsch03/koeyo
target=x86_64-pc-windows-msvc
out=target/website
makensis="${MAKENSIS:-/c/Program Files (x86)/NSIS/makensis.exe}"
key="${KOEYO_SIGNING_KEY:-$HOME/.koeyo-publish/update-signing.pem}"

# The key is the one that clients check updates with.
if [ ! -f "$key" ]; then
    echo "There's no key to sign updates with at $key." >&2
    exit 1
fi
ours=$(openssl pkey -in "$key" -pubout -outform DER | tail -c 32 | xxd -p -c 32)
theirs=$(grep -o '0x[0-9a-f][0-9a-f]' client/src/update.rs | head -32 | sed 's/0x//' | tr -d '\n')
if [ "$ours" != "$theirs" ]; then
    echo "Clients check updates with another key than $key." >&2
    exit 1
fi

# The release is made of what's on GitHub, and has a version of its own. Linux' koeyo may be in it
# already, if it was made of the same.
number=$(sed -n 's/^version = "\(.*\)"/\1/p' client/Cargo.toml)
tag=v$number
if [ "${1:-}" != --dry-run ]; then
    if [ -n "$(git status --porcelain)" ]; then
        echo "There are changes that aren't committed." >&2
        exit 1
    fi
    if [ "$(git rev-parse HEAD)" != "$(gh api "repos/$repo/commits/main" --jq .sha)" ]; then
        echo "What's here isn't what main is on GitHub: push (or pull) first." >&2
        exit 1
    fi
    if gh release view "$tag" --repo $repo > /dev/null 2>&1; then
        if gh release view "$tag" --repo $repo --json assets --jq '.assets[].name' | grep -qx update.json; then
            echo "There's a $tag for Windows already: raise the version in client/Cargo.toml." >&2
            exit 1
        fi
        if [ "$(gh api "repos/$repo/commits/$tag" --jq .sha)" != "$(git rev-parse HEAD)" ]; then
            echo "$tag was made of another commit: raise the version in client/Cargo.toml." >&2
            exit 1
        fi
    fi
fi

# Builds are numbered by when they were made: a newer one is an update. It's numbered after the
# newest one all the same, which may have been made while a clock was ahead (0.2.5's was, by five
# hours): otherwise those who have that one would never get this one.
KOEYO_BUILD=$(date +%s)
newest=$(curl -sfL "https://github.com/$repo/releases/latest/download/update.json" |
    sed -n 's/.*"build": *\([0-9]*\).*/\1/p' || true)
if [ -n "$newest" ] && [ "$KOEYO_BUILD" -le "$newest" ]; then
    KOEYO_BUILD=$((newest + 1))
fi
export KOEYO_BUILD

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
cp website/*.{html,css,svg,webp,jpg} $out
node website/licenses.mjs $target x86_64-unknown-linux-gnu wasm32-unknown-unknown > $out/licenses.txt

# The installer, with the icon that the build drew.
icon=$(find target/$target/release/build -path '*koeyo-client*' -name koeyo.ico -printf '%T@ %p\n' | sort -n | tail -1 | cut -d' ' -f2-)
w() { cygpath -aw "$1"; }  # makensis reads paths from its script's folder
"$makensis" -V2 -DVERSION="$number" -DEXE="$(w $client)" -DICON="$(w "$icon")" \
    -DLICENSES="$(w $out/licenses.txt)" -DOUT="$(w $out/koeyo-setup.exe)" "$(w website/installer.nsi)"

# (Each build's own link, as when it came from the website.)
version=$(sha256sum $out/koeyo-setup.exe | cut -c1-12)
size=$(stat -c %s $out/koeyo-setup.exe)
sha256=$(sha256sum $out/koeyo-setup.exe | cut -d' ' -f1)

# What clients update to.
printf '{"build": %s, "version": "%s", "file": "koeyo-setup.exe?v=%s", "size": %s, "sha256": "%s"}\n' \
    "$KOEYO_BUILD" "$number" "$version" "$size" "$sha256" > $out/update.json
openssl pkeyutl -sign -rawin -inkey "$key" -in $out/update.json -out $out/update.sig
openssl pkey -in "$key" -pubout -out $out/key.pub
openssl pkeyutl -verify -rawin -pubin -inkey $out/key.pub -in $out/update.json -sigfile $out/update.sig > /dev/null
rm $out/key.pub
website/page.sh $out "$tag"

[ "${1:-}" = --dry-run ] && exit
# The installer is downloaded from GitHub, and clients look for updates there, so from here on they
# get this one. (gh shows a new release once all of its files are there; one that Linux' koeyo
# is in only becomes the newest once they're all there.)
notes="For Windows 10 or 11 (64-bit): run **koeyo-setup.exe**. Those who have koeyo are offered the update in the app."
assets=($out/koeyo-setup.exe $out/update.json $out/update.sig $out/licenses.txt)
if gh release view "$tag" --repo $repo > /dev/null 2>&1; then
    gh release upload "$tag" --repo $repo --clobber "${assets[@]}"
    gh release edit "$tag" --repo $repo --latest --notes "$notes

$(gh release view "$tag" --repo $repo --json body --jq .body)"
else
    gh release create "$tag" --repo $repo --target "$(git rev-parse HEAD)" --title "koeyo $number" \
        --latest --notes "$notes" "${assets[@]}"
fi
# The page comes last, when all that it names is there.
rm $out/koeyo-setup.exe $out/update.*
tar -C $out -c --exclude index.html . | ssh $host 'tar -C /var/www/koeyo -x --no-same-permissions'
tar -C $out -c index.html | ssh $host 'tar -C /var/www/koeyo -x --no-same-permissions'
echo "koeyo $number is out (build $KOEYO_BUILD), and https://koeyo.rustychads.com links to it."
