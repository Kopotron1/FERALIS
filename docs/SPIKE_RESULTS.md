# SPIKE_RESULTS — FERALIS

## Автоматические проверки

- `cargo fmt --check` — чисто.
- `cargo clippy --all-targets` — без предупреждений.
- `cargo test` — 17 тестов, все проходят. Покрыты:
  - DoH по умолчанию, отключение системным режимом, валидация шаблона;
  - сетевые встроенные правила (блокировка рекламы/трекеров YouTube и разрешение
    обычных видеосегментов и `/youtubei/v1/player`);
  - что `replace=`-правила не превращаются в блокировку плеера;
  - косметические селекторы YouTube;
  - наличие ресурсов скриптлетов;
  - генерация YouTube-скриптлетов и trusted-правил только с permission-битом;
  - отсутствие скриптлетов на `example.com` и lookalike-домене
    `www.youtube.com.evil.example`.
- `cargo build --release` — собирается.

## Проверка скриптлетов вне браузера

Сгенерированный для YouTube watch-страницы скрипт (≈34–44 КБ в зависимости от
подключённых списков) проверен:

- `node --check` — синтаксис валиден;
- Node-симуляция `fetch`/`XMLHttpRequest`/`JSON.parse` с реалистичным ответом
  `/youtubei/v1/player`:
  - из fetch-ответа исчезают `adPlacements`, `adSlots`, `playerAds` в сыром тексте
    и после `JSON.parse`; `videoDetails` и `streamingData` сохраняются;
  - из XHR-ответа исчезают те же рекламные поля, полезные данные сохраняются;
  - инлайн `JSON.parse` также очищает рекламные поля;
  - запросы к другим эндпоинтам (`/youtubei/v1/next`) не изменяются.

## Живые проверки в WebView2

### YouTube (30.12.2026, через VPN)

Запуск: `target\debug\rust-browser.exe https://www.youtube.com/watch?v=dQw4w9WgXcQ`
с `FERALIS_ADBLOCK_DEBUG=1`; для стабильного канала и CDP-диагностики через
`WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` добавлены
`--proxy-server=socks5://127.0.0.1:10808 --remote-debugging-port=9222`
(без этого VPN-туннель периодически отдавал `ERR_FAILED`/только IPv6 в DNS).

- **Watch-страница, pre-roll:** страница загрузилась, видео сразу воспроизводится
  (`currentTime` растёт, `paused=false`, `duration=213.06 c`). В логе:
  `# scriptlets bytes=43687`, `# docscript done ... ok=true`,
  `# document ready ...`, `# probe {"scriptletMarker":true,"jsonPrune":true,"style":true}`.
- **Состояние плеера через CDP** (через 24 с воспроизведения):
  - `ytInitialPlayerResponse`: `playerAds=0`, `adPlacements=0`, `adSlots=0`;
  - элементы `.video-ads`, `.ytp-ad-module`, `.ytp-ad-player-overlay` и др.
    отсутствуют; класса `ad-showing` нет; рекламного текста нет;
  - `#feralis-adblock` содержит 46 CSS-правил.
- **Mid-roll:** мониторинг с 82-й по 125-ю секунду ролика (каждые 2.5 с):
  `adClass=false`, `adOverlay=false`, `adModule=false`, рекламного текста нет.
- **Второй ролик через SPA-клик** (16-минутное видео, `watch?v=rchjBUd7_ig`):
  URL/заголовок сменились без перезагрузки документа, видео играет
  (`duration=969 c`), маркер скриптлетов и CSS сохранились
  (`marker=true`, 46 правил, `playerAds=0`, `adPlacements=0`, `adSlots=0`,
  `adShowing=false`).
- **Полноэкранный режим:** доверенный клик по `.ytp-fullscreen-button` через CDP
  `Input.dispatchMouseEvent` → `document.fullscreenElement === HTML`,
  `#movie_player.ytp-fullscreen`, панель браузера скрыта, видео занимает всё окно
  под системным заголовком; повторный клик возвращает панель.
- **Главная YouTube:** 4 элемента `ytd-ad-slot-renderer` и 4
  `ytd-in-feed-ad-layout-renderer` присутствуют в DOM, но все скрыты
  (`visible=0`); видимых карточек с текстом «Реклама/Sponsored» нет. В сетевом
  логе заблокированы рекламные запросы, в том числе
  `tpc.googlesyndication.com/simgad/...`, `googleads.g.doubleclick.net/pagead/id`,
  `youtube.com/ptracking?...pltype=adpromoted`.
- **Уход с YouTube на `https://example.com/`:** `# scriptlets bytes=0`,
  старый id удалён; `# probe` → `scriptletMarker=false`, `jsonPrune=false`,
  `style=true`. На возврате на YouTube скриптлеты снова зарегистрированы
  (`scriptletMarker=true`).

### Прочие проверки

- `variety.com`: заблокировано 38+ сетевых запросов (doubleclick, 3lift,
  scorecardresearch, googletagmanager и др.); косметический `<style>` применяется.
- `example.com`: скриптлеты не внедряются (`scriptletMarker=false`), CSS применяется.
- Сценарий «YouTube → example.com» проверен вживую (см. выше).

## Известные ограничения

- Анти-adblock обходы YouTube (`trusted-edit-inbound-object`, `nano-stb`, `rmnt`,
  подмена запросов) не подключены. Если YouTube покажет предупреждение или реклама
  пройдёт — потребуется отдельный разбор и добавление конкретных правил.
- `replace=`-правила adblock-rust не исполняет; вместо них используются
  trusted-скриптлеты для XHR/fetch.
- Не реализованы `$redirect=`-заглушки, процедурные косметические фильтры,
  generic-скрытие по классам/id и scriptlet-исключения.
- Нет вкладок, настоящих popup/OAuth и расширений.
- Полноэкранный режим скрывает панель браузера, но оставляет системный заголовок
  окна (это HTML-fullscreen внутри WebView2, не borderless-режим Windows).
- Проверка mid-roll не гарантирует, что YouTube не пытался выдать рекламу позже
  или на другом ролике: проверены два видео и интервал 82–125 с на первом.
