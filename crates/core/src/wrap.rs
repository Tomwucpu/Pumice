//! 统一安全换行规则引擎（纯逻辑、零新增外部依赖，复用 `unicode-segmentation` 字形簇）。
//!
//! 对标 Typora 1.14.18（Chromium Blink）：
//! - 普通正文、代码块与源码模式：`word-break: normal; overflow-wrap: break-word;`
//! - URL、链接与展开态图片语法区间：`break_all`（仍遵守字形簇完整性与避头尾禁则）
//! - 标点禁则：行首禁则（避头）、行尾禁则（避尾）、不可拆连续符号（`……`/`——`）、半角中缀保护（`1.14.18`/`foo.bar`/`a:b`）与挤下（Push-out）。

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

/// 换行语义字符类别（精简版 UAX #14 + CSS Text `line-break: normal`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BreakClass {
    /// 可折行空白（ASCII 空格、`'\t'` 等；不含 NBSP）。
    Space,
    /// 行尾禁则：全角/中文开括号与开引号、货币前缀等（允许前断，禁止后断）。
    OpenWide,
    /// 行尾禁则：半角开括号 `(` `[` `{`（禁止后断，且前接 `Word` 时禁止前断以保护 `foo(bar)`）。
    OpenAscii,
    /// 行首禁则：全角/中文闭标点与标点后缀（禁止前断，允许后断）。
    CloseWide,
    /// 行首禁则：半角闭括号与感叹/问号/百分号 `)` `]` `}` `!` `?` `%`（禁止前断，允许后断）。
    CloseAscii,
    /// 半角中缀分隔符 `.` `,` `:` `;`（禁止前断；后接 `Word`/标点/空白/不可拆时禁止后断，后接表意文字时允许后断）。
    InfixSep,
    /// 不可拆省略号：`…`、`‥`（相邻同组禁止断开，与破折号区分以便 `……——` 之间可断）。
    Ellipsis,
    /// 不可拆破折号/横线：`—`、`―`、`─` 等（相邻同组禁止断开）。
    Dash,
    /// CJK 表意文字、非小型假名、韩文等（前后均可自然折行，除非被邻接禁则阻止）。
    Ideograph,
    /// 连续词内字符（字母、数字、拉丁扩展、西里尔、`_`、`'`、`-`、`$`、`@`、`#`、URL 符号、NBSP 等）。
    Word,
    /// 原子内嵌对象占位符（`\u{FFFC}` 公式/图片/Ruby 片段），前后可断但仍受邻接避头尾约束。
    Object,
    /// 其他符号（Emoji、箭头等），前后可断但仍受邻接避头尾约束。
    Other,
}

/// 单个不可拆字形簇（或原子对象）及其前导换行合法性。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphemeUnit {
    /// 在输入文本中的 UTF-8 字节区间。
    pub byte_range: Range<usize>,
    /// 是否允许在该单元之前安全换行（`byte_range.start == 0` 时恒为 `false`）。
    pub legal_break_before: bool,
    /// 该单元是否为可折行空白。
    pub is_whitespace: bool,
}

/// 行打包输入项（按像素推进宽与禁则标记描述单个字形簇/原子对象）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BreakItem {
    /// 该单元自身水平推进宽（含附着在其上的外边距/前置图标/首尾内边距）。
    pub advance: f32,
    /// 若恰好在本单元之前切分换行、导致前一单元变为子行末尾时，前一子行需额外预留的像素宽（如被拆分的行内代码胶囊右内边距）。
    pub prev_trailing_pad: f32,
    /// 若恰好在本单元之后作为子行末尾时，当前子行需额外预留的像素宽。
    pub self_trailing_pad: f32,
    /// 是否允许在本单元之前合法换行。
    pub legal_before: bool,
    /// 是否为空白单元。
    pub is_whitespace: bool,
}

impl BreakItem {
    pub const fn new(advance: f32, legal_before: bool, is_whitespace: bool) -> Self {
        Self {
            advance,
            prev_trailing_pad: 0.0,
            self_trailing_pad: 0.0,
            legal_before,
            is_whitespace,
        }
    }
}

/// 判断字符是否属于可自然折行的 CJK 表意文字 / 假名 / 韩文（不含全角标点与括号）。
pub fn is_ideograph(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3041..=0x3096
            | 0x309D..=0x309F
            | 0x30A1..=0x30FA
            | 0x30FD..=0x30FF
            | 0x3105..=0x312F
            | 0x3131..=0x318E
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA48F
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2FA1F
    ) && !is_small_kana(ch)
}

fn is_small_kana(ch: char) -> bool {
    matches!(
        ch,
        'ぁ' | 'ぃ'
            | 'ぅ'
            | 'ぇ'
            | 'ぉ'
            | 'っ'
            | 'ゃ'
            | 'ゅ'
            | 'ょ'
            | 'ゎ'
            | 'ゕ'
            | 'ゖ'
            | 'ァ'
            | 'ィ'
            | 'ゥ'
            | 'ェ'
            | 'ォ'
            | 'ッ'
            | 'ャ'
            | 'ュ'
            | 'ョ'
            | 'ヮ'
            | 'ヵ'
            | 'ヶ'
            | 'ㇰ'..='ㇿ'
    )
}

fn classify_char(ch: char) -> BreakClass {
    if ch == '\u{FFFC}' {
        return BreakClass::Object;
    }
    if matches!(ch, '\u{00A0}' | '\u{202F}' | '\u{FEFF}' | '\u{2060}') {
        return BreakClass::Word;
    }
    if ch.is_whitespace() {
        return BreakClass::Space;
    }
    match ch {
        '(' | '[' | '{' => return BreakClass::OpenAscii,
        '（' | '［' | '｛' | '《' | '〈' | '「' | '『' | '【' | '〔' | '〖' | '〘' | '〚'
        | '〝' | '“' | '‘' | '￥' | '＄' => return BreakClass::OpenWide,
        ')' | ']' | '}' | '!' | '?' | '%' => return BreakClass::CloseAscii,
        '.' | ',' | ':' | ';' => return BreakClass::InfixSep,
        '，' | '。' | '！' | '？' | '；' | '：' | '、' | '）' | '］' | '｝' | '》' | '〉'
        | '」' | '』' | '】' | '〕' | '〗' | '〙' | '〛' | '〞' | '〟' | '”' | '’' | '．'
        | '､' | '｡' | '・' | 'ー' | '～' | '％' | '‰' | '℃' | '℉' | '〃' | '々' | 'ゝ' | 'ゞ'
        | 'ヽ' | 'ヾ' | '゛' | '゜' | 'ｰ' | 'ﾟ' | 'ﾞ' | '·' => return BreakClass::CloseWide,
        '…' | '‥' => return BreakClass::Ellipsis,
        '—' | '―' | '─' | '━' | '═' => return BreakClass::Dash,
        _ => {}
    }
    if is_small_kana(ch) {
        return BreakClass::CloseWide;
    }
    if is_ideograph(ch) {
        return BreakClass::Ideograph;
    }
    if ch.is_ascii_alphanumeric()
        || matches!(
            ch,
            '\u{00C0}'..='\u{00FF}'
                | '\u{0100}'..='\u{017F}'
                | '\u{0180}'..='\u{024F}'
                | '\u{0370}'..='\u{03FF}'
                | '\u{0400}'..='\u{04FF}'
                | '-'
                | '_'
                | '\''
                | '$'
                | '@'
                | '#'
                | '^'
                | '~'
                | '='
                | '+'
                | '&'
                | '/'
                | '\\'
                | '*'
                | '<'
                | '>'
                | '|'
                | '`'
                | '"'
                | '⋯'
        )
    {
        return BreakClass::Word;
    }
    BreakClass::Other
}

fn classify_grapheme(grapheme: &str, is_object: bool) -> BreakClass {
    if is_object {
        return BreakClass::Object;
    }
    let Some(first) = grapheme.chars().next() else {
        return BreakClass::Other;
    };
    // 含 ZWJ、VS16 或按键修饰符的 Emoji 序列按独立视觉符号处理。
    if grapheme.contains('\u{200D}')
        || grapheme.contains('\u{FE0F}')
        || grapheme.contains('\u{20E3}')
    {
        return BreakClass::Other;
    }
    classify_char(first)
}

fn merge_ranges(ranges: &[Range<usize>], max_len: usize) -> Vec<Range<usize>> {
    if ranges.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<Range<usize>> = ranges
        .iter()
        .filter_map(|r| {
            let s = r.start.min(max_len);
            let e = r.end.min(max_len);
            (s < e).then_some(s..e)
        })
        .collect();
    out.sort_unstable_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(out.len());
    for r in out {
        if let Some(last) = merged.last_mut()
            && r.start <= last.end
        {
            last.end = last.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    merged
}

#[inline]
fn range_contains(ranges: &[Range<usize>], offset: usize) -> bool {
    let idx = ranges.partition_point(|r| r.end <= offset);
    ranges.get(idx).is_some_and(|r| r.start <= offset && offset < r.end)
}

#[inline]
fn can_break_between(
    prev: BreakClass,
    next: BreakClass,
    break_all_here: bool,
) -> bool {
    // 硬性保护：无论是否 break-all，均禁止拆开空白前缀、避头标点、避尾标点与不可拆连续符号。
    if matches!(next, BreakClass::Space | BreakClass::CloseWide | BreakClass::CloseAscii | BreakClass::InfixSep) {
        return false;
    }
    if matches!(prev, BreakClass::OpenWide | BreakClass::OpenAscii) {
        return false;
    }
    if (prev == BreakClass::Ellipsis && next == BreakClass::Ellipsis)
        || (prev == BreakClass::Dash && next == BreakClass::Dash)
    {
        return false;
    }
    if prev == BreakClass::Space {
        return true;
    }
    if break_all_here {
        return true;
    }
    // 普通模式（对标 Chromium `word-break: normal`）：
    if prev == BreakClass::InfixSep {
        return matches!(next, BreakClass::Ideograph | BreakClass::Object | BreakClass::Other);
    }
    if prev == BreakClass::Word && next == BreakClass::OpenAscii {
        return false;
    }
    if prev == BreakClass::Word && next == BreakClass::Word {
        return false;
    }
    true
}

/// 将文本切分为字形簇（及原子对象区间），并计算每个单元之前是否允许安全换行。
pub fn grapheme_units(
    text: &str,
    break_all: &[Range<usize>],
    object_ranges: &[Range<usize>],
) -> Vec<GraphemeUnit> {
    if text.is_empty() {
        return Vec::new();
    }
    let ba = merge_ranges(break_all, text.len());
    let objs = merge_ranges(object_ranges, text.len());
    let mut obj_ix = 0usize;
    let mut units: Vec<GraphemeUnit> = Vec::new();
    let mut prev_class: Option<BreakClass> = None;
    let mut prev_in_ba = false;

    for (idx, g) in text.grapheme_indices(true) {
        let g_end = idx + g.len();
        while obj_ix < objs.len() && objs[obj_ix].end <= idx {
            obj_ix += 1;
        }
        if let Some(obj) = objs.get(obj_ix).filter(|o| o.start <= idx && idx < o.end) {
            if idx == obj.start {
                let in_ba = range_contains(&ba, idx);
                let legal = prev_class.is_some_and(|pc| {
                    can_break_between(pc, BreakClass::Object, prev_in_ba && in_ba)
                });
                units.push(GraphemeUnit {
                    byte_range: obj.clone(),
                    legal_break_before: legal,
                    is_whitespace: false,
                });
                prev_class = Some(BreakClass::Object);
                prev_in_ba = in_ba;
            }
            continue;
        }
        let class = classify_grapheme(g, false);
        let in_ba = range_contains(&ba, idx);
        let legal = prev_class.is_some_and(|pc| {
            // 仅当相邻两个单元均处于 break-all 区间内（如 URL 内部）才放宽词内折行，避免破坏区间边界外的中缀/词组。
            can_break_between(pc, class, prev_in_ba && in_ba)
        });
        let _ = g_end;
        units.push(GraphemeUnit {
            byte_range: idx..g_end,
            legal_break_before: legal,
            is_whitespace: class == BreakClass::Space,
        });
        prev_class = Some(class);
        prev_in_ba = in_ba;
    }
    units
}

/// 判断 GPUI 给出的折行字节边界集合是否存在不安全换行或需启用 `break_all` 精确折行。
///
/// 无折行（`byte_boundaries.is_empty()`）时直接返回 `false` 保持零开销快路径。
pub fn has_unsafe_break(
    text: &str,
    byte_boundaries: &[usize],
    break_all: &[Range<usize>],
    object_ranges: &[Range<usize>],
) -> bool {
    if byte_boundaries.is_empty() {
        return false;
    }
    if !break_all.is_empty() {
        let ba = merge_ranges(break_all, text.len());
        if !ba.is_empty() {
            return true;
        }
    }
    let units = grapheme_units(text, break_all, object_ranges);
    for &boundary in byte_boundaries {
        let Ok(ix) = units.binary_search_by_key(&boundary, |u| u.byte_range.start) else {
            return true;
        };
        if !units[ix].legal_break_before {
            return true;
        }
    }
    false
}

/// 从 `start` 起在 `available` 宽度内选择最优换行结束下标（半开区间 `[start..end)`，严格大于 `start`）。
///
/// - 优先在 `last_legal` 处折行（自然实现 `word-break: normal` + 避头尾 Push-out 挤下）。
/// - 仅当整行内没有任何合法断点（如超长无空格词、连续标点链或超长纯空白）时，退回到 `best_fit`（`overflow-wrap: break-word`），
///   并保证至少前进 1 个字形簇/对象单元以避免死循环。
pub fn choose_break_index(items: &[BreakItem], start: usize, available: f32) -> usize {
    let len = items.len();
    if start >= len {
        return len;
    }
    let avail = available.max(0.0);
    let mut used = 0.0_f32;
    let mut best_fit = start;
    let mut last_legal: Option<usize> = None;
    let mut overflowed = false;

    for i in start..len {
        let item = items[i];
        let next_used = used + item.advance;
        if i > start && item.legal_before {
            let prev_pad = item.prev_trailing_pad;
            if used + prev_pad <= avail {
                last_legal = Some(i);
            }
        }
        if next_used + item.self_trailing_pad > avail {
            overflowed = true;
            break;
        }
        used = next_used;
        best_fit = i + 1;
    }

    if !overflowed {
        return len;
    }
    if let Some(legal) = last_legal {
        return legal;
    }
    best_fit.max(start + 1)
}

/// 按安全换行规则切出所有不可拆原子区间（供表格列宽估算复用，保证列宽与真实断行一致）。
pub fn unbreakable_spans(text: &str) -> Vec<Range<usize>> {
    let units = grapheme_units(text, &[], &[]);
    if units.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let mut start = units[0].byte_range.start;
    let mut end = units[0].byte_range.end;
    for unit in &units[1..] {
        if unit.legal_break_before {
            spans.push(start..end);
            start = unit.byte_range.start;
        }
        end = unit.byte_range.end;
    }
    spans.push(start..end);
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap_by_units(text: &str, max_units: usize, break_all: &[Range<usize>]) -> Vec<String> {
        let units = grapheme_units(text, break_all, &[]);
        let items: Vec<BreakItem> = units
            .iter()
            .map(|u| {
                let slice = &text[u.byte_range.clone()];
                let w = if slice.chars().next().is_some_and(|ch| !ch.is_ascii()) {
                    2.0
                } else {
                    1.0
                };
                BreakItem::new(w, u.legal_break_before, u.is_whitespace)
            })
            .collect();
        let mut lines = Vec::new();
        let mut start = 0;
        while start < items.len() {
            let end = choose_break_index(&items, start, max_units as f32);
            assert!(end > start);
            lines.push(text[units[start].byte_range.start..units[end - 1].byte_range.end].to_owned());
            start = end;
        }
        lines
    }

    #[test]
    fn repro_fullwidth_colon_never_orphans_before_overlong_token() {
        let line = "超长单行（测自动换行开关 vs 横向滚动，以及横向滚动条是否劫持垂直滚轮）：0123456789_ABCDEFGHIJKLMNOPQRSTUVWXYZ_abcdefghijklmnopqrstuvwxyz";
        let close_paren = line.find('）').unwrap();
        let full_colon = line.find('：').unwrap();
        let zero = line.find('0').unwrap();

        let units = grapheme_units(line, &[], &[]);
        let unit_at = |offset: usize| {
            units
                .iter()
                .find(|u| u.byte_range.start == offset)
                .unwrap_or_else(|| panic!("missing unit at {offset}"))
        };
        assert!(!unit_at(close_paren).legal_break_before, "禁止在 `）` 前断行");
        assert!(!unit_at(full_colon).legal_break_before, "禁止在 `：` 前断行");
        assert!(unit_at(zero).legal_break_before, "允许在全角 `：` 后、超长词前断行");

        // 模拟 GPUI 在 `：` 前错误换行：has_unsafe_break 必须拦截。
        assert!(has_unsafe_break(line, &[full_colon], &[], &[]));
        assert!(!has_unsafe_break(line, &[zero], &[], &[]));

        // 足够容纳到 `：` 后溢出：超长串从下一行顶格开始，`）：` 保持完整。
        let lines = wrap_by_units(line, 76, &[]);
        assert!(lines[0].ends_with("）："), "line0 = {:?}", lines[0]);
        assert!(lines[1].starts_with("0123456789_"), "line1 = {:?}", lines[1]);

        // 当 `：` 本身放不下（刚好容纳到 `）`）：把 `轮）：` 整体挤到下一行。
        let tight = "测试滚动轮）：0123456789_ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        // 前 6 个全角字符 = 12 单位（`测试滚动轮）`），`：` 需要第 14 单位。
        let tight_lines = wrap_by_units(tight, 12, &[]);
        assert_eq!(tight_lines[0], "测试滚动");
        assert!(tight_lines[1].starts_with("轮）："), "line1 = {:?}", tight_lines[1]);
    }

    #[test]
    fn opening_and_inseparable_punctuation_stay_intact() {
        let lines = wrap_by_units("中文（测试）……——结尾", 6, &[]);
        for line in &lines {
            assert!(!line.ends_with('（'), "行尾禁则违规: {lines:?}");
            assert!(!line.starts_with('）'), "行首禁则违规: {lines:?}");
            assert!(
                !(line.starts_with('…') && !line.starts_with("……")),
                "省略号被劈开: {lines:?}"
            );
            assert!(
                !(line.starts_with('—') && !line.starts_with("——")),
                "破折号被劈开: {lines:?}"
            );
        }
        let joined = lines.concat();
        assert_eq!(joined, "中文（测试）……——结尾");
        assert!(lines.iter().any(|l| l.contains("……")), "…… 被拆开: {lines:?}");
        assert!(lines.iter().any(|l| l.contains("——")), "—— 被拆开: {lines:?}");
    }

    #[test]
    fn ascii_code_infix_and_call_parens_stay_unbroken_when_they_fit() {
        let text = "let v = foo(a, b); version=1.14.18 std::vec foo):bar";
        let units = grapheme_units(text, &[], &[]);
        let legal_at = |needle: &str, ch_offset: usize| {
            let pos = text.find(needle).unwrap() + ch_offset;
            units.iter().find(|u| u.byte_range.start == pos).unwrap().legal_break_before
        };
        assert!(!legal_at("foo(", 3), "foo|(");
        assert!(!legal_at("foo(a", 4), "(|a");
        assert!(!legal_at("a, b", 1), "a|,");
        assert!(!legal_at("b);", 1), "b|)");
        assert!(!legal_at("b);", 2), ")|;");
        assert!(!legal_at("1.14.18", 1), "1|.");
        assert!(!legal_at("1.14.18", 2), ".|1");
        assert!(!legal_at("std::vec", 3), "d|:");
        assert!(!legal_at("std::vec", 5), ":|v");
        assert!(!legal_at("foo):bar", 3), "o|)");
        assert!(!legal_at("foo):bar", 4), ")|:");
        assert!(!legal_at("foo):bar", 5), ":|b");
        assert!(legal_at("a, b", 3), "空格后可断");
        assert!(legal_at("foo(a, b); version", 11), "分号空格后可断");

        let lines = wrap_by_units(text, 16, &[]);
        assert!(lines.iter().any(|l| l.contains("1.14.18")), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("std::vec")), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("foo):bar")), "{lines:?}");
    }

    #[test]
    fn break_all_wraps_urls_while_preserving_kinsoku_and_graphemes() {
        let text = "详见https://example.com/a/b/c/d/e/f。";
        let url_start = text.find("https").unwrap();
        let url_end = text.find('。').unwrap();
        let ba = [url_start..url_end];
        let lines = wrap_by_units(text, 14, &ba);
        assert!(lines[0].starts_with("详见https://"), "{lines:?}");
        assert!(lines.iter().all(|l| !l.starts_with('。')), "句尾禁则违规: {lines:?}");

        let emoji_text = "👨🏻‍⚖️1️⃣e\u{301}x";
        let units = grapheme_units(emoji_text, &[0..emoji_text.len()], &[]);
        assert_eq!(units.len(), 4);
        assert_eq!(&emoji_text[units[0].byte_range.clone()], "👨🏻‍⚖️");
        assert_eq!(&emoji_text[units[1].byte_range.clone()], "1️⃣");
        assert_eq!(&emoji_text[units[2].byte_range.clone()], "e\u{301}");
        assert_eq!(&emoji_text[units[3].byte_range.clone()], "x");
    }

    #[test]
    fn degenerate_punctuation_chain_always_makes_progress() {
        let dots = "。".repeat(30);
        let lines = wrap_by_units(&dots, 6, &[]);
        assert_eq!(lines.concat(), dots);
        assert_eq!(lines.len(), 10);

        // 宽度小于单字形也必须至少前进 1 个单元，绝不死循环。
        let narrow = wrap_by_units("中文测试", 1, &[]);
        assert_eq!(narrow, vec!["中", "文", "测", "试"]);
    }

    #[test]
    fn unbreakable_spans_group_punctuation_with_preceding_ideograph() {
        let spans = unbreakable_spans("滚动轮）：012345");
        let texts: Vec<&str> = spans.into_iter().map(|r| &"滚动轮）：012345"[r]).collect();
        assert_eq!(texts, vec!["滚", "动", "轮）：", "012345"]);
    }
}
