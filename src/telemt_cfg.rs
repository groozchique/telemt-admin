//! Чтение и обновление конфига telemt (/etc/telemt.toml).

use serde::Deserialize;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::{Arc, Mutex};
use toml_edit::{DocumentMut, Item, Table};

/// Все вспомогательные таблицы `[access.user_*]` telemt, хранящие ключи по имени пользователя.
const ACCESS_USER_TABLES: &[&str] = &[
    "user_enabled",
    "user_ad_tags",
    "user_max_tcp_conns",
    "user_expirations",
    "user_data_quota",
    "user_quota_periods",
    "user_rate_limits",
    "user_source_deny",
    "user_max_unique_ips",
];

/// Параметры для генерации ссылки (host, port, tls_domain).
#[derive(Debug, Clone)]
pub struct TelemtLinkParams {
    pub host: String,
    pub port: u16,
    pub tls_domain: String,
}

/// Минимальная структура для чтения нужных полей telemt.
#[derive(Debug, Deserialize)]
struct TelemtConfigRaw {
    general: Option<GeneralSection>,
    server: Option<ServerSection>,
    censorship: Option<CensorshipSection>,
}

#[derive(Debug, Deserialize)]
struct GeneralSection {
    links: Option<GeneralLinksSection>,
}

#[derive(Debug, Deserialize)]
struct GeneralLinksSection {
    public_host: Option<String>,
    public_port: Option<u16>,
}

#[derive(Debug, Deserialize)]
struct ServerSection {
    port: Option<u16>,
    listeners: Option<Vec<ListenerEntry>>,
}

#[derive(Debug, Deserialize)]
struct ListenerEntry {
    transport: Option<String>,
    port: Option<u16>,
    announce: Option<String>,
    announce_ip: Option<String>,
}

impl ListenerEntry {
    fn is_mtproxy(&self) -> bool {
        self.transport
            .as_deref()
            .map(str::trim)
            .is_none_or(|transport| {
                transport.is_empty() || transport.eq_ignore_ascii_case("mtproxy")
            })
    }
}

fn non_empty_trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[derive(Debug, Deserialize)]
struct CensorshipSection {
    tls_domain: Option<String>,
}

/// Сервис для работы с конфигом telemt.
pub struct TelemtConfig {
    path: std::path::PathBuf,
    write_lock: Mutex<()>,
}

impl TelemtConfig {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
            write_lock: Mutex::new(()),
        }
    }

    /// Читает параметры для генерации ссылки.
    pub fn read_link_params(&self) -> Result<TelemtLinkParams, anyhow::Error> {
        tracing::debug!("Reading link params from {}", self.path.display());
        let content = std::fs::read_to_string(&self.path)
            .map_err(|e| anyhow::anyhow!("Не удалось прочитать {}: {}", self.path.display(), e))?;

        let parsed: TelemtConfigRaw = toml::from_str(&content)
            .map_err(|e| anyhow::anyhow!("Ошибка парсинга telemt конфига: {}", e))?;

        let links_cfg = parsed.general.as_ref().and_then(|g| g.links.as_ref());
        let listeners = parsed
            .server
            .as_ref()
            .and_then(|s| s.listeners.as_deref())
            .unwrap_or(&[]);

        let port = links_cfg
            .and_then(|l| l.public_port)
            .or_else(|| {
                listeners
                    .iter()
                    .filter(|l| l.is_mtproxy())
                    .find_map(|l| l.port)
            })
            .or_else(|| parsed.server.as_ref().and_then(|s| s.port))
            .unwrap_or(443);

        let host = links_cfg
            .and_then(|l| non_empty_trimmed(l.public_host.as_deref()))
            .or_else(|| {
                listeners.iter().filter(|l| l.is_mtproxy()).find_map(|l| {
                    non_empty_trimmed(l.announce.as_deref())
                        .or_else(|| non_empty_trimmed(l.announce_ip.as_deref()))
                })
            })
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Не найден general.links.public_host или announce/announce_ip в server.listeners"
                )
            })?;

        let tls_domain = parsed
            .censorship
            .as_ref()
            .and_then(|c| c.tls_domain.clone())
            .ok_or_else(|| anyhow::anyhow!("Не задан censorship.tls_domain"))?;

        let params = TelemtLinkParams {
            host,
            port,
            tls_domain,
        };
        tracing::debug!(
            host = %params.host,
            port = params.port,
            "Link params loaded from telemt config"
        );
        Ok(params)
    }

    pub async fn read_link_params_offloaded(
        self: Arc<Self>,
    ) -> Result<TelemtLinkParams, anyhow::Error> {
        let path = self.path.display().to_string();
        tokio::task::spawn_blocking(move || self.read_link_params())
            .await
            .map_err(|error| {
                anyhow::anyhow!(
                    "Blocking read_link_params task failed for {}: {}",
                    path,
                    error
                )
            })?
    }

    /// Добавляет или обновляет пользователя в [access.users].
    pub fn upsert_user(&self, username: &str, secret: &str) -> Result<(), anyhow::Error> {
        tracing::info!(username = username, "Upserting user in telemt config");
        let _lock = self
            .write_lock
            .lock()
            .map_err(|e| anyhow::anyhow!("Mutex poisoned: {}", e))?;

        let content = std::fs::read_to_string(&self.path)
            .map_err(|e| anyhow::anyhow!("Не удалось прочитать {}: {}", self.path.display(), e))?;

        let mut doc: DocumentMut = content
            .parse()
            .map_err(|e| anyhow::anyhow!("Ошибка парсинга TOML: {}", e))?;

        if doc.get("access").is_none() {
            doc["access"] = Item::Table(Table::new());
        }

        let access = doc
            .get_mut("access")
            .and_then(|a| a.as_table_mut())
            .ok_or_else(|| anyhow::anyhow!("Секция [access] имеет неверный тип"))?;

        if access.get("users").is_none() {
            access["users"] = Item::Table(Table::new());
        }

        let users = access
            .get_mut("users")
            .and_then(|u| u.as_table_mut())
            .ok_or_else(|| anyhow::anyhow!("Секция [access.users] имеет неверный тип"))?;

        users[username] = Item::Value(toml_edit::Value::from(secret));

        let new_content = doc.to_string();
        self.write_atomic(&new_content)?;
        tracing::info!(username = username, "User upserted in telemt config");
        Ok(())
    }

    pub async fn upsert_user_offloaded(
        self: Arc<Self>,
        username: String,
        secret: String,
    ) -> Result<(), anyhow::Error> {
        let path = self.path.display().to_string();
        tokio::task::spawn_blocking(move || self.upsert_user(&username, &secret))
            .await
            .map_err(|error| {
                anyhow::anyhow!("Blocking upsert_user task failed for {}: {}", path, error)
            })?
    }

    /// Удаляет пользователя из [access.users].
    pub fn remove_user(&self, username: &str) -> Result<bool, anyhow::Error> {
        tracing::info!(username = username, "Removing user from telemt config");
        let _lock = self
            .write_lock
            .lock()
            .map_err(|e| anyhow::anyhow!("Mutex poisoned: {}", e))?;

        let content = std::fs::read_to_string(&self.path)
            .map_err(|e| anyhow::anyhow!("Не удалось прочитать {}: {}", self.path.display(), e))?;

        let mut doc: DocumentMut = content
            .parse()
            .map_err(|e| anyhow::anyhow!("Ошибка парсинга TOML: {}", e))?;

        let Some(access) = doc.get_mut("access").and_then(|a| a.as_table_mut()) else {
            tracing::warn!(
                username = username,
                "Section [access] is missing in telemt config while removing user"
            );
            return Ok(false);
        };

        let Some(users) = access.get_mut("users").and_then(|u| u.as_table_mut()) else {
            tracing::warn!(
                username = username,
                "Section [access.users] is missing in telemt config while removing user"
            );
            return Ok(false);
        };

        let existed = users.contains_key(username);
        users.remove(username);

        let mut modified = existed;
        for &table_name in ACCESS_USER_TABLES {
            if let Some(table) = access.get_mut(table_name).and_then(Item::as_table_like_mut)
                && table.remove(username).is_some()
            {
                modified = true;
            }
        }

        if remove_user_web_profiles(&mut doc, username) {
            modified = true;
        }

        if modified {
            let new_content = doc.to_string();
            self.write_atomic(&new_content)?;
            tracing::info!(username = username, "User removed from telemt config");
        } else {
            tracing::warn!(username = username, "User was not found in telemt config");
        }
        Ok(existed)
    }

    pub async fn remove_user_offloaded(
        self: Arc<Self>,
        username: String,
    ) -> Result<bool, anyhow::Error> {
        let path = self.path.display().to_string();
        tokio::task::spawn_blocking(move || self.remove_user(&username))
            .await
            .map_err(|error| {
                anyhow::anyhow!("Blocking remove_user task failed for {}: {}", path, error)
            })?
    }

    fn write_atomic(&self, content: &str) -> Result<(), anyhow::Error> {
        // Дополнительная валидация финального текста перед заменой файла.
        let _: toml::Value = toml::from_str(content)
            .map_err(|e| anyhow::anyhow!("Невалидный TOML перед записью: {}", e))?;

        let parent = self.path.parent().unwrap_or(std::path::Path::new("."));
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let tmp = parent.join(format!(".telemt.toml.{}.{}", std::process::id(), nonce));
        if let Err(err) = std::fs::write(&tmp, content) {
            if err.kind() == ErrorKind::PermissionDenied {
                // В некоторых окружениях есть права на изменение файла, но нет прав
                // на создание новых файлов в директории (например, /etc).
                tracing::warn!(
                    target_path = %self.path.display(),
                    "No permission to create temporary file; falling back to direct write"
                );
                std::fs::write(&self.path, content).map_err(|e| {
                    anyhow::anyhow!(
                        "Не удалось записать {} после fallback: {}",
                        self.path.display(),
                        e
                    )
                })?;
                return Ok(());
            }
            return Err(anyhow::anyhow!(
                "Не удалось записать временный файл: {}",
                err
            ));
        }
        if let Err(e) = std::fs::rename(&tmp, &self.path) {
            if e.raw_os_error() == Some(18) {
                // ERROR_INVALID_PARAMETER / EXDEV — возможно, tmp и target на разных ФС.
                // Fallback: скопировать содержимое и удалить tmp.
                tracing::warn!(
                    tmp_path = %tmp.display(),
                    target_path = %self.path.display(),
                    "Cross-device rename failed; falling back to copy"
                );
                std::fs::copy(&tmp, &self.path).map_err(|e| {
                    anyhow::anyhow!(
                        "Не удалось скопировать временный файл на целевой путь: {}",
                        e
                    )
                })?;
                let _ = std::fs::remove_file(&tmp);
            } else {
                return Err(anyhow::anyhow!(
                    "Не удалось переименовать временный файл: {}",
                    e
                ));
            }
        }
        tracing::debug!(
            tmp_path = %tmp.display(),
            target_path = %self.path.display(),
            "telemt config written atomically"
        );
        Ok(())
    }
}

/// Удаляет профили пользователя из `[[web.vhosts.profiles]]`, если это не оставит
/// vhost пустым при `web.enabled = true`. Возвращает `true`, если конфиг изменился.
fn remove_user_web_profiles(doc: &mut DocumentMut, username: &str) -> bool {
    let Some(web) = doc.get_mut("web").and_then(Item::as_table_mut) else {
        return false;
    };
    let web_enabled = web.get("enabled").and_then(Item::as_bool).unwrap_or(false);
    let Some(vhosts) = web.get_mut("vhosts").and_then(Item::as_array_of_tables_mut) else {
        return false;
    };

    let mut changed = false;
    for vhost in vhosts.iter_mut() {
        let Some(profiles_item) = vhost.get_mut("profiles") else {
            continue;
        };
        match profiles_item {
            Item::ArrayOfTables(profiles) => {
                let matching: Vec<usize> = profiles
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, profile)| {
                        (profile.get("user").and_then(Item::as_str) == Some(username))
                            .then_some(idx)
                    })
                    .collect();
                if matching.is_empty() {
                    continue;
                }
                if web_enabled && matching.len() >= profiles.len() {
                    tracing::warn!(
                        username = username,
                        "Skipping removal of last WEB profile in telemt.toml: telemt rejects empty web.vhosts.profiles when web.enabled = true"
                    );
                    continue;
                }
                for idx in matching.into_iter().rev() {
                    profiles.remove(idx);
                }
                changed = true;
            }
            Item::Value(toml_edit::Value::Array(profiles)) => {
                let matching: Vec<usize> = profiles
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, value)| {
                        let user = value
                            .as_inline_table()
                            .and_then(|table| table.get("user"))
                            .and_then(toml_edit::Value::as_str);
                        (user == Some(username)).then_some(idx)
                    })
                    .collect();
                if matching.is_empty() {
                    continue;
                }
                if web_enabled && matching.len() >= profiles.len() {
                    tracing::warn!(
                        username = username,
                        "Skipping removal of last WEB profile in telemt.toml: telemt rejects empty web.vhosts.profiles when web.enabled = true"
                    );
                    continue;
                }
                for idx in matching.into_iter().rev() {
                    profiles.remove(idx);
                }
                changed = true;
            }
            _ => {}
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::TelemtConfig;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn write_temp_config(content: &str) -> NamedTempFile {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(content.as_bytes()).unwrap();
        file
    }

    #[test]
    fn read_link_params_prefers_general_links_public_host_and_port() {
        let file = write_temp_config(
            r#"
[general.links]
public_host = " public.example.com "
public_port = 9443

[server]
port = 443

[[server.listeners]]
ip = "0.0.0.0"
transport = "mtproxy"
port = 8443
announce = "listener.example.com"

[censorship]
tls_domain = "example.com"
"#,
        );
        let cfg = TelemtConfig::new(file.path());
        let params = cfg.read_link_params().unwrap();
        assert_eq!(params.host, "public.example.com");
        assert_eq!(params.port, 9443);
        assert_eq!(params.tls_domain, "example.com");
    }

    #[test]
    fn read_link_params_skips_web_transport_listeners() {
        let file = write_temp_config(
            r#"
[server]
port = 443

[[server.listeners]]
ip = "127.0.0.1"
transport = "web"
port = 18080
announce = "web.example.com"

[[server.listeners]]
ip = "0.0.0.0"
transport = "mtproxy"
port = 8443
announce = "mtproxy.example.com"

[censorship]
tls_domain = "example.com"
"#,
        );
        let cfg = TelemtConfig::new(file.path());
        let params = cfg.read_link_params().unwrap();
        assert_eq!(params.host, "mtproxy.example.com");
        assert_eq!(params.port, 8443);
    }

    #[test]
    fn read_link_params_falls_back_to_server_port_and_default_443() {
        let file = write_temp_config(
            r#"
[server]
port = 1443

[[server.listeners]]
ip = "0.0.0.0"
announce_ip = "203.0.113.10"

[censorship]
tls_domain = "example.com"
"#,
        );
        let cfg = TelemtConfig::new(file.path());
        let params = cfg.read_link_params().unwrap();
        assert_eq!(params.host, "203.0.113.10");
        assert_eq!(params.port, 1443);

        let default_port_file = write_temp_config(
            r#"
[[server.listeners]]
ip = "0.0.0.0"
announce = "proxy.example.com"

[censorship]
tls_domain = "example.com"
"#,
        );
        let params = TelemtConfig::new(default_port_file.path())
            .read_link_params()
            .unwrap();
        assert_eq!(params.host, "proxy.example.com");
        assert_eq!(params.port, 443);
    }

    #[test]
    fn remove_user_cleans_up_access_tables_and_web_profiles() {
        let file = write_temp_config(
            r#"
[access.users]
tg_1 = "0123456789abcdef0123456789abcdef"
tg_2 = "fedcba9876543210fedcba9876543210"

[access.user_data_quota]
tg_1 = 1048576
tg_2 = 2097152

[access.user_quota_periods]
tg_1 = "monthly"
tg_2 = "daily"

[access.user_expirations]
tg_1 = 2026-12-31T00:00:00Z

[access.user_max_unique_ips]
tg_1 = 3

[access.user_max_tcp_conns]
tg_1 = 10

[web]
enabled = true

[[web.vhosts]]
host = "web.example.com"

[[web.vhosts.profiles]]
user = "tg_1"
secret_mode = "dd"

[[web.vhosts.profiles]]
user = "tg_2"
secret_mode = "dd"
"#,
        );
        let cfg = TelemtConfig::new(file.path());
        assert!(cfg.remove_user("tg_1").unwrap());

        let updated = std::fs::read_to_string(file.path()).unwrap();
        let parsed: toml::Value = toml::from_str(&updated).unwrap();
        assert!(parsed["access"]["users"].get("tg_1").is_none());
        assert!(parsed["access"]["users"].get("tg_2").is_some());
        assert!(parsed["access"]["user_data_quota"].get("tg_1").is_none());
        assert!(parsed["access"]["user_quota_periods"].get("tg_1").is_none());
        assert!(parsed["access"]["user_quota_periods"].get("tg_2").is_some());
        assert!(parsed["access"]["user_expirations"].get("tg_1").is_none());
        assert!(
            parsed["access"]["user_max_unique_ips"]
                .get("tg_1")
                .is_none()
        );
        assert!(parsed["access"]["user_max_tcp_conns"].get("tg_1").is_none());
        let profiles = parsed["web"]["vhosts"][0]["profiles"].as_array().unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0]["user"].as_str(), Some("tg_2"));
    }

    #[test]
    fn remove_user_preserves_last_web_profile_when_web_enabled() {
        let file = write_temp_config(
            r#"
[access.users]
tg_1 = "0123456789abcdef0123456789abcdef"

[web]
enabled = true

[[web.vhosts]]
host = "web.example.com"

[[web.vhosts.profiles]]
user = "tg_1"
secret_mode = "dd"
"#,
        );
        let cfg = TelemtConfig::new(file.path());
        assert!(cfg.remove_user("tg_1").unwrap());

        let updated = std::fs::read_to_string(file.path()).unwrap();
        let parsed: toml::Value = toml::from_str(&updated).unwrap();
        let profiles = parsed["web"]["vhosts"][0]["profiles"].as_array().unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0]["user"].as_str(), Some("tg_1"));
    }

    #[test]
    fn remove_user_removes_last_web_profile_when_web_disabled() {
        let file = write_temp_config(
            r#"
[access.users]
tg_1 = "0123456789abcdef0123456789abcdef"

[web]
enabled = false

[[web.vhosts]]
host = "web.example.com"

[[web.vhosts.profiles]]
user = "tg_1"
secret_mode = "dd"
"#,
        );
        let cfg = TelemtConfig::new(file.path());
        assert!(cfg.remove_user("tg_1").unwrap());

        let updated = std::fs::read_to_string(file.path()).unwrap();
        let parsed: toml::Value = toml::from_str(&updated).unwrap();
        let profiles = parsed["web"]["vhosts"][0]
            .get("profiles")
            .and_then(toml::Value::as_array);
        assert!(profiles.is_none_or(Vec::is_empty));
    }
}
