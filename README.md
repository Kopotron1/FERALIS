# FERALIS

Прототип браузера для Windows на Rust: нативное окно Win32 + WebView2 напрямую
(`windows` + `webview2-com`, без Wry/Tauri и без HTML-оболочки).

## Что уже работает

- Одно окно: кнопки «назад / вперёд / обновить», адресная строка (Enter — перейти,
  Ctrl+L — фокус, Ctrl+R / F5 — обновить, Alt+←/→ — история).
- Полноэкранный контент (например, видео YouTube): панель браузера скрывается,
  WebView2 занимает всё окно.
- DNS-over-HTTPS (Cloudflare, режим `secure` без plaintext-fallback). Включается по
  умолчанию, потому что системный DNS на машине разработки не резолвит часть
  хостов (в том числе `youtube.com`).
- Блокировщик рекламы на `adblock-rust 0.14`:
  - **сеть** — EasyList, EasyPrivacy, uBlock filters + встроенные правила;
  - **косметика** — скрытие рекламных блоков через локальный `<style>` (уже на
    `DOMContentLoaded`, не дожидаясь полной загрузки медиастраницы);
  - **скриптлеты** — `##+js(...)`-правила для очистки рекламных полей
    (`adPlacements`, `adSlots`, `playerAds` и т.п.) из ответов плеера YouTube:
    `json-prune`, `json-prune-fetch-response`, `json-prune-xhr-response`,
    `json-prune-fetch-response` для `/get_watch`, а также чистка сырого текста
    ответов через `trusted-replace-xhr-response` и `trusted-replace-fetch-response`
    (`trusted-rpfr`).

## Запуск

Нужен установленный WebView2 Runtime (в Windows 10/11 обычно уже есть) и Rust-тулчейн.

```powershell
cd C:\Users\andre\Projects\rust-browser
cargo run --release -- https://www.youtube.com/
```

Или собрать и запускать бинарник напрямую:

```powershell
cargo build --release
.\target\release\rust-browser.exe https://www.youtube.com/
```

Без аргумента открывается `https://example.com/`.
Есть обёртки `scripts\run.ps1` и `run.cmd`:

```powershell
.\scripts\run.ps1                 # собрать release и открыть YouTube
.\scripts\run.ps1 https://variety.com/
.\run.cmd                         # то же через cmd
```

## Переменные окружения

| Переменная | Назначение |
| --- | --- |
| `FERALIS_DNS=system` (или `off`, `0`, `false`) | Отключить DoH и использовать системный DNS. |
| `FERALIS_DOH_TEMPLATE=https://...{?dns}` | Другой HTTPS-шаблон DoH (только `https://`, без пробелов и кавычек). |
| `FERALIS_ADBLOCK_LOG=<путь>` | Писать в файл, какие запросы заблокированы. |
| `FERALIS_ADBLOCK_DEBUG=1` | Добавлять в лог правило блокировки и отладочные строки `# ...` (включая `# probe` с результатом проверки скриптлетов и CSS в странице). |

## Как устроен adblock

- `src/adblocker.rs` — загрузка/кеширование списков, проверка сетевых запросов,
  косметический CSS и сборка скриптлетов для конкретного URL.
- `src/main.rs` — перехват запросов WebView2 (`WebResourceRequested`), инъекция CSS
  по `DOMContentLoaded` (плюс идемпотентная страховка по `NavigationCompleted`,
  который на YouTube может прийти очень поздно) и регистрация скриптлетов на старте
  документа (`AddScriptToExecuteOnDocumentCreated`).
- Скриптлеты регистрируются до `Navigate` (первая загрузка и переходы из адресной
  строки) и повторно в `NavigationStarting` (клики по ссылкам, reload, история), а
  также для `NewWindowRequested`. Повтор для того же URL — no-op. При переходе на
  сайт без скриптлетов старая регистрация удаляется, поэтому правила YouTube не
  утекают на другие сайты. Внутри скриптлеты выполняются только в top-level окне
  (`window === window.top`).
- `src/ublock-resources.json` — ресурсы скриптлетов uBlock Origin, сконвертированные
  в формат `resources.json`, который понимает `adblock-rust`. Файл лежит в репозитории,
  чтобы скриптлеты работали без сети; списки фильтров, наоборот, скачиваются при
  старте и кешируются в `%LOCALAPPDATA%\rust-browser\adblock` (TTL 7 дней).
  Если сети нет, используются кеш и встроенные правила.
- Заблокированный запрос получает пустой ответ `403 Blocked by FERALIS`.
- Профиль WebView2 хранится в `%LOCALAPPDATA%\rust-browser\WebView2`.

### Доверенные скриптлеты и ограничения

- **YouTube in-stream реклама.** Подключены только отобранные правила очистки
  ответов плеера YouTube (`SCRIPTLET_RULES` в `src/adblocker.rs`), включая
  `trusted-replace-xhr-response` и `trusted-rpfr`. Бит доверия
  (`PermissionMask::from_bits(1)`) выдаётся только этому встроенному списку;
  скачиваемые EasyList/EasyPrivacy/uBlock filters парсятся без него, поэтому
  `trusted-*`-правила из сторонних списков не исполняются.
- Список `quick-fixes.txt` целиком не подключается. Анти-adblock скриптлеты
  (`trusted-edit-inbound-object`, `nano-stb`, `rmnt`, подмена запросов и пр.) из
  него сознательно не добавлены. Если YouTube покажет предупреждение «Ad blockers
  violate YouTube's Terms of Service» или реклама всё-таки пройдёт — это известное
  ограничение текущей реализации, а не сбой запуска.
- Не реализованы: подмена тел сетевых ответов через `replace=`-правила adblock
  (вместо этого работает чистка в самих скриптлетах), выдача локальных заглушек
  (`$redirect=` — такие запросы просто блокируются), процедурные косметические
  фильтры (`:has-text`, `:xpath`, `:style`, `:remove`), generic-скрытие по
  классам/id и scriptlet-исключения. `$badfilter` и обычные `$important`/`$domain`
  обрабатываются `adblock-rust`.
- Нет вкладок, настоящих popup/OAuth и расширений; `target=_blank` и `window.open()`
  открываются в этом же окне.
- Прототип не претендует на полноту uBlock Origin: это базовый сетевой + косметический
  + скриптлетный фильтр, достаточный для повседневного просмотра без рекламных баннеров.

## Проверка

```powershell
cargo fmt --check
cargo clippy --all-targets
cargo test
cargo build --release
```

Для отладочного прогона:

```powershell
$env:FERALIS_ADBLOCK_DEBUG = "1"
$env:FERALIS_ADBLOCK_LOG = "$env:TEMP\opencode\adblock-log.txt"
.\target\release\rust-browser.exe https://www.youtube.com/watch?v=jNQXAC9IVRw
```

В логе должны появиться строки `# adblock loaded ...`, `# scriptlets bytes=...`,
`# docscript done ... ok=true`, `# document ready ...` и `# probe ...` с
`scriptletMarker=true`, `jsonPrune=true`, `style=true` на YouTube-странице.

## Структура

```
src/main.rs               окно, панель, WebView2, обработчики событий
src/adblocker.rs          adblock-rust: списки, сеть, косметика, скриптлеты
src/ublock-resources.json ресурсы скриптлетов (uBlock Origin, GPLv3)
src/url.rs                нормализация ввода адресной строки
scripts/run.ps1           сборка и запуск (PowerShell)
run.cmd                   сборка и запуск (cmd)
docs/SPIKE_PLAN.md        план и архитектурные решения
docs/SPIKE_RESULTS.md     результаты проверок и известные ограничения
```

## Лицензии третьих сторон

- EasyList / EasyPrivacy / uBlock filters загружаются во время работы и в репозитории
  не хранятся (EasyList — CC BY-SA 3.0 / GPLv3, uBlock filters — GPLv3).
- `src/ublock-resources.json` — производная от `src/js/resources` uBlock Origin
  (© Raymond Hill, GPL-3.0), сконвертирована в формат ресурсов `adblock-rust`.
