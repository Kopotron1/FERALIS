#![windows_subsystem = "windows"]

//! Single-window WebView2 prototype for the Rust browser project.
//!
//! Scope: one native Win32 frame with a small toolbar (back / forward / reload /
//! address bar / go), one WebView2 controller on the UI STA, and a handful of
//! browser shortcuts. Tabs, real popups/OAuth and extensions are intentionally
//! NOT part of this prototype. Ad blocking (network rules, cosmetic CSS and
//! document-start scriptlets) lives in `adblocker.rs`.

mod adblocker;
mod url;

use std::{
    env,
    ffi::c_void,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

use webview2_com::{
    AcceleratorKeyPressedEventHandler, AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    ContainsFullScreenElementChangedEventHandler, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    DOMContentLoadedEventHandler, DocumentTitleChangedEventHandler, ExecuteScriptCompletedHandler,
    Microsoft::Web::WebView2::Win32::*, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler, SourceChangedEventHandler,
    WebResourceRequestedEventHandler, take_pwstr,
};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi,
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::{
            HiDpi::{self, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow},
            Input::KeyboardAndMouse::{
                EnableWindow, GetKeyState, SetFocus, VK_CONTROL, VK_F5, VK_LEFT, VK_MENU,
                VK_RETURN, VK_RIGHT,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, w},
};

type AnyResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const APP_TITLE: &str = "FERALIS";
const WINDOW_CLASS: PCWSTR = w!("RustBrowserSpikeWindow");
const START_URL: &str = "https://example.com/";

// The local ISP/tunnel DNS on the development machine drops some hostnames
// (notably youtube.com). Chromium's built-in DoH client resolves them directly
// over HTTPS instead. "secure" mode deliberately has no plaintext-DNS fallback,
// so a broken DoH endpoint produces a clear load error instead of silently
// bouncing queries to the filtered resolver.
//
// FERALIS_DNS=system disables this (useful for VPNs and local hosts files).
// FERALIS_DOH_TEMPLATE overrides the resolver URI template.
const DEFAULT_DOH_TEMPLATE: &str = "https://cloudflare-dns.com/dns-query{?dns}";
const SYSTEM_DNS_ARG: &str = "";

/// True while web content (for example a YouTube video) holds the HTML
/// fullscreen element. The toolbar is hidden and WebView2 covers the whole
/// client area until the page leaves fullscreen.
static CONTENT_FULLSCREEN: AtomicBool = AtomicBool::new(false);

fn browser_arguments() -> String {
    let mode = env::var("FERALIS_DNS").ok();
    let template = env::var("FERALIS_DOH_TEMPLATE").ok();
    browser_arguments_for(mode.as_deref(), template.as_deref())
}

fn browser_arguments_for(dns_mode: Option<&str>, doh_template: Option<&str>) -> String {
    let mode = dns_mode.unwrap_or("secure").trim().to_ascii_lowercase();
    if matches!(mode.as_str(), "system" | "off" | "0" | "false") {
        return SYSTEM_DNS_ARG.to_string();
    }

    let template = doh_template
        .map(str::trim)
        .filter(|value| {
            value.starts_with("https://") && !value.chars().any(|c| c.is_whitespace() || c == '"')
        })
        .unwrap_or(DEFAULT_DOH_TEMPLATE);

    format!(
        "--enable-features=DnsOverHttps --dns-over-https-mode=secure --dns-over-https-templates={template}"
    )
}

// Control IDs.
const ID_BACK: i32 = 1001;
const ID_FORWARD: i32 = 1002;
const ID_RELOAD: i32 = 1003;
const ID_OMNIBOX: i32 = 1004;
const ID_GO: i32 = 1005;

// Private window messages.
const WM_APP_NAVIGATE: u32 = WM_APP + 1;
const WM_APP_FOCUS_OMNIBOX: u32 = WM_APP + 2;

const OMNIBOX_SUBCLASS_ID: usize = 1;
const EM_SETSEL: u32 = 0x00B1;

#[derive(Clone, Copy)]
struct Ui {
    main: HWND,
    back: HWND,
    forward: HWND,
    reload: HWND,
    omnibox: HWND,
    go: HWND,
}

struct AppState {
    webview: WebViewHost,
    ui: Ui,
}

struct ComGuard;

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn main() {
    if let Err(error) = run() {
        let message = HSTRING::from(format!("Не удалось запустить прототип:\n\n{error}"));
        unsafe {
            MessageBoxW(
                None,
                PCWSTR(message.as_ptr()),
                w!("FERALIS"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

fn run() -> AnyResult<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    let _com = ComGuard;

    unsafe {
        // Ignore failure: on older Windows the process simply stays DPI-unaware.
        let _ = HiDpi::SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let instance = HINSTANCE(unsafe { GetModuleHandleW(None)?.0 });
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW)? };
    let window_class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hCursor: cursor,
        hbrBackground: unsafe { Gdi::GetSysColorBrush(Gdi::COLOR_BTNFACE) },
        lpszClassName: WINDOW_CLASS,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&window_class);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            WINDOW_CLASS,
            w!("FERALIS"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1280,
            860,
            None,
            None,
            Some(instance),
            None,
        )?
    };

    let ui = create_controls(hwnd, instance)?;

    let start_url = env::args()
        .nth(1)
        .and_then(|arg| url::normalize_address(&arg))
        .unwrap_or_else(|| START_URL.to_string());

    let user_data = user_data_dir();
    let webview = WebViewHost::create(hwnd, ui, &user_data)?;
    unsafe {
        set_window_text(ui.omnibox, &start_url);
    }

    let state = Box::into_raw(Box::new(AppState { webview, ui }));
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
    }
    layout(hwnd);

    {
        let state = unsafe { &*state };
        let _ = state.webview.navigate(&start_url);
    }

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = Gdi::UpdateWindow(hwnd);
    }
    if let Some(state) = unsafe { state_ref(hwnd) } {
        let _ = state.webview.focus();
    }

    let mut message = MSG::default();
    loop {
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 == -1 {
            return Err(windows::core::Error::from_thread().into());
        }
        if result.0 == 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    Ok(())
}

fn app_data_dir() -> PathBuf {
    let base = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir);
    base.join("rust-browser")
}

fn user_data_dir() -> PathBuf {
    let dir = app_data_dir().join("WebView2");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn adblock_cache_dir() -> PathBuf {
    let dir = app_data_dir().join("adblock");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn create_controls(hwnd: HWND, instance: HINSTANCE) -> windows::core::Result<Ui> {
    unsafe {
        let font = Gdi::GetStockObject(Gdi::DEFAULT_GUI_FONT);
        let font_wparam = WPARAM(font.0 as usize);

        let create_button = |id: i32, text: PCWSTR| -> windows::core::Result<HWND> {
            let button = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                text,
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP,
                0,
                0,
                10,
                10,
                Some(hwnd),
                Some(HMENU(id as *mut c_void)),
                Some(instance),
                None,
            )?;
            let _ = SendMessageW(button, WM_SETFONT, Some(font_wparam), Some(LPARAM(1)));
            Ok(button)
        };

        let back = create_button(ID_BACK, w!("←"))?;
        let forward = create_button(ID_FORWARD, w!("→"))?;
        let reload = create_button(ID_RELOAD, w!("↻"))?;
        let go = create_button(ID_GO, w!("Перейти"))?;

        let omnibox = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0,
            0,
            10,
            10,
            Some(hwnd),
            Some(HMENU(ID_OMNIBOX as *mut c_void)),
            Some(instance),
            None,
        )?;
        let _ = SendMessageW(omnibox, WM_SETFONT, Some(font_wparam), Some(LPARAM(1)));

        let _ = EnableWindow(back, false);
        let _ = EnableWindow(forward, false);

        // Subclass the edit control so we get a notification on Enter.
        let _ = SetWindowSubclass(
            omnibox,
            Some(omnibox_subclass_proc),
            OMNIBOX_SUBCLASS_ID,
            hwnd.0 as usize,
        );

        Ok(Ui {
            main: hwnd,
            back,
            forward,
            reload,
            omnibox,
            go,
        })
    }
}

fn layout(hwnd: HWND) {
    let Some(state) = (unsafe { state_ref(hwnd) }) else {
        return;
    };

    unsafe {
        let mut client = RECT::default();
        if GetClientRect(hwnd, &mut client).is_err() {
            return;
        }
        let width = client.right - client.left;
        let height = client.bottom - client.top;
        if width <= 0 || height <= 0 {
            return;
        }

        let dpi = GetDpiForWindow(hwnd);
        let scale = |value: i32| -> i32 {
            let dpi = if dpi == 0 { 96 } else { dpi as i32 };
            ((value as f64 * dpi as f64 / 96.0).round()) as i32
        };

        let content_fullscreen = CONTENT_FULLSCREEN.load(Ordering::Relaxed);
        let toolbar_visibility = if content_fullscreen { SW_HIDE } else { SW_SHOW };
        for control in [
            state.ui.back,
            state.ui.forward,
            state.ui.reload,
            state.ui.omnibox,
            state.ui.go,
        ] {
            let _ = ShowWindow(control, toolbar_visibility);
        }

        if content_fullscreen {
            let _ = state.webview.set_bounds(&RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            });
            return;
        }

        let margin = scale(7);
        let gap = scale(4);
        let button_width = scale(40);
        let go_width = scale(72);
        let control_height = scale(30);
        let top = scale(6);

        let mut x = margin;
        for control in [state.ui.back, state.ui.forward, state.ui.reload] {
            let _ = MoveWindow(control, x, top, button_width, control_height, true);
            x += button_width + gap;
        }

        let go_x = width - margin - go_width;
        let omnibox_width = (go_x - gap - x).max(scale(100));
        let _ = MoveWindow(
            state.ui.omnibox,
            x,
            top + scale(1),
            omnibox_width,
            control_height - scale(2),
            true,
        );
        let _ = MoveWindow(state.ui.go, go_x, top, go_width, control_height, true);

        let toolbar_height = top + control_height + margin;
        let _ = state.webview.set_bounds(&RECT {
            left: 0,
            top: toolbar_height,
            right: width,
            bottom: height,
        });
    }
}

fn navigate_from_omnibox(state: &AppState) {
    let text = unsafe { get_window_text(state.ui.omnibox) };
    let Some(target) = url::normalize_address(&text) else {
        let _ = state.webview.focus();
        return;
    };

    unsafe {
        set_window_text(state.ui.omnibox, &target);
    }
    let _ = state.webview.navigate(&target);
    let _ = state.webview.focus();
}

fn focus_omnibox(state: &AppState) {
    unsafe {
        let _ = SetFocus(Some(state.ui.omnibox));
        SendMessageW(
            state.ui.omnibox,
            EM_SETSEL,
            Some(WPARAM(0)),
            Some(LPARAM(-1)),
        );
    }
}

unsafe fn state_ref(hwnd: HWND) -> Option<&'static AppState> {
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const AppState;
    if pointer.is_null() {
        None
    } else {
        Some(unsafe { &*pointer })
    }
}

unsafe fn set_window_text(hwnd: HWND, text: &str) {
    let text = HSTRING::from(text);
    let _ = unsafe { SetWindowTextW(hwnd, PCWSTR(text.as_ptr())) };
}

unsafe fn get_window_text(hwnd: HWND) -> String {
    let length = unsafe { GetWindowTextLengthW(hwnd) };
    if length <= 0 {
        return String::new();
    }
    let mut buffer = vec![0u16; length as usize + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..copied as usize])
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_SIZE => {
            layout(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            if let Some(state) = unsafe { state_ref(hwnd) } {
                match id {
                    ID_BACK => {
                        let _ = state.webview.go_back();
                        let _ = state.webview.focus();
                    }
                    ID_FORWARD => {
                        let _ = state.webview.go_forward();
                        let _ = state.webview.focus();
                    }
                    ID_RELOAD => {
                        let _ = state.webview.reload();
                        let _ = state.webview.focus();
                    }
                    ID_GO => navigate_from_omnibox(state),
                    _ => {
                        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
                    }
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_APP_NAVIGATE => {
            if let Some(state) = unsafe { state_ref(hwnd) } {
                navigate_from_omnibox(state);
            }
            LRESULT(0)
        }
        WM_APP_FOCUS_OMNIBOX => {
            if let Some(state) = unsafe { state_ref(hwnd) } {
                focus_omnibox(state);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == b'L' as usize && is_key_down(VK_CONTROL) {
                if let Some(state) = unsafe { state_ref(hwnd) } {
                    focus_omnibox(state);
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
                if !pointer.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    // Drops WebViewHost: removes event handlers, then closes controller,
                    // still on the UI STA.
                    drop(Box::from_raw(pointer));
                }
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

unsafe extern "system" fn omnibox_subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    ref_data: usize,
) -> LRESULT {
    unsafe {
        if message == WM_KEYDOWN && wparam.0 == VK_RETURN.0 as usize {
            let main = HWND(ref_data as *mut c_void);
            let _ = PostMessageW(Some(main), WM_APP_NAVIGATE, WPARAM(0), LPARAM(0));
            return LRESULT(0);
        }
        if message == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(omnibox_subclass_proc), OMNIBOX_SUBCLASS_ID);
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}

fn is_key_down(key: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY) -> bool {
    (unsafe { GetKeyState(key.0 as i32) } as u16 & 0x8000) != 0
}

// ---------------------------------------------------------------------------
// WebView2 host
// ---------------------------------------------------------------------------

#[derive(Default)]
struct EventTokens {
    navigation_starting: i64,
    navigation_completed: i64,
    dom_content_loaded: i64,
    source_changed: i64,
    document_title_changed: i64,
    new_window_requested: i64,
    fullscreen_changed: i64,
    accelerator_key_pressed: i64,
    web_resource_requested: i64,
}

/// Tracks the `AddScriptToExecuteOnDocumentCreated` registration that carries
/// the adblock scriptlets for the next top-level document. `generation` makes
/// sure a late completion from an outdated navigation is removed again.
#[derive(Default)]
struct ScriptletRegistration {
    generation: u64,
    script_id: Option<String>,
    /// URL and "had scriptlets" flag for the current (or still pending)
    /// registration. Used to skip duplicate registrations for the same
    /// navigation (the navigation is prepared both before `Navigate` and again
    /// in `NavigationStarting`).
    pending: Option<(String, bool)>,
}

struct WebViewHost {
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
    tokens: EventTokens,
    // Handlers hold their own clones; this keeps the engine owned for the
    // lifetime of the host so the lock inside stays valid.
    adblock: adblocker::Adblock,
    scriptlet_registration: Arc<Mutex<ScriptletRegistration>>,
}

impl WebViewHost {
    fn create(hwnd: HWND, ui: Ui, user_data_dir: &Path) -> AnyResult<Self> {
        let user_data_wide: Vec<u16> = user_data_dir
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let options: ICoreWebView2EnvironmentOptions = {
            let options = CoreWebView2EnvironmentOptions::default();
            unsafe {
                options.set_additional_browser_arguments(browser_arguments());
            }
            options.into()
        };

        let environment = {
            let (tx, rx) = mpsc::channel();
            CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
                Box::new(move |handler| unsafe {
                    CreateCoreWebView2EnvironmentWithOptions(
                        None,
                        PCWSTR(user_data_wide.as_ptr()),
                        &options,
                        &handler,
                    )
                    .map_err(webview2_com::Error::WindowsError)
                }),
                Box::new(move |error_code, environment| {
                    error_code?;
                    tx.send(environment.ok_or_else(|| windows::core::Error::from(E_POINTER)))
                        .map_err(|_| windows::core::Error::from(E_POINTER))?;
                    Ok(())
                }),
            )?;
            rx.recv()??
        };

        let controller: ICoreWebView2Controller = {
            let (tx, rx) = mpsc::channel();
            let environment_for_controller = environment.clone();
            CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
                Box::new(move |handler| unsafe {
                    environment_for_controller
                        .CreateCoreWebView2Controller(hwnd, &handler)
                        .map_err(webview2_com::Error::WindowsError)
                }),
                Box::new(move |error_code, controller| {
                    error_code?;
                    tx.send(controller.ok_or_else(|| windows::core::Error::from(E_POINTER)))
                        .map_err(|_| windows::core::Error::from(E_POINTER))?;
                    Ok(())
                }),
            )?;
            rx.recv()??
        };

        let webview = unsafe { controller.CoreWebView2()? };
        unsafe {
            controller.SetIsVisible(true)?;
        }

        let mut tokens = EventTokens::default();
        // Loaded once per window. Lists are cached on disk, so after the first
        // run this mostly just parses local files.
        let adblock = adblocker::Adblock::load(&adblock_cache_dir());
        let scriptlet_registration = Arc::new(Mutex::new(ScriptletRegistration::default()));

        // 1. Source changes and completed navigations keep address bar + buttons
        //    in sync, and drive ad blocking state (first-party URL, cosmetic CSS).
        let adblock_starting = adblock.clone();
        let registration_starting = scriptlet_registration.clone();
        let adblock_source = adblock.clone();
        let adblock_ready = adblock.clone();
        let adblock_navigation = adblock.clone();
        let registration_navigation = scriptlet_registration.clone();
        unsafe {
            // Scriptlets (`##+js(...)`, e.g. YouTube's player-response pruning)
            // must run before any page script, so they are registered per
            // top-level navigation before the document is created.
            webview.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |sender, args| {
                    let (Some(sender), Some(args)) = (sender, args) else {
                        return Ok(());
                    };
                    let mut raw_uri = PWSTR::null();
                    if args.Uri(&mut raw_uri).is_err() {
                        return Ok(());
                    }
                    let uri = take_pwstr(raw_uri);
                    if uri.is_empty() {
                        return Ok(());
                    }
                    adblock_starting.set_current_url(&uri);
                    prepare_navigation(&sender, &registration_starting, &adblock_starting, &uri);
                    Ok(())
                })),
                &mut tokens.navigation_starting,
            )?;

            webview.add_SourceChanged(
                &SourceChangedEventHandler::create(Box::new(move |sender, _args| {
                    if let Some(sender) = sender {
                        sync_chrome(&sender, ui);
                        if let Some(uri) = current_source(&sender) {
                            adblock_source.set_current_url(&uri);
                        }
                    }
                    Ok(())
                })),
                &mut tokens.source_changed,
            )?;

            // Cosmetic CSS is applied at DOMContentLoaded rather than waiting for
            // NavigationCompleted: media pages such as YouTube can keep a
            // long-lived subresource open, so their load event may fire very late
            // (or not at all), while the DOM is already usable much earlier.
            // DOMContentLoaded lives on ICoreWebView2_2, not the base interface.
            let webview2: ICoreWebView2_2 = webview.cast()?;
            webview2.add_DOMContentLoaded(
                &DOMContentLoadedEventHandler::create(Box::new(move |sender, _args| {
                    if let Some(sender) = sender
                        && let Some(uri) = current_source(&sender)
                    {
                        adblock_ready.set_current_url(&uri);
                        inject_cosmetic(&sender, &adblock_ready, &uri);
                        if adblock_ready.is_debug() {
                            adblock_ready.log_line(&format!("# document ready url={uri}"));
                            run_diagnostic_probe(&sender, &adblock_ready);
                        }
                    }
                    Ok(())
                })),
                &mut tokens.dom_content_loaded,
            )?;

            webview.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                    if let Some(sender) = sender {
                        sync_chrome(&sender, ui);
                        let current = current_source(&sender);
                        let attempted = registration_navigation
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .pending
                            .as_ref()
                            .map(|(url, _)| url.clone());
                        let mut loaded = true;
                        if let Some(args) = args {
                            let mut success = BOOL::default();
                            if args.IsSuccess(&mut success).is_ok() && !success.as_bool() {
                                loaded = false;
                                // If the failed navigation never committed, WebView2
                                // keeps showing the previous document. In that case
                                // leave its title alone instead of claiming that the
                                // still visible page failed to load. Only an error
                                // page (Source equals the attempted URL) gets the
                                // custom failure title.
                                if webview_error_page_is_current(
                                    current.as_deref(),
                                    attempted.as_deref(),
                                ) {
                                    let text =
                                        format!("Не удалось загрузить страницу — {APP_TITLE}");
                                    set_window_text(ui.main, &text);
                                }
                            }
                        }
                        if loaded && let Some(uri) = current {
                            adblock_navigation.set_current_url(&uri);
                            // Idempotent fallback in case the DOMContentLoaded
                            // handler did not run for this document.
                            inject_cosmetic(&sender, &adblock_navigation, &uri);
                            if adblock_navigation.is_debug() {
                                adblock_navigation
                                    .log_line(&format!("# navigation completed url={uri}"));
                            }
                        } else if adblock_navigation.is_debug() {
                            adblock_navigation.log_line(&format!(
                                "# navigation not completed url={}",
                                current.unwrap_or_default()
                            ));
                        }
                    }
                    Ok(())
                })),
                &mut tokens.navigation_completed,
            )?;

            // 2. Keep the native title bar in sync with the document title.
            webview.add_DocumentTitleChanged(
                &DocumentTitleChangedEventHandler::create(Box::new(move |sender, _args| {
                    if let Some(sender) = sender {
                        let mut raw_title = PWSTR::null();
                        if sender.DocumentTitle(&mut raw_title).is_ok() {
                            let title = take_pwstr(raw_title);
                            let title = title.trim();
                            let text = if title.is_empty() {
                                APP_TITLE.to_string()
                            } else {
                                let short: String = title.chars().take(100).collect();
                                format!("{short} — {APP_TITLE}")
                            };
                            set_window_text(ui.main, &text);
                        }
                    }
                    Ok(())
                })),
                &mut tokens.document_title_changed,
            )?;
        }

        // 3. Prototype policy: target=_blank and window.open() open in this single view.
        //    This is NOT the OAuth popup implementation (that needs a separate owned
        //    top-level window + SetNewWindow + deferral; see docs/SPIKE_PLAN.md).
        let adblock_new_window = adblock.clone();
        let registration_new_window = scriptlet_registration.clone();
        unsafe {
            webview.add_NewWindowRequested(
                &NewWindowRequestedEventHandler::create(Box::new(move |sender, args| {
                    if let (Some(sender), Some(args)) = (sender, args) {
                        let mut raw_uri = PWSTR::null();
                        let uri = if args.Uri(&mut raw_uri).is_ok() {
                            take_pwstr(raw_uri)
                        } else {
                            String::new()
                        };
                        let _ = args.SetHandled(true);
                        if !uri.is_empty() && uri != "about:blank" {
                            prepare_navigation(
                                &sender,
                                &registration_new_window,
                                &adblock_new_window,
                                &uri,
                            );
                            let _ = navigate_to(&sender, &uri);
                        }
                    }
                    Ok(())
                })),
                &mut tokens.new_window_requested,
            )?;
        }

        // 4. Let pages such as YouTube use the full window for their fullscreen
        //    element. WebView2 does not resize or hide host chrome by itself.
        unsafe {
            webview.add_ContainsFullScreenElementChanged(
                &ContainsFullScreenElementChangedEventHandler::create(Box::new(
                    move |sender, _| {
                        let Some(sender) = sender else {
                            return Ok(());
                        };
                        let mut fullscreen = BOOL::default();
                        if sender.ContainsFullScreenElement(&mut fullscreen).is_ok() {
                            CONTENT_FULLSCREEN.store(fullscreen.as_bool(), Ordering::Relaxed);
                            layout(ui.main);
                        }
                        Ok(())
                    },
                )),
                &mut tokens.fullscreen_changed,
            )?;
        }

        // 5. Shortcuts that must work while keyboard focus is inside the web content.
        //    (Enter in the address bar is handled by the edit subclass in this file.)
        let accelerator_webview = webview.clone();
        unsafe {
            controller.add_AcceleratorKeyPressed(
                &AcceleratorKeyPressedEventHandler::create(Box::new(move |_sender, args| {
                    let Some(args) = args else {
                        return Ok(());
                    };
                    let mut kind = COREWEBVIEW2_KEY_EVENT_KIND(0);
                    args.KeyEventKind(&mut kind)?;
                    if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                        && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                    {
                        return Ok(());
                    }

                    let mut virtual_key = 0u32;
                    args.VirtualKey(&mut virtual_key)?;
                    let ctrl = is_key_down(VK_CONTROL);
                    let alt = is_key_down(VK_MENU);

                    let handled = if ctrl && virtual_key == b'L' as u32 {
                        let _ =
                            PostMessageW(Some(ui.main), WM_APP_FOCUS_OMNIBOX, WPARAM(0), LPARAM(0));
                        true
                    } else if (ctrl && virtual_key == b'R' as u32) || virtual_key == VK_F5.0 as u32
                    {
                        let _ = accelerator_webview.Reload();
                        true
                    } else if alt && virtual_key == VK_LEFT.0 as u32 {
                        let _ = accelerator_webview.GoBack();
                        true
                    } else if alt && virtual_key == VK_RIGHT.0 as u32 {
                        let _ = accelerator_webview.GoForward();
                        true
                    } else {
                        false
                    };

                    if handled {
                        args.SetHandled(true)?;
                    }
                    Ok(())
                })),
                &mut tokens.accelerator_key_pressed,
            )?;
        }

        // 6. Ad blocking: every request from this WebView2 passes through the
        //    handler below before it reaches the network. Blocked ones get an
        //    empty 403 response, so nothing is downloaded or rendered for them.
        let adblock_requests = adblock.clone();
        let response_environment = environment.clone();
        unsafe {
            webview
                .AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
            webview.add_WebResourceRequested(
                &WebResourceRequestedEventHandler::create(Box::new(move |_sender, args| {
                    let Some(args) = args else {
                        return Ok(());
                    };
                    let Ok(request) = args.Request() else {
                        return Ok(());
                    };
                    let mut raw_uri = PWSTR::null();
                    if request.Uri(&mut raw_uri).is_err() {
                        return Ok(());
                    }
                    let uri = take_pwstr(raw_uri);
                    let mut raw_method = PWSTR::null();
                    let method = if request.Method(&mut raw_method).is_ok() {
                        take_pwstr(raw_method)
                    } else {
                        String::from("GET")
                    };
                    let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_OTHER;
                    let _ = args.ResourceContext(&mut context);
                    let kind = resource_kind(context);
                    if adblock_requests.should_block(&uri, kind, &method)
                        && let Ok(response) = response_environment.CreateWebResourceResponse(
                            None,
                            403,
                            w!("Blocked by FERALIS"),
                            w!("Content-Type: text/plain\r\n"),
                        )
                    {
                        let _ = args.SetResponse(&response);
                    }
                    Ok(())
                })),
                &mut tokens.web_resource_requested,
            )?;
        }

        Ok(Self {
            controller,
            webview,
            tokens,
            adblock,
            scriptlet_registration,
        })
    }

    fn navigate(&self, target: &str) -> windows::core::Result<()> {
        // Register scriptlets before issuing the navigation. The first load
        // and address-bar navigations otherwise race document creation.
        prepare_navigation(
            &self.webview,
            &self.scriptlet_registration,
            &self.adblock,
            target,
        );
        navigate_to(&self.webview, target)
    }

    fn go_back(&self) -> windows::core::Result<()> {
        unsafe { self.webview.GoBack() }
    }

    fn go_forward(&self) -> windows::core::Result<()> {
        unsafe { self.webview.GoForward() }
    }

    fn reload(&self) -> windows::core::Result<()> {
        unsafe { self.webview.Reload() }
    }

    fn focus(&self) -> windows::core::Result<()> {
        unsafe {
            self.controller
                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
        }
    }

    fn set_bounds(&self, bounds: &RECT) -> windows::core::Result<()> {
        unsafe { self.controller.SetBounds(*bounds) }
    }
}

impl Drop for WebViewHost {
    fn drop(&mut self) {
        // Remove every handler we registered, then close the controller, all on the
        // same UI STA thread that created them.
        unsafe {
            let _ = self
                .webview
                .remove_NavigationStarting(self.tokens.navigation_starting);
            let _ = self
                .webview
                .remove_SourceChanged(self.tokens.source_changed);
            let _ = self
                .webview
                .remove_NavigationCompleted(self.tokens.navigation_completed);
            if let Ok(webview2) = self.webview.cast::<ICoreWebView2_2>() {
                let _ = webview2.remove_DOMContentLoaded(self.tokens.dom_content_loaded);
            }
            let _ = self
                .webview
                .remove_DocumentTitleChanged(self.tokens.document_title_changed);
            let _ = self
                .webview
                .remove_NewWindowRequested(self.tokens.new_window_requested);
            let _ = self
                .webview
                .remove_ContainsFullScreenElementChanged(self.tokens.fullscreen_changed);
            let _ = self
                .controller
                .remove_AcceleratorKeyPressed(self.tokens.accelerator_key_pressed);
            let _ = self
                .webview
                .remove_WebResourceRequested(self.tokens.web_resource_requested);
            let _ = self
                .webview
                .RemoveWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL);
            let _ = self.controller.Close();
        }
    }
}

/// True when a failed navigation replaced the visible document with WebView2's
/// built-in error page. If the failed navigation never committed, `Source` still
/// points at the previous page and that page's title must not be overwritten.
fn webview_error_page_is_current(current: Option<&str>, attempted: Option<&str>) -> bool {
    matches!((current, attempted), (Some(current), Some(attempted)) if current == attempted)
}

fn navigate_to(webview: &ICoreWebView2, target: &str) -> windows::core::Result<()> {
    let target = HSTRING::from(target);
    unsafe { webview.Navigate(PCWSTR(target.as_ptr())) }
}

fn current_source(webview: &ICoreWebView2) -> Option<String> {
    unsafe {
        let mut raw_uri = PWSTR::null();
        webview.Source(&mut raw_uri).ok()?;
        let uri = take_pwstr(raw_uri);
        if uri.is_empty() { None } else { Some(uri) }
    }
}

/// Map a WebView2 resource context to the request type names adblock-rust
/// understands (`document`, `script`, `xhr`, `media`, ...).
fn resource_kind(context: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> &'static str {
    match context {
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT => "document",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET => "stylesheet",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE => "image",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA => "media",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT => "font",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => "script",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST => "xhr",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH => "xhr",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET => "websocket",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING => "ping",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_CSP_VIOLATION_REPORT => "csp_report",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SIGNED_EXCHANGE => "document",
        _ => "other",
    }
}

/// Pick and register the scriptlets for `uri`. Called right before a
/// navigation is issued and again from `NavigationStarting` (which also covers
/// link clicks, reloads and back/forward). The second call is a no-op when the
/// same URL is already registered.
fn prepare_navigation(
    webview: &ICoreWebView2,
    registration: &Arc<Mutex<ScriptletRegistration>>,
    adblock: &adblocker::Adblock,
    uri: &str,
) {
    let script = adblock.scriptlet_script(uri);
    update_document_scriptlets(webview, registration, adblock, uri, script);
}

/// Replace the document-start scriptlet registration with the one for the URL
/// that is about to load. `None` removes the previous registration so scriptlets
/// selected for YouTube never leak into another site.
fn update_document_scriptlets(
    webview: &ICoreWebView2,
    registration: &Arc<Mutex<ScriptletRegistration>>,
    adblock: &adblocker::Adblock,
    page_url: &str,
    script: Option<String>,
) {
    let (generation, previous_id) = {
        let mut state = registration
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let has_script = script.is_some();
        if let Some((pending_url, pending_has_script)) = state.pending.as_ref()
            && pending_url == page_url
            && *pending_has_script == has_script
        {
            return;
        }
        state.generation = state.generation.wrapping_add(1);
        state.pending = Some((page_url.to_string(), has_script));
        (state.generation, state.script_id.take())
    };
    if adblock.is_debug() {
        adblock.log_line(&format!(
            "# scriptlets bytes={} url={page_url}",
            script.as_ref().map_or(0, String::len)
        ));
        adblock.log_line(&format!(
            "# docscript t={} gen={generation} previous={} len={}",
            utc_millis(),
            previous_id.is_some(),
            script.as_ref().map_or(0, String::len)
        ));
    }

    unsafe {
        if let Some(previous_id) = previous_id {
            let previous_id = HSTRING::from(previous_id);
            let _ = webview.RemoveScriptToExecuteOnDocumentCreated(PCWSTR(previous_id.as_ptr()));
        }

        let Some(script) = script else {
            return;
        };
        let script = HSTRING::from(script);
        let registration_done = registration.clone();
        let webview_done = webview.clone();
        let adblock_done = adblock.clone();
        let _ = webview.AddScriptToExecuteOnDocumentCreated(
            PCWSTR(script.as_ptr()),
            &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
                move |result: windows::core::Result<()>, id: String| {
                    let mut state = registration_done
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if adblock_done.is_debug() {
                        adblock_done.log_line(&format!(
                            "# docscript done t={} gen={generation} current_gen={} ok={} id_len={}",
                            utc_millis(),
                            state.generation,
                            result.is_ok(),
                            id.len()
                        ));
                    }
                    if result.is_ok() && state.generation == generation && !id.is_empty() {
                        state.script_id = Some(id);
                    } else {
                        if state.generation == generation {
                            // Registration failed: allow a retry for this URL.
                            state.pending = None;
                        }
                        if !id.is_empty() {
                            // A newer navigation (or redirect) superseded this
                            // registration while the call was in flight.
                            let id = HSTRING::from(id);
                            let _ = webview_done
                                .RemoveScriptToExecuteOnDocumentCreated(PCWSTR(id.as_ptr()));
                        }
                    }
                    Ok(())
                },
            )),
        );
    }
}

fn utc_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

/// In debug mode (`FERALIS_ADBLOCK_DEBUG`), check from inside the loaded page
/// that the document-start scriptlets really ran and that the CSS was applied.
fn run_diagnostic_probe(webview: &ICoreWebView2, adblock: &adblocker::Adblock) {
    let script = HSTRING::from(adblocker::DIAGNOSTIC_PROBE);
    let adblock = adblock.clone();
    unsafe {
        let _ = webview.ExecuteScript(
            PCWSTR(script.as_ptr()),
            &ExecuteScriptCompletedHandler::create(Box::new(move |result, json: String| {
                match result {
                    Ok(()) => adblock.log_line(&format!("# probe {json}")),
                    Err(error) => adblock.log_line(&format!("# probe failed: {error}")),
                }
                Ok(())
            })),
        );
    }
}

/// Hide ad elements on the page by injecting one local `<style>` element with
/// the cosmetic selectors for this hostname. Scriptlets are injected separately
/// at document start through `update_document_scriptlets`.
fn inject_cosmetic(webview: &ICoreWebView2, adblock: &adblocker::Adblock, page_url: &str) {
    let Some(script) = adblock.cosmetic_script(page_url) else {
        return;
    };
    let script = HSTRING::from(script);
    unsafe {
        let _ = webview.ExecuteScript(
            PCWSTR(script.as_ptr()),
            &ExecuteScriptCompletedHandler::create(Box::new(
                |result: windows::core::Result<()>, _json: String| {
                    let _ = result;
                    Ok(())
                },
            )),
        );
    }
}

fn sync_chrome(webview: &ICoreWebView2, ui: Ui) {
    unsafe {
        let mut raw_uri = PWSTR::null();
        if webview.Source(&mut raw_uri).is_ok() {
            let uri = take_pwstr(raw_uri);
            if !uri.is_empty() {
                set_window_text(ui.omnibox, &uri);
            }
        }

        let mut can_back = BOOL::default();
        if webview.CanGoBack(&mut can_back).is_ok() {
            let _ = EnableWindow(ui.back, can_back.as_bool());
        }
        let mut can_forward = BOOL::default();
        if webview.CanGoForward(&mut can_forward).is_ok() {
            let _ = EnableWindow(ui.forward, can_forward.as_bool());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_doh_is_enabled_by_default() {
        let args = browser_arguments_for(None, None);
        assert!(args.contains("--enable-features=DnsOverHttps"));
        assert!(args.contains("--dns-over-https-mode=secure"));
        assert!(args.contains(DEFAULT_DOH_TEMPLATE));
    }

    #[test]
    fn system_dns_mode_disables_doh() {
        for mode in ["system", "off", "0", "false", " SYSTEM "] {
            assert!(browser_arguments_for(Some(mode), None).is_empty());
        }
    }

    #[test]
    fn failed_navigation_title_only_applies_to_error_page() {
        let failed = "https://www.xvideos.com/tags/fap";
        assert!(webview_error_page_is_current(Some(failed), Some(failed)));
        assert!(
            !webview_error_page_is_current(
                Some("https://duckduckgo.com/?q=fap+xxx&ia=web"),
                Some(failed)
            ),
            "a failed navigation that keeps the old page must keep the old title"
        );
        assert!(!webview_error_page_is_current(None, Some(failed)));
    }

    #[test]
    fn doh_template_override_requires_https_without_spaces() {
        let custom = "https://dns.google/dns-query{?dns}";
        assert!(browser_arguments_for(None, Some(custom)).ends_with(custom));

        let fallback = browser_arguments_for(None, None);
        for invalid in [
            "http://dns.google/dns-query",
            "https://dns.google/dns query",
            "https://dns.google/\"x",
        ] {
            assert_eq!(browser_arguments_for(None, Some(invalid)), fallback);
        }
    }
}
