# 分期实施任务 · Patchfolio

任务按交付阶段与用户故事分组。`[P]` 表示经前置依赖满足后可以并行执行。`[USn]` 指向用户故事。文中代码路径均为计划路径。[规格](spec.md) · [计划](plan.md) · [数据模型](data-model.md) · [交互契约](contracts/desktop-workflows.md) · [验收指南](quickstart.md) · [项目结构规范](../../../PROJECT_STRUCTURE.md)

**实施状态**　Linux 桌面已验收 US1 至 US6，包括冲突恢复、整理与工作树、会话恢复和文件搜索。分发与跨平台结果见[原生验收矩阵](quickstart.md#原生验收矩阵)。勾选表示该任务的实现与对应验证已完成。

## 共同基础

### 工程准备

- [X] T001 通过 `rust-toolchain.toml`、`Cargo.toml` 和 `Cargo.lock` 固定工具链和依赖，使用 Edition 2024 与 GPUI Kit 0.11.0。在 `src/main.rs` 与 `src/lib.rs` 建立同包桌面入口，保持 Linux 两种图形后端，在三平台验证最小窗口可构建启动（FR-022）。
- [X] T002 在 `tests/support/mod.rs` 建立隔离配置、自动回收的真实 Git 仓库与工作树夹具，并在可用环境用 Git 2.43 和当前版本执行。

### Git 边界与通用状态

- [X] T003 在 `src/git/mod.rs` 实现 Git 版本检测、原生参数调用、机器输出、进度、诊断、退出状态和过期读进程的取消回收。沿用凭据和签名环境，避免敏感信息进入错误日志（FR-008、FR-013）。
- [X] T004 在 `src/git/repository.rs` 解析共享仓库、工作树与路径，管理同一工作树写入队列及共享引用协调。实现写前复核 [`MutationSelection.snapshot`](data-model.md#字段约束)，保证 [`Repository.commonGitDir`、`Worktree.gitDir` 与 `Worktree.rootPath`](data-model.md#字段约束) 的边界（FR-001、FR-013）。
- [X] T005 在 `src/git/repository.rs` 合并工作树、索引和引用文件监控通知。命令完成及外部变化使用同一刷新路径，复核数据实际归属（FR-013）。
- [X] T006 在 `src/ui/mod.rs` 建立主窗口、可调分区、深浅主题和按 [`ViewState.viewKey`](data-model.md#字段约束) 恢复的同级入口状态，提供窄窗、焦点和读屏基础。在 `locales/ui.yml` 提供双语资源，同步 Kit 组件语言；用 `src/storage.rs` 保存 [`AppSettings.languagePreference`](data-model.md#字段约束)，支持跟随系统、回退和切换（FR-009 至 FR-012、FR-020、FR-023）。

## 第一阶段 · 日常 Git

### US1 · 从提交图审阅文件差异（P1）

**独立验收**　按 Q01、Q03、Q04 从打开仓库走到两次提交及分支对比，验证拓扑、筛选、续载、键盘和大小窗口。

- [X] T007 [US1] 在 `src/git/worktrees.rs` 与 `src/ui/mod.rs` 实现打开仓库、多仓库和关联工作树切换、路径展示与导航（FR-001）。
- [X] T008 [P] [US1] 在 `src/git/history.rs` 实现引用、作者、日期、路径、关键词筛选、提交详情、文件历史和 Blame，以 [`HistoryQuery.rootCommitIds` 与 `HistoryQuery.generation`](data-model.md#字段约束) 固定分页及查询状态（FR-002、FR-003、FR-013）。
- [X] T009 [P] [US1] 在 `src/git/diff.rs` 读取提交、分支、标签、工作区与暂存区的文件差异，处理重命名和二进制，产出统一及并排行映射；校验 [`Comparison.base`、`Comparison.target` 与 `FileChange.path`](data-model.md#字段约束)（FR-004、FR-005、FR-012）。
- [X] T010 [US1] 在 `src/ui/history.rs` 实现虚拟提交列表、提交关系连线、靠近底部续载、筛选和单条/两条提交键盘选择（FR-002 至 FR-004、FR-011）。
- [X] T011 [US1] 在 `src/ui/diff.rs` 实现变更文件列表、端点比较栏及交换，提供并排、统一、放大审阅、键盘导航与状态语义（FR-004、FR-005、FR-009 至 FR-012）。
- [X] T012 [US1] 在 `tests/history_review.rs` 验证特殊字符路径、嵌套与关联工作树、提交筛选、分支差异、读任务替换和 100,000 条提交固定快照续载；按可访问性契约检查关键语义节点（SC-001 至 SC-004）。

### US2 · 审阅和提交工作区（P1）

**独立验收**　按 Q02 用真实索引验证同文件混合暂存、过期写入、提交与修订。

- [X] T013 [US2] 在 `src/git/changes.rs` 读取暂存与未暂存状态，支持文件、块、行暂存和取消暂存；校验并应用选中补丁，处理新仓库及过期选择（FR-006、FR-013）。
- [X] T014 [US2] 在 `src/git/changes.rs` 实现提交和修订，复核相关 HEAD 与索引，沿用签名及提交配置，处理失败与刷新（FR-007、FR-013）。
- [X] T015 [US2] 在 `src/ui/changes.rs` 接入两类变更、选择粒度、提交与修订，清楚标明作用范围并保留失败后的提交输入（FR-005 至 FR-007、FR-009、FR-012）。
- [X] T016 [US2] 在 `tests/staging.rs` 验证每种选择粒度、同文件混合暂存、外部索引或文件变化、串行写入及提交与修订的结果（SC-003）。

### US3 · 设置仓库和同步引用（P1）

**独立验收**　按 Q05 使用临时远程完成仓库初始化、克隆、分支、远程管理及同步，再触发认证失败。

- [X] T017 [US3] 在 `src/git/repository.rs` 与 `src/ui/mod.rs` 实现初始化及克隆，反馈目标路径、进度与失败，成功后打开仓库（FR-001、FR-008、FR-012）。
- [X] T018 [US3] 在 `src/git/refs.rs` 与 `src/ui/mod.rs` 实现分支、远程地址管理及 Fetch、Pull、Push，并在操作后刷新实际状态（FR-008、FR-013）。
- [X] T019 [US3] 在 `tests/remotes.rs` 使用本地裸仓库及受控认证失败端点验证完整同步、认证诊断和敏感信息处理（SC-005）。

### 第一阶段发布验收

- [X] T020 在 `Packager.toml` 配置 AppImage、Windows 安装程序和 DMG，按原生矩阵验收安装启动、打开仓库及 Git 写入。在 `tests/localization.rs` 验证消息键、插值参数、语言选择与回退。用 Wayland、X11、Windows x64 与 macOS arm64 分别验收语言切换、键盘和读屏，在 `specs/archive/001-patchfolio/quickstart.md` 记录结果（FR-022、FR-023、SC-001、SC-004、SC-005、SC-008）。

## 第二阶段 · 集成与恢复

### US4 · 集成提交并恢复中断操作（P2）

**独立验收**　按 Q06 从应用与外部制造冲突，分别通过三方解决后继续和原生中止。

- [X] T021 [US4] 在 `src/git/operations.rs` 实现合并、变基、交互式变基、Cherry-pick、Revert、Reset 和适用的继续/中止。识别外部进行中的操作，改写前核对实际状态（FR-013、FR-014、FR-015）。
- [X] T022 [US4] 在 `src/git/operations.rs` 解码 [`Conflict.indexStages`](data-model.md#字段约束)，定义三方内容与合并结果，复核当前冲突后安全写入并更新索引（FR-015）。
- [X] T023 [US4] 在 `src/ui/conflicts.rs` 实现操作进度、风险确认、交互式变基顺序与动作编辑、三方合并及继续和中止入口（FR-012、FR-014、FR-015）。
- [X] T024 [US4] 在 `tests/recovery.rs` 验证外部操作识别、三方缺项、冲突继续与中止、取消确认、重启恢复操作状态（SC-006）。

### US5 · 整理临时变更与工作树（P2）

**独立验收**　按 Q07 使用真实仓库整理并恢复改动，分别验证标签、Stash、搁置、补丁及工作树生命期。

- [X] T025 [P] [US5] 在 `src/git/refs.rs` 实现标签管理，在 `src/git/worktrees.rs` 实现工作树创建、锁定、解锁和删除，校验共享仓库约束（FR-016、FR-018）。
- [X] T026 [P] [US5] 在 `src/git/saved_changes.rs` 与 `src/storage.rs` 实现 Stash、变更清单、可恢复搁置与补丁导入导出，确保搁置数据在系统应用数据目录内安全落盘（FR-016、FR-017、FR-020）。
- [X] T027 [US5] 在 `src/ui/mod.rs` 与 `src/ui/changes.rs` 接入整理和工作树操作，反馈受影响路径、锁定、脏状态、失败和恢复动作（FR-016 至 FR-018）。
- [X] T028 [US5] 在 `tests/saved_changes.rs` 验证标签、Stash、搁置与补丁往返、恢复失败时保留数据，核对工作树创建、锁定和删除（SC-006）。

## 第三阶段 · 桌面工作流

### US6 · 恢复审阅桌面（P3）

**独立验收**　按 Q08 在调整布局后重启并恢复工作上下文，找到历史与路径结果并打开高亮预览。

- [X] T029 [US6] 在 `src/storage.rs` 的现有应用设置中安全保存和读取最近使用的仓库、筛选及布局，沿用先前的应用数据目录（FR-019、FR-020）。
- [X] T030 [US6] 在 `src/ui/mod.rs` 与 `src/ui/history.rs` 实现提交图在主区与底部面板间切换，恢复会话和缺失工作树状态（FR-019）。
- [X] T031 [US6] 在 `src/git/history.rs`、`src/ui/history.rs` 与 `src/ui/diff.rs` 接入历史与路径搜索、结果导航、语法高亮及纯文本回退（FR-021）。
- [X] T032 [US6] 在 `tests/session.rs` 验证保存与恢复，按 Q08 验证搜索、图位切换和文件预览（SC-007）。

## 全阶段回归与交付

- [X] T033 在 `specs/archive/001-patchfolio/quickstart.md` 按发布阶段记录真实仓库夹具、十万提交、双语和原生矩阵验收结果。确认 AppImage、Windows 安装程序与 DMG，按公开发布需要接入签名及公证（FR-022、FR-023、SC-001 至 SC-008）。
- [X] T034 按实机截图和焦点、读屏结果校准 `DESIGN.md` 的主题、布局与组件说明，记录两种 Linux 后端及 Windows、macOS 的验收证据（SC-001、SC-004）。

T034 已记录四个原生环境的窗口截图、键盘焦点和读屏证据。Windows 补验了英文控件 NVDA 播报。macOS 补验了宽窄窗口、分隔条键盘操作和 Rust 高亮，并记录了 VoiceOver 对候选窗口、工具栏及两个按钮的实际播报。 [设计验收](../../../DESIGN.md#原生窗口证据) · [T034 证据索引](../../../docs/design/t034/README.md)

## 依赖与执行顺序

- T001 先于应用集成，T002 先于真实仓库测试；T003–T006 提供故事共享的执行和 UI 基础。
- 各故事新增的应用文案随功能进入双语消息资源，发布前验收该阶段新增流程。
- 第一阶段先完成 US1，以打开仓库、提交图和 Diff 对比验收早期版本。US2 复用 Diff 与工作树写入基础，US3 复用导航，共同完成首版后执行 T020。
- 第二阶段接入 US4、US5，复用第一阶段读写边界。US5 的标签与工作树服务（T025）及搁置与补丁服务（T026）可并行，随后统一接入 UI。
- 第三阶段 US6 复用历史和会话状态，使用第二阶段数据目录；每轮发布执行相应的 Q 案例和原生矩阵。
- US1 可在 T007 与共用边界就绪后并行实现历史读取 T008 与差异读取 T009，再接入提交图和 Diff。
