use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

pub type Span = Range<usize>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Heading(u8),
    Underline,
    HtmlTextColor(u32),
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
    /// YAML front matter 正文，渲染层按紧凑等宽块显示。
    FrontMatter,
}

/// 「源文里是转义/实体，显示时替换成解码后的字符」的映射。
///
/// 渲染用源文切片而不是事件文本，因此转义 `\*` 与实体 `&amp;` 需要单独映射；
/// 区间很小（2 字节到一个实体），显示映射的错位影响可以忽略。
#[derive(Clone, Debug)]
pub struct Replacement {
    pub range: Span,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct Mark {
    pub owner: Span,
    pub token: Span,
    /// 块级标记（`#`、`>`、`-`、`1.`、`---`、Setext、FrontMatter、硬换行尾缀）在实时模式下
    /// 始终隐藏，不随单光标或选区展开；行内标记仅在单光标停留时展开。
    pub block: bool,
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

#[derive(Clone, Debug)]
pub struct Picture {
    pub range: Span,
    pub target: String,
    pub alt: String,
    /// 独占一行的图片按块级排版（居中、限宽）；与文字同行的按行内排版。
    pub block: bool,
}

impl Picture {
    /// 替代文字允许转义括号和嵌套链接文字，不能用第一个右括号作为终点。
    pub fn alt_range(&self, source: &str) -> Option<Span> {
        let label = source.strip_prefix('!')?;
        let end = link_label_end(label)?;
        Some(self.range.start + 2..self.range.start + 1 + end)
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

/// 块级语义，供排版层计算段前/段后间距。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    FrontMatter,
    Heading(u8),
    Paragraph,
    List { ordered: bool },
    ListItem { ordered: bool },
    Quote,
    Code,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MarkdownOptions {
    pub highlight: bool,
    pub superscript: bool,
    pub subscript: bool,
}

impl MarkdownOptions {
    pub const fn all() -> Self {
        Self {
            highlight: true,
            superscript: true,
            subscript: true,
        }
    }
}

#[derive(Default, Clone)]
pub struct Markdown {
    pub inline_spans: Vec<InlineSpan>,
    pub empty_pairs: Vec<Span>,
    pub markers: Vec<Mark>,
    pub styles: Vec<Styled>,
    pub headings: Vec<Heading>,
    pub pictures: Vec<Picture>,
    pub tasks: Vec<Task>,
    pub links: Vec<Link>,
    pub tables: Vec<Span>,
    /// 代码块、引用块与列表项的整段范围，渲染层用它补块级留白与卡片。
    pub code_blocks: Vec<CodeBlock>,
    pub quotes: Vec<Span>,
    pub items: Vec<Span>,
    /// 列表项的标记槽信息。
    pub item_marks: Vec<ItemMark>,
    /// 转义与 HTML 实体的显示替换，按起点有序。
    pub replacements: Vec<Replacement>,
    /// 块级模型：段落、标题、列表、引用、代码、表格、分割线、front matter。
    pub blocks: Vec<Block>,
    /// YAML front matter 的整块范围。
    pub front_matter: Option<Span>,
    // 任意行内区间的上界索引支持从视口第一行开始查找。
    marker_ends: Vec<usize>,
    style_ends: Vec<usize>,
    // 标记 owner 的唯一集合，按起点排序，用于「光标所在元素及其祖先」的揭示查询。
    owners: Vec<Span>,
    owner_ends: Vec<usize>,
    // 仅包含行内标记的 owner 集合，供混合模式实时渲染单光标展开使用。
    inline_owners: Vec<Span>,
    inline_owner_ends: Vec<usize>,
    // front matter 的两行围栏，渲染层按隐藏行处理。
    front_matter_lines: Vec<Span>,
    // Setext 标题的下划线行，渲染层按零高度行处理。
    setext_lines: Vec<Span>,
}

/// 统计包含 `offset` 的嵌套区间层数。区间按起点有序，最多回溯几层即可。
fn nesting(spans: &[Span], offset: usize) -> usize {
    let index = spans.partition_point(|span| span.start <= offset);
    spans[..index]
        .iter()
        .rev()
        .take(16)
        .filter(|span| offset < span.end)
        .count()
}

fn push_marks(
    analysis: &mut Markdown,
    owner: &Span,
    tokens: impl IntoIterator<Item = Span>,
    block: bool,
) {
    analysis.markers.extend(
        tokens
            .into_iter()
            .filter(|token| !token.is_empty())
            .map(|token| Mark {
                owner: owner.clone(),
                token,
                block,
            }),
    );
}

fn add_marks(analysis: &mut Markdown, owner: &Span, tokens: impl IntoIterator<Item = Span>) {
    push_marks(analysis, owner, tokens, false);
}

fn add_block_marks(analysis: &mut Markdown, owner: &Span, tokens: impl IntoIterator<Item = Span>) {
    push_marks(analysis, owner, tokens, true);
}

fn rebuild_owner_index(
    source: impl Iterator<Item = Span>,
    owners: &mut Vec<Span>,
    owner_ends: &mut Vec<usize>,
) {
    owners.clear();
    owners.extend(source);
    owners.sort_unstable_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    owners.dedup();
    *owner_ends = owners
        .iter()
        .scan(0, |maximum, span| {
            *maximum = (*maximum).max(span.end);
            Some(*maximum)
        })
        .collect();
}

fn owners_in_index(
    owners: &[Span],
    owner_ends: &[usize],
    offset: usize,
    inclusive_end: bool,
) -> Vec<Span> {
    let index = owners.partition_point(|span| span.start <= offset);
    let mut found = Vec::new();
    for k in (0..index).rev() {
        if inclusive_end {
            if owner_ends[k] < offset {
                break;
            }
        } else if owner_ends[k] <= offset {
            break;
        }
        let span = &owners[k];
        let contains = if inclusive_end {
            span.start <= offset && offset <= span.end
        } else {
            span.start <= offset && offset < span.end
        };
        if contains {
            found.push(span.clone());
        }
    }
    found.reverse();
    found
}

fn quote_prefix_len(line_text: &str) -> usize {
    let bytes = line_text.as_bytes();
    let mut i = 0;
    loop {
        let start = i;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'>' {
            i += 1;
            if i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            continue;
        }
        return start;
    }
}

fn paired(text: &str, range: &Span, count: usize, allowed: &[u8]) -> Option<[Span; 2]> {
    let slice = text.get(range.clone())?.as_bytes();
    let ch = *slice.first()?;
    if !allowed.contains(&ch) || slice.len() <= count * 2 {
        return None;
    }
    (slice[..count]
        .iter()
        .chain(&slice[slice.len() - count..])
        .all(|b| *b == ch))
    .then(|| {
        [
            range.start..range.start + count,
            range.end - count..range.end,
        ]
    })
}

fn prefix_marker(text: &str, allowed: &str) -> usize {
    let mut chars = text.char_indices();
    match chars.next() {
        Some((_, ch)) if allowed.contains(ch) => ch.len_utf8(),
        Some((_, ch)) if ch.is_ascii_digit() && allowed.contains('.') => {
            let digits = text.bytes().take_while(u8::is_ascii_digit).count();
            if matches!(text.as_bytes().get(digits), Some(b'.' | b')')) {
                digits + 1
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// 大文档首屏分片的切点：不超过 `limit` 的最后一个「围栏之外的空行」。
///
/// 分片只用于让首屏先有格式：解析结果按前缀对齐，越界部分仍是纯文本。
/// 切在围栏内会把代码块拆成两半，因此要跟踪围栏状态；找不到合适切点时返回 0。
pub fn prefix_boundary(text: &str, limit: usize) -> usize {
    let mut best = 0;
    let mut fence = false;
    let mut start = 0;
    while start < text.len() && start < limit {
        let end = text[start..]
            .find('\n')
            .map_or(text.len(), |index| start + index);
        let line = &text[start..end];
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = !fence;
        } else if !fence && line.trim().is_empty() {
            best = (end + 1).min(text.len());
        }
        start = end + 1;
    }
    best
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(
        text.bytes()
            .enumerate()
            .filter(|(_, byte)| *byte == b'\n')
            .map(|(index, _)| index + 1),
    );
    starts
}

fn line_of(starts: &[usize], offset: usize) -> usize {
    starts
        .partition_point(|start| *start <= offset)
        .saturating_sub(1)
}

fn push_block(
    blocks: &mut Vec<Block>,
    kind: BlockKind,
    start: usize,
    end: usize,
    starts: &[usize],
) {
    let end = end.max(start);
    blocks.push(Block {
        range: start..end,
        kind,
        first_line: line_of(starts, start),
        last_line: line_of(starts, end.saturating_sub(1).max(start)),
    });
}

fn close_block(
    open: &mut Vec<(BlockKind, usize)>,
    blocks: &mut Vec<Block>,
    end: usize,
    starts: &[usize],
) {
    if let Some((kind, start)) = open.pop() {
        push_block(blocks, kind, start, end, starts);
    }
}

impl Markdown {
    pub fn parse(text: &str) -> Self {
        Self::parse_with(text, MarkdownOptions::default())
    }

    pub fn parse_with(text: &str, options: MarkdownOptions) -> Self {
        Self::parse_fragment(text, true, options)
    }

    fn parse_fragment(text: &str, document_start: bool, markdown_options: MarkdownOptions) -> Self {
        let mut result = Self::default();
        let mut options = Options::ENABLE_TABLES
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_STRIKETHROUGH
            // GFM 裸 URL 自动链接、脚注与按偏好开启的上下标。
            | Options::ENABLE_MATH
            | Options::ENABLE_GFM
            | Options::ENABLE_FOOTNOTES;
        if markdown_options.superscript {
            options |= Options::ENABLE_SUPERSCRIPT;
        }
        if markdown_options.subscript {
            options |= Options::ENABLE_SUBSCRIPT;
        }
        let starts = line_starts(text);
        let mut heading: Option<Heading> = None;
        let mut picture: Option<Picture> = None;
        let mut link: Option<Link> = None;
        let mut blocks: Vec<Block> = Vec::new();
        let mut open: Vec<(BlockKind, usize)> = Vec::new();
        let mut lists: Vec<bool> = Vec::new();
        let mut html_stack = Vec::new();
        // 单独识别文档头，使刚创建的空块和以空行起始的元数据也能编辑。
        let mut offset = 0;
        let mut lines = text.split_inclusive('\n');
        if document_start && let Some(first) = lines.next() && first.trim_end() == "---" {
            let mut pos = first.len();
            for line in lines {
                if matches!(line.trim_end(), "---" | "...") {
                    offset = pos + line.len();
                    let block = 0..offset;
                    let fences = [0..first.trim_end_matches('\n').len(),
                        pos..pos + line.trim_end_matches(['\r', '\n']).len()];
                    add_block_marks(&mut result, &block, fences.clone());
                    result.front_matter_lines.extend(fences);
                    result.styles.push(Styled { range: block.clone(), style: Style::FrontMatter });
                    result.front_matter = Some(block);
                    push_block(&mut blocks, BlockKind::FrontMatter, 0, offset, &starts);
                    break;
                }
                pos += line.len();
            }
        }
        let parser = Parser::new_ext(&text[offset..], options);
        // 引用定义由解析器收集，不出现在普通事件流中。
        for (_, def) in parser.reference_definitions().iter() {
            push_block(
                &mut blocks,
                BlockKind::Paragraph,
                offset + def.span.start,
                offset + def.span.end,
                &starts,
            );
        }
        let mut literal_run: Option<Span> = None;
        for (event, range) in parser.into_offset_iter() {
            let range = offset + range.start..offset + range.end;
            // 只在连续的普通文本事件内补识别标签，代码、链接目标和块边界均隔开处理。
            let literal = matches!(&event, Event::Text(value) if text.get(range.clone()) == Some(value.as_ref()))
                && !matches!(open.last(), Some((BlockKind::Code | BlockKind::FrontMatter, _)));
            if literal_run.as_ref().is_some_and(|run| !literal || run.end != range.start)
                && let Some(run) = literal_run.take()
            {
                scan_strong_labels(text, run, &mut result);
            }
            if literal {
                literal_run.get_or_insert_with(|| range.clone()).end = range.end;
            }
            // 语义事件范围可能覆盖整个元素。只有通过原文校验的定界符才可隐藏。
            let Some(source) = text.get(range.clone()) else {
                continue;
            };
            let style = match event {
                Event::Start(Tag::Heading { level, .. }) => {
                    let level = level as u8;
                    open.push((BlockKind::Heading(level), range.start));
                    let mut underline = None;
                    heading = Some(Heading {
                        range: range.clone(),
                        level,
                        title: String::new(),
                        underline: None,
                    });
                    let trimmed = source.trim_start_matches(' ');
                    let offset = range.start + source.len() - trimmed.len();
                    let leading = trimmed.bytes().take_while(|b| *b == b'#').count();
                    if leading == level as usize {
                        let end = offset
                            + leading
                            + trimmed[leading..]
                                .bytes()
                                .take_while(|b| matches!(b, b' ' | b'\t'))
                                .count();
                        let tail = source.trim_end_matches([' ', '\t', '\r', '\n']);
                        let hashes = tail.bytes().rev().take_while(|b| *b == b'#').count();
                        let closing = tail.len() - hashes;
                        add_block_marks(&mut result, &range, [offset..end]);
                        if hashes > 0
                            && closing > end - range.start
                            && tail.as_bytes()[closing - 1].is_ascii_whitespace()
                        {
                            add_block_marks(
                                &mut result,
                                &range,
                                [range.start + closing - 1..range.start + tail.len()],
                            );
                        }
                    } else if let Some(i) = source.trim_end_matches(['\r', '\n']).rfind('\n') {
                        // Setext 标题：下划线并入标题块，渲染时按零高度行处理。
                        let line = range.start + i + 1
                            ..range.start + source.trim_end_matches(['\r', '\n']).len();
                        add_block_marks(&mut result, &range, [line.clone()]);
                        result.setext_lines.push(line.clone());
                        underline = Some(line);
                    }
                    if let Some(value) = heading.as_mut() {
                        value.underline = underline;
                    }
                    Some(Style::Heading(level))
                }
                Event::End(TagEnd::Heading(_)) => {
                    close_block(&mut open, &mut blocks, range.end, &starts);
                    if let Some(value) = heading.take() {
                        result.headings.push(value);
                    }
                    None
                }
                Event::Start(Tag::Emphasis) => {
                    if let Some(tokens) = paired(text, &range, 1, b"*_") {
                        add_marks(&mut result, &range, tokens);
                    }
                    Some(Style::Emphasis)
                }
                Event::Start(Tag::Strong) => {
                    if let Some(tokens) = paired(text, &range, 2, b"*_") {
                        add_marks(&mut result, &range, tokens);
                    }
                    Some(Style::Strong)
                }
                Event::Start(Tag::Strikethrough) => {
                    let count = source.bytes().take_while(|b| *b == b'~').count();
                    if let Some(tokens) = paired(text, &range, count, b"~") {
                        add_marks(&mut result, &range, tokens);
                    }
                    Some(Style::Strike)
                }
                Event::Code(code) => {
                    let count = source.bytes().take_while(|b| *b == b'\x60').count();
                    if let Some(tokens) = paired(text, &range, count, b"\x60") {
                        add_marks(&mut result, &range, tokens);
                    }
                    if let Some(heading) = &mut heading {
                        heading.title.push_str(&code);
                    }
                    if let Some(picture) = &mut picture {
                        picture.alt.push_str(&code);
                    }
                    if let Some(link) = &mut link {
                        link.label.push_str(&code);
                    }
                    Some(Style::Code)
                }
                Event::Start(Tag::CodeBlock(kind)) => {
                    open.push((BlockKind::Code, range.start));
                    let language = match &kind {
                        CodeBlockKind::Fenced(info) => info
                            .split_whitespace()
                            .next()
                            .map(|word| word.trim_start_matches('{').trim_end_matches('}'))
                            .filter(|word| !word.is_empty())
                            .map(str::to_owned),
                        CodeBlockKind::Indented => None,
                    };
                    let mut fenced = false;
                    let mut open_line = range.start..range.start;
                    let mut info_span = range.start..range.start;
                    let mut content = range.clone();
                    let mut close_line = None;
                    if matches!(kind, CodeBlockKind::Fenced(_)) {
                        fenced = true;
                        let mut lines = source.split_inclusive('\n');
                        if let Some(first) = lines.next() {
                            let first_body = first.trim_end_matches(['\r', '\n']);
                            open_line = range.start..range.start + first_body.len();
                            let leading = first_body.bytes().take_while(|b| *b == b' ').count();
                            let marker = first_body.as_bytes().get(leading).copied();
                            let length = first_body[leading..]
                                .bytes()
                                .take_while(|ch| Some(*ch) == marker)
                                .count();
                            let after_fence = (leading + length).min(first_body.len());
                            info_span =
                                (range.start + after_fence)..(range.start + first_body.len());
                            let content_start = (range.start + first.len()).min(range.end);
                            let mut content_end = range.end;
                            if let Some(last) = lines.last() {
                                let offset = range.end - last.len();
                                let closing = last.trim();
                                if length >= 3
                                    && closing.len() >= length
                                    && closing.bytes().all(|ch| Some(ch) == marker)
                                {
                                    close_line = Some(
                                        offset..offset + last.trim_end_matches(['\r', '\n']).len(),
                                    );
                                    content_end = offset.max(content_start);
                                }
                            }
                            content = content_start..content_end;
                        }
                    }
                    result.code_blocks.push(CodeBlock {
                        range: range.clone(),
                        fenced,
                        language,
                        open_line,
                        info_span,
                        content,
                        close_line,
                    });
                    Some(Style::Code)
                }
                Event::End(TagEnd::CodeBlock) => {
                    close_block(&mut open, &mut blocks, range.end, &starts);
                    None
                }
                Event::Start(Tag::BlockQuote(kind)) => {
                    if kind.is_some()
                        && let Some(pos) = source.find("[!")
                        && let Some(end) = source[pos..].find(']')
                    {
                        add_block_marks(
                            &mut result,
                            &range,
                            [range.start + pos..range.start + pos + end + 1],
                        );
                    }
                    open.push((BlockKind::Quote, range.start));
                    result.quotes.push(range.clone());
                    let mut start = range.start;
                    for line in source.split_inclusive('\n') {
                        let trimmed = line.trim_start_matches(' ');
                        let offset = start + line.len() - trimmed.len();
                        if trimmed.starts_with('>') {
                            let end =
                                offset + 1 + usize::from(trimmed.as_bytes().get(1) == Some(&b' '));
                            add_block_marks(
                                &mut result,
                                &(start..start + line.len()),
                                [offset..end],
                            );
                        }
                        start += line.len();
                    }
                    Some(Style::Quote)
                }
                Event::End(TagEnd::BlockQuote(_)) => {
                    close_block(&mut open, &mut blocks, range.end, &starts);
                    None
                }
                Event::Start(Tag::List(start)) => {
                    let ordered = start.is_some();
                    lists.push(ordered);
                    open.push((BlockKind::List { ordered }, range.start));
                    None
                }
                Event::End(TagEnd::List(_)) => {
                    lists.pop();
                    close_block(&mut open, &mut blocks, range.end, &starts);
                    None
                }
                Event::Start(Tag::Item) => {
                    open.push((
                        BlockKind::ListItem {
                            ordered: lists.last().copied().unwrap_or(false),
                        },
                        range.start,
                    ));
                    result.items.push(range.clone());
                    let prefix = prefix_marker(source, "-+*.");
                    // 行内投影将无序列表标记显示为圆点，有序列表保留编号。
                    if prefix == 1 && source.starts_with(['-', '+', '*']) {
                        result.styles.push(Styled {
                            range: range.start..range.start + 1,
                            style: Style::Bullet,
                        });
                    }
                    // 标记连同尾随空白一起隐藏，由固定宽度的标记槽接管；
                    // owner 取标记本身，光标只有落进标记字节内才显示原文。
                    if prefix > 0 {
                        let trailing = usize::from(
                            source[prefix..]
                                .bytes()
                                .next()
                                .is_some_and(|b| matches!(b, b' ' | b'\t')),
                        );
                        let marker = range.start..range.start + prefix + trailing;
                        let last = source.as_bytes()[prefix - 1];
                        let ordered = matches!(last, b'.' | b')');
                        add_block_marks(&mut result, &marker, [marker.clone()]);
                        result.item_marks.push(ItemMark {
                            item: range.clone(),
                            marker,
                            ordered,
                            number: ordered
                                .then(|| source[..prefix - 1].trim().parse().ok())
                                .flatten(),
                            delimiter: if ordered { last as char } else { '.' },
                            content: range.start + prefix + trailing,
                        });
                    }
                    None
                }
                Event::End(TagEnd::Item) => {
                    close_block(&mut open, &mut blocks, range.end, &starts);
                    None
                }
                Event::Start(Tag::FootnoteDefinition(_)) => {
                    open.push((BlockKind::Paragraph, range.start));
                    None
                }
                Event::End(TagEnd::FootnoteDefinition) => {
                    close_block(&mut open, &mut blocks, range.end, &starts);
                    None
                }
                Event::Start(Tag::Paragraph) => {
                    if source.trim().eq_ignore_ascii_case("[toc]") {
                        let pos = range.start + source.find('[').unwrap();
                        add_block_marks(&mut result, &range, [pos..pos + 5]);
                    }
                    open.push((BlockKind::Paragraph, range.start));
                    None
                }
                Event::End(TagEnd::Paragraph) => {
                    close_block(&mut open, &mut blocks, range.end, &starts);
                    None
                }
                Event::Start(Tag::Link { dest_url, .. }) => {
                    if source.starts_with('[') {
                        if let Some(label_end) = link_label_end(source) {
                            add_marks(
                                &mut result,
                                &range,
                                [
                                    range.start..range.start + 1,
                                    range.start + label_end..range.end,
                                ],
                            );
                        }
                    } else if source.starts_with('<') && source.ends_with('>') {
                        // `<url>` 自动链接：只隐藏尖括号，URL 本身仍是链接文字。
                        add_marks(
                            &mut result,
                            &range,
                            [range.start..range.start + 1, range.end - 1..range.end],
                        );
                    }
                    link = Some(Link {
                        range: range.clone(),
                        target: dest_url.into_string(),
                        label: String::new(),
                    });
                    Some(Style::Link)
                }
                Event::End(TagEnd::Link) => {
                    if let Some(value) = link.take() {
                        result.links.push(value);
                    }
                    None
                }
                Event::Start(Tag::Image { dest_url, .. }) => {
                    picture = Some(Picture {
                        range,
                        target: dest_url.into_string(),
                        alt: String::new(),
                        block: false,
                    });
                    continue;
                }
                Event::End(TagEnd::Image) => {
                    if let Some(mut value) = picture.take() {
                        value.block = picture_is_block(text, &value.range);
                        push_marks(
                            &mut result,
                            &value.range,
                            [value.range.clone()],
                            value.block,
                        );
                        result.pictures.push(value);
                    }
                    None
                }
                Event::Text(value) => {
                    if literal {
                        scan_emoji(source, range.start, &mut result);
                    }
                    if let Some(heading) = &mut heading {
                        heading.title.push_str(&value);
                    }
                    if let Some(picture) = &mut picture {
                        picture.alt.push_str(&value);
                    }
                    if let Some(link) = &mut link {
                        link.label.push_str(&value);
                    }
                    result
                        .replacements
                        .extend(text_replacements(text, &range, &value));
                    None
                }
                Event::HardBreak => {
                    // 行尾的 `\\` 或两个空格：隐藏标记，换行本身由行模型负责。
                    let token =
                        range.start..range.start + source.trim_end_matches(['\r', '\n']).len();
                    add_block_marks(&mut result, &range, [token]);
                    None
                }
                Event::FootnoteReference(_) => {
                    if source.starts_with("[^") && source.ends_with(']') {
                        add_marks(
                            &mut result,
                            &range,
                            [range.start..range.start + 2, range.end - 1..range.end],
                        );
                    }
                    Some(Style::Footnote)
                }
                Event::Start(Tag::Superscript) => {
                    if let Some(tokens) = paired(text, &range, 1, b"^") {
                        add_marks(&mut result, &range, tokens);
                    }
                    Some(Style::Superscript)
                }
                Event::Start(Tag::Subscript) => {
                    if let Some(tokens) = paired(text, &range, 1, b"~") {
                        add_marks(&mut result, &range, tokens);
                    }
                    Some(Style::Subscript)
                }
                Event::TaskListMarker(checked) => {
                    result.tasks.push(Task {
                        range: range.clone(),
                        checked,
                    });
                    Some(Style::Task(checked))
                }
                Event::Start(Tag::Table(_)) => {
                    open.push((BlockKind::Table, range.start));
                    result.tables.push(range);
                    continue;
                }
                Event::End(TagEnd::Table) => {
                    close_block(&mut open, &mut blocks, range.end, &starts);
                    None
                }
                Event::InlineHtml(_) if inline_html_tag(source).is_some() => {
                    let (name, closing) = inline_html_tag(source).unwrap();
                    if !closing {
                        html_stack.push((name, range));
                    } else if html_stack.last().is_some_and(|(tag, _)| *tag == name) {
                        let (_, opening) = html_stack.pop().unwrap();
                        let owner = opening.start..range.end;
                        let mut styles = match name {
                            "u" => vec![Style::Underline],
                            "kbd" => vec![Style::Keyboard],
                            "s" | "del" => vec![Style::Strike],
                            "sup" => vec![Style::Superscript],
                            "sub" => vec![Style::Subscript],
                            _ => Vec::new(),
                        };
                        let mut has_bg = false;
                        if let Some(css) = html_style(&text[opening.clone()]) {
                            for declaration in css.split(';') {
                                let Some((key, value)) = declaration.split_once(':') else { continue };
                                let value = value.trim();
                                if key.trim() == "font-weight" && matches!(value, "bold" | "700") {
                                    styles.push(Style::Strong);
                                }
                                if let Some(hex) = value.strip_prefix('#').filter(|h| h.len() == 6)
                                    && let Ok(color) = u32::from_str_radix(hex, 16)
                                {
                                    match key.trim() {
                                        "color" => styles.push(Style::HtmlTextColor(color)),
                                        "background-color" => {
                                            has_bg = true;
                                            styles.push(Style::HtmlBackground(color));
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        if name == "mark" && !has_bg {
                            styles.push(Style::Highlight);
                        }
                        for style in styles {
                            result.styles.push(Styled { range: owner.clone(), style });
                        }
                        add_marks(&mut result, &owner, [opening, range]);
                    }
                    continue;
                }
                Event::Html(_) | Event::InlineHtml(_)
                    if source.trim_start().starts_with("<!--") =>
                {
                    add_marks(&mut result, &range, [range.clone()]);
                    continue;
                }
                Event::InlineMath(_) | Event::DisplayMath(_) => {
                    let width = if source.starts_with("$$") { 2 } else { 1 };
                    if range.len() >= 2 * width {
                        add_marks(
                            &mut result,
                            &range,
                            [
                                range.start..range.start + width,
                                range.end - width..range.end,
                            ],
                        );
                    }
                    Some(Style::Math)
                }
                Event::Rule if source.trim() == "****" => {
                    // 空加粗对与四星分割线有歧义，编辑器优先保留可编辑的标记。
                    push_block(
                        &mut blocks,
                        BlockKind::Paragraph,
                        range.start,
                        range.end,
                        &starts,
                    );
                    None
                }
                Event::Rule => {
                    let token =
                        range.start..range.start + source.trim_end_matches(['\r', '\n']).len();
                    add_block_marks(&mut result, &range, [token]);
                    push_block(
                        &mut blocks,
                        BlockKind::Rule,
                        range.start,
                        range.end,
                        &starts,
                    );
                    Some(Style::Rule)
                }
                _ => None,
            };
            if let Some(style) = style {
                result.styles.push(Styled { range, style });
            }
        }
        if let Some(run) = literal_run {
            scan_strong_labels(text, run, &mut result);
        }
        result.pictures.sort_by_key(|item| item.range.start);
        result.links.sort_by_key(|link| link.range.start);
        result.item_marks.sort_by_key(|mark| mark.item.start);
        if markdown_options.highlight {
            scan_highlights(text, &mut result);
        }
        if markdown_options.superscript || markdown_options.subscript {
            scan_sup_sub(text, markdown_options, &mut result);
        }
        scan_escapes(text, &mut result);
        scan_bare_urls(text, &mut result);
        result.replacements.sort_by_key(|item| item.range.start);
        result.links.sort_by_key(|link| link.range.start);
        result.styles.sort_by_key(|item| item.range.start);
        result.replacements.sort_by_key(|item| item.range.start);
        result.tasks.sort_by_key(|task| task.range.start);
        result.markers.sort_by_key(|mark| mark.token.start);
        result.styles.sort_by_key(|item| item.range.start);
        // 外层块在前，同一起点时较长者优先，便于按行回溯。
        blocks.sort_by(|a, b| {
            a.first_line
                .cmp(&b.first_line)
                .then(b.last_line.cmp(&a.last_line))
        });
        result.blocks = blocks;
        result.setext_lines.sort_by_key(|line| line.start);
        result.scan_inline_pairs(text);
        result.rebuild_indices();
        result
    }

    /// 复用解析器的定界符区间，避免在代码正文中再次解释 Markdown。
    fn scan_inline_pairs(&mut self, text: &str) {
        let mut pairs =
            std::collections::BTreeMap::<(usize, usize), (Option<Span>, Option<Span>)>::new();
        for m in self
            .markers
            .iter()
            .filter(|m| !m.block && m.owner != m.token)
        {
            let p = pairs.entry((m.owner.start, m.owner.end)).or_default();
            if m.token.start == m.owner.start {
                p.0 = Some(m.token.clone());
            }
            if m.token.end == m.owner.end {
                p.1 = Some(m.token.clone());
            }
        }
        for ((a, b), (open, close)) in pairs {
            if let (Some(open), Some(close)) = (open, close)
                && open.end <= close.start
            {
                let kind = match &text[open.clone()] {
                    "**" | "__" => Style::Strong,
                    "*" | "_" => Style::Emphasis,
                    "~~" => Style::Strike,
                    "==" => Style::Highlight,
                    "^" => Style::Superscript,
                    "~" => Style::Subscript,
                    "<u>" => Style::Underline,
                    "<kbd>" => Style::Keyboard,
                    "<s>" | "<del>" => Style::Strike,
                    "<sup>" => Style::Superscript,
                    "<sub>" => Style::Subscript,
                    "$" | "$$" => Style::Math,
                    "[" | "<" => Style::Link,
                    "[^" => Style::Footnote,
                    _ => Style::Code,
                };
                let content = open.end..close.start;
                if content.is_empty() {
                    self.empty_pairs.push(a..b);
                }
                self.inline_spans.push(InlineSpan {
                    owner: a..b,
                    open,
                    close,
                    content,
                    kind,
                });
            }
        }
        for pair in ["****", "``", "~~ ~~", "====", "<u></u>", "[]()"] {
            for (pos, _) in text.match_indices(pair) {
                let owner = pos..pos + pair.len();
                if !self.front_matter.as_ref().is_some_and(|span| span.contains(&pos))
                    && self.code_block_at(pos).is_none()
                    && !self
                        .inline_spans
                        .iter()
                        .any(|s| s.owner.contains(&pos) && s.kind == Style::Code)
                {
                    self.empty_pairs.push(owner);
                }
            }
        }
        self.empty_pairs.sort_by_key(|r| r.start);
        self.empty_pairs.dedup();
    }

    fn rebuild_indices(&mut self) {
        self.marker_ends = prefix_ends(self.markers.iter().map(|mark| mark.token.end));
        self.style_ends = prefix_ends(self.styles.iter().map(|item| item.range.end));
        rebuild_owner_index(
            self.markers.iter().map(|mark| mark.owner.clone()),
            &mut self.owners,
            &mut self.owner_ends,
        );
        rebuild_owner_index(
            self.markers
                .iter()
                .filter(|mark| !mark.block)
                .map(|mark| mark.owner.clone()),
            &mut self.inline_owners,
            &mut self.inline_owner_ends,
        );
    }

    /// 命中包含 `offset` 的围栏代码块。代码块不会嵌套，按起点二分即可。
    pub fn code_block_at(&self, offset: usize) -> Option<&CodeBlock> {
        let index = self
            .code_blocks
            .partition_point(|block| block.range.start <= offset);
        let block = self.code_blocks.get(index.checked_sub(1)?)?;
        (offset < block.range.end).then_some(block)
    }

    /// 引用块与列表项的嵌套层数，渲染层据此给出缩进。
    pub fn quote_depth(&self, offset: usize) -> usize {
        nesting(&self.quotes, offset)
    }

    pub fn item_depth(&self, offset: usize) -> usize {
        nesting(&self.items, offset)
    }

    /// 命中包含该源文行的块，由内向外返回（最多回溯 64 个）。
    pub fn blocks_at_line(&self, line: usize) -> impl Iterator<Item = &Block> {
        let index = self
            .blocks
            .partition_point(|block| block.first_line <= line);
        self.blocks[..index]
            .iter()
            .rev()
            .take(64)
            .filter(move |block| block.last_line >= line)
    }

    /// 命中包含该偏移的最内层块。
    pub fn block_at(&self, offset: usize) -> Option<&Block> {
        let line = self
            .blocks
            .partition_point(|block| block.range.start <= offset);
        self.blocks[..line]
            .iter()
            .rev()
            .take(64)
            .find(|block| offset < block.range.end)
    }

    /// 起点正好是该偏移的显示替换。
    pub fn replacement_at(&self, offset: usize) -> Option<&Replacement> {
        let index = self
            .replacements
            .partition_point(|item| item.range.start < offset);
        self.replacements
            .get(index)
            .filter(|item| item.range.start == offset)
    }

    /// 命中包含该偏移的列表项标记。
    pub fn item_mark_at(&self, offset: usize) -> Option<&ItemMark> {
        let index = self
            .item_marks
            .partition_point(|mark| mark.item.start <= offset);
        self.item_marks[..index]
            .iter()
            .rev()
            .take(64)
            .find(|mark| offset < mark.item.end)
    }

    /// 按可见标题生成页内锚点，保留相邻空格产生的多个连字符。
    pub fn heading_anchor(&self, fragment: &str) -> Option<usize> {
        let target = fragment.to_lowercase();
        self.headings.iter().find(|heading| {
            let slug: String = heading.title.trim().to_lowercase().chars().filter_map(|ch| {
                if ch.is_whitespace() { Some('-') }
                else if ch.is_alphanumeric() || matches!(ch, '-' | '_') { Some(ch) }
                else { None }
            }).collect();
            slug == target
        }).map(|heading| heading.range.start)
    }

    /// 命中包含该偏移的链接。
    pub fn link_at(&self, offset: usize) -> Option<&Link> {
        let index = self
            .links
            .partition_point(|link| link.range.start <= offset);
        self.links[..index]
            .iter()
            .rev()
            .find(|link| offset < link.range.end)
    }

    /// 该行是否为 Setext 标题的下划线行（渲染为零高度）。
    pub fn setext_underline(&self, line_start: usize) -> bool {
        self.setext_lines
            .binary_search_by_key(&line_start, |line| line.start)
            .is_ok()
    }

    /// 该行是否为 front matter 的围栏行（渲染为零高度）。
    pub fn front_matter_fence(&self, line_start: usize) -> bool {
        self.front_matter_lines
            .iter()
            .any(|line| line.start == line_start)
    }

    /// 两行围栏之间的原文区间，包含正文末尾换行。
    pub fn front_matter_body(&self) -> Option<Span> {
        let [open, close] = self.front_matter_lines.as_slice() else { return None };
        Some(open.end + 1..close.start)
    }

    /// 光标所在元素及其全部祖先的 owner，由外向内。
    ///
    /// 揭示规则依赖它：光标停在 `# **粗**` 里时，`#` 与 `**` 必须同时可见；
    /// 跨行元素（粗体、链接）也能在中间行被揭示。
    pub fn owners_at(&self, offset: usize) -> Vec<Span> {
        owners_in_index(&self.owners, &self.owner_ends, offset, false)
    }

    fn inline_span_for(&self, owner: &Span) -> Option<&InlineSpan> {
        let index = self
            .inline_spans
            .partition_point(|span| span.owner.start < owner.start);
        self.inline_spans[index..]
            .iter()
            .take_while(|span| span.owner.start == owner.start)
            .find(|span| span.owner == *owner)
    }

    /// 返回包含或紧贴 `offset`（含末尾 `span.end`）的行内元素 owner（由外向内），
    /// 不包含任何块级标记与块级图片。
    ///
    /// 当光标落在外层行内元素的开/闭定界符区间（含起止边界）时，沿对应侧边界向内级联
    /// 展开所有紧贴内容边界的嵌套行内样式（如 `***粗斜体***`、`~~**<u>文字</u>**~~`、
    /// `[**链接**](url)`），保证聚焦该文字时展开其全部内联样式而非仅最外层。
    pub fn inline_owners_at(&self, offset: usize) -> Vec<Span> {
        self.inline_owners_with(offset, true)
    }

    /// 半开命中：仅当 `span.start <= offset < span.end` 时算作落在该行内元素内。
    ///
    /// 用于非空选区的首尾字符：`offset == span.end`（紧贴样式之后）不再展开该样式，
    /// 级联展开规则与 [`Markdown::inline_owners_at`] 一致。
    pub fn inline_owners_inside(&self, offset: usize) -> Vec<Span> {
        self.inline_owners_with(offset, false)
    }

    fn inline_owners_with(&self, offset: usize, inclusive_end: bool) -> Vec<Span> {
        let mut found = owners_in_index(
            &self.inline_owners,
            &self.inline_owner_ends,
            offset,
            inclusive_end,
        );
        if found.is_empty() || self.inline_spans.is_empty() {
            return found;
        }
        let mut queue: Vec<(Span, bool, bool)> = Vec::new();
        for owner in &found {
            if let Some(span) = self.inline_span_for(owner) {
                let left = offset <= span.content.start;
                let right = offset >= span.content.end;
                if left || right {
                    queue.push((owner.clone(), left, right));
                }
            }
        }
        let mut cursor = 0;
        while cursor < queue.len() {
            let (owner, left, right) = queue[cursor].clone();
            cursor += 1;
            let Some(outer) = self.inline_span_for(&owner) else {
                continue;
            };
            let content = outer.content.clone();
            if content.is_empty() {
                continue;
            }
            let start_idx = self
                .inline_owners
                .partition_point(|span| span.start < content.start);
            for child in &self.inline_owners[start_idx..] {
                if child.start >= content.end {
                    break;
                }
                if child == &owner || child.end > content.end {
                    continue;
                }
                let hit_left = left && child.start == content.start;
                let hit_right = right && child.end == content.end;
                if (hit_left || hit_right) && !found.contains(child) {
                    found.push(child.clone());
                    queue.push((child.clone(), hit_left, hit_right));
                }
            }
        }
        found.sort_unstable_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
        found
    }

    /// 非空选区的揭示集合：`first` 是选区首个字符的起点，`last` 是选区末个字符的起点
    /// （调用方用 `Document::grapheme(end, false)` 求出），两处按半开区间命中后取并集。
    ///
    /// 因此选区末端紧贴某行内样式之后时不会误展开该样式；被选区完整包住、但不接触
    /// 首尾字符的样式保持隐藏。
    pub fn inline_revealed_between(&self, first: usize, last: usize) -> Vec<Span> {
        let mut found = self.inline_owners_inside(first);
        if last != first {
            for span in self.inline_owners_inside(last) {
                if !found.contains(&span) {
                    found.push(span);
                }
            }
            found.sort_unstable_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
        }
        found
    }

    /// 该行是否仅包含一张独占一行的块级图片（隐藏标记后无其他正文）。
    pub fn is_block_picture_line(&self, line_start: usize, line_end: usize) -> bool {
        let index = self
            .pictures
            .partition_point(|item| item.range.end <= line_start);
        self.pictures.get(index).is_some_and(|item| {
            item.block && item.range.start >= line_start && item.range.end <= line_end
        })
    }

    /// 实时模式下隐藏块级前缀（`> `、`- ` / `1. `、`- [ ] `、`# `）后的正文起始字节偏移。
    pub fn live_content_start(&self, line_start: usize, line_text: &str) -> usize {
        let line_end = line_start + line_text.len();
        let mut pos = line_start;
        if self.quote_depth(line_start) > 0 {
            pos = pos.max(line_start + quote_prefix_len(line_text));
        }
        if let Some(mark) = self
            .item_mark_at(line_start)
            .filter(|mark| mark.marker.start >= line_start && mark.marker.start < line_end)
        {
            pos = pos.max(mark.content.min(line_end));
        }
        let task_idx = self
            .tasks
            .partition_point(|task| task.range.end <= line_start);
        if let Some(task) = self
            .tasks
            .get(task_idx)
            .filter(|task| task.range.start >= line_start && task.range.end <= line_end)
        {
            let rel_end = task.range.end - line_start;
            let trailing = line_text[rel_end..]
                .chars()
                .next()
                .is_some_and(|ch| ch == ' ' || ch == '\t');
            pos = pos.max((task.range.end + usize::from(trailing)).min(line_end));
        }
        if let Some((_, prefix_end)) = self.heading_prefix_at(line_start, pos, line_text) {
            pos = pos.max(prefix_end);
        }
        pos
    }

    /// 若该行存在 ATX 标题前缀（`# `），返回 `(前缀起点, 正文起点)` 的绝对字节范围。
    pub fn heading_prefix_range(&self, line_start: usize, line_text: &str) -> Option<Span> {
        // 使用解析出的前缀位置，同时支持缩进、引用和列表项中的标题。
        let end = line_start + line_text.len();
        let index = self.headings.partition_point(|h| h.range.end <= line_start);
        let heading = self.headings.get(index)?;
        if heading.underline.is_some() || heading.range.start >= end {
            return None;
        }
        self.markers_in(line_start..end)
            .find(|mark| {
                mark.block && mark.token.start >= line_start && mark.owner == heading.range
                    && line_text.as_bytes().get(mark.token.start - line_start) == Some(&b'#')
            })
            .map(|mark| mark.token.clone())
    }

    fn heading_prefix_at(
        &self,
        line_start: usize,
        search_from: usize,
        line_text: &str,
    ) -> Option<(usize, usize)> {
        let line_end = line_start + line_text.len();
        let idx = self
            .headings
            .partition_point(|heading| heading.range.end <= search_from);
        let heading = self.headings.get(idx).filter(|heading| {
            heading.range.start <= search_from
                && search_from < heading.range.end
                && heading.underline.is_none()
        })?;
        let rel = search_from.saturating_sub(line_start);
        let slice = line_text.get(rel..)?;
        let trimmed = slice.trim_start_matches(' ');
        let lead_spaces = slice.len() - trimmed.len();
        let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
        if hashes != heading.level as usize || hashes == 0 {
            return None;
        }
        let ws = trimmed[hashes..]
            .bytes()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count();
        if ws == 0 && hashes < trimmed.len() {
            return None;
        }
        let prefix_start = search_from + lead_spaces;
        let prefix_end = (prefix_start + hashes + ws).min(line_end);
        Some((prefix_start, prefix_end))
    }

    /// 空选区取 `head`，非空选区取两端的并集。
    pub fn revealed_at(&self, anchor: usize, head: usize) -> Vec<Span> {
        let mut found = self.owners_at(head);
        if anchor != head {
            for span in self.owners_at(anchor) {
                if !found.contains(&span) {
                    found.push(span);
                }
            }
        }
        found
    }

    pub fn markers_in(&self, range: Span) -> impl Iterator<Item = &Mark> {
        self.markers[self.marker_ends.partition_point(|end| *end <= range.start)..]
            .iter()
            .take_while(move |mark| mark.token.start < range.end)
    }

    pub fn styles_in(&self, range: Span) -> impl Iterator<Item = &Styled> {
        self.styles[self.style_ends.partition_point(|end| *end <= range.start)..]
            .iter()
            .take_while(move |item| item.range.start < range.end)
    }

    /// 输入法组合期间的平移：起点之后整体平移，跨起点的区间按编辑量拉伸。
    ///
    /// 与 `patch` 不同，这里不丢弃任何区间——组合期间必须保持整篇排版不变，
    /// 只是把被预编辑替换的源文范围换成 overlay 里的文本长度。
    pub fn shift_for_composition(&mut self, start: usize, removed: usize, inserted: usize) {
        let end = start + removed;
        let delta = inserted as isize - removed as isize;
        if delta == 0 && removed == 0 {
            return;
        }
        for s in &mut self.inline_spans {
            for r in [&mut s.owner, &mut s.open, &mut s.close, &mut s.content] {
                stretch_span(r, start, end, delta);
            }
        }
        for r in &mut self.empty_pairs {
            stretch_span(r, start, end, delta);
        }
        for mark in &mut self.markers {
            stretch_span(&mut mark.token, start, end, delta);
            stretch_span(&mut mark.owner, start, end, delta);
        }
        for item in &mut self.styles {
            stretch_span(&mut item.range, start, end, delta);
        }
        for heading in &mut self.headings {
            stretch_span(&mut heading.range, start, end, delta);
            if let Some(underline) = &mut heading.underline {
                stretch_span(underline, start, end, delta);
            }
        }
        for picture in &mut self.pictures {
            stretch_span(&mut picture.range, start, end, delta);
        }
        for link in &mut self.links {
            stretch_span(&mut link.range, start, end, delta);
        }
        for task in &mut self.tasks {
            stretch_span(&mut task.range, start, end, delta);
        }
        for block in &mut self.code_blocks {
            stretch_span(&mut block.range, start, end, delta);
            stretch_span(&mut block.open_line, start, end, delta);
            stretch_span(&mut block.info_span, start, end, delta);
            stretch_span(&mut block.content, start, end, delta);
            if let Some(close) = &mut block.close_line {
                stretch_span(close, start, end, delta);
            }
        }
        for quote in &mut self.quotes {
            stretch_span(quote, start, end, delta);
        }
        for item in &mut self.items {
            stretch_span(item, start, end, delta);
        }
        for mark in &mut self.item_marks {
            stretch_span(&mut mark.item, start, end, delta);
            stretch_span(&mut mark.marker, start, end, delta);
            if mark.content >= end {
                mark.content = (mark.content as isize + delta) as usize;
            }
        }
        for item in &mut self.replacements {
            stretch_span(&mut item.range, start, end, delta);
        }
        for table in &mut self.tables {
            stretch_span(table, start, end, delta);
        }
        for block in &mut self.blocks {
            stretch_span(&mut block.range, start, end, delta);
        }
        for line in &mut self.front_matter_lines {
            stretch_span(line, start, end, delta);
        }
        for line in &mut self.setext_lines {
            stretch_span(line, start, end, delta);
        }
        if let Some(front) = &mut self.front_matter {
            stretch_span(front, start, end, delta);
        }
        self.rebuild_indices();
    }

    /// 在后台重新解析完成前，同步平移和局部修补字节区间，避免编辑时全屏闪烁回源码。
    pub fn patch(
        &mut self,
        edit: Span,
        inserted_len: usize,
        same_line: bool,
        line_delta: isize,
        updated_table: Option<Span>,
    ) {
        let delta = inserted_len as isize - (edit.end - edit.start) as isize;
        self.inline_spans.retain_mut(|s| {
            let keep = patch_span(&mut s.open, &edit, delta, false)
                && patch_span(&mut s.close, &edit, delta, false)
                && patch_span(&mut s.owner, &edit, delta, true)
                && s.open.end <= s.close.start;
            if keep {
                s.content = s.open.end..s.close.start;
            }
            keep
        });
        self.empty_pairs
            .retain_mut(|s| patch_span(s, &edit, delta, false));

        // 编辑落在定界符上（删掉一部分，或在定界符内部插入）时主动失效该元素：
        // 宁可短暂显示源码，也不要错误地继续加粗/保持链接。
        // 边界插入（`**|`）不算，用户仍可继续往元素里追加内容。
        let touched: Vec<Span> = self
            .markers
            .iter()
            .filter(|mark| {
                let token = &mark.token;
                (edit.start < token.end && token.start < edit.end)
                    || (edit.start == edit.end
                        && token.start < edit.start
                        && edit.start < token.end)
            })
            .map(|mark| mark.owner.clone())
            .collect();

        self.markers.retain_mut(|mark| {
            if mark.token.end <= edit.start {
                patch_span(&mut mark.owner, &edit, delta, same_line)
            } else if mark.token.start >= edit.end {
                shift_span(&mut mark.token, delta);
                mark.owner.start = shift_bound(mark.owner.start, &edit, delta);
                mark.owner.end =
                    (mark.owner.end as isize + delta).max(mark.owner.start as isize) as usize;
                true
            } else {
                false
            }
        });

        self.styles.retain_mut(|item| {
            let stretch =
                same_line && !matches!(item.style, Style::Bullet | Style::Task(_) | Style::Rule);
            !touched.contains(&item.range) && patch_span(&mut item.range, &edit, delta, stretch)
        });

        self.headings.retain_mut(|h| {
            !touched.contains(&h.range) && patch_span(&mut h.range, &edit, delta, same_line)
        });
        self.pictures
            .retain_mut(|p| patch_span(&mut p.range, &edit, delta, false));
        self.links
            .retain_mut(|l| patch_span(&mut l.range, &edit, delta, same_line));
        self.item_marks.retain_mut(|mark| {
            // 标记本身被编辑过就整条失效，等后台重解析重新给出槽位。
            let marker = patch_span(&mut mark.marker, &edit, delta, false);
            let item = patch_span(&mut mark.item, &edit, delta, true);
            mark.content = shift_bound(mark.content, &edit, delta);
            marker && item
        });
        self.replacements
            .retain_mut(|item| patch_span(&mut item.range, &edit, delta, false));
        self.tasks
            .retain_mut(|t| patch_span(&mut t.range, &edit, delta, false));
        self.code_blocks
            .retain_mut(|b| patch_code_block(b, &edit, delta));
        self.quotes
            .retain_mut(|q| patch_span(q, &edit, delta, true));
        self.items
            .retain_mut(|item| patch_span(item, &edit, delta, true));

        // 块模型带行号，跨行编辑要把编辑点之后的块整体平移 `line_delta` 行；
        // 跨越编辑点的块行号已不可靠，丢弃后由后台重解析补齐（只影响一帧）。
        self.blocks.retain_mut(|block| {
            if block.range.end <= edit.start {
                true
            } else if block.range.start >= edit.end {
                shift_span(&mut block.range, delta);
                block.first_line = (block.first_line as isize + line_delta).max(0) as usize;
                block.last_line =
                    (block.last_line as isize + line_delta).max(block.first_line as isize) as usize;
                true
            } else if same_line && edit.start > block.range.start && edit.end <= block.range.end {
                // 行内编辑：块只是变长，行号不变。
                block.range.end = (block.range.end as isize + delta) as usize;
                true
            } else {
                false
            }
        });
        if let Some(front) = &mut self.front_matter {
            if !patch_span(front, &edit, delta, true) {
                self.front_matter = None;
            }
        }
        self.setext_lines
            .retain_mut(|line| patch_span(line, &edit, delta, false));
        self.front_matter_lines
            .retain_mut(|line| patch_span(line, &edit, delta, false));

        let mut inserted_table = updated_table.clone();
        self.tables.retain_mut(|table| {
            if table.end <= edit.start {
                true
            } else if table.start >= edit.end {
                shift_span(table, delta);
                true
            } else if let Some(next) = inserted_table.take() {
                *table = next;
                true
            } else {
                false
            }
        });
        if let Some(next) = inserted_table {
            let pos = self.tables.partition_point(|t| t.start < next.start);
            self.tables.insert(pos, next);
        }

        self.rebuild_indices();
    }

    /// 用「只解析一个块」的结果局部替换已有解析，覆盖 `range`。
    ///
    /// 大文档逐键全文解析太贵，这里只重解析光标所在的块：调用方传入该块的源文切片、
    /// 它在全文中的绝对区间与起始行号，旧条目按「与区间相交」丢弃，新条目整体平移。
    pub fn merge_block(&mut self, slice: &str, range: Span, base_line: usize) {
        self.merge_block_with(slice, range, base_line, MarkdownOptions::default())
    }

    pub fn merge_block_with(
        &mut self,
        slice: &str,
        range: Span,
        base_line: usize,
        options: MarkdownOptions,
    ) {
        if slice.is_empty() {
            return;
        }
        let fresh = Self::parse_fragment(slice, range.start == 0, options);
        let shift = range.start;
        let hit = |span: &Span| span.start < range.end && range.start < span.end;

        self.inline_spans.retain(|s| !hit(&s.owner));
        self.inline_spans
            .extend(fresh.inline_spans.into_iter().map(|mut s| {
                for r in [&mut s.owner, &mut s.open, &mut s.close, &mut s.content] {
                    shift_span(r, shift as isize);
                }
                s
            }));
        self.inline_spans.sort_by_key(|s| s.owner.start);
        self.empty_pairs.retain(|r| !hit(r));
        self.empty_pairs.extend(
            fresh
                .empty_pairs
                .into_iter()
                .map(|r| r.start + shift..r.end + shift),
        );
        self.markers
            .retain(|mark| !(hit(&mark.token) || hit(&mark.owner)));
        self.markers
            .extend(fresh.markers.into_iter().map(|mark| Mark {
                owner: mark.owner.start + shift..mark.owner.end + shift,
                token: mark.token.start + shift..mark.token.end + shift,
                block: mark.block,
            }));
        self.styles.retain(|item| !hit(&item.range));
        self.styles
            .extend(fresh.styles.into_iter().map(|item| Styled {
                range: item.range.start + shift..item.range.end + shift,
                style: item.style,
            }));
        self.headings.retain(|item| !hit(&item.range));
        self.headings
            .extend(fresh.headings.into_iter().map(|heading| {
                Heading {
                    range: heading.range.start + shift..heading.range.end + shift,
                    level: heading.level,
                    title: heading.title,
                    underline: heading
                        .underline
                        .map(|span| span.start + shift..span.end + shift),
                }
            }));
        self.pictures.retain(|item| !hit(&item.range));
        self.pictures
            .extend(fresh.pictures.into_iter().map(|item| Picture {
                range: item.range.start + shift..item.range.end + shift,
                target: item.target,
                alt: item.alt,
                block: item.block,
            }));
        self.tasks.retain(|item| !hit(&item.range));
        self.tasks.extend(fresh.tasks.into_iter().map(|item| Task {
            range: item.range.start + shift..item.range.end + shift,
            checked: item.checked,
        }));
        self.links.retain(|item| !hit(&item.range));
        self.links.extend(fresh.links.into_iter().map(|item| Link {
            range: item.range.start + shift..item.range.end + shift,
            target: item.target,
            label: item.label,
        }));
        self.item_marks
            .retain(|item| !(hit(&item.item) || hit(&item.marker)));
        self.item_marks
            .extend(fresh.item_marks.into_iter().map(|item| ItemMark {
                item: item.item.start + shift..item.item.end + shift,
                marker: item.marker.start + shift..item.marker.end + shift,
                ordered: item.ordered,
                number: item.number,
                delimiter: item.delimiter,
                content: item.content + shift,
            }));
        self.replacements.retain(|item| !hit(&item.range));
        self.replacements
            .extend(fresh.replacements.into_iter().map(|item| Replacement {
                range: item.range.start + shift..item.range.end + shift,
                text: item.text,
            }));
        self.code_blocks.retain(|item| !hit(&item.range));
        self.code_blocks
            .extend(fresh.code_blocks.into_iter().map(|item| {
                CodeBlock {
                    range: item.range.start + shift..item.range.end + shift,
                    fenced: item.fenced,
                    language: item.language,
                    open_line: item.open_line.start + shift..item.open_line.end + shift,
                    info_span: item.info_span.start + shift..item.info_span.end + shift,
                    content: item.content.start + shift..item.content.end + shift,
                    close_line: item
                        .close_line
                        .map(|span| span.start + shift..span.end + shift),
                }
            }));
        self.quotes.retain(|item| !hit(item));
        self.quotes.extend(
            fresh
                .quotes
                .into_iter()
                .map(|span| span.start + shift..span.end + shift),
        );
        self.items.retain(|item| !hit(item));
        self.items.extend(
            fresh
                .items
                .into_iter()
                .map(|span| span.start + shift..span.end + shift),
        );
        self.tables.retain(|item| !hit(item));
        self.tables.extend(
            fresh
                .tables
                .into_iter()
                .map(|span| span.start + shift..span.end + shift),
        );
        self.blocks.retain(|item| !hit(&item.range));
        self.blocks
            .extend(fresh.blocks.into_iter().map(|item| Block {
                range: item.range.start + shift..item.range.end + shift,
                kind: item.kind,
                first_line: item.first_line + base_line,
                last_line: item.last_line + base_line,
            }));
        self.setext_lines.retain(|item| !hit(item));
        self.setext_lines.extend(
            fresh
                .setext_lines
                .into_iter()
                .map(|span| span.start + shift..span.end + shift),
        );
        self.front_matter_lines.retain(|item| !hit(item));
        self.front_matter_lines.extend(
            fresh
                .front_matter_lines
                .into_iter()
                .map(|span| span.start + shift..span.end + shift),
        );
        if range.start == 0 {
            // 只有文档开头才可能重新识别出 front matter。
            self.front_matter = fresh.front_matter.map(|span| span.start..span.end);
        }

        self.markers.sort_by_key(|mark| mark.token.start);
        self.styles.sort_by_key(|item| item.range.start);
        self.pictures.sort_by_key(|item| item.range.start);
        self.tasks.sort_by_key(|item| item.range.start);
        self.links.sort_by_key(|item| item.range.start);
        self.item_marks.sort_by_key(|item| item.item.start);
        self.replacements.sort_by_key(|item| item.range.start);
        self.setext_lines.sort_by_key(|item| item.start);
        self.blocks.sort_by(|a, b| {
            a.first_line
                .cmp(&b.first_line)
                .then(b.last_line.cmp(&a.last_line))
        });
        self.rebuild_indices();
    }

    /// 同步翻转或恢复指定任务标记范围的勾选状态，避免点击任务框后等待异步重解析时闪回源码。
    pub fn set_task_checked(&mut self, range: &Span, checked: bool) {
        if let Some(task) = self.tasks.iter_mut().find(|t| t.range == *range) {
            task.checked = checked;
        } else {
            let pos = self.tasks.partition_point(|t| t.range.start < range.start);
            self.tasks.insert(
                pos,
                Task {
                    range: range.clone(),
                    checked,
                },
            );
        }

        if let Some(item) = self
            .styles
            .iter_mut()
            .find(|s| s.range == *range && matches!(s.style, Style::Task(_)))
        {
            item.style = Style::Task(checked);
        } else {
            let pos = self.styles.partition_point(|s| s.range.start < range.start);
            self.styles.insert(
                pos,
                Styled {
                    range: range.clone(),
                    style: Style::Task(checked),
                },
            );
            self.style_ends = prefix_ends(self.styles.iter().map(|item| item.range.end));
        }
    }

    /// 同步插入新任务行对应的项目符号与复选框标记，避免回车新建任务时短暂闪现源码。
    pub fn insert_task(&mut self, bullet: Option<usize>, range: &Span, checked: bool) {
        if let Some(b) = bullet {
            let b_range = b..b + 1;
            if !self
                .styles
                .iter()
                .any(|s| s.range == b_range && matches!(s.style, Style::Bullet))
            {
                let pos = self.styles.partition_point(|s| s.range.start < b);
                self.styles.insert(
                    pos,
                    Styled {
                        range: b_range,
                        style: Style::Bullet,
                    },
                );
            }
        }
        self.set_task_checked(range, checked);
        self.style_ends = prefix_ends(self.styles.iter().map(|item| item.range.end));
    }
}

/// 组合态平移：完全在编辑区之前的不动，之后整体位移，重叠的按增量拉伸终点。
fn stretch_span(span: &mut Span, start: usize, end: usize, delta: isize) {
    if span.end <= start {
        return;
    }
    if span.start >= end {
        shift_span(span, delta);
        return;
    }
    // 落在被替换文本内的右端点映射到预编辑文本末尾，避免切开汉字。
    let next_end = (span.end.max(end) as isize + delta) as usize;
    span.end = next_end;
    if span.start > start {
        span.start = start;
    }
}

fn shift_bound(offset: usize, edit: &Span, delta: isize) -> usize {
    if offset <= edit.start {
        offset
    } else if offset >= edit.end {
        (offset as isize + delta) as usize
    } else {
        edit.start
    }
}

fn shift_span(span: &mut Span, delta: isize) {
    span.start = (span.start as isize + delta) as usize;
    span.end = (span.end as isize + delta) as usize;
}

fn patch_span(span: &mut Span, edit: &Span, delta: isize, stretch_interior: bool) -> bool {
    if span.end <= edit.start {
        true
    } else if span.start >= edit.end {
        shift_span(span, delta);
        true
    } else if stretch_interior && edit.start > span.start && edit.end <= span.end {
        let next_end = span.end as isize + delta;
        if next_end > span.start as isize {
            span.end = next_end as usize;
            true
        } else {
            false
        }
    } else {
        false
    }
}

fn patch_code_block(block: &mut CodeBlock, edit: &Span, delta: isize) -> bool {
    if block.range.end <= edit.start {
        return true;
    }
    if block.range.start >= edit.end {
        shift_span(&mut block.range, delta);
        shift_span(&mut block.open_line, delta);
        shift_span(&mut block.info_span, delta);
        shift_span(&mut block.content, delta);
        if let Some(close) = &mut block.close_line {
            shift_span(close, delta);
        }
        return true;
    }
    if !block.fenced {
        let ok = patch_span(&mut block.range, edit, delta, true);
        if ok {
            block.open_line = block.range.start..block.range.start;
            block.info_span = block.range.start..block.range.start;
            block.content = block.range.clone();
        }
        return ok;
    }
    if edit.start >= block.content.start && edit.end <= block.content.end {
        let next_content_end = block.content.end as isize + delta;
        let next_range_end = block.range.end as isize + delta;
        if next_content_end < block.content.start as isize
            || next_range_end <= block.range.start as isize
        {
            return false;
        }
        block.content.end = next_content_end as usize;
        block.range.end = next_range_end as usize;
        if let Some(close) = &mut block.close_line {
            shift_span(close, delta);
        }
        return true;
    }
    if edit.start >= block.info_span.start && edit.end <= block.info_span.end {
        let next_info_end = block.info_span.end as isize + delta;
        if next_info_end < block.info_span.start as isize {
            return false;
        }
        block.info_span.end = next_info_end as usize;
        block.open_line.end =
            (block.open_line.end as isize + delta).max(block.open_line.start as isize) as usize;
        shift_span(&mut block.content, delta);
        if let Some(close) = &mut block.close_line {
            shift_span(close, delta);
        }
        block.range.end =
            (block.range.end as isize + delta).max(block.range.start as isize) as usize;
        return true;
    }
    false
}

fn prefix_ends(values: impl Iterator<Item = usize>) -> Vec<usize> {
    values
        .scan(0, |maximum, end| {
            *maximum = (*maximum).max(end);
            Some(*maximum)
        })
        .collect()
}

/// 识别允许参与行内排版的标签，其他 HTML 交给原文显示。
fn inline_html_tag(raw: &str) -> Option<(&str, bool)> {
    let inner = raw.strip_prefix('<')?.strip_suffix('>')?.trim();
    if inner.ends_with('/') { return None; }
    let tag = inner.trim_start_matches('/').split_ascii_whitespace().next()?;
    matches!(tag, "u" | "kbd" | "mark" | "span" | "s" | "del" | "sup" | "sub")
        .then_some((tag, inner.starts_with('/')))
}

/// 按属性边界查找引号包围的 style 值，跳过其他属性的完整值。
fn html_style(raw: &str) -> Option<&str> {
    let mut rest = raw.get(raw.find(char::is_whitespace)?..)?.trim_start();
    while !rest.is_empty() {
        let (name, value) = rest.split_once('=')?;
        let value = value.trim_start();
        let quote = value.chars().next()?;
        if !matches!(quote, '\'' | '"') { return None; }
        let (body, tail) = value[1..].split_once(quote)?;
        if name.trim() == "style" { return Some(body); }
        rest = tail.trim_start();
    }
    None
}

/// 样本涉及的短码和 Unicode 表情，供解析与编辑候选共用。
pub const EMOJI_CODES: &[(&str, &str)] = &[
    ("smile", "😄"), ("rocket", "🚀"), ("tada", "🎉"), ("sparkles", "✨"),
    ("white_check_mark", "✅"), ("warning", "⚠️"), ("bulb", "💡"), ("book", "📖"),
];

/// 只替换普通文本中的已知短码，保留原始字节供源码编辑与撤销使用。
fn scan_emoji(raw: &str, start: usize, result: &mut Markdown) {
    let mut cursor = 0;
    while let Some(open) = raw[cursor..].find(':') {
        let open = cursor + open;
        let tail = &raw[open + 1..];
        let len = tail.bytes().take_while(|b| b.is_ascii_lowercase() || *b == b'_').count();
        cursor = open + 1;
        if !tail[len..].starts_with(':') || len == 0 {
            continue;
        }
        let Some(&(_, glyph)) = EMOJI_CODES.iter().find(|(name, _)| *name == &tail[..len]) else {
            continue;
        };
        cursor += len + 1;
        result.replacements.push(Replacement { range: start + open..start + cursor, text: glyph.into() });
    }
}

/// 把 `Event::Text` 的解码文本与源文逐字符对齐，为转义与实体生成替换映射。
///
/// 对齐一旦失败（解码文本与源文长度/内容不一致）就放弃整段，宁可显示原样
/// 也不能错位替换。逐字符校验保证替换只发生在「源文 token 与解码字符一一对应」的地方。
fn text_replacements(source: &str, range: &Span, decoded: &str) -> Vec<Replacement> {
    let mut result = Vec::new();
    let slice = match source.get(range.clone()) {
        Some(slice) => slice,
        None => return result,
    };
    let bytes = slice.as_bytes();
    let mut si = 0;
    let mut di = 0;
    while si < bytes.len() && di < decoded.len() {
        let b = bytes[si];
        if b == b'\\' && bytes.get(si + 1).is_some_and(u8::is_ascii_punctuation) {
            let escaped = slice[si + 1..].chars().next();
            let shown = decoded[di..].chars().next();
            if escaped.is_some() && escaped == shown {
                let ch = escaped.unwrap();
                result.push(Replacement {
                    range: range.start + si..range.start + si + 2,
                    text: ch.to_string(),
                });
                si += 2;
                di += ch.len_utf8();
                continue;
            }
        }
        if b == b'&'
            && let Some(semi) = slice[si..].find(';')
            && semi <= 32
            && !slice[si + 1..si + semi]
                .bytes()
                .any(|c| c.is_ascii_whitespace())
        {
            let token = &slice[si..si + semi + 1];
            let shown = decoded[di..].chars().next();
            if shown.is_some() && decode_entity(token) == shown {
                let ch = shown.unwrap();
                result.push(Replacement {
                    range: range.start + si..range.start + si + semi + 1,
                    text: ch.to_string(),
                });
                si += semi + 1;
                di += ch.len_utf8();
                continue;
            }
        }
        // 逐字符对齐校验：不一致说明有未覆盖的解码规则，放弃整段。
        let raw = slice[si..].chars().next();
        let shown = decoded[di..].chars().next();
        if raw.is_none() || shown.is_none() || raw != shown {
            result.clear();
            return result;
        }
        si += raw.unwrap().len_utf8();
        di += shown.unwrap().len_utf8();
    }
    result
}

/// 最小 HTML 实体表：覆盖技术写作常见符号，其余交给「显示原样」。
fn decode_entity(token: &str) -> Option<char> {
    let body = token.strip_prefix('&')?.strip_suffix(';')?;
    if let Some(number) = body.strip_prefix('#') {
        let value = if let Some(hex) = number.strip_prefix(['x', 'X']) {
            u32::from_str_radix(hex, 16).ok()?
        } else {
            number.parse::<u32>().ok()?
        };
        return char::from_u32(value);
    }
    Some(match body {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "hellip" => '…',
        "mdash" => '—',
        "ndash" => '–',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "times" => '×',
        "divide" => '÷',
        "plusmn" => '±',
        "deg" => '°',
        "middot" => '·',
        "bull" => '•',
        "sect" => '§',
        "para" => '¶',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "cent" => '¢',
        "larr" => '←',
        "rarr" => '→',
        "uarr" => '↑',
        "darr" => '↓',
        "le" => '≤',
        "ge" => '≥',
        "ne" => '≠',
        "infin" => '∞',
        _ => return None,
    })
}

/// 这些区域内不做本地扫描：代码里 `\` 与 `http://` 都是普通文本，
/// 链接语法内部（包括 URL 部分）也不需要再识别。
fn skip_ranges(result: &Markdown) -> Vec<Span> {
    let mut skip: Vec<Span> = result
        .code_blocks
        .iter()
        .map(|block| block.range.clone())
        .collect();
    skip.extend(
        result
            .styles
            .iter()
            .filter(|style| matches!(style.style, Style::Code | Style::Link | Style::FrontMatter))
            .map(|style| style.range.clone()),
    );
    skip.sort_by_key(|span| span.start);
    skip
}

/// 兼容中文标签后紧接正文的写法，例如双星号包住“输入：”后直接跟变量名。
fn scan_strong_labels(text: &str, run: Span, result: &mut Markdown) {
    let raw = &text[run.clone()];
    if !raw.contains("：**") {
        return;
    }
    let mut opening = None;
    for (relative, _) in raw.match_indices("**") {
        let pos = run.start + relative;
        let before = &text[..pos];
        let after = &text[pos + 2..];
        if before.ends_with('*') || after.starts_with('*')
            || before.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
        {
            continue;
        }
        if before.ends_with('：') && after.starts_with(char::is_alphanumeric)
            && let Some(start) = opening.take()
        {
            let owner = start..pos + 2;
            add_marks(result, &owner, [start..start + 2, pos..pos + 2]);
            result.styles.push(Styled { range: owner, style: Style::Strong });
        } else {
            opening = after.chars().next().filter(|c| !c.is_whitespace()).map(|_| pos);
        }
    }
}

/// GFM 风格的裸 URL 自动链接。pulldown-cmark 0.13 的 `ENABLE_GFM` 只作用于
/// 引用标签（`> [!NOTE]`），不支持裸 URL，因此这里本地识别。
fn scan_bare_urls(text: &str, result: &mut Markdown) {
    let skip = skip_ranges(result);
    let skipped = |offset: usize| -> bool {
        let index = skip.partition_point(|span| span.start <= offset);
        index > 0 && offset < skip[index - 1].end
    };
    let mut push = |start: usize, end: usize| {
        let span = start..end;
        let target = text[span.clone()].to_owned();
        result.links.push(Link {
            range: span.clone(),
            target,
            label: String::new(),
        });
        result.styles.push(Styled {
            range: span,
            style: Style::Link,
        });
    };
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let is_scheme = (bytes[i..].starts_with(b"https://") || bytes[i..].starts_with(b"http://"))
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric());
        if is_scheme && !skipped(i) {
            let mut end = i;
            while end < bytes.len() {
                let ch = text[end..].chars().next().unwrap();
                if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'' | '`') {
                    break;
                }
                end += ch.len_utf8();
            }
            // GFM 会去掉结尾的标点与不成对的右括号。
            while end > i {
                let ch = text[..end].chars().next_back().unwrap();
                if matches!(ch, '.' | ',' | ';' | ':' | '!' | '?' | '*' | '_' | '~') {
                    end -= ch.len_utf8();
                    continue;
                }
                if ch == ')' {
                    let opens = text[i..end].matches('(').count();
                    let closes = text[i..end].matches(')').count();
                    if closes > opens {
                        end -= 1;
                        continue;
                    }
                }
                break;
            }
            if end > i + 8 {
                push(i, end);
                i = end;
                continue;
            }
        }
        i += 1;
    }
}

/// 转义序列的显示替换。被转义的字符由 pulldown 拆成独立事件，反斜杠本身
/// 不在任何事件里，只能按源文补扫。`\` + 反斜杠也算一对。
fn scan_escapes(text: &str, result: &mut Markdown) {
    let skip = skip_ranges(result);
    let skipped = |offset: usize| -> bool {
        let index = skip.partition_point(|span| span.start <= offset);
        index > 0 && offset < skip[index - 1].end
    };
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        // 补扫是顺序进行的，前面刚写入的替换也要挡住，避免 `\\` 被重复处理。
        let covered = bytes[i] == b'\\' && result
            .replacements
            .iter()
            .any(|item| item.range.contains(&i));
        if bytes[i] == b'\\' && bytes[i + 1].is_ascii_punctuation() && !skipped(i) && !covered {
            result.replacements.push(Replacement {
                range: i..i + 2,
                text: text[i + 1..].chars().next().unwrap().to_string(),
            });
            i += 2;
            continue;
        }
        i += 1;
    }
}

/// 本地扫描 `==高亮==`。pulldown-cmark 没有这个扩展，跳过代码块、行内代码
/// 与链接（URL 里可能出现 `==`），同一行内成对才生效。
fn scan_highlights(text: &str, result: &mut Markdown) {
    let skip = skip_ranges(result);
    let skipped = |offset: usize| -> bool {
        let index = skip.partition_point(|span| span.start <= offset);
        index > 0 && offset < skip[index - 1].end
    };

    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'=' && bytes[i + 1] == b'=' && !skipped(i) {
            let line_end = text[i..].find('\n').map_or(text.len(), |at| i + at);
            let mut j = i + 2;
            let mut close = None;
            while j + 1 < line_end {
                if bytes[j] == b'=' && bytes[j + 1] == b'=' && !skipped(j) {
                    close = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(end) = close
                && !text[i + 2..end].trim().is_empty()
            {
                let span = i..end + 2;
                add_marks(result, &span, [i..i + 2, end..end + 2]);
                result.styles.push(Styled {
                    range: span,
                    style: Style::Highlight,
                });
                i = end + 2;
                continue;
            }
        }
        i += 1;
    }
}

/// 扫描词内上标 `X^2^` 与下标 `H~2~O`（pulldown-cmark 受 CommonMark 侧翼限制无法识别词内 `^`/`~`）。
fn scan_sup_sub(text: &str, options: MarkdownOptions, result: &mut Markdown) {
    let mut skip = skip_ranges(result);
    skip.extend(
        result
            .styles
            .iter()
            .filter(|style| {
                matches!(
                    style.style,
                    Style::Math | Style::Strike | Style::Superscript | Style::Subscript
                )
            })
            .map(|style| style.range.clone()),
    );
    skip.extend(result.markers.iter().map(|mark| mark.token.clone()));
    skip.sort_by_key(|span| span.start);

    let skipped = |offset: usize| -> bool {
        let index = skip.partition_point(|span| span.start <= offset);
        index > 0 && offset < skip[index - 1].end
    };
    let escaped = |offset: usize| -> bool {
        text[..offset]
            .bytes()
            .rev()
            .take_while(|&b| b == b'\\')
            .count()
            % 2
            == 1
    };

    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i];
        let style = match ch {
            b'^' if options.superscript => Some(Style::Superscript),
            b'~' if options.subscript => Some(Style::Subscript),
            _ => None,
        };
        let Some(style) = style else {
            i += 1;
            continue;
        };
        let single = (i == 0 || bytes[i - 1] != ch) && bytes.get(i + 1) != Some(&ch);
        if !single || skipped(i) || escaped(i) {
            i += 1;
            continue;
        }
        let line_end = text[i..].find(['\r', '\n']).map_or(text.len(), |at| i + at);
        let mut j = i + 1;
        let mut spaces = Vec::new();
        let mut close = None;
        while j < line_end {
            if skipped(j) {
                break;
            }
            if bytes[j] == b'\\' && j + 1 < line_end {
                if bytes[j + 1] == b' ' {
                    spaces.push(j..j + 2);
                }
                j += 2;
                continue;
            }
            if bytes[j] == ch {
                if bytes.get(j + 1) != Some(&ch) && j > i + 1 {
                    close = Some(j);
                }
                break;
            }
            let next = text[j..].chars().next().unwrap();
            if next.is_whitespace() {
                break;
            }
            j += next.len_utf8();
        }
        if let Some(end) = close {
            let span = i..end + 1;
            add_marks(result, &span, [i..i + 1, end..end + 1]);
            result.styles.push(Styled { range: span, style });
            for space in spaces {
                result.replacements.push(Replacement {
                    range: space,
                    text: " ".into(),
                });
            }
            i = end + 1;
            continue;
        }
        i += 1;
    }
}

/// 图片是否独占一行：整行去掉空白后就是图片语法本身。
///
/// Typora 区分块级与行内图片：块级按正文宽度居中，行内随文字排版。
/// 这里只看单行（跨行 alt 极少见），代价是跨行写法按行内处理。
fn picture_is_block(text: &str, range: &Span) -> bool {
    let Some(before) = text.get(..range.start) else {
        return false;
    };
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    let Some(after) = text.get(range.end..) else {
        return false;
    };
    let line_end = after
        .find('\n')
        .map_or(text.len(), |index| range.end + index);
    let Some(line) = text.get(line_start..line_end) else {
        return false;
    };
    let Some(token) = text.get(range.clone()) else {
        return false;
    };
    !token.trim().is_empty() && line.trim() == token.trim()
}

fn link_label_end(source: &str) -> Option<usize> {
    let mut depth = 0;
    let mut escaped = false;
    for (index, ch) in source.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}
