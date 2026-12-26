# Linux 诊断与兼容性

[English](linux.md) · 简体中文

当前 `dn7-agent` 是开发阶段的诊断程序。使用 `--help`、`--version`、`version` 或 [`inspect`](../README.zh-CN.md#本机采样) 无需凭据。程序不启动服务，不发起网络请求，运行时无需安装 Rust 或 Python。临时构建用完即可删除，系统中没有需要卸载的服务。

独立的[回环联调客户端](../tools/local/README.zh-CN.md)在隔离环境下验证注册、双向 TLS 和待命连接。Rustls 与 AWS-LC 依赖用于这条测试路径。不要把联调客户端部署为设备代理，也不要复用测试身份。

## 原生检查

| Linux 主机 | Rust 编译目标 | 标准 CI 运行器 |
| --- | --- | --- |
| AMD64 | `x86_64-unknown-linux-musl` | `ubuntu-24.04` |
| ARM64 | `aarch64-unknown-linux-musl` | `ubuntu-24.04-arm` |

[CI 工作流](../.github/workflows/ci.yml)仅在公开仓库的依赖审计与工作区检查通过后运行新增的原生任务。在架构匹配的隔离 Linux 主机上准备[构建环境](../README.zh-CN.md#构建和测试)、Python 3、GNU binutils 和 `sha256sum`。回环测试还需要编译 AWS-LC 与 ring 的本机工具链。

```sh
target="$(uname -m)-unknown-linux-musl"
sh scripts/core.sh prepare
rustup target add "$target"
cargo fetch --locked
cargo test --frozen -p dn7-agent-local
sh scripts/test-linux.sh "$target"
```

回环测试使用宿主工具链。[musl 检查](../scripts/test-linux.sh)只构建主程序包，使用固定 Rust 工具链及其自带链接器。[二进制检查](../scripts/check_linux_elf.py)核对 ELF64 架构、可执行入口，拒绝外部加载器和动态库依赖。静态 PIE 可以包含重定位信息。检查脚本在没有外部命令可用的路径下执行各诊断命令，运行主程序包的 musl 测试并核对测试前后的 SHA-256。CI 不签名、上传或发布这些构建。

## 尚待验证

[离线发布包验证器](updates.zh-CN.md)是测试中的库组件。诊断程序和联调客户端均不调用它。

- 两个目标均已完成交叉链接和文件检查。每个版本仍需在 CI 确认原生执行结果。单靠静态链接无法确定发行版和最低内核支持范围。待测环境包括 Debian、Ubuntu、CentOS 及 Stream、Rocky、AlmaLinux、RHEL、Fedora、Alpine、Arch、openSUSE、国产及云服务器系统和受限容器。
- `inspect` 需要可读取含 `MemAvailable` 的 `/proc/meminfo`、`/proc/net/dev` 及根文件系统统计。CPU 计数或网卡索引不可用时仅省略受影响的指标，详见[采样行为](../README.zh-CN.md#本机采样)。正式客户端仍需在 Linux 验证 DNS、TLS、证书校验、断线重连和待命连接。
- 安装、自动更新与回滚尚待实现。应分开管理服务与设备凭据。执行下载程序前应校验清单和文件签名、渠道、架构、构建号及协议兼容性。切换前必须保留已验证的上一版本和持久化恢复状态。即便新程序完全无法启动也能独立恢复。需要验证断电、写入失败、对端离线与撤销场景，确保不会恢复已失效的授权。
