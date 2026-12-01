//! gpui key names → Windows virtual-key codes (what GameStream hosts expect).

pub const VK_LSHIFT: u16 = 0xA0;
pub const VK_LCONTROL: u16 = 0xA2;
pub const VK_LMENU: u16 = 0xA4;
pub const VK_LWIN: u16 = 0x5B;

pub fn vk_for_key(key: &str) -> Option<u16> {
    let vk = match key {
        "enter" => 0x0D,
        "escape" => 0x1B,
        "backspace" => 0x08,
        "tab" => 0x09,
        "space" | " " => 0x20,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "delete" => 0x2E,
        "insert" => 0x2D,
        "capslock" => 0x14,
        "menu" => 0x5D,
        "-" | "_" => 0xBD,
        "=" | "+" => 0xBB,
        "[" | "{" => 0xDB,
        "]" | "}" => 0xDD,
        "\\" | "|" => 0xDC,
        ";" | ":" => 0xBA,
        "'" | "\"" => 0xDE,
        "," | "<" => 0xBC,
        "." | ">" => 0xBE,
        "/" | "?" => 0xBF,
        "`" | "~" => 0xC0,
        ")" => 0x30,
        "!" => 0x31,
        "@" => 0x32,
        "#" => 0x33,
        "$" => 0x34,
        "%" => 0x35,
        "^" => 0x36,
        "&" => 0x37,
        "*" => 0x38,
        "(" => 0x39,
        _ => {
            let mut chars = key.chars();
            let c = chars.next()?;
            if chars.next().is_none() {
                return match c.to_ascii_lowercase() {
                    c @ 'a'..='z' => Some(0x41 + (c as u16 - 'a' as u16)),
                    c @ '0'..='9' => Some(0x30 + (c as u16 - '0' as u16)),
                    _ => None,
                };
            }
            // f1..f24
            let n: u16 = key.strip_prefix('f')?.parse().ok()?;
            return (1..=24).contains(&n).then(|| 0x6F + n);
        }
    };
    Some(vk)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_keys() {
        assert_eq!(vk_for_key("a"), Some(0x41));
        assert_eq!(vk_for_key("Z"), Some(0x5A));
        assert_eq!(vk_for_key("7"), Some(0x37));
        assert_eq!(vk_for_key("f1"), Some(0x70));
        assert_eq!(vk_for_key("f12"), Some(0x7B));
        assert_eq!(vk_for_key("enter"), Some(0x0D));
        assert_eq!(vk_for_key("?"), Some(0xBF));
        assert_eq!(vk_for_key("fn"), None);
    }
}
