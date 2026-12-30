#!/usr/bin/env bash
# Builds koeyo for Linux, as an AppImage and as a Flatpak, puts them in this version's release on
# GitHub (which it makes, if publish.sh hasn't yet), and puts the page that links to them on the
# website. For Linux on x86-64, with podman, mksquashfs (squashfs-tools), flatpak-builder (and
# Flathub, where it gets what Flatpaks run on), Node.js, and gh logged in.
# `publish-linux.sh --dry-run` leaves the result in target/website-linux.
#
# The AppImage updates itself from update-linux.json, signed like update.json (see publish.sh), of
# the newest release that has one. A Flatpak's user is told when there's a newer one, and shown
# where.
set -euo pipefail
cd "$(dirname "$0")/.."
host=gronk
repo=ejsch03/koeyo
id=com.rustychads.koeyo
out=target/website-linux
stage=target/linux
key="${KOEYO_SIGNING_KEY:-$HOME/.koeyo-publish/update-signing.pem}"
dry=$([ "${1:-}" = --dry-run ] && echo 1 || true)
rust=$(rustc --version | cut -d' ' -f2)
# What starts an AppImage: it mounts the rest, and has all that it needs for that in itself.
runtime=https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
runtime_sha256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d

# The key is the one that clients check updates with. (A dry run may go without.)
if [ -f "$key" ]; then
    ours=$(openssl pkey -in "$key" -pubout -outform DER | tail -c 32 | xxd -p -c 32)
    theirs=$(grep -o '0x[0-9a-f][0-9a-f]' client/src/update.rs | head -32 | sed 's/0x//' | tr -d '\n')
    if [ "$ours" != "$theirs" ]; then
        echo "Clients check updates with another key than $key." >&2
        exit 1
    fi
elif [ -z "$dry" ]; then
    echo "There's no key to sign updates with at $key." >&2
    exit 1
fi

# The release is made of what's on GitHub, and has a version of its own. Windows' koeyo may be in
# it already, if it was made of the same.
number=$(sed -n 's/^version = "\(.*\)"/\1/p' client/Cargo.toml)
tag=v$number
if [ -z "$dry" ]; then
    if [ -n "$(git status --porcelain)" ]; then
        echo "There are changes that aren't committed." >&2
        exit 1
    fi
    if [ "$(git rev-parse HEAD)" != "$(gh api "repos/$repo/commits/main" --jq .sha)" ]; then
        echo "What's here isn't what main is on GitHub: push (or pull) first." >&2
        exit 1
    fi
    if gh release view "$tag" --repo $repo > /dev/null 2>&1; then
        if gh release view "$tag" --repo $repo --json assets --jq '.assets[].name' | grep -qx koeyo-x86_64.AppImage; then
            echo "There's a $tag for Linux already: raise the version in client/Cargo.toml." >&2
            exit 1
        fi
        if [ "$(gh api "repos/$repo/commits/$tag" --jq .sha)" != "$(git rev-parse HEAD)" ]; then
            echo "$tag was made of another commit: raise the version in client/Cargo.toml." >&2
            exit 1
        fi
    fi
fi

# Builds are numbered by when they were made: a newer one is an update.
KOEYO_BUILD=$(date +%s)
export KOEYO_BUILD

# Built on an older system than most, so that it runs on most: with the glibc of Ubuntu 22.04.
# What it's made of is fetched here first, for the build to be offline. It doesn't tell where it
# was built, and has no symbols, as Windows' hasn't.
podman build --quiet -t koeyo-build:"$rust" --build-arg RUST="$rust" website/linux > /dev/null
cargo fetch --locked --target x86_64-unknown-linux-gnu
registry=${CARGO_HOME:-$HOME/.cargo}/registry
flags=$(printf '%s\x1f' -Cstrip=symbols --remap-path-prefix=/src=koeyo)--remap-path-prefix=/usr/local/cargo=~/.cargo
podman run --rm --network=none --security-opt label=disable \
    -v "$PWD:/src" -v "$registry:/usr/local/cargo/registry" -w /src \
    -e KOEYO_BUILD -e CARGO_TARGET_DIR=target/container -e CARGO_ENCODED_RUSTFLAGS="$flags" \
    koeyo-build:"$rust" cargo build --release --locked --offline -p koeyo-client
client=target/container/release/koeyo-client
if grep -aqF -e /usr/local/cargo -e /usr/local/rustup -e /src/client/src/ -e /src/common/src/ -e /src/noise/src/ -e /src/screen/src/ $client; then
    echo "The client has paths of where it was built in it." >&2
    exit 1
fi

# What both are made of: koeyo, what the menus show of it, and the licenses.
rm -rf $out $stage
mkdir -p $out $stage/files
cp website/*.{html,css,svg,webp,jpg} $out
node website/licenses.mjs x86_64-pc-windows-msvc x86_64-unknown-linux-gnu wasm32-unknown-unknown > $out/licenses.txt
files=$stage/files
install -m 755 $client $files/koeyo
cp website/linux/$id.desktop $out/licenses.txt $files
sed -e "s/{{VERSION}}/$number/" -e "s/{{DAY}}/$(date -u +%F)/" \
    website/linux/$id.metainfo.xml > $files/$id.metainfo.xml
icons=$(find target/container/release/build -path '*koeyo-client*' -name koeyo-256.png -printf '%T@ %h\n' | sort -n | tail -1 | cut -d' ' -f2-)
cp "$icons"/koeyo-*.png $files
desktop-file-validate $files/$id.desktop
appstreamcli validate --no-net --pedantic --explain $files/$id.metainfo.xml > /dev/null

# The AppImage: what it shows of itself, and koeyo, which it starts.
app=$stage/AppDir
install -Dm755 $files/koeyo $app/usr/bin/koeyo
install -Dm644 $files/$id.desktop -t $app/usr/share/applications
install -Dm644 $files/$id.metainfo.xml $app/usr/share/metainfo/$id.appdata.xml
install -Dm644 $files/licenses.txt -t $app/usr/share/doc/koeyo
for icon in $files/koeyo-*.png; do
    size=$(basename "$icon" .png)
    size=${size#koeyo-}
    install -Dm644 "$icon" "$app/usr/share/icons/hicolor/${size}x$size/apps/$id.png"
done
ln -s usr/share/applications/$id.desktop $app/$id.desktop
ln -s usr/share/icons/hicolor/256x256/apps/$id.png $app/$id.png
ln -s $id.png $app/.DirIcon
ln -s usr/bin/koeyo $app/AppRun
cache=${XDG_CACHE_HOME:-$HOME/.cache}/koeyo-publish
if ! echo "$runtime_sha256  $cache/runtime-x86_64" | sha256sum --check --status 2> /dev/null; then
    mkdir -p "$cache"
    curl -fsSL -o "$cache/runtime-x86_64" "$runtime"
    echo "$runtime_sha256  $cache/runtime-x86_64" | sha256sum --check --quiet
fi
mksquashfs $app $stage/AppDir.squashfs -root-owned -noappend -quiet -no-progress \
    -comp zstd -Xcompression-level 19 -b 1M -mkfs-time "$KOEYO_BUILD" -all-time "$KOEYO_BUILD"
cat "$cache/runtime-x86_64" $stage/AppDir.squashfs > $out/koeyo-x86_64.AppImage
chmod 755 $out/koeyo-x86_64.AppImage

# The Flatpak, as one file that's installed like a package. It runs on Flathub's runtime, which
# Flatpak gets from there if it hasn't yet.
cp website/linux/$id.yml $stage
flatpak-builder --user --install-deps-from=flathub --force-clean \
    --state-dir=$stage/flatpak-builder --repo=$stage/repo $stage/build $stage/$id.yml
flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
    $stage/repo $out/koeyo.flatpak $id

# What the AppImage updates to.
size=$(stat -c %s $out/koeyo-x86_64.AppImage)
sha256=$(sha256sum $out/koeyo-x86_64.AppImage | cut -d' ' -f1)
printf '{"build": %s, "version": "%s", "file": "koeyo-x86_64.AppImage", "size": %s, "sha256": "%s"}\n' \
    "$KOEYO_BUILD" "$number" "$size" "$sha256" > $out/update-linux.json
if [ -f "$key" ]; then
    openssl pkeyutl -sign -rawin -inkey "$key" -in $out/update-linux.json -out $out/update-linux.sig
    openssl pkey -in "$key" -pubout -out $stage/key.pub
    openssl pkeyutl -verify -rawin -pubin -inkey $stage/key.pub -in $out/update-linux.json \
        -sigfile $out/update-linux.sig > /dev/null
fi
website/page.sh $out "$tag"

[ -n "$dry" ] && exit
# Downloads come from GitHub, and AppImages look for updates there, so from here on they get this
# one. A release that Windows' koeyo is in stays what's newest for Windows; one that it isn't in
# isn't, for Windows' koeyo looks for updates in the newest.
notes="For Linux on 64-bit PCs: install **koeyo.flatpak** (\`flatpak install --user koeyo.flatpak\`), or start **koeyo-x86_64.AppImage**, which updates itself. Sharing and watching screens takes a graphics card of AMD's or Intel's."
assets=($out/koeyo-x86_64.AppImage $out/koeyo.flatpak $out/update-linux.json $out/update-linux.sig $out/licenses.txt)
if gh release view "$tag" --repo $repo > /dev/null 2>&1; then
    gh release upload "$tag" --repo $repo --clobber "${assets[@]}"
    gh release edit "$tag" --repo $repo --notes "$(gh release view "$tag" --repo $repo --json body --jq .body)

$notes"
else
    gh release create "$tag" --repo $repo --target "$(git rev-parse HEAD)" --title "koeyo $number" \
        --latest=false --notes "$notes" "${assets[@]}"
fi
# The page comes last, when all that it names is there.
rm $out/koeyo-x86_64.AppImage $out/koeyo.flatpak $out/update-linux.*
tar -C $out -c --exclude index.html . | ssh $host 'tar -C /var/www/koeyo -x --no-same-permissions'
tar -C $out -c index.html | ssh $host 'tar -C /var/www/koeyo -x --no-same-permissions'
echo "koeyo $number for Linux is out (build $KOEYO_BUILD), and https://koeyo.rustychads.com links to it."
