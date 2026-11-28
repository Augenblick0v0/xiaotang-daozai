# 岛仔本体应用内更新镜像

正式版仍优先检查 GitHub。GitHub 检查失败时，从 Gitee 官方本体仓库读取 `main` 分支的 `updates/latest.json`。若已从 GitHub 获知版本、大小、SHA-256，GitHub 下载失败时，Gitee 上同一版本的 ZIP 必须通过同一份校验，客户端不以镜像声明的哈希替换它。

## 每次正式发布

1. 只打包一次，将同一份 `Daozai-vX.Y.Z-windows-x64.zip` 作为正式发布附件上传 GitHub 和 [Gitee 本体仓库](https://gitee.com/xiaotangtoken/xiaotang-daozai/releases)，两边的标签须同为 `vX.Y.Z`。不上传 Git 自动生成的源码 ZIP 代替安装更新包。可同时镜像安装 EXE，供旧版用户手动迁移。
2. 用未登录浏览器或命令行从 Gitee 发布附件下载 ZIP，确认无需登录，并与 GitHub 原始 ZIP 核对文件大小与 SHA-256。
3. 用正式 ZIP 生成清单，例如：`powershell -NoProfile -File scripts/new-update-manifest.ps1 -Archive dist/Daozai-v0.6.72-windows-x64.zip -NotesFile release-notes.txt -OutputPath latest.json`。确认附件已可下载，再将清单更新到 Gitee 本体仓库 `main:updates/latest.json`；不要提前发布清单、镜像测试版或让普通源码同步覆盖清单。
4. 在一台可以访问 Gitee 但无法访问 GitHub 的 Windows 上，用已包含双源能力的旧版本完成「检查更新 → 下载并安装」，确认设置保留、重启后版本正确。再测试允许 GitHub API、阻断 GitHub 下载的情况。

客户端使用固定的官方仓库路径和 HTTPS；仅允许 Gitee 的官方原始文件或发布附件跳转，并在安装前进行大小与 SHA-256 校验。GitHub 不可达时，以官方 Gitee 的元数据为准。旧版没有 Gitee 更新逻辑，不会因为上传镜像包而自动识别。
