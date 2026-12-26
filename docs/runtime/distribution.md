# 安装、升级与发布

[GitHub Releases](https://github.com/rqwj/oh-my-ticket/releases) 提供 macOS Apple 芯片版。Intel Mac、Linux、Windows 暂无对应制品。版本与文件名示例见 [v0.7.1 说明](../releases/v0.7.1.md)。领域与分发的早期决策见[多端运行时计划](../plans/2026-08-25-2209-feat-multi-surface-runtime-desktop-distribution-plan.md)。

## 选择入口

| 入口 | 安装与核对 |
| --- | --- |
| 默认 Tauri 桌面 | 从同一 Release 选择 `.dmg` 或 `.app.tar.gz`，用 GitHub 资产摘要核对文件。应用内含 `omt` 和 `omt-daemon`。 |
| [NSH 桌面](../../apps/desktop-nsh/README.md) | macOS 14+。下载 `.app.zip` 与同名 `.sha256`，在下载目录执行 `shasum -a 256 -c Oh.My.Ticket.NSH_0.7.1_aarch64.app.zip.sha256` 再解压。保留独立的应用名。 |
| CLI 与 daemon | 下载 `omt-aarch64-apple-darwin-v0.7.1.tar.gz` 与 `SHA256SUMS`，运行 `shasum -a 256 -c SHA256SUMS`，解包后两个程序位于同名顶层目录。也可用下方脚本。 |
| DSH | 使用含 Web 兼容修复的包，先在[独立配置](#独立-web-配置试用)中验证。[README](../../README.md#dsh-插件)提供构建命令。 |

CLI 和两款桌面默认采用 ad-hoc 签名。Tauri 使用[显式临时签名](https://v2.tauri.app/distribute/sign/macos/#ad-hoc-signing)，只有配置了 Apple 身份及凭据才走 Developer ID 签名与公证。若系统拒绝打开，请先核对来源和摘要，遵循本机的安全策略。不要全局关闭系统防护。

## 安装 CLI

可从目标版本源代码中审阅并运行 [install.sh](../../scripts/install.sh)。默认选择最新的正式版本。指定版本和独立目录时可使用以下命令。

```sh
sh scripts/install.sh --version v0.7.1 --bin-dir "$HOME/.local/bin"
"$HOME/.local/bin/omt" --version
"$HOME/.local/bin/omt" doctor
```

脚本下载归档和校验文件，校验通过后才安装到指定目录。默认使用 `OMT_INSTALL_DIR` 或 `~/.local/bin`，仅给出 PATH 提示。离线时传入 `--from-dir <归档目录>`。从检出的源代码另行构建可用 `cargo install --locked --path crates/omt-runtime --root <独立目录>`，开发二进制与日常安装分开。

[Homebrew formula](../../packaging/homebrew/omt.rb) 需单独维护。只有在 `rqwj/homebrew-omt` 的公式版本和实际归档 SHA-256 都已核对后，才可把 `brew install rqwj/omt/omt` 当作对应版本的入口。此仓库的 Release 工作流不会更新外部 tap。

## 独立 Web 配置试用

v0.7.0 的原始插件在 DSH Web 0.2.1-rc.2 中注册接口失败。在 0.3.0-rc.4 中接口可以工作，浏览器仍会等待缺失的配置服务。不要将公开的 0.7.0 插件用于这两个环境。CLI、daemon 和桌面不依赖 DSH Web。

官方 npm 注册表已提供 [DSH 插件](https://www.npmjs.com/package/dsh-oh-my-ticket/v/0.7.1)和 [Apple 芯片平台包](https://www.npmjs.com/package/@oh-my-ticket/darwin-arm64/v/0.7.1)。可用 `dsh plugin --profile web add dsh-oh-my-ticket@0.7.1`，然后重启对应实例。请按实际配置替换 `web`。Apple 芯片 Mac 上，找不到显式指定、PATH 或常用安装目录中的 daemon 时，插件会尝试使用可选平台包里的程序。如果镜像未同步或 [pnpm 的新版本等待期](https://pnpm.io/settings/dependency-resolution#minimumreleaseage)尚未结束，可以使用下方的离线试用步骤，保留现有的安装策略。

下列命令需要 v0.7.1 的插件归档，以及 PATH 中的 `dsh`、`omt`、`omt-daemon`。按上文下载同版 CLI 和 daemon。把 `plugin` 改成归档的绝对路径。新的配置、默认数据和进程都只在本次临时目录中使用。

```sh
(
  set -eu
  plugin='/绝对路径/本地构建的插件.tgz'
  test -f "$plugin"
  sample="$(mktemp -d /tmp/omt-dsh.XXXXXX)"
  export DSH_HOME="$sample/profile" OMT_HOME="$sample/data" OMT_RUNTIME_DIR="$sample/run"
  export OMT_DAEMON="$(command -v omt-daemon)"
  test -x "$OMT_DAEMON"
  cd "$sample"
  dsh --profile omt-check --from-default-profile web --dump-config >/dev/null
  dsh plugin --profile omt-check add --offline --ignore-scripts --no-optional "$plugin"
  printf '试用目录 %s\n' "$sample"
  trap 'omt --home "$OMT_HOME" daemon-stop >/dev/null 2>&1 || true' EXIT
  dsh --profile omt-check --host 127.0.0.1
)
```

`--from-default-profile` 会替换目标 profile，上面的子 shell 先创建空的 `DSH_HOME`。不要跳过隔离步骤。只选试用目录中的工作区，测试结束后用 Ctrl+C 退出。本地服务的登录链接仅供本机打开，不要粘贴到工单或日志。

从侧栏点 **OMT** 打开工单树，在全局范围新建一个 Epic，打开详情、修改标题并关闭。用相同的 `OMT_HOME` 和 `OMT_RUNTIME_DIR` 执行 `omt list` 核对，再以 CLI 改名，检查列表自动更新和详情保持关闭。需要模型登录的操作另行验证。默认 Web 配置缺少 `settingsScope` 时隐藏提示词设置。缺少会话输入能力时，详情里的执行按钮保持禁用。

在两个空白项目 A、B 中分别打开新会话，创建首个 Epic 时选择“当前工作区”。首次创建会在对应项目下初始化 `.omt/`。若两个项目和全局库都出现 `EPIC-0001`，分别改名后依次切换 A、B、A，检查标题、进度和未提交的草稿。不要用日常项目做这一步。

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
6. 从构建归档填充 [darwin-arm64 平台包](../../npm/platform-packages/README.md)。在两个包的 npm 设置中分别启用 [GitHub 可信发布](https://docs.npmjs.com/trusted-publishers/)，仓库填 `rqwj/oh-my-ticket`，工作流填 `release.yml`，允许直接发布，环境名留空。只有两个上传作业请求 OIDC 身份，无需长期令牌。先发布平台包，再发布从 Release 下载的插件原包。两者均核对注册表上的包名、版本和 SHA-512。npm 接受上传后，版本可能仍在处理。v0.7.1 工作流曾在处理期间提前超时。当前源码会立即核查，若返回 404 则每 30 秒重查一次，最多 20 次。轮询只读，不重复上传。超时后先等目标版本可查并比对摘要，再仅重跑失败作业。若上传被拒，先检查可信发布配置。遇到同版不同内容时停止，保留已发布归档。
7. 在临时目录下载公开资产，复核 SHA-256、签名、`omt --version`、两款桌面的 sidecar 和隔离工单读写。分别查询 npm 两个包的版本和完整性。GitHub 公开状态与 npm 状态分开记录。外部 tap 更新需要独立授权和真实制品摘要。
