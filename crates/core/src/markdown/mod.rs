//! Markdown 语义解析、局部修补、查询与行内扫描模块。

pub mod emoji;
pub mod html;
pub mod model;
pub mod parse;
pub mod patch;
pub mod query;
pub mod scanners;
pub mod stats;

pub use emoji::{EMOJI_CODES, EMOJI_SEARCH_MAP, is_emoji_code_byte, lookup_emoji, search_emojis};
pub use guard::needs_editing_line_guard;
pub use html::{
    markdown_to_html, markdown_to_html_with_math, slice_to_html, slice_to_html_with_math,
};
pub use model::*;
pub use parse::{front_matter_bounds, prefix_boundary};
pub use stats::{
    DocStats, SelectionStats, count_doc_stats, count_markdown_chars, count_plain_stats,
    count_selection_stats,
};
mod guard;
mod math;
