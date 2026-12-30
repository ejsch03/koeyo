#!/usr/bin/env bash
# Builds koeyo for browsers, and puts it into a folder as a website has it: `app.sh <folder>`. It
# takes the target wasm32-unknown-unknown (rustup target add), wasm-bindgen's program in the
# version that Cargo.lock has (cargo install wasm-bindgen-cli), and wasm-opt, of binaryen, if it's
# there: what it makes is smaller, and faster. (`app.sh <folder> --dev` builds a koeyo that says more
# about what goes wrong, in less time.)
#
# What's new with each build has a folder of its own in there, named by its number, so that
# browsers can keep it forever. All else, they have to ask for each time (see nginx.conf).
set -euo pipefail
cd "$(dirname "$0")/.."
out=$1
target=wasm32-unknown-unknown
target_dir=${CARGO_TARGET_DIR:-target}
profile=release
if [ "${2:-}" = --dev ]; then profile=debug; fi

needed=$(grep -A1 '^name = "wasm-bindgen"$' Cargo.lock | sed -n 's/^version = "\(.*\)"/\1/p')
has=$(wasm-bindgen --version 2> /dev/null | cut -d' ' -f2 || true)
if [ "$has" != "$needed" ]; then
    echo "It takes wasm-bindgen $needed: cargo install --locked wasm-bindgen-cli --version $needed" >&2
    exit 1
fi

KOEYO_BUILD=${KOEYO_BUILD:-$(date +%s)}
export KOEYO_BUILD
version=$(sed -n 's/^version = "\(.*\)"/\1/p' client/Cargo.toml)

# It doesn't tell where it was built.
home=$HOME here=$PWD
if command -v cygpath > /dev/null; then home=$(cygpath -w "$HOME") here=$(cygpath -w "$PWD"); fi
CARGO_ENCODED_RUSTFLAGS=$(printf '%s\x1f' --cfg=web_sys_unstable_apis -Ctarget-feature=+simd128 \
    "--remap-path-prefix=$home=~")--remap-path-prefix=$here=koeyo
export CARGO_ENCODED_RUSTFLAGS
if [ $profile = release ]; then
    cargo build --release --locked --target $target -p koeyo-client
else
    # (With all that's for debuggers, it would be 400 MB.)
    CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_OPT_LEVEL=1 \
        cargo build --locked --target $target -p koeyo-client
fi

files=$out/$KOEYO_BUILD
rm -rf "$files"
mkdir -p "$files"
if [ $profile = release ]; then
    wasm-bindgen --target web --no-typescript --remove-name-section --remove-producers-section \
        --out-dir "$files" --out-name koeyo "$target_dir/$target/$profile/koeyo-client.wasm"
    if command -v wasm-opt > /dev/null; then
        # (Only what rustc uses, too: with all that it knows of, browsers don't take the result.)
        wasm-opt -O3 --mvp-features --enable-simd --enable-bulk-memory --enable-bulk-memory-opt \
            --enable-sign-ext --enable-mutable-globals --enable-nontrapping-float-to-int \
            --enable-reference-types --enable-call-indirect-overlong --enable-multivalue \
            -o "$files/smaller.wasm" "$files/koeyo_bg.wasm"
        mv "$files/smaller.wasm" "$files/koeyo_bg.wasm"
    else
        echo "Without wasm-opt, it's larger than it has to be." >&2
    fi
    if grep -aqiF -e "$home" "$files/koeyo_bg.wasm"; then
        echo "It has paths of this computer in it." >&2
        exit 1
    fi
else
    wasm-bindgen --target web --no-typescript --keep-debug \
        --out-dir "$files" --out-name koeyo "$target_dir/$target/$profile/koeyo-client.wasm"
fi

cp website/app/files/* "$files"
cp noise/src/weights.bin "$files/voices.bin"
cp website/app/{service.js,koeyo.webmanifest} website/icon.svg "$out"
sed "s/{{FILES}}/$KOEYO_BUILD/g" website/app/index.html > "$out/index.html"
icons=$(find "$target_dir/$target/$profile/build" -path '*koeyo-client*' -name icon-full.png -printf '%T@ %h\n' |
    sort -n | tail -1 | cut -d' ' -f2-)
cp "$icons"/icon-*.png "$out"
printf '{"build": %s, "version": "%s"}\n' "$KOEYO_BUILD" "$version" > "$out/build.json"

# For nginx to send as they are (gzip_static).
gzip -9 -k -n "$files"/koeyo_bg.wasm "$files"/koeyo.js
echo "koeyo $version for browsers is in $out (build $KOEYO_BUILD)."
