# 安装、升级与发布

[GitHub Releases](https://github.com/rqwj/oh-my-ticket/releases) 提供 macOS Apple 芯片版。Intel Mac、Linux、Windows 暂无对应制品。版本与文件名示例见 [v0.7.0 说明](../releases/v0.7.0.md)。领域与分发的早期决策见[多端运行时计划](../plans/2026-08-25-2209-feat-multi-surface-runtime-desktop-distribution-plan.md)。

## 选择入口

| 入口 | 安装与核对 |
| --- | --- |
| 默认 Tauri 桌面 | 从同一 Release 选择 `.dmg` 或 `.app.tar.gz`，用 GitHub 资产摘要核对文件。应用内含 `omt` 和 `omt-daemon`。 |
| [NSH 桌面](../../apps/desktop-nsh/README.md) | macOS 14+。下载 `.app.zip` 与同名 `.sha256`，在下载目录执行 `shasum -a 256 -c Oh.My.Ticket.NSH_0.7.0_aarch64.app.zip.sha256` 再解压。保留独立的应用名。 |
| CLI 与 daemon | 下载 `omt-aarch64-apple-darwin-v0.7.0.tar.gz` 与 `SHA256SUMS`，运行 `shasum -a 256 -c SHA256SUMS`，解包后两个程序位于同名顶层目录。也可用下方脚本。 |
| DSH | 将 `dsh-oh-my-ticket-0.7.0.tgz` 安装到目标 profile 或指定同版 npm 包，重启 `dsh web`。详见 [README](../../README.md#-安装)。 |

CLI 和两款桌面默认采用 ad-hoc 签名。Tauri 使用[显式临时签名](https://v2.tauri.app/distribute/sign/macos/#ad-hoc-signing)，只有配置了 Apple 身份及凭据才走 Developer ID 签名与公证。v0.7.0 未公证。若系统拒绝打开，请先核对来源和摘要，遵循本机的安全策略。不要全局关闭系统防护。

## 安装 CLI

可从目标版本源代码中审阅并运行 [install.sh](../../scripts/install.sh)。默认选择最新的正式版本。指定版本和独立目录时可使用以下命令。

```sh
sh scripts/install.sh --version v0.7.0 --bin-dir "$HOME/.local/bin"
"$HOME/.local/bin/omt" --version
"$HOME/.local/bin/omt" doctor
```

脚本下载归档和校验文件，校验通过后才安装到指定目录。默认使用 `OMT_INSTALL_DIR` 或 `~/.local/bin`，仅给出 PATH 提示。离线时传入 `--from-dir <归档目录>`。从检出的源代码另行构建可用 `cargo install --locked --path crates/omt-runtime --root <独立目录>`，开发二进制与日常安装分开。

[Homebrew formula](../../packaging/homebrew/omt.rb) 需单独维护。只有在 `rqwj/homebrew-omt` 的公式版本和实际归档 SHA-256 都已核对后，才可把 `brew install rqwj/omt/omt` 当作对应版本的入口。此仓库的 Release 工作流不会更新外部 tap。

## 升级与回退

- 先核对[目录配置](config.md)。默认全局数据在 `~/.omt`，运行目录在 `~/.omt/run`。项目还可有自己的 `.omt`。仅改一个应用的安装路径不能隔离工作区。验证要同时指定独立的 `OMT_HOME` 和 `OMT_RUNTIME_DIR`，在临时项目中运行。
- 完成或明确停止活动执行，关闭写入方，按需正常停止 daemon，备份全局和项目数据（包括 Markdown 和数据库）。保留旧应用与配套工具。升级不迁移正在运行的 shim。不要把正在写入的库复制为唯一备份。
- 启动新客户端后检查 `omt doctor` 的版本匹配、已有工单、正文和批次。若仍复用旧 daemon，确认无人使用后运行 `omt daemon-stop`，由新客户端重新拉起。操作示例见[运行手册](operations.md)。
- 回退前另存新产生的数据，停用新客户端并恢复原程序。用备份副本验证旧版可读性。不要直接用旧库覆盖最新工作，或假定新版本写入的全部状态能降级。已公开的 tag 和 npm 版本保留原样，修复用新版本发布。

## 维护者发布顺序

1. 在分支运行 `node scripts/sync-version.mjs X.Y.Z`，检查 `Cargo.toml` 的 `[workspace.package]`、Cargo.lock、两款桌面和 DSH 包版本一致。更新 `docs/releases/vX.Y.Z.md`。根包保留平台可选依赖，源码工作区由 [pnpm 配置](../../pnpm-workspace.yaml) 排除尚未发布的平台包。用冻结锁文件安装，检查 `npm pack` 的消费者清单。
2. [CI](../../.github/workflows/ci.yml) 在 PR 与 main 运行 Rust 格式、Clippy、测试、daemon 链接边界、生成绑定、前端、DSH 打包及 NSH 窗口与解压冒烟。使用锁定的 Actions 提交和[校验过的 NSH 版本](../../scripts/setup-nsh-ci.sh)。测试数据、sidecar、编译产物及凭据均不得入库。
3. PR 检查通过后合并。等 **main 的合并提交** 上 CI 成功，再在该 SHA 创建同版 `vX.Y.Z` 标签并推送。确认没有重名公开版本。不要把 tag 指向 PR 分支或未验证的后续提交。
4. [Release 工作流](../../.github/workflows/release.yml) 校验 main CI、tag 和包版本，构建 CLI 与 daemon，运行 [assemble-release-archive.sh](../../scripts/assemble-release-archive.sh)。NSH 和 Tauri 使用这一份归档的 sidecar。先创建 GitHub 草稿，上传 CLI 归档、校验清单、NSH 两项、Tauri 两项以及经测试的 DSH 包。
5. [草稿校验](../../scripts/verify-release-assets.mjs) 要求版本、草稿 ID、七个文件名、上传状态、非空大小及 DSH 包摘要符合预期。通过才公开。失败时检查具体 job 和草稿，保留现有公开版本。若源码需要变更，重新走 PR 和新版本流程。
6. 公开后从同一份构建归档填充 [darwin-arm64 平台包](../../npm/platform-packages/README.md)。已配置 `NPM_TOKEN` 时先发布平台包，再复核并发布从 Release 下载的原始插件包。未配置时保留打包校验，跳过上传。npm 失败只重跑失败的作业，先核对已发布的版本和内容，避免重建公开资产。
7. 在临时目录下载公开资产，复核 SHA-256、签名、`omt --version`、两款桌面的 sidecar 和隔离工单读写。分别查询 npm 两个包的版本和完整性。GitHub 公开状态与 npm 状态分开记录。外部 tap 更新需要独立授权和真实制品摘要。
