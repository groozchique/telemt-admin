//! Telegram Bot API 9.4 inline keyboard button color styling (`style`).
//!
//! `teloxide 0.17` does not expose the `style` field on `InlineKeyboardButton`,
//! so keyboards containing styled buttons are serialized to JSON, decorated with
//! `"style": "primary" | "success"`, and sent via `bot.client()` directly.
//! Unstyled keyboards stay on the standard `teloxide` request path.

use std::sync::Arc;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use teloxide::payloads::{EditMessageTextSetters, SendMessageSetters};
use teloxide::prelude::{Bot, ChatId, Message, Requester};
use teloxide::types::{
    InlineKeyboardButton, InlineKeyboardButtonKind, InlineKeyboardMarkup, LinkPreviewOptions,
    MessageId, ParseMode, Seconds,
};
use teloxide::{ApiError, RequestError};

use crate::bot::handlers::callback_data::CallbackAction;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ButtonStyle {
    Primary,
    Success,
}

impl ButtonStyle {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Success => "success",
        }
    }
}

pub(crate) fn button_style(button: &InlineKeyboardButton) -> Option<ButtonStyle> {
    match &button.kind {
        InlineKeyboardButtonKind::Url(_) => Some(ButtonStyle::Primary),
        InlineKeyboardButtonKind::CallbackData(data) => match CallbackAction::decode(data) {
            Some(CallbackAction::ShowUserLink) => Some(ButtonStyle::Primary),
            Some(CallbackAction::ShowDonation | CallbackAction::ShowDonationMessage) => {
                Some(ButtonStyle::Success)
            }
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn styled_reply_markup_json(markup: &InlineKeyboardMarkup) -> Option<serde_json::Value> {
    let mut value = serde_json::to_value(markup).ok()?;
    let rows_json = value.get_mut("inline_keyboard")?.as_array_mut()?;
    let mut any_styled = false;

    for (row, row_json) in markup.inline_keyboard.iter().zip(rows_json.iter_mut()) {
        let Some(cells_json) = row_json.as_array_mut() else {
            continue;
        };
        for (button, cell_json) in row.iter().zip(cells_json.iter_mut()) {
            if let Some(style) = button_style(button)
                && let Some(obj) = cell_json.as_object_mut()
            {
                obj.insert(
                    "style".to_string(),
                    serde_json::Value::String(style.as_str().to_string()),
                );
                any_styled = true;
            }
        }
    }

    any_styled.then_some(value)
}

#[derive(Deserialize)]
struct TelegramResponse<T> {
    ok: bool,
    result: Option<T>,
    description: Option<String>,
    parameters: Option<TelegramResponseParameters>,
}

#[derive(Deserialize)]
struct TelegramResponseParameters {
    retry_after: Option<u32>,
}

fn method_url(bot: &Bot, method: &str) -> Result<reqwest::Url, RequestError> {
    let mut url = bot.api_url();
    {
        let mut segments = url.path_segments_mut().map_err(|()| {
            RequestError::Api(ApiError::Unknown(
                "invalid Telegram Bot API base URL".to_string(),
            ))
        })?;
        segments.pop_if_empty();
        segments.push(&format!("bot{}", bot.token()));
        segments.push(method);
    }
    Ok(url)
}

fn parse_telegram_response<T: DeserializeOwned>(body: &str) -> Result<T, RequestError> {
    let parsed: TelegramResponse<T> =
        serde_json::from_str(body).map_err(|source| RequestError::InvalidJson {
            source: Arc::new(source),
            raw: body.to_string().into_boxed_str(),
        })?;

    if parsed.ok {
        return parsed.result.ok_or_else(|| {
            RequestError::Api(ApiError::Unknown(
                "Telegram API returned ok=true without result".to_string(),
            ))
        });
    }

    if let Some(secs) = parsed.parameters.and_then(|params| params.retry_after) {
        return Err(RequestError::RetryAfter(Seconds::from_seconds(secs)));
    }

    let description = parsed
        .description
        .unwrap_or_else(|| "unknown Telegram API error".to_string());
    if description
        .to_ascii_lowercase()
        .contains("message is not modified")
    {
        return Err(RequestError::Api(ApiError::MessageNotModified));
    }

    Err(RequestError::Api(ApiError::Unknown(description)))
}

async fn post_bot_json(
    bot: &Bot,
    method: &str,
    payload: &serde_json::Value,
) -> Result<Message, RequestError> {
    let url = method_url(bot, method)?;
    let response = bot
        .client()
        .post(url)
        .json(payload)
        .send()
        .await
        .map_err(|err| RequestError::Network(Arc::new(err)))?;

    let body = response
        .text()
        .await
        .map_err(|err| RequestError::Network(Arc::new(err)))?;

    parse_telegram_response(&body)
}

pub(crate) async fn send_message_styled(
    bot: &Bot,
    chat_id: ChatId,
    text: String,
    parse_mode: Option<ParseMode>,
    disable_link_preview: bool,
    reply_markup: Option<InlineKeyboardMarkup>,
) -> Result<Message, RequestError> {
    if let Some(markup_json) = reply_markup.as_ref().and_then(styled_reply_markup_json) {
        let mut payload = serde_json::json!({
            "chat_id": chat_id.0,
            "text": text,
            "reply_markup": markup_json,
        });
        if let Some(obj) = payload.as_object_mut() {
            if let Some(mode) = parse_mode
                && let Ok(mode_val) = serde_json::to_value(mode)
            {
                obj.insert("parse_mode".to_string(), mode_val);
            }
            if disable_link_preview {
                obj.insert(
                    "link_preview_options".to_string(),
                    serde_json::json!({ "is_disabled": true }),
                );
            }
        }
        return post_bot_json(bot, "sendMessage", &payload).await;
    }

    let mut request = bot.send_message(chat_id, text);
    if let Some(mode) = parse_mode {
        request = request.parse_mode(mode);
    }
    if disable_link_preview {
        request = request.link_preview_options(LinkPreviewOptions {
            is_disabled: true,
            url: None,
            prefer_small_media: false,
            prefer_large_media: false,
            show_above_text: false,
        });
    }
    if let Some(markup) = reply_markup {
        request = request.reply_markup(markup);
    }
    request.await
}

pub(crate) async fn edit_message_text_styled(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    text: String,
    reply_markup: InlineKeyboardMarkup,
) -> Result<Message, RequestError> {
    if let Some(markup_json) = styled_reply_markup_json(&reply_markup) {
        let payload = serde_json::json!({
            "chat_id": chat_id.0,
            "message_id": message_id.0,
            "text": text,
            "reply_markup": markup_json,
        });
        return post_bot_json(bot, "editMessageText", &payload).await;
    }

    bot.edit_message_text(chat_id, message_id, text)
        .reply_markup(reply_markup)
        .await
}

#[cfg(test)]
mod tests {
    use super::{parse_telegram_response, styled_reply_markup_json};
    use crate::bot::keyboards::{
        admin_home_keyboard, broadcast_donation_keyboard, guide_keyboard, user_home_keyboard,
        user_link_keyboard,
    };
    use teloxide::types::Seconds;
    use teloxide::{ApiError, RequestError};

    fn find_button<'a>(
        markup: &'a serde_json::Value,
        text_contains: &str,
    ) -> &'a serde_json::Value {
        markup["inline_keyboard"]
            .as_array()
            .expect("inline_keyboard array")
            .iter()
            .flat_map(|row| row.as_array().expect("row array").iter())
            .find(|btn| {
                btn["text"]
                    .as_str()
                    .is_some_and(|text| text.contains(text_contains))
            })
            .unwrap_or_else(|| panic!("button containing '{text_contains}' not found"))
    }

    #[test]
    fn styled_reply_markup_marks_link_and_donation_buttons() {
        let kb = user_link_keyboard(
            Some("https://web.example.com/proxy?secret=abc"),
            "tg://proxy?server=1.2.3.4&port=443&secret=abc",
            true,
        )
        .expect("non-empty keyboard");

        let json = styled_reply_markup_json(&kb).expect("styled keyboard JSON");

        assert_eq!(find_button(&json, "Подключить WEB")["style"], "primary");
        assert_eq!(find_button(&json, "Подключить MTProxy")["style"], "primary");
        assert_eq!(find_button(&json, "Поддержать")["style"], "success");
    }

    #[test]
    fn styled_reply_markup_marks_user_home_buttons() {
        let kb = user_home_keyboard(true, true);
        let json = styled_reply_markup_json(&kb).expect("styled keyboard JSON");

        assert_eq!(find_button(&json, "Получить ссылку")["style"], "primary");
        assert_eq!(find_button(&json, "Пожертвование")["style"], "success");
        assert!(find_button(&json, "Инструкция").get("style").is_none());
        assert!(find_button(&json, "Обратная связь").get("style").is_none());
        assert!(find_button(&json, "Обновить статус").get("style").is_none());
    }

    #[test]
    fn styled_reply_markup_marks_broadcast_donation_button() {
        let kb = broadcast_donation_keyboard();
        let json = styled_reply_markup_json(&kb).expect("styled keyboard JSON");

        assert_eq!(find_button(&json, "Поддержать проект")["style"], "success");
    }

    #[test]
    fn styled_reply_markup_returns_none_for_unstyled_keyboards() {
        assert!(styled_reply_markup_json(&guide_keyboard()).is_none());
        assert!(styled_reply_markup_json(&admin_home_keyboard()).is_none());
    }

    #[test]
    fn parse_telegram_response_maps_retry_after_and_message_not_modified() {
        let retry_body = r#"{"ok":false,"error_code":429,"description":"Too Many Requests: retry after 5","parameters":{"retry_after":5}}"#;
        let retry_err = parse_telegram_response::<serde_json::Value>(retry_body)
            .expect_err("expected retry_after error");
        assert!(matches!(
            retry_err,
            RequestError::RetryAfter(secs) if secs == Seconds::from_seconds(5)
        ));

        let not_modified_body = r#"{"ok":false,"error_code":400,"description":"Bad Request: message is not modified: specified new message content and reply markup are exactly the same"}"#;
        let not_modified_err = parse_telegram_response::<serde_json::Value>(not_modified_body)
            .expect_err("expected message not modified error");
        assert!(matches!(
            not_modified_err,
            RequestError::Api(ApiError::MessageNotModified)
        ));

        let blocked_body = r#"{"ok":false,"error_code":403,"description":"Forbidden: bot was blocked by the user"}"#;
        let blocked_err = parse_telegram_response::<serde_json::Value>(blocked_body)
            .expect_err("expected unknown API error");
        assert!(matches!(
            blocked_err,
            RequestError::Api(ApiError::Unknown(ref msg))
                if msg == "Forbidden: bot was blocked by the user"
        ));
    }
}
