# 终态通知服务

`notifier` 接收已经提交的运行终态，并通过独立线程投递到宿主原生通知和 QQ。线程的结果保存在本模块中，业务状态由调用方维护。Windows 原生通知、DPAPI 和 OpenID 绑定由宿主接线。

## 宿主接线

1. 实现 `ToastSink` 及 `SecretCipher`。宿主可以在保存设置时用 `ProtectedAppSecret::protect` 获得密文，并在重新加载时用 `ProtectedAppSecret::from_ciphertext` 恢复配置。勾选「记住密钥」时由宿主保存 `ciphertext()`，会话凭据仅需在内存中保留。`MemorySecretCipher` 是测试桩，其句柄随实例销毁而失效。
2. 启用 QQ 时构造 `QqClient`，为每个勾选的接收方填写对应 OpenID。生产默认鉴权根地址为 `https://bots.qq.com`，消息根地址为 `https://api.sgroup.qq.com`。端点覆盖适用于可信部署或本地回环测试，客户端为根地址追加协议路径。TLS 使用 `rustls` 和 `ring`，通过 WebPKI 根证书验证服务器。
3. 按应用生命周期持有 `NotificationDispatcher`。提交终态后，把 `TerminalEvent` 和已有的 `Option<NotificationImage>` 交给 `dispatch`。图片可以使用共享 `Arc<[u8]>` 包装。宿主如需在没有缓存帧时附上 Logo，应传入已有的 Logo 字节。
4. `DispatchOutcome::Queued` 表示已入队。可以丢弃收据，或在后台等待报告。`Duplicate` 表示当前派发器已接受该 `run_id`，包括此前的发送失败。队列默认等待至多 20 项，满时立即返回 `QueueFull`。派发器销毁时，已入队工作继续异步处理，进程退出前的等待策略由宿主决定。

默认通知完成、反查保护、异常和自定义终态，手动停止可选。未注入的渠道视为关闭。工作线程按投递顺序保留最近 100 条报告，并通过 `log` 的 `notifier` 目标写入告警。宿主应将 `run_id` 在派发器生命周期内保持唯一，以便精确去重。

## QQ 设置面板

- `test_connection` 强制刷新令牌，用于核验凭据。`send_test_message` 给每个已勾选目标发送测试内容，测试图片由宿主提供。界面的后台任务可直接调用这两个同步方法。
- 单聊和群聊各自处理。启用的部分目标缺少 OpenID 或发送失败时，其他目标仍会尝试投递。发送文字后，PNG 或 JPEG 以原始内存字节上传，合并后按 `file_info` 发送图片消息。
- 图片大小上限为 20 MiB。启用附图时，缺少帧及备用图片、格式错误、超限、上传失败或推送失败均记录图片告警。已提交的文字单独保留发送结果。图文测试只在该目标的文字和图片均接受提交时通过，单独测图时只检查图片结果。
- 每次 HTTP 请求默认总时限 10 秒。令牌使用单调时钟提前刷新，HTTP `401` 清除对应令牌。已尝试的主动消息不会自动重放，避免因响应失败而重复提醒。

## 验证

在工作区的 `crates` 目录执行以下命令。

```powershell
cargo test -p notifier --all-features
cargo test --workspace
cargo clippy -p notifier --all-features -- -D warnings
```

本地回环 HTTP 测试验证协议报文和失败隔离。真实 QQ 账号权限、OpenID 绑定、DPAPI 作用域及系统 Toast 需要桌面宿主实机验收。
