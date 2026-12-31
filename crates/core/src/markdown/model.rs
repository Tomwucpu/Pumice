//! Markdown 解析模型与索引数据结构。

use std::ops::Range;

use crate::blocks::AlertKind;

pub type Span = Range<usize>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Heading(u8),
    Underline,
    /// 行内 HTML 显式前景色（按 `0xRRGGBBAA` 编码）。
    HtmlTextColor(u32),
    /// 行内 HTML 显式背景色（按 `0xRRGGBBAA` 编码）。
    HtmlBackground(u32),
    Keyboard,
    Math,
    Strong,
    Emphasis,
    Code,
    Strike,
    Link,
    Quote,
    Bullet,
    Task(bool),
    Rule,
    /// `==高亮==`：pulldown-cmark 没有该扩展，由本地扫描补齐。
    Highlight,
    /// 脚注引用 `[^1]`，渲染成强调色小标。
    Footnote,
    Superscript,
    Subscript,
    /// `<small>` 缩小字号语义标签。
    Small,
    /// `<big>` 放大字号语义标签。
    Big,
    /// `<abbr>` 缩写语义标签（带虚线下划线与悬停 `title` 提示）。
    Abbr,
    /// `<ruby>` 东亚注音标签。
    Ruby,
    /// YAML front matter 正文，渲染层按紧凑等宽块显示。
    FrontMatter,
}

/// 「源文里是转义/实体，显示时替换成解码后的字符」的映射。
///
/// 保留完整源区间，供实时预览折叠或就地展开编辑。实体的解码文本可能含多个码点。
#[derive(Clone, Debug)]
pub struct Replacement {
    pub range: Span,
    pub text: String,
    /// 为 `true` 时表示 `<br>` / `<br/>` / `<br />` 行内硬换行标签。
    pub line_break: bool,
}

/// Markdown 硬换行的行尾写法。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardBreakKind {
    Spaces,
    Backslash,
    OtherWhitespace,
}

#[derive(Clone, Debug)]
pub struct Mark {
    pub owner: Span,
    pub token: Span,
    /// `#`、`>`、列表与硬换行尾缀等属于块级标记。空格硬换行的尾缀保留可编辑宽度，
    /// 其余块级标记由各块的实时投影规则决定是否显示。
    pub block: bool,
    /// 仅解析器实际产生硬换行事件时存在，`owner` 包含换行符。
    pub hard_break: Option<HardBreakKind>,
}

#[derive(Clone, Debug)]
pub struct Styled {
    pub range: Span,
    pub style: Style,
}

#[derive(Clone, Debug)]
pub struct Heading {
    pub range: Span,
    pub level: u8,
    pub title: String,
    /// Setext 标题（`标题\n===`）的下划线行；ATX 标题为 `None`。
    pub underline: Option<Span>,
}

/// 图片显式缩放倍率安全上下界（1% ~ 1000%，对齐 Typora 兼容档）。
pub const IMAGE_ZOOM_MIN: f32 = 0.01;
pub const IMAGE_ZOOM_MAX: f32 = 10.0;
pub const IMAGE_ZOOM_MIN_PERCENT: u16 = 1;
pub const IMAGE_ZOOM_MAX_PERCENT: u16 = 1000;
/// 图片显式 width / height 属性解析安全上下界（逻辑像素）。
pub const IMAGE_DIM_MIN_PX: f32 = 1.0;
pub const IMAGE_DIM_MAX_PX: f32 = 4096.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PictureSizing {
    /// `style="zoom: 50%"` 或 `zoom: 0.5` 解析后的缩放倍率。
    pub zoom: Option<f32>,
    /// `width` 属性或 `style="width: ...px"` 指定的显示宽度（像素）。
    pub width: Option<f32>,
    /// `height` 属性或 `style="height: ...px"` 指定的显示高度（像素）。
    pub height: Option<f32>,
}

#[derive(Clone, Debug)]
pub struct Picture {
    pub range: Span,
    pub target: String,
    pub alt: String,
    /// 独占一行的图片按块级排版（居中、限宽）；与文字同行的按行内排版。
    pub block: bool,
    pub sizing: PictureSizing,
}

impl Picture {
    /// 提取点击图片后应当选中的可编辑属性区间（Markdown 为 alt，HTML `<img>` 为 alt 或 src）。
    pub fn alt_range(&self, source: &str) -> Option<Span> {
        if let Some(label) = source.strip_prefix('!') {
            let end = super::parse::link_label_end(label)?;
            return Some(self.range.start + 2..self.range.start + 1 + end);
        }
        if source.starts_with('<') {
            return super::parse::html_img_focus_range(source)
                .map(|r| self.range.start + r.start..self.range.start + r.end)
                .or_else(|| Some(self.range.start..self.range.end));
        }
        None
    }
}

/// 链接（含自动链接与引用式链接）的源文范围与目标地址。
///
/// 渲染层需要它做三件事：Ctrl+点击打开、悬停提示 URL、编辑态把 URL 弱化。
#[derive(Clone, Debug)]
pub struct Link {
    pub range: Span,
    pub target: String,
    pub label: String,
    /// 行内链接目标的源码字节范围，不含尖括号或 title。
    pub destination: Option<Span>,
}

#[derive(Clone, Debug)]
pub struct Task {
    pub range: Span,
    pub checked: bool,
}

/// 围栏代码块与缩进代码块元数据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeBlock {
    pub range: Span,
    pub fenced: bool,
    pub language: Option<String>,
    /// 开围栏整行（不含行尾换行符），如 ```` ```rust ````。缩进代码块为空范围。
    pub open_line: Span,
    /// 开围栏可编辑语言区间（紧随定界符后到开围栏行尾）。
    pub info_span: Span,
    /// 代码正文字节区间（开围栏换行之后到闭围栏行首之前；未闭合时到 `range.end`）。
    pub content: Span,
    /// 闭围栏整行（不含行尾换行符）；未闭合或缩进代码块为 `None`。
    pub close_line: Option<Span>,
}

impl CodeBlock {
    /// 是否为 Typora 风格的 ` ```math ` 块级公式围栏（仅匹配 `math`，大小写不敏感）。
    pub fn is_math_fence(&self) -> bool {
        self.fenced
            && self
                .language
                .as_deref()
                .is_some_and(|lang| lang.eq_ignore_ascii_case("math"))
    }

    /// 结合「代码块公式」开关判断是否为块级公式围栏。
    pub fn is_math_fence_with(&self, enabled: bool) -> bool {
        enabled && self.is_math_fence()
    }

    /// 判断源码中是否只有一行空正文；容器前缀由 Markdown 的语法标记单独处理。
    pub fn is_single_empty(&self, text: &str) -> bool {
        text.get(self.content.clone())
            .is_some_and(|s| matches!(s, "" | "\n" | "\r\n"))
    }

    /// 返回代码块正文最后一个可编辑位置（不含闭围栏前的末尾换行符）。
    pub fn editable_content_end(&self, text: &str) -> usize {
        let Some(content) = text.get(self.content.clone()) else {
            return self.content.start;
        };
        self.content.start
            + content
                .strip_suffix("\r\n")
                .or_else(|| content.strip_suffix('\n'))
                .unwrap_or(content)
                .len()
    }
}

/// 孤立未闭合或编辑期被守护的围栏行（如 ```` ```rust ````、`~~~`、`···`），
/// 渲染层据此做柔化灰显与语言联想，解析层确保其不吞并下文也不触发内联代码样式。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingFence {
    /// 整行范围（不含行尾 `\r`/`\n`）。
    pub line: Span,
    /// 围栏定界符范围（如 ```` ``` ```` / `~~~` / `···`）。
    pub fence: Span,
    /// 围栏后的语言/信息区间（到行尾，不含 `\r`/`\n`）。
    pub info: Span,
    /// 围栏字符（`` '`' `` / `'~'` / `'·'`）。
    pub fence_char: char,
}

/// 列表项的行首标记，渲染层据此画固定宽度的标记槽（`•` / `1.`）。
#[derive(Clone, Debug)]
pub struct ItemMark {
    /// 列表项整体范围。
    pub item: Span,
    /// 行首标记（`- ` / `1. `），含尾随空白，整体作为可隐藏标记。
    pub marker: Span,
    pub ordered: bool,
    pub number: Option<u64>,
    pub delimiter: char,
    /// 正文起点。
    pub content: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmojiSpan {
    pub range: Span,
    pub glyph: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HtmlBlock {
    pub range: Span,
}

/// `<abbr title="...">` 缩写标签元数据（供渲染层悬停显示完整释义）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbbrSpan {
    pub range: Span,
    pub title: String,
}

/// `<ruby>` 内部的单个注音分段：基字区间/文本与其对应的 `<rt>` 注音文本。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RubySegment {
    pub base_text: String,
    pub rt_text: String,
}

/// `<ruby>...</ruby>` 东亚注音整段范围及解析后的分段（按起点有序）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RubySpan {
    pub range: Span,
    pub segments: Vec<RubySegment>,
    /// 失焦折叠态下在文本流中占位的基字串联文本（供选区/搜索/复制映射）。
    pub display_text: String,
}

/// 引用式链接定义（`[label]: dest "title"`）的结构化区间与类型标记。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkDefSpan {
    pub range: Span,
    /// 起始 `[`。
    pub open: Span,
    /// 内部标签文本（不含 `[` 与 `]`）。
    pub label: Span,
    /// 闭合 `]:`。
    pub close: Span,
    pub dest: Span,
    pub title: Option<Span>,
    /// 目标是否为超长 `data:` URL。
    pub is_data_url: bool,
}

/// GFM 警告框（`> [!NOTE]` 等）的引用块范围、首行标记区间与类型。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertSpan {
    pub quote: Span,
    pub tag: Span,
    pub kind: AlertKind,
}

/// 规范化脚注标签键（对齐 Typora：去除首尾空白并转小写）。
pub fn normalize_footnote_key(label: &str) -> String {
    label.trim().to_lowercase()
}

/// 脚注定义 `[^label]: content` 的结构化区间。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FootnoteDefSpan {
    pub range: Span,
    pub open: Span,
    pub label: Span,
    pub close: Span,
    pub content: Span,
    pub key: String,
}

/// 脚注引用 `[^label]` 的结构化区间。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FootnoteRefSpan {
    pub range: Span,
    pub open: Span,
    pub label: Span,
    pub close: Span,
    pub key: String,
}

/// 块级语义，供排版层计算段前/段后间距。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    FrontMatter,
    Heading(u8),
    Paragraph,
    FootnoteDef,
    /// 引用式链接定义 `[label]: url "title"`。
    LinkDef,
    List { ordered: bool },
    ListItem { ordered: bool },
    Quote,
    Code,
    Math,
    Html,
    Table,
    Rule,
}

/// 一个块级元素的源文范围与行范围。
///
/// 行号以「源文行」为单位，与 `Rows` 的显示行不同：超长行会被拆成多个显示行，
/// 但块间距按源文行计算，避免分段行重复叠加间距。
#[derive(Clone, Debug)]
pub struct Block {
    pub range: Span,
    pub kind: BlockKind,
    pub first_line: usize,
    pub last_line: usize,
}

#[derive(Clone, Debug)]
pub struct InlineSpan {
    pub owner: Span,
    pub open: Span,
    pub close: Span,
    pub content: Span,
    pub kind: Style,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MathKind {
    Inline,
    Display,
}

/// 公式定界符类型，用于在编辑与保存时严格保留原文定界符。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MathDelimiter {
    Dollar,
    DoubleDollar,
    Paren,
    Bracket,
    Fence,
}

/// 公式自动编号策略（对标 Typora 1.14.9：`none` / `ams` / `all`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MathAutoNumbering {
    #[default]
    None,
    Ams,
    All,
}

/// 公式和定界符均使用文档中的 UTF-8 字节区间。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MathSpan {
    pub range: Span,
    pub open: Span,
    pub close: Span,
    pub content: Span,
    pub kind: MathKind,
    pub delimiter: MathDelimiter,
}

impl MathSpan {
    /// 嵌套块公式的范围从定界符开始，避免把同行列表标记纳入公式块。
    pub fn has_display_container(&self, open_prefix: &str) -> bool {
        self.kind == MathKind::Display
            && matches!(self.delimiter, MathDelimiter::DoubleDollar | MathDelimiter::Bracket)
            && self.range.start == self.open.start
            && !open_prefix.is_empty()
    }

    /// 返回公式正文行中属于列表或引用的前缀长度。
    pub fn display_body_prefix_len(&self, open_prefix: &str, line: &str) -> usize {
        if !self.has_display_container(open_prefix) {
            return 0;
        }
        let quote_depth = open_prefix.bytes().filter(|&b| b == b'>').count();
        let column = crate::list::indent_columns_cm(open_prefix);
        super::parse::nested_code_line_prefix_len(line, quote_depth, column)
    }

    /// 拼接供公式渲染的 TeX，过滤 Markdown 容器前缀并保留行尾。
    pub fn display_tex<'a>(&self, open_prefix: &str, body: &'a str) -> std::borrow::Cow<'a, str> {
        if !self.has_display_container(open_prefix) {
            return std::borrow::Cow::Borrowed(body);
        }
        let tex = body
            .split_inclusive('\n')
            .map(|line| &line[self.display_body_prefix_len(open_prefix, line)..])
            .collect();
        std::borrow::Cow::Owned(tex)
    }

    /// 从完整源码提取渲染、导出和统计共用的公式文本。
    pub(crate) fn tex_in<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        let body = &text[self.content.clone()];
        if self.kind != MathKind::Display || self.range.start != self.open.start {
            return std::borrow::Cow::Borrowed(body);
        }
        let line_start = text[..self.open.start].rfind('\n').map_or(0, |i| i + 1);
        self.display_tex(&text[line_start..self.open.start], body)
    }
}

/// 文档级块公式索引条目（统一覆盖 `$$`、`\[...\]` 与 ```` ```math ```` 围栏，按文档顺序排列）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MathBlockEntry {
    pub start: usize,
    pub end: usize,
    pub content: Span,
    pub delimiter: MathDelimiter,
    /// 进入该块前的自动编号计数（供 MathJax `tags.reset(eq_seed)`）。
    pub eq_seed: u32,
    /// 该块自身消耗的自动编号个数。
    pub eq_count: u32,
}

/// 文档级 `\label{...}` 注册条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MathLabelEntry {
    pub label: String,
    pub block_start: usize,
    pub tag: String,
}

/// 文档级顶层宏定义区间（严格跳过 `\begingroup...\endgroup` 内部与 `%` 注释）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroDefSpan {
    pub block_start: usize,
    pub range: Span,
}

/// 文档级数学索引：有序块公式表、编号种子、`\label` 注册表与顶层宏定义表。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MathDocIndex {
    pub blocks: Vec<MathBlockEntry>,
    pub labels: Vec<MathLabelEntry>,
    pub macro_defs: Vec<MacroDefSpan>,
}

impl MathDocIndex {
    /// 查询指定块起点对应的自动编号起始计数。
    pub fn eq_seed_for(&self, block_start: usize) -> u32 {
        self.blocks
            .binary_search_by_key(&block_start, |entry| entry.start)
            .ok()
            .map_or(0, |ix| self.blocks[ix].eq_seed)
    }

    /// 按标签名查找注册条目（重名标签遵循 MathJax 后定义覆盖前定义）。
    pub fn label_entry(&self, label: &str) -> Option<&MathLabelEntry> {
        self.labels.iter().rev().find(|entry| entry.label == label)
    }

    /// 导出当前文档全部有效 `(label, tag)` 列表（去重并保留最后一次定义）。
    pub fn known_labels(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::with_capacity(self.labels.len());
        let mut pos_map: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::with_capacity(self.labels.len());
        for entry in &self.labels {
            if let Some(&idx) = pos_map.get(entry.label.as_str()) {
                out[idx].1.clone_from(&entry.tag);
            } else {
                pos_map.insert(entry.label.as_str(), out.len());
                out.push((entry.label.clone(), entry.tag.clone()));
            }
        }
        out
    }

    /// 按文档出现顺序收集位于 `offset` 之前的全部顶层宏定义并拼接为前置 preamble。
    pub fn preamble_before(&self, text: &str, offset: usize) -> Option<String> {
        let mut out = String::new();
        for def in &self.macro_defs {
            if def.block_start >= offset {
                break;
            }
            if let Some(slice) = text.get(def.range.clone()) {
                let trimmed = slice.trim();
                if !trimmed.is_empty() {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(trimmed);
                }
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

/// 标题生成样式偏好（对齐 Typora 1.14.9 标题样式设置）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HeadingStyle {
    #[default]
    Atx,
    AtxWithSuffix,
    Setext,
    VariableWidthSetext,
}

/// 无序列表标记字符偏好。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UnorderedListStyle {
    #[default]
    Dash,
    Plus,
    Asterisk,
}

impl UnorderedListStyle {
    pub const fn as_char(self) -> char {
        match self {
            Self::Dash => '-',
            Self::Plus => '+',
            Self::Asterisk => '*',
        }
    }
}

/// 有序列表编号策略偏好。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OrderedListStyle {
    #[default]
    Increment,
    FixedOne,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkdownOptions {
    pub auto_link: bool,
    pub highlight: bool,
    pub superscript: bool,
    pub subscript: bool,
    pub alert: bool,
    pub diagram: bool,
    pub inline_math: bool,
    pub latex_delimiters: bool,
    pub code_block_math: bool,
    pub legacy_inline_math: bool,
    pub auto_numbering: MathAutoNumbering,
    pub allow_physics_conflict: bool,
}

impl Default for MarkdownOptions {
    fn default() -> Self {
        Self {
            auto_link: true,
            highlight: false,
            superscript: false,
            subscript: false,
            alert: true,
            diagram: true,
            inline_math: false,
            latex_delimiters: true,
            code_block_math: true,
            legacy_inline_math: false,
            auto_numbering: MathAutoNumbering::None,
            allow_physics_conflict: false,
        }
    }
}

impl MarkdownOptions {
    pub const fn all() -> Self {
        Self {
            auto_link: true,
            highlight: true,
            superscript: true,
            subscript: true,
            alert: true,
            diagram: true,
            inline_math: true,
            latex_delimiters: true,
            code_block_math: true,
            legacy_inline_math: false,
            auto_numbering: MathAutoNumbering::None,
            allow_physics_conflict: false,
        }
    }
}

#[derive(Default, Clone)]
pub struct Markdown {
    pub math: Vec<MathSpan>,
    /// 文档级公式编号、`\label` 注册表与顶层宏定义索引。
    pub math_index: MathDocIndex,
    pub inline_spans: Vec<InlineSpan>,
    pub empty_pairs: Vec<Span>,
    pub markers: Vec<Mark>,
    pub styles: Vec<Styled>,
    pub headings: Vec<Heading>,
    pub pictures: Vec<Picture>,
    pub tasks: Vec<Task>,
    pub links: Vec<Link>,
    pub footnote_defs: Vec<FootnoteDefSpan>,
    pub footnote_refs: Vec<FootnoteRefSpan>,
    /// 引用式链接定义 `[label]: dest "title"`，按起点有序。
    pub link_defs: Vec<LinkDefSpan>,
    /// `<abbr title="...">` 缩写语义标签，按起点有序。
    pub abbrs: Vec<AbbrSpan>,
    /// `<ruby>...</ruby>` 东亚注音标签，按起点有序。
    pub rubies: Vec<RubySpan>,
    pub tables: Vec<Span>,
    /// 代码块、引用块与列表项的整段范围，渲染层用它补块级留白与卡片。
    pub code_blocks: Vec<CodeBlock>,
    /// 孤立未闭合或编辑期守护的围栏行，按行首偏移有序。
    pub pending_fences: Vec<PendingFence>,
    pub quotes: Vec<Span>,
    pub alerts: Vec<AlertSpan>,
    pub items: Vec<Span>,
    /// 列表项的标记槽信息。
    pub item_marks: Vec<ItemMark>,
    /// 转义与 HTML 实体的显示替换，按起点有序。
    pub replacements: Vec<Replacement>,
    /// 标准 `:shortcode:` Emoji 区间（光标进入时可内联展开编辑，离开时折叠为 `glyph`），按起点有序。
    pub emojis: Vec<EmojiSpan>,
    /// 块级原始 HTML（排除注释、独立 `<img>` 与 `<details>`），按起点有序。
    pub html_blocks: Vec<HtmlBlock>,
    /// 块级模型：段落、标题、列表、引用、代码、表格、分割线、front matter。
    pub blocks: Vec<Block>,
    /// YAML front matter 的整块范围。
    pub front_matter: Option<Span>,
    /// 本次解析对应的 Typora 1.14.9 口径可见词数，不受编辑守护影响。
    pub word_count: usize,
    // 任意行内区间的上界索引支持从视口第一行开始查找。
    pub(super) marker_ends: Vec<usize>,
    pub(super) style_ends: Vec<usize>,
    // 列表项、引用块、警告框、列表标记与块级模型的前缀最大终点/最大行索引。
    pub(super) item_ends: Vec<usize>,
    pub(super) quote_ends: Vec<usize>,
    pub(super) alert_ends: Vec<usize>,
    pub(super) item_mark_ends: Vec<usize>,
    pub(super) block_ends: Vec<usize>,
    pub(super) block_max_lines: Vec<usize>,
    // 链接、脚注与行内定界符的前缀最大终点，避免未命中查询向文档首部全量回扫。
    pub(super) link_ends: Vec<usize>,
    pub(super) footnote_ref_ends: Vec<usize>,
    pub(super) footnote_def_ends: Vec<usize>,
    pub(super) inline_span_ends: Vec<usize>,
    // 标记 owner 的唯一集合，按起点排序，用于「光标所在元素及其祖先」的揭示查询。
    pub(super) owners: Vec<Span>,
    pub(super) owner_ends: Vec<usize>,
    // 仅包含行内标记的 owner 集合，供混合模式实时渲染单光标展开使用。
    pub(super) inline_owners: Vec<Span>,
    pub(super) inline_owner_ends: Vec<usize>,
    // front matter 的两行围栏，渲染层按隐藏行处理。
    pub(super) front_matter_lines: Vec<Span>,
    // Setext 标题的下划线行，渲染层按零高度行处理。
    pub(super) setext_lines: Vec<Span>,
}
