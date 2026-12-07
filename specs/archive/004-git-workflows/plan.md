# 实施计划 · Git 桌面工作流扩展

- **Spec Kit 功能** `004-git-workflows`
- **当前 Git 分支** `main`
- **日期** 2026-12-02
- **输入** [Git 桌面工作流扩展规格](spec.md)

## 摘要

按 P1、P2、P3 把八项工作流接入现有仓库操作、历史、文件、冲突和整理页面。Git 层负责固定目标、后台执行、写入协调及结果复读。界面负责范围展示、确认、焦点及本地化反馈。每个阶段可以独立验证和交付。

## 技术上下文

| 项目 | 方案 |
| --- | --- |
| 语言与形态 | 单一 Rust 2024 桌面应用，工具链 1.100.1，系统 Git 2.43+。归档实施使用 GPUI Kit 0.11.0，现行依赖以 [Cargo.toml](../../../Cargo.toml) 为准。 |
| 主要依赖 | 沿用现有 Git 执行器、进程管理、`tempfile`、`sha2`、文件路径保护及 GPUI 组件，使用既有依赖锁。 |
| 存储 | 仓库状态仍取自 Git。窗口保存当前选择、任务进度和 Notes 草稿，临时仓库或文件仅用于安全写入、预检和发布。无需迁移应用设置。 |
| 测试 | 复用 `tests/support/mod.rs` 的隔离 Git 夹具，新增引用移动、外部写入、同名目标、失败后重试的回归。运行现有暂存、恢复、差异和本地化用例。 |
| 平台 | 继承 Linux x86_64 与 ARM64、Windows x64 与 ARM64、macOS arm64。原生验收包括 Wayland、X11、Windows、macOS。 |
| 响应性 | Git 和文件 I/O 在后台进行。大归档与 Bundle 按流写入。持续至少 5 秒的操作仍可键盘导航及读取进度，对已过期的结果按请求和仓库身份丢弃。 |
| 约束 | 原生路径和完整对象 ID 贯通查询、确认与执行，系统 Git 的凭据和签名环境沿用现有边界。写入前锁内复核，涉及引用或文件发布时使用原生的条件写入及无覆盖能力。 |
| 范围 | 三阶段八项工作流，FR-017、FR-018 和 SC-009、SC-010 在每阶段适用。[技术取舍](research.md) |

## 宪章与设计复核

规划前检查发现项目宪章仍是未实例化的模板。按产品、项目结构和功能规格核对，沿用单包、现有责任边界和原生验证要求。[项目宪章](../../../.specify/memory/constitution.md) · [产品基线](../../../PRODUCT.md) · [项目结构](../../../PROJECT_STRUCTURE.md)

设计后复核通过。Git 操作复用 `Worktree` 和 `MutationSelection`，避免重复维护仓库状态。子模块、稀疏检出、备注、引用导入和文件发布分别定义了失败保全及竞争时的判定。所有动作沿用双语、键盘、可见焦点和读屏要求。在应用内协调以外，Git 原生锁、条件引用更新和无覆盖发布各自承担对应的跨进程保护。[数据模型](data-model.md) · [交互契约](contracts/desktop-workflows.md)

## 项目结构

### 规划产物

```text
specs/archive/004-git-workflows/
├── spec.md
├── plan.md
├── research.md
├── data-model.md
├── contracts/desktop-workflows.md
├── quickstart.md
└── checklists/requirements.md
```

### 实施位置

| 位置 | 责任 |
| --- | --- |
| `src/git/mod.rs`、`src/git/repository.rs` | 延伸现有执行、工作树身份、写入协调及刷新边界，提供必要的受控标准输入、输出流和锁组支持。 |
| `src/git/submodules.rs`、`src/git/operations/`、`src/git/history/` | 子模块独立处理父索引和子工作树。二分扩展 `operations.rs` 的原生会话识别及工作树写入保护。序列对比与 Notes 作为历史子模块，复用 `history.rs`、`diff.rs` 的提交验证和固定端点。 |
| `src/git/sparse.rs`、`src/git/bundle.rs`、`src/git/maintenance.rs`、`src/git/export.rs` | 分别承担稀疏规则、Bundle、维护及导出。由 `export.rs` 负责版本归档，并共用从 `saved_changes.rs` 提取的无覆盖发布能力。 |
| `src/ui/repository_actions.rs`、`src/ui/conflicts.rs` | 子模块管理、稀疏检出和二分动作接入相关页面，复用目标、确认、后台进度和恢复状态。 |
| `src/ui/folder/history.rs`、`src/ui/diff.rs`、`src/ui/organization.rs` | 历史接入序列对比和 Notes，整理接入 Bundle、归档与维护。复用现有提交详情导航、对话框和文件选择。 |
| `locales/ui.yml`、`tests/git_workflows.rs` | 简中与英文、可访问名称、真实 Git 夹具及跨工作树回归。解析和并发注入可在模块内验证。 |

## 三阶段实施顺序

| 阶段 | 实施路径 | 通过条件 |
| --- | --- | --- |
| P1 · 日常协作与排查 | 先建立共享的目标复核、取消和测试入口。并行接入索引固定版本的子模块动作、原生手动二分及已固定端点的序列对比。将二分活动、共享引用及子模块变化接入现有刷新粒度。 | FR-001 至 FR-006，SC-001 至 SC-003。双子模块验证未选与脏项保护，二分验证外部接续、跳过及原位恢复，对比验证四类配对和分支移动。 |
| P2 · 工作范围与备注 | 稀疏检出用等价目录规则避开递归清理，验收工作树配置隔离、收窄碰撞及关闭时同名文件。Notes 用私有候选和条件引用发布，验收过期草稿及外部写入保全。 | FR-007 至 FR-010，SC-004、SC-005。两个关联工作树独立，Notes 操作只影响本次目标。 |
| P3 · 交换与维护 | Bundle 和归档先实现同目录无覆盖发布，再接入 Bundle 快照预检、单个新引用确认及固定提交归档。维护在共享仓库及关联工作树协调下执行保守白名单。 | FR-011 至 FR-016，SC-006 至 SC-008。通过离线交换、无覆盖与取消、仓库恢复数据保全、维护冲突阻止。 |

每阶段完成对应场景及 FR-017、FR-018、SC-009、SC-010 验收后交付。计划沿用规格中的 P1 到 P3 顺序，阶段之间没有功能依赖。下一阶段可以提前验证技术边界，交付时分别核对本阶段闭环。[运行与验收](quickstart.md)

## 设计产物

- [技术调研](research.md)
- [数据模型](data-model.md)
- [桌面交互与文件契约](contracts/desktop-workflows.md)
- [快速验收指南](quickstart.md)
