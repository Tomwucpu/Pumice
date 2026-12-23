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
    // 编辑器
    EditorIndentSize,
    EditorPrettyIndent,
    EditorAutoPairBrackets,
    EditorAutoPairMarkdown,
    EditorEmojiAutocomplete,
    EditorExpandSimpleBlock,
    EditorCopyMarkdown,
    EditorLineWiseCopyCut,
    EditorDefaultLineEnding,
    EditorTypewriterMode,
    EditorFocusMode,
    EditorTypewriterMiddle,
    EditorTurnOffTypewriterFocus,
    // 图像
    ImageSaveMode,
    ImageApplyToLocal,
    ImageApplyToWeb,
    ImageAllowTypora,
    ImagePreferRelative,
    ImageAddDotSlash,
    ImageAutoEscapeUrl,
    // Markdown — 1. Markdown 语法偏好
    MdStrictMode,
    MdHeadingStyle,
    MdUlStyle,
    MdOlStyle,
    // Markdown — 2. Markdown 扩展语法
    MdAutoLink,
    MdInlineMath,
    MdSubscript,
    MdSuperscript,
    MdHighlight,
    MdAlert,
    MdDiagram,
    MdMermaidTheme,
    // Markdown — 3. 代码块
    MdCodeLineNumbers,
    MdCodeLineWrapping,
    MdCodeShiftTabAutoIndent,
    MdCodeIndentSize,
    MdDefaultCodeLang,
    MdDefaultCodeLangTrigger,
    // Markdown — 4. 公式
    MdLatexDelimiters,
    MdCodeBlockMath,
    MdPhysicsPackage,
    MdLegacyInlineMath,
    MdMathAutoNumbering,
    MdMathCopyFormat,
    // Markdown — 5. 空格与换行
    MdIndentFirstLine,
    MdShowBrTags,
    MdIgnoreLineBreak,
    // Markdown — 6. 输入与标点兼容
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
    // ── 编辑器 ──
    SettingMeta {
        id: SettingId::EditorIndentSize,
        section: SettingsSection::Editor,
        group: "默认缩进",
        title: "默认缩进",
        detail: "作用于工具栏、命令或快捷键创建的引用与列表，以及列表 Tab 缩进与回车续写",
        keywords: &[
            "indent",
            "indentation",
            "tab",
            "space",
            "auto",
            "缩进",
            "默认缩进",
            "制表符",
            "空格",
        ],
    },
    SettingMeta {
        id: SettingId::EditorPrettyIndent,
        section: SettingsSection::Editor,
        group: "默认缩进",
        title: "对齐缩进",
        detail: "开启后按缩进宽度自动补齐引用、无序、有序与任务列表标记后的对齐空格",
        keywords: &["pretty", "indent", "align", "对齐", "对齐缩进", "缩进"],
    },
    SettingMeta {
        id: SettingId::EditorAutoPairBrackets,
        section: SettingsSection::Editor,
        group: "使用成对的符号",
        title: "匹配括号和引号",
        detail: "输入括号与引号时按语境自动补齐右侧符号、支持跳过右符号与退格成对消除",
        keywords: &["pair", "bracket", "quote", "autopair", "括号", "引号", "配对", "匹配", "补齐"],
    },
    SettingMeta {
        id: SettingId::EditorAutoPairMarkdown,
        section: SettingsSection::Editor,
        group: "使用成对的符号",
        title: "匹配 Markdown 字符",
        detail: "输入 * / _ / ` / $ 时自动补齐闭合符号并支持退格成对消除（关闭括号配对时自动失效）",
        keywords: &[
            "pair",
            "markdown",
            "symbol",
            "autopair",
            "符号",
            "字符",
            "配对",
            "匹配",
            "闭合符号",
            "代码块",
        ],
    },
    SettingMeta {
        id: SettingId::EditorEmojiAutocomplete,
        section: SettingsSection::Editor,
        group: "自动补全",
        title: "开启 Emoji 自动补全",
        detail: "实时模式下输入 :shortcode 时弹出浮动候选框，关闭后立即隐藏已有浮层",
        keywords: &["emoji", "autocomplete", "suggest", "表情", "自动补全", "补全", "候选"],
    },
    SettingMeta {
        id: SettingId::EditorExpandSimpleBlock,
        section: SettingsSection::Editor,
        group: "即时渲染",
        title: "显示当前块元素的 Markdown 源码（支持标题等块元素）",
        detail: "关闭后聚焦标题时隐藏 # 前缀，聚焦链接定义与脚注定义保持渲染态",
        keywords: &[
            "live",
            "render",
            "expand",
            "heading",
            "simple",
            "source",
            "即时渲染",
            "标题",
            "块元素",
            "源码",
        ],
    },
    SettingMeta {
        id: SettingId::EditorCopyMarkdown,
        section: SettingsSection::Editor,
        group: "默认复制行为 (Ctrl+C)",
        title: "当复制纯文本时复制 Markdown 源码",
        detail: "关闭后实时模式 Ctrl+C / Ctrl+X 写入渲染后纯文本；源码模式与代码块/公式/HTML/YAML 内始终原样复制",
        keywords: &["copy", "markdown", "plain", "ctrl+c", "clipboard", "复制", "纯文本", "源码", "剪贴板"],
    },
    SettingMeta {
        id: SettingId::EditorLineWiseCopyCut,
        section: SettingsSection::Editor,
        group: "默认复制行为 (Ctrl+C)",
        title: "无选区时复制或剪切整行",
        detail: "在实时与源码模式下，无选区按 Ctrl+C 复制当前整行，按 Ctrl+X 移除整行及换行符",
        keywords: &["copy", "cut", "line", "linewise", "复制", "剪切", "整行", "无选区"],
    },
    SettingMeta {
        id: SettingId::EditorDefaultLineEnding,
        section: SettingsSection::Editor,
        group: "默认换行符",
        title: "新文件的默认换行符",
        detail: "仅作用于新建空白文档及尚无换行符的单行文档；打开已有文件保持原换行符",
        keywords: &["line ending", "eol", "lf", "crlf", "unix", "windows", "换行符", "换行"],
    },
    SettingMeta {
        id: SettingId::EditorTypewriterMode,
        section: SettingsSection::Editor,
        group: "打字机模式",
        title: "启用打字机模式",
        detail: "首尾增加半屏留白使首末行均可居中显示（快捷键 F9）",
        keywords: &["typewriter", "center", "middle", "f9", "打字机", "打字机模式", "居中"],
    },
    SettingMeta {
        id: SettingId::EditorFocusMode,
        section: SettingsSection::Editor,
        group: "打字机模式",
        title: "启用专注模式",
        detail: "淡化非当前块或段落，聚焦正在编辑的内容（快捷键 F8）",
        keywords: &["focus", "dim", "opacity", "f8", "专注", "专注模式", "淡化"],
    },
    SettingMeta {
        id: SettingId::EditorTypewriterMiddle,
        section: SettingsSection::Editor,
        group: "打字机模式",
        title: "在打字机模式下，始终保证光标在屏幕中间",
        detail: "移动光标或编辑时自动将当前行平稳滚动至视口中央",
        keywords: &["typewriter", "caret", "middle", "center", "scroll", "打字机", "光标", "中间", "居中"],
    },
    SettingMeta {
        id: SettingId::EditorTurnOffTypewriterFocus,
        section: SettingsSection::Editor,
        group: "打字机模式",
        title: "关闭 打字机模式 / 专注模式",
        detail: "同时关闭打字机模式与专注模式，并跨窗口同步状态",
        keywords: &["turn off", "disable", "reset", "typewriter", "focus", "关闭", "打字机", "专注"],
    },
    // ── 图像 ──
    SettingMeta {
        id: SettingId::ImageSaveMode,
        section: SettingsSection::Image,
        group: "插入图片时…",
        title: "插入图片时…",
        detail: "插入或粘贴图片时的默认落盘位置，支持 ${filename} 变量",
        keywords: &[
            "image",
            "picture",
            "assets",
            "path",
            "directory",
            "filename",
            "无特殊操作",
            "当前文件夹",
            "复制图片到",
            "指定路径",
            "自定义目录",
            "保存位置",
            "图像",
            "图片",
            "路径",
        ],
    },
    SettingMeta {
        id: SettingId::ImageApplyToLocal,
        section: SettingsSection::Image,
        group: "插入图片时…",
        title: "对本地位置的图片应用上述规则",
        detail: "关闭后，插入或拖入本地图片时直接引用原图，不执行复制",
        keywords: &["local", "image", "copy", "move", "本地", "原图", "复制", "规则"],
    },
    SettingMeta {
        id: SettingId::ImageApplyToWeb,
        section: SettingsSection::Image,
        group: "插入图片时…",
        title: "对网络位置的图片应用上述规则",
        detail: "粘贴含 http(s):// 图片链接的文本时异步下载到本地规则目录，失败则保留原链接",
        keywords: &["web", "online", "remote", "http", "https", "download", "网络", "下载", "转存"],
    },
    SettingMeta {
        id: SettingId::ImageAllowTypora,
        section: SettingsSection::Image,
        group: "插入图片时…",
        title: "允许文档 YAML 指定图片目录",
        detail: "读取文档头部 YAML 中的 typora-copy-images-to 本地相对路径",
        keywords: &["typora", "yaml", "frontmatter", "copy-images-to", "图片目录", "覆盖"],
    },
    SettingMeta {
        id: SettingId::ImagePreferRelative,
        section: SettingsSection::Image,
        group: "图片语法偏好",
        title: "优先使用相对路径",
        detail: "已保存且同盘符的文档优先输出相对路径；关闭或跨盘符时回退 file:/// 路径",
        keywords: &["relative", "path", "syntax", "相对路径", "绝对路径", "语法", "偏好"],
    },
    SettingMeta {
        id: SettingId::ImageAddDotSlash,
        section: SettingsSection::Image,
        group: "图片语法偏好",
        title: "为相对路径添加 ./",
        detail: "开启时使用 ./assets/image.png 而非 assets/image.png（上级 ../ 路径不受影响）",
        keywords: &["dot", "slash", "./", "prefix", "relative", "相对路径", "前缀"],
    },
    SettingMeta {
        id: SettingId::ImageAutoEscapeUrl,
        section: SettingsSection::Image,
        group: "图片语法偏好",
        title: "插入时自动转义图片 URL",
        detail: "开启时对空格、中文与括号执行百分号编码；关闭时保留可读文本，必要时以 <...> 包裹",
        keywords: &["escape", "encode", "url", "percent", "space", "转义", "编码", "空格", "兼容"],
    },
    // ── Markdown ──
    // 1. Markdown 语法偏好
    SettingMeta {
        id: SettingId::MdStrictMode,
        section: SettingsSection::Markdown,
        group: "Markdown 语法偏好",
        title: "严格模式",
        detail: "严格遵循 CommonMark/GFM 侧翼规则，插入或转换块级元素时自动补齐空行分隔",
        keywords: &[
            "strict",
            "strict mode",
            "commonmark",
            "syntax",
            "严格模式",
            "语法偏好",
            "空行",
        ],
    },
    SettingMeta {
        id: SettingId::MdHeadingStyle,
        section: SettingsSection::Markdown,
        group: "Markdown 语法偏好",
        title: "标题样式",
        detail: "选择快捷键与工具栏生成标题时的 Markdown 语法风格（ATX / ATX 后缀 / Setext）",
        keywords: &[
            "heading",
            "header",
            "atx",
            "setext",
            "h1",
            "h2",
            "标题",
            "标题样式",
            "下划线",
        ],
    },
    SettingMeta {
        id: SettingId::MdUlStyle,
        section: SettingsSection::Markdown,
        group: "Markdown 语法偏好",
        title: "无序列表",
        detail: "设置工具栏与快捷键创建无序列表和任务列表时使用的默认项目符号（- / + / *）",
        keywords: &[
            "unordered",
            "bullet",
            "list",
            "ul",
            "dash",
            "plus",
            "asterisk",
            "无序列表",
            "项目符号",
        ],
    },
    SettingMeta {
        id: SettingId::MdOlStyle,
        section: SettingsSection::Markdown,
        group: "Markdown 语法偏好",
        title: "有序列表",
        detail: "选择创建及回车续写有序列表时采用递增编号（1. 2. 3.）或统一固定 1.",
        keywords: &[
            "ordered",
            "list",
            "ol",
            "number",
            "increment",
            "fixed",
            "有序列表",
            "编号",
            "递增",
        ],
    },
    // 2. Markdown 扩展语法
    SettingMeta {
        id: SettingId::MdAutoLink,
        section: SettingsSection::Markdown,
        group: "Markdown 扩展语法",
        title: "自动识别链接",
        detail: "自动将正文中的 http(s):// 网址与 mailto:user@example.com 邮箱识别为可点击链接",
        keywords: &[
            "autolink",
            "auto link",
            "url",
            "http",
            "https",
            "mailto",
            "link",
            "自动链接",
            "自动识别链接",
            "裸链",
            "邮箱",
        ],
    },
    SettingMeta {
        id: SettingId::MdInlineMath,
        section: SettingsSection::Markdown,
        group: "Markdown 扩展语法",
        title: "内联公式（例：$x$）",
        detail: "使用 $...$ 语法渲染行内 LaTeX 公式，关闭后避免货币符号被误解析为公式",
        keywords: &[
            "math",
            "latex",
            "formula",
            "inline",
            "inline math",
            "$",
            "内联公式",
            "行内公式",
            "公式",
            "数学",
        ],
    },
    SettingMeta {
        id: SettingId::MdSubscript,
        section: SettingsSection::Markdown,
        group: "Markdown 扩展语法",
        title: "下标（例：H~2~O）",
        detail: "使用 ~内容~ 语法渲染下标（含词内下标，不影响 ~~删除线~~），开启后即时生效",
        keywords: &["subscript", "sub", "~", "下标"],
    },
    SettingMeta {
        id: SettingId::MdSuperscript,
        section: SettingsSection::Markdown,
        group: "Markdown 扩展语法",
        title: "上标（例：X^2^）",
        detail: "使用 ^内容^ 语法渲染上标（含词内上标），开启后即时生效",
        keywords: &["superscript", "sup", "^", "上标"],
    },
    SettingMeta {
        id: SettingId::MdHighlight,
        section: SettingsSection::Markdown,
        group: "Markdown 扩展语法",
        title: "高亮（例：==key==）",
        detail: "使用 ==文本== 语法标记重点内容，开启后即时生效",
        keywords: &["highlight", "mark", "==", "高亮", "荧光笔"],
    },
    SettingMeta {
        id: SettingId::MdAlert,
        section: SettingsSection::Markdown,
        group: "Markdown 扩展语法",
        title: "GitHub 风格警报框",
        detail: "将 > [!NOTE] / [!TIP] / [!WARNING] 等引用块渲染为彩色警报卡片，关闭后按普通引用显示",
        keywords: &[
            "alert",
            "callout",
            "github",
            "gfm",
            "note",
            "tip",
            "warning",
            "警报",
            "警报框",
            "警告框",
            "提示框",
        ],
    },
    SettingMeta {
        id: SettingId::MdDiagram,
        section: SettingsSection::Markdown,
        group: "Markdown 扩展语法",
        title: "图表",
        detail: "将 ```mermaid 围栏代码块渲染为可视化图表卡片，关闭后按普通代码块显示",
        keywords: &[
            "diagram",
            "mermaid",
            "chart",
            "graph",
            "flowchart",
            "图表",
            "流程图",
            "时序图",
        ],
    },
    SettingMeta {
        id: SettingId::MdMermaidTheme,
        section: SettingsSection::Markdown,
        group: "Markdown 扩展语法",
        title: "图表主题",
        detail: "切换 Mermaid 图表默认配色风格（经典为 Mermaid 原版配色，Studio 为现代低噪风格；文档源码 init 配置仍优先）",
        keywords: &[
            "mermaid",
            "diagram",
            "theme",
            "classic",
            "studio",
            "default",
            "图表",
            "图表主题",
            "主题",
            "经典",
            "默认",
        ],
    },
    // 3. 代码块
    SettingMeta {
        id: SettingId::MdCodeLineNumbers,
        section: SettingsSection::Markdown,
        group: "代码块",
        title: "显示行号",
        detail: "在实时模式的代码块左侧显示行号槽，开启或关闭后即时生效",
        keywords: &[
            "code",
            "line number",
            "line numbers",
            "gutter",
            "代码块",
            "行号",
            "显示行号",
        ],
    },
    SettingMeta {
        id: SettingId::MdCodeLineWrapping,
        section: SettingsSection::Markdown,
        group: "代码块",
        title: "代码块自动换行",
        detail: "关闭后超长代码行不折行，支持横向滚轮滑动与光标自动跟随",
        keywords: &[
            "code",
            "wrap",
            "wrapping",
            "line wrap",
            "scroll",
            "horizontal",
            "代码块",
            "自动换行",
            "横向滚动",
        ],
    },
    SettingMeta {
        id: SettingId::MdCodeShiftTabAutoIndent,
        section: SettingsSection::Markdown,
        group: "代码块",
        title: "按 Shift+Tab 时自动调整所选代码缩进",
        detail: "在代码块内按 Shift+Tab 时根据括号与冒号嵌套层级自动重排当前行或选区缩进",
        keywords: &[
            "code",
            "shift+tab",
            "auto indent",
            "format",
            "reindent",
            "代码块",
            "自动缩进",
            "缩进",
        ],
    },
    SettingMeta {
        id: SettingId::MdCodeIndentSize,
        section: SettingsSection::Markdown,
        group: "代码块",
        title: "代码缩进",
        detail: "代码块内按 Tab / Shift+Tab 缩进与自动调整缩进时使用的空格宽度（2–5）",
        keywords: &[
            "code",
            "code indent",
            "indent",
            "tab",
            "spaces",
            "代码块",
            "代码缩进",
            "缩进宽度",
        ],
    },
    SettingMeta {
        id: SettingId::MdDefaultCodeLang,
        section: SettingsSection::Markdown,
        group: "代码块",
        title: "默认的代码块语言",
        detail: "新建代码块时自动填入的语言标识（留空、沿用上次使用的语言，或指定任意语言）",
        keywords: &[
            "code",
            "default language",
            "language",
            "fence",
            "last used",
            "默认语言",
            "代码块语言",
            "上次使用的",
        ],
    },
    SettingMeta {
        id: SettingId::MdDefaultCodeLangTrigger,
        section: SettingsSection::Markdown,
        group: "代码块",
        title: "自动添加默认代码块语言的时机",
        detail: "决定输入 ``` 回车锁定、菜单/快捷键插入代码块或两者皆是时填入默认语言",
        keywords: &[
            "code",
            "default language",
            "trigger",
            "menubar",
            "shortcut",
            "markdown",
            "围栏",
            "触发时机",
            "菜单",
        ],
    },
    // 4. 公式
    SettingMeta {
        id: SettingId::MdLatexDelimiters,
        section: SettingsSection::Markdown,
        group: "公式",
        title: "LaTeX 风格定界符（\\( \\) 与 \\[ \\]）",
        detail: "支持使用 \\(...\\) 书写行内公式、\\[...\\] 书写块级公式（独立于 $...$ 开关）",
        keywords: &[
            "math",
            "latex",
            "delimiter",
            "delimiters",
            "\\(",
            "\\[",
            "定界符",
            "公式",
            "数学",
        ],
    },
    SettingMeta {
        id: SettingId::MdCodeBlockMath,
        section: SettingsSection::Markdown,
        group: "公式",
        title: "代码块公式（```math）",
        detail: "将语言为 math 的围栏代码块解析并渲染为块级公式，关闭后按普通代码块处理",
        keywords: &[
            "math",
            "code block",
            "fence",
            "```math",
            "代码块公式",
            "公式块",
            "公式",
        ],
    },
    SettingMeta {
        id: SettingId::MdPhysicsPackage,
        section: SettingsSection::Markdown,
        group: "公式",
        title: "启用 physics 宏包（可能覆盖标准命令）",
        detail: "启用 MathJax physics 扩展（如 \\dv、\\bra、\\ket），可能覆盖标准 \\div、\\Re 等命令",
        keywords: &[
            "math", "physics", "latex", "macro", "dv", "bra", "ket", "公式", "数学", "物理",
            "宏包",
        ],
    },
    SettingMeta {
        id: SettingId::MdLegacyInlineMath,
        section: SettingsSection::Markdown,
        group: "公式",
        title: "旧版行内公式解析（兼容模式）",
        detail: "放宽单行 $...$ 匹配规则，允许开闭空格与闭 $ 后紧跟数字（如 $ x $、$a$1）",
        keywords: &[
            "math",
            "legacy",
            "legacy math",
            "compat",
            "inline",
            "旧版",
            "兼容模式",
            "行内公式",
            "公式",
        ],
    },
    SettingMeta {
        id: SettingId::MdMathAutoNumbering,
        section: SettingsSection::Markdown,
        group: "公式",
        title: "公式自动编号",
        detail: "控制块级公式自动编号方式（手动 \\tag{...} 在任意模式下均可用）",
        keywords: &[
            "math", "equation", "number", "numbering", "ams", "tag", "label", "eqref",
            "formula", "公式", "数学", "编号", "自动编号", "交叉引用",
        ],
    },
    SettingMeta {
        id: SettingId::MdMathCopyFormat,
        section: SettingsSection::Markdown,
        group: "公式",
        title: "当复制为无格式 HTML 时公式格式",
        detail: "选择「复制为 HTML 代码」时将公式输出为内联 MathJax SVG 矢量图或原始 LaTeX 代码",
        keywords: &[
            "math",
            "copy",
            "html",
            "svg",
            "latex",
            "clipboard",
            "复制为html",
            "公式格式",
            "矢量图",
        ],
    },
    // 5. 空格与换行
    SettingMeta {
        id: SettingId::MdIndentFirstLine,
        section: SettingsSection::Markdown,
        group: "空格与换行",
        title: "首行缩进",
        detail: "在实时模式下为普通正文段落首行自动增加 2em 缩进（不影响标题、列表与代码块）",
        keywords: &[
            "indent",
            "first line",
            "2em",
            "paragraph",
            "首行缩进",
            "段落缩进",
            "空格",
        ],
    },
    SettingMeta {
        id: SettingId::MdShowBrTags,
        section: SettingsSection::Markdown,
        group: "空格与换行",
        title: "编辑时显示 <br/>",
        detail: "在实时模式下将行内 <br/> 硬换行位置显示为淡色只读标记，便于识别显式换行",
        keywords: &[
            "br",
            "<br/>",
            "line break",
            "hard break",
            "硬换行",
            "换行",
            "显示标签",
        ],
    },
    SettingMeta {
        id: SettingId::MdIgnoreLineBreak,
        section: SettingsSection::Markdown,
        group: "空格与换行",
        title: "编辑时空格与换行",
        detail: "选择在实时模式下保留原样，或忽略连续空格并将普通正文段落中的单个换行合并排版",
        keywords: &[
            "whitespace",
            "space",
            "line break",
            "soft break",
            "collapse",
            "空格",
            "连续空格",
            "单个换行",
            "忽略",
            "保留",
        ],
    },
    // 6. 输入与标点兼容
    SettingMeta {
        id: SettingId::MdRemapCjkPunctuation,
        section: SettingsSection::Markdown,
        group: "输入与标点兼容",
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
        assert_eq!(groups.len(), 1);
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
    }

    #[test]
    fn matches_case_insensitive_english_aliases_across_sections() {
        let dark = search_settings("DARK");
        assert_eq!(count_group_items(&dark), 1);
        assert_eq!(dark[0].items, vec![SettingId::ThemeAppearance]);

        let latex = search_settings("LaTeX");
        assert!(latex.iter().any(|g| g.items.contains(&SettingId::MdInlineMath)));
        assert!(latex.iter().any(|g| g.items.contains(&SettingId::MdLatexDelimiters)));
        assert!(latex.iter().any(|g| g.items.contains(&SettingId::MdPhysicsPackage)));
        assert!(latex.iter().any(|g| g.items.contains(&SettingId::MdMathCopyFormat)));

        let eqref = search_settings("eqref");
        assert_eq!(count_group_items(&eqref), 1);
        assert_eq!(eqref[0].items, vec![SettingId::MdMathAutoNumbering]);

        let physics = search_settings("physics");
        assert_eq!(count_group_items(&physics), 1);
        assert_eq!(physics[0].items, vec![SettingId::MdPhysicsPackage]);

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
        // 命中同一卡片分组「使用成对的符号」下的两项，再叠加关键词可进一步精确收窄。
        let paired_group = search_settings("配对 匹配");
        assert_eq!(count_group_items(&paired_group), 2);

        let bracket_only = search_settings("配对 引号");
        assert_eq!(count_group_items(&bracket_only), 1);
        assert_eq!(bracket_only[0].items, vec![SettingId::EditorAutoPairBrackets]);

        let markdown_only = search_settings("配对 闭合符号");
        assert_eq!(count_group_items(&markdown_only), 1);
        assert_eq!(markdown_only[0].items, vec![SettingId::EditorAutoPairMarkdown]);
    }

    #[test]
    fn editor_settings_groups_and_keywords_are_searchable() {
        let groups = groups_for_section(SettingsSection::Editor);
        assert_eq!(groups.len(), 7);
        assert_eq!(groups[0].group, "默认缩进");
        assert_eq!(groups[1].group, "使用成对的符号");
        assert_eq!(groups[2].group, "自动补全");
        assert_eq!(groups[3].group, "即时渲染");
        assert_eq!(groups[4].group, "默认复制行为 (Ctrl+C)");
        assert_eq!(groups[5].group, "默认换行符");
        assert_eq!(groups[6].group, "打字机模式");

        assert_eq!(search_settings("缩进")[0].section, SettingsSection::Editor);
        assert_eq!(search_settings("emoji")[0].items, vec![SettingId::EditorEmojiAutocomplete]);
        assert_eq!(search_settings("crlf")[0].items, vec![SettingId::EditorDefaultLineEnding]);
        assert!(search_settings("打字机")[0].items.contains(&SettingId::EditorTypewriterMode));
        assert!(search_settings("专注")[0].items.contains(&SettingId::EditorFocusMode));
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
            if section == SettingsSection::Shortcuts {
                // 快捷键页内容由 pumice_storage::SHORTCUT_CATALOG 独立提供。
                assert!(groups_for_section(section).is_empty());
                continue;
            }
            let groups = groups_for_section(section);
            assert!(!groups.is_empty(), "分组 {:?} 不能为空", section);
        }
        assert_eq!(seen.len(), 69);
    }

    #[test]
    fn markdown_settings_cover_six_cards_and_bilingual_search() {
        let groups = groups_for_section(SettingsSection::Markdown);
        assert_eq!(groups.len(), 6);
        assert_eq!(groups[0].group, "Markdown 语法偏好");
        assert_eq!(groups[0].items.len(), 4);
        assert_eq!(groups[1].group, "Markdown 扩展语法");
        assert_eq!(groups[1].items.len(), 8);
        assert_eq!(groups[2].group, "代码块");
        assert_eq!(groups[2].items.len(), 6);
        assert_eq!(groups[3].group, "公式");
        assert_eq!(groups[3].items.len(), 6);
        assert_eq!(groups[4].group, "空格与换行");
        assert_eq!(groups[4].items.len(), 3);
        assert_eq!(groups[5].group, "输入与标点兼容");
        assert_eq!(groups[5].items, vec![SettingId::MdRemapCjkPunctuation]);

        assert_eq!(search_settings("strict")[0].items, vec![SettingId::MdStrictMode]);
        assert_eq!(search_settings("setext")[0].items, vec![SettingId::MdHeadingStyle]);
        assert_eq!(search_settings("mailto")[0].items, vec![SettingId::MdAutoLink]);
        assert_eq!(
            search_settings("mermaid")[0].items,
            vec![SettingId::MdDiagram, SettingId::MdMermaidTheme]
        );
        assert_eq!(
            search_settings("studio")[0].items,
            vec![SettingId::MdMermaidTheme]
        );
        assert_eq!(search_settings("wrap")[0].items, vec![SettingId::MdCodeLineWrapping]);
        assert!(
            search_settings("shift+tab")[0]
                .items
                .contains(&SettingId::MdCodeShiftTabAutoIndent)
        );
        assert_eq!(search_settings("svg")[0].items, vec![SettingId::MdMathCopyFormat]);
        assert_eq!(search_settings("首行缩进")[0].items, vec![SettingId::MdIndentFirstLine]);
        assert_eq!(search_settings("<br/>")[0].items, vec![SettingId::MdShowBrTags]);
        assert_eq!(search_settings("whitespace")[0].items, vec![SettingId::MdIgnoreLineBreak]);
    }

    #[test]
    fn image_settings_match_typora_groups_and_keywords() {
        let groups = groups_for_section(SettingsSection::Image);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].group, "插入图片时…");
        assert_eq!(
            groups[0].items,
            vec![
                SettingId::ImageSaveMode,
                SettingId::ImageApplyToLocal,
                SettingId::ImageApplyToWeb,
                SettingId::ImageAllowTypora,
            ]
        );
        assert_eq!(groups[1].group, "图片语法偏好");
        assert_eq!(
            groups[1].items,
            vec![
                SettingId::ImagePreferRelative,
                SettingId::ImageAddDotSlash,
                SettingId::ImageAutoEscapeUrl,
            ]
        );

        let web = search_settings("网络");
        assert_eq!(web[0].items, vec![SettingId::ImageApplyToWeb]);

        let rel = search_settings("相对路径");
        assert!(rel.iter().any(|g| {
            g.items.contains(&SettingId::ImagePreferRelative)
                && g.items.contains(&SettingId::ImageAddDotSlash)
        }));

        let escape = search_settings("escape");
        assert_eq!(escape[0].items, vec![SettingId::ImageAutoEscapeUrl]);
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
