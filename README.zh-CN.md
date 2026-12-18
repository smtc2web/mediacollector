# mediacollector

[![CI](https://github.com/smtc2web/mediacollector/actions/workflows/ci.yml/badge.svg)](https://github.com/smtc2web/mediacollector/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/mediacollector.svg)](https://crates.io/crates/mediacollector)
[![docs.rs](https://docs.rs/mediacollector/badge.svg)](https://docs.rs/mediacollector)
[![MSRV](https://img.shields.io/badge/MSRV-1.85-blue.svg)](Cargo.toml)

跨平台、只读的 Rust 媒体会话采集库。

`mediacollector` 读取 Windows SMTC 与 Linux MPRIS 暴露的播放会话，统一成一套数据模型，
支持枚举全部会话、按应用过滤、事件通知和位置插值。它同步、不绑定异步运行时、没有全局状态。

> 状态：`0.0.x` 实验阶段。前两个消费方迁移完成前，公共 API 可能随 0.0 版本变化。

## 平台支持

| 平台 | 媒体源 | 状态 |
| --- | --- | --- |
| Windows 10 1809+ | SMTC（System Media Transport Controls） | 支持 |
| Linux | MPRIS2 over D-Bus | 支持 |
| macOS | — | 不支持 |
| Android / iOS / Web | — | 不支持 |

macOS 没有公开的跨应用「正在播放」读取 API：`MPNowPlayingInfoCenter` 只能写，
私有 `MediaRemote` 不稳定且无法上架 App Store。crate 在 macOS 上仍可编译，
但 `Manager::new()` 返回 `Error::UnsupportedPlatform`。

## 能做什么

- 统一的 `SessionInfo`：标题、艺术家、专辑、专辑艺术家、音轨号、时长、位置、播放状态、
  应用身份、封面。
- 多会话是一等公民：`snapshot()` 返回全部会话。
- `current(&Selection)`：按应用过滤，并按「正在播放 > 有 track > OS 当前会话 > 最近变化 > id」
  稳定选择。
- 会话增删与语义变化事件。
- 位置可用 `SessionInfo::position_at` 按调用方自己的节奏插值。
- 封面解析为原始字节，或保留 URL；不内置 HTTP，不使用全局缓存。

库**不**提供播放控制、HTTP 封面下载、`data:` URI、`mm:ss` 格式化或 `serde` 派生；
这些属于消费方。

## 安装

```toml
[dependencies]
mediacollector = "0.0.3"
```

`0.0.1` 在 Windows 上不可用：SMTC 后端过早读取 WinRT 异步结果，任何查询都会返回
`BackendUnavailable`，Windows 请锁 `0.0.2` 及以上。Linux 侧只是 `file://` 封面的
百分号编码解码有问题，本版本起修好。

想直接跟仓库而不是 crates.io：

```toml
[dependencies]
mediacollector = { path = "../mediacollector" }
```

Linux 下通过 `mpris` crate 链接系统 libdbus。静态/musl 构建可开 vendored：

```toml
mediacollector = { version = "0.0.3", features = ["vendored-dbus"] }
```

## 快速开始

```rust,no_run
use std::time::Instant;
use mediacollector::{Manager, Selection};

fn main() -> Result<(), mediacollector::Error> {
    let manager = Manager::new()?;

    for session in manager.snapshot() {
        println!("{}: {:?}", session.app.display_name(), session.track);
    }

    if let Some(current) = manager.current(&Selection::all()) {
        if let Some(position) = current.position_at(Instant::now()) {
            println!("{} at {position:?}", current.app.display_name());
        }
    }

    Ok(())
}
```

### 事件

```rust,no_run
use std::time::Duration;
use mediacollector::{Event, Manager};

let manager = Manager::new()?;
let events = manager.events();

loop {
    match events.recv_timeout(Duration::from_secs(1)) {
        Ok(Event::SessionAdded(info)) => println!("added: {}", info.app.display_name()),
        Ok(Event::SessionUpdated(info)) => println!("updated: {}", info.app.display_name()),
        Ok(Event::SessionRemoved(id)) => println!("removed: {id}"),
        Ok(_) => {}
        Err(mediacollector::EventRecvError::Timeout) => continue,
        Err(_) => break,
    }
}
```

`Manager::events()` 返回独立的接收器，因此消费线程可以阻塞等待，同时主线程仍可安全地
drop `Manager`。

### 过滤

`Selection::with_app_filter` 每行一个模式，大小写不敏感地匹配应用 id 与显示名；
`*` 或空串表示全部。

```rust,no_run
use mediacollector::{Manager, Selection};

let manager = Manager::new()?;
let current = manager.current(&Selection::with_app_filter("spotify\nvlc"));
```

过滤器是纯选择函数，不是 Manager 配置。切换过滤器不会重启后台 watcher；
需要时构造新的 `Selection` 即可。

## 位置语义

后台按 500ms（有播放）/1s（全部暂停）校准位置锚点，但**不**为位置变化发 tick 事件。
渲染时调用 `SessionInfo::position_at(now)`：

- `Playing`：按播放速率外推。
- 其它状态：返回冻结的位置。
- 结果会夹到 track 时长。

超过 1 秒的 seek 不连续会以 `Event::SessionUpdated` 上报。

## 封面

- Windows 缩略图与可读的 Linux `file://` 路径返回 `ArtworkSource::Bytes`，并嗅探 MIME。
- `http(s)` 或不可读 URL 返回 `ArtworkSource::Url`；库不会抓取。
- 每个 Manager 一个有界封面缓存：默认 32 首、单图 10 MiB。
- 库会读取本地 MPRIS 播放器给出的 `file://` 文件；把封面转发给不可信客户端前请评估路径敏感性。

## Feature

| Feature | 默认 | 说明 |
| --- | --- | --- |
| `tracing` | 否 | 通过 `tracing` facade 输出 debug/warn；不安装 subscriber。 |
| `vendored-dbus` | 否 | 通过 `mpris/dbus-vendored` 从源码构建 libdbus（Linux）。 |

## MSRV

Rust 1.85（edition 2024）。Linux 集成测试使用的 `mpris-server` 是 dev-dependency，
当前需要更新的编译器；请在 stable 上运行。库本身在 CI 上用 1.85 检查。

## 开发

```bash
# Linux：集成测试需要私有 session bus
dbus-run-session -- cargo test --all-targets

cargo fmt --check
cargo clippy --all-targets --features tracing -- -D warnings
cargo doc --no-deps --features tracing
```

Windows 集成测试不自动化（需要真实 SMTC 会话）；用
`cargo run --example sessions` / `cargo run --example watch` 做手工冒烟。

设计文档见 `docs/design.md`。

## 发布

推送 `vX.Y.Z` tag 会触发 `.github/workflows/release.yml`：校验 tag、`Cargo.toml`
版本和 `CHANGELOG.md` 小节，运行检查与测试，通过 Trusted Publishing（OIDC，无需
保存 token）发布到 crates.io，并创建附带 `.crate` 的 GitHub Release。
crates.io / GitHub 的一次性配置与发布步骤见 [`docs/releasing.md`](docs/releasing.md)。

## License

MIT，见 [LICENSE](LICENSE)。
