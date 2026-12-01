#!/usr/bin/env bash
set -euo pipefail

: "${RELEASE_TAG:?}" "${RELEASE_COMMIT:?}" "${GITHUB_REPOSITORY:?}" "${GH_TOKEN:?}"

version=${RELEASE_TAG#v}
packages=(
  "release-assets/patchfolio-linux-x64/patchfolio_${version}_x86_64.AppImage"
  "release-assets/patchfolio-linux-x64/patchfolio_${version}_amd64.deb"
  "release-assets/patchfolio-linux-x64/patchfolio-${version}-1.x86_64.rpm"
  "release-assets/patchfolio-linux-x64/patchfolio-${version}-1-x86_64.pkg.tar.zst"
  "release-assets/patchfolio-linux-arm64/patchfolio_${version}_aarch64.AppImage"
  "release-assets/patchfolio-linux-arm64/patchfolio_${version}_arm64.deb"
  "release-assets/patchfolio-linux-arm64/patchfolio-${version}-1.aarch64.rpm"
  "release-assets/patchfolio-linux-arm64/patchfolio-${version}-1-aarch64.pkg.tar.zst"
  "release-assets/patchfolio-windows-x64/patchfolio_${version}_x64-setup.exe"
  "release-assets/patchfolio-windows-x64/patchfolio_${version}_x64_en-US.msi"
  "release-assets/patchfolio-windows-x64/patchfolio_${version}_x64-portable.zip"
  "release-assets/patchfolio-windows-arm64/patchfolio_${version}_arm64-setup.exe"
  "release-assets/patchfolio-windows-arm64/patchfolio_${version}_arm64_en-US.msi"
  "release-assets/patchfolio-windows-arm64/patchfolio_${version}_arm64-portable.zip"
  "release-assets/patchfolio-macos-arm64/Patchfolio_${version}_aarch64.dmg"
  "release-assets/patchfolio-macos-arm64/Patchfolio_${version}_aarch64.pkg"
  "release-assets/patchfolio-macos-arm64/Patchfolio_${version}_aarch64.app.zip"
)
for package in "${packages[@]}"; do
  if [[ ! -f $package || ! -s $package ]]; then
    printf '发布附件 %s 缺失或为空。\n' "$package" >&2
    exit 1
  fi
done

repository="repos/$GITHUB_REPOSITORY"
tag_commit=$(gh api "$repository/commits/refs/tags/$RELEASE_TAG" --jq '.sha')
if [[ $tag_commit != "$RELEASE_COMMIT" ]]; then
  printf '标签 %s 已指向其他提交，预期 %s，实际 %s。\n' "$RELEASE_TAG" "$RELEASE_COMMIT" "$tag_commit" >&2
  exit 1
fi

releases="$repository/releases"
# 发布列表会返回有权限读取的草稿，按标签查询的接口只保证返回正式版本。
matching=$(gh api --paginate --slurp "$releases?per_page=100" |
  jq -c --arg tag "$RELEASE_TAG" '[.[][] | select(.tag_name == $tag)]')

if jq -e 'any(.[]; .draft == false)' <<< "$matching" > /dev/null; then
  printf '%s 已发布，跳过附件上传。\n' "$RELEASE_TAG"
  exit 0
fi

case $(jq 'length' <<< "$matching") in
  0)
    release_id=$(gh api --method POST "$releases" \
      -f tag_name="$RELEASE_TAG" -f target_commitish="$RELEASE_COMMIT" -f name="$RELEASE_TAG" \
      -F draft=true -F generate_release_notes=true --jq '.id')
    ;;
  1) release_id=$(jq -r '.[0].id' <<< "$matching") ;;
  *)
    printf '%s 存在多份 Release 草稿，无法确定附件上传目标。\n' "$RELEASE_TAG" >&2
    exit 1
    ;;
esac

for package in "${packages[@]}"; do
  release=$(gh api "$releases/$release_id")
  if jq -e '.draft == false' <<< "$release" > /dev/null; then
    printf '%s 已发布，停止上传附件。\n' "$RELEASE_TAG"
    exit 0
  fi
  if jq -e --arg commit "$RELEASE_COMMIT" '
    (.target_commitish // "") as $target | ($target | test("^[0-9a-f]{40}$")) and $target != $commit
  ' <<< "$release" > /dev/null; then
    printf '%s 的草稿对应其他提交，停止上传附件。\n' "$RELEASE_TAG" >&2
    exit 1
  fi

  name=${package##*/}
  asset=$(jq -c --arg name "$name" 'first(.assets[] | select(.name == $name)) // null' <<< "$release")
  if jq -e '.state == "uploaded" and .size > 0' <<< "$asset" > /dev/null; then
    continue
  fi
  if jq -e '.state == "starter" and .size == 0' <<< "$asset" > /dev/null; then
    # GitHub 上传失败时可能留下 starter 空附件，清理后即可重试。
    asset_id=$(jq -r '.id' <<< "$asset")
    gh api --method DELETE "$releases/assets/$asset_id" --silent
  elif [[ $asset != null ]]; then
    printf '同名附件 %s 的状态异常。\n' "$name" >&2
    exit 1
  fi

  upload_url=$(jq -er '.upload_url | split("{")[0]' <<< "$release")
  uploaded=$(gh api --method POST "$upload_url?name=$name" \
    --header 'Content-Type: application/octet-stream' --input "$package")
  if ! jq -e --arg name "$name" --argjson size "$(wc -c < "$package")" \
    '.state == "uploaded" and .name == $name and .size == $size' <<< "$uploaded" > /dev/null; then
    printf '附件 %s 的上传结果异常。\n' "$name" >&2
    exit 1
  fi
done

printf 'Release 草稿已就绪 %s\n' "$(jq -r '.html_url' <<< "$release")"
