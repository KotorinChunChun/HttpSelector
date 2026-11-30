//! 危険性と照会失敗を同じ起動前確認にまとめる。Enter・Esc・閉じるはキャンセル。
use crate::{app_title, risk::RiskReport, ui_support as common, url_input::ValidatedUrl};
use std::{
    mem::size_of,
    ptr::{null, null_mut},
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::*, System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::*,
};

const CONTINUE_ID: usize = 100;
const CANCEL_ID: usize = 2;
const APPROVE_ID: i32 = 101;

pub struct Decision {
    pub accepted: bool,
    pub approve_domains: bool,
}

struct State {
    accepted: bool,
    approval: HWND,
    approve_domains: bool,
}

impl State {
    fn decision(&self) -> Decision {
        Decision {
            accepted: self.accepted,
            approve_domains: self.accepted && self.approve_domains,
        }
    }
}

pub fn confirm(url: &ValidatedUrl, report: &RiskReport) -> bool {
    confirm_with_approval(url, report).accepted
}

pub fn confirm_with_approval(url: &ValidatedUrl, report: &RiskReport) -> Decision {
    let _busy = crate::management::busy_guard();
    let mut state = State {
        accepted: false,
        approval: null_mut(),
        approve_domains: false,
    };
    let class = common::wide("HttpSelector.RiskWarning");
    let title = common::wide(&app_title::risk_warning());
    let mut wc: WNDCLASSEXW = unsafe { std::mem::zeroed() };
    wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
    wc.lpfnWndProc = Some(window_proc);
    wc.hInstance = unsafe { GetModuleHandleW(null()) };
    wc.hCursor = unsafe { LoadCursorW(null_mut(), IDC_ARROW) };
    wc.hbrBackground = (COLOR_WINDOW + 1) as HBRUSH;
    wc.lpszClassName = class.as_ptr();
    unsafe { RegisterClassExW(&wc) };
    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
    let bounds = common::initial_bounds(700, 510, style, WS_EX_APPWINDOW);
    let window = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW,
            class.as_ptr(),
            title.as_ptr(),
            style,
            bounds.x,
            bounds.y,
            bounds.width,
            bounds.height,
            null_mut(),
            null_mut(),
            wc.hInstance,
            (&mut state as *mut State).cast(),
        )
    };
    if window.is_null() {
        return Decision {
            accepted: false,
            approve_domains: false,
        };
    }
    let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(window) }.max(96);
    let font = unsafe { GetStockObject(DEFAULT_GUI_FONT) as HFONT };
    let mut text = format!(
        "このリンクを開く前に確認してください。\r\n\r\n実際のアクセス先（ASCII）: {}\r\n元のドメイン表記: {}\r\n\r\n判定理由:\r\n{}\r\n\r\n元URL:\r\n{}\r\n\r\n判定は安全を保証するものではありません。",
        visible(&report.host),
        visible(&report.original_host),
        report
            .reasons
            .iter()
            .map(|s| format!("・{s}"))
            .collect::<Vec<_>>()
            .join("\r\n"),
        visible(url.original())
    );
    if !report.approvable_domains.is_empty() {
        text.push_str(&format!(
            "\r\n\r\n名称警告の承認対象: {}",
            report
                .approvable_domains
                .iter()
                .map(|h| visible(h))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        state.approval = common::control(
            window,
            "BUTTON",
            "上記ドメインの名称警告を今後表示しない（他の警告は維持）",
            APPROVE_ID,
            WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            font,
        );
    }
    let edit = common::edit(window, 10, true, true, font);
    common::set_text(edit, &text);
    let cancel = common::control(
        window,
        "BUTTON",
        "キャンセル",
        CANCEL_ID as i32,
        WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
        font,
    );
    let proceed = common::control(
        window,
        "BUTTON",
        "それでも開く",
        CONTINUE_ID as i32,
        WS_TABSTOP | BS_PUSHBUTTON as u32,
        font,
    );
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(window, &mut rect) };
    let margin = common::scale(16, dpi);
    let height = common::scale(36, dpi);
    let width = common::scale(140, dpi);
    unsafe {
        MoveWindow(
            edit,
            margin,
            margin,
            rect.right - margin * 2,
            rect.bottom
                - margin * 3
                - height
                - if state.approval.is_null() {
                    0
                } else {
                    height + margin
                },
            1,
        );
        if !state.approval.is_null() {
            MoveWindow(
                state.approval,
                margin,
                rect.bottom - margin * 2 - height * 2,
                rect.right - margin * 2,
                height,
                1,
            );
        }
        MoveWindow(
            cancel,
            rect.right - margin * 2 - width * 2,
            rect.bottom - margin - height,
            width,
            height,
            1,
        );
        MoveWindow(
            proceed,
            rect.right - margin - width,
            rect.bottom - margin - height,
            width,
            height,
            1,
        );
        ShowWindow(window, SW_SHOW);
        UpdateWindow(window);
        SetForegroundWindow(window);
        SetFocus(cancel);
    }
    run_warning_loop(window, proceed);
    state.decision()
}

fn run_warning_loop(window: HWND, proceed: HWND) {
    let mut message: MSG = unsafe { std::mem::zeroed() };
    loop {
        let status = unsafe { GetMessageW(&mut message, null_mut(), 0, 0) };
        if status <= 0 {
            break;
        }
        // フォーカスが「それでも開く」以外なら、Enterもキャンセルとして扱う。
        if should_cancel_key(&message, proceed) {
            unsafe { DestroyWindow(window) };
            continue;
        }
        if unsafe { IsDialogMessageW(window, &message) } == 0 {
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

fn should_cancel_key(message: &MSG, proceed: HWND) -> bool {
    message.message == WM_KEYDOWN
        && (message.wParam == VK_ESCAPE_VALUE
            || (message.wParam == VK_RETURN_VALUE && unsafe { GetFocus() } != proceed))
}

const VK_ESCAPE_VALUE: usize = 0x1b;
const VK_RETURN_VALUE: usize = 0x0d;

fn visible(value: &str) -> String {
    value.chars().flat_map(|ch| {
        if ch.is_control() || matches!(ch, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            format!("\\u{{{:04X}}}", ch as u32).chars().collect::<Vec<_>>()
        } else { vec![ch] }
    }).collect()
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let pointer = unsafe { common::window_state::<State>(window, message, lparam) };
    match message {
        WM_COMMAND if !pointer.is_null() => {
            let id = wparam & 0xffff;
            if id == CONTINUE_ID || id == CANCEL_ID {
                unsafe {
                    (*pointer).accepted = id == CONTINUE_ID;
                    (*pointer).approve_domains = !(*pointer).approval.is_null()
                        && SendMessageW((*pointer).approval, BM_GETCHECK, 0, 0) == 1;
                    DestroyWindow(window);
                }
            }
            0
        }
        WM_CLOSE => {
            unsafe { DestroyWindow(window) };
            0
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct WarningFixture {
        window: common::HiddenTestWindow,
        state: Box<State>,
        cancel: HWND,
        proceed: HWND,
        edit: HWND,
    }

    impl WarningFixture {
        fn new(approval_checked: bool) -> Self {
            let mut state = Box::new(State {
                accepted: false,
                approval: null_mut(),
                approve_domains: false,
            });
            let window = common::HiddenTestWindow::new(
                Some(window_proc),
                (&mut *state as *mut State).cast(),
            );
            let font = unsafe { GetStockObject(DEFAULT_GUI_FONT) as HFONT };
            let cancel = common::control(
                window.0,
                "BUTTON",
                "キャンセル",
                CANCEL_ID as i32,
                WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
                font,
            );
            let proceed = common::control(
                window.0,
                "BUTTON",
                "それでも開く",
                CONTINUE_ID as i32,
                WS_TABSTOP | BS_PUSHBUTTON as u32,
                font,
            );
            state.approval = common::control(
                window.0,
                "BUTTON",
                "名称警告の承認",
                APPROVE_ID,
                WS_TABSTOP | BS_AUTOCHECKBOX as u32,
                font,
            );
            let edit = common::edit(window.0, 10, true, true, font);
            unsafe {
                SendMessageW(
                    state.approval,
                    BM_SETCHECK,
                    usize::from(approval_checked),
                    0,
                );
            }
            Self {
                window,
                state,
                cancel,
                proceed,
                edit,
            }
        }

        fn run(&self, message: u32, value: usize, focus: HWND) -> Decision {
            unsafe {
                SetFocus(focus);
                assert_eq!(GetFocus(), focus);
                let target = if message == WM_KEYDOWN {
                    focus
                } else {
                    self.window.0
                };
                assert_ne!(PostMessageW(target, message, value, 0), 0);
                // キーが処理されない場合も待ち続けず、期待した判断との不一致で失敗する。
                if message == WM_KEYDOWN {
                    assert_ne!(PostMessageW(self.window.0, WM_CLOSE, 0, 0), 0);
                }
            }
            run_warning_loop(self.window.0, self.proceed);
            assert_eq!(unsafe { IsWindow(self.window.0) }, 0);
            self.state.decision()
        }
    }

    #[test]
    fn warning_enter_and_escape_cancel_without_approval() {
        for (key, focus_edit) in [
            (VK_ESCAPE_VALUE, false),
            (VK_ESCAPE_VALUE, true),
            (VK_RETURN_VALUE, false),
            (VK_RETURN_VALUE, true),
        ] {
            let fixture = WarningFixture::new(true);
            let focus = if focus_edit {
                fixture.edit
            } else {
                fixture.cancel
            };
            let decision = fixture.run(WM_KEYDOWN, key, focus);
            assert!(!decision.accepted);
            assert!(!decision.approve_domains);
        }
    }

    #[test]
    fn warning_buttons_and_close_preserve_explicit_consent() {
        for (message, command, checked, accepted, approved) in [
            (WM_COMMAND, CONTINUE_ID, false, true, false),
            (WM_COMMAND, CONTINUE_ID, true, true, true),
            (WM_COMMAND, CANCEL_ID, true, false, false),
            (WM_CLOSE, 0, true, false, false),
        ] {
            let fixture = WarningFixture::new(checked);
            let decision = fixture.run(message, command, fixture.cancel);
            assert_eq!(decision.accepted, accepted);
            assert_eq!(decision.approve_domains, approved);
        }
    }

    #[test]
    fn warning_enter_on_continue_is_left_to_dialog_navigation() {
        let fixture = WarningFixture::new(true);
        unsafe { SetFocus(fixture.proceed) };
        assert_eq!(unsafe { GetFocus() }, fixture.proceed);
        let message = MSG {
            hwnd: fixture.proceed,
            message: WM_KEYDOWN,
            wParam: VK_RETURN_VALUE,
            ..unsafe { std::mem::zeroed() }
        };
        assert!(!should_cancel_key(&message, fixture.proceed));
        assert!(!fixture.state.decision().accepted);
        // 非表示窓ではOSのダイアログ移動を実行できないため、確定通知は別途配送する。
        let decision = fixture.run(WM_COMMAND, CONTINUE_ID, fixture.proceed);
        assert!(decision.accepted);
        assert!(decision.approve_domains);
    }

    #[test]
    fn warning_does_not_allow_bidirectional_text_to_hide_the_host() {
        assert_eq!(visible("a\u{202e}b\n"), "a\\u{202E}b\\u{000A}");
    }
}
