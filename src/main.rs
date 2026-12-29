#![windows_subsystem = "windows"]

//! Single-window WebView2 prototype for the Rust browser project.
//!
//! Scope: one native Win32 frame with a small toolbar (back / forward / reload /
//! address bar / go), one WebView2 controller on the UI STA, and a handful of
//! browser shortcuts. Tabs, real popups/OAuth, extensions, adblock and storage
//! are intentionally NOT part of this first prototype.

mod url;

use std::{
    env,
    ffi::c_void,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::mpsc,
};

use webview2_com::{
    AcceleratorKeyPressedEventHandler, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, DocumentTitleChangedEventHandler,
    Microsoft::Web::WebView2::Win32::*, NavigationCompletedEventHandler,
    NewWindowRequestedEventHandler, SourceChangedEventHandler, take_pwstr,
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
    core::{BOOL, HSTRING, PCWSTR, PWSTR, w},
};

type AnyResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const APP_TITLE: &str = "Rust Browser — Spike";
const WINDOW_CLASS: PCWSTR = w!("RustBrowserSpikeWindow");
const START_URL: &str = "https://example.com/";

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
                w!("Rust Browser — Spike"),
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
            w!("Rust Browser — Spike"),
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

fn user_data_dir() -> PathBuf {
    let base = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir);
    let dir = base.join("rust-browser").join("WebView2");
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
    navigation_completed: i64,
    source_changed: i64,
    document_title_changed: i64,
    new_window_requested: i64,
    accelerator_key_pressed: i64,
}

struct WebViewHost {
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
    tokens: EventTokens,
}

impl WebViewHost {
    fn create(hwnd: HWND, ui: Ui, user_data_dir: &Path) -> AnyResult<Self> {
        let user_data_wide: Vec<u16> = user_data_dir
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let environment = {
            let (tx, rx) = mpsc::channel();
            CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
                Box::new(move |handler| unsafe {
                    CreateCoreWebView2EnvironmentWithOptions(
                        None,
                        PCWSTR(user_data_wide.as_ptr()),
                        None,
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
            CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
                Box::new(move |handler| unsafe {
                    environment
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

        // 1. Source changes and completed navigations keep address bar + buttons in sync.
        unsafe {
            webview.add_SourceChanged(
                &SourceChangedEventHandler::create(Box::new(move |sender, _args| {
                    if let Some(sender) = sender {
                        sync_chrome(&sender, ui);
                    }
                    Ok(())
                })),
                &mut tokens.source_changed,
            )?;

            webview.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                    if let Some(sender) = sender {
                        sync_chrome(&sender, ui);
                        if let Some(args) = args {
                            let mut success = BOOL::default();
                            if args.IsSuccess(&mut success).is_ok() && !success.as_bool() {
                                let text = format!("Не удалось загрузить страницу — {APP_TITLE}");
                                let _ = set_window_text(ui.main, &text);
                            }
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
                            let _ = set_window_text(ui.main, &text);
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
                            let _ = navigate_to(&sender, &uri);
                        }
                    }
                    Ok(())
                })),
                &mut tokens.new_window_requested,
            )?;
        }

        // 4. Shortcuts that must work while keyboard focus is inside the web content.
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

        Ok(Self {
            controller,
            webview,
            tokens,
        })
    }

    fn navigate(&self, target: &str) -> windows::core::Result<()> {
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
                .remove_SourceChanged(self.tokens.source_changed);
            let _ = self
                .webview
                .remove_NavigationCompleted(self.tokens.navigation_completed);
            let _ = self
                .webview
                .remove_DocumentTitleChanged(self.tokens.document_title_changed);
            let _ = self
                .webview
                .remove_NewWindowRequested(self.tokens.new_window_requested);
            let _ = self
                .controller
                .remove_AcceleratorKeyPressed(self.tokens.accelerator_key_pressed);
            let _ = self.controller.Close();
        }
    }
}

fn navigate_to(webview: &ICoreWebView2, target: &str) -> windows::core::Result<()> {
    let target = HSTRING::from(target);
    unsafe { webview.Navigate(PCWSTR(target.as_ptr())) }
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
