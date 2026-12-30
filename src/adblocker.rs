//! Network, cosmetic and scriptlet ad blocking backed by `adblock-rust`.
//!
//! Network/cosmetic filter lists are fetched once and cached under
//! `%LOCALAPPDATA%` (not bundled into the repository, which keeps third-party
//! list licensing out of the repository). A small built-in list is always
//! loaded so blocking still works on a cold/offline start. Scriptlet resources
//! are bundled in `ublock-resources.json` and drive the `##+js(...)` rules that
//! strip in-stream ad payloads from YouTube player responses.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use adblock::{
    Engine,
    lists::{FilterSet, ParseOptions},
    request::Request,
    resources::{PermissionMask, Resource},
};

/// Scriptlet resources (uBlock Origin's `src/js/resources`, GPLv3) converted to
/// adblock-rust's `resources.json` format. `adblock-rust` expands the templates
/// with the arguments from `##+js(...)` rules and gives us one self-contained
/// snippet per page through `url_cosmetic_resources().injected_script`.
const SCRIPTLET_RESOURCES: &str = include_str!("ublock-resources.json");

/// Scriptlet rules from uBlock Origin's "Quick fixes" list that remove YouTube's
/// in-stream ad payloads from the player response before the player reads it:
/// `json-prune` traps `JSON.parse` and the two `*-response` variants strip ad
/// fields from fetch/XHR responses (initial watch load and SPA navigations).
/// The `trusted-*` rules additionally scrub the raw response text, which covers
/// payload shapes that the JSON pruners miss. Only this project-owned list is
/// parsed with the trusted permission bit; the downloaded third-party lists are
/// still parsed without it. Anti-adblock bypass scriptlets (request tampering,
/// `nano-stb`, etc.) from that list are deliberately not used.
const SCRIPTLET_RULES: &str = r#"
! YouTube in-stream ads: prune adPlacements/adSlots/playerAds from player responses.
youtube.com##+js(json-prune, playerResponse.adPlacements playerResponse.playerAds playerResponse.adSlots adPlacements playerAds adSlots legacyImportant)
www.youtube.com##+js(json-prune-fetch-response, playerAds adPlacements adSlots playerResponse.playerAds playerResponse.adPlacements playerResponse.adSlots [].playerResponse.playerAds [].playerResponse.adPlacements [].playerResponse.adSlots, , propsToMatch, /\/player(\?|$)/)
www.youtube.com##+js(json-prune-fetch-response, playerAds adPlacements adSlots playerResponse.playerAds playerResponse.adPlacements playerResponse.adSlots, , propsToMatch, /playlist?/)
m.youtube.com,www.youtube.com,www.youtube-nocookie.com##+js(json-prune-fetch-response, endpoint.watchEndpoint.unserializedPrefetchData.playerResponse.playerAds endpoint.watchEndpoint.unserializedPrefetchData.playerResponse.adPlacements endpoint.watchEndpoint.unserializedPrefetchData.playerResponse.adSlots, , propsToMatch, /resolve_url?)
www.youtube.com##+js(json-prune-xhr-response, playerAds adPlacements adSlots playerResponse.playerAds playerResponse.adPlacements playerResponse.adSlots [].playerResponse.playerAds [].playerResponse.adPlacements [].playerResponse.adSlots, , propsToMatch, /\/player(?:\?.+)?$/)
youtube.com##+js(json-prune, entries.[-].command.reelWatchEndpoint.adClientParams.isAd)
! Raw-response cleanup from Quick fixes (trusted scriptlets, whitelisted above).
tv.youtube.com##+js(trusted-replace-xhr-response, '"adPlacements"', '"no_ads"', /playlist\?list=|\/player(?:\?.+)?$|watch\?[tv]=/)
www.youtube.com##+js(trusted-replace-xhr-response, /"adPlacements.*?([A-Z]"\}|"\}{2\,4})\}\]\,/, , /playlist\?list=|\/player(?:\?.+)?$|watch\?[tv]=/)
www.youtube.com##+js(trusted-replace-xhr-response, /"adPlacements.*?("adSlots"|"adBreakHeartbeatParams")/gms, $1, /\/player(?:\?.+)?$/)
www.youtube.com##+js(trusted-rpfr, '"adPlacements"', '"no_ads"', player?)
www.youtube.com##+js(trusted-rpfr, '"adSlots"', '"no_ads"', player?)
www.youtube.com##+js(trusted-rpfr, '"adSlots"', '"no_ads"', /^\W+$/)
www.youtube.com##+js(trusted-rpfr, '"adSlots"', '"no_ads"', /get_watch?)
www.youtube.com##+js(json-prune-fetch-response, playerAds adPlacements adSlots playerResponse.playerAds playerResponse.adPlacements playerResponse.adSlots, , propsToMatch, /get_watch/)
"#;

/// Only our own `SCRIPTLET_RULES` list is parsed with the trusted-scriptlet
/// permission; EasyList/EasyPrivacy/uBlock filters never get it.
fn scriptlet_parse_options() -> ParseOptions {
    ParseOptions {
        permissions: PermissionMask::from_bits(1),
        ..Default::default()
    }
}

/// JavaScript evaluated through `ExecuteScript` in debug mode to confirm that
/// the document-start scriptlets and the CSS `<style>` element are present.
pub const DIAGNOSTIC_PROBE: &str = r#"JSON.stringify((function(){var r={};try{r.scriptletMarker=window.__feralisScriptletInjected===true;r.jsonPrune=(function(){var o=JSON.parse('{"feralisProbe":1,"adPlacements":[1],"adSlots":[1]}');return o.feralisProbe===1&&!('adPlacements' in o)&&!('adSlots' in o);})();}catch(e){r.error=String(e);}r.style=!!document.getElementById('feralis-adblock');return r;})())"#;

/// Rules maintained by this project. Always loaded, so YouTube's most common
/// ad surfaces and trackers are handled even if remote lists are unavailable.
const BUILTIN_RULES: &str = r#"
! FERALIS built-in network rules
||doubleclick.net^
||googlesyndication.com^
||googleadservices.com^
||googletagservices.com^
||adservice.google.com^
||youtube.com/pagead/
||youtube.com/api/stats/ads
||youtube.com/get_midroll_info
||youtube.com/ptracking
||youtube.com/youtubei/v1/player/ad_break
||googlevideo.com/initplayback?source=youtube&*oad=$xhr,domain=youtube.com
||amazon-adsystem.com^
||taboola.com^
||outbrain.com^

! FERALIS built-in YouTube cosmetic rules
youtube.com##ytd-ad-slot-renderer
youtube.com##ytd-in-feed-ad-layout-renderer
youtube.com##ytd-banner-promo-renderer
youtube.com##ytd-statement-banner-renderer
youtube.com##ytd-display-ad-renderer
youtube.com##ytd-promoted-sparkles-web-renderer
youtube.com##ytd-promoted-video-renderer
youtube.com##ytd-companion-slot-renderer
youtube.com##ytd-action-companion-ad-renderer
youtube.com##ytd-video-masthead-ad-v3-renderer
youtube.com##ytd-primetime-promo-renderer
youtube.com##ytd-merch-shelf-renderer
youtube.com##ytd-rich-section-renderer:has(ytd-statement-banner-renderer)
youtube.com##ytd-rich-item-renderer:has(ytd-ad-slot-renderer)
youtube.com##ytd-rich-item-renderer:has(ytd-in-feed-ad-layout-renderer)
youtube.com##ytd-watch-next-secondary-results-renderer ytd-ad-slot-renderer
youtube.com##ytd-reel-video-renderer:has(ytd-ad-slot-renderer)
youtube.com##ytd-search-pyv-renderer
youtube.com##ytd-shopping-timely-shelf-renderer
youtube.com##.video-ads
youtube.com##.ytp-ad-module
youtube.com##.ytp-ad-overlay-container
youtube.com##.ytp-ad-progress-list
youtube.com##.ytp-ad-image-overlay
youtube.com##.ytp-ad-player-overlay-layout
youtube.com##.ytp-ad-player-overlay
youtube.com##.ytp-ad-survey
youtube.com##.ytp-ad-text-overlay
youtube.com##.ytp-featured-product
youtube.com##.ytp-suggested-action
youtube.com##ytd-engagement-panel-section-list-renderer[target-id="engagement-panel-ads"]
"#;

const CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const FETCH_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

struct FilterList {
    name: &'static str,
    url: &'static str,
    file_name: &'static str,
}

// `quick-fixes.txt` is deliberately not loaded as a whole: it mixes short-lived
// network workarounds with anti-adblock scriptlets and `replace=` rules that
// adblock-rust does not execute. In particular, the `expire=` regex on
// googlevideo videoplayback blocks regular video segments for us. The YouTube
// payload-pruning rules we do want are maintained explicitly in
// `SCRIPTLET_RULES` above.
const FILTER_LISTS: [FilterList; 3] = [
    FilterList {
        name: "EasyList",
        url: "https://easylist.to/easylist/easylist.txt",
        file_name: "easylist.txt",
    },
    FilterList {
        name: "EasyPrivacy",
        url: "https://easylist.to/easylist/easyprivacy.txt",
        file_name: "easyprivacy.txt",
    },
    FilterList {
        name: "uBlock filters",
        url: "https://cdn.jsdelivr.net/gh/uBlockOrigin/uAssets@master/filters/filters.txt",
        file_name: "ublock-filters.txt",
    },
];

/// Shared, cheap-to-clone ad-blocking state for the UI thread.
#[derive(Clone)]
pub struct Adblock {
    engine: Arc<Mutex<Engine>>,
    current_url: Arc<Mutex<String>>,
    log_path: Option<Arc<PathBuf>>,
    debug: bool,
}

impl Adblock {
    /// Build the engine from cached/downloaded lists plus the built-in rules.
    pub fn load(cache_dir: &Path) -> Self {
        let _ = fs::create_dir_all(cache_dir);

        // Fetch/read lists in parallel: a cold start is bounded by the slowest
        // single request, not by the sum of all lists.
        let lists: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = FILTER_LISTS
                .iter()
                .map(|list| scope.spawn(move || load_or_fetch(list, cache_dir)))
                .collect();
            handles
                .into_iter()
                .filter_map(|handle| handle.join().ok().flatten())
                .collect()
        });

        let debug = std::env::var_os("FERALIS_ADBLOCK_DEBUG").is_some();
        let mut filter_set = FilterSet::new(debug);
        filter_set.add_filter_list(BUILTIN_RULES.to_string(), ParseOptions::default());
        filter_set.add_filter_list(SCRIPTLET_RULES.to_string(), scriptlet_parse_options());
        let loaded_lists = lists.len();
        for list in lists {
            filter_set.add_filter_list(list, ParseOptions::default());
        }

        let mut engine = Engine::new_with_filter_set(filter_set);
        let resources: Vec<Resource> =
            serde_json::from_str(SCRIPTLET_RESOURCES).unwrap_or_else(|_| Vec::new());
        let resource_count = resources.len();
        // Network redirects (`$redirect=`) are not served by this prototype, so
        // only scriptlet rendering needs the resource storage.
        engine.use_resources(resources);

        let log_path = std::env::var_os("FERALIS_ADBLOCK_LOG").map(|p| Arc::new(PathBuf::from(p)));
        let adblock = Self {
            engine: Arc::new(Mutex::new(engine)),
            current_url: Arc::new(Mutex::new(String::new())),
            log_path,
            debug,
        };
        adblock.log_line(&format!(
            "# adblock loaded lists={loaded_lists} builtin=true scriptlet_resources={resource_count}"
        ));
        adblock
    }

    /// Append a `#`-prefixed diagnostic line to the adblock log (if configured).
    pub fn log_line(&self, line: &str) {
        let Some(path) = &self.log_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path.as_path())
        {
            let _ = writeln!(file, "{line}");
        }
    }

    pub fn is_debug(&self) -> bool {
        self.debug
    }

    /// Remember the current top-level document URL, used as the source/first
    /// party for subsequent subresource checks and cosmetic filters.
    pub fn set_current_url(&self, url: &str) {
        let mut current = self
            .current_url
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        current.clear();
        current.push_str(url);
    }

    /// Check one network request. `request_type` uses adblock-rust/WebRequest
    /// names: document, script, image, stylesheet, xhr, media, font, websocket...
    pub fn should_block(&self, url: &str, request_type: &str, method: &str) -> bool {
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return false;
        }

        let current = self
            .current_url
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        // A top-level document is its own first party. Subresources use the page
        // currently shown as their source for `$domain=`/third-party matching.
        let source_url = if request_type == "document" || current.is_empty() {
            url
        } else {
            current.as_str()
        };

        let Ok(request) = Request::new(url, source_url, request_type, method) else {
            return false;
        };

        let result = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .check_network_request(&request);
        let blocked = result.should_block();

        if blocked {
            let rule = if self.debug {
                result
                    .filter
                    .and_then(|info| info.raw_line)
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let exception = if self.debug {
                result
                    .exception
                    .and_then(|info| info.raw_line)
                    .unwrap_or_default()
            } else {
                String::new()
            };
            self.log_blocked(url, request_type, &rule, &exception);
        }
        blocked
    }

    /// Scriptlet code that has to run in the page's main world before any page
    /// script (registered through `AddScriptToExecuteOnDocumentCreated`). This
    /// is what removes YouTube's in-stream ad payloads. Returns `None` when no
    /// scriptlet rule matches the URL.
    pub fn scriptlet_script(&self, page_url: &str) -> Option<String> {
        let resources = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .url_cosmetic_resources(page_url);
        let script = resources.injected_script;
        if script.trim().is_empty() {
            return None;
        }
        // WebView2 runs document-created scripts in every frame, while the
        // generated scriptlets were selected for the top-level URL only.
        Some(format!(
            "if (window === window.top) {{\nwindow.__feralisScriptletInjected = true;\n{script}\n}}"
        ))
    }

    /// Build a small `<style>` injection script for hostname-specific cosmetic
    /// rules. Returns `None` when there is nothing to hide on this page.
    ///
    /// This only hides elements via CSS; scriptlets are injected separately at
    /// document start through `scriptlet_script`.
    pub fn cosmetic_script(&self, page_url: &str) -> Option<String> {
        let resources = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .url_cosmetic_resources(page_url);

        let mut selectors: Vec<String> = resources
            .hide_selectors
            .into_iter()
            // Each selector gets its own rule: one selector unsupported by the
            // engine's CSS parser then drops only that rule, not the whole list.
            .filter(|selector| {
                !selector.trim().is_empty()
                    && !selector.contains(['{', '}', '@'])
                    && !selector.contains("</style")
            })
            .collect();
        selectors.sort();
        selectors.dedup();
        if selectors.is_empty() {
            return None;
        }

        let css: String = selectors
            .iter()
            .map(|selector| format!("{selector}{{display:none!important;}}\n"))
            .collect();
        let css_literal = serde_json::to_string(&css).ok()?;
        Some(format!(
            "(function(){{var id='feralis-adblock';var s=document.getElementById(id);\
             if(!s){{s=document.createElement('style');s.id=id;\
             (document.head||document.documentElement).appendChild(s);}}\
             s.textContent={css_literal};}})()"
        ))
    }

    fn log_blocked(&self, url: &str, request_type: &str, rule: &str, exception: &str) {
        let Some(path) = &self.log_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path.as_path())
        {
            if self.debug {
                let _ = writeln!(
                    file,
                    "{request_type}\t{url}\trule={rule:?}\texception={exception:?}"
                );
            } else {
                let _ = writeln!(file, "{request_type}\t{url}");
            }
        }
    }
}

fn load_or_fetch(list: &FilterList, cache_dir: &Path) -> Option<String> {
    let cache_path = cache_dir.join(list.file_name);
    let cached = fs::read_to_string(&cache_path)
        .ok()
        .filter(|text| text.len() > 1_000);

    if let Some(cached) = cached {
        let fresh = fs::metadata(&cache_path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age < CACHE_TTL);
        if fresh {
            return Some(cached);
        }

        return fetch(list).or(Some(cached));
    }

    let fetched = fetch(list)?;
    let _ = fs::write(&cache_path, &fetched);
    Some(fetched)
}

fn fetch(list: &FilterList) -> Option<String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(FETCH_CONNECT_TIMEOUT)
        .timeout(FETCH_TIMEOUT)
        .user_agent(concat!("FERALIS/", env!("CARGO_PKG_VERSION")))
        .build();

    let response = agent.get(list.url).call().ok()?;
    let text = response.into_string().ok()?;
    if text.len() <= 1_000 {
        return None;
    }
    let _ = list.name; // keeps the name available for future diagnostics
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine_from(rules: &str) -> Engine {
        engine_from_with(rules, ParseOptions::default())
    }

    fn engine_from_with(rules: &str, options: ParseOptions) -> Engine {
        let mut set = FilterSet::new(false);
        set.add_filter_list(rules.to_string(), options);
        let mut engine = Engine::new_with_filter_set(set);
        let resources: Vec<Resource> = serde_json::from_str(SCRIPTLET_RESOURCES).unwrap();
        engine.use_resources(resources);
        engine
    }

    fn adblock_from(rules: &str) -> Adblock {
        Adblock {
            engine: Arc::new(Mutex::new(engine_from_with(
                rules,
                scriptlet_parse_options(),
            ))),
            current_url: Arc::new(Mutex::new(String::new())),
            log_path: None,
            debug: false,
        }
    }

    #[test]
    fn builtin_rules_block_common_youtube_and_display_ads() {
        let engine = engine_from(BUILTIN_RULES);
        for (url, kind) in [
            ("https://googleads.g.doubleclick.net/pagead/id", "script"),
            (
                "https://www.youtube.com/pagead/adview?ai=xyz&ad_type=video",
                "xhr",
            ),
            ("https://www.youtube.com/api/stats/ads?ai=xyz", "xhr"),
            ("https://www.youtube.com/get_midroll_info?ai=xyz", "xhr"),
            (
                "https://www.youtube.com/youtubei/v1/player/ad_break?key=x",
                "xhr",
            ),
            (
                "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
                "script",
            ),
        ] {
            let request = Request::new(url, "https://www.youtube.com/", kind, "GET").unwrap();
            assert!(
                engine.check_network_request(&request).should_block(),
                "expected blocked: {url}"
            );
        }
    }

    #[test]
    fn builtin_rules_allow_youtube_content_and_player_api() {
        let engine = engine_from(BUILTIN_RULES);
        for (url, kind) in [
            ("https://www.youtube.com/", "document"),
            ("https://www.youtube.com/watch?v=jNQXAC9IVRw", "document"),
            ("https://www.youtube.com/youtubei/v1/player?key=x", "xhr"),
            (
                "https://rr1---sn.googlevideo.com/videoplayback?id=abc&itag=248",
                "media",
            ),
            ("https://i.ytimg.com/vi/jNQXAC9IVRw/hqdefault.jpg", "image"),
            ("https://www.youtube.com/s/player/abc/base.js", "script"),
            (
                "https://rr1---sn-x.googlevideo.com/videoplayback?expire=4823392522&itag=18&source=youtube&oad=1",
                "xhr",
            ),
        ] {
            let request = Request::new(url, "https://www.youtube.com/", kind, "GET").unwrap();
            assert!(
                !engine.check_network_request(&request).should_block(),
                "must stay allowed: {url}"
            );
        }
    }

    #[test]
    fn ublock_response_replacement_rules_do_not_break_player_requests() {
        // Quick-fixes ships rules like the ones below. We do not implement
        // `replace=` body rewriting, but such rules must never turn into
        // ordinary blocks for YouTube's player XHR.
        let rules = r#"
||www.youtube.com/playlist?list=$xhr,1p,replace=/"adPlacements"/"no_ads"/
||www.youtube.com/youtubei/v1/player?$xhr,1p,replace=/"adPlacements"/"no_ads"/
www.youtube.com##+js(json-prune-fetch-response, adPlacements adSlots, , propsToMatch, /\/player(\?|$)/)
"#;
        let engine = engine_from(rules);
        for url in [
            "https://www.youtube.com/youtubei/v1/player?key=x",
            "https://www.youtube.com/playlist?list=PL123",
        ] {
            let request = Request::new(url, "https://www.youtube.com/", "xhr", "POST").unwrap();
            assert!(
                !engine.check_network_request(&request).should_block(),
                "replace= rule must not block: {url}"
            );
        }
    }

    #[test]
    fn builtin_cosmetic_rules_cover_youtube_ad_surfaces() {
        let engine = engine_from(BUILTIN_RULES);
        let resources = engine.url_cosmetic_resources("https://www.youtube.com/watch?v=abc");
        for selector in [
            "ytd-ad-slot-renderer",
            "ytd-in-feed-ad-layout-renderer",
            "ytd-rich-item-renderer:has(ytd-ad-slot-renderer)",
            ".video-ads",
            ".ytp-ad-module",
        ] {
            assert!(
                resources.hide_selectors.contains(selector),
                "missing cosmetic selector: {selector}"
            );
        }
    }

    #[test]
    fn cosmetic_script_is_none_for_unrelated_page() {
        let adblock = adblock_from(BUILTIN_RULES);
        assert!(adblock.cosmetic_script("https://example.com/").is_none());
    }

    #[test]
    fn scriptlet_resources_cover_youtube_pruning_scriptlets() {
        let resources: Vec<Resource> = serde_json::from_str(SCRIPTLET_RESOURCES).unwrap();
        assert!(resources.len() > 100, "got {} resources", resources.len());
        for name in [
            "json-prune.js",
            "json-prune-fetch-response.js",
            "json-prune-xhr-response.js",
            "object-prune.fn",
            "proxy-apply.fn",
        ] {
            assert!(
                resources.iter().any(|resource| resource.name == name),
                "missing scriptlet resource: {name}"
            );
        }
    }

    #[test]
    fn trusted_youtube_rules_are_rendered_only_with_permission() {
        let trusted = adblock_from(SCRIPTLET_RULES)
            .scriptlet_script("https://www.youtube.com/watch?v=jNQXAC9IVRw")
            .expect("YouTube watch page must receive scriptlets");
        for needle in [
            "trustedReplaceXhrResponse(",
            "trustedReplaceFetchResponse(",
            "jsonPrune(",
            "jsonPruneFetchResponse(",
            "jsonPruneXhrResponse(",
        ] {
            assert!(trusted.contains(needle), "missing scriptlet call: {needle}");
        }
        let untrusted = engine_from_with(SCRIPTLET_RULES, ParseOptions::default())
            .url_cosmetic_resources("https://www.youtube.com/watch?v=jNQXAC9IVRw")
            .injected_script;
        assert!(
            !untrusted.contains("trustedReplaceXhrResponse("),
            "trusted scriptlets must not render without permission"
        );
        assert!(
            !untrusted.contains("trustedReplaceFetchResponse("),
            "trusted scriptlets must not render without permission"
        );
        assert!(untrusted.contains("jsonPrune("));
    }

    #[test]
    fn youtube_pages_get_document_start_scriptlets_only() {
        let adblock = adblock_from(SCRIPTLET_RULES);
        let script = adblock
            .scriptlet_script("https://www.youtube.com/watch?v=jNQXAC9IVRw")
            .expect("YouTube watch page must receive scriptlets");
        for needle in ["adPlacements", "adSlots", "playerAds", "propsToMatch"] {
            assert!(
                script.contains(needle),
                "scriptlet script is missing {needle}: {}",
                &script[..script.len().min(400)]
            );
        }
        assert!(script.contains("window === window.top"));
        assert!(
            adblock.scriptlet_script("https://example.com/").is_none(),
            "unrelated pages must not receive YouTube scriptlets"
        );
        assert!(
            adblock
                .scriptlet_script("https://www.youtube.com.evil.example/")
                .is_none(),
            "hostname rules must not match lookalike domains"
        );
    }
}
