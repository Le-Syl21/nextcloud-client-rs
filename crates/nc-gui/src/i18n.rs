// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The interface languages (`rust-i18n`, TOML files in `locales/`). The
//! system language is used unless the user picked one.

/// The languages the interface is translated to, with their own names.
pub const LANGUAGES: &[(&str, &str)] = &[("en", "English"), ("fr", "Français")];

/// The language of `tag` (`fr-FR`, `fr_FR.UTF-8`, `en`), if we have it.
pub fn match_language(tag: &str) -> Option<&'static str> {
    let primary = tag
        .split(['-', '_', '.', '@'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    LANGUAGES
        .iter()
        .map(|(code, _)| *code)
        .find(|code| *code == primary)
}

/// The system's language, or English.
pub fn system_language() -> &'static str {
    sys_locale::get_locales()
        .find_map(|l| match_language(&l))
        .unwrap_or("en")
}

/// Uses `code` (a [`LANGUAGES`] code; `None`: the system's language).
pub fn apply(code: Option<&str>) {
    let code = code
        .and_then(match_language)
        .unwrap_or_else(system_language);
    rust_i18n::set_locale(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_tags_match_our_languages() {
        assert_eq!(match_language("fr-FR"), Some("fr"));
        assert_eq!(match_language("fr_FR.UTF-8"), Some("fr"));
        assert_eq!(match_language("EN"), Some("en"));
        assert_eq!(match_language("de-DE"), None);
        assert_eq!(match_language(""), None);
    }
}
