# SPIKE_PLAN — FERALIS

## Цель

Довести прототип браузера до рабочего повседневного состояния: одно окно Win32 с
WebView2, адресная строка, история, полноэкранное видео и рабочий adblock,
включая рекламу внутри роликов YouTube.

## Архитектура

- `src/main.rs` — окно, панель управления, хост WebView2, обработчики событий.
- `src/adblocker.rs` — adblock-rust: списки, сетевые проверки, косметический CSS,
  сборка document-start скриптлетов.
- `src/url.rs` — нормализация ввода адресной строки.
- `src/ublock-resources.json` — ресурсы скриптлетов uBlock Origin в формате
  `resources.json`, вшитые в бинарник.

## Ключевые решения

1. **WebView2 напрямую** (`windows` + `webview2-com`), без Wry/Tauri и без
   HTML-оболочки; никакого JS-моста к недоверенному контенту.
2. **DoH по умолчанию**: `--enable-features=DnsOverHttps --dns-over-https-mode=secure`
   с шаблоном Cloudflare. Отключается через `FERALIS_DNS=system|off|0|false`,
   шаблон меняется через `FERALIS_DOH_TEMPLATE` (только `https://`).
3. **Сеть**: `AddWebResourceRequestedFilter("*", ALL)` + `WebResourceRequested`;
   заблокированные запросы получают пустой `403 Blocked by FERALIS`.
   Списки EasyList, EasyPrivacy, uBlock filters скачиваются параллельно и кешируются
   в `%LOCALAPPDATA%\rust-browser\adblock` (TTL 7 дней). `BUILTIN_RULES` работают
   всегда, в том числе без сети.
4. **Косметика**: только `hide_selectors` (без процедурных и generic class/id),
   один `<style id="feralis-adblock">`, каждый селектор отдельным правилом,
   инъекция по `DOMContentLoaded` (через `ICoreWebView2_2`) с идемпотентной
   страховкой по `NavigationCompleted`: на YouTube `load` может затянуться,
   хотя DOM уже готов.
5. **YouTube in-stream**: `url_cosmetic_resources().injected_script` собирает
   скриптлеты для URL; регистрация через `AddScriptToExecuteOnDocumentCreated`
   выполняется до `Navigate` и повторно из `NavigationStarting`/
   `NewWindowRequested`, чтобы первая загрузка и SPA-переходы получали скриптлеты
   до кода страницы. Старая регистрация снимается при переходе на сайт без
   скриптлетов; гонки поколений обрабатываются в completed-handler.
6. **Доверенные правила**: только собственный `SCRIPTLET_RULES` парсится с
   `PermissionMask::from_bits(1)`. В нём — очистка `adPlacements`/`adSlots`/
   `playerAds` через `json-prune*`, `trusted-replace-xhr-response` и
   `trusted-rpfr` для эндпоинтов плеера YouTube. Скачиваемые списки бит доверия
   не получают.
7. **quick-fixes целиком не подключается**: его сетевое правило с `expire=` на
   `googlevideo.com/videoplayback` ломало обычные видеосегменты; `replace=`-правила
   adblock-rust не исполняет. Анти-adblock обходы из quick-fixes не добавлены.

## Этапы

- [x] Каркас Win32 + WebView2, навигация, история, горячие клавиши.
- [x] DoH по умолчанию и переопределения через env.
- [x] Сетевой adblock + кеш списков + встроенные правила.
- [x] Косметический CSS.
- [x] Ресурсы скриптлетов uBlock Origin и генератор `resources.json`.
- [x] Document-start инъекция скриптлетов и снятие при смене сайта.
- [x] YouTube-правила очистки ответов плеера, включая trusted-варианты.
- [x] Полноэкранный режим контента (скрытие панели).
- [x] Тесты, clippy, release-сборка, документация и скрипты запуска.
- [x] Живой прогон YouTube: воспроизведение, отсутствие pre-roll/видимых
      in-feed слотов, SPA-переход, полноэкранный режим, снятие скриптлетов при
      уходе с YouTube (через VPN; для стабильности использовался локальный
      SOCKS-прокси VPN-клиента).
