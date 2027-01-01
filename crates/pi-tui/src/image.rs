//! 终端图片：Kitty / iTerm2 图形协议的编码、尺寸计算、裁剪与元数据登记。
//!
//! 对应 ref `packages/tui/src/terminal-image.ts`（696 行）与
//! `packages/tui/src/components/image.ts`（127 行）。**只做编码与几何**，
//! 渲染接线在 `lib.rs`（图片行）与 `alt_screen.rs`（裁剪/离屏删除）。

use std::sync::Mutex;

/// 支持哪种终端图形协议。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageProtocol {
    /// Kitty graphics protocol（`ESC _ G … ESC \`）。
    Kitty,
    /// iTerm2 inline images（`OSC 1337;File=…`）。
    Iterm2,
}

/// 单元格像素尺寸（ref `defaultCellDimensions = { widthPx: 9, heightPx: 18 }`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellDimensions {
    pub width_px: u32,
    pub height_px: u32,
}

const DEFAULT_CELL: CellDimensions = CellDimensions {
    width_px: 9,
    height_px: 18,
};

static CELL_DIMENSIONS: Mutex<CellDimensions> = Mutex::new(DEFAULT_CELL);

/// 当前单元格像素尺寸（ref `getCellDimensions`）。
#[must_use]
pub fn cell_dimensions() -> CellDimensions {
    CELL_DIMENSIONS
        .lock()
        .map(|guard| *guard)
        .unwrap_or(DEFAULT_CELL)
}

/// 更新单元格像素尺寸（ref `setCellDimensions`；终端应答窗口像素尺寸时调用）。
pub fn set_cell_dimensions(dimensions: CellDimensions) {
    if let Ok(mut guard) = CELL_DIMENSIONS.lock() {
        *guard = dimensions;
    }
}

/// 图片的像素尺寸。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageDimensions {
    pub width_px: u32,
    pub height_px: u32,
}

/// 图片占用的单元格尺寸。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageCellSize {
    pub columns: u32,
    pub rows: u32,
}

/// 已登记的 Kitty 图片元数据（ref `RegisteredKittyImageMetadata`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KittyImageMetadata {
    pub image_id: u32,
    pub columns: u32,
    pub rows: u32,
    pub width_px: u32,
    pub height_px: u32,
    /// 登记代数：同一 image_id 重新登记时 +1（离屏缓存的失效依据）。
    pub transmission_generation: u64,
}

/// 图片行的 Kitty 放置信息（ref `getKittyImagePlacement`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyImagePlacement {
    pub image_id: u32,
    pub transmission_generation: u64,
    pub transmission_bytes: usize,
    pub estimated_decoded_bytes: usize,
    /// 只含放置控制项的 `ESC_G…ESC\` 序列。
    pub sequence: String,
    /// 把整行中的传输序列替换成放置序列后的行。
    pub replacement_line: String,
}

/// 元数据表（ref `kittyImageMetadata`：最多 1000 条，超了删最旧）。
static KITTY_METADATA: Mutex<Vec<KittyImageMetadata>> = Mutex::new(Vec::new());
static KITTY_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

const KITTY_METADATA_LIMIT: usize = 1000;

/// 登记一次 Kitty 图片传输（ref `registerKittyImageMetadata`）。
pub fn register_kitty_metadata(metadata: KittyImageMetadata) {
    let generation = KITTY_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    if let Ok(mut guard) = KITTY_METADATA.lock() {
        guard.retain(|item| item.image_id != metadata.image_id);
        guard.push(KittyImageMetadata {
            transmission_generation: generation,
            ..metadata
        });
        if guard.len() > KITTY_METADATA_LIMIT {
            guard.remove(0);
        }
    }
}

/// 取已登记元数据（按行里的 `i=<id>`；ref `getRegisteredKittyImageMetadata`）。
#[must_use]
pub fn get_kitty_metadata(line: &str) -> Option<KittyImageMetadata> {
    let controls = kitty_controls(line)?;
    let image_id = control_value(controls, "i")?.parse::<u32>().ok()?;
    KITTY_METADATA
        .lock()
        .ok()?
        .iter()
        .rev()
        .find(|item| item.image_id == image_id)
        .copied()
}

/// 行里的 Kitty 控制项（`ESC _ G <controls> ;` 里的 `<controls>`）。
fn kitty_controls(line: &str) -> Option<&str> {
    let start = line.find("\u{1b}_G")?;
    let rest = &line[start + 3..];
    let end = rest.find(';')?;
    Some(&rest[..end])
}

fn control_value<'a>(controls: &'a str, key: &str) -> Option<&'a str> {
    controls.split(',').find_map(|control| {
        let (name, value) = control.split_once('=')?;
        (name == key).then_some(value)
    })
}

/// 是否是图片行（ref `isImageLine`：行首或行内出现 Kitty/iTerm2 序列）。
#[must_use]
pub fn is_image_line(line: &str) -> bool {
    line.contains("\u{1b}_G") || line.contains("\u{1b}]1337;File=")
}

/// 解析行内 Kitty 序列头（ref `tui-main-screen.ts:80-99` 的 `parseKittyImageHeader`）：
/// 返回 `(image ids, 预留行数)`；不是图片行时 `None`。
#[must_use]
pub fn parse_kitty_image_header(line: &str) -> Option<(Vec<u32>, u32)> {
    let sequence_start = line.find("\u{1b}_G")?;
    let params_start = sequence_start + "\u{1b}_G".len();
    let params_end = line[params_start..].find(';')? + params_start;
    let mut ids = Vec::new();
    let mut rows = 1_u32;
    for param in line[params_start..params_end].split(',') {
        let Some((key, value)) = param.split_once('=') else {
            continue;
        };
        let Ok(number) = value.parse::<u64>() else {
            continue;
        };
        if number == 0 || number > u64::from(u32::MAX) {
            continue;
        }
        // `u32::try_from` 后两分支必然成功；`parse` 失败/越界已在上面被过滤。
        let Ok(number) = u32::try_from(number) else {
            continue;
        };
        if key == "i" {
            ids.push(number);
        } else if key == "r" {
            rows = number;
        }
    }
    Some((ids, rows))
}

/// 行内全部 Kitty image id（ref `extractKittyImageIds`）。
#[must_use]
pub fn extract_kitty_image_ids(line: &str) -> Vec<u32> {
    parse_kitty_image_header(line).map_or_else(Vec::new, |(ids, _rows)| ids)
}

/// 行内 Kitty 图片预留行数（ref `extractKittyImageRows`，缺省 1）。
#[must_use]
pub fn extract_kitty_image_rows(line: &str) -> u32 {
    parse_kitty_image_header(line).map_or(1, |(_ids, rows)| rows)
}

/// 删除一批 Kitty 图片（ref `deleteKittyImages`：逐个 `d=I`）。
#[must_use]
pub fn delete_kitty_images(image_ids: &[u32]) -> String {
    let mut buffer = String::new();
    for image_id in image_ids {
        buffer.push_str(&delete_kitty_image(*image_id));
    }
    buffer
}

/// 分配一个 Kitty image id（ref `allocateImageId`：`[1, 0xffffffff]` 随机）。
#[must_use]
pub fn allocate_image_id() -> u32 {
    // 不引入 rand：用时间 + 单调计数混合，避免不同模块实例撞号。
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let counter = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos())
        .unwrap_or(0);
    let mixed = nanos ^ (counter.wrapping_mul(2_654_435_761));
    (mixed % 0xffff_fffe) + 1
}

/// Kitty 图片传输序列（ref `encodeKitty`；每 4096 字节一片，`m=1`/`m=0`）。
#[must_use]
pub fn encode_kitty(
    base64_data: &str,
    columns: Option<u32>,
    rows: Option<u32>,
    image_id: Option<u32>,
    move_cursor: bool,
) -> String {
    const CHUNK_SIZE: usize = 4096;
    let mut params: Vec<String> = vec!["a=T".to_string(), "f=100".to_string(), "q=2".to_string()];
    if !move_cursor {
        params.push("C=1".to_string());
    }
    if let Some(columns) = columns {
        params.push(format!("c={columns}"));
    }
    if let Some(rows) = rows {
        params.push(format!("r={rows}"));
    }
    if let Some(image_id) = image_id {
        params.push(format!("i={image_id}"));
    }
    let joined = params.join(",");
    if base64_data.len() <= CHUNK_SIZE {
        return format!("\u{1b}_G{joined};{base64_data}\u{1b}\\");
    }
    let mut chunks: Vec<String> = Vec::new();
    let mut offset = 0usize;
    let mut first = true;
    while offset < base64_data.len() {
        let end = (offset + CHUNK_SIZE).min(base64_data.len());
        let chunk = &base64_data[offset..end];
        let last = end >= base64_data.len();
        if first {
            chunks.push(format!("\u{1b}_G{joined},m=1;{chunk}\u{1b}\\"));
            first = false;
        } else if last {
            chunks.push(format!("\u{1b}_Gm=0;{chunk}\u{1b}\\"));
        } else {
            chunks.push(format!("\u{1b}_Gm=1;{chunk}\u{1b}\\"));
        }
        offset = end;
    }
    chunks.join("")
}

/// 删除指定 Kitty 图片（连数据一起释放；ref `deleteKittyImage`）。
#[must_use]
pub fn delete_kitty_image(image_id: u32) -> String {
    format!("\u{1b}_Ga=d,d=I,i={image_id},q=2\u{1b}\\")
}

/// 删除全部 Kitty 图片（ref `deleteAllKittyImages`）。
#[must_use]
pub fn delete_all_kitty_images() -> String {
    "\u{1b}_Ga=d,d=A,q=2\u{1b}\\".to_string()
}

/// 删除全部 Kitty 放置、保留已上传数据（ref `deleteAllKittyPlacements`）。
#[must_use]
pub fn delete_all_kitty_placements() -> String {
    "\u{1b}_Ga=d,d=a,q=2\u{1b}\\".to_string()
}

/// iTerm2 inline image 序列（ref `encodeITerm2`）。
#[must_use]
pub fn encode_iterm2(
    base64_data: &str,
    width: Option<u32>,
    name: Option<&str>,
    preserve_aspect_ratio: bool,
) -> String {
    let mut params: Vec<String> = vec![
        "inline=1".to_string(),
        format!("size={}", decoded_len(base64_data)),
    ];
    if let Some(width) = width {
        params.push(format!("width={width}"));
    }
    params.push("height=auto".to_string());
    if let Some(name) = name {
        params.push(format!("name={}", base64_encode(name.as_bytes())));
    }
    if !preserve_aspect_ratio {
        params.push("preserveAspectRatio=0".to_string());
    }
    format!("\u{1b}]1337;File={}:{base64_data}\u{7}", params.join(";"))
}

/// base64 解码后的字节数（ref `Buffer.byteLength(base64Data, "base64")`）。
#[must_use]
pub fn decoded_len(base64_data: &str) -> usize {
    let trimmed = base64_data.trim_end_matches('=');
    trimmed.len() * 3 / 4
}

/// 最小 base64 编码（只用于 iTerm2 的 `name=`，标准字母表 + padding）。
#[must_use]
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// 按 ref 的比例算出图片占几个单元格（`calculateImageCellSize`）。
#[must_use]
pub fn calculate_image_cell_size(
    dimensions: ImageDimensions,
    max_width_cells: u32,
    max_height_cells: Option<u32>,
) -> ImageCellSize {
    let cell = cell_dimensions();
    let max_width = max_width_cells.max(1);
    let max_height = max_height_cells.map(|value| value.max(1));
    let image_width = dimensions.width_px.max(1) as f64;
    let image_height = dimensions.height_px.max(1) as f64;
    let width_scale = (max_width as f64 * cell.width_px as f64) / image_width;
    let height_scale = match max_height {
        None => width_scale,
        Some(max_height) => (max_height as f64 * cell.height_px as f64) / image_height,
    };
    let scale = width_scale.min(height_scale);
    let scaled_width = image_width * scale;
    let scaled_height = image_height * scale;
    let columns = (scaled_width / cell.width_px as f64).ceil() as u32;
    let rows = (scaled_height / cell.height_px as f64).ceil() as u32;
    ImageCellSize {
        columns: columns.clamp(1, max_width),
        rows: match max_height {
            None => rows.max(1),
            Some(max_height) => rows.clamp(1, max_height),
        },
    }
}

/// 目标宽度下的行数（ref `calculateImageRows`）。
#[must_use]
pub fn calculate_image_rows(dimensions: ImageDimensions, target_width_cells: u32) -> u32 {
    calculate_image_cell_size(dimensions, target_width_cells, None).rows
}

/// 从 base64 数据解析图片像素尺寸（ref `getImageDimensions`）。
#[must_use]
pub fn get_image_dimensions(base64_data: &str, mime_type: &str) -> Option<ImageDimensions> {
    let bytes = decode_base64(base64_data)?;
    match mime_type {
        "image/png" => png_dimensions(&bytes),
        "image/jpeg" => jpeg_dimensions(&bytes),
        "image/gif" => gif_dimensions(&bytes),
        "image/webp" => webp_dimensions(&bytes),
        _other => None,
    }
}

/// 标准 base64 解码（忽略空白；`=` 由长度推断）。
#[must_use]
pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut values: Vec<u8> = Vec::with_capacity(text.len() * 3 / 4);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _other => return None,
        };
        values.push(value);
    }
    let mut out = Vec::with_capacity(values.len() * 3 / 4);
    for chunk in values.chunks(4) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let b3 = chunk.get(3).copied().unwrap_or(0) as u32;
        let triple = (b0 << 18) | (b1 << 12) | (b2 << 6) | b3;
        out.push(((triple >> 16) & 0xff) as u8);
        if chunk.len() > 2 {
            out.push(((triple >> 8) & 0xff) as u8);
        }
        if chunk.len() > 3 {
            out.push((triple & 0xff) as u8);
        }
    }
    Some(out)
}

fn png_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 24 || &bytes[..4] != b"\x89PNG" {
        return None;
    }
    Some(ImageDimensions {
        width_px: u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
        height_px: u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
    })
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 2 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return None;
    }
    let mut offset = 2usize;
    while offset + 9 < bytes.len() {
        if bytes[offset] != 0xff {
            offset += 1;
            continue;
        }
        let marker = bytes[offset + 1];
        if (0xc0..=0xc2).contains(&marker) {
            let height = u16::from_be_bytes([bytes[offset + 5], bytes[offset + 6]]);
            let width = u16::from_be_bytes([bytes[offset + 7], bytes[offset + 8]]);
            return Some(ImageDimensions {
                width_px: u32::from(width),
                height_px: u32::from(height),
            });
        }
        if offset + 3 >= bytes.len() {
            return None;
        }
        let length = u16::from_be_bytes([bytes[offset + 2], bytes[offset + 3]]);
        if length < 2 {
            return None;
        }
        offset += 2 + length as usize;
    }
    None
}

fn gif_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 10 {
        return None;
    }
    let signature = &bytes[..6];
    if signature != b"GIF87a" && signature != b"GIF89a" {
        return None;
    }
    Some(ImageDimensions {
        width_px: u32::from(u16::from_le_bytes([bytes[6], bytes[7]])),
        height_px: u32::from(u16::from_le_bytes([bytes[8], bytes[9]])),
    })
}

fn webp_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 30 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    // VP8X（扩展格式）：24 位小端宽高（减 1）。
    if &bytes[12..16] == b"VP8X" {
        let width =
            1 + u32::from(bytes[24]) + (u32::from(bytes[25]) << 8) + (u32::from(bytes[26]) << 16);
        let height =
            1 + u32::from(bytes[27]) + (u32::from(bytes[28]) << 8) + (u32::from(bytes[29]) << 16);
        return Some(ImageDimensions {
            width_px: width,
            height_px: height,
        });
    }
    // VP8 / VP8L：退化到不解析（返回 None，调用方用 800x600 兜底）。
    None
}

/// 一次图片渲染的结果（ref `renderImage` 的返回值）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedImage {
    pub sequence: String,
    pub columns: u32,
    pub rows: u32,
    pub image_id: Option<u32>,
}

/// 按当前能力渲染一张图（ref `renderImage`）。`None` = 无图形能力。
#[must_use]
pub fn render_image(
    base64_data: &str,
    dimensions: ImageDimensions,
    max_width_cells: u32,
    max_height_cells: Option<u32>,
    image_id: Option<u32>,
    preserve_aspect_ratio: bool,
) -> Option<RenderedImage> {
    let protocol = images_protocol()?;
    let size = calculate_image_cell_size(dimensions, max_width_cells, max_height_cells);
    match protocol {
        ImageProtocol::Kitty => {
            if let Some(image_id) = image_id {
                register_kitty_metadata(KittyImageMetadata {
                    image_id,
                    columns: size.columns,
                    rows: size.rows,
                    width_px: dimensions.width_px,
                    height_px: dimensions.height_px,
                    transmission_generation: 0,
                });
            }
            let sequence = encode_kitty(
                base64_data,
                Some(size.columns),
                Some(size.rows),
                image_id,
                false,
            );
            Some(RenderedImage {
                sequence,
                columns: size.columns,
                rows: size.rows,
                image_id,
            })
        }
        ImageProtocol::Iterm2 => Some(RenderedImage {
            sequence: encode_iterm2(base64_data, Some(size.columns), None, preserve_aspect_ratio),
            columns: size.columns,
            rows: size.rows,
            image_id: None,
        }),
    }
}

/// 无图形能力时的文字回退（ref `imageFallback`）：
/// `[Image: <文件名> [mime] [WxH]]`（文件名部分由调用方给出，这里只拼后半段）。
#[must_use]
pub fn image_fallback(
    mime_type: &str,
    dimensions: Option<ImageDimensions>,
    filename: Option<&str>,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(filename) = filename {
        if !filename.is_empty() {
            parts.push(shorten_image_path(filename));
        }
    }
    parts.push(format!("[{mime_type}]"));
    if let Some(dimensions) = dimensions {
        parts.push(format!("{}x{}", dimensions.width_px, dimensions.height_px));
    }
    format!("[Image: {}]", parts.join(" "))
}

fn shorten_image_path(filename: &str) -> String {
    if let Some(home) = std::env::var_os("HOME") {
        let home = home.to_string_lossy();
        if let Some(rest) = filename.strip_prefix(home.as_ref()) {
            return format!("~{rest}");
        }
    }
    filename.to_string()
}

/// 当前终端支持哪种图形协议（`PI_IMAGE_PROTOCOL` 覆盖；与 ref 同一环境链）。
#[must_use]
pub fn images_protocol() -> Option<ImageProtocol> {
    // 设置覆盖优先（ref `settings-manager.ts:1197-1199` 把 `terminal.images` 直接
    // 并进 `detectCapabilities` 的入参，压过环境探测）。
    if let Some(overridden) = crate::capabilities::images_override() {
        return overridden;
    }
    images_protocol_from(|name| std::env::var(name).ok())
}

/// 设置里 `terminal.images` 的写入口（CLI 启动时调用）。
pub fn set_capability_overrides(
    images: Option<Option<ImageProtocol>>,
    hyperlinks: Option<bool>,
    true_color: Option<bool>,
) {
    crate::capabilities::set_overrides(images, hyperlinks, true_color);
}

/// 纯函数版本（便于单测）。
#[must_use]
pub fn images_protocol_from(lookup: impl Fn(&str) -> Option<String>) -> Option<ImageProtocol> {
    let env = |name: &str| {
        lookup(name)
            .map(|value| value.to_lowercase())
            .unwrap_or_default()
    };
    match env("PI_IMAGE_PROTOCOL").as_str() {
        "kitty" => return Some(ImageProtocol::Kitty),
        "iterm2" => return Some(ImageProtocol::Iterm2),
        "none" | "0" => return None,
        _other => {}
    }
    let term_program = env("TERM_PROGRAM");
    let term = env("TERM");
    // tmux/screen 下不启用（ref：`images: null`）。
    if !env("TMUX").is_empty() || term.starts_with("tmux") || term.starts_with("screen") {
        return None;
    }
    if !env("KITTY_WINDOW_ID").is_empty()
        || term_program == "kitty"
        || term_program == "ghostty"
        || term.contains("ghostty")
        || !env("GHOSTTY_RESOURCES_DIR").is_empty()
        || !env("WEZTERM_PANE").is_empty()
        || term_program == "wezterm"
        || term_program == "warpterminal"
        || !env("WARP_SESSION_ID").is_empty()
        || !env("WARP_TERMINAL_SESSION_UUID").is_empty()
    {
        return Some(ImageProtocol::Kitty);
    }
    if !env("ITERM_SESSION_ID").is_empty() || term_program == "iterm.app" {
        return Some(ImageProtocol::Iterm2);
    }
    None
}

/// 解析终端对 `CSI 16 t` 的应答（`ESC [ 6 ; 高 ; 宽 t`，ref `tui.ts:1120-1138`
/// 的 `consumeCellSizeResponse`）。
#[must_use]
pub fn parse_cell_size_report(sequence: &str) -> Option<CellDimensions> {
    let body = sequence.strip_prefix("\u{1b}[6;")?.strip_suffix('t')?;
    let (height, width) = body.split_once(';')?;
    let height: u32 = height.parse().ok()?;
    let width: u32 = width.parse().ok()?;
    if height == 0 || width == 0 {
        return None;
    }
    Some(CellDimensions {
        width_px: width,
        height_px: height,
    })
}

/// 图片行裁剪（ref `cropKittyImageLine`）：按隐藏行数与可见行数
/// 改写 `y=`/`h=`/`r=`，让只露出部分时画的是正确的纵向区间。
#[must_use]
pub fn crop_kitty_image_line(line: &str, hidden_rows: u32, visible_rows: u32) -> String {
    let Some(metadata) = get_kitty_metadata(line) else {
        return line.to_string();
    };
    let Some(start) = line.find("\u{1b}_G") else {
        return line.to_string();
    };
    let Some(controls_end) = line[start..].find(';').map(|offset| start + offset) else {
        return line.to_string();
    };
    if hidden_rows >= metadata.rows || visible_rows == 0 {
        return line.to_string();
    }
    let cropped_rows = visible_rows.min(metadata.rows - hidden_rows);
    if hidden_rows == 0 && cropped_rows == metadata.rows {
        return line.to_string();
    }
    let source_y =
        (u64::from(metadata.height_px) * u64::from(hidden_rows)) / u64::from(metadata.rows);
    let source_end = ((u64::from(metadata.height_px) * u64::from(hidden_rows + cropped_rows))
        + u64::from(metadata.rows)
        - 1)
        / u64::from(metadata.rows);
    let source_height = (u64::from(metadata.height_px)
        .min(source_end)
        .saturating_sub(source_y))
    .max(1);
    let controls = &line[start + 3..controls_end];
    let mut kept: Vec<&str> = controls
        .split(',')
        .filter(|control| {
            let key = control
                .split_once('=')
                .map(|(key, _value)| key)
                .unwrap_or(control);
            !matches!(key, "y" | "h" | "r")
        })
        .collect();
    let appended = format!("y={source_y},h={source_height},r={cropped_rows}");
    let mut joined = kept.join(",");
    if !joined.is_empty() {
        joined.push(',');
    }
    joined.push_str(&appended);
    kept.clear();
    format!("{}{}{}", &line[..start + 3], joined, &line[controls_end..])
}

/// 图片行的放置信息（ref `getKittyImagePlacement`）。
#[must_use]
pub fn get_kitty_placement(line: &str) -> Option<KittyImagePlacement> {
    let metadata = get_kitty_metadata(line)?;
    let start = line.find("\u{1b}_G")?;
    let controls_end = line[start..].find(';').map(|offset| start + offset)?;
    let mut command_start = start;
    let mut controls = &line[start + 3..controls_end];
    let transmission_end = loop {
        let terminator = line[command_start + 3..].find("\u{1b}\\")? + command_start + 3;
        if !controls.split(',').any(|control| control == "m=1") {
            break terminator + 2;
        }
        command_start = terminator + 2;
        if !line[command_start..].starts_with("\u{1b}_G") {
            return None;
        }
        let end = line[command_start..].find(';')? + command_start;
        controls = &line[command_start + 3..end];
    };
    const PLACEMENT_KEYS: [&str; 17] = [
        "i", "p", "x", "y", "w", "h", "X", "Y", "c", "r", "C", "U", "z", "P", "Q", "H", "V",
    ];
    let kept: Vec<&str> = controls
        .split(',')
        .filter(|control| {
            let key = control
                .split_once('=')
                .map(|(key, _value)| key)
                .unwrap_or(control);
            PLACEMENT_KEYS.contains(&key)
        })
        .collect();
    let sequence = format!("\u{1b}_Ga=p,q=2,{}\u{1b}\\", kept.join(","));
    Some(KittyImagePlacement {
        image_id: metadata.image_id,
        transmission_generation: metadata.transmission_generation,
        transmission_bytes: transmission_end - start,
        estimated_decoded_bytes: (metadata.width_px as usize) * (metadata.height_px as usize) * 4,
        replacement_line: format!(
            "{}{}{}",
            &line[..start],
            sequence,
            &line[transmission_end..]
        ),
        sequence,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kitty_encoding_matches_ref_shape() {
        // 单块：`ESC_G a=T,f=100,q=2[,c,r,i];<data> ESC\`
        let encoded = encode_kitty("AAAA", Some(3), Some(2), Some(7), true);
        assert_eq!(encoded, "\u{1b}_Ga=T,f=100,q=2,c=3,r=2,i=7;AAAA\u{1b}\\");
        // `moveCursor=false` ⇒ 多一个 `C=1`（ref `encodeKitty` 的 `options.moveCursor === false`）。
        let pinned = encode_kitty("AAAA", None, None, None, false);
        assert_eq!(pinned, "\u{1b}_Ga=T,f=100,q=2,C=1;AAAA\u{1b}\\");
        // 分块：首块 `m=1`、末块 `m=0`、中间 `m=1`。
        let data = "A".repeat(9000);
        let chunked = encode_kitty(&data, None, None, Some(1), true);
        assert!(chunked.starts_with("\u{1b}_Ga=T,f=100,q=2,i=1,m=1;"));
        assert!(chunked.contains("\u{1b}_Gm=0;"));
        assert_eq!(chunked.matches("\u{1b}_G").count(), 3);
    }

    #[test]
    fn iterm2_encoding_includes_size_and_width() {
        let encoded = encode_iterm2("QUJD", Some(4), Some("a b"), true);
        assert!(encoded.starts_with("\u{1b}]1337;File=inline=1;size=3;width=4;height=auto;"));
        assert!(encoded.contains("name=YSBi"));
        assert!(encoded.ends_with(":QUJD\u{7}"));
        assert!(!encoded.contains("preserveAspectRatio"));
        let no_aspect = encode_iterm2("QUJD", None, None, false);
        assert!(no_aspect.contains("preserveAspectRatio=0"));
    }

    #[test]
    fn cell_size_matches_ref_ratio() {
        // 9x18 单元、图片 90x180、上限 20 列 ⇒ 放大到 20 列 20 行（ref 用 `min(widthScale,
        // heightScale)`，未给高度上限时 heightScale = widthScale ⇒ 等比放大到宽度上限）。
        assert_eq!(
            calculate_image_cell_size(
                ImageDimensions {
                    width_px: 90,
                    height_px: 180
                },
                20,
                None
            ),
            ImageCellSize {
                columns: 20,
                rows: 20
            }
        );
        // 限制宽度 5 ⇒ 5 列、5 行（等比）。
        assert_eq!(
            calculate_image_cell_size(
                ImageDimensions {
                    width_px: 90,
                    height_px: 180
                },
                5,
                None
            ),
            ImageCellSize {
                columns: 5,
                rows: 5
            }
        );
    }

    #[test]
    fn png_dimensions_are_parsed() {
        // 1x1 PNG（fixtures/images/pic-1x1.png）的 base64。
        let base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        assert_eq!(
            get_image_dimensions(base64, "image/png"),
            Some(ImageDimensions {
                width_px: 1,
                height_px: 1
            })
        );
        assert_eq!(decode_base64("QUJD").as_deref(), Some(b"ABC".as_slice()));
        assert_eq!(base64_encode(b"a b"), "YSBi");
    }

    #[test]
    fn crop_rewrites_source_rect() {
        register_kitty_metadata(KittyImageMetadata {
            image_id: 42,
            columns: 2,
            rows: 4,
            width_px: 40,
            height_px: 40,
            transmission_generation: 0,
        });
        let line = "\u{1b}_Ga=T,f=100,q=2,i=42,c=2,r=4;XX\u{1b}\\".to_string();
        // 隐藏 1 行、可见 2 行 ⇒ y=10,h=20,r=2。
        let cropped = crop_kitty_image_line(&line, 1, 2);
        assert!(cropped.contains("y=10,h=20,r=2"), "实际：{cropped:?}");
        // 完全可见 ⇒ 原样。
        assert_eq!(crop_kitty_image_line(&line, 0, 4), line);
        // 行里没有元数据 ⇒ 原样。
        assert_eq!(crop_kitty_image_line("plain", 0, 1), "plain");
    }

    #[test]
    fn placement_keeps_only_placement_controls() {
        register_kitty_metadata(KittyImageMetadata {
            image_id: 43,
            columns: 2,
            rows: 2,
            width_px: 20,
            height_px: 20,
            transmission_generation: 0,
        });
        let line = "\u{1b}_Ga=T,f=100,q=2,i=43,c=2,r=2;XX\u{1b}\\";
        let placement = get_kitty_placement(line).expect("应有放置信息");
        assert_eq!(placement.image_id, 43);
        assert_eq!(placement.sequence, "\u{1b}_Ga=p,q=2,i=43,c=2,r=2\u{1b}\\");
        assert_eq!(placement.replacement_line, placement.sequence);
    }

    #[test]
    fn kitty_image_headers_are_parsed() {
        let line = "\u{1b}_Ga=T,f=100,q=2,i=7,r=5,c=3;AAAA\u{1b}\\";
        assert_eq!(parse_kitty_image_header(line), Some((vec![7], 5)));
        assert_eq!(extract_kitty_image_ids(line), vec![7]);
        assert_eq!(extract_kitty_image_rows(line), 5);
        // 无 `r=` ⇒ 预留 1 行；非图片行 ⇒ None / 空 / 1。
        assert_eq!(extract_kitty_image_rows("\u{1b}_Ga=T,i=9;x\u{1b}\\"), 1);
        assert_eq!(parse_kitty_image_header("plain text"), None);
        assert!(extract_kitty_image_ids("plain text").is_empty());
        assert_eq!(
            delete_kitty_images(&[7, 8]),
            "\u{1b}_Ga=d,d=I,i=7,q=2\u{1b}\\\u{1b}_Ga=d,d=I,i=8,q=2\u{1b}\\"
        );
    }

    #[test]
    fn cell_size_report_is_parsed() {
        assert_eq!(
            parse_cell_size_report("\u{1b}[6;18;9t"),
            Some(CellDimensions {
                width_px: 9,
                height_px: 18
            })
        );
        // 0 视为无效（ref 直接丢弃并返回 `true`，不更新）。
        assert_eq!(parse_cell_size_report("\u{1b}[6;0;9t"), None);
        assert_eq!(parse_cell_size_report("\u{1b}[6;18t"), None);
        assert_eq!(parse_cell_size_report("plain"), None);
    }

    #[test]
    fn protocols_follow_the_ref_environment_chain() {
        let env = |pairs: Vec<(&'static str, String)>| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _value)| *key == name)
                    .map(|(_key, value)| value.clone())
            }
        };
        assert_eq!(
            images_protocol_from(env(vec![("KITTY_WINDOW_ID", "1".into())])),
            Some(ImageProtocol::Kitty)
        );
        assert_eq!(
            images_protocol_from(env(vec![("ITERM_SESSION_ID", "x".into())])),
            Some(ImageProtocol::Iterm2)
        );
        // tmux 下关闭（ref 的 `images: null`）。
        assert_eq!(
            images_protocol_from(env(vec![
                ("TMUX", "/tmp/tmux".into()),
                ("KITTY_WINDOW_ID", "1".into())
            ])),
            None
        );
        assert_eq!(
            images_protocol_from(env(vec![("PI_IMAGE_PROTOCOL", "none".into())])),
            None
        );
    }
}
