use gpui_kit::{App, Font, FontFallbacks, FontFeatures, FontStyle, FontWeight, Styled};
use std::{
    borrow::Cow,
    sync::{Arc, OnceLock},
};

/// Primary UI font family (chat messages, inputs, sidebar, buttons, settings, tool labels).
pub const UI_FONT: &str = "iA Writer Quattro S";
/// Display and editorial heading font family (welcome screen, H1/H2 headings, prominent titles).
pub const HEADING_FONT: &str = "IBM Plex Serif";
/// Monospace font family (code blocks, inline code, terminal, diffs, file paths, tool output).
pub const MONO_FONT: &str = "Lilex";

// Font sizes (px)
pub const DISPLAY_SIZE: f32 = 32.0;
pub const H1_SIZE: f32 = 22.0;
pub const H2_SIZE: f32 = 18.0;
pub const H3_SIZE: f32 = 15.0;
pub const H4_SIZE: f32 = 14.0;
pub const PROSE_SIZE: f32 = 15.0;
pub const UI_SIZE: f32 = 13.5;
pub const BODY_SM_SIZE: f32 = 13.0;
pub const CODE_SIZE: f32 = 13.0;
pub const CODE_SM_SIZE: f32 = 12.5;
pub const DIFF_SIZE: f32 = 12.0;
#[allow(dead_code)]
pub const CAPTION_SIZE: f32 = 12.0;
#[allow(dead_code)]
pub const LABEL_XS_SIZE: f32 = 11.5;
#[allow(dead_code)]
pub const MICRO_SIZE: f32 = 11.0;

// Line heights (px)
pub const DISPLAY_LINE_HEIGHT: f32 = 40.0;
pub const PROSE_LINE_HEIGHT: f32 = 24.0;
pub const UI_LINE_HEIGHT: f32 = 20.0;
pub const INPUT_LINE_HEIGHT: f32 = 20.0;
pub const CODE_LINE_HEIGHT: f32 = 22.0;
pub const CODE_SM_LINE_HEIGHT: f32 = 19.0;
pub const COMPACT_LINE_HEIGHT: f32 = 18.0;
pub const DIFF_LINE_HEIGHT: f32 = 18.0;
#[allow(dead_code)]
pub const BADGE_LINE_HEIGHT: f32 = 14.0;

// Tracking / letter-spacing tokens (em) for design-system consistency.
// Note: GPUI TextStyle (rev fec8316) does not expose a letter_spacing property yet.
#[allow(dead_code)]
pub const TRACKING_TIGHT: f32 = -0.02;
#[allow(dead_code)]
pub const TRACKING_NORMAL: f32 = 0.0;
#[allow(dead_code)]
pub const TRACKING_WIDE: f32 = 0.02;

const BUNDLED_FONTS: &[&[u8]] = &[
    // iA Writer Quattro S (OFL-1.1)
    include_bytes!("../../assets/fonts/iAWriterQuattroS-Regular.ttf"),
    include_bytes!("../../assets/fonts/iAWriterQuattroS-Italic.ttf"),
    include_bytes!("../../assets/fonts/iAWriterQuattroS-Bold.ttf"),
    include_bytes!("../../assets/fonts/iAWriterQuattroS-BoldItalic.ttf"),
    // IBM Plex Serif (OFL-1.1)
    include_bytes!("../../assets/fonts/IBMPlexSerif-Regular.ttf"),
    include_bytes!("../../assets/fonts/IBMPlexSerif-Italic.ttf"),
    include_bytes!("../../assets/fonts/IBMPlexSerif-Medium.ttf"),
    include_bytes!("../../assets/fonts/IBMPlexSerif-SemiBold.ttf"),
    include_bytes!("../../assets/fonts/IBMPlexSerif-Bold.ttf"),
    include_bytes!("../../assets/fonts/IBMPlexSerif-BoldItalic.ttf"),
    // Lilex (OFL-1.1)
    include_bytes!("../../assets/fonts/Lilex-Regular.ttf"),
    include_bytes!("../../assets/fonts/Lilex-Italic.ttf"),
    include_bytes!("../../assets/fonts/Lilex-Medium.ttf"),
    include_bytes!("../../assets/fonts/Lilex-SemiBold.ttf"),
    include_bytes!("../../assets/fonts/Lilex-Bold.ttf"),
    include_bytes!("../../assets/fonts/Lilex-BoldItalic.ttf"),
];

/// Registers all bundled TTF fonts with GPUI's native text system once at startup.
pub fn register_fonts(app: &App) {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| {
        let fonts = BUNDLED_FONTS
            .iter()
            .copied()
            .map(Cow::Borrowed)
            .collect::<Vec<_>>();
        if let Err(error) = app.text_system().add_fonts(fonts) {
            eprintln!("Failed to register bundled typography fonts: {error:#}");
        }
    });
}

/// Returns the cached Unicode and emoji fallback chain for UI and heading text.
pub fn ui_fallbacks() -> FontFallbacks {
    static FALLBACKS: OnceLock<FontFallbacks> = OnceLock::new();
    FALLBACKS
        .get_or_init(|| {
            FontFallbacks(Arc::new(vec![
                "Segoe UI".to_owned(),
                "Segoe UI Symbol".to_owned(),
                "Segoe UI Emoji".to_owned(),
                "SF Pro Text".to_owned(),
                "Apple Color Emoji".to_owned(),
                "Noto Sans".to_owned(),
                "Noto Color Emoji".to_owned(),
            ]))
        })
        .clone()
}

/// Returns the cached Unicode, symbol, and emoji fallback chain for monospace text.
pub fn mono_fallbacks() -> FontFallbacks {
    static FALLBACKS: OnceLock<FontFallbacks> = OnceLock::new();
    FALLBACKS
        .get_or_init(|| {
            FontFallbacks(Arc::new(vec![
                "Consolas".to_owned(),
                "Menlo".to_owned(),
                "DejaVu Sans Mono".to_owned(),
                "Segoe UI Symbol".to_owned(),
                "Segoe UI Emoji".to_owned(),
                "Apple Color Emoji".to_owned(),
                "Noto Color Emoji".to_owned(),
            ]))
        })
        .clone()
}

fn build_font(family: &'static str, weight: FontWeight, fallbacks: FontFallbacks) -> Font {
    Font {
        family: family.into(),
        features: FontFeatures::default(),
        fallbacks: Some(fallbacks),
        weight,
        style: FontStyle::Normal,
    }
}

/// Constructs a GPUI `Font` using the primary UI font family and fallback chain.
#[allow(dead_code)]
pub fn ui_font(weight: FontWeight) -> Font {
    build_font(UI_FONT, weight, ui_fallbacks())
}

/// Constructs a GPUI `Font` using the heading serif font family and fallback chain.
#[allow(dead_code)]
pub fn heading_font(weight: FontWeight) -> Font {
    build_font(HEADING_FONT, weight, ui_fallbacks())
}

/// Constructs a GPUI `Font` using the monospace font family and fallback chain.
pub fn mono_font(weight: FontWeight) -> Font {
    build_font(MONO_FONT, weight, mono_fallbacks())
}

/// Extension trait for attaching `FontFallbacks` to `gpui_kit::Styled` elements.
pub trait FontFallbackExt: Styled + Sized {
    fn with_font_fallbacks(mut self, fallbacks: FontFallbacks) -> Self {
        self.style().text.font_fallbacks = Some(fallbacks);
        self
    }
}

impl<T: Styled> FontFallbackExt for T {}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_valid_sfnt(bytes: &[u8]) -> bool {
        matches!(
            bytes.get(..4),
            Some([0x00, 0x01, 0x00, 0x00]) | Some(b"OTTO") | Some(b"true") | Some(b"ttcf")
        )
    }

    #[test]
    fn bundled_fonts_are_valid_ttf_binaries() {
        assert_eq!(BUNDLED_FONTS.len(), 16);
        for (index, bytes) in BUNDLED_FONTS.iter().enumerate() {
            assert!(
                bytes.len() > 1024,
                "bundled font at index {index} is unexpectedly small"
            );
            assert!(
                is_valid_sfnt(bytes),
                "bundled font at index {index} does not have a valid SFNT/TTF header"
            );
        }
    }

    #[test]
    fn fallback_chains_are_non_empty() {
        assert!(!ui_fallbacks().0.is_empty());
        assert!(!mono_fallbacks().0.is_empty());
    }
}
