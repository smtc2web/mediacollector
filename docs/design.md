# mediacollector 设计文档

> 状态：v0.0.x 设计草案 · 2026-12-12
> 目标平台：Windows 10 1809+ / Linux（MPRIS2）
> 决策来源：四轮 grilling，所有分叉均按推荐选项定案

## 0. 一句话

`mediacollector` 是一个同步、运行时无关的 Rust 库：把 Windows SMTC 与 Linux MPRIS 的播放会话统一成同一套只读模型，支持多会话枚举、应用过滤、事件通知、位置插值和封面归一化；不包含播放控制、HTTP 下载、UI 格式化或平台私有 API。

## 1. 目标与非目标

### 1.1 目标

- 一个公共 API 同时覆盖 Windows 与 Linux，语义一致。
- 多会话是一等公民：`snapshot()` 枚举全部，`current()` 按策略选一个。
- 同步、不绑定 tokio：普通线程、Tauri（`spawn_blocking`）、CLI 都能直接用。
- 从 smtc2web 生产代码抽取，保留已修复的真实问题：封面绑定歌曲、`file://` 百分号解码、过滤器热更新。
- 公共 API 不混入 smtc2web 的前端契约（data URI / `mm:ss` / `pct` / `font_family`）。
- 0.0.x 先服务 smtc2web-dev 与 smtc2web，两个消费方跑通后再发 0.1.0。

### 1.2 非目标

- macOS / iOS / Android / Web：macOS 没有公开的跨应用读取 API，Android 需要 NotificationListener，iOS 没有；未来若要 macOS，单独做 `mediacollector-macos`，不污染 core。
- 播放控制（play / pause / seek / next）：只读。
- 插件式媒体源（mpv IPC、浏览器扩展、foobar）：只统一 OS 会话源。
- 内置 HTTP 封面下载：http(s) 只返回 URL，由调用方决定是否抓取。
- data URI 编码、`mm:ss` 格式化、serde：留给消费方 adapter。
- `no_std`。

## 2. 决策总表

| 主题 | 定案 |
| --- | --- |
| 定位 | 自建公开窄定位库：Win+Linux、只读、多会话、同步、生产级 |
| 平台 | Windows 10 1809+ + Linux；macOS 能编译但 `new()` 返回 `UnsupportedPlatform` |
| 更新机制 | `Manager` 后台线程 + `snapshot()` + 阻塞事件接收器；事件只在真实变化时发 |
| 位置 | `position_at(now)` 插值；Windows 事件 + 轮询校准，Linux 轮询驱动更新；位置不发 tick 事件 |
| 数据模型 | `SessionInfo` / `Track` / `Position` / `PlaybackStatus` / `Artwork`，全部 `Option` 化，无 UI 字段 |
| 选择 | 纯函数 `current(&Selection)`；filter 按行匹配 app id/name；后端不内置过滤 |
| 封面 | Windows/本地 `file://` 解析为 `Bytes`，http(s) 保留 `Url`；实例级 LRU；不内置 HTTP |
| 错误/日志 | `thiserror`；后台瞬时错误退避重试；`tracing` 可选、默认静默 |
| Linux 后端 | `mpris 2.1` + 内部轮询，后端类型不进公共 API |
| Windows 后端 | `windows 0.101`（rust-version 已确认 1.85） |
| 打包 | 单 crate `mediacollector`，edition 2024，MSRV 1.85，无 workspace |
| 迁移 | 每边 ~60 行 adapter + golden JSON；dev 先行，主应用后切，旧模块留 feature 回退 |
| 工程 | Win/Linux x64、MSRV+stable、clippy/fmt/docs、Linux 假 MPRIS 集成、aarch64 check |
| 文档 | rustdoc 英文；README 英文 + 中文翻译 |

## 3. 公共 API

### 3.1 入口

```rust
pub struct Manager {
    // private
}

impl Manager {
    /// 等价于 with_options(ManagerOptions::default())。
    pub fn new() -> Result<Self, Error>;

    pub fn with_options(options: ManagerOptions) -> Result<Self, Error>;

    /// 当前所有会话的快照，按 SessionId 排序。
    pub fn snapshot(&self) -> Vec<SessionInfo>;

    /// 在快照上按选择策略选一个会话。
    pub fn current(&self, selection: &Selection) -> Option<SessionInfo>;

    /// 创建一个事件接收器；同一 Manager 多次调用会共享同一条事件队列。
    pub fn events(&self) -> EventReceiver;
}
```

约束：

- `Manager: Send + Sync`，不持有任何 `!Send` 的后端类型；后端在 worker 线程内部创建（`mpris::PlayerFinder` 内部是 `Rc`，`!Send`）。
- `Manager` 不实现 `Clone`；需要共享时用 `Arc<Manager>`。
- `Drop` 停止 worker、注销平台监听、关闭事件队列并 join。
- `new()` / `with_options()` 在 worker 完成首次轮询后返回，因此成功返回时 `snapshot()` 已可用。
- 首次轮询会读取元数据、封面并（Windows）解析应用名，可能比后续轮询慢；封面读取受 `max_bytes` 限制。
- 构造失败返回 `Error`；首次轮询失败（例如没有 D-Bus session bus）也在这里返回。
- 不支持平台：crate 能编译，`new()` 返回 `Error::UnsupportedPlatform`。

```rust
pub struct EventReceiver {
    // private
}

impl EventReceiver {
    /// 阻塞直到有事件；Manager 已关闭且队列为空时返回 None。
    pub fn recv(&self) -> Option<Event>;

    pub fn recv_timeout(&self, timeout: Duration) -> Result<Event, EventRecvError>;

    pub fn try_recv(&self) -> Result<Event, EventRecvError>;
}
```

- `EventReceiver: Send + Sync`，不实现 `Clone`。多个线程同时读会竞争事件，文档约定单消费者。
- `Manager` 被 drop 后，阻塞中的 `recv` / `recv_timeout` 会被唤醒并返回 `Closed` / `None`。
- 事件队列有界、会合并同一会话的连续更新；生命周期事件优先保留。

### 3.2 数据模型

```rust
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionId(String);

impl SessionId {
    /// 供测试/夹具构造；正常路径从 SessionInfo 获取。
    pub fn new(id: impl Into<String>) -> Self;
    pub fn as_str(&self) -> &str;
}

impl std::fmt::Display for SessionId { /* ... */ }

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AppInfo {
    /// Windows: AUMID；Linux: MPRIS bus name。
    pub id: String,
    /// 人类可读名称；Windows 解析商店包 DisplayName，Linux 用 MPRIS Identity。
    pub name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlaybackStatus {
    Playing,
    Paused,
    Stopped,
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionInfo {
    pub id: SessionId,
    pub app: AppInfo,
    pub status: PlaybackStatus,
    /// 没有任何元数据时为 None。
    pub track: Option<Track>,
}

impl SessionInfo {
    /// 播放中按 rate 外推并夹到 duration；非 Playing 冻结。
    pub fn position_at(&self, now: Instant) -> Option<Duration>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub title: Option<String>,
    /// MPRIS 保留数组；SMTC 通常只有一个元素（可能是播放器拼好的字符串）。
    pub artists: Vec<String>,
    pub album: Option<String>,
    /// MPRIS 的 albumArtist 数组用 ", " 连接后的展示形式。
    pub album_artist: Option<String>,
    /// 负值/缺失归一化为 None。
    pub track_number: Option<u32>,
    pub duration: Option<Duration>,
    /// 位置锚点；None 表示播放器没报告位置。
    pub position: Option<Position>,
    pub artwork: Option<Artwork>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    pub position: Duration,
    /// 读到这个 position 的单调时钟锚点。
    pub captured_at: Instant,
    /// 播放速率，默认 1.0；非有限值/负值按 1.0 处理。
    pub rate: f64,
}

impl Position {
    /// 原始外推（不检查播放状态、不夹 duration）。
    pub fn at(&self, now: Instant) -> Duration;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artwork {
    /// 嗅探/扩展名推断；未知为 None。
    pub mime: Option<String>,
    pub source: ArtworkSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ArtworkSource {
    /// 已读取的原始字节（Windows 缩略图、Linux 本地文件）。
    Bytes(Arc<[u8]>),
    /// 未抓取的 URL；可能是 http(s)、无法读取的 file:// 或其它 scheme。
    Url(String),
}

impl Artwork {
    pub fn bytes(&self) -> Option<&[u8]>;
    pub fn url(&self) -> Option<&str>;
}
```

字段语义：

- 所有文本字段把空串归一化为 `None`；不 trim 有意义的前后空格。
- `Track` 只有在至少一个元数据字段存在时才为 `Some`；`title` 可以单独为 `None`。
- `duration` 为 0 或缺失时为 `None`。
- `position` 的 `captured_at` 每次轮询校准，但校准本身不产生事件。
- `PlaybackStatus` 映射：MPRIS Playing/Paused/Stopped；SMTC Playing/Paused/Stopped，Closed → Stopped，Opened/Changing → Unknown。
- `SessionId` 只在进程生命周期内稳定，不持久化：
  - Linux：MPRIS bus name。
  - Windows：AUMID；同一 AUMID 出现多个 session 时追加 `#2`、`#3`（按枚举顺序，罕见）。
- 数据 struct 在 0.x 允许加字段（视为 breaking），1.0 再冻结；enum 加 `#[non_exhaustive]` 以便后续加变体。

### 3.3 选择器

```rust
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct Selection {
    /// 按行分割；`*` 或空 = 全部；大小写不敏感的子串匹配 app.id / app.name。
    pub app_filter: String,
    /// 显式指定时忽略 app_filter。
    pub session_id: Option<SessionId>,
}

impl Selection {
    pub fn all() -> Self;
    pub fn with_app_filter(filter: impl Into<String>) -> Self;
    pub fn with_session(id: SessionId) -> Self;
}
```

过滤算法与现网一致：

1. `trim()`；`*` 或空 → 全部放行。
2. 按行切分、每行 `trim()`、转小写；空行忽略。
3. 命中条件：`app.id.to_lowercase().contains(pattern)` 或 `app.name` 存在且包含 pattern。
4. 任何一行命中即匹配。

`current()` 排序（越小越优先）：

1. `status`：Playing < Paused < Stopped < Unknown。
2. `track.is_some()` 优先于 `None`。
3. OS 认为的当前会话（仅 Windows 提供）优先。
4. 最近一次语义变化（track/status/app/artwork/seek）更晚的优先。
5. `SessionId` 字典序，保证确定性。

边界：

- `session_id` 显式指定但不存在 → `None`。
- 没有候选 → `None`；匹配到但 `track` 为 `None` 的会话也可能被返回（调用方自行判断有没有媒体）。
- 过滤/选择是纯函数，不缓存、不依赖 Manager 构造参数；配置热更新只需传新的 `Selection`。

### 3.4 事件

```rust
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Event {
    SessionAdded(SessionInfo),
    SessionUpdated(SessionInfo),
    SessionRemoved(SessionId),
}
```

- `Manager::new()` 首次轮询发现的会话只进快照，不发 `SessionAdded`。
- `SessionUpdated` 触发条件：track/app/status/artwork 变化，或检测到 seek 不连续；普通位置校准不发。
- 事件是“提示”，不是唯一数据源；消费者应读 `snapshot()` 拿最新状态。
- 队列默认容量 64：
  - 同一会话的连续 `SessionUpdated` 合并为最新值。
  - 已排队的 `SessionAdded` 收到同会话更新时，更新其 info。
  - `SessionRemoved` 会清掉该会话已排队的其它事件。
  - 队列满时优先丢最旧的 `SessionUpdated`；只有在队列全是生命周期事件时才丢最旧事件（病态情况，记录 `tracing`）。

### 3.5 错误与选项

```rust
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("platform is not supported")]
    UnsupportedPlatform,
    #[error("media backend unavailable: {0}")]
    BackendUnavailable(String),
    #[error("initialization failed: {0}")]
    Initialization(String),
    #[error("invalid manager options: {0}")]
    InvalidOptions(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventRecvError {
    Timeout,
    Closed,
}
```

- 只有构造期错误会返回给调用方；worker 运行期的瞬时错误（播放器退出、D-Bus 抖动、WinRT 调用失败）内部退避重试，不暴露成事件。
- 不支持的平台返回 `UnsupportedPlatform`，不是 `compile_error!`。
- 默认不打印日志；`tracing` feature 打开后记录后端错误、慢轮询、封面失败。

```rust
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ManagerOptions {
    /// 至少一个会话在播放时的轮询间隔，默认 500ms。
    pub poll_interval_playing: Duration,
    /// 全部暂停/停止时的轮询间隔，默认 1s。
    pub poll_interval_idle: Duration,
    /// 事件队列容量，默认 64。
    pub event_capacity: usize,
    pub artwork: ArtworkOptions,
    /// Windows：是否解析 AUMID 的商店 DisplayName，默认 true。
    pub resolve_app_names: bool,
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ArtworkOptions {
    pub enabled: bool,          // true
    pub cache_capacity: usize,  // 32
    pub max_bytes: usize,       // 10 MiB
}

impl Default for ManagerOptions { /* ... */ }
impl Default for ArtworkOptions { /* ... */ }
```

- `poll_interval_playing` / `poll_interval_idle` 下限 50ms；0 或容量 0 返回 `InvalidOptions`。
- `ManagerOptions` / `ArtworkOptions` 是 `#[non_exhaustive]`，外部用 `Default` + 改字段，不写 struct literal。
- 轮询间隔可被消费方调低（例如 smtc2web 想保留 200ms 播放响应）；库默认值按低 CPU 设计。

## 4. 行为语义

### 4.1 快照与位置

- `snapshot()` 每次返回当前会话的克隆，按 `SessionId` 排序；`Artwork::Bytes` 是 `Arc`，克隆便宜。
- worker 每次轮询都会：
  1. 重新读取所有会话；
  2. 更新快照里的 `Position` 锚点（即使语义没变）；
  3. 只在语义变化时发事件。
- `SessionInfo::position_at(now)`：
  - `status != Playing` → 返回冻结的 `position`（夹到 duration）。
  - `status == Playing` 且 `rate` 有限且 > 0 → `position + (now - captured_at) * rate`，夹到 duration。
  - `now < captured_at` → 不倒退。
- Seek 检测：预期位置与实际位置的差（前后任一方向）> 1s 时，视为 seek，发 `SessionUpdated`；小于阈值的漂移只校准、不发事件。
- `Instant` 在系统休眠期间可能不推进；下一次轮询会用播放器真实位置重新校准，误差最多一个轮询周期。

### 4.2 选择算法（伪代码）

```text
fn select(sessions, filter, os_current, last_change, selection):
    if selection.session_id:
        return sessions.find(|s| s.id == selection.session_id)

    candidates = sessions.filter(|s| matches(filter, s.app))

    candidates.min_by_key(|s| (
        status_rank(s.status),          // Playing=0 ... Unknown=3
        s.track.is_none(),              // 有 track 优先
        Some(s.id) != os_current,       // OS 当前优先
        Reverse(last_change[s.id]),     // 最近变化优先
        s.id,                           // 稳定 tie-break
    ))
```

- 选择器不读全局配置、不重启 worker；smtc2web 每次从 config 构造 `Selection` 即可。
- 过滤器不进入后端：即使 filter 命中非 OS 当前的应用，也能从 `sessions()` 里选出来（修掉 Windows 现网 bug）。

### 4.3 封面

解析规则：

| 来源 | 行为 |
| --- | --- |
| Windows `Thumbnail` | 读取流；超过 `max_bytes` 放弃；魔数嗅探 MIME；返回 `Bytes` |
| Linux `file://` | 手工解析 `file:` + `percent_decode_str` 解码；读文件；返回 `Bytes` |
| Linux 绝对路径 | 兼容少数直接给路径的播放器；读文件；返回 `Bytes` |
| Linux http(s)/其它 | 不抓取，原样返回 `Url` |
| 空/缺失 | `None` |

- 不内置 HTTP 客户端；TLS/重定向/超时策略由调用方决定。
- MIME：魔数优先（JPEG/PNG/GIF/WebP/BMP/AVIF），文件路径可用扩展名兜底；未知为 `None`。
- 缓存：
  - 每个 `Manager` 一个 LRU（默认 32 首），绝不使用全局 `static`。
  - key：`(SessionId, TrackKey)`；`TrackKey` 由 title/artists/album/track_number 等语义字段派生。
  - value 记录来源指纹（art URL 或 “thumbnail”）；URL 变化时重新抓取。
  - 抓取失败不缓存为永久失败：无 URL 的迟到封面会在后续轮询重试；有 URL 但读取失败时按退避重试。
  - LRU 访问在每次命中时更新。
- 安全/资源：
  - 本地文件读取有 `max_bytes` 上限（默认 10 MiB）。
  - 文档明确：库会读取 MPRIS 播放器给出的 `file://` 路径；把封面转发给不可信客户端前，调用方要自行评估。
  - 不跟随符号链接的特殊处理；由 OS 决定。

### 4.4 线程与生命周期

- `Manager::new()`：
  1. 校验 options；
  2. 在 worker 线程内构造后端（因为 `mpris` 的 `PlayerFinder` 是 `!Send`）；
  3. worker 做首次轮询、写入快照；
  4. 通过 `sync_channel(1)` 回报 `Result`；
  5. 调用方返回时快照已可用。
- worker 主循环：

```text
loop {
    if shutdown { break }
    timeout = if any_playing { playing_interval } else { idle_interval }
    backend.wait(timeout)          // 事件 / shutdown / timeout 唤醒
    if shutdown { break }
    match backend.poll() {
        Ok(outcome) => shared.apply(outcome),
        Err(e) => {
            tracing::warn!(...);   // 保留旧快照，指数退避后继续
            backoff();
        }
    }
}
```

- 所有后端状态只归 worker 线程所有；WinRT 回调只做 `wake_tx.send(())`，不直接改状态，避免多线程锁交错。
- `wait` 等的是同一个 wake channel：Windows 事件和 `Drop` 都会唤醒；Linux 没有事件源，但 `Drop` 仍能立即打断，不做不可中断的裸 sleep。
- `Drop`：置 shutdown、wake、join；后端 Drop 里注销 WinRT token / 释放 D-Bus 对象；事件队列置 closed 并 `notify_all`。
- `next_event` 在独立 `EventReceiver` 上阻塞，因此可以在另一个线程等待，同时主线程安全 drop `Manager`。

## 5. 内部架构

### 5.1 模块

```text
src/
  lib.rs              # 公开 re-export、crate 文档、lints
  error.rs            # Error / Result / EventRecvError
  types.rs            # SessionId / AppInfo / PlaybackStatus / SessionInfo / Track / Position
  artwork.rs          # Artwork / ArtworkSource / LRU / mime sniff
  selection.rs        # Selection + 纯函数选择
  event.rs            # Event / EventReceiver / EventBuffer
  manager.rs          # Manager / ManagerOptions / worker 循环 / SnapshotState
  backend/
    mod.rs            # 私有 Backend trait / PollOutcome / create fallback
    linux.rs          # MPRIS
    windows.rs        # SMTC
  util/
    file_url.rs       # Linux file:// 解码
    mime.rs           # 魔数嗅探
    display_name.rs   # AUMID → 名称的纯函数，包查询在 windows.rs
```

- 公共路径全部从 crate 根 re-export；`backend`、`util` 私有。
- 不为“自定义后端”公开 trait；等有第二个真实来源再开放插件协议。

### 5.2 私有后端接口

```rust
struct PollOutcome {
    sessions: Vec<SessionInfo>,
    os_current: Option<SessionId>,
}

trait Backend {
    fn poll(&mut self) -> Result<PollOutcome, Error>;
    /// 等事件 / shutdown / timeout；Linux 没有事件源，只等 shutdown 或 timeout。
    fn wait(&mut self, timeout: Duration);
}
```

- `poll()` 返回完整列表，worker 负责 diff；后端不关心事件合并。
- `os_current`：Windows 用 `GetCurrentSession()`；Linux 为 `None`。
- 后端内部保留 `last_good: HashMap<SessionId, (SessionInfo, failures)>`：单个播放器读失败时复用上次结果，连续 2 次失败才视为消失，避免 D-Bus 抖动导致会话闪烁。
- 后端负责封面解析与实例级 LRU；worker 只做状态/事件。

### 5.3 Linux 后端

事实基线：`mpris 2.1.0`（Apache-2.0，MSRV 1.54，`dbus-vendored` feature，依赖 `dbus 0.9`）；`PlayerFinder` / `Player` 内部是 `Rc<PooledConnection>`，`!Send`；`find_all()` 结果按字母序；`Player` 提供 `get_playback_status`、`get_metadata`、`get_position`、`get_playback_rate`；`Metadata` 提供 `title`、`artists`、`album_name`、`album_artists`、`track_number`、`length`、`art_url`。

- 在 worker 线程内创建一次 `PlayerFinder`，每次轮询 `find_all()`，复用连接。
- 每个 player 每轮读取：status → metadata → position → rate。任何一步失败按 `last_good` 策略处理。
- `SessionId` = `player.bus_name()`；`app.name` = `player.identity()`（空串 → None）。
- `track_number` 为 `i32`，负值丢弃；`album_artists` 用 `", "` 连接。
- `position`：`checked_get_position()`，锚点 `Instant::now()`；`rate`：`checked_get_playback_rate()`，非法值按 1.0。
- 播放器列表变化靠轮询 diff；v0.1 不订阅 D-Bus 信号。事件延迟最多一个轮询周期。
- 总线级故障：`poll()` 返回 `Err`，worker 保留快照、指数退避（上限 5s）重试；不发“全部移除”。
- 跨平台约束：`mpris` 依赖系统 libdbus；提供 `vendored-dbus` feature 映射到 `mpris/dbus-vendored` 供静态构建（需在非 Linux target 上验证 Cargo feature 行为）。

### 5.4 Windows 后端

事实基线：`windows 0.101.0`（MIT/Apache-2.0，`rust-version = 1.85`，2026-11-30 发布）。需要的 feature：`Foundation`、`Foundation_Collections`、`Media_Control`、`Storage`、`Storage_Streams`、`Management_Deployment`、`Win32_System_WinRT`（以实际编译为准）。

- worker 线程调用 `RoInitialize(RO_INIT_MULTITHREADED)` 初始化 COM 公寓（唯一一处 `#[allow(unsafe_code)]`）；线程退出时 `RoUninitialize`。若线程已有其它 apartment，保持原状。
- `GlobalSystemMediaTransportControlsSessionManager::RequestAsync()`，轮询 `Status()` 直到离开 `Started` 再取 `GetResults()`。`windows 0.101` 只暴露 COM 原生成员、没有 0.58 的阻塞 `get()`，提前调用 `GetResults()` 会返回 `E_ILLEGAL_METHOD_CALL`（0x8000000E）；`TryGetMediaPropertiesAsync`、缩略图的 `OpenReadAsync` / `ReadAsync` 共用同一等待逻辑（超时 5s 后 `Cancel`）。
- 订阅：
  - `SessionsChanged`：会话增删 → wake + 重新枚举；
  - 每个 session 的 `PlaybackInfoChanged`、`MediaPropertiesChanged`、`TimelinePropertiesChanged`：只 wake；
  - `CurrentSessionChanged`：wake，用于刷新 OS current tie-break。
- 所有 handler 存在后端结构体里，Drop 时按 token `Remove*` 并释放；不再用 `Box::leak`。
- 每次 `poll()`：
  - `GetSessions()` 枚举；
  - 每个 session 读 `SourceAppUserModelId`、`TryGetMediaPropertiesAsync()`、`GetPlaybackInfo()`、`GetTimelineProperties()`；
  - 新 session 订阅三个事件；消失的 session 注销；
  - 记录 `GetCurrentSession()` 的 AUMID 作为 `os_current`。
- 字段映射：
  - `Title` → title；`Artist` → artists 单元素；`AlbumTitle` → album；`AlbumArtist` → album_artist；`TrackNumber` → track_number；
  - `Thumbnail` → 读取流（≤ max_bytes）→ 魔数嗅探；
  - `PlaybackStatus` → Playing/Paused/Stopped/Unknown；
  - `PlaybackRate` → rate；
  - `StartTime` / `EndTime` / `Position`：`duration = EndTime - StartTime`，`position = Position - StartTime`（负数夹 0）；若 `StartTime` 为 0 则等价于现行为；
  - `LastUpdatedTime` 若能转成 `SystemTime`，用它计算 `captured_at`；否则用 `Instant::now()` 并在文档标注最多一个轮询周期的误差。
- App 名解析：
  - 商店包：`PackageManager::FindPackages()` 按 PackageFamilyName 匹配 DisplayName；
  - 非商店：AUMID 若像路径，取文件名 stem；否则安全截断的 AUMID；
  - 每个 AUMID 只解析一次，实例级缓存；`resolve_app_names = false` 时直接走 fallback。
- 同一 AUMID 多个 session：`SessionId` 追加 `#n`；`AppInfo.id` 保留原 AUMID。
- 已知风险：`windows` 0.101 的部分 API 名称/行为需在实现时编译验证（`RoInitialize`、`DateTime` → `SystemTime`、`IVectorView` 迭代）；不对公共 API 构成影响。

### 5.5 不支持平台

- `#[cfg(not(any(target_os = "windows", target_os = "linux")))]` 提供 stub 后端；`Manager::with_options` 直接返回 `Error::UnsupportedPlatform`。
- crate 在 macOS 上可编译（无平台依赖），便于跨平台应用无条件依赖。

### 5.6 快照与事件缓冲

```rust
struct SnapshotState {
    sessions: Vec<SessionInfo>,          // 已排序
    last_change: HashMap<SessionId, Instant>,
    os_current: Option<SessionId>,
}

struct Shared {
    snapshot: RwLock<SnapshotState>,
    events: EventBuffer,
}
```

- worker 每次 poll 构造新 `SnapshotState`，一次 `write()` 替换；`snapshot()` / `current()` 各读一次，保证一致视图。
- `EventBuffer`：`Mutex<VecDeque<Event>> + Condvar + capacity + closed`。
- `EventReceiver` 只持有 `Arc<EventBuffer>`，不持有 `Manager`；因此 Manager 可被 drop，接收方得到 `Closed`。

### 5.7 封面缓存

```rust
struct ArtworkCache {
    entries: HashMap<(SessionId, TrackKey), Entry>, // 内部再维护 LRU 顺序
    capacity: usize,
    max_bytes: usize,
    enabled: bool,
}

struct Entry {
    source_key: Option<String>, // art URL / "thumbnail"
    artwork: Artwork,
    last_used: u64,
}
```

- `TrackKey` 是实现细节（语义字段的稳定 hash），不进入公共 API。
- 命中条件：track key 相同且 source_key 相同；URL 变化 → 重抓。
- 迟到封面：首次没有 source 时不写永久负缓存；后续轮询继续尝试。
- 容量/字节上限来自 `ArtworkOptions`；超限直接放弃，不报错。

## 6. Cargo、特性与 MSRV

```toml
[package]
name = "mediacollector"
version = "0.0.1"
edition = "2024"
rust-version = "1.85"
license = "MIT"
description = "Cross-platform, read-only media session collection for Windows SMTC and Linux MPRIS"
repository = "https://github.com/smtc2web/mediacollector"
keywords = ["media", "now-playing", "smtc", "mpris"]
categories = ["multimedia", "api-bindings", "os"]
include = ["/src", "/README.md", "/README.zh-CN.md", "/LICENSE"]

[dependencies]
thiserror = "2"

[target.'cfg(target_os = "linux")'.dependencies]
mpris = "2.1"
percent-encoding = "2"

[target.'cfg(target_os = "windows")'.dependencies]
windows = { version = "0.101", features = [
  "Foundation",
  "Foundation_Collections",
  "Media_Control",
  "Storage",
  "Storage_Streams",
  "Management_Deployment",
  "Win32_System_WinRT",
] }

[features]
default = []
tracing = ["dep:tracing"]
# vendored-dbus = ["mpris/dbus-vendored"]  # 实现时验证非 Linux target 行为

[dependencies.tracing]
version = "0.1"
optional = true

[package.metadata.docs.rs]
features = ["tracing"]
```

- `#![deny(unsafe_code)]`（仅 Windows COM 初始化处局部 `#[allow(unsafe_code)]`）、`#![warn(missing_docs)]`（公共项全部写英文 rustdoc）。
- MSRV 1.85：edition 2024 下限；`windows 0.101` 已确认 `rust-version = 1.85`；`mpris 2.1` 为 1.54。新代码避免 let-chains（1.88）和其它高于 1.85 的语言特性。
- 不引入 tokio、serde、reqwest、image；`percent-encoding` 只在 Linux 用于 `file://` 解码。不依赖 `url`，避免 ICU/IDNA 抬高 MSRV。
- `vendored-dbus` 若在非 Linux target 上引发 Cargo feature 解析问题，则在 README 里给 `--features mpris/dbus-vendored` 的用法或拆成 Linux-only 文档。
- `tracing` 只发事件，不初始化 subscriber；默认完全静默。

## 7. 测试与 CI

### 7.1 单元测试（所有平台）

- filter：`*`/空、多行、大小写、空行、id/name 命中、无命中。
- selection：Playing > Paused、track 存在优先、OS current tie-break、last_change、id 稳定排序、显式 session、filter 命中非 current。
- position：播放外推、暂停冻结、rate 0/NaN、`now < captured_at`、duration 夹取、seek 阈值。
- file URL：百分号编码（空格/非 ASCII）、绝对路径、http 拒绝。
- mime sniff：JPEG/PNG/GIF/WebP/BMP/未知。
- artwork LRU：容量、命中更新、source 变化重抓、禁用。
- event buffer：合并、生命周期保留、满队列丢 update、关闭唤醒。
- display name fallback（纯函数部分，Windows cfg）。

### 7.2 Linux 集成测试

- 用 `dbus-run-session` 包住 `cargo test`。
- dev-dependency 起一个假 MPRIS 播放器（优先 `mpris-server`；否则 `zbus` 手写接口）。
- 场景：
  1. 发现 player，元数据/状态正确；
  2. 多 player + filter 选择；
  3. 元数据变化 → `SessionUpdated`；
  4. player 消失 → `SessionRemoved`；
  5. artUrl 文件（含空格/非 ASCII）→ `Artwork::Bytes` + MIME；
  6. 迟到 artUrl → 先无封面，后补上并发 update；
  7. 位置外推/暂停/seek；
  8. 配置 filter 切换无需重启。
- 总线故障模拟：停掉 bus 或让 player 超时，验证快照保留 + 退避重试。

### 7.3 Windows 测试

- 单元测试同 7.1。
- `examples/watch.rs`（或 `sessions.rs`）用于手工冒烟：真实播放器、封面、位置、filter。
- 不把真实 SMTC 会话集成进 CI（需要播放器和音频，易 flaky）；若有精力，加 `#[ignore]` 的手工测试。
- CI 至少保证 `cargo test --lib`、`cargo check --examples`。

### 7.4 CI 矩阵

| Job | 内容 |
| --- | --- |
| fmt | `cargo fmt --check` |
| clippy | `cargo clippy --all-targets --features tracing -- -D warnings` |
| docs | `cargo doc --no-deps` + `RUSTDOCFLAGS="-D warnings"` |
| test-linux | `dbus-run-session -- cargo test --all-targets`（stable + 1.85） |
| test-windows | `cargo test --lib` + `cargo check --examples`（stable + 1.85） |
| check-arm64 | Windows arm64 `cargo check`；Linux arm64 若 libdbus 交叉成本高，交给 smtc2web 现有 aarch64 流水线验证，本仓不强行复制 |
| audit（可选） | `cargo audit` 或 `cargo deny` |

- 使用 `Swatinem/rust-cache` 和 concurrency group。
- Ubuntu 需要 `dbus` / `dbus-x11`（提供 `dbus-run-session`），CI 里显式 install。
- docs.rs：`features = ["tracing"]`，不要开 `vendored-dbus`（会编译 libdbus）。

### 7.5 手工验收

- `examples/sessions.rs` 在 Windows 上枚举所有 SMTC 会话并打印 app id/name/status/track。
- 在 Linux 上同时开 Spotify/VLC/Firefox，验证多 session、选择器和封面。
- 用 `top`/`perf` 对比旧实现的 CPU；不作为 CI gate，但记录在 PR。

## 8. 迁移计划

### 8.1 共同 adapter

两个消费方各写一份（不放进库），约 60 行：

| 旧 `Song` 字段 | 来源 |
| --- | --- |
| `title` | `track.title.unwrap_or_default()` |
| `artist` | `track.artists.join(", ")` |
| `album` | `track.album.unwrap_or_default()` |
| `album_art` | `Artwork::Bytes` → `data:{mime};base64,...`；`Url` 暂不处理（现网也只处理 `file://`） |
| `position` | `info.position_at(now)` → `mm:ss` |
| `duration` | `track.duration` → `mm:ss` |
| `pct` | `position / duration * 100`，保留 1 位 |
| `is_playing` | `status == Playing` |
| `last_update` | 写入时的 Unix 秒 |
| `font_family` | 由 Web 服务从 config 注入，不属于 adapter |

- `mime` 缺失时用 `image/jpeg` 兜底（与旧 Windows 行为一致）。
- adapter 里对 data URI 做“按 artwork 变化”缓存，避免 100ms tick 重复 base64 大图。
- no media：`current()` 为 None，或返回的 `SessionInfo.track` 为 None → 返回 `Song::default()`，保持旧 `/api/now` 契约。
- golden JSON 测试：固定 `SessionInfo` + 固定 `now`，序列化 `Song` 与 fixture 对比；两个仓各放一份 fixture。

### 8.2 smtc2web-dev 先行

1. 发布 `mediacollector 0.0.1`（或先用 path dep 开发，发布前切 registry）。
2. 新增 adapter + 一个 100–200ms tick 的 bridge：读 `manager.current(&Selection::with_app_filter(config))`，写旧的 `Shared<Song>`。
3. 旧 `src/media/*` 用 feature `legacy-media` 保留一个 release；默认新实现。
4. 测试：`/api/now` golden JSON、Linux 多播放器、Windows 手工预览、主题预览无回归。
5. 合并、观察一个版本；删除旧模块。

### 8.3 smtc2web 主应用

1. 同样的 adapter/bridge，保留 `Shared<Song>` 与 `CURRENT_APP_ID` / `CURRENT_APP_DISPLAY_NAME` 的既有消费者（`/api/now`、设置页）。
2. 过滤器热更新：bridge 每个 tick 从 config 构造 `Selection`，删掉 `refresh_process_filter` 路径。
3. `font_family` 继续由 `web_server` 注入；`last_update`/`pct`/`mm:ss` 由 adapter 生成。
4. 旧 `media/` 模块 feature 回退；默认新实现，观察一个 release。
5. Windows 依赖：库用 `windows 0.101`，主应用暂时 0.58 共存；0.1.0 前把主应用迁到 0.101（若迁移风险大，允许共存更久，但不阻止 0.1.0 发布）。

### 8.4 验收标准

- 两个消费方的 `/api/now` 对固定 fixture 输出一致。
- Windows：filter 命中非 OS current 的播放器时能取到数据（旧 bug 修复）。
- Linux：多播放器、空格/非 ASCII 封面路径、配置热更新。
- 无全局可变状态、无 `Box::leak`、无未注销的 WinRT handler。
- CPU 不高于旧实现（手工对比记录）。
- `cargo test` / clippy / docs / MSRV 全绿。

### 8.5 回滚

- 两个仓都保留 `legacy-media` feature 一个 release；出问题切旧实现、发 patch。
- 库本身 0.0.x 允许快速 breaking；0.1.0 后再按 semver。

## 9. 发布计划

1. **0.0.1**：库 API + Linux 集成测试 + Windows 手工冒烟 + README/docs；`cargo publish --dry-run` 通过。
2. **0.0.x**：dev 迁移、修 bug、补 CI；每次 breaking 升 minor（0.x 语义）。
3. **0.1.0**：主应用迁移完成、两个仓 golden JSON 通过、MSRV/CI 稳定；补 CHANGELOG、docs.rs、示例。
4. 发布清单：
   - `Cargo.toml` 元数据（license/repository/keywords/categories/rust-version）；
   - `README.md`（英文）+ `README.zh-CN.md`（中文）；
   - `LICENSE`（MIT，已有）；
   - `CHANGELOG.md`；
   - `cargo package` / `cargo publish --dry-run`；
   - docs.rs 构建（`tracing` feature，不要 vendored）；
   - 0.1.0 后维护 MSRV 政策：1.85 起，提升 MSRV 需要 minor 版本并在 README 标注。

## 10. 风险与待验证

| 风险 | 处理 |
| --- | --- |
| `windows 0.101` API 细节（MTA、DateTime、Sessions 迭代） | 已通过 `x86_64-pc-windows-msvc` 的 `cargo check` / `clippy`；真实播放器运行时仍需手工冒烟 |
| 迁移期 `windows 0.58` 与 `0.101` 共存 | 接受暂时的编译时间/体积；0.1.0 前升级主应用 |
| `mpris` 是 `!Send` | 后端只在 worker 线程构造；Manager 不持有后端 |
| MPRIS 轮询成本（多播放器） | 500ms/1s 默认；后续可评估 `zbus` 信号或 `PlayerEvents`；API 不变 |
| libdbus 系统依赖 | `vendored-dbus` feature；README 说明 |
| Windows 多 session 同 AUMID | `#n` 后缀；文档说明只在进程内稳定 |
| `LastUpdatedTime` 转换不确定 | 回退到读时钟；误差 ≤ 一个轮询周期 |
| 无 macOS 支持 | README 明确写原因；不承诺 |
| http(s) 封面不抓取 | 与现网行为一致（现网只处理 file://）；文档说明 |
| `mpris` 维护状态（passively-maintained） | 后端私有；必要时 0.2 换 `zbus` |
| CI Linux 集成测试依赖 dbus-run-session | CI 显式安装并固定命令；本地文档写明 |
| arm64 Linux 交叉的 libdbus | 不强行做；由主应用 aarch64 流水线覆盖 |

## 11. 实施顺序

1. **M0**：本文档 review。
2. **M1**：crate 骨架、`types` / `selection` / `position` / `artwork` 纯逻辑 + 单元测试（不接后端）。
3. **M2**：`Manager` / worker / `EventBuffer` + 假后端测试（验证线程、事件、Drop）。
4. **M3**：Linux 后端 + `dbus-run-session` 集成测试 + CI Linux job。
5. **M4**：Windows 后端 + `examples/sessions.rs` + 手工冒烟 + CI Windows job。
6. **M5**：封面缓存 / file URL / MIME 完整化 + 压力测试。
7. **M6**：README（英/中）、rustdoc、CI 矩阵、`cargo package`；发布 0.0.1。
8. **M7**：smtc2web-dev adapter + 切换 + golden JSON。
9. **M8**：smtc2web adapter + 切换 + golden JSON；发布 0.1.0。

## 12. 待确认的实现细节（不影响公共契约）

- `EventBuffer` 容量与合并策略的具体实现（先按第 3.4 节，压测后调）。
- `poll_interval` 默认值是否在 dev 预览里显得迟钝；smtc2web 可显式设 200ms。
- Windows `StartTime` 非零时 `position` 的减基是否与播放器一致；用真实样本验证。
- `mpris` `checked_get_position` 与 `get_position` 的行为差异；优先 checked。
- README 示例是否能在无播放器环境跑（用 `no_run` / `ignore` 控制 doctest）。
