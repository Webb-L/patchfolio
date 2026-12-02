# Patchfolio · 桌面 Git 客户端

<!-- impeccable:product-schema 1 -->

## Platform

desktop

Linux x86_64 和 ARM64、Windows x64 和 ARM64、macOS arm64。Linux 覆盖 Wayland 和 X11。

## Stack

Rust、Longbridge GPUI Kit 0.11.0、系统 Git 2.43+。安装分发使用 cargo-packager。

## Users

日常管理本地仓库、审阅提交、提交部分改动及同步远程的开发者。工作场景包括同一个仓库的多个关联工作树，以及在界面与终端之间切换。

## Product Purpose

从提交关系进入文件差异，让用户在保留仓库和基准上下文的情况下审阅一次修改。日常暂存、提交与同步围绕同一仓库上下文进行，随后补齐集成、恢复和桌面持久化工作流。

## Operating Context

仓库已有分支、标签、远程和工作树。用户可以用系统的 SSH、凭据助手与签名配置，也可以用外部 Git 修改同一仓库。启动、加载与失败时，界面明确报告当前作用范围与可用动作。

## Capabilities and Constraints

- 第一阶段覆盖打开、初始化和克隆、多仓库和工作树、提交和差异审阅、部分暂存、提交、分支与远程同步。
- 第二阶段覆盖集成与恢复、三方冲突解决、标签、Stash、变更清单、搁置、补丁和工作树写操作。
- 第三阶段覆盖桌面布局与会话恢复、语法高亮和历史及路径搜索。
- 第一阶段提供简体中文和英文界面。默认跟随系统，也可手动选择语言并跨会话保留。新增功能继续覆盖首版支持语种。
- 托管平台 PR/MR 审查、通用编辑器、全文索引和插件市场属于独立扩展。
- 工程标识为 `patchfolio`。

## Product Principles

- 先把提交、文件和改动连在同一个审阅路径里。
- 对比和写入始终显示作用的仓库、工作树与版本。
- 真实仓库状态决定操作反馈。对过期选择，先刷新再让用户重试。
- 在 Linux、Windows 和 macOS 交付相同的核心路径。

## Accessibility & Inclusion

用键盘完成仓库切换、提交选择、文件导航及版本对比。焦点有可见标记并有读屏语义。深浅主题下，增删和冲突都同时用颜色、符号与文字表达。

[功能规格与验收标准](specs/archive/001-patchfolio/spec.md) · [全应用设计规范](DESIGN.md)
