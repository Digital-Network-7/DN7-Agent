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
