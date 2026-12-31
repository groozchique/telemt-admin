use super::users::try_auto_import_remote_user_by_tg_id;
use crate::bot::handlers::shared::HandlerResult;
use crate::bot::handlers::state::{BotState, clear_wizard_state, telemt_username};
use crate::db::{
    ConsumedInviteToken, Db, RegisterResult, RegistrationRequest, TokenConsumeError, TokenMode,
};
use crate::link::generate_user_secret;
use crate::telemt_backend::{DeleteUserResult, ProvisionedUser, TelemtBackendMode};
use teloxide::payloads::SendMessageSetters;
use teloxide::prelude::{Bot, ChatId, Message, Requester};

const SYNC_ERROR_USER_NOT_FOUND_IN_BACKEND: &str = "user_not_found_in_backend";
const SYNC_ERROR_DEGRADED_LEGACY_FALLBACK: &str = "degraded_legacy_fallback";

#[derive(Debug, Clone)]
struct SyncStateUpdate {
    backend_mode: String,
    last_seen_revision: Option<String>,
    last_sync_error: Option<&'static str>,
}

impl SyncStateUpdate {
    fn new(
        backend_mode: TelemtBackendMode,
        last_seen_revision: Option<String>,
        last_sync_error: Option<&'static str>,
    ) -> Self {
        Self {
            backend_mode: backend_mode.as_str().to_string(),
            last_seen_revision,
            last_sync_error,
        }
    }

    async fn persist(&self, db: &Db, tg_user_id: i64) -> Result<(), anyhow::Error> {
        db.mark_sync_state(
            tg_user_id,
            &self.backend_mode,
            self.last_seen_revision.as_deref(),
            self.last_sync_error,
        )
        .await
    }
}

fn sync_state_for_provision(
    configured_mode: TelemtBackendMode,
    provisioned: &ProvisionedUser,
) -> SyncStateUpdate {
    let last_sync_error = if configured_mode == TelemtBackendMode::ControlApi
        && provisioned.mode == TelemtBackendMode::LegacyFile
    {
        Some(SYNC_ERROR_DEGRADED_LEGACY_FALLBACK)
    } else {
        None
    };

    SyncStateUpdate::new(
        provisioned.mode,
        provisioned.revision.clone(),
        last_sync_error,
    )
}

fn sync_state_for_delete(
    configured_mode: TelemtBackendMode,
    delete_result: &DeleteUserResult,
) -> SyncStateUpdate {
    let last_sync_error = if !delete_result.removed {
        Some(SYNC_ERROR_USER_NOT_FOUND_IN_BACKEND)
    } else if configured_mode == TelemtBackendMode::ControlApi
        && delete_result.mode == TelemtBackendMode::LegacyFile
    {
        Some(SYNC_ERROR_DEGRADED_LEGACY_FALLBACK)
    } else {
        None
    };

    SyncStateUpdate::new(
        delete_result.mode,
        delete_result.revision.clone(),
        last_sync_error,
    )
}

async fn notify_auto_approve(
    bot: &Bot,
    state: &BotState,
    tg_user_id: i64,
    tg_username: Option<&str>,
    tg_display_name: Option<&str>,
    token: &ConsumedInviteToken,
) {
    let text = state.config.bot_messages.admin_notify_auto_approve_text(
        tg_user_id,
        tg_username,
        tg_display_name,
        token,
    );

    for admin_id in &state.config.admin_ids {
        if let Err(error) = bot.send_message(ChatId(*admin_id), text.clone()).await {
            tracing::warn!(
                admin_id = *admin_id,
                error = %error,
                "Не удалось отправить аудит автоподключения"
            );
        }
    }
}

async fn notify_admins(bot: &Bot, state: &BotState, req: &RegistrationRequest) -> HandlerResult {
    if !state.config.notifications.notify_on_new_request {
        tracing::debug!(
            request_id = req.id,
            "Уведомления о новых заявках отключены конфигом"
        );
        return Ok(());
    }
    let text = state.config.bot_messages.admin_notify_new_request_text(req);

    let kb = crate::bot::keyboards::approve_reject_buttons(req.id);
    for admin_id in &state.config.admin_ids {
        if let Err(error) = bot
            .send_message(ChatId(*admin_id), text.clone())
            .reply_markup(kb.clone())
            .await
        {
            tracing::warn!(
                admin_id = *admin_id,
                error = %error,
                "Не удалось отправить уведомление админу"
            );
        }
    }
    Ok(())
}

async fn send_invite_token_error_message(
    bot: &Bot,
    chat_id: ChatId,
    state: &BotState,
    error: TokenConsumeError,
) -> HandlerResult {
    match error {
        TokenConsumeError::NotFound => {
            bot.send_message(
                chat_id,
                state.config.bot_messages.token_error_not_found_or_default(),
            )
            .await?;
        }
        TokenConsumeError::Revoked => {
            bot.send_message(
                chat_id,
                state.config.bot_messages.token_error_revoked_or_default(),
            )
            .await?;
        }
        TokenConsumeError::Expired => {
            bot.send_message(
                chat_id,
                state.config.bot_messages.token_error_expired_or_default(),
            )
            .await?;
        }
        TokenConsumeError::UsageLimitReached => {
            bot.send_message(
                chat_id,
                state
                    .config
                    .bot_messages
                    .token_error_usage_limit_or_default(),
            )
            .await?;
        }
        TokenConsumeError::Internal(error) => return Err(error.into()),
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub(crate) struct UserLinkPayload {
    pub text: String,
    pub parse_mode: Option<teloxide::types::ParseMode>,
    pub keyboard: Option<teloxide::types::InlineKeyboardMarkup>,
}

pub(crate) fn build_user_link_payload(
    config: &crate::config::Config,
    native_link: &str,
    approved: bool,
    status_lines: Option<&str>,
) -> UserLinkPayload {
    let mut text = if approved {
        config.access_approved_message(native_link)
    } else {
        config.user_link_message(native_link)
    };
    let parse_mode =
        crate::config::text_uses_html(&text).then_some(teloxide::types::ParseMode::Html);
    if let Some(status) = status_lines {
        if parse_mode.is_some() {
            text = format!("{text}\n\n{}", crate::config::escape_html(status));
        } else {
            text = format!("{text}\n\n{status}");
        }
    }
    let keyboard = crate::bot::keyboards::user_link_keyboard(
        config.web_proxy_link(native_link).as_deref(),
        native_link,
        config.bot_messages.donation_text().is_some(),
    );
    UserLinkPayload {
        text,
        parse_mode,
        keyboard,
    }
}

pub(crate) async fn send_link_payload(
    bot: &Bot,
    chat_id: ChatId,
    payload: UserLinkPayload,
) -> Result<teloxide::types::Message, teloxide::RequestError> {
    crate::bot::styled_markup::send_message_styled(
        bot,
        chat_id,
        payload.text,
        payload.parse_mode,
        true,
        payload.keyboard,
    )
    .await
}

pub(crate) async fn build_existing_user_link_payload(
    state: &BotState,
    telemt_user: &str,
    secret: &str,
) -> Result<UserLinkPayload, anyhow::Error> {
    let secret_opt = (!secret.is_empty()).then_some(secret);
    // Ссылка и срок с трафиком — независимые запросы к telemt.
    let (link, status) = tokio::join!(
        state
            .telemt_backend
            .build_user_link(telemt_user, secret_opt),
        access_status_lines(state, telemt_user, secret_opt),
    );
    Ok(build_user_link_payload(
        &state.config,
        &link?,
        false,
        status.as_deref(),
    ))
}

async fn send_existing_user_link_message(
    bot: &Bot,
    chat_id: ChatId,
    state: &BotState,
    telemt_user: &str,
    secret: &str,
) -> HandlerResult {
    let payload = build_existing_user_link_payload(state, telemt_user, secret).await?;
    send_link_payload(bot, chat_id, payload).await?;
    Ok(())
}

/// Срок и трафик пользователя для сообщения со ссылкой; без данных из telemt — `None`.
async fn access_status_lines(
    state: &BotState,
    telemt_user: &str,
    secret: Option<&str>,
) -> Option<String> {
    match state
        .telemt_backend
        .get_user_info(telemt_user, secret)
        .await
    {
        Ok(info) => info.and_then(|info| {
            crate::user_notifications::AccessLimits::from_user_info(&info)
                .status_lines(chrono::Utc::now())
        }),
        Err(error) => {
            tracing::debug!(
                telemt_user = %telemt_user,
                error = %error,
                "Failed to fetch expiry and traffic for the link message"
            );
            None
        }
    }
}

/// Сериализует одобрения: бот и Mini App работают в одном процессе, и без блокировки
/// два одновременных одобрения одной заявки вызвали бы provision в telemt дважды
/// с разными секретами (в БД и у пользователя остался бы секрет первого вызова).
static APPROVAL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn approve_request_and_build_link(
    state: &BotState,
    request_id: i64,
) -> Result<Option<(RegistrationRequest, String)>, anyhow::Error> {
    let _approval = APPROVAL_LOCK.lock().await;
    let request = match state.db.get_pending_by_id(request_id).await? {
        Some(request) => request,
        None => return Ok(None),
    };

    let telemt_user = telemt_username(request.tg_user_id);
    let user_secret = generate_user_secret();
    let provisioned = state
        .telemt_backend
        .provision_user(&telemt_user, &user_secret)
        .await?;
    if state
        .db
        .approve(request_id, &telemt_user, &provisioned.secret)
        .await?
        .is_none()
    {
        return Ok(None);
    }
    sync_state_for_provision(state.telemt_backend.mode(), &provisioned)
        .persist(&state.db, request.tg_user_id)
        .await?;
    let proxy_link = if let Some(link) = provisioned.link {
        link
    } else {
        state
            .telemt_backend
            .build_user_link(&telemt_user, Some(&provisioned.secret))
            .await?
    };
    Ok(Some((request, proxy_link)))
}

pub async fn approve_user_direct_and_build_link(
    state: &BotState,
    tg_user_id: i64,
    tg_username: Option<&str>,
    tg_display_name: Option<&str>,
    invite_token_id: Option<i64>,
) -> Result<String, anyhow::Error> {
    let _approval = APPROVAL_LOCK.lock().await;
    let telemt_user = telemt_username(tg_user_id);
    let secret = generate_user_secret();
    let provisioned = state
        .telemt_backend
        .provision_user(&telemt_user, &secret)
        .await?;
    state
        .db
        .set_approved(
            tg_user_id,
            tg_username,
            tg_display_name,
            &telemt_user,
            &provisioned.secret,
            invite_token_id,
        )
        .await?;
    sync_state_for_provision(state.telemt_backend.mode(), &provisioned)
        .persist(&state.db, tg_user_id)
        .await?;
    if let Some(link) = provisioned.link {
        Ok(link)
    } else {
        state
            .telemt_backend
            .build_user_link(&telemt_user, Some(&provisioned.secret))
            .await
    }
}

pub async fn process_invite_token(
    bot: &Bot,
    msg: &Message,
    state: &BotState,
    tg_user_id: i64,
    tg_username: Option<&str>,
    tg_display_name: Option<&str>,
    token: &str,
) -> HandlerResult {
    if let Some((telemt_user, secret)) = state.db.get_approved(tg_user_id).await? {
        match state.db.peek_invite_token_for_existing_user(token).await {
            Ok(_) => {}
            Err(TokenConsumeError::UsageLimitReached) => {
                return Err(anyhow::anyhow!(
                    "peek_invite_token_for_existing_user не должен возвращать UsageLimitReached"
                )
                .into());
            }
            Err(error) => {
                send_invite_token_error_message(bot, msg.chat.id, state, error).await?;
                return Ok(());
            }
        }
        send_existing_user_link_message(bot, msg.chat.id, state, &telemt_user, &secret).await?;
        clear_wizard_state(state, tg_user_id).await?;
        tracing::info!(
            tg_user_id = tg_user_id,
            token = %token,
            "Повторный переход по invite для уже одобренного пользователя (usage не увеличивается)"
        );
        return Ok(());
    }

    if state.db.get_request_by_tg_user(tg_user_id).await?.is_none() {
        match state.db.peek_invite_token_for_existing_user(token).await {
            Ok(existing_token) => {
                if try_auto_import_remote_user_by_tg_id(
                    state,
                    tg_user_id,
                    tg_username,
                    tg_display_name,
                    Some(existing_token.id),
                )
                .await?
                {
                    let (telemt_user, secret) =
                        state.db.get_approved(tg_user_id).await?.ok_or_else(|| {
                            anyhow::anyhow!(
                                "Пользователь импортирован, но запись approved не найдена"
                            )
                        })?;
                    send_existing_user_link_message(bot, msg.chat.id, state, &telemt_user, &secret)
                        .await?;
                    clear_wizard_state(state, tg_user_id).await?;
                    tracing::info!(
                        tg_user_id = tg_user_id,
                        token = %token,
                        token_id = existing_token.id,
                        "Автоподхватили существующего пользователя из telemt по invite без увеличения usage"
                    );
                    return Ok(());
                }
            }
            Err(TokenConsumeError::UsageLimitReached) => {}
            Err(error) => {
                send_invite_token_error_message(bot, msg.chat.id, state, error).await?;
                return Ok(());
            }
        }
    }

    let consumed = match state.db.consume_invite_token(token).await {
        Ok(token_payload) => token_payload,
        Err(error) => {
            send_invite_token_error_message(bot, msg.chat.id, state, error).await?;
            return Ok(());
        }
    };

    tracing::info!(
        tg_user_id = tg_user_id,
        token = %consumed.token,
        token_id = consumed.id,
        mode = ?consumed.mode,
        usage_count = consumed.usage_count,
        max_usage = ?consumed.max_usage,
        expires_at = consumed.expires_at,
        "Токен успешно применён"
    );

    match consumed.mode {
        TokenMode::Manual => {
            let result = state
                .db
                .register_or_get(tg_user_id, tg_username, tg_display_name, Some(consumed.id))
                .await?;
            match result {
                RegisterResult::Approved(secret) => {
                    let sec = (!secret.is_empty()).then_some(secret.as_str());
                    let link = state
                        .telemt_backend
                        .build_user_link(&telemt_username(tg_user_id), sec)
                        .await?;
                    let payload = build_user_link_payload(&state.config, &link, false, None);
                    send_link_payload(bot, msg.chat.id, payload).await?;
                    clear_wizard_state(state, tg_user_id).await?;
                }
                RegisterResult::Rejected => {
                    bot.send_message(
                        msg.chat.id,
                        state.config.bot_messages.request_rejected_or_default(),
                    )
                    .await?;
                    clear_wizard_state(state, tg_user_id).await?;
                }
                RegisterResult::AlreadyPending => {
                    bot.send_message(
                        msg.chat.id,
                        state.config.bot_messages.request_pending_or_default(),
                    )
                    .await?;
                    clear_wizard_state(state, tg_user_id).await?;
                }
                RegisterResult::NewPending(ref req) => {
                    bot.send_message(
                        msg.chat.id,
                        state.config.bot_messages.request_submitted_or_default(),
                    )
                    .await?;
                    notify_admins(bot, state, req).await?;
                    clear_wizard_state(state, tg_user_id).await?;
                }
            }
        }
        TokenMode::AutoApprove => {
            let link = approve_user_direct_and_build_link(
                state,
                tg_user_id,
                tg_username,
                tg_display_name,
                Some(consumed.id),
            )
            .await?;
            let payload = build_user_link_payload(&state.config, &link, true, None);
            send_link_payload(bot, msg.chat.id, payload).await?;
            notify_auto_approve(
                bot,
                state,
                tg_user_id,
                tg_username,
                tg_display_name,
                &consumed,
            )
            .await;
            clear_wizard_state(state, tg_user_id).await?;
        }
    }

    Ok(())
}

pub async fn send_user_link(
    bot: &Bot,
    chat_id: ChatId,
    tg_user_id: i64,
    tg_username: Option<&str>,
    tg_display_name: Option<&str>,
    state: &BotState,
) -> HandlerResult {
    let maybe = state.db.get_approved(tg_user_id).await?;
    match maybe {
        Some((telemt_user, secret)) => {
            send_existing_user_link_message(bot, chat_id, state, &telemt_user, &secret).await?;
        }
        None => {
            if state.config.is_admin(tg_user_id) {
                tracing::info!(
                    tg_user_id = tg_user_id,
                    "Администратор запросил ссылку без существующей учётной записи, создаём доступ автоматически"
                );
                let link = approve_user_direct_and_build_link(
                    state,
                    tg_user_id,
                    tg_username,
                    tg_display_name,
                    None,
                )
                .await?;
                let payload = build_user_link_payload(&state.config, &link, false, None);
                send_link_payload(bot, chat_id, payload).await?;
            } else if try_auto_import_remote_user_by_tg_id(
                state,
                tg_user_id,
                tg_username,
                tg_display_name,
                None,
            )
            .await?
            {
                let (telemt_user, secret) =
                    state.db.get_approved(tg_user_id).await?.ok_or_else(|| {
                        anyhow::anyhow!(
                            "Пользователь импортирован, но ссылка не может быть построена"
                        )
                    })?;
                send_existing_user_link_message(bot, chat_id, state, &telemt_user, &secret).await?;
            } else {
                bot.send_message(
                    chat_id,
                    state.config.bot_messages.no_access_link_or_default(),
                )
                .await?;
            }
        }
    }
    Ok(())
}

/// Удаляет доступ пользователя и сообщает ему об этом.
pub async fn perform_hard_ban(
    bot: &Bot,
    state: &BotState,
    tg_user_id: i64,
) -> Result<String, anyhow::Error> {
    let telemt_user = telemt_username(tg_user_id);
    state.db.set_user_group_membership(tg_user_id, None).await?;
    let delete_result = state.telemt_backend.delete_user(&telemt_user).await?;
    let removed_from_db = state.db.deactivate_user(tg_user_id).await?;
    sync_state_for_delete(state.telemt_backend.mode(), &delete_result)
        .persist(&state.db, tg_user_id)
        .await?;

    if delete_result.removed || removed_from_db {
        notify_user_access_revoked(bot, state, tg_user_id).await;
        Ok(format!("Пользователь {} удалён", telemt_user))
    } else {
        Ok(format!("Пользователь {} не найден", telemt_user))
    }
}

/// Ошибка доставки (например, пользователь заблокировал бота) не отменяет удаление.
async fn notify_user_access_revoked(bot: &Bot, state: &BotState, tg_user_id: i64) {
    let text = state.config.bot_messages.access_revoked_or_default();
    if let Err(error) = bot.send_message(ChatId(tg_user_id), text).await {
        tracing::warn!(
            tg_user_id,
            error = %error,
            "Failed to notify user about revoked access"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::build_user_link_payload;
    use crate::config::{
        BotMessages, Config, NotificationsConfig, SecurityConfig, TelemtApiConfig,
        UserNotificationsConfig, WebAppConfig, WebProxyConfig,
    };
    use std::path::PathBuf;
    use teloxide::types::ParseMode;

    const PROXY_LINK: &str = "tg://proxy?server=proxy.example.com&port=443&secret=ee0123456789abcdef0123456789abcdef6578616d706c652e636f6d";

    fn sample_config() -> Config {
        Config {
            bot_token: Some("token".to_string()),
            bot_username: Some("TelemtAdmin".to_string()),
            admin_ids: vec![1],
            telemt_config_path: PathBuf::from("/tmp/telemt.toml"),
            db_path: PathBuf::from("/tmp/state.db"),
            service_name: "telemt.service".to_string(),
            users_page_size: 10,
            security: SecurityConfig::default(),
            telemt_api: TelemtApiConfig::default(),
            notifications: NotificationsConfig::default(),
            bot_messages: BotMessages::default(),
            runtime: None,
            web_proxy: WebProxyConfig::default(),
            webapp: WebAppConfig::default(),
            user_notifications: UserNotificationsConfig::default(),
        }
    }

    #[test]
    fn build_user_link_payload_sets_html_parse_mode_and_escapes_status() {
        let mut config = sample_config();
        config.web_proxy.host = Some("lk.example.com".to_string());

        let payload = build_user_link_payload(
            &config,
            PROXY_LINK,
            false,
            Some("Трафик: <10 ГБ> & срок > 0"),
        );

        assert_eq!(payload.parse_mode, Some(ParseMode::Html));
        assert!(
            payload
                .text
                .contains("Рекомендуемый вариант: <a href=\"https://t.me/webproxy?")
        );
        assert!(
            payload
                .text
                .contains("Запасной вариант: <a href=\"https://t.me/proxy?")
        );
        assert!(
            payload
                .text
                .ends_with("\n\nТрафик: &lt;10 ГБ&gt; &amp; срок &gt; 0")
        );
    }

    #[test]
    fn build_user_link_payload_keeps_plain_text_for_plain_custom_template() {
        let mut config = sample_config();
        config.bot_messages.user_link_template = Some("Ссылка: {link}".to_string());

        let payload = build_user_link_payload(&config, PROXY_LINK, false, Some("A & B"));

        assert_eq!(payload.parse_mode, None);
        assert_eq!(payload.text, format!("Ссылка: {PROXY_LINK}\n\nA & B"));
    }
}
