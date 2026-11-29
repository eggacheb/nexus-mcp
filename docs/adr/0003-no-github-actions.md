# 不用 GitHub Actions，CI 全部本地跑

Status: amended by ADR-0014

推送日常 CI workflow 文件有账号风险，全部检查（build + vitest + cargo test + smoke）继续收进本地命令 `npm run check`，提交前必须全绿，pre-push 钩子负责执行。按 ADR-0014 修订：仅允许使用手动触发（`workflow_dispatch`）的 workflow 构建 macOS 预编译产物，严禁配置 `push` / `pull_request` 自动 CI。
