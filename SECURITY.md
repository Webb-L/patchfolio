# Security Policy / 安全策略

## Supported versions / 支持的版本

Security fixes are provided for the latest released version only.
仅为最新发布的版本提供安全修复。

| Version / 版本 | Supported / 是否支持 |
| --- | --- |
| Latest release / 最新发布版 | ✅ |
| Older releases / 旧版本 | ❌ |

## Reporting a vulnerability / 报告漏洞

**Please do not open a public issue for a security problem.**
**请不要用公开 Issue 报告安全问题。**

Use GitHub's private vulnerability reporting: open the repository's **Security** tab and choose **Report a vulnerability**. Please include:

通过 GitHub 的私密漏洞报告提交：打开仓库的 **Security** 标签页，选择 **Report a vulnerability**，并说明：

- the Patchfolio and Git versions and your operating system / Patchfolio 和 Git 版本、操作系统；
- what the problem is and its impact, for example unexpected file or repository writes, command execution, or credential exposure / 问题及影响，例如意外的文件或仓库写入、命令执行或凭据泄露；
- steps to reproduce, ideally with a temporary repository / 复现步骤，最好使用临时仓库；
- logs or screenshots with credentials and private paths removed / 已移除凭据和私有路径的日志或截图。

We aim to acknowledge a report within 7 days and to tell you what we plan to do within 30 days. Please give us a reasonable time to fix the problem before you disclose it publicly.

我们会尽量在 7 天内确认收到报告，并在 30 天内告知处理计划。请在公开披露之前留出合理的修复时间。

## Scope / 范围

In scope: Patchfolio's own code, including how it runs the system Git, handles paths, writes files, and stores settings. Problems in Git itself, in the operating system, or in third-party dependencies should be reported to their maintainers. If a bundled third-party component under `compat/` is affected, report it here as well.

范围内：Patchfolio 自有代码，包括调用系统 Git、处理路径、写入文件和保存设置的方式。Git 本身、操作系统或第三方依赖的问题请向其维护者报告。如果受影响的是 `compat/` 下随仓库保留的第三方组件，也请在此报告。
