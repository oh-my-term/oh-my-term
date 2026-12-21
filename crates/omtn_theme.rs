//! Shared validation and representation for the optional native theme bridge.
//!
//! The renderer sends opaque `#RRGGBB` values. Keeping parsing here means the
//! desktop and mobile command paths enforce the same boundary before touching
//! a platform window or JNI.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

impl Rgb {
    /// Return an opaque Android ARGB value. Android's `Color` APIs use the
    /// alpha byte first, while the renderer intentionally sends no alpha.
    #[cfg(any(target_os = "android", test))]
    pub const fn argb(self) -> i32 {
        ((0xff_u32 << 24)
            | ((self.red as u32) << 16)
            | ((self.green as u32) << 8)
            | self.blue as u32) as i32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeRequest {
    pub dark: bool,
    pub background: Rgb,
    pub foreground: Rgb,
    pub accent: Rgb,
}

impl ThemeRequest {
    pub fn parse(
        dark: bool,
        background: &str,
        foreground: &str,
        accent: &str,
    ) -> Result<Self, String> {
        Ok(Self {
            dark,
            background: parse_rgb("background", background)?,
            foreground: parse_rgb("foreground", foreground)?,
            accent: parse_rgb("accent", accent)?,
        })
    }
}

fn hex_digit(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

fn parse_rgb(name: &str, value: &str) -> Result<Rgb, String> {
    let bytes = value.as_bytes();
    if bytes.len() != 7 || bytes[0] != b'#' {
        return Err(format!("{name} must be an opaque #RRGGBB color"));
    }
    let channel = |offset: usize| -> Option<u8> {
        Some((hex_digit(bytes[offset])? << 4) | hex_digit(bytes[offset + 1])?)
    };
    let red = channel(1);
    let green = channel(3);
    let blue = channel(5);
    match (red, green, blue) {
        (Some(red), Some(green), Some(blue)) => Ok(Rgb { red, green, blue }),
        _ => Err(format!("{name} must be an opaque #RRGGBB color")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_opaque_rgb_and_android_argb() {
        let theme = ThemeRequest::parse(true, "#0c0e14", "#E0E6EF", "#64e6a2").unwrap();
        assert!(theme.dark);
        assert_eq!(
            theme.background,
            Rgb {
                red: 12,
                green: 14,
                blue: 20
            }
        );
        assert_eq!(
            theme.foreground,
            Rgb {
                red: 224,
                green: 230,
                blue: 239
            }
        );
        assert_eq!(theme.accent.argb(), 0xff64e6a2_u32 as i32);
    }

    #[test]
    fn rejects_shorthand_alpha_whitespace_and_non_hex_values() {
        for value in ["#abc", "#aabbccdd", "aabbcc", "#aabbcc ", "#gg0000", ""] {
            assert!(
                ThemeRequest::parse(false, value, "#000000", "#ffffff").is_err(),
                "accepted invalid background {value:?}"
            );
        }
        assert!(ThemeRequest::parse(false, "#000000", "#fff", "#ffffff").is_err());
        assert!(ThemeRequest::parse(false, "#000000", "#ffffff", "#fffffg").is_err());
    }

    #[test]
    fn reports_the_invalid_field() {
        let error = ThemeRequest::parse(false, "#000000", "#fffffg", "#ffffff").unwrap_err();
        assert!(
            error.starts_with("foreground "),
            "unexpected error: {error}"
        );
    }
}
