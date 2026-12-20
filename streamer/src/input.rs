//! Translate viewer commands to XTest input.
// Modified from ndk-vnrit 0.1.29 (Apache-2.0).

use axum::extract::ws::Message;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use tokio::sync::mpsc;
use x11rb::{
    connection::Connection,
    protocol::{xproto::Window, xtest},
    rust_connection::RustConnection,
};
// X11 event opcodes used by XTest fake_input (standard X11 protocol values)
const X11_KEY_PRESS: u8 = 2;
const X11_KEY_RELEASE: u8 = 3;
const X11_BUTTON_PRESS: u8 = 4;
const X11_BUTTON_RELEASE: u8 = 5;
const X11_MOTION_NOTIFY: u8 = 6;
pub(crate) struct InputState {
    pub(crate) conn: RustConnection,
    pub(crate) root: Window,
    pub(crate) screen_w: u16,
    pub(crate) screen_h: u16,
    pub(crate) cursor_x: AtomicI32,
    pub(crate) cursor_y: AtomicI32,
    /// Packed (y << 32) | x of last sent cursor position for atomic compare-swap.
    /// Initialized to !0 (= no position sent yet) so first send always goes through.
    pub(crate) last_sent_packed: AtomicU64,
    pub(crate) keycode_cache: std::sync::Arc<std::collections::HashMap<u32, u8>>,
    /// Track currently pressed keycodes so we can release them on disconnect,
    /// preventing "stuck key" on the X server (especially from virtual keyboard).
    pub(crate) pressed_keys: std::sync::Mutex<std::collections::HashSet<u8>>,
    pub(crate) pressed_buttons: std::sync::Mutex<std::collections::HashSet<u8>>,
}

impl InputState {
    pub(crate) fn release_all(&self) {
        for (held, release) in [
            (&self.pressed_keys, X11_KEY_RELEASE),
            (&self.pressed_buttons, X11_BUTTON_RELEASE),
        ] {
            for code in held.lock().unwrap().drain() {
                let _ = xtest::fake_input(&self.conn, release, code, 0, self.root, 0, 0, 0);
            }
        }
        let _ = self.conn.flush();
    }
}

pub(crate) fn handle_input_message(raw: &str, state: &InputState, scale_x: f64, scale_y: f64) {
    // Use split() iterator directly — no Vec allocation per input event.
    let mut fields = raw.split(',');

    let cmd = match fields.next() {
        Some(c) => c,
        None => return,
    };

    match cmd {
        "mr" => {
            let dx: i32 = match fields.next().and_then(|s| s.parse().ok()) {
                Some(v) => v,
                None => return,
            };
            let dy: i32 = match fields.next().and_then(|s| s.parse().ok()) {
                Some(v) => v,
                None => return,
            };
            let max_x = state.screen_w as i32 - 1;
            let max_y = state.screen_h as i32 - 1;
            let new_x = state
                .cursor_x
                .load(Ordering::Relaxed)
                .saturating_add(dx)
                .clamp(0, max_x);
            let new_y = state
                .cursor_y
                .load(Ordering::Relaxed)
                .saturating_add(dy)
                .clamp(0, max_y);
            state.cursor_x.store(new_x, Ordering::Relaxed);
            state.cursor_y.store(new_y, Ordering::Relaxed);
            let _ = xtest::fake_input(
                &state.conn,
                X11_MOTION_NOTIFY,
                0,
                0,
                state.root,
                new_x as i16,
                new_y as i16,
                0,
            );
            let _ = state.conn.flush();
        }
        "ma" => {
            let raw_x: i32 = match fields.next().and_then(|s| s.parse().ok()) {
                Some(v) => v,
                None => return,
            };
            let raw_y: i32 = match fields.next().and_then(|s| s.parse().ok()) {
                Some(v) => v,
                None => return,
            };
            let new_x = ((raw_x as f64 * scale_x) as i32).clamp(0, state.screen_w as i32 - 1);
            let new_y = ((raw_y as f64 * scale_y) as i32).clamp(0, state.screen_h as i32 - 1);
            state.cursor_x.store(new_x, Ordering::Relaxed);
            state.cursor_y.store(new_y, Ordering::Relaxed);
            let _ = xtest::fake_input(
                &state.conn,
                X11_MOTION_NOTIFY,
                0,
                0,
                state.root,
                new_x as i16,
                new_y as i16,
                0,
            );
            let _ = state.conn.flush();
        }
        "md" | "mu" => {
            let button = match fields.next() {
                Some("1") => 1,
                Some("2") => 2,
                Some("3") => 3,
                _ => return,
            };
            let event = if cmd == "md" {
                state.pressed_buttons.lock().unwrap().insert(button);
                X11_BUTTON_PRESS
            } else {
                state.pressed_buttons.lock().unwrap().remove(&button);
                X11_BUTTON_RELEASE
            };
            let _ = xtest::fake_input(&state.conn, event, button, 0, state.root, 0, 0, 0);
            let _ = state.conn.flush();
        }
        "ms" => {
            let delta: f64 = match fields.next().and_then(|s| s.parse().ok()) {
                Some(v) => v,
                None => return,
            };
            let steps = (delta.abs() / 40.0).round().clamp(1.0, 20.0) as u32;
            let btn = if delta > 0.0 { 5_u8 } else { 4_u8 };
            let cx = state.cursor_x.load(Ordering::Relaxed) as i16;
            let cy = state.cursor_y.load(Ordering::Relaxed) as i16;
            for _ in 0..steps {
                let _ =
                    xtest::fake_input(&state.conn, X11_BUTTON_PRESS, btn, 0, state.root, cx, cy, 0);
                let _ = xtest::fake_input(
                    &state.conn,
                    X11_BUTTON_RELEASE,
                    btn,
                    0,
                    state.root,
                    cx,
                    cy,
                    0,
                );
            }
            let _ = state.conn.flush();
        }
        "kd" => {
            let keysym = match fields.next() {
                Some(s) => code_to_keysym(s),
                None => return,
            };
            if keysym != 0 {
                let kc = find_keycode(state, keysym);
                if kc > 0 {
                    state.pressed_keys.lock().unwrap().insert(kc);
                    let cx = state.cursor_x.load(Ordering::Relaxed) as i16;
                    let cy = state.cursor_y.load(Ordering::Relaxed) as i16;
                    let _ =
                        xtest::fake_input(&state.conn, X11_KEY_PRESS, kc, 0, state.root, cx, cy, 0);
                    let _ = state.conn.flush();
                }
            }
        }
        "ku" => {
            let keysym = match fields.next() {
                Some(s) => code_to_keysym(s),
                None => return,
            };
            if keysym != 0 {
                let kc = find_keycode(state, keysym);
                if kc > 0 {
                    state.pressed_keys.lock().unwrap().remove(&kc);
                    let cx = state.cursor_x.load(Ordering::Relaxed) as i16;
                    let cy = state.cursor_y.load(Ordering::Relaxed) as i16;
                    let _ = xtest::fake_input(
                        &state.conn,
                        X11_KEY_RELEASE,
                        kc,
                        0,
                        state.root,
                        cx,
                        cy,
                        0,
                    );
                    let _ = state.conn.flush();
                }
            }
        }
        _ => {}
    }
}

/// Send current cursor position to browser — reads from the in-memory
/// cursor_x/cursor_y (set by browser input or X11 sync).  Does NOT query
/// X11 itself; use sync_cursor_position for periodic X11 reads.
pub(crate) fn send_cursor_position(
    out_tx: &mpsc::Sender<Message>,
    state: &InputState,
    native_w: u16,
    native_h: u16,
    out_w: u32,
    out_h: u32,
) {
    let x = state.cursor_x.load(Ordering::Relaxed);
    let y = state.cursor_y.load(Ordering::Relaxed);
    let packed = (x as u64) | ((y as u64) << 32);
    // Atomic swap: skip if the same position was already sent
    let prev = state.last_sent_packed.swap(packed, Ordering::Relaxed);
    if prev == packed {
        return;
    }
    // Scale from native X11 coordinates to encoded video coordinates
    let sx = if native_w > 0 {
        x as u64 * out_w as u64 / native_w as u64
    } else {
        x as u64
    };
    let sy = if native_h > 0 {
        y as u64 * out_h as u64 / native_h as u64
    } else {
        y as u64
    };
    // Format cursor JSON directly without serde_json::Value allocation
    let msg = format!(r#"{{"type":"cursor","x":{},"y":{}}}"#, sx, sy);
    let _ = out_tx.try_send(Message::Text(msg.into()));
}

fn find_keycode(s: &InputState, keysym: u32) -> u8 {
    s.keycode_cache.get(&keysym).copied().unwrap_or(0)
}

fn code_to_keysym(code: &str) -> u32 {
    // Perfect-hash static lookup map — compile-time generated, O(1), no hashing overhead.
    use phf::phf_map;
    static KEYMAP: phf::Map<&'static str, u32> = phf_map! {
        "Enter" => 0xff0d,
        "Backspace" => 0xff08,
        "Space" => 0x0020,
        "Tab" => 0xff09,
        "Escape" => 0xff1b,
        "ArrowUp" => 0xff52,
        "ArrowDown" => 0xff54,
        "ArrowLeft" => 0xff51,
        "ArrowRight" => 0xff53,
        "ShiftLeft" => 0xffe1,
        "ShiftRight" => 0xffe1,
        "ControlLeft" => 0xffe3,
        "ControlRight" => 0xffe3,
        "AltLeft" => 0xffe9,
        "AltRight" => 0xffe9,
        "MetaLeft" => 0xffeb,
        "MetaRight" => 0xffeb,
        "CapsLock" => 0xffe5,
        "Delete" => 0xffff,
        "Insert" => 0xff63,
        "Home" => 0xff50,
        "End" => 0xff57,
        "PageUp" => 0xff55,
        "PageDown" => 0xff56,
        "Minus" => 0x002d,
        "Equal" => 0x003d,
        "BracketLeft" => 0x005b,
        "BracketRight" => 0x005d,
        "Semicolon" => 0x003b,
        "Quote" => 0x0027,
        "Backquote" => 0x0060,
        "PrintScreen" => 0xff61,
        "ScrollLock" => 0xff14,
        "Pause" => 0xff13,
        "Break" => 0xff6b,
        "SysRq" => 0xff15,
        "NumLock" => 0xff7f,
        "Comma" => 0x002c,
        "Period" => 0x002e,
        "Slash" => 0x002f,
        "Backslash" => 0x005c,
        "IntlBackslash" => 0x005c,
        "Numpad0" => 0xffb0,
        "Numpad1" => 0xffb1,
        "Numpad2" => 0xffb2,
        "Numpad3" => 0xffb3,
        "Numpad4" => 0xffb4,
        "Numpad5" => 0xffb5,
        "Numpad6" => 0xffb6,
        "Numpad7" => 0xffb7,
        "Numpad8" => 0xffb8,
        "Numpad9" => 0xffb9,
        "NumpadEnter" => 0xff8d,
        "NumpadAdd" => 0xffab,
        "NumpadSubtract" => 0xffad,
        "NumpadMultiply" => 0xffaa,
        "NumpadDivide" => 0xffaf,
        "NumpadDecimal" => 0xffae,
    };

    if let Some(&keysym) = KEYMAP.get(code) {
        return keysym;
    }
    // Function keys: F1..F24
    if code.starts_with('F') && code.len() <= 4 {
        let n: u32 = code[1..].parse().unwrap_or(0);
        if (1..=24).contains(&n) {
            return 0xffbe + n - 1;
        }
    }
    // Digit keys: Digit0..Digit9
    if let Some(d) = code.strip_prefix("Digit") {
        if d.len() == 1 {
            let b = d.as_bytes()[0];
            if b.is_ascii_digit() {
                return b as u32;
            }
        }
    }
    // Letter keys: KeyA..KeyZ
    if let Some(c) = code.strip_prefix("Key") {
        if c.len() == 1 {
            let b = c.as_bytes()[0];
            if b.is_ascii_alphabetic() {
                return b as u32;
            }
        }
    }
    0
}
