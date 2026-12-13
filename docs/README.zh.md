# cdpkit 中文文档

[English](../README.md) | **中文**

类型安全的 Rust [Chrome DevTools Protocol（CDP）](https://chromedevtools.github.io/devtools-protocol/)客户端，支持 async/await。

cdpkit 为浏览器级 CDP 连接和 attached-target session 提供生成的类型化命令与事件，并为动态工具提供原始命令与事件 API。

## 特性

- **直接 CDP 访问** — 通过类型化与原始 API 访问浏览器级连接和 attached-target session。
- **类型化绑定与原始逃生口** — 常规使用生成的命令和事件；动态工具可使用 `send_raw` 与 `observe`。
- **固定快照、可复现生成** — 从仓库内固定到不可变 revision 的官方 CDP 输入离线生成。
- **明确的多订阅者模型** — 每个订阅者有独立无界队列；匹配事件会广播，不会被订阅者竞争消费。

## 前置条件

启动 Chrome 并开启远程调试：

```bash
# macOS
/Applications/Google\ Chrome.app/Contents/MacOS/Google\ Chrome --remote-debugging-port=9222 --user-data-dir=/tmp/cdp-profile

# Linux
google-chrome --remote-debugging-port=9222 --user-data-dir=/tmp/cdp-profile

# Windows
"C:\Program Files\Google\Chrome\Application\chrome.exe" --remote-debugging-port=9222 --user-data-dir=%TEMP%\cdp-profile

# 无头模式
chrome --headless --remote-debugging-port=9222 --user-data-dir=/tmp/cdp-profile
```

如果 Chrome 已在运行，它可能合并到现有进程并忽略新的远程调试参数。请使用独立的 `--user-data-dir`，或先关闭现有进程。部分 Chrome build 也提供当前 profile 的入站调试流程，入口和批准行为可能变化，详见[连接现有 Chrome](connect-existing-chrome.zh.md)。

## 快速开始

```rust
use cdpkit::{page, target, CDP};
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cdp = CDP::connect("localhost:9222").await?;

    let created = target::methods::CreateTarget::new("https://example.com")
        .send(&cdp)
        .await?;
    let attached = target::methods::AttachToTarget::new(created.target_id)
        .send(&cdp)
        .await?;
    let session = cdp.session(attached.session_id);

    // 先订阅，再启用 domain 或触发其他会产生事件的操作。
    let mut loads = page::events::LoadEventFired::subscribe(&session).await?;
    page::methods::Enable::new().send(&session).await?;
    page::methods::Navigate::new("https://rust-lang.org")
        .send(&session)
        .await?;

    if let Some(event) = loads.next().await.transpose()? {
        println!("页面加载时间：{}", event.timestamp);
    }

    Ok(())
}
```

## 安装

```toml
[dependencies]
cdpkit = "0.7"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
futures = "0.3"
```

## 核心概念

- **CDP** — 浏览器级连接，用于创建或关闭 target 等浏览器命令。
- **Session** — owned、可克隆、绑定一个 attached-target session ID 的句柄。它会保持连接存活，是 `Send + Sync + 'static`，且不是 tab 抽象。
- **Commands（命令）** — 生成的 builder 使用 `Method::new(...).with_xxx(...).send(&sender).await?`。浏览器命令传 `&cdp`，attached-target 命令传 `&session`；没有合适类型绑定时使用 `send_raw`。
- **Events（事件）** — 类型化事件使用 `Event::subscribe(...).await`；原始 `CDP::observe(...)` 与 `Session::observe(...)` pattern 接受精确 method、带单个尾随 `*` 的前缀或单独的 `*`。观察事件与启用 CDP domain 是两个独立操作。

## 类型化与原始访问

以下片段承接快速开始，并复用其中的 `cdp` 与 `session`。生成的 builders 覆盖固定协议快照；原始 API 支持动态工具需求：

```rust
use cdpkit::{runtime, Sender};
use futures::StreamExt;

// 继续使用快速开始中创建的 cdp 与 session。
// 固定快照内的常规命令使用生成类型。
let _title = runtime::methods::Evaluate::new("document.title")
    .with_return_by_value(true)
    .send(&session)
    .await?;

// 无参数的原始浏览器命令不需要消费者直接构造 JSON。
let _version = cdp
    .send_raw("Browser.getVersion", Default::default())
    .await?;

// 原始观察也可使用单独的 "*" 匹配所有 method。
let mut network = session
    .observe(["Network.request*", "Network.response*"])
    .await?;
while let Some(event) = network.next().await {
    println!("{}: {}", event.method, event.params);
}
```

## 运行时契约

- `CDP::connect(...)` 接受 `host:port` 或 `http://host:port`，并发现 `/json/version`。完整 WebSocket URL 使用 `CDP::connect_ws(...)`。`ws://` 默认可用，`wss://` 需要启用 `wss` Cargo 功能。
- `AttachToTarget` 和 `SetAutoAttach` 使用 `flatten: true`；显式 `with_flatten(false)` 会返回 `CdpError::UnsupportedConfiguration`。
- 必须等待订阅注册完成，再启用 domain 或触发事件；此前的事件不会重放。
- 每个类型化或原始订阅者都有独立无界队列。匹配事件广播给所有订阅者，慢消费者需要自行控制内存占用。
- 所有基于 `Session` 的流，包括生成的 `Event::subscribe(&session)` 和原始 `Session::observe(...)`，都只按顶层 `sessionId` 过滤；它们不解释 target 生命周期，也不会在 detach 时自动结束。`Target.detachedFromTarget` 等连接级生命周期事件应通过 `CDP::observe` 或 `Event::subscribe(&cdp)` 观察。
- 最后一个公共 `CDP` 或 `Session` handle drop 后连接自动关闭。显式关闭使用 `CDP::close()`，通过 `CDP::closed().await` 等待完成，并用 `CDP::close_reason()` 查看原因。

## 文档

- [Crate README](../cdpkit/README.md) — 随 crate 发布的精简消费者指南
- [示例代码](../cdpkit/examples/) — 可运行示例
- [API Reference](https://docs.rs/cdpkit) — Rust API 文档
- [连接现有 Chrome](connect-existing-chrome.zh.md) — 浏览器提供的入站调试端点
- [协议快照来源](../cdpkit_codegen/protocol/README.md) — 固定 revision 与输入 hash

## 代码生成

`cdpkit_codegen` 从仓库内提交的 `browser_protocol.json` 和 `js_protocol.json` 快照生成 `cdpkit/src/protocol.rs`。常规生成离线且可复现：

发布的绑定通过 `CDP_PROTOCOL_REVISION` 暴露固定 commit；revision 与输入 hash
以[协议快照来源](../cdpkit_codegen/protocol/README.md)为唯一事实源。

```bash
cargo run -p cdpkit_codegen
```

不要手改 `cdpkit/src/protocol.rs`。需要明确更新协议快照时：

1. 选择不可变的上游 devtools-protocol commit。
2. 更新 `cdpkit_codegen/src/snapshot.rs` 中的 `PROTOCOL_REVISION`。
3. 运行 `cargo run -p cdpkit_codegen -- --update`。
4. 一起审查并提交两份 JSON 输入、来源记录和生成的 Rust 文件。

生成内容包括 CDP domains、类型化 method builders、response types、event types 和共享协议类型。CI 会从已提交输入重新生成，并检查结果字节级稳定。

## 开发验证

```bash
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo +1.75.0 check --workspace --all-targets --locked
```

## 许可证

采用以下任一许可证：

- Apache License, Version 2.0（[LICENSE-APACHE](../LICENSE-APACHE) 或 <http://www.apache.org/licenses/LICENSE-2.0>）
- MIT license（[LICENSE-MIT](../LICENSE-MIT) 或 <http://opensource.org/licenses/MIT>）

由您选择。

## 参考

- [cdp-use](https://github.com/browser-use/cdp-use)
- [chromiumoxide](https://github.com/mattsse/chromiumoxide)
