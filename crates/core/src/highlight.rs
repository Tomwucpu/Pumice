use std::ops::Range;

/// 轻量词法高亮记号类别。
///
/// 五个基础类别来自早期实现；`function`/`property`/`punctuation`/`attribute`/`tag`
/// 让代码块的层次更接近 Typora 的语言主题（见 docs/typora-rendering-alignment.md 4.8）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Keyword,
    String,
    Comment,
    Number,
    Type,
    Function,
    Property,
    Punctuation,
    Attribute,
    Tag,
    Addition,
    Deletion,
}

/// 单行内的词法着色区间（UTF-8 字节偏移，相对传入行首）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightToken {
    pub range: Range<usize>,
    pub kind: TokenKind,
}

/// 跨行词法状态。`highlight_block` 逐行扫描并把它带到下一行，
/// 因此块注释、三引号字符串、模板字符串与 heredoc 不再断在行边界上。
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct LexState {
    /// 正在 `/* ... */` 块注释里。
    pub block_comment: bool,
    /// 跨行字符串：终止符与类别。
    pub multiline: Option<(String, TokenKind)>,
    /// Shell heredoc 的终止词；出现独占一行的终止词之前整行都是字符串。
    pub heredoc: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    Plain,
    Diff,
    Rust,
    Python,
    JsTs,
    Go,
    CFamily,
    Java,
    Json,
    Toml,
    Yaml,
    Sql,
    Shell,
    HtmlXml,
    Css,
}

fn normalize_lang(language: Option<&str>) -> Lang {
    let Some(raw) = language else {
        return Lang::Plain;
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "diff" | "patch" => Lang::Diff,
        "rs" | "rust" => Lang::Rust,
        "py" | "python" | "py3" => Lang::Python,
        "js" | "jsx" | "mjs" | "cjs" | "javascript" | "ts" | "tsx" | "typescript" => Lang::JsTs,
        "go" | "golang" => Lang::Go,
        "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "c++" => Lang::CFamily,
        "java" | "kt" | "kotlin" | "cs" | "csharp" => Lang::Java,
        "json" | "jsonc" => Lang::Json,
        "toml" => Lang::Toml,
        "yml" | "yaml" => Lang::Yaml,
        "sql" => Lang::Sql,
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "powershell" => Lang::Shell,
        "html" | "htm" | "xml" | "svg" => Lang::HtmlXml,
        "css" | "scss" | "less" => Lang::Css,
        _ => Lang::Plain,
    }
}

struct LangSpec {
    slash_comment: bool,
    hash_comment: bool,
    dash_comment: bool,
    backtick_string: bool,
    rust_lifetime: bool,
    /// `"""` / `'''` 三引号字符串（Python）。
    triple_string: bool,
    /// `#[...]` 属性（Rust）。
    attribute_hash: bool,
    /// `@name` 注解/装饰器（Python、Java）。
    attribute_at: bool,
    /// `<<EOF` heredoc（Shell）。
    heredoc: bool,
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    case_insensitive_kw: bool,
}

fn spec(lang: Lang) -> Option<LangSpec> {
    match lang {
        Lang::Plain | Lang::Diff => None,
        Lang::Rust => Some(LangSpec {
            slash_comment: true,
            hash_comment: false,
            dash_comment: false,
            backtick_string: false,
            rust_lifetime: true,
            triple_string: false,
            attribute_hash: true,
            attribute_at: false,
            heredoc: false,
            keywords: &[
                "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else",
                "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match",
                "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static", "struct",
                "super", "trait", "true", "type", "unsafe", "use", "where", "while",
            ],
            types: &[
                "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16",
                "i32", "i64", "i128", "isize", "f32", "f64", "String", "Vec", "Option", "Result",
                "Box", "Rc", "Arc",
            ],
            case_insensitive_kw: false,
        }),
        Lang::Python => Some(LangSpec {
            slash_comment: false,
            hash_comment: true,
            dash_comment: false,
            backtick_string: false,
            rust_lifetime: false,
            triple_string: true,
            attribute_hash: false,
            attribute_at: true,
            heredoc: false,
            keywords: &[
                "and", "as", "assert", "async", "await", "break", "class", "continue", "def",
                "del", "elif", "else", "except", "False", "finally", "for", "from", "global",
                "if", "import", "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass",
                "raise", "return", "True", "try", "while", "with", "yield",
            ],
            types: &["int", "float", "str", "bool", "list", "dict", "set", "tuple", "bytes"],
            case_insensitive_kw: false,
        }),
        Lang::JsTs => Some(LangSpec {
            slash_comment: true,
            hash_comment: false,
            dash_comment: false,
            backtick_string: true,
            rust_lifetime: false,
            triple_string: false,
            attribute_hash: false,
            attribute_at: false,
            heredoc: false,
            keywords: &[
                "as", "async", "await", "break", "case", "catch", "class", "const", "continue",
                "default", "delete", "do", "else", "enum", "export", "extends", "false", "finally",
                "for", "from", "function", "if", "implements", "import", "in", "instanceof",
                "interface", "let", "new", "null", "of", "private", "protected", "public",
                "readonly", "return", "static", "super", "switch", "this", "throw", "true", "try",
                "type", "typeof", "undefined", "var", "void", "while", "yield",
            ],
            types: &[
                "string", "number", "boolean", "any", "unknown", "never", "object", "Promise",
                "Array", "Record", "Map", "Set",
            ],
            case_insensitive_kw: false,
        }),
        Lang::Go => Some(LangSpec {
            slash_comment: true,
            hash_comment: false,
            dash_comment: false,
            backtick_string: true,
            rust_lifetime: false,
            triple_string: false,
            attribute_hash: false,
            attribute_at: false,
            heredoc: false,
            keywords: &[
                "break", "case", "chan", "const", "continue", "default", "defer", "else",
                "fallthrough", "false", "for", "func", "go", "goto", "if", "import", "interface",
                "map", "nil", "package", "range", "return", "select", "struct", "switch", "true",
                "type", "var",
            ],
            types: &[
                "bool", "byte", "complex64", "complex128", "error", "float32", "float64", "int",
                "int8", "int16", "int32", "int64", "rune", "string", "uint", "uint8", "uint16",
                "uint32", "uint64", "uintptr",
            ],
            case_insensitive_kw: false,
        }),
        Lang::CFamily => Some(LangSpec {
            slash_comment: true,
            hash_comment: false,
            dash_comment: false,
            backtick_string: false,
            rust_lifetime: false,
            triple_string: false,
            attribute_hash: false,
            attribute_at: false,
            heredoc: false,
            keywords: &[
                "auto", "break", "case", "catch", "class", "const", "constexpr", "continue",
                "default", "delete", "do", "else", "enum", "explicit", "extern", "false", "for",
                "friend", "goto", "if", "inline", "namespace", "new", "noexcept", "nullptr",
                "operator", "override", "private", "protected", "public", "return", "sizeof",
                "static", "struct", "switch", "template", "this", "throw", "true", "try",
                "typedef", "typename", "union", "using", "virtual", "volatile", "while",
            ],
            types: &[
                "bool", "char", "double", "float", "int", "long", "short", "signed", "size_t",
                "unsigned", "void", "uint8_t", "uint16_t", "uint32_t", "uint64_t", "int32_t",
                "int64_t", "std",
            ],
            case_insensitive_kw: false,
        }),
        Lang::Java => Some(LangSpec {
            slash_comment: true,
            hash_comment: false,
            dash_comment: false,
            backtick_string: false,
            rust_lifetime: false,
            triple_string: false,
            attribute_hash: false,
            attribute_at: true,
            heredoc: false,
            keywords: &[
                "abstract", "assert", "break", "case", "catch", "class", "const", "continue",
                "default", "do", "else", "enum", "extends", "false", "final", "finally", "for",
                "fun", "if", "implements", "import", "instanceof", "interface", "native", "new",
                "null", "override", "package", "private", "protected", "public", "return",
                "static", "super", "switch", "synchronized", "this", "throw", "throws", "true",
                "try", "val", "var", "void", "while",
            ],
            types: &["boolean", "byte", "char", "double", "float", "int", "long", "short", "String"],
            case_insensitive_kw: false,
        }),
        Lang::Json => Some(LangSpec {
            slash_comment: true,
            hash_comment: false,
            dash_comment: false,
            backtick_string: false,
            rust_lifetime: false,
            triple_string: false,
            attribute_hash: false,
            attribute_at: false,
            heredoc: false,
            keywords: &["true", "false", "null"],
            types: &[],
            case_insensitive_kw: false,
        }),
        Lang::Toml | Lang::Yaml => Some(LangSpec {
            slash_comment: false,
            hash_comment: true,
            dash_comment: false,
            backtick_string: false,
            rust_lifetime: false,
            triple_string: false,
            attribute_hash: false,
            attribute_at: false,
            heredoc: false,
            keywords: &["true", "false", "null", "yes", "no"],
            types: &[],
            case_insensitive_kw: false,
        }),
        Lang::Sql => Some(LangSpec {
            slash_comment: false,
            hash_comment: false,
            dash_comment: true,
            backtick_string: true,
            rust_lifetime: false,
            triple_string: false,
            attribute_hash: false,
            attribute_at: false,
            heredoc: false,
            keywords: &[
                "select", "from", "where", "and", "or", "not", "in", "is", "null", "as", "join",
                "inner", "left", "right", "on", "group", "by", "order", "asc", "desc", "limit",
                "offset", "insert", "into", "values", "update", "set", "delete", "create", "table",
                "alter", "drop", "distinct", "having", "union", "case", "when", "then", "else",
                "end", "true", "false",
            ],
            types: &["int", "integer", "bigint", "varchar", "text", "boolean", "date", "timestamp"],
            case_insensitive_kw: true,
        }),
        Lang::Shell => Some(LangSpec {
            slash_comment: false,
            hash_comment: true,
            dash_comment: false,
            backtick_string: true,
            rust_lifetime: false,
            triple_string: false,
            attribute_hash: false,
            attribute_at: false,
            heredoc: true,
            keywords: &[
                "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "until",
                "case", "esac", "function", "return", "local", "export", "exit", "true", "false",
            ],
            types: &[],
            case_insensitive_kw: false,
        }),
        Lang::HtmlXml => Some(LangSpec {
            slash_comment: false,
            hash_comment: false,
            dash_comment: false,
            backtick_string: false,
            rust_lifetime: false,
            triple_string: false,
            attribute_hash: false,
            attribute_at: false,
            heredoc: false,
            keywords: &[],
            types: &[],
            case_insensitive_kw: false,
        }),
        Lang::Css => Some(LangSpec {
            slash_comment: true,
            hash_comment: false,
            dash_comment: false,
            backtick_string: false,
            rust_lifetime: false,
            triple_string: false,
            attribute_hash: false,
            attribute_at: false,
            heredoc: false,
            keywords: &["important", "inherit", "initial", "unset", "none", "auto"],
            types: &["px", "rem", "em", "vh", "vw"],
            case_insensitive_kw: false,
        }),
    }
}

fn is_ident_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_'
}

fn is_ident_cont(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

/// 扫描普通引号字符串，未闭合时返回行尾。
fn scan_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn looks_like_char_literal(bytes: &[u8], start: usize) -> Option<usize> {
    let after = start + 1;
    if after >= bytes.len() {
        return None;
    }
    if bytes[after] == b'\\' {
        let mut i = after + 1;
        while i < bytes.len() && i <= after + 5 {
            if bytes[i] == b'\'' {
                return Some(i + 1);
            }
            i += 1;
        }
        return None;
    }
    let ch = std::str::from_utf8(&bytes[after..]).ok()?.chars().next()?;
    let next = after + ch.len_utf8();
    if bytes.get(next) == Some(&b'\'') {
        Some(next + 1)
    } else {
        None
    }
}

/// 把整个代码块按行扫描一次，跨行携带词法状态，返回每行的 token。
///
/// 行内 token 的偏移相对该行行首。块注释、三引号字符串、模板字符串与
/// heredoc 不再断在行边界上——这是 `highlight_line` 的结构性缺陷。
pub fn highlight_block(language: Option<&str>, code: &str) -> Vec<Vec<HighlightToken>> {
    let lang = normalize_lang(language);
    let mut state = LexState::default();
    let mut result = Vec::new();
    for line in code.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let (tokens, next) = scan_line(lang, line, &state);
        result.push(tokens);
        state = next;
    }
    result
}

/// 对单行代码做轻量词法切分（状态在调用内重置）。
///
/// 保留给只处理一行的调用方；跨行语法请使用 [`highlight_block`]。
pub fn highlight_line(language: Option<&str>, line: &str) -> Vec<HighlightToken> {
    let lang = normalize_lang(language);
    scan_line(lang, line, &LexState::default()).0
}

fn push(tokens: &mut Vec<HighlightToken>, range: Range<usize>, kind: TokenKind) {
    if range.start < range.end {
        tokens.push(HighlightToken { range, kind });
    }
}

/// 前一个非空白字符是否是 `.`：是的话标识符按属性名处理。
fn after_dot(bytes: &[u8], start: usize) -> bool {
    let mut i = start;
    while i > 0 && matches!(bytes[i - 1], b' ' | b'\t') {
        i -= 1;
    }
    i > 0 && bytes[i - 1] == b'.'
}

/// 标识符之后的第一个非空白字符是否是 `(`：是的话按函数名处理。
fn followed_by_paren(bytes: &[u8], end: usize) -> bool {
    let mut i = end;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    i < bytes.len() && bytes[i] == b'('
}

/// 跨行字符串的通用处理：在本行找终止符，找不到就整行算字符串并保持状态。
fn consume_multiline(
    line: &str,
    terminator: &str,
    kind: TokenKind,
    state: &mut LexState,
) -> (Vec<HighlightToken>, usize) {
    let mut tokens = Vec::new();
    match line.find(terminator) {
        Some(pos) => {
            push(&mut tokens, 0..pos + terminator.len(), kind);
            state.multiline = None;
            (tokens, pos + terminator.len())
        }
        None => {
            push(&mut tokens, 0..line.len(), kind);
            state.multiline = Some((terminator.to_owned(), kind));
            (tokens, line.len())
        }
    }
}

/// HTML/XML 单行扫描：标签名、属性、引号值与注释。
fn scan_html(line: &str, tokens: &mut Vec<HighlightToken>) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &line[i..];
        if rest.starts_with("<!--") {
            let end = rest[4..]
                .find("-->")
                .map_or(line.len(), |pos| i + 4 + pos + 3);
            push(tokens, i..end, TokenKind::Comment);
            i = end;
            continue;
        }
        if bytes[i] == b'<' {
            // 标签开始：`</name` 或 `<name`，名称之后是属性序列。
            let mut j = i + 1;
            if bytes.get(j) == Some(&b'/') {
                j += 1;
            }
            while j < bytes.len() && !matches!(bytes[j], b' ' | b'\t' | b'>' | b'/' | b'\n') {
                j += 1;
            }
            push(tokens, i..j, TokenKind::Tag);
            i = j;
            // 属性序列直到 `>`。
            while i < bytes.len() {
                let ch = line[i..].chars().next().unwrap();
                if ch == '>' {
                    push(tokens, i..i + 1, TokenKind::Tag);
                    i += 1;
                    break;
                }
                if ch.is_whitespace() {
                    i += ch.len_utf8();
                    continue;
                }
                if ch == '"' || ch == '\'' {
                    let end = scan_quoted(bytes, i, ch as u8);
                    push(tokens, i..end.min(line.len()), TokenKind::String);
                    i = end.min(line.len());
                    continue;
                }
                if is_ident_start(ch) {
                    let start = i;
                    let mut end = i + ch.len_utf8();
                    while end < bytes.len() && is_ident_cont(bytes[end] as char) {
                        end += 1;
                    }
                    // 标识符后面是 `=` 时按属性名处理，否则是文本。
                    let mut k = end;
                    while k < bytes.len() && matches!(bytes[k], b' ' | b'\t') {
                        k += 1;
                    }
                    if bytes.get(k) == Some(&b'=') {
                        push(tokens, start..end, TokenKind::Attribute);
                    }
                    i = end;
                    continue;
                }
                if matches!(ch, '=' | '/') {
                    push(tokens, i..i + ch.len_utf8(), TokenKind::Punctuation);
                    i += ch.len_utf8();
                    continue;
                }
                i += ch.len_utf8();
            }
            continue;
        }
        let ch = line[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
}

fn scan_line(lang: Lang, line: &str, state: &LexState) -> (Vec<HighlightToken>, LexState) {
    // 差异围栏按整行着色，文件头和区块头单独标记。
    if lang == Lang::Diff {
        let kind = if line.starts_with("+++ ") || line.starts_with("--- ") || line.starts_with("@@")
        {
            TokenKind::Comment
        } else if line.starts_with('+') {
            TokenKind::Addition
        } else if line.starts_with('-') {
            TokenKind::Deletion
        } else {
            return (Vec::new(), LexState::default());
        };
        return (
            vec![HighlightToken {
                range: 0..line.len(),
                kind,
            }],
            LexState::default(),
        );
    }
    let Some(spec) = spec(lang) else {
        return (Vec::new(), LexState::default());
    };
    let mut tokens = Vec::new();
    let mut next = state.clone();
    let mut i = 0;
    let bytes = line.as_bytes();

    if lang == Lang::HtmlXml {
        scan_html(line, &mut tokens);
        return (tokens, next);
    }

    // 块注释延续：`*/` 之前整段都是注释。
    if state.block_comment {
        match line.find("*/") {
            Some(pos) => {
                push(&mut tokens, 0..pos + 2, TokenKind::Comment);
                i = pos + 2;
                next.block_comment = false;
            }
            None => {
                push(&mut tokens, 0..line.len(), TokenKind::Comment);
                return (tokens, next);
            }
        }
    }
    // 跨行字符串延续（三引号、模板字符串）。
    if let Some((terminator, kind)) = state.multiline.clone() {
        let (carried, end) = consume_multiline(line, &terminator, kind, &mut next);
        tokens.extend(carried);
        i = end;
    }
    // heredoc 延续：终止词独占一行时结束。
    if let Some(terminator) = state.heredoc.clone() {
        if line.trim() == terminator {
            next.heredoc = None;
            return (tokens, next);
        }
        push(&mut tokens, 0..line.len(), TokenKind::String);
        return (tokens, next);
    }

    while i < bytes.len() {
        let rest = &line[i..];
        let b = bytes[i];
        let ch = match line[i..].chars().next() {
            Some(ch) => ch,
            None => break,
        };

        if spec.slash_comment && rest.starts_with("/*") {
            match rest[2..].find("*/") {
                Some(pos) => {
                    push(&mut tokens, i..i + 2 + pos + 2, TokenKind::Comment);
                    i += 2 + pos + 2;
                }
                None => {
                    push(&mut tokens, i..line.len(), TokenKind::Comment);
                    next.block_comment = true;
                    break;
                }
            }
            continue;
        }
        if spec.slash_comment && rest.starts_with("//")
            || spec.hash_comment && b == b'#'
            || spec.dash_comment && rest.starts_with("--")
        {
            push(&mut tokens, i..line.len(), TokenKind::Comment);
            break;
        }

        if b == b'"' || b == b'\'' {
            // Python 三引号：优先按跨行字符串处理。
            if spec.triple_string
                && bytes.get(i + 1) == Some(&b)
                && bytes.get(i + 2) == Some(&b)
            {
                let terminator: String = line[i..i + 3].to_owned();
                let (carried, end) =
                    consume_multiline(&line[i..], &terminator, TokenKind::String, &mut next);
                let mut shifted = carried;
                for token in &mut shifted {
                    token.range.start += i;
                    token.range.end += i;
                }
                tokens.extend(shifted);
                // 偏移相对传入的切片，必须累加当前起点，否则扫描会原地打转。
                i += end;
                continue;
            }
            if b == b'\'' && spec.rust_lifetime {
                if let Some(end) = looks_like_char_literal(bytes, i) {
                    push(&mut tokens, i..end, TokenKind::String);
                    i = end;
                    continue;
                }
                i += 1;
                continue;
            }
            let end = scan_quoted(bytes, i, b);
            push(&mut tokens, i..end, TokenKind::String);
            i = end;
            continue;
        }
        if b == b'`' && spec.backtick_string {
            match rest[1..].find('`') {
                Some(pos) => {
                    push(&mut tokens, i..i + pos + 2, TokenKind::String);
                    i += pos + 2;
                }
                None => {
                    // 模板字符串跨行：终止符在后面某行。
                    let (carried, end) =
                        consume_multiline(&line[i..], "`", TokenKind::String, &mut next);
                    let mut shifted = carried;
                    for token in &mut shifted {
                        token.range.start += i;
                        token.range.end += i;
                    }
                    tokens.extend(shifted);
                    i += end;
                }
            }
            continue;
        }

        // Rust `#[...]` 属性。
        if spec.attribute_hash && b == b'#' && bytes.get(i + 1) == Some(&b'[') {
            let end = rest.find(']').map_or(line.len(), |pos| i + pos + 1);
            push(&mut tokens, i..end, TokenKind::Attribute);
            i = end;
            continue;
        }
        // `@name` 注解 / 装饰器。
        if spec.attribute_at && b == b'@' && bytes.get(i + 1).is_some_and(|b| is_ident_start(*b as char))
        {
            let mut end = i + 1;
            while end < bytes.len() && is_ident_cont(bytes[end] as char) {
                end += 1;
            }
            push(&mut tokens, i..end, TokenKind::Attribute);
            i = end;
            continue;
        }
        // Shell heredoc：`<<EOF` 之后整行都是标记，内容交给后续行。
        if spec.heredoc && rest.starts_with("<<") {
            let mut j = i + 2;
            if bytes.get(j) == Some(&b'-') {
                j += 1;
            }
            let quote = bytes.get(j).copied().filter(|b| matches!(b, b'"' | b'\''));
            if quote.is_some() {
                j += 1;
            }
            let word_start = j;
            let closing = quote;
            while j < bytes.len() {
                if Some(bytes[j]) == closing || !is_ident_cont(bytes[j] as char) {
                    break;
                }
                j += 1;
            }
            if j > word_start {
                let terminator = line[word_start..j].to_owned();
                push(&mut tokens, i..j + usize::from(closing.is_some()), TokenKind::String);
                next.heredoc = Some(terminator);
                i = j;
                continue;
            }
        }

        if b.is_ascii_digit() {
            let mut end = i + 1;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'.'))
            {
                end += 1;
            }
            push(&mut tokens, i..end, TokenKind::Number);
            i = end;
            continue;
        }

        if is_ident_start(ch) {
            let mut end = i + ch.len_utf8();
            while end < bytes.len() && is_ident_cont(bytes[end] as char) {
                end += 1;
            }
            let word = &line[i..end];
            let is_kw = if spec.case_insensitive_kw {
                spec.keywords.iter().any(|kw| kw.eq_ignore_ascii_case(word))
            } else {
                spec.keywords.contains(&word)
            };
            let kind = if is_kw {
                Some(TokenKind::Keyword)
            } else if spec.types.contains(&word)
                || (word.len() > 1
                    && word.as_bytes()[0].is_ascii_uppercase()
                    && word.bytes().any(|c| c.is_ascii_lowercase()))
            {
                Some(TokenKind::Type)
            } else if after_dot(bytes, i) {
                Some(TokenKind::Property)
            } else if followed_by_paren(bytes, end) {
                Some(TokenKind::Function)
            } else {
                None
            };
            if let Some(kind) = kind {
                push(&mut tokens, i..end, kind);
            }
            i = end;
            continue;
        }

        if matches!(b, b'{' | b'}' | b'(' | b')' | b'[' | b']' | b';' | b',' | b'.') {
            push(&mut tokens, i..i + 1, TokenKind::Punctuation);
            i += 1;
            continue;
        }

        i += ch.len_utf8();
    }

    (tokens, next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_preserves_context_and_utf8_ranges() {
        let lines = highlight_block(Some("diff"), "-旧值\r\n+新值\r\n 保留");
        assert_eq!(lines[0][0].range, 0.."-旧值".len());
        assert_eq!(lines[1][0].range, 0.."+新值".len());
        assert_ne!(lines[0][0].kind, lines[1][0].kind);
        assert!(lines[2].is_empty());
    }

    fn kinds(tokens: &[HighlightToken]) -> Vec<TokenKind> {
        tokens.iter().map(|token| token.kind).collect()
    }

    #[test]
    fn highlights_rust_keywords_strings_comments_and_lifetimes() {
        let line = "fn foo<'a>(s: &str) -> usize { let n = \"中文\"; // 注释 }";
        let tokens = highlight_line(Some("rs"), line);
        let texts: Vec<_> = tokens
            .iter()
            .map(|t| (&line[t.range.clone()], t.kind))
            .collect();
        assert!(texts.contains(&("fn", TokenKind::Keyword)));
        assert!(texts.contains(&("str", TokenKind::Type)));
        assert!(texts.contains(&("usize", TokenKind::Type)));
        assert!(texts.contains(&("let", TokenKind::Keyword)));
        assert!(texts.contains(&("\"中文\"", TokenKind::String)));
        assert!(texts.contains(&("// 注释 }", TokenKind::Comment)));
        // `'a` 不应被误判为跨到字符串的字符串字面量。
        assert!(!texts.iter().any(|(s, k)| *k == TokenKind::String && s.starts_with('\'')));
    }

    #[test]
    fn block_comment_carries_across_lines() {
        let code = "/* 第一行\n还在注释 */\nfn after() {}\n";
        let lines = highlight_block(Some("rs"), code);
        assert_eq!(lines.len(), 4);
        // 前两行都是注释，第三行恢复正常。
        assert!(lines[0].iter().all(|t| t.kind == TokenKind::Comment));
        assert!(lines[1].iter().all(|t| t.kind == TokenKind::Comment));
        assert!(lines[2].iter().any(|t| t.kind == TokenKind::Keyword));
    }

    #[test]
    fn triple_quoted_string_spans_lines() {
        let code = "text = \"\"\"第一行\n第二行\"\"\"\nobj.size = 1\n";
        let lines = highlight_block(Some("python"), code);
        assert!(lines[0].iter().all(|t| t.kind == TokenKind::String));
        assert!(lines[1].iter().all(|t| t.kind == TokenKind::String));
        // 字符串结束后恢复正常着色：赋值右侧的字段名与数字。
        assert_eq!(
            kinds(&lines[2]),
            vec![TokenKind::Punctuation, TokenKind::Property, TokenKind::Number]
        );
    }

    #[test]
    fn template_literal_and_heredoc_span_lines() {
        let js = "const s = `第一行\n第二行`;\nlet x = 1;\n";
        let js_lines = highlight_block(Some("js"), js);
        assert!(js_lines[0].iter().any(|t| t.kind == TokenKind::String));
        assert!(js_lines[1].iter().any(|t| t.kind == TokenKind::String));
        assert!(js_lines[2].iter().any(|t| t.kind == TokenKind::Keyword));

        let sh = "cat <<EOF\n正文\nEOF\necho done\n";
        let sh_lines = highlight_block(Some("sh"), sh);
        assert!(sh_lines[0].iter().any(|t| t.kind == TokenKind::String));
        assert!(sh_lines[1].iter().all(|t| t.kind == TokenKind::String));
        assert!(sh_lines[2].is_empty(), "终止词行不产出 token");
        assert!(sh_lines[3].iter().any(|t| t.kind == TokenKind::Keyword));
    }

    #[test]
    fn functions_properties_punctuation_attributes_and_tags() {
        let rust = "#[derive(Debug)]\nfn main() { cfg.width }\n";
        let lines = highlight_block(Some("rs"), rust);
        assert!(lines[0].iter().any(|t| t.kind == TokenKind::Attribute));
        assert!(lines[1].iter().any(|t| t.kind == TokenKind::Function));
        assert!(lines[1].iter().any(|t| t.kind == TokenKind::Property));
        assert!(lines[1].iter().any(|t| t.kind == TokenKind::Punctuation));

        let html = "<div class=\"box\">文本</div>\n";
        let html_lines = highlight_block(Some("html"), html);
        assert!(html_lines[0].iter().any(|t| t.kind == TokenKind::Tag));
        assert!(html_lines[0].iter().any(|t| t.kind == TokenKind::Attribute));
        assert!(html_lines[0].iter().any(|t| t.kind == TokenKind::String));
    }

    #[test]
    fn highlights_python_sql_and_plain() {
        let py = "def run(x=42): # todo";
        let py_tokens = highlight_line(Some("python"), py);
        assert!(py_tokens.iter().any(|t| t.kind == TokenKind::Keyword));
        assert!(py_tokens.iter().any(|t| t.kind == TokenKind::Number));
        assert!(py_tokens.iter().any(|t| t.kind == TokenKind::Comment));

        let sql = "SELECT id FROM users -- note";
        let sql_tokens = highlight_line(Some("sql"), sql);
        assert!(sql_tokens.iter().any(|t| t.kind == TokenKind::Keyword));
        assert!(sql_tokens.iter().any(|t| t.kind == TokenKind::Comment));

        assert!(highlight_line(None, "plain text").is_empty());
        assert!(highlight_line(Some("plain"), "plain text").is_empty());
    }
}
