# notify 9.0.0

本目录来自 crates.io 的 `notify` 9.0.0，保留原有 CC0 许可证。[上游版本](https://crates.io/crates/notify/9.0.0)

inotify 的路径、子树查找和监听描述符索引共享同一个绝对路径。事件报告路径与绝对路径的原始字节一致时也复用这份存储。

`INotifyWatcher::new_with_prune` 允许应用在遍历和动态跟踪时跳过指定的递归子树。显式监听保留自己的根，事件的路径拼写保持原有语义。上游提供等效的路径共享和剪枝后可移除此补丁。
