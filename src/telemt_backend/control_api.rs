use std::collections::HashMap;
use std::sync::Arc;

use anyhow::anyhow;
use reqwest::{Method, StatusCode};

use crate::config::TelemtApiConfig;
use crate::link::build_proxy_link;
use crate::runtime::TelemtRuntime;
use crate::telemt_cfg::TelemtConfig;

use super::api_client::TelemtApiClient;
use super::api_dto::{
    ApiUserInfo, CreateUserRequest, CreateUserResponse, HealthData, MeSelftestTop,
    RuntimeConnectionsSummaryTop, RuntimeEventsData, RuntimeGatesData, RuntimeInitializationData,
    SecurityPostureData, StatsSummaryData, SystemInfoData, UpstreamQualityTop, UserInfo,
    UserQuotaListData,
};
use super::legacy::LegacyTelemtBackend;
use super::mappers::{
    build_summary_from_user_list, map_api_user_info, map_connection_top_user, map_user_activity,
    map_user_limits, pick_best_link,
};
use super::types::{
    DeleteUserResult, ProvisionedUser, TelemtApiError, TelemtBackendMode, TelemtConnectionsSummary,
    TelemtMonitorSnapshot, TelemtRuntimeEvent, TelemtRuntimeSnapshot, TelemtStatsSummary,
    TelemtUserActivity, TelemtUserInfo, TelemtUserLimits, TelemtUserPatch, WebProfileTarget,
};
use super::web_profiles::{
    ReloadScheduler, RemovedProfile, emptied_vhost_labels, patch_vhosts, restore_profiles,
    take_profiles, upsert_profile,
};

pub(crate) struct ApiTelemtBackend {
    client: Arc<TelemtApiClient>,
    web_profiles: Option<WebProfileTarget>,
    reload: Arc<ReloadScheduler>,
    allow_file_fallback: bool,
    prefer_api_links: bool,
    telemt_cfg: Arc<TelemtConfig>,
    legacy_fallback: Option<LegacyTelemtBackend>,
}

impl ApiTelemtBackend {
    pub(crate) fn new(
        api_cfg: &TelemtApiConfig,
        web_profiles: Option<WebProfileTarget>,
        reload_drain_secs: u64,
        telemt_cfg: Arc<TelemtConfig>,
        telemt_runtime: TelemtRuntime,
    ) -> Result<Self, anyhow::Error> {
        let legacy_fallback = api_cfg
            .allow_file_fallback
            .then(|| LegacyTelemtBackend::new(telemt_cfg.clone(), telemt_runtime));
        let client = Arc::new(TelemtApiClient::new(api_cfg)?);
        let reload = Arc::new(ReloadScheduler::new(client.clone(), reload_drain_secs));

        Ok(Self {
            client,
            web_profiles,
            reload,
            allow_file_fallback: api_cfg.allow_file_fallback,
            prefer_api_links: api_cfg.prefer_api_links,
            telemt_cfg,
            legacy_fallback,
        })
    }

    pub(crate) async fn provision_user(
        &self,
        username: &str,
        desired_secret: &str,
    ) -> Result<ProvisionedUser, anyhow::Error> {
        let body = CreateUserRequest {
            username,
            secret: Some(desired_secret),
        };
        let response = self
            .client
            .mutate_with_retry::<CreateUserRequest<'_>, CreateUserResponse>(
                Method::POST,
                "/v1/users",
                Some(&body),
            )
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                if let Some(legacy) = &self.legacy_fallback {
                    tracing::warn!(
                        username = username,
                        error = %error,
                        "telemt API provision failed; falling back to legacy backend"
                    );
                    let provisioned = legacy.provision_user(username, desired_secret).await?;
                    self.ensure_web_profile(username).await;
                    return Ok(provisioned);
                }
                return Err(error);
            }
        };
        self.ensure_web_profile(username).await;
        let CreateUserResponse { user, secret } = response.data;
        let link = if self.prefer_api_links {
            match pick_best_link(&user.links) {
                Some(link) => Some(link),
                None => self.try_build_fallback_link(Some(&secret)).await.ok(),
            }
        } else {
            match self.try_build_fallback_link(Some(&secret)).await {
                Ok(link) => Some(link),
                Err(_) => pick_best_link(&user.links),
            }
        };
        Ok(ProvisionedUser {
            secret,
            link,
            mode: TelemtBackendMode::ControlApi,
            revision: Some(response.revision),
        })
    }

    pub(crate) async fn delete_user(
        &self,
        username: &str,
    ) -> Result<DeleteUserResult, anyhow::Error> {
        let removed_profiles = self.remove_web_profiles(username).await;
        if !removed_profiles.is_empty() {
            self.reload.request();
        }
        let result = self.delete_user_after_profiles(username).await;
        if result.is_err() && !removed_profiles.is_empty() {
            self.restore_web_profiles(username, &removed_profiles).await;
        }
        result
    }

    async fn delete_user_after_profiles(
        &self,
        username: &str,
    ) -> Result<DeleteUserResult, anyhow::Error> {
        let path = format!("/v1/users/{}", username);
        match self
            .client
            .mutate_with_retry::<(), serde_json::Value>(Method::DELETE, &path, None)
            .await
        {
            Ok(response) => Ok(DeleteUserResult {
                removed: true,
                mode: TelemtBackendMode::ControlApi,
                revision: Some(response.revision),
            }),
            Err(error) => {
                if let Some(api_error) = error.downcast_ref::<TelemtApiError>()
                    && api_error.status == StatusCode::NOT_FOUND
                {
                    return Ok(DeleteUserResult {
                        removed: false,
                        mode: TelemtBackendMode::ControlApi,
                        revision: self.client.cached_revision().await,
                    });
                }
                if let Some(legacy) = &self.legacy_fallback {
                    tracing::warn!(
                        username = username,
                        error = %error,
                        "telemt API delete failed; falling back to legacy backend"
                    );
                    return legacy.delete_user(username).await;
                }
                Err(error)
            }
        }
    }

    /// Добавляет WEB-профили всем пользователям бота (`tg_*`), у которых их нет: пользователям,
    /// созданным до `manage_profiles`, через legacy fallback или при недоступном API.
    /// Возвращает число добавленных профилей.
    pub(crate) async fn sync_web_profiles(&self) -> Result<usize, anyhow::Error> {
        let Some(target) = &self.web_profiles else {
            return Ok(0);
        };
        let users: Vec<String> = self
            .list_users()
            .await?
            .into_iter()
            .map(|user| user.username)
            .filter(|username| username.starts_with("tg_"))
            .collect();
        let mut added = 0;
        patch_vhosts(&self.client, |vhosts| {
            added = 0;
            for username in &users {
                if upsert_profile(vhosts, target, username)? {
                    added += 1;
                }
            }
            Ok(added > 0)
        })
        .await?;
        if added > 0 {
            tracing::info!(added = added, host = %target.host, "Missing WEB profiles added");
            self.reload.request();
        }
        Ok(added)
    }

    /// Добавляет WEB-профиль новому пользователю и ставит reload. Ошибка не мешает выдаче
    /// обычной ссылки: она логируется, WEB-ссылка заработает после ручного добавления профиля.
    async fn ensure_web_profile(&self, username: &str) {
        let Some(target) = &self.web_profiles else {
            return;
        };
        match patch_vhosts(&self.client, |vhosts| {
            upsert_profile(vhosts, target, username)
        })
        .await
        {
            Ok(true) => {
                tracing::info!(username = username, host = %target.host, "WEB profile added");
                self.reload.request();
            }
            Ok(false) => {}
            Err(error) => tracing::warn!(
                username = username,
                error = %error,
                "Failed to add WEB profile"
            ),
        }
    }

    /// Снимает WEB-профили пользователя перед удалением: telemt отклоняет удаление
    /// пользователя, на которого ссылается профиль. Возвращает снятые профили.
    async fn remove_web_profiles(&self, username: &str) -> Vec<RemovedProfile> {
        let mut removed = Vec::new();
        let mut emptied = Vec::new();
        let result = patch_vhosts(&self.client, |vhosts| {
            removed = take_profiles(vhosts, username);
            emptied = emptied_vhost_labels(vhosts, &removed);
            Ok(!removed.is_empty())
        })
        .await;
        match result {
            Ok(true) => {
                tracing::info!(
                    username = username,
                    "WEB profile removed before user deletion"
                );
                removed
            }
            Ok(false) => Vec::new(),
            Err(error) => {
                if !emptied.is_empty() {
                    tracing::warn!(
                        username = username,
                        vhosts = ?emptied,
                        error = %error,
                        "Cannot remove last WEB profile: telemt rejects empty web.vhosts.profiles when web.enabled = true; add another profile or disable web before deleting this user"
                    );
                } else {
                    tracing::warn!(
                        username = username,
                        error = %error,
                        "Failed to remove WEB profile before user deletion"
                    );
                }
                Vec::new()
            }
        }
    }

    /// Возвращает WEB-профили, снятые перед удалением, если telemt не удалил пользователя:
    /// иначе у оставшегося пользователя перестанет работать WEB-ссылка.
    async fn restore_web_profiles(&self, username: &str, removed: &[RemovedProfile]) {
        match patch_vhosts(&self.client, |vhosts| Ok(restore_profiles(vhosts, removed))).await {
            Ok(restored) => {
                if restored {
                    tracing::info!(
                        username = username,
                        "WEB profile restored after failed user deletion"
                    );
                    self.reload.request();
                }
            }
            Err(error) => tracing::warn!(
                username = username,
                error = %error,
                "Failed to restore WEB profile after failed user deletion"
            ),
        }
    }

    pub(crate) async fn build_user_link(
        &self,
        username: &str,
        cached_secret: Option<&str>,
    ) -> Result<String, anyhow::Error> {
        if self.prefer_api_links {
            match self.fetch_user_link(username).await {
                Ok(Some(link)) => return Ok(link),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        username = username,
                        error = %error,
                        "telemt API link lookup failed; trying fallback"
                    );
                }
            }
            return self.try_build_fallback_link(cached_secret).await;
        }

        match self.try_build_fallback_link(cached_secret).await {
            Ok(link) => return Ok(link),
            Err(error) => {
                tracing::warn!(
                    username = username,
                    error = %error,
                    "Local link build failed; trying telemt API lookup"
                );
            }
        }
        self.fetch_user_link(username)
            .await?
            .ok_or_else(|| anyhow!("Не удалось получить ссылку пользователя из telemt API"))
    }

    pub(crate) async fn get_user_info(
        &self,
        username: &str,
        cached_secret: Option<&str>,
    ) -> Result<Option<TelemtUserInfo>, anyhow::Error> {
        let path = format!("/v1/users/{username}");
        match self.client.get_success::<ApiUserInfo>(&path).await {
            Ok(response) => {
                let mut info = map_api_user_info(TelemtBackendMode::ControlApi, response.data);
                if info.data_quota_bytes.is_some_and(|quota| quota > 0) {
                    let quota_usage = self.fetch_user_quota_usage().await;
                    apply_quota_usage_to_user_info(&mut info, username, quota_usage.as_ref());
                }
                Ok(Some(info))
            }
            Err(error) => {
                if let Some(api_error) = error.downcast_ref::<TelemtApiError>()
                    && api_error.status == StatusCode::NOT_FOUND
                {
                    return Ok(None);
                }
                if let Some(legacy) = &self.legacy_fallback {
                    tracing::warn!(
                        username = username,
                        error = %error,
                        "telemt API user lookup failed; falling back to legacy link data"
                    );
                    return legacy.get_user_info(cached_secret).await;
                }
                Err(error)
            }
        }
    }

    pub(crate) async fn patch_user(
        &self,
        username: &str,
        patch: &TelemtUserPatch,
    ) -> Result<TelemtUserInfo, anyhow::Error> {
        if patch.is_empty() {
            return Err(anyhow!("Не задано ни одно изменение лимитов"));
        }
        let path = format!("/v1/users/{username}");
        let response = self
            .client
            .mutate_with_retry::<TelemtUserPatch, ApiUserInfo>(Method::PATCH, &path, Some(patch))
            .await?;
        Ok(map_api_user_info(
            TelemtBackendMode::ControlApi,
            response.data,
        ))
    }

    pub(crate) async fn stats_summary(&self) -> Result<TelemtStatsSummary, anyhow::Error> {
        let response = self
            .client
            .get_success::<StatsSummaryData>("/v1/stats/summary")
            .await?;
        Ok(TelemtStatsSummary {
            uptime_seconds: response.data.uptime_seconds,
            connections_total: response.data.connections_total,
            connections_bad_total: response.data.connections_bad_total,
            handshake_timeouts_total: response.data.handshake_timeouts_total,
            configured_users: response.data.configured_users,
        })
    }

    pub(crate) async fn connections_summary(
        &self,
        limit: usize,
    ) -> Result<Option<TelemtConnectionsSummary>, anyhow::Error> {
        let path = format!(
            "/v1/runtime/connections/summary?limit={}",
            limit.clamp(1, 50)
        );
        let response = self
            .client
            .get_success::<RuntimeConnectionsSummaryTop>(&path)
            .await;

        match response {
            Ok(response) => {
                if let Some(data) = response.data.data {
                    let has_top_data =
                        !data.top.by_connections.is_empty() || !data.top.by_throughput.is_empty();
                    if has_top_data {
                        return Ok(Some(TelemtConnectionsSummary {
                            current_connections: data.totals.current_connections,
                            current_connections_me: data.totals.current_connections_me,
                            current_connections_direct: data.totals.current_connections_direct,
                            active_users: data.totals.active_users,
                            top_by_connections: data
                                .top
                                .by_connections
                                .into_iter()
                                .map(map_connection_top_user)
                                .collect(),
                            top_by_throughput: data
                                .top
                                .by_throughput
                                .into_iter()
                                .map(map_connection_top_user)
                                .collect(),
                        }));
                    }

                    // Runtime edge вернул totals, но пустые top-списки → fallback только для tops
                    match self.build_connections_summary_from_users(limit).await {
                        Ok(fallback) => {
                            return Ok(Some(TelemtConnectionsSummary {
                                current_connections: data.totals.current_connections,
                                current_connections_me: data.totals.current_connections_me,
                                current_connections_direct: data.totals.current_connections_direct,
                                active_users: data.totals.active_users,
                                top_by_connections: fallback.top_by_connections,
                                top_by_throughput: fallback.top_by_throughput,
                            }));
                        }
                        Err(error) => {
                            tracing::warn!(error = %error, "fallback на список пользователей не сработал, возвращаем runtime edge данные без top");
                            return Ok(Some(TelemtConnectionsSummary {
                                current_connections: data.totals.current_connections,
                                current_connections_me: data.totals.current_connections_me,
                                current_connections_direct: data.totals.current_connections_direct,
                                active_users: data.totals.active_users,
                                top_by_connections: Vec::new(),
                                top_by_throughput: Vec::new(),
                            }));
                        }
                    }
                }

                // data == null → полный fallback
                let reason = response.data.reason.as_deref().unwrap_or("unknown");
                tracing::debug!(
                    reason = reason,
                    "runtime edge connections summary unavailable, trying fallback"
                );
                match self.build_connections_summary_from_users(limit).await {
                    Ok(summary) => Ok(Some(summary)),
                    Err(error) => Err(anyhow!(
                        "Runtime edge недоступен ({}), fallback на список пользователей тоже не сработал: {}",
                        reason,
                        error
                    )),
                }
            }
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "runtime edge connections summary failed, trying fallback"
                );
                match self.build_connections_summary_from_users(limit).await {
                    Ok(summary) => Ok(Some(summary)),
                    Err(fallback_error) => Err(anyhow!(
                        "Ошибка runtime edge: {}. Fallback тоже не сработал: {}",
                        error,
                        fallback_error
                    )),
                }
            }
        }
    }

    async fn build_connections_summary_from_users(
        &self,
        limit: usize,
    ) -> Result<TelemtConnectionsSummary, anyhow::Error> {
        let users = self.list_users().await?;
        Ok(build_summary_from_user_list(users, limit))
    }

    pub(crate) async fn user_activity(&self) -> Result<Vec<TelemtUserActivity>, anyhow::Error> {
        Ok(map_user_activity(self.list_users().await?))
    }

    pub(crate) async fn user_limits(&self) -> Result<Vec<TelemtUserLimits>, anyhow::Error> {
        let mut limits = map_user_limits(self.list_users().await?);
        let quota_usage = self.fetch_user_quota_usage().await;
        apply_quota_usage_to_limits(&mut limits, quota_usage.as_ref());
        Ok(limits)
    }

    async fn fetch_user_quota_usage(&self) -> Option<HashMap<String, u64>> {
        match self
            .client
            .get_success::<UserQuotaListData>("/v1/stats/users/quota")
            .await
        {
            Ok(response) => Some(
                response
                    .data
                    .users
                    .into_iter()
                    .map(|entry| (entry.username, entry.used_bytes))
                    .collect(),
            ),
            Err(error) => {
                tracing::debug!(
                    error = %error,
                    "telemt API /v1/stats/users/quota unavailable; falling back to in-memory total_octets"
                );
                None
            }
        }
    }

    async fn list_users(&self) -> Result<Vec<ApiUserInfo>, anyhow::Error> {
        let response = self
            .client
            .get_success::<Vec<ApiUserInfo>>("/v1/stats/users")
            .await?;
        Ok(response.data)
    }

    pub(crate) async fn monitor_snapshot(&self) -> Result<TelemtMonitorSnapshot, anyhow::Error> {
        let health = self.client.get_success::<HealthData>("/v1/health").await?;
        let (gates, me_selftest, upstream) = self.fetch_runtime_aux().await;

        Ok(TelemtMonitorSnapshot {
            health_status: health.data.status,
            accepting_new_connections: gates.as_ref().map(|g| g.accepting_new_connections),
            me_runtime_ready: gates.as_ref().map(|g| g.me_runtime_ready),
            upstream_unhealthy_total: upstream
                .as_ref()
                .and_then(|u| u.summary.as_ref().map(|s| s.unhealthy_total)),
            me_selftest_kdf_state: me_selftest
                .as_ref()
                .and_then(|m| m.data.as_ref().map(|p| p.kdf.state.clone())),
            me_selftest_timeskew_state: me_selftest
                .as_ref()
                .and_then(|m| m.data.as_ref().map(|p| p.timeskew.state.clone())),
        })
    }

    pub(crate) async fn runtime_snapshot(
        &self,
        recent_events_limit: usize,
    ) -> Result<TelemtRuntimeSnapshot, anyhow::Error> {
        let health = self.client.get_success::<HealthData>("/v1/health").await?;
        let system_info = self
            .client
            .get_success::<SystemInfoData>("/v1/system/info")
            .await?;
        let runtime_init = self
            .client
            .get_success::<RuntimeInitializationData>("/v1/runtime/initialization")
            .await?;
        let security = self
            .client
            .get_success::<SecurityPostureData>("/v1/security/posture")
            .await?;
        let HealthData {
            status: health_status,
            read_only: api_read_only,
        } = health.data;
        let SystemInfoData {
            version: build_version,
        } = system_info.data;
        let RuntimeInitializationData {
            status: startup_status,
            current_stage: startup_stage,
            progress_pct: startup_progress_pct,
            transport_mode,
        } = runtime_init.data;
        let SecurityPostureData {
            api_whitelist_enabled,
            api_whitelist_entries,
            api_auth_header_enabled,
        } = security.data;
        let events_path = format!(
            "/v1/runtime/events/recent?limit={}",
            recent_events_limit.max(1)
        );
        let events = self
            .client
            .get_success::<RuntimeEventsData>(&events_path)
            .await
            .ok();
        let (gates, me_selftest, upstream) = self.fetch_runtime_aux().await;

        let (accepting_new_connections, me_runtime_ready, use_middle_proxy, route_mode) =
            match &gates {
                Some(g) => (
                    Some(g.accepting_new_connections),
                    Some(g.me_runtime_ready),
                    Some(g.use_middle_proxy),
                    Some(g.route_mode.clone()),
                ),
                None => (None, None, None, None),
            };

        let (me_selftest_enabled, me_selftest_kdf_state, me_selftest_timeskew_state) =
            match &me_selftest {
                Some(m) => {
                    let kdf = m.data.as_ref().map(|p| p.kdf.state.clone());
                    let timeskew = m.data.as_ref().map(|p| p.timeskew.state.clone());
                    (Some(m.enabled), kdf, timeskew)
                }
                None => (None, None, None),
            };

        let (upstream_configured_total, upstream_healthy_total, upstream_unhealthy_total) =
            match &upstream {
                Some(u) if u.enabled => match &u.summary {
                    Some(s) => (
                        Some(s.configured_total),
                        Some(s.healthy_total),
                        Some(s.unhealthy_total),
                    ),
                    None => (None, None, None),
                },
                _ => (None, None, None),
            };

        let event_rows = events
            .map(|payload| {
                payload
                    .data
                    .data
                    .map(|payload| {
                        payload
                            .events
                            .into_iter()
                            .map(|event| TelemtRuntimeEvent {
                                ts_epoch_secs: event.ts_epoch_secs,
                                event_type: event.event_type,
                                context: event.context,
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let revision = self.client.cached_revision().await;

        Ok(TelemtRuntimeSnapshot {
            source: TelemtBackendMode::ControlApi,
            health_status,
            api_read_only,
            build_version: Some(build_version),
            transport_mode: Some(transport_mode),
            startup_status: Some(startup_status),
            startup_stage: Some(startup_stage),
            startup_progress_pct: Some(startup_progress_pct),
            api_whitelist_enabled: Some(api_whitelist_enabled),
            api_whitelist_entries: Some(api_whitelist_entries),
            api_auth_header_enabled: Some(api_auth_header_enabled),
            accepting_new_connections,
            me_runtime_ready,
            use_middle_proxy,
            route_mode,
            me_selftest_kdf_state,
            me_selftest_timeskew_state,
            me_selftest_enabled,
            upstream_configured_total,
            upstream_healthy_total,
            upstream_unhealthy_total,
            events: event_rows,
            last_revision: revision,
        })
    }

    async fn fetch_user_link(&self, username: &str) -> Result<Option<String>, anyhow::Error> {
        let path = format!("/v1/users/{}", username);
        let response = self.client.get_success::<UserInfo>(&path).await?;
        Ok(pick_best_link(&response.data.links))
    }

    async fn try_build_fallback_link(
        &self,
        cached_secret: Option<&str>,
    ) -> Result<String, anyhow::Error> {
        if !self.allow_file_fallback {
            return Err(anyhow!("Fallback на локальный telemt.toml отключён"));
        }
        let secret =
            cached_secret.ok_or_else(|| anyhow!("Не найден локальный секрет пользователя"))?;
        let params = self.telemt_cfg.clone().read_link_params_offloaded().await?;
        build_proxy_link(&params, secret).map_err(anyhow::Error::from)
    }

    async fn fetch_runtime_aux(
        &self,
    ) -> (
        Option<RuntimeGatesData>,
        Option<MeSelftestTop>,
        Option<UpstreamQualityTop>,
    ) {
        let gates = match self
            .client
            .get_success::<RuntimeGatesData>("/v1/runtime/gates")
            .await
        {
            Ok(envelope) => Some(envelope.data),
            Err(error) => {
                tracing::debug!(error = %error, "telemt API /v1/runtime/gates недоступен");
                None
            }
        };
        let me_selftest = match self
            .client
            .get_success::<MeSelftestTop>("/v1/runtime/me-selftest")
            .await
        {
            Ok(envelope) => Some(envelope.data),
            Err(error) => {
                tracing::debug!(error = %error, "telemt API /v1/runtime/me-selftest недоступен");
                None
            }
        };
        let upstream = match self
            .client
            .get_success::<UpstreamQualityTop>("/v1/runtime/upstream_quality")
            .await
        {
            Ok(envelope) => Some(envelope.data),
            Err(error) => {
                tracing::debug!(error = %error, "telemt API /v1/runtime/upstream_quality недоступен");
                None
            }
        };

        (gates, me_selftest, upstream)
    }
}

fn apply_quota_usage_to_limits(
    limits: &mut [TelemtUserLimits],
    quota_usage: Option<&HashMap<String, u64>>,
) {
    let Some(quota_usage) = quota_usage else {
        return;
    };
    for user in limits {
        if let Some(&used_bytes) = quota_usage.get(&user.username) {
            user.total_octets = used_bytes;
        }
    }
}

fn apply_quota_usage_to_user_info(
    info: &mut TelemtUserInfo,
    username: &str,
    quota_usage: Option<&HashMap<String, u64>>,
) {
    if let Some(&used_bytes) = quota_usage.and_then(|map| map.get(username)) {
        info.total_octets = Some(used_bytes);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{apply_quota_usage_to_limits, apply_quota_usage_to_user_info};
    use crate::telemt_backend::types::{TelemtBackendMode, TelemtUserInfo, TelemtUserLimits};

    #[test]
    fn quota_usage_overlay_replaces_in_memory_total_octets() {
        let mut limits = vec![
            TelemtUserLimits {
                username: "tg_1".to_string(),
                expiration_rfc3339: None,
                data_quota_bytes: Some(10_000),
                total_octets: 200,
            },
            TelemtUserLimits {
                username: "tg_2".to_string(),
                expiration_rfc3339: None,
                data_quota_bytes: Some(10_000),
                total_octets: 9_000,
            },
            TelemtUserLimits {
                username: "tg_3".to_string(),
                expiration_rfc3339: None,
                data_quota_bytes: None,
                total_octets: 500,
            },
        ];
        let quota_usage = HashMap::from([("tg_1".to_string(), 7_500), ("tg_2".to_string(), 0)]);

        apply_quota_usage_to_limits(&mut limits, Some(&quota_usage));

        assert_eq!(limits[0].total_octets, 7_500);
        assert_eq!(limits[1].total_octets, 0);
        assert_eq!(limits[2].total_octets, 500);
    }

    #[test]
    fn quota_usage_none_preserves_fallback_total_octets() {
        let mut limits = vec![TelemtUserLimits {
            username: "tg_1".to_string(),
            expiration_rfc3339: None,
            data_quota_bytes: Some(10_000),
            total_octets: 1_234,
        }];

        apply_quota_usage_to_limits(&mut limits, None);
        assert_eq!(limits[0].total_octets, 1_234);
    }

    #[test]
    fn quota_usage_overlay_updates_single_user_info() {
        let mut info = TelemtUserInfo {
            source: TelemtBackendMode::ControlApi,
            user_ad_tag: None,
            max_tcp_conns: None,
            expiration_rfc3339: None,
            data_quota_bytes: Some(10_000),
            max_unique_ips: None,
            current_connections: Some(1),
            active_unique_ips: Some(1),
            active_unique_ips_list: Vec::new(),
            recent_unique_ips: Some(1),
            recent_unique_ips_list: Vec::new(),
            total_octets: Some(100),
            links: Vec::new(),
        };
        let quota_usage = HashMap::from([("tg_7".to_string(), 4_200)]);

        apply_quota_usage_to_user_info(&mut info, "tg_7", None);
        assert_eq!(info.total_octets, Some(100));

        apply_quota_usage_to_user_info(&mut info, "tg_7", Some(&quota_usage));
        assert_eq!(info.total_octets, Some(4_200));
    }
}
