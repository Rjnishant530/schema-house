//! Colors and the light/dark export palettes.

/// An sRGB color with straight (non-premultiplied) alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const WHITE: Rgba = Rgba::rgb(0xff, 0xff, 0xff);
    pub const BLACK: Rgba = Rgba::rgb(0, 0, 0);

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Rgba { r, g, b, a: 0xff }
    }

    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Rgba { r, g, b, a }
    }

    /// Parses `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa` (the forms
    /// [`sh_model::limits::is_valid_color`] accepts). Anything else is `None`.
    pub fn parse_hex(s: &str) -> Option<Rgba> {
        if !sh_model::limits::is_valid_color(s) {
            return None;
        }
        let hex = &s[1..];
        let nibble = |i: usize| u8::from_str_radix(&hex[i..=i], 16).ok();
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
        match hex.len() {
            3 | 4 => {
                let r = nibble(0)? * 17;
                let g = nibble(1)? * 17;
                let b = nibble(2)? * 17;
                let a = if hex.len() == 4 {
                    nibble(3)? * 17
                } else {
                    0xff
                };
                Some(Rgba { r, g, b, a })
            }
            6 | 8 => {
                let a = if hex.len() == 8 { byte(6)? } else { 0xff };
                Some(Rgba {
                    r: byte(0)?,
                    g: byte(2)?,
                    b: byte(4)?,
                    a,
                })
            }
            _ => None,
        }
    }

    /// `#rrggbb` (lowercase), alpha dropped; pair with [`Rgba::opacity`].
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    /// Alpha as `0.0..=1.0`.
    pub fn opacity(self) -> f32 {
        f32::from(self.a) / 255.0
    }

    pub fn with_alpha(self, a: u8) -> Rgba {
        Rgba { a, ..self }
    }

    /// WCAG relative luminance (alpha ignored).
    pub fn luminance(self) -> f32 {
        fn channel(c: u8) -> f32 {
            let c = f32::from(c) / 255.0;
            if c <= 0.039_28 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(self.r) + 0.7152 * channel(self.g) + 0.0722 * channel(self.b)
    }

    /// Black or white, whichever reads better on `self`.
    pub fn contrasting_text(self) -> Rgba {
        if self.luminance() > 0.4 {
            Rgba::rgb(0x11, 0x18, 0x27)
        } else {
            Rgba::WHITE
        }
    }
}

/// Export color theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Theme {
    #[default]
    Light,
    Dark,
}

/// Concrete colors for one [`Theme`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Canvas background (used when a background is requested without a color).
    pub background: Rgba,
    pub table_fill: Rgba,
    pub table_border: Rgba,
    /// Header fill for tables without a color.
    pub header_fill: Rgba,
    pub title_text: Rgba,
    pub text: Rgba,
    pub type_text: Rgba,
    pub row_separator: Rgba,
    pub edge: Rgba,
    pub pk_badge: Rgba,
    pub fk_badge: Rgba,
    /// Areas without a color.
    pub area: Rgba,
    pub area_text: Rgba,
    /// Notes without a color.
    pub note_fill: Rgba,
    pub note_border: Rgba,
    pub note_text: Rgba,
}

/// A palette colour's role. With [`crate::SvgOptions::hooks`] each element
/// painted with a palette colour carries the class `<attr>-<name>` (e.g.
/// `fill-table-fill`, `stroke-edge`), so a stylesheet can switch themes.
/// The names are stable: the HTML viewer's stylesheet is keyed on them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Background,
    TableFill,
    TableBorder,
    HeaderFill,
    TitleText,
    Text,
    TypeText,
    RowSeparator,
    Edge,
    PkBadge,
    FkBadge,
    Area,
    AreaText,
    NoteFill,
    NoteBorder,
    NoteText,
}

impl Role {
    pub const ALL: [Role; 16] = [
        Role::Background,
        Role::TableFill,
        Role::TableBorder,
        Role::HeaderFill,
        Role::TitleText,
        Role::Text,
        Role::TypeText,
        Role::RowSeparator,
        Role::Edge,
        Role::PkBadge,
        Role::FkBadge,
        Role::Area,
        Role::AreaText,
        Role::NoteFill,
        Role::NoteBorder,
        Role::NoteText,
    ];

    /// The stable class suffix.
    pub fn name(self) -> &'static str {
        match self {
            Role::Background => "background",
            Role::TableFill => "table-fill",
            Role::TableBorder => "table-border",
            Role::HeaderFill => "header-fill",
            Role::TitleText => "title-text",
            Role::Text => "text",
            Role::TypeText => "type-text",
            Role::RowSeparator => "row-separator",
            Role::Edge => "edge",
            Role::PkBadge => "pk-badge",
            Role::FkBadge => "fk-badge",
            Role::Area => "area",
            Role::AreaText => "area-text",
            Role::NoteFill => "note-fill",
            Role::NoteBorder => "note-border",
            Role::NoteText => "note-text",
        }
    }
}

impl Palette {
    /// The colour of `role`.
    pub fn color(&self, role: Role) -> Rgba {
        match role {
            Role::Background => self.background,
            Role::TableFill => self.table_fill,
            Role::TableBorder => self.table_border,
            Role::HeaderFill => self.header_fill,
            Role::TitleText => self.title_text,
            Role::Text => self.text,
            Role::TypeText => self.type_text,
            Role::RowSeparator => self.row_separator,
            Role::Edge => self.edge,
            Role::PkBadge => self.pk_badge,
            Role::FkBadge => self.fk_badge,
            Role::Area => self.area,
            Role::AreaText => self.area_text,
            Role::NoteFill => self.note_fill,
            Role::NoteBorder => self.note_border,
            Role::NoteText => self.note_text,
        }
    }
}

impl Theme {
    pub fn palette(self) -> Palette {
        match self {
            Theme::Light => Palette {
                background: Rgba::rgb(0xff, 0xff, 0xff),
                table_fill: Rgba::rgb(0xff, 0xff, 0xff),
                table_border: Rgba::rgb(0xc4, 0xcc, 0xd8),
                header_fill: Rgba::rgb(0xe4, 0xe9, 0xf0),
                title_text: Rgba::rgb(0x11, 0x18, 0x27),
                text: Rgba::rgb(0x1f, 0x29, 0x37),
                type_text: Rgba::rgb(0x6b, 0x72, 0x80),
                row_separator: Rgba::rgb(0xee, 0xf1, 0xf5),
                edge: Rgba::rgb(0x8a, 0x94, 0xa6),
                pk_badge: Rgba::rgb(0xb4, 0x6a, 0x0a),
                fk_badge: Rgba::rgb(0x25, 0x63, 0xc8),
                area: Rgba::rgb(0x7c, 0x8d, 0xa6),
                area_text: Rgba::rgb(0x37, 0x41, 0x51),
                note_fill: Rgba::rgb(0xfe, 0xf6, 0xc8),
                note_border: Rgba::rgb(0xe3, 0xcf, 0x7a),
                note_text: Rgba::rgb(0x42, 0x37, 0x12),
            },
            Theme::Dark => Palette {
                background: Rgba::rgb(0x12, 0x16, 0x1d),
                table_fill: Rgba::rgb(0x1c, 0x22, 0x2c),
                table_border: Rgba::rgb(0x46, 0x51, 0x61),
                header_fill: Rgba::rgb(0x2c, 0x35, 0x43),
                title_text: Rgba::rgb(0xf1, 0xf4, 0xf8),
                text: Rgba::rgb(0xdc, 0xe2, 0xea),
                type_text: Rgba::rgb(0x95, 0xa0, 0xb0),
                row_separator: Rgba::rgb(0x26, 0x2e, 0x3a),
                edge: Rgba::rgb(0x6e, 0x7b, 0x8e),
                pk_badge: Rgba::rgb(0xf2, 0xb7, 0x48),
                fk_badge: Rgba::rgb(0x6a, 0xa6, 0xf5),
                area: Rgba::rgb(0x8a, 0x9a, 0xb2),
                area_text: Rgba::rgb(0xc8, 0xd0, 0xdc),
                note_fill: Rgba::rgb(0x3a, 0x34, 0x1c),
                note_border: Rgba::rgb(0x6b, 0x5e, 0x2a),
                note_text: Rgba::rgb(0xf3, 0xea, 0xc4),
            },
        }
    }

    /// The theme's canvas background.
    pub fn background(self) -> Rgba {
        self.palette().background
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_four_hex_forms() {
        assert_eq!(Rgba::parse_hex("#fff"), Some(Rgba::WHITE));
        assert_eq!(
            Rgba::parse_hex("#1238"),
            Some(Rgba::new(0x11, 0x22, 0x33, 0x88))
        );
        assert_eq!(
            Rgba::parse_hex("#A0b1C2"),
            Some(Rgba::rgb(0xa0, 0xb1, 0xc2))
        );
        assert_eq!(
            Rgba::parse_hex("#a0b1c2d3"),
            Some(Rgba::new(0xa0, 0xb1, 0xc2, 0xd3))
        );
    }

    #[test]
    fn rejects_what_the_model_rejects() {
        for bad in [
            "",
            "#",
            "fff",
            "#ff",
            "#fffff",
            "#fffffff",
            "#fffffffff",
            "#ggg",
            "#ff f",
            "#+ff",
            "#ééé",
        ] {
            assert_eq!(Rgba::parse_hex(bad), None, "{bad:?}");
            assert!(!sh_model::limits::is_valid_color(bad), "{bad:?}");
        }
    }
}
