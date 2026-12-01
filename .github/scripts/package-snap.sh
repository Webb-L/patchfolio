#!/usr/bin/env bash
set -euo pipefail

deb=$(realpath -- "${1:?请提供 Patchfolio 的 amd64 DEB 文件}")
version=$(dpkg-deb --field "$deb" Version)
if [[ $(dpkg-deb --field "$deb" Package) != patchfolio ||
      $(dpkg-deb --field "$deb" Architecture) != amd64 ||
      ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  printf '需要带稳定版本号的 Patchfolio amd64 DEB 文件。\n' >&2
  exit 1
fi

output_dir=$(dirname -- "$deb")
build_dir=$(mktemp -d -- "$output_dir/.patchfolio-snap.XXXXXX")
trap 'rm -rf -- "$build_dir"' EXIT

staging="$build_dir/staging"
dpkg-deb --extract "$deb" "$staging"
desktop="$staging/usr/share/applications/patchfolio.desktop"
shopt -s nullglob
icons=("$staging"/usr/share/icons/hicolor/*/apps/patchfolio.png)
icon=${icons[0]:-}
if [[ ! -x "$staging/usr/bin/patchfolio" || ! -s "$desktop" || ! -s "$icon" ]]; then
  printf 'DEB 文件缺少可执行程序、桌面入口或图标。\n' >&2
  exit 1
fi

install -Dm644 "$icon" "$staging/meta/gui/icon.png"
sed 's#^Icon=.*#Icon=${SNAP}/meta/gui/icon.png#' "$desktop" > "$staging/meta/gui/patchfolio.desktop"
cat > "$staging/meta/snap.yaml" <<SNAP
name: patchfolio
version: '$version'
summary: Desktop Git history and diff viewer
description: Patchfolio is a desktop Git history and diff viewer.
base: core24
confinement: classic
grade: stable
architectures: [amd64]
apps:
  patchfolio:
    command: usr/bin/patchfolio
    common-id: dev.patchfolio.desktop
SNAP

filename="patchfolio_${version}_amd64.snap"
snap pack --filename="$filename" "$staging" "$build_dir"
if [[ ! -s "$build_dir/$filename" ]]; then
  printf 'Snap 安装包缺失或为空。\n' >&2
  exit 1
fi
mv -fT -- "$build_dir/$filename" "$output_dir/$filename"
