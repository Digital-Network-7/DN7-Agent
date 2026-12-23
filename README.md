<p align="center">
  <a href="https://github.com/Digital-Network-7"><img src="https://raw.githubusercontent.com/Digital-Network-7/.github/main/profile/assets/DN7.svg" alt="DN7" width="72" height="72"></a>
</p>
<h1 align="center">DN7 Agent</h1>
<p align="center">
  <strong>English</strong> · <a href="README.zh-CN.md">简体中文</a>
</p>

DN7 Agent is an optional Rust program for Linux devices on private networks. It will let you connect to a device such as a home NAS without opening an inbound SSH port on your router.

> We are planning the first release. No runnable build is available yet.

## Planned features

- Pair a Linux device with your DN7 account and revoke its access when needed.
- Report availability and basic CPU, memory, disk, and network metrics to DN7 Server.
- Open an outbound tunnel to the assigned DN7 Relay for an authorized SSH or SFTP session.

## Connecting to a home NAS

The agent keeps a control connection to DN7 Server even when no terminal is open. When you select your NAS, the agent connects to the assigned relay and forwards the session to the NAS's own SSH service. The device must have SSH enabled, and you still need an SSH identity to sign in.

## Related projects

[DN7 Server](https://github.com/Digital-Network-7/DN7-Server) · [DN7 Relay](https://github.com/Digital-Network-7/DN7-Relay) · [DN7 Core](https://github.com/Digital-Network-7/DN7-Core) · [DN7 Web App](https://github.com/Digital-Network-7/DN7-WebApp)

[All DN7 projects](https://github.com/Digital-Network-7) · [Questions and suggestions](https://github.com/Digital-Network-7/DN7-Agent/issues)
