# 连接现有 Chrome

部分 Chrome build 可以为已经运行的 profile 提供入站远程调试端点，从而保留 cookie、登录态和扩展。这是浏览器控制的能力，不是 cdpkit 提供的功能；它与使用 `--remote-debugging-port` 启动独立实例的方式互补。

## 先确认浏览器支持

入口、最低版本、策略限制和批准流程可能随 Chrome 版本、发布渠道、平台及管理员策略变化。不要假设某个版本号以上的所有 Chrome 都提供相同开关。请在实际部署的浏览器上确认：

1. 检查 `chrome://inspect/#remote-debugging` 是否提供类似 **Allow remote debugging for this browser instance** 的选项。
2. 启用后，确认 Chrome 在当前 user data 目录生成 `DevToolsActivePort`。
3. 发起连接，并接受 Chrome 显示的入站连接批准提示。无人值守客户端可能一直阻塞或被拒绝，直到用户批准。

如果没有该选项或批准流程，请改用 `--remote-debugging-port` 和独立 `--user-data-dir` 启动 Chrome。

## 为什么 `CDP::connect("localhost:port")` 可能不可用

在这种入站调试流程中，部分 build 会禁用 HTTP discovery 端点，使 `/json/version` 返回 404 等错误。`CDP::connect("host:port")` 固定依赖该端点，因此在这种情况下无法发现 WebSocket URL。

应读取浏览器写入的 `DevToolsActivePort`，再把完整 URL 传给 `CDP::connect_ws_with_timeout`。

## 读取 `DevToolsActivePort`

该文件通常包含端口和 browser WebSocket 路径：

```text
<端口>
<ws路径>
```

例如：

```text
9222
/devtools/browser/b0e3c5a1-...
```

Chrome 每次启动时都可能更换端口和 browser ID，不要硬编码。默认 profile 的常见位置如下：

| 平台 | 路径 |
|---|---|
| Windows | `%LOCALAPPDATA%\Google\Chrome\User Data\DevToolsActivePort` |
| macOS | `~/Library/Application Support/Google/Chrome/DevToolsActivePort` |
| Linux | `~/.config/google-chrome/DevToolsActivePort` |

非默认 profile、其他渠道、Chromium 内核浏览器及自定义 `--user-data-dir` 会使用不同目录。应定位当前浏览器实际使用的 user data 目录，不要直接假设上述路径。

## 使用 cdpkit 连接

不要直接按行索引或 `unwrap`，而应校验两行内容。Chrome 启动期间，文件可能尚未写完整、已经过期，或属于另一个 profile。

```rust
use cdpkit::CDP;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::time::Duration;

fn read_devtools_ws_url(path: &Path) -> Result<String, io::Error> {
    let content = std::fs::read_to_string(path)?;
    let mut lines = content.lines();

    let port_text = lines
        .next()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "缺少 DevTools 端口"))?
        .trim();
    let port: u16 = port_text
        .parse()
        .map_err(|_| io::Error::new(ErrorKind::InvalidData, "DevTools 端口无效"))?;
    if port == 0 {
        return Err(io::Error::new(ErrorKind::InvalidData, "DevTools 端口为零"));
    }

    let ws_path = lines
        .next()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "缺少 WebSocket 路径"))?
        .trim();
    if !ws_path.starts_with("/devtools/browser/")
        || ws_path.chars().any(char::is_whitespace)
    {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "browser WebSocket 路径无效",
        ));
    }
    if lines.any(|line| !line.trim().is_empty()) {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "DevToolsActivePort 包含意外的额外内容",
        ));
    }

    Ok(format!("ws://127.0.0.1:{port}{ws_path}"))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = Path::new(
        r"C:\Users\<you>\AppData\Local\Google\Chrome\User Data\DevToolsActivePort",
    );
    let ws_url = read_devtools_ws_url(path)?;
    let cdp = CDP::connect_ws_with_timeout(&ws_url, Duration::from_secs(10)).await?;

    println!("已连接到现有 Chrome");
    cdp.close();
    cdp.closed().await;
    Ok(())
}
```

如果 Chrome 刚启动，文件缺失或格式无效时应在有界时间内重试读取。WebSocket 握手失败后也应先重新读取文件再重试，因为格式合法的 URL 仍可能已经过期。完整 WebSocket URL 使用 `CDP::connect_ws` 或 `CDP::connect_ws_with_timeout`。连接托管的 `wss://` 端点需要启用 `wss` Cargo 功能。

## 共享浏览器的风险

- 连接会共享用户的 browser context、cookie、登录态、扩展、可见 target 和浏览器状态；命令可能影响真实浏览数据与窗口。
- Chrome 可能要求用户批准入站连接。拒绝、超时和批准被撤销都应作为正常运行结果处理。
- DevTools 和其他自动化工具也是 CDP client。多个 client 之间没有状态隔离：它们可能导航或关闭同一 target、改变 domain 配置、处理 dialog、修改 emulation，或以其他方式破坏彼此假设。应协调所有权，并预期外部状态变化。
- `Target::createTarget` 不传 `browserContextId` 时，会在共享的默认 browser context 中创建 target。
