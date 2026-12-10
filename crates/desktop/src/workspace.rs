use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use gpui::{prelude::*, *};
use pumice_storage::*;

use crate::{
    anim,
    code_block::CodeBlockState,
    editor::{
        Dismiss, Editor, Find, InsertPicture, New, Open, OpenFolder, Palette, Save, SaveAs,
        SearchFiles, ToggleSidebar, ToggleSource,
    },
    field::Field,
    grid::GridState,
    icons, outline, search,
    settings_ui::SettingsUiState,
    sidebar::SidebarState,
    theme::{self, Theme, metrics},
};

/// 查找命中上限，避免超长文档在极端查询下占用过多内存。
const FIND_LIMIT: usize = 2000;
const TOAST_MS: u64 = 2200;
/// 光标闪烁周期（半周期），与常见编辑器保持接近。
const CARET_BLINK_MS: u64 = 530;

#[derive(Clone)]
pub(crate) enum Destination {
    New,
    Open(PathBuf),
    OpenAt(PathBuf, usize),
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    Format(pumice_core::FormatCmd),
    CopyPlain,
    New,
    Open,
    OpenFolder,
    Save,
    SaveAs,
    Find,
    SearchFiles,
    Source,
    Sidebar,
    ToggleView,
    Theme,
    Settings,
    Picture,
    CodeBlock,
    FrontMatter,
    TableSource,
}

const COMMANDS: &[(Command, &str, &str)] = &[
    (Command::New, "新建文档", "Ctrl+N"),
    (Command::Open, "打开文件…", "Ctrl+O"),
    (Command::OpenFolder, "打开文件夹…", "Ctrl+Shift+O"),
    (Command::Save, "保存", "Ctrl+S"),
    (Command::SaveAs, "另存为…", "Ctrl+Shift+S"),
    (Command::Find, "在文档中查找…", "Ctrl+F"),
    (Command::SearchFiles, "在文件夹中查找…", "Ctrl+Shift+F"),
    (Command::Source, "切换源码模式", "Ctrl+/"),
    (Command::Sidebar, "切换侧边栏", "Ctrl+Shift+L"),
    (Command::ToggleView, "切换文件树 / 文件库视图", ""),
    (Command::Theme, "切换外观", ""),
    (Command::Settings, "设置…", ""),
    (Command::Picture, "插入图片…", "Ctrl+Shift+I"),
    (Command::FrontMatter, "插入 YAML 元数据块", ""),
    (Command::CodeBlock, "插入代码块", "Ctrl+Shift+K"),
    (Command::CopyPlain,"复制纯文本","Ctrl+Shift+C"),
    (Command::Format(pumice_core::FormatCmd::Bold),"粗体","Ctrl+B"),
    (Command::Format(pumice_core::FormatCmd::Italic),"斜体","Ctrl+I"),
    (Command::Format(pumice_core::FormatCmd::Underline),"下划线","Ctrl+U"),
    (Command::Format(pumice_core::FormatCmd::Code),"行内代码","Ctrl+Shift+`"),
    (Command::Format(pumice_core::FormatCmd::Strike),"删除线","Alt+Shift+5"),
    (Command::Format(pumice_core::FormatCmd::Highlight),"高亮",""),
    (Command::Format(pumice_core::FormatCmd::Superscript),"上标",""),
    (Command::Format(pumice_core::FormatCmd::Subscript),"下标",""),
    (Command::Format(pumice_core::FormatCmd::Link),"链接","Ctrl+K"),
    (Command::Format(pumice_core::FormatCmd::ClearFormat),"清除格式","Ctrl+\\"),
    (Command::Format(pumice_core::FormatCmd::Paragraph),"段落","Ctrl+0"),
    (Command::Format(pumice_core::FormatCmd::PromoteHeading),"提升标题","Ctrl+="),
    (Command::Format(pumice_core::FormatCmd::DemoteHeading),"降低标题","Ctrl+-"),
    (Command::Format(pumice_core::FormatCmd::Quote),"引用","Ctrl+Shift+Q"),
    (Command::Format(pumice_core::FormatCmd::OrderedList),"有序列表","Ctrl+Shift+["),
    (Command::Format(pumice_core::FormatCmd::UnorderedList),"无序列表","Ctrl+Shift+]"),
    (Command::Format(pumice_core::FormatCmd::Table),"表格","Ctrl+T"),
    (Command::Format(pumice_core::FormatCmd::Heading(1)),"1 级标题","Ctrl+1"),
    (Command::Format(pumice_core::FormatCmd::Heading(2)),"2 级标题","Ctrl+2"),
    (Command::Format(pumice_core::FormatCmd::Heading(3)),"3 级标题","Ctrl+3"),
    (Command::Format(pumice_core::FormatCmd::Heading(4)),"4 级标题","Ctrl+4"),
    (Command::Format(pumice_core::FormatCmd::Heading(5)),"5 级标题","Ctrl+5"),
    (Command::Format(pumice_core::FormatCmd::Heading(6)),"6 级标题","Ctrl+6"),

    (Command::TableSource, "切换表格源码", ""),
];

#[derive(Default)]
struct FindState {
    query: String,
    hits: Vec<std::ops::Range<usize>>,
    current: usize,
    revision: u64,
}

pub struct Workspace {
    pub editor: Editor,
    pub theme: Theme,
    store: Option<Store>,
    pub(crate) settings: Settings,
    pub(crate) path: Option<PathBuf>,
    bom: bool,
    hash: Option<[u8; 32]>,
    pending: Vec<PendingPicture>,
    pub(crate) sidebar: SidebarState,
    pub(crate) settings_ui: SettingsUiState,
    pub grid: GridState,
    pub code_block: CodeBlockState,
    /// 当前选中的块级图片（图片语法在源文中的起点）。点击图片只选中，不回退源码。
    pub selected_picture: Option<usize>,
    /// 鼠标悬停在链接上时显示的 URL。由行渲染里的鼠标移动更新。
    pub link_tip: Option<SharedString>,
    /// 图片原始尺寸缓存：解码器不暴露同步尺寸，读文件头的开销要避免每帧重复。
    picture_sizes: RefCell<BTreeMap<PathBuf, Option<(u32, u32)>>>,
    pub(crate) show_outline: bool,
    pub(crate) show_sidebar: bool,
    pub(crate) show_settings: bool,
    pub(crate) path_field: Entity<Field>,
    notice: Option<String>,
    draft_timer: Option<Task<()>>,
    activation_check: Option<Task<()>>,
    pub(crate) modal: bool,
    closing: bool,
    conflict: bool,

    appearance: Appearance,
    saving: bool,
    toast: Option<String>,
    toast_timer: Option<Task<()>>,
    pub(crate) outline_state: outline::OutlineState,
    /// 光标闪烁定时任务，失焦时丢弃以取消。
    blink: Option<Task<()>>,
    find: FindState,
    find_field: Entity<Field>,
    find_open: bool,
    palette_field: Entity<Field>,
    pub(crate) palette_open: bool,
    palette_cursor: usize,
    /// 输入框通知订阅，必须随 Workspace 存活。
    pub(crate) _subscriptions: Vec<Subscription>,
    /// 当前悬停元素的键。放在 Rc 里，渲染闭包无需 &mut 上下文即可写入。
    hover: Rc<RefCell<Option<SharedString>>>,
    /// 分段控件上一格下标，供滑块位移动画使用。
    pub(crate) tab_from: usize,
    /// 侧栏展开/收起次数；为 0 时首帧直接落位，不做入场滑动。
    pub(crate) sidebar_gen: usize,
    /// 浮层打开次数，作为动画 id 让每次打开都重播入场动画。
    find_gen: usize,
    palette_gen: usize,
    pub(crate) settings_gen: usize,
    toast_gen: usize,
}

fn resolve_theme(appearance: Appearance, window: &Window) -> Theme {
    match appearance {
        Appearance::Light => theme::light(),
        Appearance::Dark => theme::dark(),
        Appearance::System => match window.appearance() {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => theme::dark(),
            _ => theme::light(),
        },
    }
}

impl Workspace {
    pub fn new(initial: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = Editor::new(cx);
        editor.focus.focus(window);
        let store = Store::local().ok();
        let settings = store
            .as_ref()
            .and_then(|store| store.settings().ok())
            .unwrap_or_default();
        let appearance = settings.appearance;
        let theme = resolve_theme(appearance, window);
        let path_field = cx.new(|cx| Field::new_mono(&settings.images.directory, theme, cx));
        let find_field = cx.new(|cx| {
            Field::new("", theme, cx)
                .placeholder("在文档中查找")
                .plain()
        });
        let palette_field = cx.new(|cx| {
            Field::new("", theme, cx)
                .placeholder("输入命令…")
                .plain()
                .large()
        });
        let focus = editor.focus.clone();
        let subscriptions = vec![
            cx.observe(&find_field, |this, _, cx| this.on_find_input(cx)),
            cx.observe(&palette_field, |this, _, cx| {
                this.palette_cursor = 0;
                cx.notify();
            }),
            cx.on_focus(&focus, window, |this, _, cx| this.start_blink(cx)),
            cx.on_blur(&focus, window, |this, _, cx| this.stop_blink(cx)),
        ];
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| {
                this.grid_commit(window, cx);
                if this.closing || !this.editor.doc.is_dirty() {
                    return true;
                }
                this.visit(Destination::Close, window, cx);
                false
            })
            .unwrap_or(true)
        });
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.check_disk(cx);
            }
        })
        .detach();
        cx.observe_window_appearance(window, |this, window, cx| {
            if this.appearance == Appearance::System {
                let theme = resolve_theme(Appearance::System, window);
                this.apply_theme(theme, cx);
            }
        })
        .detach();
        let sidebar = SidebarState::new(&settings.sidebar, theme, cx);
        let mut work = Self {
            editor,
            theme,
            store,
            settings,
            path: None,
            bom: false,
            hash: None,
            pending: Vec::new(),
            sidebar,
            settings_ui: SettingsUiState::default(),
            grid: GridState::default(),
            code_block: CodeBlockState::default(),
            selected_picture: None,
            link_tip: None,
            picture_sizes: RefCell::default(),
            show_outline: true,
            show_sidebar: true,
            show_settings: false,
            path_field,
            notice: None,
            draft_timer: None,
            activation_check: None,
            modal: false,
            closing: false,
            conflict: false,
            appearance,
            saving: false,
            toast: None,
            toast_timer: None,
            outline_state: outline::OutlineState::new(),
            blink: None,
            find: FindState::default(),
            find_field,
            find_open: false,
            palette_field,
            palette_open: false,
            palette_cursor: 0,
            _subscriptions: subscriptions,
            hover: Rc::default(),
            tab_from: 1,
            sidebar_gen: 0,
            find_gen: 0,
            palette_gen: 0,
            settings_gen: 0,
            toast_gen: 0,
        };
        work.init_sidebar(cx);
        cx.on_next_frame(window, move |this, window, cx| {
            let draft = this
                .store
                .as_ref()
                .and_then(|store| store.draft().ok())
                .flatten();
            if let Some(draft) = draft {
                this.offer_recovery(draft, initial, window, cx);
            } else if let Some(path) = initial {
                this.open(path, window, cx);
            } else {
                // 首次启动展示示例文档，用来直观呈现排版与各类元素。
                this.load(
                    None,
                    false,
                    None,
                    crate::welcome::SAMPLE,
                    false,
                    0,
                    window,
                    cx,
                );
            }
        });
        work.update_title(window);
        // 构造时编辑器已获得焦点，订阅不会补发一次 on_focus，这里主动起一轮闪烁。
        work.start_blink(cx);
        work
    }

    pub(crate) fn update_title(&mut self, window: &mut Window) {
        window.set_window_title(&format!("{} — Pumice", self.name()));
    }

    fn name(&self) -> String {
        self.path
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "未命名".into())
    }

    pub fn is_hovered(&self, key: &str) -> bool {
        self.hover
            .borrow()
            .as_ref()
            .is_some_and(|value| value.as_ref() == key)
    }

    pub fn hover_state(&self) -> Rc<RefCell<Option<SharedString>>> {
        self.hover.clone()
    }

    pub(crate) fn clear_hover(&mut self, cx: &mut Context<Self>) {
        if self.hover.borrow_mut().take().is_some() {
            cx.notify();
        }
    }

    fn set_hover_key(&mut self, key: SharedString, hovered: bool, cx: &mut Context<Self>) {
        if hovered && self.sidebar.overlay_open() {
            return;
        }
        let changed = {
            let mut current = self.hover.borrow_mut();
            if hovered {
                if current.as_ref() == Some(&key) {
                    false
                } else {
                    *current = Some(key);
                    true
                }
            } else if current.as_ref() == Some(&key) {
                *current = None;
                true
            } else {
                false
            }
        };
        if changed {
            cx.notify();
        }
    }

    /// 聚焦时启动光标闪烁循环；任务随字段丢弃而取消。
    fn start_blink(&mut self, cx: &mut Context<Self>) {
        self.blink.take();
        self.editor.caret_on = true;
        self.blink = Some(cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(CARET_BLINK_MS))
                    .await;
                let alive = weak.update(cx, |this, cx| {
                    this.editor.caret_on = !this.editor.caret_on;
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    /// 失焦时停止闪烁：取消计时任务并让光标回到可见相位。
    fn stop_blink(&mut self, cx: &mut Context<Self>) {
        self.blink.take();
        self.editor.caret_on = true;
        cx.notify();
    }

    pub fn newline(&self) -> &'static str {
        let doc = &self.editor.doc;
        if doc.slice(doc.line_end(0)..doc.line_start(1)) == "\r\n" {
            "\r\n"
        } else {
            "\n"
        }
    }

    pub(crate) fn note(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        let message = message.into();
        self.notice = Some(message.clone());
        self.show_toast(message, cx);
    }

    pub(crate) fn markdown_options(&self) -> pumice_core::MarkdownOptions {
        pumice_core::MarkdownOptions {
            highlight: self.settings.markdown.enable_highlight,
            superscript: self.settings.markdown.enable_superscript,
            subscript: self.settings.markdown.enable_subscript,
        }
    }

    pub(crate) fn show_toast(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.toast_gen += 1;
        self.toast = Some(message.into());
        self.toast_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(TOAST_MS))
                .await;
            _ = weak.update(cx, |this, cx| {
                this.toast = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn apply_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.editor.clear_shape_cache();
        self.path_field
            .update(cx, |field, cx| field.set_theme(theme, cx));
        self.find_field
            .update(cx, |field, cx| field.set_theme(theme, cx));
        self.palette_field
            .update(cx, |field, cx| field.set_theme(theme, cx));
        self.grid.set_theme(theme, cx);
        self.code_block.set_theme(theme, cx);
        self.sidebar.set_theme(theme, cx);
        self.settings_ui.set_theme(theme, cx);
        cx.notify();
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let appearance = if self.theme.dark {
            Appearance::Light
        } else {
            Appearance::Dark
        };
        self.appearance = appearance;
        self.settings.appearance = appearance;
        self.persist_settings(cx);
        let resolved = match appearance {
            Appearance::Dark => theme::dark(),
            _ => theme::light(),
        };
        self.apply_theme(resolved, cx);
    }

    fn open_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal {
            return;
        }
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Markdown 与文本文件", SUPPORTED_EXTENSIONS)
            .add_filter("所有文件", &["*"])
            .pick_file()
        {
            self.visit(Destination::Open(path), window, cx);
        }
    }

    pub(crate) fn visit(&mut self, next: Destination, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal {
            return;
        }
        self.grid_commit(window, cx);
        if !self.editor.doc.is_dirty() {
            self.finish_visit(next, window, cx);
            return;
        }
        self.modal = true;
        let reply = window.prompt(
            PromptLevel::Warning,
            "保存对文档的修改？",
            Some(&self.name()),
            &["保存", "放弃", "取消"],
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            let answer = reply.await.ok();
            _ = weak.update_in(cx, |this, window, cx| {
                this.modal = false;
                match answer {
                    Some(0) => this.save(false, Some(next), window, cx),
                    Some(1) => this.finish_visit(next, window, cx),
                    _ => {}
                }
            });
        })
        .detach();
    }

    fn finish_visit(&mut self, next: Destination, window: &mut Window, cx: &mut Context<Self>) {
        match next {
            Destination::Open(path) => self.open_at(path, None, window, cx),
            Destination::OpenAt(path, offset) => self.open_at(path, Some(offset), window, cx),
            Destination::New => self.load(None, false, None, "", false, 0, window, cx),
            Destination::Close => {
                self.discard_draft();
                self.closing = true;
                window.remove_window();
            }
        }
    }

    fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.open_at(path, None, window, cx);
    }

    fn open_at(
        &mut self,
        path: PathBuf,
        caret: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = std::path::absolute(&path).unwrap_or(path);
        match read_document(&path) {
            Ok(file) => {
                self.add_recent(&path, cx);
                self.load(
                    Some(path.clone()),
                    file.bom,
                    Some(file.hash),
                    &file.source,
                    false,
                    caret.unwrap_or(0),
                    window,
                    cx,
                );
                if self.sidebar.root.is_none() {
                    if let Some(parent) = path.parent() {
                        self.mount_folder(parent.to_path_buf(), true, cx);
                    }
                } else {
                    self.reveal_in_tree(&path, cx);
                }
            }
            Err(error) => self.note(format!("{error:#}"), cx),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load(
        &mut self,
        path: Option<PathBuf>,
        bom: bool,
        hash: Option<[u8; 32]>,
        source: &str,
        recovered: bool,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !recovered {
            self.discard_draft();
        }
        self.path = path;
        self.bom = bom;
        self.hash = hash;
        self.conflict = false;
        self.notice = None;
        self.pending.clear();
        self.grid = GridState::default();
        self.code_block.reset();
        self.selected_picture = None;
        self.picture_sizes.borrow_mut().clear();
        self.outline_state.prepare_reset();
        self.find = FindState::default();
        self.find_field.update(cx, |field, cx| field.set("", cx));
        let options = self.markdown_options();
        self.editor.load(source, recovered, caret, options);
        self.editor.focus.focus(window);
        self.schedule_parse(cx);
        self.update_title(window);
        cx.notify();
    }

    fn save(&mut self, as_new: bool, next: Option<Destination>, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal {
            return;
        }
        self.grid_commit(window, cx);
        if !as_new && let Some(path) = self.path.clone() {
            if self.save_to(path, window, cx) && let Some(next) = next {
                self.finish_visit(next, window, cx);
            }
            return;
        }
        // 异步打开原生对话框，避免消息循环重入正在处理保存的窗口。
        self.modal = true;
        let dialog = rfd::AsyncFileDialog::new()
            .set_parent(window)
            .add_filter("Markdown", &["md", "markdown"])
            .set_file_name(self.path.as_ref().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or("未命名.md"));
        cx.spawn_in(window, async move |weak, cx| {
            let target = dialog.save_file().await;
            _ = weak.update_in(cx, |this, window, cx| {
                this.modal = false;
                if let Some(target) = target
                    && this.save_to(target.path().to_path_buf(), window, cx)
                    && let Some(next) = next
                {
                    this.finish_visit(next, window, cx);
                }
            });
        }).detach();
    }

    fn save_to(&mut self, mut target: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if target.extension().is_none() {
            target.set_extension("md");
        }
        self.saving = true;
        cx.notify();
        let current = self.editor.doc.snapshot().to_string();
        let result = (|| -> Result<_> {
            let expected = if self.path.as_deref() == Some(&target) {
                self.hash
            } else {
                disk_hash(&target)?
            };
            if disk_hash(&target)? != expected {
                anyhow::bail!("磁盘文件已更改。请重新载入或另存为。");
            }
            let prepared = prepare_pictures(
                &current,
                self.path.as_deref(),
                &target,
                &self.pending,
                &self.settings.images,
            )?;
            let hash = write_document(&target, &prepared, self.bom, expected)?;
            Ok((prepared, hash))
        })();
        // 写盘是同步且极快的，保留约 420ms 的“正在保存”窗口以呈现脉冲节奏。
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(420))
                .await;
            _ = weak.update(cx, |this, cx| {
                this.saving = false;
                cx.notify();
            });
        })
        .detach();
        match result {
            Ok((prepared, hash)) => {
                if prepared != current {
                    // 保存后的路径替换也是一次可撤销的源文修改。
                    let caret = self.editor.selection.head;
                    self.replace(0..self.editor.doc.len(), &prepared, cx);
                    let mut caret = caret.min(prepared.len());
                    while !prepared.is_char_boundary(caret) {
                        caret -= 1;
                    }
                    self.jump(caret, window, cx);
                }
                self.path = Some(target.clone());
                self.hash = Some(hash);
                self.conflict = false;
                self.editor.doc.mark_saved();
                self.discard_draft();
                self.add_recent(&target, cx);
                self.update_title(window);
                self.notice = None;
                if self
                    .sidebar
                    .root
                    .as_ref()
                    .is_some_and(|root| target.starts_with(root))
                {
                    self.refresh_sidebar(cx);
                    self.reveal_in_tree(&target, cx);
                }
                self.show_toast("已保存", cx);
                true
            }
            Err(error) => {
                self.check_disk(cx);
                self.note(format!("{error:#}"), cx);
                false
            }
        }
    }

    fn offer_recovery(
        &mut self,
        draft: Draft,
        initial: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.modal = true;
        let reply = window.prompt(
            PromptLevel::Info,
            "恢复上次未保存的草稿？",
            draft.path.as_deref().and_then(Path::to_str),
            &["恢复", "放弃"],
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            let answer = reply.await.ok();
            _ = weak.update_in(cx, |this, window, cx| {
                this.modal = false;
                if answer == Some(0) {
                    this.load(
                        draft.path,
                        draft.bom,
                        draft.disk_hash,
                        &draft.source,
                        true,
                        draft.caret,
                        window,
                        cx,
                    );
                    this.pending = draft.pictures;
                    this.check_disk(cx);
                } else if answer == Some(1) {
                    this.discard_draft();
                    if let Some(path) = initial {
                        this.open(path, window, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn discard_draft(&mut self) {
        self.draft_timer.take();
        if let Some(store) = &self.store {
            let _ = store.clear_draft();
        }
    }

    pub fn schedule_draft(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else {
            return;
        };
        self.draft_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(650))
                .await;
            // 在 UI 线程串行提交草稿，避免旧定时任务覆盖保存或切换后的状态。
            _ = weak.update(cx, |this, cx| {
                if !this.editor.doc.is_dirty() {
                    _ = store.clear_draft();
                    return;
                }
                let draft = Draft {
                    path: this.path.clone(),
                    bom: this.bom,
                    disk_hash: this.hash,
                    source: this.editor.doc.snapshot().to_string(),
                    pictures: this.pending.clone(),
                    caret: this.editor.selection.head,
                };
                if let Err(error) = store.save_draft(&draft) {
                    this.note(format!("无法保存恢复草稿：{error:#}"), cx);
                }
            });
        }));
    }

    fn check_disk(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let expected = self.hash;
        self.activation_check = Some(cx.spawn(async move |weak, cx| {
            let check = path.clone();
            let hash = cx
                .background_executor()
                .spawn(async move { disk_hash(&check) })
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.path.as_ref() == Some(&path)
                    && this.hash == expected
                    && let Ok(hash) = hash
                {
                    this.conflict = hash != expected;
                    cx.notify();
                }
            });
        }));
    }

    fn add_recent(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.settings.recent.retain(|item| item != path);
        self.settings.recent.insert(0, path.to_owned());
        self.settings.recent.truncate(10);
        self.persist_settings(cx);
    }

    pub(crate) fn persist_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(store) = &self.store
            && let Err(error) = store.save_settings(&self.settings)
        {
            self.note(format!("无法保存设置：{error:#}"), cx);
        }
    }

    fn import_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_leave(window, cx);
        let path = rfd::FileDialog::new()
            .add_filter(
                "图片",
                &["png", "jpg", "jpeg", "webp", "gif", "bmp", "tiff", "ico"],
            )
            .pick_file();
        if let Some(path) = path {
            let result = self.insert_picture(Some(path), None, cx);
            if let Err(error) = result {
                self.note(format!("{error:#}"), cx);
            }
            self.editor.focus.focus(window);
        }
    }

    pub fn paste_image(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if let Err(error) = self.insert_picture(None, Some(bytes), cx) {
            self.note(format!("{error:#}"), cx);
        }
    }

    fn insert_picture(
        &mut self,
        path: Option<PathBuf>,
        bytes: Option<Vec<u8>>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let source = self.editor.doc.snapshot().to_string();
        let (directory, warning) = self.settings.images.directory_for(&source, path.is_none());
        let target = match directory {
            None => original_reference(path.as_deref().context("缺少原图路径")?)?,
            Some(directory) => {
                let (image, extension) = if let Some(path) = &path {
                    (
                        fs::read(path).with_context(|| format!("无法读取 {}", path.display()))?,
                        path.extension()
                            .and_then(|v| v.to_str())
                            .context("图片没有文件扩展名")?,
                    )
                } else {
                    let decoded = image::load_from_memory(&bytes.context("剪贴板没有图片")?)?;
                    let mut encoded = std::io::Cursor::new(Vec::new());
                    decoded.write_to(&mut encoded, image::ImageFormat::Png)?;
                    (encoded.into_inner(), "png")
                };
                let picture = stage(
                    self.store.as_ref().context("本地图片暂存目录不可用")?,
                    &image,
                    extension,
                    directory,
                )?;
                let target = picture.target();
                if !self.pending.iter().any(|item| item.target() == target) {
                    self.pending.push(picture);
                }
                target
            }
        };
        self.insert(&format!("![图片](<{target}>)"), cx);
        if let Some(warning) = warning {
            self.note(warning, cx);
        }
        Ok(())
    }

    pub fn picture(&self, target: &str) -> Option<PathBuf> {
        if target.starts_with('/') && !target.starts_with("//")
            && let Some(document) = self.path.as_deref()
            && let Some(body) = self.editor.analysis().and_then(|md| md.front_matter_body())
            && let Some(path) = typora_root_picture(document, &self.editor.doc.slice(body), target)
        {
            return Some(path);
        }
        picture_path(self.path.as_deref(), &self.pending, target)
    }

    /// 图片原始尺寸，带会话内缓存；读不到时缓存 `None`，避免反复打开坏文件。
    pub fn picture_size(&self, path: &Path) -> Option<(u32, u32)> {
        let cached = self.picture_sizes.borrow().get(path).copied();
        if let Some(size) = cached {
            return size;
        }
        let size = image_size(path);
        self.picture_sizes
            .borrow_mut()
            .insert(path.to_path_buf(), size);
        size
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_settings {
            return;
        }
        self.grid_commit(window, cx);
        let directory = self.settings.images.directory.clone();
        self.path_field
            .update(cx, |field, cx| field.set(&directory, cx));
        self.settings_gen += 1;
        self.show_settings = true;
        cx.notify();
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.show_settings {
            return;
        }
        let directory = self.path_field.read(cx).text().trim().to_owned();
        if self.settings.images.mode == ImageMode::Custom && directory.is_empty() {
            self.note("请输入自定义图片目录", cx);
            return;
        }
        self.settings.images.directory = directory;
        self.settings_ui.dropdown_open = None;
        self.settings_ui.glob_modal = None;
        self.persist_settings(cx);
        self.show_settings = false;
        self.editor.focus.focus(window);
        cx.notify();
    }

    fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_settings {
            self.close_settings(window, cx);
        } else {
            self.open_settings(window, cx);
        }
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sidebar.context_menu.is_some() {
            self.close_context_menu(cx);
        } else if self.sidebar.footer_menu_open {
            self.set_footer_menu_open(false, cx);
        } else if self.settings_ui.glob_modal.is_some() {
            self.close_glob_modal(cx);
        } else if self.settings_ui.dropdown_open.is_some() {
            self.settings_ui.dropdown_open = None;
            cx.notify();
        } else if self.sidebar.inline_edit.is_some() {
            self.cancel_inline_edit(cx);
            self.editor.focus.focus(window);
        } else if self.palette_open {
            self.close_palette(window, cx);
        } else if self.find_open {
            self.close_find(window, cx);
        } else if self.sidebar.search_open {
            self.close_sidebar_search(window, cx);
        } else if self.show_settings {
            self.close_settings(window, cx);
        } else if self.grid.is_active() {
            self.grid_escape(window, cx);
        } else if self.code_block.is_editing() {
            self.cancel_lang_edit(window, cx);
        } else {
            self.clear_composition(cx);
        }
    }

    // ---------- 查找 ----------

    fn on_find_input(&mut self, cx: &mut Context<Self>) {
        if !self.find_open {
            return;
        }
        self.refresh_find(cx);
    }

    /// 仅在查询串或文档修订号变化时重新扫描，避免每帧全文档查找。
    pub fn refresh_find(&mut self, cx: &mut Context<Self>) {
        let query = self.find_field.read(cx).text();
        let revision = self.editor.doc.revision();
        if query == self.find.query && revision == self.find.revision {
            return;
        }
        self.find.query = query;
        self.find.revision = revision;
        let mut hits = search::find_matches(
            &self.editor.doc.snapshot().to_string(),
            &self.find.query,
            FIND_LIMIT,
        );
        if !self.editor.source
            && let Some(syntax) = self.editor.analysis()
        {
            hits.retain(|hit| {
                !syntax.code_blocks.iter().any(|block| {
                    block.fenced
                        && (!block.content.is_empty() && block.open_line.contains(&hit.start)
                            || block
                                .close_line
                                .as_ref()
                                .is_some_and(|c| !block.content.is_empty() && c.contains(&hit.start)))
                })
            });
        }
        self.find.hits = hits;
        self.find.current = 0;
        self.editor.hits = self.find.hits.clone();
        self.editor.hit = (!self.find.hits.is_empty()).then_some(0);
        if let Some(hit) = self.find.hits.first() {
            self.editor.reveal(hit.start);
        }
        cx.notify();
    }

    fn find_step(&mut self, forward: bool, _window: &mut Window, cx: &mut Context<Self>) {
        let count = self.find.hits.len();
        if count == 0 {
            return;
        }
        let current = self.find.current.min(count - 1);
        self.find.current = if forward {
            (current + 1) % count
        } else {
            (current + count - 1) % count
        };
        self.editor.hit = Some(self.find.current);
        let hit = self.find.hits[self.find.current].clone();
        self.editor.reveal(hit.start);
        cx.notify();
    }

    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_settings {
            return;
        }
        if !self.find_open {
            self.find_gen += 1;
        }
        self.find_open = true;
        let field = self.find_field.clone();
        field.update(cx, |field, cx| field.select_all(cx));
        field.read(cx).focus().focus(window);
        self.refresh_find(cx);
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find_open {
            return;
        }
        self.find_open = false;
        self.find = FindState::default();
        self.editor.hits.clear();
        self.editor.hit = None;
        self.find_field.update(cx, |field, cx| field.set("", cx));
        self.editor.focus.focus(window);
        cx.notify();
    }

    // ---------- 命令面板 ----------

    fn palette_items(&self, cx: &App) -> Vec<(Command, &'static str, &'static str)> {
        let query = self.palette_field.read(cx).text().to_lowercase();
        COMMANDS
            .iter()
            .copied()
            .filter(|(_, name, _)| query.is_empty() || name.to_lowercase().contains(&query))
            .collect()
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette_open {
            return;
        }
        self.palette_gen += 1;
        self.palette_open = true;
        self.palette_cursor = 0;
        let field = self.palette_field.clone();
        field.update(cx, |field, cx| field.set("", cx));
        field.read(cx).focus().focus(window);
        cx.notify();
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.palette_open {
            return;
        }
        self.palette_open = false;
        self.palette_field.update(cx, |field, cx| field.set("", cx));
        self.editor.focus.focus(window);
        cx.notify();
    }

    fn palette_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.palette_items(cx).len();
        if count == 0 {
            return;
        }
        let cursor = self.palette_cursor.min(count - 1) as isize + delta;
        self.palette_cursor = cursor.clamp(0, count as isize - 1) as usize;
        cx.notify();
    }

    fn run_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.palette_items(cx);
        let Some((command, _, _)) = items.get(self.palette_cursor).copied() else {
            return;
        };
        self.close_palette(window, cx);
        match command {
            Command::New => self.visit(Destination::New, window, cx),
            Command::Open => self.open_dialog(window, cx),
            Command::OpenFolder => self.choose_folder_dialog(cx),
            Command::Save => {
                self.save(false, None, window, cx);
            }
            Command::SaveAs => {
                self.save(true, None, window, cx);
            }
            Command::Find => self.open_find(window, cx),
            Command::SearchFiles => self.open_sidebar_search(window, cx),
            Command::Source => self.toggle_source(window, cx),
            Command::Sidebar => {
                self.sidebar_gen += 1;
                self.show_sidebar = !self.show_sidebar;
                cx.notify();
            }
            Command::ToggleView => self.toggle_sidebar_view_mode(cx),
            Command::Theme => self.toggle_theme(cx),
            Command::Settings => self.open_settings(window, cx),
            Command::Picture => self.import_picture(window, cx),
            Command::Format(cmd)=>self.apply_format(cmd,cx),
            Command::CopyPlain=>self.copy_plain(cx),
            Command::FrontMatter => self.insert_front_matter(window, cx),
            Command::CodeBlock => self.insert_code_block(window, cx),
            Command::TableSource => self.grid_toggle_source(window, cx),
        }
    }

    // ---------- 视图 ----------

    #[allow(clippy::too_many_arguments)]
    fn chrome_button(
        &self,
        id: &'static str,
        icon: &'static str,
        size: f32,
        active: bool,
        tip: &'static str,
        cx: &mut Context<Self>,
        callback: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> impl IntoElement {
        let theme = self.theme;
        let color = if active { theme.accent } else { theme.text_2 };
        let key: SharedString = format!("chrome:{id}").into();
        let hovered = self.is_hovered(&key);
        let element = div()
            .id(id)
            .w(px(28.))
            .h(px(28.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .text_color(color)
            .when(active, |el| el.bg(theme.accent_soft))
            .tooltip(move |_, cx| cx.new(|_| Tip::new(tip, theme)).into())
            .on_hover(cx.listener(hover_setter(key.clone())))
            .on_click(cx.listener(move |this, _, window, cx| callback(this, window, cx)))
            .child(icons::inherit(icon, size));
        if active {
            element.into_any_element()
        } else {
            hover_fade(
                element,
                key,
                hovered,
                theme,
                theme.text_2,
                theme.text,
                Some(theme.hover),
            )
            .into_any_element()
        }
    }

    fn window_button(
        &self,
        id: &'static str,
        icon: &'static str,
        area: WindowControlArea,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.theme;
        let danger = matches!(area, WindowControlArea::Close);
        let key: SharedString = format!("window:{id}").into();
        let hovered = self.is_hovered(&key);
        let (to_text, to_bg) = if danger {
            (rgb(0xffffff), theme.danger)
        } else {
            (theme.text, theme.hover)
        };
        let element = div()
            .id(id)
            .w(px(44.))
            .h(px(metrics::TITLEBAR_H))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .window_control_area(area)
            .text_color(theme.text_2)
            .on_hover(cx.listener(hover_setter(key.clone())))
            .child(icons::inherit(icon, 10.));
        hover_fade(
            element,
            key,
            hovered,
            theme,
            theme.text_2,
            to_text,
            Some(to_bg),
        )
    }

    fn titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let dirty = self.editor.doc.is_dirty();
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(2.))
            .pl(px(8.))
            .h(px(metrics::TITLEBAR_H))
            .bg(theme.panel_bg)
            .border_b_1()
            .border_color(theme.border)
            .text_size(px(12.5))
            .when(self.show_settings, |el| {
                el.child(self.chrome_button(
                    "back",
                    icons::BACK,
                    14.,
                    false,
                    "返回  Esc",
                    cx,
                    |this, window, cx| this.close_settings(window, cx),
                ))
                .child(
                    div()
                        .ml(px(6.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child("设置"),
                )
            })
            .when(!self.show_settings, |el| {
                el.child(self.chrome_button(
                    "sidebar",
                    icons::SIDEBAR,
                    14.,
                    self.show_sidebar,
                    "侧边栏  Ctrl+Shift+L",
                    cx,
                    |this, _, cx| {
                        this.sidebar_gen += 1;
                        this.show_sidebar = !this.show_sidebar;
                        if !this.show_sidebar {
                            this.outline_state.clear_hover();
                            this.sidebar.clear_hover();
                            this.close_context_menu(cx);
                            this.set_footer_menu_open(false, cx);
                        }
                        cx.notify();
                    },
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .ml(px(6.))
                        .max_w(px(340.))
                        .text_color(theme.text_2)
                        .child(div().truncate().child(self.name()))
                        .when(dirty, |el| {
                            el.child(
                                div()
                                    .w(px(5.))
                                    .h(px(5.))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(theme.accent),
                            )
                        }),
                )
            })
            .child(
                div()
                    .id("titlebar-drag")
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(self.chrome_button(
                "theme",
                if theme.dark { icons::MOON } else { icons::SUN },
                14.,
                false,
                "切换外观",
                cx,
                |this, _, cx| this.toggle_theme(cx),
            ))
            .child(self.chrome_button(
                "settings",
                icons::SETTINGS,
                14.,
                self.show_settings,
                "设置",
                cx,
                |this, window, cx| this.toggle_settings(window, cx),
            ))
            .child(
                div()
                    .w(px(1.))
                    .h(px(18.))
                    .flex_shrink_0()
                    .mx(px(6.))
                    .bg(theme.border),
            )
            .child(self.window_button("win-min", icons::MINIMIZE, WindowControlArea::Min, cx))
            .child(self.window_button("win-max", icons::MAXIMIZE, WindowControlArea::Max, cx))
            .child(self.window_button("win-close", icons::CLOSE, WindowControlArea::Close, cx))
    }

    pub(crate) fn tab_button(
        &self,
        id: &'static str,
        icon: &'static str,
        label: &'static str,
        active: bool,
        cx: &mut Context<Self>,
        callback: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> impl IntoElement {
        let theme = self.theme;
        let color = if active { theme.text } else { theme.text_3 };
        let key: SharedString = format!("tab:{id}").into();
        let hovered = self.is_hovered(&key);
        let element = div()
            .id(id)
            .flex_1()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .rounded(px(6.))
            .cursor_pointer()
            .text_size(px(12.5))
            .text_color(color)
            .when(active, |el| el.font_weight(FontWeight::SEMIBOLD))
            .on_hover(cx.listener(hover_setter(key.clone())))
            .on_click(cx.listener(move |this, _, window, cx| callback(this, window, cx)))
            .child(icons::inherit(icon, 12.))
            .child(label);
        if active {
            element.into_any_element()
        } else {
            hover_fade(
                element,
                key,
                hovered,
                theme,
                theme.text_3,
                theme.text_2,
                None,
            )
            .into_any_element()
        }
    }

    fn find_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let count = if self.find.query.trim().is_empty() {
            String::new()
        } else if self.find.hits.is_empty() {
            "无匹配".to_string()
        } else {
            format!("{} / {}", self.find.current + 1, self.find.hits.len())
        };
        let bar = div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .flex()
            .items_center()
            .gap(px(4.))
            .h(px(metrics::FIND_H))
            .px(px(14.))
            .pr(px(8.))
            .bg(theme.window_bg)
            .border_b_1()
            .border_color(theme.border)
            .shadow(vec![BoxShadow {
                color: if theme.dark {
                    rgba(0x00000059)
                } else {
                    rgba(0x1214181a)
                }
                .into(),
                offset: point(px(0.), px(3.)),
                blur_radius: px(10.),
                spread_radius: px(-4.),
            }])
            .child(icons::icon(icons::SEARCH, 14., theme.text_3))
            .child(div().flex_1().min_w(px(0.)).child(self.find_field.clone()))
            .child(
                div()
                    .min_w(px(52.))
                    .text_size(px(11.5))
                    .text_color(theme.text_3)
                    .child(count),
            )
            .child(
                self.find_button("find-prev", icons::ARROW_UP, cx, |this, window, cx| {
                    this.find_step(false, window, cx)
                }),
            )
            .child(
                self.find_button("find-next", icons::ARROW_DOWN, cx, |this, window, cx| {
                    this.find_step(true, window, cx)
                }),
            )
            .child(
                self.find_button("find-close", icons::CLOSE, cx, |this, window, cx| {
                    this.close_find(window, cx)
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "enter" => {
                        this.find_step(!event.keystroke.modifiers.shift, window, cx);
                        cx.stop_propagation();
                    }
                    "escape" => {
                        this.close_find(window, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }));
        let generation = self.find_gen;
        bar.with_animation(
            ("find-bar", generation),
            anim::eased(anim::OVERLAY),
            move |el, delta| el.top(px(-metrics::FIND_H * (1. - delta))).opacity(delta),
        )
    }

    fn find_button(
        &self,
        id: &'static str,
        icon: &'static str,
        cx: &mut Context<Self>,
        callback: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> impl IntoElement {
        let theme = self.theme;
        let key: SharedString = format!("find:{id}").into();
        let hovered = self.is_hovered(&key);
        let element = div()
            .id(id)
            .w(px(24.))
            .h(px(24.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .cursor_pointer()
            .text_color(theme.text_2)
            .on_hover(cx.listener(hover_setter(key.clone())))
            .on_click(cx.listener(move |this, _, window, cx| callback(this, window, cx)))
            .child(icons::inherit(icon, 12.));
        hover_fade(
            element,
            key,
            hovered,
            theme,
            theme.text_2,
            theme.text,
            Some(theme.hover),
        )
    }

    fn statusbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let dirty = self.editor.doc.is_dirty();
        let save = if self.saving {
            "正在保存…"
        } else if dirty {
            "未保存"
        } else {
            "已保存"
        };
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(12.))
            .h(px(metrics::STATUSBAR_H))
            .px(px(14.))
            .bg(theme.panel_bg)
            .border_t_1()
            .border_color(theme.border)
            .text_size(px(11.5))
            .text_color(theme.text_3)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_color(if self.saving {
                        theme.accent
                    } else {
                        theme.text_3
                    })
                    .child(if self.saving {
                        div()
                            .w(px(5.))
                            .h(px(5.))
                            .rounded_full()
                            .bg(theme.accent)
                            .with_animation("save-pulse", anim::pulse(), |el, delta| {
                                el.opacity(delta)
                            })
                            .into_any_element()
                    } else {
                        div()
                            .w(px(5.))
                            .h(px(5.))
                            .rounded_full()
                            .bg(theme.text_3)
                            .into_any_element()
                    })
                    .child(save),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_color(theme.text_2)
                    .child(self.notice.clone().unwrap_or_default()),
            )
            .child(format!("{} 字", self.editor.words))
            .child(div().text_color(theme.border_strong).child("·"))
            .child(format!("{} 行", self.editor.doc.line_count()))
            .child({
                let key: SharedString = "mode-pill".into();
                let hovered = self.is_hovered(&key);
                let element = div()
                    .id("mode-pill")
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(21.))
                    .px(px(8.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .text_color(theme.text_2)
                    .on_hover(cx.listener(hover_setter(key.clone())))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_source(window, cx)))
                    .child(icons::icon(
                        if self.editor.source {
                            icons::MODE
                        } else {
                            icons::OUTLINE
                        },
                        10.,
                        theme.text_2,
                    ))
                    .child(if self.editor.source {
                        "源码模式"
                    } else {
                        "实时模式"
                    });
                hover_fade(
                    element,
                    key,
                    hovered,
                    theme,
                    theme.text_2,
                    theme.text,
                    Some(theme.hover),
                )
            })
    }

    fn palette(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let items = self.palette_items(cx);
        let cursor = self.palette_cursor.min(items.len().saturating_sub(1));
        let mut list = div().id("palette-list").p(px(6.)).flex().flex_col();
        for (index, (command, name, shortcut)) in items.iter().enumerate() {
            let selected = index == cursor;
            let key: SharedString = format!("palette:{index}").into();
            let hovered = self.is_hovered(&key);
            let element = div()
                .id(("palette", index))
                .flex()
                .items_center()
                .gap(px(10.))
                .h(px(34.))
                .px(px(10.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(13.))
                .text_color(if selected { theme.text } else { theme.text_2 })
                .when(selected, |el| el.bg(theme.selected))
                .on_hover(cx.listener(hover_setter(key.clone())))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.palette_cursor = index;
                    this.run_palette(window, cx);
                }))
                .child(icons::icon(
                    command_icon(*command),
                    14.,
                    if selected { theme.text_2 } else { theme.text_3 },
                ))
                .child(div().flex_1().min_w(px(0.)).truncate().child(*name))
                .when(!shortcut.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(11.))
                            .font_family(theme.mono())
                            .text_color(theme.text_3)
                            .child(*shortcut),
                    )
                });
            list = list.child(if selected {
                element.into_any_element()
            } else {
                hover_fade(
                    element,
                    key,
                    hovered,
                    theme,
                    theme.text_2,
                    theme.text,
                    Some(theme.selected),
                )
                .into_any_element()
            });
        }
        let panel = div()
            .w(px(560.))
            .bg(theme.window_bg)
            .border_1()
            .border_color(theme.border)
            .rounded(px(10.))
            .overflow_hidden()
            .shadow(vec![
                BoxShadow {
                    color: theme.shadow.into(),
                    offset: point(px(0.), px(18.)),
                    blur_radius: px(44.),
                    spread_radius: px(-12.),
                },
                BoxShadow {
                    color: rgba(0x0000001a).into(),
                    offset: point(px(0.), px(1.)),
                    blur_radius: px(3.),
                    spread_radius: px(0.),
                },
            ])
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .occlude()
            .child(
                div()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(self.palette_field.clone()),
            )
            .child(list);
        div()
            .id("palette-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(96.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.close_palette(window, cx)),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "down" => {
                        this.palette_move(1, cx);
                        cx.stop_propagation();
                    }
                    "up" => {
                        this.palette_move(-1, cx);
                        cx.stop_propagation();
                    }
                    "enter" => {
                        this.run_palette(window, cx);
                        cx.stop_propagation();
                    }
                    "escape" => {
                        this.close_palette(window, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .child({
                let generation = self.palette_gen;
                panel.with_animation(
                    ("palette-panel", generation),
                    anim::eased(anim::OVERLAY),
                    move |el, delta| el.mt(px(8. * (1. - delta))).opacity(delta),
                )
            })
    }

    fn toast_view(&self) -> impl IntoElement {
        let theme = self.theme;
        let generation = self.toast_gen;
        div()
            .absolute()
            .bottom(px(52.))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .px(px(13.))
                    .py(px(7.))
                    .rounded(px(6.))
                    .bg(theme.tip_bg)
                    .text_color(theme.tip_fg)
                    .text_size(px(12.))
                    .shadow(vec![BoxShadow {
                        color: theme.shadow.into(),
                        offset: point(px(0.), px(8.)),
                        blur_radius: px(20.),
                        spread_radius: px(-6.),
                    }])
                    .child(self.toast.clone().unwrap_or_default()),
            )
            .with_animation(
                ("toast", generation),
                anim::eased(anim::OVERLAY),
                move |el, delta| el.bottom(px(44. + 8. * delta)).opacity(delta),
            )
    }
}

fn command_icon(command: Command) -> &'static str {
    match command {
        Command::New => icons::FILE,
        Command::Open | Command::OpenFolder => icons::FOLDER,
        Command::Save | Command::SaveAs => icons::FILE,
        Command::Find | Command::SearchFiles => icons::SEARCH,
        Command::Source => icons::MODE,
        Command::Sidebar => icons::OUTLINE,
        Command::ToggleView => icons::FILE_LIST,
        Command::Theme => icons::SUN,
        Command::Settings => icons::SETTINGS,
        Command::Picture => icons::FILE,
        Command::Format(_)|Command::CopyPlain|Command::CodeBlock|Command::FrontMatter => icons::FILE,
        Command::TableSource => icons::OUTLINE,
    }
}

pub(crate) struct Tip {
    text: SharedString,
    theme: Theme,
}

impl Tip {
    pub(crate) fn new(text: impl Into<SharedString>, theme: Theme) -> Self {
        Self {
            text: text.into(),
            theme,
        }
    }
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.))
            .py(px(6.))
            .rounded(px(5.))
            .bg(self.theme.tip_bg)
            .text_color(self.theme.tip_fg)
            .text_size(px(11.5))
            .child(self.text.clone())
    }
}

/// 悬停状态写入器：只在值变化时通知，避免每次移动鼠标都重绘。
pub fn hover_handler(
    entity: Entity<Workspace>,
    state: Rc<RefCell<Option<SharedString>>>,
    key: SharedString,
) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
    move |hovered: &bool, _: &mut Window, cx: &mut App| {
        let changed = {
            let mut current = state.borrow_mut();
            if *hovered {
                if current.as_ref() == Some(&key) {
                    false
                } else {
                    *current = Some(key.clone());
                    true
                }
            } else if current.as_ref() == Some(&key) {
                *current = None;
                true
            } else {
                false
            }
        };
        if changed {
            entity.update(cx, |_, cx| cx.notify());
        }
    }
}

pub(crate) fn hover_setter(
    key: SharedString,
) -> impl Fn(&mut Workspace, &bool, &mut Window, &mut Context<Workspace>) + 'static {
    move |this, hovered: &bool, _, cx| this.set_hover_key(key.clone(), *hovered, cx)
}

/// 悬停过渡：背景叠色与文字色在 160ms 内插值，元素 id 随悬停态变化以重启动画。
pub(crate) fn hover_fade(
    element: Stateful<Div>,
    key: SharedString,
    hovered: bool,
    _theme: Theme,
    text_from: Rgba,
    text_to: Rgba,
    background: Option<Rgba>,
) -> impl IntoElement {
    let id: SharedString = format!("hover:{key}:{}", usize::from(hovered)).into();
    element.with_animation(id, anim::eased(anim::HOVER), move |el, delta| {
        let t = if hovered { delta } else { 1. - delta };
        let mut el = el.text_color(theme::mix(text_from, text_to, t));
        if let Some(color) = background {
            el = el.bg(theme::fade(color, t));
        }
        el
    })
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.settings_ui.advance_switches(Instant::now()) {
            window.request_animation_frame();
        }
        let theme = self.theme;
        let sidebar = if self.show_sidebar && !self.show_settings {
            self.sidebar.width
        } else {
            0.
        };
        let width = (window.viewport_size().width - px(sidebar) - px(metrics::DOC_PAD_X * 2.))
            .max(px(200.))
            .min(px(metrics::doc_max_width(f32::from(window.viewport_size().width)) - metrics::DOC_PAD_X * 2.));
        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family(theme.font())
            .bg(theme.window_bg)
            .text_color(theme.text)
            .on_action(
                cx.listener(|this, _: &ToggleSource, window, cx| this.toggle_source(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                if !this.show_settings {
                    this.sidebar_gen += 1;
                    this.show_sidebar = !this.show_sidebar;
                    if !this.show_sidebar {
                        this.outline_state.clear_hover();
                        this.sidebar.clear_hover();
                        this.close_context_menu(cx);
                        this.set_footer_menu_open(false, cx);
                    }
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &Find, window, cx| this.open_find(window, cx)))
            .on_action(
                cx.listener(|this, _: &SearchFiles, window, cx| {
                    this.open_sidebar_search(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &OpenFolder, _, cx| this.choose_folder_dialog(cx)),
            )
            .on_action(cx.listener(|this, _: &Palette, window, cx| {
                if this.palette_open {
                    this.close_palette(window, cx);
                } else {
                    this.open_palette(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            .on_action(
                cx.listener(|this, _: &InsertPicture, window, cx| this.import_picture(window, cx)),
            )
            .on_action(cx.listener(|this, _: &Save, window, cx| {
                this.save(false, None, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SaveAs, window, cx| {
                this.save(true, None, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Open, window, cx| this.open_dialog(window, cx)))
            .on_action(
                cx.listener(|this, _: &New, window, cx| this.visit(Destination::New, window, cx)),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.handle_sidebar_resize_move(event, cx) {
                    return;
                }
                this.handle_grid_mouse_move(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.handle_sidebar_resize_up(cx);
                    this.handle_grid_mouse_up(window, cx);
                }),
            )
            .child(self.titlebar(cx))
            .child(if self.show_settings {
                self.settings_page(cx).into_any_element()
            } else {
                let editor = div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .relative()
                    .child(self.editor_view(width, theme, cx))
                    .when(self.find_open, |el| el.child(self.find_bar(cx)));
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    // 侧栏常驻渲染，折叠时由宽度动画收起到 0。
                    .child(self.render_sidebar(window, cx))
                    .child(editor)
                    .into_any_element()
            })
            .when(!self.show_settings, |el| el.child(self.statusbar(cx)))
            .when(!self.show_settings, |el| {
                el.children(self.render_sidebar_overlays(window, cx))
            })
            .when(self.show_settings, |el| el.children(self.render_glob_modal(cx)))
            .when(self.palette_open, |el| el.child(self.palette(cx)))
            .when(self.toast.is_some(), |el| el.child(self.toast_view()))
    }
}
