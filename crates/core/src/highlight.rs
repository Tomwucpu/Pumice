use std::ops::Range;

/// 轻量词法高亮记号类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Keyword,
    String,
    Comment,
    Number,
    Type,
}

/// 单行内的词法着色区间（UTF-8 字节偏移，相对传入行首）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightToken {
    pub range: Range<usize>,
    pub kind: TokenKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    Plain,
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
    single_quote_string: bool,
    rust_lifetime: bool,
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    case_insensitive_kw: bool,
}

fn spec(lang: Lang) -> Option<LangSpec> {
    match lang {
        Lang::Plain => None,
        Lang::Rust => Some(LangSpec {
            slash_comment: true,
            hash_comment: false,
            dash_comment: false,
            backtick_string: false,
            single_quote_string: true,
            rust_lifetime: true,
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
            single_quote_string: true,
            rust_lifetime: false,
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
            single_quote_string: true,
            rust_lifetime: false,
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
            single_quote_string: true,
            rust_lifetime: false,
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
            single_quote_string: true,
            rust_lifetime: false,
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
            single_quote_string: true,
            rust_lifetime: false,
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
            single_quote_string: false,
            rust_lifetime: false,
            keywords: &["true", "false", "null"],
            types: &[],
            case_insensitive_kw: false,
        }),
        Lang::Toml | Lang::Yaml => Some(LangSpec {
            slash_comment: false,
            hash_comment: true,
            dash_comment: false,
            backtick_string: false,
            single_quote_string: true,
            rust_lifetime: false,
            keywords: &["true", "false", "null", "yes", "no"],
            types: &[],
            case_insensitive_kw: false,
        }),
        Lang::Sql => Some(LangSpec {
            slash_comment: false,
            hash_comment: false,
            dash_comment: true,
            backtick_string: true,
            single_quote_string: true,
            rust_lifetime: false,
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
            single_quote_string: true,
            rust_lifetime: false,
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
            single_quote_string: true,
            rust_lifetime: false,
            keywords: &[],
            types: &[],
            case_insensitive_kw: false,
        }),
        Lang::Css => Some(LangSpec {
            slash_comment: true,
            hash_comment: false,
            dash_comment: false,
            backtick_string: false,
            single_quote_string: true,
            rust_lifetime: false,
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

/// 对单行代码做轻量词法切分，返回按偏移有序且不重叠的 `HighlightToken`。
pub fn highlight_line(language: Option<&str>, line: &str) -> Vec<HighlightToken> {
    let Some(spec) = spec(normalize_lang(language)) else {
        return Vec::new();
    };
    let bytes = line.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        let rest = &line[i..];
        let b = bytes[i];

        if spec.slash_comment && rest.starts_with("//") {
            tokens.push(HighlightToken {
                range: i..line.len(),
                kind: TokenKind::Comment,
            });
            break;
        }
        if spec.slash_comment && rest.starts_with("/*") {
            let end = rest[2..]
                .find("*/")
                .map_or(line.len(), |pos| i + 2 + pos + 2);
            tokens.push(HighlightToken {
                range: i..end,
                kind: TokenKind::Comment,
            });
            i = end;
            continue;
        }
        if spec.hash_comment && b == b'#' {
            tokens.push(HighlightToken {
                range: i..line.len(),
                kind: TokenKind::Comment,
            });
            break;
        }
        if spec.dash_comment && rest.starts_with("--") {
            tokens.push(HighlightToken {
                range: i..line.len(),
                kind: TokenKind::Comment,
            });
            break;
        }
        if rest.starts_with("<!--") {
            let end = rest[4..]
                .find("-->")
                .map_or(line.len(), |pos| i + 4 + pos + 3);
            tokens.push(HighlightToken {
                range: i..end,
                kind: TokenKind::Comment,
            });
            i = end;
            continue;
        }

        if b == b'"' {
            let end = scan_quoted(bytes, i, b'"');
            tokens.push(HighlightToken {
                range: i..end,
                kind: TokenKind::String,
            });
            i = end;
            continue;
        }
        if b == b'\'' && spec.single_quote_string {
            if spec.rust_lifetime {
                if let Some(end) = looks_like_char_literal(bytes, i) {
                    tokens.push(HighlightToken {
                        range: i..end,
                        kind: TokenKind::String,
                    });
                    i = end;
                    continue;
                }
                i += 1;
                continue;
            }
            let end = scan_quoted(bytes, i, b'\'');
            tokens.push(HighlightToken {
                range: i..end,
                kind: TokenKind::String,
            });
            i = end;
            continue;
        }
        if b == b'`' && spec.backtick_string {
            let end = scan_quoted(bytes, i, b'`');
            tokens.push(HighlightToken {
                range: i..end,
                kind: TokenKind::String,
            });
            i = end;
            continue;
        }

        let Some(ch) = rest.chars().next() else {
            break;
        };

        if ch.is_ascii_digit() {
            let mut end = i + 1;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'.'))
            {
                end += 1;
            }
            tokens.push(HighlightToken {
                range: i..end,
                kind: TokenKind::Number,
            });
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
                spec.keywords
                    .iter()
                    .any(|kw| kw.eq_ignore_ascii_case(word))
            } else {
                spec.keywords.contains(&word)
            };
            if is_kw {
                tokens.push(HighlightToken {
                    range: i..end,
                    kind: TokenKind::Keyword,
                });
            } else if spec.types.contains(&word)
                || (word.len() > 1
                    && word.as_bytes()[0].is_ascii_uppercase()
                    && word.bytes().any(|c| c.is_ascii_lowercase()))
            {
                tokens.push(HighlightToken {
                    range: i..end,
                    kind: TokenKind::Type,
                });
            }
            i = end;
            continue;
        }

        i += ch.len_utf8();
    }

    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn highlights_python_sql_and_plain() {
        let py = "def run(x=42): # todo";
        let py_tokens = highlight_line(Some("python"), py);
        assert_eq!(py_tokens[0].kind, TokenKind::Keyword);
        assert_eq!(py_tokens[1].kind, TokenKind::Number);
        assert_eq!(py_tokens[2].kind, TokenKind::Comment);

        let sql = "SELECT id FROM users -- note";
        let sql_tokens = highlight_line(Some("sql"), sql);
        assert_eq!(sql_tokens[0].kind, TokenKind::Keyword);
        assert_eq!(sql_tokens[1].kind, TokenKind::Keyword);
        assert_eq!(sql_tokens[2].kind, TokenKind::Comment);

        assert!(highlight_line(None, "plain text").is_empty());
        assert!(highlight_line(Some("plain"), "plain text").is_empty());
    }
}
