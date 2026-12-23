<p align="center">
  <a href="https://github.com/Digital-Network-7/.github/blob/main/profile/README.zh-CN.md"><img src="https://raw.githubusercontent.com/Digital-Network-7/.github/main/profile/assets/DN7.svg" alt="DN7" width="72" height="72"></a>
</p>
<h1 align="center">DN7 Agent · 设备代理</h1>
<p align="center">
  <a href="README.md">English</a> · <strong>简体中文</strong>
</p>

DN7 Agent 是用 Rust 开发的可选设备代理程序。它将帮助你远程访问内网中的 Linux 设备，例如家里的 NAS，无需在路由器上为 SSH 开放入站端口。

> 当前处于规划阶段。下列功能是首阶段的设计目标，尚无可运行版本。

## 首阶段计划

- 将 Linux 设备与 DN7 账户配对，并支持撤销设备授权。
- 向 DN7 Server 上报在线状态以及 CPU、内存、磁盘和网络等基础指标。
- 收到会话授权后，主动连接指定的 DN7 Relay，为 SSH 或 SFTP 建立通道。

## 连接家里的 NAS

即使没有打开终端，Agent 也会与 DN7 Server 保持控制连接。选择 NAS 后，Agent 主动连接分配到的中继节点，将会话转发至 NAS 本机的 SSH 服务。设备需要启用 SSH，登录时仍需使用 SSH 身份。

## 相关项目

[DN7 Server](https://github.com/Digital-Network-7/DN7-Server/blob/main/README.zh-CN.md) · [DN7 Relay](https://github.com/Digital-Network-7/DN7-Relay/blob/main/README.zh-CN.md) · [DN7 Core](https://github.com/Digital-Network-7/DN7-Core/blob/main/README.zh-CN.md) · [DN7 Web App](https://github.com/Digital-Network-7/DN7-WebApp/blob/main/README.zh-CN.md)

[查看全部项目](https://github.com/Digital-Network-7/.github/blob/main/profile/README.zh-CN.md) · [提交问题或建议](https://github.com/Digital-Network-7/DN7-Agent/issues)
