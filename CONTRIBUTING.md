# 贡献指南

**简体中文** · [English](CONTRIBUTING.en.md)

欢迎在 Issue 和拉取请求中使用中文或英文。

## 报告问题

请提供 Patchfolio 和 Git 版本、操作系统、复现步骤、实际结果和预期结果。Linux 上请注明 Wayland 或 X11。涉及多个仓库或工作树时，请用临时仓库重现，并在附上日志、补丁或截图前移除凭据及私有路径。安全漏洞请勿用公开 Issue 报告，见 [SECURITY.md](SECURITY.md)。

## 验证改动

按 [README](README.md#从源码运行) 准备工具链。在仓库根目录运行以下检查，持续集成会在每次推送和拉取请求时运行同样的检查。

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Git 集成测试使用 [共享临时仓库夹具](tests/support/mod.rs)。改动 Git 或文件写入时，验证实际受影响的文件、引用或工作树，并覆盖外部变更与失败路径。涉及界面时，核对键盘操作、焦点、简体中文和英文文案，以及窄窗布局。项目结构与命名约定见 [工程规范](PROJECT_STRUCTURE.md)。

## 提交改动

按项目历史使用简短前缀，例如 `fix:`、`feat:`、`docs:`。拉取请求应说明改动目的、验证结果和测试平台。有对应议题时附上链接，有可见界面改动时附截图。
