# Patchfolio

**简体中文** · [English](README.en.md)

Patchfolio 是面向 Linux、Windows 和 macOS 的桌面 Git 客户端。可以在同一个工作区审阅提交图和文件差异、暂存部分改动，并切换多个仓库与关联工作树。

![Patchfolio 演示工作区的多仓库提交图和并排 Diff](screenshots/0.1.0/history-diff.png)

[查看 0.1.0 截图](screenshots/0.1.0/) · [截图索引（本地浏览）](screenshots/index.html)

## 主要功能

- 筛选提交历史，比较两个版本，按文件查看并排或统一 Diff。
- 按文件、块或行暂存，提交或修订改动，管理分支、标签、远程和工作树。
- 解决 Git 冲突，管理 Stash 和应用内搁置，导入和导出补丁。
- 浏览工作区文件，编辑 UTF-8 文本，查看光标所在行的 Git 作者头像、姓名和修改时间，搜索和替换内容，预览 Markdown。
- 使用简体中文或英文界面，支持键盘导航、读屏以及浅色和深色主题。

提交作者头像从 GitHub 或 Gravatar 加载。普通作者邮箱只用于在本地生成 Gravatar 的 SHA-256 查询值，不会原样发送。离线或找不到图片时显示姓名缩写。

## 安装

运行 Patchfolio 需要 Git 2.43 或更新版本。发布后，可在仓库的 GitHub Releases 页面选择与系统和处理器架构匹配的安装包。

- **Linux x86_64 和 ARM64** 提供 AppImage、DEB、RPM 和 `.pkg.tar.zst`。GitHub 构建的 Linux 包需要 glibc 2.39 或更新版本。给 AppImage 添加执行权限后即可运行。其他格式的安装命令见 [打包与验收指南](specs/archive/001-patchfolio/quickstart.md#github-release-草稿)。
- **Windows x64 和 ARM64** 提供 `.exe` 和 `.msi` 安装程序，也可解压免安装 ZIP 后运行 `patchfolio.exe`。
- **macOS Apple Silicon** 提供 DMG、PKG 和含 `Patchfolio.app` 的 ZIP。打开 DMG 或解压 ZIP 后可将 `Patchfolio.app` 移到「应用程序」，也可运行 PKG 安装。

## 从源码运行

安装 [Rustup](https://rustup.rs/) 和 Git 2.43 或更新版本。Rustup 会按 [rust-toolchain.toml](rust-toolchain.toml) 选择项目工具链。

- **Linux** 支持 x86_64 和 ARM64，可在 Wayland 或 X11 下运行。编译需要 `libxkbcommon-x11` 的开发库，Ubuntu 24.04 的其余构建依赖见 [发布工作流](.github/workflows/release.yml)。
- **Windows** 支持 x64 和 ARM64。安装 Visual Studio Build Tools 的 C++ 桌面开发工具和 Windows SDK，使用对应架构的 MSVC 工具链。
- **macOS** 支持 Apple Silicon。安装 Xcode Command Line Tools。

在仓库根目录执行以下命令。

```sh
git --version
cargo run --locked
```

使用 `cargo build --release --locked` 构建发行版。原生安装包的生成方式见 [打包与验收指南](specs/archive/001-patchfolio/quickstart.md#github-release-草稿)。

## 参与贡献

提交问题报告、测试或代码修改前，请参阅 [贡献指南](CONTRIBUTING.md)。报告安全问题请遵循 [SECURITY.md](SECURITY.md)，不要公开提交 Issue。产品范围和工程结构分别见 [PRODUCT.md](PRODUCT.md) 与 [PROJECT_STRUCTURE.md](PROJECT_STRUCTURE.md)。

## 许可证

Patchfolio 自有代码采用 [Apache License 2.0](LICENSE)。仓库内第三方源码和打包资源沿用各自的许可证，来源与原文见 [第三方声明](THIRD_PARTY_NOTICES.md)。
