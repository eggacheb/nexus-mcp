# 04: OAuth 注册限速、活跃连接器淘汰保护与面板一键吊销全部授权

**What to build:** 为 `/oauth/register` 增加按 IP 速率限制并修复容量满时的淘汰策略（绝不淘汰持有活跃令牌的已授权**连接器**）；在本地**面板**新增 `POST /api/oauth/revoke-all` 接口与「吊销全部授权」按钮，一键彻底清空所有已签发 OAuth 令牌、待兑换授权码、**连接器**记录以及活跃与持久化 MCP **会话**。

**Blocked by:** 03

**Status:** ready-for-agent

- [ ] `/oauth/register` 实施按来源 IP 每分钟 10 次的滑动窗口限速，超限时返回 `429`（仅作用于注册端点，不影响正常 `/mcp` 与 `/oauth/token` 请求）。
- [ ] 当注册记录数达到 `MAX_CLIENTS` 上限时，优先淘汰不持有任何未过期 access/refresh token 的僵尸注册记录；绝不淘汰持有活跃令牌的已授权**连接器**；若全部容量均为活跃**连接器**，新注册返回 `429`。
- [ ] 本地**面板**新增 `POST /api/oauth/revoke-all`（经 `blockUnsafeWrite()` 校验），调用后立即：清空内存与 `oauth-store.json` 中的全部**连接器**和令牌、清空 `oauth.ts` 内存中待兑换的授权码（`codes`）、关闭并释放所有活跃 MCP **会话**、并清空 `sessions-store.json` 中的 `persistedSessions`（防止旧会话经 `handleResumedPost()` 复活）。
- [ ] 吊销全部授权后，原有 Bearer 令牌访问 `/mcp` 立即被拒绝（`401`），未兑换授权码失效，旧 `Mcp-Session-Id` 无法恢复，且因已授权**连接器**数归零，**配对锁**自然回到待首次配对状态以便重新配对。
- [ ] 本地**面板**页面提供「吊销全部授权」按钮（带二次确认防误触），触发后刷新状态展示。
- [ ] 在主缝隙补齐限速、僵尸淘汰保护活跃**连接器**、以及一键吊销后令牌/授权码/活跃与持久化**会话**即时失效的端到端测试，全量测试通过。
