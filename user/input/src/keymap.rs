// user/input/src/keymap.rs
//! Set-1 scancode layout tables for US QWERTY and Persian (ISIRI 9147).

use userlib::input::{LAYOUT_FA, MOD_SHIFT};

/// Maps a Set-1 make scancode to a Unicode scalar value in the active layout.
pub fn map_scancode(sc: u8, mods: u32, layout: u64) -> Option<char> {
    let shift = (mods & MOD_SHIFT) != 0;
    if sc == 0x39 {
        // Space; Shift+Space in Persian layout produces ZWNJ (U+200C half-space).
        if layout == LAYOUT_FA && shift {
            return Some('\u{200C}');
        }
        return Some(' ');
    }
    if sc == 0x0E {
        return Some('\x08');
    }
    if sc == 0x0F {
        return Some('\t');
    }
    if sc == 0x1C {
        return Some('\n');
    }

    if layout == LAYOUT_FA {
        map_persian(sc, shift)
    } else {
        map_us(sc, shift)
    }
}

fn map_us(sc: u8, shift: bool) -> Option<char> {
    let ch = match sc {
        0x02 => if shift { '!' } else { '1' },
        0x03 => if shift { '@' } else { '2' },
        0x04 => if shift { '#' } else { '3' },
        0x05 => if shift { '$' } else { '4' },
        0x06 => if shift { '%' } else { '5' },
        0x07 => if shift { '^' } else { '6' },
        0x08 => if shift { '&' } else { '7' },
        0x09 => if shift { '*' } else { '8' },
        0x0A => if shift { '(' } else { '9' },
        0x0B => if shift { ')' } else { '0' },
        0x0C => if shift { '_' } else { '-' },
        0x0D => if shift { '+' } else { '=' },
        0x10 => if shift { 'Q' } else { 'q' },
        0x11 => if shift { 'W' } else { 'w' },
        0x12 => if shift { 'E' } else { 'e' },
        0x13 => if shift { 'R' } else { 'r' },
        0x14 => if shift { 'T' } else { 't' },
        0x15 => if shift { 'Y' } else { 'y' },
        0x16 => if shift { 'U' } else { 'u' },
        0x17 => if shift { 'I' } else { 'i' },
        0x18 => if shift { 'O' } else { 'o' },
        0x19 => if shift { 'P' } else { 'p' },
        0x1A => if shift { '{' } else { '[' },
        0x1B => if shift { '}' } else { ']' },
        0x1E => if shift { 'A' } else { 'a' },
        0x1F => if shift { 'S' } else { 's' },
        0x20 => if shift { 'D' } else { 'd' },
        0x21 => if shift { 'F' } else { 'f' },
        0x22 => if shift { 'G' } else { 'g' },
        0x23 => if shift { 'H' } else { 'h' },
        0x24 => if shift { 'J' } else { 'j' },
        0x25 => if shift { 'K' } else { 'k' },
        0x26 => if shift { 'L' } else { 'l' },
        0x27 => if shift { ':' } else { ';' },
        0x28 => if shift { '"' } else { '\'' },
        0x2C => if shift { 'Z' } else { 'z' },
        0x2D => if shift { 'X' } else { 'x' },
        0x2E => if shift { 'C' } else { 'c' },
        0x2F => if shift { 'V' } else { 'v' },
        0x30 => if shift { 'B' } else { 'b' },
        0x31 => if shift { 'N' } else { 'n' },
        0x32 => if shift { 'M' } else { 'm' },
        0x33 => if shift { '<' } else { ',' },
        0x34 => if shift { '>' } else { '.' },
        0x35 => if shift { '?' } else { '/' },
        _ => return None,
    };
    Some(ch)
}

/// Persian standard keyboard mapping (ISIRI 9147).
fn map_persian(sc: u8, shift: bool) -> Option<char> {
    let ch = match sc {
        0x02 => if shift { '!' } else { '۱' },
        0x03 => if shift { '٬' } else { '۲' },
        0x04 => if shift { '٫' } else { '۳' },
        0x05 => if shift { '﷼' } else { '۴' },
        0x06 => if shift { '٪' } else { '۵' },
        0x07 => if shift { '×' } else { '۶' },
        0x08 => if shift { '،' } else { '۷' },
        0x09 => if shift { '*' } else { '۸' },
        0x0A => if shift { ')' } else { '۹' },
        0x0B => if shift { '(' } else { '۰' },
        0x10 => if shift { 'ْ' } else { 'ض' },
        0x11 => if shift { 'ٌ' } else { 'ص' },
        0x12 => if shift { 'ٍ' } else { 'ث' },
        0x13 => if shift { 'ً' } else { 'ق' },
        0x14 => if shift { 'ُ' } else { 'ف' },
        0x15 => if shift { 'ِ' } else { 'غ' },
        0x16 => if shift { 'َ' } else { 'ع' },
        0x17 => if shift { 'ّ' } else { 'ه' },
        0x18 => if shift { ']' } else { 'خ' },
        0x19 => if shift { '[' } else { 'ح' },
        0x1A => if shift { '}' } else { 'ج' },
        0x1B => if shift { '{' } else { 'چ' },
        0x2B => if shift { '|' } else { 'پ' },
        0x1E => if shift { 'ؤ' } else { 'ش' },
        0x1F => if shift { 'ئ' } else { 'س' },
        0x20 => if shift { 'ي' } else { 'ی' },
        0x21 => if shift { 'إ' } else { 'ب' },
        0x22 => if shift { 'أ' } else { 'ل' },
        0x23 => if shift { 'آ' } else { 'ا' },
        0x24 => if shift { 'ة' } else { 'ت' },
        0x25 => if shift { '»' } else { 'ن' },
        0x26 => if shift { '«' } else { 'م' },
        0x27 => if shift { ':' } else { 'ک' },
        0x28 => if shift { '؛' } else { 'گ' },
        0x2C => if shift { 'ك' } else { 'ظ' },
        0x2D => if shift { 'ٓ' } else { 'ط' },
        0x2E => if shift { 'ژ' } else { 'ز' },
        0x2F => if shift { 'ٰ' } else { 'ر' },
        0x30 => if shift { '\u{200C}' } else { 'ذ' },
        0x31 => if shift { 'ٔ' } else { 'د' },
        0x32 => if shift { 'ء' } else { 'ئ' },
        0x33 => if shift { '<' } else { 'و' },
        0x34 => if shift { '>' } else { '.' },
        0x35 => if shift { '؟' } else { '/' },
        _ => return None,
    };
    Some(ch)
}
