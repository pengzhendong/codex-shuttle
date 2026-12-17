<div align="center">

# 🚀 Codex Shuttle

**在 macOS 或 Windows 上保留 Codex 桌面体验，把实际工作放到 Linux 或 macOS 服务器执行。**

[English](README.md) · [架构](docs/architecture.md) · [故障排查](docs/troubleshooting.md) · [版本发布](https://github.com/pengzhendong/codex-shuttle/releases)

[![CI](https://github.com/pengzhendong/codex-shuttle/actions/workflows/ci.yml/badge.svg)](https://github.com/pengzhendong/codex-shuttle/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/pengzhendong/codex-shuttle?display_name=tag)](https://github.com/pengzhendong/codex-shuttle/releases)
[![License](https://img.shields.io/github/license/pengzhendong/codex-shuttle)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.85%2B-dea584?logo=rust)](rust-toolchain.toml)
[![macOS](https://img.shields.io/badge/macOS-arm64%20%7C%20x86__64-000000?logo=apple)](#环境要求)
[![Windows](https://img.shields.io/badge/Windows-x86__64-0078d4?logo=windows)](#环境要求)
[![Linux](https://img.shields.io/badge/远程%20Linux-arm64%20%7C%20x86__64-fcc624?logo=linux&logoColor=black)](#环境要求)
[![macOS 服务器](https://img.shields.io/badge/远程%20macOS-arm64%20%7C%20x86__64-000000?logo=apple)](#环境要求)

> [!WARNING]
> 这是非官方且仍在积极开发的项目，依赖版本敏感的 Codex App Server 和实验性的 Exec Server 接口。

</div>

Codex Shuttle（`cxs`）把 Codex 桌面 App 连接到已有的 Linux 或 macOS SSH 主机。会话、账号状态和界面留在本地桌面；Shell、文件读写、搜索、Git 探测、PTY 和测试在远程主机运行。

它复用现有 OpenSSH 配置，通过一条普通 SSH stdio 连接工作；不替换 SSH 服务、不需要 TCP 转发，也不需要把 Codex 登录凭据放到服务器。

## 为什么使用 Shuttle？

- **原生桌面体验**：继续使用 Codex App、本地账号和本地会话库。
- **真正的远程路径**：直接浏览和打开远程目录，不再显示伪装的本地路径。
- **远程执行**：命令、终端、文件操作、搜索和 Git 元数据都在远程主机运行；Linux 还使用官方包内沙箱。
- **官方远程 Codex**：直接使用 OpenAI 发布的版本匹配包，不维护 Shuttle 私有分支。
- **单条 SSH 连接**：Yamux 在一条 SSH stdin/stdout 上承载 App、Exec、Host 三类通道。
- **会话迁移**：把服务器创建的 session 拉回桌面端，并修复 Provider 导致的不可见问题。
- **版本绑定发布**：每天检测官方稳定源码版本，同时永久保留旧版 Release。

## 环境要求

| 本地桌面 | 远程服务器 |
| --- | --- |
| Apple Silicon/Intel macOS，或 x86_64 Windows | arm64/x86_64 Linux 或 macOS |
| 已安装 Codex 桌面 App | 支持免交互密钥登录的 OpenSSH |
| OpenSSH 客户端 | `sh`、`curl`、`tar`，以及 Linux 的 `sha256sum` 或 macOS 的 `shasum` |

Apple Silicon 和 Intel macOS 均可作为桌面客户端或远程服务器。

Shuttle 始终使用桌面 App 自带的 Codex，不会从 `PATH` 查找 `codex`。macOS 优先使用 `/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex`，并兼容旧布局 `/Applications/ChatGPT.app/Contents/Resources/codex`；Windows 会自动选择最新的 `%LOCALAPPDATA%\OpenAI\Codex\bin\**\codex.exe`。可以用 `CXS_CODEX_PATH` 覆盖自动发现。Shuttle Release 必须匹配这个内置二进制的公开源码基线。例如桌面版显示 `0.147.0-alpha.6.5`，应选择 Codex `0.147.0` 对应的 Shuttle Release。

## 快速开始

### 1. 安装 `cxs`

macOS 安装器会自动识别架构和桌面 App 内置 Codex 的版本、校验 Release 文件，并把 `cxs` 安装到 `~/.local/bin`：

```bash
curl -fsSL https://raw.githubusercontent.com/pengzhendong/codex-shuttle/master/install.sh | sh
```

也可以使用 `wget`：

```bash
wget -qO- https://raw.githubusercontent.com/pengzhendong/codex-shuttle/master/install.sh | sh
```

Windows 请在 PowerShell 中运行：

```powershell
irm https://raw.githubusercontent.com/pengzhendong/codex-shuttle/master/install.ps1 | iex
```

Windows 安装器会把 `cxs.exe` 放到 `%LOCALAPPDATA%\Programs\codex-shuttle\bin`，需要时会输出添加 PATH 的命令。

也可以前往 [Releases](https://github.com/pengzhendong/codex-shuttle/releases) 手动下载并校验文件。

如果本机有 Rust 工具链（Rust 1.85+），也可以通过 crates.io 安装 `cxs`：

```bash
cargo install cxs-cli
```

### 2. 准备 SSH

在 `~/.ssh/config` 中创建或复用普通主机别名，并确认密钥登录无需输入密码：

```bash
ssh -o BatchMode=yes my-remote-host true
```

### 3. 添加并安装主机

```bash
cxs add my-remote-host --name devbox
cxs install devbox
cxs doctor devbox
```

Shuttle 会生成给 App 使用的 SSH 别名 `cxs-devbox`。在 Codex 桌面 App 中选择该主机，再打开 `/home/me/project` 或 `/Users/me/project` 这样的远程路径。

默认先由服务器下载匹配的官方 Codex 包；如果服务器无法访问 Release，Shuttle 会自动改由
桌面端下载并校验同一份包，再通过 SSH 上传。如果希望强制走桌面端（例如提前规避服务器网络
检查）：

```bash
cxs install devbox --local-download
```

桌面端下载中断时，会在同一次安装中自动续传，最多尝试三次。下载设有连接和低速超时，
完整安装包仍须通过 SHA-256 校验；退出安装后不会保留临时下载目录。

## 常用命令

| 命令 | 用途 |
| --- | --- |
| `cxs add <ssh-host> [--name <profile>]` | 根据 `ssh -G` 创建或刷新配置 |
| `cxs install <profile>` | 安装匹配的官方 Codex 和 Shuttle shim |
| `cxs update <profile>` | 按当前本地 Codex 更新远程组件 |
| `cxs up <profile>` / `cxs down <profile>` | 恢复托管 SSH 配置并启动，或停止本地桥接器 |
| `cxs doctor <profile> [--json]` | 检查 Codex、SSH、远程文件与远程命令执行；可输出 JSON |
| `cxs list` / `cxs status <profile>` | 查看配置和状态 |
| `cxs config <profile>` | 输出生成的 SSH Host 配置 |
| `cxs rollback <profile>` | 回退到上一份远程 Release |
| `cxs sync <profile>` | 导入服务器 session，且不覆盖本地 thread |
| `cxs repair` | 备份并修复本地 Provider/session 元数据 |
| `cxs session-scope <profile>` | 仅在该主机侧栏显示由它创建的 Shuttle thread |
| `cxs remove <profile> [--remote]` | 删除本地状态，并可选删除远程 Shuttle 状态 |

所有面向用户的选项都可通过 `cxs <command> --help` 查看。

## Session 同步

正常情况下，session 由桌面端持有。如果之前直接在远程主机上运行过 Codex，可以导入服务器的 rollout：

```bash
cxs sync devbox
# 服务器使用自定义 CODEX_HOME：
cxs sync devbox --remote-home /srv/codex-home
```

`sync` 根据 thread ID 去重，不覆盖本地 session，也不会用远程 SQLite 替换桌面端数据库。

如果切换 `model_provider` 后本地 session 消失，关闭 Codex 后运行：

```bash
cxs repair
```

`repair` 会先备份受影响的 rollout 和 SQLite，再修复 Provider 与工作目录元数据。Rust 实现参考了 MIT 许可的 [`codex-provider-sync`](https://github.com/Dailin521/codex-provider-sync) 核心思路，版权说明保留在 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

## 主机侧栏会话

真实 session 数据始终保存在桌面端正常的 `~/.codex` 中；Shuttle 不复制、迁移或删除它们。
新建的 Shuttle profile 还会保存一份很小的本地归属索引：当桌面端请求某个 Shuttle 主机的侧栏时，
桥接器只返回通过该主机创建的 thread。这样普通本地 thread 不会混到 SSH 主机下，同时 Codex 原生的
归档行为保持不变。

旧版 Shuttle 创建的 profile 默认维持原有的未过滤行为；需要时可显式启用：

```bash
cxs session-scope devbox
```

如果 bridge 正在运行，这条命令会自动重启它。启用后该主机侧栏从空开始，只记录之后通过
`cxs-devbox` 创建的 thread；不会改动既有本地历史。使用 `--disable` 可以恢复未过滤视图，
但会保留已经记录的归属关系。

## 工作原理

```text
Codex 桌面 App
        │  通过生成的 SSH 别名执行 app-server proxy
        ▼
 remote cxs-shim ═══ 单条 SSH stdio / Yamux ═══ local cxs-bridge
        │                                             │
        ├── 匹配版本的 Codex Exec Server ◄── exec ───┤
        └── 受限远程 App Server         ◄── host ────┤
                                                      └── 本地 App Server
                                                           持有 session
```

本地 App Server 仍然负责会话和账号状态。Shuttle 注册远程执行环境，并把文件系统、进程等 Host RPC 路由到受限的远程 App Server。远程执行器直接使用 OpenAI 官方发布的 [`codex-package-<target>.tar.gz`](https://github.com/openai/codex/releases)，其中包含官方维护的 App Server、Exec Server、平台组件、code-mode host 和 ripgrep；Shuttle 只额外提供 SSH/Yamux shim。

shim 只拦截桌面 App Server 启动和 Shuttle 隐藏 agent 命令；其他 `codex` CLI 命令都会交给受管的官方二进制。

协议细节见[架构文档](docs/architecture.md)，模块复用边界见[依赖边界](docs/dependency-boundaries.md)。

## 发布与兼容性

GitHub Actions 每天北京时间 08:17 检查一次 OpenAI 稳定 `rust-vX.Y.Z` 标签，优先发布最新的尚未发布版本，之后再逐日补齐较旧的版本。只有 macOS ARM64、macOS x64、Windows x64、Linux x64、Linux ARM64 的格式、Clippy 和全部 workspace 测试，以及每个受支持服务器平台的真实官方包 SSH 端到端测试全部通过，同时所有 CLI 与 shim 构建成功，才会发布绑定版本的 Shuttle Release。针对具体桌面端和服务器仍可用 `cxs doctor` 做实时检查。构建失败不会生成半成品，并会在下一轮自动重试。

每个桌面 CLI 都内置完整 Shuttle Release 标签，从该不可变 Release 下载 shim，并从匹配的 OpenAI Release 下载官方 Codex。详见[发布与安装流程](docs/runtime-release.md)和[兼容性说明](docs/compatibility.md)。

## 安全边界

- OpenSSH 继续负责加密、主机密钥、身份文件、Agent 和跳板机。
- 不会把 Codex 登录凭据复制到远程主机。
- 远程 Exec 与 Host App Server 使用相互隔离的私有 `CODEX_HOME`。
- 官方 Codex 和 Shuttle shim 激活前必须通过 SHA-256 校验；`doctor` 还会复核已安装执行器的摘要。
- 本地桥接器使用私有本地端点（macOS 为 Unix socket，Windows 为 loopback）和每个 profile 独立的随机令牌。
- 远程 Release 不可变，并保留上一份已验证 Release 用于回退。
- Session 导入会拒绝不安全的归档路径，且不覆盖已有 thread ID。

安全问题请参阅 [SECURITY.md](SECURITY.md)，常见安装问题见[故障排查](docs/troubleshooting.md)。

## 开发

```bash
cargo build --workspace
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
```

修改协议或发布逻辑前请阅读 [CONTRIBUTING.md](CONTRIBUTING.md)和[发布与安装流程](docs/runtime-release.md)。

## 项目状态

Codex Shuttle 是独立社区项目，与 OpenAI 没有关联，也未得到 OpenAI 官方认可。版本敏感的上游接口发生变化时，可能需要同步调整兼容性。

## 许可证

[Apache License 2.0](LICENSE)。第三方版权说明见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
