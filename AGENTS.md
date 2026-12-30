# AGENTS.md — FERALIS

## Проект

Нативный браузер для Windows: Rust + Win32 + WebView2 напрямую
(`windows` + `webview2-com`). Без Wry/Tauri и без HTML-оболочки.

## Правила работы

- Отвечай пользователю по-русски и кратко; честно отмечай, что не проверено вживую.
- Сначала читай код и запускай проверки, потом меняй код.
- Соблюдай стек: только `windows` + `webview2-com`; не добавляй Wry/Tauri и не
  добавляй JS-мост к недоверенному контенту (скриптлеты и CSS внедряются со стороны
  хоста через WebView2 API).
- Не ломай `browser_arguments()` и DoH по умолчанию: `FERALIS_DNS=system|off|0|false`
  отключает DoH, `FERALIS_DOH_TEMPLATE=https://...` задаёт другой шаблон.
- Не запускай сборку/тесты, пока работает `rust-browser.exe`: сначала
  `Get-Process rust-browser -ErrorAction SilentlyContinue | Stop-Process -Force`.
- В каждом shell добавляй `$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"`.
- PowerShell может шуметь `NativeCommandError` при успешном выводе cargo — ориентируйся
  на `Finished`, `test result: ok` и коды ошибок компилятора.

## Adblock

- Движок: `adblock-rust 0.14` (`src/adblocker.rs`).
- Сетевые списки: EasyList, EasyPrivacy, uBlock filters (`FILTER_LISTS`) + встроенные
  `BUILTIN_RULES`. Кеш: `%LOCALAPPDATA%\rust-browser\adblock`, TTL 7 дней.
- `quick-fixes.txt` целиком не подключать: правило с `expire=` на
  `googlevideo.com/videoplayback` ломает обычные видеосегменты.
- `SCRIPTLET_RULES` — единственный список с битом доверия
  (`PermissionMask::from_bits(1)`); скачиваемые списки парсятся с
  `ParseOptions::default()`. Не выдавай permission сторонним спискам.
- Скриптлеты внедряются через `AddScriptToExecuteOnDocumentCreated` до `Navigate` и
  из `NavigationStarting`/`NewWindowRequested`; при переходе на сайт без скриптлетов
  регистрация снимается. Не переноси регистрацию только в `NavigationStarting`:
  первая загрузка тогда пропускает документ-старт.
- Косметический CSS внедряется по `DOMContentLoaded` (`ICoreWebView2_2`), а не
  только по `NavigationCompleted`: на YouTube полная загрузка может затянуться,
  хотя DOM уже готов. `NavigationCompleted` остаётся идемпотентной страховкой.
- Ресурсы скриптлетов лежат в `src/ublock-resources.json` (uBlock Origin, GPLv3).
- Анти-adblock обходы (`trusted-edit-inbound-object`, `nano-stb`, `rmnt` и т.п.) не
  добавлять без отдельного решения и проверки.

## Проверки перед отчётом

Из корня репозитория:

```powershell
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
Get-Process rust-browser -ErrorAction SilentlyContinue | Stop-Process -Force
cargo fmt --check
cargo clippy --all-targets
cargo test
cargo build --release
```

Живой отладочный запуск:

```powershell
$env:FERALIS_ADBLOCK_DEBUG = "1"
$env:FERALIS_ADBLOCK_LOG = "$env:TEMP\opencode\adblock-log.txt"
.\target\release\rust-browser.exe https://www.youtube.com/watch?v=jNQXAC9IVRw
```

`# probe` в логе должен показывать `scriptletMarker=true`, `jsonPrune=true`,
`style=true` на YouTube (строка появляется после `# document ready`). Если сеть до
YouTube недоступна, так и сообщи в отчёте. Для отладки через CDP можно добавить
`WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9222` (аргументы
WebView2 объединяет с нашими DoH-аргументами); при нестабильном VPN помогает
`--proxy-server=socks5://127.0.0.1:<порт>`.
