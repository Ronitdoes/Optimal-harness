use anyhow::Result;
gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Circle,
        CircleCheck,
        CircleMinus,
        CircleX,
        Code,
        FileDiff,
        Hand,
        ListTodo,
        ShieldAlert,
        TextWrap
    ]
);

pub(crate) struct DesktopAssets;

impl gpui_kit::AssetSource for DesktopAssets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<gpui_kit::SharedString>> {
        let mut items = gpui_kit::assets::Assets.list(path)?;
        items.extend(ExtraIcons.list(path)?);
        Ok(items)
    }
}
