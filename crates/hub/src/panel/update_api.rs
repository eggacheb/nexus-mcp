//! 本机管理 API 内置更新路由（`/api/update/*`）：
//! - `GET /api/update/status`：返回当前更新状态（含云端服务端要求的最低客户端版本）；
//! - `POST /api/update/check`：立即向 GitHub Releases 检查最新版本；
//! - `POST /api/update/install`：仅限本机触发下载、SHA-256 校验并拉起原生安装程序覆盖升级重启。

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use axum::response::Response;
use serde_json::json;

use crate::updater::UpdaterManager;

use super::PanelDeps;
use super::guards::{panel_json, reject_if_remote};

pub(super) async fn handle_update_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
) -> Response {
    let relay_info = deps.tunnels.relay_info().await;
    let min_ver = relay_info.min_client_version.clone();
    let srv_ver = relay_info.server_version.clone();
    let updater = UpdaterManager::global();

    if method == Method::GET && pathname == "/api/update/status" {
        let snap = updater.snapshot_with_policy(min_ver, srv_ver);
        return panel_json(StatusCode::OK, &serde_json::to_value(&snap).unwrap_or_default());
    }

    if method == Method::POST && pathname == "/api/update/check" {
        let _ = updater.check_for_update(true).await;
        let snap = updater.snapshot_with_policy(min_ver, srv_ver);
        return panel_json(StatusCode::OK, &serde_json::to_value(&snap).unwrap_or_default());
    }

    if method == Method::POST && pathname == "/api/update/install" {
        if let Err(r) = reject_if_remote("执行客户端内置自动更新") {
            return r;
        }
        match updater.start_install().await {
            Ok(_) => {
                let snap = updater.snapshot_with_policy(min_ver, srv_ver);
                panel_json(
                    StatusCode::ACCEPTED,
                    &json!({
                        "ok": true,
                        "update": snap,
                    }),
                )
            }
            Err(err) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": err })),
        }
    } else {
        panel_json(
            StatusCode::NOT_FOUND,
            &json!({ "error": format!("没有这个接口: {pathname}") }),
        )
    }
}
