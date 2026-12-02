# T034 原生验收证据

2026-12-01 对 Patchfolio 0.1.0 进行原生桌面验收。以下记录对应候选源码清单 `314cb4a4` 和修订候选 `d6a818cc`。各平台的验收范围、原始构建记录和候选包位置见[运行与验收指南](../../../specs/archive/001-patchfolio/quickstart.md#原生验收矩阵)。

## Linux

X11 窗口截图、键盘与 Orca 记录来自 `314cb4a4`。键盘操作覆盖仓库重开、提交图分隔条与路径搜索。 [整理窗口](../organize-linux-x11.png) · [Rust 预览](../path-preview-linux-x11.png) · [键盘与会话验收](linux-x11/x11-acceptance.log) · [Orca 播报](linux-x11/x11-orca.txt)

Sway Wayland 的宽窄窗口与英文深色截图来自 `314cb4a4`。修订候选 `d6a818cc` 复验整理、会话恢复和语言切换，Orca 读出了搜索框、提交图分隔条及文件预览。 [整理窄窗](../organize-linux-wayland-narrow.png) · [底部提交图](../graph-bottom-linux-wayland.png) · [英文深色窗口](linux-wayland/wayland-q09-dark-english.png) · [修订候选验收](linux-wayland/wayland-acceptance.log) · [Orca 播报](linux-wayland/wayland-orca.txt)

## Windows

在修订候选 `d6a818cc` 中核对了底部提交图、800×600 中文设置页和文件预览。中文界面中的 NVDA 播报包含「跟随系统」及其切换状态。英文界面的 UI Automation 记录确认 `Settings` 按钮取得键盘焦点，按 NVDA+Tab 后，NVDA 读出英文控件名，并以当前中文配置报告角色与焦点状态。 [底部提交图](../graph-bottom-windows-x64.png) · [中文窄窗](../settings-windows-x64-narrow.png) · [Rust 高亮](windows-x64/preview-rust-en.png) · [纯文本预览](windows-x64/preview-plain-en.png) · [中文播报](windows-x64/nvda-utterances.txt) · [英文控件原始播报](windows-x64/nvda-en-speech-log.txt) · [UI Automation 焦点](windows-x64/focus-en-nvda-uia.json) · [复验与程序校验值](windows-x64/nvda-en-verification.json)

## macOS

从修订候选 `d6a818cc` 的只读 DMG 启动，采集 1440×900 和 800×600 原生窗口及 Rust 高亮。Tab 聚焦「提交图高度」后，↓ 将原生分隔条值从 387.28 调到 403.28，↑ 恢复原值。 [宽窗](../graph-bottom-macos-wide.png) · [窄窗](../graph-bottom-macos-narrow.png) · [Rust 高亮](../path-preview-macos-narrow.png) · [窗口尺寸](macos-arm64/t034-capture.log) · [分隔条键盘日志](macos-arm64/t034-splitter.log)

VoiceOver 字幕先记录了 Patchfolio 窗口与工具栏。重开旁白后，系统字幕读出「返回最近打开的项目」与「切换文件夹（当前为 qa-repo）」，与对应的原生辅助功能焦点一致。复验日志保留成功采样轮次，测试应用退出后旁白保持开启。 [窗口与工具栏字幕](macos-arm64/t034-voiceover-patchfolio.png) · [最近项目字幕](macos-arm64/t034-voiceover-control-recent.png) · [切换文件夹字幕](macos-arm64/t034-voiceover-control-folder.png) · [焦点记录](macos-arm64/t034-voiceover-postrestart.log) · [旁白最终状态](macos-arm64/t034-voiceover-final-state.log)
