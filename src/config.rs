//! Конфигурация telemt-admin бота.

use serde::Deserialize;
use std::path::PathBuf;

use crate::runtime::RuntimeMode;

/// Лениво инициализированный Handlebars registry для рендеринга шаблонов.
fn handlebars_registry() -> handlebars::Handlebars<'static> {
    let mut hb = handlebars::Handlebars::new();
    hb.register_escape_fn(handlebars::no_escape);
    hb
}

pub(crate) fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn text_uses_html(text: &str) -> bool {
    const TAGS: &[&str] = &[
        "<a ",
        "<b>",
        "<i>",
        "<code>",
        "<code ",
        "<pre>",
        "<pre ",
        "<u>",
        "<s>",
        "<blockquote",
        "<tg-spoiler>",
        "<tg-emoji ",
    ];
    TAGS.iter().any(|tag| text.contains(tag))
}

const DEFAULT_WEB_LINK_TEMPLATE: &str =
    "Рекомендуемый вариант: <a href=\"{web_link}\">WEB-proxy</a>";
const DEFAULT_USER_LINK_TEMPLATE: &str = "Запасной вариант: <a href=\"{link}\">MTProxy</a>";
const DEFAULT_USER_LINK_STANDALONE_TEMPLATE: &str =
    "Ваша ссылка на прокси: <a href=\"{link}\">MTProxy</a>";
const DEFAULT_ACCESS_APPROVED_TEMPLATE: &str = "Запасной вариант: <a href=\"{link}\">MTProxy</a>";
const DEFAULT_ACCESS_APPROVED_STANDALONE_TEMPLATE: &str =
    "Доступ одобрен! Ваша ссылка для подключения: <a href=\"{link}\">MTProxy</a>";

/// Путь к конфигу по умолчанию.
pub const DEFAULT_CONFIG_PATH: &str = "/etc/telemt-admin.toml";

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    /// Токен Telegram бота (или через TELOXIDE_TOKEN)
    pub bot_token: Option<String>,
    /// Username бота без ведущего @ (для ссылок `t.me/...` и deep link), если `getMe` недоступен
    #[serde(default)]
    pub bot_username: Option<String>,
    /// Список Telegram user_id администраторов
    pub admin_ids: Vec<i64>,
    /// Путь к конфигу telemt (по умолчанию /etc/telemt.toml)
    #[serde(default = "default_telemt_config_path")]
    pub telemt_config_path: PathBuf,
    /// Путь к SQLite БД (по умолчанию /var/lib/telemt-admin/state.db)
    #[serde(default = "default_db_path")]
    pub db_path: PathBuf,
    /// Имя systemd-сервиса telemt
    #[serde(default = "default_service_name")]
    pub service_name: String,
    /// Размер страницы в списке активных пользователей
    #[serde(default = "default_users_page_size")]
    pub users_page_size: i64,
    /// Политики безопасности invite-токенов
    #[serde(default)]
    pub security: SecurityConfig,
    /// Настройки control API telemt
    #[serde(default)]
    pub telemt_api: TelemtApiConfig,
    /// Настройки уведомлений и фонового мониторинга
    #[serde(default)]
    pub notifications: NotificationsConfig,
    /// Переопределяемые тексты бота (см. дефолты в коде)
    #[serde(default)]
    pub bot_messages: BotMessages,
    /// Режим управления процессом telemt на хосте (systemd / внешний supervisor / без unit)
    #[serde(default)]
    pub runtime: Option<RuntimeSection>,
    /// WEB-прокси telemt (`tg://webproxy`): при заданном `host` бот добавляет WEB-ссылку к обычной
    #[serde(default)]
    pub web_proxy: WebProxyConfig,
    /// Встроенное веб-приложение (Telegram Mini App)
    #[serde(default)]
    pub webapp: WebAppConfig,
    /// Уведомления пользователям о сроке доступа и квоте трафика
    #[serde(default)]
    pub user_notifications: UserNotificationsConfig,
}

/// Фоновая проверка сроков и квот пользователей в telemt.
#[derive(Debug, Clone, Deserialize)]
pub struct UserNotificationsConfig {
    #[serde(default = "default_user_notifications_enabled")]
    pub enabled: bool,
    /// Интервал проверки, секунды
    #[serde(default = "default_user_notifications_interval_secs")]
    pub check_interval_secs: u64,
    /// За сколько дней до окончания срока предупреждать
    #[serde(default = "default_expiry_warn_days")]
    pub expiry_warn_days: Vec<u32>,
    /// При каком проценте израсходованной квоты предупреждать; пусто — не предупреждать
    #[serde(default = "default_quota_warn_percent")]
    pub quota_warn_percent: Vec<u8>,
}

impl Default for UserNotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: default_user_notifications_enabled(),
            check_interval_secs: default_user_notifications_interval_secs(),
            expiry_warn_days: default_expiry_warn_days(),
            quota_warn_percent: default_quota_warn_percent(),
        }
    }
}

/// Выключено по умолчанию: после обновления бот не должен сам начать писать пользователям.
fn default_user_notifications_enabled() -> bool {
    false
}

fn default_user_notifications_interval_secs() -> u64 {
    3_600
}

fn default_expiry_warn_days() -> Vec<u32> {
    vec![3, 1]
}

fn default_quota_warn_percent() -> Vec<u8> {
    vec![90]
}

/// Минимальный интервал проверки: чаще опрашивать `/v1/stats/users` незачем.
const USER_NOTIFICATIONS_MIN_INTERVAL_SECS: u64 = 60;
const EXPIRY_WARN_DAYS_RANGE: std::ops::RangeInclusive<u32> = 1..=365;
const QUOTA_WARN_PERCENT_RANGE: std::ops::RangeInclusive<u8> = 1..=100;

impl UserNotificationsConfig {
    fn validate(&self) -> Result<(), anyhow::Error> {
        if self.check_interval_secs < USER_NOTIFICATIONS_MIN_INTERVAL_SECS {
            return Err(anyhow::anyhow!(
                "user_notifications.check_interval_secs должен быть не меньше {USER_NOTIFICATIONS_MIN_INTERVAL_SECS} секунд"
            ));
        }
        if let Some(days) = self
            .expiry_warn_days
            .iter()
            .find(|d| !EXPIRY_WARN_DAYS_RANGE.contains(d))
        {
            return Err(anyhow::anyhow!(
                "user_notifications.expiry_warn_days: {days} вне диапазона {}..{}",
                EXPIRY_WARN_DAYS_RANGE.start(),
                EXPIRY_WARN_DAYS_RANGE.end()
            ));
        }
        if let Some(percent) = self
            .quota_warn_percent
            .iter()
            .find(|p| !QUOTA_WARN_PERCENT_RANGE.contains(p))
        {
            return Err(anyhow::anyhow!(
                "user_notifications.quota_warn_percent: {percent} вне диапазона {}..{}",
                QUOTA_WARN_PERCENT_RANGE.start(),
                QUOTA_WARN_PERCENT_RANGE.end()
            ));
        }
        Ok(())
    }
}

/// Настройки Telegram Mini App: встроенный HTTP-сервер за TLS-терминатором.
#[derive(Debug, Clone, Deserialize)]
pub struct WebAppConfig {
    /// Запускать HTTP-сервер Mini App
    #[serde(default)]
    pub enabled: bool,
    /// Адрес HTTP-сервера; публиковать только через HTTPS reverse proxy
    #[serde(default = "default_webapp_listen")]
    pub listen: String,
    /// Публичный HTTPS URL приложения для кнопки меню бота, например `https://app.example.com/`
    #[serde(default)]
    pub public_url: Option<String>,
    /// Максимальный возраст `initData` в секундах
    #[serde(default = "default_webapp_init_data_max_age_secs")]
    pub init_data_max_age_secs: i64,
    /// Текст кнопки меню бота, открывающей приложение
    #[serde(default = "default_webapp_menu_button_text")]
    pub menu_button_text: String,
}

impl Default for WebAppConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            listen: default_webapp_listen(),
            public_url: None,
            init_data_max_age_secs: default_webapp_init_data_max_age_secs(),
            menu_button_text: default_webapp_menu_button_text(),
        }
    }
}

impl WebAppConfig {
    /// Публичный URL, если он задан и использует HTTPS (требование Telegram).
    pub fn https_public_url(&self) -> Option<String> {
        let url = self.public_url.as_deref()?.trim();
        (url.starts_with("https://") && url.len() > "https://".len()).then(|| url.to_string())
    }
}

fn default_webapp_listen() -> String {
    "127.0.0.1:8090".to_string()
}

fn default_webapp_init_data_max_age_secs() -> i64 {
    3_600
}

/// Допустимый диапазон `webapp.init_data_max_age_secs`, секунд.
pub const WEBAPP_INIT_DATA_MAX_AGE_RANGE: std::ops::RangeInclusive<i64> = 60..=86_400;

fn default_webapp_menu_button_text() -> String {
    "Прокси".to_string()
}

/// Формат секрета в ссылке `tg://webproxy`; должен совпадать с `secret_mode` профиля telemt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebSecretMode {
    #[default]
    Dd,
    Plain,
}

/// Вид WEB-ссылки: `tg://webproxy?…` или `https://t.me/webproxy?…`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebLinkScheme {
    #[default]
    Tg,
    Https,
}

/// Максимальная длина `base_path` WEB-vhost в telemt (ASCII-байты).
const WEB_BASE_PATH_MAX_LEN: usize = 128;

/// Настройки выдачи WEB-ссылок; профили `[[web.vhosts.profiles]]` бот создаёт только при `manage_profiles`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct WebProxyConfig {
    /// Публичный hostname WEB-прокси (FQDN без схемы, порта и пути); пусто — WEB-ссылки не выдаются
    #[serde(default)]
    pub host: Option<String>,
    /// Формат секрета: `dd` (по умолчанию) или `plain`
    #[serde(default)]
    pub secret_mode: WebSecretMode,
    /// `[[web.vhosts]].base_path` из telemt; пусто — root-ссылка с hex-секретом
    #[serde(default)]
    pub base_path: Option<String>,
    /// Вид ссылки: `tg` (по умолчанию) или `https`
    #[serde(default)]
    pub link_scheme: WebLinkScheme,
    /// Добавлять WEB-профиль новому пользователю через control API и сразу делать reload telemt
    #[serde(default)]
    pub manage_profiles: bool,
    /// Drain старых сессий при reload после изменения WEB-профилей, секунды (по умолчанию 300)
    #[serde(default)]
    pub reload_drain_secs: Option<u64>,
}

/// Допустимый drain при reload telemt (как `timeout_secs` в `/v1/system/reload`).
const WEB_RELOAD_DRAIN_SECS_RANGE: std::ops::RangeInclusive<u64> = 1..=3600;
const DEFAULT_WEB_RELOAD_DRAIN_SECS: u64 = 300;

impl WebProxyConfig {
    /// Нормализованный hostname или `None`, если WEB не настроен или значение некорректно.
    pub fn normalized_host(&self) -> Option<String> {
        let host = self
            .host
            .as_deref()?
            .trim()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let valid = !host.is_empty()
            && host.len() <= 253
            && host.contains('.')
            && host.split('.').all(|label| {
                !label.is_empty()
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
            });
        valid.then_some(host)
    }

    pub fn effective_reload_drain_secs(&self) -> u64 {
        self.reload_drain_secs
            .unwrap_or(DEFAULT_WEB_RELOAD_DRAIN_SECS)
    }

    /// Префикс пути без крайних `/`: `Ok(None)` — не задан, `Err(())` — некорректен
    /// (правила telemt: до 128 байт, сегменты `[A-Za-z0-9][A-Za-z0-9_-]*` через `/`).
    pub fn normalized_base_path(&self) -> Result<Option<&str>, ()> {
        let Some(path) = self
            .base_path
            .as_deref()
            .map(|p| p.trim().trim_matches('/'))
            .filter(|p| !p.is_empty())
        else {
            return Ok(None);
        };
        let valid = path.len() <= WEB_BASE_PATH_MAX_LEN
            && path.split('/').all(|segment| {
                let mut chars = segment.chars();
                chars.next().is_some_and(|ch| ch.is_ascii_alphanumeric())
                    && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
            });
        if valid { Ok(Some(path)) } else { Err(()) }
    }
}

/// Тексты интерфейса; пустые/отсутствующие поля — поведение по умолчанию (как в коде до настройки).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BotMessages {
    /// При `/start` без токена: показать этот текст и не включать автоматически wizard ввода токена.
    #[serde(default)]
    pub start_without_invite: Option<String>,
    /// Сообщение при `/start` без токена и без `start_without_invite`: сразу запрос токена (wizard).
    #[serde(default)]
    pub invite_manual_prompt: Option<String>,
    /// Текст после нажатия «Ввести invite-токен» (callback).
    #[serde(default)]
    pub invite_followup_prompt: Option<String>,
    /// Шаблон сообщения со ссылкой пользователя. Поддерживает `{link}`.
    #[serde(default)]
    pub user_link_template: Option<String>,
    /// Шаблон сообщения после авто-одобрения. Поддерживает `{link}`.
    #[serde(default)]
    pub access_approved_template: Option<String>,
    /// Блок с WEB-ссылкой, добавляемый к сообщениям со ссылкой. Поддерживает `{web_link}`.
    #[serde(default)]
    pub web_link_template: Option<String>,
    /// Сообщение после отправки manual-заявки.
    #[serde(default)]
    pub request_submitted: Option<String>,
    /// Сообщение для уже ожидающей manual-заявки.
    #[serde(default)]
    pub request_pending: Option<String>,
    /// Сообщение для отклонённой заявки.
    #[serde(default)]
    pub request_rejected: Option<String>,
    /// Текст-подсказка перед рассылкой. Поддерживает `{audience}`.
    #[serde(default)]
    pub broadcast_prompt: Option<String>,
    /// Сообщение при отмене рассылки пустым текстом.
    #[serde(default)]
    pub broadcast_cancelled: Option<String>,
    /// Итог рассылки. Поддерживает `{ok}`, `{failed}`, `{total}`.
    #[serde(default)]
    pub broadcast_summary_template: Option<String>,
    /// Текст при обновлении статуса без доступа (нет заявки / не одобрено).
    #[serde(default)]
    pub no_access_status_text: Option<String>,
    /// Текст при запросе ссылки без доступа.
    #[serde(default)]
    pub no_access_link_text: Option<String>,
    /// Заголовок панели администратора.
    #[serde(default)]
    pub admin_home_text: Option<String>,
    /// Текст user home при статусе Approved. Поддерживает {link}.
    #[serde(default)]
    pub user_home_approved: Option<String>,
    /// Текст user home при статусе Pending.
    #[serde(default)]
    pub user_home_pending: Option<String>,
    /// Текст user home при статусе Rejected.
    #[serde(default)]
    pub user_home_rejected: Option<String>,
    /// Текст user home при статусе Deleted.
    #[serde(default)]
    pub user_home_deleted: Option<String>,
    /// Инструкция по подключению (usage guide).
    #[serde(default)]
    pub usage_guide_text: Option<String>,
    /// Текст команды /help для администратора.
    #[serde(default)]
    pub help_admin_text: Option<String>,
    /// Текст команды /help для обычного пользователя.
    #[serde(default)]
    pub help_user_text: Option<String>,
    /// Сообщение об ошибке при вводе неизвестной команды.
    #[serde(default)]
    pub unknown_command_text: Option<String>,
    /// Сообщение о недостаточных правах для deep link.
    #[serde(default)]
    pub admin_only_deep_link_text: Option<String>,
    /// Сообщение Пользователь не найден или уже неактивен.
    #[serde(default)]
    pub user_not_found_text: Option<String>,
    /// Сообщение Токен не найден или уже недоступен.
    #[serde(default)]
    pub token_not_found_text: Option<String>,
    /// Текст подтверждения действия над сервисом. Поддерживает {action}.
    #[serde(default)]
    pub service_action_confirm_template: Option<String>,
    /// Текст при ошибке токена: NotFound.
    #[serde(default)]
    pub token_error_not_found: Option<String>,
    /// Текст при ошибке токена: Revoked.
    #[serde(default)]
    pub token_error_revoked: Option<String>,
    /// Текст при ошибке токена: Expired.
    #[serde(default)]
    pub token_error_expired: Option<String>,
    /// Текст при ошибке токена: UsageLimitReached.
    #[serde(default)]
    pub token_error_usage_limit: Option<String>,
    /// Шаблон уведомления админам о новой заявке.
    #[serde(default)]
    pub admin_notify_new_request_template: Option<String>,
    /// Шаблон уведомления админам об автоподключении.
    #[serde(default)]
    pub admin_notify_auto_approve_template: Option<String>,
    /// Текст при отсутствии wizard-состояния (непонятный запрос).
    #[serde(default)]
    pub fallback_unknown_request_text: Option<String>,
    /// Подсказка после кнопки «Обратная связь».
    #[serde(default)]
    pub feedback_prompt: Option<String>,
    /// Подтверждение пользователю, что сообщение передано администраторам.
    #[serde(default)]
    pub feedback_sent: Option<String>,
    /// Заголовок перед ответом администратора пользователю.
    #[serde(default)]
    pub feedback_reply_header: Option<String>,
    /// Шаблон заголовка обратной связи для админов.
    #[serde(default)]
    pub admin_feedback_template: Option<String>,
    /// Текст по кнопке «Пожертвование»; пусто — кнопка не показывается.
    #[serde(default)]
    pub donation_text: Option<String>,
    /// Уведомление пользователю, что администратор удалил его доступ.
    #[serde(default)]
    pub access_revoked_text: Option<String>,
    /// Уведомление, что срок доступа истёк; `{expires_at}`, `{days_left}`, `{used}`, `{quota}`.
    #[serde(default)]
    pub access_expired_text: Option<String>,
    /// Предупреждение о скором окончании срока; те же плейсхолдеры.
    #[serde(default)]
    pub access_expiring_text: Option<String>,
    /// Предупреждение о расходе квоты трафика; те же плейсхолдеры.
    #[serde(default)]
    pub quota_warning_text: Option<String>,
}

impl BotMessages {
    fn non_empty(value: Option<&str>) -> Option<&str> {
        value.map(str::trim).filter(|s| !s.is_empty())
    }

    fn render_template(
        template: Option<&str>,
        default: &str,
        replacements: &[(&str, String)],
    ) -> String {
        let base = Self::non_empty(template).unwrap_or(default).to_string();
        // Legacy placeholder support: replace {key} before Handlebars.
        let mut pre_rendered = base.clone();
        for (key, value) in replacements {
            pre_rendered = pre_rendered.replace(&format!("{{{key}}}"), value);
        }
        // Handlebars for advanced templates (conditionals, loops).
        // Build JSON context from replacements so both {key} and {{key}} work.
        let mut ctx = serde_json::Map::new();
        for (key, value) in replacements {
            ctx.insert(key.to_string(), serde_json::Value::String(value.clone()));
        }
        match handlebars_registry().render_template(&base, &serde_json::Value::Object(ctx)) {
            Ok(hb_result) => {
                // If Handlebars produced the same result (no advanced syntax used),
                // prefer the legacy-pre_rendered to preserve any literal {{ }} in text.
                if hb_result == base {
                    pre_rendered
                } else {
                    hb_result
                }
            }
            Err(error) => {
                tracing::warn!(template = %base, error = %error, "Handlebars render failed, falling back to legacy replace");
                pre_rendered
            }
        }
    }

    pub fn invite_manual_prompt_or_default(&self) -> &str {
        const DEFAULT: &str = "Введите пригласительный токен следующим сообщением.\n\nЕсли передумали, нажмите «Отмена».";
        Self::non_empty(self.invite_manual_prompt.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn invite_followup_prompt_or_default(&self) -> &str {
        const DEFAULT: &str = "Отправьте invite-токен следующим сообщением.\n\nСообщение с кнопками можно оставить открытым.";
        Self::non_empty(self.invite_followup_prompt.as_deref()).unwrap_or(DEFAULT)
    }

    fn format_link_for_template(template: &str, raw_link: &str) -> String {
        if text_uses_html(template) {
            let normalized = crate::link::to_telegram_button_url(raw_link)
                .map(|url| url.to_string())
                .unwrap_or_else(|| raw_link.to_string());
            escape_html(&normalized)
        } else {
            raw_link.to_string()
        }
    }

    fn render_link_template(
        template: Option<&str>,
        default: &str,
        key: &str,
        raw_link: &str,
    ) -> String {
        let effective = Self::non_empty(template).unwrap_or(default);
        let value = Self::format_link_for_template(effective, raw_link);
        Self::render_template(Some(effective), default, &[(key, value)])
    }

    pub fn user_link_text(&self, link: &str, has_web_proxy: bool) -> String {
        let default = if has_web_proxy {
            DEFAULT_USER_LINK_TEMPLATE
        } else {
            DEFAULT_USER_LINK_STANDALONE_TEMPLATE
        };
        Self::render_link_template(self.user_link_template.as_deref(), default, "link", link)
    }

    pub fn web_link_text(&self, web_link: &str) -> String {
        Self::render_link_template(
            self.web_link_template.as_deref(),
            DEFAULT_WEB_LINK_TEMPLATE,
            "web_link",
            web_link,
        )
    }

    pub fn access_approved_text(&self, link: &str, has_web_proxy: bool) -> String {
        let default = if has_web_proxy {
            DEFAULT_ACCESS_APPROVED_TEMPLATE
        } else {
            DEFAULT_ACCESS_APPROVED_STANDALONE_TEMPLATE
        };
        Self::render_link_template(
            self.access_approved_template.as_deref(),
            default,
            "link",
            link,
        )
    }

    /// Проверяет шаблоны выдачи ссылки на типичные ошибки конфигурации.
    pub fn template_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        for (field, raw) in [
            (
                "bot_messages.user_link_template",
                self.user_link_template.as_deref(),
            ),
            (
                "bot_messages.access_approved_template",
                self.access_approved_template.as_deref(),
            ),
        ] {
            let Some(template) = Self::non_empty(raw) else {
                continue;
            };
            if !template.contains("{link}") && !template.contains("{{link}}") {
                warnings.push(format!(
                    "{field} does not contain `{{link}}` or `{{{{link}}}}` placeholder; proxy link will not be included in the message"
                ));
            }
            if template.contains("{web_link}") || template.contains("{{web_link}}") {
                warnings.push(format!(
                    "{field} contains `{{web_link}}`/`{{{{web_link}}}}`, which is not substituted in this template; configure `bot_messages.web_link_template` instead (it is appended automatically)"
                ));
            }
        }
        warnings
    }

    pub fn request_submitted_or_default(&self) -> &str {
        const DEFAULT: &str = "Заявка отправлена. Ожидайте подтверждения.";
        Self::non_empty(self.request_submitted.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn request_pending_or_default(&self) -> &str {
        const DEFAULT: &str =
            "Ваша заявка уже на рассмотрении. Ожидайте подтверждения администратора.";
        Self::non_empty(self.request_pending.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn request_rejected_or_default(&self) -> &str {
        const DEFAULT: &str = "Ваша заявка на регистрацию отклонена администратором.";
        Self::non_empty(self.request_rejected.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn broadcast_prompt_text(&self, audience: &str) -> String {
        const DEFAULT: &str = "Рассылка {audience}.\n\nОтправьте текст одним сообщением.\n\nУчтите лимиты Telegram и то, что бот не может писать пользователям, которые ни разу не нажали /start.";
        Self::render_template(
            self.broadcast_prompt.as_deref(),
            DEFAULT,
            &[("audience", audience.to_string())],
        )
    }

    pub fn broadcast_cancelled_or_default(&self) -> &str {
        const DEFAULT: &str = "Рассылка отменена.";
        Self::non_empty(self.broadcast_cancelled.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn broadcast_summary_text(&self, ok: u64, failed: u64, total: u64) -> String {
        const DEFAULT: &str = "Рассылка завершена.\nУспешно: {ok}\nОшибок: {failed}\nВсего получателей в списке: {total}";
        Self::render_template(
            self.broadcast_summary_template.as_deref(),
            DEFAULT,
            &[
                ("ok", ok.to_string()),
                ("failed", failed.to_string()),
                ("total", total.to_string()),
            ],
        )
    }

    pub fn no_access_status_or_default(&self) -> &str {
        const DEFAULT: &str = "Чтобы получить доступ, отправьте /start и введите invite-токен.\n\nЕсли токен уже есть, нажмите кнопку ниже.";
        Self::non_empty(self.no_access_status_text.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn no_access_link_or_default(&self) -> &str {
        const DEFAULT: &str = "У вас нет доступа к прокси. Отправьте /start для регистрации.";
        Self::non_empty(self.no_access_link_text.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn admin_home_or_default(&self) -> &str {
        const DEFAULT: &str = "Панель администратора\n\nВыберите раздел ниже.";
        Self::non_empty(self.admin_home_text.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn user_home_approved_text(&self, link: &str) -> String {
        const DEFAULT: &str = "Доступ уже открыт.\n\nНажмите «Получить ссылку».";
        Self::render_template(
            self.user_home_approved.as_deref(),
            DEFAULT,
            &[("link", link.to_string())],
        )
    }

    pub fn user_home_pending_or_default(&self) -> &str {
        const DEFAULT: &str = "Заявка уже на рассмотрении.\n\nДождитесь решения администратора.";
        Self::non_empty(self.user_home_pending.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn user_home_rejected_or_default(&self) -> &str {
        const DEFAULT: &str = "Заявка отклонена.\n\nЕсли есть новый invite-токен, отправьте /start и введите его заново.";
        Self::non_empty(self.user_home_rejected.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn user_home_deleted_or_default(&self) -> &str {
        const DEFAULT: &str = "Доступ был отозван.\n\nДля новой регистрации отправьте /start и введите invite-токен заново.";
        Self::non_empty(self.user_home_deleted.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn usage_guide_or_default(&self) -> &str {
        const DEFAULT: &str = r#"Как подключиться к прокси:

1) Получите ссылку через команду /link.
2) Нажмите на ссылку — Telegram автоматически предложит добавить прокси.
3) Подтвердите добавление.

Если доступа ещё нет, начните с /start и введите invite-токен.
Если не получается, обратитесь к администратору."#;
        Self::non_empty(self.usage_guide_text.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn help_admin_or_default(&self) -> &str {
        const DEFAULT: &str = r#"Команды:
/start — главный экран
/user — пользователи
/token — токены
/service — сервис
/link — моя ссылка
/help — справка

Основные действия выполняются внутри разделов через кнопки."#;
        Self::non_empty(self.help_admin_text.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn help_user_or_default(&self) -> &str {
        const DEFAULT: &str = r#"Команды:
/start — главный экран
/help — справка

Если доступа ещё нет, бот подскажет следующий шаг."#;
        Self::non_empty(self.help_user_text.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn unknown_command_or_default(&self) -> &str {
        const DEFAULT: &str = "Неизвестная команда. Используйте /help.";
        Self::non_empty(self.unknown_command_text.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn admin_only_deep_link_or_default(&self) -> &str {
        const DEFAULT: &str = "Этот deep link доступен только администраторам.";
        Self::non_empty(self.admin_only_deep_link_text.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn user_not_found_or_default(&self) -> &str {
        const DEFAULT: &str = "Пользователь не найден или уже неактивен.";
        Self::non_empty(self.user_not_found_text.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn token_not_found_or_default(&self) -> &str {
        const DEFAULT: &str = "Токен не найден или уже недоступен.";
        Self::non_empty(self.token_not_found_text.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn service_action_confirm_text(&self, action: &str) -> String {
        const DEFAULT: &str =
            "Подтвердить действие: {action}?\n\nЭто может временно прервать доступ пользователей.";
        Self::render_template(
            self.service_action_confirm_template.as_deref(),
            DEFAULT,
            &[("action", action.to_string())],
        )
    }

    pub fn token_error_not_found_or_default(&self) -> &str {
        const DEFAULT: &str = "Токен не найден. Проверьте код и попробуйте снова.";
        Self::non_empty(self.token_error_not_found.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn token_error_revoked_or_default(&self) -> &str {
        const DEFAULT: &str = "Этот токен отозван администратором.";
        Self::non_empty(self.token_error_revoked.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn token_error_expired_or_default(&self) -> &str {
        const DEFAULT: &str = "Срок действия invite-токена (ссылки) истёк.";
        Self::non_empty(self.token_error_expired.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn token_error_usage_limit_or_default(&self) -> &str {
        const DEFAULT: &str = "Лимит активаций invite-токена исчерпан.";
        Self::non_empty(self.token_error_usage_limit.as_deref()).unwrap_or(DEFAULT)
    }

    /// Текст пожертвования или `None`, если раздел не настроен.
    pub fn donation_text(&self) -> Option<&str> {
        Self::non_empty(self.donation_text.as_deref())
    }

    pub fn access_revoked_or_default(&self) -> &str {
        const DEFAULT: &str = "Ваш доступ к прокси отозван администратором.\n\nЕсли это ошибка, напишите администратору через «Обратная связь» в /start.";
        Self::non_empty(self.access_revoked_text.as_deref()).unwrap_or(DEFAULT)
    }

    /// Уведомление об окончании срока доступа.
    pub fn access_expired_text(&self, vars: &[(&str, String)]) -> String {
        const DEFAULT: &str = "⛔ Срок вашего доступа к прокси истёк {expires_at}.\n\nЧтобы продлить доступ, напишите администратору через «Обратная связь» в /start.";
        Self::render_template(self.access_expired_text.as_deref(), DEFAULT, vars)
    }

    /// Предупреждение, что срок доступа скоро закончится.
    pub fn access_expiring_text(&self, vars: &[(&str, String)]) -> String {
        const DEFAULT: &str = "⏳ Доступ к прокси закончится {expires_at} (осталось дней: {days_left}).\n\nЧтобы продлить доступ, напишите администратору через «Обратная связь» в /start.";
        Self::render_template(self.access_expiring_text.as_deref(), DEFAULT, vars)
    }

    /// Предупреждение о расходе квоты трафика.
    pub fn quota_warning_text(&self, vars: &[(&str, String)]) -> String {
        const DEFAULT: &str = "📊 Израсходовано {used} из {quota} трафика.\n\nКогда квота закончится, прокси перестанет работать. Чтобы увеличить квоту, напишите администратору через «Обратная связь» в /start.";
        Self::render_template(self.quota_warning_text.as_deref(), DEFAULT, vars)
    }

    pub fn feedback_prompt_or_default(&self) -> &str {
        const DEFAULT: &str = "Напишите сообщение администратору и отправьте его следующим сообщением. Можно приложить фото, видео, файл или голосовое.";
        Self::non_empty(self.feedback_prompt.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn feedback_sent_or_default(&self) -> &str {
        const DEFAULT: &str = "Сообщение отправлено администратору. Ответ придёт в этот чат.";
        Self::non_empty(self.feedback_sent.as_deref()).unwrap_or(DEFAULT)
    }

    pub fn feedback_reply_header_or_default(&self) -> &str {
        const DEFAULT: &str = "💬 Ответ администратора:";
        Self::non_empty(self.feedback_reply_header.as_deref()).unwrap_or(DEFAULT)
    }

    /// Заголовок сообщения обратной связи для админов; поддерживает `{user_id}`, `{username}`, `{display_name}`.
    pub fn admin_feedback_text(
        &self,
        user_id: i64,
        username: Option<&str>,
        display_name: Option<&str>,
    ) -> String {
        const DEFAULT: &str =
            "✉️ Обратная связь\n User ID: {user_id}\n Username: @{username}\n Имя: {display_name}";
        Self::render_template(
            self.admin_feedback_template.as_deref(),
            DEFAULT,
            &[
                ("user_id", user_id.to_string()),
                ("username", username.unwrap_or("—").to_string()),
                ("display_name", display_name.unwrap_or("—").to_string()),
            ],
        )
    }

    pub fn admin_notify_new_request_text(&self, req: &crate::db::RegistrationRequest) -> String {
        const DEFAULT: &str = "📋 Новая заявка #{id}:\n User ID: {user_id}\n Username: @{username}\n Имя: {display_name}\n Время: {time}{invite_token_id}";
        let invite_line = req
            .invite_token_id
            .map(|id| format!("\n🎟 ID ссылки (invite): {}", id))
            .unwrap_or_default();
        Self::render_template(
            self.admin_notify_new_request_template.as_deref(),
            DEFAULT,
            &[
                ("id", req.id.to_string()),
                ("user_id", req.tg_user_id.to_string()),
                (
                    "username",
                    req.tg_username.as_deref().unwrap_or("—").to_string(),
                ),
                (
                    "display_name",
                    req.tg_display_name.as_deref().unwrap_or("—").to_string(),
                ),
                (
                    "time",
                    crate::bot::handlers::format::format_timestamp(req.created_at),
                ),
                ("invite_token_id", invite_line),
            ],
        )
    }

    pub fn admin_notify_auto_approve_text(
        &self,
        tg_user_id: i64,
        tg_username: Option<&str>,
        tg_display_name: Option<&str>,
        token: &crate::db::ConsumedInviteToken,
    ) -> String {
        const DEFAULT: &str = "✅ Автоподключение по invite-токену\n User ID: {user_id}\n Username: @{username}\n Имя: {display_name}\n Invite token: {token}\n Token ID: {token_id}\n Mode: {mode}\n Срок действия ссылки (invite), не пользователя: {expires_at}\n Активаций по токену: {usage_count}/{max_usage}\n Created by: {created_by}";
        let mode_label = match token.mode {
            crate::db::TokenMode::AutoApprove => "auto",
            crate::db::TokenMode::Manual => "manual",
        };
        Self::render_template(
            self.admin_notify_auto_approve_template.as_deref(),
            DEFAULT,
            &[
                ("user_id", tg_user_id.to_string()),
                ("username", tg_username.unwrap_or("—").to_string()),
                ("display_name", tg_display_name.unwrap_or("—").to_string()),
                ("token", token.token.clone()),
                ("token_id", token.id.to_string()),
                ("mode", mode_label.to_string()),
                (
                    "expires_at",
                    crate::bot::handlers::format::format_timestamp(token.expires_at),
                ),
                ("usage_count", token.usage_count.to_string()),
                (
                    "max_usage",
                    token
                        .max_usage
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "∞".to_string()),
                ),
                (
                    "created_by",
                    token
                        .created_by
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "—".to_string()),
                ),
            ],
        )
    }

    pub fn fallback_unknown_request_or_default(&self) -> &str {
        const DEFAULT: &str = "Не понял запрос. Используйте /help или начните нужный сценарий через slash-команду либо кнопку.";
        Self::non_empty(self.fallback_unknown_request_text.as_deref()).unwrap_or(DEFAULT)
    }
}

/// Секция `[runtime]` в `telemt-admin.toml`.
#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeSection {
    #[serde(default = "default_runtime_mode")]
    pub mode: RuntimeMode,
    /// Имя systemd unit для `mode = "systemd"` (если не задано — используется верхнеуровневый `service_name`)
    #[serde(default)]
    pub service_name: Option<String>,
    /// Подпись для UI при `mode = "external"`
    #[serde(default)]
    pub label: Option<String>,
}

pub(crate) fn default_runtime_mode() -> RuntimeMode {
    RuntimeMode::Systemd
}

#[derive(Debug, Clone, Deserialize)]
pub struct SecurityConfig {
    #[serde(default = "default_token_days")]
    pub default_token_days: i64,
    #[serde(default = "default_max_token_days")]
    pub max_token_days: i64,
    #[serde(default = "default_allow_auto_approve_tokens")]
    pub allow_auto_approve_tokens: bool,
    pub wizard_state_ttl_seconds: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TelemtApiConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_telemt_api_base_url")]
    pub base_url: String,
    #[serde(default)]
    pub auth_header: Option<String>,
    #[serde(default = "default_telemt_api_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_allow_file_fallback")]
    pub allow_file_fallback: bool,
    #[serde(default = "default_prefer_api_links")]
    pub prefer_api_links: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NotificationsConfig {
    #[serde(default = "default_notifications_enabled")]
    pub enabled: bool,
    #[serde(default = "default_health_check_interval_secs")]
    pub health_check_interval_secs: u64,
    #[serde(default = "default_notify_on_health_change")]
    pub notify_on_health_change: bool,
    #[serde(default = "default_notify_on_runtime_alerts")]
    pub notify_on_runtime_alerts: bool,
    #[serde(default = "default_notify_on_new_request")]
    pub notify_on_new_request: bool,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            default_token_days: default_token_days(),
            max_token_days: default_max_token_days(),
            allow_auto_approve_tokens: default_allow_auto_approve_tokens(),
            wizard_state_ttl_seconds: None,
        }
    }
}

impl Default for TelemtApiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            base_url: default_telemt_api_base_url(),
            auth_header: None,
            timeout_ms: default_telemt_api_timeout_ms(),
            allow_file_fallback: default_allow_file_fallback(),
            prefer_api_links: default_prefer_api_links(),
        }
    }
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: default_notifications_enabled(),
            health_check_interval_secs: default_health_check_interval_secs(),
            notify_on_health_change: default_notify_on_health_change(),
            notify_on_runtime_alerts: default_notify_on_runtime_alerts(),
            notify_on_new_request: default_notify_on_new_request(),
        }
    }
}

fn default_telemt_config_path() -> PathBuf {
    PathBuf::from("/etc/telemt.toml")
}

fn default_db_path() -> PathBuf {
    PathBuf::from("/var/lib/telemt-admin/state.db")
}

fn default_service_name() -> String {
    "telemt.service".to_string()
}

fn default_users_page_size() -> i64 {
    10
}

fn default_token_days() -> i64 {
    14
}

fn default_max_token_days() -> i64 {
    180
}

fn default_allow_auto_approve_tokens() -> bool {
    true
}

fn default_telemt_api_base_url() -> String {
    "http://127.0.0.1:9091".to_string()
}

fn default_telemt_api_timeout_ms() -> u64 {
    5_000
}

fn default_allow_file_fallback() -> bool {
    true
}

fn default_prefer_api_links() -> bool {
    true
}

fn default_notifications_enabled() -> bool {
    true
}

fn default_health_check_interval_secs() -> u64 {
    60
}

fn default_notify_on_health_change() -> bool {
    true
}

fn default_notify_on_runtime_alerts() -> bool {
    true
}

fn default_notify_on_new_request() -> bool {
    true
}

fn normalize_bot_username_input(s: &str) -> Option<String> {
    let t = s.trim().trim_start_matches('@');
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

impl Config {
    pub fn load(path: &std::path::Path) -> Result<Self, anyhow::Error> {
        tracing::debug!("Loading config from {}", path.display());
        let content = std::fs::read_to_string(path).map_err(|e| {
            anyhow::anyhow!("Не удалось прочитать конфиг {}: {}", path.display(), e)
        })?;
        let mut config: Config = toml::from_str(&content)
            .map_err(|e| anyhow::anyhow!("Ошибка парсинга конфига: {}", e))?;
        let env_override_keys = crate::env_config_overlay::apply(&mut config)?;
        if let Some(ttl) = config.security.wizard_state_ttl_seconds
            && ttl <= 0
        {
            return Err(anyhow::anyhow!(
                "security.wizard_state_ttl_seconds должен быть положительным числом секунд"
            ));
        }
        if config.notifications.health_check_interval_secs == 0 {
            return Err(anyhow::anyhow!(
                "notifications.health_check_interval_secs должен быть положительным"
            ));
        }
        config.user_notifications.validate()?;
        for warning in config.validate_web_sections()? {
            tracing::warn!("{warning}");
        }
        for warning in config.bot_messages.template_warnings() {
            tracing::warn!("{warning}");
        }
        tracing::info!(
            admin_count = config.admin_ids.len(),
            bot_username = ?config.configured_bot_username(),
            telemt_config_path = %config.telemt_config_path.display(),
            db_path = %config.db_path.display(),
            service_name = %config.service_name,
            env_overrides_count = env_override_keys.len(),
            env_override_keys = ?env_override_keys,
            runtime_mode = %config.effective_runtime_mode().as_str(),
            runtime_systemd_unit = %config.effective_systemd_unit(),
            users_page_size = config.users_page_size,
            telemt_api_enabled = config.telemt_api.enabled,
            telemt_api_base_url = %config.telemt_api.base_url,
            telemt_api_timeout_ms = config.telemt_api.timeout_ms,
            telemt_api_allow_file_fallback = config.telemt_api.allow_file_fallback,
            telemt_api_prefer_api_links = config.telemt_api.prefer_api_links,
            notifications_enabled = config.notifications.enabled,
            notifications_health_check_interval_secs = config.notifications.health_check_interval_secs,
            notifications_notify_on_health_change = config.notifications.notify_on_health_change,
            notifications_notify_on_runtime_alerts = config.notifications.notify_on_runtime_alerts,
            notifications_notify_on_new_request = config.notifications.notify_on_new_request,
            security_default_days = config.security.default_token_days,
            security_max_days = config.security.max_token_days,
            allow_auto_approve_tokens = config.security.allow_auto_approve_tokens,
            wizard_state_ttl_seconds = ?config.security.wizard_state_ttl_seconds,
            "Config parsed successfully"
        );
        Ok(config)
    }

    pub fn bot_token(&self) -> Result<String, anyhow::Error> {
        self.bot_token
            .clone()
            .or_else(|| std::env::var("TELOXIDE_TOKEN").ok())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Не задан bot_token (в TOML, TELEMT_ADMIN__BOT_TOKEN или TELOXIDE_TOKEN)"
                )
            })
    }

    pub fn is_admin(&self, user_id: i64) -> bool {
        self.admin_ids.contains(&user_id)
    }

    /// Явный username из TOML/env после нормализации (без `@`, без пробелов).
    pub fn configured_bot_username(&self) -> Option<String> {
        self.bot_username
            .as_ref()
            .and_then(|s| normalize_bot_username_input(s))
    }

    /// Username для ссылок и разбора команд: приоритет у конфигурации, иначе результат `getMe`.
    pub fn resolved_bot_username(&self, from_get_me: Option<String>) -> Option<String> {
        if let Some(u) = self.configured_bot_username() {
            return Some(u);
        }
        from_get_me.and_then(|s| normalize_bot_username_input(&s))
    }

    /// Режим runtime: при отсутствии `[runtime]` считается `systemd` (как раньше).
    pub fn effective_runtime_mode(&self) -> RuntimeMode {
        self.runtime
            .as_ref()
            .map(|r| r.mode)
            .unwrap_or(RuntimeMode::Systemd)
    }

    /// Имя unit для `systemctl` при режиме systemd.
    pub fn effective_systemd_unit(&self) -> String {
        self.runtime
            .as_ref()
            .and_then(|r| r.service_name.as_ref())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.service_name.clone())
    }

    /// Проверяет секции `[web_proxy]` и `[webapp]`: ошибка — для недопустимых значений,
    /// предупреждения — для настроек, которые молча отключат функцию.
    pub fn validate_web_sections(&self) -> Result<Vec<String>, anyhow::Error> {
        let mut warnings = Vec::new();
        let max_age = self.webapp.init_data_max_age_secs;
        if !WEBAPP_INIT_DATA_MAX_AGE_RANGE.contains(&max_age) {
            return Err(anyhow::anyhow!(
                "webapp.init_data_max_age_secs должен быть от {} до {} секунд, задано {max_age}",
                WEBAPP_INIT_DATA_MAX_AGE_RANGE.start(),
                WEBAPP_INIT_DATA_MAX_AGE_RANGE.end()
            ));
        }
        if let Some(host) = self.web_proxy.host.as_deref()
            && !host.trim().is_empty()
            && self.web_proxy.normalized_host().is_none()
        {
            warnings.push(format!(
                "web_proxy.host `{host}` некорректен (нужен FQDN без схемы, порта и пути): WEB-ссылки выдаваться не будут"
            ));
        }
        let drain = self.web_proxy.effective_reload_drain_secs();
        if !WEB_RELOAD_DRAIN_SECS_RANGE.contains(&drain) {
            return Err(anyhow::anyhow!(
                "web_proxy.reload_drain_secs должен быть от {} до {} секунд, задано {drain}",
                WEB_RELOAD_DRAIN_SECS_RANGE.start(),
                WEB_RELOAD_DRAIN_SECS_RANGE.end()
            ));
        }
        if self.web_proxy.manage_profiles {
            if !self.telemt_api.enabled {
                warnings.push(
                    "web_proxy.manage_profiles требует telemt_api.enabled: WEB-профили добавляться не будут"
                        .to_string(),
                );
            } else if self.web_proxy.normalized_host().is_none() {
                warnings.push(
                    "web_proxy.manage_profiles требует корректный web_proxy.host: WEB-профили добавляться не будут"
                        .to_string(),
                );
            }
        }
        if self.web_proxy.normalized_base_path().is_err() {
            warnings.push(format!(
                "web_proxy.base_path `{}` некорректен (сегменты [A-Za-z0-9][A-Za-z0-9_-]* через `/`, до {WEB_BASE_PATH_MAX_LEN} байт): WEB-ссылки выдаваться не будут",
                self.web_proxy.base_path.as_deref().unwrap_or_default()
            ));
        }
        if self.webapp.enabled && self.webapp.https_public_url().is_none() {
            warnings.push(
                "webapp.public_url не задан или не HTTPS: кнопка меню Mini App не будет установлена"
                    .to_string(),
            );
        }
        Ok(warnings)
    }

    /// Текст выдачи ссылки пользователю: блок WEB-ссылки (если настроен) + шаблон `user_link_template`.
    pub fn user_link_message(&self, link: &str) -> String {
        let has_web_proxy = self.web_proxy_link(link).is_some();
        self.with_web_proxy_link(self.bot_messages.user_link_text(link, has_web_proxy), link)
    }

    /// Текст после авто-одобрения: блок WEB-ссылки (если настроен) + шаблон `access_approved_template`.
    pub fn access_approved_message(&self, link: &str) -> String {
        let has_web_proxy = self.web_proxy_link(link).is_some();
        self.with_web_proxy_link(
            self.bot_messages.access_approved_text(link, has_web_proxy),
            link,
        )
    }

    /// WEB-ссылка (`tg://webproxy`) для пользователя, вычисленная из его обычной ссылки.
    pub fn web_proxy_link(&self, native_link: &str) -> Option<String> {
        let host = self.web_proxy.normalized_host()?;
        let base_path = self.web_proxy.normalized_base_path().ok()?;
        let secret = crate::link::extract_user_secret(native_link)?;
        crate::link::build_web_proxy_link(
            &host,
            base_path,
            &secret,
            self.web_proxy.secret_mode,
            self.web_proxy.link_scheme,
        )
    }

    /// Ставит блок с WEB-ссылкой перед текстом с MTProxy-ссылкой, если WEB-прокси настроен.
    pub fn with_web_proxy_link(&self, text: String, native_link: &str) -> String {
        match self.web_proxy_link(native_link) {
            Some(web_link) => {
                let web_block = self.bot_messages.web_link_text(&web_link);
                let web_is_html = text_uses_html(&web_block);
                let text_is_html = text_uses_html(&text);
                match (web_is_html, text_is_html) {
                    (true, false) => format!("{web_block}\n\n{}", escape_html(&text)),
                    (false, true) => format!("{}\n\n{text}", escape_html(&web_block)),
                    _ => format!("{web_block}\n\n{text}"),
                }
            }
            None => text,
        }
    }

    /// Метка для UI при `external`.
    pub fn effective_external_label(&self) -> Option<String> {
        self.runtime.as_ref().and_then(|r| {
            r.label
                .as_ref()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BotMessages, Config, NotificationsConfig, RuntimeSection, SecurityConfig, TelemtApiConfig,
        WebAppConfig, WebLinkScheme, WebProxyConfig, WebSecretMode, default_runtime_mode,
    };
    use crate::runtime::RuntimeMode;
    use std::path::PathBuf;

    fn sample_config() -> Config {
        Config {
            bot_token: Some("token".to_string()),
            bot_username: Some(" @TelemtAdmin ".to_string()),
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
            user_notifications: super::UserNotificationsConfig::default(),
        }
    }

    #[test]
    fn validate_web_sections_checks_max_age_and_host() {
        let mut config = sample_config();
        assert_eq!(config.webapp.init_data_max_age_secs, 3_600);
        assert!(config.validate_web_sections().unwrap().is_empty());

        config.webapp.init_data_max_age_secs = 0;
        assert!(config.validate_web_sections().is_err());
        config.webapp.init_data_max_age_secs = 86_401;
        assert!(config.validate_web_sections().is_err());
        config.webapp.init_data_max_age_secs = 60;

        config.web_proxy.host = Some("https://lk.example.com".to_string());
        config.webapp.enabled = true;
        let warnings = config.validate_web_sections().unwrap();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("web_proxy.host"));
        assert!(warnings[1].contains("webapp.public_url"));
    }

    #[test]
    fn link_messages_use_templates_and_web_block() {
        let mut config = sample_config();
        let expected_mtproxy_href = "https://t.me/proxy?server=proxy.example.com&amp;port=443&amp;secret=ee0123456789abcdef0123456789abcdef6578616d706c652e636f6d";

        // Without WEB proxy configured: standalone defaults.
        assert_eq!(
            config.user_link_message(PROXY_LINK),
            format!("Ваша ссылка на прокси: <a href=\"{expected_mtproxy_href}\">MTProxy</a>")
        );
        assert_eq!(
            config.access_approved_message(PROXY_LINK),
            format!(
                "Доступ одобрен! Ваша ссылка для подключения: <a href=\"{expected_mtproxy_href}\">MTProxy</a>"
            )
        );

        // With WEB proxy configured: recommended WEB-proxy + fallback MTProxy.
        config.web_proxy.host = Some("lk.example.com".to_string());
        config.web_proxy.secret_mode = WebSecretMode::Plain;

        let expected_web_href = "https://t.me/webproxy?server=lk.example.com&amp;secret=0123456789abcdef0123456789abcdef";
        let expected_combined = format!(
            "Рекомендуемый вариант: <a href=\"{expected_web_href}\">WEB-proxy</a>\n\n\
             Запасной вариант: <a href=\"{expected_mtproxy_href}\">MTProxy</a>"
        );
        assert_eq!(config.user_link_message(PROXY_LINK), expected_combined);
        assert_eq!(
            config.access_approved_message(PROXY_LINK),
            expected_combined
        );
    }

    #[test]
    fn html_helpers_and_plain_text_custom_templates() {
        assert_eq!(
            super::escape_html("a & b <c> \"d\""),
            "a &amp; b &lt;c&gt; &quot;d&quot;"
        );
        assert!(super::text_uses_html(
            "Запасной вариант: <a href=\"https://t.me/proxy\">MTProxy</a>"
        ));
        assert!(super::text_uses_html("<b>bold</b>"));
        assert!(!super::text_uses_html("Ваша ссылка: tg://proxy?a=1&b=2"));

        let mut config = sample_config();
        config.bot_messages.user_link_template = Some("Ваша ссылка: {link}".to_string());
        let plain = config.user_link_message(PROXY_LINK);
        assert_eq!(plain, format!("Ваша ссылка: {PROXY_LINK}"));
        assert!(!super::text_uses_html(&plain));

        // Plain-text custom user_link_template + default HTML web_link_template escapes plain part.
        config.web_proxy.host = Some("lk.example.com".to_string());
        let mixed = config.user_link_message(PROXY_LINK);
        assert!(super::text_uses_html(&mixed));
        assert!(
            mixed.contains(
                "Ваша ссылка: tg://proxy?server=proxy.example.com&amp;port=443&amp;secret="
            )
        );
    }

    #[test]
    fn webapp_public_url_requires_https() {
        let mut webapp = WebAppConfig::default();
        assert!(!webapp.enabled);
        assert_eq!(webapp.listen, "127.0.0.1:8090");
        assert_eq!(webapp.https_public_url(), None);

        webapp.public_url = Some("http://app.example.com/".to_string());
        assert_eq!(webapp.https_public_url(), None);

        webapp.public_url = Some(" https://app.example.com/ ".to_string());
        assert_eq!(
            webapp.https_public_url().as_deref(),
            Some("https://app.example.com/")
        );
    }

    const PROXY_LINK: &str = "tg://proxy?server=proxy.example.com&port=443&secret=ee0123456789abcdef0123456789abcdef6578616d706c652e636f6d";

    #[test]
    fn web_proxy_link_is_absent_without_host() {
        let config = sample_config();

        assert_eq!(config.web_proxy_link(PROXY_LINK), None);
        assert_eq!(
            config.with_web_proxy_link("Ваша ссылка".to_string(), PROXY_LINK),
            "Ваша ссылка"
        );
    }

    #[test]
    fn web_proxy_link_is_built_from_native_link() {
        let mut config = sample_config();
        config.web_proxy = WebProxyConfig {
            host: Some(" LK.Example.com. ".to_string()),
            secret_mode: WebSecretMode::Dd,
            ..WebProxyConfig::default()
        };

        assert_eq!(
            config.web_proxy_link(PROXY_LINK).as_deref(),
            Some("tg://webproxy?server=lk.example.com&secret=dd0123456789abcdef0123456789abcdef")
        );
    }

    #[test]
    fn web_proxy_link_uses_base_path_and_https_scheme() {
        let mut config = sample_config();
        config.web_proxy = WebProxyConfig {
            host: Some("joy.example.com".to_string()),
            secret_mode: WebSecretMode::Dd,
            base_path: Some(" /chill/ ".to_string()),
            link_scheme: WebLinkScheme::Https,
            ..WebProxyConfig::default()
        };

        assert_eq!(
            config.web_proxy_link(PROXY_LINK).as_deref(),
            Some(
                "https://t.me/webproxy?server=joy.example.com%2Fchill&secret=cN0BI0VniavN7wEjRWeJq83v"
            )
        );
    }

    #[test]
    fn web_proxy_link_is_absent_with_invalid_base_path() {
        let mut config = sample_config();
        config.web_proxy.host = Some("joy.example.com".to_string());
        for path in ["chi ll", "a//b", "_chill", "chill/-x", &"a".repeat(129)] {
            config.web_proxy.base_path = Some(path.to_string());
            assert_eq!(config.web_proxy_link(PROXY_LINK), None, "path {path:?}");
            let warnings = config.validate_web_sections().unwrap();
            assert!(
                warnings.iter().any(|w| w.contains("web_proxy.base_path")),
                "{warnings:?}"
            );
        }
    }

    #[test]
    fn manage_profiles_warnings_and_drain_range() {
        let mut config = sample_config();
        assert_eq!(config.web_proxy.effective_reload_drain_secs(), 300);
        config.web_proxy.manage_profiles = true;
        let warnings = config.validate_web_sections().unwrap();
        assert!(
            warnings.iter().any(|w| w.contains("manage_profiles")),
            "{warnings:?}"
        );

        config.telemt_api.enabled = true;
        config.web_proxy.host = Some("joy.example.com".to_string());
        assert!(config.validate_web_sections().unwrap().is_empty());

        config.web_proxy.reload_drain_secs = Some(0);
        assert!(config.validate_web_sections().is_err());
        config.web_proxy.reload_drain_secs = Some(3601);
        assert!(config.validate_web_sections().is_err());
        config.web_proxy.reload_drain_secs = Some(60);
        assert_eq!(config.web_proxy.effective_reload_drain_secs(), 60);
    }

    #[test]
    fn normalized_base_path_accepts_telemt_grammar() {
        let mut web = WebProxyConfig::default();
        assert_eq!(web.normalized_base_path(), Ok(None));
        for (raw, expected) in [
            ("", None),
            ("  ", None),
            ("/", None),
            ("chill", Some("chill")),
            ("/telegram/web/", Some("telegram/web")),
            ("MixedCase/a_b-9", Some("MixedCase/a_b-9")),
        ] {
            web.base_path = Some(raw.to_string());
            assert_eq!(web.normalized_base_path(), Ok(expected), "path {raw:?}");
        }
    }

    #[test]
    fn web_proxy_link_ignores_invalid_host() {
        let mut config = sample_config();
        for host in [
            "",
            "lk.example.com/path",
            "https://lk.example.com",
            "lk example.com",
        ] {
            config.web_proxy.host = Some(host.to_string());
            assert_eq!(config.web_proxy_link(PROXY_LINK), None, "host {host:?}");
        }
    }

    #[test]
    fn with_web_proxy_link_prepends_block_before_text() {
        let mut config = sample_config();
        config.web_proxy.host = Some("lk.example.com".to_string());

        let text = config.with_web_proxy_link("Ваша ссылка <1 & 2>:\n\nX".to_string(), PROXY_LINK);

        assert_eq!(
            text,
            "Рекомендуемый вариант: <a href=\"https://t.me/webproxy?server=lk.example.com&amp;secret=dd0123456789abcdef0123456789abcdef\">WEB-proxy</a>\n\n\
             Ваша ссылка &lt;1 &amp; 2&gt;:\n\nX"
        );
    }

    #[test]
    fn with_web_proxy_link_uses_custom_template() {
        let mut config = sample_config();
        config.web_proxy.host = Some("lk.example.com".to_string());
        config.bot_messages.web_link_template = Some("WEB: {web_link}".to_string());

        assert_eq!(
            config.with_web_proxy_link("A".to_string(), PROXY_LINK),
            "WEB: tg://webproxy?server=lk.example.com&secret=dd0123456789abcdef0123456789abcdef\n\nA"
        );
    }

    #[test]
    fn with_web_proxy_link_keeps_text_when_secret_is_unknown() {
        let mut config = sample_config();
        config.web_proxy.host = Some("lk.example.com".to_string());

        assert_eq!(
            config.with_web_proxy_link("A".to_string(), "tg://proxy?server=x&port=443"),
            "A"
        );
    }

    #[test]
    fn web_proxy_config_deserializes_from_toml() {
        let parsed: WebProxyConfig = toml::from_str(
            "host = \"lk.example.com\"\nsecret_mode = \"plain\"\nbase_path = \"chill\"\nlink_scheme = \"https\"\n",
        )
        .unwrap();

        assert_eq!(parsed.host.as_deref(), Some("lk.example.com"));
        assert_eq!(parsed.secret_mode, WebSecretMode::Plain);
        assert_eq!(parsed.base_path.as_deref(), Some("chill"));
        assert_eq!(parsed.link_scheme, WebLinkScheme::Https);
        let default = WebProxyConfig::default();
        assert_eq!(default.secret_mode, WebSecretMode::Dd);
        assert_eq!(default.base_path, None);
        assert_eq!(default.link_scheme, WebLinkScheme::Tg);
    }

    #[test]
    fn donation_text_is_absent_when_empty() {
        let mut messages = BotMessages::default();
        assert_eq!(messages.donation_text(), None);
        messages.donation_text = Some(" \n ".to_string());
        assert_eq!(messages.donation_text(), None);
        messages.donation_text = Some(" Карта: 0000 ".to_string());
        assert_eq!(messages.donation_text(), Some("Карта: 0000"));
    }

    #[test]
    fn feedback_texts_use_defaults_and_template() {
        let mut messages = BotMessages::default();
        assert!(
            messages
                .feedback_prompt_or_default()
                .starts_with("Напишите")
        );
        assert!(
            messages
                .feedback_sent_or_default()
                .starts_with("Сообщение отправлено")
        );
        assert_eq!(
            messages.feedback_reply_header_or_default(),
            "💬 Ответ администратора:"
        );
        assert_eq!(
            messages.admin_feedback_text(42, None, Some("Иван")),
            "✉️ Обратная связь\n User ID: 42\n Username: @—\n Имя: Иван"
        );

        messages.feedback_sent = Some("  ".to_string());
        messages.admin_feedback_template = Some("FB {user_id} @{username}".to_string());
        assert!(
            messages
                .feedback_sent_or_default()
                .starts_with("Сообщение отправлено")
        );
        assert_eq!(
            messages.admin_feedback_text(7, Some("nick"), None),
            "FB 7 @nick"
        );
    }

    #[test]
    fn bot_messages_return_defaults_for_empty_values() {
        let messages = BotMessages {
            start_without_invite: None,
            invite_manual_prompt: Some("   ".to_string()),
            invite_followup_prompt: None,
            ..Default::default()
        };

        assert!(
            messages
                .invite_manual_prompt_or_default()
                .contains("Введите")
        );
        assert!(
            messages
                .invite_followup_prompt_or_default()
                .contains("invite-токен")
        );
    }

    #[test]
    fn configured_bot_username_normalizes_input() {
        let config = sample_config();

        assert_eq!(
            config.configured_bot_username().as_deref(),
            Some("TelemtAdmin")
        );
    }

    #[test]
    fn resolved_bot_username_prefers_config_over_get_me() {
        let config = sample_config();

        assert_eq!(
            config
                .resolved_bot_username(Some("@AnotherBot".to_string()))
                .as_deref(),
            Some("TelemtAdmin")
        );
    }

    #[test]
    fn runtime_helpers_apply_defaults_and_trim_values() {
        let mut config = sample_config();
        assert_eq!(config.effective_runtime_mode(), default_runtime_mode());
        assert_eq!(config.effective_systemd_unit(), "telemt.service");
        assert_eq!(config.effective_external_label(), None);

        config.runtime = Some(RuntimeSection {
            mode: RuntimeMode::External,
            service_name: Some(" custom.service ".to_string()),
            label: Some(" external supervisor ".to_string()),
        });

        assert_eq!(config.effective_runtime_mode(), RuntimeMode::External);
        assert_eq!(config.effective_systemd_unit(), "custom.service");
        assert_eq!(
            config.effective_external_label().as_deref(),
            Some("external supervisor")
        );
    }

    #[test]
    fn no_access_messages_return_defaults_when_empty() {
        let messages = BotMessages {
            no_access_status_text: None,
            no_access_link_text: Some("   ".to_string()),
            ..Default::default()
        };

        assert!(
            messages
                .no_access_status_or_default()
                .contains("invite-токен")
        );
        assert!(messages.no_access_link_or_default().contains("нет доступа"));
    }

    #[test]
    fn no_access_messages_use_custom_values_when_set() {
        let messages = BotMessages {
            no_access_status_text: Some("Custom status".to_string()),
            no_access_link_text: Some("Custom link".to_string()),
            ..Default::default()
        };

        assert_eq!(messages.no_access_status_or_default(), "Custom status");
        assert_eq!(messages.no_access_link_or_default(), "Custom link");
    }

    #[test]
    fn template_warnings_empty_for_defaults_and_valid_templates() {
        assert!(BotMessages::default().template_warnings().is_empty());

        let whitespace = BotMessages {
            user_link_template: Some("   ".to_string()),
            access_approved_template: Some("\n\t".to_string()),
            ..Default::default()
        };
        assert!(whitespace.template_warnings().is_empty());

        let valid = BotMessages {
            user_link_template: Some("Ваша ссылка: {link}".to_string()),
            access_approved_template: Some("Готово: {{link}}".to_string()),
            ..Default::default()
        };
        assert!(valid.template_warnings().is_empty());
    }

    #[test]
    fn template_warnings_detects_missing_link_and_unsupported_web_link() {
        let missing_link = BotMessages {
            user_link_template: Some("Используйте WEB".to_string()),
            ..Default::default()
        };
        let warnings = missing_link.template_warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("user_link_template"));
        assert!(warnings[0].contains("{link}"));

        let web_link_only = BotMessages {
            access_approved_template: Some("Доступ готов.\n\n{web_link}".to_string()),
            ..Default::default()
        };
        let warnings = web_link_only.template_warnings();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("access_approved_template"));
        assert!(warnings[0].contains("{link}"));
        assert!(warnings[1].contains("access_approved_template"));
        assert!(warnings[1].contains("{web_link}"));

        let handlebars_web_link = BotMessages {
            user_link_template: Some("Ссылка: {link}\n{{web_link}}".to_string()),
            ..Default::default()
        };
        let warnings = handlebars_web_link.template_warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("{web_link}"));
    }
}
