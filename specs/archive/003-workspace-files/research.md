# 技术调研 · 工作区文件页

## 目录身份和后台读取

**决定**　由 `FolderView` 推导当前文件根。项目范围使用已打开的目录，单一范围使用发现并验证过的 `Worktree.root_path`。使用根目录身份和递增代次管理文件页，目录树按需读取一层，搜索在后台沿同一文件边界遍历，分批送入虚拟列表。应用内写入完成后刷新受影响目录，对相交的工作树调用 `RefreshQueue::refresh_worktree`。文件页重新进入和手动刷新时复核目录与当前文档，覆盖未被 Git 监听的普通目录。

**依据**　`select_scope`、`prune_scopes` 和项目替换分别处理普通选择、工作树失效与关闭项目。现有刷新队列按工作树身份通知 Git 视图，不能表示所有普通文件。已有的 `search_paths` 通过 `git ls-tree` 搜索固定的 HEAD，只适用于历史版本。[范围选择](../../../src/ui/folder/scope.rs) · [工作区](../../../src/ui/folder.rs) · [历史路径查询](../../../src/git/history/search.rs) · [刷新队列](../../../src/git/repository.rs)

**比较过的做法**　整棵树预读或建立全文索引会延长首次打开并引入失效状态。仅遍历已发现的工作树会漏掉项目中的普通目录及文件。

## 文件写入和系统操作

**决定**　文件层保留 `PathBuf` 和 `OsStr`，通过 `cap-std` 与 `cap-fs-ext` 3.4.6 持有根目录句柄，逐段打开普通目录，文件打开使用不跟随链接的选项。Windows 同时拒绝重解析点和设备、数据流、尾点或尾空格等路径别名。保护当前根、已知工作树及 Git 元数据，递归操作逐层检查嵌套仓库标记和受保护路径。

用系统的无覆盖原语发布新名称。新文件和目录使用独占创建。复制在目标父目录暂存完整结果。Linux 和 macOS 用已在锁文件中的 `rustix` 1.1 的 `renameat_with(NOREPLACE)`。Windows 通过 `NtOpenFile` 相对已验证的源父目录打开文件或目录，通过 `NtSetInformationFile(FileRenameInformation)` 相对已验证的目标父目录发布，设置 `ReplaceIfExists=false`。同卷移动用同一无覆盖操作，跨卷失败时保留来源及目标，提示用户可分别复制和回收。[Windows 文件改名结构](https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information)

保存和跨文件替换复用单文件写入。先在目标父目录写完整内容，保留权限并同步，再校验路径身份和内容摘要并发布。已知工作树写入沿用 Git 层的工作树锁，涉及多个工作树时按稳定顺序取得锁。外部进程仍可能在最后一次复核和发布之间改写同一对象。跨平台文件系统提供单次原子替换，本计划用句柄、最后复核和错误反馈约束这一窗口。

打开及定位调用 GPUI 的系统接口。Linux 和 macOS 使用 `trash` 5.4.0 调用系统回收站。Windows 使用 `ITransferSource::RecycleItem` 并指定系统回收站，只在收到回收条目时报告成功。目录枚举使用已验证句柄的完整路径，以保留 SMB 所需的 UNC 前缀。Windows 没有网络路径回收站，应用在调用 Shell 前拒绝这类目标。各平台均先确认目标，再复核路径和身份，并报告系统拒绝或取消。[文件操作](../../../src/files/operations.rs) · [Windows 路径](../../../src/files/platform.rs) · [Windows 回收实现](../../../src/files/platform/recycle.rs) · [RecycleItem 文档](https://learn.microsoft.com/windows/win32/api/shobjidl_core/nf-shobjidl_core-itransfersource-recycleitem)

**比较过的做法**　单次 `canonicalize` 无法约束后续路径变化。默认重命名可能覆盖刚出现的目标，原地截断会在中断时破坏文件。跨卷自动摘除源文件需要额外的失败恢复协议。

Windows 原生验收中，通用删除接口在 SMB 路径上把带回收偏好的请求降级为永久删除。复验使用隔离夹具，切换到专用回收接口后，普通卷的文件进入回收站，SMB 上的文件保留原字节。[原生复验](quickstart.md#windows-复验)

## 文本及替换

**决定**　沿用 GPUI Kit 的 `EditorState` 和现有撤销、剪切板、焦点与输入法处理。文件层区分 UTF-8、带 BOM 的 UTF-8 与需交给系统应用的文件，保留原换行样式和最后一行终止状态。编辑器搜索和替换作用于草稿。根目录内容搜索按非空字面文本匹配磁盘内容，结果携带行号及字节范围。路径快速打开按原生路径的显示文本做大小写无关的子串匹配。

跨文件替换按文件预览命中片段与修改，选中的文件逐个复核和发布。保留原有换行，跳过不可读、内容过期、含未保存草稿或不再符合路径约束的目标。部分成功与失败逐项反馈。跨文件替换按顺序处理，作用范围变更或取消时在单文件边界停下。

**依据**　冲突编辑已经用同一编辑器。目录读取和写入可沿用后台任务及状态代次模式。版本比对必须包含原内容，不能仅由大小和修改时间推断。[冲突编辑](../../../src/ui/conflicts.rs) · [历史查询的取消模式](../../../src/ui/folder/path_search.rs)

**比较过的做法**　对所有结果一次写入会失去预览差异和部分失败定位。系统配置目录的持久化替换记录对本功能的确认和恢复没有必要。

## 三种忽略文件

**决定**　通过受根目录约束的目录遍历读取实际文件和普通规则文件，复用已锁定的 `ignore` 0.4 的 `GitignoreBuilder` 编译模式。对 `.gitignore` 和 `.ignore` 共用带来源与行号的规则记录，搜索读取已保存规则，规则测试对正在编辑的规则文件换入草稿。同种格式优先使用最深目录中的匹配，同一文件中最后一条匹配生效。文件页搜索的 `.ignore` 优先于 Git 排除规则，「包含忽略项」跳过忽略过滤，文件边界校验仍适用。

Git 规则沿有效工作树自上而下核对目录和目标，先去掉已剪枝祖先，防止后代的否定规则错误地重新纳入被排除目录。按 Git 的优先级读取当前工作树的 `.gitignore`、`info/exclude` 及有效全局排除文件，Git 元数据和配置只通过现有 Git 边界查询。规则测试区分模式命中和 Git 跟踪状态，使用 `git check-ignore -z -v --stdin` 与 `--no-index` 对照夹具。普通项目目录中的 `.gitignore` 可用于文件页的模式检查，按文件所在目录解释。

`.dockerignore` 使用独立的 Rust 模式匹配器，按 Docker/Moby `patternmatcher` v0.6.1 解释规则。先处理 BOM、注释、空白及路径清理，再匹配构建上下文相对路径及其父目录，保留最后匹配行。使用锁定依赖图中的 `regex` 1 承担经转义的模式编译，覆盖 `*`、`**`、`?`、字符类、否定与错误模式，保留来源行。该格式的匹配结果用于 Docker 测试面板。

**依据**　`ignore` 的 `matched_path_or_any_parents` 明示直接否定命中可先于祖先，Git 要求逐段处理目录。搜索与测试共享规则优先级，但安全遍历需要控制每次磁盘打开。`WalkBuilder` 内部读规则时直接打开文件，`follow_links(false)` 控制的是条目遍历。[现有 Git 发现](../../../src/git/discovery.rs) · [Git 忽略规则](https://git-scm.com/docs/gitignore) · [ignore 匹配 API](https://docs.rs/ignore/0.4.35/ignore/gitignore/struct.Gitignore.html) · [Docker 构建上下文](https://docs.docker.com/build/concepts/context/#dockerignore-files) · [Moby 模式匹配](https://github.com/moby/patternmatcher/blob/v0.6.1/patternmatcher.go)

**比较过的做法**　直接把 Docker 模式交给 Git 的模式库会混淆根定位和目录规则。已查看的 `use-dockerignore` 0.0.1 仅提供行解析，`dockerignore-audit` 0.1.0 未返回语法诊断和来源。运行 Docker 构建来测试一条规则会引入守护进程和构建副作用。

## Markdown 和进程边界

**决定**　使用 GPUI Kit 已有的 `TextView::markdown` 与 Markdown AST，依编辑修订构建标题、链接和代码块定位。恰好标记为 `run-sh` 或 `run-powershell` 的代码块用自定义块渲染，整块可右键查看命令。覆盖预览链接及图片回调，工作区内的本地资源经过路径检查，外部资源保留为静态链接或占位。

复用原生浮窗及首焦取消的模式。默认确认回调保持浮窗状态，只有「执行」按钮消费最新命令快照。命令解释器固定为 Linux/macOS 的 `/bin/sh`，Windows 由系统目录定位 Windows PowerShell，使用 `-NoProfile -NonInteractive -EncodedCommand`，以锁内的 `base64` 0.22 编码 UTF-16LE 命令文本。启动失败、参数超限及解释器不可用显示明确状态。

将现有通用子进程管理移出 Git 专用模块供两个入口共用。复用 Unix 进程组及 Windows Job Object，关闭标准输入，并行排空两路输出，每路展示最近 256 KiB，截断时提示。停止时终止属本次组或 Job 的进程并等待回收。预览和初始化阶段只生成展示数据。

**依据**　GPUI 0.11.0 提供自定义 Markdown 块、链接/图片回调及可访问对话框。对话框默认将 Enter 交给确认动作，需要将该回调与实际运行分离。Git 的现有进程层已有两平台取消和子进程清理经验。[确认流程](../../../src/ui/conflicts.rs) · [进程管理](../../../src/process.rs) · [取消测试](../../../src/git/tests.rs)

**比较过的做法**　正则识别代码块会漏掉 Markdown 嵌套语法，原生代码块右上角动作无法覆盖整块右键。复用 Git 专用命令入口会继承 Git 参数和环境处理。交互终端需要另行处理标准输入和终端生命周期。

## 键盘、菜单和会话

**决定**　沿用 GPUI `PopupMenu` 孵化菜单，新增一个应用层入口统一鼠标位置与焦点位置。页面提供稳定的对象键和菜单项，共享对应按钮的动作与启用判断。保留弹出层自身的方向键、确认和取消处理，在实际焦点部件绑定菜单键及 Shift+F10。编辑器 F6 返回文件树导航，普通输入使用现有编辑动作。

新增 `Entry::Files` 作为内存页状态，恢复既有 Git 页面时沿用 `SessionEntry` 的已存值。保存会话时记录最后一个可持久化的仪表盘、变更或历史页面，原有会话格式继续可读。范围变更、项目替换、窗口关闭和页面内切换文件走同一个草稿检查流程。

**依据**　锁定版本的 `ContextMenuExt` 入口支持右键和长按，键盘打开需应用桥接。现有仓库操作分支和远端为合并标签，需调整为可聚焦、可定位的行，再预填已有表单。多数写操作已有确认及复核入口。[工作区会话](../../../src/ui/folder/session.rs) · [会话存储](../../../src/storage.rs) · [仓库操作](../../../src/ui/repository_actions.rs) · [窗口入口](../../../src/ui/mod.rs)

**比较过的做法**　逐页实现独立菜单会重复焦点恢复与安全检查。序列化新页枚举会让旧版本读取新设置出现未知值。

原生 X11 验收中，IBus 拼音发送的 Compound Text 使 GPUI 所用的 `xim-ctext` 0.3 解码失败。`compat/xim-ctext` 保留该依赖所需的 0.3 API，并转发给上游 0.5 的实现。应用继续使用原来的 GPUI 键盘和输入法入口。[Compound Text 解码实现](https://docs.rs/xim-ctext/0.5.0/src/xim_ctext/lib.rs.html)
