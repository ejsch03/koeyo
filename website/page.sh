#!/usr/bin/env bash
# Fills in the page in a folder that has what the website is made of: `page.sh <folder> <tag>`.
# What's being published, as <tag>, is in that folder; the other system's koeyo is the newest that
# a release on GitHub has. (For publish.sh and publish-linux.sh, with gh logged in.)
set -euo pipefail
out=$1
tag=$2
repo=ejsch03/koeyo
page=$out/index.html
day() { LC_ALL=C date -d "$1" '+%B %-d, %Y'; }

# One of koeyo's files: where it's downloaded, its version, when it was published, how many MB it
# is, and its SHA-256.
fill() {
    local name=$1 key=$2 release size sha256 published
    if [ -f "$out/$name" ]; then
        release=$tag
        size=$(stat -c %s "$out/$name")
        sha256=$(sha256sum "$out/$name" | cut -d' ' -f1)
        published=now
    else
        # (GitHub lists the newest first.)
        read -r release size sha256 published < <(gh api "repos/$repo/releases?per_page=30" --jq "
            [.[] | select((.draft or .prerelease) | not) | . as \$release | .assets[]
                | select(.name == \"$name\" and .state == \"uploaded\")
                | [\$release.tag_name, .size, (.digest | ltrimstr(\"sha256:\")), \$release.published_at]
                | join(\" \")][0] // \"\"")
        if [ -z "${published:-}" ]; then
            echo "No release on GitHub has $name." >&2
            exit 1
        fi
    fi
    sed -i \
        -e "s|{{$key}}|https://github.com/$repo/releases/download/$release/$name|g" \
        -e "s/{{${key}_VERSION}}/${release#v}/g" \
        -e "s/{{${key}_DATE}}/$(day "$published")/g" \
        -e "s/{{${key}_MB}}/$((size / 1000000))/g" \
        -e "s/{{${key}_SHA256}}/$sha256/g" \
        "$page"
}
fill koeyo-setup.exe WINDOWS
fill koeyo-x86_64.AppImage APPIMAGE
fill koeyo.flatpak FLATPAK

# What changes has its version in its link, for nobody to get an old one from a cache.
version=$(cd "$out" && cat ./*.css ./*.svg ./*.webp ./*.jpg ./*.txt | sha256sum | cut -c1-12)
sed -i "s/{{V}}/$version/g" "$page"
if grep -F '{{' "$page"; then
    echo "The page has more to fill in than there is." >&2
    exit 1
fi
