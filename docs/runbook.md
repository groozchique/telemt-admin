# Runbook: rollout и эксплуатация `telemt` control API

## Назначение

Как включить и проверить API-first интеграцию `telemt-admin` с `telemt` и как откатиться на legacy-путь, если что-то пошло не так.

## Docker / `runtime = external`

Если бот запущен в контейнере без доступа к host systemd:

- задайте в `telemt-admin.toml` секцию `[runtime]` с `mode = "external"` (или `none`);
- убедитесь, что `[telemt_api].base_url` указывает на реальный адрес control API (имя сервиса в Docker-сети, а не только `127.0.0.1`);
- для чисто API-сценария рекомендуется `allow_file_fallback = false`.
- текущий пример Compose предполагает именно API-only путь: конфиг `telemt-admin` монтируется read-only, а общий write-path к `telemt.toml` не настраивается;
- если нужен legacy fallback с записью в `telemt.toml`, потребуется отдельный RW mount/volume и явное понимание, что этот сценарий не покрывается примером `deploy/compose/docker-compose.telemt-admin.example.yml`.

Кнопки start/stop/restart/reload на экране `/service` в этих режимах скрыты; диагностика идёт через control API.

Переменные `TELEMT_ADMIN__*` (whitelist) применяются после TOML и удобны для Compose; см. `docs/adr/004-config-sources-and-docker-defaults.md`.

## Observability-стек (Docker Compose)

Для полноценного наблюдения за `telemt` доступен compose-файл `deploy/compose/docker-compose.observability.yml`. Он поднимает:

- `telemt` — MTProto-прокси;
- `telemt-admin` — Telegram-бот;
- `prometheus` — TSDB и scraper метрик;
- `grafana` — визуализация с преднастроенным дашбордом `Telemt Overview`.

Все сервисы работают в одной Docker-сети `telemt-net`. Prometheus достаёт до `telemt:9091/metrics` по внутреннему DNS.

### Предварительные условия

1. Подготовьте `config/telemt.toml` с `server.api.enabled = true` и `listen = "0.0.0.0:9091"` (внутри контейнера должен быть доступен bind на все интерфейсы).
2. Убедитесь, что `server.api.whitelist` включает Docker-подсеть. Минимальный вариант:
   ```toml
   whitelist = ["127.0.0.1/32", "::1/128", "172.16.0.0/12"]
   ```
   (точная подсеть зависит от Docker daemon settings; при необходимости укажите конкретную CIDR сети `telemt-net`.)
3. Подготовьте `config/telemt-admin.toml` и `.env` (см. `deploy/compose/README.md`).

### Запуск

```bash
cd deploy/compose
docker compose -f docker-compose.observability.yml up -d
```

### Доступ

- Prometheus: `http://<host>:9090`
- Grafana: `http://<host>:3000` (логин/пароль из `.env`, по умолчанию `admin` / `admin`)

### Если /metrics требует авторизации

Если `telemt` требует тот же `auth_header` на `/metrics`, что и на control API:

1. Отредактируйте `config/prometheus.yml`:
   ```yaml
   scrape_configs:
     - job_name: 'telemt'
       static_configs:
         - targets: ['telemt:9091']
       metrics_path: '/metrics'
       authorization:
         type: Bearer
         credentials: "<тот же токен, что и в telemt.toml>"
   ```
2. Перезапустите Prometheus: `docker compose -f docker-compose.observability.yml restart prometheus`.

### Если метрики на отдельном порту

Если `telemt` отдаёт `/metrics` на порту, отличном от `9091`, измените `targets` в `config/prometheus.yml` и перезапустите Prometheus.

### Примечание по именам метрик

Grafana-дашборд использует ожидаемые имена метрик на основе структур control API (`telemt_uptime_seconds`, `telemt_current_connections`, `telemt_traffic_bytes_total` и др.). Если в вашей версии `telemt` имена отличаются, отредактируйте queries в дашборде через UI Grafana (или в JSON `config/grafana/dashboards/telemt-dashboard.json`) после развёртывания.

## Группы, рассылка, импорт и тексты бота

- **Группы**: таблицы `user_groups` и `user_group_members`; опциональный общий срок группы — `user_groups.expires_at` (unix). В UI доступны сценарии «задать/изменить срок», «снять срок» и «применить срок группы ко всем»; последний выполняет PATCH `expiration` для участников (нужен включённый `[telemt_api]`).
- **WEB-профили** (`[web_proxy] manage_profiles`, ADR 006): при одобрении бот добавляет профиль через `PATCH /v1/config` и запускает reload `telemt` в режиме drain (`reload_drain_secs`, по умолчанию 300 с); при запуске добавляет профили пользователям `tg_*`, у которых их нет (в логе `Missing WEB profiles added`); перед удалением пользователя профиль снимается всегда, а если удаление не прошло, возвращается (`WEB profile restored after failed user deletion`). Каждый такой reload после drain закрывает сессии старой генерации, и клиенты переподключаются. Ход reload: `GET /v1/system/reload/{id}`, в логах бота — `telemt reload accepted after WEB profile change`. Если reload не прошёл, профиль сохранён в конфиге, но не активен до следующего reload.
- **Обратная связь**: сообщение пользователя копируется всем `admin_ids` с заголовком и кнопкой «Ответить»; ответ админа уходит пользователю с кнопкой продолжить переписку. Из Mini App (`POST /api/feedback`) приходит только текст до 3000 символов: заголовок с кнопкой «Ответить» и текст ответом на него. История в БД не хранится. От одного пользователя принимается не больше одного сообщения в минуту (бот и Mini App считаются вместе; части альбома — одно сообщение), остальным бот отвечает, через сколько секунд можно написать снова, а Mini App получает `429`. Пауза хранится в памяти и сбрасывается при рестарте. Если пользователь заблокировал бота, админ получит ошибку доставки.
- **Рассылка («📢 Сообщение»)**: одно текстовое сообщение всем пользователям со статусом `approved`; учитывайте лимиты Telegram и то, что бот не доставит сообщение пользователям, которые ни разу не взаимодействовали с ботом.
- **Рассылка новых ссылок («🔗 Новые ссылки»)**: снимает снимок всех `approved`-пользователей в таблицы `link_broadcast_jobs` и `link_broadcast_recipients` (одновременно активна только одна задача) и отправляет каждому свежесформированное сообщение со ссылками (как в `/link`: WEB-ссылка первой, MTProxy-ссылка второй + срок/квота). Отозванные пользователи пропускаются на лету, при рестарте незавершённая рассылка восстанавливается (`processing` → `pending`) и продолжается автоматически, из экрана статуса её можно обновить или остановить.
- **Импорт из telemt**: по числовому Telegram user id, только при `telemt_api.enabled`; локальная запись создаётся без сохранённого секрета (ссылки строятся через control API при `prefer_api_links` и т.п.).
- **Автоподхват existing user**: если локальной записи ещё нет, но пользователь уже существует в `telemt API` как `tg_<id>`, user flow (`/start`, `/link`, invite) может автоматически импортировать его в локальную БД. Для invite-перехода такого пользователя `usage_count` не увеличивается.
- **Тексты**: секция `[bot_messages]` и env `TELEMT_ADMIN__BOT_MESSAGES__*` (см. `src/config.rs`). Помимо `/start`, можно переопределять шаблон ссылки `{link}`, текст авто-одобрения, сообщения вокруг рассылки, а также тексты главного экрана (`admin_home_text`), user home для разных статусов (`user_home_approved`, `user_home_pending`, `user_home_rejected`, `user_home_deleted`), инструкцию по подключению (`usage_guide_text`), справку (`help_admin_text`, `help_user_text`), сообщение о неизвестной команде (`unknown_command_text`), ошибки токенов (`token_error_not_found`, `token_error_revoked`, `token_error_expired`, `token_error_usage_limit`), подтверждение действий над сервисом (`service_action_confirm_template`), уведомления пользователю об удалении, сроке и квоте (`access_revoked_text`, `access_expiring_text`, `access_expired_text`, `quota_warning_text`; плейсхолдеры `{expires_at}`, `{days_left}`, `{used}`, `{quota}`), шаблоны уведомлений администраторам (`admin_notify_new_request_template`, `admin_notify_auto_approve_template`), тексты для пользователя без доступа (`no_access_status_text`, `no_access_link_text`), сообщения «не найдено» (`user_not_found_text`, `token_not_found_text`), ответ на admin deep link для не-админа (`admin_only_deep_link_text`) и на непонятный запрос (`fallback_unknown_request_text`). Тексты обратной связи (`feedback_prompt`, `feedback_sent`, `feedback_reply_header`, `admin_feedback_template`) и пожертвования (`donation_text`; без него кнопка «Пожертвование» скрыта) задаются только в TOML, env для них нет. Доступные плейсхолдеры: `{link}`, `{web_link}`, `{audience}`, `{action}`, `{id}`, `{user_id}`, `{username}`, `{display_name}`, `{time}`, `{invite_token_id}`, `{ok}`, `{failed}`, `{total}`; в `admin_notify_auto_approve_template` ещё `{token}`, `{token_id}`, `{mode}`, `{expires_at}`, `{usage_count}`, `{max_usage}`, `{created_by}`.

## Предусловия

На стороне `telemt`:

- включён `[server.api]`;
- задан безопасный `listen`, обычно `127.0.0.1:9091`;
- настроен `auth_header`;
- при необходимости настроен `whitelist`.

На стороне `telemt-admin`:

- задана секция `[telemt_api]`;
- `base_url` указывает на фактический bind control API;
- `auth_header` в точности совпадает с `server.api.auth_header`;
- если используется фоновый мониторинг, настроена секция `[notifications]`.

## Рекомендуемая конфигурация

Пример `telemt.toml`:

```toml
[server.api]
enabled = true
listen = "127.0.0.1:9091"
whitelist = ["127.0.0.1/32", "::1/128"]
auth_header = "Bearer <generated-secret>"
```

Пример `telemt-admin.toml`:

```toml
[telemt_api]
enabled = true
base_url = "http://127.0.0.1:9091"
auth_header = "Bearer <generated-secret>"
timeout_ms = 5000
allow_file_fallback = true
prefer_api_links = true

[notifications]
enabled = true
health_check_interval_secs = 60
notify_on_health_change = true
notify_on_runtime_alerts = true
notify_on_new_request = true
```

## Порядок rollout

### Фаза 1. Подготовка

- задеплоить версию `telemt-admin` с `telemt_backend`;
- оставить fallback включённым;
- проверить, что legacy-путь всё ещё работает.

### Фаза 2. Включение API backend

- настроить `[server.api]` в `telemt`;
- выполнить restart `telemt`, если менялись параметры `server.api`;
- включить `[telemt_api].enabled = true` в `telemt-admin`;
- проверить или задать политику `[notifications]` в `telemt-admin`;
- перезапустить `telemt-admin`.

### Фаза 3. Подтверждение работоспособности

Проверить вручную:

1. создать пользователя через auto-approve токен;
2. вручную одобрить pending-заявку;
3. запросить `/link` для уже существующего пользователя;
4. удалить пользователя;
5. открыть `/service` и убедиться, что видны:
   - systemd state;
   - health control API;
   - runtime/system info;
   - security posture;
   - блок нагрузки (`uptime`, connections, bad connections, handshake timeouts);
   - live connections (`total`, `ME`, `Direct`, `active users`);
   - экран `Top пользователей`.
6. открыть карточку пользователя и убедиться, что:
   - подгружаются live runtime-данные;
   - кнопки изменения лимитов работают через control API.
7. при включённых `[notifications]` проверить, что новые manual-заявки и health/runtime alerts приходят администраторам.

## Ожидаемое поведение fallback

Если `allow_file_fallback = true`, при сбое control API допустимо следующее:

- approve/create выполняется через legacy-конфиг и `systemd`;
- `/link` собирается локально по `secret` из SQLite;
- delete идёт через старый путь редактирования `telemt.toml`.

Переход на fallback не должен проходить незаметно для оператора:

- причина деградации должна отражаться в логах;
- sync-метаданные пользователя в SQLite должны помогать понять, что произошло.

## Значение sync-полей в SQLite

- `backend_mode` — какой backend последним успешно применял изменения;
- `last_sync_error` — последний стабильный код деградации или ошибки синхронизации;
- `last_seen_revision` — последняя revision, полученная от control API;
- `last_synced_at` — время последней фиксации sync-состояния.

Семантика записи:

- `backend_mode = control_api` означает, что последнее успешное изменение было применено через control API без ухода на legacy-путь;
- `backend_mode = legacy_file` означает, что последнее успешное изменение было применено через локальный `telemt.toml`/legacy-path;
- `last_seen_revision` заполняется только если сценарий действительно завершился через control API и revision была получена;
- `last_sync_error = NULL` означает, что последнее изменение завершилось без известной деградации, которую нужно подсветить оператору;
- `last_sync_error` не заменяет логи: это короткий стабильный operational code для UI и диагностики.

## Стабильные sync error codes

Сейчас проект использует или резервирует такие коды:

- `degraded_legacy_fallback` — операция должна была идти через control API, но была успешно применена через legacy fallback;
- `user_not_found_in_backend` — локальная запись есть, но удаление/сверка не нашли пользователя в backend;
- `degraded_link_fallback` — резерв под сценарии, где данные пользователя получены, но ссылку пришлось строить локально;
- `api_error_timeout` — резерв под явную фиксацию timeout от control API;
- `api_error_auth` — резерв под ошибки авторизации control API;
- `api_error_revision_conflict` — резерв под конфликты revision/`If-Match`;
- `api_error_not_found` — резерв под сценарии not found на control API.

Когда какие коды пишутся:

- approve и auto-approve очищают `last_sync_error`, если provisioning завершился по чистому API-path;
- approve и auto-approve пишут `degraded_legacy_fallback`, если проект был в режиме `API-first`, но provisioning фактически ушёл в legacy fallback;
- hard ban пишет `user_not_found_in_backend`, если локальный approved-пользователь уже не найден в backend на этапе удаления;
- hard ban пишет `degraded_legacy_fallback`, если delete должен был завершиться через control API, но фактически был выполнен через legacy fallback.

## Фоновый мониторинг и уведомления

Секция `[notifications]` управляет фоновым polling `telemt` API в `telemt-admin`.

- `enabled = true` включает фоновую задачу мониторинга;
- `health_check_interval_secs` задаёт интервал опроса;
- `notify_on_health_change` включает уведомления о:
  - недоступности/восстановлении control API;
  - смене health status;
  - смене `accepting_new_connections`;
  - смене `me_runtime_ready`;
- `notify_on_runtime_alerts` включает уведомления о:
  - появлении/исчезновении `unhealthy upstream`;
  - проблемах и восстановлении `ME self-test` (`KDF`, `time skew`);
- `notify_on_new_request` включает уведомления администраторам о новых manual-заявках.

## Уведомления пользователям о сроке и квоте

Секция `[user_notifications]` (см. `docs/configuration.md`, по умолчанию выключена) запускает отдельную от монитора фоновую задачу `src/user_notifications.rs`. Раз в `check_interval_secs` бот читает `/v1/stats/users` и пишет approved-пользователям `tg_<id>`: за `expiry_warn_days` дней до окончания срока, когда срок истёк (если не больше 7 дней назад) и когда израсходовано `quota_warn_percent` процентов квоты. Пользователи без `expiration` и квоты уведомлений не получают.

- Отметки об отправке хранятся в таблице `user_notifications` (`tg_user_id`, `kind`, `scope`): `kind` — `expiry_warn_<дни>`, `expired` или `quota_warn_<процент>`, `scope` — значение `expiration` или квоты в байтах. Продление срока или новая квота дают новый `scope`, и уведомления приходят снова.
- Отметка ставится до отправки. Если Telegram отклонил сообщение (пользователь заблокировал бота), повтора не будет, в логе `Telegram rejected expiry or quota notification; not retrying`. При сетевой ошибке или `429` отметка снимается, и следующая проверка отправит уведомление снова (`... will retry next check`).
- Ошибка одного пользователя (например, `database is locked`) не прерывает проверку: она пишется в лог `Failed to process user notification`, остальные пользователи получают уведомления в тот же тик.
- Если API `telemt` недоступен, задача пишет warn `Failed to check user expiry and quota` и повторяет проверку на следующем тике.
- Использованный трафик берётся из персистентного `GET /v1/stats/users/quota` (`used_bytes`), а если endpoint недоступен (старая версия `telemt`), используется fallback на `total_octets` из `/v1/stats/users`. Когда расход опускается ниже порога (сброс квоты админом, смена периода квоты или сброс статистики при fallback), отметка этого порога снимается, и при следующем превышении предупреждение придёт снова.
- Срок и трафик видны пользователю под ссылкой в `/link` (кнопка «Получить ссылку») и на вкладке «Доступ» в Mini App.

Об удалении доступа пользователь узнаёт сразу: после успешного удаления (карточка, удаление по ID, «Отключить всех» в группе, Mini App) бот отправляет ему `access_revoked_text`. Ошибка доставки попадает в лог и удаление не отменяет.

На практике:

- если на staging/production уведомления слишком шумные, сначала уменьшайте scope через флаги `notify_on_*`, а не выключайте весь `[telemt_api]`;
- при `notifications.enabled = false` бот остаётся полностью рабочим, но перестаёт слать push-уведомления и health/runtime alerts;
- идентичные уведомления не дублируются чаще чем раз в 5 минут: если состояние флапает, админ получит первый алерт, а повторы будут подавлены до смены текста или истечения таймаута.

## Частичная деградация control API

Экран `/service` показывает не только «всё работает» или «всё сломано».

- systemd/host-runtime, локальная БД, sync-агрегаты и события админа могут отображаться даже если часть control API endpoints недоступна;
- блок `Демон (control API)` зависит от runtime snapshot;
- блок `Нагрузка` зависит от `stats_summary`;
- строки `Live` и экран `Top пользователей` зависят от `connections_summary`;
- если `/v1/runtime/connections/summary` недоступен (например, `runtime_edge_enabled=false`), бот автоматически делает fallback на `/v1/stats/users` и строит top-N самостоятельно;
- если конкретный endpoint недоступен, UI показывает причину ошибки именно в соответствующем блоке, а не скрывает весь экран.

Что проверять оператору:

- если отсутствует только блок `Демон (control API)` — проверить `/v1/health`, `/v1/system/info`, `/v1/runtime/*`, auth header и whitelist;
- если падает только `Нагрузка` или `Top пользователей` — проверить runtime endpoints `/v1/stats/summary` и `/v1/runtime/connections/summary`;
- если в `/service` виден рост `Sync: degraded` или появляются `Sync ошибки`, смотреть коды `last_sync_error` и сопоставлять их с логами fallback/API;
- если Telegram-уведомления приходят, а `/service` показывает частичную деградацию, это ожидаемо: монитор планирует сигналы отдельно от рендеринга UI и не требует полной доступности всех endpoints.

## Когда нужен restart `telemt`

Restart обязателен, если менялись параметры `[server.api]`, включая:

- `enabled`;
- `listen`;
- `whitelist`;
- `auth_header`.

Обычные CRUD-операции над пользователями через control API не должны требовать restart.

## Известные ограничения

- `POST /v1/users/{username}/rotate-secret` в текущем `telemt` не использовать;
- `/metrics` не заменяет control API;
- наличие fallback не должно оправдывать публичную экспозицию control API без auth.
- при `DELETE /v1/users/{username}` ответ `404` трактуется как `user_not_found_in_backend` и не инициирует legacy delete-path автоматически; это защищает от лишнего удаления, но оставляет возможный residual risk для старых legacy-only записей.
- fallback-запись `telemt.toml` старается быть атомарной через temp-file + rename; при `PermissionDenied` на создание temp-файла переходит на прямую запись в целевой файл; при cross-device rename (`EXDEV`) используется fallback `copy + remove`;
- это осознанный reliability-компромисс для окружений вроде `/etc` и контейнеров с overlay-fs.
- `Mutex` внутри `TelemtConfig` сериализует доступ только внутри одного процесса `telemt-admin`; внешние редакторы файла и параллельные писатели вне процесса остаются вне модели.
- self-update выполняет распаковку и замену бинарника в отдельном blocking-контуре, проверяя SHA-256 checksum из релизного `.sha256`-файла; при несовпадении обновление отменяется;
- не предоставляет полноценный application-level rollback при сбое замены после верификации.

## Откат

Если rollout не удался:

1. установить `[telemt_api].enabled = false` в `telemt-admin.toml`;
2. при необходимости отключить `[notifications].enabled`, чтобы убрать фоновые API health-check;
3. оставить `telemt` работающим в прежнем режиме;
4. перезапустить `telemt-admin`;
5. убедиться, что approve, `/link` и delete снова работают через legacy-path.

## Telegram Mini App (ADR 005)

Включение (`/etc/telemt-admin.toml`):

```toml
[webapp]
enabled = true
listen = "127.0.0.1:8090"
public_url = "https://app.example.com/"
# init_data_max_age_secs = 3600
```

Reverse proxy (Caddy): `app.example.com { reverse_proxy 127.0.0.1:8090 }`. HTTP-сервер не публикуется наружу без TLS-терминатора; в Docker — только `127.0.0.1:8090:8090` или внутренняя сеть.

Проверка после запуска:

- в журнале: `Mini App: HTTP-сервер запущен` и `кнопка меню Mini App установлена`;
- `curl -s http://127.0.0.1:8090/healthz` → `ok`;
- `curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:8090/api/me` → `401` (без `initData`);
- в Telegram: кнопка меню бота открывает приложение, админ видит вкладки «Заявки», «Пользователи», «Токены», «Статус».

Если порт занят или `listen` некорректен, бот продолжает работать, приложение не стартует, кнопка меню сбрасывается к стандартной (`Mini App: не удалось открыть порт…`).

Откат: `enabled = false` (или `TELEMT_ADMIN__WEBAPP__ENABLED=false`) и перезапуск — сервер не запускается, кнопка меню возвращается к стандартной.
