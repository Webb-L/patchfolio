# 第三方声明

下表列出仓库中保留的第三方源码。各组件的上游来源和本地修改记录见对应说明。

| 组件 | 来源与修改 | 许可证原文 |
| --- | --- | --- |
| AccessKit AT-SPI Common 0.19.1 | [本地补丁说明](compat/accesskit-atspi-common/PATCHFOLIO.md) | [MIT](compat/accesskit-atspi-common/LICENSE-MIT) 或 [Apache-2.0](compat/accesskit-atspi-common/LICENSE-APACHE)，另附 [Chromium 声明](compat/accesskit-atspi-common/LICENSE.chromium) |
| GPUI Base 0.11.0 | [本地补丁说明](compat/gpui-base/PATCHFOLIO.md) | [Apache-2.0](compat/gpui-base/LICENSE-APACHE) |
| GPUI Component 0.11.0 | [本地补丁说明](compat/gpui-component/PATCHFOLIO.md) | [Apache-2.0](compat/gpui-component/LICENSE-APACHE) |
| notify 9.0.0 | [本地补丁说明](compat/notify/PATCHFOLIO.md) | [CC0-1.0](compat/notify/LICENSE-CC0) |

`compat/xim-ctext` 是本地转接层，通过 Cargo 引入上游 xim-ctext 0.5.0。上游声明采用 MIT 许可证。[上游 Cargo 清单](https://docs.rs/crate/xim-ctext/0.5.0/source/Cargo.toml)

Linux 打包所用的第三方许可文本位于 `assets/linux-licenses/`，包括 [libXau](assets/linux-licenses/libXau.txt)、[libxcb](assets/linux-licenses/libxcb.txt) 和 [libxkbcommon](assets/linux-licenses/libxkbcommon.txt)。

Windows 安装包和免安装 ZIP 随附 Microsoft Visual C++ 运行库。适用的许可条款及可再分发文件清单见 [Microsoft 的 Visual C++ 再分发说明](https://learn.microsoft.com/zh-cn/cpp/windows/redistributing-visual-cpp-files?view=msvc-170)。

Cargo 依赖及版本见 [Cargo.lock](Cargo.lock)，发布安装包时应以各平台实际随包分发的组件核对声明。
