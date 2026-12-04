//! 色板、字体与字号阶梯（Kimi 工作台默认：极简中性灰三层表面 + 电光蓝，支持多套切换）。

use gpui_kit::{
    App, BoxShadow, DefiniteLength, FontFallbacks, FontFeatures, FontWeight, Hsla, Pixels, Rems,
    Rgba, SharedString, hsla, px, relative, rems,
};
use std::sync::OnceLock;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

// ---------- 色板 ----------
// `Color` 是语义 token（不是色值）：界面里照旧写 `rgb(INK)`，取值查当前色板 + 当前明暗
// （这里的 `rgb` 遮住了 gpui 的同名函数，各文件要 `use crate::theme::rgb;`）。
// 新颜色：在 `Color` 和 `Palette` 各加一项，`WARM` 给值；别的色板不写就继承 `WARM`
// （状态色、diff 就是这么继承的），要写就浅色 / 深色都给，并让 `palette_contrast` 测试通过。

/// 一个语义颜色的浅色 / 深色取值（`0xRRGGBB`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shade {
    pub light: u32,
    pub dark: u32,
}

const fn s(light: u32, dark: u32) -> Shade {
    Shade { light, dark }
}

/// 语义颜色 token。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Color {
    Paper,
    Sidebar,
    Sand,
    SandActive,
    UserBubble,
    Card,
    Coral,
    CoralDeep,
    CoralDeepHover,
    OnAccent,
    AccentSoft,
    SendBg,
    SendBgHover,
    SendFg,
    Ink,
    InkSoft,
    InkFaint,
    Line,
    ComposerLine,
    LineStrong,
    CodeBg,
    Hover,
    HoverStrong,
    Selection,
    Heat1,
    Heat2,
    Heat3,
    Heat4,
    /// 上下文悬停卡的五类点阵：系统提示词 / 工具 / 文件 / 对话 / 记忆
    CtxSystem,
    CtxTools,
    CtxFiles,
    CtxConversation,
    CtxMemory,
    Green,
    Red,
    Danger,
    White,
    DiffAddBg,
    DiffAddFg,
    DiffDelBg,
    DiffDelFg,
    /// 内置浏览器 Agent 控制中边缘蓝光
    BrowserGlow,
    /// 内置浏览器接管 / 状态气泡强调底色（白字 ≥ 4.5:1）
    BrowserGlowDeep,
}

/// 一套配色：每个 token 的浅色 / 深色取值。
#[derive(Clone, Copy)]
pub struct Palette {
    pub paper: Shade,
    pub sidebar: Shade,
    pub sand: Shade,
    pub sand_active: Shade,
    pub user_bubble: Shade,
    pub card: Shade,
    pub coral: Shade,
    pub coral_deep: Shade,
    pub coral_deep_hover: Shade,
    pub on_accent: Shade,
    pub accent_soft: Shade,
    pub send_bg: Shade,
    pub send_bg_hover: Shade,
    pub send_fg: Shade,
    pub ink: Shade,
    pub ink_soft: Shade,
    pub ink_faint: Shade,
    pub line: Shade,
    pub composer_line: Shade,
    pub line_strong: Shade,
    pub code_bg: Shade,
    pub hover: Shade,
    pub hover_strong: Shade,
    pub selection: Shade,
    pub heat1: Shade,
    pub heat2: Shade,
    pub heat3: Shade,
    pub heat4: Shade,
    pub ctx_system: Shade,
    pub ctx_tools: Shade,
    pub ctx_files: Shade,
    pub ctx_conversation: Shade,
    pub ctx_memory: Shade,
    pub green: Shade,
    pub red: Shade,
    pub danger: Shade,
    pub white: Shade,
    pub diff_add_bg: Shade,
    pub diff_add_fg: Shade,
    pub diff_del_bg: Shade,
    pub diff_del_fg: Shade,
    pub browser_glow: Shade,
    pub browser_glow_deep: Shade,
}

impl Palette {
    /// 穷尽 match：`Color` 加了项而这里没接上会编译不过。
    pub const fn shade(&self, color: Color) -> Shade {
        match color {
            Color::Paper => self.paper,
            Color::Sidebar => self.sidebar,
            Color::Sand => self.sand,
            Color::SandActive => self.sand_active,
            Color::UserBubble => self.user_bubble,
            Color::Card => self.card,
            Color::Coral => self.coral,
            Color::CoralDeep => self.coral_deep,
            Color::CoralDeepHover => self.coral_deep_hover,
            Color::OnAccent => self.on_accent,
            Color::AccentSoft => self.accent_soft,
            Color::SendBg => self.send_bg,
            Color::SendBgHover => self.send_bg_hover,
            Color::SendFg => self.send_fg,
            Color::Ink => self.ink,
            Color::InkSoft => self.ink_soft,
            Color::InkFaint => self.ink_faint,
            Color::Line => self.line,
            Color::ComposerLine => self.composer_line,
            Color::LineStrong => self.line_strong,
            Color::CodeBg => self.code_bg,
            Color::Hover => self.hover,
            Color::HoverStrong => self.hover_strong,
            Color::Selection => self.selection,
            Color::Heat1 => self.heat1,
            Color::Heat2 => self.heat2,
            Color::Heat3 => self.heat3,
            Color::Heat4 => self.heat4,
            Color::CtxSystem => self.ctx_system,
            Color::CtxTools => self.ctx_tools,
            Color::CtxFiles => self.ctx_files,
            Color::CtxConversation => self.ctx_conversation,
            Color::CtxMemory => self.ctx_memory,
            Color::Green => self.green,
            Color::Red => self.red,
            Color::Danger => self.danger,
            Color::White => self.white,
            Color::DiffAddBg => self.diff_add_bg,
            Color::DiffAddFg => self.diff_add_fg,
            Color::DiffDelBg => self.diff_del_bg,
            Color::DiffDelFg => self.diff_del_fg,
            Color::BrowserGlow => self.browser_glow,
            Color::BrowserGlowDeep => self.browser_glow_deep,
        }
    }
}

/// Kimi 工作台（默认：无冷暖偏色的极简中性灰三层表面 + 电光蓝 + 实黑发送键）
const KIMI: Palette = Palette {
    paper: s(0xFFFFFF, 0x121212),
    sidebar: s(0xF9FBFC, 0x0D0D0D),
    sand: s(0xF5F5F5, 0x1F1F1F),
    sand_active: s(0xECECEC, 0x2B2B2B),
    user_bubble: s(0xF5F5F5, 0x292929),
    card: s(0xFFFFFF, 0x1F1F1F),
    coral: s(0x1783FF, 0x1A88FF),
    coral_deep: s(0x0F6FE0, 0x126EE0),
    coral_deep_hover: s(0x0B60C7, 0x0D62CC),
    on_accent: s(0xFFFFFF, 0xFFFFFF),
    accent_soft: s(0xE8F3FF, 0x152538),
    send_bg: s(0x1A1A1A, 0xEDEDED),
    send_bg_hover: s(0x2E2E2E, 0xFFFFFF),
    send_fg: s(0xFFFFFF, 0x121212),
    ink: s(0x1A1A1A, 0xD8D8D8),
    ink_soft: s(0x666666, 0x9E9E9E),
    ink_faint: s(0x8C8C8C, 0x737373),
    line: s(0xEAEAEA, 0x262626),
    composer_line: s(0xDEDEDE, 0x2F2F2F),
    line_strong: s(0xBFBFBF, 0x3D3D3D),
    code_bg: s(0xF5F5F5, 0x1F1F1F),
    hover: s(0xF7F7F7, 0x242424),
    hover_strong: s(0xE2E2E2, 0x363636),
    selection: s(0xE8F3FF, 0x1A385C),
    heat1: s(0xE8F3FF, 0x13263D),
    heat2: s(0xB8DAFF, 0x183D66),
    heat3: s(0x6BB0FF, 0x1A5FB4),
    heat4: s(0x1783FF, 0x3B9AFF),
    ctx_system: s(0xD06B8A, 0xE08CA6),
    ctx_tools: s(0x6C5CE7, 0x9585FF),
    ctx_files: s(0x2E9E5B, 0x4FC97F),
    ctx_conversation: s(0x1783FF, 0x3B9AFF),
    ctx_memory: s(0xC98A1B, 0xE0AA4A),
    green: s(0x0E7A38, 0x3FB950),
    red: s(0xC0392B, 0xF85149),
    danger: s(0xC0392B, 0xDA3633),
    white: s(0xFFFFFF, 0xFFFFFF),
    diff_add_bg: s(0xE7F6EE, 0x172A1E),
    diff_add_fg: s(0x0E7A38, 0x3FB950),
    diff_del_bg: s(0xFBEAEA, 0x2F191A),
    diff_del_fg: s(0xC0392B, 0xF85149),
    browser_glow: s(0x1783FF, 0x3B9BFF),
    browser_glow_deep: s(0x0F6FE0, 0x1069D4),
};

/// 暖纸（Claude 品牌：暖纸底 + 赤陶橙）
const WARM: Palette = Palette {
    paper: s(0xFAF9F5, 0x262624),
    sidebar: s(0xF0EEE6, 0x1F1E1D),
    sand: s(0xF0EEE6, 0x1F1E1D),
    sand_active: s(0xE8E3D6, 0x33322F),
    user_bubble: s(0xF0EEE6, 0x1F1E1D),
    card: s(0xFFFFFF, 0x30302E),
    coral: s(0xD97757, 0xD97757),
    coral_deep: s(0xBF502B, 0xBF502B),
    coral_deep_hover: s(0xAF4928, 0xAF4928),
    on_accent: s(0xFFFFFF, 0xFFFFFF),
    accent_soft: s(0xF9EBE5, 0x3A2822),
    send_bg: s(0xBF502B, 0xBF502B),
    send_bg_hover: s(0xAF4928, 0xAF4928),
    send_fg: s(0xFFFFFF, 0xFFFFFF),
    ink: s(0x1F1E1D, 0xF5F4EE),
    ink_soft: s(0x6E6B65, 0xBDB9AE),
    ink_faint: s(0xB5B0A4, 0x6E6C66),
    line: s(0xE5E1D5, 0x3D3C38),
    composer_line: s(0xE5E1D5, 0x3D3C38),
    line_strong: s(0xD3CEC1, 0x55534E),
    code_bg: s(0xEDE9DF, 0x1A1918),
    hover: s(0xF0EEE6, 0x3A3936),
    hover_strong: s(0xDCD6C6, 0x45443F),
    selection: s(0xF3D9CD, 0x5C3B2E),
    heat1: s(0xF3D9CD, 0x4A3329),
    heat2: s(0xEBB39C, 0x7A4632),
    heat3: s(0xD97757, 0xB85F42),
    heat4: s(0xAE5236, 0xE3866A),
    ctx_system: s(0xB0526F, 0xE08CA6),
    ctx_tools: s(0x7A5AA6, 0xB49BDA),
    ctx_files: s(0x6B8F52, 0xA8C98C),
    ctx_conversation: s(0xC4693F, 0xE0895F),
    ctx_memory: s(0xB58927, 0xE0B45C),
    green: s(0x7A9A65, 0x94B07E),
    red: s(0xC0504D, 0xE5726C),
    danger: s(0xC0504D, 0xB8433F),
    white: s(0xFFFFFF, 0xFFFFFF),
    diff_add_bg: s(0xE4F3DE, 0x243222),
    diff_add_fg: s(0x3C6B2E, 0x9FCC8C),
    diff_del_bg: s(0xFBE3DF, 0x3A2422),
    diff_del_fg: s(0xA4443A, 0xF19B90),
    browser_glow: s(0x1783FF, 0x3B9BFF),
    browser_glow_deep: s(0x0F6FE0, 0x1069D4),
};

/// 墨纸（Flexoki：底更黄、墨更黑，青绿强调）
const FLEXOKI: Palette = Palette {
    paper: s(0xFFFCF0, 0x1C1B1A),
    sidebar: s(0xF2F0E5, 0x100F0F),
    sand: s(0xF2F0E5, 0x100F0F),
    sand_active: s(0xE6E4D9, 0x343331),
    user_bubble: s(0xF2F0E5, 0x100F0F),
    card: s(0xFFFFFF, 0x282726),
    coral: s(0x24837B, 0x3AA99F),
    coral_deep: s(0x24837B, 0x3AA99F),
    coral_deep_hover: s(0x1C6C66, 0x5ABDAC),
    on_accent: s(0xFFFFFF, 0x100F0F),
    accent_soft: s(0xD8F3EC, 0x153431),
    send_bg: s(0x24837B, 0x3AA99F),
    send_bg_hover: s(0x1C6C66, 0x5ABDAC),
    send_fg: s(0xFFFFFF, 0x100F0F),
    ink: s(0x100F0F, 0xCECDC3),
    ink_soft: s(0x64635E, 0xA8A69E),
    ink_faint: s(0xB7B5AC, 0x575653),
    line: s(0xE6E4D9, 0x343331),
    composer_line: s(0xE6E4D9, 0x343331),
    line_strong: s(0xCECDC3, 0x4D4B48),
    code_bg: s(0xF2F0E5, 0x100F0F),
    hover: s(0xF2F0E5, 0x343331),
    hover_strong: s(0xDAD8CE, 0x403E3C),
    selection: s(0xBFE8D9, 0x164743),
    heat1: s(0xBFE8D9, 0x143F3C),
    heat2: s(0x87D3C3, 0x1C6C66),
    heat3: s(0x3AA99F, 0x24837B),
    heat4: s(0x1C6C66, 0x5ABDAC),
    ..WARM
};

/// 玫瑰松（Rosé Pine Dawn / Moon：低饱和的玫瑰和紫灰）
const ROSE_PINE: Palette = Palette {
    paper: s(0xFAF4ED, 0x232136),
    sidebar: s(0xF2E9E1, 0x1F1D2E),
    sand: s(0xF2E9E1, 0x1F1D2E),
    sand_active: s(0xE9DFD6, 0x393552),
    user_bubble: s(0xF2E9E1, 0x1F1D2E),
    card: s(0xFFFAF3, 0x2A273F),
    coral: s(0xCF7672, 0xEA9A97),
    coral_deep: s(0x286983, 0xC4A7E7),
    coral_deep_hover: s(0x1F5468, 0xD3BDF0),
    on_accent: s(0xFFFFFF, 0x232136),
    accent_soft: s(0xF2D9D4, 0x393552),
    send_bg: s(0x286983, 0xEA9A97),
    send_bg_hover: s(0x286983, 0xC4A7E7),
    send_fg: s(0xFFFFFF, 0x232136),
    ink: s(0x575279, 0xE0DEF4),
    ink_soft: s(0x625E7E, 0xA8A4C0),
    ink_faint: s(0x9893A5, 0x6E6A86),
    line: s(0xDFDAD9, 0x44415A),
    composer_line: s(0xDFDAD9, 0x44415A),
    line_strong: s(0xCECACD, 0x56526E),
    code_bg: s(0xF2E9E1, 0x1F1D2E),
    hover: s(0xF4EDE8, 0x393552),
    hover_strong: s(0xDFDAD9, 0x44415A),
    selection: s(0xF2D9D4, 0x44415A),
    heat1: s(0xF2D9D4, 0x4A3A4F),
    heat2: s(0xE8B3AE, 0x7A5566),
    heat3: s(0xD7827E, 0xB97A80),
    heat4: s(0xB4637A, 0xEA9A97),
    ..WARM
};

/// 常青（Everforest：米黄底配灰绿，护眼）
const EVERFOREST: Palette = Palette {
    paper: s(0xFDF6E3, 0x2D353B),
    sidebar: s(0xEFEBD4, 0x232A2E),
    sand: s(0xEFEBD4, 0x232A2E),
    sand_active: s(0xE6E2CC, 0x3D484D),
    user_bubble: s(0xEFEBD4, 0x232A2E),
    card: s(0xFFFBEF, 0x343F44),
    coral: s(0x839700, 0xA7C080),
    coral_deep: s(0x5F7A00, 0xA7C080),
    coral_deep_hover: s(0x506800, 0xB8CE94),
    on_accent: s(0xFFFFFF, 0x2D353B),
    accent_soft: s(0xEAEDC8, 0x3B473E),
    send_bg: s(0x5F7A00, 0xA7C080),
    send_bg_hover: s(0x5F7A00, 0xB8CE94),
    send_fg: s(0xFFFFFF, 0x2D353B),
    ink: s(0x4F5B62, 0xD3C6AA),
    ink_soft: s(0x56645B, 0xB0BBB2),
    ink_faint: s(0xA6B0A0, 0x7A8478),
    line: s(0xE0DCC7, 0x475258),
    composer_line: s(0xE0DCC7, 0x475258),
    line_strong: s(0xBDC3AF, 0x56635F),
    code_bg: s(0xF4F0D9, 0x232A2E),
    hover: s(0xF4F0D9, 0x3D484D),
    hover_strong: s(0xE0DCC7, 0x475258),
    selection: s(0xEAEDC8, 0x425047),
    heat1: s(0xDCE3AE, 0x425047),
    heat2: s(0xB9C766, 0x5E7356),
    heat3: s(0x8DA101, 0x83996A),
    heat4: s(0x5F7A00, 0xA7C080),
    ..WARM
};

/// 北境（Nord：雪白 + 冰蓝，唯一冷色系）
const NORD: Palette = Palette {
    paper: s(0xECEFF4, 0x2E3440),
    sidebar: s(0xE5E9F0, 0x272C36),
    sand: s(0xE5E9F0, 0x272C36),
    sand_active: s(0xD8DEE9, 0x3B4252),
    user_bubble: s(0xE5E9F0, 0x272C36),
    card: s(0xF8F9FB, 0x3B4252),
    coral: s(0x5E81AC, 0x88C0D0),
    coral_deep: s(0x4C6A92, 0x88C0D0),
    coral_deep_hover: s(0x3F5A7D, 0x9DCBD8),
    on_accent: s(0xFFFFFF, 0x2E3440),
    accent_soft: s(0xCFDCEC, 0x384457),
    send_bg: s(0x4C6A92, 0x88C0D0),
    send_bg_hover: s(0x4C6A92, 0x9DCBD8),
    send_fg: s(0xFFFFFF, 0x2E3440),
    ink: s(0x2E3440, 0xECEFF4),
    ink_soft: s(0x4C566A, 0xB4BCCB),
    ink_faint: s(0x9AA3B5, 0x616E88),
    line: s(0xD8DEE9, 0x434C5E),
    composer_line: s(0xD8DEE9, 0x434C5E),
    line_strong: s(0xC2CAD8, 0x4C566A),
    code_bg: s(0xE5E9F0, 0x272C36),
    hover: s(0xE5E9F0, 0x434C5E),
    hover_strong: s(0xCBD3E0, 0x4C566A),
    selection: s(0xCFDCEC, 0x434C5E),
    heat1: s(0xC9D8E8, 0x3E5566),
    heat2: s(0x9DB8D4, 0x4F7A8C),
    heat3: s(0x5E81AC, 0x6FA3B4),
    heat4: s(0x3F5A7D, 0x88C0D0),
    ..WARM
};

/// 拿铁 / 摩卡（Catppuccin Latte / Mocha：粉彩紫，最活泼）
const CATPPUCCIN: Palette = Palette {
    paper: s(0xEFF1F5, 0x1E1E2E),
    sidebar: s(0xE6E9EF, 0x181825),
    sand: s(0xE6E9EF, 0x181825),
    sand_active: s(0xDCE0E8, 0x313244),
    user_bubble: s(0xE6E9EF, 0x181825),
    card: s(0xFFFFFF, 0x313244),
    coral: s(0x8839EF, 0xCBA6F7),
    coral_deep: s(0x8839EF, 0xCBA6F7),
    coral_deep_hover: s(0x7529D6, 0xD8BCFA),
    on_accent: s(0xFFFFFF, 0x1E1E2E),
    accent_soft: s(0xDCCBF7, 0x382F4D),
    send_bg: s(0x7529D6, 0xCBA6F7),
    send_bg_hover: s(0x7529D6, 0xD8BCFA),
    send_fg: s(0xFFFFFF, 0x1E1E2E),
    ink: s(0x4C4F69, 0xCDD6F4),
    ink_soft: s(0x5C5F77, 0xBAC2DE),
    ink_faint: s(0x9CA0B0, 0x6C7086),
    line: s(0xCCD0DA, 0x45475A),
    composer_line: s(0xCCD0DA, 0x45475A),
    line_strong: s(0xBCC0CC, 0x585B70),
    code_bg: s(0xE6E9EF, 0x181825),
    hover: s(0xE6E9EF, 0x45475A),
    hover_strong: s(0xCCD0DA, 0x585B70),
    selection: s(0xDCCBF7, 0x4B3F66),
    heat1: s(0xDCCBF7, 0x45385E),
    heat2: s(0xB98CF5, 0x6E5394),
    heat3: s(0x8839EF, 0x9C7BC8),
    heat4: s(0x6A1FCF, 0xCBA6F7),
    ..WARM
};

/// GitHub（Primer 浅色 / 深色：白底、浅灰凹面、蓝链接）
const GITHUB: Palette = Palette {
    paper: s(0xFFFFFF, 0x0D1117),
    sidebar: s(0xF6F8FA, 0x010409),
    sand: s(0xF6F8FA, 0x010409),
    sand_active: s(0xEAEEF2, 0x161B22),
    user_bubble: s(0xF6F8FA, 0x161B22),
    card: s(0xFFFFFF, 0x161B22),
    coral: s(0x0969DA, 0x1F6FEB),
    coral_deep: s(0x0969DA, 0x1F6FEB),
    coral_deep_hover: s(0x0550AE, 0x1760CF),
    on_accent: s(0xFFFFFF, 0xFFFFFF),
    accent_soft: s(0xDDF4FF, 0x0C2D6B),
    send_bg: s(0x0969DA, 0x1F6FEB),
    send_bg_hover: s(0x0550AE, 0x1760CF),
    send_fg: s(0xFFFFFF, 0xFFFFFF),
    ink: s(0x1F2328, 0xE6EDF3),
    ink_soft: s(0x59636E, 0x9198A1),
    ink_faint: s(0x818B98, 0x6E7681),
    line: s(0xD1D9E0, 0x3D444D),
    composer_line: s(0xD1D9E0, 0x3D444D),
    line_strong: s(0xB7BEC8, 0x515B65),
    code_bg: s(0xF6F8FA, 0x161B22),
    hover: s(0xF6F8FA, 0x1C2128),
    hover_strong: s(0xE7ECF0, 0x2D333B),
    selection: s(0xDDF4FF, 0x0C2D6B),
    heat1: s(0x9BE9A8, 0x0E4429),
    heat2: s(0x40C463, 0x006D32),
    heat3: s(0x30A14E, 0x26A641),
    heat4: s(0x216E39, 0x39D353),
    ctx_system: s(0xBF3989, 0xF778BA),
    ctx_tools: s(0x8250DF, 0xD2A8FF),
    ctx_files: s(0x1A7F37, 0x3FB950),
    ctx_conversation: s(0x0969DA, 0x58A6FF),
    ctx_memory: s(0x9A6700, 0xD29922),
    green: s(0x1A7F37, 0x3FB950),
    red: s(0xCF222E, 0xFF7B72),
    danger: s(0xCF222E, 0xDA3633),
    white: s(0xFFFFFF, 0xFFFFFF),
    diff_add_bg: s(0xE6FFEC, 0x12261E),
    diff_add_fg: s(0x1A7F37, 0x3FB950),
    diff_del_bg: s(0xFFEBE9, 0x25171C),
    diff_del_fg: s(0xCF222E, 0xFF7B72),
    browser_glow: s(0x1783FF, 0x3B9BFF),
    browser_glow_deep: s(0x0F6FE0, 0x1069D4),
};

/// 纯白（只用灰阶：纸底和卡片是纯白，强调色就是墨色本身）
const PURE: Palette = Palette {
    paper: s(0xFFFFFF, 0x000000),
    sidebar: s(0xF2F2F2, 0x0A0A0A),
    sand: s(0xF2F2F2, 0x0A0A0A),
    sand_active: s(0xE6E6E6, 0x141414),
    user_bubble: s(0xF2F2F2, 0x141414),
    card: s(0xFFFFFF, 0x0A0A0A),
    coral: s(0x1F2328, 0xE6EDF3),
    coral_deep: s(0x1F2328, 0xF0F6FC),
    coral_deep_hover: s(0x32383F, 0xFFFFFF),
    on_accent: s(0xFFFFFF, 0x000000),
    accent_soft: s(0xEDEDED, 0x1F1F1F),
    send_bg: s(0x1F2328, 0xE6EDF3),
    send_bg_hover: s(0x32383F, 0xFFFFFF),
    send_fg: s(0xFFFFFF, 0x000000),
    ink: s(0x1F2328, 0xEDEDED),
    ink_soft: s(0x575757, 0xA0A0A0),
    ink_faint: s(0x8A8A8A, 0x6E6E6E),
    line: s(0xE5E5E5, 0x262626),
    composer_line: s(0xE5E5E5, 0x262626),
    line_strong: s(0xC8C8C8, 0x3D3D3D),
    code_bg: s(0xF6F6F6, 0x0A0A0A),
    hover: s(0xF2F2F2, 0x141414),
    hover_strong: s(0xE2E2E2, 0x212121),
    selection: s(0xE2E2E2, 0x1F1F1F),
    heat1: s(0xEDEDED, 0x1F1F1F),
    heat2: s(0xD4D4D4, 0x3A3A3A),
    heat3: s(0xA8A8A8, 0x5C5C5C),
    heat4: s(0x575757, 0xA8A8A8),
    ..WARM
};

/// 薰衣草（淡紫玻璃观感：偏紫的纸底、浅紫凹面、紫强调色）
const LAVENDER: Palette = Palette {
    paper: s(0xF7F3FC, 0x1A1722),
    sidebar: s(0xEFE7F8, 0x140F1B),
    sand: s(0xEFE7F8, 0x140F1B),
    sand_active: s(0xE6DBF4, 0x2E2740),
    user_bubble: s(0xEFE7F8, 0x241F30),
    card: s(0xFDFBFF, 0x241F30),
    coral: s(0x8257E6, 0xB493FF),
    coral_deep: s(0x6F43D9, 0x9B78F0),
    coral_deep_hover: s(0x5E35C7, 0xAF94F5),
    on_accent: s(0xFFFFFF, 0x1A1722),
    accent_soft: s(0xDCCDF6, 0x31284A),
    send_bg: s(0x6F43D9, 0xB493FF),
    send_bg_hover: s(0x6F43D9, 0x9B78F0),
    send_fg: s(0xFFFFFF, 0x1A1722),
    ink: s(0x2A2340, 0xEDE8F7),
    ink_soft: s(0x635A78, 0xBCB2D0),
    ink_faint: s(0xA79DBB, 0x7A7192),
    line: s(0xE3D9F0, 0x37304A),
    composer_line: s(0xE3D9F0, 0x37304A),
    line_strong: s(0xCDC0E0, 0x4A4162),
    code_bg: s(0xF0EAF8, 0x140F1B),
    hover: s(0xEFE7F8, 0x2A2438),
    hover_strong: s(0xE0D4F2, 0x3A3250),
    selection: s(0xDCCDF6, 0x3B2F5C),
    heat1: s(0xDCCDF6, 0x332850),
    heat2: s(0xB99BF0, 0x4F3D80),
    heat3: s(0x8B63E0, 0x7657B8),
    heat4: s(0x6340BE, 0xB493FF),
    green: s(0x2E7D4F, 0x7BC79B),
    red: s(0xC0392B, 0xF08578),
    danger: s(0xC0392B, 0xB33A2E),
    diff_add_bg: s(0xE3F5E9, 0x1E2A24),
    diff_add_fg: s(0x2E7D4F, 0x7BC79B),
    diff_del_bg: s(0xFBE4E1, 0x332022),
    diff_del_fg: s(0xA33A2E, 0xF08578),
    ..WARM
};

/// 顺序和 `settings::ThemeChoice::ALL` 一致（`ThemeChoice::index` 取下标）。
pub static PALETTES: [Palette; 10] =
    [KIMI, WARM, FLEXOKI, ROSE_PINE, EVERFOREST, NORD, CATPPUCCIN, GITHUB, PURE, LAVENDER];

static PALETTE: AtomicUsize = AtomicUsize::new(0);

/// 换配色（之后要重写组件主题并重绘，见 `ChatApp::apply_font`）。
pub fn set_palette(index: usize) {
    PALETTE.store(index.min(PALETTES.len() - 1), Ordering::Relaxed);
}

pub fn palette_index() -> usize {
    PALETTE.load(Ordering::Relaxed)
}

fn palette() -> &'static Palette {
    &PALETTES[palette_index()]
}

static DARK: AtomicBool = AtomicBool::new(false);

/// 切换外观（由根视图按设置 / 系统外观调用，之后要重绘）。
pub fn set_dark(dark: bool) {
    DARK.store(dark, Ordering::Relaxed);
}

pub fn is_dark() -> bool {
    DARK.load(Ordering::Relaxed)
}

/// 输入框棱镜描边的调色板编号（0 默认暖白 / 1 暖纸 / 2 钴蓝 / 3 靛紫 / 4 琥珀 / 5 纯灰）。
///
/// 走 `ThemeChoice::prism_tone`，这样换配色只有一处要改；
/// `PALETTES` 与 `ThemeChoice::ALL` 的下标一一对应（见上面的注释）。
pub fn prism_tone() -> u32 {
    crate::settings::ThemeChoice::ALL[palette_index()].prism_tone()
}

/// 某套色板里某个 token 在给定明暗下的取值。
fn pick(palette: &Palette, color: Color, dark: bool) -> u32 {
    let shade = palette.shade(color);
    if dark { shade.dark } else { shade.light }
}

/// 按当前色板和外观取颜色。
pub fn rgb(color: Color) -> Rgba {
    gpui_kit::rgb(pick(palette(), color, is_dark()))
}

/// 用量图按模型着色，浅色和深色用相同色相。
pub fn usage_model_color(index: usize) -> Rgba {
    const SERIES: [Shade; 8] = [
        s(0x4D77BC, 0x86AAF0),
        s(0xBD6547, 0xEB9C7C),
        s(0x3E876D, 0x78C9AA),
        s(0x8660AD, 0xBEA0E8),
        s(0xA47730, 0xE6BC6D),
        s(0xB65E83, 0xE398BA),
        s(0x3E8399, 0x7CC0D7),
        s(0x727F42, 0xBCCB87),
    ];
    let dark = is_dark();
    if let Some(shade) = SERIES.get(index) {
        return gpui_kit::rgb(if dark { shade.dark } else { shade.light });
    }
    // 模型更多时沿色环分散取色，避免直接复用前八种颜色。
    let hue = (index as f32 * 0.618_034).fract();
    gpui_kit::hsla(hue, 0.52, if dark { 0.64 } else { 0.40 }, 1.).into()
}

/// 同一个颜色加一层透明度（0..1）：只用在「状态色描边」「光晕」这类不该抢前景的地方。
pub fn with_alpha(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: color.a * alpha, ..color }
}

/// 语义色的 `Hsla` 版本（`BoxShadow` 要这个）。
fn hsla_of(color: Color) -> Hsla {
    rgb(color).into()
}

/// 配色菜单的色块：画别的色板（不是当前这套）在当前明暗下的颜色。
pub fn swatch(index: usize, color: Color) -> Rgba {
    gpui_kit::rgb(pick(&PALETTES[index.min(PALETTES.len() - 1)], color, is_dark()))
}

/// 取指定色板在给定明暗下代码块底（`SAND`）的十六进制色值，供语法高亮对比度测试使用。
#[cfg(test)]
pub(crate) fn sand_hex(palette_index: usize, dark: bool) -> u32 {
    pick(&PALETTES[palette_index.min(PALETTES.len() - 1)], SAND, dark)
}

// 常量名保留，调用点不用改
/// 主区底色
pub const PAPER: Color = Color::Paper;
/// 侧栏底色（Kimi 下为浅冷微灰 `#F9FBFC` / 深炭黑 `#0D0D0D`）
pub const SIDEBAR: Color = Color::Sidebar;
/// 凹下去的面：代码块、芯片、概览面板、面板内层（深色下比主区更抬升或更深）
pub const SAND: Color = Color::Sand;
pub const SAND_ACTIVE: Color = Color::SandActive;
/// 用户气泡底色（Kimi 下 `#F5F5F5` / `#292929`）
pub const USER_BUBBLE: Color = Color::UserBubble;
/// 浮起来的面：输入框、卡片、弹层
pub const CARD: Color = Color::Card;
pub const CORAL: Color = Color::Coral;
/// 带文字的主按钮底色：与 CORAL 同色相、压暗一档（白字 ≥ 4.5:1）。
/// CORAL 上的白字只有 3:1 上下，只够图标用（如发送按钮）
pub const CORAL_DEEP: Color = Color::CoralDeep;
/// 带文字的主按钮悬停
pub const CORAL_DEEP_HOVER: Color = Color::CoralDeepHover;
/// 主按钮（CORAL_DEEP / CORAL 底）上的文字：有的配色深色版按钮底很亮，白字看不清
pub const ON_ACCENT: Color = Color::OnAccent;
/// 淡强调底（焦点外晕 / 激活微标 / 提示条）
pub const ACCENT_SOFT: Color = Color::AccentSoft;
/// 输入框发送 / 停止按钮底色、悬停底色、图标色
pub const SEND_BG: Color = Color::SendBg;
pub const SEND_BG_HOVER: Color = Color::SendBgHover;
pub const SEND_FG: Color = Color::SendFg;
pub const INK: Color = Color::Ink;
/// 次要文字：说明、元信息、时间（各色板各外观都 ≥ 4.5:1）
pub const INK_SOFT: Color = Color::InkSoft;
/// 只给占位、禁用、分隔符和装饰用（纸底上约 2–3:1）——承载信息的文字用 `INK_SOFT`
pub const INK_FAINT: Color = Color::InkFaint;
pub const LINE: Color = Color::Line;
/// 输入框静止描边（Kimi 下 13% 黑，其余配色同 `LINE`）
pub const COMPOSER_LINE: Color = Color::ComposerLine;
/// 悬停时加深一档的边框（输入框），介于 `LINE` 和聚焦用的 `INK_FAINT` 之间
pub const LINE_STRONG: Color = Color::LineStrong;
pub const GREEN: Color = Color::Green;
/// 红色文字 / 小圆点（深色下提亮，只适合放在底色上当前景）
pub const RED: Color = Color::Red;
/// 危险操作的实色按钮底：删除确认、窗口关闭悬停
pub const DANGER: Color = Color::Danger;
/// 实色按钮上的图标 / 文字（两种外观都是白）
pub const WHITE: Color = Color::White;
/// 内置浏览器 Agent 控制中边缘蓝光
pub const BROWSER_GLOW: Color = Color::BrowserGlow;
/// 内置浏览器接管 / 状态气泡强调底色
pub const BROWSER_GLOW_DEEP: Color = Color::BrowserGlowDeep;
/// 透明（配 gpui 的 `rgba` 用，与外观无关）
pub const CLEAR: u32 = 0x00000000;
/// 行内代码底色
pub const CODE_BG: Color = Color::CodeBg;
/// 用量热力图：0 = 空白格，1..=4 由浅到深（深色下由暗到亮）的强调色
pub const HEAT: [Color; 5] = [SAND_ACTIVE, Color::Heat1, Color::Heat2, Color::Heat3, Color::Heat4];
/// 上下文悬停卡五类点阵的颜色，顺序：系统提示词 / 工具 / 文件 / 对话 / 记忆
pub const CTX: [Color; 5] =
    [Color::CtxSystem, Color::CtxTools, Color::CtxFiles, Color::CtxConversation, Color::CtxMemory];

// ---------- 交互态 ----------
// 同一种底上的悬停永远是同一个颜色；不要再用 LINE / PAPER / 透明度充当悬停。

/// 纸底 / 卡片上的悬停
pub const HOVER: Color = Color::Hover;
/// 选中态，以及沙色底（侧栏、概览面板）上的悬停
pub const SELECTED: Color = SAND_ACTIVE;
/// 已经是 `SELECTED` 的行里再叠一层的悬停（侧栏会话行上的小图标按钮）
pub const HOVER_STRONG: Color = Color::HoverStrong;
// 字体：官方的 Styrene 无法分发，用 OFL 近似款，内嵌见 `fonts.rs`。
// 官方 Code 桌面端正文是无衬线，不再用衬线（中文回退成雅黑后会和衬线拉丁字母混排）。
/// 默认界面字体族（`fonts.rs` 内嵌的 Inter）
pub const DEFAULT_SANS: &str = "Inter";
/// 代码 / 工具行的等宽字体（`fonts.rs` 内嵌；不随设置变化，代码靠它对齐）
pub const MONO: &str = "JetBrains Mono";
pub const DIFF_ADD_BG: Color = Color::DiffAddBg;
pub const DIFF_ADD_FG: Color = Color::DiffAddFg;
pub const DIFF_DEL_BG: Color = Color::DiffDelBg;
pub const DIFF_DEL_FG: Color = Color::DiffDelFg;
/// 文字选区底色（输入框、Markdown）：淡强调色
pub const SELECTION: Color = Color::Selection;

/// 中文回退字体（内嵌字体只含拉丁字形）。按顺序取第一个装了的；都没有时交给系统回退。
/// 优先使用 Noto Sans SC（Kimi Code 中文字体）与微软雅黑 UI。
pub fn cjk_fallbacks() -> FontFallbacks {
    FontFallbacks::from_fonts(
        [
            "Noto Sans SC",
            "Microsoft YaHei UI",
            "Microsoft YaHei",
            "PingFang SC",
            "Noto Sans CJK SC",
        ]
        .map(String::from)
        .to_vec(),
    )
}

/// 等宽数字（OpenType `tnum`）：用时、token 这类会跳动的数字用它，位数不变时宽度不变，
/// 后面的文字不会跟着左右抖。只影响数字字形，文字照常。
pub fn tabular_nums() -> FontFeatures {
    FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]))
}

// ---------- 字阶与字重阶梯（对齐 Kimi Code 14px 紧凑工作台基准） ----------
// 只用这几档，不要再内联字号。单位是 rem 而不是 px，随根字号等比缩放。

/// 元信息：时间、分组标题、居中备注、状态行（12px，Kimi `--ui-c1`）
pub const TEXT_META: Rems = rems(0.75);
/// 次要文字：说明、提示、chip、diff 头、思考过程正文（13px，Kimi `b2/b3`）
pub const TEXT_SMALL: Rems = rems(0.8125);
/// 阅读与界面正文：用户消息、助手回复、输入框、菜单项、列表标题（14px，Kimi `--ui-b2` / `--md-b1`）
pub const TEXT_BODY: Rems = rems(0.875);
/// 次级标题：统计数值、回复里的三级标题（18px，Kimi `--ui-t1` / `h3`）
pub const TEXT_LEAD: Rems = rems(1.125);
/// 分区标题、回复里的二级标题（20px，Kimi `--ui-t0` / `h2`）
pub const TEXT_HEADING: Rems = rems(1.25);
/// 回复里的一级标题、首页问候（22px，Kimi `h1`）
pub const TEXT_DISPLAY: Rems = rems(1.375);
/// 页面大标题（24px，Kimi `--ui-t0` 上限）
pub const TEXT_TITLE: Rems = rems(1.5);

/// 界面多行文字与 Markdown 正文行高（`14px × 1.48 ≈ 20.7px`）
pub const LEADING: DefiniteLength = relative(1.48);
/// 紧凑单行控件与菜单行高
pub const LEADING_UI: DefiniteLength = relative(1.4);

/// Kimi 微调字重阶梯（Variable Font 下可连续过渡）
pub const WEIGHT_CAPTION: FontWeight = FontWeight(450.);
pub const WEIGHT_OPTION: FontWeight = FontWeight(475.);

// ---------- 字体设置（设置页可调） ----------
// 字号只有一个开关：根 em 值。gpui 的间距 / 圆角 / 图标 / 尺寸 helper 全是 rem，
// 而 `gpui-component` 的 Root 每帧把 `Theme::font_size` 写进 `window.set_rem_size()`，
// 所以改这一个值，整套界面等比缩放。字体族只影响界面文字，代码行固定用 MONO。

/// 标准档的根字号（1rem = 16px 时的界面基准）。
const BASE_FONT_SIZE: f32 = 16.;
/// 缩放倍率的上下限（设置页滑杆用百分比表示：85% ~ 140%）。
pub const FONT_SCALE_MIN: f32 = 0.85;
pub const FONT_SCALE_MAX: f32 = 1.4;
/// 滑杆步进（5%）与默认档（100%）。
pub const FONT_SCALE_STEP: f32 = 5.;
pub const FONT_SCALE_DEFAULT: f32 = 1.0;

/// 缩放倍率（存千分比整数，避免浮点原子性问题）。
static FONT_SCALE_MILLI: AtomicU32 = AtomicU32::new((FONT_SCALE_DEFAULT * 1000.) as u32);
/// 界面字体族；None = 内嵌的 Inter。
static FONT_FAMILY: RwLock<Option<SharedString>> = RwLock::new(None);
/// 字体族的版本号：改一次加一，界面上按字体度量缓存的东西（列表估高）拿它判断失效。
static FONT_REVISION: AtomicU64 = AtomicU64::new(0);
/// 系统已装字体族（进程内只枚举一次）。
static INSTALLED_FONTS: OnceLock<Vec<String>> = OnceLock::new();

/// 设置界面缩放（倍率，1.0 = 标准）；超范围自动夹住。
pub fn set_font_scale(scale: f32) {
    let clamped = scale.clamp(FONT_SCALE_MIN, FONT_SCALE_MAX);
    FONT_SCALE_MILLI.store((clamped * 1000.).round() as u32, Ordering::Relaxed);
}

/// 当前缩放（倍率，1.0 = 标准）。
pub fn font_scale() -> f32 {
    FONT_SCALE_MILLI.load(Ordering::Relaxed) as f32 / 1000.
}

/// 设置界面字体族；没装的名字忽略（GPUI 在排版找不到的字体族时会 panic，
/// 手改过设置文件也不能让它崩在启动上）。None = 回到内嵌的 Inter。
pub fn set_font_family(cx: &App, family: Option<SharedString>) {
    let checked = family.filter(|name| installed_fonts(cx).iter().any(|f| f == name.as_ref()));
    if let Ok(mut slot) = FONT_FAMILY.write() {
        *slot = checked;
    }
    FONT_REVISION.fetch_add(1, Ordering::Relaxed);
}

/// 字体族版本号（见 [`set_font_family`]）：变了说明按字体度量缓存的东西都过期了。
pub fn font_revision() -> u64 {
    FONT_REVISION.load(Ordering::Relaxed)
}

/// 系统已装字体族（枚举一次要上百毫秒，全进程缓存）。
pub fn installed_fonts(cx: &App) -> &'static [String] {
    INSTALLED_FONTS.get_or_init(|| cx.text_system().all_font_names())
}

/// 已经缓存好的字体清单；还没枚举过时是空的（枚举要有 `App`，见 [`installed_fonts`]）。
pub fn cached_fonts() -> &'static [String] {
    INSTALLED_FONTS.get().map_or(&[], Vec::as_slice)
}

/// 界面字体族（根视图与代码块右上角这类「非等宽」处用）。
pub fn sans() -> SharedString {
    FONT_FAMILY.read().ok().and_then(|f| f.clone()).unwrap_or_else(|| DEFAULT_SANS.into())
}

/// 当前根字号（1rem 的像素值）：gpui 的间距 / 圆角 / 图标 / 字号全按它换算。
pub fn root_font_size() -> Pixels {
    px(BASE_FONT_SIZE * font_scale())
}

/// 把字号缩放、字体族和色板装进 gpui-kit 的主题（经 `Theme::update` 调用）。
///
/// `gpui-component` 的 Root 每帧把 `Theme::font_size` 写进 `window.set_rem_size()`，
/// 所以这里改完 `font_size`，下一次渲染整套界面（含间距、圆角、图标）就等比缩放。
pub fn apply_to_theme(theme: &mut gpui_kit::component::theme::Theme) {
    theme.font_size = root_font_size();
    // 字体族每次都写：换回内嵌的 Inter 时，组件主题里还留着上一套，
    // 不覆盖的话输入框 / 开关会和根视图用两种字体
    theme.font_family = sans();
    // Markdown 的行内代码 / 代码块取这一项（不设是平台默认：Windows 上 Consolas），和工具行统一用内嵌的等宽
    theme.mono_font_family = MONO.into();
    // 组件圆角是 Pixels 不是 rem，按当前根字号换算，才跟着界面缩放：
    // 一般控件（按钮、输入框）对应 `rounded_lg`，对话框 / 通知对应 `rounded_xl`
    theme.radius = rems(0.5).to_pixels(root_font_size());
    theme.radius_lg = rems(0.75).to_pixels(root_font_size());
    // `Theme::change` 切外观时会重新载入 gpui-kit 自带主题，配色要在它之后每次重写
    let dark = theme.mode.is_dark();
    apply_colors(&mut theme.colors, palette(), dark);
    theme.highlight_theme = crate::syntax::active_highlight_theme(palette_index(), dark);
}

/// 把色板写进 gpui-kit 组件主题的语义色，让 `Button` / `TabBar` / `Kbd` / 弹层 / 滚动条
/// 这些组件直接用就是纸底 + 强调色，不用再逐个覆盖颜色。
///
/// 字段语义沿用 shadcn（见 `gpui-component` 的 `theme/default-theme.json`）。
/// `button_*` 这类派生色在 gpui-kit 里只在载入主题文件时从 `primary` 等推出来，
/// 这里改完基色不会自动跟着变，所以要一并写。
/// 色板里没有对应物的（图表、info / warning / success、基础色相、拖放）保留 gpui-kit 默认。
fn apply_colors(t: &mut gpui_kit::component::theme::ThemeColor, pal: &Palette, dark: bool) {
    let p = |color: Color| -> gpui_kit::Hsla { gpui_kit::rgb(pick(pal, color, dark)).into() };

    // 底、文字、边框
    t.background = p(PAPER);
    t.foreground = p(INK);
    t.border = p(LINE);
    t.input = p(COMPOSER_LINE);
    t.ring = p(CORAL);
    t.caret = p(CORAL);
    t.selection = p(SELECTION);
    t.muted = p(SAND);
    t.muted_foreground = p(INK_SOFT);
    t.accent = p(HOVER);
    t.accent_foreground = p(INK);
    t.popover = p(CARD);
    t.popover_foreground = p(INK);
    t.link = p(CORAL_DEEP);
    t.link_hover = p(CORAL_DEEP_HOVER);
    t.link_active = p(CORAL_DEEP);
    t.window_border = p(LINE);

    // 主按钮：带文字的用 CORAL_DEEP（CORAL 上白字只有 3:1 上下）；文字用 ON_ACCENT
    // （有的配色深色版按钮底很亮，白字看不清）
    t.primary = p(CORAL_DEEP);
    t.primary_hover = p(CORAL_DEEP_HOVER);
    t.primary_active = p(CORAL_DEEP_HOVER);
    t.primary_foreground = p(ON_ACCENT);
    t.button_primary = t.primary;
    t.button_primary_hover = t.primary_hover;
    t.button_primary_active = t.primary_active;
    t.button_primary_foreground = t.primary_foreground;

    // 次级按钮：沙色实底，悬停 SELECTED
    t.secondary = p(SAND);
    t.secondary_hover = p(SELECTED);
    t.secondary_active = p(SELECTED);
    t.secondary_foreground = p(INK);
    t.button_secondary = t.secondary;
    t.button_secondary_hover = t.secondary_hover;
    t.button_secondary_active = t.secondary_active;
    t.button_secondary_foreground = t.secondary_foreground;

    // 默认按钮：卡片底 + 描边（描边取 `input`）
    t.button = p(CARD);
    t.button_hover = p(HOVER);
    t.button_active = p(SELECTED);
    t.button_foreground = p(INK);

    // 危险：实色按钮底用 DANGER（RED 是前景色，深色下提亮，不当底）
    t.danger = p(DANGER);
    t.danger_hover = p(DANGER);
    t.danger_active = p(DANGER);
    t.danger_foreground = p(WHITE);
    t.button_danger = t.danger;
    t.button_danger_hover = t.danger_hover;
    t.button_danger_active = t.danger_active;
    t.button_danger_foreground = t.danger_foreground;

    // 列表 / 菜单条目（Select、List、Command）：放在弹层的卡片底上
    t.list = p(CARD);
    t.list_hover = p(HOVER);
    t.list_active = p(SELECTED);
    t.list_active_border = p(LINE_STRONG);
    t.list_even = p(PAPER);
    t.list_head = p(SAND);

    // 表格
    t.table = p(CARD);
    t.table_hover = p(HOVER);
    t.table_active = p(SELECTED);
    t.table_active_border = p(LINE_STRONG);
    t.table_even = p(PAPER);
    t.table_head = p(SAND);
    t.table_head_foreground = p(INK_SOFT);
    t.table_row_border = p(LINE);

    // 标签页：沙色条上浮起卡片色的当前项
    t.tab_bar = p(SAND);
    t.tab_bar_segmented = p(SAND);
    t.tab_active = p(CARD);
    t.tab_foreground = p(INK_SOFT);
    t.tab_active_foreground = p(INK);

    // 开关 / 滑杆 / 进度 / 骨架屏
    t.switch = p(LINE_STRONG);
    t.switch_thumb = p(WHITE);
    t.slider_bar = p(CORAL);
    t.slider_thumb = p(WHITE);
    t.progress_bar = p(CORAL);
    t.skeleton = p(SAND);

    // 滚动条滑块：装饰性，用 INK_FAINT，悬停加深
    t.scrollbar_thumb = p(INK_FAINT);
    t.scrollbar_thumb_hover = p(INK_SOFT);

    // 侧栏 / 分组 / 折叠面板 / 描述列表
    t.sidebar = p(SIDEBAR);
    t.sidebar_foreground = p(INK);
    t.sidebar_border = p(LINE);
    t.sidebar_accent = p(SELECTED);
    t.sidebar_accent_foreground = p(INK);
    t.sidebar_primary = p(CORAL_DEEP);
    t.sidebar_primary_foreground = p(ON_ACCENT);
    t.group_box = p(SAND);
    t.group_box_foreground = p(INK);
    t.accordion = p(CARD);
    t.description_list_label = p(SAND);
    t.description_list_label_foreground = p(INK_SOFT);
}

/// 直接写字体族状态（不过「是否装了」的校验）；单测用。
#[cfg(test)]
fn set_font_family_raw(family: Option<SharedString>) {
    if let Ok(mut slot) = FONT_FAMILY.write() {
        *slot = family;
    }
    FONT_REVISION.fetch_add(1, Ordering::Relaxed);
}

// ---------- 圆角 ----------
// 只用 gpui 的档位，不要写 `rounded(px(..))`。随尺寸递增，嵌套时外圆角 = 内圆角 + 内边距：
// rounded_xs  2px  停止按钮里的小方块
// rounded_sm  4px  行内代码、参数药丸、热力格
// rounded_md  6px  chip、菜单项、图标按钮
// rounded_lg  8px  按钮、缩略图、发送按钮
// rounded_xl  12px 卡片、弹层、权限卡、侧栏面板
// rounded_2xl 16px 输入框、用户气泡

// ---------- 阴影 ----------
// gpui 的 `BoxShadow::blur_radius` 是高斯 σ，CSS 的 blur 是 2σ，所以照网页配方写时要**减半**。
// `.shadow_xs/sm/md/lg` 是宏生成的 Tailwind 原值（没减半），比网页宽一倍，别再拿来当设计值用；
// 这里的两个函数按「减半后」的 σ 给。
//
// 两层的思路（原版 `--cds-shadow-lg`）：近距一层小锐利做接触感，远距一层大扩散做悬浮感。
// 只有一层会像贴纸。墨水用固定的 8% 黑：阴影不是语义色，深色下也一样读得出来。

/// 悬浮面（输入框、卡片悬停、回到底部这类浮在纸上的东西）的两层阴影。
/// 对应原版 `0 4px 8px` + `0 12px 28px -2px`，σ 减半。
pub fn float_shadow() -> Vec<BoxShadow> {
    let ink = hsla(0., 0., 0., 0.08);
    vec![
        BoxShadow::new(px(0.), px(2.), ink).blur_radius(px(4.)),
        BoxShadow::new(px(0.), px(6.), ink).blur_radius(px(14.)).spread_radius(px(-1.)),
    ]
}

/// 贴着容器浮起一档的东西（输入框静止态）：比 [`float_shadow`] 收一档，不抢注意力。
pub fn raised_shadow() -> Vec<BoxShadow> {
    let ink = hsla(0., 0., 0., 0.05);
    vec![BoxShadow::new(px(0.), px(1.), ink).blur_radius(px(3.))]
}

/// 三层焦点环（原版 `--cds-focus-shadow`），都画在元素边框**外面**：
/// ① 贴着边框一圈 1px 外部底色，让环和元素之间留一道缝；
/// ② 再往外 1px 实边（spread 2px，里面那 1px 被 ① 盖住）；
/// ③ 6px 光晕（σ 3px，CSS 值减半），40% 透明度。
///
/// 不用 `inset`：内阴影画在边框底下（`Style::paint` 先画内阴影再画边框），有边框的元素上看不见。
/// gpui 里后插入的阴影盖在前面的上面（和 CSS「第一层在最上」相反），所以 vec 里是 ③ ② ① 的顺序。
///
/// 描边宽度不跟字号走，所以这里是少数**该用 `px`** 的地方。
/// `accent` 传 `INK_FAINT`（输入框这种中性的）/ `CORAL`（按钮、链接）/ `RED`（危险操作）。
/// ① 的缝取元素**外面**的底色，默认 `PAPER`（输入框放在纸底上）；放在卡片里的元素用
/// [`focus_ring_on`] 传 `CARD`，否则会看到一道和周围不一样的缝。
#[allow(dead_code)]
pub fn focus_ring(accent: Color) -> Vec<BoxShadow> {
    focus_ring_on(accent, PAPER)
}

/// 同 [`focus_ring`]，缝的颜色（元素外面的底色）自己给（见那里的说明）。
#[allow(dead_code)]
pub fn focus_ring_on(accent: Color, gap: Color) -> Vec<BoxShadow> {
    let line = hsla_of(accent);
    vec![
        BoxShadow::new(px(0.), px(0.), line.alpha(line.a * 0.4))
            .blur_radius(px(3.))
            .spread_radius(px(2.)),
        BoxShadow::new(px(0.), px(0.), line).spread_radius(px(2.)),
        BoxShadow::new(px(0.), px(0.), hsla_of(gap)).spread_radius(px(1.)),
    ]
}

/// 输入卡片聚焦：边框加深，外圈只留一层很淡的强调色光晕。
pub fn composer_focus_shadow() -> Vec<BoxShadow> {
    let glow = hsla_of(ACCENT_SOFT);
    vec![BoxShadow::new(px(0.), px(0.), glow).blur_radius(px(4.)).spread_radius(px(2.))]
}

/// 状态色（红 / 绿 / 强调色）的描边：前景色 40%，直接拿前景色描边会喧宾夺主。
pub fn state_line(color: Color) -> Rgba {
    with_alpha(rgb(color), 0.4)
}

// ---------- 布局宽度与输入框几何 ----------
// 阅读列 / 设置页内容 / 概览面板是「measure」（按一行放多少字定），**保持 px**：
// 字号放大时列宽不该跟着放大，否则一行字数跟着变。
// 侧栏、分类导航、顶栏高度和辅助面板是界面的「框」，跟字号缩放。

/// 对话内容与输入框共用容器的最大宽度（含两侧留白）。
pub const READING_W: Pixels = px(760.);
/// 宽阅读模式的最大宽度（Kimi `--p-content-wide`）
pub const READING_WIDE_W: Pixels = px(920.);
/// 设置页内容最大宽度
pub const FORM_W: Pixels = px(720.);
/// 设置页左侧分类导航宽度
pub const SETTINGS_NAV_W: Rems = rems(11.);
/// 侧栏默认宽度（Kimi 264px，可拖拽调整）
pub const SIDEBAR_W: Rems = rems(16.5);
/// 右侧辅助面板默认宽度（320px，可拖拽调整）
pub const PANEL_DEFAULT_W: Rems = rems(20.);
/// 右侧文件树宽度（Kimi 224px）
pub const FILE_TREE_W: Rems = rems(14.);
/// 输入卡片外圆角（Kimi 32px 超椭圆的圆角近似：26px）
pub const COMPOSER_RADIUS: Rems = rems(1.625);
/// 输入卡片内嵌附件圆角，保持与外圆角同心
pub const COMPOSER_INNER_RADIUS: Rems = rems(1.25);
/// 设置页里填数字的小输入框（步数上限这类）
pub const NUMBER_INPUT_W: Pixels = px(120.);

/// 设置页（含用量页）整页的最大宽度：左侧分类导航 + 右侧内容。
/// 导航按 rem 缩放，内容按 measure 固定，所以这里要换算一次；拿不到 `window` 的地方用它。
pub fn settings_page_w() -> Pixels {
    SETTINGS_NAV_W.to_pixels(root_font_size()) + FORM_W
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// 色板、明暗、字号、字体族是进程级全局状态，cargo test 默认多线程并行：
    /// 改它们（或读了要断言）的测试先拿这把锁，否则会读到别的测试刚设的值。
    fn theme_globals() -> MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        // 别的测试断言失败会毒化锁；状态每个测试开头自己设，接着用就行
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[core::prelude::v1::test]
    fn rgb_follows_palette_and_appearance() {
        let _g = theme_globals();
        set_palette(0);
        set_dark(false);
        assert_eq!(rgb(PAPER), gpui_kit::rgb(0xFFFFFF));
        set_dark(true);
        assert_eq!(rgb(PAPER), gpui_kit::rgb(0x121212));
        set_palette(1);
        set_dark(false);
        assert_eq!(rgb(PAPER), gpui_kit::rgb(0xFAF9F5));
        set_dark(true);
        assert_eq!(rgb(GREEN), gpui_kit::rgb(0x94B07E)); // 状态色继承暖纸
        set_palette(0);
        set_dark(false);
        // Kimi 品牌电光蓝
        assert_eq!(rgb(CORAL), gpui_kit::rgb(0x1783FF));
    }

    /// 色板顺序要和设置里的选项一一对应（`ThemeChoice::index` 取下标）。
    #[core::prelude::v1::test]
    fn palettes_line_up_with_settings() {
        assert_eq!(PALETTES.len(), crate::settings::ThemeChoice::ALL.len());
    }

    /// 每套色板、两种明暗下，承载信息的文字都要 ≥ 4.5:1，实底上的图标（发送箭头）≥ 3:1。
    #[core::prelude::v1::test]
    fn palette_contrast() {
        fn lum(v: u32) -> f64 {
            let ch = |s: u32| {
                let x = ((v >> s) & 0xFF) as f64 / 255.;
                if x <= 0.03928 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * ch(16) + 0.7152 * ch(8) + 0.0722 * ch(0)
        }
        let ratio = |a, b| {
            let (x, y) = (lum(a), lum(b));
            (x.max(y) + 0.05) / (x.min(y) + 0.05)
        };
        let pairs = [
            (INK, PAPER, 4.5),
            (INK_SOFT, PAPER, 4.5),
            (INK_SOFT, SAND, 4.5),
            (INK_SOFT, CARD, 4.5),
            (INK_SOFT, HOVER, 4.5),
            (INK_SOFT, SIDEBAR, 4.5),
            (INK, USER_BUBBLE, 4.5),
            (INK, SELECTED, 4.5),
            (INK, CODE_BG, 4.5),
            (INK, SELECTION, 4.5),
            (INK, ACCENT_SOFT, 4.5),
            (ON_ACCENT, CORAL_DEEP, 4.5),
            (ON_ACCENT, CORAL_DEEP_HOVER, 4.5),
            (ON_ACCENT, CORAL, 3.0),
            (SEND_FG, SEND_BG, 4.5),
            (SEND_FG, SEND_BG_HOVER, 4.5),
            (WHITE, BROWSER_GLOW_DEEP, 4.5),
        ];
        for (i, pal) in PALETTES.iter().enumerate() {
            for dark in [false, true] {
                for (fg, bg, min) in pairs {
                    let r = ratio(pick(pal, fg, dark), pick(pal, bg, dark));
                    assert!(
                        r >= min,
                        "色板 {i}（{}）{fg:?} / {bg:?} 只有 {r:.2}:1",
                        if dark { "深色" } else { "浅色" }
                    );
                }
            }
        }
    }

    /// 缩放：标准档是 16px，改倍率后根字号等比变，且越界会被夹住。
    #[core::prelude::v1::test]
    fn font_scale_drives_root_size_and_clamps() {
        let _g = theme_globals();
        set_font_scale(1.0);
        assert_eq!(root_font_size(), px(16.));
        // Kimi 字阶：正文 14px，页面标题 24px
        assert_eq!(TEXT_BODY.to_pixels(root_font_size()), px(14.));
        assert_eq!(TEXT_TITLE.to_pixels(root_font_size()), px(24.));

        set_font_scale(1.25);
        assert_eq!(font_scale(), 1.25);
        assert_eq!(root_font_size(), px(20.));
        assert_eq!(TEXT_BODY.to_pixels(root_font_size()), px(17.5));

        // 越界夹回上下限
        set_font_scale(9.0);
        assert_eq!(font_scale(), FONT_SCALE_MAX);
        set_font_scale(0.1);
        assert_eq!(font_scale(), FONT_SCALE_MIN);
        set_font_scale(1.0);
    }

    /// 组件主题的配色按外观取色板，派生的按钮色跟着基色走。
    #[core::prelude::v1::test]
    fn component_colors_follow_palette() {
        let hsla = |v: u32| -> gpui_kit::Hsla { gpui_kit::rgb(v).into() };
        let pal = &PALETTES[0];
        let mut t = gpui_kit::component::theme::ThemeColor::default();

        apply_colors(&mut t, pal, false);
        assert_eq!(t.background, hsla(pick(pal, PAPER, false)));
        assert_eq!(t.primary, hsla(pick(pal, CORAL_DEEP, false)));
        assert_eq!(t.button_primary, t.primary);
        assert_eq!(t.button_primary_foreground, hsla(pick(pal, ON_ACCENT, false)));
        assert_eq!(t.button_secondary_hover, hsla(pick(pal, SELECTED, false)));

        apply_colors(&mut t, pal, true);
        assert_eq!(t.background, hsla(pick(pal, PAPER, true)));
        assert_eq!(t.foreground, hsla(pick(pal, INK, true)));
        assert_eq!(t.danger, hsla(pick(pal, DANGER, true)));
        assert_eq!(t.button_danger, t.danger);
    }

    /// 字体族：没选过时回到内嵌 Inter；`cached_fonts` 在没枚举过时返回空表而不是 panic。
    #[core::prelude::v1::test]
    fn font_family_defaults_to_embedded_inter() {
        let _g = theme_globals();
        // 单测里没有 `App`，系统字体多半还没枚举；关键是取它不会炸
        let _ = cached_fonts();
        assert_eq!(sans(), DEFAULT_SANS);
        // 直接写内部状态（`set_font_family` 要 `App`，单测里拿不到）
        set_font_family_raw(Some("Microsoft YaHei".into()));
        assert_eq!(sans(), "Microsoft YaHei");
        set_font_family_raw(None);
        assert_eq!(sans(), DEFAULT_SANS);
    }

    /// 侧栏 / 分类导航 / 顶栏是「框」，必须跟着字号缩放；阅读列这类 measure 保持 px。
    ///
    /// 用一个只收 `Rems` 的函数卡类型：有人把它们改回 `Pixels` 就编译不过，
    /// 不用等到肉眼发现「放大字号后侧栏标题和相对时间互挤」。
    #[core::prelude::v1::test]
    fn layout_boxes_scale_with_font() {
        let _g = theme_globals();
        const fn as_rems(v: Rems) -> Rems {
            v
        }
        let scale = 1.4;
        set_font_scale(scale);
        let rem = root_font_size();
        // 放大后侧栏、导航、顶栏跟着变宽变高
        assert_eq!(as_rems(SIDEBAR_W).to_pixels(rem), px(264. * scale));
        assert_eq!(as_rems(SETTINGS_NAV_W).to_pixels(rem), px(176. * scale));
        assert_eq!(as_rems(PANEL_DEFAULT_W).to_pixels(rem), px(320. * scale));
        // 阅读列是 measure：不跟字号走（一行字数的量纲不变）
        assert_eq!(READING_W, px(760.));
        assert_eq!(READING_WIDE_W, px(920.));
        assert_eq!(FORM_W, px(720.));
        set_font_scale(FONT_SCALE_DEFAULT);
        assert_eq!(SIDEBAR_W.to_pixels(root_font_size()), px(264.));
    }

    /// 焦点环必须是三层（缝 + 实边 + 光晕），都在边框外面，光晕的 σ 是 CSS 值的一半。
    #[core::prelude::v1::test]
    fn focus_ring_has_three_layers() {
        let _g = theme_globals();
        set_palette(0);
        set_dark(false);
        let ring = focus_ring(CORAL);
        assert_eq!(ring.len(), 3);
        // 内阴影画在边框底下看不见，三层都得是外阴影
        assert!(ring.iter().all(|s| !s.inset));
        // ③ 光晕（最先画、在最底下）：CSS 的 6px 减半成 σ 3px，40% 透明度
        assert_eq!(ring[0].blur_radius, px(3.));
        assert!((ring[0].color.a - 0.4).abs() < 1e-4);
        // ② 实边：spread 2px、无模糊，里面那 1px 被缝盖住
        assert_eq!(ring[1].spread_radius, px(2.));
        assert_eq!(ring[1].blur_radius, px(0.));
        assert_eq!(ring[1].color, hsla_of(CORAL));
        // ① 缝（最后画、在最上面）：1px、无模糊、取元素外面的纸底
        assert_eq!(ring[2].spread_radius, px(1.));
        assert_eq!(ring[2].blur_radius, px(0.));
        assert_eq!(ring[2].color, hsla_of(PAPER));
        // 放在卡片里的元素换缝的颜色
        assert_eq!(focus_ring_on(CORAL, CARD)[2].color, hsla_of(CARD));
    }

    #[core::prelude::v1::test]
    fn apply_to_theme_updates_highlight_theme() {
        let _g = theme_globals();
        set_palette(0);
        set_dark(false);
        crate::syntax::set_code_theme(crate::settings::CodeThemeChoice::Follow);

        let mut t = gpui_kit::component::theme::Theme {
            mode: gpui_kit::component::theme::ThemeMode::Light,
            ..Default::default()
        };
        apply_to_theme(&mut t);
        assert_eq!(t.highlight_theme.name, "GitHub Light");

        crate::syntax::set_code_theme(crate::settings::CodeThemeChoice::Catppuccin);
        t.mode = gpui_kit::component::theme::ThemeMode::Dark;
        apply_to_theme(&mut t);
        assert_eq!(t.highlight_theme.name, "Catppuccin Dark");

        crate::syntax::set_code_theme(crate::settings::CodeThemeChoice::Follow);
        set_palette(0);
        set_dark(false);
    }
}
