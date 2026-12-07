# 运行与验收 · 工作区文件页

## 前置条件

在仓库根目录使用 `rust-toolchain.toml` 指定的工具链和 Git 2.43+。原生环境使用 Linux x86_64 的 Wayland 与 X11、Windows x64、macOS arm64。Q04 需要本机能打开外部终端。执行下面的锁定版本构建和测试。[项目构建约定](../../../PROJECT_STRUCTURE.md#检查与交付)

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo run --locked
```

## 创建隔离夹具

在 Bash 中执行以下命令，Windows 使用 Git Bash。记下输出的项目路径，在 Patchfolio 中以项目目录打开。

~~~~bash
set -e
fixture="$(mktemp -d)"
git init --template= --initial-branch=main "$fixture/repo"
git -C "$fixture/repo" config user.name Patchfolio
git -C "$fixture/repo" config user.email fixture@example.invalid
git -C "$fixture/repo" config commit.gpgsign false
git -C "$fixture/repo" config core.autocrlf false
git -C "$fixture/repo" commit --allow-empty -m Initial
printf '\357\273\277needle initial\r\n' > "$fixture/repo/sample.txt"
git -C "$fixture/repo" add -- sample.txt
git -C "$fixture/repo" commit -m "Add sample"
git -C "$fixture/repo" worktree add --detach "$fixture/linked" HEAD
git init --template= --initial-branch=main "$fixture/other"
mkdir -p "$fixture/plain" "$fixture/repo/ignored" "$fixture/repo/many"
printf '\357\273\277needle main\r\n' > "$fixture/repo/sample.txt"
printf 'needle linked\n' > "$fixture/linked/sample.txt"
printf 'needle other\n' > "$fixture/other/sample.txt"
printf 'needle plain\n' > "$fixture/plain/sample.txt"
printf 'needle ignored\n' > "$fixture/repo/ignored/proof.txt"
printf 'needle search-only\n' > "$fixture/repo/search-only.txt"
printf 'hidden entry\n' > "$fixture/repo/.hidden"
printf 'hidden and ignored entry\n' > "$fixture/repo/.hidden-ignored"
printf '\000\377' > "$fixture/repo/binary.dat"
awk 'BEGIN { for (i = 1; i <= 8001; i++) print "large text" }' > "$fixture/repo/large.txt"
printf 'ignored/\n!ignored/proof.txt\n' > "$fixture/repo/.gitignore"
printf 'search-only.txt\n.hidden-ignored\n' > "$fixture/repo/.ignore"
printf 'ignored/\n!ignored/proof.txt\n' > "$fixture/repo/.dockerignore"
for ((n=1; n<=10000; n++)); do
  printf 'fixture\n' > "$fixture/repo/many/$n.txt"
done
cat > "$fixture/repo/README.md" <<'MARKDOWN'
# 文件页验收

- [有效链接](sample.txt)
- [失效链接](missing.txt)

```text
这是不提供运行入口的代码块
```

```sh
pwd
```

行内代码示例：`pwd`

```run-sh
pwd
printf 'stdout\n'
printf 'stderr\n' >&2
```

```run-powershell
Get-Location
Write-Output 'stdout'
[Console]::Error.WriteLine('stderr')
```
MARKDOWN
printf '%s\n' "$fixture"
~~~~

## 执行验收

| 场景 | 操作与通过条件 |
| --- | --- |
| Q01 · 文件范围和管理 | 依次选择「全部仓库」、`repo`、`linked` 和 `other`。同名文件须打开对应内容，项目范围可看到 `plain`。在 `plain` 中执行新建、改名、复制、移动、回收及系统定位。核对重名时目标仍可读，回收失败时原项还在。尝试操作项目根、工作树根和元数据，并用平台支持的符号链接或 Windows junction 验证遍历边界。 |
| Q02 · 保存和外部修改 | 编辑 `repo/sample.txt` 并保存，检查 BOM 和 CRLF。再次编辑后用外部编辑器改动同一个文件，保存应保留草稿并提示磁盘版本变化。模拟写入失败，核对磁盘原内容和草稿。打开 `large.txt` 和二进制文件，核对前者只读、两者都可通过系统应用打开。分别核对切文件、切范围和关闭窗口的保存、放弃和取消。 |
| Q03 · 搜索和替换 | 在项目范围查找 `sample.txt`，核对同名路径的打开结果。在扫描万级文件期间取消或切换根，结果只属于当前范围。对 `needle` 预览替换，仅勾选 `repo/sample.txt` 与 `linked/sample.txt`，确认前在外部改动后者。只写入仍有效的勾选文件。核对文件内替换和撤销、未保存草稿保护及 `git diff --cached`。 |
| Q04 · Markdown 与执行 | 编辑 README 的标题和链接，检查大纲跳转、格式插入、有效与失效链接。核对 `text` 无命令入口，平台支持的围栏与行内代码有入口。用预览按钮、代码块右键菜单和键盘打开「查看命令」后取消，终端启动数均为 0。初始焦点在「取消」，默认 Enter 不执行。移动焦点至「执行」并激活一次，终端启动数为 1，浮窗关闭，工作目录为 `repo`，测试文本显示于终端。另在隔离环境让终端启动失败，核对浮窗的失败反馈。确认期间改动文档或目录，旧目标不得启动，可显示新目标时需再次确认。 |
| Q05 · 忽略分类 | 测试 `ignored/proof.txt`，Git 规则报告被忽略的祖先，Docker 规则采用最后的否定匹配。测试 `search-only.txt` 的 `.ignore` 命中及包含忽略项开关。核对文件树中 `.hidden`、`search-only.txt` 和 `.hidden-ignored` 仍可浏览，悬浮分别显示隐藏、命中忽略规则和两项状态。分别修改草稿、测试、保存后重新搜索。为三种格式加入错误模式，确认来源和行号正确。 |
| Q06 · 菜单目标 | 按 FR-015 逐页验证鼠标和键盘。先选中 A，再右键 B，核对菜单和确认窗口引用 B。菜单打开后移除目标或刷新查询，检查过期反馈。检查暂存侧、工作树、完整提交 ID 及危险操作取消。菜单在窗口边角仍可操作。 |
| Q07 · 原生键盘和读屏 | 在四个目标环境以常规窗口和 800×600 窄窗，测试中英文、深浅主题、Tab 往返、方向键、F6、Shift+F10、菜单键、Esc、输入法和焦点恢复。仅用键盘从打开目录走到编辑、保存、替换、查看命令、执行或取消并返回 Git 审阅。用平台读屏核对菜单项、确认目标和状态。 |

测试记录注明平台、显示后端、目标路径、终端启动次数及每项结果。功能发布前应分别验证 Windows 回收不可用、macOS 无覆盖移动和两种 Linux 显示后端，不以单平台构建代替这些检查。[交互契约](contracts/desktop-workflows.md) · [成功标准](spec.md#成功标准)

## 验收记录 · 2026-12-01

以下各节是当时的候选记录。应用内双流、退出码和停止的用例针对外部终端改版前的实现，不代表上方现行 Q04 已复验。结果来自隔离项目和工作树夹具。原生桌面场景通过鼠标、键盘及平台无障碍树核对，涉及写入时同时读取实际文件和 Git 索引。

| 场景 | 已核实结果 |
| --- | --- |
| Q01 · 文件范围和管理 | Linux X11 通过项目范围内的新建文件和目录、改名、复制、移动及回收。主工作树及关联工作树的同名文件各打开正确内容。系统定位打开 Nautilus 中的目标目录，回收文件出现在系统垃圾目录，回收目录不可用时原文件保留。macOS arm64 验证回收取消及确认、不可变文件的回收失败和原文件保留，以及移动遇到重名时来源和目标内容均保持。Wayland 验证新建文件及目录。 |
| Q02 · 保存和外部修改 | Linux X11 验证 BOM 和 CRLF、外部修改时保留磁盘内容及草稿、二进制系统打开入口、键盘保存和放弃后关闭，以及取消和 Esc 后继续编辑。强制移除关联工作树后保留草稿并阻止写入，替换项目时仍可取消或放弃，重启恢复原有会话入口。macOS arm64 验证 BOM 和 CRLF、外部修改及系统拒绝写入均保留磁盘内容和草稿。 |
| Q03 · 搜索和替换 | Linux X11 与 macOS arm64 使用万级夹具验证跨文件预览只写有效勾选项，过期及未选文件和 Git 暂存区保持，macOS 读出独立的成功与过期结果。X11 文件内替换作用于草稿，撤销恢复文本。Wayland 在 10,500 个文件的扫描中取消并重新查询，切换工作树后只接收新范围的同名结果，激活后定位到第二行。 |
| Q04 · Markdown 与执行 | Linux X11 验证大纲跳转、粗体插入与实时预览，失效链接路径可读。命令浮窗在首焦按 Enter 启动零次，Tab 到「执行」后按 Enter 启动一次，重复按键不再启动。Wayland 验证取消、明确执行、命令变更后二次确认、退出码和停止。macOS arm64 验证按钮、右键与键盘均可打开查看浮窗，初次查看和取消均启动零次，点击「执行」或聚焦后按 Return 各启动一次并显示双流、工作目录及退出码 7，停止后夹具未继续写入。 |
| Q05 · 忽略分类 | Wayland 和 macOS arm64 验证三种规则的草稿检查、来源及行号。Git 排除祖先与 Docker 否定采用各自规则。Linux X11 与 macOS 验证 `.ignore` 草稿模式或诊断立即更新，默认搜索按保存的规则过滤，打开「包含忽略项」后可见排除的路径。 |
| Q06 · 菜单目标 | Linux X11 验证九类页面的对象菜单。右键命中未选对象、过期目标反馈以及 Git 危险操作取消有原生证据。Wayland 在常规窗和 800×600 窗口验证右键与 Shift+F10 均命中指定文件，已删除的目标显示相对路径及刷新提示。 |
| Q07 · 原生键盘和读屏 | Linux X11 验证中英文菜单、Shift+F10、菜单键、Esc、焦点恢复及确认目标，并在 800×600 窗口验证深浅主题和 IBus 拼音的预编辑、取消及提交。窄窗可全程用键盘打开项目、搜索、编辑保存、替换、查看或执行命令并返回 Git 历史。Wayland 验证常规窗及窄窗的文件树键盘往返与菜单，Fcitx5 拼音可预编辑和提交，并优先处理同时绑定到应用的快捷键。macOS arm64 通过窄窗的 F6、Shift+F10、Esc 和焦点恢复，并从设置菜单切换深色主题和简体中文。这次候选在名称中标出「不可用」或 “Unavailable”，点击无效，方向键略过。原生禁用状态见后续复验。 |

macOS 进一步验证了 10,000 文件扫描取消和关联工作树切换，旧查询结果随范围失效。拼音输入可预编辑、取消及提交。VoiceOver 实际朗读了文件菜单项、回收确认的完整目标及命令退出状态。父目录身份变化后，命令浮窗要求再次核对，首次确认启动零次，重新确认启动一次。

### Linux 和 macOS 复验

- **Linux X11**　停止 10,000 文件的查询后，已显示命中清空，查询文本保留。随后切换到关联工作树，只显示新范围的结果并跳到第二行。Tab 可到「全部替换」，Enter 只写编辑草稿，Ctrl+Z 恢复两处命中。800×600 窗口右下的文件菜单保持可操作。Orca 读出「移到回收站」、回收确认的完整路径和命令退出码 7。
- **Linux Wayland**　Sway 下验证 BOM、CRLF 和文件末尾换行。目录写权限恢复后可重试保存原草稿，外部改写时保留磁盘版本和草稿。取消关闭后保留草稿，选择保存后正常关闭。九类页面验证了对象菜单、命中目标和相关的危险操作取消。800×600 深色窗口中用键盘完成打开项目、编辑保存、预览并勾选替换、打开命令浮窗及返回历史。取消时启动零次，聚焦执行后启动一次。Orca 将「应用替换」「查看命令」「取消」和「执行」发送到语音引擎，退出码 7 由 AT-SPI 状态节点核对。
- **macOS arm64**　九类页面核对了右键对象及适用动作。额外验证了右键其他文件只暂存该文件、关联工作树菜单进入对应目录、历史提交和引用复制完整标识，以及取消丢弃 Stash 和中止合并后 Git 状态保持。800×600 窗口以键盘打开项目和 `qa.md`、编辑保存、完成文件内及目录级替换、打开命令浮窗并取消，再返回 Git 历史。取消启动零次。

### Windows 复验

Windows 10 x64 通过 FolderSpan 指南所列 SSH 连接，在已登录的交互会话 1 运行候选程序和 UI Automation。修订 GUI 候选的 SHA-256 为 `02b5a681e1959e0069ed8abde4338d3c25cfc667f7de6a35afa5cd81a17f2413`。对应的 58 项原生库测试通过，覆盖目录复制、无覆盖改名、原子保存、过期替换、junction 边界和拒绝网络回收。窗口中验证 BOM 与 CRLF、写入拒绝和外部修改保留草稿，以及二进制系统打开入口。命令浮窗的初始焦点由 UI Automation 和焦点环确认位于「取消」，NVDA 记录朗读了命令浮窗内容及「执行」按钮。

- **Q01**　Windows 窗口中验证复制、暂存目录清理、同卷移动，以及重名时来源与目标的内容均保持。修订候选打开 SMB 上的隔离目录，对 `plain\qa-source.txt` 确认回收后显示回收站不可用。共享路径和本地底层文件均保留原字节。普通卷取消回收时保留源文件，确认后文件进入系统回收站。系统拒绝回收被占用的文件时保留原字节。快速打开排除 junction 目标。
- **Q03**　Windows 在 10,000 文件的扫描中成功停止。跨文件替换仅写入有效勾选项，保留过期项、未勾选项、BOM、CRLF 和 Git 暂存区。
- **Q04**　Windows 800×600 深色窗口下，预览按钮和右键各打开浮窗，首次查看与取消均启动零次。Tab 到「执行」及 Enter 启动一次，核实 PowerShell 工作目录、双流和退出码 7。外部编辑命令后重新确认，随后得到退出码 8。停止测试中，Windows Job 中的父子进程均退出，取消后的标记文件未写入。
- **Q05**　Windows 验证三种规则的来源和行号、被 Git 跟踪的状态、`.ignore` 优先及包含忽略项开关。草稿诊断保持磁盘规则，保存后搜索按新规则刷新。
- **Q06**　Windows 九类页面均验证鼠标和键盘菜单。首页只移除右键对象的最近记录，仪表盘进入目标工作树，设置菜单保存所选语言和主题。文件页确认指向右键的未选文件，过期文件操作被拒绝。变更页仅暂存右键文件，过期菜单无法更新索引。历史提交、删除分支、丢弃 Stash 和中止合并的确认显示对应目标，取消后 Git 状态保持。冲突菜单选中右键文件的差异，未解冲突时「继续」不可用。键盘触发从实际页面焦点打开对象菜单，Esc 恢复焦点。
- **Q07**　英文深色 800×600 窗口及简体中文浅色 1440×900 窗口均通过纯键盘链路。打开项目后编辑保存，预览并勾选替换，通过菜单查看命令，最后返回 Git 变更页。取消启动零次，主动激活「执行」启动一次，退出码为 7。验证 F6、Shift+F10、Menu 键和 Esc 焦点恢复。微软拼音可用 Esc 取消预编辑并提交「你」。Git 暂存区保持。

该候选的 macOS 原生键盘复验覆盖文件操作主流程。九类页面的逐项键盘菜单见下方最新桌面复验。

Linux 通过格式检查、严格 Clippy、锁定构建和 121 项测试。macOS arm64 的锁定构建、61 项库测试及集成测试通过。Windows x64 的锁定交叉构建及严格全目标 Clippy 通过，58 项库测试在 Windows 本机运行。[实施任务](tasks.md)

## 桌面复验 · 2026-12-01

使用隔离 Git 夹具复验文本打开、隐藏历史页期间的仓库刷新、长 Markdown 预览和全文复制。复验源码归档 SHA-256 为 `911a7ba9430eac070c9dc65b30d8e8cf226728586eb45e9a1c9f99c93a382472`。

### macOS arm64

macOS 27.2.1 上锁定构建成功。原生测试首轮收到额外的 FSEvents 仓库通知，同一源码和测试口径的复跑通过 133 项。界面计时从点击到辅助功能树显示正文，包含自动化开销。

- 21,472 字节的同字节夹具各打开三次。Markdown 中位数为 199 毫秒，纯文本为 179 毫秒。短 Markdown 预览为 313 毫秒。
- 历史页加载后切到文件页，在隔离仓库创建空提交。切回历史页后新旧提交均可见，应用继续运行。
- 3,000 段 Markdown 的正文夹具预览显示耗时为 1,308 毫秒，带末尾图片的夹具为 1,187 毫秒。滚动到末尾后，截图确认绘制了最后一段之后的本地图片。切换预览后直接按 `⌘A`、`⌘C`，剪贴板的 108,015 个字符与预期渲染文本逐字一致，测试后恢复原剪贴板。

在 1440×901 窗口中，从已聚焦的界面对象用 `agent-desktop` 发送 `Shift+F10`。每项都通过原生辅助功能树核对菜单对象和动作，按 `Esc` 后立即再次触发，确认回到同一对象。各轮前后比对隔离仓库的工作区状态、索引、HEAD、Stash 和合并状态，均一致。

| 页面 | 键盘菜单验证对象 |
| --- | --- |
| 首页 | 最近仓库，打开仓库、复制路径及移除最近记录 |
| 仪表盘 | 工作树，在文件页打开、查看变更及复制路径 |
| 设置 | 外观单选项，跟随系统、浅色及深色 |
| 文件 | 通过 `F6` 回到目录树，目标文件的打开、复制路径、重命名及回收 |
| 变更 | 变更树中的文件，文件对比、暂存和不可用的取消暂存 |
| 历史 | 提交图中的提交，提交详情、复制提交 ID 及提交操作 |
| 仓库操作 | 操作目标工作树，选择目标及复制路径 |
| 整理 | Stash 行，应用、弹出及丢弃 |
| 冲突 | 未解冲突文件及当前合并操作，核对文件对比、采用各侧、中止和不可用的继续 |

### Windows x64

Windows 10 10.0.19042 上使用 MSVC 14.44 进行锁定构建，原生测试通过 123 项。在已登录的桌面会话中，以 1440×900 窗口、实际指针和键盘操作复验，用 UI Automation 读取编辑器、提交列表和预览正文。计时包含自动化开销。

- 19,640 字节的同字节夹具各打开三次。Markdown 中位数为 279 毫秒，纯文本为 221 毫秒。
- 历史页加载后切到文件页，在隔离仓库创建空提交。切回历史页后新旧提交均可见，应用继续运行。
- 3,000 段 Markdown 在 1,421 毫秒后显示正文，UI Automation 读取的全文与预期一致。滚动后通过截图确认绘制了文末的本地图片。
- 切换预览后用 `agent-desktop` 直接发送 `Ctrl+A`、`Ctrl+C`。剪贴板的 93,025 个字符与预期渲染文本逐字一致，包含尚未滚到的段落。测试后恢复原应用数据和剪贴板。

## 原生菜单状态与文件通知复验 · 2026-12-02

- Linux X11 和 Wayland 的 AT-SPI 均将禁用项报告为可见的菜单项，同时清除 `Enabled` 和 `Sensitive` 状态。X11 用 `agent-desktop` 确认方向键略过禁用项，点击禁用项后 Git 状态一致。用键盘暂存夹具文件后，重开菜单，核对「暂存文件」转为禁用、「取消暂存文件」转为启用。[菜单补丁](../../../compat/gpui-component/PATCHFOLIO.md) · [AT-SPI 映射补丁](../../../compat/accesskit-atspi-common/PATCHFOLIO.md)
- macOS 的文件通知测试加入监听就绪标记，等主工作树和关联工作树的两个 FSEvents 流都收到标记，再排空夹具初始化通知并开始精确核对。先前版的同一专项 30 次中通过 2 次，修复后连续 40 次全通过。锁定的 macOS 原生全套测试通过 137 项。[文件通知测试](../../../src/git/repository.rs)

## 候选源码原生复验 · 2026-12-02

Windows x64 和 macOS arm64 从同一份 635 文件的源码归档构建。归档包含构建和打包清单、锁文件、工具链声明、本地兼容补丁、资源、源码和测试，SHA-256 为 `6a3de7f70a9b575fca0a82997140e38ecf045099fa10c34214f34f64efd52332`。两端均使用 Rust 1.100.1，并在登录的原生桌面用隔离 Git 夹具验证调试版程序。界面计时包含自动化开销。

### macOS arm64 · macOS 27.2.1

- `cargo build --locked -j 4` 成功，`cargo test --locked -j 4` 通过 140 项，包括 FSEvents 仓库通知回归。
- 同字节的 21,472 字节夹具各打开三次，Markdown 和纯文本的中位数分别为 313 毫秒和 306 毫秒。历史页隐藏时从外部新增提交，切回后新旧提交均可见，应用继续运行。
- 3,000 段 Markdown 预览在 1,438 毫秒后显示正文。在预览中直接按 `⌘A`、`⌘C`，剪贴板的 108,015 个字符与预期文本逐字一致。滚动带末尾图片的夹具后，截图确认本地图片已绘制。测试后恢复剪贴板。
- `agent-desktop` 在 1440×901 窗口逐页验证首页、仪表盘、设置、文件、变更、历史、仓库操作、整理、冲突。`Shift+F10` 打开聚焦对象的菜单，`Esc` 恢复焦点，再次触发仍对应原对象。系统辅助功能接口报告「取消暂存文件」和「继续」禁用，Git 工作区、索引、HEAD、Stash 和合并状态保持。
- Markdown 命令浮窗首焦位于「取消」。打开浮窗、在初始焦点按 Return 及按 Esc 均启动零次。Tab 到「执行」后按 Return 只启动一次，核对了工作目录、标准输出、标准错误和退出码 7。

### Windows x64 · Windows 10 10.0.19042.487

- MSVC 14.44 的 `cargo build --locked --offline` 成功，`cargo test --locked --offline --all-targets --no-fail-fast` 通过 130 项，另有 4 个测试内部的子进程通过。首轮发现暂存回归夹具的文件名包含 Windows 不允许的 `*`。修订夹具保留方括号、空格和连字符的字面路径断言，复跑通过。[暂存回归测试](../../../src/git/changes.rs)
- 在 1440×900、100% 缩放的登录桌面会话中，19,640 字节的同字节夹具各打开三次，Markdown 和纯文本的中位数分别为 293 毫秒和 208 毫秒。历史页隐藏期间从外部新增提交，切回后可见新旧提交。
- 3,000 段 Markdown 预览在 1,372 毫秒后显示正文，滚动后确认文末图片已绘制。`Ctrl+A`、`Ctrl+C` 复制的 93,025 个字符与预期渲染文本逐字一致。
- 目录内容搜索在 1,260,024 字节的文件中命中 `bulk.txt:12001:1`，覆盖大文件尾部的匹配。
- UI Automation 核对了文件暂存前后两项菜单的禁用状态，点击禁用项后索引无变化。右键另一个未选文件并暂存时，Git 索引只写入该目标，暂存 blob 与磁盘文件一致。

同一归档在 Linux 通过格式检查、严格 Clippy、锁定构建和 142 项测试。

## Windows x64 Release 桌面补验 · 2026-12-02

在 Windows 10 专业版 x64（10.0.19042）的已登录控制台会话中，用隔离 Git 夹具复验提交 `12cf64ce6f074db07d0849745ceb022dc136d144`。候选由 Rust 1.100.1 和 MSVC 14.44 执行 `cargo build --release --locked --offline -j 2` 构建，EXE 的 SHA-256 为 `d77179726ea968dacd604a398ed26f7273e8e43b1e72ff4c7200ff651c166f8a`。窗口为 1206×642、100% 缩放。以下耗时是包含自动化开销的单次观测。

- 启动后自动恢复到单仓库仪表盘，显示主工作树和一个关联工作树。从发起关联工作树的外部 Git 提交，到 UI Automation 读到仪表盘中的提交标题，耗时 600 毫秒，全程无需手动刷新。历史页隐藏期间在主工作树新增提交，切回历史后新旧提交均可见。
- 含中文和带重音字符的普通文本正常打开，从点击文件到 UI Automation 读到正文标记耗时 284 毫秒。独立的短 Markdown 夹具在文末引用本地 PNG，截图像素核对确认图片已绘制。
- 3,000 段 Markdown 从点击预览到 UI Automation 读到末尾标题耗时 246 毫秒，读取的全文与预期一致。`agent-desktop` 1.2.0 实际点击两个夹具的「预览」按钮，并在长文预览中直接发送 `Ctrl+A`、`Ctrl+C`，四次操作均未使用回退。复制前未滚动到末尾，剪贴板文本统一为 LF 后，93,025 个字符与预期渲染文本逐字一致。
- 测试结束后恢复剪贴板和应用数据，设置及最近项目文件的 SHA-256 与验前一致。候选进程已退出，测试计划任务已注销。测试前的 PowerShell 进程已退出，桌面回到资源管理器。
