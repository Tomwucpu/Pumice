//! Markdown 语义解析、局部修补、查询与行内扫描模块。

pub mod model;
pub mod parse;
pub mod patch;
pub mod query;
pub mod scanners;
pub mod stats;

pub use model::*;
pub use parse::{front_matter_bounds, prefix_boundary};
pub use scanners::EMOJI_CODES;
pub use stats::{DocStats, SelectionStats, count_doc_stats, count_selection_stats};
mod math;
