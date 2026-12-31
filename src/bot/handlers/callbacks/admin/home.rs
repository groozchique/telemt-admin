use super::super::common::{ack_callback, admin_callback_target};
use super::AdminActionResult;
use crate::bot::handlers::actions::{format_link_broadcast_summary, spawn_link_broadcast};
use crate::bot::handlers::callback_data::CallbackAction;
use crate::bot::handlers::screens::{admin_show_stats, show_admin_home};
use crate::bot::handlers::state::{BotState, WizardState, clear_wizard_state, set_wizard_state};
use crate::db::CreateLinkBroadcastResult;
use chrono::Utc;
use teloxide::payloads::{EditMessageTextSetters, SendMessageSetters};
use teloxide::prelude::{Bot, CallbackQuery, Requester};
use teloxide::types::{ChatId, InlineKeyboardMarkup, MessageId};

const LINK_BROADCAST_CONFIRMATION_TTL_SECS: i64 = 5 * 60;

async fn edit_screen(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    text: String,
    reply_markup: InlineKeyboardMarkup,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match bot
        .edit_message_text(chat_id, message_id, text)
        .reply_markup(reply_markup)
        .await
    {
        Ok(_) | Err(teloxide::RequestError::Api(teloxide::ApiError::MessageNotModified)) => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

async fn show_link_broadcast_status(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    state: &BotState,
    job_id: i64,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match state.db.link_broadcast_summary(job_id).await? {
        Some(summary) => {
            let is_active = summary.is_active();
            edit_screen(
                bot,
                chat_id,
                message_id,
                format_link_broadcast_summary(&summary),
                crate::bot::keyboards::link_broadcast_status_keyboard(summary.id, is_active),
            )
            .await?;
        }
        None => {
            edit_screen(
                bot,
                chat_id,
                message_id,
                "Рассылка ссылок не найдена.".to_string(),
                crate::bot::keyboards::link_broadcast_status_keyboard(0, false),
            )
            .await?;
        }
    }
    Ok(())
}

pub async fn handle(
    bot: &Bot,
    q: &CallbackQuery,
    state: &BotState,
    action: CallbackAction,
) -> AdminActionResult {
    match action {
        CallbackAction::ShowAdminHome => {
            let Some((admin_id, chat_id, message_id)) =
                admin_callback_target(bot, q, state).await?
            else {
                return Ok(true);
            };
            clear_wizard_state(state, admin_id).await?;
            ack_callback(bot, q.id.clone(), None, false).await?;
            show_admin_home(bot, chat_id, Some(message_id), state).await?;
            Ok(true)
        }
        CallbackAction::ShowStats => {
            let Some((_, chat_id, message_id)) = admin_callback_target(bot, q, state).await? else {
                return Ok(true);
            };
            ack_callback(bot, q.id.clone(), None, false).await?;
            admin_show_stats(bot, chat_id, state, Some(message_id)).await?;
            Ok(true)
        }
        CallbackAction::PromptBroadcastApproved => {
            let Some((admin_id, chat_id, _)) = admin_callback_target(bot, q, state).await? else {
                return Ok(true);
            };
            set_wizard_state(state, admin_id, WizardState::AdminBroadcastAwaitingMessage).await?;
            ack_callback(
                bot,
                q.id.clone(),
                Some("Отправьте текст следующим сообщением"),
                false,
            )
            .await?;
            bot.send_message(
                chat_id,
                state
                    .config
                    .bot_messages
                    .broadcast_prompt_text("всем пользователям со статусом «доступ открыт»"),
            )
            .reply_markup(crate::bot::keyboards::cancel_keyboard(
                CallbackAction::ShowAdminHome,
            ))
            .await?;
            Ok(true)
        }
        CallbackAction::PromptLinkBroadcast => {
            let Some((_, chat_id, message_id)) = admin_callback_target(bot, q, state).await? else {
                return Ok(true);
            };
            if let Some(summary) = state.db.active_link_broadcast().await? {
                ack_callback(bot, q.id.clone(), Some("Рассылка уже выполняется"), false).await?;
                edit_screen(
                    bot,
                    chat_id,
                    message_id,
                    format_link_broadcast_summary(&summary),
                    crate::bot::keyboards::link_broadcast_status_keyboard(
                        summary.id,
                        summary.is_active(),
                    ),
                )
                .await?;
                return Ok(true);
            }
            let recipient_count = state.db.approved_user_count().await?;
            ack_callback(bot, q.id.clone(), None, false).await?;
            if recipient_count == 0 {
                edit_screen(
                    bot,
                    chat_id,
                    message_id,
                    "Нет одобренных пользователей для рассылки ссылок.".to_string(),
                    crate::bot::keyboards::link_broadcast_status_keyboard(0, false),
                )
                .await?;
                return Ok(true);
            }
            let expires_at = Utc::now().timestamp() + LINK_BROADCAST_CONFIRMATION_TTL_SECS;
            edit_screen(
                bot,
                chat_id,
                message_id,
                format!(
                    "Отправить актуальную ссылку {recipient_count} пользователям?\n\n\
                     Каждый получит то же сообщение, что при нажатии «Получить ссылку». \
                     Ссылки создаются из текущих данных в момент отправки.\n\n\
                     Подтверждение действительно 5 минут."
                ),
                crate::bot::keyboards::confirm_link_broadcast_keyboard(expires_at),
            )
            .await?;
            Ok(true)
        }
        CallbackAction::StartLinkBroadcast { expires_at } => {
            let Some((admin_id, chat_id, message_id)) =
                admin_callback_target(bot, q, state).await?
            else {
                return Ok(true);
            };
            if Utc::now().timestamp() > expires_at {
                ack_callback(bot, q.id.clone(), Some("Подтверждение истекло"), true).await?;
                edit_screen(
                    bot,
                    chat_id,
                    message_id,
                    "Подтверждение истекло. Откройте «Новые ссылки» и подтвердите рассылку заново."
                        .to_string(),
                    crate::bot::keyboards::link_broadcast_status_keyboard(0, false),
                )
                .await?;
                return Ok(true);
            }
            match state.db.create_link_broadcast(admin_id).await? {
                CreateLinkBroadcastResult::Created {
                    job_id,
                    recipient_count,
                } => {
                    ack_callback(bot, q.id.clone(), Some("Рассылка запущена"), false).await?;
                    edit_screen(
                        bot,
                        chat_id,
                        message_id,
                        format!(
                            "Рассылка ссылок #{job_id} запущена. Получателей в снимке: {recipient_count}."
                        ),
                        crate::bot::keyboards::link_broadcast_status_keyboard(job_id, true),
                    )
                    .await?;
                    spawn_link_broadcast(bot.clone(), state.clone(), job_id);
                }
                CreateLinkBroadcastResult::AlreadyActive { job_id } => {
                    ack_callback(bot, q.id.clone(), Some("Рассылка уже выполняется"), false)
                        .await?;
                    show_link_broadcast_status(bot, chat_id, message_id, state, job_id).await?;
                }
            }
            Ok(true)
        }
        CallbackAction::ShowLinkBroadcastStatus { job_id } => {
            let Some((_, chat_id, message_id)) = admin_callback_target(bot, q, state).await? else {
                return Ok(true);
            };
            ack_callback(bot, q.id.clone(), None, false).await?;
            show_link_broadcast_status(bot, chat_id, message_id, state, job_id).await?;
            Ok(true)
        }
        CallbackAction::ConfirmStopLinkBroadcast { job_id } => {
            let Some((_, chat_id, message_id)) = admin_callback_target(bot, q, state).await? else {
                return Ok(true);
            };
            ack_callback(bot, q.id.clone(), None, false).await?;
            edit_screen(
                bot,
                chat_id,
                message_id,
                format!(
                    "Остановить рассылку ссылок #{job_id}? Уже отправленные сообщения отозвать нельзя."
                ),
                crate::bot::keyboards::confirm_stop_link_broadcast_keyboard(job_id),
            )
            .await?;
            Ok(true)
        }
        CallbackAction::StopLinkBroadcast { job_id } => {
            let Some((_, chat_id, message_id)) = admin_callback_target(bot, q, state).await? else {
                return Ok(true);
            };
            let stopped = state.db.stop_link_broadcast(job_id).await?;
            ack_callback(
                bot,
                q.id.clone(),
                Some(if stopped {
                    "Рассылка остановлена"
                } else {
                    "Рассылка уже завершена"
                }),
                false,
            )
            .await?;
            show_link_broadcast_status(bot, chat_id, message_id, state, job_id).await?;
            Ok(true)
        }
        CallbackAction::PromptImportUser => {
            let Some((admin_id, chat_id, _)) = admin_callback_target(bot, q, state).await? else {
                return Ok(true);
            };
            set_wizard_state(state, admin_id, WizardState::AdminImportAwaitingTgId).await?;
            ack_callback(bot, q.id.clone(), Some("Жду Telegram user id"), false).await?;
            bot.send_message(
                chat_id,
                "Импорт пользователя из telemt по известному Telegram user id.\n\n\
                 Отправьте числовой id (например 123456789). Пользователь должен существовать в telemt как `tg_<id>`.\n\n\
                 Требуется `telemt_api.enabled = true`.",
            )
            .await?;
            Ok(true)
        }
        _ => Ok(false),
    }
}
