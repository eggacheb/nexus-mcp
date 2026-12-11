# 脱离 GitHub Actions 构建 nexus-mcp macOS (darwin-arm64) 替代方案调研

> 调研日期：2026-12-11
> 适用目标：`nexus-mcp`（Rust `crates/executor` + 依赖 `tao`/`tray-icon` 的 `crates/tray` + Node.js 24 SEA `postject` + `codesign --sign -` 打包 `.app` / `.zip`），月均低频手动发版（每月数次，单次 5–15 分钟），无本地 Mac，核心诉求为彻底避开 GitHub Actions 风控并尽量保持零成本（对齐 [ADR-0014](../adr/0014-macos-support-and-zero-cost-distribution.md)）。

## 核心结论

1. **零成本首选（日常发版构建）**：**GitLab.com（或 Bitbucket/自建 Git）+ Codemagic 个人免费版**。每月赠送 **500 分钟** Apple Silicon M2 构建时长（约 33–100 次构建），**无需绑定信用卡、无需审批、支持邮箱验证码注册**，完全脱离 GitHub 账号与 GitHub Actions。构建完成后在 Web UI 或通过 REST API 下载 `.zip` 与 `SHA256SUMS-darwin-arm64.txt`，再由本地机器上传至发布页。
2. **零成本性能次选**：**GitLab.com / Bitbucket / Forgejo + CircleCI Free**。同样**免信用卡、免审批**，每月 30,000 credits 折合 **150 分钟 M4 Pro（6 vCPU / 28 GB RAM）** 构建时长（约 10–30 次/月），Rust release 编译速度明显快于 M2；但需注意 2 GB 存储 / 1 GB 流量免费上限，避免大缓存或频繁下载大产物挤占构建 credits。
3. **国内云 CI 平台全部不可用**：阿里云云效 Flow、腾讯云 CODING DevOps、腾讯 CNB (`cnb.cool`)、华为云 CodeArts Build、Gitee Go **均不提供官方托管 macOS 节点**，只能接入用户自备实体 Mac。
4. **真机桌面/托盘交互实测兜底**：当需要做 ADR-0014 要求的菜单栏 `.app` 真实桌面、TCC 权限与 Tailscale Funnel 人工实测时，短租裸金属云 Mac 以 **Scaleway Apple Silicon** 门槛最低（受 Apple 许可限制最低 24 小时起租，M1 最低 **€2.64/次**、M4 最低 **€5.28/次**，不含税）。
5. **无 Mac 交叉编译与本地虚拟机不可闭环**：依赖 `AppKit`/`Cocoa` 的 Rust 交叉编译受 Apple SDK 许可与头文件限制，Windows x64 虚拟机无法运行 `arm64` 产物且违反 macOS SLA，且完全丧失真实 `darwin-arm64` 上的 `cargo test`、`vitest`、`package:smoke` 与内核 AMFI 签名校验，不适合作为正式发布链路。

---

## 一、主流云 CI 平台免费托管 Apple Silicon 节点对比

| 平台 | 托管 Apple Silicon 机型 | 免费额度与估算次数（5–15 分/次） | 信用卡 / 审批门槛 | 能否完全脱离 GitHub | 结论 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Codemagic** | M2（8C / 8–12 GB RAM，可用盘 143 GB） | 500 分钟/月（约 33–100 次） | **无需信用卡、无需审批** | 支持（邮箱注册 + GitLab/Bitbucket/自建 Git） | **首选** |
| **CircleCI** | M4 Pro（6 vCPU / 28 GB RAM） | 30,000 credits = 150 分钟/月（约 10–30 次） | **无需信用卡、无需审批** | 支持（GitLab/自建 GitLab/Bitbucket/Forgejo） | **次选（编译最快）** |
| **Bitrise** | M2 Pro（4C / 6 GB RAM） | 500 分钟/月（约 33–100 次） | **必须验证信用卡** | 支持（邮箱注册 + GitLab/Bitbucket/自定义 Git） | 备选（6 GB 内存偏紧） |
| **Semaphore CI** | Apple Silicon（4 vCPU） | \$15/月 ÷ \$0.09/分 ≈ 166 分钟/月（约 11–33 次） | 未确认 | 未确认 | 补充备选 |
| **Cirrus CI** | 已停止服务 | 无 | 已于 2026-06-01 永久关停 | 原先强绑定 GitHub App | **不可用** |
| **Azure Pipelines** | 免费池仅 Intel；ARM64 仅付费预览 | 免费池 1,800 分钟/月（无 ARM64） | 免费池需绑 Azure 订阅（信用卡） | 支持 Azure Repos | **不适用** |
| **GitLab.com SaaS** | M1 / M2 Pro（仅付费或开源计划） | Free 计划不开放 macOS runner | 需 Premium/Ultimate 或开源计划审批 | 原生 GitLab | **Free 不可用** |
| **Travis / AppVeyor / Buildkite** | 停服 / 未确认 arm64 / Free 无 macOS | 无免费托管 arm64 | — | — | **不可用** |

### 1. Codemagic（首选）

- **机型与镜像**：个人免费计划运行在 **Mac mini M2**（Apple Silicon）独立临时 VM 上。官方 [Pricing 文档](https://docs.codemagic.io/billing/pricing/) 标注 M2 VM 为 8-core CPU / 8 GB RAM，[Xcode 27.2 规格页](https://docs.codemagic.io/specs-macos/xcode-27-2/) 标注为 8-core CPU / 12 GB RAM、磁盘 294 GB（可用 143 GB），默认镜像为 macOS 27.2，同时提供 `Xcode 16.0.x`、`Xcode 26.0.x`（macOS 15.7）至 `Xcode 27.3.x` 多版本镜像，预装 Homebrew、Node.js、zip、curl 等工具。
- **免费额度与按量价格**：个人账号每月 **500 分钟免费 M2 构建时长**，每月 1 日重置（[Codemagic Pricing](https://codemagic.io/pricing/)、[Billing 文档](https://docs.codemagic.io/billing/pricing/)）。若未来超额或开启按量付费，M2 为 **\$0.095/分钟**（15 分钟约 \$1.43），M4 为 **\$0.114/分钟**（15 分钟约 \$1.71），无月费与最低消费。
- **通用构建与手动触发**：不限于 Flutter/移动端。通过仓库根目录 `codemagic.yaml` 可在 `scripts:` 中运行任意 shell 命令（安装 `rustup` 遵循 `rust-toolchain.toml`、切换 Node 24、运行 `npm run check`、`tsx scripts/package.ts`、`npm run package:smoke`），并可在 Web UI 点击「Start new build」纯手动触发，无需配置 push/PR 自动构建（[Using codemagic.yaml](https://docs.codemagic.io/yaml-basic-configuration/yaml-getting-started/)）。
- **脱离 GitHub 与门槛**：**免信用卡、免审批**；支持直接用邮箱 + 一次性验证码注册，并支持接入 GitLab、Bitbucket 或任意 SSH/HTTPS Git 仓库（[Signup 文档](https://docs.codemagic.io/getting-started/signup/)、[About Codemagic](https://docs.codemagic.io/getting-started/about-codemagic/)）。
- **产物与限制**：通过 `artifacts:` 声明 `release/nexus-mcp-*-darwin-arm64.zip` 与 `release/SHA256SUMS-darwin-arm64.txt`，在 Web UI 或 REST API 下载，保留 **30 天**。限制：仅限个人账号（切换 Team 账号后免费分钟归零）、单并发、单次最长 120 分钟、缓存上限 3 GB；镜像未预装 Rust，需脚本安装 `rustup` 并配置缓存。

### 2. CircleCI Free（性能最强次选）

- **机型与镜像**：macOS 执行环境均为 **Apple Silicon M4 Pro**，Free 计划明确开放 `m4pro.medium`（6 vCPU / **28 GB RAM**，单并发），镜像覆盖 macOS 14.3.1、macOS 15.3.2 至 macOS 26.6.2（[Using the macOS execution environment](https://circleci.com/docs/guides/execute/using-macos/)）。
- **额度与门槛**：Free 计划每月 **30,000 credits**，**无需绑定信用卡、无需审批**（[CircleCI Pricing](https://circleci.com/pricing/)、[Price List](https://circleci.com/pricing/price-list/)）。`m4pro.medium` 消耗 **200 credits/分钟**，折合 **150 分钟/月**（开源 400,000 credits 额度仅限 Linux/Arm/Docker，不适用于 macOS，见 [Using credits](https://circleci.com/docs/guides/plans-pricing/credits/)）。
- **脱离 GitHub 与产物**：原生支持 GitLab、自建 GitLab、Bitbucket Cloud、Forgejo (Beta)（[VCS integration overview](https://circleci.com/docs/guides/integration/version-control-system-integration-overview/)）；通过 `store_artifacts` 归档产物（单文件上限 3 GB，保留 30 天），可在 Web UI 或通过 Personal API Token + `curl` 下载（[Storing build artifacts](https://circleci.com/docs/guides/optimize/artifacts/)）。
- **关键坑点**：Free 计划仅含 **2 GB-月存储** 与 **1 GB 网络流量**，超出按 **420 credits/GB** 从免费 credits 中扣除，需控制 Cargo 缓存与产物下载频率。

### 3. 其他云 CI 平台核查摘要

- **Bitrise（备选）**：Hobby 永久免费计划提供 **500 分钟/月** M2 Pro Medium（4C / **6 GB RAM**），单次最长 90 分钟，支持 `script@1` 跑任意 CLI 脚本并支持 GitLab/Bitbucket/自定义 Git（[Bitrise Pricing](https://bitrise.io/pricing)、[Configuration YAML reference](https://docs.bitrise.io/en/bitrise-ci/references/configuration-yaml-reference)、[自建 GitLab 接入](https://docs.bitrise.io/en/bitrise-platform/repository-access/connecting-self-hosted-gitlab-instances)）。但**必须验证信用卡**，且 6 GB 内存编译 Rust release 偏紧（需设 `CARGO_BUILD_JOBS=2`）。
- **Semaphore CI（补充备选）**：每月 **\$15 免费额度**（含 100 GB 存储与 20 GB 出站流量），Apple Silicon 4 vCPU 为 **\$0.09/分钟**（约 166 分钟/月）（[Semaphore Pricing](https://semaphore.io/pricing)）。免绑卡要求与非 GitHub 仓库支持情况**未确认**。
- **Cirrus CI（已停服）**：Cirrus Labs 已于 **2026-06-01 永久关停** Cirrus CI（[官方公告](https://cirruslabs.org/)）。
- **Azure Pipelines（不适用）**：标准免费池 macOS 镜像全部为 **Intel Mac Pro**，原 `macOS 15 ARM64` 有限公测已暂停（[Microsoft-hosted agents](https://learn.microsoft.com/en-us/azure/devops/pipelines/agents/hosted?view=azure-devops)）；2026 年 6 月新增的 `macos-26-arm64` 属按分钟付费预览，不在免费额度内（[Sprint 275 Release Notes](https://learn.microsoft.com/en-us/azure/devops/release-notes/2026/sprint-275-update)）；且免费 1,800 分钟需绑定 Azure 订阅（信用卡）、磁盘仅 10–14 GB、Public projects 已退役（[Parallel jobs 文档](https://learn.microsoft.com/en-us/azure/devops/pipelines/licensing/concurrent-jobs?view=azure-devops)）。
- **GitLab.com SaaS（Free 不可用）**：托管 macOS runner（M1 6x / M2 Pro 12x）仅向 **Premium / Ultimate 付费用户或获批的 GitLab for Open Source 项目**开放，普通 Free 账号不可用（[Hosted runners on macOS](https://docs.gitlab.com/ci/runners/hosted_runners/macos/)、[Compute minutes](https://docs.gitlab.com/ci/pipelines/compute_minutes/)；开源计划当前审批细则**未确认**）。
- **Travis CI / AppVeyor / Buildkite**：Travis CI 已于 2025-03-31 停止 macOS 支持（[Travis macOS 文档](https://docs.travis-ci.com/user/reference/osx/)）；AppVeyor 官方 [macOS 镜像文档](https://www.appveyor.com/docs/macos-images-software/) 目前仅列 Intel 镜像，托管 arm64 上线状态**未确认**；Buildkite Free 仅含 Linux AMD64，托管 M4 Mac 仅对 Pro（\$30/人/月起）及 Enterprise 开放（[Buildkite Pricing](https://buildkite.com/pricing/)）。

---

## 二、国内云 CI 平台核查

经核查，国内 5 家主流云 CI 平台**均无官方托管 macOS / Apple Silicon 构建节点**，在无本地 Mac 的前提下均无法直接落地：

- **阿里云云效 Flow**：公共构建集群与 VPC 托管构建集群**仅支持 Linux**；只有「私有构建集群」支持接入自备 macOS（amd64/arm64），且私有构建机需购买高级版（618 元/人/年、5 人起售）（[构建集群文档](https://help.aliyun.com/zh/yunxiao/user-guide/build-a-cluster)、[流水线 Runner](https://help.aliyun.com/zh/yunxiao/user-guide/pipeline-runner)、[计费说明](https://help.aliyun.com/zh/yunxiao/product-overview/billing-description/)）。
- **腾讯云 CODING DevOps**：公共构建节点仅提供 **Linux 环境**，且官方已自 2025-01-01 起停止支持新增自定义构建节点（[CI 常见问题](https://coding.net/help/docs/ci/faq/local-is-ok.html)、[自定义节点文档](https://coding.net/help/docs/ci/node/customize.html)）。
- **腾讯 CNB (cnb.cool)**：官方托管节点基于 Linux Docker 容器（`amd64` / `arm64:v8` / GPU），无托管 macOS；虽支持根组织接入自备 Mac Runner，但仍需用户自备硬件（[构建节点文档](https://docs.cnb.cool/zh/build/build-node.html)、[云原生构建介绍](https://docs.cnb.cool/zh/build/intro.html)）。
- **华为云 CodeArts Build**：内置执行机仅提供 X86 与鲲鹏 ARM Linux，`MAC` 属于自备主机的自定义资源池（[配置构建环境](https://support.huaweicloud.com/usermanual-codeci/codeci_ug_1047.html)、[套餐规格差异](https://support.huaweicloud.com/intl/zh-cn/price-devcloud/codearts_29_0006.html)）。
- **Gitee Go**：云端编译插件基于 CentOS Linux 镜像，无托管 macOS 节点（[云端编译插件](https://help.gitee.com/gitee-go/plugin/ci-build)、[产品定价](https://help.gitee.com/gitee-go/price)）；自建主机组 `shell@agent` 对 macOS/arm64 的支持情况在官方文档中**未确认**（[Shell 脚本执行](https://help.gitee.com/gitee-go/plugin/shell)）。

---

## 三、按需短租云 Mac 与 Apple Xcode Cloud

受 Apple macOS 许可协议约束，几乎所有合规裸金属云 Mac 均有 **24 小时最低分配/计费时长**。该类服务不适合日常高频小改，但非常适合发版前的**真机桌面交互、托盘菜单、TCC 权限与 Tailscale Funnel 人工实测**。

| 平台 | Apple Silicon 机型 | 计费模式与最低单次成本 | 工具链权限 | 关键限制 |
| :--- | :--- | :--- | :--- | :--- |
| **Scaleway** | M1 / M2 / M2 Pro / M4 / M4 Pro | 按小时计费、**最低 24h**：M1 **€2.64**、M2 **€4.08**、M4 **€5.28**（不含税） | 完整裸金属管理员权限 | 满 24h 才可删除；巴黎机房（[定价](https://www.scaleway.com/en/pricing/apple-silicon/)、[Quickstart](https://www.scaleway.com/en/docs/apple-silicon/quickstart/)） |
| **Flow Swiss** | M1 / M2 / M4 Pro / M5 Pro | 预付按小时、**最低 24h**：M1 **CHF 6.48**、M2 **CHF 8.16**（不含税） | 完整裸金属权限 | 关机仍计费，需删除释放；瑞士机房（[定价](https://doc.flow.swiss/platform/pricing/mac-bare-metal)、[Billing FAQ](https://doc.flow.swiss/platform/pricing/billing-faq)） |
| **AWS EC2 Mac** | M1 / M2 / M4 全系裸金属 | Dedicated Host 按秒、**最低 24h**：M1 **\$15.60**、M2 **\$21.07**、M4 **\$29.52**（美东俄亥俄，另加 EBS/流量） | 完整 root/SSH/ARD | 24h 门槛高；启动需 6–20 分钟（[实例说明](https://aws.amazon.com/ec2/instance-types/mac/)、[Dedicated Host 定价](https://aws.amazon.com/ec2/dedicated-hosts/pricing/)、[用户指南](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/ec2-mac-instances.html)） |
| **MacinCloud PAYG** | M1 / M2 / M4 托管机 | 预付按小时（\$1–\$1.25/h，25h 起充约 \$31.25）或按天（\$4/天，7 天起） | **无 sudo，禁止 `brew install`** | 60 天未登录余额清零；需 root 必须转月付 \$129+/月（[PAYG 页](https://www.macincloud.com/pages/payg.html)、[计费规则](https://support.macincloud.com/support/solutions/articles/8000044698-what-is-macincloud-s-pay-as-you-go-server-plan-)、[软件权限说明](https://support.macincloud.com/support/solutions/articles/8000054252-installing-software-on-the-managed-pay-as-you-go-server-plan)、[Homebrew 限制](https://support.macincloud.com/support/solutions/articles/8000056872-using-homebrew-on-a-macincloud-managed-server)） |
| **OakHost / MacStadium / HostMyApple** | M1 / M2 / M4 | 常规均为**按月订阅**（约 \$79.99–\$119+/月） | 完整 root | OakHost 7 天试用 €30 核查时缺货（[OakHost](https://www.oakhost.net/mac-mini-hosting)、[Try macOS](https://www.oakhost.net/try-macos)、[MacStadium](https://macstadium.com/pricing)、[HostMyApple](https://www.hostmyapple.com/dedicated-mac-hosting)） |
| **Apple Xcode Cloud** | Apple 托管 | 强制 **\$99/年** Apple Developer Program（含 25h/月） | 支持 `ci_scripts` | 强依赖 Xcode project/scheme 且**首次配置必须在本地 Xcode 15+ 完成**，不适合无 Mac 的 Rust+Node 项目（[Xcode Cloud](https://developer.apple.com/xcode-cloud/)、[接入前提](https://developer.apple.com/documentation/xcode/setting-up-your-project-to-use-xcode-cloud)） |

---

## 四、无 Mac 跨平台交叉编译与本地虚拟化可行性评估

结论：**不可闭环，不建议作为正式发布方案**，仅可作实验性参考。

| 环节 | 跨平台可行性 | 关键事实与硬限制 |
| :--- | :--- | :--- |
| Rust 编译 `crates/tray`（`tao` + `tray-icon` → AppKit/Cocoa） | 存在合规与头文件硬限制 | `cargo-zigbuild` 链接 Darwin frameworks 需通过 `SDKROOT` 指向 macOS SDK（[cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild)），且 Windows 宿主存在兼容问题（[#324](https://github.com/rust-cross/cargo-zigbuild/issues/324)）；Apple《Xcode and Apple SDKs Agreement》严禁在非 Apple 硬件上使用 Apple SDK（[Xcode SLA PDF](https://www.apple.com/legal/sla/docs/xcode.pdf)）。开源替代 `osxcross-open-sdk` 仅提供 `.tbd` 桩且**不含 Foundation/AppKit Obj-C 头文件**（[osxcross-open-sdk](https://github.com/tpoechtrager/osxcross-open-sdk)、[DETAILS.md](https://github.com/tpoechtrager/osxcross-open-sdk/blob/master/docs/DETAILS.md)），`nexus-mcp` 完整依赖树能否零报错编通**未确认**。 |
| Node 24 SEA 生成 + `postject` 注入 | 技术上部分可行 | 跨平台生成 `sea-prep.blob` 必须设 `useCodeCache: false` 与 `useSnapshot: false`（[Node.js SEA 文档](https://nodejs.org/api/single-executable-applications.html)）；`postject` 使用编译为 WASM 的 LIEF，支持跨平台注入 Mach-O（[nodejs/postject](https://github.com/nodejs/postject)），但未移签直接注入已签名官方 Node 二进制的稳定性**未确认**。 |
| 移签与 ad-hoc 重签（`rcodesign`） | 部分可行但有兼容风险 | `rcodesign` 支持 Linux/Windows 原地 ad-hoc 签名（[Apple Codesign 文档](https://gregoryszorc.com/docs/apple-codesign/stable/apple_codesign_rcodesign_signing.html)），但独立 `remove-signature` 子命令**未确认**，且官方明确提示 `.app` 嵌套签名可能与 Apple `codesign` 存在细微行为差异（[Known Issues](https://gregoryszorc.com/docs/apple-codesign/0.28.0/apple_codesign_quirks.html)）。 |
| Windows x64 虚拟化 macOS（Docker-OSX / QEMU） | 不可用于 `arm64` 验证且违规 | Docker-OSX / OSX-KVM 仅能引导 Intel `x86_64` macOS，无法执行 `arm64` 产物（[OSX-KVM](https://github.com/kholia/OSX-KVM/blob/master/README.md)）；QEMU `vmapple` 要求真机 Apple Silicon 宿主机（[QEMU VMApple](https://www.qemu.org/docs/master/system/arm/vmapple.html)）；在非 Apple 硬件运行 macOS 明确违反 SLA（[macOS Sequoia SLA](https://www.apple.com/legal/sla/docs/macOSSequoia.pdf)）。 |
| 运行时验证（`cargo test` / `vitest` / `package:smoke`） | **完全不可行** | Apple Silicon 强制要求所有 `arm64` 可执行代码通过内核 AMFI 签名校验（[Apple 文档](https://developer.apple.com/documentation/xcode/embedding-a-helper-tool-in-a-sandboxed-app)、[postject#76](https://github.com/nodejs/postject/issues/76)）；无真实 `darwin-arm64` 环境无法验证签发完整性、AppKit 托盘启动与 SEA 子进程链路。 |

---

## 五、针对 nexus-mcp 的推荐落地方案

结合 ADR-0003（彻底规避 GitHub Actions 风险）与 ADR-0014（零成本、`darwin-arm64` 手动构建），建议采用「**零成本云 CI 出包 + 按需极低价短租做大版本真机验签/UI 实测**」的组合：

1. **常规发版打包（\$0/月）**：
   - 在 **GitLab.com** 建一个私有或公开镜像仓库（仅发版时从本地 `git push gitlab main`，不经过 GitHub Actions，不给 GitHub 仓库放 `.github/workflows/`）。
   - 用邮箱注册 **Codemagic 个人免费版**（免绑卡、500 分钟/月 M2），在仓库根目录放置 `codemagic.yaml`（纯手动触发，不配 webhook 自动构建），流程复用现有脚本：安装 `rustup`（按 `rust-toolchain.toml` 自动切版本）→ 切 Node 24 → `npm install --no-audit --no-fund` → `npm run check` → `npm exec --no -- tsx scripts/package.ts` → `npm run package:smoke` → 归档 `release/nexus-mcp-*-darwin-arm64.zip` 与 `release/SHA256SUMS-darwin-arm64.txt`。
   - 构建变绿后，在本地下载这两个产物文件，再用本地已登录的 `gh release upload` 附挂到 GitHub Draft Release（仅调用常规 Release API，不触发 GitHub Actions）。
   - 若未来觉得 M2 编译偏慢，可无缝切换到 **CircleCI Free（M4 Pro 28 GB RAM，150 分钟/月，同样免绑卡）**，只需注意精简缓存体积控制在 2 GB 以内。
2. **大版本桌面 GUI / TCC / Tailscale 真机人工实测（按需 €2.64–€5.28/次）**：
   - 当菜单栏交互或权限逻辑有大改时，在 **Scaleway** 临时开一台 M1（€2.64/24h）或 M4（€5.28/24h）Mac mini，通过 SSH + 屏幕共享完整跑一遍安装、托盘点击、热切换和隧道实测，满 24 小时后立刻删除释放。
