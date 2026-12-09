use crate::{Rect, StoreError, atomic, invalid};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, VecDeque},
    fs,
    io::{self, Cursor, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// 御三家托管流程的唯一保留配置名，匹配时忽略大小写。
pub const STARTER_ID: &str = "config_starter.json";
const STARTER_REASON: &str =
    "御三家使用固定 NPC 与流程时序。请自行截取眼睛模板，并设置眼睛 ROI 和匹配阈值。";
const MAX_TEMPLATE_EDGE: u32 = 512;
const MAX_PNG_BYTES: u64 = 1_125_000;
const MAX_DRAFTS: usize = 16;
static NEXT_DRAFT: AtomicU64 = AtomicU64::new(1);

/// Seed 配置用途。御三家类型由保留文件名决定。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SeedKind {
    /// 普通测种。
    #[default]
    Normal,
    /// 训练家 ID 测种（含小卡比兽配置）。
    Tid,
    /// 定点流程过场。
    Transition,
    /// 御三家托管流程。
    Starter,
}

/// 托管御三家由后端固定的配置字段，与前端 `locked` 字符串一致。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SeedLock {
    /// NPC 数量。
    Npc,
    /// 高级时序与干扰参数。
    Advanced,
    /// 单宝可梦 NPC 校正模式。
    OnePkNpc,
}

/// Seed 测种时序与 NPC 参数。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SeedAdvanced {
    /// Project_Xs `white_delay`，单位为秒，须为非负有限值。
    pub time_delay: f64,
    /// Project_Xs `advance_delay`，单位为 RNG 帧。
    pub advance_delay: i64,
    /// Project_Xs `advance_delay_2`，单位为 RNG 帧。
    pub advance_delay2: i64,
    /// 时间轴 NPC 参数，保留有符号哨兵值。
    pub timeline_npc: i64,
    /// 宝可梦 NPC 参数。
    pub pokemon_npc: i64,
}

/// 模板原始像素尺寸，形状与 `SeedConfig.templateSize` 相同。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TemplateSize {
    /// 模板宽度（像素）。
    pub w: u32,
    /// 模板高度（像素）。
    pub h: u32,
}

/// 供桌面展示和编辑的 Seed 配置。后端重新计算模板、锁定与引导元数据。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SeedConfig {
    /// 配置文件名，查找时忽略大小写。
    pub id: String,
    /// 生效用途。
    pub kind: SeedKind,
    /// 眼睛范围（源像素）。
    pub roi: Rect,
    /// 匹配阈值 `[0, 1]`。
    pub threshold: f64,
    /// 可读的已保存模板是否存在。
    pub has_template: bool,
    /// 已保存 PNG 的数据 URL。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_url: Option<String>,
    /// 已保存 PNG 的源像素尺寸。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_size: Option<TemplateSize>,
    /// 旧御三家缺少可读模板时为 `true`，宿主应引导截图后再启动。
    pub needs_template_capture: bool,
    /// 干扰 NPC 数量。
    pub npc: u32,
    /// 高级时序与干扰参数。
    pub advanced: SeedAdvanced,
    /// 是否启用 1 PK NPC 校正。
    pub one_pk_npc: bool,
    /// 后端强制锁定字段，保存时忽略传入的列表。
    pub locked: Vec<SeedLock>,
    /// 锁定原因，非托管配置时缺省。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locked_reason: Option<String>,
    /// 使用此配置的任务简述。
    pub used_by: Vec<String>,
}

/// 保存模式。调用方必须选定是否期望目标已经存在。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SaveMode {
    /// 新建文件，目标已存在或使用保留名时报错。
    Create,
    /// 更新已存在的配置，允许写入程序提供的御三家默认配置。
    Update,
}

/// 源画面的三通道 8 位像素排列。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PixelFormat {
    /// 通道顺序为 RGB。
    Rgb24,
    /// 通道顺序为 BGR。
    Bgr24,
}

/// 宿主根据请求的 `frameId` 和 `sourceId` 查到的原始帧。宿主应在交给仓库前校验帧仍有效。
#[derive(Clone, Debug)]
pub struct SourceFrame<'a> {
    /// 来源内的帧编号。
    pub frame_id: u64,
    /// 来源会话标识，换源后应改变标识。
    pub source_id: &'a str,
    /// 源宽（像素）。
    pub width: u32,
    /// 源高（像素）。
    pub height: u32,
    /// 行步长（字节），可含每行尾部填充。
    pub stride: usize,
    /// 内存通道顺序。
    pub format: PixelFormat,
    /// 源像素与行尾填充。
    pub pixels: &'a [u8],
}

/// 已截图但未保存的模板，可供前端原始像素预览。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateDraft {
    /// 进程内唯一草稿标识。被草稿池移除后失效。
    pub draft_id: String,
    /// 原始帧编号。
    pub frame_id: u64,
    /// 原始帧的来源会话。
    pub source_id: String,
    /// 截取范围（源像素）。
    pub rect: Rect,
    /// PNG 数据 URL，未写入磁盘。
    pub url: String,
}

#[derive(Clone)]
struct Image {
    bytes: Vec<u8>,
    size: TemplateSize,
}

impl Image {
    fn url(&self) -> String {
        format!("data:image/png;base64,{}", STANDARD.encode(&self.bytes))
    }
}

/// 纯内存模板草稿池，保留最近 16 个草稿。`SeedStore` 还会按编辑配置隔离。
#[derive(Default)]
pub struct TemplateDraftPool {
    config_key: Option<String>,
    drafts: VecDeque<(String, Image)>,
}

impl TemplateDraftPool {
    /// 丢弃会话内全部草稿和当前编辑对象，无磁盘操作。
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// 取得尚有效的草稿 PNG（源像素），供宿主临时匹配。草稿失效时返回 `None`。
    pub fn png(&self, draft_id: &str) -> Option<&[u8]> {
        self.image(draft_id).map(|image| image.bytes.as_slice())
    }

    /// 登记调用方已验证的 PNG。`rect` 为原始帧中的源像素矩形，尺寸须与 PNG 一致。
    /// 超出池容量时淘汰最旧草稿。无磁盘操作，调用方负责验证和编码像素。
    pub fn insert_png(
        &mut self,
        frame_id: u64,
        source_id: &str,
        rect: Rect,
        bytes: Vec<u8>,
    ) -> TemplateDraft {
        self.insert(
            frame_id,
            source_id,
            rect,
            Image {
                bytes,
                size: TemplateSize {
                    w: rect.w,
                    h: rect.h,
                },
            },
        )
    }

    /// 移除已成功保存的草稿。草稿不存在时无操作。
    pub fn remove(&mut self, id: &str) {
        self.drafts.retain(|(key, _)| key != id);
    }

    fn insert(
        &mut self,
        frame_id: u64,
        source_id: &str,
        rect: Rect,
        image: Image,
    ) -> TemplateDraft {
        let draft_id = NEXT_DRAFT.fetch_add(1, Ordering::Relaxed).to_string();
        let url = image.url();
        if self.drafts.len() == MAX_DRAFTS {
            self.drafts.pop_front();
        }
        self.drafts.push_back((draft_id.clone(), image));
        TemplateDraft {
            draft_id,
            frame_id,
            source_id: source_id.to_owned(),
            rect,
            url,
        }
    }

    fn select(&mut self, key: String) {
        if self.config_key.as_ref() != Some(&key) {
            self.drafts.clear();
            self.config_key = Some(key);
        }
    }

    fn image(&self, draft_id: &str) -> Option<&Image> {
        self.drafts
            .iter()
            .find(|(id, _)| id == draft_id)
            .map(|(_, image)| image)
    }
}

struct SeedRecord {
    config: SeedConfig,
    raw: Map<String, Value>,
    image: Option<Image>,
}

/// `list_seed` 返回的逐文件诊断。列表仍可包含其他可读配置。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SeedDiagnostic {
    /// 读取失败的文件名。
    pub id: String,
    /// 可以直接记录到迁移日志的原因。
    pub message: String,
}

/// 用户数据目录下的 Seed 配置库和一个编辑会话。宿主应通过同一实例串行操作。
pub struct SeedStore {
    root: PathBuf,
    legacy_root: Option<PathBuf>,
    drafts: TemplateDraftPool,
}

impl SeedStore {
    /// 使用应用配置根目录；写入位置为 `seed-config/configs` 和 `seed-config/images`。
    /// `legacy_root` 指向含 `configs/` 的 Project_Xs 根目录，可缺省。构造时无 I/O。
    pub fn new(user_data: impl AsRef<Path>, legacy_root: Option<&Path>) -> Self {
        Self {
            root: user_data.as_ref().join("seed-config"),
            legacy_root: legacy_root.map(Path::to_path_buf),
            drafts: TemplateDraftPool::default(),
        }
    }

    /// 按名称读取当前生效配置。用户文件优先，御三家无文件时返回带截图引导的默认配置。
    /// 无法找到其他配置时返回 `None`，格式或 I/O 错误返回 `Err`。
    pub fn get(&self, id: &str) -> Result<Option<SeedConfig>, StoreError> {
        Ok(self.record(&config_key(id)?)?.map(|record| record.config))
    }

    /// 列出已识别的 Seed 配置与逐文件诊断。目录读取失败返回错误，坏配置不会隐藏其他条目。
    pub fn list_seed(&self) -> Result<(Vec<SeedConfig>, Vec<SeedDiagnostic>), StoreError> {
        let mut keys = BTreeSet::from([STARTER_ID.to_owned()]);
        for root in self.roots() {
            for entry in entries(&root.join("configs"))? {
                if entry.file_type()?.is_file()
                    && let Some(name) = entry.file_name().to_str()
                    && let Ok(key) = config_key(name)
                {
                    keys.insert(key);
                }
            }
        }
        let mut configs = Vec::new();
        let mut diagnostics = Vec::new();
        for id in keys {
            match self.get(&id) {
                Ok(Some(config)) => configs.push(config),
                Ok(None) => {}
                Err(error) => diagnostics.push(SeedDiagnostic {
                    id,
                    message: error.to_string(),
                }),
            }
        }
        Ok((configs, diagnostics))
    }

    /// 切换当前编辑配置，`None` 表示退出编辑。切换对象会使已截草稿失效。
    /// 合法但尚不存在的文件名可作为新建配置的会话目标。名称无效时返回错误且保留当前会话。
    pub fn select_config(&mut self, id: Option<&str>) -> Result<(), StoreError> {
        match id {
            Some(id) => self.drafts.select(config_key(id)?),
            None => self.drafts.clear(),
        }
        Ok(())
    }

    /// 只读取得内存草稿池，用于匹配预览。
    pub fn drafts(&self) -> &TemplateDraftPool {
        &self.drafts
    }

    /// 从经宿主校验的原始帧截图并生成草稿。矩形单位为源像素，宽高必须为 `2..=512`。
    /// 当前编辑对象切换时清除旧草稿。帧、像素格式或矩形不合法时返回错误，无文件写入。
    pub fn capture_template(
        &mut self,
        config_id: &str,
        frame: &SourceFrame<'_>,
        rect: Rect,
    ) -> Result<TemplateDraft, StoreError> {
        let key = config_key(config_id)?;
        let image = crop_png(frame, rect)?;
        self.drafts.select(key);
        Ok(self
            .drafts
            .insert(frame.frame_id, frame.source_id, rect, image))
    }

    /// 保存兼容 Project_Xs 的 JSON，并返回生效配置。模板来源依次为草稿、显式复制源、旧模板。
    /// 更新时草稿必须属于目标配置。新建允许从当前编辑对象派生副本。御三家锁由保留文件名强制执行。
    /// 写入失败时旧配置仍可使用，草稿可重试。若模板已成功发布，其内容寻址文件可由重试复用。
    pub fn save_seed(
        &mut self,
        config: &SeedConfig,
        mode: SaveMode,
        template_draft_id: Option<&str>,
        copy_template_from: Option<&str>,
    ) -> Result<SeedConfig, StoreError> {
        let key = config_key(&config.id)?;
        let previous = self.record(&key)?;
        match (mode, previous.as_ref()) {
            (SaveMode::Create, Some(_)) => {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "配置已存在。").into());
            }
            (SaveMode::Update, None) => {
                return Err(io::Error::new(io::ErrorKind::NotFound, "找不到要更新的配置。").into());
            }
            _ => {}
        }
        validate_roi(config.roi, config.threshold)?;
        let starter = key == STARTER_ID;
        if !starter && config.kind == SeedKind::Starter {
            return Err(invalid("御三家类型仅能使用保留配置名。"));
        }
        // SPEC-03: 普通和过场的时间延迟以非负有限秒数保存，御三家的锁定值由内置配置提供。
        if !starter
            && !(config.advanced.time_delay >= 0.0 && config.advanced.time_delay.is_finite())
        {
            return Err(invalid("时间延迟必须为非负有限秒数。"));
        }

        // 草稿最高优先级，只有未提交草稿时才解析复制源。
        let copied = if template_draft_id.is_none() {
            copy_template_from
                .map(|source| {
                    self.record(&config_key(source)?)?
                        .ok_or_else(|| invalid("找不到要复制模板的配置。"))
                })
                .transpose()?
        } else {
            None
        };
        let image = if let Some(draft) = template_draft_id {
            if mode == SaveMode::Update && self.drafts.config_key.as_deref() != Some(&key) {
                return Err(invalid("草稿不属于要更新的配置，请重新截图。"));
            }
            Some(
                self.drafts
                    .image(draft)
                    .ok_or_else(|| invalid("模板草稿已失效，请重新截图。"))?,
            )
        } else if let Some(source) = &copied {
            source.image.as_ref()
        } else {
            previous.as_ref().and_then(|record| record.image.as_ref())
        };

        let id = previous
            .as_ref()
            .map_or(config.id.trim(), |record| record.config.id.as_str());
        let source = previous.as_ref().or(copied.as_ref());
        let mut raw = if starter {
            Map::new()
        } else {
            source.map_or_else(Map::new, |record| record.raw.clone())
        };
        if starter {
            raw.insert("view".into(), json!(rect_array(config.roi)));
            raw.insert("thresh".into(), json!(config.threshold));
        } else {
            store_fields(&mut raw, config)?;
        }
        if let Some(image) = image {
            let filename = self.install_image(image)?;
            raw.insert("image".into(), json!(format!("../images/{filename}")));
        } else if !starter && (copied.is_some() || !raw.contains_key("image")) {
            raw.insert("image".into(), json!(""));
        }
        let config = visible(id, &raw, image)?;
        atomic::write_json(
            &self.root.join("configs").join(id),
            &raw,
            mode == SaveMode::Create,
        )?;
        self.drafts.clear();
        Ok(config)
    }

    fn roots(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.root.as_path()).chain(self.legacy_root.as_deref())
    }

    fn record(&self, key: &str) -> Result<Option<SeedRecord>, StoreError> {
        for root in self.roots() {
            if let Some(path) = find_file(&root.join("configs"), key)? {
                let id = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .expect("已通过 Unicode 文件名校验");
                let Some(raw) = atomic::read_json::<Map<String, Value>>(&path)? else {
                    continue;
                };
                let image = self.load_image(root, &path, &raw);
                let config = visible(id, &raw, image.as_ref())?;
                return Ok(Some(SeedRecord { config, raw, image }));
            }
        }
        if key == STARTER_ID {
            let raw = Map::from_iter([
                ("view".to_owned(), json!([846, 398, 236, 118])),
                ("thresh".to_owned(), json!(0.78)),
            ]);
            return Ok(Some(SeedRecord {
                config: visible(key, &raw, None)?,
                raw,
                image: None,
            }));
        }
        Ok(None)
    }

    fn load_image(&self, root: &Path, path: &Path, raw: &Map<String, Value>) -> Option<Image> {
        let name = raw.get("image")?.as_str()?.trim();
        if name.is_empty() {
            return None;
        }
        let image_path = Path::new(name);
        // Project_Xs 的 ./images 相对于项目根。新写入的 ../images 相对于配置文件。
        // 所有读取经真实路径验证，防止外部配置通过绝对路径或链接读取应用目录之外的文件。
        let mut candidates = vec![
            (root, root.join(image_path)),
            (root, path.parent()?.join(image_path)),
        ];
        if root == self.root
            && let Some(legacy_root) = self.legacy_root.as_deref()
        {
            candidates.push((legacy_root, legacy_root.join(image_path)));
            candidates.push((legacy_root, legacy_root.join("configs").join(image_path)));
        }
        candidates.into_iter().find_map(|(allowed, candidate)| {
            let root = allowed.canonicalize().ok()?;
            let path = candidate.canonicalize().ok()?;
            if !path.starts_with(&root) {
                return None;
            }
            let bytes = read_png(&path).ok()?;
            if allowed == self.root && path.parent() == Some(root.join("images").as_path()) {
                let stem = path.file_stem()?.to_str()?;
                // 兼容手工导入的传统图片名。哈希格式文件始终校验内容。
                if stem.len() == 64
                    && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
                    && !stem.eq_ignore_ascii_case(&sha256(&bytes))
                {
                    return None;
                }
            }
            let size = png_size(&bytes).ok()?;
            Some(Image { bytes, size })
        })
    }

    fn install_image(&self, image: &Image) -> Result<String, StoreError> {
        let filename = format!("{}.png", sha256(&image.bytes));
        let path = self.root.join("images").join(&filename);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => validate_installed_image(&path, &metadata, image)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match atomic::write(&path, &image.bytes, true) {
                    Ok(()) => {}
                    // 若检查之后已有相同内容发布，复用它，不覆盖先前的文件。
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        validate_installed_image(&path, &fs::symlink_metadata(&path)?, image)?;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Err(error) => return Err(error.into()),
        }
        Ok(filename)
    }
}

fn validate_installed_image(
    path: &Path,
    metadata: &fs::Metadata,
    image: &Image,
) -> Result<(), StoreError> {
    if !metadata.is_file() || read_png(path)? != image.bytes {
        return Err(invalid("已有的 SHA-256 模板内容不匹配。"));
    }
    Ok(())
}

fn entries(dir: &Path) -> io::Result<Vec<fs::DirEntry>> {
    match fs::read_dir(dir) {
        Ok(entries) => entries.collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

fn find_file(dir: &Path, key: &str) -> Result<Option<PathBuf>, StoreError> {
    let mut paths = Vec::new();
    for entry in entries(dir)? {
        if entry.file_type()?.is_file()
            && let Some(name) = entry.file_name().to_str()
            && config_key(name).is_ok_and(|actual| actual == key)
        {
            paths.push(entry.path());
        }
    }
    if paths.len() > 1 {
        return Err(invalid(format!("存在多个同名 Seed 配置 {key}。")));
    }
    Ok(paths.pop())
}

fn config_key(id: &str) -> Result<String, StoreError> {
    let id = id.trim().to_lowercase();
    let stem = id
        .strip_suffix(".json")
        .ok_or_else(|| invalid("配置名必须以 .json 结尾。"))?;
    let first = stem.split('.').next().unwrap_or_default();
    let reserved = matches!(first, "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].into_iter().any(|prefix| {
            first.strip_prefix(prefix).is_some_and(|suffix| {
                "123456789¹²³"
                    .chars()
                    .any(|number| suffix == number.to_string())
            })
        });
    if stem.is_empty()
        || stem.chars().count() > 120
        || reserved
        || !stem
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.'))
    {
        return Err(invalid(
            "配置名仅允许字母、汉字、数字及 - _ .，并须避开系统保留名。",
        ));
    }
    Ok(id)
}

fn field<T: DeserializeOwned>(
    raw: &Map<String, Value>,
    name: &str,
) -> Result<Option<T>, StoreError> {
    raw.get(name)
        .filter(|value| !value.is_null())
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()
        .map_err(StoreError::from)
}

fn rectangle(array: [u32; 4]) -> Rect {
    let [x, y, w, h] = array;
    Rect { x, y, w, h }
}

fn rect_array(Rect { x, y, w, h }: Rect) -> [u32; 4] {
    [x, y, w, h]
}

fn validate_roi(roi: Rect, threshold: f64) -> Result<(), StoreError> {
    if !roi.fits(u32::MAX, u32::MAX) {
        return Err(invalid("眼睛 ROI 需要非负坐标及正宽高。"));
    }
    if !(0.0..=1.0).contains(&threshold) {
        return Err(invalid("眼睛匹配阈值须在 [0, 1] 内。"));
    }
    Ok(())
}

fn visible(
    id: &str,
    raw: &Map<String, Value>,
    image: Option<&Image>,
) -> Result<SeedConfig, StoreError> {
    let key = config_key(id)?;
    let starter = key == STARTER_ID;
    let kind = if starter {
        SeedKind::Starter
    } else {
        match raw.get("desktop_kind").and_then(Value::as_str) {
            Some("normal") => SeedKind::Normal,
            Some("tid") => SeedKind::Tid,
            Some("transition") => SeedKind::Transition,
            _ if has_prefix(&key, "config_munchlax") || has_prefix(&key, "config_tid") => {
                SeedKind::Tid
            }
            _ if has_prefix(&key, "config_starter_room")
                || has_prefix(&key, "config_transition") =>
            {
                SeedKind::Transition
            }
            _ => SeedKind::Normal,
        }
    };
    let mut roi =
        rectangle(field(raw, "view")?.ok_or_else(|| invalid("配置缺少 Project_Xs view 矩形。"))?);
    if let Some(array) = field(raw, "crop")? {
        let crop = rectangle(array);
        if crop.w > 0 && crop.h > 0 {
            roi.x = roi
                .x
                .checked_add(crop.x)
                .ok_or_else(|| invalid("眼睛 ROI 横坐标溢出。"))?;
            roi.y = roi
                .y
                .checked_add(crop.y)
                .ok_or_else(|| invalid("眼睛 ROI 纵坐标溢出。"))?;
        }
    }
    let threshold = field(raw, "thresh")?.unwrap_or(0.9);
    validate_roi(roi, threshold)?;
    let (advanced, npc, one_pk_npc) = if starter {
        (
            SeedAdvanced {
                time_delay: 0.0,
                advance_delay: 41,
                advance_delay2: 48,
                timeline_npc: -1,
                pokemon_npc: 2,
            },
            1,
            false,
        )
    } else {
        let advanced = SeedAdvanced {
            time_delay: field(raw, "white_delay")?.unwrap_or_default(),
            advance_delay: field(raw, "advance_delay")?.unwrap_or_default(),
            advance_delay2: field(raw, "advance_delay_2")?.unwrap_or_default(),
            timeline_npc: field(raw, "timeline_npc")?.unwrap_or_default(),
            pokemon_npc: field(raw, "pokemon_npc")?.unwrap_or_default(),
        };
        if advanced.time_delay < 0.0 {
            return Err(invalid("时间延迟必须为非负秒数。"));
        }
        (
            advanced,
            field(raw, "npc")?.unwrap_or_default(),
            field(raw, "reident_1_pk_npc")?.unwrap_or_default(),
        )
    };
    let tasks: &[&str] = match kind {
        SeedKind::Starter => &["御三家全自动"],
        SeedKind::Tid => &["TID 乱数"],
        SeedKind::Transition => &["定点乱数 · 过场"],
        SeedKind::Normal if key == "config_cave.json" => &["定点乱数", "手动测种"],
        SeedKind::Normal => &[],
    };
    Ok(SeedConfig {
        id: id.to_owned(),
        kind,
        roi,
        threshold,
        has_template: image.is_some(),
        template_url: image.map(Image::url),
        template_size: image.map(|image| image.size),
        needs_template_capture: starter && image.is_none(),
        npc,
        advanced,
        one_pk_npc,
        locked: if starter {
            vec![SeedLock::Npc, SeedLock::Advanced, SeedLock::OnePkNpc]
        } else {
            Vec::new()
        },
        locked_reason: starter.then(|| STARTER_REASON.to_owned()),
        used_by: tasks.iter().map(|task| (*task).to_owned()).collect(),
    })
}

fn has_prefix(key: &str, prefix: &str) -> bool {
    key.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with(['_', '.']))
}

fn store_fields(raw: &mut Map<String, Value>, config: &SeedConfig) -> Result<(), StoreError> {
    let crop = rectangle(field(raw, "crop")?.unwrap_or_default());
    let mut roi = config.roi;
    if let (Some(x), Some(y)) = (roi.x.checked_sub(crop.x), roi.y.checked_sub(crop.y))
        && (Rect { x, y, ..roi }).fits(crop.w, crop.h)
    {
        roi.x = x;
        roi.y = y;
    } else {
        raw.insert("crop".into(), json!([0, 0, 0, 0]));
    }
    raw.extend([
        ("view".to_owned(), json!(rect_array(roi))),
        ("thresh".to_owned(), json!(config.threshold)),
        ("white_delay".to_owned(), json!(config.advanced.time_delay)),
        (
            "advance_delay".to_owned(),
            json!(config.advanced.advance_delay),
        ),
        (
            "advance_delay_2".to_owned(),
            json!(config.advanced.advance_delay2),
        ),
        (
            "timeline_npc".to_owned(),
            json!(config.advanced.timeline_npc),
        ),
        ("pokemon_npc".to_owned(), json!(config.advanced.pokemon_npc)),
        ("npc".to_owned(), json!(config.npc)),
        ("reident_1_pk_npc".to_owned(), json!(config.one_pk_npc)),
    ]);
    if raw.contains_key("desktop_kind") || visible(&config.id, raw, None)?.kind != config.kind {
        raw.insert("desktop_kind".into(), serde_json::to_value(config.kind)?);
    }
    Ok(())
}

fn crop_png(frame: &SourceFrame<'_>, rect: Rect) -> Result<Image, StoreError> {
    if !(2..=MAX_TEMPLATE_EDGE).contains(&rect.w)
        || !(2..=MAX_TEMPLATE_EDGE).contains(&rect.h)
        || !rect.fits(frame.width, frame.height)
    {
        return Err(invalid("截图范围须完全在画面内，宽和高均为 2–512 像素。"));
    }
    let row_bytes = (frame.width as usize).checked_mul(3);
    let required = (frame.height as usize).checked_mul(frame.stride);
    if frame.source_id.is_empty()
        || row_bytes.is_none_or(|width| width > frame.stride)
        || required.is_none_or(|size| size > frame.pixels.len())
    {
        return Err(invalid("原始画面失效或像素布局无效，请换用最新帧。"));
    }
    let mut rgb = Vec::with_capacity(rect.w as usize * rect.h as usize * 3);
    for row in rect.y..rect.y + rect.h {
        let start = row as usize * frame.stride + rect.x as usize * 3;
        let bytes = &frame.pixels[start..start + rect.w as usize * 3];
        match frame.format {
            PixelFormat::Rgb24 => rgb.extend_from_slice(bytes),
            PixelFormat::Bgr24 => {
                for color in bytes.chunks_exact(3) {
                    rgb.extend_from_slice(&[color[2], color[1], color[0]]);
                }
            }
        }
    }
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, rect.w, rect.h);
    encoder.set_color(png::ColorType::Rgb);
    let error = |err| invalid(format!("生成眼睛模板 PNG 失败：{err}"));
    let mut writer = encoder.write_header().map_err(error)?;
    writer.write_image_data(&rgb).map_err(error)?;
    writer.finish().map_err(error)?;
    Ok(Image {
        bytes,
        size: TemplateSize {
            w: rect.w,
            h: rect.h,
        },
    })
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn read_png(path: &Path) -> io::Result<Vec<u8>> {
    let file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_PNG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_PNG_BYTES as usize {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "PNG 模板过大。"));
    }
    Ok(bytes)
}

fn png_size(bytes: &[u8]) -> Result<TemplateSize, StoreError> {
    let error = |err| invalid(format!("眼睛模板 PNG 无效：{err}"));
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    let header = decoder.read_header_info().map_err(error)?;
    let (w, h) = (header.width, header.height);
    if !(2..=MAX_TEMPLATE_EDGE).contains(&w) || !(2..=MAX_TEMPLATE_EDGE).contains(&h) {
        return Err(invalid("眼睛模板尺寸须为 2–512 像素。"));
    }
    let mut reader = decoder.read_info().map_err(error)?;
    let mut pixels = vec![
        0;
        reader
            .output_buffer_size()
            .ok_or_else(|| invalid("眼睛模板像素容量无效。"))?
    ];
    reader.next_frame(&mut pixels).map_err(error)?;
    reader.finish().map_err(error)?;
    Ok(TemplateSize { w, h })
}
