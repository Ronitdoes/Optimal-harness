use super::*;

pub(crate) fn encode_key(event: &KeyDownEvent) -> Option<Vec<u8>> {
    let mods = event.keystroke.modifiers;
    let ctrl = mods.control;
    let key = event.keystroke.key.as_str();

    // Let Ctrl+` bubble up so the app-wide terminal toggle shortcut handles it.
    if ctrl && matches!(key, "`" | "quoteleft") && !mods.shift && !mods.alt && !mods.platform {
        return None;
    }

    if ctrl && !mods.alt && !mods.platform && key.len() == 1 {
        let ch = key.as_bytes()[0].to_ascii_lowercase();
        if ch.is_ascii_lowercase() {
            return Some(vec![ch - b'a' + 1]);
        }
    }

    match key {
        "enter" => return Some(b"\r".to_vec()),
        "backspace" => return Some(vec![0x7f]),
        "tab" => return Some(b"\t".to_vec()),
        "escape" => return Some(vec![0x1b]),
        "up" => return Some(b"\x1b[A".to_vec()),
        "down" => return Some(b"\x1b[B".to_vec()),
        "right" => return Some(b"\x1b[C".to_vec()),
        "left" => return Some(b"\x1b[D".to_vec()),
        "home" => return Some(b"\x1b[H".to_vec()),
        "end" => return Some(b"\x1b[F".to_vec()),
        "pageup" => return Some(b"\x1b[5~".to_vec()),
        "pagedown" => return Some(b"\x1b[6~".to_vec()),
        "delete" => return Some(b"\x1b[3~".to_vec()),
        _ => {}
    }

    if !ctrl
        && !mods.platform
        && let Some(text) = event.keystroke.key_char.as_deref()
        && !text.is_empty()
    {
        return Some(text.as_bytes().to_vec());
    }
    None
}
