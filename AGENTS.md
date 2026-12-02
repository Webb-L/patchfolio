# Repository Guidelines

Patchfolio 是用 Rust 和 GPUI Kit 构建的跨平台 Git 桌面应用。

## 项目结构

- `src/main.rs` 是程序入口，`src/lib.rs` 组织应用模块。`src/ui/` 负责桌面界面，`src/git/` 封装系统 Git，`src/files/` 实现工作区文件操作，`src/storage.rs` 管理持久化。
- `tests/` 存放集成测试，共享夹具位于 `tests/support/mod.rs`。`assets/` 存放应用资源，`locales/ui.yml` 存放中英文界面文案。需求和验收步骤见 `specs/`，界面规范见 [DESIGN.md](DESIGN.md)。
- `compat/` 存放通过 `Cargo.toml` 的 `[patch.crates-io]` 引入的兼容性补丁。

## 构建与开发

使用 `rust-toolchain.toml` 固定的 Rust 工具链和 Git 2.43 或更新版本。Linux 原生构建依赖可参考 [发布工作流](.github/workflows/release.yml)。

| 命令 | 用途 |
| --- | --- |
| `cargo run --locked` | 在本机启动桌面应用 |
| `cargo build --release --locked` | 构建发行版二进制文件 |
| `cargo test --locked` | 运行单元测试和集成测试 |
| `cargo fmt --all -- --check` | 检查 Rust 格式 |
| `cargo clippy --locked --all-targets -- -D warnings` | 检查应用及测试目标，将警告视为错误 |

## 编码约定

遵循 Rust 2024 的默认 rustfmt 风格，使用四空格缩进。模块、函数和变量使用 `snake_case`，类型和 trait 使用 `UpperCamelCase`。文件操作保留原生路径类型，应用文案和读屏名称写入 `locales/ui.yml`。

## 性能与响应性

- **后台任务**。Git 和文件 I/O 及相关解析在后台执行。切换查询或仓库时取消过期读取并回收子进程，只接收当前请求的结果。Git 工作流扩展的 SC-009 用持续至少 **5 秒**的操作验收，期间仍可用键盘导航并读取当前进度。[工程规范](PROJECT_STRUCTURE.md#依赖方向与代码约定)
- **历史与 Diff**。用 **100,000 条提交**验收打开、筛选和续载。窗口保持可操作，固定浏览基准下跨页顺序正确且无重复、无遗漏。历史使用分页和虚拟滚动，Diff 按需加载。[历史验收 Q04](specs/archive/001-patchfolio/quickstart.md#阶段一--日常-git)
- **文件浏览与搜索**。首屏只加载一层目录。用至少 **10,000 个文件**验收搜索，扫描中可导航、取消或切换范围，切换后只显示当前查询的结果。[文件页规格 SC-003](specs/archive/003-workspace-files/spec.md#成功标准) · [实施计划](specs/archive/003-workspace-files/plan.md)
- **界面过渡**。菜单和侧栏开合动画目标为 **150–200 毫秒**，系统启用减少动态效果时直接切换。分页和刷新保留滚动位置与焦点。[设计规范](DESIGN.md#elevation--depth)

影响性能的改动应在相同平台、构建模式和夹具下记录前后耗时，注明测量起止点。十万提交夹具的历史首批记录为 **294–327 毫秒**，测量的是后台首批数据交付，可用于同条件回归对比。[实测记录](specs/archive/001-patchfolio/quickstart.md#已验证的工程基础)

## 数据安全与界面验收

- Git 写入前复核用户确认的目标与关键状态，拒绝过期目标，由 Git 层协调写入并在完成后刷新实际状态。部分暂存、替换等操作须保留未选内容，诊断日志须移除凭据。[工程规范](PROJECT_STRUCTURE.md#依赖方向与代码约定) · [Git 验收标准](specs/archive/001-patchfolio/spec.md#成功标准)
- 界面优先复用 GPUI Kit 组件。改动核心流程时，核对受影响平台上的键盘、焦点和读屏，覆盖简中与英文、深浅主题及 **800×600** 窄窗。文字对比度至少 **4.5:1**，焦点轮廓与必要控件边框至少 **3:1**。[设计规范](DESIGN.md) · [桌面验收 SC-007](specs/archive/003-workspace-files/spec.md#成功标准)

## 测试约定

使用 Rust 内置的 `#[test]`。单元测试与被测模块同址，集成测试按场景放在 `tests/`。用描述预期行为的 `snake_case` 命名测试。Git 用例复用隔离的临时仓库夹具。可用 `cargo test --locked --test fixtures` 单独运行夹具测试。

## 提交与拉取请求

沿用提交历史中的类型前缀和简短中文描述，例如 `fix: 在标题栏名称左侧显示应用图标`。在拉取请求中说明改动、影响和验证结果，有对应议题或规格时附上链接。界面改动附截图，并注明验收平台。
