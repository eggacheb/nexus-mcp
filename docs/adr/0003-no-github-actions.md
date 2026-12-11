# 不用 GitHub Actions，CI 全部本地跑

Status: accepted

推送任何 GitHub Actions workflow 文件（`.github/workflows/*`）均有触发账号风控的风险，本仓库彻底不启用 GitHub Actions。全部检查（build + vitest + cargo test + smoke）收进本地命令 `npm run check`，提交前必须全绿，pre-push 钩子负责执行；macOS（`darwin-arm64`）预编译产物按 ADR-0014 通过 GitLab 镜像仓 + Codemagic 免费版（`codemagic.yaml`，仅手动触发）构建后拉回本地上传至 GitHub Release。
