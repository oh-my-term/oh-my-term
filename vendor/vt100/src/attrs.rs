use crate::term::BufWrite as _;

/// Represents a foreground or background color for cells.
#[derive(Eq, PartialEq, Debug, Copy, Clone, Default)]
pub enum Color {
    /// The default terminal color.
    #[default]
    Default,

    /// An indexed terminal color.
    Idx(u8),

    /// An RGB terminal color. The parameters are (red, green, blue).
    Rgb(u8, u8, u8),
}

const TEXT_MODE_INTENSITY: u8 = 0b0000_0011;
const TEXT_MODE_BOLD: u8 = 0b0000_0001;
const TEXT_MODE_DIM: u8 = 0b0000_0010;
const TEXT_MODE_ITALIC: u8 = 0b0000_0100;
const TEXT_MODE_INVERSE: u8 = 0b0001_0000;

const TEXT_MODE_BLINK: u8 = 1 << 5;
const TEXT_MODE_INVISIBLE: u8 = 1 << 6;
const TEXT_MODE_STRIKE: u8 = 1 << 7;
const TEXT_MODE_OVERLINE: u8 = 1 << 3;

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub struct Attrs {
    pub fgcolor: Color,
    pub bgcolor: Color,
    pub mode: u8,
    pub underline_style: u8,
    pub underline_color: Color,
}

impl Attrs {
    pub fn bold(&self) -> bool {
        self.mode & TEXT_MODE_BOLD != 0
    }

    pub fn dim(&self) -> bool {
        self.mode & TEXT_MODE_DIM != 0
    }

    fn intensity(&self) -> u8 {
        self.mode & TEXT_MODE_INTENSITY
    }

    pub fn set_bold(&mut self) {
        self.mode |= TEXT_MODE_BOLD;
    }

    pub fn set_dim(&mut self) {
        self.mode |= TEXT_MODE_DIM;
    }

    pub fn set_normal_intensity(&mut self) {
        self.mode &= !TEXT_MODE_INTENSITY;
    }

    pub fn italic(&self) -> bool {
        self.mode & TEXT_MODE_ITALIC != 0
    }

    pub fn set_italic(&mut self, italic: bool) {
        if italic {
            self.mode |= TEXT_MODE_ITALIC;
        } else {
            self.mode &= !TEXT_MODE_ITALIC;
        }
    }

    pub fn underline(&self) -> bool {
        self.underline_style != 0
    }

    pub fn set_underline_style(&mut self, style: u16) {
        self.underline_style = if style <= 5 { style as u8 } else { 1 };
    }

    pub fn set_decoration(&mut self, code: u16, enabled: bool) {
        let flag = match code {
            5 => TEXT_MODE_BLINK,
            8 => TEXT_MODE_INVISIBLE,
            9 => TEXT_MODE_STRIKE,
            53 => TEXT_MODE_OVERLINE,
            _ => return,
        };
        if enabled {
            self.mode |= flag;
        } else {
            self.mode &= !flag;
        }
    }

    pub fn inverse(&self) -> bool {
        self.mode & TEXT_MODE_INVERSE != 0
    }

    pub fn set_inverse(&mut self, inverse: bool) {
        if inverse {
            self.mode |= TEXT_MODE_INVERSE;
        } else {
            self.mode &= !TEXT_MODE_INVERSE;
        }
    }

    pub fn write_escape_code_diff(&self, contents: &mut Vec<u8>, other: &Self) {
        if self != other && self == &Self::default() {
            crate::term::ClearAttrs.write_buf(contents);
            return;
        }

        let attrs = crate::term::Attrs::default();

        let attrs = if self.fgcolor == other.fgcolor {
            attrs
        } else {
            attrs.fgcolor(self.fgcolor)
        };
        let attrs = if self.bgcolor == other.bgcolor {
            attrs
        } else {
            attrs.bgcolor(self.bgcolor)
        };
        let attrs = if self.intensity() == other.intensity() {
            attrs
        } else {
            attrs
                .intensity_reset(other.intensity() & !self.intensity() != 0)
                .intensity(match self.intensity() {
                    0 => crate::term::Intensity::Normal,
                    TEXT_MODE_BOLD => crate::term::Intensity::Bold,
                    TEXT_MODE_DIM => crate::term::Intensity::Dim,
                    _ => crate::term::Intensity::BoldDim,
                })
        };
        let attrs = if self.italic() == other.italic() {
            attrs
        } else {
            attrs.italic(self.italic())
        };
        let attrs = if self.underline_style == other.underline_style {
            attrs
        } else {
            attrs.underline(self.underline_style)
        };
        let attrs = if self.inverse() == other.inverse() {
            attrs
        } else {
            attrs.inverse(self.inverse())
        };

        let attrs = if self.underline_color == other.underline_color {
            attrs
        } else {
            attrs.underline_color(self.underline_color)
        };
        let mut attrs = attrs;
        for (code, flag) in [
            (5, TEXT_MODE_BLINK),
            (8, TEXT_MODE_INVISIBLE),
            (9, TEXT_MODE_STRIKE),
            (53, TEXT_MODE_OVERLINE),
        ] {
            if self.mode & flag != other.mode & flag {
                attrs = attrs.decoration(code, self.mode & flag != 0);
            }
        }
        attrs.write_buf(contents);
    }
}
