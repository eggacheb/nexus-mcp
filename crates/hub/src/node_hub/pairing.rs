use std::net::SocketAddr;

use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use nexus_executor::wire::{
    KnockPollRequest, KnockPollResponse, KnockStartRequest, KnockStartResponse,
    PairRedeemRequest, PairRedeemResponse, SHORT_PAIR_CODE_ALPHABET, decode_pair_code,
    hub_http_to_ws_url, normalize_short_pair_code,
};
use serde_json::json;

use crate::config::{NodeConfig, save_config_to_path};
use crate::ingress::{IngressGuard, extract_client_ip, is_lan_direct_request, is_public_request};
use crate::oauth::{now_ms, random_token_b64url, safe_equal, sha256_hex, stealth_404_response};

use super::json_status;
use super::types::{KnockRecord, KnockStatus, NodeHub, PairCodeView, PendingPairCode};
use super::ws_handler::{MAX_META_FIELD_CHARS, sanitize_meta_field};

const PAIR_CODE_TTL_MS: u64 = 10 * 60 * 1000;
const KNOCK_TTL_MS: u64 = 5 * 60 * 1000;
const MAX_PENDING_KNOCKS_PER_IP: usize = 3;
const GLOBAL_PAIR_FAIL_TRIP_THRESHOLD: usize = 20;

fn generate_short_pair_code() -> (String, String) {
    use rand::RngCore;
    let mut bytes = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let mut norm = String::with_capacity(8);
    for b in bytes {
        // 32 是 2 的幂，按位与无取模偏差
        norm.push(SHORT_PAIR_CODE_ALPHABET[(b & 0x1F) as usize] as char);
    }
    let display = format!("{}-{}", &norm[..4], &norm[4..]);
    (display, norm)
}

fn sanitize_node_slug(raw: &str) -> String {
    let mut slug = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '_' || ch == ' ') && !slug.ends_with('_') && !slug.is_empty()
        {
            slug.push('_');
        }
        if slug.len() >= 16 {
            break;
        }
    }
    let trimmed = slug.trim_matches('_');
    if trimmed.is_empty() {
        "dev".to_string()
    } else {
        trimmed.to_string()
    }
}

fn allocate_unique_node_id(existing: &std::collections::BTreeMap<String, NodeConfig>, base_hint: &str) -> String {
    let slug = sanitize_node_slug(base_hint);
    let candidate = format!("node_{slug}");
    if candidate != "local" && !existing.contains_key(&candidate) {
        return candidate;
    }
    for n in 2..1000 {
        let next = format!("node_{slug}_{n}");
        if !existing.contains_key(&next) {
            return next;
        }
    }
    let rand_tail = &sha256_hex(&random_token_b64url(""))[..6];
    format!("node_{slug}_{rand_tail}")
}

impl NodeHub {
    pub fn issue_pair_code(&self, hub_url: &str, preset_label: Option<String>) -> PairCodeView {
        self.issue_pair_code_with_dist(hub_url, preset_label, true)
    }

    pub fn issue_pair_code_with_dist(
        &self,
        hub_url: &str,
        preset_label: Option<String>,
        include_dist_urls: bool,
    ) -> PairCodeView {
        let now = now_ms();
        let expires_at = now + PAIR_CODE_TTL_MS;
        let clean_hub = hub_url.trim().trim_end_matches('/').to_string();
        let (code, secret) = generate_short_pair_code();
        let secret_hash = sha256_hex(&secret);

        if let Ok(mut list) = self.pair_codes.lock() {
            list.retain(|c| c.expires_at > now);
            if list.len() >= 50 {
                list.remove(0);
            }
            list.push(PendingPairCode {
                secret_hash,
                hub_url: clean_hub.clone(),
                preset_label: preset_label.filter(|s| !s.trim().is_empty()),
                expires_at,
            });
        }

        self.logs.info("node.pair_code.issued", &[("expires_at", json!(expires_at))]);

        PairCodeView {
            install_win: include_dist_urls
                .then(|| format!("irm \"{clean_hub}/node/install.ps1?code={code}\" | iex")),
            install_unix: include_dist_urls
                .then(|| format!("curl -fsSL \"{clean_hub}/node/install.sh?code={code}\" | sh")),
            download_url: include_dist_urls.then(|| format!("{clean_hub}/node/bin?code={code}")),
            command_win: format!("nexus-node.exe --install --server \"{clean_hub}\" --pair {code}"),
            command_unix: format!("nexus-node --install --server \"{clean_hub}\" --pair {code}"),
            code,
            hub_url: clean_hub,
            expires_at,
        }
    }

    /// 只读校验给定 `nxp1_...` 配对码是否处于有效期内（不消耗配对码），
    /// 供一行安装脚本 `/node/install.ps1`、`/node/install.sh` 与二进制分发 `/node/bin` 做公网授权校验。
    pub fn has_valid_pair_code(&self, raw_code: &str) -> bool {
        let trimmed = raw_code.trim();
        let secret_str = if trimmed.starts_with("nxp1_") {
            let Ok(decoded) = decode_pair_code(trimmed) else {
                return false;
            };
            decoded.c.trim().to_string()
        } else if let Some(norm) = normalize_short_pair_code(trimmed) {
            norm
        } else {
            return false;
        };
        let now = now_ms();
        let input_hash = sha256_hex(&secret_str);
        let Ok(mut list) = self.pair_codes.lock() else {
            return false;
        };
        list.retain(|c| c.expires_at > now);
        list.iter().any(|c| safe_equal(&c.secret_hash, &input_hash))
    }

    pub async fn handle_pair_redeem(
        &self,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        req: PairRedeemRequest,
    ) -> Response {
        self.handle_pair_redeem_inner(remote_addr, headers, req, None)
            .await
    }

    pub async fn handle_pair_redeem_with_ingress(
        &self,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        req: PairRedeemRequest,
        ingress: &IngressGuard,
    ) -> Response {
        self.handle_pair_redeem_inner(remote_addr, headers, req, Some(ingress))
            .await
    }

    async fn handle_pair_redeem_inner(
        &self,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        req: PairRedeemRequest,
        ingress: Option<&IngressGuard>,
    ) -> Response {
        let is_pub = is_public_request(remote_addr, headers);
        let client_ip = ingress
            .map_or_else(
                || extract_client_ip(remote_addr, headers),
                |guard| guard.extract_client_ip(remote_addr, headers),
            )
            .unwrap_or_else(|| "unknown".to_string());
        let now = now_ms();

        // 防爆破：单 IP 每分钟不超过 10 次（上限 1024 个活跃 IP），同时按配对码 TTL 窗口统计全局累计失败
        if let Ok(mut fails) = self.pair_failures.lock() {
            let global_cutoff = now.saturating_sub(PAIR_CODE_TTL_MS);
            let ip_cutoff = now.saturating_sub(60_000);
            fails.retain(|_, v| {
                v.retain(|&ts| ts > global_cutoff);
                !v.is_empty()
            });
            if fails.len() >= 1024 && !fails.contains_key(&client_ip) {
                self.logs.warn("node.pair.rate_limit", &[("ip", json!(client_ip))]);
                if is_pub {
                    return stealth_404_response();
                }
                return json_status(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({ "error": "配对尝试过于频繁，请稍后再试" }),
                );
            }
            if let Some(list) = fails.get(&client_ip)
                && list.iter().filter(|&&ts| ts > ip_cutoff).count() >= 10
            {
                self.logs.warn("node.pair.rate_limit", &[("ip", json!(client_ip))]);
                if is_pub {
                    return stealth_404_response();
                }
                return json_status(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({ "error": "配对尝试过于频繁，请稍后再试" }),
                );
            }
        }

        let raw_secret = req.secret.trim();
        let canonical_secret = normalize_short_pair_code(raw_secret)
            .unwrap_or_else(|| raw_secret.to_string());
        let input_hash = sha256_hex(&canonical_secret);
        let matched = {
            let Ok(mut list) = self.pair_codes.lock() else {
                if is_pub {
                    return stealth_404_response();
                }
                return json_status(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": "内部锁异常" }),
                );
            };
            list.retain(|c| c.expires_at > now);
            let pos = list.iter().position(|c| safe_equal(&c.secret_hash, &input_hash));
            pos.map(|idx| list.remove(idx))
        };

        let Some(pair_entry) = matched else {
            let global_fail_count = if let Ok(mut fails) = self.pair_failures.lock() {
                if fails.len() < 1024 || fails.contains_key(&client_ip) {
                    fails.entry(client_ip.clone()).or_default().push(now);
                }
                fails.values().map(Vec::len).sum::<usize>()
            } else {
                0
            };
            if global_fail_count >= GLOBAL_PAIR_FAIL_TRIP_THRESHOLD {
                if let Ok(mut list) = self.pair_codes.lock() {
                    let burned = list.len();
                    list.clear();
                    if burned > 0 {
                        self.logs.warn(
                            "node.pair.global_circuit_break",
                            &[
                                ("ip", json!(client_ip)),
                                ("global_fails", json!(global_fail_count)),
                                ("burned_codes", json!(burned)),
                            ],
                        );
                    }
                }
            }
            self.logs.warn("node.pair.invalid", &[("ip", json!(client_ip))]);
            if is_pub {
                return stealth_404_response();
            }
            return json_status(
                StatusCode::UNAUTHORIZED,
                &json!({ "error": "一次性配对码无效或已过期" }),
            );
        };

        let hostname = sanitize_meta_field(&req.hostname, MAX_META_FIELD_CHARS);
        let os = sanitize_meta_field(&req.os, MAX_META_FIELD_CHARS);
        let arch = sanitize_meta_field(&req.arch, MAX_META_FIELD_CHARS);
        let requested_label = req
            .requested_label
            .map(|s| sanitize_meta_field(&s, MAX_META_FIELD_CHARS))
            .filter(|s| !s.is_empty());
        let preset_label = pair_entry
            .preset_label
            .map(|s| sanitize_meta_field(&s, MAX_META_FIELD_CHARS))
            .filter(|s| !s.is_empty());
        let label = requested_label
            .or(preset_label)
            .unwrap_or_else(|| hostname.clone());

        let node_token = random_token_b64url("nxn_");
        let token_hash = sha256_hex(&node_token);

        let node_id = {
            let _write_lock = self.config_write_lock.lock().await;
            let mut cfg = self.config.write().await;
            let id = allocate_unique_node_id(&cfg.nodes, &label);
            cfg.nodes.insert(
                id.clone(),
                NodeConfig {
                    id: id.clone(),
                    label: label.clone(),
                    token_hash,
                    restricted: false,
                    grants: Vec::new(),
                    created_at: now,
                    last_seen_at: Some(now),
                    hostname: Some(hostname),
                    os: Some(os.clone()),
                    arch: Some(arch),
                },
            );
            if let Err(err) = save_config_to_path(&self.config_path, &cfg) {
                self.logs.error("node.pair.save_err", &[("err", json!(err))]);
            }
            id
        };

        let ws_url = hub_http_to_ws_url(&pair_entry.hub_url)
            .unwrap_or_else(|_| format!("{}/node/ws", pair_entry.hub_url));

        self.logs.info(
            "node.paired",
            &[
                ("node_id", json!(node_id)),
                ("label", json!(label)),
                ("os", json!(os)),
                ("ip", json!(client_ip)),
            ],
        );

        json_status(
            StatusCode::OK,
            &serde_json::to_value(PairRedeemResponse {
                ok: true,
                node_id,
                label,
                node_token,
                hub_url: pair_entry.hub_url,
                ws_url,
            })
            .unwrap_or_default(),
        )
    }

    pub fn handle_knock_start(
        &self,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        req: KnockStartRequest,
    ) -> Response {
        // 严格限制为无任何代理转发头的局域网或本机物理直连！
        if !is_lan_direct_request(remote_addr, headers) {
            return stealth_404_response();
        }
        let remote_ip = remote_addr
            .map(|sa| sa.ip().to_string())
            .unwrap_or_else(|| "lan".to_string());
        let lan_hub_url = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .and_then(|h| crate::node_dist::sanitize_hub_base_url(&format!("http://{}", h.trim())));
        let now = now_ms();
        let expires_at = now + KNOCK_TTL_MS;
        let knock_id = format!("knk_{}", &sha256_hex(&random_token_b64url(""))[..12]);
        let poll_secret = random_token_b64url("ksec_");
        let poll_secret_hash = sha256_hex(&poll_secret);

        let hostname = sanitize_meta_field(&req.hostname, MAX_META_FIELD_CHARS);
        let os = sanitize_meta_field(&req.os, MAX_META_FIELD_CHARS);
        let arch = sanitize_meta_field(&req.arch, MAX_META_FIELD_CHARS);
        let requested_label = req
            .requested_label
            .map(|s| sanitize_meta_field(&s, MAX_META_FIELD_CHARS))
            .filter(|s| !s.is_empty());

        if let Ok(mut map) = self.knocks.lock() {
            map.retain(|_, k| k.expires_at > now);
            let per_ip_count = map.values().filter(|k| k.remote_ip == remote_ip).count();
            if per_ip_count >= MAX_PENDING_KNOCKS_PER_IP {
                return json_status(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({ "error": "当前设备待审批敲门请求过多，请先在主控端处理" }),
                );
            }
            if map.len() >= 30 {
                return json_status(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({ "error": "待处理敲门请求过多，请稍后再试" }),
                );
            }
            map.insert(
                knock_id.clone(),
                KnockRecord {
                    id: knock_id.clone(),
                    poll_secret_hash,
                    hostname: hostname.clone(),
                    os,
                    arch,
                    remote_ip: remote_ip.clone(),
                    requested_label,
                    lan_hub_url,
                    created_at: now,
                    expires_at,
                    status: KnockStatus::Pending,
                },
            );
        }

        self.logs.info(
            "node.knock",
            &[
                ("knock_id", json!(knock_id)),
                ("hostname", json!(hostname)),
                ("ip", json!(remote_ip)),
            ],
        );

        json_status(
            StatusCode::OK,
            &serde_json::to_value(KnockStartResponse {
                ok: true,
                knock_id,
                poll_secret,
                expires_at,
            })
            .unwrap_or_default(),
        )
    }

    pub fn handle_knock_poll(
        &self,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        req: KnockPollRequest,
    ) -> Response {
        if !is_lan_direct_request(remote_addr, headers) {
            return stealth_404_response();
        }
        let client_ip = extract_client_ip(remote_addr, headers).unwrap_or_else(|| "unknown".to_string());
        let now = now_ms();

        // 与配对码共用防爆破限流：单 IP 每分钟无效轮询不超过 10 次
        if let Ok(mut fails) = self.pair_failures.lock() {
            let cutoff = now.saturating_sub(60_000);
            fails.retain(|_, v| {
                v.retain(|&ts| ts > cutoff);
                !v.is_empty()
            });
            if (fails.len() >= 1024 && !fails.contains_key(&client_ip))
                || fails.get(&client_ip).is_some_and(|list| list.len() >= 10)
            {
                return json_status(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({ "error": "敲门轮询失败过于频繁，请稍后再试" }),
                );
            }
        }

        let secret_hash = sha256_hex(req.poll_secret.trim());
        let Ok(mut map) = self.knocks.lock() else {
            return json_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({ "error": "内部锁异常" }),
            );
        };

        let invalid_poll_resp = || {
            if let Ok(mut fails) = self.pair_failures.lock()
                && (fails.len() < 1024 || fails.contains_key(&client_ip))
            {
                fails.entry(client_ip.clone()).or_default().push(now);
            }
            json_status(
                StatusCode::UNAUTHORIZED,
                &json!({ "error": "敲门轮询凭证无效或已过期" }),
            )
        };

        let Some(rec) = map.get(&req.knock_id) else {
            return invalid_poll_resp();
        };

        if !safe_equal(&rec.poll_secret_hash, &secret_hash) {
            return invalid_poll_resp();
        }

        if rec.expires_at <= now {
            map.remove(&req.knock_id);
            return json_status(
                StatusCode::OK,
                &serde_json::to_value(KnockPollResponse {
                    status: "expired".to_string(),
                    node_id: None,
                    label: None,
                    node_token: None,
                    hub_url: None,
                    ws_url: None,
                })
                .unwrap_or_default(),
            );
        }

        match &rec.status {
            KnockStatus::Pending | KnockStatus::Approving => json_status(
                StatusCode::OK,
                &serde_json::to_value(KnockPollResponse {
                    status: "pending".to_string(),
                    node_id: None,
                    label: None,
                    node_token: None,
                    hub_url: None,
                    ws_url: None,
                })
                .unwrap_or_default(),
            ),
            KnockStatus::Rejected => {
                map.remove(&req.knock_id);
                json_status(
                    StatusCode::OK,
                    &serde_json::to_value(KnockPollResponse {
                        status: "rejected".to_string(),
                        node_id: None,
                        label: None,
                        node_token: None,
                        hub_url: None,
                        ws_url: None,
                    })
                    .unwrap_or_default(),
                )
            }
            KnockStatus::Approved {
                node_id,
                label,
                node_token,
                hub_url,
                ws_url,
            } => {
                let resp = KnockPollResponse {
                    status: "approved".to_string(),
                    node_id: Some(node_id.clone()),
                    label: Some(label.clone()),
                    node_token: Some(node_token.clone()),
                    hub_url: Some(hub_url.clone()),
                    ws_url: Some(ws_url.clone()),
                };
                // 凭证一旦成功拉取立即销毁内存明文
                map.remove(&req.knock_id);
                json_status(StatusCode::OK, &serde_json::to_value(resp).unwrap_or_default())
            }
        }
    }

    pub async fn approve_knock(&self, knock_id: &str, hub_url: &str) -> Result<NodeConfig, String> {
        let now = now_ms();
        let (hostname, os, arch, requested_label, lan_hub_url) = {
            let Ok(mut map) = self.knocks.lock() else {
                return Err("内部锁异常".to_string());
            };
            let Some(rec) = map.get_mut(knock_id) else {
                return Err("敲门请求不存在或已过期".to_string());
            };
            if rec.expires_at <= now {
                map.remove(knock_id);
                return Err("敲门请求已过期".to_string());
            }
            if !matches!(rec.status, KnockStatus::Pending) {
                return Err("该敲门请求已处理".to_string());
            }
            // 释放锁前立即转为 Approving，杜绝并发双击审批 TOCTOU 竞争
            rec.status = KnockStatus::Approving;
            (
                rec.hostname.clone(),
                rec.os.clone(),
                rec.arch.clone(),
                rec.requested_label.clone(),
                rec.lan_hub_url.clone(),
            )
        };

        let label = requested_label
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| hostname.clone());
        let node_token = random_token_b64url("nxn_");
        let token_hash = sha256_hex(&node_token);

        let save_res = async {
            let _write_lock = self.config_write_lock.lock().await;
            let mut cfg = self.config.write().await;
            let id = allocate_unique_node_id(&cfg.nodes, &label);
            let created = NodeConfig {
                id: id.clone(),
                label: label.clone(),
                token_hash,
                restricted: false,
                grants: Vec::new(),
                created_at: now,
                last_seen_at: Some(now),
                hostname: Some(hostname),
                os: Some(os),
                arch: Some(arch),
            };
            cfg.nodes.insert(id.clone(), created.clone());
            if let Err(err) = save_config_to_path(&self.config_path, &cfg) {
                cfg.nodes.remove(&id);
                return Err(err);
            }
            Ok(created)
        }
        .await;

        let node_cfg = match save_res {
            Ok(c) => c,
            Err(err) => {
                if let Ok(mut map) = self.knocks.lock()
                    && let Some(rec) = map.get_mut(knock_id)
                    && matches!(rec.status, KnockStatus::Approving)
                {
                    rec.status = KnockStatus::Pending;
                }
                return Err(err);
            }
        };

        // 局域网敲门设备优先签发其敲门时直连的局域网地址（避免绕经公网临时隧道或在其关闭后失联）
        let clean_hub = lan_hub_url.unwrap_or_else(|| hub_url.trim().trim_end_matches('/').to_string());
        let ws_url = hub_http_to_ws_url(&clean_hub)
            .unwrap_or_else(|_| format!("{clean_hub}/node/ws"));

        if let Ok(mut map) = self.knocks.lock()
            && let Some(rec) = map.get_mut(knock_id)
        {
            rec.status = KnockStatus::Approved {
                node_id: node_cfg.id.clone(),
                label: node_cfg.label.clone(),
                node_token,
                hub_url: clean_hub,
                ws_url,
            };
        }

        self.logs.info(
            "node.knock.approved",
            &[
                ("node_id", json!(node_cfg.id)),
                ("label", json!(node_cfg.label)),
            ],
        );
        Ok(node_cfg)
    }

    pub fn reject_knock(&self, knock_id: &str) -> Result<(), String> {
        let Ok(mut map) = self.knocks.lock() else {
            return Err("内部锁异常".to_string());
        };
        let Some(rec) = map.get_mut(knock_id) else {
            return Err("敲门请求不存在或已过期".to_string());
        };
        if !matches!(rec.status, KnockStatus::Pending) {
            return Err("该敲门请求已处理".to_string());
        }
        rec.status = KnockStatus::Rejected;
        self.logs.info("node.knock.rejected", &[("knock_id", json!(knock_id))]);
        Ok(())
    }
}
