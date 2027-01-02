use anyhow::Result;
use std::borrow::Cow;

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Activity,
        ArrowLeftRight,
        ArrowRight,
        Brain,
        CalendarClock,
        Circle,
        CircleCheck,
        CircleMinus,
        CircleX,
        ClipboardList,
        Code,
        Download,
        FileDiff,
        Globe,
        Hand,
        Info,
        Layers,
        LayoutList,
        ListTodo,
        MessageSquare,
        MousePointer2,
        Pencil,
        Play,
        ShieldAlert,
        SlidersHorizontal,
        Sparkles,
        Target,
        TextWrap,
        Trash,
        Workflow,
        Wrench
    ]
);

pub(crate) const BUNDLED_FONTS: &[(&str, &[u8])] = &[
    (
        "fonts/IBMPlexSans-Regular.ttf",
        include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf"),
    ),
    (
        "fonts/IBMPlexSans-Medium.ttf",
        include_bytes!("../../assets/fonts/IBMPlexSans-Medium.ttf"),
    ),
    (
        "fonts/IBMPlexSans-SemiBold.ttf",
        include_bytes!("../../assets/fonts/IBMPlexSans-SemiBold.ttf"),
    ),
    (
        "fonts/IBMPlexMono-Regular.ttf",
        include_bytes!("../../assets/fonts/IBMPlexMono-Regular.ttf"),
    ),
    (
        "fonts/IBMPlexMono-Medium.ttf",
        include_bytes!("../../assets/fonts/IBMPlexMono-Medium.ttf"),
    ),
    (
        "fonts/IBMPlexMono-SemiBold.ttf",
        include_bytes!("../../assets/fonts/IBMPlexMono-SemiBold.ttf"),
    ),
    (
        "fonts/IBMPlexMono-Bold.ttf",
        include_bytes!("../../assets/fonts/IBMPlexMono-Bold.ttf"),
    ),
    (
        "fonts/IBMPlexSerif-Regular.ttf",
        include_bytes!("../../assets/fonts/IBMPlexSerif-Regular.ttf"),
    ),
    (
        "fonts/IBMPlexSerif-SemiBold.ttf",
        include_bytes!("../../assets/fonts/IBMPlexSerif-SemiBold.ttf"),
    ),
    (
        "fonts/IBMPlexSerif-Bold.ttf",
        include_bytes!("../../assets/fonts/IBMPlexSerif-Bold.ttf"),
    ),
    (
        "fonts/IBMPlexSerif-Italic.ttf",
        include_bytes!("../../assets/fonts/IBMPlexSerif-Italic.ttf"),
    ),
    (
        "fonts/IBMPlexSerif-BoldItalic.ttf",
        include_bytes!("../../assets/fonts/IBMPlexSerif-BoldItalic.ttf"),
    ),
];

pub(crate) const FONT_LICENSE: &str = include_str!("../../assets/fonts/OFL-IBM-Plex.txt");

pub(crate) fn embedded_fonts() -> Vec<Cow<'static, [u8]>> {
    BUNDLED_FONTS
        .iter()
        .map(|(_, bytes)| Cow::Borrowed(*bytes))
        .collect()
}

pub(crate) struct DesktopAssets;

impl gpui_kit::AssetSource for DesktopAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = BUNDLED_FONTS.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        if path == "licenses/OFL-IBM-Plex.txt" {
            return Ok(Some(Cow::Borrowed(FONT_LICENSE.as_bytes())));
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<gpui_kit::SharedString>> {
        let mut items = gpui_kit::assets::Assets.list(path)?;
        items.extend(ExtraIcons.list(path)?);
        if "fonts/".starts_with(path) || path.starts_with("fonts") {
            items.extend(
                BUNDLED_FONTS
                    .iter()
                    .map(|(name, _)| gpui_kit::SharedString::from(*name)),
            );
        }
        if path.is_empty() || path == "licenses" || path == "licenses/" {
            items.push("licenses/OFL-IBM-Plex.txt".into());
        }
        Ok(items)
    }
}
