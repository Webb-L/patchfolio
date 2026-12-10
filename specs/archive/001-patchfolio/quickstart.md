# 运行与验收指南 · Patchfolio

本指南记录各阶段的验收步骤和已取得的验证结果。

## 已验证的工程基础

2026-11-30，T002 的 `tests/fixtures.rs` 在 Linux 上用 Rust 1.100.1 和独立 Cargo 测试工程运行。Git 2.43.0、2.56.1 各通过 5 项测试，覆盖关联工作树的独立索引、配置隔离、特殊路径参数、仓库发现边界和临时目录回收。该用例在根工程的运行命令为 `cargo test --locked --test fixtures`。

同日，T003 的 Git 命令、诊断和取消测试在两个 Git 版本通过。T009 在根工程以 `cargo test --locked --test diff_review` 分别通过 6 项测试，覆盖固定引用、比较方向、二进制重命名、首个提交与合并提交、关联工作树冲突及带非 UTF-8 字节的路径。单条审阅默认以第一父提交为基准，首个提交以空树为基准。用户可显式选择另一父提交对比。

T004、T005 在 Linux 的 Git 2.43.0 和 2.56.1 均通过 `cargo test --locked --lib git::repository` 的 5 项测试，包括关联与失联工作树发现、过期写入拒绝、共享引用写锁顺序，以及外部 HEAD、文件和索引变化的通知归属。窗口中的自动刷新随 US1 验收，Windows 与 macOS 的原生通知随平台矩阵验收。

T001、T006、T007 的桌面验证使用 Fedora 45 x86_64、Rust 1.100.1、GPUI Kit 0.11.0 和 Git 2.56.1。同一可执行文件在 GNOME Wayland 和 X11（Xvfb 软件渲染）上成功启动。Wayland 核对了空仓库、双语切换和 AT-SPI 读出的分支名。X11 在 1440×900、800×600 及 150% 缩放下核对了导航、焦点、分隔条和设置恢复，还用系统目录选择器依次打开两个同名的独立仓库，按完整路径往返三次，分支名和 HEAD 均与对应仓库一致。关联工作树切换亦已通过。原生读屏语音、安装产物及 Windows、macOS 启动继续按原生验收矩阵检查。

T008 在两个 Git 版本均通过 5 项历史测试。十万提交夹具以 128 条为一页，首批到达后移动原分支，完整提交顺序和筛选结果仍与固定根对象的 Git 遍历一致。独立测试工程实测首批约 294–327 毫秒，该数值衡量后台数据交付。根工程在 Git 2.56.1 上通过全量 33 项测试及全目标严格 Clippy；窗口滚动和绘制另按 Q04 验收。

T012 的跨模块回归可用 `cargo test --locked --test history_review history_selection_keeps_file_and_ordered_diff_endpoints_when_the_branch_moves -- --exact` 重跑，已验证分支移动后的旧选择、文件和交换方向。Q01 在隔离的 X11 会话从嵌套仓库和关联工作树的子目录打开，英文 1440×900 与中文 800×600 下均读到正确的分支和 HEAD，窄窗按 Esc 后焦点返回仓库按钮。

主窗口接入提交图和 Diff 后，在英文 1440×900 的 X11 窗口完成了 Q03 的普通键盘路径。从打开仓库按钮按 Tab 进入提交图，Enter 选定提交，Shift+Enter 加选第二条，Tab 进入文件列表后激活第二个文件，再用键盘交换。AT-SPI 读到的焦点、选中、父关系、端点完整 ID 和增删行均与仓库一致。复验键盘可达性时从窗口现有焦点按 Tab，保留真实用户的导航顺序。

中文 800×600 窗口也通过同一路径。窄窗自动使用统一 Diff，键盘从「文件」按钮进入列表，选择文件或按 Esc 后焦点均回到该按钮。交换后，两端的完整提交 ID 互换，第一行的中文增删名称与内容一起翻转。

T011 在 X11 和 Wayland 的主窗口都通过了文件及 Diff 交互。12,000 行文件在测试窗口中同时挂载 19 个可访问表行，按 End 可到达并读出末行。切换文件会回收已过期的读取进程。纯重命名、二进制、含非 UTF-8 字节的路径和未合并文件均在真实仓库中核对。Git 2.43.0、2.56.1 各通过 19 项库测试、6 项差异测试和 3 项本地化测试。[英文宽窗并排 Diff](../../../docs/design/history-review-linux-wide.png) · [中文窄窗统一 Diff](../../../docs/design/history-review-linux-narrow.png)

Q04 的原生窗口测试使用十万条提交。首次加载 128 条，按 End 触发续载至 256 条，再按 Down、Enter 选中下一页首条记录。外部 Git 将活动分支移至无父提交的新根后，窗口自动更新为一条新记录，旧页消失。此次构建的整包 37 项测试与 `cargo clippy --locked --all-targets -- -D warnings` 均通过。

T010 的 X11 实测覆盖五类条件组合筛选、合并提交的两个父 ID、切换关联工作树后的筛选恢复。在十万提交夹具中，首批加载 128 条时 AT-SPI 只暴露 10 个可见提交行，第二页加载后更换筛选可得到唯一预期提交。Wayland 主窗口也通过追加比较、交换端点和外部引用更新。

FR-002、FR-003 从主窗口的「审阅版本」进入，在隔离 X11 会话通过 11 项检查。重命名后的文件能沿旧路径查到原提交，Blame 将保留行与修改行分别归给对应的作者、提交和路径。删除文件可查看仍包含它的父版本。键盘可滚动 90 段提交正文并遍历 300 行 Blame；返回时恢复原 Diff 的第 299 行和触发按钮焦点。切换选择及离开视图都会回收旧的 Blame 进程。在中文 800×600 窗口也通过了打开与返回检查。

## 前置环境

- 使用项目锁定的原生 Rust 工具链、GPUI Kit 开发依赖、Git 2.43+ 和 cargo-packager。记录实际 OS、显示服务、Git、Rust、依赖锁文件及打包工具版本。[项目结构规范](../../../PROJECT_STRUCTURE.md)
- 使用可清理的真实临时仓库或本地裸仓库。测试账号、仓库配置与终端凭据隔离。真实用户仓库只用于经授权的只读观察。
- 在工程根目录运行 `cargo test --locked` 和 `cargo run --locked`。打包前运行 `cargo build --release --locked`，再用 `cargo packager --config Packager.toml --formats appimage`、`--formats nsis` 或 `--formats dmg` 生成当前平台的对应产物。

## GitHub Release 草稿

1. 在 GitHub 的 **Actions → Package Release → Run workflow** 中选择 `main`，输入版本标签，例如 `v0.2.0`。如果新标签和仓库版本不一致，工作流会同步 `Cargo.toml`、`Cargo.lock` 和 `Packager.toml`，在运行摘要中给出版本更新 PR，不启动打包。
2. 合并版本更新 PR 后，等待新提交在 `main` 上通过 CI，再用同一个标签运行工作流。如果仓库版本已经匹配，只需运行一次。工作流校验并复用已有标签，或在校验 `main` 提交后创建新标签。五个构建目标使用同一个已校验的提交。
3. 五个构建目标都成功后，在 **Releases** 中核对同标签的草稿、自动生成的说明和下表的十七个附件。上传中断可重跑同一标签补齐附件。公开发布前完成原生安装验收、正式签名和 macOS 公证，再从草稿执行发布。

首次使用自动改版时，仓库的 **Settings → Actions → General → Workflow permissions** 须允许 GitHub Actions 创建 PR。如果 PR 页面提示需要批准工作流，点击 **Approve workflows to run** 启动 PR 的 CI。

| 平台 | Release 附件 |
| --- | --- |
| Linux x86_64 | AppImage、Ubuntu 24.04 及兼容系统的 DEB、Fedora 的 RPM、Arch Linux 的 `.pkg.tar.zst`。 |
| Linux ARM64 | AppImage、Ubuntu 24.04 及兼容系统的 DEB、Fedora 的 RPM、Arch Linux ARM 的 `.pkg.tar.zst`。 |
| Windows x64 | NSIS 安装程序（`.exe`）、MSI、免安装 ZIP。ZIP 解压后运行 `patchfolio.exe`。 |
| Windows ARM64 | NSIS 安装程序（`.exe`）、MSI、免安装 ZIP。MSI 安装到 `Program Files\Patchfolio ARM64`。 |
| macOS arm64 | DMG、安装到「应用程序」的 PKG、含 `Patchfolio.app` 的 ZIP。 |

Linux 原生包可用 `sudo apt install ./文件.deb`、`sudo dnf install ./文件.rpm` 或 `sudo pacman -U ./文件.pkg.tar.zst` 安装。AppImage 和原生包需要宿主 glibc 2.39 或更新版本。

## 阶段一 · 日常 Git

Q02 已在 Linux X11、Git 2.43.0 和 2.56.1 以键盘及 AT-SPI 实测。按行暂存后，只有所选行进入索引；提交钩子拒绝时保留草稿与索引，修订后未暂存的内容仍在工作区。Q05 在隔离 X11 中使用本地裸仓库与受控认证端点，核对了分支和远程管理、Fetch/Pull/Push、认证失败后重试，以及克隆检出失败后的恢复。以下步骤可在发行包中复验。

| 案例 | 操作与通过条件 | 验收 |
| --- | --- | --- |
| Q01 · 路径与工作树 | 创建含空格、多语言、制表符和前导短横线的文件及工作树。平台文件系统允许时加入换行和非 UTF-8 文件名。在嵌套仓库子目录和 linked worktree 内打开，核对分别解析到正确范围。用实际 Git 状态验证选择的路径。 | SC-003 |
| Q02 · 部分暂存与过期选择 | 同一文件预置已暂存和未暂存修改，按文件、块和行分别暂存与取消。用 `git diff --cached` 与 `git diff` 核对索引和工作区，其他行与文件应保持原状。选中后由外部修改索引或文件，执行时应识别过期并刷新。 | SC-003 |
| Q02 · 提交与修订 | 先用临时仓库中返回失败的 pre-commit 钩子拒绝一次提交，核对提交消息、已暂存内容和 HEAD。移除测试钩子后重试，再修订这次提交。用 `git show HEAD` 核对最终消息和改动，未暂存的修改应仍在工作区。 | US2、FR-007、SC-003 |
| Q03 · 审阅原型 | 在含分支、合并及重命名的仓库中，按引用、作者、日期、路径和关键词筛选。选择合并提交与一个已知父提交核对 Diff，交换端点后核对增删方向。从重命名文件打开文件历史和 Blame，与已知修改行的提交及作者核对。 | US1、SC-001、SC-003 |
| Q03 · 审阅布局 | 在 1440×900、窄窗、浅色和深色分别读取文件 Diff。比较分支、标签、工作区及暂存区，切换并排、统一和放大。覆盖无仓库、空历史、无结果、加载失败及二进制。US2 完成后再分别在「历史」和「变更」选择不同文件，往返切换，核对各自的选择、筛选和滚动位置。 | SC-001、SC-003 |
| Q04 · 分页与十万提交 | 创建有父关系的 100,000 条提交，保留查询开始时的根对象 ID。跨页读取并和相同根与筛选条件的完整历史核对集合和顺序。并行移动分支或改变筛选，旧页不得进入更新后的列表。滚动和加载期间键盘与导航应仍有响应。 | SC-002 |
| Q05 · 同步与认证 | 使用本地裸仓库完成初始化、克隆、分支、远程增删改和 Fetch、Pull、Push。用受控认证失败端点返回认证错误，检查诊断、凭据隐匿及重试。 | SC-005 |
| Q09 · 界面语言 | 在简体中文、英文和未支持的系统语言下用空偏好启动，分别核对跟随及英文回退。手动切换两种语言并重开应用，再选跟随系统。在 1440×900 与窄窗中检查历史、Diff、关键操作、错误及读屏名称，核对选择与用户输入保留，提交信息、路径和代码按原文显示。测试双语消息键和插值变量覆盖。 | SC-008 |

## 阶段二 · 集成与恢复

2026-12-01，T021 在 Linux 使用 Git 2.43.0 和 2.56.1 各通过 `cargo test --locked --test recovery` 的 7 项测试。覆盖历史操作、交互式变基重排与 Squash、关联工作树中的外部操作恢复、过期确认和忽略文件保护。Git 2.56.1 还验证了 reftable 后端中的单次 Cherry-pick 和 Revert 恢复。

同日，T022 在两个 Git 版本各通过 12 项恢复集成测试。新增用例覆盖三方缺项、按侧选择或删除、编辑后按 Git 属性暂存、关联工作树中的二进制内容、符号链接，以及外部编辑、索引锁和已暂存子路径的保护。另通过索引替换失败时恢复原工作区文件的单元测试。

T023 在 Linux X11、Git 2.56.1 上实测。1440×900 窗口中，硬重置确认默认聚焦「取消」，按 Enter 后 HEAD、索引和工作区均保留原状。交互式变基从 A、B、C 得到 B、A+C。合并冲突存在时「继续」不可执行，采用一侧和手工编辑各暂存一个文件，继续后核对了合并提交的两个父提交。800×600 窗口从打开仓库恢复外部合并，切换来源看到缺失侧提示，中止后核对了原 HEAD、索引与工作区。

T024 的 13 项恢复集成测试在 Linux 上分别通过 Git 2.43.0 和 2.56.1。X11 独立会话复验了取消硬重置、解决冲突后继续、取消中止并关闭应用。重开同一工作树后，外部合并及两个待解决路径仍可见，确认中止后 Git 的 HEAD、索引和工作区恢复至合并前。

T025、T026 和 T028 的 7 项整理集成测试在两个 Git 版本均通过。测试核对了标签及其过期状态、工作树创建与锁定、删除时的脏路径保护、Stash 往返、补丁往返、清单，以及搁置数据在 Git 垃圾回收之后的恢复。搁置保留所选路径的暂存、未暂存及未跟踪来源。恢复遇到冲突或索引锁时保留归档。

T027 在 X11 和隔离 Sway Wayland 的窗口中分别建立清单、搁置选中文件、引入同路径的新改动并触发恢复失败。清除该新改动后，从整理页取回原改动。两边均通过实际 Git 核对 Stash 保存、弹出和标签创建。Wayland 还从界面读取关联工作树的锁定和脏状态，解锁后检查工作树注册状态及未跟踪文件。 [X11 整理页](../../../docs/design/organize-linux-x11.png) · [Wayland 窄窗](../../../docs/design/organize-linux-wayland-narrow.png)

| 案例 | 操作与通过条件 | 验收 |
| --- | --- | --- |
| Q06 · 历史操作 | 在临时工作树中分别执行合并、变基、交互式变基、Cherry-pick、Revert 和 Reset。以三个独立提交 A、B、C 开始交互式变基，改成 B、A、C 并将 C 合入 A。核对最终顺序为 B、A+C，文件保留三项改动。取消改写或重置确认后，HEAD、索引及工作区内容应与操作前一致。 | US4、SC-006 |
| Q06 · 冲突与恢复 | 分别从应用和外部 Git 发起会产生冲突的操作。重启应用并打开同一工作树，核对操作类型、冲突路径和三方内容。存在未解决路径时继续不可用。解决后继续并核对结果提交。在独立夹具中走中止路径，按 Git 对该操作的恢复语义核对 HEAD、索引和工作区。 | SC-006 |
| Q07 · 整理改动 | 创建和删除标签；保存、应用、弹出或丢弃 Stash；归类清单与搁置，导入导出补丁；创建、锁定、解锁和删除工作树。人为制造搁置恢复冲突，核对搁置与改动仍可恢复。 | SC-006 |

## 阶段三 · 桌面工作流

T029–T032 的 4 项会话集成测试在 Linux 上以 Git 2.43.0 和 2.56.1 通过。它们覆盖旧设置兼容、原生路径、提交说明搜索和固定提交的文件预览。X11 用 Tab 聚焦提交图分隔条，按方向键调整高度。重启后核对活动仓库、提交筛选、底部位置与调整后的高度。临时移走仓库后，应用提示不可用路径，放回仓库后通过「重新打开」恢复。Wayland 复验了仓库、筛选和图位恢复。两种后端均使用 Enter 搜索路径并预览 Rust 文件和未知扩展名文件。 [Wayland 底部提交图](../../../docs/design/graph-bottom-linux-wayland.png) · [X11 高亮预览](../../../docs/design/path-preview-linux-x11.png)

| 案例 | 操作与通过条件 | 验收 |
| --- | --- | --- |
| Q08 · 重启与查找 | 移动提交图，调整布局、打开多个仓库并保存筛选，重开后逐项核对。验证设置和搁置路径、历史搜索与路径搜索、支持类型高亮与未知类型纯文本。 | SC-007 |

### 父文件夹内的多仓库审阅

从「打开文件夹工作区」选择包含多个仓库的父目录。仓库随扫描结果出现，状态栏显示当前目录和仓库数。扫描沿用目录中的 Git 忽略规则，并支持关联工作树。

- 在「变更」中展开仓库和目录，选择文件查看该工作树中的差异。勾选目录后，用该工作树的 `git diff --cached --name-only` 核对暂存内容，再在另一个含同名文件的仓库核对索引。部分暂存的行显示混合勾选状态。外部 Git 修改文件后，所属仓库的列表会更新。
- 在「历史」中搜索本地分支、远程分支或标签，选择同名引用可同时查看拥有此引用的仓库。提交行显示所属仓库，选择后显示该仓库的 Diff。继续向下滚动可以载入旧提交；同一对象库的关联工作树共享的提交只显示一次。

[多仓库工作区截图](../../../screenshots/index.html#folder-workspace)

## 原生验收矩阵

随仓库提供的截图、读屏和焦点日志见 T034 证据索引。下文 `target/packages/` 中的候选包与构建记录位于本地验收目录。 [T034 证据索引](../../../docs/design/t034/README.md)

| 目标 | 产物 | 验收 |
| --- | --- | --- |
| Linux x86_64 · Wayland | AppImage | 启动、打开仓库、读取历史、一次本地 Git 写入、键盘与 Orca |
| Linux x86_64 · X11 | AppImage | 启动、打开仓库、读取历史、一次本地 Git 写入、键盘与 Orca |
| Windows x64 | 安装程序 | 安装和启动、打开仓库、读取历史、一次本地 Git 写入、键盘与 NVDA 或讲述人 |
| macOS arm64 | DMG | 装载和启动、打开仓库、读取历史、一次本地 Git 写入、键盘与 VoiceOver |

### 2026-12-01 T033–T034 首轮候选验收

Patchfolio 0.1.0 三个平台候选采用同一份锁定源码，清单摘要为 `314cb4a481ebb1eddda817802e7244a5e088b3ec70404ebbdc4cfe4feedcc963`。Linux x86_64 的 release 全目标 105 项通过，覆盖真实仓库、十万提交固定根分页与中英文消息。以 Git 2.43.0 补验恢复、整理和会话。 [源码快照](../../../target/packages/t033-314cb4a4/source.tar) · [源码清单](../../../target/packages/t033-314cb4a4/SOURCE.sha256) · [Linux 原生测试](../../../target/packages/t033-314cb4a4/linux-x86_64/native-tests.log)

**Linux AppImage。** Fedora 45 x86_64、Git 2.56.1。Sway Wayland 从挂载的产物及解包的 AppRun 分别运行 Q07–Q09。X11 从 AppRun 完成 Q07–Q09。主窗口复验了搁置、工作树状态、Git 写入、提交图位置与筛选恢复、路径查找、Rust 高亮和纯文本预览。两种后端用 Orca 51.2 记录相关输入框及提交图分隔条的朗读。AppImage 内的 libXau、libxcb、libxkbcommon 许可证均与源文件一致。候选包用 `NO_STRIP=1` 打包，链接到 glibc 2.44。 [AppImage](../../../target/packages/t033-314cb4a4/linux-x86_64/patchfolio_0.1.0_x86_64.AppImage) · [Wayland 验收](../../../target/packages/t033-314cb4a4/linux-x86_64/wayland-acceptance.log) · [X11 验收](../../../docs/design/t034/linux-x11/x11-acceptance.log)

X11 还用 AppRun 通过了 Q06。取消硬重置或中止保持 Git 原状态。两种冲突解决方式均能暂存并继续合并。重开应用后找回外部冲突并成功中止。[Q06 实测日志](../../../target/packages/t033-314cb4a4/linux-x86_64/x11-q06-recovery.log)

**macOS arm64 DMG。** Apple M4、macOS 27.2.1、Git 2.56.0。103 项原生 release 测试通过。DMG 只读挂载，arm64 应用以 ad-hoc 签名启动。从键盘打开临时仓库，实际操作 Stash 保存和弹出、清单保存、搁置与冲突后重试、关联工作树锁定与解锁。重开后保留活动仓库、提交筛选及底部提交图。800×600 窗口可按键盘输入路径、查看 Rust 和纯文本内容，并转到对应提交。简体中文偏好在重启后保留，辅助功能树报告中英文控件及带完整路径的缺失位置警报。截图受屏幕录制授权限制，分隔条键盘操作和 VoiceOver 实际播报待复验。 [DMG](../../../target/packages/t033-314cb4a4/macos-arm64/Patchfolio_0.1.0_aarch64.dmg) · [验收记录](../../../target/packages/t033-314cb4a4/macos-arm64/native-validation.txt)

### T033–T034 修订候选

Windows 首轮 94 项测试中有两项冲突解决失败。使用独立临时仓库重现，保持私有索引文件的读写句柄时，原生 Git 无法替换该文件并退出 128。关闭本应用对索引副本的文件句柄后，Git 可提交更新。修订保留真实的 `index.lock`，并继续复核索引和工作区状态。三平台修订源码摘要为 `d6a818cca9417dccf02d07bb1564a6bdefd8b6fe71b8ef04d76be7dd38abffdc`。 [Windows 原生探针](../../../target/packages/t033-d6a818cc/windows-index-probe.txt) · [修订源码](../../../target/packages/t033-d6a818cc/source.tar)

**Linux。** 原生 release 复验通过 105 项，格式和严格 Clippy 检查通过。Sway Wayland 复验 Q06–Q09，X11 复验从应用发起操作、解决并继续合并。 [最终 AppImage](../../../target/packages/t033-d6a818cc/linux-x86_64/patchfolio_0.1.0_x86_64.AppImage) · [原生测试](../../../target/packages/t033-d6a818cc/linux-x86_64/native-tests.log) · [Wayland 验收](../../../docs/design/t034/linux-wayland/wayland-acceptance.log)

**macOS。** release 首跑出现一次 FSEvents 额外通知，同一源码、同一并行测试口径的复跑通过全部 103 项。重新构建的 arm64 DMG 经签名校验和只读挂载，启动时恢复中文会话，键盘可聚焦「查找文件」。T034 拍摄了 1440×900 和 800×600 原生窗口，复验了窄窗中的 Rust 着色。用 Tab 聚焦「提交图高度」，按 ↓ 将原生值从 387.28 调至 403.28，按 ↑ 恢复至 387.28。 [最终 DMG](../../../target/packages/t033-d6a818cc/macos-arm64/Patchfolio_0.1.0_aarch64.dmg) · [原生测试](../../../target/packages/t033-d6a818cc/macos-arm64/native-tests.log) · [首次测试](../../../target/packages/t033-d6a818cc/macos-arm64/native-tests-initial.log) · [启动测试](../../../target/packages/t033-d6a818cc/macos-arm64/native-smoke.log) · [分隔条键盘日志](../../../docs/design/t034/macos-arm64/t034-splitter.log) · [macOS 宽窗](../../../docs/design/graph-bottom-macos-wide.png) · [macOS 窄窗](../../../docs/design/graph-bottom-macos-narrow.png) · [Rust 预览](../../../docs/design/path-preview-macos-narrow.png)

**Windows。** Windows 10 x64、Git 2.45.1。原生 release 复验通过 94 项，包含首轮失败的两项冲突写入、十万提交、工作树和搁置。NSIS 使用该次原生 release 测试构建生成的普通桌面程序，随包 Visual C++ 运行库的微软签名通过校验。隔离设置下安装并打开临时仓库，验证 Stash、搁置、标签、工作树、会话筛选和图位重启。按 Enter 搜索路径，实看 Rust 高亮及未知后缀的纯文本。800×600 中文窗口记录了 NVDA 实际播报。T034 复验时按 NVDA+Tab，读出了有键盘焦点的英文控件名 `Settings`，角色和焦点状态用 NVDA 配置的中文播报。验收后卸载候选并校验原用户设置和产品注册位置均已还原。 [最终安装程序](../../../target/packages/t033-d6a818cc/windows-x64/patchfolio_0.1.0_x64-setup.exe) · [原生测试](../../../target/packages/t033-d6a818cc/windows-x64/native-logs/test.out) · [英文控件原始播报](../../../docs/design/t034/windows-x64/nvda-en-speech-log.txt) · [三平台 SHA-256](../../../target/packages/t033-d6a818cc/SHA256SUMS)

三平台产物用于候选验收。公开发包需配置相应的发布签名，macOS 还需使用 Developer ID 公证。

T034 的 macOS 复验从最终 DMG 定向发送 Tab。系统 VoiceOver 字幕先报告 Patchfolio 窗口和工具栏，原生辅助功能树随后记录了仓库入口、文件搜索输入框和预览等控件的实际焦点。 [VoiceOver 字幕](../../../docs/design/t034/macos-arm64/t034-voiceover-patchfolio.png) · [macOS 复验记录](../../../docs/design/t034/README.md#macos)

重开系统旁白后，从同一候选的工具栏进入第一个按钮，再切换到相邻按钮。系统字幕依次显示「返回最近打开的项目」和「切换文件夹（当前为 qa-repo）」及按钮角色，原生辅助功能树的焦点名称与之对应。测试应用退出并卸载 DMG 后，系统旁白已确认开启。 [最近项目播报](../../../docs/design/t034/macos-arm64/t034-voiceover-control-recent.png) · [切换文件夹播报](../../../docs/design/t034/macos-arm64/t034-voiceover-control-folder.png) · [复验日志](../../../docs/design/t034/macos-arm64/t034-voiceover-postrestart.log) · [旁白最终状态](../../../docs/design/t034/macos-arm64/t034-voiceover-final-state.log)

### 2026-12-01 T020 发布验收

以下 Patchfolio 0.1.0 候选包由同一份源码快照用 Rust 1.100.1 和 cargo-packager 0.11.8 原生构建，文件清单摘要为 `51dc0452f6f20d6c9fdcbb6bf249aedfde366a5aeffcd5e9902eba7538e34d0b`。验收结果对应这份快照。三个平台共通过 179 项 release 测试，各含 3 项本地化测试。在产物目录运行 `sha256sum --check SHA256SUMS` 可复核候选包。[源码清单](../../../target/packages/t020-51dc0452/SOURCE.sha256) · [产物校验清单](../../../target/packages/t020-51dc0452/SHA256SUMS) · [读屏播报摘录](../../../target/packages/t020-51dc0452/screen-readers.txt)

| 环境 | 产物 | 原生 release 测试 |
| --- | --- | ---: |
| Fedora 45 x86_64，Git 2.56.1 | [AppImage](../../../target/packages/t020-51dc0452/linux-x64/patchfolio_0.1.0_x86_64.AppImage) | 62/62 |
| Windows 10 专业版 x64，Git 2.45.1.windows.1 | [NSIS 安装程序](../../../target/packages/t020-51dc0452/windows-x64/patchfolio_0.1.0_x64-setup.exe) | 55/55 |
| macOS 27.2.1，Mac mini M4 arm64，Git 2.56.0 | [DMG](../../../target/packages/t020-51dc0452/macos-arm64/Patchfolio_0.1.0_aarch64.dmg) | 62/62 |

- **Linux。** 同一 AppImage 在 Mutter Wayland 和 Xvfb/Openbox X11 直接运行。两个后端均用键盘从最近打开的文件夹进入真实 Git 夹具，选择提交和文件，再交换端点。完整提交 ID 和差异方向与 Git 一致。空格暂存和取消暂存后，用 Git 核对索引及工作区。手动切换语言后重启保留选择，恢复跟随系统后验证了简体中文默认和德语回退英文。800×600 环境核对了语言界面和窄窗文件入口。Orca 播报了提交、文件和暂存控件，用对象导航读出目录打开失败的信息，Speech Dispatcher 实际输出音频。解包核对了桌面入口、图标、四个随包动态库及许可文本。本机打包使用 `NO_STRIP=1` 兼容 Fedora 的 ELF 节，候选包要求 glibc 2.44。
- **Windows。** 从 NSIS 安装目录启动 x64 应用，随包的 `vcruntime140.dll` 通过微软签名校验。打包时从 Visual C++ 可再分发目录取该 DLL，在打包配置副本的顶层将它加入 `resources`。用原生键盘扫描码打开仓库、选择提交和文件并交换端点，用系统 Git 验证暂存和取消暂存。800×600 窗口重启保留英文，选回跟随系统后恢复简体中文。NVDA 2026.3.1 播报中英文控件和复选状态。损坏的测试设置在 UI Automation 中暴露为警报，主动查询该节点后 NVDA 读出了错误文本。
- **macOS。** 从只读挂载的 DMG 启动 arm64 应用，用键盘打开夹具、选择提交和文件并交换端点。系统 Git 核对了暂存和取消暂存。以 800×600 重启保留英文，选回跟随系统后恢复简体中文。系统辅助功能接口验证了提交选中状态。通过 VoiceOver 的「拷贝上一句」确认了中英文控件名称和目录打开失败的实际播报。应用和 DMG 采用 ad-hoc 测试签名，打包使用 `CI=true` 跳过 Finder 窗口装饰。[VoiceOver 拷贝上一句](https://support.apple.com/guide/voiceover/repeat-copy-or-save-the-last-spoken-phrase-vo2725/mac)

公开分发时，Windows 安装程序需正式签名，macOS 产物需正式签名与公证。

### 2026-11-30 修订 3 安装包验收

两个平台均用 Rust 1.100.1 从同一份 36 文件快照原生构建 Patchfolio 0.1.0，快照 SHA-256 为 `aa9ed31648f504816a3baa527f90fdb2dbab8dbfcb45037f8c1e04eb8fc2a9a3`。交付目录中的文件已与各自实测包核对。在 `target/packages` 下运行 `sha256sum --check SHA256SUMS` 可复核两份安装包。[校验清单](../../../target/packages/SHA256SUMS)

| 平台和系统 Git | 安装包 | 字节 | SHA-256 | 原生 release 测试 |
| --- | --- | ---: | --- | ---: |
| Windows 10 专业版 x64，Git 2.45.1.windows.1 | [NSIS 安装程序](../../../target/packages/windows-x64/patchfolio_0.1.0_x64-setup.exe) | 8,123,921 | `c77f3644948998e0698e9cc4b4c9f2f158f5755407af61429833be75f0cdfc8d` | 47/47 |
| macOS 27.2.1，Mac mini M4 arm64，Git 2.56.0 | [DMG](../../../target/packages/macos-arm64/Patchfolio_0.1.0_aarch64.dmg) | 9,293,919 | `c9b904503d84dac7eb14eb013a390aea19af3c59b86f16ec8363c08851ea55e8` | 53/53 |

**Windows。** 在普通用户的已登录桌面安装成功，注册版本为 0.1.0，安装后的程序与原生构建产物哈希一致。通过目录选择器打开该用户创建的仓库后，历史列表显示夹具的两个真实提交。选择 `479e22c` 时，`history.txt` 的第二行标为新增。交换后，基准与目标的完整提交 ID 互换，同一行标为删除。安装程序未签名，随包的微软运行库 `vcruntime140.dll` 签名有效。验收后卸载成功，安装目录与卸载注册项均已移除。

从英文切换到中文后，向应用窗口发送 Tab，UI Automation 读到焦点移至「跟随系统」，发送 Esc 后返回工作区。打开非仓库目录时，辅助功能树将中文错误提示标为「警报」。在中文界面暂存 `staging.txt` 后，系统 Git 的暂存区 Diff 显示新增行 `pending application stage`。从界面取消暂存后，暂存区为空，工作区仍含该行，窗口也恢复为「未暂存 · 1」「已暂存 · 0」。前台键盘输入工具未能激活目标窗口，实体键盘路径及 NVDA、讲述人的语音仍待实测。

**macOS。** 从校验后的只读 DMG 启动 `dev.patchfolio.desktop`。窗口中的提交、Diff 端点及交换后的增删行与系统 Git 一致。方向键移动历史焦点，Enter 选定提交并更新 Diff。英文界面暂存后，在中文界面取消暂存，工作区修改完整保留。对 `nested/same.txt` 分别按行、按文件暂存，系统 Git 在两次操作后均确认根目录的同名文件未进入索引。应用与 DMG 均为 ad-hoc 测试签名，未公证。已核对辅助功能焦点、选中状态和错误提示，VoiceOver 语音未听验。

### 2026-11-30 首次核对已有发行包

本轮仅验收已有安装包。协调机的项目和发行目录没有找到可分发的 Windows 安装程序或 macOS DMG，当前 Git 仓库也没有指向发行页的远程或标签。

- **Windows x64，缺少可用安装程序，应用未验收。** 已通过 SSH 登录 Windows 10 专业版（10.0.19042，AMD64），确认控制台会话 1 处于活动状态。按项目名查找当前用户和公共的下载、桌面目录，并核对 C:、Z: 两盘常规构建与发行位置及已注册安装项，未发现候选包。因此没有版本或 SHA-256 可记录，安装、启动、Git 操作及 NVDA／讲述人均未测。
- **macOS arm64，缺少可读取的 DMG，应用未验收。** 已通过 SSH 登录 Apple M4、macOS 27.2.1（26B131），确认控制台用户已登录，辅助功能接口已有授权。在可读取的公共、应用和项目输出目录按名称查找，并使用已启用的 Spotlight 检索 `*patchfolio*.dmg`，均无匹配。SSH 枚举下载、桌面和文稿目录返回 `Operation not permitted`。没有包版本或 SHA-256 可记录，挂载、启动、Git 操作和 VoiceOver 均未测。

### 2026-11-30 修订 1、2 构建与诊断记录

Windows x64 和 macOS arm64 已在各自的独立临时目录校验并解压同一份 Patchfolio 0.1.0 快照。36 个文件涵盖 Cargo 清单和锁文件、工具链、打包配置、源码、语言资源及测试。归档 SHA-256 为 `b9428107eaca26c391b203891e74e20f30a067be7a5b59147ff354a9c2635a81`。验收时另记各自安装包的 SHA-256、安装路径、应用启动及临时仓库操作结果。

首轮 macOS 测试有 6 项失败。其中 1 项暴露了 Darwin 对只剩僵尸进程的 Git 进程组发送终止信号时返回 `EPERM` 的情况。修复会回收已经退出的子进程，再检查原进程组是否仍存在。另 5 项测试试图在 APFS 创建非法 UTF-8 文件名，现用带特殊字符的合法文件名验证磁盘读写，Linux 仍覆盖非 UTF-8 文件名。Mac 独立修复副本的 52 项测试通过。共用源码已同步修复，修订快照 SHA-256 为 `9f3eb273203dcf0981b9ff8da34492593e5426e22d7de5eb556fec8fb5095f61`。两台机器都已校验并解压该快照，Linux 全目标 52 项测试与严格 Clippy 通过，子进程重复运行的用例仅计一次。

Mac 已从修订快照重新编译根包并通过全部 52 项原生测试。产物 `Patchfolio_0.1.0_aarch64.dmg` 为 9,292,268 字节，SHA-256 为 `ab4ed43bebe7c7a90c3905db6e65dc90702ecca836af1849f263cf8c7d27fd4c`，与回传副本一致。只读挂载后检查到 arm64 主程序和标识符 `dev.patchfolio.desktop`；应用与磁盘映像均采用 ad-hoc 签名，未进行 Developer ID 公证。

M4 上从该 DMG 的挂载路径启动应用。通过原生目录选择器打开临时仓库，读到两个预置提交及父关系，交换 Diff 后基准和目标的完整提交 ID 对调。在英文界面暂存 `tracked.txt` 后以系统 `git diff --cached` 确认索引内容，再从中文界面取消暂存，工作区改动保留、索引恢复。macOS 辅助功能接口报告了历史行的焦点、选中状态和错误提示，VoiceOver 实际语音尚未听验。

Windows 10 x64 已取得修订快照和 Rust 1.100.1 MSVC 工具链。编译 `windows 0.62.2` 时，两次单作业尝试均因内存分配失败退出，第二次将该依赖的优化级别降为零。系统记录两次资源耗尽事件 2004，来宾当时的提交上限为 6,143 MiB，没有活动的分页文件。这两次构建均未生成可供安装的产物。

经授权，在该 Windows 虚机上将 `C:\pagefile.sys` 的初始值和最大值均设置为 8,192 MiB。`Win32_PageFileUsage` 随即报告实际分配 8,192 MiB，系统提交上限升至 14,335 MiB。系统启动时间与控制台会话均未变化，无需重启即可重试正式构建。

Windows 随后使用标准 release 优化完成修订版原生编译。cargo-packager 0.11.8 与 NSIS 3.09 生成 `patchfolio_0.1.0_x64-setup.exe`（8,125,811 字节，SHA-256 `c51f3ef27ec3f9640ecf80a4fd3462ae05be20c1a43b534270f391fa2fa18418`）。安装程序未签名。封装时在任务专用目录复制快照中的 `Packager.toml`，按其中的 `binariesDir` 放入 `patchfolio.exe`，从 Microsoft VC143 CRT 的 x64 可再分发目录复制微软签名的 `vcruntime140.dll`，并在打包配置副本中加入 `resources = ["vcruntime140.dll"]`。在该目录运行 `cargo-packager --config Packager.toml --formats nsis`。

在 Windows 的已登录桌面会话运行该安装程序，退出码为 0，卸载注册项版本为 0.1.0。安装目录中 x64 主程序的 SHA-256 为 `1203058e2efd5fdfcf2c9de4cee539763002970923d926cbd8d0cff6efb294f9`，与原生构建及回传包中提取的文件一致。随包 CRT 14.44.35211.0 的 SHA-256 为 `d5e4d9a3e835fa679450145d6a7d94e36573a509317111904d9b3712c30d9066`，安装后 Authenticode 签名有效。

修订 2 的 Windows 安装版打开了中文主窗口，但未通过仓库操作验收，原生 release 测试为 36 项通过、10 项失败。同一登录用户和仓库的原生对照显示，Git 2.45.1 接收扩展绝对路径作为 `--git-dir` 参数时返回 128；以同一目录为工作目录并传 `--git-dir .` 时可正常枚举工作树和 HEAD。其他失败涉及部分文件夹具、初始化与克隆、未跟踪文件暂存和目录通知，需在修订包中复验。

同日，Fedora 45 的 Linux 工具链预检用 cargo-packager 0.11.8 和真实 release 二进制生成了可在隔离 X11 会话显示窗口的 AppImage。预检使用单独的方形 PNG，并设置 `NO_STRIP=1`，因为打包工具自带的 strip 无法读取部分 Fedora 系统库的 `.relr.dyn`。该产物含 glibc 2.44 符号依赖。正式 Linux 发行包还需配置图标、核对随包许可，并用发行包复验 Git 操作和两个显示后端。

每项记录实际安装产物、环境、焦点顺序、选中状态、比较端点播报和通过结果。按 Q09 执行两种语言的核心路径，并在后续阶段补验新增界面。通过原生矩阵及语言用例满足 SC-004、SC-005、SC-008。公开发包所需签名与公证凭据在产物发布阶段确认。

窗口尺寸、主题、缩放和交互状态按设计验收表校验。[应用界面验收](../../../.impeccable/surfaces/src-ui-mod-rs.md#设计验收)
