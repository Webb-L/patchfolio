# 实施任务 · GitHub Releases 新版本提醒

- **功能编号** `005-release-notifications`
- **输入** [功能规格](spec.md) · [实施计划](plan.md) · [技术调研](research.md) · [数据模型](data-model.md) · [发布与交互契约](contracts/release-notice.md) · [验收指南](quickstart.md)
- **格式** `Tnnn` 为任务编号，`[USn]` 标识用户故事，`[P]` 表示该任务可在前置任务完成后与同批任务并行。代码路径以仓库根目录为准。
- **归档说明** 勾选项对应原交付；后补的项目多窗口检查方式见验收指南，不代表该场景已补验。

## 工作阶段 1 · 准备

- [X] T001 [P] 在 `Cargo.toml` 将锁内 `gpui-pre-reqwest` 提为直接依赖，采用调研确定的版本及特性。更新 `Cargo.lock` 并复核锁文件差异。[HTTPS 客户端与失败处理](research.md#https-客户端与失败处理)
- [X] T002 [P] 在 `.github/workflows/release.yml` 为所有平台的应用编译步骤注入 `PATCHFOLIO_RELEASE_REPOSITORY`，核对其与 `.github/scripts/draft-release.sh` 使用的仓库身份同源。落实 `发布仓库.owner/repo` 的构建来源。[数据模型](data-model.md) · [官方发布来源](research.md#官方发布来源)

## 工作阶段 2 · 共同基础

- [X] T003 在 `src/lib.rs` 注册内部模块，在 `src/release_notifications.rs` 实现版本解析、数值排序及官方仓库身份校验，生成对应标签的官方发布页。落实 `发布仓库.owner/repo`、`版本.当前版本`、`版本.发布版本`、`提醒.已验证版本` 和 `提醒.从固定仓库身份构造的发布页` 的校验与生成规则。[数据模型](data-model.md) · [发布与交互契约](contracts/release-notice.md)

## 工作阶段 3 · US1 启动时获知新版本（P1）

**目标** 用户在启动后收到较新正式版的提醒，可打开对应发布页或关闭本次提醒。

**独立验收** 按 SC-001 以 `0.1.9` 启动，接收包含晚发布旧版和更高预发布的夹具，确认只显示一条 `0.1.10` 提醒，激活一次「查看发布」即打开对应页面。按 SC-003 验证检查失败时无提醒，等待期间仍可打开本地项目。

- [X] T004 [P] [US1] 在 `src/release_notifications.rs` 实现匿名 HTTPS 分页读取、共享截止时间及响应体积上限。落实 `发布条目.tag_name`、`发布条目.draft` 和 `发布条目.prerelease` 的筛选规则。仅在完整读取后比较最高正式版与当前运行版本，任何页失败时舍弃整轮结果。用同址 `release_notifications` 夹具覆盖多页、数值排序、过滤项、无效来源或运行版本、同版或旧版、空结果、限流、超时和第二页失败。FR-001、FR-002、FR-005，SC-001、SC-003。[数据模型](data-model.md) · [发布列表契约](contracts/release-notice.md#github-发布列表) · [验收指南](quickstart.md)
- [X] T005 [P] [US1] 在 `locales/ui.yml` 补齐含版本号的提醒文案和「查看发布」「关闭」操作名称，覆盖简体中文和英文。关闭操作优先复用现有文案。FR-003、FR-006。[应用内提醒契约](contracts/release-notice.md#应用内提醒)
- [X] T006 [US1] 在 `src/ui/mod.rs` 和 `src/ui/release_notifications.rs` 由 `Workspace::new` 在首窗派发一次后台检查，以弱视图回投，窗口关闭后丢弃回调。用窗口底部的 `StatusBar` 和可聚焦按钮显示 `提醒.已验证版本`，保留原有焦点、滚动位置和 Git 反馈。用户激活「查看发布」时才用 `cx.open_url` 打开 `提醒.从固定仓库身份构造的发布页`。关闭本次提醒后，切换项目或重绘时保持关闭。后续项目窗口不派发检查，不继承提醒。FR-001、FR-003、FR-005、FR-006，SC-001、SC-003、SC-004。[数据模型](data-model.md) · [应用内提醒契约](contracts/release-notice.md#应用内提醒)

## 工作阶段 4 · US2 关闭已知版本的提醒（P2）

**目标** 关闭提醒后记住最高已关闭版本，后续启动只提示高于该版本且高于运行版本的正式版。

**独立验收** 按 SC-002 在隔离用户数据目录中关闭 `0.1.10`，重启两次保持静默。把发布夹具提高到 `v0.1.11` 后重启，只显示一条 `0.1.11` 提醒。

- [X] T007 [P] [US2] 在 `src/storage.rs` 采用独立 JSON 文件实现 `关闭记录.highestDismissedVersion`，处理文件缺失、无效及读取错误。关闭时在跨进程锁内重读记录、合并最大值并原子写入。以同址 `release_notifications` 测试和临时目录覆盖重读、并发不同版本的关闭、失败保留原记录及旧设置可读。FR-004，SC-002。[数据模型](data-model.md) · [验收指南](quickstart.md)
- [X] T008 [P] [US2] 在 `locales/ui.yml` 为关闭记录写入失败补齐简体中文和英文的可重试提示。FR-006。[应用内提醒契约](contracts/release-notice.md#应用内提醒)
- [X] T009 [US2] 在 `src/ui/release_notifications.rs` 接入 `关闭记录.highestDismissedVersion` 的后台读取和写入。在 T004 判定有高于运行版的发布后，只提示高于已关闭版本的结果。关闭前核对当前提醒目标，合并同一提醒的重复激活。写入成功才移除提醒，并在焦点仍位于提醒内时恢复到可用控件。失败时保留提醒及重试入口，查看发布仍只打开浏览器。FR-002、FR-003、FR-004、FR-005，SC-002、SC-004。[数据模型](data-model.md) · [应用内提醒契约](contracts/release-notice.md#应用内提醒)

## 工作阶段 5 · 共同回归与发行验收

- [X] T010 依据 `Cargo.toml` 执行锁定发行构建、Rust 格式检查、聚焦 `release_notifications` 的库测试、全量测试及锁定 Clippy。确认新用例被筛选命令执行，将环境和结果写入 `specs/archive/005-release-notifications/quickstart.md`。[自动验证](quickstart.md#自动验证)
- [X] T011 按 `specs/archive/005-release-notifications/quickstart.md` 进行原生验收并记录平台、结果和未验项。用基准版本为 `0.1.9` 的隔离夹具覆盖浏览器入口、同版两次重启后再检查更高版本，以及至少 5 秒延迟期间的键盘导航。分别在 Linux Wayland、Linux X11、Windows 和 macOS 验证 800×600 下的两种语言、两种主题、焦点、读屏和对比度。SC-001 至 SC-004。[原生桌面验收](quickstart.md#原生桌面验收)
- [X] T012 用 Mock 验证发行联调。执行 `.github/workflows/release.yml` 的编译步骤和 `.github/scripts/draft-release.sh`，核对五个打包目标的仓库注入与模拟草稿归属一致。用含提醒功能的较早版本本地发行包，走真实 HTTPS、提醒及浏览器入口，验证 Mock 发布列表和发布页。将仓库、版本、产物和结果写入 `specs/archive/005-release-notifications/quickstart.md`。SC-001。[发行联调](quickstart.md#发行联调)

## 依赖和执行顺序

| 范围 | 顺序 |
| --- | --- |
| 准备与基础 | T001 与 T002 可并行。两项完成后执行 T003。 |
| US1 · 启动提醒 | T003 完成后，T004 的请求与夹具和 T005 的双语文案可并行。随后执行 T006。 |
| US2 · 跨重启抑制 | T006 完成后，T007 的独立存储和 T008 的失败提示可并行。随后执行 T009，接入 US1 的既有提醒。 |
| 交付 | T009 → T010 → T011 → T012。T012 使用 Mock 发布仓库和本地发行包。 |

## 实施策略

1. 完成 T001 至 T006 后可独立演示启动提醒、查看发布和本次关闭。跨重启抑制的验收安排在 US2。
2. 完成 T007 至 T009 后，用同版重启与更高版本两个场景独立验收关闭记录。
3. 交付前核对自动回归、各原生环境和发行 Mock 联调，记录各项实际结果。
