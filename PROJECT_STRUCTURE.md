# Patchfolio 项目结构规范

本规范用于创建和维护 Rust 工程。产品范围、界面与交付顺序继续由对应规范定义。[产品范围](PRODUCT.md) · [设计规范](DESIGN.md) · [分期实施计划](specs/archive/001-patchfolio/plan.md)

## Rust 与 Cargo 基线

| 项目 | 约定 |
| --- | --- |
| 包与目标 | 一个 Cargo 包 `patchfolio`，包含桌面二进制目标 `src/main.rs` 和同包内部库目标 `src/lib.rs`。使用 `publish = false`，安装产物通过应用打包发布。 |
| Edition 与解析器 | 在包清单声明 `edition = "2024"`，由 Cargo 采用 resolver 3。格式化沿用 Edition 2024 的默认风格。 |
| 固定开发工具链 | 在 `rust-toolchain.toml` 固定经过验证的稳定补丁版本，使用 `minimal` profile 并声明 `rustfmt` 和 `clippy` 组件。首轮选择 Rust **1.100.1**，为 2026-11-30 核对时的官方稳定版。开发、原生构建与 CI 读取同一配置。 |
| 最低支持版本 | `Cargo.toml` 的 `rust-version` 表示已验证的最低 Rust 版本。GPUI Kit 0.11.0 上游锁定依赖的已知底线为 Rust 1.92。以项目自身 `Cargo.lock` 和三平台构建结果确定并维护 MSRV。 |
| 依赖锁定 | 将 `Cargo.lock` 纳入版本管理，构建、Clippy、测试和打包前构建使用 `--locked`。GPUI Kit 固定 `=0.11.0`，通过其门面使用配套 GPUI。新增依赖须服务于当前功能，按使用场景放入普通、平台特定或开发依赖。 |
| 版本更新 | 工具链、依赖和原生打包工具的版本升级在变更中明确记录，检查锁文件差异并验证受影响平台。 |

[Cargo 布局](https://doc.rust-lang.org/cargo/guide/project-layout.html) · [Rust 2024 解析器](https://doc.rust-lang.org/edition-guide/rust-2024/cargo-resolver.html) · [稳定版清单](https://static.rust-lang.org/dist/channel-rust-stable.toml) · [Rustup 工具链文件](https://rust-lang.github.io/rustup/overrides.html#the-toolchain-file) · [Cargo 锁文件](https://doc.rust-lang.org/cargo/faq.html#why-have-cargolock-in-version-control) · [GPUI Kit 安装要求](https://github.com/longbridge/gpui-kit/blob/v0.11.0/website/docs/installation.md)

## 目录与归属

下图列出实施阶段的目标结构。模块随对应阶段创建，路径沿用现有 Spec Kit 和 Impeccable 约定。

```text
patchfolio/
├── Cargo.toml
├── Cargo.lock
├── rust-toolchain.toml
├── Packager.toml
├── .gitignore
├── src/
│   ├── main.rs
│   ├── lib.rs
│   ├── git/
│   │   ├── mod.rs
│   │   ├── repository.rs
│   │   ├── history.rs
│   │   ├── diff.rs
│   │   ├── changes.rs
│   │   ├── refs.rs
│   │   ├── worktrees.rs
│   │   ├── operations.rs
│   │   └── saved_changes.rs
│   ├── ui/
│   │   ├── mod.rs
│   │   ├── history.rs
│   │   ├── diff.rs
│   │   ├── changes.rs
│   │   └── conflicts.rs
│   └── storage.rs
├── locales/
│   └── ui.yml
├── tests/
│   ├── support/mod.rs
│   ├── history_review.rs
│   ├── staging.rs
│   ├── remotes.rs
│   ├── localization.rs
│   ├── recovery.rs
│   ├── saved_changes.rs
│   └── session.rs
├── docs/design/
├── specs/
│   └── archive/
│       ├── 001-patchfolio/
│       ├── 002-workspace-dashboard/
│       ├── 003-workspace-files/
│       ├── 004-git-workflows/
│       └── 005-release-notifications/
├── .agents/skills/
├── .specify/
├── .impeccable/surfaces/
├── PRODUCT.md
├── DESIGN.md
└── PROJECT_STRUCTURE.md
```

| 位置 | 职责 |
| --- | --- |
| `src/main.rs` | 桌面进程入口，调用同包启动入口并报告启动失败。 |
| `src/lib.rs` | 组合模块并暴露应用启动和集成测试所需的少量接口。 |
| `src/git/mod.rs` | Git 模块入口与公共命令边界。集中启动进程、解析输出、处理错误、发布进度及回收子进程。 |
| `src/git/repository.rs` | 仓库及工作树身份、写入协调、状态复核与外部变动刷新。 |
| `src/git/history.rs`、`src/git/diff.rs`、`src/git/changes.rs` | 历史及固定快照、Git 差异及行数据、工作区状态与局部暂存及提交。 |
| `src/git/refs.rs`、`src/git/worktrees.rs` | 引用及远程同步、工作树拓扑和生命周期。 |
| `src/git/operations.rs`、`src/git/saved_changes.rs` | 进行中的集成操作、三方数据、Git Stash 与补丁读写。 |
| `src/ui/` | GPUI 窗口、视图状态、操作编排、可访问语义及展示模型。提交图绘制、Diff 布局、冲突编辑位于相应视图。 |
| `src/storage.rs` | 系统应用数据目录、设置和搁置数据的安全读写及版本兼容。 |
| `locales/ui.yml` | 应用文案、错误摘要及读屏名称的中英双语资源。 |
| `tests/` | 集成场景和共享测试夹具。实现细节的单元测试与被测模块同址。 |
| `Packager.toml` | cargo-packager 原生分发配置。打包前先完成对应平台的锁定版本构建。 |
| `docs/design/`、`.impeccable/surfaces/` | 参考效果图与界面规范。 |
| `specs/`、`.specify/`、`.agents/skills/` | 需求、阶段任务、验收指南、Spec Kit 基础设施与 Codex 集成。 |

## 依赖方向与代码约定

```text
main → lib → ui
             ├→ git → 系统 Git
             ├→ storage → 系统应用数据目录
             └→ locales → 界面消息资源
```

- Git 模块保留完整对象 ID 和原生路径。由 UI 将稳定的错误类别映射为本地化提示，同时保留去敏后的诊断。Git 和存储模块保持独立于 GPUI 与语言资源。
- 一个用例进入负责其不变量的现有模块。模块默认私有，包内协作用 `pub(crate)` 或更窄的可见性。独立编译的 `tests/*.rs` 通过有明确定义的场景接口调用；解析器、进程实现和竞态细节留在模块内部测试。 [Cargo 测试目标](https://doc.rust-lang.org/cargo/reference/cargo-targets.html#tests)
- 可失败操作返回 `Result` 并保留因果上下文。用 `Path`、`PathBuf` 和 `OsStr` 传递文件路径，展示编码单独处理。输入、文件、Git 输出和子进程退出错误都走可恢复路径。
- 界面线程处理绘制和状态更新。Git I/O、解析及持久化工作移出渲染路径。读任务取消并回收进程，界面仅接收当前查询代次的结果；写操作完成后按 Git 的实际状态刷新。
- 由 Git 层统一复核、协调及串行化写操作。锁定范围分别识别共享仓库和工作树；同时需要两者时，先协调共享仓库，再获取工作树的写入权限。Git 继续提供原生进程锁与应用补丁校验。 [数据模型](specs/archive/001-patchfolio/data-model.md)
- 应用设置及搁置使用系统数据目录。安全落盘与迁移由存储层负责，保留旧数据的可读取或恢复路径。搁置相关流程由应用编排先保存可恢复数据，再执行 Git 写入。
- 平台差异在窗口、系统目录或进程适配处用 `cfg` 和目标专用依赖处理，跨平台业务调用保持统一。实现优先采用安全 Rust；如需原生 FFI，在调用边界记录安全前提及验证。 [Cargo 目标专用依赖](https://doc.rust-lang.org/cargo/reference/specifying-dependencies.html#platform-specific-dependencies)

## 检查与交付

工程就绪后，在根目录运行以下检查。Clippy 覆盖默认发行配置及测试目标，额外的有效平台特性按相应平台检查。项目使用 Git 临时仓库和可控的本地远程，测试应隔离用户 Git 配置、并行可运行并清理夹具。十万提交和读屏等原生用例在相应里程碑执行。

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
cargo packager --release
```

| 原生构建目标 | 安装产物与检查 |
| --- | --- |
| `x86_64-unknown-linux-gnu` | AppImage，分别在 Wayland、X11 验收。 |
| `aarch64-unknown-linux-gnu` | AppImage、DEB、RPM 和 Arch Linux ARM 包，原生安装及启动验收。 |
| `x86_64-pc-windows-msvc` | Windows x64 安装程序，原生安装与启动验收。 |
| `aarch64-pc-windows-msvc` | Windows ARM64 的 NSIS、MSI 和免安装 ZIP，原生安装及启动验收。 |
| `aarch64-apple-darwin` | macOS arm64 DMG，原生装载与启动验收。 |

发布前按阶段验证打开仓库、Git 读写、键盘和读屏。用 `.gitignore` 排除 `target/` 与生成的安装包。临时夹具和用户配置保存在各自运行目录，发布凭据由对应平台安全注入。[运行与验收指南](specs/archive/001-patchfolio/quickstart.md) · [cargo-packager 配置](https://github.com/crabnebula-dev/cargo-packager#configuration)
