# 快速验收 · Git 桌面工作流扩展

本指南用于实现后的阶段验收。用原生桌面操作待验应用，并用独立仓库的 Git 命令核实状态。场景的确认与反馈见[交互契约](contracts/desktop-workflows.md)。

## 实施前基线

- 2026-12-02，Linux x86_64。锁定依赖下以 Git 2.43.0 和 Git 2.56.1 分别执行 `cargo test --locked --test fixtures`，各通过 5 项，覆盖隔离配置、联接工作树和原生路径。

## 环境和运行

- 从项目根目录使用锁定 Rust 工具链。在 Git 2.43 和当前 Git 分别跑自动化；使用原生 Linux Wayland、Linux X11、Windows、macOS 完成桌面验收。Windows 的夹具命令可在 Git Bash 中运行。
- 以下命令在专用测试终端运行。使用隔离桌面账号或验收会话，避免把夹具加入日常的最近项目。记录操作系统、显示后端、Git 和 Rust 版本、应用构建来源。
- 每阶段的自动化以真实 Git 仓库测试为主。实现后从项目根目录运行以下检查，并建立下文的桌面夹具。

```bash
git --version
rustc --version
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

## 建立隔离夹具

在启动应用前，在同一测试终端从项目根目录运行。仅以下临时 Git 配置允许文件协议，以便用本地目录模拟子模块远端。

```bash
PF_QA=$(mktemp -d)
export GIT_CONFIG_GLOBAL="$PF_QA/gitconfig" GIT_CONFIG_NOSYSTEM=1 GIT_ATTR_NOSYSTEM=1
git config --global user.name 'Patchfolio QA'
git config --global user.email 'qa@example.invalid'
git config --global protocol.file.allow always

pf_repo() {
  git init --template= -b main "$1" &&
    git -C "$1" commit --allow-empty -m "Base for ${1##*/}"
}
pf_commit() {
  git -C "$1" add -- "$2" && git -C "$1" commit -m "$3"
}

pf_repo "$PF_QA/dependency"
printf 'dependency one\n' > "$PF_QA/dependency/version.txt"
pf_commit "$PF_QA/dependency" version.txt 'Dependency one'
git clone "$PF_QA/dependency" "$PF_QA/dependency-mirror"
pf_repo "$PF_QA/parent"
git -C "$PF_QA/parent" submodule add -- "$PF_QA/dependency" 'deps/widget'
git -C "$PF_QA/parent" submodule add -- "$PF_QA/dependency" 'deps/theme'
git -C "$PF_QA/parent" commit -am 'Add two submodules'
git -C "$PF_QA/parent" submodule deinit -f -- deps/widget
printf 'new remote version\n' > "$PF_QA/dependency/version.txt"
pf_commit "$PF_QA/dependency" version.txt 'Dependency two'

pf_repo "$PF_QA/bisect"
git -C "$PF_QA/bisect" tag qa-good
for n in 1 2 3 4 5; do
  printf '%s\n' "$n" > "$PF_QA/bisect/result.txt"
  pf_commit "$PF_QA/bisect" result.txt "Candidate $n"
  git -C "$PF_QA/bisect" tag "qa-step-$n"
done
git -C "$PF_QA/bisect" tag qa-bad

pf_repo "$PF_QA/series"
git -C "$PF_QA/series" tag qa-base
git -C "$PF_QA/series" switch -c qa-old
printf 'same\n' > "$PF_QA/series/shared.txt"
pf_commit "$PF_QA/series" shared.txt 'Keep change'
git -C "$PF_QA/series" tag qa-shared
printf 'alpha\nbeta\ngamma\nold\ndelta\n' > "$PF_QA/series/settings.txt"
pf_commit "$PF_QA/series" settings.txt 'Tune settings'
printf 'old series\n' > "$PF_QA/series/only-old.txt"
pf_commit "$PF_QA/series" only-old.txt 'Obsolete change'
git -C "$PF_QA/series" switch -c qa-new qa-base
git -C "$PF_QA/series" cherry-pick qa-shared
printf 'alpha\nbeta\ngamma\nnew\ndelta\n' > "$PF_QA/series/settings.txt"
pf_commit "$PF_QA/series" settings.txt 'Tune settings'
printf 'new series\n' > "$PF_QA/series/only-new.txt"
pf_commit "$PF_QA/series" only-new.txt 'New change'
git -C "$PF_QA/series" switch -c qa-side qa-base
printf 'side\n' > "$PF_QA/series/side.txt"
pf_commit "$PF_QA/series" side.txt 'Shared side commit'
git -C "$PF_QA/series" switch qa-new
git -C "$PF_QA/series" merge --no-ff qa-side -m 'Merge shared side'

pf_repo "$PF_QA/sparse"
mkdir -p "$PF_QA/sparse/left" "$PF_QA/sparse/right"
printf 'one\n' > "$PF_QA/sparse/left/keep.txt"
printf 'two\n' > "$PF_QA/sparse/right/restore.txt"
printf '*.cache\n' > "$PF_QA/sparse/.gitignore"
git -C "$PF_QA/sparse" add -- .
git -C "$PF_QA/sparse" commit -m 'Two directories'
git -C "$PF_QA/sparse" worktree add --detach "$PF_QA/sparse-peer"

pf_repo "$PF_QA/source"
git -C "$PF_QA/source" tag qa-prerequisite
printf '%s\n' 'versioned' '$Format:%H$' > "$PF_QA/source/report.txt"
printf 'report.txt export-subst\nprivate.txt export-ignore\n' > "$PF_QA/source/.gitattributes"
printf 'omitted\n' > "$PF_QA/source/private.txt"
git -C "$PF_QA/source" add -- .
git -C "$PF_QA/source" commit -m 'Version one'
git -C "$PF_QA/source" tag -a qa-version -m 'Version one'
printf 'staged\n' > "$PF_QA/source/report.txt"
git -C "$PF_QA/source" add -- report.txt
printf 'worktree\n' > "$PF_QA/source/report.txt"
git -C "$PF_QA/source" worktree add --detach "$PF_QA/source-peer"
pf_repo "$PF_QA/receiver"
mkdir -p "$PF_QA/out"
git -C "$PF_QA/source" bundle create "$PF_QA/out/delta.bundle" refs/heads/main '^qa-prerequisite'
printf '夹具目录 %s\n' "$PF_QA"
```

从保有此隔离 Git 配置的终端启动应用，另外开一个使用同一配置的测试终端核对 Git 状态。以下各表中的仓库名均位于 `$PF_QA` 下。

```bash
cargo run --locked
```

## P1 · 日常协作与排查

| 编号 | 操作 | 核对结果 |
| --- | --- | --- |
| Q01 · 子模块 | 打开 `parent`，仅初始化 `deps/widget`。用 `git -C "$PF_QA/parent" config -f .gitmodules submodule.deps/widget.url "$PF_QA/dependency-mirror"` 修改声明，再用界面同步、更新。另在已检出的子模块写入本地改动，重新确认更新。 | 初始化后尚无检出，sync 后本地配置为镜像路径。更新的 HEAD 等于父仓库 `git ls-files --stage -- deps/widget` 的 ID，远端新提交未被带入。脏项及未选 `deps/theme` 保持。在确认后再改 URL 或暂存另一个 gitlink，验证目标过期。 |
| Q02 · 二分 | 打开 `bisect`，用 `qa-good`、`qa-bad` 开始，把内容小于 3 的候选标为正常，其余标为异常。另从终端执行 `git -C "$PF_QA/bisect" bisect start qa-bad qa-good`，在界面接续并跳过候选，必要时用独立重复回合覆盖跳过歧义及中途取消。 | 唯一异常等于 `git rev-parse qa-step-3`。跳过后界面报告真实候选而非普通失败。结束及取消恢复 `main`。在下一候选含同名路径的夹具中置入忽略文件，再验证二分保护。 |
| Q03 · 序列对比 | 打开 `series`，比较 `qa-base..qa-old` 和 `qa-base..qa-new`，展开修改配对，打开两侧提交，再从终端移动旧序列分支。 | 用 `git range-diff --no-color qa-base..qa-old qa-base..qa-new` 核对移动前的四类结果。界面提示略过合并提交，移动后保留原完整端点。两侧提交详情和补丁差异可打开。 |

Q02 的歧义回合可先在终端开始会话，再标记 `qa-step-1` 正常、`qa-step-4` 异常。回到应用后跳过剩余的 `qa-step-2` 和 `qa-step-3` 候选。Q03 核对完初始范围后，用 `git -C "$PF_QA/series" branch -f qa-old qa-base` 移动旧分支。

Q03 还可分别清空一个端点、填入不存在的引用、将一组起止设为相同提交。核对报错后已填值不被清空。缺项反馈和错误标题随语言切换，不存在的引用及起止相同的后台诊断可保留英文。

## P2 · 工作范围与备注

| 编号 | 操作 | 核对结果 |
| --- | --- | --- |
| Q04 · 稀疏检出 | 在 `sparse` 启用 `left`，调整为两目录，再准备 `right/test.cache` 和独立的未跟踪文件，尝试收窄。移开测试文件并收窄后，用 `mkdir -p "$PF_QA/sparse/right"` 和 `printf 'local\n' > "$PF_QA/sparse/right/restore.txt"` 制造关闭碰撞。移开同名文件再关闭。 | `git sparse-checkout list`、`git ls-files -t` 和磁盘与界面一致。阻塞路径及字节受保护，`sparse-peer` 的模式、索引和两目录不变。在执行前注入外部改规则，验证过期选择。 |
| Q05 · Notes | 分别查看 `sparse` 的 HEAD 与父提交。只对 HEAD 新增、修改、明确删除备注。在保留一个界面草稿时，从终端执行 `git -C "$PF_QA/sparse" notes add -f -m 'External update' HEAD` 再尝试保存。 | 用 `git notes list`、`git notes show HEAD` 核对备注，用 `git rev-parse HEAD`、`git diff --cached` 核对提交及暂存区。外部版、草稿和另一提交的备注均保留。 |

## P3 · 交换与维护

| 编号 | 操作 | 核对结果 |
| --- | --- | --- |
| Q06 · Bundle | 在 `source` 选 `main` 和 `qa-version`，导出到 `out/full.bundle`。打开 `receiver`，预检后分别导入为 `refs/heads/imported` 和 `refs/tags/imported-version`。再次选择同名目标。用另一个空接收仓库预检 `delta.bundle`，再用一个保留包头但截短载荷的副本尝试导入。 | `git bundle list-heads` 及两端 `git rev-parse` 对应完整对象 ID，包含附注标签对象。增量包提示前置 ID，截断副本导入失败，已有引用、HEAD 和暂存区均保持。另在确认后替换输入文件，须要求重做预检。 |
| Q07 · 归档 | 在 `source` 选择 `qa-version` 分别导出 ZIP、TAR。对 ZIP、TAR 和 Bundle 各预置同名文件再导出，并各试一次取消。 | 两种解包内容中的 `report.txt` 是提交版，版本 ID 按导出属性展开，`private.txt` 排除。对照 `git archive` 的相同提交与格式核对路径和数据。已有文件字节保持，取消后目标无残缺文件。 |
| Q08 · 维护 | 在 `source` 用 `printf 'recoverable\n' \| git -C "$PF_QA/source" hash-object -w --stdin` 创建未引用对象并记下 ID。从界面逐项运行保守整理。用夹具制造进行中的合并或维护锁并重试。 | 用 `git cat-file -t <对象ID>`、`git for-each-ref`、`git reflog --all`、`git worktree list --porcelain` 和两工作树的 `git status --porcelain=v2` 对照前后状态。维护锁跳过显示忙碌，相关操作冲突时不启动整理。 |

为 Q06 创建截断副本时，从完整 Bundle 末尾删去 12 字节，保留原文件。在新的接收仓库上验收，避免已有相同对象掩盖错误。Q08 的维护争用可在夹具的 `source/.git/objects/maintenance.lock` 建立空文件，确认应用报告繁忙后移除该测试锁文件。

Q06 另用隔离的 Git 包装器延长对象写入阶段，在引用提交前请求取消。核对界面显示「正在取消」及通用取消结果。用 Git 核对目标引用未创建，原有引用、HEAD 和暂存区保持；若对象已写入，不将其保留视为失败。

## 每阶段共同验收

1. 每种写入或导入至少验证一次确认过期。记录原目标、新目标及执行后实际 Git 状态。持续至少 5 秒的作业中，用键盘导航并读取进度。验证可取消的操作和可见的分项结果，Bundle 导入按 Q06 核对取消边界。
2. 在 Wayland、X11、Windows 和 macOS 依次走完本阶段的键盘主流程。常规窗和 800×600 窄窗均验证确认、取消和焦点恢复，在简中和英文中核对可读的目标、状态及本地化错误提示。序列对比的后台错误正文按 Q03 核对。
3. 记录实际通过、阻塞及失败的命令和场景。验收结束后清理本次临时夹具，退出专用测试终端。[成功标准](spec.md#成功标准)

## 实施验收记录

以下为归档实施时的原生验收证据。上文 Q03、Q06 新补充的核对项以当前代码为准，未随此次文档修订重新验收。

- Q01 在 Linux X11、Git 2.56.1 实测。800×600 简中窗口中仅初始化 `deps/widget`，核对无检出。同步后父仓库本地配置指向镜像。更新后 `git rev-parse HEAD` 与父索引 `git ls-files --stage` 的 ID 一致，脏文件与未选的 `deps/theme` 保持。AT-SPI 枚举了目标、状态、固定 ID 和外部改址后的拒绝通知。取消焦点上的 Return 关闭确认并恢复同步入口焦点，确认焦点上的 Return 执行复核。
- Q01 在 1366×768 英文窗口使用隔离的 Git 包装器将第一项原生 `submodule sync` 延迟 7 秒。通过 AT-SPI 核对分项进度和停止按钮焦点，5 秒后以空格请求停止。实际 Git 配置及界面均确认第一项同步完成、第二项跳过，焦点返回同步入口。
- Q01 在 800×600 英文窗口以键盘选择 10 项，确认窗中的作用域可用 Shift+Tab 聚焦、End 滚动至最后一项，取消和确认按钮保持在窗口内。Return 取消后焦点回到同步入口。
- Q01 在 Mutter Wayland 英文常规窗通过 AT-SPI 勾选、取消、初始化、同步和更新，核对实际 gitlink、未选项、脏文件和外部改址后的拒绝。
- Q01 在 Sway Wayland 800×600 简中窗口用隔离 Git 包装器将子模块更新延迟 6 秒。通过键盘确认、读取分项进度、聚焦安全停止按钮，最后核对已完成项与未选项。
- Q02 在 X11 800×600 简中及英文窗口核对正常、只读和跳过时的原生状态，使用键盘确认及取消。Sway Wayland 1440×900 英文实测外部会话接续、Escape 取消后恢复焦点、键盘确定首个异常、两次跳过显示各自 ID 及歧义说明、结束恢复 `main` 和移除原生会话记录。
- Q03 在 X11 800×600 复核四端点输入、Return、配对滚动、提交导航及补丁。Sway Wayland 常规窗用原生键盘提交四个端点，通过 AT-SPI 读到四类配对、完整 ID 和略过合并计数。外部移动旧引用后保留原配对，打开修改配对的补丁后读到实际增删行。
- Q04 在 Linux X11、Git 2.56.1、800×600 简中窗口通过键盘启用 `left`、扩展为两目录、收窄和关闭。忽略文件、未跟踪文件及关闭时的同名文件被逐项报告并保持。移开阻塞项后，根文件、恢复文件和关联工作树均与预期一致。确认窗打开后以终端切为 `right`，原 `left` 预览被拒绝，Git 保持外部更新。
- Q04 在英文 X11 800×600 检查取消、重试、目录焦点随滚动、同名冲突和完整恢复。
- Q04 在 Sway Wayland 800×600 简中窗口通过键盘和 AT-SPI 核对取消、启用、扩展、收窄、同名拦截、关闭和关联工作树隔离。终端在确认期间改范围后，旧预览被拒绝，实际范围保持外部设置。
- Q05 在 X11 800×600 简中窗口通过 AT-SPI 核对了新增、外部修改后的草稿和最新备注并存、以最新备注为基准重新保存、明确删除。用 Git 核实父提交的备注、HEAD 和暂存区均保持。修复编辑器焦点后复测 Tab 和 Shift+Tab、多行保存、Escape 取消删除、确认删除和关闭后返回备注入口。
- Q05 在 Sway Wayland 800×600 简中窗口用键盘复核保存、两类备注内容对照、重新保存、取消与确认删除、关闭后焦点返回入口。AT-SPI 读到两个编辑区与各自的正文，Git 核对了其他备注、HEAD、索引和工作区。
- Q05 在 X11 1366×768 英文窗口使用隔离的 Git 包装器将备注发布的原生引用事务延迟 6 秒。到第 5 秒仍可读取更新状态，键盘可到达关闭按钮，最终 Git 读到了新备注。
- Q06 在 X11 800×600 英文窗口导出 `main` 与 `qa-version`，通过 `git bundle list-heads` 核对两个完整 ID。分别导入为新分支和附注标签，接收端 ID 与对象类型相符。同名拒绝，HEAD 和暂存区保持。增量包给出缺失前置提交，截断包通过包头预检后拒绝载荷，确认后替换源文件触发重新预检。
- Q06 在 Sway Wayland 800×600 简中窗口通过键盘和 GTK 选择器复核分支与附注标签离线往返、确认与取消、同名输出和引用保护、缺失前置提示。Git 核对了完整 ID、附注标签类型、HEAD、索引和工作区。
- Q07 在 X11 800×600 简中及英文窗口核对固定提交、系统保存对话框、ZIP 和 TAR、同名保护及取消。解包后的文件和数据与 `git archive` 一致，包含 `export-subst` 展开的完整 ID，排除 `export-ignore` 文件。确认期间出现的同名文件保留。英文深色窗口核对后台导出超过 5 秒时的焦点和键盘取消。
- Q07 在 Sway Wayland 800×600 简中窗口通过原生键盘和 GTK 保存面板导出 ZIP 与 TAR。AT-SPI 读到固定提交 ID、格式、路径及取消初始焦点。同名竞态保留原文件，取消后无输出。
- Q08 在 Sway Wayland 800×600 简中窗口用键盘运行提交图、引用和松散对象整理。分别比较引用、reflog、工作树注册、两树 HEAD/索引/文件以及未引用对象内容。取消恢复焦点，确认期间新增的原生维护锁触发忙碌提示，锁文件保持原字节。
- Q08 在 X11 800×600 简中和 1440×900 英文窗口复核三项维护、取消、过期拒绝和数据保全。作业持续 5.2 秒时，通过键盘滚动并读取进度。

### 阶段自动化回归

- Linux x86_64 使用 Git 2.56.1 执行 `cargo test --locked`，全量通过。Git 2.43.0 执行 `cargo test --locked --lib --test git_workflows --test localization`，通过 107 项库单测、56 项工作流集成和 4 项本地化检查。两版 Git 的工作流集成均为 56 项通过。全量覆盖了既有选区暂存、恢复、差异审查和补丁往返用例。
- `cargo fmt --all -- --check`、`git diff --check`、`cargo clippy --locked --all-targets -- -D warnings` 和 Windows x64 的 `cargo check --locked --all-targets --target x86_64-pc-windows-msvc` 通过。本机链接使用临时 `LIBRARY_PATH` 提供系统库的开发链接名。
- 补丁、Bundle 和归档复用 `src/files/export.rs` 的目录身份复核与无覆盖发布。Notes 和 Bundle 复用 Git 原生引用事务，在准备阶段取得引用锁后复核，再提交或取消事务。
- T017、T025、T037 的 Windows、Linux X11、Linux Wayland 和 macOS 原生复验均已通过。各平台的实测范围与读屏取证方式见下文。

### Windows 与 macOS 补验

- 2026-12-02，通过设备指南的 Windows 入口登录 Windows 10 Pro x64（10.0.19042）。在专用临时目录校验当前源码快照的 SHA-256 为 `d41918d686e4db055f960172d78be8d5b0b8cd8784bc8d76b77f3a33106acfb8`，确认 Rust 1.100.1 和 MSVC x64 工具链可用。普通 SSH 位于会话 0。原生控制台只有登录界面，`query user` 无已登录用户，因此尚无法在交互桌面运行键盘和 NVDA 验收。
- Windows 原生执行 `cargo build --locked --offline --release -j 2` 通过，生成的 `patchfolio.exe` 的 SHA-256 为 `498993ca55fcc9366e34d52fb92ca2e9b1cd2571888584066107e65830aecc6d`。使用官方 MinGit 2.43.0.windows.1 和 2.56.1.windows.2 各建立并读回 Q01–Q08 的隔离夹具。
- 两版 Windows Git 首轮各通过 95 项库测试、4 项夹具和 4 项本地化测试。工作流集成各通过 46 项，6 条子模块用例失败。原生跟踪确认 Git 启动的 MSYS shell 会先将 `deps/[a]` 展开为 `deps/a`。尝试在进程环境中设置 `MSYS=noglob` 时，空 Notes 的 shell alias 及含反斜杠的远端地址受到影响。现仅为子模块命令使用 `--no-literal-pathspecs` 和单个 `:(top,literal)` 目标，原生 Git 的 helper 收到正确路径。
- 修复后在 Windows 分别使用 Git 2.43.0.windows.1 和 2.56.1.windows.2 执行 `cargo test --locked --offline --release --test git_workflows -j 2`，各通过 52 项。按阶段分别为 T017 的 23 项、T025 的 13 项和 T037 的 16 项。Linux 的两版 Git 各复跑通过 56 项工作流测试，严格 Clippy、格式及 Windows x64 交叉检查通过。
- 修复后的 Windows 发布版重新构建通过，候选程序的 SHA-256 为 `1476370d361c2fbf178e3ab2c4a1eb29f3fe9c33ae5aaa67a261b0f42aff493c`。12:41 复查时仍只有 LogonUI。设备指南的一次性任务需绑定已登录、未锁定的交互会话，双语窗口、焦点、进度和 NVDA 播报保持待验收。
- macOS 的设备指南入口与现有 SSH 别名一致。首次检查时，中继在交换 SSH 服务标识前关闭，通过指南 Linux 主开发机复核的历史受信路径也未进入认证。设备重新联网后，原受信入口通过严格主机密钥校验，读回 macOS 27.2.1（26B131）、arm64 和活动的控制台账号图形域。

### Windows 交互桌面复验

- 2026-12-02 12:56，通过绑定本机回环地址的 SSH 隧道连接 Windows RDP，并用 Windows 证书库中的指纹核验服务器证书。`query user` 确认原有 QA 账号已进入活动交互会话。验收使用已校验的 Windows 发布候选，窗口尺寸以原生 UI Automation 读回为准。
- T017 的 Q01 在英文 1456×908 窗口核对所选子模块初始化、地址同步、外部改址后的过期拒绝、更新至父索引的完整 gitlink 及脏文件保护。简中 800×600 窗口中，隔离 Git 包装器把实际 `submodule sync` 延迟 6.5 秒。两次进度快照间隔 5.02 秒，键盘焦点可到达“完成当前项后停止”。实测 `deps/theme` 同步完成、`deps/widget` 跳过，焦点回到“同步地址”。Git 配置与分项结果一致。
- T017 的 Q02 在简中 800×600 窗口定位唯一首坏 `qa-step-3`，执行结束后回到 `main`。英文窗口接续原生 Git 启动的会话，核对 Escape 取消确认、连续跳过导致的两个可能首坏、结束后移除会话状态并恢复 `main`。在确认期间放入与下一候选同名的忽略文件，实际拒绝并保留文件哈希和当前提交。
- T017 的 Q03 在英文 800×600 窗口通过键盘提交四个端点，核对四类配对、略过一个合并提交及原始完整 ID。外部移动旧分支后，窗口保留原端点。原候选可用空格打开两侧提交及补丁，已聚焦的旧提交按钮按回车没有动作。
- Q03 将两个提交按钮和补丁按钮的回车与点击接到同一动作。X11 英文和简中 800×600 窗口通过实际按键复验，覆盖比较、两侧提交、补丁、空格与 Escape。Windows 修订候选 SHA-256 为 `95be12a718399501b9ab87dbae154cc325d11c4cadcfbf6ce7cd717a769311c6`。英文与简中的 1100×610、800×600 均通过真实 Return 提交输入和比较、打开两侧及补丁，UI Automation 读到 `settings.txt` 和实际增删行。四种组合均留有 NVDA 实际播报修改配对与完整 ID。英文窄窗的 Escape 和关闭按钮均回到比较入口。
- T017 在英文 800×600 和简中 1100×610 补验 Q01 和 Q02。外部改址使初始化与同步拒绝过期，外部替换 gitlink 使更新拒绝并保留新索引。二分的开始、正常、异常、跳过、结束和取消均拒绝外部变更后的旧确认，原生 Git 核对 HEAD、二分引用、日志及文件。双语 NVDA 播报子模块目标及结果、二分范围及首坏对象。复验结束后通过哈希核对原应用设置恢复。
- T025 的 Q04 在简中、英文的常规窗和 800×600 核对取消后重试、启用、扩展、收窄、同名文件保护和关闭后的恢复。关联工作树保持原模式、索引和目录。确认从 `left` 开始后，外部 Git 将范围切为 `right`，旧确认被拒绝，Git 和磁盘都保留 `right`。两种语言的窄窗均可用 Shift+Tab 聚焦确认范围，NVDA 实际读出工作树、保留规则和 `left`，取消后焦点回到入口。
- T025 的 Q05 首轮在英文 1100×820 窗口通过 Git 核对新增、修改及父备注、HEAD、暂存区和工作区保持。原生引用事务延迟 7 秒，5.193 秒时界面显示 `Updating the note…`，键盘已聚焦 `Close`。外部更新后，Git 保留外部正文，UI Automation 和 NVDA 均可读到草稿及外部正文。首轮可见的冲突横幅缺少可访问名称，定位脚本在此处结束。
- Q05 在简中、英文的常规窗和 800×600 验证横幅名称、拒绝过期保存、采用新基准后保存草稿、取消和确认删除及焦点返回。Git 仅移除目标提交的备注，父备注、HEAD、暂存区和工作区保持。最终 Windows release SHA-256 为 `6a3b932585828825ea6b64826684961a90fc40a90155e079d159bcefd86637a9`。该候选在 Windows 800×600 的简中、英文与深浅主题四组均实测从草稿 Shift+Tab 聚焦横幅、通过 NVDA+Tab 读出完整警告，再用 Tab 返回草稿。X11 的同组主题对比度核对通过，警告正文浅色为 15.78:1，深色为 13.92:1。
- T037 的 Q06 在英文常规窗使用 Windows 原生文件选择器导出分支与附注标签，Git 核对了导入后的对象 ID 及 `commit`、`tag` 类型。增量包缺少前置提交、截断包载荷错误、确认期间替换输入文件均被拒绝。受拒回合的引用、HEAD、暂存区与工作区均保持。
- T037 的 Q07 在英文常规窗通过键盘导出 ZIP 和 TAR。解包后的路径和字节与同一提交的 `git archive` 一致。在简中 800×600 窗口核对取消、确认期间出现同名目标时保留原文件、慢速归档取消后无输出及按键焦点返回归档入口。
- T037 的 Q08 在英文常规窗运行提交图、打包引用和松散对象整理，核对引用、reflog、工作树状态与可恢复对象。确认后创建维护锁时显示忙碌并保留锁字节，确认后新增工作树时拒绝旧操作并保留登记。英文 800×600 窗口在作业第 5.380 秒仍可读取进度，并通过 Tab 和 End 查看维护范围。简中 800×600 的归档在第 5.394 秒仍可导航，取消后无残缺文件。
- T037 在英文、简中的常规窗和 800×600 验证确认、取消和焦点恢复。NVDA 实际播报 Bundle 引用及目标、归档格式及完整 ID、维护范围中的两棵工作树。查询原生可访问对象时，NVDA 读出 Bundle 完成、归档已保存和维护完成的结果。阶段退出后逐文件复核原应用设置，一次性任务已注销。

### Linux 原生桌面复验

- 2026-12-02，Fedora 45 x86_64 使用 Rust 1.100.1 和锁定依赖构建。以 Git 2.43.0 和 2.56.1 分别执行 `cargo test --locked --offline --test git_workflows`，各通过 56 项。X11 与 Wayland 验收共用此候选，SHA-256 为 `04bdaaed5ee8498d40ba8beb4098a939ad17f62b33175b4907d07ef076577a0d`。
- X11 使用隔离的 Xvfb、Openbox、AT-SPI 2.62.2 与 GNOME Orca 51.2。双语 1280×800 及 800×600 补验 T017。Q01 外部改址或替换 gitlink 后拒绝旧初始化、同步或更新。英文常规窗第 5.497 秒仍可读分项进度和聚焦安全停止，Git 核对第一项完成、第二项跳过。Q02 六类旧确认全部拒绝外部变化，双语实测首坏及恢复。Q03 核对四类配对、固定端点、两侧与补丁，Orca 读出完整提交 ID。
- X11 的 T025 在两种语言和窗口核对启用、变更和关闭稀疏检出，以及 Notes 保存和取消、确认删除。旧范围和旧关闭均拒绝外部变化，旧备注保存和删除均保留外部正文。英文窄窗备注第 5.659 秒仍可读取进度、键盘可聚焦关闭。Orca 读出稀疏范围及实际模式、备注冲突横幅和对象浏览下的保存结果。
- X11 的 T037 核对 Bundle 完整分支和标签 ID、固定提交的 ZIP/TAR 字节以及三项维护的数据保全。引用移动、同字节替换 Bundle 文件、确认后出现同名归档和工作树登记变化均被拒绝。英文、简中窄窗在维护作业第 5.399、5.379 秒可读进度并导航。Orca 通过确认焦点和状态栏播报目标与结果。GTK 打开面板的双语双窗宽复验用 Ctrl+L 进入目录，键选文件，Tab 到选择按钮后按空格。XInput2 和 AT-SPI 记录了实际按键、焦点和取消后返回应用。
- X11 的读屏证据包括 Orca 发出的实际语句、Speech Dispatcher 收到的 SSIP 和 eSpeak NG 合成输出。Q01 完成项可用 Orca 对象浏览读取，最近通知历史未报告该项。英文浅色归档、简中深色维护采样的确认文本与焦点轮廓均达到仓库对比度要求。
- Wayland 的 T017 在双语 1440×900 与 800×600 环境验收。Q01 初始化、同步、更新均拒绝过期目标，5.286 秒仍可读进度并键盘聚焦安全停止。Q02 六类旧确认保护外部会话，独立取消恢复 `main`，双语 Orca 实际播报首坏完整 ID。Q03 用 Return 打开两侧和补丁，外部移动引用后四个端点保持。
- Wayland 的 T025 用两种语言、窗口及深浅主题核对稀疏范围确认、取消、回焦及 Git 恢复。Q04 的启用、调整和关闭拒绝过期，Orca 播报生效模式和更新结果。Q05 的保存和删除拒绝外部更新后的旧确认，5.918 秒仍可读进度并聚焦关闭，Orca 播报外部备注、冲突及保存结果。备注保存按钮实测用空格激活，Return 在该控件焦点上未触发保存。
- Wayland 的 T037 在 Sway 1.12 关闭 XWayland 的隔离会话中执行。Q06 使用实际按键操作原生 GTK 打开和保存面板，中英文的 1440×900 与 800×600 均通过，Orca 实际读出导入、导出完成。Q07 的 ZIP、TAR 与固定提交的原生 `git archive` 逐路径、逐字节一致，在英文常规窗的第 5.418 秒可用 Tab 导航，空格取消后无目标和临时文件，关闭后焦点返回归档入口。Q08 的三类过期确认均保护新增的工作树登记及 Git 数据，5.240 秒时可到达维护范围并读进度，双语 Orca 播报维护结果。

### macOS 原生桌面复验

- 2026-12-02，在 macOS 27.2.1（26B131）、arm64 和 Xcode 27.2 上，用 Rust 1.100.1 构建锁定依赖的 release 候选。Git 2.43.0 和 Homebrew Git 2.56.0 分别运行 `cargo +1.100.1 test --locked --offline --release --test git_workflows -j 3`，各通过 56 项。T025 另用这两版各复跑 T017 的 23 项，全部通过。实际打开的 Mach-O arm64 候选 SHA-256 为 `12c2e15a29a46f2cd56f5b8f759a12091d077691df7f0b2f0ebc8bbfcb13dd51`。
- T017 的 Q01 在两种语言的 800×600 窗口核对三类过期拒绝。英文窄窗用 Tab、Shift+Tab 和 Return 验证确认按钮焦点与初始化结果。双子模块同步在 5.294 秒时仍显示第 1/2 项，实际 Git 证实安全停止后 `deps/theme` 完成、`deps/widget` 跳过。VoiceOver 实际读出子模块目标和选中状态。
- Q02 核对开始、正常、异常、跳过、结束和取消的过期拒绝。VoiceOver 在英文常规窗读出首坏提交的完整 ID。简中窄窗验证唯一首坏后恢复 `main`，并接续外部会话，跳过两项后读到两个可能首坏。补验以 Return 打开「结束并恢复」并确认，Git 核对回到原 HEAD 和 `main`，文件字节与索引保持，二分状态和引用清除。Q03 的双语窄窗核对固定端点、两侧提交及补丁。用同一快照重新构建后，简中窄窗实测 Home、↓ 选中修改行，Tab 聚焦并用 Return 打开两侧提交，各自的完整 ID 与详情一致。该回合的端点录入使用原生 AX。
- T025 的 Q04 在简中与英文的常规、窄窗验证启用、关闭、取消和过期拒绝，Git 及磁盘读回了实际范围、恢复后的文件和关联工作树状态。英文窄窗的部分确认使用原生 AX。Q05 在双语窄窗及简中常规窗核对保存、删除、过期拒绝、草稿与外部备注并存及保留父备注。英文常规窗到 5.295 秒仍显示更新进度。简中常规窗可用 Shift+Tab 将可见焦点移到冲突警告，AX 树有完整警告名称。进一步对照时，VoiceOver 在草稿和横幅处均读到 `toolbar`，直接查询应用 AX 焦点返回窗口。警告正文仍待实际旁白验证。
- T037 的 Q06 在英文常规窗通过系统保存面板导出分支与附注标签，`git bundle list-heads` 和 `git bundle verify` 验证完整对象 ID 和可读性。取消与确认期间的标签变化均未发布文件。同一源码的复验候选从系统打开面板进入预检，在没有远端的接收仓库导入分支与附注标签，Git 核对完整 ID、`commit` 和 `tag` 类型，HEAD、索引与工作区保持。该回合用 ↓ 和 Return 选包，路径录入及「Review Import」使用原生 AX。确认期间以同字节文件替换原 Bundle 后，应用要求重新预检，Git 核对无新引用。VoiceOver 实际读出分支和标签的完整引用及 ID，拒绝结果仍待实测播报。
- Q07 在英文常规窗使用原生保存面板发布 ZIP 和 TAR。解包路径和字节与同一固定提交的 `git archive` 相符，核对了确认期间出现同名文件时的保护及取消回焦。ZIP 确认使用键盘，TAR 确认使用 AXPress。Q08 在英文常规窗和简中常规、窄窗核对三项维护、过期工作树登记、繁忙锁以及 Git 数据保全。简中常规窗在 5.299 秒仍显示运行进度，VoiceOver 在英文常规窗实际读出维护完成。
- 这一轮已取得三个阶段至少 5 秒的原生进度证据。此轮缺失的键盘、回焦和实播项继续在下节补验。该轮的测试应用、临时夹具和辅助进程已清理，VoiceOver 恢复为关闭。

#### macOS 双语双窗追加复验

- 在同一台 arm64 Mac 用 Rust 1.100.1 执行 `cargo +1.100.1 build --locked --offline --release -j 3`。共用基准候选源自上一轮已校验的 696 文件快照，SHA-256 为 `b57983c615ff6bc9d588c2e22a11ada466bdccdd9f692063b985dc8b0d2ca16d`。上一轮的两版 Git 工作流回归继续适用。
- T017 追加四组窗口的 Q01、Q02、Q03，共 12 项真实键盘回合及 24 条实际 VoiceOver 字幕通过。Q01 英文窄窗在实际 Git 作业第 5.263 秒读取分项进度并聚焦安全停止。Q02 用数字键录入夹具引用，Escape 后恢复入口焦点，独立 Git 验证恢复到 `main`。Q03 键盘录入四端点、选中修改配对、打开补丁及两侧提交，核对实际增删和完整 ID。首次三项脚本断言失败，改为读取同步后的原生配置与补丁正文后通过。双语双窗均核对了子模块选中状态和结果、二分目标和首坏完整 ID、序列对比端点和配对完整 ID。读屏通过原生 VoiceOver 对象播报另行取证，功能流程由真实键盘执行。结合已通过的过期场景与四平台证据，T017 完成。
- T025 的 Q04 和 Q05 在简中、英文的 1440×900 与 800×600 四组均新增真实键盘证据。Q04 核对取消后回到预览按钮、启用、扩展、收窄、关闭、过期拒绝及两棵工作树内容。Q05 核对键盘选中提交、输入草稿、保存、外部改注、确认和取消删除、关闭后回到备注入口。独立 Git 读回父备注、HEAD、索引和工作区。英文常规窗的第 5.247 秒仍显示写入进度，Tab 可从草稿到关闭按钮。
- Q05 的原生 VoiceOver 基准在已建立备注冲突的组合中只读出 `group`。同一会话能读出取消控件、完整提交 ID 及保存结果。Mac 现将 Alert 的纯文本正文提供为独立的可访问文本节点。修订候选 SHA-256 为 `81ba34dc67d59d62c819ad5f07637cf573041aa5981bb5a96f17a3c332edb8cb`，四组均通过原生 VoiceOver 指针读取完整警告，Shift+Tab 到横幅、Tab 回草稿和 Git 数据保护也得到核对。VO+F4 仍读作工具栏。Q04 四组用短路径夹具实测播报完整工作树路径、`left` 勾选状态及更新结果。结合独立真实键盘流程和四平台证据，T025 完成。
- 这一轮还单独对照了 Mac 首窗显示时机。调整显示时机后，应用 AX 树能直接观察仓库操作按钮、草稿与冲突横幅的焦点。该候选的 VO+F4 系统字幕仍为工具栏。
- T037 的 Q06 在简中、英文双窗宽通过原生键盘保存和选包。Save 录入文件基名，核对 AppKit 补齐的扩展名与输出目录。Open 通过 Cmd+Shift+G 转到独立夹具目录，Cmd+A、↓ 和 Return 选包，Cmd+. 取消原生面板后回到导入入口。应用内确认和取消也由键盘验证。Git 核对分支、附注标签的完整 ID 和对象类型，以及过期确认后无新引用。英文常规窗及简中窄窗的 VoiceOver 原始字幕分别读出了完整重新预检提示。Q07 在四组用键盘取消和发布，核对确认回焦及 ZIP、TAR 与原生 `git archive` 的实际字节。
- Q08 的四组提交图确认、取消与回焦通过真实键盘，Git 核对新提交图及两棵工作树数据。T037 共通过 18 项键盘与 Git 回合。补验另逐张核对 37 条新 VoiceOver 字幕，合并已有原图后，四组均有 Bundle 目标和结果、归档格式和固定提交与保存结果、维护项和共享 Git 目录与两棵工作树路径及维护结果。读屏使用原生 VoiceOver 指针读取，功能键盘流程另行执行。
- Q08 在简中 800×600 的隔离夹具中延迟执行原生提交图维护。实际 Git 启动后至少 6.574 秒，Tab 后仍可读到具名「维护范围」的焦点及运行状态。真实 Home、End 使末端工作树进入视口，End 后第 12.082 秒仍显示运行中。原生 Git 验证提交图及八棵工作树的 HEAD、索引、内容和引用保持。T037 完成。系统输入源和 VoiceOver 已恢复原状态，测试夹具已清理。

#### macOS VoiceOver 键盘焦点复验

- 同一旁白会话中，原生 AppKit 文本框与按钮可随实际 Tab、Shift+Tab 由 VO+F4 准确读出。Patchfolio 基准在同一热键下读出工具栏。单独将窗口的焦点查询转发至 AccessKit 内容视图后，冷启动的 VO+F4 报告没有键盘焦点。待适配器就绪再显示和激活首窗后，旁白读到当前控件。
- 最终修复复用原有 macOS 窗口可访问性桥接。在 Mac 上以 Rust 1.100.1 执行锁定离线 release 构建。简中冷启动在人工切窗、缩放或按 Tab 前，VO+F4 实际读出默认焦点「打开仓库」，首个 Tab 后读出「整理」。英文与简中、1440×900 与 800×600 的四组均实测 VO+F4 跟随普通按钮、草稿、Shift+Tab 到完整 Notes 冲突警告，以及 Tab 回到草稿。16 项应用 AX 焦点与实际字幕逐项对应。外部备注和当前草稿保持。
- 切出 Patchfolio 时，内容视图无焦点，回退结果与原生 NSWindow 一致。切回后，VO+F4 继续读取当前控件。键盘打开系统 Open 面板后，实测 Tab 和 Shift+Tab，VoiceOver 读出面板自身的焦点。取消后回到「打开仓库」，并由 VO+F4 读回。读屏通过真实 VO+F4 取证，指针样本用于对照。

### 提交前最终回归

2026-12-02，以 Rust 1.100.1 和锁定依赖复验包含 macOS VoiceOver 焦点修复的源码。三平台构建和测试归档共有的 687 个文件逐项通过 SHA-256 核对。

- Linux Fedora 45 x86_64 在 Git 2.56.1 上执行 `cargo test --locked --offline`，按 Cargo 顶层统计通过 223 项。Git 2.43.0 下执行 `cargo test --locked --offline --lib --test git_workflows --test localization`，通过 167 项。两版均通过全部 56 项工作流测试。`cargo fmt --all -- --check`、`cargo clippy --locked --offline --all-targets -- -D warnings`、`cargo build --locked --offline --release` 均通过。Release SHA-256 为 `cced746383dc95081a9ab7ec9e0334134305778612b446afbd6afc8c2618c615`。
- 使用上述 Linux Release 抽测 Q05。X11 英文 1440×900 和禁用 XWayland 的 Sway 简中 800×600 均通过真实键盘保存、拒绝旧确认、Shift+Tab 聚焦 AT-SPI 完整警告、Tab 返回草稿。Git 核对外部正文、父备注、引用、索引和工作区保全，以及采用新基准后仅更新目标备注。原生语音证据见各后端前述阶段验收。
- Windows 10 x64 用 Git 2.43.0.windows.1 执行 `cargo test --locked --offline --release --test git_workflows -j 2`，通过 52 项。Git 2.56.1.windows.2 执行 `cargo test --locked --offline --release --no-fail-fast -j 2`，按 Cargo 顶层统计通过 199 项，其中 52 项为工作流测试。`cargo build --locked --offline --release -j 2` 通过，Release SHA-256 为 `7a6b1a5c0e13a98042d47831d03bdc8ac50cafd51a04c0844dd310cdadf41728`。
- Windows Release 在已解锁的控制台会话启动，UI Automation 核对窗口和进程归属。确认候选窗口在前台后发送实际 Tab，焦点由 `Open repository` 移至 `Open folder workspace`。原生关窗退出码为 0，应用配置文件摘要一致，临时计划任务和夹具已清理。
- macOS 27.2.1 arm64 用 Git 2.43.0 和 Git 2.56.0 分别执行 `cargo +1.100.1 test --locked --offline --release --test git_workflows -j 3`，各通过 56 项。`cargo +1.100.1 build --locked --offline --release -j 3` 通过，Release SHA-256 为 `b17c9d65e00a4d898cd1b7690c69ea1befcdf4013f61784622890461155f389f`。与上轮 VO+F4 四组证据对应的源码逐项一致。
- macOS 的首轮全量复跑发现 APFS 无法创建含 `0xff` 字节的松散引用夹具。测试改用 `packed-refs` 保存同一个原始引用名，继续核对完整对象 ID、提交解析和对象解析。Git 2.56.0 复跑 `cargo +1.100.1 test --locked --offline --release -j 3` 通过 216 项，其中库单测 101 项、工作流 56 项。Git 2.43.0 也通过该单测。修正限于测试代码，Linux 复建 Release 的 SHA-256 与实测候选一致。
- 最终 Mac Release 冷启动时，简中实际 VO+F4 从「打开仓库」跟随首个 Tab 到「整理」。英文 1440×900 和简中 800×600 再次实测按钮、草稿、完整冲突警告和 Tab 回草稿。两组也验证原生 Open 面板中的 VO+F4、Escape 及回到打开仓库入口。面板路径由 AXValue 填入，面板导航和取消使用真实按键。VoiceOver 和输入源已恢复，测试应用与夹具已清理。
