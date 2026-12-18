# 发布流程

本仓库使用 GitHub Actions 的 tag 流水线发布：

- 推送 `vX.Y.Z` tag 后，`.github/workflows/release.yml` 会校验 tag/版本/CHANGELOG，
  运行 fmt、clippy、测试，打包含 `.crate` 的源码包，发布到 crates.io，并创建同名
  GitHub Release（附带 `.crate` 文件）。
- crates.io 发布走 **Trusted Publishing（OIDC）**，仓库中不保存长期 API token。

## 一次性配置

Trusted Publishing 只能在 crate 已经手动发布过之后启用，`mediacollector` 已满足
（`0.0.2` 为手动发布）。以下两步只需做一次。

### 1. crates.io 信任的发布者

打开 <https://crates.io/crates/mediacollector/settings>，进入 **Trusted
Publishing**，点击 **Add** 选择 GitHub，填写：

| 字段 | 值 |
| --- | --- |
| Repository owner | `smtc2web` |
| Repository name | `mediacollector` |
| Workflow filename | `release.yml` |
| Environment | `release` |

四项必须与 `.github/workflows/release.yml` 完全一致：工作流使用
`environment: release`，GitHub 的 OIDC token 会带上这个环境声明，crates.io 据此
匹配。保存后可以在同一页面打开「只允许 Trusted Publishing 发布」的选项，并撤销
不再需要的 crates.io API token（Account Settings → API Tokens）。

### 2. GitHub 环境

仓库 **Settings → Environments** 中创建 `release`（工作流首次运行时也会自动
创建）。建议至少加上：

- Required reviewers：发布前人工确认；
- Deployment branches and tags：只允许 `v*` tag。

## 发布新版本

1. 修改 `Cargo.toml` 的 `version`。
2. 在 `CHANGELOG.md` 顶部添加 `## X.Y.Z - YYYY-MM-DD` 小节。流水线要求该小节
   存在，并会把它作为 GitHub Release 说明。
3. 提交后打 tag 并推送：

   ```bash
   git commit -am "chore(release): X.Y.Z"
   git tag vX.Y.Z
   git push origin main --tags
   ```

4. 在 Actions 的 **Release** 工作流中确认结果。

推送 tag 前可以先本地检查打包内容：

```bash
cargo package --list   # 确认 include 的文件
cargo package          # 在 target/package 中构建发布包
cargo publish --dry-run
```

## 流水线行为

- tag 与 `Cargo.toml` 版本不一致，或 `CHANGELOG.md` 缺对应小节时直接失败，
  不会发布。
- 发布前会跑 `cargo fmt --check`、`cargo clippy -- -D warnings`、全部测试和
  doc test。
- `cargo package` 先构建并验证将上传的 `.crate`，`cargo publish --no-verify`
  只做上传，避免重复构建；产物同时作为 Release 附件。
- 如果 crates.io 上已存在该版本（例如 GitHub Release 步骤失败后重跑），会跳过
  发布并继续创建/更新 Release。**注意：crates.io 版本不可覆盖**，内容有问题只能
  yank 后发新版本。
- crates.io token 由 `rust-lang/crates-io-auth-action` 通过 OIDC 换取，有效期约
  30 分钟，工作流结束后失效。

## 常见问题

- **OIDC 交换失败 / 401**：检查 crates.io 上的 workflow filename 是否为
  `release.yml`、environment 是否为 `release`，以及仓库 owner/name 是否匹配。
- **`cargo package` 提示文件未提交**：`cargo package` 只接受 git 跟踪的文件，
  确认新增文件已 `git add`。
- **Linux 构建失败**：发布作业安装在 `libdbus-1-dev` 和 `pkg-config`；本地需要
  同样安装（或用 `vendored-dbus` 特性）。
