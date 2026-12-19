mod compat;

// SPEC-21/9C：只共享定点词表和解析规则，读取配置不需要加载搜索引擎。
#[path = "../../../filter_names.rs"]
mod filter_names;

mod pending;
mod schema;
mod store;
mod validate;

pub use pending::{DraftDelays, HuntDelayUpdate, PendingHunt, PendingTid};
pub use schema::{
    HuntConfig, HuntCorrection, HuntDelay, HuntTarget, HuntTrainerProfile, LoopMode, OcrRegion,
    ResolvedOcrRegion, SaveLayout, SaveLayoutDirection, StartPoint, TidConfig, TrainerSave,
    TrainerSaves,
};
pub use store::ConfigStore;
pub use validate::{
    HUNT_REQUEST_REJECTED, STARTER_SPECIES, validate_hunt_species, validate_stat_bounds,
};
