//! Global Windows hotkey (`RegisterHotKey`) for toggling the main bot without focusing
//! the NosVibeBOT window.

use std::sync::{Arc, Mutex, mpsc};

use nosvibebot_runtime::Runtime;
use windows::Win32::{
    Foundation::{LPARAM, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey},
        WindowsAndMessaging::{
            GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP,
            WM_HOTKEY,
        },
    },
};

const HOTKEY_ID: i32 = 1;
const WM_UPDATE_HOTKEY: u32 = WM_APP + 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub modifiers: u32,
    pub vk: u32,
}

/// Parses a human-readable shortcut such as `"F8"`, `"Ctrl+Shift+B"`, or `"Alt+Space"` into
/// Win32 `RegisterHotKey` modifiers and virtual-key code.
pub fn parse_hotkey(spec: &str) -> Result<ParsedHotkey, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("hotkey cannot be empty".into());
    }
    let mut modifiers = MOD_NOREPEAT.0;
    let mut key_token: Option<&str> = None;

    for raw in trimmed.split('+') {
        let token = raw.trim();
        if token.is_empty() {
            return Err(format!("invalid hotkey '{trimmed}'"));
        }
        match token.to_ascii_uppercase().as_str() {
            "CTRL" | "CONTROL" => modifiers |= MOD_CONTROL.0,
            "ALT" => modifiers |= MOD_ALT.0,
            "SHIFT" => modifiers |= MOD_SHIFT.0,
            _ => {
                if key_token.is_some() {
                    return Err(format!("hotkey '{trimmed}' has more than one key"));
                }
                key_token = Some(token);
            }
        }
    }

    let key = key_token.ok_or_else(|| format!("hotkey '{trimmed}' must include a non-modifier key"))?;
    let vk = parse_vk(key).ok_or_else(|| format!("unsupported key '{key}' in hotkey '{trimmed}'"))?;
    Ok(ParsedHotkey { modifiers, vk })
}

fn parse_vk(key: &str) -> Option<u32> {
    let upper = key.to_ascii_uppercase();
    if upper.len() == 1 {
        let b = upper.as_bytes()[0];
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(u32::from(b));
        }
    }
    if let Some(num) = upper.strip_prefix('F').and_then(|rest| rest.parse::<u32>().ok())
        && (1..=24).contains(&num)
    {
        return Some(0x70 + (num - 1));
    }
    if let Some(num) = upper.strip_prefix("NUM").and_then(|rest| rest.parse::<u32>().ok())
        && num <= 9
    {
        return Some(0x60 + num);
    }
    match upper.as_str() {
        "SPACE" => Some(0x20),
        "TAB" => Some(0x09),
        "ENTER" | "RETURN" => Some(0x0D),
        "BACKSPACE" => Some(0x08),
        "INSERT" | "INS" => Some(0x2D),
        "DELETE" | "DEL" => Some(0x2E),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "PAGEUP" | "PGUP" => Some(0x21),
        "PAGEDOWN" | "PGDN" => Some(0x22),
        "PAUSE" => Some(0x13),
        "SCROLLLOCK" => Some(0x91),
        "NUM*" | "MULTIPLY" => Some(0x6A),
        "NUM+" | "ADD" => Some(0x6B),
        "NUM-" | "SUBTRACT" => Some(0x6D),
        "NUM." | "DECIMAL" => Some(0x6E),
        "NUM/" | "DIVIDE" => Some(0x6F),
        "-" | "MINUS" => Some(0xBD),
        "=" | "EQUAL" => Some(0xBB),
        "[" | "BRACKETLEFT" => Some(0xDB),
        "]" | "BRACKETRIGHT" => Some(0xDD),
        ";" | "SEMICOLON" => Some(0xBA),
        "'" | "QUOTE" => Some(0xDE),
        "," | "COMMA" => Some(0xBC),
        "." | "PERIOD" => Some(0xBE),
        "/" | "SLASH" => Some(0xBF),
        "`" | "BACKQUOTE" => Some(0xC0),
        "\\" | "BACKSLASH" => Some(0xDC),
        _ => None,
    }
}

struct PendingUpdate {
    hotkey: Option<(String, ParsedHotkey)>,
    reply: mpsc::Sender<Result<(), String>>,
}

/// Manages a single Win32 global hotkey on a dedicated message-loop thread.
pub struct HotkeyManager {
    thread_id: u32,
    pending: Arc<Mutex<Option<PendingUpdate>>>,
}

impl HotkeyManager {
    pub fn start(runtime: Arc<Runtime>, tokio_handle: tokio::runtime::Handle) -> Self {
        let pending: Arc<Mutex<Option<PendingUpdate>>> = Arc::new(Mutex::new(None));
        let pending_thread = pending.clone();
        let (ready_tx, ready_rx) = mpsc::channel();

        let _ = std::thread::Builder::new().name("nosvibebot-hotkey".into()).spawn(move || {
            // SAFETY: creates the Win32 message queue on this thread before publishing its thread id.
            unsafe {
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            }
            let tid = unsafe { GetCurrentThreadId() };
            let _ = ready_tx.send(tid);

            let mut registered = false;
            let mut msg = MSG::default();
            // SAFETY: standard Win32 message loop for thread-owned hotkeys (`hwnd = None`).
            while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                match msg.message {
                    WM_UPDATE_HOTKEY => {
                        let req = pending_thread.lock().unwrap().take();
                        if let Some(req) = req {
                            if registered {
                                let _ = unsafe { UnregisterHotKey(None, HOTKEY_ID) };
                                registered = false;
                            }
                            let res = match req.hotkey {
                                None => Ok(()),
                                Some((label, parsed)) => {
                                    let r = unsafe { RegisterHotKey(None, HOTKEY_ID, HOT_KEY_MODIFIERS(parsed.modifiers), parsed.vk) };
                                    if r.is_ok() {
                                        registered = true;
                                        tracing::info!("global bot hotkey registered: {label}");
                                        Ok(())
                                    } else {
                                        Err(format!("could not register hotkey '{label}' (it may already be in use by another app)"))
                                    }
                                }
                            };
                            let _ = req.reply.send(res);
                        }
                    }
                    WM_HOTKEY if msg.wParam.0 == HOTKEY_ID as usize => {
                        let fg_pid = foreground_pid();
                        let (_, all_clients) = runtime.bot_hotkey();
                        let rt = runtime.clone();
                        tokio_handle.spawn(async move {
                            match rt.toggle_bot_hotkey(fg_pid, all_clients).await {
                                Ok(summary) => tracing::info!("global bot hotkey: {summary}"),
                                Err(e) => tracing::warn!("global bot hotkey failed: {e:#}"),
                            }
                        });
                    }
                    _ => {}
                }
            }
            if registered {
                let _ = unsafe { UnregisterHotKey(None, HOTKEY_ID) };
            }
        });

        let thread_id = ready_rx.recv().unwrap_or(0);
        Self { thread_id, pending }
    }

    /// Updates or clears the registered Windows global hotkey synchronously.
    pub fn apply(&self, spec: Option<&str>) -> Result<(), String> {
        let parsed = match spec.map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => Some((s.to_owned(), parse_hotkey(s)?)),
            None => None,
        };
        if self.thread_id == 0 {
            return Err("hotkey thread is not running".into());
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        *self.pending.lock().unwrap() = Some(PendingUpdate { hotkey: parsed, reply: reply_tx });
        // SAFETY: `self.thread_id` is our dedicated hotkey message-loop thread.
        let posted = unsafe { PostThreadMessageW(self.thread_id, WM_UPDATE_HOTKEY, WPARAM(0), LPARAM(0)) };
        if posted.is_err() {
            return Err("failed to notify hotkey thread".into());
        }
        reply_rx.recv().map_err(|_| "hotkey thread did not respond".to_owned())?
    }
}

fn foreground_pid() -> Option<u32> {
    // SAFETY: Win32 foreground window query; returns null HWND when no window is focused.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (pid != 0).then_some(pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_function_and_combo_hotkeys() {
        let f8 = parse_hotkey("F8").unwrap();
        assert_eq!(f8.vk, 0x77);
        assert_eq!(f8.modifiers, MOD_NOREPEAT.0);

        let combo = parse_hotkey("Ctrl+Shift+B").unwrap();
        assert_eq!(combo.vk, u32::from(b'B'));
        assert_eq!(combo.modifiers, MOD_NOREPEAT.0 | MOD_CONTROL.0 | MOD_SHIFT.0);

        assert!(parse_hotkey("Ctrl+Shift").is_err());
        assert!(parse_hotkey("").is_err());
    }
}
