# 技术调研 · Patchfolio

## 1. GPUI Kit 与无障碍

**决定**　固定 GPUI Kit 0.11.0，使用其门面与配套 `gpui-pre` 0.3.14 系列。保持 X11 与 Wayland 后端。平台后端集成 AccessKit，Kit 的常用控件和自绘区域统一接入语义树。用 `test-support` 验证关键节点，实际播报与动作列入实机矩阵。

**理由与取舍**　单独选 GPUI 版本会增加布局、组件与平台后端不一致的风险。0.11.0 清单已明确配套版本，无需增加独立的 `accessibility` Cargo 功能开关。上游锁定依赖图要求 Rust 1.92 或以上，项目最低版本在锁定自身依赖后核验。 [发布清单](https://docs.rs/crate/gpui-kit/0.11.0/source/Cargo.toml) · [安装指南](https://github.com/longbridge/gpui-kit/blob/v0.11.0/website/docs/installation.md) · [无障碍指南](https://github.com/longbridge/gpui-kit/blob/v0.11.0/website/docs/accessibility.md)

## 2. Git 机器接口、仓库身份与路径

**决定**　以系统 Git 为执行方。用 `rev-parse` 获取真实工作树根路径、独立 Git 目录及共享 Git 目录。状态用 `status --porcelain=v2 -z --branch`，工作树用 `worktree list --porcelain -z`，Diff 文件信息用带 `-z` 的机器输出，未合并索引用 `ls-files -u -z`。单值路径输出按其协议剥除记录终止符，保留路径内的空白和换行。进程参数保留原生路径，按字面路径匹配，明确分隔选项和路径。输入的提交引用用 `rev-parse --verify --end-of-options` 解析为完整提交 ID。

**理由与取舍**　Git 原生命令沿用本机配置、认证和签名。机器格式与参数分隔解决本地化文本、重命名记录和特殊字符歧义；展示用路径与执行用路径各保留自身所需的精度。 [状态格式](https://git-scm.com/docs/git-status/2.43.0) · [工作树格式](https://git-scm.com/docs/git-worktree/2.43.0) · [引用解析](https://git-scm.com/docs/git-rev-parse/2.43.0) · [差异输出](https://git-scm.com/docs/git-diff/2.43.0)

## 3. 固定历史分页与增量刷新

**决定**　查询开始时固定筛选及其可达根提交 ID。用单次稳定遍历的同一结果序列计算泳道、发布分页，再由列表虚拟化按需渲染。外部引用移动后触发一次合并刷新并创建新查询代次。被替换的子进程可取消和回收，迟到结果按代次丢弃；单次查询结束前依旧使用同一基准。

**理由与取舍**　每一页重新解析分支名会在分支移动时形成重复或遗漏。单次遍历可分批发布并复用前一页末尾的泳道状态。Git 读取失败时应展示当前查询的可重试错误。 [历史遍历](https://git-scm.com/docs/git-rev-list/2.43.0)

## 4. 部分暂存与进行中的操作

**决定**　部分暂存从索引到工作区的差异生成选中补丁，部分取消暂存使用 HEAD 到索引的差异并反向应用。无提交仓库按空树处理。进入工作树写入队列后重读所需基准，用 `git apply --cached` 整体校验并更新索引。区分变更过期、补丁无法匹配以及 Git 执行失败；失败后核对实际索引和工作区状态。

用 `rev-parse --git-path` 查找工作树对应的操作状态。Git 的 index stage 1、2、3 用于读取三方内容，允许某侧不存在。结合操作类型说明实际基准、当前和传入项。特别是变基时按当前重放语义标记内容，并区分 `rebase-apply` 下的变基和外部补丁操作。继续与中止按 Git 的操作语义派发并在结束后核对状态。

**理由与取舍**　在 UI 手动整体重写工作区文件会破坏同时存在的已暂存与未暂存修改。由 Git 应用补丁可保留索引校验与锁。预检不能代替实际写入校验，应用内协调和 Git 锁负责各自可覆盖的竞争范围。 [应用补丁](https://git-scm.com/docs/git-apply/2.43.0) · [索引阶段](https://git-scm.com/docs/git-ls-files/2.43.0) · [变基语义](https://git-scm.com/docs/git-rebase/2.43.0) · [合并中止](https://git-scm.com/docs/git-merge/2.43.0)

## 5. 三平台打包与验证

**决定**　各目标平台原生构建锁定依赖并通过 cargo-packager 产出 AppImage、Windows 安装程序及 DMG。首轮环境参照上游开发前提，安装、执行 Git、焦点和读屏通过后再确定最低系统版本。

**理由与取舍**　Linux、Windows 和 macOS 的应用构建、显示服务和安装行为各有原生依赖。交叉编译结果可用于补充检查，安装启动和读屏仍用原生环境验收。 [打包格式](https://github.com/crabnebula-dev/cargo-packager#supported-packages)

## 6. 界面本地化

**决定**　简体中文用 `zh-CN`，英文用 `en`。应用文案使用与 Kit 一致的 rust-i18n 消息资源，Kit 自带控件复用 `gpui_kit::component::set_locale`。平台系统语言与保存的选择解析为同一个有效语言，英文用于不受支持的语言及缺失消息回退。以消息键与插值参数的双语覆盖检查发现缺漏。

**理由与取舍**　Kit 0.11.0 的组件包已提供英文和简体中文资源以及语言设置接口。沿用这套机制可同步组件和应用文案。原生系统对话框及 Git 原始诊断由各自的运行环境决定语言。 [组件语言接口](https://github.com/longbridge/gpui-kit/blob/v0.11.0/crates/component/src/lib.rs#L126-L162) · [组件翻译资源](https://github.com/longbridge/gpui-kit/blob/v0.11.0/crates/component/locales/ui.yml)

## 当前证据边界

Git 2.43 的机器接口已查阅上游文档；本机 Git 2.56.1 的临时仓库探针通过嵌套仓库、特殊字符路径、关联工作树、部分暂存及反向取消、固定提交历史和常见冲突恢复路径。该结果验证 Git 行为。应用层、Git 2.43 的实跑与三平台构建和读屏按 [验收指南](quickstart.md) 在实施阶段验证。
