use std::cell::RefCell;
use tauri::{AppHandle, Manager, WebviewWindow};

thread_local! {
    // Native grabs must be acquired and released on the window event thread.
    static ACTIVE: RefCell<Option<(String, platform::Grab)>> = const { RefCell::new(None) };
}

pub fn release(label: &str) {
    ACTIVE.with_borrow_mut(|current| {
        if current.as_ref().is_some_and(|(owner, _)| owner == label) {
            current.take();
        }
    });
}

#[tauri::command]
pub async fn set_shortcut_capture(
    app: AppHandle,
    label: String,
    enabled: bool,
) -> Result<(), String> {
    let window = if label == crate::CONSOLE {
        app.get_webview_window(&label)
    } else {
        crate::popout::window(&app, &label)
    };
    let Some(window) = window else { return Ok(()) };
    let (send, recv) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let result = if enabled && window.is_focused().unwrap_or(false) {
            ACTIVE.with_borrow_mut(|current| {
                if current.as_ref().is_some_and(|(owner, _)| owner == &label) {
                    return Ok(());
                }
                current.take();
                *current = Some((label, platform::Grab::new(&window)?));
                Ok(())
            })
        } else {
            release(&label);
            Ok(())
        };
        let _ = send.send(result);
    })
    .map_err(|e| e.to_string())?;
    recv.await.map_err(|e| e.to_string())?
}

#[cfg(windows)]
mod platform {
    use super::WebviewWindow;
    use std::cell::Cell;
    use windows::Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    };
    thread_local! { static OWNER: Cell<HWND> = Cell::new(HWND::default()); }

    pub struct Grab(HHOOK);
    impl Grab {
        pub fn new(window: &WebviewWindow) -> Result<Self, String> {
            let hwnd = window.hwnd().map_err(|e| e.to_string())?;
            let module = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
            let hook = unsafe {
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), Some(HINSTANCE(module.0)), 0)
            }
            .map_err(|e| e.to_string())?;
            OWNER.set(HWND(hwnd.0));
            Ok(Self(hook))
        }
    }
    impl Drop for Grab {
        fn drop(&mut self) {
            OWNER.set(HWND::default());
            unsafe {
                let _ = UnhookWindowsHookEx(self.0);
            }
        }
    }

    unsafe extern "system" fn keyboard(code: i32, msg: WPARAM, data: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 && unsafe { GetForegroundWindow() } == OWNER.get() {
            let k = unsafe { &*(data.0 as *const KBDLLHOOKSTRUCT) };
            // Forward the logo and Alt modifiers directly to the focused WebView.
            // The shell never sees the modifiers, while ordinary keys take their normal path.
            let vk = match k.vkCode {
                0x5b | 0x5c => Some(k.vkCode),
                0xa4 | 0xa5 => Some(0x12), // WM_KEY* carries VK_MENU; scan code distinguishes sides
                _ => None,
            };
            if let Some(vk) = vk {
                let mut gui = GUITHREADINFO {
                    cbSize: size_of::<GUITHREADINFO>() as u32,
                    ..Default::default()
                };
                if unsafe { GetGUIThreadInfo(0, &mut gui) }.is_ok()
                    && !gui.hwndFocus.is_invalid()
                    && (gui.hwndFocus == OWNER.get()
                        || unsafe { IsChild(OWNER.get(), gui.hwndFocus) }.as_bool())
                {
                    let up = matches!(msg.0 as u32, WM_KEYUP | WM_SYSKEYUP);
                    let ext = k.flags.contains(LLKHF_EXTENDED) as u32;
                    let bits =
                        1 | ((k.scanCode & 255) << 16) | (ext << 24) | if up { 3 << 30 } else { 0 };
                    if unsafe {
                        PostMessageW(
                            Some(gui.hwndFocus),
                            if up { WM_KEYUP } else { WM_KEYDOWN },
                            WPARAM(vk as usize),
                            LPARAM(bits as isize),
                        )
                    }
                    .is_ok()
                    {
                        return LRESULT(1);
                    }
                }
            }
        }
        unsafe { CallNextHookEx(None, code, msg, data) }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::WebviewWindow;
    use std::ffi::c_void;
    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn PushSymbolicHotKeyMode(options: u32) -> *mut c_void;
        fn PopSymbolicHotKeyMode(token: *mut c_void);
    }
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }
    pub struct Grab(*mut c_void);
    impl Grab {
        pub fn new(_: &WebviewWindow) -> Result<Self, String> {
            if !unsafe { AXIsProcessTrusted() } {
                return Err("macOS Accessibility permission required".into());
            }
            let token = unsafe { PushSymbolicHotKeyMode(1) }; // kHIHotKeyModeAllDisabled
            if token.is_null() {
                return Err("macOS declined shortcut capture".into());
            }
            Ok(Self(token))
        }
    }
    impl Drop for Grab {
        fn drop(&mut self) {
            unsafe { PopSymbolicHotKeyMode(self.0) };
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::WebviewWindow;
    use glib::translate::ToGlibPtr;
    use gtk::{gdk, prelude::*};
    pub struct Grab(gdk::Seat);
    impl Grab {
        pub fn new(window: &WebviewWindow) -> Result<Self, String> {
            let top = window.gtk_window().map_err(|e| e.to_string())?;
            let surface = top.window().ok_or("Window is not mapped")?;
            let seat = surface.display().default_seat().ok_or("No keyboard seat")?;
            let result = unsafe {
                gdk::ffi::gdk_seat_grab(
                    seat.to_glib_none().0,
                    surface.to_glib_none().0,
                    gdk::ffi::GDK_SEAT_CAPABILITY_KEYBOARD,
                    1,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    None,
                    std::ptr::null_mut(),
                )
            };
            if result != gdk::ffi::GDK_GRAB_SUCCESS {
                return Err(format!("Keyboard grab failed ({result})"));
            }
            Ok(Self(seat))
        }
    }
    impl Drop for Grab {
        fn drop(&mut self) {
            self.0.ungrab();
        }
    }
}
