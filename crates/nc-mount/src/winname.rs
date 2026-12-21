// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Names Windows cannot hold, shown as look-alike characters.
//!
//! Nextcloud accepts names Windows refuses: `" * : < > ? \ |`, control
//! characters, a trailing space or dot, and the device names (`CON`,
//! `NUL.txt`…). The Windows backend shows them with a look-alike character
//! in their place, as rclone's default Windows encoding does, and turns
//! every name coming from Windows back into the server's:
//!
//! | server | Windows |
//! |---|---|
//! | `" * : < > ? \ \|` | `＂ ＊ ： ＜ ＞ ？ ＼ ｜` (full-width forms, U+FF02…) |
//! | control characters U+0000–U+001F | `␀`–`␟` (U+2400–U+241F) |
//! | a trailing space / dot | `␠` (U+2420) / `．` (U+FF0E) |
//! | the last letter or digit of a device name (`CON`, `com1.txt`) | its full-width form (`COＮ`, `comＯ1`… see below) |
//!
//! So that this is reversible, a server name that already contains one of
//! the look-alike characters in a place where it would be read back as a
//! replacement gets `‛` (U+201B) before it, and so does a `‛` itself.

/// The escape put before a character that must be read literally.
const QUOTE: char = '\u{201B}';

/// The device names Windows reserves, with or without an extension.
const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// The look-alike of a character Windows refuses anywhere in a name.
fn replacement(c: char) -> Option<char> {
    Some(match c {
        '"' => '\u{FF02}',
        '*' => '\u{FF0A}',
        ':' => '\u{FF1A}',
        '<' => '\u{FF1C}',
        '>' => '\u{FF1E}',
        '?' => '\u{FF1F}',
        '\\' => '\u{FF3C}',
        '|' => '\u{FF5C}',
        c if (c as u32) < 0x20 => char::from_u32(0x2400 + c as u32)?,
        _ => return None,
    })
}

/// The character a look-alike stands for.
fn original(c: char) -> Option<char> {
    Some(match c {
        '\u{FF02}' => '"',
        '\u{FF0A}' => '*',
        '\u{FF1A}' => ':',
        '\u{FF1C}' => '<',
        '\u{FF1E}' => '>',
        '\u{FF1F}' => '?',
        '\u{FF3C}' => '\\',
        '\u{FF5C}' => '|',
        c @ '\u{2400}'..='\u{241F}' => char::from_u32(c as u32 - 0x2400)?,
        _ => return None,
    })
}

/// The full-width form of an ASCII letter or digit, and back.
fn full_width(c: char) -> Option<char> {
    c.is_ascii_alphanumeric()
        .then(|| char::from_u32(c as u32 + 0xFEE0))
        .flatten()
}

fn half_width(c: char) -> Option<char> {
    match c {
        '\u{FF10}'..='\u{FF19}' | '\u{FF21}'..='\u{FF3A}' | '\u{FF41}'..='\u{FF5A}' => {
            char::from_u32(c as u32 - 0xFEE0)
        }
        _ => None,
    }
}

/// The part of a name Windows compares with the device names: before the
/// first dot.
fn stem_len(chars: &[char]) -> usize {
    chars.iter().position(|c| *c == '.').unwrap_or(chars.len())
}

fn is_reserved(stem: &[char]) -> bool {
    let s: String = stem.iter().collect();
    RESERVED.iter().any(|r| r.eq_ignore_ascii_case(&s))
}

/// Where a device name's stem gets its full-width character: the last one.
/// `None` when the name is not a device name.
fn device_index(chars: &[char]) -> Option<usize> {
    let n = stem_len(chars);
    (n > 0 && is_reserved(&chars[..n])).then(|| n - 1)
}

/// Whether `chars[..=i]` with its last character made half-width again
/// would read as a device name stem: then that full-width character is a
/// replacement.
fn is_device_replacement(chars: &[char], i: usize) -> bool {
    let n = stem_len(chars);
    if i + 1 != n {
        return false;
    }
    let Some(h) = half_width(chars[i]) else {
        return false;
    };
    let mut stem = chars[..n].to_vec();
    stem[i] = h;
    is_reserved(&stem)
}

/// A server name as Windows shows it.
pub fn to_windows(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let last = chars.len().saturating_sub(1);
    let device = device_index(&chars);
    let mut out = String::with_capacity(name.len());
    for (i, &c) in chars.iter().enumerate() {
        // Read back as a replacement: escape it.
        let literal_lookalike = c == QUOTE
            || original(c).is_some()
            || (i == last && (c == '\u{2420}' || c == '\u{FF0E}'))
            || is_device_replacement(&chars, i);
        if literal_lookalike {
            out.push(QUOTE);
            out.push(c);
        } else if let Some(r) = replacement(c) {
            out.push(r);
        } else if i == last && c == ' ' {
            out.push('\u{2420}');
        } else if i == last && c == '.' {
            out.push('\u{FF0E}');
        } else if Some(i) == device {
            out.push(full_width(c).unwrap_or(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// A name coming from Windows as the server knows it.
pub fn from_windows(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let last = chars.len().saturating_sub(1);
    let mut out = String::with_capacity(name.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == QUOTE && i + 1 < chars.len() {
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if let Some(o) = original(c) {
            out.push(o);
        } else if i == last && c == '\u{2420}' {
            out.push(' ');
        } else if i == last && c == '\u{FF0E}' {
            out.push('.');
        } else if is_device_replacement(&chars, i) {
            out.push(half_width(c).unwrap_or(c));
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(server: &str, windows: &str) {
        assert_eq!(to_windows(server), windows, "to_windows({server:?})");
        assert_eq!(from_windows(windows), server, "from_windows({windows:?})");
    }

    #[test]
    fn plain_names_are_unchanged() {
        for n in [
            "a.txt",
            "Été 2026.jpg",
            "conx.d",
            "CONSOLE",
            "x.con",
            "COM10",
            "  lead",
        ] {
            round_trip(n, n);
        }
    }

    #[test]
    fn forbidden_characters_become_look_alikes() {
        round_trip("a:b", "a\u{FF1A}b");
        round_trip("what?.txt", "what\u{FF1F}.txt");
        round_trip(
            r#"<"*|\>"#,
            "\u{FF1C}\u{FF02}\u{FF0A}\u{FF5C}\u{FF3C}\u{FF1E}",
        );
        round_trip("tab\there", "tab\u{2409}here");
    }

    #[test]
    fn trailing_space_and_dot() {
        round_trip("name ", "name\u{2420}");
        round_trip("name.", "name\u{FF0E}");
        round_trip("a. b", "a. b");
        round_trip("..", ".\u{FF0E}");
    }

    #[test]
    fn device_names() {
        round_trip("CON", "CO\u{FF2E}");
        round_trip("nul.txt", "nu\u{FF4C}.txt");
        round_trip("com1.tar.gz", "com\u{FF11}.tar.gz");
        round_trip("LPT9", "LPT\u{FF19}");
        round_trip("con.d", "co\u{FF4E}.d");
    }

    #[test]
    fn look_alikes_on_the_server_are_kept_literally() {
        round_trip("a\u{FF1A}b", "a\u{201B}\u{FF1A}b");
        round_trip("\u{201B}x", "\u{201B}\u{201B}x");
        round_trip("name\u{2420}", "name\u{201B}\u{2420}");
        round_trip("CO\u{FF2E}", "CO\u{201B}\u{FF2E}");
        // Not at the end / not a device stem: no ambiguity, no escape.
        round_trip("\u{2420}x", "\u{2420}x");
        round_trip("AB\u{FF23}", "AB\u{FF23}");
    }

    #[test]
    fn every_name_survives_the_round_trip() {
        let pieces = [
            "a", ":", " ", ".", "CON", "\u{FF1A}", "\u{201B}", "\u{2420}", "\u{FF0E}", "\u{FF2E}",
            "\u{1}", "?",
        ];
        for a in pieces {
            for b in pieces {
                for c in pieces {
                    let name = format!("{a}{b}{c}");
                    assert_eq!(from_windows(&to_windows(&name)), name, "{name:?}");
                    let w = to_windows(&name);
                    assert!(
                        !w.chars().any(|c| replacement(c).is_some()),
                        "{name:?} → {w:?} keeps a forbidden character"
                    );
                    assert!(!w.ends_with([' ', '.']), "{name:?} → {w:?}");
                }
            }
        }
    }
}
