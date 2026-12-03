# 技术调研 · GitHub Releases 新版本提醒

## 官方发布来源

- **决定** 官方 `Package Release` 工作流在各平台的应用编译步骤注入 `PATCHFOLIO_RELEASE_REPOSITORY=${{ github.repository }}`。Rust 通过 `option_env!` 读取并校验 `owner/repo`，同一身份用于读取发布列表和构造发布页。源码构建可显式传入经确认的同一配置。缺少配置或配置无效时静默结束检查。
- **依据** 现有脚本用同一个 Actions 仓库身份创建 Release 草稿。当前工作区没有远程配置或本地版本标签。同名公开仓库为空，缺少可与本地提交或发布流程关联的证据。官方发行验收须在维护者确认的真实发布仓库完成。[打包工作流](../../../.github/workflows/release.yml) · [草稿脚本](../../../.github/scripts/draft-release.sh) · [Actions 上下文](https://docs.github.com/en/actions/reference/workflows-and-actions/contexts#github-context)
- **考虑过的方案** 在 `Cargo.toml` 写入固定官方地址需要已确认的仓库身份。用户打开的 Git 项目可以属于任意仓库，其远程地址不能作为本应用发布来源。

## 匿名获取最高正式版本

- **决定** 匿名请求 `GET https://api.github.com/repos/{owner}/{repo}/releases`，设置 `User-Agent: Patchfolio` 和 GitHub JSON 媒体类型。按 `Link` 中的 `next` 信息逐页读取，完整成功后才从已公开的正式版中选择数值最高版本。每页最多 100 条，应用只保留当前最大版本。
- **依据** GitHub 可按提交时间或维护者的指定显示最新发布。较低版本也可能晚于较高版本发布。GitHub 的下一页链接可使用 `/repositories/{id}/releases` 路径。应用读取发布列表的下一页页码，向固定的 `owner/repo` 列表端点构造后续请求。中途出错就舍弃本次结果。匿名配额通常为每 IP 每小时 60 次请求，限流时结束本轮，下一次启动重新检查。[发布列表](https://docs.github.com/en/rest/releases/releases#list-releases) · [最新发布](https://docs.github.com/en/rest/releases/releases#get-the-latest-release) · [分页](https://docs.github.com/en/rest/using-the-rest-api/using-pagination-in-the-rest-api) · [限流](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api)
- **考虑过的方案** `/releases/latest` 不能保证数值最高。Git 标签列表缺少正式发布、预发布及草稿状态。

## HTTPS 客户端与失败处理

- **决定** 将锁文件已有的 `gpui-pre-reqwest` `0.12.15` 声明为直接依赖，关闭默认特性，启用 `blocking` 和 `rustls-tls-native-roots`。在后台执行 HTTPS 请求，禁止自动重定向，沿用 `serde_json` 解析。请求共享单调时钟的 15 秒截止时间，每页以剩余时长为请求超时，并将响应体限制为 16 MiB。结果超时、非成功状态、分页异常或响应无法解析时静默结束。
- **依据** GPUI 默认使用 `NullHttpClient`，锁内已有的客户端由资源组件引入，能复用 HTTP 与 TLS 栈。`RequestBuilder::timeout` 从连接覆盖至响应体读取。即使系统 DNS 清理延迟，窗口仍可使用，晚于截止时间的结果也会丢弃。新增直接依赖后核对锁文件和各平台构建。[依赖锁](../../../Cargo.lock) · [GPUI Kit 依赖](https://docs.rs/crate/gpui-kit-assets/0.11.0/source/Cargo.toml) · [请求超时](https://docs.rs/gpui-pre-reqwest/0.12.15/gpui_pre_reqwest/blocking/struct.RequestBuilder.html#method.timeout)
- **考虑过的方案** 外部 `gh` 或 `curl` 会增加安装前置条件。新增独立 HTTP 客户端会引入另一套依赖。

## 提醒界面与关闭记录

- **决定** 在 `Workspace` 启动时执行一次检查，以弱视图引用回投结果。在窗口底部用 GPUI Kit `StatusBar` 和 `Button` 呈现独立的非模态提醒。关闭版本记录存入系统应用数据目录的独立 JSON 文件，由存储层带锁读取、合并最大值并沿用原子落盘。
- **依据** `Workspace::new` 已派发会话恢复，`Workspace::render` 已有状态区及可访问控件。通用通知的关闭控件依赖悬停且使用英文读屏名称。`AppSettings::save` 写入整个快照，独立文件沿用 `RecentFolders` 的隔离方式，可避免与会话和主题写入冲突。[窗口入口](../../../src/ui/mod.rs) · [通知组件](../../../compat/gpui-component/src/notification.rs) · [本地存储](../../../src/storage.rs)
- **考虑过的方案** 弹出对话框会改变焦点。把新字段加入 `settings.json` 要同时协调现有全文件写入入口。独立文件缺失时表示没有关闭记录，旧设置无需转换。工作区及已知公开候选均无可验证的发布标签，已发布基线未知，本次规划保持现有开发版本。
