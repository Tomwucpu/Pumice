use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

pub type Span = Range<usize>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Heading(u8),
    Strong,
    Emphasis,
    Code,
    Strike,
    Link,
    Quote,
    Bullet,
    Task(bool),
    Rule,
    /// YAML front matter 正文，渲染层按紧凑等宽块显示。
    FrontMatter,
}

#[derive(Clone, Debug)]
pub struct Mark {
    pub owner: Span,
    pub token: Span,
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
    List {
        ordered: bool,
    },
    ListItem {
        ordered: bool,
    },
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

#[derive(Default, Clone)]
pub struct Markdown {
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

fn add_marks(analysis: &mut Markdown, owner: &Span, tokens: impl IntoIterator<Item = Span>) {
    analysis.markers.extend(
        tokens
            .into_iter()
            .filter(|token| !token.is_empty())
            .map(|token| Mark {
                owner: owner.clone(),
                token,
            }),
    );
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
    starts.partition_point(|start| *start <= offset).saturating_sub(1)
}

fn push_block(blocks: &mut Vec<Block>, kind: BlockKind, start: usize, end: usize, starts: &[usize]) {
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
        let mut result = Self::default();
        let options = Options::ENABLE_TABLES
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
        let starts = line_starts(text);
        let mut heading: Option<Heading> = None;
        let mut picture: Option<Picture> = None;
        let mut link: Option<Link> = None;
        let mut blocks: Vec<Block> = Vec::new();
        let mut open: Vec<(BlockKind, usize)> = Vec::new();
        let mut lists: Vec<bool> = Vec::new();
        for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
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
                        add_marks(&mut result, &range, [offset..end]);
                        if hashes > 0
                            && closing > end - range.start
                            && tail.as_bytes()[closing - 1].is_ascii_whitespace()
                        {
                            add_marks(
                                &mut result,
                                &range,
                                [range.start + closing - 1..range.start + tail.len()],
                            );
                        }
                    } else if let Some(i) = source.trim_end_matches(['\r', '\n']).rfind('\n') {
                        // Setext 标题：下划线并入标题块，渲染时按零高度行处理。
                        let line = range.start + i + 1
                            ..range.start + source.trim_end_matches(['\r', '\n']).len();
                        add_marks(&mut result, &range, [line.clone()]);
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
                Event::Start(Tag::BlockQuote(_)) => {
                    open.push((BlockKind::Quote, range.start));
                    result.quotes.push(range.clone());
                    let mut start = range.start;
                    for line in source.split_inclusive('\n') {
                        let trimmed = line.trim_start_matches(' ');
                        let offset = start + line.len() - trimmed.len();
                        if trimmed.starts_with('>') {
                            let end =
                                offset + 1 + usize::from(trimmed.as_bytes().get(1) == Some(&b' '));
                            add_marks(&mut result, &(start..start + line.len()), [offset..end]);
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
                        add_marks(&mut result, &marker, [marker.clone()]);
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
                Event::Start(Tag::Paragraph) => {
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
                        add_marks(&mut result, &value.range, [value.range.clone()]);
                        result.pictures.push(value);
                    }
                    None
                }
                Event::Start(Tag::MetadataBlock(_)) => {
                    open.push((BlockKind::FrontMatter, range.start));
                    continue;
                }
                Event::End(TagEnd::MetadataBlock(_)) => {
                    let end = range.end;
                    let start = open.pop().map_or(end, |(_, start)| start);
                    let block = start..end;
                    let body = text.get(block.clone()).unwrap_or("");
                    let without_newline = body.trim_end_matches(['\r', '\n']);
                    let mut fences = Vec::new();
                    // 开围栏：块的第一行。
                    let open_len = body.find('\n').unwrap_or(body.len());
                    fences.push(start..start + open_len);
                    // 闭围栏：块的最后一行且必须是 `---` 或 `...`。
                    let last_start = without_newline.rfind('\n').map_or(0, |i| i + 1);
                    let last = without_newline[last_start..].trim_end();
                    if last_start > 0 && matches!(last, "---" | "...") {
                        fences.push(start + last_start..start + without_newline.len());
                    }
                    add_marks(&mut result, &block, fences.clone());
                    result.front_matter_lines.extend(fences);
                    result.styles.push(Styled {
                        range: block.clone(),
                        style: Style::FrontMatter,
                    });
                    result.front_matter = Some(block.clone());
                    push_block(&mut blocks, BlockKind::FrontMatter, block.start, block.end, &starts);
                    None
                }
                Event::Text(value) => {
                    if let Some(heading) = &mut heading {
                        heading.title.push_str(&value);
                    }
                    if let Some(picture) = &mut picture {
                        picture.alt.push_str(&value);
                    }
                    if let Some(link) = &mut link {
                        link.label.push_str(&value);
                    }
                    None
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
                Event::Rule => {
                    let token =
                        range.start..range.start + source.trim_end_matches(['\r', '\n']).len();
                    add_marks(&mut result, &range, [token]);
                    push_block(&mut blocks, BlockKind::Rule, range.start, range.end, &starts);
                    Some(Style::Rule)
                }
                _ => None,
            };
            if let Some(style) = style {
                result.styles.push(Styled { range, style });
            }
        }
        result.pictures.sort_by_key(|item| item.range.start);
        result.links.sort_by_key(|link| link.range.start);
        result.item_marks.sort_by_key(|mark| mark.item.start);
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
        result.rebuild_indices();
        result
    }

    fn rebuild_indices(&mut self) {
        self.marker_ends = prefix_ends(self.markers.iter().map(|mark| mark.token.end));
        self.style_ends = prefix_ends(self.styles.iter().map(|item| item.range.end));
        self.owners.clear();
        self.owners
            .extend(self.markers.iter().map(|mark| mark.owner.clone()));
        self.owners.sort_unstable_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
        self.owners.dedup();
        self.owner_ends = self
            .owners
            .iter()
            .scan(0, |maximum, span| {
                *maximum = (*maximum).max(span.end);
                Some(*maximum)
            })
            .collect();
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
        let index = self.blocks.partition_point(|block| block.first_line <= line);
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

    /// 光标所在元素及其全部祖先的 owner，由外向内。
    ///
    /// 揭示规则依赖它：光标停在 `# **粗**` 里时，`#` 与 `**` 必须同时可见；
    /// 跨行元素（粗体、链接）也能在中间行被揭示。
    pub fn owners_at(&self, offset: usize) -> Vec<Span> {
        let index = self.owners.partition_point(|span| span.start <= offset);
        let mut found = Vec::new();
        for k in (0..index).rev() {
            if self.owner_ends[k] <= offset {
                break;
            }
            let span = &self.owners[k];
            if span.start <= offset && offset < span.end {
                found.push(span.clone());
            }
        }
        found.reverse();
        found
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
            let stretch = same_line
                && !matches!(item.style, Style::Bullet | Style::Task(_) | Style::Rule);
            patch_span(&mut item.range, &edit, delta, stretch)
        });

        self.headings
            .retain_mut(|h| patch_span(&mut h.range, &edit, delta, same_line));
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
                block.last_line = (block.last_line as isize + line_delta)
                    .max(block.first_line as isize) as usize;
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
    let next_end = (span.end as isize + delta).max(start as isize) as usize;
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
        block.open_line.end = (block.open_line.end as isize + delta)
            .max(block.open_line.start as isize) as usize;
        shift_span(&mut block.content, delta);
        if let Some(close) = &mut block.close_line {
            shift_span(close, delta);
        }
        block.range.end = (block.range.end as isize + delta)
            .max(block.range.start as isize) as usize;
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
    let line_end = after.find('\n').map_or(text.len(), |index| range.end + index);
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
