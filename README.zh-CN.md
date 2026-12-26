<p align="center">
  <a href="https://github.com/Digital-Network-7/.github/blob/main/profile/README.zh-CN.md"><img src="https://raw.githubusercontent.com/Digital-Network-7/.github/main/profile/assets/DN7.svg" alt="DN7" width="72" height="72"></a>
</p>
<h1 align="center">DN7 Agent · 设备代理</h1>
<p align="center">
  <a href="README.md">English</a> · <strong>简体中文</strong>
</p>

DN7 Agent 是可选的 Rust 设备代理，面向内网中的 Linux 设备。本机联调客户端可向 DN7 Server 注册，主动连接获准的 DN7 Relay 待命，不监听入站端口。

## 当前范围

[Linux 构建与兼容性说明](docs/linux.zh-CN.md)介绍 `dn7-agent` 诊断程序的 AMD64 和 ARM64 静态构建。当前尚未提供安装器、常驻服务、更新渠道或签名发布包。

[协调器](src/coordinator.rs)在内存中管理配对状态和路由有效性。[Agent V1 客户端](src/protocol.rs)负责编码配对、注册、心跳及验证 Server 回执。独立的[本机回环联调客户端](tools/local/README.zh-CN.md)可在本地 DN7 Server 上配对、通过双向 TLS 注册并接收主动撤销事件。显式启用后还可建立独立认证的回环待命连接。正式凭据交付、非回环网络、逐次会话授权、远程终端和文件传输仍待后续开发。

## Agent V1

1. 在同一条已验证 Server 身份的连接上[开始配对](src/protocol/enrollment.rs)。向持有人展示完整设备名、配对 ID 和短码。短码仅用于预览，持有人明确确认后才可接收匹配的绑定结果。采用单调时钟和 Server 到期时间双重限制有效期。
2. 使用独立安装凭据认证后[请求注册](src/protocol/control.rs)。每条连接有独立句柄，旧消息不能改变新连接状态。繁忙回执设置重试等待下限，其他拒绝或主动撤销会停止自动重试。
3. 同一时刻只允许一条未确认心跳，采样关闭或不可用时省略指标。仅匹配的回执可延长在线状态。心跳不授予连接 Relay 的权限。

[配对测试](tests/enrollment.rs)复用上游 [Core 样例](https://github.com/Digital-Network-7/DN7-Core/tree/b3310a670f03ea0d3e3880190c32f097838a3177526867d751cb9a85af41bfd3/contracts/agent/v1)。[控制测试](tests/control.rs)在内存中让 Agent 和 Server 的协议状态机直接互通。

## 可选待命连接

两端明确启用[待命路由 V1](https://github.com/Digital-Network-7/DN7-Core/tree/da2a7755dfe41e9ff8b3ecaaab4f2d6018ce80e47526023ae3501bd47d46d83e/contracts/route/v1) 后，[Agent 路由客户端](src/protocol/control/routes.rs)通过已注册的 Server 连接申请全新分配。核对本地配置的 Relay、实例、对端身份与回环地址后才可拨号一次。设备在线时仍可能没有可用路由。只有 Server 收到两侧确认后才能标记待命就绪，随后待命连接只交换 WebSocket 控制帧。

[确定性测试](tests/routes.rs)验证代次过期、误绑定、时限与心跳续期交错。[三进程联调](tools/local/README.zh-CN.md#待命联调)使用临时材料运行两个真实客户端，验证两侧独立续期、选择性撤销和服务失联。

### 按计划待命

查询绑定计划期间，若待命连接断开或被撤销，Agent 保留原请求标识和超时期限。若回复中有可用目标，Agent 更新版本记录，并在重新申请分配前补查一次。缺少可用目标时仍按原退避节奏重查。重新申请分配仍须遵守本地退避和 Server 指定的最短等待时间。

已注册的 Agent 可启用[绑定计划 V1](https://github.com/Digital-Network-7/DN7-Core/tree/c4cedec89ec1b681db1669b82f848b64cf39d2a493cec149c220996aa72e95e7/contracts/placement/v1/README.zh-CN.md)。分配前、北京时间零点及到期前 48 小时均向 Server 查询时间和设备专属绑定版本。重连必须重新查询，缺少接替节点时告警。拒绝旧计划和本机未核准的节点，新绑定仍须完成两侧路由证明。计划待命时，若节点标识相同但实例、对端或地址不匹配，Agent 不拨号，释放本次分配并退避重查，继续上报心跳。直到本机核准的新分配完成双向确认才解除该告警。新凭据仍需单独预配。参见[本地联调](tools/local/README.zh-CN.md#按计划待命)。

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

字节总量及传输速率使用十进制字符串。Linux 采集器在读取计数前后核对网卡索引。网卡名称或索引变化、索引无法确认或计数回退时，保留当前累计字节数，省略双向速率。网卡名称和索引仅在本机使用。若两次采样之间新网卡同时复用原名称和索引，仍可能无法识别。采样结果不含网卡名和凭据，不用于账户计费。

实时采样先读取根文件系统，再读取 CPU 计数。`elapsed_ms` 记录两次 CPU 采样的时间间隔，网卡速率按两次读取网卡计数的实际间隔计算。若任一次无法读取有效的 `/proc/stat` CPU 汇总行、计数回退或没有时钟增量，则省略 CPU 使用率。连续两次读数可比较后恢复。固定输入接口 `Sample::from_proc` 仍严格校验全部输入。Agent V1 要求内存、根文件系统及网卡累计字节数齐全。缺失任一必填数据时，`inspect` 以状态码 1 退出，不打印原始内容。本机联调客户端继续发送不含指标的心跳，丢弃先前的采样基线，连续两次采样有效后恢复上报。

[固定输入测试](tests/metrics.rs)覆盖计数重置、时钟边界、输入大小限制和溢出。[Linux 命令行测试](tests/cli.rs)另行验证真实 procfs 和根文件系统。

## 构建和测试

`dn7-agent --help` 和 `-h` 列出诊断命令。`--version` 保持原输出。两个包和 Agent V1 注册共用 [Cargo.toml](Cargo.toml) 的 `workspace.package.version`。`dn7-agent version` 另显示 [BUILD](BUILD) 中的独立构建号。零表示开发构建，正数预留给今后单调递增的发布构建。构建号本身不代表已获准分发或安装。

需要支持 SHA-256 仓库的 Git 和 [rustup](https://rustup.rs/)。[rust-toolchain.toml](rust-toolchain.toml) 固定开发工具链，最低支持 Rust 1.96.0。

首次在仓库根目录联网执行以下命令。[Core 锁文件](core.lock)固定原终端标注标签、Agent V1、待命路由 V1 与绑定计划 V1 的精确提交。`.deps/DN7-Core-c4cedec89ec1` 使用独立检出，保留原有目录。[构建脚本](build.rs)在本地核验提交历史、终端和 Agent 契约未变以及工作树干净。

```sh
sh scripts/core.sh prepare
cargo fetch --locked
```

完成缓存后可离线检查。

```sh
sh scripts/core.sh check
cargo check --workspace --all-targets --frozen
cargo test --workspace --frozen
cargo clippy --workspace --all-targets --frozen -- -D warnings
```

## 连接生命周期

1. 新安装需要账户持有人明确确认。替换安装时应撤销原身份。获得确认后才可请求 Server 注册。
2. 每次启动生成新的启动标识，先向 Server 认证。Server 不可达时退避并重试 Server，丢弃旧待命凭证。
3. 分配必须对应本次安装、启动、控制连接与路由代次。待命凭证仅允许发起一次连接，Relay 和 Server 均确认后才可将路由标记为就绪。
4. 认证心跳仅维持 Server 在线状态，分配须单独在到期前刷新。排空、任一链路失联或撤销授权时，停止接收新任务。每个会话还需独立授权和 SSH 身份验证。

[生命周期测试](tests/coordinator.rs)使用可控时钟覆盖消息乱序、续期截止、重启、改派和撤销。网络适配器必须在提交事件前核验对端身份和凭据期限，关闭失效连接，按下个截止时间唤醒，并在 I/O 前复核资格。当前响应超时为 10 秒，连续三个心跳周期无回执即离线（通常为 90 秒），分配有效期过半即请求刷新。

## 相关项目

[DN7 Server](https://github.com/Digital-Network-7/DN7-Server/blob/main/README.zh-CN.md) · [DN7 Relay](https://github.com/Digital-Network-7/DN7-Relay/blob/main/README.zh-CN.md) · [DN7 Core](https://github.com/Digital-Network-7/DN7-Core/blob/main/README.zh-CN.md) · [DN7 Web App](https://github.com/Digital-Network-7/DN7-WebApp/blob/main/README.zh-CN.md)

[查看全部项目](https://github.com/Digital-Network-7/.github/blob/main/profile/README.zh-CN.md) · [提交问题或建议](https://github.com/Digital-Network-7/DN7-Agent/issues)
