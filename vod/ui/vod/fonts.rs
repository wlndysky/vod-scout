//! Font names for the subtitle font list: the common Chinese faces carry their Chinese names and come
//! first, so 微软雅黑 is not hidden as "Microsoft YaHei" among a hundred Latin names.

/// Chinese names of common installed faces (Windows, macOS, free CJK families).
const CHINESE_NAMES: &[(&str, &str)] = &[
    ("Microsoft YaHei", "微软雅黑"),
    ("Microsoft YaHei UI", "微软雅黑 UI"),
    ("DengXian", "等线"),
    ("SimHei", "黑体"),
    ("SimSun", "宋体"),
    ("NSimSun", "新宋体"),
    ("KaiTi", "楷体"),
    ("FangSong", "仿宋"),
    ("YouYuan", "幼圆"),
    ("LiSu", "隶书"),
    ("STHeiti", "华文黑体"),
    ("STXihei", "华文细黑"),
    ("STKaiti", "华文楷体"),
    ("STSong", "华文宋体"),
    ("STZhongsong", "华文中宋"),
    ("STFangsong", "华文仿宋"),
    ("STXingkai", "华文行楷"),
    ("STLiti", "华文隶书"),
    ("STXinwei", "华文新魏"),
    ("STCaiyun", "华文彩云"),
    ("STHupo", "华文琥珀"),
    ("FZShuTi", "方正舒体"),
    ("FZYaoTi", "方正姚体"),
    ("Microsoft JhengHei", "微軟正黑體"),
    ("Microsoft JhengHei UI", "微軟正黑體 UI"),
    ("PingFang SC", "苹方"),
    ("Noto Sans SC", "思源黑体（Noto）"),
    ("Noto Serif SC", "思源宋体（Noto）"),
    ("Noto Sans CJK SC", "思源黑体（Noto）"),
    ("Source Han Sans SC", "思源黑体"),
    ("Source Han Sans CN", "思源黑体"),
    ("Source Han Serif SC", "思源宋体"),
    ("Source Han Serif CN", "思源宋体"),
    ("HarmonyOS Sans SC", "鸿蒙黑体"),
    ("Alibaba PuHuiTi", "阿里巴巴普惠体"),
    ("Alibaba PuHuiTi 3.0", "阿里巴巴普惠体 3.0"),
    ("MiSans", "MiSans 小米"),
    ("LXGW WenKai", "霞鹜文楷"),
    ("Smiley Sans", "得意黑"),
];

fn aliases(families: &[String]) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
    CHINESE_NAMES.iter().copied().filter(|(family, _)| families.iter().any(|name| name.eq_ignore_ascii_case(family)))
}

/// Pin installed Chinese faces above the regular catalogue, with searchable names in both scripts.
pub(crate) fn pick_caption_font(ui: &mut egui::Ui, font: &str) -> Option<String> {
    use craft::font_catalog::Catalog;
    use craft::font_manager::picker::{FontPicker, HostFontGroup, HostFontRow};
    use craft::ui::contract::{Bind, Props as _, Show as _};

    let catalog = Catalog::global();
    let rows = craft::ui::runtime::derived::derived(ui.ctx(), ui.make_persistent_id("vod-caption-font-aliases"), &catalog.generation(), || {
        aliases(&catalog.families()).map(|(family, chinese)| HostFontRow::face(family, format!("{chinese}  {family}"), None)).collect::<Vec<_>>()
    });
    let groups = [HostFontGroup::new(None, &rows)];
    let result = FontPicker::new(tl!("Caption font"), Bind::given(font.to_owned()), catalog)
        .compact(true)
        .shown_as(filmcraft_text::fonts::DEFAULT_FAMILY)
        .host(&groups)
        .automation_key("text.captions.style.font")
        .show(ui);
    result.host_picked.or(result.picked)
}
