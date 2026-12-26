# Agent、Server 与 Relay 本机联调

[English](README.md) · **简体中文** · [Agent](../../README.zh-CN.md)

独立 Unix 测试客户端通过 `127.0.0.1:18444` 上的两个 TLS 1.3 WebSocket 路径完成配对与注册。程序在前台运行，不监听任何端口。支持持有人确认配对、设备注册、可选 Linux 指标和主动撤销。可选待命连接使用独立信任根、客户端身份与设备当前注册代次。远程终端、文件传输和正式凭据交付仍待后续开发。

## 双进程验收

使用支持 `--agent-dir` 和 [Agent V1 契约](https://github.com/Digital-Network-7/DN7-Core/tree/b3310a670f03ea0d3e3880190c32f097838a3177526867d751cb9a85af41bfd3/contracts/agent/v1)的本机 DN7 Server。先[准备 Agent 依赖](../../README.zh-CN.md#构建和测试)，再从 Agent 仓库根目录运行。

```sh
cargo build --frozen -p dn7-agent-local --bins --examples
cargo test --workspace --frozen
python3 -B tools/local/lab/e2e.py --server ../DN7-Server/target/debug/dn7-server
```

[Python 3.9 及以上版本测试脚本](lab/e2e.py)要求 18444 和一个随机回环 HTTP 端口可用。脚本启动独立 Server，创建临时数据库和两个测试账户，通过私有管道读取配对信息。它在确认前核对完整配对 ID 与设备名，验证另一账户无法确认、同一确认无法重放、设备凭独立证书注册，随后等待 30 秒真实心跳。脚本还检查跨账户拒撤、持有人主动撤销、设备重启被拒。结束后仅关闭自己创建的进程并清理独立临时目录。Linux 上还检查实际指标是否出现在持有人设备列表中。

[Rust 传输测试](src/tests.rs)使用临时回环端口与独立生成的临时证书，覆盖 Server 的确认和在线状态机、重试策略、证书隔离、异常帧与本机文件保护。工作区常规 CI 不依赖 DN7 Server 二进制。

## 待命联调

使用已验证的 [Server 提交](https://github.com/Digital-Network-7/DN7-Server/commit/5d2a35e6ce976b32fa82821b19a2754705fc384e25dcd38a8d30a17c83d21f5f) 和 [Relay 提交](https://github.com/Digital-Network-7/DN7-Relay/commit/2ea70fdd54b00f40d682f13bdd3b3af89bc49aa05870dfbc203952663d49d706)，在同级仓库中保留这两个提交，先准备 Agent 的 Core 检出并缓存各项目的锁定依赖。使用普通用户，确保回环端口 18444、18446、17446、19092 和一个临时 HTTP 端口可用。

```sh
sh tools/local/lab/verify-routes.sh
```

[离线入口](lab/verify-routes.sh)将两份指定提交提取到私有临时目录，分别核验三端的 Core 锁，按冻结锁文件构建并运行下方测试。该命令不依赖当前分支，不会切换或改写其他仓库。非同级目录可依次传入 Server 和 Relay 的本地源码路径。使用只读源码树时，可将 `DN7_ROUTE_TARGET_DIR` 设为私有构建缓存的绝对路径。

需要对不同版本的现成二进制做兼容性验证时，可直接运行下方 Python 脚本，跳过源码版本检查。

```sh
python3 -B tools/local/lab/routes.py \
  --server ../DN7-Server/target/debug/dn7-server \
  --relay ../DN7-Relay/target/debug/dn7-relay
```

[联调脚本](lab/routes.py)创建两套独立设备身份和三个临时账户。它先验证无 Relay 时设备仍能注册，再启动 Relay，核对两名持有人各自的就绪状态与汇总槽位数，观察真实心跳与续期回执，验证跨账户拒绝和持有人选择性撤销。剩余设备必须跨过首次 60 秒租期仍保持待命。关闭 Relay 后设备仍应在线，但待命失效。关闭 Server 再启动保留绑定的 Agent 时，回环监听哨兵应收到零次连接。脚本自行关闭所启动的进程并清理临时目录。

手动联调时，为下节配置生成命令加 `--second --routes`，为 Server 加 `--routes-dir "$LAB/fixture/server-routes"`，为 Agent 的 run 命令加 `--routes`。在另一终端运行 `../DN7-Relay/target/debug/dn7-relay --local-routes "$LAB/fixture/relay-routes"`。Relay 实例只能认领一次，下次测试应生成全新配置。即使本地已有待命材料，Agent 未显式启用时也只维持原有设备控制连接。

[待命路由协议](https://github.com/Digital-Network-7/DN7-Core/tree/da2a7755dfe41e9ff8b3ecaaab4f2d6018ce80e47526023ae3501bd47d46d83e/contracts/route/v1)将每次分配绑定到当前安装、启动、两端控制代次和 Relay 实例。客户端拒绝其他目标、过期许可、旧回复和不匹配的证书，检查各角色公钥、客户端标签和有效期，同时执行单调与 UTC 期限。Server 控制连接断开时，正在拨号的待命连接也会取消。待命失败必须重新请求 Server。待命连接不能携带终端数据或指定 SSH 目标。

## 按计划待命

启用按计划待命时，每个预配节点单独校验证书有效期。注册时跳过根证书、设备对端证书或固定服务端证书尚未生效或已经过期的节点，并提示检查证书。即使没有可用节点，Agent 仍能注册、维持心跳、按设置采样并接受撤销。被排除的节点不能获取票据或发起连接。更新本地信任文件后，重启联调程序以重新加载。

配置格式错误、密钥复用、角色不符、证书与私钥不匹配或地址超出回环范围仍会拒绝启动。旧版显式单节点模式沿用原有有效期约束。此处仅处理预配节点的证书隔离，尚未引入动态信任材料下发或数据转发授权。

先升级至[支持绑定查询的 Server](https://github.com/Digital-Network-7/DN7-Server/commit/13e9f55e4179590da8329356c87307b49198895c591edf3b9646c311b374266f) 或更新版本。上方的历史版本联调仍可用。下面的命令用当前本地程序测试新旧客户端共存。

```sh
python3 -B tools/local/lab/routes.py --placement \
  --server ../DN7-Server/target/debug/dn7-server \
  --relay ../DN7-Relay/target/debug/dn7-relay
```

在 Agent 私有的 `routes.json` 中添加 `"placement": true` 并保留 `--routes`。旧控制服务可省略该字段。Agent 必须先向 Server 查询，空计划会保留注册并错峰重试，未知的节点 ID 不能指定拨号地址。回复必须在 10 秒内到达，且请求、设备与控制连接代次完全匹配。当前进程在重连时保留已接受的最高版本，重启后重新向 Server 查询持久化的绑定。

可选的 `alternates` 数组列出其他获准 Relay 的 UUID。每个 UUID 对应以其完整值命名的私有子目录，各自存放 `routes.json`、`standby-ca.der`、`standby.der`、`peer.der`、`peer.key`。子配置不能再嵌套。各节点使用独立的密钥、身份和回环地址。99 个配置的限制只针对 Relay 节点，与私网和设备数量无关。预置配置不能自行选点或授予会话权限。当前本地客户端只验证待命链路。

### 双节点切换

使用[支持多待命监听的 Server](https://github.com/Digital-Network-7/DN7-Server/commit/7a512bcddcf07c3b55a16dac2f98df97327f4188439c38fc6e139dd01f99311d) 和本地 Relay 的两个独立实例。[切换测试](lab/handover.py) 创建临时凭据并启动四个真实进程。原节点的退役时间设为约 48 小时零 20 秒后，依次核对旧连接、定时切换、双侧确认、原节点关停和设备重新注册。需独占本机回环端口 18444、18446–18447、17446–17447 和 19092–19093，避免与其他本地联调同时运行。

```sh
python3 -B tools/local/lab/handover.py \
  --server ../DN7-Server/target/debug/dn7-server \
  --relay ../DN7-Relay/target/debug/dn7-relay
```

在同一条命令后加上 `--offline-retirement`，可验证设备离线错过预警窗口、原节点退役且没有接替节点时的恢复。重新注册后应保持告警，临时空响应不能解除告警。获得获准的新计划后解除分配告警，路由仍须经过独立证明才能就绪。测试不修改系统时间。

## 私网通知

用三套程序的当前本机构建运行 [network.py](lab/network.py)。测试仅用生成的临时账号、证书与数据库。需要独占回环端口 18444、18446、18448、17446 和 19092。签发工具通过 `--routes --networks` 生成独立凭据。验证初始回执、通知进程离线期间的降级、重连、续费及按网撤回。撤销安装前，独立待命始终可用。本测试不建立加密数据隧道。

```sh
python3 -B tools/local/lab/network.py \
  --server ../DN7-Server/target/debug/dn7-server \
  --relay ../DN7-Relay/target/debug/dn7-relay
```

## 手动联调

在私有临时目录内指定一个新路径。示例假设两个仓库位于同一父目录，持有人页面来源为 `http://localhost:5173`。分别使用两个终端运行 Server 和 Agent，确保 `LAB` 取值相同。

```sh
LAB="$(mktemp -d)"
target/debug/examples/provision "$LAB/fixture"
mkdir -m 700 "$LAB/data"
../DN7-Server/target/debug/dn7-server --data-dir "$LAB/data" \
  --origin http://localhost:5173 --listen 127.0.0.1:18700 \
  --agent-dir "$LAB/fixture/server"
```

```sh
target/debug/dn7-agent-local pair "$LAB/fixture/agent" "测试 Linux 设备"
target/debug/dn7-agent-local run "$LAB/fixture/agent"
```

1. [临时配置生成器](examples/provision.rs)只接受新目录。可追加 `--second` 生成独立的 `agent2/` 供替换测试。各角色私钥只保留在各自目录，临时 CA 私钥只存在于生成器进程。配置六小时后失效。
2. 配对信息默认只在当前操作终端显示，包括设备名、完整配对 ID、短码与到期时间。登录后先核对完整设备名与 ID 再确认，禁止将短码复制到日志。`--operator-pipe` 仅供隔离测试脚本使用。Server 需要将两份客户端证书关联到同一条预登记安装记录。
3. 确认后，客户端以原子方式新建私有绑定元数据，不持久化短码和账户凭据。若确认结果不明，先核对持有人设备列表。已有绑定不能被静默覆盖。
4. 每次启动先向 Server 注册。默认心跳不发送采样数据，Linux 上可为 `run` 追加 `--metrics`。本机传输支持 1 至 300 秒的心跳间隔。遇临时断连按退避策略重试，遵守 Server 繁忙等待下限，收到终止拒绝即停止。只有与当前已认证连接匹配的撤销通知才会写入 `retired`，阻止该安装再次启动。若通知送达前已断线，Server 仍会在下次注册时拒绝已撤销的安装。收到拒绝后请核对持有人设备列表。
5. Ctrl+C 或 SIGTERM 可正常停止 `run`。`pair` 被中断、超时或保存失败时返回非零退出码。Server 此时可能已接受持有人的确认，重试前应先核对持有人设备列表和本地绑定。联调脚本同时要求退出成功、`binding.json` 中的安装及绑定与预配和确认结果相符，并且没有 `retired` 标记。临时目录包含私钥和测试数据库，务必保密。每次新测试都应生成独立材料。

即使重连，整个进程也只允许一项主机采样在进行。待命续租与定时检查复用本次心跳正在进行的采样，不延长 500 毫秒的等待时间。首次基线采样同样有此限制。采样忙碌、失败或超时仍发送无指标心跳。客户端丢弃迟到结果，在当前控制连接连续两次按时采样后恢复上报。程序退出时无需等待采样线程。阻塞的内核读取可能一直占用采样名额，直至读取返回或进程退出。

本机目录仅用于临时联调。目录和文件归当前用户所有，权限分别为 0700 与 0600。普通文件必须只有一个链接。禁止在真实设备上复用测试 CA 或证书。
