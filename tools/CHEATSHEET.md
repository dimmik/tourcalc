# Шпаргалка: частые действия

Собрано 29.12.2026 по командам одной долгой сессии (≈ 2 300 команд): то, что делалось снова и
снова и каждый раз заново выяснялось по коду. **Прежде чем искать в коде, как сделать что-то
из этого, — смотреть сюда.** Новый рецепт, который понадобился второй раз, — дописать сюда же.

Здесь только то, что верно на любой машине. Где на этой машине лежат токены и ключи, — в
настройках машины, не здесь: ниже они обозначены как `<токен tourcalc>`, `<мастер-ключ>`.

## Стенды

| что | адрес | откуда собирается |
|---|---|---|
| прод (Worker) | `https://tc.dimmik.org`, `https://tc-cf.dimmik.org` — один и тот же Worker | мерж в `prod` → «PROD · Cloudflare Worker» |
| бета (Worker) | `https://tc-cf-beta.dimmik.org` | пуш в `beta/**` → «BETA · Cloudflare Worker» |
| старый прод (дроплет, Mongo) | `https://tc-do.dimmik.org` | мерж в `prod` → «PROD · Rust image», дроплет подтягивает образ сам за ≈ 2 мин |
| бета (дроплет, та же Mongo) | `https://tc-beta.dimmik.org` | пуш в `beta/**` → «BETA · Rust image» |

**Cloudflare отвечает 403 на `Python-urllib` и пустой User-Agent:** в `curl` и скриптах
всегда `-A <что-нибудь>`.

**DNS:** имена на дроплете — CNAME на `do01.dimmik.org`, не друг на друга: до 29.12.2026
`tc-beta` и `share` стояли на `tc.dimmik.org` и пропали бы вместе с ним. Имя, на котором уже
есть запись DNS, к Worker-у не привязать (409, код 100117): сначала удалить запись.

**Mongo (Atlas)** раз в день читает cron дроплета через бету —
[`droplet/mongo-ping.sh`](droplet/mongo-ping.sh), итог — в `/var/log/mongo-ping.log`;
о сбое владельцу приходит push (проверка раз в день — на его ноутбуке, вне репозитория).

```sh
curl -s -A tc-check https://tc-cf.dimmik.org/api/Info/version   # commit, build (cf-<sha> на Worker-е), buildType
curl -s -A tc-check https://tc-cf.dimmik.org/api/Info/storage   # Worker: что ждёт коммита в GitHub, sqlBytes, …
```

## Тур по ссылке

Ссылка из приложения — `/goto/<md5 кода доступа>/<id тура>[/вкладка]`. Скачать тур со всеми
версиями (любой хост: прод, бета, локальный, туннель):

```sh
python3 tools/store/fetch-tours.py <вне репозитория>/real.json '<ссылка>'
```

Пишет с правами 600, печатает только id и число версий. Файл — массив в формате сида
(`tc-server import` и `InMemoryFileName` его читают): сам тур, за ним версии.

Вручную — те же два запроса:

```sh
T=$(curl -sf -A tc "$BASE/api/Auth/token/code/<md5>/md5")            # токен для кода
curl -sf -A tc -H "Authorization: bearer $T" "$BASE/api/Tour/<id>"    # тур
#   …/api/Tour/<id>/versions?from=0&count=50   …/api/Tour/<id>/state   …/api/Tour/all/suggested (список)
# администратор: /api/Auth/token/admin/<мастер-ключ> — только подстановкой из файла, не текстом
```

Тур — данные людей: держать вне репозитория (600), не печатать содержимое — только счётчики
и имена полей. Поля тура: `Id`, `Name`, `Persons[]` (`Name`, `GUID`, `Metadata`),
`Spendings[]` (`Description`, `Type` — это категория, суммы, кто за кого), `Menu`,
`Currencies`, `IsVersion`, `GUID`, `StateGUID`.

## Настоящий тур — в тестовые

Репозиторий публичный: только обезличенным.

```sh
python3 tools/tour/anonymize.py real.json out.json --id <новый id> --name "<зачем этот тур>"
```

Имена → Анна, Борис, …; описания трат → «Трата N»; новые `Id`, `GUID`, `StateGUID`; суммы,
категории и меню остаются. Скрипт сам проверяет, что ни имени, ни его первых трёх букв, ни
старого id не осталось, иначе не пишет. Потом:

- дописать тур в конец `rust/fixtures/inmemory-tours.json`;
- поправить число туров в `rust/crates/tc-server/tests/api.rs` (тест списка по коду);
- `cargo test -p tc-server`.

## Локальный сервер

```sh
RUSTUP_TOOLCHAIN=1.98.1 ./rust/build-and-run.sh --port 5401   # --fast: не пересобирать клиент
```

Собирает `rust/target/server/tc-server` и клиент, сид — `rust/fixtures/inmemory-tours.json`,
мастер-ключ `master`, слушает `0.0.0.0`. Сервер с другим сидом или ключом — тот же бинарник с
переменными:

```sh
MasterKey="$(cat <файл со случайным ключом>)" InMemoryFileName=<сид.json> \
StaticFilesDir=rust/crates/tc-web/dist Listen=127.0.0.1:5401 rust/target/server/tc-server
```

Остальные настройки — в `rust/crates/tc-server/src/config.rs` (`StorageType`, `GitHub*`,
`MongoDb*`, `PushNotification*`, `AuthPrivateECDSAKey`, `TokenValidTimeInMinutes`, …).

**Наружу через туннель** (показать владельцу): `cloudflared tunnel --no-autoupdate --url
http://localhost:5401` — адрес `*.trycloudflare.com` в его логе. Сервер за туннелем — только
со случайным `MasterKey` и `Listen=127.0.0.1:…`, а не через `build-and-run.sh` с `master` на
`0.0.0.0`. Остановить и туннель, и сервер, как только посмотрели.

## Снимки экрана

```sh
chrome --headless=new --remote-debugging-port=9240 --remote-allow-origins=* \
  --password-store=basic --mute-audio --user-data-dir=<временная папка> about:blank &
python3 tools/browser/shot.py "$BASE/tour/<id>/stats" out.png \
  --first "$BASE/goto/<md5>/<id>" --width 1100 --height 700 --scale 1
```

`--first` — войти по ссылке (свежий профиль без входа); `--scale 1` — как на обычном мониторе
(по умолчанию 2, как на телефоне); `--full`, `--js` — в шапке скрипта. Потом закрыть Chrome по
PID и удалить профиль.

## Тесты

```sh
cd rust
RUSTUP_TOOLCHAIN=1.98.1 cargo test -p tc-server               # сервер, API, хранилища
RUSTUP_TOOLCHAIN=1.98.1 cargo test -p tc-web --bins [фильтр]  # клиент: --bins, не --lib
RUSTUP_TOOLCHAIN=1.98.1 cargo test -p tc-core
TC_TEST_MONGO=mongodb://127.0.0.1:27017 cargo test -p tc-server --features mongo --test mongo
```

Долгие прогоны — в фоне с выводом в лог. В логе не искать просто `error`: так называется
крейт `thiserror`; искать `^error` и `test result:`.

## CI

```sh
GH_TOKEN="$(cat <токен tourcalc>)" tools/ci/wait.sh <ветка> <начало sha> [минут]   # в фоне
```

Ждёт, пока все сборки коммита закончатся (по умолчанию до 30 мин; образ Rust — ≈ 10–15),
печатает их итог; код 0 — все зелёные, 1 — какая-то нет, 2 — время вышло. Один взгляд без
ожидания:

```sh
GH_TOKEN=… gh api "repos/dimmik/tourcalc/actions/runs?branch=<ветка>&per_page=6" \
  --jq '.workflow_runs[]|"\(.name) \(.head_sha[0:7]) \(.conclusion // .status)"'
GH_TOKEN=… gh workflow run rust-beta.yml --ref <ветка>   # если пуш одних .md сборку не запустил
```

## PR

```sh
GH_TOKEN=… gh pr create --repo dimmik/tourcalc --base prod --head <ветка> --title "…" --body-file <файл>
GH_TOKEN=… gh api -X PATCH repos/dimmik/tourcalc/pulls/<N> -F body=@<файл>   # не gh pr edit: падает на Projects (classic)
GH_TOKEN=… gh api repos/dimmik/tourcalc/pulls/<N> --jq '{state,mergeable,mergeable_state,head:.head.sha[0:7]}'
GH_TOKEN=… gh api -X PUT repos/dimmik/tourcalc/pulls/<N>/merge -f merge_method=merge -f sha=<полный sha головы>
```

`sha=` — мерж не пройдёт, если в ветку успели допушить. Мержить — только по просьбе. После
мержа: `tools/ci/wait.sh prod <sha мержа>`, потом `Info/version` обоих продов.

## Worker

- `python3 cloudflare/main-check.py <адрес> [файл с мастер-ключом]` — заголовки, кэш, всё, что
  `main` добавляет вокруг роутера; последняя строка — итог.
- `python3 -u cloudflare/user-load.py <адрес беты> <файл с мастер-ключом> --users 5
  --minutes 1.5 --delete` — люди в одном туре; `--delete` убирает свой тур.
- Только на бете (`TEST_ROUTES`): `POST /seed` и `POST /crash` с заголовком `X-Master-Key`.
  На проде — 404.
- Устройство, ключи, перенос — `cloudflare/README.md`.

## Контекст и время для журнала

```sh
python3 tools/worklog/span.py --window 400000 ~/.claude/projects/<папка>/<сессия>.jsonl "<текст просьбы>"
```

Начало, контекст в начале, последний ответ и пуши. `--window` — окно модели (по умолчанию
1 000 000; узнать — `/context`).

## Где что в коде (частые поиски)

| что | где |
|---|---|
| маршруты API | `rust/crates/tc-server/src/api/mod.rs` |
| вход, области `code` / `admin` | `rust/crates/tc-server/src/api/auth.rs` |
| запись тура: `PATCH`, `DELETE`, `POST /api/Tour/add/<код>` | `rust/crates/tc-server/src/api/write.rs` |
| настройки сервера (переменные) | `rust/crates/tc-server/src/config.rs` |
| ошибки хранилища (`Refused`, `Stale`, …) | `rust/crates/tc-server/src/store.rs` |
| маршруты клиента (`/goto/…`, `/tour/<id>/<вкладка>`) | `route_of` в `rust/crates/tc-web/src/main.rs` |
| запросы клиента к API | `rust/crates/tc-web/src/api.rs` |
| сохранение и очередь правок | `rust/crates/tc-web/src/sync.rs` |
| кольцо и столбцы статистики | `rust/crates/tc-web/src/chart.rs` |
| базовые стили (`body`, `.tcn-*`) | `<style>` в `rust/crates/tc-web/index.html` |
| остальные стили | `rust/crates/tc-web/css/newui.css`, `mini.css` |
| тексты интерфейса | `rust/crates/tc-web/src/i18n/{mod,en,ru}.rs` |
| справка и журнал изменений | `rust/crates/tc-web/src/help*.html`, `changes.html` |
| Worker: роутер, `/seed`, `/crash`, коммиты в GitHub | `cloudflare/worker/src/lib.rs` |
| тестовые туры | `rust/fixtures/inmemory-tours.json` |
| правка файла с сохранением концов строк | `tools/text/replace.py` (`edit(path, [(old, new)])`) |
