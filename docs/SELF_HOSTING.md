# Свой экземпляр Editor Helper

Из исходников можно поднять **собственный** сервер со своим ботом, ключами и
пользователями. К официальному серверу, боту, каналу и базе пользователей исходники
доступа не дают. Чтобы ваш клиент работал с вашим сервером, вам нужны свои ключи.

## 1. Что понадобится

- Linux-сервер (проверено на Ubuntu 24.04) и reverse proxy с TLS (nginx + Let's Encrypt).
- Свой Telegram-бот (@BotFather) и канал.
- Для файлов больше 20 МБ — свои `api_id`/`api_hash` с my.telegram.org.
- Два репозитория GitHub для релизов клиента: стабильный и бета, бета-репозиторий приватный.
- Rust (stable). Для клиента под Windows ещё MinGW-w64 (gcc), см. `rust/env.ps1`.

## 2. Свои ключи

Ключей два, и оба создаются у вас.

| Ключ | Зачем | Где закрытый ключ | Где открытый |
|---|---|---|---|
| Подпись релизов | клиент ставит только подписанные установщики | у вас, вне сервера (секрет CI или файл) | `eh-shared/src/update_signature.rs` → `TRUSTED_UPDATE_KEYS`, `rust/keys/update-signing-public.pem` |
| Подпись политики | глобальный откат и остановка раздачи | на сервере: `update-policy-key.pem` в папке данных, права 600 | `eh-shared/src/update_policy.rs` → `TRUSTED_POLICY_KEYS`, `rust/keys/update-policy-public.pem` |

Создать пару ключей P-256:

```sh
openssl ecparam -name prime256v1 -genkey -noout | openssl pkcs8 -topk8 -nocrypt -out private.pem
openssl ec -in private.pem -pubout -out public.pem
```

После замены открытых ключей проверьте, что ключи совпадают:

```powershell
powershell -File scripts/check-update-key.ps1
```

Клиент, собранный с официальными ключами, ваши релизы и политику **не примет**, и наоборот. Так и задумано.

## 3. Сервер

```sh
cd rust
cargo build --release -p eh-server   # или cargo zigbuild для glibc 2.35
```

Раскладка на сервере:
- служба под отдельным пользователем без shell;
- бинарник и `wwwroot` принадлежат root, права 755/644;
- данные лежат в отдельной папке с правами 700.

Пример настроек: [`rust/.env.example`](../rust/.env.example). Пример службы systemd:

```ini
[Service]
User=editorhelper
Group=editorhelper
WorkingDirectory=/opt/editor-helper/rust
EnvironmentFile=/opt/editor-helper/.env
ExecStart=/opt/editor-helper/rust/editor-helper-server
Restart=always
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/opt/editor-helper/data
MemoryMax=1G
TasksMax=256
```

nginx:
- проксирует на `127.0.0.1:5080`;
- **перезаписывает** `X-Forwarded-For` значением `$remote_addr`, чтобы клиент не подделал свой адрес;
- передаёт `X-Forwarded-Proto`.

Наружу открыты только 443 и 80 (редирект на 443) и SSH по ключу.

Сервер **не стартует**, если в `Production` включён:
- вход для разработки;
- статичный токен админки;
- локальная папка постов;
- доверие к любому ключу политики.

## 4. Клиент

Укажите адрес своего сервера при сборке: `make-dist.ps1 -ApiBaseUrl https://ваш-сервер`. Затем подпишите установщик своим ключом:

```powershell
powershell -File rust/tools/setup/make-dist.ps1 -SigningKeyPath <private.pem> -ApiBaseUrl https://ваш-сервер
```

`make-dist` сначала прогоняет `rust/tools/release-gate.ps1`: тесты, аудит зависимостей, секреты, ключи.

## 5. Тестовый стенд

Сервер в режиме `Development` с входом для разработки слушает только localhost.
- Готовые проверки — в `rust/tools/demo` (интерфейс) и `rust/tools/rollback` (глобальный откат).
- Ничего из этого не включается в боевой сборке.
