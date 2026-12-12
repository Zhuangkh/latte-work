//! Hub-side 1-hop router for cross-host session federation and authorized session coordination.
use crate::Client;
use continue_protocol::{
    PeerHostInfo, Request, Response, SessionSearchHit, SessionSummaryItem, TurnProvider,
    peer::{Query, QueryResult},
};
use futures_util::future::{BoxFuture, join_all};
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;

pub type LaunchConfigResolver = Arc<
    dyn Fn(crate::SessionLaunchTarget) -> BoxFuture<'static, Result<TurnProvider, String>>
        + Send
        + Sync,
>;

/// One known host in the peer hub (connected when `client` is `Some`).
#[derive(Clone)]
pub struct PeerHostDescriptor {
    pub host_id: String,
    pub host_name: String,
    pub client: Option<Arc<Mutex<Client>>>,
    pub launch_config: Option<LaunchConfigResolver>,
}

fn stamp_meta(meta: &mut SessionSummaryItem, host_id: &str, host_name: &str) {
    meta.host_id.clear();
    meta.host_id.push_str(host_id);
    meta.host_name.clear();
    meta.host_name.push_str(host_name);
}

fn resolve_target<'a>(
    hosts: &'a [PeerHostDescriptor],
    origin_host_id: &str,
    selector: &str,
) -> std::result::Result<&'a PeerHostDescriptor, QueryResult> {
    let trimmed = selector.trim();
    if trimmed.is_empty() {
        return Err(QueryResult::Error {
            code: "invalid_host".into(),
            message: "主机标识不能为空".into(),
        });
    }
    let effective = if trimmed.eq_ignore_ascii_case("self") {
        origin_host_id
    } else if trimmed.eq_ignore_ascii_case("local") || trimmed == "本机" {
        "local"
    } else {
        trimmed
    };
    if let Some(exact) = hosts.iter().find(|item| item.host_id == effective) {
        return Ok(exact);
    }
    let matches: Vec<_> = hosts
        .iter()
        .filter(|item| item.host_name.eq_ignore_ascii_case(effective))
        .collect();
    match matches.as_slice() {
        [single] => Ok(*single),
        [] => Err(QueryResult::Error {
            code: "unknown_host".into(),
            message: format!("未找到主机 `{trimmed}`；可运行 `latte-continue hosts` 查看可用设备"),
        }),
        _ => Err(QueryResult::Error {
            code: "ambiguous_host".into(),
            message: format!(
                "主机名称 `{trimmed}` 匹配多个设备，请改用明确的 host_id（运行 `latte-continue hosts` 查看）"
            ),
        }),
    }
}

/// Bound only mutex contention before entering `Client::request`; cancelling an
/// in-flight framed exchange would leave an unread response frame and permanently
/// mark a shared `Client` transport broken.
async fn host_rpc(client: &Arc<Mutex<Client>>, request: Request) -> Result<Response, String> {
    let mut guard = tokio::time::timeout(Duration::from_secs(6), client.lock())
        .await
        .map_err(|_| "目标主机连接繁忙，请稍后重试".to_owned())?;
    guard.request(request).await.map_err(|e| format!("{e:#}"))
}

/// Shared end-to-end pre-admission budget across Origin -> Desktop -> Target before a
/// side-effecting peer mutation may start execution. Paired with `TimeoutPolicy`, every
/// initiated RPC settles strictly inside `PeerHub::query` (`peer_mutation_wait`) and
/// CLI socket read timeouts (`cli_mutation_timeout`).
pub const PEER_MUTATION_START_BUDGET: Duration =
    Duration::from_secs(continue_protocol::timeout::PEER_MUTATION_START_BUDGET_SECS);

async fn host_rpc_before_deadline(
    client: &Arc<Mutex<Client>>,
    start_deadline: tokio::time::Instant,
    request: Request,
) -> std::result::Result<Response, QueryResult> {
    let Ok(mut guard) = tokio::time::timeout_at(start_deadline, client.lock()).await else {
        return Err(QueryResult::Error {
            code: "peer_timeout".into(),
            message: "目标主机连接繁忙，请求未发送；请稍后重试".into(),
        });
    };
    if tokio::time::Instant::now() >= start_deadline {
        return Err(QueryResult::Error {
            code: "peer_timeout".into(),
            message: "目标主机连接繁忙，请求未发送；请稍后重试".into(),
        });
    }
    guard
        .request(request)
        .await
        .map_err(|e| QueryResult::Error {
            code: "host_offline".into(),
            message: format!("{e:#}"),
        })
}

async fn host_rpc_mutation_before_deadline(
    client: &Arc<Mutex<Client>>,
    start_deadline: tokio::time::Instant,
    build_request: impl FnOnce(u64, u64) -> Request,
) -> std::result::Result<Response, QueryResult> {
    let Ok(mut guard) = tokio::time::timeout_at(start_deadline, client.lock()).await else {
        return Err(QueryResult::Error {
            code: "peer_timeout".into(),
            message: "目标主机连接繁忙，请求未发送；请稍后重试".into(),
        });
    };
    let Some(remaining) = start_deadline
        .checked_duration_since(tokio::time::Instant::now())
        .filter(|d| !d.is_zero())
    else {
        return Err(QueryResult::Error {
            code: "peer_timeout".into(),
            message: "目标主机连接准备超时，请求未发送；请稍后重试".into(),
        });
    };
    let budget_ms = u64::try_from(remaining.as_millis())
        .unwrap_or(u64::MAX)
        .clamp(1, 12_000);
    let sent_offset_ms = guard.elapsed_since_hello_ms();
    guard
        .request(build_request(budget_ms, sent_offset_ms))
        .await
        .map_err(|e| QueryResult::Error {
            code: "host_offline".into(),
            message: format!("{e:#}"),
        })
}

/// Execute a 1-hop peer query across registered host connections.
pub async fn execute_query(
    origin_host_id: &str,
    hosts: Vec<PeerHostDescriptor>,
    query: Query,
) -> QueryResult {
    execute_query_with_budget(origin_host_id, hosts, query, PEER_MUTATION_START_BUDGET).await
}

pub async fn execute_query_with_budget(
    origin_host_id: &str,
    hosts: Vec<PeerHostDescriptor>,
    query: Query,
    mutation_start_budget: Duration,
) -> QueryResult {
    execute_query_with_deadline(
        origin_host_id,
        hosts,
        query,
        tokio::time::Instant::now() + mutation_start_budget,
    )
    .await
}

pub async fn execute_query_with_deadline(
    origin_host_id: &str,
    hosts: Vec<PeerHostDescriptor>,
    query: Query,
    start_deadline: tokio::time::Instant,
) -> QueryResult {
    match query {
        Query::Hosts => QueryResult::Hosts {
            hosts: hosts
                .into_iter()
                .map(|item| PeerHostInfo {
                    connected: item.client.is_some(),
                    is_self: item.host_id == origin_host_id,
                    host_id: item.host_id,
                    host_name: item.host_name,
                })
                .collect(),
        },
        Query::List {
            host_id,
            query,
            limit,
            include_archived,
            session_ids,
        } => {
            let cap = limit.clamp(1, 200);
            let single = host_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all") && *s != "*");
            if let Some(selector) = single {
                let desc = match resolve_target(&hosts, origin_host_id, selector) {
                    Ok(desc) => desc,
                    Err(err) => return err,
                };
                let Some(client) = &desc.client else {
                    return QueryResult::Error {
                        code: "host_offline".into(),
                        message: format!("主机 `{}` ({}) 当前未连接", desc.host_name, desc.host_id),
                    };
                };
                return match host_rpc(
                    client,
                    Request::LocalSessionCatalog {
                        query,
                        limit: Some(cap),
                        include_archived,
                        session_ids,
                    },
                )
                .await
                {
                    Ok(Response::SessionCatalog {
                        mut sessions,
                        warnings,
                    }) => {
                        for item in &mut sessions {
                            stamp_meta(item, &desc.host_id, &desc.host_name);
                        }
                        QueryResult::Sessions { sessions, warnings }
                    }
                    Ok(Response::Error { code, message }) => QueryResult::Error { code, message },
                    Ok(_) => QueryResult::Error {
                        code: "protocol_mismatch".into(),
                        message: "目标主机返回了不兼容的会话目录响应".into(),
                    },
                    Err(message) => QueryResult::Error {
                        code: "host_offline".into(),
                        message,
                    },
                };
            }
            let mut warnings = Vec::new();
            let mut tasks = Vec::new();
            for desc in hosts {
                if let Some(client) = desc.client.clone() {
                    let q = query.clone();
                    let sids = session_ids.clone();
                    tasks.push(async move {
                        let res = host_rpc(
                            &client,
                            Request::LocalSessionCatalog {
                                query: q,
                                limit: Some(cap),
                                include_archived,
                                session_ids: sids,
                            },
                        )
                        .await;
                        (desc, res)
                    });
                } else {
                    warnings.push(format!(
                        "主机 `{}` ({}) 未连接，已跳过实时检索",
                        desc.host_name, desc.host_id
                    ));
                }
            }
            let mut sessions = Vec::new();
            for (desc, result) in join_all(tasks).await {
                match result {
                    Ok(Response::SessionCatalog {
                        sessions: mut items,
                        warnings: host_warnings,
                    }) => {
                        for item in &mut items {
                            stamp_meta(item, &desc.host_id, &desc.host_name);
                        }
                        sessions.extend(items);
                        warnings.extend(host_warnings);
                    }
                    Ok(Response::Error { message, .. }) | Err(message) => {
                        warnings.push(format!(
                            "主机 `{}` ({}) 读取失败：{message}",
                            desc.host_name, desc.host_id
                        ));
                    }
                    Ok(_) => {
                        warnings.push(format!(
                            "主机 `{}` ({}) 需要升级 Server 以支持跨设备会话检索",
                            desc.host_name, desc.host_id
                        ));
                    }
                }
            }
            sessions.sort_by(|a, b| {
                b.updated_at
                    .total_cmp(&a.updated_at)
                    .then_with(|| b.session_id.cmp(&a.session_id))
            });
            if sessions.len() > cap as usize {
                let total = sessions.len();
                sessions.truncate(cap as usize);
                warnings.push(format!(
                    "跨设备已授权对话共匹配 {total} 条，当前按最近更新时间展示前 {cap} 条；可通过 --host 或 --query 缩小范围"
                ));
            }
            QueryResult::Sessions { sessions, warnings }
        }
        Query::Search {
            host_id,
            session_id,
            session_ids,
            query,
            limit,
        } => {
            let cap = limit.clamp(1, 100);
            let single = host_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all") && *s != "*");
            if let Some(selector) = single {
                let desc = match resolve_target(&hosts, origin_host_id, selector) {
                    Ok(desc) => desc,
                    Err(err) => return err,
                };
                let Some(client) = &desc.client else {
                    return QueryResult::Error {
                        code: "host_offline".into(),
                        message: format!("主机 `{}` ({}) 当前未连接", desc.host_name, desc.host_id),
                    };
                };
                return match host_rpc(
                    client,
                    Request::LocalSessionSearch {
                        query,
                        session_id,
                        session_ids,
                        limit: Some(cap),
                    },
                )
                .await
                {
                    Ok(Response::SessionSearch { mut hits, warnings }) => {
                        for hit in &mut hits {
                            stamp_meta(&mut hit.meta, &desc.host_id, &desc.host_name);
                        }
                        QueryResult::Search { hits, warnings }
                    }
                    Ok(Response::Error { code, message }) => QueryResult::Error { code, message },
                    Ok(_) => QueryResult::Error {
                        code: "protocol_mismatch".into(),
                        message: "目标主机返回了不兼容的会话搜索响应".into(),
                    },
                    Err(message) => QueryResult::Error {
                        code: "host_offline".into(),
                        message,
                    },
                };
            }
            let mut warnings = Vec::new();
            let mut tasks = Vec::new();
            for desc in hosts {
                if let Some(client) = desc.client.clone() {
                    let q = query.clone();
                    let sid = session_id.clone();
                    let sids = session_ids.clone();
                    tasks.push(async move {
                        let res = host_rpc(
                            &client,
                            Request::LocalSessionSearch {
                                query: q,
                                session_id: sid,
                                session_ids: sids,
                                limit: Some(cap),
                            },
                        )
                        .await;
                        (desc, res)
                    });
                } else {
                    warnings.push(format!(
                        "主机 `{}` ({}) 未连接，已跳过实时搜索",
                        desc.host_name, desc.host_id
                    ));
                }
            }
            let mut hits: Vec<SessionSearchHit> = Vec::new();
            for (desc, result) in join_all(tasks).await {
                match result {
                    Ok(Response::SessionSearch {
                        hits: mut items,
                        warnings: host_warnings,
                    }) => {
                        for hit in &mut items {
                            stamp_meta(&mut hit.meta, &desc.host_id, &desc.host_name);
                        }
                        hits.extend(items);
                        warnings.extend(host_warnings);
                    }
                    Ok(Response::Error { message, .. }) | Err(message) => {
                        warnings.push(format!(
                            "主机 `{}` ({}) 搜索失败：{message}",
                            desc.host_name, desc.host_id
                        ));
                    }
                    Ok(_) => {
                        warnings.push(format!(
                            "主机 `{}` ({}) 需要升级 Server 以支持跨设备会话搜索",
                            desc.host_name, desc.host_id
                        ));
                    }
                }
            }
            hits.sort_by(|a, b| {
                b.meta
                    .updated_at
                    .total_cmp(&a.meta.updated_at)
                    .then_with(|| b.meta.session_id.cmp(&a.meta.session_id))
            });
            if hits.len() > cap as usize {
                hits.truncate(cap as usize);
                warnings.push(format!(
                    "跨设备搜索命中已达单次上限（{cap} 条），结果未完整展示；可提高 --limit 或指定 --session <REF>"
                ));
            }
            QueryResult::Search { hits, warnings }
        }
        Query::Overview {
            host_id,
            session_id,
            turn_offset,
            turn_limit,
        } => {
            let desc = match resolve_target(&hosts, origin_host_id, &host_id) {
                Ok(desc) => desc,
                Err(err) => return err,
            };
            let Some(client) = &desc.client else {
                return QueryResult::Error {
                    code: "host_offline".into(),
                    message: format!("主机 `{}` ({}) 当前未连接", desc.host_name, desc.host_id),
                };
            };
            match host_rpc(
                client,
                Request::LocalSessionOverview {
                    session_id,
                    turn_offset,
                    turn_limit,
                },
            )
            .await
            {
                Ok(Response::SessionOverview { mut overview }) => {
                    stamp_meta(&mut overview.meta, &desc.host_id, &desc.host_name);
                    QueryResult::Overview { overview }
                }
                Ok(Response::Error { code, message }) => QueryResult::Error { code, message },
                Ok(_) => QueryResult::Error {
                    code: "protocol_mismatch".into(),
                    message: "目标主机返回了不兼容的会话概览响应".into(),
                },
                Err(message) => QueryResult::Error {
                    code: "host_offline".into(),
                    message,
                },
            }
        }
        Query::Turn {
            host_id,
            session_id,
            turn_index,
        } => {
            let desc = match resolve_target(&hosts, origin_host_id, &host_id) {
                Ok(desc) => desc,
                Err(err) => return err,
            };
            let Some(client) = &desc.client else {
                return QueryResult::Error {
                    code: "host_offline".into(),
                    message: format!("主机 `{}` ({}) 当前未连接", desc.host_name, desc.host_id),
                };
            };
            match host_rpc(
                client,
                Request::LocalSessionTurnDetail {
                    session_id,
                    turn_index,
                },
            )
            .await
            {
                Ok(Response::SessionTurnDetail { mut turn }) => {
                    stamp_meta(&mut turn.meta, &desc.host_id, &desc.host_name);
                    QueryResult::Turn { turn }
                }
                Ok(Response::Error { code, message }) => QueryResult::Error { code, message },
                Ok(_) => QueryResult::Error {
                    code: "protocol_mismatch".into(),
                    message: "目标主机返回了不兼容的轮次详情响应".into(),
                },
                Err(message) => QueryResult::Error {
                    code: "host_offline".into(),
                    message,
                },
            }
        }
        Query::Snapshot {
            host_id,
            session_id,
        } => {
            let desc = match resolve_target(&hosts, origin_host_id, &host_id) {
                Ok(desc) => desc,
                Err(err) => return err,
            };
            let Some(client) = &desc.client else {
                return QueryResult::Error {
                    code: "host_offline".into(),
                    message: format!("主机 `{}` ({}) 当前未连接", desc.host_name, desc.host_id),
                };
            };
            match host_rpc(client, Request::LocalSessionSnapshot { session_id }).await {
                Ok(Response::SessionSnapshot { mut snapshot }) => {
                    stamp_meta(&mut snapshot.meta, &desc.host_id, &desc.host_name);
                    for turn in &mut snapshot.turns {
                        stamp_meta(&mut turn.meta, &desc.host_id, &desc.host_name);
                    }
                    QueryResult::Snapshot { snapshot }
                }
                Ok(Response::Error { code, message }) => QueryResult::Error { code, message },
                Ok(_) => QueryResult::Error {
                    code: "protocol_mismatch".into(),
                    message: "目标主机返回了不兼容的会话快照响应".into(),
                },
                Err(message) => QueryResult::Error {
                    code: "host_offline".into(),
                    message,
                },
            }
        }
        Query::Status {
            host_id,
            session_id,
        } => {
            let desc = match resolve_target(&hosts, origin_host_id, &host_id) {
                Ok(desc) => desc,
                Err(err) => return err,
            };
            let Some(client) = &desc.client else {
                return QueryResult::Error {
                    code: "host_offline".into(),
                    message: format!("主机 `{}` ({}) 当前未连接", desc.host_name, desc.host_id),
                };
            };
            match host_rpc(client, Request::LocalSessionLiveStatus { session_id }).await {
                Ok(Response::SessionLiveStatus { mut status }) => {
                    stamp_meta(&mut status.meta, &desc.host_id, &desc.host_name);
                    QueryResult::Status { status }
                }
                Ok(Response::Error { code, message }) => QueryResult::Error { code, message },
                Ok(_) => QueryResult::Error {
                    code: "protocol_mismatch".into(),
                    message: "目标主机返回了不兼容的会话状态响应".into(),
                },
                Err(message) => QueryResult::Error {
                    code: "host_offline".into(),
                    message,
                },
            }
        }
        Query::DeliverNotice {
            host_id,
            session_id,
            caller,
            text,
            notice_id,
        } => {
            let desc = match resolve_target(&hosts, origin_host_id, &host_id) {
                Ok(desc) => desc,
                Err(err) => return err,
            };
            let Some(client) = &desc.client else {
                return QueryResult::Error {
                    code: "host_offline".into(),
                    message: format!("主机 `{}` ({}) 当前未连接", desc.host_name, desc.host_id),
                };
            };
            match host_rpc_mutation_before_deadline(
                client,
                start_deadline,
                |budget_ms, sent_offset_ms| Request::DeliverPeerSessionNotice {
                    session_id,
                    caller,
                    text,
                    notice_id,
                    start_budget_ms: Some(budget_ms),
                    sent_offset_ms: Some(sent_offset_ms),
                },
            )
            .await
            {
                Ok(Response::PeerSessionDelivered { mut outcome }) => {
                    outcome.target_host_id.clone_from(&desc.host_id);
                    QueryResult::Delivered { outcome }
                }
                Ok(Response::Error { code, message }) => QueryResult::Error { code, message },
                Ok(_) => QueryResult::Error {
                    code: "protocol_mismatch".into(),
                    message: "目标主机返回了不兼容的事件投递响应".into(),
                },
                Err(err) => err,
            }
        }
        Query::DeliverMessage {
            host_id,
            session_id,
            request_id,
            caller,
            text,
        } => {
            let desc = match resolve_target(&hosts, origin_host_id, &host_id) {
                Ok(desc) => desc,
                Err(err) => return err,
            };
            let Some(client) = &desc.client else {
                return QueryResult::Error {
                    code: "host_offline".into(),
                    message: format!("主机 `{}` ({}) 当前未连接", desc.host_name, desc.host_id),
                };
            };
            let provider = if let Some(resolver) = &desc.launch_config {
                let target_session = match host_rpc_before_deadline(
                    client,
                    start_deadline,
                    Request::Session {
                        session_id: session_id.clone(),
                    },
                )
                .await
                {
                    Ok(Response::Session { session }) => {
                        if session.id != session_id {
                            return QueryResult::Error {
                                code: "protocol_mismatch".into(),
                                message: "目标主机返回的会话 ID 与请求不一致".into(),
                            };
                        }
                        crate::SessionLaunchTarget::from_session(&session)
                    }
                    Ok(Response::Error { code, message }) => {
                        return QueryResult::Error { code, message };
                    }
                    Ok(_) => {
                        return QueryResult::Error {
                            code: "protocol_mismatch".into(),
                            message: "目标主机会话读取响应异常".into(),
                        };
                    }
                    Err(err) => return err,
                };
                if tokio::time::Instant::now() >= start_deadline {
                    return QueryResult::Error {
                        code: "peer_timeout".into(),
                        message: "目标主机准备超时，消息未发送；请稍后重试".into(),
                    };
                }
                match tokio::time::timeout_at(start_deadline, resolver(target_session)).await {
                    Ok(Ok(cfg)) => Some(cfg),
                    Ok(Err(message)) => {
                        return QueryResult::Error {
                            code: "provider_error".into(),
                            message,
                        };
                    }
                    Err(_) => {
                        return QueryResult::Error {
                            code: "peer_timeout".into(),
                            message: "目标主机解析 Provider 配置超时，消息未发送；请稍后重试"
                                .into(),
                        };
                    }
                }
            } else {
                Some(TurnProvider::Cli)
            };
            match host_rpc_mutation_before_deadline(
                client,
                start_deadline,
                |budget_ms, sent_offset_ms| Request::DeliverPeerSessionMessage {
                    session_id,
                    request_id,
                    caller,
                    text,
                    provider,
                    start_budget_ms: Some(budget_ms),
                    sent_offset_ms: Some(sent_offset_ms),
                },
            )
            .await
            {
                Ok(Response::PeerSessionDelivered { mut outcome }) => {
                    outcome.target_host_id.clone_from(&desc.host_id);
                    QueryResult::Delivered { outcome }
                }
                Ok(Response::Error { code, message }) => QueryResult::Error { code, message },
                Ok(_) => QueryResult::Error {
                    code: "protocol_mismatch".into(),
                    message: "目标主机返回了不兼容的消息投递响应".into(),
                },
                Err(err) => err,
            }
        }
        Query::Watch {
            host_id,
            session_id,
            caller,
            mode,
            note,
        } => {
            let desc = match resolve_target(&hosts, origin_host_id, &host_id) {
                Ok(desc) => desc,
                Err(err) => return err,
            };
            let Some(client) = &desc.client else {
                return QueryResult::Error {
                    code: "host_offline".into(),
                    message: format!("主机 `{}` ({}) 当前未连接", desc.host_name, desc.host_id),
                };
            };
            match host_rpc_mutation_before_deadline(
                client,
                start_deadline,
                |budget_ms, sent_offset_ms| Request::WatchPeerSession {
                    session_id,
                    caller,
                    mode,
                    note,
                    start_budget_ms: Some(budget_ms),
                    sent_offset_ms: Some(sent_offset_ms),
                },
            )
            .await
            {
                Ok(Response::PeerSessionWatched { mut outcome }) => {
                    outcome.target_host_id.clone_from(&desc.host_id);
                    QueryResult::Watched { outcome }
                }
                Ok(Response::Error { code, message }) => QueryResult::Error { code, message },
                Ok(_) => QueryResult::Error {
                    code: "protocol_mismatch".into(),
                    message: "目标主机返回了不兼容的完成订阅响应".into(),
                },
                Err(err) => err,
            }
        }
    }
}

/// Convenience in-memory multi-host router for standalone tests and headless bridges.
#[derive(Clone, Default)]
pub struct StaticPeerHub {
    hosts: Arc<std::sync::RwLock<Vec<PeerHostDescriptor>>>,
}

impl StaticPeerHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upsert(&self, descriptor: PeerHostDescriptor) {
        let mut guard = self.hosts.write().expect("peer hub lock");
        if let Some(existing) = guard
            .iter_mut()
            .find(|item| item.host_id == descriptor.host_id)
        {
            *existing = descriptor;
        } else {
            guard.push(descriptor);
        }
    }

    pub fn set_offline(&self, host_id: &str) {
        let mut guard = self.hosts.write().expect("peer hub lock");
        if let Some(existing) = guard.iter_mut().find(|item| item.host_id == host_id) {
            existing.client = None;
        }
    }

    pub fn handler_for(&self, origin_host_id: String) -> crate::PeerHandler {
        let hub = self.clone();
        Arc::new(move |envelope| -> BoxFuture<'static, QueryResult> {
            let snapshot = hub.hosts.read().expect("peer hub lock").clone();
            let origin = origin_host_id.clone();
            Box::pin(async move {
                execute_query_with_deadline(
                    &origin,
                    snapshot,
                    envelope.query,
                    envelope.start_deadline,
                )
                .await
            })
        })
    }
}
