#!/usr/bin/env bash
set -euo pipefail

deb=$(realpath -- "${1:?请提供 Patchfolio 的 DEB 文件}")
source_dir=${2:-.}
version=$(dpkg-deb --field "$deb" Version)
case $(dpkg-deb --field "$deb" Architecture) in
  amd64) package_arch=x86_64 ;;
  arm64) package_arch=aarch64 ;;
  *) printf 'DEB 架构必须为 amd64 或 arm64。\n' >&2; exit 1 ;;
esac
if [[ $(dpkg-deb --field "$deb" Package) != patchfolio ||
      ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  printf '需要带稳定版本号的 Patchfolio DEB 文件。\n' >&2
  exit 1
fi

build_dir=$(mktemp -d)
trap 'rm -rf -- "$build_dir"' EXIT
mkdir -p "$build_dir/arch" "$build_dir/out"
dpkg-deb --extract "$deb" "$build_dir/payload"

install -Dm644 -- "$source_dir/LICENSE" "$build_dir/payload/usr/share/licenses/patchfolio/LICENSE"

cat > "$build_dir/patchfolio.spec" <<'SPEC'
# The prebuilt ELF is already in its final form. Keep it intact in the RPM.
%global __spec_install_post %{nil}
%global _build_id_links none

Name: patchfolio
Version: %{patchfolio_version}
Release: 1
Summary: Desktop Git history and diff viewer
License: Apache-2.0
Requires: git >= 2.43
Requires: libvulkan.so.1()(64bit)
Requires: libEGL.so.1()(64bit)
Requires: libwayland-client.so.0()(64bit)
Requires: libwayland-egl.so.1()(64bit)

%description
Patchfolio is a desktop Git history and diff viewer.

%install
mkdir -p "%{buildroot}"
cp -R --preserve=mode,timestamps "%{patchfolio_payload}/." "%{buildroot}/"

%files
%defattr(-,root,root,-)
%{_bindir}/patchfolio
%{_datadir}/applications/patchfolio.desktop
%{_datadir}/icons/hicolor/*/apps/patchfolio.png
%dir %{_datadir}/doc/patchfolio
%license %{_datadir}/doc/patchfolio/*.txt
%dir %{_datadir}/licenses/patchfolio
%license %{_datadir}/licenses/patchfolio/LICENSE
SPEC

rpmbuild -bb --target "$package_arch" --define "_topdir $build_dir/rpm" \
  --define "patchfolio_version $version" --define "patchfolio_payload $build_dir/payload" \
  "$build_dir/patchfolio.spec"

printf 'pkgver=%s\narch=(%s)\n' "$version" "$package_arch" > "$build_dir/arch/PKGBUILD"
cat >> "$build_dir/arch/PKGBUILD" <<'PKGBUILD'
pkgname=patchfolio
pkgrel=1
pkgdesc='Desktop Git history and diff viewer'
license=('Apache-2.0')
depends=('git>=2.43' 'glibc>=2.39' gcc-libs libxcb libxkbcommon libxkbcommon-x11
         wayland libglvnd vulkan-icd-loader)
options=('!strip' '!debug')

package() {
  cp -R --preserve=mode,timestamps "$PATCHFOLIO_PAYLOAD/." "$pkgdir/"
  chown -R root:root "$pkgdir"
}
PKGBUILD

(
  cd "$build_dir/arch"
  PATCHFOLIO_PAYLOAD="$build_dir/payload" makepkg --nodeps --nosign \
    "CARCH=$package_arch" PKGEXT=.pkg.tar.zst "PKGDEST=$build_dir/out"
)

rpm="$build_dir/rpm/RPMS/$package_arch/patchfolio-${version}-1.$package_arch.rpm"
arch_package="$build_dir/out/patchfolio-${version}-1-$package_arch.pkg.tar.zst"
if [[ ! -s $rpm || ! -s $arch_package ]]; then
  printf 'RPM 或 Arch 安装包缺失或为空。\n' >&2
  exit 1
fi
mv -- "$rpm" "$arch_package" "$(dirname -- "$deb")/"
