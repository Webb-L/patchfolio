# 技术实施计划 · GitHub Releases 新版本提醒

- **Spec Kit 功能** `005-release-notifications`
- **当前 Git 分支** `main`
- **日期** 2026-12-02
- **规格** [GitHub Releases 新版本提醒](spec.md)

## 摘要

在 Patchfolio 进程启动时由首个应用窗口派发一次后台检查，读完官方 GitHub Releases 的公开发布列表。另开的项目窗口不重复检查。将数值最高的正式版与运行版本、已关闭提醒的最高版本比较。符合条件时在首窗底部显示一条可关闭的提醒，用户选择「查看发布」后由系统浏览器打开对应发布页。

## 技术上下文

| 项目 | 方案 |
| --- | --- |
| 语言与平台 | Rust 2024，工具链由 `rust-toolchain.toml` 固定。支持 Linux、Windows 和 macOS 的既有打包目标。 |
| 依赖 | 归档实施复用 GPUI Kit 0.11.0、`serde_json`、`url` 及现有存储工具。将锁内 `gpui-pre-reqwest` 提为直接依赖以提供原生 HTTPS。现行依赖以 [Cargo.toml](../../../Cargo.toml) 为准。 |
| 存储 | 系统应用数据目录内独立保存最高已关闭版本。存储层沿用同目录原子替换和跨进程文件锁，旧设置继续按原格式读取。 |
| 响应性 | 每次启动一轮检查。请求、解析和关闭记录读写在后台执行。延迟至少 5 秒时仍可键盘导航并打开项目。 |
| 发布与界面 | 官方工作流在编译时传入当前发布仓库。请求和浏览器链接均绑定该仓库。双语及可访问性沿用现有资源、主题和控件。 |
| 验证 | Rust 单元测试和临时目录夹具覆盖版本、分页、异常与持久化。按桌面平台原生验收键盘、读屏、主题和 800×600 窗口。 |

实现决策及证据见[技术调研](research.md)。

## 宪章与设计复核

项目宪章仍为模板。规划前和设计后均按仓库指南、工程结构与设计规范复核通过。HTTPS 与版本选择集中在应用内模块。窗口负责编排后台工作和呈现结果，存储层负责原子读写。发布来源属于构建产物，仓库导航与检查各自运行。[项目宪章](../../../.specify/memory/constitution.md) · [仓库指南](../../../AGENTS.md) · [工程结构](../../../PROJECT_STRUCTURE.md) · [设计规范](../../../DESIGN.md)

## 项目结构

### 规划产物

```text
specs/archive/005-release-notifications/
├── spec.md
├── plan.md
├── research.md
├── data-model.md
├── contracts/release-notice.md
├── checklists/requirements.md
├── evidence/
├── quickstart.md
└── tasks.md
```

### 代码归属

| 位置 | 实施职责 |
| --- | --- |
| `src/lib.rs`、`src/release_notifications.rs` | 注册内部模块，解析和比较版本，校验发布来源，读取发布列表并生成可信发布页。 |
| `src/ui/mod.rs`、`src/ui/release_notifications.rs` | 首窗不带项目目标，`Workspace::new` 仅在这一入口派发检查。另开项目窗口时带目标，不派发。首窗状态区呈现结果及查看和关闭操作，沿用弱视图更新和 `cx.open_url`。 |
| `src/storage.rs` | 关闭记录的读取和持久化，以锁保护最大值更新，复用原子 JSON 写入。 |
| `locales/ui.yml` | 简中及英文版本文案、动作和读屏名称。 |
| `.github/workflows/release.yml`、`Cargo.toml`、`Cargo.lock` | 在应用编译步骤注入官方发布仓库，锁定所复用的 HTTPS 客户端。 |

## 实施顺序

| 阶段 | 工作与通过条件 |
| --- | --- |
| 1 · 发布源和版本判断 | 接入编译配置、HTTPS 发布列表和数值比较。用本地夹具验证多页、晚发布的旧版、全部过滤项、超时和分页失败，覆盖 FR-001、FR-002、FR-005 与 SC-001、SC-003 的数据判断。 |
| 2 · 应用提醒和关闭 | 进程启动时由首窗派发单次任务，复用状态条和按钮，接入可信浏览器入口及关闭记录。测新项目窗口不重复检查、同版本跨重启静默、高版本再次提醒及并发关闭时保留较高记录，覆盖 FR-003、FR-004 与 SC-001、SC-002。 |
| 3 · 发行与原生验收 | 复核打包注入值与 Release 草稿的仓库一致，运行锁定构建和回归测试。按指南验证延迟检查、键盘、读屏、语言和主题，覆盖 FR-006 与 SC-003、SC-004。 |

## 设计产物

- [技术调研](research.md)
- [数据与状态模型](data-model.md)
- [发布来源及桌面交互契约](contracts/release-notice.md)
- [运行与验收指南](quickstart.md)
