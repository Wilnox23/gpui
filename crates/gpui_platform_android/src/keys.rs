//! Hardware (and keyboard-sent) keys as GPUI keystrokes.

use gpui::{Keystroke, Modifiers};

pub(crate) fn modifiers(meta: i32) -> Modifiers {
    Modifiers {
        shift: meta & 0x1 != 0,
        alt: meta & 0x2 != 0,
        control: meta & 0x1000 != 0,
        platform: meta & 0x1_0000 != 0,
        function: false,
    }
}

/// `character` is what the key types with the current modifiers, 0 if nothing. `None` for keys
/// left to the system, such as volume.
pub(crate) fn keystroke(code: i32, character: i32, meta: i32) -> Option<Keystroke> {
    let modifiers = modifiers(meta);
    let typed = u32::try_from(character)
        .ok()
        .and_then(char::from_u32)
        .filter(|c| !c.is_control());
    let named = match code {
        19 => "up",
        20 => "down",
        21 => "left",
        22 => "right",
        61 => "tab",
        62 => "space",
        66 | 160 => "enter",
        67 => "backspace",
        92 => "pageup",
        93 => "pagedown",
        111 => "escape",
        112 => "delete",
        122 => "home",
        123 => "end",
        _ => "",
    };
    let key = match code {
        _ if !named.is_empty() => named.to_owned(),
        7..=16 => ((b'0' + (code - 7) as u8) as char).to_string(),
        29..=54 => ((b'a' + (code - 29) as u8) as char).to_string(),
        131..=142 => format!("f{}", code - 130),
        _ => typed?.to_lowercase().to_string(),
    };
    let key_char = match named {
        "enter" => Some("\n".to_owned()),
        "tab" => Some("\t".to_owned()),
        "space" => Some(" ".to_owned()),
        _ => typed.map(String::from),
    }
    .filter(|_| !modifiers.control && !modifiers.platform);
    Some(Keystroke {
        modifiers,
        key,
        key_char,
    })
}
