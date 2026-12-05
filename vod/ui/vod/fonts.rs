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

fn chinese_name(family: &str) -> Option<&'static str> {
    CHINESE_NAMES.iter().find(|(f, _)| f.eq_ignore_ascii_case(family)).map(|(_, n)| *n)
}

/// How a family shows in the font list: its Chinese name first when it has one.
pub(crate) fn label(family: &str) -> String {
    match chinese_name(family) {
        Some(name) => format!("{name}  {family}"),
        None => family.to_string(),
    }
}

/// The families in the order the list shows them: Chinese faces first (in the list's order above),
/// then the rest as they came.
pub(crate) fn ordered(mut families: Vec<(String, Vec<String>)>) -> Vec<(String, Vec<String>)> {
    let rank = |f: &str| CHINESE_NAMES.iter().position(|(n, _)| n.eq_ignore_ascii_case(f)).unwrap_or(usize::MAX);
    families.sort_by_key(|(f, _)| rank(f));
    families
}
