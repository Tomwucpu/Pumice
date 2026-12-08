use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use anyhow::{Context as _, Result};
use gpui::{prelude::*, *};
use pumice_storage::*;

use crate::{
    anim,
    editor::{
        Dismiss, Editor, Find, InsertPicture, New, Open, Palette, Save, SaveAs, ToggleSidebar,
        ToggleSource,
    },
    field::Field,
    grid::GridState,
    icons, outline, search,
    theme::{self, Theme, metrics},
};

/// 查找命中上限，避免超长文档在极端查询下占用过多内存。
const FIND_LIMIT: usize = 2000;
const TOAST_MS: u64 = 2200;
/// 光标闪烁周期（半周期），与常见编辑器保持接近。
const CARET_BLINK_MS: u64 = 530;

#[derive(Clone)]
enum Destination {
    New,
    Open(PathBuf),
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    New,
    Open,
    Save,
    SaveAs,
    Find,
    Source,
    Sidebar,
    Theme,
    Settings,
    Picture,
}

const COMMANDS: &[(Command, &str, &str)] = &[
    (Command::New, "新建文档", "Ctrl+N"),
    (Command::Open, "打开文件…", "Ctrl+O"),
    (Command::Save, "保存", "Ctrl+S"),
    (Command::SaveAs, "另存为…", "Ctrl+Shift+S"),
    (Command::Find, "在文档中查找…", "Ctrl+F"),
    (Command::Source, "切换源码模式", "Ctrl+/"),
    (Command::Sidebar, "切换侧边栏", "Ctrl+\\"),
    (Command::Theme, "切换外观", ""),
    (Command::Settings, "图片设置…", ""),
    (Command::Picture, "插入图片…", "Ctrl+Shift+I"),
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
    settings: Settings,
    path: Option<PathBuf>,
    bom: bool,
    hash: Option<[u8; 32]>,
    pending: Vec<PendingPicture>,
    root: Option<PathBuf>,
    folders: BTreeMap<PathBuf, Option<Vec<Entry>>>,
    pub grid: GridState,
    show_outline: bool,
    show_sidebar: bool,
    pub(crate) show_settings: bool,
    path_field: Entity<Field>,
    notice: Option<String>,
    draft_timer: Option<Task<()>>,
    activation_check: Option<Task<()>>,
    modal: bool,
    closing: bool,
    conflict: bool,

    appearance: Appearance,
    saving: bool,
    toast: Option<String>,
    toast_timer: Option<Task<()>>,
    pub(crate) folded: BTreeSet<usize>,
    /// 点击选中的大纲条目；为 `None` 时回落到跟随视口顶部的联动高亮。
    pub(crate) outline_selected: Option<usize>,
    /// 本次文档加载后是否还需要执行一次默认全折叠（等解析产出大纲后再执行）。
    pub(crate) fold_pending: bool,
    /// 默认全折叠后的首帧跳过折叠高度动画，避免打开文档时子标题闪现。
    pub(crate) fold_instant: Cell<bool>,
    /// 光标闪烁定时任务，失焦时丢弃以取消。
    blink: Option<Task<()>>,
    find: FindState,
    find_field: Entity<Field>,
    find_open: bool,
    palette_field: Entity<Field>,
    pub(crate) palette_open: bool,
    palette_cursor: usize,
    /// 输入框通知订阅，必须随 Workspace 存活。
    _subscriptions: Vec<Subscription>,
    /// 当前悬停元素的键。放在 Rc 里，渲染闭包无需 &mut 上下文即可写入。
    hover: Rc<RefCell<Option<SharedString>>>,
    /// 分段控件上一格下标，供滑块位移动画使用。
    tab_from: usize,
    /// 侧栏展开/收起次数；为 0 时首帧直接落位，不做入场滑动。
    sidebar_gen: usize,
    /// 浮层打开次数，作为动画 id 让每次打开都重播入场动画。
    find_gen: usize,
    palette_gen: usize,
    settings_gen: usize,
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
        let mut work = Self {
            editor,
            theme,
            store,
            settings,
            path: None,
            bom: false,
            hash: None,
            pending: Vec::new(),
            root: None,
            folders: BTreeMap::new(),
            grid: GridState::default(),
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
            folded: BTreeSet::new(),
            outline_selected: None,
            fold_pending: true,
            fold_instant: Cell::new(true),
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

    fn update_title(&mut self, window: &mut Window) {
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

    fn set_hover(&mut self, next: Option<SharedString>, cx: &mut Context<Self>) {
        let changed = {
            let mut current = self.hover.borrow_mut();
            if *current == next {
                false
            } else {
                *current = next;
                true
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

    fn note(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        let message = message.into();
        self.notice = Some(message.clone());
        self.show_toast(message, cx);
    }

    fn show_toast(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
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
        self.path_field
            .update(cx, |field, cx| field.set_theme(theme, cx));
        self.find_field
            .update(cx, |field, cx| field.set_theme(theme, cx));
        self.palette_field
            .update(cx, |field, cx| field.set_theme(theme, cx));
        self.grid.set_theme(theme, cx);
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
            .add_filter("Markdown", &["md", "markdown"])
            .pick_file()
        {
            self.visit(Destination::Open(path), window, cx);
        }
    }

    fn visit(&mut self, next: Destination, window: &mut Window, cx: &mut Context<Self>) {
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
                    Some(0) if this.save(false, window, cx) => this.finish_visit(next, window, cx),
                    Some(1) => this.finish_visit(next, window, cx),
                    _ => {}
                }
            });
        })
        .detach();
    }

    fn finish_visit(&mut self, next: Destination, window: &mut Window, cx: &mut Context<Self>) {
        match next {
            Destination::Open(path) => self.open(path, window, cx),
            Destination::New => self.load(None, false, None, "", false, 0, window, cx),
            Destination::Close => {
                self.discard_draft();
                self.closing = true;
                window.remove_window();
            }
        }
    }

    fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let path = std::path::absolute(&path).unwrap_or(path);
        match read_document(&path) {
            Ok(file) => {
                self.add_recent(&path, cx);
                self.load(
                    Some(path),
                    file.bom,
                    Some(file.hash),
                    &file.source,
                    false,
                    0,
                    window,
                    cx,
                );
            }
            Err(error) => self.note(format!("{error:#}"), cx),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn load(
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
        self.folded.clear();
        // 大纲随解析异步产出，全折叠要等结果回来再执行。
        self.fold_pending = true;
        self.fold_instant.set(true);
        self.find = FindState::default();
        self.outline_selected = None;
        self.find_field.update(cx, |field, cx| field.set("", cx));
        self.editor.load(source, recovered, caret);
        self.editor.focus.focus(window);
        self.schedule_parse(cx);
        self.update_title(window);
        cx.notify();
    }

    fn save(&mut self, as_new: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.modal {
            return false;
        }
        self.grid_commit(window, cx);
        let target = if !as_new && self.path.is_some() {
            self.path.clone()
        } else {
            rfd::FileDialog::new()
                .add_filter("Markdown", &["md", "markdown"])
                .set_file_name(
                    self.path
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        .unwrap_or("未命名.md"),
                )
                .save_file()
        };
        let Some(mut target) = target else {
            return false;
        };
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

    fn persist_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(store) = &self.store
            && let Err(error) = store.save_settings(&self.settings)
        {
            self.note(format!("无法保存设置：{error:#}"), cx);
        }
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = rfd::FileDialog::new().pick_folder() {
            self.folders.clear();
            self.root = Some(path.clone());
            self.folder(path, cx);
        }
    }

    fn folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.folders.remove(&path).is_some() {
            cx.notify();
            return;
        }
        self.folders.insert(path.clone(), None);
        let root = self.root.clone();
        cx.spawn(async move |weak, cx| {
            let directory = path.clone();
            let entries = cx
                .background_executor()
                .spawn(async move { list_directory(&directory) })
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.root == root && matches!(this.folders.get(&path), Some(None)) {
                    match entries {
                        Ok(entries) => {
                            this.folders.insert(path, Some(entries));
                        }
                        Err(error) => {
                            this.folders.remove(&path);
                            this.note(format!("无法打开目录：{error:#}"), cx);
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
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
        picture_path(self.path.as_deref(), &self.pending, target)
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
        if self.palette_open {
            self.close_palette(window, cx);
        } else if self.find_open {
            self.close_find(window, cx);
        } else if self.show_settings {
            self.close_settings(window, cx);
        } else if self.grid.is_active() {
            self.grid_escape(window, cx);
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
        self.find.hits = search::find_matches(
            &self.editor.doc.snapshot().to_string(),
            &self.find.query,
            FIND_LIMIT,
        );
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
            Command::Save => {
                self.save(false, window, cx);
            }
            Command::SaveAs => {
                self.save(true, window, cx);
            }
            Command::Find => self.open_find(window, cx),
            Command::Source => self.toggle_source(window, cx),
            Command::Sidebar => {
                self.sidebar_gen += 1;
                self.show_sidebar = !self.show_sidebar;
                cx.notify();
            }
            Command::Theme => self.toggle_theme(cx),
            Command::Settings => self.open_settings(window, cx),
            Command::Picture => self.import_picture(window, cx),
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
                        .child("图片设置"),
                )
            })
            .when(!self.show_settings, |el| {
                el.child(self.chrome_button(
                    "sidebar",
                    icons::SIDEBAR,
                    14.,
                    self.show_sidebar,
                    "侧边栏  Ctrl+\\",
                    cx,
                    |this, _, cx| {
                        this.sidebar_gen += 1;
                        this.show_sidebar = !this.show_sidebar;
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
                "图片设置",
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

    fn tab_button(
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

    fn segmented(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let files = !self.show_outline;
        let to = usize::from(!files);
        let from = self.tab_from.min(1);
        let thumb = div()
            .absolute()
            .top(px(3.))
            .w(px(119.))
            .h(px(26.))
            .rounded(px(6.))
            .bg(theme.seg_thumb)
            .shadow(vec![BoxShadow {
                color: if theme.dark {
                    rgba(0x00000073)
                } else {
                    rgba(0x10182821)
                }
                .into(),
                offset: point(px(0.), px(1.)),
                blur_radius: px(2.),
                spread_radius: px(0.),
            }])
            .with_animation(("thumb", to), anim::eased(anim::THUMB), move |el, delta| {
                let x = anim::lerp(3. + from as f32 * 119., 3. + to as f32 * 119., delta);
                el.left(px(x))
            });
        div()
            .relative()
            .flex()
            .flex_shrink_0()
            .mx(px(12.))
            .mt(px(10.))
            .mb(px(6.))
            .h(px(metrics::TABS_H))
            .p(px(3.))
            .bg(theme.seg_bg)
            .rounded(px(8.))
            .child(thumb)
            .child(self.tab_button(
                "tab-files",
                icons::FOLDER,
                "文件",
                files,
                cx,
                |this, _, cx| {
                    this.tab_from = if this.show_outline { 1 } else { 0 };
                    this.show_outline = false;
                    cx.notify();
                },
            ))
            .child(self.tab_button(
                "tab-outline",
                icons::OUTLINE,
                "大纲",
                !files,
                cx,
                |this, _, cx| {
                    this.tab_from = if this.show_outline { 1 } else { 0 };
                    this.show_outline = true;
                    cx.notify();
                },
            ))
    }

    fn outline_row(
        &self,
        index: usize,
        entry: &outline::Entry,
        active: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let has_children = outline::has_children(&self.editor.outline, index);
        let folded = self.folded.contains(&index);
        let indent = f32::from(entry.level.saturating_sub(1)) * 16.;
        let (size, color, weight) = match entry.level {
            1 => (px(13.), theme.text, FontWeight(550.)),
            2 => (px(12.5), theme.text_2, FontWeight::NORMAL),
            _ => (px(12.5), theme.text_3, FontWeight::NORMAL),
        };
        let offset = entry.start;
        let key: SharedString = format!("outline:{index}").into();
        let hovered = self.is_hovered(&key);
        // 折叠箭头常驻：默认半透明，悬停或已折叠时提亮。
        let arrow = if hovered || folded { 1.0 } else { 0.6 };
        let arrow_color = if hovered || folded {
            theme.text_2
        } else {
            theme.text_3
        };
        let lit = active || hovered;
        let text_id: SharedString =
            format!("outline-text:{index}:{}", usize::from(lit)).into();
        let title = div()
            .flex_1()
            .min_w(px(0.))
            .px(px(4.))
            .truncate()
            .text_size(size)
            .font_weight(if active { FontWeight(550.) } else { weight })
            .child(entry.title.clone())
            .with_animation(text_id, anim::eased(anim::HOVER), move |el, delta| {
                let t = if lit { delta } else { 1. - delta };
                el.text_color(theme::mix(color, theme.text, t))
            });
        let row = div()
            .id(("outline", index))
            .flex()
            .items_center()
            .h(px(metrics::TOC_ROW_H))
            .pl(px(indent))
            .pr(px(6.))
            .rounded(px(5.))
            .cursor_pointer()
            .on_hover(cx.listener(hover_setter(key.clone())))
            .on_click(cx.listener(move |this, _, window, cx| {
                // 点击即选中，随后跳转；选中态盖过视口联动，直到点击正文或输入。
                this.outline_selected = Some(index);
                this.jump(offset, window, cx);
            }))
            .child(if has_children {
                div()
                    .id(("fold", index))
                    .w(px(16.))
                    .h(px(16.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if !this.folded.remove(&index) {
                            this.folded.insert(index);
                        }
                        cx.notify();
                    }))
                    .child(
                        icons::icon(icons::CHEVRON_DOWN, 9., arrow_color).with_animation(
                            ("fold-icon", index * 2 + usize::from(folded)),
                            anim::eased(anim::FOLD),
                            move |el, delta| {
                                let angle = if folded {
                                    anim::lerp(0., -90., delta)
                                } else {
                                    anim::lerp(-90., 0., delta)
                                };
                                el.with_rotation(radians(angle.to_radians()))
                            },
                        ),
                    )
                    .opacity(arrow)
                    .into_any_element()
            } else {
                div()
                    .w(px(16.))
                    .h(px(16.))
                    .flex_shrink_0()
                    .into_any_element()
            })
            .child(title)
            // 悬停底色：选中时让位给下层的选中色，避免两层叠色。
            .with_animation(
                SharedString::from(format!(
                    "outline-hover:{index}:{}",
                    usize::from(hovered && !active)
                )),
                anim::eased(anim::HOVER),
                move |el, delta| {
                    let t = if hovered && !active { delta } else { 1. - delta };
                    el.bg(theme::fade(theme.hover, t))
                },
            );
        // 选中底色单独一层，用淡入淡出代替原来的瞬时切换。
        div()
            .id(("outline-sel", index))
            .rounded(px(5.))
            .h(px(metrics::TOC_ROW_H))
            .overflow_hidden()
            .child(row)
            .with_animation(
                SharedString::from(format!(
                    "outline-active:{index}:{}",
                    usize::from(active)
                )),
                anim::eased(anim::HOVER),
                move |el, delta| {
                    let t = if active { delta } else { 1. - delta };
                    el.bg(theme::fade(theme.selected, t))
                },
            )
            .into_any_element()
    }

    fn outline_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let entries = &self.editor.outline;
        if entries.is_empty() {
            return div()
                .px(px(10.))
                .py(px(14.))
                .text_size(px(12.5))
                .text_color(theme.text_3)
                .child("此文档没有标题")
                .into_any_element();
        }
        // 点击选中的条目优先；被折叠隐藏或尚未点击时，跟随视口顶部联动。
        let active = self
            .outline_selected
            .filter(|index| outline::is_visible(entries, &self.folded, *index))
            .or_else(|| outline::active_at(entries, &self.folded, self.editor.top_offset()));
        // 默认全折叠发生在文档加载后的首帧，此时直接落位，不播收起动画。
        let instant = self.fold_instant.replace(false);
        let mut list = div().flex().flex_col();
        for index in outline::roots(entries) {
            list = list.child(self.outline_node(entries, index, active, instant, cx));
        }
        list.into_any_element()
    }

    /// 递归渲染标题节点：标题行 + 高度可动画的子项容器。
    fn outline_node(
        &self,
        entries: &[outline::Entry],
        index: usize,
        active: Option<usize>,
        instant: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = self.outline_row(index, &entries[index], active == Some(index), cx);
        let children = outline::children(entries, index);
        if children.is_empty() {
            return row.into_any_element();
        }
        let folded = self.folded.contains(&index);
        let full = outline::subtree_height(entries, &self.folded, index, metrics::TOC_ROW_H);
        let static_height = if folded { 0. } else { full };
        let mut body = div()
            .flex()
            .flex_col()
            .overflow_hidden()
            .h(px(static_height));
        for child in children {
            body = body.child(self.outline_node(entries, child, active, instant, cx));
        }
        let body = if instant {
            body.into_any_element()
        } else {
            body.with_animation(
                ("fold-body", index * 2 + usize::from(folded)),
                anim::eased(anim::FOLD),
                move |el, delta| {
                    let height = if folded {
                        anim::lerp(full, 0., delta)
                    } else {
                        anim::lerp(0., full, delta)
                    };
                    el.h(px(height))
                },
            )
            .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .child(row)
            .child(body)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn file_row(
        &self,
        id: impl Into<ElementId>,
        key: SharedString,
        label: String,
        indent: usize,
        folder: Option<bool>,
        active: bool,
        cx: &mut Context<Self>,
        callback: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> AnyElement {
        let theme = self.theme;
        let hovered = self.is_hovered(&key);
        let element = div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(metrics::TREE_ROW_H))
            .pl(px(indent as f32 * 12.))
            .pr(px(8.))
            .rounded(px(5.))
            .cursor_pointer()
            .text_size(px(12.5))
            .text_color(if active { theme.text } else { theme.text_2 })
            .when(active, |el| el.bg(theme.selected))
            .on_hover(cx.listener(hover_setter(key.clone())))
            .on_click(cx.listener(move |this, _, window, cx| callback(this, window, cx)))
            .child(
                div()
                    .w(px(10.))
                    .h(px(10.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .when(folder.is_some(), |el| {
                        el.child(icons::icon(
                            if folder == Some(true) {
                                icons::CHEVRON_DOWN
                            } else {
                                icons::CHEVRON_RIGHT
                            },
                            8.,
                            theme.text_3,
                        ))
                    }),
            )
            .child(icons::icon(
                if folder.is_some() {
                    icons::FOLDER
                } else {
                    icons::FILE
                },
                12.,
                theme.text_3,
            ))
            .child(div().flex_1().min_w(px(0.)).truncate().child(label));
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

    fn files_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let mut panel = div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .gap(px(2.))
                    .py(px(4.))
                    .child(command(
                        theme,
                        "folder",
                        "打开文件夹",
                        cx,
                        |this, _, cx| this.choose_folder(cx),
                    ))
                    .child(command(theme, "refresh", "刷新", cx, |this, _, cx| {
                        if let Some(path) = this.root.clone() {
                            this.folders.clear();
                            this.folder(path, cx);
                        }
                    })),
            )
            .child(div().h(px(1.)).my(px(6.)).mx(px(4.)).bg(theme.border));
        if let Some(root) = &self.root {
            panel = self.tree(panel, root, 0, cx);
        } else {
            for (index, path) in self.settings.recent.iter().cloned().enumerate() {
                let title = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                panel = panel.child(self.file_row(
                    ("recent", index),
                    format!("recent:{index}").into(),
                    title,
                    0,
                    None,
                    self.path.as_ref() == Some(&path),
                    cx,
                    move |this, window, cx| this.visit(Destination::Open(path.clone()), window, cx),
                ));
            }
            if self.settings.recent.is_empty() {
                panel = panel.child(
                    div()
                        .px(px(10.))
                        .py(px(14.))
                        .text_size(px(12.5))
                        .text_color(theme.text_3)
                        .child("打开文件夹浏览本地 Markdown"),
                );
            }
        }
        panel.into_any_element()
    }

    fn tree(&self, mut panel: Div, folder: &Path, depth: usize, cx: &mut Context<Self>) -> Div {
        if depth > 64 {
            return panel;
        }
        if let Some(Some(entries)) = self.folders.get(folder) {
            for entry in entries {
                let path = entry.path.clone();
                let directory = entry.directory;
                let title = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let open = directory.then(|| self.folders.contains_key(&path));
                let active = !directory && self.path.as_ref() == Some(&path);
                let key = SharedString::from(path.to_string_lossy().into_owned());
                panel = panel.child(self.file_row(
                    key.clone(),
                    key,
                    title,
                    depth,
                    open,
                    active,
                    cx,
                    move |this, window, cx| {
                        if directory {
                            this.folder(path.clone(), cx);
                        } else {
                            this.visit(Destination::Open(path.clone()), window, cx);
                        }
                    },
                ));
                if directory {
                    panel = self.tree(panel, &entry.path, depth + 1, cx);
                }
            }
        }
        panel
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let show = self.show_sidebar;
        let generation = self.sidebar_gen;
        let inner = div()
            .id("sidebar-inner")
            .w(px(metrics::SIDEBAR_W))
            .h_full()
            .flex()
            .flex_col()
            .child(self.segmented(cx))
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(8.))
                    .pb(px(16.))
                    .on_hover(cx.listener(hover_setter("sidebar-body".into())))
                    .child(if self.show_outline {
                        self.outline_view(cx)
                    } else {
                        self.files_view(cx)
                    }),
            )
            .with_animation(
                ("sidebar-inner", generation),
                anim::eased(anim::SIDEBAR),
                move |el, delta| {
                    let alpha = if generation == 0 {
                        1.
                    } else if show {
                        delta
                    } else {
                        1.
                    };
                    let shift = if generation == 0 || !show {
                        0.
                    } else {
                        -10. * (1. - delta)
                    };
                    el.opacity(alpha).ml(px(shift))
                },
            );
        // 收起时不再渲染内容，避免被裁剪的子项继续接收点击。
        let content = if show {
            inner.into_any_element()
        } else {
            div().into_any_element()
        };
        div()
            .id("sidebar")
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            .bg(theme.panel_bg)
            .border_r_1()
            .border_color(if show {
                theme.border.into()
            } else {
                transparent_black()
            })
            .child(content)
            .with_animation(
                ("sidebar", generation),
                anim::eased(anim::SIDEBAR),
                move |el, delta| {
                    let width = if generation == 0 {
                        if show { metrics::SIDEBAR_W } else { 0. }
                    } else if show {
                        anim::lerp(0., metrics::SIDEBAR_W, delta)
                    } else {
                        anim::lerp(metrics::SIDEBAR_W, 0., delta)
                    };
                    el.w(px(width))
                },
            )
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

    fn section_card(&self, children: Vec<AnyElement>) -> Div {
        let theme = self.theme;
        div()
            .flex()
            .flex_col()
            .p(px(4.))
            .bg(theme.panel_bg)
            .border_1()
            .border_color(theme.border)
            .rounded(px(10.))
            .children(children)
    }

    fn settings_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let mode = self.settings.images.mode;
        let allow_typora = self.settings.images.allow_typora;
        let mut radios = Vec::new();
        for (value, title, detail) in [
            (
                ImageMode::PerDocument,
                "每篇文档的资源目录",
                "复制到 ./${filename}.assets/，与文稿同名同目录",
            ),
            (
                ImageMode::SameDirectory,
                "与文档同目录",
                "图片直接放在 Markdown 文件旁边",
            ),
            (
                ImageMode::Custom,
                "自定义目录",
                "绝对路径，或相对于文档的路径",
            ),
            (
                ImageMode::Reference,
                "引用原图",
                "导入时不复制，直接写本地文件 URI",
            ),
        ] {
            radios.push(self.radio_row(value, title, detail, value == mode, cx));
        }
        let mut save_group = self.section_card(radios);
        if mode == ImageMode::Custom {
            save_group =
                save_group.child(div().px(px(12.)).pb(px(10.)).child(self.path_field.clone()));
        }
        let switch = self.switch_row(
            "typora-switch",
            "允许文档指定图片目录",
            "读取文档头部 YAML 中的 typora-copy-images-to 本地相对路径。",
            allow_typora,
            cx,
            |this, _, cx| {
                this.settings.images.allow_typora = !this.settings.images.allow_typora;
                this.persist_settings(cx);
                cx.notify();
            },
        );
        let page = div()
            .id("settings-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .bg(theme.window_bg)
            .text_color(theme.text)
            .child(
                div()
                    .max_w(px(648.))
                    .mx_auto()
                    .px(px(32.))
                    .pt(px(46.))
                    .pb(px(72.))
                    .flex()
                    .flex_col()
                    .gap(px(30.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(21.))
                            .text_color(theme.text_3)
                            .child("插入图片时的落盘位置、命名规则与剪贴板处理，都集中在这一页。"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("保存位置"),
                            )
                            .child(save_group)
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(19.))
                                    .text_color(theme.text_3)
                                    .child("支持 ${filename} 变量；跨盘保存时自动改写为文件 URI。"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("文档覆盖"),
                            )
                            .child(self.section_card(vec![switch.into_any_element()])),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("剪贴板"),
                            )
                            .child(
                                self.switch_row(
                                    "paste-switch",
                                    "粘贴时自动保存为 PNG",
                                    "从剪贴板读取位图，按当前规则写入资源目录。此行为始终开启。",
                                    true,
                                    cx,
                                    |_, _, cx| {
                                        cx.notify();
                                    },
                                )
                                .into_any_element(),
                            ),
                    ),
            );
        let generation = self.settings_gen;
        page.with_animation(
            ("settings-page", generation),
            anim::eased(anim::PAGE),
            move |el, delta| el.mt(px(8. * (1. - delta))).opacity(delta),
        )
    }

    fn radio_row(
        &self,
        value: ImageMode,
        title: &'static str,
        detail: &'static str,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let key: SharedString = format!("radio:{}", value as u8).into();
        let hovered = self.is_hovered(&key);
        let element = div()
            .id(("image-mode", value as u8 as usize))
            .flex()
            .gap(px(11.))
            .p(px(12.))
            .mb(px(1.))
            .rounded(px(7.))
            .cursor_pointer()
            .on_hover(cx.listener(hover_setter(key.clone())))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.settings.images.mode = value;
                this.persist_settings(cx);
                cx.notify();
            }))
            .child(
                div()
                    .w(px(15.))
                    .h(px(15.))
                    .mt(px(1.))
                    .flex_shrink_0()
                    .rounded_full()
                    .border_1()
                    .border_color(if selected {
                        theme.accent
                    } else {
                        theme.border_strong
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(selected, |el| {
                        el.child(div().w(px(7.)).h(px(7.)).rounded_full().bg(theme.accent))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(13.5))
                            .line_height(px(19.))
                            .text_color(theme.text)
                            .when(selected, |el| el.font_weight(FontWeight(550.)))
                            .child(title),
                    )
                    .child(
                        div()
                            .mt(px(3.))
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(theme.text_3)
                            .child(detail),
                    ),
            );
        hover_fade(
            element,
            key,
            hovered,
            theme,
            theme.text,
            theme.text,
            Some(theme.hover),
        )
        .into_any_element()
    }

    fn switch_row(
        &self,
        id: &'static str,
        title: &'static str,
        detail: &'static str,
        on: bool,
        cx: &mut Context<Self>,
        callback: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> impl IntoElement {
        let theme = self.theme;
        let key: SharedString = format!("switch:{id}").into();
        let hovered = self.is_hovered(&key);
        let knob_from = if on { 2. } else { 16. };
        let knob_to = if on { 16. } else { 2. };
        let track_id: SharedString = format!("switch-track:{id}:{}", usize::from(on)).into();
        let knob_id: SharedString = format!("switch-knob:{id}:{}", usize::from(on)).into();
        let element = div()
            .id(id)
            .flex()
            .items_start()
            .gap(px(12.))
            .p(px(12.))
            .rounded(px(7.))
            .cursor_pointer()
            .on_hover(cx.listener(hover_setter(key.clone())))
            .on_click(cx.listener(move |this, _, window, cx| callback(this, window, cx)))
            .child(
                div()
                    .relative()
                    .w(px(34.))
                    .h(px(20.))
                    .flex_shrink_0()
                    .rounded_full()
                    .child(
                        div()
                            .absolute()
                            .top(px(2.))
                            .w(px(16.))
                            .h(px(16.))
                            .rounded_full()
                            .bg(white())
                            .with_animation(knob_id, anim::eased(anim::HOVER), move |el, delta| {
                                el.left(px(anim::lerp(knob_from, knob_to, delta)))
                            }),
                    )
                    .with_animation(track_id, anim::eased(anim::HOVER), move |el, delta| {
                        let color = theme::mix(
                            if on {
                                theme.border_strong
                            } else {
                                theme.accent
                            },
                            if on {
                                theme.accent
                            } else {
                                theme.border_strong
                            },
                            delta,
                        );
                        el.bg(color)
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(13.5))
                            .line_height(px(19.))
                            .text_color(theme.text)
                            .child(title),
                    )
                    .child(
                        div()
                            .mt(px(3.))
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(theme.text_3)
                            .child(detail),
                    ),
            );
        hover_fade(
            element,
            key,
            hovered,
            theme,
            theme.text,
            theme.text,
            Some(theme.hover),
        )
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
            .child(
                div()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(self.palette_field.clone()),
            )
            .child(list);
        div()
            .absolute()
            .inset_0()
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
        Command::Open => icons::FOLDER,
        Command::Save | Command::SaveAs => icons::FILE,
        Command::Find => icons::SEARCH,
        Command::Source => icons::MODE,
        Command::Sidebar => icons::OUTLINE,
        Command::Theme => icons::SUN,
        Command::Settings => icons::SETTINGS,
        Command::Picture => icons::FILE,
    }
}

struct Tip {
    text: &'static str,
    theme: Theme,
}

impl Tip {
    fn new(text: &'static str, theme: Theme) -> Self {
        Self { text, theme }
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
            .child(self.text)
    }
}

/// 悬停状态写入器：只在值变化时通知，避免每次移动鼠标都重绘。
pub fn hover_handler(
    entity: Entity<Workspace>,
    state: Rc<RefCell<Option<SharedString>>>,
    key: SharedString,
) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
    move |hovered: &bool, _: &mut Window, cx: &mut App| {
        let next = hovered.then(|| key.clone());
        let changed = {
            let mut current = state.borrow_mut();
            if *current == next {
                false
            } else {
                *current = next;
                true
            }
        };
        if changed {
            entity.update(cx, |_, cx| cx.notify());
        }
    }
}

fn hover_setter(
    key: SharedString,
) -> impl Fn(&mut Workspace, &bool, &mut Window, &mut Context<Workspace>) + 'static {
    move |this, hovered: &bool, _, cx| this.set_hover(hovered.then(|| key.clone()), cx)
}

/// 悬停过渡：背景叠色与文字色在 160ms 内插值，元素 id 随悬停态变化以重启动画。
fn hover_fade(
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

pub fn command(
    theme: Theme,
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    cx: &mut Context<Workspace>,
    callback: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .min_w(px(0.))
        .rounded(px(6.))
        .px(px(8.))
        .py(px(4.))
        .text_size(px(12.5))
        .text_color(theme.text_2)
        .cursor_pointer()
        .hover(move |el| el.bg(theme.hover).text_color(theme.text))
        .active(move |el| el.bg(theme.active))
        .on_click(cx.listener(move |this, _, window, cx| callback(this, window, cx)))
        .child(text.into())
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let sidebar = if self.show_sidebar && !self.show_settings {
            metrics::SIDEBAR_W
        } else {
            0.
        };
        let width = (window.viewport_size().width - px(sidebar) - px(metrics::DOC_PAD_X * 2.))
            .max(px(200.))
            .min(px(metrics::DOC_MAX_W - metrics::DOC_PAD_X * 2.));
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
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &Find, window, cx| this.open_find(window, cx)))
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
                this.save(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SaveAs, window, cx| {
                this.save(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Open, window, cx| this.open_dialog(window, cx)))
            .on_action(
                cx.listener(|this, _: &New, window, cx| this.visit(Destination::New, window, cx)),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.handle_grid_mouse_move(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.handle_grid_mouse_up(window, cx)),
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
                    .child(self.sidebar(cx))
                    .child(editor)
                    .into_any_element()
            })
            .when(!self.show_settings, |el| el.child(self.statusbar(cx)))
            .when(self.palette_open, |el| el.child(self.palette(cx)))
            .when(self.toast.is_some(), |el| el.child(self.toast_view()))
    }
}
