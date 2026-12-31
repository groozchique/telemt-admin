//! Рассылка произвольных сообщений и актуальных ссылок approved-пользователям.

use super::access::{UserLinkPayload, build_existing_user_link_payload, send_link_payload};
use crate::bot::handlers::shared::HandlerResult;
use crate::bot::handlers::state::{BotState, clear_wizard_state};
use crate::db::LinkBroadcastSummary;
use std::time::Duration;
use teloxide::RequestError;
use teloxide::payloads::SendMessageSetters;
use teloxide::prelude::{Bot, ChatId, Message, Requester};
use teloxide::types::ParseMode;
use teloxide::utils::render::RenderMessageTextHelper;

const SEND_PAUSE: Duration = Duration::from_millis(40);
const MAX_DELIVERY_ATTEMPTS: u32 = 3;
static LINK_BROADCAST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn broadcast_to_approved_users(
    bot: &Bot,
    msg: &Message,
    state: &BotState,
    admin_tg_user_id: i64,
    text: &str,
) -> HandlerResult {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        clear_wizard_state(state, admin_tg_user_id).await?;
        bot.send_message(
            msg.chat.id,
            state.config.bot_messages.broadcast_cancelled_or_default(),
        )
        .await?;
        return Ok(());
    }

    let ids = state.db.list_approved_tg_user_ids().await?;
    let donation_keyboard = state
        .config
        .bot_messages
        .donation_text()
        .map(|_| crate::bot::keyboards::broadcast_donation_keyboard());
    let mut ok: u64 = 0;
    let mut failed: u64 = 0;

    for tg_user_id in ids {
        let send_result = if let Some(html) = msg.html_text() {
            let trimmed_html = html.trim();
            let mut req = bot
                .send_message(ChatId(tg_user_id), trimmed_html)
                .parse_mode(ParseMode::Html);
            if let Some(keyboard) = donation_keyboard.clone() {
                req = req.reply_markup(keyboard);
            }
            req.await
        } else {
            let mut req = bot.send_message(ChatId(tg_user_id), trimmed);
            if let Some(keyboard) = donation_keyboard.clone() {
                req = req.reply_markup(keyboard);
            }
            req.await
        };

        match send_result {
            Ok(_) => ok += 1,
            Err(error) => {
                failed += 1;
                tracing::warn!(
                    target = tg_user_id,
                    error = %error,
                    "Не удалось доставить сообщение рассылки"
                );
            }
        }
        tokio::time::sleep(SEND_PAUSE).await;
    }

    clear_wizard_state(state, admin_tg_user_id).await?;

    bot.send_message(
        msg.chat.id,
        state
            .config
            .bot_messages
            .broadcast_summary_text(ok, failed, ok + failed),
    )
    .await?;
    Ok(())
}

pub fn spawn_link_broadcast(bot: Bot, state: BotState, job_id: i64) {
    tokio::spawn(async move {
        if let Err(error) = run_link_broadcast(&bot, &state, job_id).await {
            tracing::error!(job_id, error = %error, "Link broadcast stopped with error");
        }
    });
}

pub fn resume_link_broadcasts(bot: Bot, state: BotState) {
    tokio::spawn(async move {
        let jobs = match state.db.recover_link_broadcasts().await {
            Ok(jobs) => jobs,
            Err(error) => {
                tracing::error!(error = %error, "Failed to recover link broadcasts on startup");
                return;
            }
        };
        for job_id in jobs {
            spawn_link_broadcast(bot.clone(), state.clone(), job_id);
        }
    });
}

async fn run_link_broadcast(bot: &Bot, state: &BotState, job_id: i64) -> Result<(), anyhow::Error> {
    let _guard = LINK_BROADCAST_LOCK.lock().await;
    if !state.db.activate_link_broadcast(job_id).await? {
        return Ok(());
    }

    loop {
        let Some(recipient) = state.db.claim_next_link_broadcast_recipient(job_id).await? else {
            break;
        };

        let Some((telemt_user, secret)) = state.db.get_approved(recipient.tg_user_id).await? else {
            state
                .db
                .complete_link_broadcast_recipient(
                    recipient.id,
                    "skipped",
                    Some("access is no longer approved"),
                )
                .await?;
            continue;
        };

        let payload = match build_existing_user_link_payload(state, &telemt_user, &secret).await {
            Ok(payload) => payload,
            Err(error) => {
                tracing::warn!(
                    job_id,
                    tg_user_id = recipient.tg_user_id,
                    error = %error,
                    "Failed to build current link for broadcast"
                );
                state
                    .db
                    .complete_link_broadcast_recipient(
                        recipient.id,
                        "failed",
                        Some("could not build current link"),
                    )
                    .await?;
                continue;
            }
        };

        if !state.db.is_link_broadcast_running(job_id).await? {
            state
                .db
                .complete_link_broadcast_recipient(
                    recipient.id,
                    "skipped",
                    Some("stopped by administrator"),
                )
                .await?;
            break;
        }

        match deliver_link(bot, recipient.tg_user_id, &payload).await {
            Ok(()) => {
                state
                    .db
                    .complete_link_broadcast_recipient(recipient.id, "sent", None)
                    .await?;
            }
            Err(error) => {
                tracing::warn!(
                    job_id,
                    tg_user_id = recipient.tg_user_id,
                    error = %error,
                    "Failed to deliver link broadcast message"
                );
                state
                    .db
                    .complete_link_broadcast_recipient(recipient.id, "failed", Some(&error))
                    .await?;
            }
        }
        tokio::time::sleep(SEND_PAUSE).await;
    }

    if state.db.finish_link_broadcast_if_done(job_id).await?
        && let Some(summary) = state.db.link_broadcast_summary(job_id).await?
    {
        notify_link_broadcast_finished(bot, &summary).await;
    }
    Ok(())
}

async fn deliver_link(bot: &Bot, tg_user_id: i64, payload: &UserLinkPayload) -> Result<(), String> {
    let mut last_error = None;
    for attempt in 1..=MAX_DELIVERY_ATTEMPTS {
        match send_link_payload(bot, ChatId(tg_user_id), payload.clone()).await {
            Ok(_) => return Ok(()),
            Err(error) => {
                if is_permanent_delivery_error(&error) || attempt == MAX_DELIVERY_ATTEMPTS {
                    return Err(error.to_string());
                }
                let delay = retry_delay(&error, attempt);
                tracing::debug!(
                    tg_user_id,
                    attempt,
                    retry_in_secs = delay.as_secs(),
                    error = %error,
                    "Retrying link broadcast delivery"
                );
                last_error = Some(error.to_string());
                tokio::time::sleep(delay).await;
            }
        }
    }
    Err(last_error.unwrap_or_else(|| "delivery failed".to_string()))
}

fn is_permanent_delivery_error(error: &RequestError) -> bool {
    matches!(error, RequestError::Api(_))
}

fn retry_delay(error: &RequestError, attempt: u32) -> Duration {
    match error {
        RequestError::RetryAfter(seconds) => seconds.duration().max(Duration::from_secs(1)),
        _ => Duration::from_secs(1_u64 << attempt.min(5)),
    }
}

pub fn format_link_broadcast_summary(summary: &LinkBroadcastSummary) -> String {
    let status = match summary.status.as_str() {
        "pending" => "ожидает запуска",
        "running" => "выполняется",
        "completed" => "завершена",
        "stopped" => "остановлена",
        other => other,
    };
    format!(
        "Рассылка ссылок #{id}: {status}\n\nВсего: {total}\nОтправлено: {sent}\nОжидают: {pending}\nВ обработке: {processing}\nПропущено: {skipped}\nОшибки: {failed}",
        id = summary.id,
        total = summary.total,
        sent = summary.sent,
        pending = summary.pending,
        processing = summary.processing,
        skipped = summary.skipped,
        failed = summary.failed,
    )
}

async fn notify_link_broadcast_finished(bot: &Bot, summary: &LinkBroadcastSummary) {
    if let Err(error) = bot
        .send_message(
            ChatId(summary.created_by),
            format!("{}\n\nГотово.", format_link_broadcast_summary(summary)),
        )
        .await
    {
        tracing::warn!(
            job_id = summary.id,
            admin_id = summary.created_by,
            error = %error,
            "Failed to notify administrator about completed link broadcast"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{is_permanent_delivery_error, retry_delay};
    use std::sync::Arc;
    use std::time::Duration;
    use teloxide::types::Seconds;
    use teloxide::{ApiError, RequestError};

    #[test]
    fn permanent_delivery_errors_are_not_retried() {
        assert!(is_permanent_delivery_error(&RequestError::Api(
            ApiError::BotBlocked
        )));
        assert!(is_permanent_delivery_error(&RequestError::Api(
            ApiError::ChatNotFound
        )));
        assert!(!is_permanent_delivery_error(&RequestError::RetryAfter(
            Seconds::from_seconds(12)
        )));
        assert!(!is_permanent_delivery_error(&RequestError::Io(Arc::new(
            std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout"),
        ))));
    }

    #[test]
    fn retry_after_takes_priority_over_backoff() {
        assert_eq!(
            retry_delay(&RequestError::RetryAfter(Seconds::from_seconds(12)), 1),
            Duration::from_secs(12)
        );
        assert_eq!(
            retry_delay(&RequestError::RetryAfter(Seconds::from_seconds(0)), 1),
            Duration::from_secs(1)
        );
        assert_eq!(
            retry_delay(
                &RequestError::Io(Arc::new(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "reset",
                ))),
                2,
            ),
            Duration::from_secs(4)
        );
    }
}
