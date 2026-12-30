# 日常 CI 全本地跑，仅 tag 发版触发三平台 Release 工作流

Status: amended (2026-12)

日常开发与 PR 检查全部收敛至本地命令 `npm run check`（由 `pre-commit` / `pre-push` 钩子兜底），严禁在 GitHub Actions 中配置 `branches` / `pull_request` / `schedule` 自动触发器。

仅允许在 `.github/workflows/release.yml` 保留 **strict tag-only (`on.push.tags: ["v*"]`)** 三平台发版工作流，用于在推送正式或预发布版本 tag 时并行产出 Windows (`x64` setup + portable zip)、macOS (`darwin-arm64` zip) 与 Linux (`x64` musl static headless tar.gz) 并自动发布 GitHub Release；同时保留本地打包脚本（`npm run package`、`npm run package:linux:headless`）与 Codemagic 手动备用构建（`codemagic.yaml`）。
