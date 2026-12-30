#!/usr/bin/env bash
# Builds koeyo for browsers (see app.sh for what that takes), and puts it on the website, under
# /app/. Pages that are open notice, and load it once nobody looks at them.
# `publish-web.sh --dry-run` leaves the result in target/website-app.
#
# Servers have to take browsers for it to be of use to anyone: see "In a browser" in the README.
set -euo pipefail
cd "$(dirname "$0")/.."
host=gronk
repo=ejsch03/koeyo
out=target/website-app
# How many builds stay there: whoever has an older page open still needs what belongs to it.
kept=3

if [ "${1:-}" != --dry-run ]; then
    if [ -n "$(git status --porcelain)" ]; then
        echo "There are changes that aren't committed." >&2
        exit 1
    fi
    if [ "$(git rev-parse HEAD)" != "$(gh api "repos/$repo/commits/main" --jq .sha)" ]; then
        echo "What's here isn't what main is on GitHub: push (or pull) first." >&2
        exit 1
    fi
fi

# (As in publish.sh, it's numbered after the newest one, whatever the clock says.)
KOEYO_BUILD=$(date +%s)
newest=$(curl -sfL https://koeyo.rustychads.com/app/build.json | sed -n 's/.*"build": *\([0-9]*\).*/\1/p' || true)
if [ -n "$newest" ] && [ "$KOEYO_BUILD" -le "$newest" ]; then
    KOEYO_BUILD=$((newest + 1))
fi
export KOEYO_BUILD
rm -rf $out
mkdir -p $out
website/app.sh $out

[ "${1:-}" = --dry-run ] && exit
# What names the new files comes when they're there.
last=(--exclude ./index.html --exclude ./build.json)
ssh $host 'mkdir -p /var/www/koeyo/app'
tar -C $out -c "${last[@]}" . | ssh $host 'tar -C /var/www/koeyo/app -x --no-same-permissions'
tar -C $out -c ./index.html ./build.json | ssh $host 'tar -C /var/www/koeyo/app -x --no-same-permissions'
ssh $host "cd /var/www/koeyo/app && ls -d [0-9]*/ | sort -rn | tail -n +$((kept + 1)) | xargs -r rm -r --"
echo "https://koeyo.rustychads.com/app/ is build $KOEYO_BUILD."
