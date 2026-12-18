use gpui_kit::{
    App, Font, FontFallbacks, FontFeatures, FontStyle, FontWeight, SharedString, Styled, px,
};
use std::sync::{Arc, LazyLock, OnceLock};

/// IBM Plex Sans for navigation, controls, sidebar and composer text.
pub const UI_FONT: &str = "IBM Plex Sans";
/// Editorial IBM Plex Serif for application identity, conversation prose and headings.
pub const SERIF_FONT: &str = "IBM Plex Serif";
/// IBM Plex Mono for code, tools and technical output.
pub const MONO_FONT: &str = "IBM Plex Mono";

/// Existing root UI size in logical pixels.
pub const UI_FONT_SIZE: f32 = 14.0;
/// Existing root line height in logical pixels.
pub const UI_LINE_HEIGHT: f32 = 22.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypographyRole {
    AppTitle,
    DisplayTitle,
    ConversationBody,
    UserMessage,
    ConversationHeading(u8),
    /// Genuine bold/italic Markdown runs inside conversation prose.
    ConversationEmphasis,
    ThinkingLabel,
    SidebarTitle,
    SessionTitle,
    ActiveSession,
    ToolLabel,
    ToolFileName,
    ToolCommand,
    CodeBlock,
    InlineCode,
    ComposerText,
    ModelSelector,
    SecondaryLabel,
    ControlText,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontFamily {
    Ui,
    Serif,
    Mono,
}

#[derive(Clone, Copy, Debug)]
pub struct TypeSpec {
    pub family: FontFamily,
    pub size: f32,
    pub line_height: f32,
    pub weight: FontWeight,
    pub style: FontStyle,
}

impl TypographyRole {
    pub const fn spec(self) -> TypeSpec {
        const fn serif(
            size: f32,
            line_height: f32,
            weight: FontWeight,
            style: FontStyle,
        ) -> TypeSpec {
            TypeSpec {
                family: FontFamily::Serif,
                size,
                line_height,
                weight,
                style,
            }
        }
        const fn ui(size: f32, line_height: f32, weight: FontWeight) -> TypeSpec {
            TypeSpec {
                family: FontFamily::Ui,
                size,
                line_height,
                weight,
                style: FontStyle::Normal,
            }
        }
        const fn mono(size: f32, line_height: f32, weight: FontWeight) -> TypeSpec {
            TypeSpec {
                family: FontFamily::Mono,
                size,
                line_height,
                weight,
                style: FontStyle::Normal,
            }
        }
        match self {
            Self::AppTitle => serif(20., 26., FontWeight::SEMIBOLD, FontStyle::Normal),
            Self::DisplayTitle => serif(32., 40., FontWeight::SEMIBOLD, FontStyle::Normal),
            Self::ConversationBody => serif(18., 26., FontWeight::NORMAL, FontStyle::Normal),
            Self::UserMessage => serif(17., 25., FontWeight::NORMAL, FontStyle::Normal),
            Self::ConversationHeading(1) => {
                serif(26., 34., FontWeight::SEMIBOLD, FontStyle::Normal)
            }
            Self::ConversationHeading(2) => {
                serif(22., 30., FontWeight::SEMIBOLD, FontStyle::Normal)
            }
            Self::ConversationHeading(3) => {
                serif(19., 26., FontWeight::SEMIBOLD, FontStyle::Normal)
            }
            Self::ConversationHeading(_) => ui(14., 20., FontWeight::SEMIBOLD),
            Self::ConversationEmphasis => serif(18., 26., FontWeight::BOLD, FontStyle::Normal),
            Self::ThinkingLabel => serif(14., 20., FontWeight::NORMAL, FontStyle::Italic),
            Self::SidebarTitle => ui(14., 20., FontWeight::SEMIBOLD),
            Self::SessionTitle => ui(14., 20., FontWeight::NORMAL),
            Self::ActiveSession => ui(14., 20., FontWeight::MEDIUM),
            Self::ToolLabel => ui(13., 19., FontWeight::NORMAL),
            Self::ToolFileName => mono(13., 19., FontWeight::SEMIBOLD),
            Self::ToolCommand => mono(13., 19., FontWeight::NORMAL),
            Self::CodeBlock => mono(14., 21., FontWeight::NORMAL),
            Self::InlineCode => mono(15., 21., FontWeight::NORMAL),
            Self::ComposerText => ui(15., 22., FontWeight::NORMAL),
            Self::ModelSelector => ui(13., 18., FontWeight::MEDIUM),
            Self::SecondaryLabel => ui(12., 18., FontWeight::NORMAL),
            Self::ControlText => ui(14., 20., FontWeight::NORMAL),
        }
    }

    pub const fn font(self) -> FontDescriptor {
        let spec = self.spec();
        FontDescriptor {
            family: spec.family,
            weight: spec.weight,
            style: spec.style,
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::AppTitle => 0,
            Self::DisplayTitle => 1,
            Self::ConversationBody => 2,
            Self::UserMessage => 3,
            Self::ConversationHeading(1) => 4,
            Self::ConversationHeading(2) => 5,
            Self::ConversationHeading(3) => 6,
            Self::ConversationHeading(_) => 7,
            Self::ConversationEmphasis => 8,
            Self::ThinkingLabel => 9,
            Self::SidebarTitle => 10,
            Self::SessionTitle => 11,
            Self::ActiveSession => 12,
            Self::ToolLabel => 13,
            Self::ToolFileName => 14,
            Self::ToolCommand => 15,
            Self::CodeBlock => 16,
            Self::InlineCode => 17,
            Self::ComposerText => 18,
            Self::ModelSelector => 19,
            Self::SecondaryLabel => 20,
            Self::ControlText => 21,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontDescriptor {
    pub family: FontFamily,
    pub weight: FontWeight,
    pub style: FontStyle,
}

impl FontDescriptor {
    fn build(self) -> Font {
        let (family, fallbacks) = family_resources(self.family);
        Font {
            family,
            features: FontFeatures::default(),
            fallbacks: Some(fallbacks),
            weight: self.weight,
            style: self.style,
        }
    }
}

pub const ROLE_COUNT: usize = 22;

static FAMILIES: OnceLock<[SharedString; 3]> = OnceLock::new();

fn families() -> &'static [SharedString; 3] {
    FAMILIES.get_or_init(|| {
        [
            SharedString::from(UI_FONT),
            SharedString::from(SERIF_FONT),
            SharedString::from(MONO_FONT),
        ]
    })
}

fn family_resources(family: FontFamily) -> (SharedString, FontFallbacks) {
    match family {
        FontFamily::Ui => (families()[0].clone(), ui_fallbacks()),
        FontFamily::Serif => (families()[1].clone(), ui_fallbacks()),
        FontFamily::Mono => (families()[2].clone(), mono_fallbacks()),
    }
}

const ALL_ROLES: [TypographyRole; ROLE_COUNT] = [
    TypographyRole::AppTitle,
    TypographyRole::DisplayTitle,
    TypographyRole::ConversationBody,
    TypographyRole::UserMessage,
    TypographyRole::ConversationHeading(1),
    TypographyRole::ConversationHeading(2),
    TypographyRole::ConversationHeading(3),
    TypographyRole::ConversationHeading(4),
    TypographyRole::ConversationEmphasis,
    TypographyRole::ThinkingLabel,
    TypographyRole::SidebarTitle,
    TypographyRole::SessionTitle,
    TypographyRole::ActiveSession,
    TypographyRole::ToolLabel,
    TypographyRole::ToolFileName,
    TypographyRole::ToolCommand,
    TypographyRole::CodeBlock,
    TypographyRole::InlineCode,
    TypographyRole::ComposerText,
    TypographyRole::ModelSelector,
    TypographyRole::SecondaryLabel,
    TypographyRole::ControlText,
];

static ROLE_FONTS: LazyLock<[Font; ROLE_COUNT]> =
    LazyLock::new(|| std::array::from_fn(|index| ALL_ROLES[index].font().build()));

/// Returns a cached font descriptor for an element that shapes text imperatively.
pub fn role_font(role: TypographyRole) -> Font {
    ROLE_FONTS[role.index()].clone()
}

fn build_font(family: &'static str, weight: FontWeight, style: FontStyle, mono: bool) -> Font {
    Font {
        family: SharedString::from(family),
        features: FontFeatures::default(),
        fallbacks: Some(if mono {
            mono_fallbacks()
        } else {
            ui_fallbacks()
        }),
        weight,
        style,
    }
}

pub fn ui_font(weight: FontWeight) -> Font {
    build_font(UI_FONT, weight, FontStyle::Normal, false)
}

/// Registers every bundled font with GPUI's native text system. Called once
/// during application initialization, before any window shapes text.
pub fn register_fonts(app: &App) -> anyhow::Result<()> {
    app.text_system()
        .add_fonts(crate::theme::assets::embedded_fonts())
}

/// Cached Unicode, symbol and emoji fallback chain for UI and serif text.
pub fn ui_fallbacks() -> FontFallbacks {
    static FALLBACKS: OnceLock<FontFallbacks> = OnceLock::new();
    FALLBACKS
        .get_or_init(|| {
            FontFallbacks(Arc::new(vec![
                "Segoe UI".to_owned(),
                "Segoe UI Symbol".to_owned(),
                "Segoe UI Emoji".to_owned(),
                "Noto Sans".to_owned(),
                "Noto Color Emoji".to_owned(),
                "Apple Color Emoji".to_owned(),
            ]))
        })
        .clone()
}

/// Cached Unicode and emoji fallback chain for monospace text.
pub fn mono_fallbacks() -> FontFallbacks {
    static FALLBACKS: OnceLock<FontFallbacks> = OnceLock::new();
    FALLBACKS
        .get_or_init(|| {
            FontFallbacks(Arc::new(vec![
                "Segoe UI Symbol".to_owned(),
                "Segoe UI Emoji".to_owned(),
                "Noto Sans".to_owned(),
                "Noto Color Emoji".to_owned(),
                "Apple Color Emoji".to_owned(),
            ]))
        })
        .clone()
}

/// Thin adapter over GPUI's existing `Styled` refinement system.
pub trait TypographyExt: Styled + Sized {
    /// Applies a semantic typography role without touching colors or layout.
    fn typography(mut self, role: TypographyRole) -> Self {
        let spec = role.spec();
        let (family, fallbacks) = family_resources(spec.family);
        let text = &mut self.style().text;
        text.font_family = Some(family);
        text.font_fallbacks = Some(fallbacks);
        text.font_size = Some(px(spec.size).into());
        text.line_height = Some(px(spec.line_height).into());
        text.font_weight = Some(spec.weight);
        text.font_style = Some(spec.style);
        self
    }

    /// Applies only the font family and fallback chain for mixed-size content.
    fn with_typography_family(mut self, family: FontFamily) -> Self {
        let (family, fallbacks) = family_resources(family);
        let text = &mut self.style().text;
        text.font_family = Some(family);
        text.font_fallbacks = Some(fallbacks);
        self
    }
}

impl<T: Styled> TypographyExt for T {}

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
    fn bundled_fonts_are_valid_and_minimal() {
        let fonts = crate::theme::assets::BUNDLED_FONTS;
        assert_eq!(fonts.len(), 12);
        for (name, bytes) in fonts {
            assert!(bytes.len() > 1024, "{name} is unexpectedly small");
            assert!(is_valid_sfnt(bytes), "{name} does not have an SFNT header");
        }
        assert!(crate::theme::assets::FONT_LICENSE.contains("SIL OPEN FONT LICENSE"));
    }

    #[test]
    fn hierarchy_matches_the_baseline_table() {
        let cases = [
            (
                TypographyRole::AppTitle,
                FontFamily::Serif,
                20.,
                26.,
                FontWeight::SEMIBOLD,
                FontStyle::Normal,
            ),
            (
                TypographyRole::ConversationBody,
                FontFamily::Serif,
                18.,
                26.,
                FontWeight::NORMAL,
                FontStyle::Normal,
            ),
            (
                TypographyRole::UserMessage,
                FontFamily::Serif,
                17.,
                25.,
                FontWeight::NORMAL,
                FontStyle::Normal,
            ),
            (
                TypographyRole::ConversationHeading(1),
                FontFamily::Serif,
                26.,
                34.,
                FontWeight::SEMIBOLD,
                FontStyle::Normal,
            ),
            (
                TypographyRole::ConversationHeading(2),
                FontFamily::Serif,
                22.,
                30.,
                FontWeight::SEMIBOLD,
                FontStyle::Normal,
            ),
            (
                TypographyRole::ConversationHeading(3),
                FontFamily::Serif,
                19.,
                26.,
                FontWeight::SEMIBOLD,
                FontStyle::Normal,
            ),
            (
                TypographyRole::ThinkingLabel,
                FontFamily::Serif,
                14.,
                20.,
                FontWeight::NORMAL,
                FontStyle::Italic,
            ),
            (
                TypographyRole::SidebarTitle,
                FontFamily::Ui,
                14.,
                20.,
                FontWeight::SEMIBOLD,
                FontStyle::Normal,
            ),
            (
                TypographyRole::SessionTitle,
                FontFamily::Ui,
                14.,
                20.,
                FontWeight::NORMAL,
                FontStyle::Normal,
            ),
            (
                TypographyRole::ActiveSession,
                FontFamily::Ui,
                14.,
                20.,
                FontWeight::MEDIUM,
                FontStyle::Normal,
            ),
            (
                TypographyRole::ToolLabel,
                FontFamily::Ui,
                13.,
                19.,
                FontWeight::NORMAL,
                FontStyle::Normal,
            ),
            (
                TypographyRole::ToolFileName,
                FontFamily::Mono,
                13.,
                19.,
                FontWeight::SEMIBOLD,
                FontStyle::Normal,
            ),
            (
                TypographyRole::ToolCommand,
                FontFamily::Mono,
                13.,
                19.,
                FontWeight::NORMAL,
                FontStyle::Normal,
            ),
            (
                TypographyRole::CodeBlock,
                FontFamily::Mono,
                14.,
                21.,
                FontWeight::NORMAL,
                FontStyle::Normal,
            ),
            (
                TypographyRole::ComposerText,
                FontFamily::Ui,
                15.,
                22.,
                FontWeight::NORMAL,
                FontStyle::Normal,
            ),
            (
                TypographyRole::ModelSelector,
                FontFamily::Ui,
                13.,
                18.,
                FontWeight::MEDIUM,
                FontStyle::Normal,
            ),
            (
                TypographyRole::SecondaryLabel,
                FontFamily::Ui,
                12.,
                18.,
                FontWeight::NORMAL,
                FontStyle::Normal,
            ),
        ];
        for (role, family, size, line_height, weight, style) in cases {
            let spec = role.spec();
            let font = role_font(role);
            assert_eq!(spec.family, family);
            assert_eq!(
                (spec.size, spec.line_height),
                (size, line_height),
                "{role:?}"
            );
            assert_eq!((spec.weight, spec.style), (weight, style), "{role:?}");
            let expected = match family {
                FontFamily::Ui => UI_FONT,
                FontFamily::Serif => SERIF_FONT,
                FontFamily::Mono => MONO_FONT,
            };
            assert_eq!(font.family.as_ref(), expected);
            assert_eq!((font.weight, font.style), (weight, style), "{role:?}");
        }
    }

    #[test]
    fn fallback_chains_are_cached_and_non_empty() {
        assert!(!ui_fallbacks().0.is_empty());
        assert!(!mono_fallbacks().0.is_empty());
        assert!(Arc::ptr_eq(&ui_fallbacks().0, &ui_fallbacks().0));
        assert!(Arc::ptr_eq(&mono_fallbacks().0, &mono_fallbacks().0));
        let first = role_font(TypographyRole::ConversationBody);
        let second = role_font(TypographyRole::ConversationBody);
        assert_eq!(first, second);
    }

    #[cfg(windows)]
    fn native_text_system() -> gpui_kit::TextSystem {
        let platform = gpui_platform_windows::text_system().expect("DirectWrite text system");
        let system = gpui_kit::TextSystem::new(platform);
        system
            .add_fonts(crate::theme::assets::embedded_fonts())
            .expect("register bundled fonts");
        system
    }

    #[cfg(windows)]
    #[test]
    fn registered_fonts_resolve_to_genuine_native_faces() {
        use gpui_kit::{GlyphId, TextRun};

        let system = gpui_kit::WindowTextSystem::new(Arc::new(native_text_system()));
        let faces = [
            role_font(TypographyRole::ConversationBody),
            role_font(TypographyRole::AppTitle),
            role_font(TypographyRole::ConversationEmphasis),
            role_font(TypographyRole::ThinkingLabel),
            FontDescriptor {
                family: FontFamily::Serif,
                weight: FontWeight::BOLD,
                style: FontStyle::Italic,
            }
            .build(),
        ];
        let ids = faces
            .iter()
            .map(|font| system.resolve_font(font))
            .collect::<Vec<_>>();
        let unique = ids
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(
            unique.len(),
            5,
            "expected five distinct IBM Plex Serif faces: {ids:?}"
        );

        let ui = [
            role_font(TypographyRole::ControlText),
            role_font(TypographyRole::ActiveSession),
            role_font(TypographyRole::SidebarTitle),
        ]
        .map(|font| system.resolve_font(&font));
        assert_eq!(
            ui.iter()
                .copied()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            3,
            "expected three distinct IBM Plex Sans faces: {ui:?}"
        );
        let mono = [
            role_font(TypographyRole::ToolCommand),
            FontDescriptor {
                family: FontFamily::Mono,
                weight: FontWeight::MEDIUM,
                style: FontStyle::Normal,
            }
            .build(),
            role_font(TypographyRole::ToolFileName),
            FontDescriptor {
                family: FontFamily::Mono,
                weight: FontWeight::BOLD,
                style: FontStyle::Normal,
            }
            .build(),
        ]
        .map(|font| system.resolve_font(&font));
        assert_eq!(
            mono.iter()
                .copied()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            4,
            "expected four distinct IBM Plex Mono faces: {mono:?}"
        );
        let all = ids
            .iter()
            .chain(ui.iter())
            .chain(mono.iter())
            .copied()
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(
            all.len(),
            12,
            "all bundled IBM Plex faces should resolve uniquely"
        );

        let shape = |font: &Font, text: &str| {
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                color: gpui_kit::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            system.shape_line(SharedString::from(text.to_owned()), px(18.), &[run], None)
        };
        let regular = shape(&faces[0], "The quick brown fox");
        let bold = shape(&faces[2], "The quick brown fox");
        assert!(regular.width > px(0.));
        assert_ne!(regular.width, bold.width);

        let mixed = "Unicode café 中文 😀";
        let run = TextRun {
            len: mixed.len(),
            font: faces[0].clone(),
            color: gpui_kit::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = system.shape_line(SharedString::from(mixed.to_owned()), px(18.), &[run], None);
        assert!(line.width > px(0.));
        assert!(
            line.runs
                .iter()
                .flat_map(|run| run.glyphs.iter())
                .all(|glyph| glyph.id != GlyphId(0)),
            "fallback chain left missing glyphs"
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "typography benchmark; run in release with --ignored --nocapture"]
    fn benchmark_text_pipeline() {
        use gpui_kit::{TextRun, WindowTextSystem};
        use std::time::{Duration, Instant};

        fn quantiles(mut samples: Vec<Duration>) -> (f64, f64, f64) {
            samples.sort_unstable();
            let at = |q: f64| {
                let index = ((samples.len() - 1) as f64 * q).round() as usize;
                samples[index].as_secs_f64() * 1_000.0
            };
            (at(0.5), at(0.95), at(0.99))
        }

        let mut registration = Vec::new();
        for _ in 0..20 {
            let platform = gpui_platform_windows::text_system().expect("DirectWrite text system");
            let system = gpui_kit::TextSystem::new(platform);
            let started = Instant::now();
            system
                .add_fonts(crate::theme::assets::embedded_fonts())
                .expect("register bundled fonts");
            registration.push(started.elapsed());
        }
        let (r50, r95, r99) = quantiles(registration);
        println!("BENCH register_ms p50={r50:.3} p95={r95:.3} p99={r99:.3} n=20");

        let system = std::sync::Arc::new(native_text_system());
        let window_system = WindowTextSystem::new(system.clone());
        let font = role_font(TypographyRole::ConversationBody);
        let source = "A native editor keeps long technical conversations comfortable to read while code, tools, and navigation remain compact and precise. ";
        let mut shaped = Vec::new();
        for index in 0..240 {
            let text = format!("[{index}] {source}");
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                color: gpui_kit::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let started = Instant::now();
            let line = window_system.shape_line(SharedString::from(text), px(18.), &[run], None);
            std::hint::black_box(line.width);
            shaped.push(started.elapsed());
        }
        let (s50, s95, s99) = quantiles(shaped);
        println!(
            "BENCH shape_cold_us p50={:.1} p95={:.1} p99={:.1} n=240",
            s50 * 1000.0,
            s95 * 1000.0,
            s99 * 1000.0
        );

        let text: SharedString = format!("{source}{source}").into();
        let run = TextRun {
            len: text.len(),
            font: font.clone(),
            color: gpui_kit::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let stems = (1..=240)
            .map(|index| SharedString::from(format!("[{index}] {source}{source}")))
            .collect::<Vec<_>>();
        let mut layout_cold = Vec::new();
        let mut layout_warm = Vec::new();
        for (index, stem) in stems.iter().enumerate() {
            let text_run = TextRun {
                len: stem.len(),
                ..run.clone()
            };
            let started = Instant::now();
            let wrapped = window_system
                .shape_text(
                    stem.clone(),
                    px(18.),
                    std::slice::from_ref(&text_run),
                    Some(px(720.)),
                    None,
                )
                .expect("wrap text");
            std::hint::black_box(wrapped.len());
            if index >= 8 {
                layout_cold.push(started.elapsed());
            }
            let started = Instant::now();
            let wrapped = window_system
                .shape_text(stem.clone(), px(18.), &[text_run], Some(px(720.)), None)
                .expect("wrap text");
            std::hint::black_box(wrapped.len());
            if index >= 8 {
                layout_warm.push(started.elapsed());
            }
        }
        let _ = text;
        let (l50, l95, l99) = quantiles(layout_cold);
        println!(
            "BENCH layout_wrap_cold_us p50={:.1} p95={:.1} p99={:.1} n=232",
            l50 * 1000.0,
            l95 * 1000.0,
            l99 * 1000.0
        );
        let (w50, w95, w99) = quantiles(layout_warm);
        println!(
            "BENCH layout_wrap_warm_us p50={:.1} p95={:.1} p99={:.1} n=232",
            w50 * 1000.0,
            w95 * 1000.0,
            w99 * 1000.0
        );
    }
}
