# Linux 诊断与兼容性

[English](linux.md) · 简体中文

当前 `dn7-agent` 是开发阶段的诊断程序。使用 `--help`、`--version`、`version` 或 [`inspect`](../README.zh-CN.md#本机采样) 无需凭据。程序不启动服务，不发起网络请求，运行时无需安装 Rust 或 Python。临时构建用完即可删除，系统中没有需要卸载的服务。

独立的[回环联调客户端](../tools/local/README.zh-CN.md)在隔离环境下验证注册、双向 TLS 和待命连接。Rustls 与 AWS-LC 依赖用于这条测试路径。不要把联调客户端部署为设备代理，也不要复用测试身份。

## 原生检查

| Linux 主机 | Rust 编译目标 | 标准 CI 运行器 |
| --- | --- | --- |
| AMD64 | `x86_64-unknown-linux-musl` | `ubuntu-24.04` |
| ARM64 | `aarch64-unknown-linux-musl` | `ubuntu-24.04-arm` |

[CI 工作流](../.github/workflows/ci.yml)仅在公开仓库的依赖审计与工作区检查通过后运行新增的原生任务。在架构匹配的隔离 Linux 主机上准备[构建环境](../README.zh-CN.md#构建和测试)、Python 3.8 或更高版本、GNU binutils 和 `sha256sum`。回环测试还需要编译 AWS-LC 与 ring 的本机工具链。

```sh
target="$(uname -m)-unknown-linux-musl"
sh scripts/core.sh prepare
rustup target add "$target"
cargo fetch --locked
cargo test --frozen -p dn7-agent-local
sh scripts/test-linux.sh "$target"
```

回环测试使用宿主工具链。[musl 检查](../scripts/test-linux.sh)只构建主程序包，使用固定 Rust 工具链及其自带链接器。[二进制检查](../scripts/check_linux_elf.py)核对 ELF64 架构、可执行入口，拒绝外部加载器和动态库依赖。静态 PIE 可以包含重定位信息。检查脚本在没有外部命令可用的路径下执行各诊断命令，运行主程序包的 musl 测试并核对测试前后的 SHA-256。CI 不签名、上传或发布这些构建。

## Linux 测试矩阵

两个目标均已完成交叉链接和文件检查。每一行都需要使用本次构建在对应架构原生运行。“CI”表示已配置任务，每次提交仍须核实其结果。“待测”表示这里尚无原生运行记录。

| Linux 用户空间 | AMD64 | ARM64 |
| --- | --- | --- |
| Ubuntu 24.04 | CI | CI |
| Debian | 待测 | 待测 |
| Alpine Linux | 待测 | 待测 |
| CentOS Linux | 待测 | 待测 |
| CentOS Stream | 待测 | 待测 |
| Rocky Linux | 待测 | 待测 |
| AlmaLinux | 待测 | 待测 |
| RHEL | 待测 | 待测 |
| Fedora | 待测 | 待测 |
| Arch Linux | 待测 | 待测 |
| openSUSE | 待测 | 待测 |
| openEuler | 待测 | 待测 |
| Alibaba Cloud Linux | 待测 | 待测 |
| 其他云服务器镜像、精简或受限环境 | 待测 | 待测 |

### 复测同一份二进制文件

每种 CPU 架构选用一份来源可信的诊断程序。在各个临时 Linux 环境中以只读方式提供 ELF 和两个 `check_linux_*.py` 脚本。根据原始构建记录设置 `target`、`binary` 和 `sha256`，复制文件后仍用原记录中的摘要校验。仅凭校验和无法鉴别陌生程序的来源。

```sh
python3 -B scripts/check_linux_runtime.py "$target" "$binary" "$sha256" --expect-os ubuntu:24.04
```

将示例替换为 `/etc/os-release` 或其 `/usr/lib` 备用文件中的准确 `ID:VERSION_ID`。没有版本字段时只写 `ID`。如果 `ID=centos`，根据 `NAME` 区分 `centos` 和 `centos-stream`。省略 `--expect-os` 时记录实际检测到的系统。[运行检查](../scripts/check_linux_runtime.py)核对 Linux 主机 CPU、ELF 和摘要，仅传入 `PATH=/nonexistent`，依次执行 `--help`、`--version`、`version` 和 `inspect`，每条限时 15 秒。检查输出并再次核对摘要后，脚本输出的 JSON 仅包含编译目标、用户空间、内核数字版本、软件版本、构建号和 SHA-256。

在装有 Python 3.8 及以上版本的 Linux 或 macOS 测试机上执行 `python3 -B scripts/test_linux_runtime.py`，即可用合成数据检查矩阵归类和失败处理。只有原生运行结果才计入矩阵。请另行记录具体镜像或主机、内核及权限限制。容器共用宿主内核，确定支持范围前仍需分别实测 glibc 与 musl 用户空间、旧内核和受限主机。当前 CI 任务无需额外的发行版镜像。

## 尚待验证

[离线升级库](updates.zh-CN.md)负责签名包验证、双槽存储、空闲准入、试运行健康判断与恢复。诊断程序和联调客户端均不调用它。

- `inspect` 需要可读取含 `MemAvailable` 的 `/proc/meminfo`、`/proc/net/dev` 及根文件系统统计。CPU 计数或网卡索引不可用时仅省略受影响的指标，详见[采样行为](../README.zh-CN.md#本机采样)。正式客户端仍需在 Linux 验证 DNS、TLS、证书校验、断线重连和待命连接。
- 设备安装、下载、独立进程监督和自动更新尚待实现。应分开管理服务与设备凭据。须在隔离 Linux 主机验证新程序无法启动、断电、写入失败、对端离线与授权撤销时的恢复行为，确保不会恢复已失效的授权。
