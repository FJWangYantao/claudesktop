//! 资源：gpui-kit 图标、内嵌内核和服务商标志，以及运行时登记的公式 SVG、远程图片和工具图片
//! （见「设计说明-聊天与Code分离.md」6.3、7.5）。
//!
//! 公式的结果是自包含 SVG（字形转路径），排版在后台线程做完就按内容哈希登记到
//! [`MATH_PREFIX`] 下面，画的时候按名字取出来贴进 gpui 的图集缓存。换主题不用重新生成：
//! gpui 画 SVG 是单色蒙版 + 着色，颜色在画的时候给。
//!
//! 远程图片和工具图片同理登记在 [`IMAGE_PREFIX`] 下面：字节是按内容哈希存的，同一张图在几条
//! 回复里出现只占一份，也不走 `img()` 的 URI 分支（那条路每帧都可能重试）。
//!
//! 登记表有预算（[`REGISTRY_BUDGET`]，按字节）：超了把最久没画的先写到数据目录
//! `cache/assets/` 再从内存放掉（`svg()` / `img()` 的名字仍有效，下次画到时
//! `Assets::load` 从磁盘读回来）。公式排版本身另有一份 512 条的缓存（`math.rs`
//! 那侧），这里的预算管的是「解码后的字节」这一份。

use gpui_kit::AssetSource;
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

/// 公式 SVG 的路径前缀（`math/<哈希>.svg`）。
pub const MATH_PREFIX: &str = "math/";
/// 远程图片的路径前缀（`remote/<哈希>.<扩展名>`）。
pub const IMAGE_PREFIX: &str = "remote/";

/// 登记表按字节算的预算；公式 SVG 通常几 KB、远程图片几十 KB～几 MB。
const REGISTRY_BUDGET: usize = 24 * 1024 * 1024;
/// 单份资源大到这个数就不进登记表（也淘汰不进磁盘缓存）：一张图占掉大半个预算，
/// 为了它把别的都挤掉不划算。调用方按「读不出来」处理。
const ENTRY_MAX: usize = 12 * 1024 * 1024;

const KERNEL_LOGOS: &[(&str, &str, &[u8])] = &[
    ("magpie", "kernels/magpie.svg", include_bytes!("../assets/kernels/magpie.svg")),
    ("claude", "kernels/claude.svg", include_bytes!("../assets/kernels/claude.svg")),
    ("opencode", "kernels/opencode.svg", include_bytes!("../assets/kernels/opencode.svg")),
    ("pi", "kernels/pi.svg", include_bytes!("../assets/kernels/pi.svg")),
    ("gemini", "kernels/gemini.svg", include_bytes!("../assets/kernels/gemini.svg")),
];

pub fn kernel_logo_path(id: &str) -> Option<&'static str> {
    KERNEL_LOGOS.iter().find(|(name, _, _)| *name == id).map(|(_, path, _)| *path)
}

const PROVIDER_LOGOS: &[(&str, &str, &[u8])] = &[
    ("deepseek", "providers/deepseek.svg", include_bytes!("../assets/providers/deepseek.svg")),
    ("zhipu", "providers/zhipu.svg", include_bytes!("../assets/providers/zhipu.svg")),
    ("kimi", "providers/kimi.svg", include_bytes!("../assets/providers/kimi.svg")),
    ("anthropic", "providers/anthropic.svg", include_bytes!("../assets/providers/anthropic.svg")),
    ("openai", "providers/openai.svg", include_bytes!("../assets/providers/openai.svg")),
    (
        "openrouter",
        "providers/openrouter.svg",
        include_bytes!("../assets/providers/openrouter.svg"),
    ),
    ("ollama", "providers/ollama.svg", include_bytes!("../assets/providers/ollama.svg")),
];

pub fn provider_logo_path(id: &str) -> Option<&'static str> {
    PROVIDER_LOGOS.iter().find(|(name, _, _)| *name == id).map(|(_, path, _)| *path)
}

const SIDEBAR_ICONS: &[(&str, &str, &[u8])] = &[
    ("mcp", "sidebar-icons/mcp.svg", include_bytes!("../assets/icons/mcp.svg")),
    ("skills", "sidebar-icons/skills.svg", include_bytes!("../assets/icons/skills.svg")),
    (
        "skill-item",
        "sidebar-icons/skill-item.svg",
        include_bytes!("../assets/icons/skill-item.svg"),
    ),
    ("skill-cmd", "sidebar-icons/skill-cmd.svg", include_bytes!("../assets/icons/skill-cmd.svg")),
    ("branch", "sidebar-icons/branch.svg", include_bytes!("../assets/icons/branch.svg")),
    ("task", "sidebar-icons/task.svg", include_bytes!("../assets/icons/task.svg")),
    ("workspace", "sidebar-icons/workspace.svg", include_bytes!("../assets/icons/workspace.svg")),
    ("plan", "sidebar-icons/plan.svg", include_bytes!("../assets/icons/plan.svg")),
    (
        "plan-pending",
        "sidebar-icons/plan-pending.svg",
        include_bytes!("../assets/icons/plan-pending.svg"),
    ),
    (
        "plan-progress",
        "sidebar-icons/plan-progress.svg",
        include_bytes!("../assets/icons/plan-progress.svg"),
    ),
    ("plan-done", "sidebar-icons/plan-done.svg", include_bytes!("../assets/icons/plan-done.svg")),
    ("outputs", "sidebar-icons/outputs.svg", include_bytes!("../assets/icons/outputs.svg")),
    ("subagent", "sidebar-icons/subagent.svg", include_bytes!("../assets/icons/subagent.svg")),
];

pub fn sidebar_icon_path(id: &str) -> Option<&'static str> {
    SIDEBAR_ICONS.iter().find(|(name, _, _)| *name == id).map(|(_, path, _)| *path)
}

/// 子代理像素动物怪兽物种数（每种 4 帧：0=待机 / 1=跳跃 / 2=等待 / 3=庆祝）。
pub const SUBAGENT_SPECIES: usize = 24;
pub const SUBAGENT_FRAMES: usize = 4;

const SUBAGENT_SPRITES: &[(&str, &[u8])] = &[
    ("subagents/dino-0.png", include_bytes!("../assets/subagents/dino-0.png")),
    ("subagents/dino-1.png", include_bytes!("../assets/subagents/dino-1.png")),
    ("subagents/dino-2.png", include_bytes!("../assets/subagents/dino-2.png")),
    ("subagents/dino-3.png", include_bytes!("../assets/subagents/dino-3.png")),
    ("subagents/fox-0.png", include_bytes!("../assets/subagents/fox-0.png")),
    ("subagents/fox-1.png", include_bytes!("../assets/subagents/fox-1.png")),
    ("subagents/fox-2.png", include_bytes!("../assets/subagents/fox-2.png")),
    ("subagents/fox-3.png", include_bytes!("../assets/subagents/fox-3.png")),
    ("subagents/cat-0.png", include_bytes!("../assets/subagents/cat-0.png")),
    ("subagents/cat-1.png", include_bytes!("../assets/subagents/cat-1.png")),
    ("subagents/cat-2.png", include_bytes!("../assets/subagents/cat-2.png")),
    ("subagents/cat-3.png", include_bytes!("../assets/subagents/cat-3.png")),
    ("subagents/penguin-0.png", include_bytes!("../assets/subagents/penguin-0.png")),
    ("subagents/penguin-1.png", include_bytes!("../assets/subagents/penguin-1.png")),
    ("subagents/penguin-2.png", include_bytes!("../assets/subagents/penguin-2.png")),
    ("subagents/penguin-3.png", include_bytes!("../assets/subagents/penguin-3.png")),
    ("subagents/octopus-0.png", include_bytes!("../assets/subagents/octopus-0.png")),
    ("subagents/octopus-1.png", include_bytes!("../assets/subagents/octopus-1.png")),
    ("subagents/octopus-2.png", include_bytes!("../assets/subagents/octopus-2.png")),
    ("subagents/octopus-3.png", include_bytes!("../assets/subagents/octopus-3.png")),
    ("subagents/owl-0.png", include_bytes!("../assets/subagents/owl-0.png")),
    ("subagents/owl-1.png", include_bytes!("../assets/subagents/owl-1.png")),
    ("subagents/owl-2.png", include_bytes!("../assets/subagents/owl-2.png")),
    ("subagents/owl-3.png", include_bytes!("../assets/subagents/owl-3.png")),
    ("subagents/frog-0.png", include_bytes!("../assets/subagents/frog-0.png")),
    ("subagents/frog-1.png", include_bytes!("../assets/subagents/frog-1.png")),
    ("subagents/frog-2.png", include_bytes!("../assets/subagents/frog-2.png")),
    ("subagents/frog-3.png", include_bytes!("../assets/subagents/frog-3.png")),
    ("subagents/dragon-0.png", include_bytes!("../assets/subagents/dragon-0.png")),
    ("subagents/dragon-1.png", include_bytes!("../assets/subagents/dragon-1.png")),
    ("subagents/dragon-2.png", include_bytes!("../assets/subagents/dragon-2.png")),
    ("subagents/dragon-3.png", include_bytes!("../assets/subagents/dragon-3.png")),
    ("subagents/sheep-0.png", include_bytes!("../assets/subagents/sheep-0.png")),
    ("subagents/sheep-1.png", include_bytes!("../assets/subagents/sheep-1.png")),
    ("subagents/sheep-2.png", include_bytes!("../assets/subagents/sheep-2.png")),
    ("subagents/sheep-3.png", include_bytes!("../assets/subagents/sheep-3.png")),
    ("subagents/firefox-0.png", include_bytes!("../assets/subagents/firefox-0.png")),
    ("subagents/firefox-1.png", include_bytes!("../assets/subagents/firefox-1.png")),
    ("subagents/firefox-2.png", include_bytes!("../assets/subagents/firefox-2.png")),
    ("subagents/firefox-3.png", include_bytes!("../assets/subagents/firefox-3.png")),
    ("subagents/sparkcat-0.png", include_bytes!("../assets/subagents/sparkcat-0.png")),
    ("subagents/sparkcat-1.png", include_bytes!("../assets/subagents/sparkcat-1.png")),
    ("subagents/sparkcat-2.png", include_bytes!("../assets/subagents/sparkcat-2.png")),
    ("subagents/sparkcat-3.png", include_bytes!("../assets/subagents/sparkcat-3.png")),
    ("subagents/turtle-0.png", include_bytes!("../assets/subagents/turtle-0.png")),
    ("subagents/turtle-1.png", include_bytes!("../assets/subagents/turtle-1.png")),
    ("subagents/turtle-2.png", include_bytes!("../assets/subagents/turtle-2.png")),
    ("subagents/turtle-3.png", include_bytes!("../assets/subagents/turtle-3.png")),
    ("subagents/otter-0.png", include_bytes!("../assets/subagents/otter-0.png")),
    ("subagents/otter-1.png", include_bytes!("../assets/subagents/otter-1.png")),
    ("subagents/otter-2.png", include_bytes!("../assets/subagents/otter-2.png")),
    ("subagents/otter-3.png", include_bytes!("../assets/subagents/otter-3.png")),
    ("subagents/bat-0.png", include_bytes!("../assets/subagents/bat-0.png")),
    ("subagents/bat-1.png", include_bytes!("../assets/subagents/bat-1.png")),
    ("subagents/bat-2.png", include_bytes!("../assets/subagents/bat-2.png")),
    ("subagents/bat-3.png", include_bytes!("../assets/subagents/bat-3.png")),
    ("subagents/hedgehog-0.png", include_bytes!("../assets/subagents/hedgehog-0.png")),
    ("subagents/hedgehog-1.png", include_bytes!("../assets/subagents/hedgehog-1.png")),
    ("subagents/hedgehog-2.png", include_bytes!("../assets/subagents/hedgehog-2.png")),
    ("subagents/hedgehog-3.png", include_bytes!("../assets/subagents/hedgehog-3.png")),
    ("subagents/bunny-0.png", include_bytes!("../assets/subagents/bunny-0.png")),
    ("subagents/bunny-1.png", include_bytes!("../assets/subagents/bunny-1.png")),
    ("subagents/bunny-2.png", include_bytes!("../assets/subagents/bunny-2.png")),
    ("subagents/bunny-3.png", include_bytes!("../assets/subagents/bunny-3.png")),
    ("subagents/panda-0.png", include_bytes!("../assets/subagents/panda-0.png")),
    ("subagents/panda-1.png", include_bytes!("../assets/subagents/panda-1.png")),
    ("subagents/panda-2.png", include_bytes!("../assets/subagents/panda-2.png")),
    ("subagents/panda-3.png", include_bytes!("../assets/subagents/panda-3.png")),
    ("subagents/shiba-0.png", include_bytes!("../assets/subagents/shiba-0.png")),
    ("subagents/shiba-1.png", include_bytes!("../assets/subagents/shiba-1.png")),
    ("subagents/shiba-2.png", include_bytes!("../assets/subagents/shiba-2.png")),
    ("subagents/shiba-3.png", include_bytes!("../assets/subagents/shiba-3.png")),
    ("subagents/capybara-0.png", include_bytes!("../assets/subagents/capybara-0.png")),
    ("subagents/capybara-1.png", include_bytes!("../assets/subagents/capybara-1.png")),
    ("subagents/capybara-2.png", include_bytes!("../assets/subagents/capybara-2.png")),
    ("subagents/capybara-3.png", include_bytes!("../assets/subagents/capybara-3.png")),
    ("subagents/duck-0.png", include_bytes!("../assets/subagents/duck-0.png")),
    ("subagents/duck-1.png", include_bytes!("../assets/subagents/duck-1.png")),
    ("subagents/duck-2.png", include_bytes!("../assets/subagents/duck-2.png")),
    ("subagents/duck-3.png", include_bytes!("../assets/subagents/duck-3.png")),
    ("subagents/hamster-0.png", include_bytes!("../assets/subagents/hamster-0.png")),
    ("subagents/hamster-1.png", include_bytes!("../assets/subagents/hamster-1.png")),
    ("subagents/hamster-2.png", include_bytes!("../assets/subagents/hamster-2.png")),
    ("subagents/hamster-3.png", include_bytes!("../assets/subagents/hamster-3.png")),
    ("subagents/seal-0.png", include_bytes!("../assets/subagents/seal-0.png")),
    ("subagents/seal-1.png", include_bytes!("../assets/subagents/seal-1.png")),
    ("subagents/seal-2.png", include_bytes!("../assets/subagents/seal-2.png")),
    ("subagents/seal-3.png", include_bytes!("../assets/subagents/seal-3.png")),
    ("subagents/bee-0.png", include_bytes!("../assets/subagents/bee-0.png")),
    ("subagents/bee-1.png", include_bytes!("../assets/subagents/bee-1.png")),
    ("subagents/bee-2.png", include_bytes!("../assets/subagents/bee-2.png")),
    ("subagents/bee-3.png", include_bytes!("../assets/subagents/bee-3.png")),
    ("subagents/whale-0.png", include_bytes!("../assets/subagents/whale-0.png")),
    ("subagents/whale-1.png", include_bytes!("../assets/subagents/whale-1.png")),
    ("subagents/whale-2.png", include_bytes!("../assets/subagents/whale-2.png")),
    ("subagents/whale-3.png", include_bytes!("../assets/subagents/whale-3.png")),
];

fn subagent_sprite_index(species: usize, frame: usize) -> usize {
    (species % SUBAGENT_SPECIES) * SUBAGENT_FRAMES + (frame % SUBAGENT_FRAMES)
}

/// 按槽位懒解码 24 只 × 4 帧（64×64 像素小怪兽），切换帧零延迟且仅解码实际用到的角色。
pub fn subagent_sprite_image(species: usize, frame: usize) -> Arc<gpui_kit::RenderImage> {
    const TOTAL: usize = SUBAGENT_SPECIES * SUBAGENT_FRAMES;
    static DECODED: [OnceLock<Arc<gpui_kit::RenderImage>>; TOTAL] =
        [const { OnceLock::new() }; TOTAL];
    let idx = subagent_sprite_index(species, frame);
    let (path, bytes) = SUBAGENT_SPRITES[idx];
    Arc::clone(DECODED[idx].get_or_init(|| decode_sprite(path, bytes)))
}

fn decode_sprite(path: &str, bytes: &[u8]) -> Arc<gpui_kit::RenderImage> {
    let mut rgba = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .unwrap_or_else(|err| panic!("内嵌图片解码失败 {path}: {err}"))
        .into_rgba8();
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Arc::new(gpui_kit::RenderImage::new(vec![image::Frame::new(rgba)]))
}

pub fn companion_image(kind: crate::settings::Companion) -> Arc<gpui_kit::RenderImage> {
    use crate::settings::Companion;
    type Cache = OnceLock<Arc<gpui_kit::RenderImage>>;
    static CAT: Cache = Cache::new();
    static PANDA: Cache = Cache::new();
    static BIRD: Cache = Cache::new();
    let (cache, name, bytes): (_, _, &[u8]) = match kind {
        Companion::Cat => (&CAT, "困猫", include_bytes!("../assets/companions/cat.png")),
        Companion::RedPanda => (&PANDA, "小熊猫", include_bytes!("../assets/companions/panda.png")),
        Companion::LongTailedTit => {
            (&BIRD, "长尾山雀", include_bytes!("../assets/companions/bird.png"))
        }
    };
    cache.get_or_init(|| decode_sprite(name, bytes)).clone()
}

pub fn provider_logo_for_url(base_url: &str) -> Option<&'static str> {
    let url = base_url.to_ascii_lowercase();
    [
        ("deepseek.com", "deepseek"),
        ("bigmodel.cn", "zhipu"),
        ("moonshot.cn", "kimi"),
        ("moonshot.ai", "kimi"),
        ("anthropic.com", "anthropic"),
        ("openai.com", "openai"),
        ("openrouter.ai", "openrouter"),
        ("11434", "ollama"),
    ]
    .into_iter()
    .find_map(|(host, id)| url.contains(host).then_some(id))
}

/// 内存里登记的资源。字节装在 `Arc` 里，淘汰就是最后一个引用放手。
struct Entry {
    bytes: Arc<Vec<u8>>,
    last_used: Instant,
}

/// 进程级登记表：名字（去掉前缀）→ 内存字节或「已落到磁盘缓存」。
struct Registry {
    map: HashMap<String, Entry>,
    bytes: usize,
    /// 被预算挤出去、写到磁盘缓存的累计条数与字节（`load` 未命中内存时去那儿找）
    spilled: usize,
    spilled_bytes: usize,
    loads: u64,
    memory_hits: u64,
    disk_hits: u64,
    misses: u64,
    /// 磁盘缓存不可用（建目录失败等）后就不写盘，也不记 spilled
    spill_dir: Option<PathBuf>,
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        Mutex::new(Registry {
            map: HashMap::new(),
            bytes: 0,
            spilled: 0,
            spilled_bytes: 0,
            loads: 0,
            memory_hits: 0,
            disk_hits: 0,
            misses: 0,
            // 建不成（数据目录不可用）就只留内存表，淘汰即丢、重画时按未登记处理
            spill_dir: claudesktop_core::default_data_dir()
                .ok()
                .map(|d| d.join("cache").join("assets")),
        })
    })
}

impl Registry {
    /// 把最久没用的条目写盘、放掉内存，直到回到预算内。写盘失败的条目留在内存里
    /// （宁可超预算也不能把还会被画的资源直接弄丢），标成刚用过后换下一条试。
    fn trim(&mut self) {
        // 测量钩子：同一可执行文件关回收跑基线，对照开回收的内存差异
        if std::env::var_os("CLAUDESKTOP_DISABLE_RECLAIM").is_some() {
            return;
        }
        // 持续写盘失败会把条目重新插回并标成新；最多尝试现有条目一轮，不能在两条之间死循环。
        let mut attempts = self.map.len();
        while self.bytes > REGISTRY_BUDGET && self.map.len() > 1 && attempts > 0 {
            attempts -= 1;
            let Some((name, oldest)) = self
                .map
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(name, e)| (name.clone(), e.last_used))
            else {
                break;
            };
            // 全都一样新（一口气同时插进来的）：不再挤，免得把才登记的那条丢掉
            if Some(oldest) == self.map.values().map(|e| e.last_used).max() {
                break;
            }
            let Some(entry) = self.map.remove(&name) else { break };
            let freed = entry.bytes.len();
            if self.spill(&name, &entry.bytes) {
                self.spilled += 1;
                self.spilled_bytes += freed;
                self.bytes -= freed;
            } else {
                self.map.insert(name, Entry { bytes: entry.bytes, last_used: Instant::now() });
            }
        }
    }

    /// 一份资源写到磁盘缓存。目录建不起来 / 写失败返回 false。
    fn spill(&self, name: &str, bytes: &[u8]) -> bool {
        let Some(dir) = &self.spill_dir else { return false };
        std::fs::create_dir_all(dir).is_ok() && std::fs::write(dir.join(name), bytes).is_ok()
    }

    /// 从磁盘缓存读回（`load` 内存未命中时）。
    fn unspill(&self, name: &str) -> Option<Arc<Vec<u8>>> {
        let dir = self.spill_dir.as_ref()?;
        let bytes = std::fs::read(dir.join(name)).ok()?;
        Some(Arc::new(bytes))
    }
}

/// 登记一张远程或工具图片的原始字节，返回交给 `img()` 的资源名。
///
/// 认不出格式或大到不值得缓存返回 `None`（调用方据此报「读不出来」）。
/// 名字按内容哈希，所以同一张图重复登记是同一个名字、只占一份内存。
pub fn register_image(bytes: &[u8]) -> Option<String> {
    let ext = image_extension(image::guess_format(bytes).ok()?)?;
    // 表里按去掉 `remote/` 前缀的名字存（`load` 也是去掉前缀再查），和公式一样
    let key = format!("{}.{ext}", crate::app::remote_image::hash_bytes(bytes));
    insert(key.clone(), bytes)?;
    Some(format!("{IMAGE_PREFIX}{key}"))
}

/// 只收 gpui 画得出来的格式（别的给个 `None`，让界面说「读不出来」而不是崩）。
fn image_extension(format: image::ImageFormat) -> Option<&'static str> {
    Some(match format {
        image::ImageFormat::Png => "png",
        image::ImageFormat::Jpeg => "jpg",
        image::ImageFormat::Gif => "gif",
        image::ImageFormat::WebP => "webp",
        image::ImageFormat::Bmp => "bmp",
        _ => return None,
    })
}

/// 登记一份公式 SVG（已经登记过的同名只刷新使用时刻）。
///
/// 内存只留一份：同一段公式在整段会话里只占一次（排版缓存命中时哈希也一样）。
pub fn register_math(svg: &str) {
    // 表里按去掉 `math/` 前缀的名字存（`load` 也是去掉前缀再查）
    let name = crate::app::math::hash_of(svg);
    insert(name, svg.as_bytes());
}

/// 登记表里加一条（同名只刷新使用时刻）；`None` 的字节大小不入表。
fn insert(name: String, bytes: &[u8]) -> Option<()> {
    if bytes.len() > ENTRY_MAX {
        return None;
    }
    let mut reg = registry().lock().unwrap();
    let now = Instant::now();
    match reg.map.get_mut(&name) {
        Some(entry) => entry.last_used = now,
        None => {
            // 同名字可能已经被写盘淘汰过：从磁盘读回的份没进表，重新插进来
            reg.bytes += bytes.len();
            reg.map.insert(name, Entry { bytes: Arc::new(bytes.to_vec()), last_used: now });
            reg.trim();
        }
    }
    Some(())
}

/// 资源源：内核和服务商标志查静态表，公式和图片查登记表（内存 → 磁盘缓存），其余转发给 gpui-kit。
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, _, bytes)) = KERNEL_LOGOS.iter().find(|(_, name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        if let Some((_, _, bytes)) = PROVIDER_LOGOS.iter().find(|(_, name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        if let Some((_, _, bytes)) = SIDEBAR_ICONS.iter().find(|(_, name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        if let Some((_, bytes)) = SUBAGENT_SPRITES.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        for prefix in [MATH_PREFIX, IMAGE_PREFIX] {
            if let Some(rest) = path.strip_prefix(prefix) {
                let mut reg = registry().lock().unwrap();
                reg.loads += 1;
                if let Some(entry) = reg.map.get_mut(rest) {
                    entry.last_used = Instant::now();
                    let bytes = Arc::clone(&entry.bytes);
                    reg.memory_hits += 1;
                    return Ok(Some(Cow::Owned(bytes.to_vec())));
                }
                // 内存里没有：可能被预算挤到磁盘缓存了
                if let Some(bytes) = reg.unspill(rest) {
                    reg.disk_hits += 1;
                    reg.bytes += bytes.len();
                    reg.map.insert(
                        rest.to_string(),
                        Entry { bytes: Arc::clone(&bytes), last_used: Instant::now() },
                    );
                    reg.trim();
                    return Ok(Some(Cow::Owned(bytes.to_vec())));
                }
                reg.misses += 1;
                return Ok(None);
            }
        }
        gpui_kit::assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<gpui_kit::SharedString>> {
        if path.trim_end_matches('/') == "kernels" {
            return Ok(KERNEL_LOGOS.iter().map(|(_, name, _)| (*name).into()).collect());
        }
        if path.trim_end_matches('/') == "providers" {
            return Ok(PROVIDER_LOGOS.iter().map(|(_, name, _)| (*name).into()).collect());
        }
        if path.trim_end_matches('/') == "sidebar-icons" {
            return Ok(SIDEBAR_ICONS.iter().map(|(_, name, _)| (*name).into()).collect());
        }
        if path.trim_end_matches('/') == "subagents" {
            return Ok(SUBAGENT_SPRITES.iter().map(|(name, _)| (*name).into()).collect());
        }
        let math = path.starts_with(MATH_PREFIX) || path.trim_end_matches('/') == "math";
        let image = path.starts_with(IMAGE_PREFIX) || path.trim_end_matches('/') == "remote";
        if math || image {
            let reg = registry().lock().unwrap();
            return Ok(reg
                .map
                .keys()
                .filter(|k| k.ends_with(".svg") == math)
                .map(|k| {
                    let prefix = if math { MATH_PREFIX } else { IMAGE_PREFIX };
                    format!("{prefix}{k}").into()
                })
                .collect());
        }
        gpui_kit::assets::AllAssets.list(path)
    }
}

/// 登记表现状（`CLAUDESKTOP_MEM_REPORT` 打点用）。
pub struct RegistryStats {
    pub entries: usize,
    pub bytes: usize,
    pub math_entries: usize,
    pub math_bytes: usize,
    pub image_entries: usize,
    pub image_bytes: usize,
    pub budget: usize,
    pub spilled: usize,
    pub spilled_bytes: usize,
    pub loads: u64,
    pub memory_hits: u64,
    pub disk_hits: u64,
    pub misses: u64,
}

/// 登记表现状：按公式 / 图片拆分的内存条数与字节，以及磁盘溢出和加载计数。
pub fn registry_stats() -> RegistryStats {
    let reg = registry().lock().unwrap();
    let math = reg.map.iter().filter(|(name, _)| name.ends_with(".svg"));
    let (math_entries, math_bytes) =
        math.fold((0, 0), |(entries, bytes), (_, entry)| (entries + 1, bytes + entry.bytes.len()));
    RegistryStats {
        entries: reg.map.len(),
        bytes: reg.bytes,
        math_entries,
        math_bytes,
        image_entries: reg.map.len() - math_entries,
        image_bytes: reg.bytes - math_bytes,
        budget: REGISTRY_BUDGET,
        spilled: reg.spilled,
        spilled_bytes: reg.spilled_bytes,
        loads: reg.loads,
        memory_hits: reg.memory_hits,
        disk_hits: reg.disk_hits,
        misses: reg.misses,
    }
}

pub fn resource_bytes(name: &str) -> Option<Vec<u8>> {
    let key = name.strip_prefix(IMAGE_PREFIX)?;
    let mut reg = registry().lock().unwrap();
    if let Some(entry) = reg.map.get_mut(key) {
        entry.last_used = Instant::now();
        return Some(entry.bytes.to_vec());
    }
    reg.unspill(key).map(|arc| arc.to_vec())
}

/// 一张远程图片已经取回并登记过的字节（`None` = 还没加载 / 加载失败）。
///
/// 「另存为…」写盘要原始字节；画图用 [`crate::app::remote_image::registered_name`]。
pub fn cached(url: &str) -> Option<Vec<u8>> {
    resource_bytes(&crate::app::remote_image::registered_name(url)?)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// tests 并行跑、登记表是进程级的：所有用例串行持这把锁，磁盘缓存换成本用例
    /// 专属的临时目录（不碰真实数据目录）。
    pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

    pub(crate) fn isolated() -> (std::sync::MutexGuard<'static, ()>, PathBuf) {
        let guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir()
            .join(format!("claudesktop-assets-{:016x}", std::process::id() as u64 ^ nanos()));
        let _ = std::fs::remove_dir_all(&dir);
        {
            let mut reg = registry().lock().unwrap();
            reg.map.clear();
            reg.bytes = 0;
            reg.spilled = 0;
            reg.spilled_bytes = 0;
            reg.loads = 0;
            reg.memory_hits = 0;
            reg.disk_hits = 0;
            reg.misses = 0;
            reg.spill_dir = Some(dir.clone());
        }
        (guard, dir)
    }

    fn nanos() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
    }

    #[core::prelude::v1::test]
    fn provider_logos_cover_all_presets() {
        for p in crate::settings::preset_profiles() {
            let id = provider_logo_for_url(&p.base_url).expect(&p.name);
            let path = provider_logo_path(id).expect(id);
            assert!(Assets.load(path).unwrap().is_some(), "{path}");
        }
        assert_eq!(provider_logo_for_url("https://api.example.com/v1"), None);
    }

    #[core::prelude::v1::test]
    fn sidebar_icons_load_and_list() {
        let listed = Assets.list("sidebar-icons").unwrap();
        assert_eq!(listed.len(), SIDEBAR_ICONS.len());
        for (id, expected_path, _) in SIDEBAR_ICONS {
            let path = sidebar_icon_path(id).expect(id);
            assert_eq!(path, *expected_path);
            let bytes = Assets.load(path).unwrap().expect(path);
            let text = std::str::from_utf8(&bytes).expect("valid utf8 svg");
            assert!(text.trim_start().starts_with("<svg"), "{path}");
            assert!(listed.iter().any(|entry| entry.as_ref() == path), "{path}");
        }
        assert_eq!(sidebar_icon_path("nonexistent"), None);
    }

    #[core::prelude::v1::test]
    fn subagent_sprites_load_as_png() {
        let listed = Assets.list("subagents").unwrap();
        assert_eq!(listed.len(), SUBAGENT_SPECIES * SUBAGENT_FRAMES);
        for species in 0..SUBAGENT_SPECIES {
            for frame in 0..SUBAGENT_FRAMES {
                let path = SUBAGENT_SPRITES[subagent_sprite_index(species, frame)].0;
                let bytes = Assets.load(path).unwrap().expect(path);
                assert_eq!(
                    image::guess_format(&bytes).expect(path),
                    image::ImageFormat::Png,
                    "{path}"
                );
                assert!(listed.iter().any(|entry| entry.as_ref() == path), "{path}");
                let decoded = subagent_sprite_image(species, frame);
                assert_eq!(
                    decoded.size(0),
                    gpui_kit::size(gpui_kit::DevicePixels(64), gpui_kit::DevicePixels(64))
                );
            }
        }
        // 越界下标按模数安全回卷
        assert_eq!(
            subagent_sprite_index(SUBAGENT_SPECIES + 1, SUBAGENT_FRAMES + 2),
            subagent_sprite_index(1, 2)
        );
    }

    #[core::prelude::v1::test]
    fn registered_math_svgs_load_by_name() {
        let (_guard, _dir) = isolated();
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"><path d=\"M0 0h1\"/></svg>";
        let name = format!("{MATH_PREFIX}{}", crate::app::math::hash_of(svg));
        assert!(name.starts_with(MATH_PREFIX));
        // 登记之前取不到（画的时候就是空白，不 panic）
        assert!(Assets.load(&name).unwrap().is_none());
        register_math(svg);
        assert_eq!(&*Assets.load(&name).unwrap().unwrap(), svg.as_bytes());
        // 同一份内容登记一次就够，名字不变
        register_math(svg);
        assert_eq!(name, format!("{MATH_PREFIX}{}", crate::app::math::hash_of(svg)));
    }

    #[core::prelude::v1::test]
    fn registered_images_load_by_name() {
        let (_guard, _dir) = isolated();
        // 1×1 的 PNG（gpui 只要能认出格式，登记这一步不解码）
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x2D, 0xB4, 0x00, 0x00,
            0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let name = register_image(png).expect("PNG 认得出来");
        assert!(name.starts_with(IMAGE_PREFIX), "{name}");
        assert_eq!(&*Assets.load(&name).unwrap().unwrap(), png);
        // 列目录给的也是能直接 load 的名字（不重复前缀）
        assert!(Assets.list(IMAGE_PREFIX).unwrap().iter().any(|n| n.as_ref() == name));
        // 同一份字节登记两次是同一个名字（只占一份）
        assert_eq!(register_image(png).as_deref(), Some(name.as_str()));
        // 不是图片的字节给 None，界面据此说「读不出来」
        assert!(register_image(b"<html>nope</html>").is_none());
    }

    #[core::prelude::v1::test]
    fn tool_images_deduplicate_and_serialize_from_the_registry() {
        let (_guard, _dir) = isolated();
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x2D, 0xB4, 0x00, 0x00,
            0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let prompt = claudesktop_core::PromptImage {
            media_type: "image/png".into(),
            data: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png),
        };
        let first = crate::model::thumb_from_prompt_image(&prompt).unwrap();
        let second = crate::model::thumb_from_prompt_image(&prompt).unwrap();
        assert_eq!(first.name, second.name);
        let stats = registry_stats();
        assert_eq!(stats.image_entries, 1);
        assert_eq!(stats.image_bytes, png.len());
        let snapshot = serde_json::to_value(&first).unwrap();
        assert_eq!(snapshot["data"], prompt.data);
        let restored: crate::model::ToolImage = serde_json::from_value(snapshot).unwrap();
        assert_eq!(restored.name, first.name);
        assert_eq!(resource_bytes(&restored.name).as_deref(), Some(png));
    }

    #[core::prelude::v1::test]
    fn oversized_entries_are_refused() {
        let (_guard, _dir) = isolated();
        assert!(register_image(&vec![0u8; ENTRY_MAX + 1]).is_none());
    }

    #[core::prelude::v1::test]
    fn failed_spill_keeps_original_bytes_and_missing_reads_return_none() {
        let (_guard, dir) = isolated();
        std::fs::write(&dir, b"not a directory").unwrap();
        {
            let mut reg = registry().lock().unwrap();
            for (name, tick) in [("one.png", 0), ("two.png", 1)] {
                reg.map.insert(
                    name.into(),
                    Entry {
                        bytes: Arc::new(vec![tick]),
                        last_used: Instant::now()
                            + std::time::Duration::from_millis(u64::from(tick)),
                    },
                );
            }
            reg.bytes = REGISTRY_BUDGET + 1;
            reg.trim();
            assert_eq!(reg.map.len(), 2);
            assert_eq!(reg.bytes, REGISTRY_BUDGET + 1);
            assert_eq!(reg.spilled, 0);
        }
        assert_eq!(resource_bytes("remote/missing.png"), None);
    }

    #[core::prelude::v1::test]
    fn budget_evicts_to_disk_and_loads_back() {
        let (_guard, dir) = isolated();
        // 一张能被认出来的最小 PNG：`register_image` 只认格式不解码，头对就行
        let png_1px: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x2D, 0xB4, 0x00, 0x00,
            0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        // 每份 = 假 PNG 头 + 各不相同的填充，保证内容哈希不同；总 40 份 × 1 MB 一定超预算
        let blob = |i: usize| -> Vec<u8> {
            let mut bytes = png_1px.to_vec();
            bytes.extend(std::iter::repeat_n(i as u8, 1024 * 1024));
            bytes
        };
        let mut names = Vec::new();
        for i in 0..40 {
            let bytes = blob(i);
            let Some(name) = register_image(&bytes) else { panic!("第 {i} 份该登记成功") };
            names.push((name, bytes));
        }
        let stats = registry_stats();
        assert!(
            stats.bytes <= REGISTRY_BUDGET + 1024 * 1024,
            "内存应回到预算附近: {}",
            stats.bytes
        );
        assert!(stats.spilled > 0, "应有条目被挤到磁盘");
        assert!(
            dir.join(names[0].0.strip_prefix(IMAGE_PREFIX).unwrap()).exists(),
            "被挤出的应写进磁盘缓存"
        );
        // 被挤出去的条目名字仍有效：load 从磁盘读回，内容一致
        for (name, bytes) in &names {
            assert_eq!(&*Assets.load(name).unwrap().unwrap(), bytes, "{name} 读回应一致");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
