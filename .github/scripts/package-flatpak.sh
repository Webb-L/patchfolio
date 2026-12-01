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

app_id=dev.patchfolio.desktop
runtime_version=26.08
git_version=2.56.1
git_archive=git-$git_version.tar.xz
git_sha256=f0b0bf89264b9bd2e1c640363e7529643989da76281600473c50745cd34a607f

build_dir=$(mktemp -d)
trap 'rm -rf -- "$build_dir"' EXIT
app_dir="$build_dir/app"
payload="$build_dir/payload"
dpkg-deb --extract "$deb" "$payload"
flatpak build-init --arch=x86_64 "$app_dir" "$app_id" \
  org.freedesktop.Sdk org.freedesktop.Platform "$runtime_version"

files="$app_dir/files"
install -Dm755 "$payload/usr/bin/patchfolio" "$files/bin/patchfolio"
mkdir -p "$files/share/applications" "$files/share/doc"
sed "s/^Icon=patchfolio$/Icon=$app_id/" "$payload/usr/share/applications/patchfolio.desktop" \
  > "$files/share/applications/$app_id.desktop"
for icon in "$payload"/usr/share/icons/hicolor/*/apps/patchfolio.png; do
  icon_path=${icon#"$payload/usr/"}
  install -Dm644 "$icon" "$files/${icon_path%/*}/$app_id.png"
done
cp -a "$payload/usr/share/doc/patchfolio" "$files/share/doc/"

# The Platform runtime supplies SSH and shared libraries. Build Git for that same runtime.
curl --fail --silent --show-error --location --retry 3 \
  "https://www.kernel.org/pub/software/scm/git/$git_archive" -o "$build_dir/$git_archive"
printf '%s  %s\n' "$git_sha256" "$build_dir/$git_archive" | sha256sum --check
tar -xJf "$build_dir/$git_archive" -C "$build_dir"
flatpak build --bind-mount="/run/build/git=$build_dir/git-$git_version" "$app_dir" sh -eu -c '
  make -C /run/build/git -j "$(nproc)" prefix=/app \
    NO_RUST=YesPlease NO_TCLTK=YesPlease NO_PERL=YesPlease INSTALL_SYMLINKS=YesPlease install
  make -C /run/build/git/contrib/credential/libsecret
  install -Dm755 /run/build/git/contrib/credential/libsecret/git-credential-libsecret \
    /app/libexec/git-core/git-credential-libsecret
'
install -Dm644 "$build_dir/git-$git_version/COPYING" "$files/share/doc/git/COPYING"
install -Dm644 "$build_dir/$git_archive" "$files/share/doc/git/$git_archive"

flatpak build-finish --command=patchfolio --share=network --share=ipc \
  --socket=wayland --socket=fallback-x11 --socket=ssh-auth --socket=gpg-agent \
  --device=dri --filesystem=host --talk-name=org.freedesktop.secrets "$app_dir"
flatpak build-export "$build_dir/repo" "$app_dir" stable
bundle=patchfolio_${version}_x86_64.flatpak
flatpak build-bundle --arch=x86_64 --runtime-repo=https://flathub.org/repo/flathub.flatpakrepo \
  "$build_dir/repo" "$build_dir/$bundle" "$app_id" stable
mv -- "$build_dir/$bundle" "$(dirname -- "$deb")/"
