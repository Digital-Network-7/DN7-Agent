<p align="center">
  <a href="https://github.com/Digital-Network-7/.github/blob/main/profile/README.zh-CN.md"><img src="https://raw.githubusercontent.com/Digital-Network-7/.github/main/profile/assets/DN7.svg" alt="DN7" width="72" height="72"></a>
</p>
<h1 align="center">DN7 Agent · 设备代理</h1>
<p align="center">
  <a href="README.md">English</a> · <strong>简体中文</strong>
</p>

DN7 Agent 是可选的 Rust 设备代理，面向内网中的 Linux 设备。网络集成完成后，配对设备将主动连接分配的 DN7 Relay，无需在路由器开放 SSH 入站端口。

## 当前范围

[协调器](src/coordinator.rs)在内存中管理配对状态和路由有效性。尚未接入网络传输、凭据存储或转发服务。真实配对、Server 和 Relay 双向身份验证、会话授权及 SSH 接入仍待联调。

## 本机采样

在 Linux 上[准备好依赖](#构建和测试)后运行以下命令。

```sh
cargo run --frozen --release -- inspect
```

程序间隔约一秒读取两次本机计数器，在标准输出写出一个 JSON 对象后退出。需要能读取 procfs 和根文件系统，无需账户、管理员权限、常驻服务或网络连接。在其他操作系统上会明确提示平台不支持。

| 字段 | 采样内容 |
| --- | --- |
| `elapsed_ms` | 单调时钟测得的实际间隔，单位为整毫秒 |
| `cpu_busy_bp` | CPU 总体使用率，单位为基点，10,000 表示 100%。空闲和 I/O 等待均视为空闲，虚拟机的客户机时间只计算一次 |
| `memory` | 内存总量和可用量，来自 `MemTotal` 与 `MemAvailable` |
| `root_filesystem` | 根目录 `/` 所在文件系统的总量、已用量、普通用户可用量。预留的空闲块会导致后两者之和小于总量 |
| `network` | 除 `lo` 以外各网卡的累计字节数和实测速率，单位为比特每秒。虚拟网卡可能重复统计同一流量 |

字节总量及传输速率使用十进制字符串。网卡集合变化或计数回退时省略受影响的速率。无 CPU 时钟增量时省略使用率。数据源不可读或格式错误时采样失败，不打印原始内容。采样结果不含网卡名和凭据，不用于账户计费。

[固定输入测试](tests/metrics.rs)覆盖计数重置、时钟边界、输入大小限制和溢出。[Linux 命令行测试](tests/cli.rs)另行验证真实 procfs 和根文件系统。

## 构建和测试

需要支持 SHA-256 仓库的 Git 和 [rustup](https://rustup.rs/)。[rust-toolchain.toml](rust-toolchain.toml) 固定开发工具链，最低支持 Rust 1.96.0。

首次在仓库根目录联网执行以下命令。[Core 锁文件](core.lock)固定 DN7 Core 的标注标签与完整提交号。后续检查到目录或锁文件变化时，[构建脚本](build.rs)会在本地核验这份检出。

```sh
sh scripts/core.sh prepare
cargo fetch --locked
```

完成缓存后可离线检查。

```sh
sh scripts/core.sh check
cargo check --all-targets --frozen
cargo test --frozen
cargo clippy --all-targets --frozen -- -D warnings
```

## 连接生命周期

1. 新安装需要账户持有人明确确认。替换安装时应撤销原身份。获得确认后才可请求 Server 注册。
2. 每次启动生成新的启动标识，先向 Server 认证。Server 不可达时退避并重试 Server，丢弃旧待命凭证。
3. 分配必须对应本次安装、启动、控制连接与路由代次。待命凭证仅允许发起一次连接，Relay 和 Server 均确认后才可将路由标记为就绪。
4. 认证心跳仅维持 Server 在线状态，分配须单独在到期前刷新。排空、任一链路失联或撤销授权时，停止接收新任务。每个会话还需独立授权和 SSH 身份验证。

[生命周期测试](tests/coordinator.rs)使用可控时钟覆盖消息乱序、续期截止、重启、改派和撤销。网络适配器必须在提交事件前核验对端身份和凭据期限，关闭失效连接，按下个截止时间唤醒，并在 I/O 前复核资格。当前响应超时为 10 秒，控制连接空闲上限 90 秒，分配有效期过半即请求刷新。

## 相关项目

[DN7 Server](https://github.com/Digital-Network-7/DN7-Server/blob/main/README.zh-CN.md) · [DN7 Relay](https://github.com/Digital-Network-7/DN7-Relay/blob/main/README.zh-CN.md) · [DN7 Core](https://github.com/Digital-Network-7/DN7-Core/blob/main/README.zh-CN.md) · [DN7 Web App](https://github.com/Digital-Network-7/DN7-WebApp/blob/main/README.zh-CN.md)

[查看全部项目](https://github.com/Digital-Network-7/.github/blob/main/profile/README.zh-CN.md) · [提交问题或建议](https://github.com/Digital-Network-7/DN7-Agent/issues)
