//! 设置项结构化目录与跨分组实时搜索引擎（纯逻辑，支持中英文、别名与多词 AND 过滤）。

use super::state::SettingsSection;

/// 全部设置项的强类型标识，正常分类视图与搜索结果视图共享同一渲染入口。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingId {
    // 外观
    ThemeAppearance,
    FontSize,
    ZoomLevel,
    ZoomByMouse,
    ShowStatusBar,
    ReadingSpeed,
    ShowToolbar,
    // 文件
    StartupAction,
    OutlineCollapsible,
    DefaultExtension,
    AutoSave,
    AutoSaveOnSwitch,
    RecoverDrafts,
    RememberRecent,
    ClearHistory,
    DropFolder,
    DropMarkdown,
    DropOther,
    ShowHiddenFiles,
    TreeFilter,
    LibraryFilter,
    // 图片
    ImageSaveMode,
    ImageAllowTypora,
    ImagePastePng,
    // Markdown
    MdHighlight,
    MdSuperscript,
    MdSubscript,
    MdInlineMath,
    MdAutoPairBrackets,
    MdAutoPairMarkdown,
    MdRemapCjkPunctuation,
}

/// 单条设置项的静态元数据（用于搜索索引与规范分组顺序）。
#[derive(Clone, Copy, Debug)]
pub struct SettingMeta {
    pub id: SettingId,
    pub section: SettingsSection,
    pub group: &'static str,
    pub title: &'static str,
    pub detail: &'static str,
    pub keywords: &'static [&'static str],
}

/// 卡片分组渲染单元（既可用于单分类渲染，也可用于跨分类搜索结果聚合）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingGroupSlice {
    pub section: SettingsSection,
    pub group: &'static str,
    pub items: Vec<SettingId>,
}

/// 全部设置项的规范有序目录。
pub const CATALOG: &[SettingMeta] = &[
    // ── 外观 ──
    SettingMeta {
        id: SettingId::ThemeAppearance,
        section: SettingsSection::Appearance,
        group: "主题",
        title: "主题模式",
        detail: "选择跟随系统外观，或手动固定为浅色、深色主题",
        keywords: &[
            "appearance",
            "theme",
            "dark",
            "light",
            "system",
            "颜色",
            "深色",
            "浅色",
            "暗色",
            "暗黑",
            "亮色",
            "跟随系统",
            "夜间",
        ],
    },
    SettingMeta {
        id: SettingId::FontSize,
        section: SettingsSection::Appearance,
        group: "字体大小",
        title: "字体大小",
        detail: "自动使用默认 16 px 正文字号，或自定义 9–24 px 基准字号",
        keywords: &[
            "font",
            "fontsize",
            "font size",
            "size",
            "px",
            "字体",
            "字号",
            "大小",
            "自定义",
            "自动",
            "推荐",
        ],
    },
    SettingMeta {
        id: SettingId::ZoomLevel,
        section: SettingsSection::Appearance,
        group: "缩放",
        title: "缩放级别",
        detail: "等比缩放编辑区排版、公式、图片与图表，标题栏与侧边栏保持原尺寸",
        keywords: &[
            "zoom",
            "scale",
            "percent",
            "reset",
            "缩放",
            "比例",
            "放大",
            "缩小",
            "实际大小",
            "重置",
        ],
    },
    SettingMeta {
        id: SettingId::ZoomByMouse,
        section: SettingsSection::Appearance,
        group: "缩放",
        title: "按住 Ctrl 时使用鼠标滑轮缩放",
        detail: "在编辑区按住 Ctrl 键滚动鼠标滑轮可按预设档位步进缩放",
        keywords: &[
            "zoom",
            "wheel",
            "mouse",
            "scroll",
            "ctrl",
            "缩放",
            "鼠标",
            "滑轮",
            "滚轮",
        ],
    },
    SettingMeta {
        id: SettingId::ShowStatusBar,
        section: SettingsSection::Appearance,
        group: "状态栏",
        title: "显示状态栏",
        detail: "在编辑区底部显示源码切换、字数统计与阅读时间",
        keywords: &[
            "status",
            "statusbar",
            "status bar",
            "footer",
            "bottom",
            "状态栏",
            "底栏",
            "字数",
        ],
    },
    SettingMeta {
        id: SettingId::ReadingSpeed,
        section: SettingsSection::Appearance,
        group: "字数统计",
        title: "阅读速度",
        detail: "用于估算底栏与字数统计浮层中的预计阅读时间（1–999 词每分钟）",
        keywords: &[
            "wpm",
            "word",
            "words",
            "reading",
            "speed",
            "time",
            "字数",
            "统计",
            "阅读速度",
            "阅读时间",
            "词每分钟",
            "每分钟",
        ],
    },
    SettingMeta {
        id: SettingId::ShowToolbar,
        section: SettingsSection::Appearance,
        group: "工具栏",
        title: "显示编辑器工具栏",
        detail: "在编辑区底部显示浮动胶囊格式工具栏，快速切换块样式与行内格式",
        keywords: &[
            "toolbar",
            "editor toolbar",
            "format",
            "floating",
            "工具栏",
            "格式栏",
            "浮动",
            "胶囊",
        ],
    },
    // ── 文件 ──
    SettingMeta {
        id: SettingId::StartupAction,
        section: SettingsSection::File,
        group: "启动选项",
        title: "启动时",
        detail: "决定打开 Pumice 时的默认恢复行为",
        keywords: &[
            "startup",
            "launch",
            "restore",
            "folder",
            "打开新文件",
            "上次使用的目录",
            "上次使用的文件和目录",
            "指定目录",
            "启动文件夹",
        ],
    },
    SettingMeta {
        id: SettingId::OutlineCollapsible,
        section: SettingsSection::File,
        group: "大纲与默认文件类型",
        title: "允许折叠和展开侧边栏的大纲视图",
        detail: "关闭后将立即展开全部大纲节点，并隐藏侧边栏大纲的折叠箭头",
        keywords: &["outline", "toc", "collapse", "expand", "目录", "标题", "侧边栏"],
    },
    SettingMeta {
        id: SettingId::DefaultExtension,
        section: SettingsSection::File,
        group: "大纲与默认文件类型",
        title: "默认文件类型",
        detail: "新建或保存未命名文档时默认使用的文件扩展名",
        keywords: &[
            "extension",
            "ext",
            "md",
            "markdown",
            "text",
            "rmd",
            "后缀",
            "扩展名",
            "自定义",
        ],
    },
    SettingMeta {
        id: SettingId::AutoSave,
        section: SettingsSection::File,
        group: "保存与恢复",
        title: "自动保存",
        detail: "对已绑定磁盘路径且无外部冲突的文档，停止编辑 1.5 秒后静默写盘，绝不覆盖外部修改",
        keywords: &["autosave", "auto", "save", "保存", "自动", "静默写盘"],
    },
    SettingMeta {
        id: SettingId::AutoSaveOnSwitch,
        section: SettingsSection::File,
        group: "保存与恢复",
        title: "切换文件时自动保存对上个文件的更改",
        detail: "开启「自动保存」时自动联动启用此项；未命名或外部冲突文档切换时仍会弹窗确认",
        keywords: &["autosave", "switch", "save", "切换", "保存"],
    },
    SettingMeta {
        id: SettingId::RecoverDrafts,
        section: SettingsSection::File,
        group: "保存与恢复",
        title: "恢复未保存的草稿",
        detail: "自动保存多窗口恢复元数据与可读草稿归档（最多保留 30 份）",
        keywords: &["draft", "drafts", "recover", "backup", "草稿", "恢复", "目录"],
    },
    SettingMeta {
        id: SettingId::RememberRecent,
        section: SettingsSection::File,
        group: "历史记录",
        title: "记录历史文件和文件夹",
        detail: "关闭后不再新增最近文件（最多保留 8 条）与最近文件夹记录",
        keywords: &["recent", "history", "最近", "历史", "文件夹"],
    },
    SettingMeta {
        id: SettingId::ClearHistory,
        section: SettingsSection::File,
        group: "历史记录",
        title: "清除历史文件记录",
        detail: "清空最近打开的文件与目录，并可选择是否一并移除固定的文件夹",
        keywords: &["clear", "history", "recent", "pinned", "清除", "清空", "固定"],
    },
    SettingMeta {
        id: SettingId::DropFolder,
        section: SettingsSection::File,
        group: "窗口拖放",
        title: "当拖入文件夹时",
        detail: "选择将外部文件夹拖放到窗口时的默认动作",
        keywords: &["drop", "drag", "folder", "拖放", "拖入", "文件夹链接"],
    },
    SettingMeta {
        id: SettingId::DropMarkdown,
        section: SettingsSection::File,
        group: "窗口拖放",
        title: "当拖入 Markdown 文件时",
        detail: "选择将外部 Markdown 文件拖放到窗口时的默认动作",
        keywords: &["drop", "drag", "markdown", "md", "拖放", "拖入", "文件链接"],
    },
    SettingMeta {
        id: SettingId::DropOther,
        section: SettingsSection::File,
        group: "窗口拖放",
        title: "当拖入图片 / 其他文件时",
        detail: "选择将图片或非 Markdown 文件拖放到窗口时的默认动作",
        keywords: &["drop", "drag", "image", "media", "link", "拖放", "拖入", "图片", "链接"],
    },
    SettingMeta {
        id: SettingId::ShowHiddenFiles,
        section: SettingsSection::File,
        group: "文件树与文件库",
        title: "显示隐藏的文件夹 / 文件",
        detail: "包含名称以 \".\" 开头或带有 Windows 隐藏属性的项目",
        keywords: &["hidden", "dotfiles", "sidebar", "隐藏", "文件树", "侧边栏"],
    },
    SettingMeta {
        id: SettingId::TreeFilter,
        section: SettingsSection::File,
        group: "文件树与文件库",
        title: "文件树过滤",
        detail: "控制侧边栏文件树视图中显示的文件范围",
        keywords: &["tree", "filter", "glob", "sidebar", "过滤", "规则", "自定义", "所有文件"],
    },
    SettingMeta {
        id: SettingId::LibraryFilter,
        section: SettingsSection::File,
        group: "文件树与文件库",
        title: "文件库过滤",
        detail: "控制侧边栏文件库视图中扫描与展示的文件范围",
        keywords: &["library", "filter", "glob", "sidebar", "过滤", "规则", "自定义"],
    },
    // ── 图片 ──
    SettingMeta {
        id: SettingId::ImageSaveMode,
        section: SettingsSection::Image,
        group: "保存位置",
        title: "图片保存位置",
        detail: "插入或粘贴图片时的默认落盘位置，支持 ${filename} 变量",
        keywords: &[
            "image",
            "picture",
            "assets",
            "path",
            "directory",
            "filename",
            "每篇文档的资源目录",
            "与文档同目录",
            "自定义目录",
            "引用原图",
            "本地",
            "路径",
        ],
    },
    SettingMeta {
        id: SettingId::ImageAllowTypora,
        section: SettingsSection::Image,
        group: "文档覆盖",
        title: "允许文档指定图片目录",
        detail: "读取文档头部 YAML 中的 typora-copy-images-to 本地相对路径",
        keywords: &["typora", "yaml", "frontmatter", "copy-images-to", "图片目录", "覆盖"],
    },
    SettingMeta {
        id: SettingId::ImagePastePng,
        section: SettingsSection::Image,
        group: "剪贴板",
        title: "粘贴时自动保存为 PNG",
        detail: "从剪贴板读取位图，按当前规则写入资源目录（此行为始终开启）",
        keywords: &["paste", "clipboard", "png", "screenshot", "剪贴板", "粘贴", "截图"],
    },
    // ── Markdown ──
    SettingMeta {
        id: SettingId::MdHighlight,
        section: SettingsSection::Markdown,
        group: "扩展语法",
        title: "高亮（例：==key==）",
        detail: "使用 ==文本== 语法标记重点内容，开启后即时生效",
        keywords: &["highlight", "mark", "==", "高亮", "荧光笔"],
    },
    SettingMeta {
        id: SettingId::MdSuperscript,
        section: SettingsSection::Markdown,
        group: "扩展语法",
        title: "上标（例：X^2^）",
        detail: "使用 ^内容^ 语法渲染上标（含词内上标），开启后即时生效",
        keywords: &["superscript", "sup", "^", "上标"],
    },
    SettingMeta {
        id: SettingId::MdSubscript,
        section: SettingsSection::Markdown,
        group: "扩展语法",
        title: "下标（例：H~2~O）",
        detail: "使用 ~内容~ 语法渲染下标（含词内下标，不影响 ~~删除线~~），开启后即时生效",
        keywords: &["subscript", "sub", "~", "下标"],
    },
    SettingMeta {
        id: SettingId::MdInlineMath,
        section: SettingsSection::Markdown,
        group: "扩展语法",
        title: "行内公式（例：$E = mc^2$）",
        detail: "使用美元定界符显示 LaTeX；独立成行的块公式始终可用",
        keywords: &["math", "latex", "formula", "inline", "$", "公式", "数学", "行内"],
    },
    SettingMeta {
        id: SettingId::MdAutoPairBrackets,
        section: SettingsSection::Markdown,
        group: "输入与自动配对",
        title: "自动配对括号和引号",
        detail: "输入括号与引号时按语境自动补齐右侧符号并支持跳过右符号",
        keywords: &["pair", "bracket", "quote", "autopair", "括号", "引号", "配对", "补齐"],
    },
    SettingMeta {
        id: SettingId::MdAutoPairMarkdown,
        section: SettingsSection::Markdown,
        group: "输入与自动配对",
        title: "自动配对 Markdown 符号",
        detail: "输入 * / _ / ` / $ 时自动补齐闭合符号（第 3 个 ` 自动豁免以便输入代码块）",
        keywords: &["pair", "markdown", "symbol", "autopair", "符号", "配对", "代码块"],
    },
    SettingMeta {
        id: SettingId::MdRemapCjkPunctuation,
        section: SettingsSection::Markdown,
        group: "输入与自动配对",
        title: "中文标点兼容",
        detail: "中文输入法下支持 ··· 建代码块、》 空格引用、- 【】 任务框、【TOC】 目录与 ——— 分割线",
        keywords: &["cjk", "chinese", "punctuation", "ime", "中文", "标点", "输入法", "全角"],
    },
];

/// 按指定分组返回全部规范有序卡片。
pub fn groups_for_section(section: SettingsSection) -> Vec<SettingGroupSlice> {
    let mut groups: Vec<SettingGroupSlice> = Vec::new();
    for meta in CATALOG.iter().filter(|m| m.section == section) {
        if let Some(last) = groups.last_mut()
            && last.group == meta.group
        {
            last.items.push(meta.id);
        } else {
            groups.push(SettingGroupSlice {
                section,
                group: meta.group,
                items: vec![meta.id],
            });
        }
    }
    groups
}

/// 跨全部分组执行实时搜索（按空白拆分多关键词做 AND 匹配，ASCII 大小写不敏感）。
pub fn search_settings(query: &str) -> Vec<SettingGroupSlice> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|part| part.to_lowercase())
        .filter(|part| !part.is_empty())
        .collect();
    if tokens.is_empty() {
        return Vec::new();
    }

    let mut groups: Vec<SettingGroupSlice> = Vec::new();
    for meta in CATALOG {
        if matches_all_tokens(meta, &tokens) {
            if let Some(last) = groups.last_mut()
                && last.section == meta.section
                && last.group == meta.group
            {
                last.items.push(meta.id);
            } else {
                groups.push(SettingGroupSlice {
                    section: meta.section,
                    group: meta.group,
                    items: vec![meta.id],
                });
            }
        }
    }
    groups
}

/// 统计搜索结果命中的总设置项数量。
pub fn count_group_items(groups: &[SettingGroupSlice]) -> usize {
    groups.iter().map(|g| g.items.len()).sum()
}

fn matches_all_tokens(meta: &SettingMeta, tokens: &[String]) -> bool {
    let section_label = meta.section.label().to_lowercase();
    let group_lower = meta.group.to_lowercase();
    let title_lower = meta.title.to_lowercase();
    let detail_lower = meta.detail.to_lowercase();

    tokens.iter().all(|token| {
        title_lower.contains(token)
            || detail_lower.contains(token)
            || group_lower.contains(token)
            || section_label.contains(token)
            || meta
                .keywords
                .iter()
                .any(|kw| kw.to_lowercase().contains(token))
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn empty_or_whitespace_query_returns_no_results() {
        assert!(search_settings("").is_empty());
        assert!(search_settings("   \t  ").is_empty());
    }

    #[test]
    fn matches_chinese_substrings_and_aggregates_by_group() {
        let groups = search_settings("自动保存");
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].section, SettingsSection::File);
        assert_eq!(groups[0].group, "保存与恢复");
        assert_eq!(
            groups[0].items,
            vec![
                SettingId::AutoSave,
                SettingId::AutoSaveOnSwitch,
                SettingId::RecoverDrafts,
            ]
        );
        assert_eq!(groups[1].section, SettingsSection::Image);
        assert_eq!(groups[1].group, "剪贴板");
        assert_eq!(groups[1].items, vec![SettingId::ImagePastePng]);
    }

    #[test]
    fn matches_case_insensitive_english_aliases_across_sections() {
        let dark = search_settings("DARK");
        assert_eq!(count_group_items(&dark), 1);
        assert_eq!(dark[0].items, vec![SettingId::ThemeAppearance]);

        let latex = search_settings("LaTeX");
        assert_eq!(count_group_items(&latex), 1);
        assert_eq!(latex[0].items, vec![SettingId::MdInlineMath]);

        let glob = search_settings("glob");
        assert_eq!(count_group_items(&glob), 2);
        assert_eq!(
            glob[0].items,
            vec![SettingId::TreeFilter, SettingId::LibraryFilter]
        );

        let typora = search_settings("typora");
        assert_eq!(count_group_items(&typora), 1);
        assert_eq!(typora[0].items, vec![SettingId::ImageAllowTypora]);
    }

    #[test]
    fn multi_term_and_query_narrows_results() {
        // 命中同一卡片分组「输入与自动配对」下的全部 3 项，再叠加关键词可进一步精确收窄。
        let paired_group = search_settings("自动 配对");
        assert_eq!(count_group_items(&paired_group), 3);

        let bracket_only = search_settings("自动 配对 括号");
        assert_eq!(count_group_items(&bracket_only), 1);
        assert_eq!(bracket_only[0].items, vec![SettingId::MdAutoPairBrackets]);

        let markdown_only = search_settings("自动 配对 闭合符号");
        assert_eq!(count_group_items(&markdown_only), 1);
        assert_eq!(markdown_only[0].items, vec![SettingId::MdAutoPairMarkdown]);
    }

    #[test]
    fn unknown_query_returns_empty() {
        assert!(search_settings("不存在的设置项xyz").is_empty());
    }

    #[test]
    fn catalog_covers_all_sections_without_duplicate_ids() {
        let mut seen = HashSet::new();
        for meta in CATALOG {
            assert!(seen.insert(meta.id), "重复注册了设置项 {:?}", meta.id);
            assert!(!meta.title.is_empty());
            assert!(!meta.group.is_empty());
        }
        for section in SettingsSection::ALL {
            let groups = groups_for_section(section);
            assert!(!groups.is_empty(), "分组 {:?} 不能为空", section);
        }
        assert_eq!(seen.len(), 31);
    }

    #[test]
    fn appearance_settings_searchable_by_chinese_and_english_keywords() {
        let font = search_settings("字号");
        assert_eq!(font[0].items, vec![SettingId::FontSize]);

        let zoom = search_settings("zoom");
        assert_eq!(
            zoom[0].items,
            vec![SettingId::ZoomLevel, SettingId::ZoomByMouse]
        );

        let status = search_settings("状态栏");
        assert!(status.iter().any(|g| g.items.contains(&SettingId::ShowStatusBar)));

        let wpm = search_settings("wpm");
        assert_eq!(wpm[0].items, vec![SettingId::ReadingSpeed]);

        let toolbar = search_settings("toolbar");
        assert_eq!(toolbar[0].items, vec![SettingId::ShowToolbar]);
    }
}
