# 数据模型 · Patchfolio

| 实体 | 主要字段和关系 |
| --- | --- |
| Repository | `commonGitDir` 为共享仓库标识，关联引用、提交和多个工作树。 |
| Worktree | `gitDir` 标识工作树的独立状态，`rootPath` 是定位及命令运行范围。关联 Repository，记录当前 HEAD、分支或游离状态、锁定和可用性。 |
| Commit | 完整对象 ID、Git 父提交 ID、主题、作者、时间与显示引用。短哈希用于展示。 |
| HistoryQuery | `rootCommitIds`、引用/作者/日期/路径/关键词筛选、结果代次 `generation`、遍历位置和读取状态。 |
| Comparison | 两个有序的 `base` 与 `target`，绑定活动仓库和必要的工作树。端点为提交或工作区、暂存区等可变状态。 |
| FileChange | `path`、可选旧路径、索引和工作区各自状态、文本/二进制、Diff 分块及行。块和行同时保留源、目标坐标。 |
| MutationSelection | 绑定 Worktree、选中路径和行段、用于校验的 `snapshot`。仅在所需基准仍有效时执行。 |
| Operation | 工作树中的当前操作类型、阶段、冲突计数和可用后续动作。源状态来自 Git。 |
| Conflict | 路径、`indexStages` 的基准、当前和传入内容，及用户编辑中的结果。各侧允许缺项。 |
| ChangeList | 工作树、清单名称、变更成员。归类只影响应用视图。 |
| Shelf | 搁置标识、日期、所属仓库和路径、可恢复的数据及其工作区/索引来源。 |
| ViewState | 按工作树和入口形成 `viewKey`，记录选择、筛选、滚动与比较。应用设置保存布局、提交图位置、已打开仓库及可恢复浏览状态。 |
| AppSettings | `languagePreference` 记录跟随系统或用户显式选择的界面语言。第三阶段加入布局与会话设置。 |

## 字段约束

| 字段 | 约束 |
| --- | --- |
| `Repository.commonGitDir` | 必须由 Git 解析为绝对路径，共享对象和引用的一组工作树映射到同一仓库。 |
| `Worktree.gitDir`、`Worktree.rootPath` | 必须对应 Git 确认的独立工作树及其绝对根路径，用于状态定位和写入范围。 |
| `HistoryQuery.rootCommitIds`、`HistoryQuery.generation` | 每代次的根 ID 与筛选不可变。只有活动代次可更新对应视图。 |
| `Comparison.base`、`Comparison.target` | 两端属于同一仓库，工作区或暂存区端点必须绑定工作树；交换同步反转差异方向。 |
| `FileChange.path` | 保留机器输出的原始路径身份，作为字面路径执行。显示转义、截短和字符替换仅用于呈现。 |
| `MutationSelection.snapshot` | 绑定待写入所依赖的 HEAD、索引、路径内容或操作状态。重新验证失败时先刷新。 |
| `Conflict.indexStages` | 1 对应共同基准，2、3 对应当前操作的两侧；允许缺失。操作未确定时保留冲突事实，动作按已确认类型开放。 |
| `ViewState.viewKey` | 每个工作树的每个入口各有一个有效键，外部刷新及切换不会将其他入口结果写入该键。 |
| `AppSettings.languagePreference` | 第一阶段支持跟随系统、`zh-CN` 和 `en`。偏好缺失时跟随系统，系统语言无法匹配时解析为英文。保存偏好值，系统语言在启动时重新读取。 |

## 状态变化

- 查询从加载进入有结果、空结果或失败。下一页在同代次内追加。筛选或基准更新开启新代次，原代次进入已取消或已替换。
- 写操作从排队进入复核，随后执行或进入已过期。无论执行成功、失败还是中断，按实际 Git 结果刷新受影响范围。
- 可冲突操作从执行进入完成、失败或等待解决。解决单项刷新索引；继续和中止的最终状态从 Git 重新确认。
- 保存搁置先落盘可恢复数据，再按用户指令取出工作区改动。恢复失败保留搁置和实际变更状态。
